//! 入力欄（SCR-005）の状態。**U4 が埋める**。
//! 担当ファイル：このファイル・`models.rs`・`view/composer.rs`・`wire/composer.rs`・
//! `ui/composer.slint`・`ui/model-menu.slint`。スレッドの状態は `thread::active_chat_run` /
//! `thread::active_shell_run` を通してだけ読む。

use std::collections::{HashMap, HashSet};

use crate::rpc::ReqKind;
use crate::thread::{active_chat_run, active_shell_run};
use remoru_protocol::ErrorBody;
use remoru_protocol::chat::{
    ChatAbort, ChatSend, ChatSendResponse, ShellAbort, ShellExec, ShellExecResponse,
};
use remoru_protocol::conn::{ActiveRun, RunKind};

use crate::config::SendKey;
use crate::main_model::Cx;
use crate::models::Models;
use crate::thread::Thread;

pub fn is_shell_mode(text: &str) -> bool {
    text.starts_with('!')
}

pub fn should_send_key(key: SendKey, ctrl: bool, shift: bool, preedit: bool) -> bool {
    !preedit
        && match key {
            SendKey::Enter => !ctrl && !shift,
            SendKey::CtrlEnter => ctrl && !shift,
            SendKey::ShiftEnter => shift && !ctrl,
        }
}

pub struct KeyInput<'a> {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub preedit: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AbortKind {
    Chat,
    Shell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonState {
    Send,
    Stop,
    Stopping,
    Abort,
}

/// セッションごとの下書きなど。
#[derive(Debug, Clone, Default)]
pub struct Composer {
    /// セッション → 下書き（切断中も残す）
    pub drafts: HashMap<String, String>,
    pending: HashMap<String, AbortKind>,
    stopping: HashSet<String>,
    sent_drafts: HashMap<String, String>,
    pending_harnesses: HashMap<String, remoru_protocol::HarnessKind>,
    auth_error_harnesses: HashMap<String, remoru_protocol::HarnessKind>,
    /// 実行中のチャットのハーネス。`chat.done` の認証エラーを、サインインで消せるようにする
    run_harnesses: HashMap<String, remoru_protocol::HarnessKind>,
    shell_baselines: HashMap<String, u64>,
    pub abort_results: HashMap<(String, AbortKind), Result<(), ErrorBody>>,
}

