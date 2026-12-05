//! モーダル（SCR-008 リポジトリ登録・SCR-009 ワークツリー作成・SCR-010 削除確認・共通動作）の状態。
//! **U2 が埋める**。担当ファイル：このファイル・`view/modals.rs`・`wire/modals.rs`・
//! `ui/modal.slint`・`ui/repo-add.slint`・`ui/tree-create.slint`・`ui/delete-confirm.slint`。

use crate::rpc::ReqKind;
use remoru_protocol::HarnessKind;
use remoru_protocol::repo::{
    ClonePhase, RepoAdd, RepoAddResponse, RepoCloneProgress, RepoDelete, RepoStatus, TreeCreate,
    TreeDelete, WorktreeInfo,
};
use remoru_protocol::{ErrorBody, ErrorCode, ErrorDetails};

use crate::main_model::Cx;
use crate::sidebar::Sidebar;
use crate::thread::Thread;

/// Web の errorMessageKey と同じ対応表。
pub fn error_message_key(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::AuthFailed => "error.authFailed",
        ErrorCode::ProtocolVersionMismatch => "error.protocolMismatch",
        ErrorCode::Superseded => "error.superseded",
        ErrorCode::InvalidParam => "error.invalidParam",
        ErrorCode::NotFound => "error.notFound",
        ErrorCode::CloneFailed => "error.cloneFailed",
        ErrorCode::HarnessNotSignedIn => "error.harnessNotSignedIn",
        ErrorCode::HarnessUnavailable => "error.harnessUnavailable",
        ErrorCode::FileConflict => "error.fileConflict",
        ErrorCode::SessionExists => "error.sessionExists",
        ErrorCode::SeqTooOld => "error.seqTooOld",
        ErrorCode::Internal => "error.internal",
    }
}

/// 開いているモーダル。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ModalKind {
    #[default]
    None,
    RepoAdd,
    TreeCreate {
        repo_id: String,
    },
    DeleteRepo {
        repo_id: String,
    },
    DeleteTree {
        session_id: String,
    },
    /// 登録済みの接続先の削除確認（`config.toml` から消す。ホスト側は変えない）
    DeleteHost {
        name: String,
    },
    /// SCR-007（決 9：#21 では単独のモーダルで出す）
    AiSignin,
}

#[derive(Debug, Clone, Default)]
pub struct Modals {
    pub open: ModalKind,
    pub pending_clone: Option<String>,
    pub progress: Option<RepoCloneProgress>,
    pub error: Option<String>,
    pub focus_target: Option<String>,
    pub retry_available: bool,
    pub existing_session: Option<String>,
}

pub fn derive_repo_name(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() || url.chars().any(char::is_whitespace) {
        return None;
    }
    let valid = ["https://", "http://", "ssh://", "git://", "file://"]
        .iter()
        .any(|prefix| {
            url.starts_with(prefix)
                && url[prefix.len()..]
                    .split('/')
                    .next()
                    .is_some_and(|host| !host.is_empty())
        })
        || url.split_once('@').is_some_and(|(user, rest)| {
            !user.is_empty()
                && rest
                    .split_once(':')
                    .is_some_and(|(host, path)| !host.is_empty() && !path.is_empty())
        });
    if !valid {
        return None;
    }
    let trimmed = url.trim_end_matches('/');
    let part = trimmed.rsplit(['/', ':']).next()?;
    let name = if part.to_ascii_lowercase().ends_with(".git") {
        &part[..part.len() - 4]
    } else {
        part
    };
    (!name.is_empty()).then(|| name.to_owned())
}

impl Modals {
    pub fn show(&mut self, kind: ModalKind, focus: &str) {
        self.open = kind;
        self.focus_target = Some(focus.to_owned());
        self.error = None;
        self.retry_available = false;
        self.existing_session = None;
        self.progress = None;
        self.pending_clone = None;
    }

    pub fn close(&mut self) -> Option<String> {
        self.open = ModalKind::None;
        self.pending_clone = None;
        self.focus_target.take()
    }

