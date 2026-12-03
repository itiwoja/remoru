//! AI コーディングの実行系（Pi / OpenCode / Claude Code）を共通に扱うハーネス層。
//! 仕様は docs/design/03_architecture.md「ハーネス共通」と 05_api.md の `ai.*`・`chat.*`。

pub mod claude_code;
pub mod io;
pub mod opencode;
pub mod pi;
pub mod process;
pub mod registry;

use std::path::PathBuf;

use async_trait::async_trait;
use remoru_protocol::{
    ErrorBody, ErrorCode, HarnessKind, Part,
    chat::{AiModel, ChatStatus, HarnessStatus, Usage},
};
use tokio::sync::{mpsc, watch};

/// AI コーディング実行系の共通トレイト。
///
/// `Box<dyn Harness>` や `Arc<dyn Harness>` として動的に扱える。
#[async_trait]
pub trait Harness: Send + Sync {
    /// このハーネスの種類。
    fn kind(&self) -> HarnessKind;

    /// 利用可能なモデルと effort 段階の一覧を返す。
    #[cfg_attr(not(test), allow(dead_code))] // #16 (ai.models) から呼ぶ
    async fn models(&self) -> Result<Vec<AiModel>, HarnessError>;

    /// サインイン状態を返す（Pi はプロバイダごとに 1 件ずつ）。
    async fn signin_status(&self) -> Result<Vec<HarnessStatus>, HarnessError>;

    /// プロンプトの実行を開始し、イベントストリームと中断ハンドルを返す。
    async fn start(&self, req: RunRequest) -> Result<Run, HarnessError>;
}

/// ハーネスへの 1 回の実行依頼。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRequest {
    /// 実行時の作業ディレクトリ（ワークツリーのパス）
    pub cwd: PathBuf,
    /// 使用するモデル ID（`models()` が返した `id`）
    pub model: String,
    /// effort の段階名（ハーネスが対応しない・省略時は `None`）
    pub effort: Option<String>,
    /// ユーザーの入力本文
    pub text: String,
    /// 続きから再開するときのハーネス固有の会話 ID（初回は `None`）
    pub session_id: Option<String>,
}

/// 実行中にハーネスから届くイベント。
#[derive(Debug, Clone, PartialEq)]
pub enum RunEvent {
    /// ハーネス側の会話 ID が分かった（`sess` の `harness_sessions` に保存する）
    SessionId(String),
    /// 本文の差分・ツールの作業行・ファイル編集のパート
    Part(Part),
    /// 実行の終了。正常・異常・中断のいずれでも必ず最後に 1 回だけ送る
    Done(RunDone),
}

/// 実行終了時の結果。
#[derive(Debug, Clone, PartialEq)]
pub struct RunDone {
    pub status: ChatStatus,
    /// 失敗時のエラー詳細（成功・中断時は `None`）
    pub error: Option<ErrorBody>,
    /// トークン使用量（取れなければ `None`）
    pub usage: Option<Usage>,
}

impl RunDone {
    /// 正常完了の結果を作る。
    pub fn completed(usage: Option<Usage>) -> Self {
        Self {
            status: ChatStatus::Completed,
            error: None,
            usage,
        }
    }

    /// 中断の結果を作る。
    pub fn aborted(usage: Option<Usage>) -> Self {
        Self {
            status: ChatStatus::Aborted,
            error: None,
            usage,
        }
    }

    /// 失敗の結果を作る。
    pub fn failed(code: ErrorCode, message: impl Into<String>, usage: Option<Usage>) -> Self {
        Self {
            status: ChatStatus::Failed,
            error: Some(ErrorBody {
                code,
                message: message.into(),
                details: None,
            }),
            usage,
        }
    }
}

/// 実行を中断するためのハンドル。複数回呼んでも安全（2 回目以降は何もしない）。
#[derive(Debug, Clone)]
pub struct AbortHandle {
    tx: watch::Sender<bool>,
}

impl AbortHandle {
    /// 実行の中断を要求する。
    pub fn abort(&self) {
        let _ = self.tx.send(true);
    }

    /// すでに中断が要求されているか返す。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_aborted(&self) -> bool {
        *self.tx.borrow()
    }
}

/// ハーネス実装側が中断要求を待ち受けるための受信側。
#[derive(Debug, Clone)]
pub struct AbortSignal {
    rx: watch::Receiver<bool>,
}

impl AbortSignal {
    /// すでに中断が要求されているか返す。
    pub fn is_aborted(&self) -> bool {
        *self.rx.borrow()
    }

