//! 要求と応答の対応付け（docs/design/03_architecture.md「配置 > exe」、決 1・決 2）。
//!
//! UI が [`RequestTracker::issue`] で ID を振ってから `ConnCommand::Send` で送り、
//! 応答の `ref` で要求を引き当てる。期限（30 秒、`ai.signin.*` は 90 秒）は `tick` で見る。
//! 切断・接続先の変更などでは `fail_all` で応答待ちをすべて失敗にする。時刻は ms の引数で渡す。

use std::collections::HashMap;

use remoru_protocol::{Envelope, ErrorBody, ErrorCode, HarnessKind};

use crate::conn::IdGen;

/// 通常の要求の期限（ms）。
pub const TIMEOUT_MS: u64 = 30_000;
/// `ai.signin.*` の期限（ms）。
pub const SIGNIN_TIMEOUT_MS: u64 = 90_000;

/// 何の要求か。応答をほどくときの手がかりと、要求時の文脈（セッション・世代）を持つ。
#[derive(Debug, Clone, PartialEq)]
pub enum ReqKind {
    RepoList,
    RepoAdd,
    RepoDelete {
        repo_id: String,
    },
    TreeList {
        repo_id: String,
    },
    TreeCreate {
        repo_id: String,
    },
    TreeDelete {
        session_id: String,
    },
    /// `generation` は要求時のサイドバーの読み込み世代（古い応答を捨てる）
    HistLoad {
        session_id: String,
        generation: u64,
    },
    HistMore {
        session_id: String,
        generation: u64,
    },
    AiModels {
        harness: HarnessKind,
    },
    AiSigninBegin {
        harness: HarnessKind,
        provider: Option<String>,
    },
    AiSigninToken {
        harness: HarnessKind,
        provider: Option<String>,
    },
    AiSigninStatus,
    ChatSend {
        session_id: String,
    },
    ChatAbort {
        session_id: String,
    },
    ShellExec {
        session_id: String,
    },
    ShellAbort {
        session_id: String,
    },
    /// 保存済み出力は選択世代・履歴と要求 ID が一致する場合だけ反映する。
    ShellOutput {
        session_id: String,
        seq: u64,
        offset: u64,
        generation: u64,
    },
    /// `generation` は要求時の `Files` のセッション世代（古い応答を捨てる）
    FileList {
        session_id: String,
        path: String,
        generation: u64,
    },
    /// `reload` は開いているファイルの自動の読み直し
    FileRead {
        session_id: String,
        path: String,
        generation: u64,
        reload: bool,
    },
    /// `overwrite` は衝突確認からの上書き
    FileSave {
        session_id: String,
        path: String,
        overwrite: bool,
    },
}

impl ReqKind {
    /// 期限（ms）。
    pub fn timeout_ms(&self) -> u64 {
        match self {
            Self::AiSigninBegin { .. } | Self::AiSigninToken { .. } | Self::AiSigninStatus => {
                SIGNIN_TIMEOUT_MS
            }
            _ => TIMEOUT_MS,
        }
    }
}

/// 応答が来ずに失敗にした理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalFailure {
    Timeout,
    Closed,
    Stopped,
    TargetChanged,
    Denied,
}

impl LocalFailure {
    fn message(self) -> &'static str {
        match self {
            Self::Timeout => "request timed out",
            Self::Closed => "connection closed",
            Self::Stopped => "connection stopped",
            Self::TargetChanged => "connection target changed",
            Self::Denied => "connection denied",
        }
    }
}

/// 引き当てた結果。
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub id: String,
    pub kind: ReqKind,
    /// ホストの応答の data（成功）か、`error`（失敗）。ローカルの失敗は `Internal` の `ErrorBody`
    pub result: Result<serde_json::Value, ErrorBody>,
    /// ホストの応答ではなく、こちらで失敗にした場合の理由
    pub local: Option<LocalFailure>,
}

#[derive(Debug, Clone)]
struct Pending {
    kind: ReqKind,
    deadline_ms: u64,
}

/// 応答待ちの要求の表。
#[derive(Debug, Clone)]
pub struct RequestTracker {
    ids: IdGen,
    pending: HashMap<String, Pending>,
}

impl RequestTracker {
    pub fn new(ids: IdGen) -> Self {
        Self {
            ids,
            pending: HashMap::new(),
        }
    }

    /// 要求の ID を振って覚える。呼び出し側はこの ID で `ConnCommand::Send` する。
    pub fn issue(&mut self, kind: ReqKind, now_ms: u64) -> String {
        let id = self.ids.next();
        self.track(id.clone(), kind, now_ms);
        id
    }

    /// すでに振った ID を覚える。
    pub fn track(&mut self, id: String, kind: ReqKind, now_ms: u64) {
        let deadline_ms = now_ms.saturating_add(kind.timeout_ms());
        self.pending.insert(id, Pending { kind, deadline_ms });
    }

    /// 応答（`ref` が要求の ID）を引き当てる。知らない `ref`・`ref` なしは `None`。
    pub fn resolve(&mut self, envelope: &Envelope) -> Option<Resolved> {
        let ref_id = envelope.r#ref.as_deref()?;
        let pending = self.pending.remove(ref_id)?;
        let result = match &envelope.error {
            Some(err) => Err(err.clone()),
            None => Ok(envelope.data.clone()),
        };
        Some(Resolved {
            id: ref_id.to_string(),
            kind: pending.kind,
            result,
            local: None,
        })
    }

    /// 期限が切れた要求を失敗にして返す（ID 順）。
    pub fn tick(&mut self, now_ms: u64) -> Vec<Resolved> {
        let mut expired: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, p)| p.deadline_ms <= now_ms)
            .map(|(id, _)| id.clone())
            .collect();
        expired.sort();
        expired
            .into_iter()
            .filter_map(|id| self.fail_one(&id, LocalFailure::Timeout))
            .collect()
    }

    /// 応答待ちをすべて失敗にして返す（Closed / Stopped / TargetChanged / Denied）。
    pub fn fail_all(&mut self, reason: LocalFailure) -> Vec<Resolved> {
        let mut ids: Vec<String> = self.pending.keys().cloned().collect();
        ids.sort();
        ids.into_iter()
            .filter_map(|id| self.fail_one(&id, reason))
            .collect()
    }

    /// 応答待ちの数。
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    fn fail_one(&mut self, id: &str, reason: LocalFailure) -> Option<Resolved> {
        let pending = self.pending.remove(id)?;
        Some(Resolved {
            id: id.to_string(),
            kind: pending.kind,
            result: Err(ErrorBody {
                code: ErrorCode::Internal,
                message: reason.message().to_string(),
                details: None,
            }),
            local: Some(reason),
        })
    }
}

impl RequestTracker {
    /// 同じ種類の要求が応答待ちか（再読み込みの重複を避けるのに使う）。
    pub fn is_pending(&self, kind: &ReqKind) -> bool {
        self.pending.values().any(|p| &p.kind == kind)
    }
}
