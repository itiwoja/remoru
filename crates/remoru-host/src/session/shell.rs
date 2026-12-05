//! `shell.*` メッセージのディスパッチャハンドラ。

#[path = "../shell.rs"]
mod runner;

use std::time::Duration;

use async_trait::async_trait;
use remoru_protocol::conn::ActiveRun;
use remoru_protocol::{Envelope, ErrorCode};

use super::{DispatchContext, MessageHandler, RunControl};
use runner::ShellRunner;

/// `shell.exec` / `shell.abort` を扱うハンドラ。
pub struct ShellHandler {
    runner: ShellRunner,
}

impl ShellHandler {
    pub fn new() -> Self {
        Self {
            runner: ShellRunner::new(),
        }
    }

    pub fn active_runs(&self) -> Vec<ActiveRun> {
        self.runner.active_runs()
    }

    #[cfg(test)]
    pub(crate) fn set_before_register_hook(
        &self,
        reached: std::sync::Arc<tokio::sync::Notify>,
        release: std::sync::Arc<tokio::sync::Notify>,
    ) {
        self.runner.set_before_register_hook(reached, release);
    }
}

#[async_trait]
impl RunControl for ShellHandler {
    async fn abort_and_wait(&self, session_ids: &[String], timeout: Duration) -> bool {
        self.runner
            .abort_sessions_and_wait(session_ids, timeout)
            .await
    }
}

#[async_trait]
impl MessageHandler for ShellHandler {
    async fn handle(&self, ctx: &DispatchContext, envelope: Envelope) {
        match envelope.kind.as_str() {
            "shell.exec" => self.runner.handle_exec(ctx, envelope).await,
            "shell.abort" => self.runner.handle_abort(ctx, envelope).await,
            "shell.output" => self.runner.handle_output(ctx, envelope).await,
            other => {
                ctx.reply_error(
                    &envelope,
                    ErrorCode::InvalidParam,
                    format!("未対応のメッセージ種別です: {other}"),
                    None,
                )
                .await;
            }
        }
    }
}
