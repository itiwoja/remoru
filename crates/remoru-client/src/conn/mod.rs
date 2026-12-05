//! WebSocket 接続（docs/design/05_api.md「接続」、docs/design/03_architecture.md「配置 > exe」）。
//!
//! 接続タスクは tokio で動き、UI とは [`ConnCommand`] / [`ConnEvent`] のチャネルだけでやり取りする。

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use remoru_protocol::{Envelope, ErrorCode, conn::ConnWelcome};

/// 要求 ID（`c-<連番>`）の採番器。UI と接続タスクで共有し、hello / resync も同じ連番から振る。
/// UI が応答の `ref` と要求を対応させるため、ID は送る前に UI 側で決まる（決 1）。
#[derive(Debug, Clone, Default)]
pub struct IdGen(Arc<AtomicU64>);

impl IdGen {
    pub fn new() -> Self {
        Self::default()
    }

    /// 次の ID（`c-000001`、`c-000002` …）。どのスレッドから呼んでも重ならない。
    pub fn next(&self) -> String {
        let n = self.0.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        format!("c-{n:06}")
    }
}

/// UI → 接続タスク。
#[derive(Clone, PartialEq)]
pub enum ConnCommand {
    /// 接続先を変えてつなぐ（SCR-002 の接続ボタン・起動時の自動接続）。
    /// `generation` は UI が Connect のたびに 1 増やす世代。以降のイベントに付いて返り、
    /// UI は古い世代のイベントを捨てる
    Connect {
        address: String,
        token: String,
        generation: u64,
    },
    /// `SUPERSEDED` の後に「この端末で再接続」
    ReconnectHere,
    /// メッセージを送る。`id` は呼び出し側が [`IdGen`] から振ったもの（応答の `ref` になる）。
    /// 切断中は送らずに捨てる（下書きは UI が残す。応答待ちは UI が Closed などで失敗にする）
    Send {
        id: String,
        kind: String,
        data: serde_json::Value,
    },
    /// 接続を閉じて再接続もしない（タスクは生きて次の Connect を待つ）
    Disconnect,
    /// アプリ終了。どの状態からでも接続を閉じてタスクを終える（イベントの送信側も閉じる）
    Shutdown,
}

// トークンをログやエラー文に出さないため Debug は手書きで伏せる。
impl std::fmt::Debug for ConnCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connect {
                address,
                generation,
                ..
            } => f
                .debug_struct("Connect")
                .field("address", address)
                .field("token", &"***")
                .field("generation", generation)
                .finish(),
            Self::ReconnectHere => f.write_str("ReconnectHere"),
            Self::Send { id, kind, data } => f
                .debug_struct("Send")
                .field("id", id)
                .field("kind", kind)
                .field("data", &format_args!("<{} bytes>", data.to_string().len()))
                .finish(),
            Self::Disconnect => f.write_str("Disconnect"),
            Self::Shutdown => f.write_str("Shutdown"),
        }
    }
}

/// 接続タスク → UI のイベントに世代を付けた包み。
/// `generation` は直近に受けた `Connect` の値（`ReconnectHere`・自動再接続は同じ世代のまま）。
#[derive(Debug, Clone, PartialEq)]
pub struct ConnEnvelope {
    pub generation: u64,
    pub event: ConnEvent,
}

/// 接続タスク → UI。
#[derive(Debug, Clone, PartialEq)]
pub enum ConnEvent {
    /// 接続先 URL が切り替わった（直後の `Connecting` より前に出す）
    TargetChanged,
    /// 接続を試し始めた（初回・再接続とも）
    Connecting { reconnect: bool },
    /// `conn.welcome` を受けた
    Welcome {
        welcome: ConnWelcome,
        reconnect: bool,
    },
    /// `conn.deny`
    Denied(ErrorCode),
    /// 接続が切れた（再接続を予約した）
    Closed,
    /// 明示的な `Disconnect` により停止した（自動再接続しない）
    Stopped,
    /// `conn.resync` が `SEQ_TOO_OLD` で返った（一覧と履歴を取り直す）
    SeqTooOld { last_seq: u64 },
    /// `conn.resync` の完了
    ResyncDone { last_seq: u64 },
    /// それ以外のメッセージ
    Message(Envelope),
}

pub mod task;
pub mod url;

#[cfg(test)]
mod tests {
    use super::ConnCommand;

    #[test]
    fn conn_command_debug_redacts_token() {
        let cmd = ConnCommand::Connect {
            address: "dev-01:4649".to_string(),
            token: "super-secret-token-xyz".to_string(),
            generation: 1,
        };
        let rendered = format!("{cmd:?}");
        assert!(
            !rendered.contains("super-secret-token-xyz"),
            "トークンが Debug 出力に含まれてしまった: {rendered}"
        );
        assert!(rendered.contains("***"), "伏せ字が無い: {rendered}");
        assert!(
            rendered.contains("dev-01:4649"),
            "アドレスが出力に含まれない: {rendered}"
        );
    }
}
