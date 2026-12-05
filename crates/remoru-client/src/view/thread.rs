//! Convert thread rows to Slint's model.
use crate::{
    thread::rows::{RowKind, flatten, should_follow},
    ui,
};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::rc::Rc;

pub fn error_key(code: remoru_protocol::ErrorCode) -> &'static str {
    use remoru_protocol::ErrorCode::*;
    match code {
        AuthFailed => "error.authFailed",
        ProtocolVersionMismatch => "error.protocolMismatch",
        Superseded => "error.superseded",
        InvalidParam => "error.invalidParam",
        NotFound => "error.notFound",
        CloneFailed => "error.cloneFailed",
        HarnessNotSignedIn => "error.harnessNotSignedIn",
        HarnessUnavailable => "error.harnessUnavailable",
        FileConflict => "error.fileConflict",
        SessionExists => "error.sessionExists",
        SeqTooOld => "error.seqTooOld",
        Internal => "error.internal",
    }
}

pub fn is_command_tool(text: &str) -> bool {
    let text = text.trim_start();
    text.starts_with('$')
        || ["bash  ", "shell  ", "execute  "]
            .iter()
            .any(|prefix| text.starts_with(prefix))
}

/// Separate the trailing counts without interpreting spaces in the file path.
pub fn file_edit_fields(text: &str) -> Option<(&str, &str, &str)> {
    let (rest, removed) = text.rsplit_once(' ')?;
    let (path, added) = rest.rsplit_once("  ")?;
    if !added.starts_with('+') || !removed.starts_with('−') {
        return None;
    }
    Some((path, added, removed))
}

/// Totals are attached to the first row of each consecutive file-edit group.
pub fn file_edit_totals(rows: &[(bool, &str)]) -> Vec<Option<(u64, u64)>> {
    let mut totals = vec![None; rows.len()];
    let mut i = 0;
    while i < rows.len() {
        if !rows[i].0 {
            i += 1;
            continue;
        }
        let start = i;
        let (mut added, mut removed) = (0u64, 0u64);
        while i < rows.len() && rows[i].0 {
            if let Some((_, a, r)) = file_edit_fields(rows[i].1) {
                added = added.saturating_add(a[1..].parse::<u64>().unwrap_or(0));
                removed = removed.saturating_add(
                    r.strip_prefix('−')
                        .unwrap_or("")
                        .parse::<u64>()
                        .unwrap_or(0),
                );
            }
            i += 1;
        }
        totals[start] = Some((added, removed));
    }
    totals
}

