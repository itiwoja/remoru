//! ストアに保存するレコード型と定数。
//!
//! 仕様は docs/design/04_data.md。
//! 読んだときに足りないフィールドは既定値で埋める（`#[serde(default)]`）。

use std::collections::BTreeMap;

use remoru_protocol::hist::{HistKind, HistRole, HistStatus};
use remoru_protocol::repo::RepoStatus;
use remoru_protocol::{HarnessKind, Part, ToolState};
use serde::{Deserialize, Serialize};

/// 現在のスキーマ版（`meta/schema_version`）。
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

/// シェル出力 1 チャンクあたりの最大バイト数（64 KiB）。
pub const SHELL_CHUNK_SIZE: usize = 64 * 1024;

/// シェル出力 1 メッセージあたりの最大チャンク数（160 チャンク = 10 MiB）。
pub const SHELL_MAX_CHUNKS: usize = 160;

/// ジャーナルの保持期間（7 日・ミリ秒）。
pub const JOURNAL_RETENTION_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// 履歴の初期読み込み件数。
pub const DEFAULT_MESSAGE_PAGE_LIMIT: usize = 500;

/// `cfg/` の既知のキー名。
pub const CFG_REPOS_ROOT: &str = "repos_root";
pub const CFG_DEFAULT_HARNESS: &str = "default_harness";
pub const CFG_INSTALL_DONE: &str = "install_done";

/// `HarnessKind` を `harness_sessions` のマップキー文字列へ変換する。
pub fn harness_key(harness: HarnessKind) -> &'static str {
    match harness {
        HarnessKind::Pi => "pi",
        HarnessKind::Opencode => "opencode",
        HarnessKind::ClaudeCode => "claude-code",
    }
}

/// リポジトリ（`repo/{repo_id}` の値）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RepoRecord {
    pub name: String,
    pub remote_url: String,
    /// メインワークツリーのパス
    pub path: String,
    /// 既定のハーネス（既定は `pi`）
    pub default_harness: HarnessKind,
    pub clone_state: RepoStatus,
    /// 作成時刻（UTC epoch ミリ秒）
    pub created_at: u64,
}

impl Default for RepoRecord {
    fn default() -> Self {
        Self {
            name: String::new(),
            remote_url: String::new(),
            path: String::new(),
            default_harness: HarnessKind::Pi,
            clone_state: RepoStatus::Cloning,
            created_at: 0,
        }
    }
}

/// 一覧で返すリポジトリ 1 件（ID 付き）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoEntry {
    pub repo_id: String,
    pub record: RepoRecord,
}

/// ワークツリー（`wt/{repo_id}/{branch}` の値）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeRecord {
    pub path: String,
    pub session_id: String,
    /// 作成時刻（UTC epoch ミリ秒）
    pub created_at: u64,
}

/// 一覧で返すワークツリー 1 件（キー要素付き）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeEntry {
    pub repo_id: String,
    pub branch: String,
    pub record: WorktreeRecord,
}

/// セッション（`sess/{repo_id}/{session_id}` の値）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionRecord {
    pub branch: String,
    pub worktree_path: String,
    /// セッション内で最後に振ったメッセージ連番
    pub last_seq: u64,
    /// 作成時刻（UTC epoch ミリ秒）
    pub created_at: u64,
    /// 最終更新時刻（UTC epoch ミリ秒。スレッド一覧の並び順）
    pub last_activity_at: u64,
    /// ハーネスごとの会話 ID（例: `{"pi": "...", "claude-code": "..."}`）
    pub harness_sessions: BTreeMap<String, String>,
    /// 巻き戻し回数（旧実行が後から `harness_sessions` を書き戻すのを防ぐ世代番号）
    pub rewind_generation: u64,
}

impl SessionRecord {
    /// 指定ハーネスの会話 ID を取得する。
    pub fn harness_session_id(&self, harness: HarnessKind) -> Option<&str> {
        self.harness_sessions
            .get(harness_key(harness))
            .map(String::as_str)
    }

    /// 指定ハーネスの会話 ID を設定する。
    pub fn set_harness_session_id(&mut self, harness: HarnessKind, id: impl Into<String>) {
        self.harness_sessions
            .insert(harness_key(harness).to_string(), id.into());
    }
}

/// 一覧・検索で返すセッション 1 件（キー要素付き）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEntry {
    pub repo_id: String,
    pub session_id: String,
    pub record: SessionRecord,
}

/// メッセージ（`msg/{session_id}/{seq}` の値）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MessageRecord {
    /// セッション内の連番。`sess.last_seq` の更新と同じトランザクションで振る
    pub seq: u64,
    pub role: HistRole,
    pub kind: HistKind,
    /// user の chat なら発言、shell ならコマンド（`!` は除く）。assistant の chat では空
    pub content: String,
    pub harness: Option<HarnessKind>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub status: HistStatus,
    pub exit_code: Option<i64>,
    /// シェルが出力した累計バイト数（10 MiB 超過で古いチャンクが消えても累計を保持する）
    pub output_bytes: Option<u64>,
    /// シェル出力が 160 チャンク（10 MiB）を超えて冒頭を削除したか
    pub output_truncated: Option<bool>,
    /// 作成時刻（UTC epoch ミリ秒）
    pub created_at: u64,
}

impl Default for MessageRecord {
    fn default() -> Self {
        Self {
            seq: 0,
            role: HistRole::User,
            kind: HistKind::Chat,
            content: String::new(),
            harness: None,
            model: None,
            effort: None,
            status: HistStatus::Complete,
            exit_code: None,
            output_bytes: None,
            output_truncated: None,
            created_at: 0,
        }
    }
}

