//! Pure projection of thread state into display rows.
use super::Thread;
use remoru_protocol::{
    hist::{HistKind, HistRole},
    part::Part,
};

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
    if thread.has_more {
        add(&mut rows, RowKind::LoadMore, "", None);
    }
    for msg in &thread.history {
        if thread.rewind_from.is_some_and(|s| msg.seq >= s) {
            continue;
        }
        if msg.kind == HistKind::Shell {
            add(&mut rows, RowKind::ShellHead, &msg.content, Some(msg.seq));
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
    if let Some(completed) = thread.completed_shells.get(session) {
        for run in completed {
            shell_rows(&mut rows, run);
        }
    }
    if let Some(run) = thread.live_chats.get(session) {
        parts(&mut rows, &run.parts, None);
    }
    if thread.chat_runs.contains_key(session) {
        add(&mut rows, RowKind::Thinking, "", None);
    }
    if let Some(run) = thread.live_shells.get(session) {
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
    add(rows, RowKind::ShellHead, "", None);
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
