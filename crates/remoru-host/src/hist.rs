//! 履歴の読み込み（`hist.load` / `hist.more`）のドメイン処理。
//!
//! 仕様は docs/design/05_api.md「ファイル・履歴」・docs/design/04_data.md「メッセージ」「パート」・
//! docs/design/01_requirements.md「履歴」。

use remoru_protocol::hist::{
    HistKind, HistLoad, HistLoadResponse, HistMessage, HistMore, HistRole,
};
use remoru_protocol::{ErrorCode, Part};

use crate::store::error::StoreError;
use crate::store::handle::StoreHandle;
use crate::store::model::{MessagePage, MessageRecord};

/// `hist.load` の既定取得件数。
pub const DEFAULT_HIST_LOAD_LIMIT: usize = crate::store::model::DEFAULT_MESSAGE_PAGE_LIMIT;

/// `hist.more` の 1 回あたり最大取得件数。
pub const MAX_HIST_MORE_LIMIT: usize = DEFAULT_HIST_LOAD_LIMIT;

/// 応答 data の JSON バイト数の上限。WebSocket エンベロープは含まない。
pub const MAX_HIST_PAGE_JSON_BYTES: usize = 8 * 1024 * 1024;
/// 過大な 1 件の表示用プレビューの最大文字数。
const HIST_PREVIEW_CHARS: usize = 4096;
const HIST_PREVIEW_NOTICE: &str = "[表示用プレビュー: 履歴が大きいため一部を省略しています。元の履歴は保存されています / Preview only: oversized history omitted; original retained]";

/// 履歴操作のエラー。
#[derive(Debug, thiserror::Error)]
pub enum HistError {
    #[error("{0}")]
    InvalidParam(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Internal(String),
}

impl HistError {
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::InvalidParam(_) => ErrorCode::InvalidParam,
            Self::NotFound(_) => ErrorCode::NotFound,
            Self::Internal(_) => ErrorCode::Internal,
        }
    }
}

/// 履歴の読み出しサービス。
#[derive(Clone, Debug)]
pub struct HistService {
    store: StoreHandle,
}

impl HistService {
    pub fn new(store: StoreHandle) -> Self {
        Self { store }
    }

    /// `hist.load`：直近 500 件を新しい順（`seq` 降順）で返す。
    pub async fn load(&self, req: HistLoad) -> Result<HistLoadResponse, HistError> {
        self.ensure_session_exists(&req.session_id).await?;
        let page = self
            .store
            .list_messages_latest(req.session_id.clone(), DEFAULT_HIST_LOAD_LIMIT)
            .await
            .map_err(map_store_err)?;
        self.build_response(&req.session_id, page).await
    }

    /// `hist.more`：`beforeSeq` より古いメッセージを `limit` 件だけ新しい順（`seq` 降順）で返す。
    pub async fn more(&self, req: HistMore) -> Result<HistLoadResponse, HistError> {
        if req.limit == 0 {
            return Err(HistError::InvalidParam(
                "limit は 1 以上を指定してください".to_string(),
            ));
        }
        self.ensure_session_exists(&req.session_id).await?;

        let limit = usize::try_from(req.limit)
            .unwrap_or(MAX_HIST_MORE_LIMIT)
            .min(MAX_HIST_MORE_LIMIT);
        let page = self
            .store
            .list_messages_before(req.session_id.clone(), req.before_seq, limit)
            .await
            .map_err(map_store_err)?;
        self.build_response(&req.session_id, page).await
    }

    /// 起動時に `status: running` のまま残ったメッセージを `interrupted` へ修復する。
    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn recover_running_messages(&self) -> Result<usize, StoreError> {
        self.store.recover_running_messages().await
    }

    async fn ensure_session_exists(&self, session_id: &str) -> Result<(), HistError> {
        let found = self
            .store
            .find_session(session_id.to_string())
            .await
            .map_err(map_store_err)?;
        if found.is_none() {
            return Err(HistError::NotFound(format!(
                "セッションが見つかりません: {session_id}"
            )));
        }
        Ok(())
    }