/// 新規メッセージ追加時の入力（`seq` はストアが採番する）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMessage {
    pub role: HistRole,
    pub kind: HistKind,
    pub content: String,
    pub harness: Option<HarnessKind>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub status: HistStatus,
    pub exit_code: Option<i64>,
    pub output_bytes: Option<u64>,
    pub output_truncated: Option<bool>,
    pub created_at: u64,
}

impl NewMessage {
    pub(crate) fn into_record(self, seq: u64) -> MessageRecord {
        MessageRecord {
            seq,
            role: self.role,
            kind: self.kind,
            content: self.content,
            harness: self.harness,
            model: self.model,
            effort: self.effort,
            status: self.status,
            exit_code: self.exit_code,
            output_bytes: self.output_bytes,
            output_truncated: self.output_truncated,
            created_at: self.created_at,
        }
    }
}

/// メッセージ履歴のページング結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessagePage {
    /// `seq` 昇順のメッセージ一覧
    pub messages: Vec<MessageRecord>,
    /// 返した中で最小の `seq`（空なら `None`）
    pub oldest_seq: Option<u64>,
    /// さらに古いメッセージが存在するか
    pub has_more: bool,
}

/// AI 応答のパート 1 件（`part/{session_id}/{seq}/{part_no}`）。
#[derive(Debug, Clone, PartialEq)]
pub struct PartEntry {
    pub part_no: u64,
    pub part: Part,
}

fn default_tool_state() -> ToolState {
    ToolState::Done
}

/// ストア保存用のパート型。
///
/// `remoru_protocol::Part` と同一の JSON 表現を持ちつつ、04_data.md の
/// 「読んだときに足りないフィールドは既定値で埋める」規則を満たすため
/// 全フィールドに `#[serde(default)]` を付ける。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub(crate) enum StoredPart {
    Text {
        #[serde(default)]
        text: String,
    },
    Tool {
        #[serde(default)]
        tool_id: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        summary: String,
        #[serde(default = "default_tool_state")]
        state: ToolState,
    },
    FileEdit {
        #[serde(default)]
        path: String,
        #[serde(default)]
        added: u64,
        #[serde(default)]
        removed: u64,
    },
}

impl From<&Part> for StoredPart {
    fn from(part: &Part) -> Self {
        match part {
            Part::Text { text } => Self::Text { text: text.clone() },
            Part::Tool {
                tool_id,
                name,
                summary,
                state,
            } => Self::Tool {
                tool_id: tool_id.clone(),
                name: name.clone(),
                summary: summary.clone(),
                state: *state,
            },
            Part::FileEdit {
                path,
                added,
                removed,
            } => Self::FileEdit {
                path: path.clone(),
                added: *added,
                removed: *removed,
            },
        }
    }
}

impl From<StoredPart> for Part {
    fn from(part: StoredPart) -> Self {
        match part {
            StoredPart::Text { text } => Self::Text { text },
            StoredPart::Tool {
                tool_id,
                name,
                summary,
                state,
            } => Self::Tool {
                tool_id,
                name,
                summary,
                state,
            },
            StoredPart::FileEdit {
                path,
                added,
                removed,
            } => Self::FileEdit {
                path,
                added,
                removed,
            },
        }
    }
}

/// シェル出力のチャンク 1 件（`shout/{session_id}/{seq}/{chunk_no}`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellChunkEntry {
    pub chunk_no: u64,
    pub data: Vec<u8>,
}

/// シェル出力追記後の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShellOutputStats {
    /// 累計出力バイト数（`MessageRecord.output_bytes` と一致）
    pub total_bytes: u64,
    /// 現在 DB に残っている合計バイト数（最大 10 MiB）
    pub retained_bytes: u64,
    /// 現在 DB に残っているチャンク数（最大 160）
    pub chunk_count: usize,
    /// 今回の追記で上限超過により削除した古いチャンク数
    pub evicted_chunks: usize,
    /// これまでに冒頭が削除されたか（`MessageRecord.output_truncated` と一致）
    pub truncated: bool,
}

/// ジャーナル 1 件（`journal/{seq}` の値）。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct JournalRecord {
    /// イベントの `type`（`repo.changed`・`chat.done`・`shell.exit`・`file.changed`・`ai.signin.status`）
    pub event_type: String,
    /// イベントの `data`
    pub data: serde_json::Value,
    /// 記録時刻（UTC epoch ミリ秒）
    pub created_at: u64,
}

/// ジャーナル 1 件（`seq` 付き）。
#[derive(Debug, Clone, PartialEq)]
pub struct JournalEntry {
    pub seq: u64,
    pub record: JournalRecord,
}

/// 再同期（`conn.resync`）の結果。
#[derive(Debug, Clone, PartialEq)]
pub enum JournalResync {
    /// `last_seq` より後のイベント一覧（`seq` 昇順。最新なら空）
    Events(Vec<JournalEntry>),
    /// 起点が古すぎるか現在の `journal_seq` より先のため再同期できない（`SEQ_TOO_OLD`）
    SeqTooOld {
        current_seq: u64,
        oldest_available_seq: Option<u64>,
    },
}

/// ホスト設定（`cfg/*` の既知のキーをまとめたもの）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HostConfig {
    pub repos_root: Option<String>,
    pub default_harness: HarnessKind,
    pub install_done: bool,
}
