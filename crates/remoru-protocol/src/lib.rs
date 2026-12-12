//! ホストとクライアントの間でやり取りする WebSocket のメッセージ型。
//! 仕様は docs/design/05_api.md。型の正は Go の internal/protocol に移った（#77）。
//! ここを変えるときは Go 側も同じに直す。この crate は #84 で外す。

//! メッセージの data はドメインごとのモジュールで定義する。
pub mod chat;
pub mod conn;
pub mod file;
pub mod hist;
pub mod part;
pub mod repo;

pub use part::{Part, ToolState};

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// プロトコルの版。エンベロープの `v`。
pub const PROTOCOL_VERSION: u32 = 1;

/// すべてのメッセージを包むエンベロープ。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct Envelope {
    pub v: u32,
    /// 送る側が振る ID。`c-` / `h-` ＋連番
    pub id: String,
    /// `ドメイン.動詞`
    #[serde(rename = "type")]
    pub kind: String,
    /// 応答なら元のリクエストの `id`
    #[serde(default)]
    pub r#ref: Option<String>,
    /// ジャーナルに残すイベントにだけ付く通し番号
    #[serde(default)]
    #[ts(type = "number | null")]
    pub seq: Option<u64>,
    #[serde(default)]
    #[ts(type = "unknown")]
    pub data: serde_json::Value,
    #[serde(default)]
    pub error: Option<ErrorBody>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default)]
    pub details: Option<ErrorDetails>,
}

/// `FILE_CONFLICT` の `details`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct FileConflictDetails {
    pub current_rev: String,
    pub current_content: String,
}

/// `SESSION_EXISTS` の `details`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct SessionExistsDetails {
    pub session_id: String,
}

/// `CLONE_FAILED` の `details`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct CloneFailedDetails {
    pub reason: String,
}

/// エラーコードごとの `details` の形。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(untagged)]
#[ts(export, export_to = "protocol.gen.ts")]
pub enum ErrorDetails {
    FileConflict(FileConflictDetails),
    SessionExists(SessionExistsDetails),
    CloneFailed(CloneFailedDetails),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[ts(export, export_to = "protocol.gen.ts")]
pub enum ErrorCode {
    AuthFailed,
    ProtocolVersionMismatch,
    Superseded,
    InvalidParam,
    NotFound,
    CloneFailed,
    HarnessNotSignedIn,
    HarnessUnavailable,
    FileConflict,
    SessionExists,
    SeqTooOld,
    Internal,
}

/// ハーネスの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "kebab-case")]
#[ts(export, export_to = "protocol.gen.ts")]
pub enum HarnessKind {
    #[default]
    Pi,
    Opencode,
    ClaudeCode,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_roundtrip_matches_spec() {
        let raw = r#"{ "v": 1, "id": "c-000042", "type": "chat.send", "ref": null, "seq": null, "data": {}, "error": null }"#;
        let env: Envelope = serde_json::from_str(raw).unwrap();
        assert_eq!(env.kind, "chat.send");
        let back = serde_json::to_value(&env).unwrap();
        assert_eq!(back["type"], "chat.send");
    }

    #[test]
    fn harness_names() {
        assert_eq!(
            serde_json::to_string(&HarnessKind::ClaudeCode).unwrap(),
            r#""claude-code""#
        );
        assert_eq!(HarnessKind::default(), HarnessKind::Pi);
    }

    #[test]
    fn error_code_names() {
        assert_eq!(
            serde_json::to_string(&ErrorCode::SeqTooOld).unwrap(),
            r#""SEQ_TOO_OLD""#
        );
    }
}
