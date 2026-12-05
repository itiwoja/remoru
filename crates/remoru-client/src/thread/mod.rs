//! スレッド（SCR-004）の状態。**U3 が埋める**。
//! 担当ファイル：`thread/*`・`view/thread.rs`・`wire/thread.rs`・`ui/thread.slint`。
//!
//! U4（入力欄・モデル選択）は、ここの状態を [`active_chat_run`] / [`active_shell_run`] を通してだけ読む。

use crate::rpc::ReqKind;
use remoru_protocol::hist::HistLoad;
use std::collections::{HashMap, HashSet};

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
    pub live_chats: HashMap<String, chat_run::ChatRun>,
    pub live_shells: HashMap<String, shell_run::ShellRun>,
    pub completed_shells: HashMap<String, Vec<shell_run::ShellRun>>,
    pub truncated_sessions: HashSet<String>,
    pub generation: u64,
    pub rewind_from: Option<u64>,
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
            self.history.sort_by_key(|m| m.seq);
            self.history.dedup_by_key(|m| m.seq);
            self.has_more = loaded.has_more;
        }
    }

    /// `hist.more` の応答（先頭に足す）。
    pub fn on_hist_more(
        &mut self,
        _session_id: &str,
        fresh: bool,
        res: Result<HistLoadResponse, ErrorBody>,
        _cx: &mut Cx<'_>,
    ) {
        if let (true, Ok(loaded)) = (fresh, res) {
            let mut all = std::mem::take(&mut self.history);
            all.extend(loaded.messages);
            all.sort_by_key(|m| m.seq);
            all.dedup_by_key(|m| m.seq);
            self.history = all;
            self.has_more = loaded.has_more;
        }
    }

    pub fn on_chat_chunk(&mut self, msg: ChatChunk, _cx: &mut Cx<'_>) {
        if self
            .chat_runs
            .get(&msg.session_id)
            .is_some_and(|id| id != &msg.run_id)
        {
            return;
        }
        self.chat_runs.insert(msg.session_id.clone(), msg.run_id);
        self.live_chats
            .entry(msg.session_id)
            .or_default()
            .push(msg.part);
    }

    pub fn on_chat_done(&mut self, msg: ChatDone, cx: &mut Cx<'_>) {
        if self.chat_runs.get(&msg.session_id) != Some(&msg.run_id) {
            return;
        }
        self.chat_runs.remove(&msg.session_id);
        self.live_chats.remove(&msg.session_id);
        if msg.truncated {
            self.truncated_sessions.insert(msg.session_id.clone());
        }
        cx.send(
            ReqKind::HistLoad {
                session_id: msg.session_id.clone(),
                generation: self.generation,
            },
            "hist.load",
            &HistLoad {
                session_id: msg.session_id,
            },
        );
    }

    pub fn on_shell_chunk(&mut self, msg: ShellChunk, _cx: &mut Cx<'_>) {
        if self
            .shell_runs
            .get(&msg.session_id)
            .is_some_and(|id| id != &msg.run_id)
        {
            return;
        }
        self.shell_runs.insert(msg.session_id.clone(), msg.run_id);
        self.live_shells
            .entry(msg.session_id)
            .or_default()
            .append(&msg.data);
    }

    pub fn on_shell_exit(&mut self, msg: ShellExit, cx: &mut Cx<'_>) {
        if self.shell_runs.get(&msg.session_id) != Some(&msg.run_id) {
            return;
        }
        self.shell_runs.remove(&msg.session_id);
        let mut run = self.live_shells.remove(&msg.session_id).unwrap_or_default();
        run.status = Some((msg.status, msg.exit_code));
        run.truncated |= msg.truncated;
        self.completed_shells
            .entry(msg.session_id.clone())
            .or_default()
            .push(run);
        cx.send(
            ReqKind::HistLoad {
                session_id: msg.session_id.clone(),
                generation: self.generation,
            },
            "hist.load",
            &HistLoad {
                session_id: msg.session_id,
            },
        );
    }

    pub fn begin_rewind(&mut self, seq: u64) {
        self.rewind_from = Some(seq);
    }
    pub fn finish_rewind(&mut self, success: bool) {
        if success && let Some(seq) = self.rewind_from {
            self.history.retain(|m| m.seq < seq);
        }
        self.rewind_from = None;
    }
}
