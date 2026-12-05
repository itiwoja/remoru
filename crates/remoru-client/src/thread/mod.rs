//! スレッド（SCR-004）の状態。**U3 が埋める**。
//! 担当ファイル：`thread/*`・`view/thread.rs`・`wire/thread.rs`・`ui/thread.slint`。
//!
//! U4（入力欄・モデル選択）は、ここの状態を [`active_chat_run`] / [`active_shell_run`] を通してだけ読む。

use crate::rpc::ReqKind;
use remoru_protocol::hist::HistLoad;
use std::collections::{HashMap, HashSet};

use remoru_protocol::ErrorBody;
use remoru_protocol::chat::{ChatChunk, ChatDone, ChatStatus, ShellChunk, ShellExit};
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
    pub history_session: Option<String>,
    pub has_more: bool,
    /// セッション → 走っている AI の `runId`
    pub chat_runs: HashMap<String, String>,
    pub pending_chat_done: HashMap<String, String>,
    /// セッション → 走っているシェルの `runId`
    pub shell_runs: HashMap<String, String>,
    pub live_chats: HashMap<String, chat_run::ChatRun>,
    pub live_shells: HashMap<String, shell_run::ShellRun>,
    pub pending_shells: HashMap<String, shell_run::ShellRun>,
    pub completed_shells: HashMap<String, Vec<shell_run::ShellRun>>,
    pub truncated_sessions: HashSet<String>,
    pub chat_outcomes: HashMap<String, (ChatStatus, Option<ErrorBody>)>,
    pub generation: u64,
    pub rewind_from: Option<u64>,
    pub rewind_session: Option<String>,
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
    pub fn start_shell(&mut self, session: &str, run_id: &str, command: &str, baseline_seq: u64) {
        let run = self.live_shells.entry(session.to_string()).or_default();
        run.run_id = run_id.to_string();
        run.command = command.to_string();
        run.baseline_seq = baseline_seq;
    }
    /// `conn.welcome` の `activeRuns`（切断中も動いていた実行）。
    pub fn on_active_runs(&mut self, runs: &[ActiveRun], _cx: &mut Cx<'_>) {
        for (session, id) in &self.chat_runs {
            if !runs
                .iter()
                .any(|r| r.kind == RunKind::Chat && &r.session_id == session)
            {
                self.pending_chat_done.insert(session.clone(), id.clone());
            } else {
                self.pending_chat_done.remove(session);
            }
        }
        for (session, run) in &self.live_shells {
            if !runs.iter().any(|r| {
                r.kind == RunKind::Shell && &r.session_id == session && r.run_id == run.run_id
            }) {
                self.pending_shells.insert(run.run_id.clone(), run.clone());
            }
        }
        self.live_chats.retain(|session, _| {
            runs.iter().any(|run| {
                run.kind == RunKind::Chat
                    && &run.session_id == session
                    && self.chat_runs.get(session) == Some(&run.run_id)
            })
        });
        self.live_shells.retain(|session, _| {
            runs.iter().any(|run| {
                run.kind == RunKind::Shell
                    && &run.session_id == session
                    && self.shell_runs.get(session) == Some(&run.run_id)
            })
        });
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
        session_id: &str,
        fresh: bool,
        res: Result<HistLoadResponse, ErrorBody>,
        _cx: &mut Cx<'_>,
    ) {
        if let (true, Ok(loaded)) = (fresh, res) {
            self.history_session = Some(session_id.to_string());
            self.history = loaded.messages;
            self.history.sort_by_key(|m| m.seq);
            self.history.dedup_by_key(|m| m.seq);
            self.has_more = loaded.has_more;
            self.reconcile_shells(session_id);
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
            self.reconcile_shells(_session_id);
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
        self.pending_chat_done.remove(&msg.session_id);
        self.chat_outcomes.remove(&msg.session_id);
        self.live_chats
            .entry(msg.session_id)
            .or_default()
            .push(msg.part);
    }

    pub fn on_chat_done(&mut self, msg: ChatDone, cx: &mut Cx<'_>) {
        let active = self.chat_runs.get(&msg.session_id) == Some(&msg.run_id);
        let pending = self.pending_chat_done.get(&msg.session_id) == Some(&msg.run_id)
            && !self.chat_runs.contains_key(&msg.session_id);
        if !active && !pending {
            return;
        }
        self.pending_chat_done.remove(&msg.session_id);
        self.chat_runs.remove(&msg.session_id);
        self.live_chats.remove(&msg.session_id);
        if msg.status == ChatStatus::Completed {
            self.chat_outcomes.remove(&msg.session_id);
        } else {
            self.chat_outcomes
                .insert(msg.session_id.clone(), (msg.status, msg.error));
        }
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
        self.shell_runs
            .insert(msg.session_id.clone(), msg.run_id.clone());
        let restored = self.pending_shells.remove(&msg.run_id).unwrap_or_default();
        let run = self
            .live_shells
            .entry(msg.session_id.clone())
            .or_insert(restored);
        run.run_id = msg.run_id;
        run.append(&msg.data);
        self.reconcile_shells(&msg.session_id);
    }

    pub fn on_shell_exit(&mut self, msg: ShellExit, cx: &mut Cx<'_>) {
        if self.shell_runs.get(&msg.session_id) != Some(&msg.run_id)
            && !(!self.shell_runs.contains_key(&msg.session_id)
                && self.pending_shells.contains_key(&msg.run_id))
        {
            return;
        }
        self.shell_runs.remove(&msg.session_id);
        let mut run = self
            .live_shells
            .remove(&msg.session_id)
            .or_else(|| self.pending_shells.remove(&msg.run_id))
            .unwrap_or_default();
        run.run_id = msg.run_id;
        run.status = Some((msg.status, msg.exit_code));
        run.truncated |= msg.truncated;
        self.completed_shells
            .entry(msg.session_id.clone())
            .or_default()
            .push(run);
        self.reconcile_shells(&msg.session_id);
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
    pub fn edit(&mut self, session: &str, seq: u64) -> Option<String> {
        let msg = self.history.iter().find(|m| {
            m.seq == seq
                && m.role == remoru_protocol::hist::HistRole::User
                && m.kind == remoru_protocol::hist::HistKind::Chat
        })?;
        let text = msg.content.clone();
        self.begin_rewind(seq);
        self.rewind_session = Some(session.to_string());
        Some(text)
    }
    pub fn rewind_for(&self, session: &str) -> Option<u64> {
        if self.rewind_session.as_deref().is_none_or(|s| s == session) {
            self.rewind_from
        } else {
            None
        }
    }
    pub fn finish_rewind_for(&mut self, session: &str, success: bool) {
        if self.rewind_for(session).is_some() {
            let same_history = self.history_session.as_deref().is_none_or(|s| s == session);
            if success
                && !same_history
                && let Some(seq) = self.rewind_from
            {
                self.prune_shells(session, seq);
            }
            self.finish_rewind(success && same_history);
        }
    }
    pub fn finish_rewind(&mut self, success: bool) {
        if success && let Some(seq) = self.rewind_from {
            self.history.retain(|m| m.seq < seq);
            if let Some(session) = self
                .rewind_session
                .as_ref()
                .or(self.history_session.as_ref())
                .cloned()
            {
                self.prune_shells(&session, seq);
            }
        }
        self.rewind_from = None;
        self.rewind_session = None;
    }

    fn prune_shells(&mut self, session: &str, seq: u64) {
        if let Some(runs) = self.completed_shells.get_mut(session) {
            runs.retain(|run| {
                run.history_seq
                    .unwrap_or(run.baseline_seq.saturating_add(1))
                    < seq
            });
        }
    }

    fn reconcile_shells(&mut self, session: &str) {
        if self.history_session.as_deref() != Some(session) {
            return;
        }
        use remoru_protocol::hist::{HistKind, HistStatus};
        let mut used: HashSet<u64> = self
            .completed_shells
            .get(session)
            .into_iter()
            .flatten()
            .filter_map(|r| r.history_seq)
            .collect();
        if let Some(seq) = self.live_shells.get(session).and_then(|r| r.history_seq) {
            used.insert(seq);
        }
        let history = &self.history;
        let mut associate = |run: &mut shell_run::ShellRun| {
            if run.history_seq.is_some() {
                return;
            }
            let candidates: Vec<_> = history
                .iter()
                .filter(|m| {
                    m.kind == HistKind::Shell
                        && m.seq > run.baseline_seq
                        && !used.contains(&m.seq)
                        && (run.command.is_empty() || m.content == run.command)
                        && match run.status {
                            None => m.status == HistStatus::Running,
                            Some((remoru_protocol::chat::ShellExitStatus::Exited, code)) => {
                                m.status == HistStatus::Running
                                    || (matches!(
                                        m.status,
                                        HistStatus::Complete | HistStatus::Failed
                                    ) && m.exit_code == code)
                            }
                            Some((remoru_protocol::chat::ShellExitStatus::Aborted, _)) => {
                                matches!(m.status, HistStatus::Running | HistStatus::Interrupted)
                            }
                        }
                })
                .collect();
            if candidates.len() == 1 {
                let m = candidates[0];
                run.history_seq = Some(m.seq);
                run.command = m.content.clone();
                used.insert(m.seq);
            }
        };
        if let Some(run) = self.live_shells.get_mut(session) {
            associate(run);
        }
        if let Some(runs) = self.completed_shells.get_mut(session) {
            for run in runs {
                associate(run);
            }
        }
    }
}