    pub fn delete_text_keys(&self) -> Option<(&'static str, &'static str)> {
        match self.open {
            ModalKind::DeleteRepo { .. } => Some(("repo.deleteTitle", "repo.deleteWarning")),
            ModalKind::DeleteTree { .. } => Some(("tree.deleteTitle", "tree.deleteWarning")),
            _ => None,
        }
    }

    pub fn submit_delete(&mut self, cx: &mut Cx<'_>) {
        match &self.open {
            ModalKind::DeleteRepo { repo_id } => {
                let id = repo_id.clone();
                if cx.tracker.is_pending(&ReqKind::RepoDelete {
                    repo_id: id.clone(),
                }) {
                    return;
                }
                cx.send(
                    ReqKind::RepoDelete {
                        repo_id: id.clone(),
                    },
                    "repo.delete",
                    &RepoDelete { repo_id: id },
                );
            }
            ModalKind::DeleteTree { session_id } => {
                let id = session_id.clone();
                if cx.tracker.is_pending(&ReqKind::TreeDelete {
                    session_id: id.clone(),
                }) {
                    return;
                }
                cx.send(
                    ReqKind::TreeDelete {
                        session_id: id.clone(),
                    },
                    "tree.delete",
                    &TreeDelete { session_id: id },
                );
            }
            _ => {}
        }
    }

    pub fn submit_tree(&mut self, branch: &str, base: &str, cx: &mut Cx<'_>) {
        if let ModalKind::TreeCreate { repo_id } = &self.open
            && !branch.trim().is_empty()
        {
            let id = repo_id.clone();
            if !cx.tracker.is_pending(&ReqKind::TreeCreate {
                repo_id: id.clone(),
            }) {
                cx.send(
                    ReqKind::TreeCreate {
                        repo_id: id.clone(),
                    },
                    "tree.create",
                    &TreeCreate {
                        repo_id: id,
                        branch: branch.trim().into(),
                        base_branch: base.trim().into(),
                    },
                );
            }
        }
    }

    pub fn submit_repo(
        &mut self,
        url: &str,
        harness: HarnessKind,
        sidebar: &Sidebar,
        cx: &mut Cx<'_>,
    ) -> bool {
        let Some(name) = derive_repo_name(url) else {
            self.error = Some("repo.invalidUrl".into());
            return false;
        };
        if sidebar
            .repos
            .iter()
            .any(|repo| repo.name.eq_ignore_ascii_case(&name))
        {
            self.error = Some("repo.duplicate".into());
            return false;
        }
        if self.pending_clone.is_some() || cx.tracker.is_pending(&ReqKind::RepoAdd) {
            return false;
        }
        self.error = None;
        self.progress = None;
        self.retry_available = false;
        cx.send(
            ReqKind::RepoAdd,
            "repo.add",
            &RepoAdd {
                url: url.trim().to_owned(),
                harness,
            },
        );
        true
    }

    pub fn on_repo_changed(&mut self, msg: &remoru_protocol::repo::RepoChanged) {
        if self.open != ModalKind::RepoAdd {
            return;
        }
        if let Some(repo) = msg
            .repos
            .iter()
            .find(|repo| self.pending_clone.as_deref() == Some(&repo.repo_id))
        {
            match repo.status {
                RepoStatus::Ready => {
                    self.close();
                }
                RepoStatus::Failed => {
                    self.pending_clone = None;
                    self.progress = None;
                    self.error = Some("repo.cloneFailed".into());
                    self.retry_available = true;
                }
                RepoStatus::Cloning => {}
            }
        }
    }

    /// `repo.cloneProgress`（開いている登録モーダルの進捗・自動で閉じる）。
    pub fn on_clone_progress(
        &mut self,
        msg: &RepoCloneProgress,
        _sidebar: &mut Sidebar,
        _cx: &mut Cx<'_>,
    ) {
        if self.open != ModalKind::RepoAdd || self.pending_clone.as_deref() != Some(&msg.repo_id) {
            return;
        }
        self.progress = Some(msg.clone());
        if msg.phase == ClonePhase::Done {
            self.close();
        }
    }