pub fn sync(window: &ui::AppWindow, model: &crate::app::AppModel) {
    let session = model
        .main
        .sidebar
        .selected
        .as_ref()
        .map(|s| s.session_id.as_str())
        .unwrap_or("");
    let loading = !session.is_empty()
        && model
            .main
            .tracker
            .is_pending(&crate::rpc::ReqKind::HistLoad {
                session_id: session.to_owned(),
                generation: model.main.sidebar.load_gen(),
            });
    let rows = if loading {
        vec![crate::thread::rows::ThreadRow {
            kind: RowKind::Loading,
            text: String::new(),
            seq: None,
        }]
    } else if model.main.thread.history_error_session.as_deref() == Some(session) {
        let mut rows = vec![crate::thread::rows::ThreadRow {
            kind: RowKind::HistoryError,
            text: String::new(),
            seq: None,
        }];
        rows.extend(
            flatten(&model.main.thread, session)
                .into_iter()
                .filter(|row| row.kind != RowKind::Empty),
        );
        rows
    } else {
        flatten(&model.main.thread, session)
    };
    let state = window.global::<ui::ThreadState>();
    state.set_editing(
        model.main.thread.rewind_for(session).is_some()
            && model
                .main
                .composer
                .button_state(session, &model.main.thread)
                == crate::composer::ButtonState::Send,
    );
    let old = state.get_rows();
    let totals = file_edit_totals(
        &rows
            .iter()
            .map(|r| (r.kind == RowKind::FileEdit, r.text.as_str()))
            .collect::<Vec<_>>(),
    );
    let mut previous_file = false;
    let mut new: Vec<ui::ThreadRowView> = rows
        .into_iter()
        .enumerate()
        .map(|(index, r)| {
            let is_file = r.kind == RowKind::FileEdit;
            let first_file = is_file && !previous_file;
            previous_file = is_file;
            let (path, added, removed) = if is_file {
                file_edit_fields(&r.text).unwrap_or((r.text.as_str(), "", ""))
            } else {
                ("", "", "")
            };
            let (path, added, removed) = (path.to_owned(), added.to_owned(), removed.to_owned());
            ui::ThreadRowView {
                path: path.into(),
                added: added.into(),
                removed: removed.into(),
                first_file,
                total_added: totals[index]
                    .map(|(a, _)| format!("+{a}"))
                    .unwrap_or_default()
                    .into(),
                total_removed: totals[index]
                    .map(|(_, r)| format!("−{r}"))
                    .unwrap_or_default()
                    .into(),
                kind: if r.kind == RowKind::Tool && is_command_tool(&r.text) {
                    "Command".into()
                } else {
                    format!("{:?}", r.kind).into()
                },
                seq: r.seq.map(|s| s.to_string()).unwrap_or_default().into(),
                text: if r.kind == RowKind::Loading {
                    crate::i18n::text(model.language, "hist.loading").into()
                } else if r.kind == RowKind::HistoryError {
                    crate::i18n::text(model.language, "hist.loadFailed").into()
                } else if r.kind == RowKind::LoadMore {
                    crate::i18n::text(model.language, "hist.loadMore").into()
                } else if r.kind == RowKind::ShellOutputLoad {
                    crate::i18n::text(model.language, "shell.outputLoad").into()
                } else if r.kind == RowKind::ShellOutputMore {
                    crate::i18n::text(model.language, "shell.outputMore").into()
                } else if r.kind == RowKind::ShellOutputFirst {
                    crate::i18n::text(model.language, "shell.outputFirst").into()
                } else if r.kind == RowKind::ShellOutputLoading {
                    crate::i18n::text(model.language, "hist.loading").into()
                } else if r.kind == RowKind::ShellOutputError {
                    crate::i18n::text(model.language, "shell.outputError").into()
                } else if r.kind == RowKind::ShellOutputTruncated {
                    crate::i18n::text(model.language, "shell.truncated").into()
                } else if r.kind == RowKind::ShellOutputPageNotice {
                    crate::i18n::text(model.language, "shell.outputPageNotice").into()
                } else if r.kind == RowKind::ChatFailed {
                    format!(
                        "{}{}",
                        crate::i18n::text(model.language, "chat.statusFailed"),
                        model
                            .main
                            .thread
                            .chat_outcomes
                            .get(session)
                            .and_then(|(_, error)| error.as_ref())
                            .map(|error| format!(
                                ": {}",
                                crate::i18n::text(model.language, error_key(error.code))
                            ))
                            .unwrap_or_default()
                    )
                    .into()
                } else if r.kind == RowKind::ChatAborted {
                    crate::i18n::text(model.language, "chat.statusAborted").into()
                } else if r.kind == RowKind::ShellAborted {
                    crate::i18n::text(model.language, "shell.aborted").into()
                } else if matches!(r.kind, RowKind::ShellOk | RowKind::ShellErr) {
                    crate::i18n::text(model.language, "shell.exit")
                        .replace("{code}", &r.text)
                        .into()
                } else if r.kind == RowKind::Tool && is_command_tool(&r.text) {
                    r.text.trim_start().to_owned().into()
                } else {
                    r.text.into()
                },
            }
        })
        .collect();
    let notes = model.main.files.conflict_notes(session);
    if !notes.is_empty() {
        new.retain(|row| row.kind != "Empty");
        new.extend(notes.iter().map(|note| {
            ui::ThreadRowView {
                kind: "ConflictNote".into(),
                text: crate::i18n::text(model.language, note.resolution.message_key())
                    .replace("{path}", &note.path)
                    .into(),
                ..Default::default()
            }
        }));
    }
    if old.row_count() == new.len()
        && new.iter().enumerate().all(|(i, r)| {
            old.row_data(i).is_some_and(|v| {
                v.kind == r.kind
                    && v.text == r.text
                    && v.seq == r.seq
                    && v.first_file == r.first_file
                    && v.total_added == r.total_added
                    && v.total_removed == r.total_removed
            })
        })
    {
        return;
    }
    if let Some(existing) = old.as_any().downcast_ref::<VecModel<ui::ThreadRowView>>() {
        let equal = |a: &ui::ThreadRowView, b: &ui::ThreadRowView| {
            a.kind == b.kind
                && a.text == b.text
                && a.seq == b.seq
                && a.first_file == b.first_file
                && a.total_added == b.total_added
                && a.total_removed == b.total_removed
        };
        let mut prefix = 0;
        while prefix < old.row_count()
            && prefix < new.len()
            && old
                .row_data(prefix)
                .is_some_and(|row| equal(&row, &new[prefix]))
        {
            prefix += 1;
        }
        let mut suffix = 0;
        while suffix < old.row_count() - prefix
            && suffix < new.len() - prefix
            && old
                .row_data(old.row_count() - 1 - suffix)
                .is_some_and(|row| equal(&row, &new[new.len() - 1 - suffix]))
        {
            suffix += 1;
        }
        let y = state.get_scroll_y();
        let was_empty = old.row_count() == 1 && old.row_data(0).is_some_and(|r| r.kind == "Empty");
        let follow = should_follow(
            if was_empty { 0 } else { old.row_count() },
            new.len(),
            prefix,
            y,
            state.get_scroll_height(),
            state.get_visible_height(),
        );
        for _ in prefix..old.row_count() - suffix {
            existing.remove(prefix);
        }
        for (offset, row) in new[prefix..new.len() - suffix].iter().cloned().enumerate() {
            existing.insert(prefix + offset, row);
        }
        if follow {
            let weak = window.as_weak();
            slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                if let Some(window) = weak.upgrade() {
                    let state = window.global::<ui::ThreadState>();
                    if state.get_scroll_y() == y {
                        state.set_scroll_y(
                            -(state.get_scroll_height() - state.get_visible_height()).max(0.0),
                        );
                    }
                }
            });
        }
    } else {
        state.set_rows(ModelRc::from(Rc::new(VecModel::from(new))));
        let weak = window.as_weak();
        slint::Timer::single_shot(std::time::Duration::ZERO, move || {
            if let Some(window) = weak.upgrade() {
                let state = window.global::<ui::ThreadState>();
                state.set_scroll_y(
                    -(state.get_scroll_height() - state.get_visible_height()).max(0.0),
                );
            }
        });
    }
}
