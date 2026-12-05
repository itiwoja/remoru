//! docs/design/05_api.md「AI・チャット・シェル」のメッセージの data。

use crate::part::Part;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// `ai.models` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct AiModels {
    pub harness: crate::HarnessKind,
}

/// `ai.models` の応答に入るモデル1件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct AiModel {
    pub id: String,
    /// ハーネスの段階名そのまま。対応しなければ空
    pub efforts: Vec<String>,
    #[serde(default)]
    pub default_effort: Option<String>,
}

/// `ai.models` の応答の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct AiModelsResponse {
    pub models: Vec<AiModel>,
}

/// `ai.signin.begin` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct AiSigninBegin {
    pub harness: crate::HarnessKind,
    /// Pi のときだけ。`anthropic`・`opencode-go` など
    #[serde(default)]
    pub provider: Option<String>,
}

/// `ai.signin.begin` の応答の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct AiSigninBeginResponse {
    pub auth_url: String,
    /// デバイスコード方式のときだけ
    #[serde(default)]
    pub user_code: Option<String>,
    #[ts(type = "number")]
    pub expires_in: u64,
}

/// `ai.signin.token` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct AiSigninToken {
    pub harness: crate::HarnessKind,
    #[serde(default)]
    pub provider: Option<String>,
    /// API キーかトークン。ホストが各 CLI の保存先に登録する
    pub token: String,
}

/// `ai.signin.status` の `statuses[]` の1件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct HarnessStatus {
    pub harness: crate::HarnessKind,
    #[serde(default)]
    pub provider: Option<String>,
    pub signed_in: bool,
}

/// `ai.signin.status` の data（`ai.signin.token` の応答と状態変化時の配信も同じ形）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct AiSigninStatusResponse {
    pub statuses: Vec<HarnessStatus>,
}

/// `chat.send` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct ChatSend {
    pub session_id: String,
    pub harness: crate::HarnessKind,
    pub model: String,
    /// ハーネスが対応しなければ null
    #[serde(default)]
    pub effort: Option<String>,
    pub text: String,
    /// 指定するとその `seq` 以降の履歴を消してハーネス会話を初期化してから送り直す
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number | null")]
    pub rewind_from_seq: Option<u64>,
}

/// `chat.send` の応答の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct ChatSendResponse {
    pub run_id: String,
    /// このハーネスがこのスレッドで初めて使われ、それまでの会話を知らないとき true
    pub harness_context_fresh: bool,
}

/// `chat.chunk` の data。`part` は 04 のパートと同じ形。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct ChatChunk {
    pub session_id: String,
    pub run_id: String,
    pub part: Part,
}

/// `chat.done` の `status`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub enum ChatStatus {
    Completed,
    Aborted,
    Failed,
}

/// `chat.done` の `usage`。トークン数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct Usage {
    #[ts(type = "number")]
    pub input: u64,
    #[ts(type = "number")]
    pub output: u64,
}

/// `chat.done` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct ChatDone {
    pub session_id: String,
    pub run_id: String,
    pub status: ChatStatus,
    #[serde(default)]
    pub error: Option<crate::ErrorBody>,
    /// 取れなければ null
    #[serde(default)]
    pub usage: Option<Usage>,
    /// 再同期のために貯めた `chat.chunk` を上限で省いたとき true
    pub truncated: bool,
}

/// `chat.abort` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct ChatAbort {
    pub run_id: String,
}

/// `shell.exec` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct ShellExec {
    pub session_id: String,
    pub command: String,
}

/// `shell.exec` の応答の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct ShellExecResponse {
    pub run_id: String,
}

/// `shell.chunk` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct ShellChunk {
    pub session_id: String,
    pub run_id: String,
    pub data: String,
}

/// `shell.exit` の `status`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub enum ShellExitStatus {
    Exited,
    Aborted,
}

/// `shell.exit` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct ShellExit {
    pub session_id: String,
    pub run_id: String,
    pub status: ShellExitStatus,
    /// aborted のときは null
    #[serde(default)]
    #[ts(type = "number | null")]
    pub exit_code: Option<i64>,
    pub truncated: bool,
}

