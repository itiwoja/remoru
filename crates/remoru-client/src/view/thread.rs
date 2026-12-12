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
    let lower = text.to_ascii_lowercase();
    text.starts_with('$')
        || ["bash  ", "shell  ", "execute  "]
            .iter()
            .any(|prefix| lower.starts_with(prefix))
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
    let (rows, shell_status) = merge_shell_status(rows, model, session);
    let state = window.global::<ui::ThreadState>();
    state.set_cwd(worktree_path(model).into());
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
                kind: format!("{:?}", r.kind).into(),
                status: shell_status[index].0.clone().into(),
                status_kind: shell_status[index].1.into(),
                // 行の間とカードの区切りは layout_rows で入れる
                gap: 0.0,
                last: false,
                card_end: false,
                seq: r.seq.map(|s| s.to_string()).unwrap_or_default().into(),
                text: if r.kind == RowKind::Empty {
                    empty_sub(model).into()
                } else if r.kind == RowKind::Loading {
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
                } else if r.kind == RowKind::Tool {
                    tool_body(&r.text).into()
                } else if r.kind == RowKind::ShellLine {
                    r.text
                        .strip_suffix('\n')
                        .unwrap_or(&r.text)
                        .to_owned()
                        .into()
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
    layout_rows(&mut new);
    if old.row_count() == new.len()
        && new.iter().enumerate().all(|(i, r)| {
            old.row_data(i).is_some_and(|v| {
                v.kind == r.kind
                    && v.text == r.text
                    && v.seq == r.seq
                    && v.first_file == r.first_file
                    && v.total_added == r.total_added
                    && v.total_removed == r.total_removed
                    && same_layout(&v, r)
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
                && same_layout(a, b)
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
        // 空・読み込み中からの切り替えは開き直しなので、最新（いちばん下）を見せる（モックの renderThread と同じ）
        let was_empty = old.row_count() == 1
            && old
                .row_data(0)
                .is_some_and(|r| r.kind == "Empty" || r.kind == "Loading");
        // 空の画面では ListView が無く、高さの値は前のスレッドのままなので、開き直しは必ず下へ寄せる
        let follow = was_empty
            || should_follow(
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
            // ListView は行の高さを描くときに測るので、全体の高さが決まるまで少し待ってもう一度下へ寄せる
            for delay in [0u64, 60, 200] {
                let weak = window.as_weak();
                slint::Timer::single_shot(std::time::Duration::from_millis(delay), move || {
                    if let Some(window) = weak.upgrade() {
                        let state = window.global::<ui::ThreadState>();
                        let current = state.get_scroll_y();
                        let bottom =
                            -(state.get_scroll_height() - state.get_visible_height()).max(0.0);
                        if current == y || was_empty || (delay > 0 && current > bottom) {
                            state.set_scroll_y(bottom);
                        }
                    }
                });
            }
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

fn same_layout(a: &ui::ThreadRowView, b: &ui::ThreadRowView) -> bool {
    a.gap == b.gap
        && a.last == b.last
        && a.card_end == b.card_end
        && a.status == b.status
        && a.status_kind == b.status_kind
}

/// コマンドを実行のカードの本文。シェル系は「$ コマンド」、ほかは「ツール名 対象」
fn tool_body(text: &str) -> String {
    let text = text.trim_start();
    let (name, summary) = text.split_once("  ").unwrap_or((text, ""));
    if text.starts_with('$') {
        text.to_owned()
    } else if is_command_tool(text) {
        format!("$ {summary}")
    } else if summary.is_empty() {
        name.to_owned()
    } else {
        format!("{name} {summary}")
    }
}

/// シェルの終了状態（ShellOk / ShellErr / ShellAborted の行）を、モックと同じく見出しの右に出すため
/// 見出しの行へまとめる。終了の行がない見出しは、履歴の状態か、実行中として扱う。
/// 戻り値の 2 つめは行ごとの（表示する文字, 種類 ok / err / run / abort / ""）。
fn merge_shell_status(
    rows: Vec<crate::thread::rows::ThreadRow>,
    model: &crate::app::AppModel,
    session: &str,
) -> (
    Vec<crate::thread::rows::ThreadRow>,
    Vec<(String, &'static str)>,
) {
    let member = |k: RowKind| {
        matches!(
            k,
            RowKind::ShellLine
                | RowKind::ShellFoot
                | RowKind::ShellOk
                | RowKind::ShellErr
                | RowKind::ShellAborted
                | RowKind::ShellOutputLoad
                | RowKind::ShellOutputMore
                | RowKind::ShellOutputFirst
                | RowKind::ShellOutputLoading
                | RowKind::ShellOutputError
                | RowKind::ShellOutputTruncated
                | RowKind::ShellOutputPageNotice
        )
    };
    let mut out = Vec::with_capacity(rows.len());
    let mut status = Vec::with_capacity(rows.len());
    let mut i = 0;
    while i < rows.len() {
        if rows[i].kind != RowKind::ShellHead {
            out.push(rows[i].clone());
            status.push((String::new(), ""));
            i += 1;
            continue;
        }
        let head = rows[i].clone();
        let mut j = i + 1;
        let mut found: Option<(String, &'static str)> = None;
        let mut members = Vec::new();
        while j < rows.len() && member(rows[j].kind) {
            match rows[j].kind {
                RowKind::ShellOk => found = Some((format!("exit {}", rows[j].text), "ok")),
                RowKind::ShellErr => found = Some((format!("exit {}", rows[j].text), "err")),
                RowKind::ShellAborted => {
                    found = Some((
                        crate::i18n::text(model.language, "shell.aborted").to_string(),
                        "abort",
                    ))
                }
                _ => members.push(rows[j].clone()),
            }
            j += 1;
        }
        let found = found.unwrap_or_else(|| {
            use remoru_protocol::hist::HistStatus;
            let msg = head
                .seq
                .and_then(|seq| model.main.thread.history.iter().find(|m| m.seq == seq));
            match msg {
                Some(m) if m.status == HistStatus::Running => (String::new(), "run"),
                Some(m) if m.status == HistStatus::Interrupted => (
                    crate::i18n::text(model.language, "shell.aborted").to_string(),
                    "abort",
                ),
                Some(m) => match m.exit_code {
                    Some(0) => ("exit 0".to_owned(), "ok"),
                    Some(code) => (format!("exit {code}"), "err"),
                    None => (String::new(), ""),
                },
                None => {
                    let live = model
                        .main
                        .thread
                        .live_shells
                        .get(session)
                        .is_some_and(|run| run.status.is_none());
                    if live {
                        (String::new(), "run")
                    } else {
                        (String::new(), "")
                    }
                }
            }
        });
        out.push(head);
        status.push(found);
        for m in members {
            out.push(m);
            status.push((String::new(), ""));
        }
        i = j;
    }
    (out, status)
}

/// 行の間・カードの区切り（モックの .thread-inner の gap 24px、.msg-ai の gap 12px）
fn layout_rows(rows: &mut [ui::ThreadRowView]) {
    let ai = |k: &str| matches!(k, "AiText" | "Tool" | "FileEdit" | "Thinking");
    let shell_member = |k: &str| {
        matches!(
            k,
            "ShellLine"
                | "ShellOutputLoad"
                | "ShellOutputMore"
                | "ShellOutputFirst"
                | "ShellOutputLoading"
                | "ShellOutputError"
                | "ShellOutputTruncated"
                | "ShellOutputPageNotice"
        )
    };
    let n = rows.len();
    for i in 0..n {
        let kind = rows[i].kind.to_string();
        let prev = (i > 0).then(|| (rows[i - 1].kind.to_string(), rows[i - 1].seq.clone()));
        let next = rows.get(i + 1).map(|r| r.kind.to_string());
        let continues = match (&prev, kind.as_str()) {
            (Some((p, _)), "FileEdit") => p == "FileEdit",
            (Some((p, _)), k) if shell_member(k) => p == "ShellHead" || shell_member(p),
            _ => false,
        };
        rows[i].gap = if i == 0 || continues {
            0.0
        } else if prev
            .as_ref()
            .is_some_and(|(p, seq)| ai(p) && ai(&kind) && *seq == rows[i].seq)
        {
            12.0
        } else {
            24.0
        };
        rows[i].last = i + 1 == n;
        // カードの区切りの先頭：ファイルの行の先頭（既に first_file）と、出力の先頭
        if shell_member(&kind) {
            rows[i].first_file = prev.as_ref().is_some_and(|(p, _)| p == "ShellHead");
        }
        rows[i].card_end = match kind.as_str() {
            "FileEdit" => next.as_deref() != Some("FileEdit"),
            "ShellHead" => !next.as_deref().is_some_and(shell_member),
            k if shell_member(k) => !next.as_deref().is_some_and(shell_member),
            _ => false,
        };
    }
}

/// 実行先として出す「リポジトリ名/ブランチ」（Web の resolveWorktreeCwd と同じ）
fn worktree_path(model: &crate::app::AppModel) -> String {
    let Some(selected) = model.main.sidebar.selected.as_ref() else {
        return String::new();
    };
    let repo = model
        .main
        .sidebar
        .repos
        .iter()
        .find(|r| r.repo_id == selected.repo_id);
    let branch = model
        .main
        .sidebar
        .trees
        .get(&selected.repo_id)
        .and_then(|trees| {
            trees
                .iter()
                .find(|t| t.session_id.as_deref() == Some(selected.session_id.as_str()))
        })
        .map(|t| t.branch.clone())
        .unwrap_or_default();
    match repo {
        Some(repo) => format!("{}/{}", repo.name, branch),
        None => branch,
    }
}

/// 空のスレッドの見出しの下に出す一行（モックの `.empty p`、Web の `renderEmptyThread` と同じ）。
/// 「<ホスト名> の <リポジトリ名>/<ブランチ> で作業します」
fn empty_sub(model: &crate::app::AppModel) -> String {
    if model.main.sidebar.selected.is_none() {
        return String::new();
    }
    let path = worktree_path(model);
    let host = model
        .current_host_name()
        .map(|h| h.to_string())
        .unwrap_or_else(|| crate::i18n::text(model.language, "app.name").to_string());
    crate::i18n::format(
        model.language,
        "chat.emptySub",
        &[("host", &host), ("path", &path)],
    )
}
