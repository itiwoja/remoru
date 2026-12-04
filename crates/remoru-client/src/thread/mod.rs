//! スレッド（SCR-004）の状態。**U3 が埋める**。
//! 担当ファイル：`thread/*`・`view/thread.rs`・`wire/thread.rs`・`ui/thread.slint`。
//!
//! U4（入力欄・モデル選択）は、ここの状態を [`active_chat_run`] / [`active_shell_run`] を通してだけ読む。

use std::collections::HashMap;

use remoru_protocol::ErrorBody;
use remoru_protocol::chat::{ChatChunk, ChatDone, ShellChunk, ShellExit};
use remoru_protocol::conn::{ActiveRun, RunKind};
use remoru_protocol::hist::{HistLoadResponse, HistMessage};

use crate::main_model::Cx;

pub mod chat_run;
pub mod rows;
pub mod shell_run;

/// スレッド全体の状態。
#[derive(Debug, Clone, Default)]
pub struct Thread {
    /// 表示中のセッションの履歴（seq 昇順）
    pub history: Vec<HistMessage>,
    pub has_more: bool,
    /// セッション → 走っている AI の `runId`
    pub chat_runs: HashMap<String, String>,
    /// セッション → 走っているシェルの `runId`
    pub shell_runs: HashMap<String, String>,
}

/// そのセッションで走っている AI の `runId`。1 スレッドで同時に走る AI は 1 つだけ。
pub fn active_chat_run<'a>(thread: &'a Thread, session_id: &str) -> Option<&'a str> {
    thread.chat_runs.get(session_id).map(String::as_str)
}

/// そのセッションで走っているシェルの `runId`。
pub fn active_shell_run<'a>(thread: &'a Thread, session_id: &str) -> Option<&'a str> {
    thread.shell_runs.get(session_id).map(String::as_str)
}

impl Thread {
    /// `conn.welcome` の `activeRuns`（切断中も動いていた実行）。
    pub fn on_active_runs(&mut self, runs: &[ActiveRun], _cx: &mut Cx<'_>) {
        self.chat_runs.clear();
        self.shell_runs.clear();
        for run in runs {
            let map = match run.kind {
                RunKind::Chat => &mut self.chat_runs,
                RunKind::Shell => &mut self.shell_runs,
            };
            map.insert(run.session_id.clone(), run.run_id.clone());
        }
    }

    /// `hist.load` の応答。`fresh` が false（古い世代）なら捨てる。
    pub fn on_hist_load(
        &mut self,
        _session_id: &str,
        fresh: bool,
        res: Result<HistLoadResponse, ErrorBody>,
        _cx: &mut Cx<'_>,
    ) {
        if let (true, Ok(loaded)) = (fresh, res) {
            self.history = loaded.messages;
            self.has_more = loaded.has_more;
        }
    }

    /// `hist.more` の応答（先頭に足す）。
    pub fn on_hist_more(
        &mut self,
        _session_id: &str,
        _fresh: bool,
        _res: Result<HistLoadResponse, ErrorBody>,
        _cx: &mut Cx<'_>,
    ) {
    }

    pub fn on_chat_chunk(&mut self, _msg: ChatChunk, _cx: &mut Cx<'_>) {}

    pub fn on_chat_done(&mut self, msg: ChatDone, _cx: &mut Cx<'_>) {
        if self.chat_runs.get(&msg.session_id) == Some(&msg.run_id) {
            self.chat_runs.remove(&msg.session_id);
        }
    }

    pub fn on_shell_chunk(&mut self, _msg: ShellChunk, _cx: &mut Cx<'_>) {}

    pub fn on_shell_exit(&mut self, msg: ShellExit, _cx: &mut Cx<'_>) {
        if self.shell_runs.get(&msg.session_id) == Some(&msg.run_id) {
            self.shell_runs.remove(&msg.session_id);
        }
    }
}