impl Composer {
    pub fn on_active_runs(&mut self, runs: &[ActiveRun], thread: &Thread) {
        self.stopping.retain(|session| {
            runs.iter().any(|run| {
                run.session_id == *session
                    && match run.kind {
                        RunKind::Chat => {
                            active_chat_run(thread, session) == Some(run.run_id.as_str())
                        }
                        RunKind::Shell => {
                            active_shell_run(thread, session) == Some(run.run_id.as_str())
                        }
                    }
            })
        });
    }
    pub fn button_state(&self, session: &str, thread: &Thread) -> ButtonState {
        if self.stopping.contains(session) {
            return ButtonState::Stopping;
        }
        if active_shell_run(thread, session).is_some()
            || self.pending.get(session) == Some(&AbortKind::Shell)
        {
            return ButtonState::Abort;
        }
        if active_chat_run(thread, session).is_some()
            || self.pending.get(session) == Some(&AbortKind::Chat)
        {
            return ButtonState::Stop;
        }
        ButtonState::Send
    }
    pub fn on_key(
        &mut self,
        session: &str,
        connected: bool,
        thread: &Thread,
        cx: &mut Cx<'_>,
        key: KeyInput<'_>,
    ) -> bool {
        let pref = cx.config.chat_pref(session).cloned();
        self.on_key_with_pref(session, connected, thread, cx, key, pref)
    }
    pub fn on_key_with_pref(
        &mut self,
        session: &str,
        connected: bool,
        thread: &Thread,
        cx: &mut Cx<'_>,
        key: KeyInput<'_>,
        pref: Option<crate::config::ChatPref>,
    ) -> bool {
        if key.alt
            || !should_send_key(
                cx.config.ui.send_key,
                key.ctrl,
                key.shift,
                !key.preedit.is_empty(),
            )
        {
            return false;
        }
        self.submit_with_pref(session, connected, thread, cx, pref);
        true
    }
    pub fn submit(&mut self, session: &str, connected: bool, thread: &Thread, cx: &mut Cx<'_>) {
        let pref = cx.config.chat_pref(session).cloned();
        self.submit_with_pref(session, connected, thread, cx, pref);
    }
    pub fn submit_with_pref(
        &mut self,
        session: &str,
        connected: bool,
        thread: &Thread,
        cx: &mut Cx<'_>,
        pref: Option<crate::config::ChatPref>,
    ) {
        if !connected || self.button_state(session, thread) != ButtonState::Send {
            return;
        }
        let text = self.draft(session).to_string();
        if text.trim().is_empty() {
            return;
        }
        let sent_text = text.clone();
        let kind = if let Some(command) = text.strip_prefix('!')
            && thread.rewind_for(session).is_none()
        {
            if command.trim().is_empty() {
                return;
            }
            self.shell_baselines
                .insert(session.into(), thread.history.last().map_or(0, |m| m.seq));
            cx.send(
                ReqKind::ShellExec {
                    session_id: session.into(),
                },
                "shell.exec",
                &ShellExec {
                    session_id: session.into(),
                    command: command.into(),
                },
            );
            AbortKind::Shell
        } else {
            let Some(pref) = pref else {
                return;
            };
            self.pending_harnesses.insert(session.into(), pref.harness);
            cx.send(
                ReqKind::ChatSend {
                    session_id: session.into(),
                },
                "chat.send",
                &ChatSend {
                    session_id: session.into(),
                    harness: pref.harness,
                    model: pref.model,
                    effort: pref.effort,
                    text,
                    rewind_from_seq: thread.rewind_for(session),
                },
            );
            AbortKind::Chat
        };
        self.pending.insert(session.into(), kind);
        self.sent_drafts.insert(session.into(), sent_text);
        self.set_draft(session, "");
    }
    fn send_abort(kind: AbortKind, session: &str, run: &str, cx: &mut Cx<'_>) {
        match kind {
            AbortKind::Chat => {
                cx.send(
                    ReqKind::ChatAbort {
                        session_id: session.into(),
                    },
                    "chat.abort",
                    &ChatAbort { run_id: run.into() },
                );
            }
            AbortKind::Shell => {
                cx.send(
                    ReqKind::ShellAbort {
                        session_id: session.into(),
                    },
                    "shell.abort",
                    &ShellAbort { run_id: run.into() },
                );
            }
        }
    }
    pub fn abort(&mut self, session: &str, connected: bool, thread: &Thread, cx: &mut Cx<'_>) {
        if !connected || self.stopping.contains(session) {
            return;
        }
        let run = active_chat_run(thread, session)
            .map(|r| (AbortKind::Chat, r))
            .or_else(|| active_shell_run(thread, session).map(|r| (AbortKind::Shell, r)));
        if let Some((kind, id)) = run {
            self.stopping.insert(session.into());
            Self::send_abort(kind, session, id, cx);
        } else if self.pending.contains_key(session) {
            self.stopping.insert(session.into());
        }
    }
    pub fn draft(&self, session_id: &str) -> &str {
        self.drafts.get(session_id).map_or("", String::as_str)
    }

    pub fn set_draft(&mut self, session_id: &str, text: &str) {
        self.drafts.insert(session_id.to_string(), text.to_string());
    }
    pub fn on_abort_result(
        &mut self,
        session_id: &str,
        kind: AbortKind,
        result: Result<(), ErrorBody>,
    ) {
        if result.is_err() {
            self.stopping.remove(session_id);
        }
        self.abort_results
            .insert((session_id.to_string(), kind), result);
    }
    pub fn on_run_finished(&mut self, session_id: &str) {
        self.stopping.remove(session_id);
    }
    fn finish_request(&mut self, session_id: &str, failed: bool) {
        self.pending.remove(session_id);
        if let Some(text) = self.sent_drafts.remove(session_id)
            && failed
            && self.draft(session_id).is_empty()
        {
            self.set_draft(session_id, &text);
        }
        if failed {
            self.stopping.remove(session_id);
        }
    }
    /// `chat.send` の応答（`runId`・`harnessContextFresh`）。
    pub fn on_chat_send(
        &mut self,
        session_id: &str,
        res: Result<ChatSendResponse, ErrorBody>,
        thread: &mut Thread,
        models: &mut Models,
        cx: &mut Cx<'_>,
    ) {
        let harness = self.pending_harnesses.remove(session_id);
        thread.finish_rewind_for(session_id, res.is_ok());
        self.finish_request(session_id, res.is_err());
        if let Ok(ok) = res {
            self.auth_error_harnesses.remove(session_id);
            match harness {
                Some(harness) => self.run_harnesses.insert(session_id.to_string(), harness),
                None => self.run_harnesses.remove(session_id),
            };
            thread.chat_outcomes.remove(session_id);
            if self.stopping.contains(session_id) {
                Self::send_abort(AbortKind::Chat, session_id, &ok.run_id, cx);
            }
            models.set_context_fresh(session_id, ok.harness_context_fresh);
            thread.chat_runs.insert(session_id.to_string(), ok.run_id);
        } else if let Err(error) = res {
            self.auth_error_harnesses.remove(session_id);
            if is_auth_error(error.code)
                && let Some(harness) = harness
            {
                self.auth_error_harnesses
                    .insert(session_id.to_string(), harness);
            }
            self.stopping.remove(session_id);
            thread.chat_outcomes.insert(
                session_id.to_string(),
                (remoru_protocol::chat::ChatStatus::Failed, Some(error)),
            );
        }
    }

