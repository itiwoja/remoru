//! 入力欄（SCR-005）の状態。**U4 が埋める**。
//! 担当ファイル：このファイル・`models.rs`・`view/composer.rs`・`wire/composer.rs`・
//! `ui/composer.slint`・`ui/model-menu.slint`。スレッドの状態は `thread::active_chat_run` /
//! `thread::active_shell_run` を通してだけ読む。

use std::collections::HashMap;

use remoru_protocol::ErrorBody;
use remoru_protocol::chat::{ChatSendResponse, ShellExecResponse};

use crate::main_model::Cx;
use crate::models::Models;
use crate::thread::Thread;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AbortKind {
    Chat,
    Shell,
}

/// セッションごとの下書きなど。
#[derive(Debug, Clone, Default)]
pub struct Composer {
    /// セッション → 下書き（切断中も残す）
    pub drafts: HashMap<String, String>,
    pub abort_results: HashMap<(String, AbortKind), Result<(), ErrorBody>>,
}

impl Composer {
    pub fn on_abort_result(
        &mut self,
        session_id: &str,
        kind: AbortKind,
        result: Result<(), ErrorBody>,
    ) {
        self.abort_results
            .insert((session_id.to_string(), kind), result);
    }
    /// `chat.send` の応答（`runId`・`harnessContextFresh`）。
    pub fn on_chat_send(
        &mut self,
        session_id: &str,
        res: Result<ChatSendResponse, ErrorBody>,
        thread: &mut Thread,
        models: &mut Models,
        _cx: &mut Cx<'_>,
    ) {
        if let Ok(ok) = res {
            models.set_context_fresh(session_id, ok.harness_context_fresh);
            thread.chat_runs.insert(session_id.to_string(), ok.run_id);
        }
    }

    /// `shell.exec` の応答（`runId`）。
    pub fn on_shell_exec(
        &mut self,
        session_id: &str,
        res: Result<ShellExecResponse, ErrorBody>,
        thread: &mut Thread,
        _cx: &mut Cx<'_>,
    ) {
        if let Ok(ok) = res {
            thread.shell_runs.insert(session_id.to_string(), ok.run_id);
        }
    }
}
