//! ファイルペインの状態を Slint に反映する。
use crate::{
    app::AppModel,
    file_editor::FileEditor,
    files::{Mark, TreeStatus},
    ui,
};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::rc::Rc;

/// 行 `i` の表示データ。`cursor`・`anchor` は、その行の TextInput に今あるべき位置（無ければ -1）。
pub fn editor_row(buffer: &crate::editor::Buffer, i: usize, added: bool) -> ui::FileEditorRow {
    let (cursor, anchor) =
        crate::file_editor::input_selection(buffer, i).map_or((-1, -1), |(c, a)| {
            (
                i32::try_from(c).unwrap_or(i32::MAX),
                i32::try_from(a).unwrap_or(i32::MAX),
            )
        });
    ui::FileEditorRow {
        text: buffer.line(i).into(),
        selected: buffer.line_selection(i).is_some(),
        added,
        cursor,
        anchor,
    }
}

pub fn sync(window: &ui::AppWindow, model: &mut AppModel) {
    let files = &model.main.files;
    let state = window.global::<ui::MainState>();
    state.set_file_tree(files.is_viewing_tree());
    let status = match files.tree_status() {
        TreeStatus::NoSession | TreeStatus::Ready => "",
        TreeStatus::Offline => "files.offline",
        TreeStatus::Loading => "hist.loading",
        TreeStatus::Error(key) => key,
        TreeStatus::Empty => "files.empty",
    };
    state.set_file_status(
        if status.is_empty() {
            String::new()
        } else {
            crate::i18n::text(model.language, status)
        }
        .into(),
    );
    let rows = files
        .tree_rows()
        .into_iter()
        .map(|r| ui::FileTreeRow {
            path: r.path.into(),
            name: r.name.into(),
            depth: i32::try_from(r.depth).unwrap_or(i32::MAX),
            directory: r.is_dir,
            opened: r.open,
            mark: match r.mark {
                Mark::Dirty => "●".into(),
                Mark::Modified { stat: Some((a, d)) } => format!("M +{a} −{d}").into(),
                Mark::Modified { stat: None } => "M".into(),
                Mark::None if r.dot => "●".into(),
                Mark::None => "".into(),
            },
        })
        .collect::<Vec<_>>();
    state.set_file_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
    let context = model
        .main
        .sidebar
        .selected
        .as_ref()
        .map(|sel| {
            let repo = model
                .main
                .sidebar
                .repos
                .iter()
                .find(|r| r.repo_id == sel.repo_id)
                .map(|r| r.name.as_str())
                .unwrap_or("");
            let branch = model
                .main
                .sidebar
                .trees
                .get(&sel.repo_id)
                .and_then(|trees| {
                    trees
                        .iter()
                        .find(|t| t.session_id.as_deref() == Some(sel.session_id.as_str()))
                })
                .map(|t| t.branch.as_str())
                .unwrap_or("");
            format!("{repo}/{branch}")
        })
        .unwrap_or_default();
    state.set_file_context(context.into());
    let path = files
        .open
        .as_ref()
        .map(|o| o.path.as_str())
        .or(files.loading.as_deref())
        .or(files.open_error.as_ref().map(|e| e.path.as_str()))
        .unwrap_or("");
    state.set_file_path(path.into());
    state.set_file_dirty(
        files
            .open
            .as_ref()
            .is_some_and(|o| files.has_draft(&o.session_id, &o.path)),
    );
    let error = files
        .open_error
        .as_ref()
        .map(|e| e.key)
        .or(files.save_error);
    state.set_file_error(
        error
            .map(|key| crate::i18n::text(model.language, key))
            .unwrap_or_default()
            .into(),
    );
    state.set_file_conflict(files.conflict.is_some());
    state.set_conflict_busy(files.conflict.as_ref().is_some_and(|c| c.busy));
    state.set_conflict_error(
        files
            .conflict
            .as_ref()
            .and_then(|c| c.error)
            .map(|key| {
                format!(
                    "{}: {}",
                    crate::i18n::text(model.language, "files.saveFailed"),
                    crate::i18n::text(model.language, key)
                )
            })
            .unwrap_or_default()
            .into(),
    );
    let Some(open) = &files.open else {
        model.main.file_editor = None;
        state.set_editor_rows(ModelRc::default());
        return;
    };
    let text = files.open_text().unwrap_or("");
    let dirty = files.has_draft(&open.session_id, &open.path);
    let diff = dirty.then(|| crate::editor::line_diff(&open.base_content, text));
    let stat = if let Some(diff) = &diff {
        format!("+{} −{}", diff.add, diff.del)
    } else if let Some((add, del)) = files.open_conversation_stat() {
        format!("+{add} −{del}")
    } else {
        crate::i18n::text(model.language, "files.lines")
            .replace("{n}", &text.split('\n').count().to_string())
    };
    state.set_file_stats(stat.into());
    let needs_reset = model
        .main
        .file_editor
        .as_ref()
        .is_none_or(|(session, path, editor)| {
            session != &open.session_id || path != &open.path || editor.buffer.text() != text
        });
    if needs_reset {
        state.set_editor_selecting(false);
        let editor = FileEditor::new(text);
        let rows = (0..editor.buffer.line_count())
            .map(|i| {
                editor_row(
                    &editor.buffer,
                    i,
                    diff.as_ref()
                        .is_some_and(|d| d.added.binary_search(&i).is_ok()),
                )
            })
            .collect::<Vec<_>>();
        state.set_editor_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
        model.main.file_editor = Some((open.session_id.clone(), open.path.clone(), editor));
    } else {
        let rows = state.get_editor_rows();
        if let Some(rows) = rows.as_any().downcast_ref::<VecModel<ui::FileEditorRow>>() {
            for i in 0..rows.row_count() {
                if let Some(mut row) = rows.row_data(i) {
                    let added = diff
                        .as_ref()
                        .is_some_and(|d| d.added.binary_search(&i).is_ok());
                    if row.added != added {
                        row.added = added;
                        rows.set_row_data(i, row);
                    }
                }
            }
        }
    }
}
