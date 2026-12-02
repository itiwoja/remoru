//! docs/design/05_api.md「ファイル・履歴」の履歴系メッセージの data。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// メッセージの送り手。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub enum HistRole {
    User,
    Assistant,
}

/// メッセージの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub enum HistKind {
    Chat,
    Shell,
}

/// メッセージの実行状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub enum HistStatus {
    Running,
    Complete,
    Interrupted,
    Failed,
}

/// 履歴のメッセージ1件。`parts` は assistant の chat だけ付き、それ以外は null。
/// `created_at` は ISO 8601 UTC の文字列。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct HistMessage {
    #[ts(type = "number")]
    pub seq: u64,
    pub role: HistRole,
    pub kind: HistKind,
    pub content: String,
    #[serde(default)]
    pub harness: Option<crate::HarnessKind>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    pub status: HistStatus,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub exit_code: Option<i64>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub output_bytes: Option<u64>,
    #[serde(default)]
    #[ts(type = "boolean | null")]
    pub output_truncated: Option<bool>,
    pub created_at: String,
    #[serde(default)]
    pub parts: Option<Vec<crate::part::Part>>,
}

/// `hist.load` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct HistLoad {
    pub session_id: String,
}

/// `hist.load` と `hist.more` の両方の応答。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct HistLoadResponse {
    pub messages: Vec<HistMessage>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub oldest_seq: Option<u64>,
    pub has_more: bool,
}

/// `hist.more` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct HistMore {
    pub session_id: String,
    #[ts(type = "number")]
    pub before_seq: u64,
    #[ts(type = "number")]
    pub limit: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::part::Part;

    #[test]
    fn hist_message_assistant_chat_with_parts() {
        let v = serde_json::json!({
            "seq": 1,
            "role": "assistant",
            "kind": "chat",
            "content": "こんにちは",
            "harness": "pi",
            "model": "gpt-5",
            "effort": "high",
            "status": "complete",
            "exitCode": null,
            "outputBytes": null,
            "outputTruncated": null,
            "createdAt": "2026-01-01T00:00:00Z",
            "parts": [ { "kind": "text", "text": "こんにちは" } ]
        });
        let m: HistMessage = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }

    #[test]
    fn hist_message_user_shell_without_parts() {
        let v = serde_json::json!({
            "seq": 2,
            "role": "user",
            "kind": "shell",
            "content": "ls",
            "harness": null,
            "model": null,
            "effort": null,
            "status": "failed",
            "exitCode": 1,
            "outputBytes": 128,
            "outputTruncated": false,
            "createdAt": "2026-01-01T00:00:01Z",
            "parts": null
        });
        let m: HistMessage = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(m.parts, None);
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }

    #[test]
    fn hist_load_response_roundtrip() {
        let v = serde_json::json!({ "messages": [], "oldestSeq": null, "hasMore": false });
        let m: HistLoadResponse = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }

    #[test]
    fn hist_more_roundtrip() {
        let v = serde_json::json!({ "sessionId": "s-1", "beforeSeq": 10, "limit": 50 });
        let m: HistMore = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }

    #[test]
    fn parts_use_part_type() {
        let p = Part::Text {
            text: "あ".to_string(),
        };
        let m = HistMessage {
            seq: 1,
            role: HistRole::Assistant,
            kind: HistKind::Chat,
            content: "あ".to_string(),
            harness: None,
            model: None,
            effort: None,
            status: HistStatus::Complete,
            exit_code: None,
            output_bytes: None,
            output_truncated: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            parts: Some(vec![p]),
        };
        let v = serde_json::to_value(&m).unwrap();
        let back: HistMessage = serde_json::from_value(v).unwrap();
        assert_eq!(back, m);
    }
}
