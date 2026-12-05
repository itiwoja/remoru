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
    Loading,
    HistoryError,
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
    ShellOutputLoad,
    ShellOutputMore,
    ShellOutputFirst,
    ShellOutputLoading,
    ShellOutputError,
    ShellOutputTruncated,
    ShellOutputPageNotice,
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
            let output = thread
                .shell_output
                .as_ref()
                .filter(|s| s.session_id == session && s.seq == msg.seq);
            let matched = completed
                .iter()
                .enumerate()
                .find(|(i, run)| !used[*i] && run.history_seq == Some(msg.seq));
            if let Some((i, run)) = matched {
                used[i] = true;
                if output.is_some_and(|s| s.started) {
                    add(&mut rows, RowKind::ShellHead, &msg.content, Some(msg.seq));
                } else {
                    shell_rows(&mut rows, run);
                }
            } else if let Some(run) =
                live.filter(|run| !live_used && run.history_seq == Some(msg.seq))
            {
                live_used = true;
                shell_rows(&mut rows, run);
            } else {
                add(&mut rows, RowKind::ShellHead, &msg.content, Some(msg.seq));
            }
            if msg.status != remoru_protocol::hist::HistStatus::Running {
                if msg.output_truncated == Some(true) {
                    add(&mut rows, RowKind::ShellOutputTruncated, "", None);
                }
                if let Some(output) = output {
                    if output.started {
                        if output.page_offset > 0 {
                            add(&mut rows, RowKind::ShellOutputPageNotice, "", None);
                        }
                        output_rows(&mut rows, &output.text);
                        match (msg.status, msg.exit_code) {
                            (remoru_protocol::hist::HistStatus::Interrupted, _) => {
                                add(&mut rows, RowKind::ShellAborted, "", None);
                            }
                            (_, Some(code)) => {
                                add(
                                    &mut rows,
                                    if code == 0 {
                                        RowKind::ShellOk
                                    } else {
                                        RowKind::ShellErr
                                    },
                                    code.to_string(),
                                    None,
                                );
                            }
                            _ => {}
                        }
                    }
                    if output.error {
                        add(&mut rows, RowKind::ShellOutputError, "", None);
                    }
                    if output.pending_id.is_some() {
                        add(&mut rows, RowKind::ShellOutputLoading, "", None);
                        continue;
                    }
                }
                let kind = match output.filter(|s| s.started) {
                    Some(s) if s.next_offset.is_some() => RowKind::ShellOutputMore,
                    Some(_) => RowKind::ShellOutputFirst,
                    None => RowKind::ShellOutputLoad,
                };
                add(&mut rows, kind, "", Some(msg.seq));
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
    if let Some(run) = thread.live_chats.get(session) {
        parts(&mut rows, &run.parts, None);
    }
    if thread.chat_runs.contains_key(session) {
        add(&mut rows, RowKind::Thinking, "", None);
    }
    if let Some((status, error)) = thread.chat_outcomes.get(session) {
        use remoru_protocol::chat::ChatStatus;
        match status {
            ChatStatus::Failed
                if !error.as_ref().is_some_and(|e| {
                    matches!(
                        e.code,
                        remoru_protocol::ErrorCode::HarnessNotSignedIn
                            | remoru_protocol::ErrorCode::HarnessUnavailable
                    )
                }) =>
            {
                add(
                    &mut rows,
                    RowKind::ChatFailed,
                    error.as_ref().map(|e| e.message.as_str()).unwrap_or(""),
                    None,
                )
            }
            ChatStatus::Aborted => add(&mut rows, RowKind::ChatAborted, "", None),
            ChatStatus::Completed | ChatStatus::Failed => {}
        }
    }
    if let Some(run) = live.filter(|run| {
        !live_used
            && !thread
                .rewind_for(session)
                .is_some_and(|seq| run.history_seq.is_none_or(|history_seq| history_seq >= seq))
    }) {
        if run.command.is_empty() {
            unmatched_shell_rows(&mut rows, run);
        } else {
            shell_rows(&mut rows, run);
        }
    }
    if thread.truncated_sessions.contains(session) {
        add(&mut rows, RowKind::Notice, "", None);
    }
    for (i, run) in completed.iter().enumerate() {
        if !used[i]
            && !thread
                .rewind_for(session)
                .is_some_and(|seq| run.history_seq.is_none_or(|history_seq| history_seq >= seq))
        {
            unmatched_shell_rows(&mut rows, run);
        }
    }
    if rows.is_empty() {
        add(&mut rows, RowKind::Empty, "", None);
    }
    rows
}
/// 一行が巨大な出力も大量の改行も、ListView 内で有限サイズの行に分ける。
/// データ全体を再結合できるよう、改行・UTF-8 をそのまま保持する。
fn output_rows(rows: &mut Vec<ThreadRow>, text: &str) {
    const BYTES: usize = 4096;
    const NEWLINES: usize = 256;
    let mut start = 0;
    while start < text.len() {
        let mut end = (start + BYTES).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let slice = &text[start..end];
        if let Some((i, _)) = slice.match_indices('\n').nth(NEWLINES - 1) {
            end = start + i + 1;
        }
        add(rows, RowKind::ShellLine, &text[start..end], None);
        start = end;
    }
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

fn unmatched_shell_rows(rows: &mut Vec<ThreadRow>, run: &super::shell_run::ShellRun) {
    let start = rows.len();
    shell_rows(rows, run);
    rows[start].text = "実行結果".into();
}