    /// `chat.done` を `Thread` に渡した後に呼ぶ（`accepted` はその戻り値）。
    /// 認証エラーで終わったら、サインインで消せるように覚える。
    /// 再接続で復元した run はハーネスを知らないので、`fallback`（画面と同じ決め方）を使う。
    pub fn on_chat_done(
        &mut self,
        session_id: &str,
        accepted: bool,
        fallback: Option<remoru_protocol::HarnessKind>,
        thread: &Thread,
    ) {
        if !accepted {
            return;
        }
        let Some(harness) = self.run_harnesses.remove(session_id).or(fallback) else {
            return;
        };
        let auth_error = thread
            .chat_outcomes
            .get(session_id)
            .and_then(|(_, error)| error.as_ref())
            .is_some_and(|error| is_auth_error(error.code));
        if auth_error {
            self.auth_error_harnesses
                .insert(session_id.to_string(), harness);
        }
    }

    pub fn clear_signed_in_errors(
        &mut self,
        statuses: &[remoru_protocol::chat::HarnessStatus],
        thread: &mut Thread,
    ) {
        self.auth_error_harnesses.retain(|session, harness| {
            if !statuses
                .iter()
                .any(|status| status.harness == *harness && status.signed_in)
            {
                return true;
            }
            if thread
                .chat_outcomes
                .get(session)
                .and_then(|(_, error)| error.as_ref())
                .is_some_and(|error| is_auth_error(error.code))
            {
                thread.chat_outcomes.remove(session);
            }
            false
        });
    }

    /// `shell.exec` の応答（`runId`）。
    pub fn on_shell_exec(
        &mut self,
        session_id: &str,
        res: Result<ShellExecResponse, ErrorBody>,
        thread: &mut Thread,
        cx: &mut Cx<'_>,
    ) {
        let baseline = self.shell_baselines.remove(session_id).unwrap_or(0);
        if let Ok(ok) = &res {
            let command = self
                .sent_drafts
                .get(session_id)
                .and_then(|s| s.strip_prefix('!'))
                .unwrap_or("");
            thread.start_shell(session_id, &ok.run_id, command, baseline);
        }
        self.finish_request(session_id, res.is_err());
        if let Ok(ok) = res {
            if self.stopping.contains(session_id) {
                Self::send_abort(AbortKind::Shell, session_id, &ok.run_id, cx);
            }
            thread.shell_runs.insert(session_id.to_string(), ok.run_id);
        } else {
            self.stopping.remove(session_id);
        }
    }
}

fn is_auth_error(code: remoru_protocol::ErrorCode) -> bool {
    matches!(
        code,
        remoru_protocol::ErrorCode::HarnessNotSignedIn
            | remoru_protocol::ErrorCode::HarnessUnavailable
    )
}

/// 入力欄が使うハーネスを決める（Web の selectedHarness と同じ順）。
/// 保存した設定 → 選択中のリポジトリの既定 → ホストが使える先頭。使えないハーネスは飛ばす。
pub fn resolve_harness(
    saved: Option<&crate::config::ChatPref>,
    capabilities: &[remoru_protocol::HarnessKind],
    sidebar: &crate::sidebar::Sidebar,
    session: &str,
) -> Option<remoru_protocol::HarnessKind> {
    let valid =
        |h: &remoru_protocol::HarnessKind| capabilities.is_empty() || capabilities.contains(h);
    let repo_harness = sidebar
        .selected
        .as_ref()
        .filter(|s| s.session_id == session)
        .and_then(|s| sidebar.repos.iter().find(|r| r.repo_id == s.repo_id))
        .map(|r| r.harness);
    saved
        .map(|p| p.harness)
        .filter(valid)
        .or_else(|| repo_harness.filter(valid))
        .or_else(|| capabilities.first().copied())
}