    /// `repo.add` の応答。
    pub fn on_repo_add(
        &mut self,
        res: Result<RepoAddResponse, ErrorBody>,
        _sidebar: &mut Sidebar,
        _cx: &mut Cx<'_>,
    ) {
        if self.open != ModalKind::RepoAdd {
            return;
        }
        match res {
            Ok(response) => match response.status {
                RepoStatus::Ready => {
                    self.close();
                }
                RepoStatus::Cloning => self.pending_clone = Some(response.repo_id),
                RepoStatus::Failed => {
                    self.error = Some("repo.cloneFailed".into());
                    self.retry_available = true;
                }
            },
            Err(error) => {
                self.retry_available = error.code != ErrorCode::InvalidParam;
                self.error = Some(match (&error.code, &error.details) {
                    (ErrorCode::CloneFailed, Some(ErrorDetails::CloneFailed(details)))
                        if !details.reason.is_empty() =>
                    {
                        format!("repo.cloneFailed: {}", details.reason)
                    }
                    (ErrorCode::CloneFailed, _) => "repo.cloneFailed".into(),
                    (ErrorCode::InvalidParam, _) => "repo.invalidUrl".into(),
                    _ => error_message_key(error.code).into(),
                });
            }
        }
    }

    /// `repo.delete` の応答。
    pub fn on_repo_delete(
        &mut self,
        repo_id: &str,
        res: Result<(), ErrorBody>,
        sidebar: &mut Sidebar,
        thread: &mut Thread,
        cx: &mut Cx<'_>,
    ) {
        match res {
            Ok(()) => {
                if sidebar
                    .selected
                    .as_ref()
                    .is_some_and(|s| s.repo_id == repo_id)
                {
                    sidebar.selected = None;
                    sidebar.bump_load_gen();
                    thread.history.clear();
                    thread.has_more = false;
                }
                sidebar.trees.remove(repo_id);
                self.close();
                sidebar.request_repo_list(cx);
            }
            Err(error) => self.error = Some(error_message_key(error.code).into()),
        }
    }

    /// `tree.create` の応答（`SESSION_EXISTS` なら「既存セッションを開く」）。
    pub fn on_tree_create(
        &mut self,
        repo_id: &str,
        res: Result<WorktreeInfo, ErrorBody>,
        sidebar: &mut Sidebar,
        thread: &mut Thread,
        cx: &mut Cx<'_>,
    ) {
        if self.open
            != (ModalKind::TreeCreate {
                repo_id: repo_id.to_owned(),
            })
        {
            return;
        }
        match res {
            Ok(tree) => {
                self.close();
                sidebar.request_tree_list(repo_id, cx);
                if let Some(session) = tree.session_id {
                    sidebar.select_and_clear(repo_id, &session, thread, cx);
                }
            }
            Err(error) => {
                self.existing_session = match error.details {
                    Some(ErrorDetails::SessionExists(details))
                        if error.code == ErrorCode::SessionExists =>
                    {
                        Some(details.session_id)
                    }
                    _ => None,
                };
                self.error = Some(error_message_key(error.code).into());
            }
        }
    }

    /// `tree.delete` の応答。
    pub fn on_tree_delete(
        &mut self,
        session_id: &str,
        res: Result<(), ErrorBody>,
        sidebar: &mut Sidebar,
        thread: &mut Thread,
        _cx: &mut Cx<'_>,
    ) {
        match res {
            Ok(()) => {
                if sidebar
                    .selected
                    .as_ref()
                    .is_some_and(|s| s.session_id == session_id)
                {
                    sidebar.selected = None;
                    sidebar.bump_load_gen();
                    thread.history.clear();
                    thread.has_more = false;
                }
                for trees in sidebar.trees.values_mut() {
                    trees.retain(|tree| tree.session_id.as_deref() != Some(session_id));
                }
                self.close();
            }
            Err(error) => self.error = Some(error_message_key(error.code).into()),
        }
    }
}
