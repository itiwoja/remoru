//! docs/design/05_api.md「接続」のメッセージの data。
//!
//! `conn.deny` は data を持たずエラーだけを送るので、型は無い。
//! `conn.resync.event` は抜けていたイベントを元の `type`・`seq` のままエンベロープごと
//! 送るので、これも個別の data 型は無い。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// `conn.hello` の `clientOs`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub enum ClientOs {
    Windows,
    Linux,
    Web,
}

/// `conn.hello` の data。接続して 10 秒以内に最初に送る。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct ConnHello {
    pub token: String,
    pub client_version: String,
    pub client_os: ClientOs,
    /// Web のときだけ。任意
    #[serde(default)]
    pub user_agent: Option<String>,
}

/// 実行の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub enum RunKind {
    Chat,
    Shell,
}

/// `conn.welcome` の `activeRuns[]` の1件。切断中も動いている実行。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct ActiveRun {
    pub run_id: String,
    pub session_id: String,
    pub kind: RunKind,
}

/// `conn.welcome` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct ConnWelcome {
    pub host_version: String,
    #[ts(type = "number")]
    pub current_seq: u64,
    /// 使えるハーネス
    pub capabilities: Vec<crate::HarnessKind>,
    pub active_runs: Vec<ActiveRun>,
}

/// `host.status` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct HostStatus {
    /// 稼働時間（秒）
    #[ts(type = "number")]
    pub uptime_sec: u64,
    /// 実行中の数
    #[ts(type = "number")]
    pub active_runs: u64,
    /// 接続中のクライアントの台数
    #[ts(type = "number")]
    pub clients: u64,
}

/// `conn.resync` の data。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "protocol.gen.ts")]
pub struct ConnResync {
    #[ts(type = "number")]
    pub last_seq: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conn_hello_roundtrip() {
        let v = serde_json::json!({ "token": "t", "clientVersion": "1.0.0", "clientOs": "web", "userAgent": "Mozilla/5.0" });
        let m: ConnHello = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);

        let v = serde_json::json!({ "token": "t", "clientVersion": "0.1.0", "clientOs": "windows", "userAgent": null });
        let m: ConnHello = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }

    #[test]
    fn conn_welcome_roundtrip() {
        let v = serde_json::json!({
            "hostVersion": "0.1.0",
            "currentSeq": 42,
            "capabilities": ["pi", "claude-code"],
            "activeRuns": [
                { "runId": "r-1", "sessionId": "s-1", "kind": "chat" },
                { "runId": "r-2", "sessionId": "s-1", "kind": "shell" }
            ]
        });
        let m: ConnWelcome = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }

    #[test]
    fn host_status_roundtrip() {
        let v = serde_json::json!({ "uptimeSec": 3600, "activeRuns": 2, "clients": 1 });
        let m: HostStatus = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }

    #[test]
    fn conn_resync_roundtrip() {
        let v = serde_json::json!({ "lastSeq": 41 });
        let m: ConnResync = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
    }
}