/// `shell.output`: 完了済みシェルの保存出力をバイト offset から読む。
/// 最初は 0、以降は応答の nextOffset を使用する。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct ShellOutput {
    pub session_id: String,
    #[ts(type = "number")]
    pub seq: u64,
    #[ts(type = "number")]
    pub offset: u64,
}

/// 出力は不正な UTF-8 を置換文字で表示する。nextOffset は元のバイト単位。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct ShellOutputResponse {
    pub data: String,
    #[ts(type = "number | null")]
    pub next_offset: Option<u64>,
}

/// `shell.abort` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct ShellAbort {
    pub run_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_send_roundtrip() {
        let v = serde_json::json!({ "sessionId": "s-1", "harness": "pi", "model": "m-1", "effort": null, "text": "やること" });
        let m: ChatSend = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }

    #[test]
    fn chat_send_rewind_roundtrip_and_ts_export() {
        // rewindFromSeq 指定時の往復
        let v = serde_json::json!({
            "sessionId": "s-1",
            "harness": "pi",
            "model": "m-1",
            "effort": "high",
            "text": "修正した発言",
            "rewindFromSeq": 3
        });
        let m: ChatSend = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(m.rewind_from_seq, Some(3));
        assert_eq!(serde_json::to_value(&m).unwrap(), v);

        // rewindFromSeq が null または省略時は None になり、シリアライズ時は省略される
        let v_null = serde_json::json!({
            "sessionId": "s-1",
            "harness": "pi",
            "model": "m-1",
            "effort": null,
            "text": "通常発言",
            "rewindFromSeq": null
        });
        let m_null: ChatSend = serde_json::from_value(v_null).unwrap();
        assert_eq!(m_null.rewind_from_seq, None);
        let ser_null = serde_json::to_value(&m_null).unwrap();
        assert!(ser_null.get("rewindFromSeq").is_none());

        // TS 型定義に rewindFromSeq が含まれる
        let ts_decl = ChatSend::decl(&ts_rs::Config::default());
        assert!(
            ts_decl.contains("rewindFromSeq"),
            "ChatSend の TS 定義に rewindFromSeq が含まれるべき: {ts_decl}"
        );
    }

    #[test]
    fn chat_chunk_roundtrip() {
        let v = serde_json::json!({
            "sessionId": "s-1", "runId": "r-1",
            "part": { "kind": "tool", "toolId": "t-1", "name": "read", "summary": "src/main.rs", "state": "running" }
        });
        let m: ChatChunk = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }

    #[test]
    fn chat_done_roundtrip() {
        let v = serde_json::json!({ "sessionId": "s-1", "runId": "r-1", "status": "failed", "error": null, "usage": null, "truncated": false });
        let m: ChatDone = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);

        let v = serde_json::json!({
            "sessionId": "s-1", "runId": "r-1", "status": "completed",
            "error": { "code": "INTERNAL", "message": "内部エラー", "details": null },
            "usage": { "input": 100, "output": 20 },
            "truncated": true
        });
        let m: ChatDone = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }

    #[test]
    fn shell_exit_roundtrip() {
        let v = serde_json::json!({ "sessionId": "s-1", "runId": "r-1", "status": "exited", "exitCode": 0, "truncated": false });
        let m: ShellExit = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);

        let v = serde_json::json!({ "sessionId": "s-1", "runId": "r-1", "status": "aborted", "exitCode": null, "truncated": true });
        let m: ShellExit = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }

    #[test]
    fn ai_signin_begin_response_roundtrip() {
        let v = serde_json::json!({ "authUrl": "https://example.com/auth", "userCode": "ABCD-EFGH", "expiresIn": 600 });
        let m: AiSigninBeginResponse = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }

    #[test]
    fn harness_status_roundtrip() {
        let v =
            serde_json::json!({ "harness": "claude-code", "provider": null, "signedIn": false });
        let m: HarnessStatus = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }
}