    async fn build_response(
        &self,
        session_id: &str,
        page: MessagePage,
    ) -> Result<HistLoadResponse, HistError> {
        let mut messages = Vec::with_capacity(page.messages.len());
        // 最長の oldestSeq と hasMore=false を見込んだ空応答の長さを確保する。
        let mut bytes = serde_json::to_vec(&HistLoadResponse {
            messages: Vec::new(),
            oldest_seq: Some(u64::MAX),
            has_more: false,
        })
        .map_err(|err| HistError::Internal(err.to_string()))?
        .len();
        let empty_page_bytes = bytes;
        let mut has_more = page.has_more;
        // ストアは昇順。サイズを超えたら古い方を次ページに残す。
        for record in page.messages.into_iter().rev() {
            let mut message = self.to_hist_message(session_id, record).await?;
            let mut len = serde_json::to_vec(&message)
                .map_err(|err| HistError::Internal(err.to_string()))?
                .len();
            // 1 件だけでも入らない場合は保存データを変更せず、明示したプレビューにする。
            if len.saturating_add(empty_page_bytes) > MAX_HIST_PAGE_JSON_BYTES {
                make_hist_preview(&mut message);
                len = serde_json::to_vec(&message)
                    .map_err(|err| HistError::Internal(err.to_string()))?
                    .len();
            }
            let extra = len + usize::from(!messages.is_empty());
            if bytes.saturating_add(extra) > MAX_HIST_PAGE_JSON_BYTES {
                if messages.is_empty() {
                    return Err(HistError::Internal(format!(
                        "履歴プレビュー seq={} がページ上限を超えています",
                        message.seq
                    )));
                }
                has_more = true;
                break;
            }
            bytes += extra;
            messages.push(message);
        }
        let oldest_seq = messages.last().map(|message| message.seq);
        Ok(HistLoadResponse {
            messages,
            oldest_seq,
            has_more,
        })
    }

    async fn to_hist_message(
        &self,
        session_id: &str,
        record: MessageRecord,
    ) -> Result<HistMessage, HistError> {
        // assistant の chat だけ parts[] を付与し、それ以外は null
        let parts = if record.role == HistRole::Assistant && record.kind == HistKind::Chat {
            let entries = self
                .store
                .list_parts(session_id.to_string(), record.seq)
                .await
                .map_err(map_store_err)?;
            Some(entries.into_iter().map(|e| e.part).collect())
        } else {
            None
        };

        Ok(HistMessage {
            seq: record.seq,
            role: record.role,
            kind: record.kind,
            content: record.content,
            harness: record.harness,
            model: record.model,
            effort: record.effort,
            status: record.status,
            exit_code: record.exit_code,
            output_bytes: record.output_bytes,
            output_truncated: record.output_truncated,
            created_at: format_epoch_ms_iso8601(record.created_at),
            parts,
        })
    }
}

/// プレビューは既存クライアントでも明示されるよう content と assistant の text part に通知する。
fn make_hist_preview(message: &mut HistMessage) {
    let content: String = message.content.chars().take(HIST_PREVIEW_CHARS).collect();
    message.content = format!("{HIST_PREVIEW_NOTICE}\n{content}");
    if let Some(parts) = &message.parts {
        let mut preview = String::new();
        let mut remaining = HIST_PREVIEW_CHARS;
        for part in parts {
            if let Part::Text { text } = part {
                let fragment: String = text.chars().take(remaining).collect();
                remaining -= fragment.chars().count();
                preview.push_str(&fragment);
                if remaining == 0 {
                    break;
                }
            }
        }
        message.parts = Some(vec![Part::Text {
            text: format!("{HIST_PREVIEW_NOTICE}\n{preview}"),
        }]);
    }
    // 任意長のメタデータもプレビューでは省く。
    message.model = None;
    message.effort = None;
}

fn map_store_err(err: StoreError) -> HistError {
    match err {
        StoreError::InvalidKey(msg) => HistError::InvalidParam(msg),
        StoreError::NotFound(msg) => HistError::NotFound(msg),
        other => HistError::Internal(other.to_string()),
    }
}