    /// 中断が要求されるまで待機する。
    ///
    /// すべての [`AbortHandle`] が破棄された場合は戻らず待機し続ける（呼び出し側が
    /// ハンドルを落としただけで勝手に中断扱いにならないようにするため）。
    pub async fn cancelled(&mut self) {
        if *self.rx.borrow_and_update() {
            return;
        }
        while self.rx.changed().await.is_ok() {
            if *self.rx.borrow_and_update() {
                return;
            }
        }
        std::future::pending::<()>().await;
    }
}

/// 中断の送信側（[`AbortHandle`]）と受信側（[`AbortSignal`]）の組を作る。
pub fn abort_channel() -> (AbortHandle, AbortSignal) {
    let (tx, rx) = watch::channel(false);
    (AbortHandle { tx }, AbortSignal { rx })
}

/// 進行中の 1 回の実行。イベントの受信側と中断ハンドルを持つ。
pub struct Run {
    pub events: mpsc::Receiver<RunEvent>,
    pub abort: AbortHandle,
}

impl Run {
    /// イベント受信側と中断ハンドルから [`Run`] を組み立てる。
    pub fn new(events: mpsc::Receiver<RunEvent>, abort: AbortHandle) -> Self {
        Self { events, abort }
    }

    /// 実行を中断する。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn abort(&self) {
        self.abort.abort();
    }

    /// イベント受信側と中断ハンドルに分解する。
    pub fn into_parts(self) -> (mpsc::Receiver<RunEvent>, AbortHandle) {
        (self.events, self.abort)
    }
}

/// ハーネス操作で起きるエラー。
#[derive(Debug, thiserror::Error)]
pub enum HarnessError {
    /// ハーネスの CLI が PATH または指定パスに見つからない
    #[error("ハーネスの CLI（{command}）が見つかりません")]
    CliNotFound { command: String },

    /// サインインしていないため実行できない
    #[cfg_attr(not(test), allow(dead_code))]
    #[error("ハーネスにサインインしていません: {0}")]
    NotSignedIn(String),

    /// 子プロセスの起動に失敗した
    #[error("ハーネスの起動に失敗しました: {0}")]
    SpawnFailed(#[source] std::io::Error),

    /// 子プロセスや通信の入出力に失敗した
    #[error("ハーネスとの入出力に失敗しました: {0}")]
    Io(#[source] std::io::Error),

    /// プロトコルに沿わない応答・イベントを受け取った
    #[error("ハーネスからの応答を解釈できませんでした: {0}")]
    Protocol(String),

    /// ハーネス側のコマンドや実行がエラーを返した
    #[error("ハーネスがエラーを返しました: {0}")]
    CommandFailed(String),
}

impl HarnessError {
    /// プロトコルの [`ErrorCode`] に対応づける。
    pub fn error_code(&self) -> ErrorCode {
        match self {
            Self::CliNotFound { .. }
            | Self::SpawnFailed(_)
            | Self::Io(_)
            | Self::Protocol(_)
            | Self::CommandFailed(_) => ErrorCode::HarnessUnavailable,
            Self::NotSignedIn(_) => ErrorCode::HarnessNotSignedIn,
        }
    }

    /// プロトコルの [`ErrorBody`] に変換する。
    pub fn to_error_body(&self) -> ErrorBody {
        ErrorBody {
            code: self.error_code(),
            message: self.to_string(),
            details: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_code_mapping() {
        let cli_err = HarnessError::CliNotFound {
            command: "pi".to_string(),
        };
        assert_eq!(cli_err.error_code(), ErrorCode::HarnessUnavailable);
        assert_eq!(cli_err.to_error_body().code, ErrorCode::HarnessUnavailable);

        let auth_err = HarnessError::NotSignedIn("未ログイン".to_string());
        assert_eq!(auth_err.error_code(), ErrorCode::HarnessNotSignedIn);
    }

    #[test]
    fn harness_trait_is_dyn_compatible() {
        fn _assert_dyn(_: Box<dyn Harness>, _: std::sync::Arc<dyn Harness>) {}
    }

    #[tokio::test]
    async fn abort_channel_is_idempotent() {
        let (handle, mut signal) = abort_channel();
        assert!(!handle.is_aborted());
        assert!(!signal.is_aborted());

        handle.abort();
        handle.abort();
        assert!(handle.is_aborted());
        assert!(signal.is_aborted());

        // すでに中断済みでも即座に戻る
        tokio::time::timeout(std::time::Duration::from_millis(50), signal.cancelled())
            .await
            .expect("中断済みシグナルは即座に完了するはず");
    }
}
