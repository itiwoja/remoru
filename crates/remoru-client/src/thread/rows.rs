//! Pure projection of thread state into display rows.
use super::Thread;
use remoru_protocol::{
    hist::{HistKind, HistRole},
    part::Part,
};

pub fn should_follow(
    old_len: usize,
    new_len: usize,
    prefix: usize,
    y: f32,
    height: f32,
    visible: f32,
) -> bool {
    (new_len == old_len || (new_len > old_len && (old_len == 0 || prefix > 0)))
        && -y >= height - visible - 8.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    Empty,
    LoadMore,
    User,
    AiText,
    Tool,
    FileEdit,
    ShellHead,
    ShellLine,
    ShellFoot,
    ShellOk,
    ShellErr,
    ShellAborted,
    Thinking,
    Notice,
    ChatFailed,
    ChatAborted,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadRow {
    pub kind: RowKind,
    pub text: String,
    pub seq: Option<u64>,
}
fn add(rows: &mut Vec<ThreadRow>, kind: RowKind, text: impl Into<String>, seq: Option<u64>) {
    rows.push(ThreadRow {
        kind,
        text: text.into(),
        seq,
    });
}
fn parts(rows: &mut Vec<ThreadRow>, parts: &[Part], seq: Option<u64>) {
    for part in parts {
        match part {
            Part::Text { text } => {
                for paragraph in text.split("\n\n") {
                    add(rows, RowKind::AiText, paragraph, seq);
                }
            }
            Part::Tool { name, summary, .. } => {
                add(rows, RowKind::Tool, format!("{name}  {summary}"), seq)
            }
            Part::FileEdit {
                path,
                added,
                removed,
            } => add(
                rows,
                RowKind::FileEdit,
                format!("{path}  +{added} −{removed}"),
                seq,
            ),
        }
    }
}
pub fn flatten(thread: &Thread, session: &str) -> Vec<ThreadRow> {
    let mut rows = Vec::new();
    let completed = thread
        .completed_shells
        .get(session)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let live = thread.live_shells.get(session);
    let mut used = vec![false; completed.len()];
    let mut live_used = false;
    if thread.has_more {
        add(&mut rows, RowKind::LoadMore, "", None);
    }
    for msg in &thread.history {
        if thread.rewind_for(session).is_some_and(|s| msg.seq >= s) {
            continue;
        }
        if msg.kind == HistKind::Shell {
            let matched = completed.iter().enumerate().find(|(i, run)| {
                !used[*i]
                    && (run.history_seq == Some(msg.seq)
                        || (run.history_seq.is_none()
                            && !run.command.is_empty()
                            && run.command == msg.content
                            && msg.seq > run.baseline_seq
                            && match run.status {
                                Some((remoru_protocol::chat::ShellExitStatus::Exited, code)) => {
                                    matches!(
                                        msg.status,
                                        remoru_protocol::hist::HistStatus::Complete
                                            | remoru_protocol::hist::HistStatus::Failed
                                    ) && code == msg.exit_code
                                }
                                Some((remoru_protocol::chat::ShellExitStatus::Aborted, _)) => {
                                    msg.status == remoru_protocol::hist::HistStatus::Interrupted
                                }
                                None => false,
                            }))
            });
            if let Some((i, run)) = matched {
                used[i] = true;
                shell_rows(&mut rows, run);
            } else if let Some(run) = live.filter(|run| {
                !live_used
                    && (run.history_seq == Some(msg.seq)
                        || (run.history_seq.is_none()
                            && !run.command.is_empty()
                            && run.command == msg.content
                            && msg.seq > run.baseline_seq
                            && msg.status == remoru_protocol::hist::HistStatus::Running
                            && thread
                                .history
                                .iter()
                                .filter(|candidate| {
                                    candidate.kind == HistKind::Shell
                                        && candidate.status
                                            == remoru_protocol::hist::HistStatus::Running
                                        && candidate.seq > run.baseline_seq
                                        && candidate.content == run.command
                                })
                                .count()
                                == 1))
            }) {
                live_used = true;
                shell_rows(&mut rows, run);
            } else {
                add(&mut rows, RowKind::ShellHead, &msg.content, Some(msg.seq));
            }
        } else if msg.role == HistRole::User {
            add(&mut rows, RowKind::User, &msg.content, Some(msg.seq));
        } else if let Some(p) = &msg.parts {
            parts(&mut rows, p, Some(msg.seq));
        } else {
            parts(
                &mut rows,
                &[Part::Text {
                    text: msg.content.clone(),
                }],
                Some(msg.seq),
            );
        }
    }
    for (i, run) in completed.iter().enumerate() {
        if !used[i]
            && !thread.rewind_for(session).is_some_and(|seq| {
                run.history_seq
                    .unwrap_or(run.baseline_seq.saturating_add(1))
                    >= seq
            })
        {
            shell_rows(&mut rows, run);
        }
    }
    if let Some(run) = thread.live_chats.get(session) {
        parts(&mut rows, &run.parts, None);
    }
    if thread.chat_runs.contains_key(session) {
        add(&mut rows, RowKind::Thinking, "", None);
    }
    if let Some((status, error)) = thread.chat_outcomes.get(session) {
        use remoru_protocol::chat::ChatStatus;
        match status {
            ChatStatus::Failed => add(
                &mut rows,
                RowKind::ChatFailed,
                error.as_ref().map(|e| e.message.as_str()).unwrap_or(""),
                None,
            ),
            ChatStatus::Aborted => add(&mut rows, RowKind::ChatAborted, "", None),
            ChatStatus::Completed => {}
        }
    }
    if let Some(run) = live.filter(|run| {
        !live_used
            && !thread.rewind_for(session).is_some_and(|seq| {
                run.history_seq
                    .unwrap_or(run.baseline_seq.saturating_add(1))
                    >= seq
            })
    }) {
        shell_rows(&mut rows, run);
    }
    if thread.truncated_sessions.contains(session) {
        add(&mut rows, RowKind::Notice, "", None);
    }
    if rows.is_empty() {
        add(&mut rows, RowKind::Empty, "", None);
    }
    rows
}
fn shell_rows(rows: &mut Vec<ThreadRow>, run: &super::shell_run::ShellRun) {
    add(rows, RowKind::ShellHead, &run.command, None);
    for line in &run.lines {
        add(rows, RowKind::ShellLine, line, None);
    }
    if !run.partial.is_empty() {
        add(rows, RowKind::ShellLine, &run.partial, None);
    }
    if let Some((status, code)) = run.status {
        use super::shell_run::{ExitStyle, exit_style};
        let kind = match exit_style(status, code) {
            ExitStyle::Ok => RowKind::ShellOk,
            ExitStyle::Err => RowKind::ShellErr,
            ExitStyle::Aborted => RowKind::ShellAborted,
        };
        add(
            rows,
            kind,
            code.map(|v| v.to_string()).unwrap_or_default(),
            None,
        );
    }
}