/// UTC epoch ミリ秒を ISO 8601 UTC 文字列（`YYYY-MM-DDTHH:MM:SSZ` / ミリ秒付き）へ変換する。
pub fn format_epoch_ms_iso8601(ms: u64) -> String {
    let secs = ms / 1000;
    let millis = ms % 1000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    // Howard Hinnant の civil_from_days 変換（1970-01-01 基準）
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }

    if millis == 0 {
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
    } else {
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use futures_util::{SinkExt, StreamExt};
    use remoru_protocol::conn::{ClientOs, ConnHello};
    use remoru_protocol::hist::{
        HistKind, HistLoad, HistLoadResponse, HistMore, HistRole, HistStatus,
    };
    use remoru_protocol::repo::RepoStatus;
    use remoru_protocol::{Envelope, ErrorCode, HarnessKind, PROTOCOL_VERSION, Part, ToolState};
    use tempfile::TempDir;
    use tokio::net::TcpListener;
    use tokio::time::timeout;
    use tokio_tungstenite::tungstenite::Message as ClientMessage;

    use crate::gateway::config::{GatewayConfig, WS_PATH};
    use crate::gateway::token::load_or_create_token;
    use crate::gateway::web::TestAssets;
    use crate::gateway::{GatewayState, router};
    use crate::session::build_dispatcher;
    use crate::store::handle::StoreHandle;
    use crate::store::model::{JOURNAL_RETENTION_MS, NewMessage, RepoRecord};

    use super::{DEFAULT_HIST_LOAD_LIMIT, HistError, HistService, format_epoch_ms_iso8601};

    type WsClient = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    async fn open_temp_store() -> (TempDir, std::path::PathBuf, StoreHandle) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("remoru.redb");
        let store = StoreHandle::open(&path).await.unwrap();
        (dir, path, store)
    }

    async fn reopen_store_with_retry(path: &Path) -> StoreHandle {
        // StoreHandle ドロップ後の専用書き込みスレッド終了を待つ
        let mut last_err = None;
        for _ in 0..50 {
            match StoreHandle::open(path).await {
                Ok(store) => return store,
                Err(err) => {
                    last_err = Some(err);
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }
        panic!("ストアの再オープンに失敗しました: {last_err:?}");
    }

    async fn seed_session(store: &StoreHandle, repo_id: &str, session_id: &str) {
        store
            .put_repo(
                repo_id.to_string(),
                RepoRecord {
                    name: "app".to_string(),
                    remote_url: "git@example.com:user/app.git".to_string(),
                    path: "/tmp/app".to_string(),
                    default_harness: HarnessKind::Pi,
                    clone_state: RepoStatus::Ready,
                    created_at: 1_700_000_000_000,
                },
            )
            .await
            .unwrap();
        store
            .create_worktree_with_session(
                repo_id.to_string(),
                "main".to_string(),
                session_id.to_string(),
                "/tmp/app".to_string(),
                1_700_000_000_000,
            )
            .await
            .unwrap();
    }

    fn chat_msg(role: HistRole, content: &str, status: HistStatus, created_at: u64) -> NewMessage {
        NewMessage {
            role,
            kind: HistKind::Chat,
            content: content.to_string(),
            harness: Some(HarnessKind::Pi),
            model: Some("gpt-5".to_string()),
            effort: Some("high".to_string()),
            status,
            exit_code: None,
            output_bytes: None,
            output_truncated: None,
            created_at,
        }
    }

    fn shell_msg(
        role: HistRole,
        cmd: &str,
        status: HistStatus,
        exit_code: Option<i64>,
        output_bytes: Option<u64>,
        output_truncated: Option<bool>,
        created_at: u64,
    ) -> NewMessage {
        NewMessage {
            role,
            kind: HistKind::Shell,
            content: cmd.to_string(),
            harness: None,
            model: None,
            effort: None,
            status,
            exit_code,
            output_bytes,
            output_truncated,
            created_at,
        }
    }

    async fn send_ws_req(
        ws: &mut WsClient,
        id: &str,
        kind: &str,
        data: serde_json::Value,
    ) -> Envelope {
        let env = Envelope {
            v: PROTOCOL_VERSION,
            id: id.to_string(),
            kind: kind.to_string(),
            r#ref: None,
            seq: None,
            data,
            error: None,
        };
        ws.send(ClientMessage::Text(
            serde_json::to_string(&env).unwrap().into(),
        ))
        .await
        .unwrap();

        loop {
            let frame = timeout(Duration::from_secs(5), ws.next())
                .await
                .expect("WS 応答待ちタイムアウト")
                .expect("WS ストリーム終了")
                .expect("WS 受信エラー");
            if let ClientMessage::Text(txt) = frame {
                let resp: Envelope = serde_json::from_str(&txt).unwrap();
                if resp.r#ref.as_deref() == Some(id) {
                    return resp;
                }
            }
        }
    }

    #[test]
    fn hist_formats_epoch_ms_as_iso8601_utc() {
        assert_eq!(format_epoch_ms_iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_epoch_ms_iso8601(1_700_000_000_000),
            "2023-11-14T22:13:20Z"
        );
        assert_eq!(
            format_epoch_ms_iso8601(1_767_225_600_000),
            "2026-01-01T00:00:00Z"
        );
        // うるう年 2024-02-29T12:34:56.789Z
        assert_eq!(
            format_epoch_ms_iso8601(1_709_210_096_789),
            "2024-02-29T12:34:56.789Z"
        );
    }

    #[tokio::test]
    async fn hist_load_returns_latest_500_newest_first_with_oldest_seq_and_has_more() {
        let (_dir, _path, store) = open_temp_store().await;
        seed_session(&store, "r1", "s1").await;

        // 空のセッションでは messages: [], oldestSeq: null, hasMore: false
        let svc = HistService::new(store.clone());
        let empty = svc
            .load(HistLoad {
                session_id: "s1".to_string(),
            })
            .await
            .unwrap();
        assert!(empty.messages.is_empty());
        assert_eq!(empty.oldest_seq, None);
        assert!(!empty.has_more);

        // 500 件ちょうどでは hasMore == false
        for i in 1..=500_u64 {
            store
                .append_message(
                    "r1".to_string(),
                    "s1".to_string(),
                    chat_msg(
                        HistRole::User,
                        &format!("msg-{i}"),
                        HistStatus::Complete,
                        1_700_000_000_000 + i * 1000,
                    ),
                )
                .await
                .unwrap();
        }
        let exact = svc
            .load(HistLoad {
                session_id: "s1".to_string(),
            })
            .await
            .unwrap();
        assert_eq!(exact.messages.len(), DEFAULT_HIST_LOAD_LIMIT);
        assert_eq!(exact.oldest_seq, Some(1));
        assert!(!exact.has_more);
        assert_eq!(exact.messages.first().unwrap().seq, 500);
        assert_eq!(exact.messages.last().unwrap().seq, 1);

        // 501 件以上（520 件）では直近 500 件（520..=21）を新しい順で返し hasMore == true
        for i in 501..=520_u64 {
            store
                .append_message(
                    "r1".to_string(),
                    "s1".to_string(),
                    chat_msg(
                        HistRole::User,
                        &format!("msg-{i}"),
                        HistStatus::Complete,
                        1_700_000_000_000 + i * 1000,
                    ),
                )
                .await
                .unwrap();
        }
        let page = svc
            .load(HistLoad {
                session_id: "s1".to_string(),
            })
            .await
            .unwrap();
        assert_eq!(page.messages.len(), 500);
        assert_eq!(page.oldest_seq, Some(21));
        assert!(page.has_more);
        assert_eq!(page.messages.first().unwrap().seq, 520);
        assert_eq!(page.messages.last().unwrap().seq, 21);
        for w in page.messages.windows(2) {
            assert!(w[0].seq > w[1].seq, "新しい順（seq 降順）であること");
        }
        // createdAt が ISO 8601 UTC 形式であること
        assert!(page.messages[0].created_at.ends_with('Z'));
        assert!(page.messages[0].created_at.contains('T'));
    }

    #[tokio::test]
    async fn hist_json_budget_paginates_without_losing_escaped_messages() {
        let (_dir, _path, store) = open_temp_store().await;
        seed_session(&store, "r1", "s1").await;
        // 各メッセージは JSON エスケープ後に約 3 MiB。
        let content = "\n".repeat(3 * 1024 * 1024 / 2);
        for _ in 0..5 {
            store
                .append_message(
                    "r1".into(),
                    "s1".into(),
                    chat_msg(HistRole::User, &content, HistStatus::Complete, 1),
                )
                .await
                .unwrap();
        }
        let svc = HistService::new(store);
        let mut page = svc
            .load(HistLoad {
                session_id: "s1".into(),
            })
            .await
            .unwrap();
        let mut seen = Vec::new();
        loop {
            assert!(serde_json::to_vec(&page).unwrap().len() <= super::MAX_HIST_PAGE_JSON_BYTES);
            assert_eq!(page.oldest_seq, page.messages.last().map(|m| m.seq));
            seen.extend(page.messages.iter().map(|m| m.seq));
            if !page.has_more {
                break;
            }
            page = svc
                .more(HistMore {
                    session_id: "s1".into(),
                    before_seq: page.oldest_seq.unwrap(),
                    limit: 500,
                })
                .await
                .unwrap();
        }
        assert_eq!(seen, vec![5, 4, 3, 2, 1]);
    }

    #[tokio::test]
    async fn hist_oversized_assistant_part_is_explicit_preview_without_skipping() {
        let (_dir, _path, store) = open_temp_store().await;
        seed_session(&store, "r1", "s1").await;
        store
            .append_message(
                "r1".into(),
                "s1".into(),
                chat_msg(HistRole::User, "older", HistStatus::Complete, 0),
            )
            .await
            .unwrap();
        let big = store
            .append_message(
                "r1".into(),
                "s1".into(),
                chat_msg(HistRole::Assistant, "", HistStatus::Complete, 1),
            )
            .await
            .unwrap();
        store
            .append_part(
                "s1".into(),
                big.seq,
                Part::Text {
                    text: "x".repeat(super::MAX_HIST_PAGE_JSON_BYTES),
                },
            )
            .await
            .unwrap();
        store
            .append_message(
                "r1".into(),
                "s1".into(),
                chat_msg(HistRole::User, "newer", HistStatus::Complete, 2),
            )
            .await
            .unwrap();
        let svc = HistService::new(store.clone());
        let first = svc
            .load(HistLoad {
                session_id: "s1".into(),
            })
            .await
            .unwrap();
        assert_eq!(
            first.messages.iter().map(|m| m.seq).collect::<Vec<_>>(),
            vec![3, 2, 1]
        );
        assert!(!first.has_more);
        assert_eq!(first.oldest_seq, Some(1));
        assert!(serde_json::to_vec(&first).unwrap().len() <= super::MAX_HIST_PAGE_JSON_BYTES);
        match &first.messages[1].parts.as_ref().unwrap()[0] {
            Part::Text { text } => assert!(text.contains(super::HIST_PREVIEW_NOTICE)),
            _ => panic!("プレビュー通知がありません"),
        }
        let more = svc
            .more(HistMore {
                session_id: "s1".into(),
                before_seq: 3,
                limit: 1,
            })
            .await
            .unwrap();
        assert_eq!(more.oldest_seq, Some(2));
        assert!(more.has_more);
        let parts = store.list_parts("s1".into(), big.seq).await.unwrap();
        assert_eq!(parts.len(), 1);
        assert!(
            matches!(&parts[0].part, Part::Text { text } if text.len() == super::MAX_HIST_PAGE_JSON_BYTES)
        );
    }

    #[tokio::test]
    async fn hist_oversized_user_content_is_previewed_and_retained() {
        let (_dir, _path, store) = open_temp_store().await;
        seed_session(&store, "r1", "s1").await;
        let content = "あ".repeat(super::MAX_HIST_PAGE_JSON_BYTES / 3 + 1);
        store
            .append_message(
                "r1".into(),
                "s1".into(),
                chat_msg(HistRole::User, &content, HistStatus::Complete, 1),
            )
            .await
            .unwrap();
        let svc = HistService::new(store.clone());
        let page = svc
            .load(HistLoad {
                session_id: "s1".into(),
            })
            .await
            .unwrap();
        assert_eq!(page.oldest_seq, Some(1));
        assert!(!page.has_more);
        assert!(
            page.messages[0]
                .content
                .contains(super::HIST_PREVIEW_NOTICE)
        );
        assert!(serde_json::to_vec(&page).unwrap().len() <= super::MAX_HIST_PAGE_JSON_BYTES);
        let stored = store.list_messages_latest("s1".into(), 1).await.unwrap();
        assert_eq!(stored.messages[0].content, content);
    }

    #[tokio::test]
    async fn hist_parts_attached_only_to_assistant_chat() {
        let (_dir, _path, store) = open_temp_store().await;
        seed_session(&store, "r1", "s1").await;

        let m_user_chat = store
            .append_message(
                "r1".to_string(),
                "s1".to_string(),
                chat_msg(
                    HistRole::User,
                    "hello",
                    HistStatus::Complete,
                    1_700_000_001_000,
                ),
            )
            .await
            .unwrap();
        let m_asst_chat = store
            .append_message(
                "r1".to_string(),
                "s1".to_string(),
                chat_msg(
                    HistRole::Assistant,
                    "",
                    HistStatus::Complete,
                    1_700_000_002_000,
                ),
            )
            .await
            .unwrap();
        let m_user_shell = store
            .append_message(
                "r1".to_string(),
                "s1".to_string(),
                shell_msg(
                    HistRole::User,
                    "ls -la",
                    HistStatus::Complete,
                    Some(0),
                    Some(256),
                    Some(false),
                    1_700_000_003_000,
                ),
            )
            .await
            .unwrap();
        let m_asst_shell = store
            .append_message(
                "r1".to_string(),
                "s1".to_string(),
                shell_msg(
                    HistRole::Assistant,
                    "output",
                    HistStatus::Complete,
                    Some(0),
                    Some(6),
                    Some(false),
                    1_700_000_004_000,
                ),
            )
            .await
            .unwrap();

        // 全メッセージに part を DB 上は紐づけてみても、assistant の chat だけ parts が付く
        let text_part = Part::Text {
            text: "応答本文".to_string(),
        };
        let tool_part = Part::Tool {
            tool_id: "t-1".to_string(),
            name: "read".to_string(),
            summary: "src/main.rs".to_string(),
            state: ToolState::Done,
        };
        let edit_part = Part::FileEdit {
            path: "src/main.rs".to_string(),
            added: 5,
            removed: 2,
        };
        store
            .append_part("s1".to_string(), m_asst_chat.seq, text_part.clone())
            .await
            .unwrap();
        store
            .append_part("s1".to_string(), m_asst_chat.seq, tool_part.clone())
            .await
            .unwrap();
        store
            .append_part("s1".to_string(), m_asst_chat.seq, edit_part.clone())
            .await
            .unwrap();
        // user chat / shell にも仮に part を書いても返らないこと
        store
            .append_part("s1".to_string(), m_user_chat.seq, text_part.clone())
            .await
            .unwrap();
        store
            .append_part("s1".to_string(), m_user_shell.seq, text_part.clone())
            .await
            .unwrap();
        store
            .append_part("s1".to_string(), m_asst_shell.seq, text_part.clone())
            .await
            .unwrap();

        let svc = HistService::new(store);
        let resp = svc
            .load(HistLoad {
                session_id: "s1".to_string(),
            })
            .await
            .unwrap();

        let by_seq = |seq: u64| resp.messages.iter().find(|m| m.seq == seq).unwrap();
        assert_eq!(by_seq(m_user_chat.seq).parts, None);
        assert_eq!(
            by_seq(m_asst_chat.seq).parts,
            Some(vec![text_part, tool_part, edit_part])
        );
        assert_eq!(by_seq(m_user_shell.seq).parts, None);
        assert_eq!(by_seq(m_user_shell.seq).output_truncated, Some(false));
        assert_eq!(by_seq(m_asst_shell.seq).parts, None);
    }

    #[tokio::test]
    async fn hist_more_paginates_before_seq_newest_first() {
        let (_dir, _path, store) = open_temp_store().await;
        seed_session(&store, "r1", "s1").await;

        for i in 1..=25_u64 {
            let role = if i % 2 == 1 {
                HistRole::User
            } else {
                HistRole::Assistant
            };
            let m = store
                .append_message(
                    "r1".to_string(),
                    "s1".to_string(),
                    chat_msg(
                        role,
                        &format!("m-{i}"),
                        HistStatus::Complete,
                        1_700_000_000_000 + i,
                    ),
                )
                .await
                .unwrap();
            if role == HistRole::Assistant {
                store
                    .append_part(
                        "s1".to_string(),
                        m.seq,
                        Part::Text {
                            text: format!("ans-{i}"),
                        },
                    )
                    .await
                    .unwrap();
            }
        }

        let svc = HistService::new(store);

        // beforeSeq=20, limit=5 -> 19, 18, 17, 16, 15（新しい順）
        let page1 = svc
            .more(HistMore {
                session_id: "s1".to_string(),
                before_seq: 20,
                limit: 5,
            })
            .await
            .unwrap();
        let seqs1: Vec<u64> = page1.messages.iter().map(|m| m.seq).collect();
        assert_eq!(seqs1, vec![19, 18, 17, 16, 15]);
        assert_eq!(page1.oldest_seq, Some(15));
        assert!(page1.has_more);
        // assistant メッセージに parts が付いている
        let m18 = page1.messages.iter().find(|m| m.seq == 18).unwrap();
        assert_eq!(
            m18.parts,
            Some(vec![Part::Text {
                text: "ans-18".to_string()
            }])
        );
        let m19 = page1.messages.iter().find(|m| m.seq == 19).unwrap();
        assert_eq!(m19.parts, None);

        // beforeSeq=15, limit=20 -> 14..=1（14 件）、hasMore == false
        let page2 = svc
            .more(HistMore {
                session_id: "s1".to_string(),
                before_seq: 15,
                limit: 20,
            })
            .await
            .unwrap();
        let seqs2: Vec<u64> = page2.messages.iter().map(|m| m.seq).collect();
        assert_eq!(seqs2, (1..=14).rev().collect::<Vec<_>>());
        assert_eq!(page2.oldest_seq, Some(1));
        assert!(!page2.has_more);
    }

    #[tokio::test]
    async fn hist_more_paginates_even_after_pruning_all_journal_entries() {
        let (_dir, _path, store) = open_temp_store().await;
        seed_session(&store, "r1", "s1").await;

        for i in 1..=15_u64 {
            store
                .append_message(
                    "r1".to_string(),
                    "s1".to_string(),
                    chat_msg(
                        HistRole::User,
                        &format!("m-{i}"),
                        HistStatus::Complete,
                        1_700_000_000_000 + i,
                    ),
                )
                .await
                .unwrap();
        }

        // ジャーナル（グローバル連番）を 1..=100 記録し、1..=50 を掃除して最古 seq=51 にする
        // （セッション内 seq の beforeSeq=10 よりジャーナル最古 seq の方が大きい別系列の状態）
        let base: u64 = 1_700_000_000_000;
        let day_ms: u64 = 24 * 60 * 60 * 1000;
        for i in 1..=100_u64 {
            let ts = if i <= 50 { base } else { base + 6 * day_ms };
            store
                .append_journal("chat.done".to_string(), serde_json::json!({ "n": i }), ts)
                .await
                .unwrap();
        }
        let pruned = store
            .prune_journal(base + JOURNAL_RETENTION_MS + 1)
            .await
            .unwrap();
        assert_eq!(pruned, 50);

        let svc = HistService::new(store.clone());

        // ジャーナル最古 (51) より小さい beforeSeq=10 でも履歴を遡れること
        let page1 = svc
            .more(HistMore {
                session_id: "s1".to_string(),
                before_seq: 10,
                limit: 5,
            })
            .await
            .unwrap();
        let seqs1: Vec<u64> = page1.messages.iter().map(|m| m.seq).collect();
        assert_eq!(seqs1, vec![9, 8, 7, 6, 5]);
        assert_eq!(page1.oldest_seq, Some(5));
        assert!(page1.has_more);

        // ジャーナルを全件掃除して空にしても履歴を遡れること
        let pruned_rest = store
            .prune_journal(base + 6 * day_ms + JOURNAL_RETENTION_MS + 1)
            .await
            .unwrap();
        assert_eq!(pruned_rest, 50);

        let page2 = svc
            .more(HistMore {
                session_id: "s1".to_string(),
                before_seq: 5,
                limit: 5,
            })
            .await
            .unwrap();
        let seqs2: Vec<u64> = page2.messages.iter().map(|m| m.seq).collect();
        assert_eq!(seqs2, vec![4, 3, 2, 1]);
        assert_eq!(page2.oldest_seq, Some(1));
        assert!(!page2.has_more);

        // 末端は空配列・oldestSeq=None・hasMore=false
        let tail = svc
            .more(HistMore {
                session_id: "s1".to_string(),
                before_seq: 1,
                limit: 5,
            })
            .await
            .unwrap();
        assert!(tail.messages.is_empty());
        assert_eq!(tail.oldest_seq, None);
        assert!(!tail.has_more);

        // 存在しないセッションは NOT_FOUND
        let not_found = svc
            .more(HistMore {
                session_id: "missing".to_string(),
                before_seq: 5,
                limit: 5,
            })
            .await
            .unwrap_err();
        assert!(matches!(not_found, HistError::NotFound(_)));
        assert_eq!(not_found.code(), ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn hist_load_500_messages_completes_within_2_seconds() {
        let (_dir, _path, store) = open_temp_store().await;
        seed_session(&store, "r1", "s1").await;

        for i in 1..=600_u64 {
            let role = if i % 2 == 1 {
                HistRole::User
            } else {
                HistRole::Assistant
            };
            let m = store
                .append_message(
                    "r1".to_string(),
                    "s1".to_string(),
                    chat_msg(
                        role,
                        &format!("msg-{i}"),
                        HistStatus::Complete,
                        1_700_000_000_000 + i,
                    ),
                )
                .await
                .unwrap();
            if role == HistRole::Assistant {
                store
                    .append_part(
                        "s1".to_string(),
                        m.seq,
                        Part::Text {
                            text: format!("assistant reply {i}"),
                        },
                    )
                    .await
                    .unwrap();
            }
        }

        let svc = HistService::new(store);
        // DB を開く時間は含めず、500 件の読み出しだけを計測する
        let start = Instant::now();
        let resp = svc
            .load(HistLoad {
                session_id: "s1".to_string(),
            })
            .await
            .unwrap();
        let elapsed = start.elapsed();

        assert_eq!(resp.messages.len(), 500);
        assert!(resp.has_more);
        assert_eq!(resp.oldest_seq, Some(101));
        assert!(
            elapsed < Duration::from_secs(2),
            "500 件の読み出しが 2 秒以内であること（実測: {elapsed:?}）"
        );
    }

    #[tokio::test]
    async fn hist_persists_across_store_reopen_and_recovers_running_messages() {
        let (_dir, path, store) = open_temp_store().await;
        seed_session(&store, "r1", "s1").await;

        let m1 = store
            .append_message(
                "r1".to_string(),
                "s1".to_string(),
                chat_msg(
                    HistRole::User,
                    "続けて",
                    HistStatus::Complete,
                    1_700_000_001_000,
                ),
            )
            .await
            .unwrap();
        let m2 = store
            .append_message(
                "r1".to_string(),
                "s1".to_string(),
                chat_msg(
                    HistRole::Assistant,
                    "",
                    HistStatus::Complete,
                    1_700_000_002_000,
                ),
            )
            .await
            .unwrap();
        store
            .append_part(
                "s1".to_string(),
                m2.seq,
                Part::Text {
                    text: "再開後も残る応答".to_string(),
                },
            )
            .await
            .unwrap();
        let m3_running = store
            .append_message(
                "r1".to_string(),
                "s1".to_string(),
                chat_msg(
                    HistRole::Assistant,
                    "",
                    HistStatus::Running,
                    1_700_000_003_000,
                ),
            )
            .await
            .unwrap();

        // 明示的な recover_running_messages() 呼び出しで running -> interrupted になること
        let svc_before = HistService::new(store.clone());
        let recovered = svc_before.recover_running_messages().await.unwrap();
        assert_eq!(recovered, 1);

        // 再び running メッセージを残してストアを閉じる（再起動を模擬）
        let m4_running = store
            .append_message(
                "r1".to_string(),
                "s1".to_string(),
                shell_msg(
                    HistRole::User,
                    "sleep 10",
                    HistStatus::Running,
                    None,
                    Some(0),
                    Some(false),
                    1_700_000_004_000,
                ),
            )
            .await
            .unwrap();
        drop(svc_before);
        drop(store);

        // 同じパスで開き直しても同じスレッドが読め、running は interrupted に直っている
        let reopened = reopen_store_with_retry(&path).await;
        let svc_after = HistService::new(reopened);
        let loaded = svc_after
            .load(HistLoad {
                session_id: "s1".to_string(),
            })
            .await
            .unwrap();

        let seqs: Vec<u64> = loaded.messages.iter().map(|m| m.seq).collect();
        assert_eq!(seqs, vec![m4_running.seq, m3_running.seq, m2.seq, m1.seq]);

        let by_seq = |seq: u64| loaded.messages.iter().find(|m| m.seq == seq).unwrap();
        assert_eq!(by_seq(m1.seq).content, "続けて");
        assert_eq!(
            by_seq(m2.seq).parts,
            Some(vec![Part::Text {
                text: "再開後も残る応答".to_string()
            }])
        );
        assert_eq!(by_seq(m3_running.seq).status, HistStatus::Interrupted);
        assert_eq!(by_seq(m4_running.seq).status, HistStatus::Interrupted);
    }

    #[tokio::test]
    async fn hist_dispatcher_roundtrip_over_websocket() {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path();
        let db_path = data_dir.join("remoru.redb");
        let store = StoreHandle::open(&db_path).await.unwrap();
        seed_session(&store, "r1", "s1").await;

        store
            .append_message(
                "r1".to_string(),
                "s1".to_string(),
                chat_msg(
                    HistRole::User,
                    "hi",
                    HistStatus::Complete,
                    1_700_000_001_000,
                ),
            )
            .await
            .unwrap();
        store
            .append_message(
                "r1".to_string(),
                "s1".to_string(),
                chat_msg(
                    HistRole::User,
                    "second",
                    HistStatus::Complete,
                    1_700_000_002_000,
                ),
            )
            .await
            .unwrap();

        let token = load_or_create_token(data_dir).unwrap();
        let (state, inbound_rx) =
            GatewayState::with_default_info(store.clone(), token.clone(), GatewayConfig::default());

        let dispatcher = build_dispatcher(store.clone(), state.sender());
        let dispatcher_handle = tokio::spawn(dispatcher.run(inbound_rx));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = router(state, Arc::new(TestAssets));
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let url = format!("ws://{addr}{WS_PATH}");
        let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();

        let hello_resp = send_ws_req(
            &mut ws,
            "c-1",
            "conn.hello",
            serde_json::to_value(ConnHello {
                token: token.as_str().to_string(),
                client_version: "0.1.0".to_string(),
                client_os: ClientOs::Linux,
                user_agent: None,
            })
            .unwrap(),
        )
        .await;
        assert_eq!(hello_resp.kind, "conn.welcome");

        let resp = send_ws_req(
            &mut ws,
            "c-2",
            "hist.load",
            serde_json::to_value(HistLoad {
                session_id: "s1".to_string(),
            })
            .unwrap(),
        )
        .await;
        assert_eq!(resp.error, None);
        let loaded: HistLoadResponse = serde_json::from_value(resp.data).unwrap();
        assert_eq!(loaded.messages.len(), 2);
        assert_eq!(loaded.messages[0].content, "second");
        assert_eq!(loaded.messages[1].content, "hi");

        // hist.more の往復確認
        let more_resp = send_ws_req(
            &mut ws,
            "c-3",
            "hist.more",
            serde_json::to_value(HistMore {
                session_id: "s1".to_string(),
                before_seq: 2,
                limit: 10,
            })
            .unwrap(),
        )
        .await;
        assert_eq!(more_resp.error, None);
        let more_loaded: HistLoadResponse = serde_json::from_value(more_resp.data).unwrap();
        assert_eq!(more_loaded.messages.len(), 1);
        assert_eq!(more_loaded.messages[0].seq, 1);

        // limit=0 は INVALID_PARAM
        let invalid_more = send_ws_req(
            &mut ws,
            "c-4",
            "hist.more",
            serde_json::to_value(HistMore {
                session_id: "s1".to_string(),
                before_seq: 2,
                limit: 0,
            })
            .unwrap(),
        )
        .await;
        assert_eq!(invalid_more.error.unwrap().code, ErrorCode::InvalidParam);

        // 存在しないセッションは NOT_FOUND
        let not_found = send_ws_req(
            &mut ws,
            "c-5",
            "hist.load",
            serde_json::to_value(HistLoad {
                session_id: "missing".to_string(),
            })
            .unwrap(),
        )
        .await;
        assert_eq!(not_found.error.unwrap().code, ErrorCode::NotFound);

        let _ = ws.close(None).await;
        dispatcher_handle.abort();
        server_handle.abort();
    }
}
