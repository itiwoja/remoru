//! ファイルペインのコールバック。
use super::{
    Ctx,
    sidebar::{now_ms, send},
};
use crate::{app::AppModel, main_model::Cx as ModelCx, ui, view};
use slint::{ComponentHandle, Model, VecModel};

/// Map the key event before the single-line input handles it.
pub fn dispatch_key(
    editor: &mut crate::file_editor::FileEditor,
    line: usize,
    col: usize,
    text: &str,
    control: bool,
    shift: bool,
    alt: bool,
) -> Option<crate::file_editor::Outcome> {
    use crate::file_editor::Key;
    use slint::platform::Key as S;
    if alt {
        return None;
    }
    let special = |key: S| text == slint::SharedString::from(key).as_str();
    let cursor = editor.buffer.cursor();
    if cursor.line != line || cursor.col != col {
        editor
            .buffer
            .set_cursor(crate::editor::Pos { line, col }, false);
    }
    let selected = editor.buffer.selection().is_some();
    let key = if control && text.eq_ignore_ascii_case("a") {
        Key::SelectAll
    } else if control && text.eq_ignore_ascii_case("s") {
        Key::Save
    } else if control && text.eq_ignore_ascii_case("c") && selected {
        Key::Copy
    } else if control && text.eq_ignore_ascii_case("x") && selected {
        Key::Cut
    } else if control && special(S::Home) {
        Key::DocStart { shift }
    } else if control && special(S::End) {
        Key::DocEnd { shift }
    } else if control {
        return None;
    } else if special(S::Return) {
        Key::Enter
    } else if special(S::Backspace) && (selected || col == 0) {
        Key::Backspace
    } else if special(S::Delete) && (selected || col == editor.buffer.line(line).len()) {
        Key::Delete
    } else if special(S::UpArrow) {
        Key::Up { shift }
    } else if special(S::DownArrow) {
        Key::Down { shift }
    } else if special(S::PageUp) {
        Key::PageUp { shift }
    } else if special(S::PageDown) {
        Key::PageDown { shift }
    } else if special(S::Home) {
        Key::Home { shift }
    } else if special(S::End) {
        Key::End { shift }
    } else if special(S::LeftArrow) && (shift || selected || col == 0) {
        Key::Left { shift }
    } else if special(S::RightArrow) && (shift || selected || col == editor.buffer.line(line).len())
    {
        Key::Right { shift }
    } else if special(S::Tab) || special(S::Backtab) {
        Key::Tab {
            shift: shift || special(S::Backtab),
        }
    } else if selected
        && !text
            .chars()
            .any(|ch| ch.is_control() || ('\u{e000}'..='\u{f8ff}').contains(&ch))
        && !text.is_empty()
    {
        Key::Text(text.to_owned())
    } else {
        return None;
    };
    Some(editor.key(key))
}

pub fn bind(window: &ui::AppWindow, ctx: &Ctx) {
    let weak = window.as_weak();
    let c = ctx.clone();
    window
        .global::<ui::MainState>()
        .on_file_action(move |action, path| {
            let Ok(mut model) = c.model.lock() else {
                return;
            };
            let AppModel { main, config, .. } = &mut *model;
            let mut cx = ModelCx {
                tracker: &mut main.tracker,
                config,
                now_ms: now_ms(),
                effects: vec![],
            };
            match action.as_str() {
                "directory" => main.files.toggle_dir(path.as_str(), &mut cx),
                "open" => main.files.open_file(path.as_str(), &mut cx),
                "back" => main.files.back_to_tree(&mut cx),
                "overwrite" => main.files.conflict_overwrite(&mut cx),
                "reload" => main.files.conflict_reload(),
                "cancel" => main.files.conflict_cancel(),
                _ => {}
            }
            send(&c, cx.effects);
            if let Some(window) = weak.upgrade() {
                view::files::sync(&window, &mut model);
            }
        });
    let c = ctx.clone();
    let weak = window.as_weak();
    window
        .global::<ui::MainState>()
        .on_file_cursor(move |line, cursor, anchor| {
            let Ok(mut model) = c.model.lock() else {
                return;
            };
            if let Some(window) = weak.upgrade() {
                apply_cursor_event(
                    &window,
                    &mut model,
                    usize::try_from(line).unwrap_or(usize::MAX),
                    usize::try_from(cursor).unwrap_or(0),
                    usize::try_from(anchor).unwrap_or(0),
                );
            }
        });
    let c = ctx.clone();
    let weak = window.as_weak();
    window
        .global::<ui::MainState>()
        .on_file_press(move |line, cols, shift| {
            let Ok(mut model) = c.model.lock() else {
                return;
            };
            if let Some(window) = weak.upgrade() {
                pointer_to(&window, &mut model, line, 0, cols, shift);
            }
        });
    let c = ctx.clone();
    let weak = window.as_weak();
    window
        .global::<ui::MainState>()
        .on_file_drag(move |line, delta, cols| {
            let Ok(mut model) = c.model.lock() else {
                return;
            };
            if let Some(window) = weak.upgrade() {
                pointer_to(&window, &mut model, line, delta, cols, true);
            }
        });
    let c = ctx.clone();
    let weak = window.as_weak();
    window
        .global::<ui::MainState>()
        .on_file_ime_start(move |line| {
            let Ok(mut model) = c.model.lock() else {
                return;
            };
            if let Some(window) = weak.upgrade() {
                start_composition(&window, &mut model, usize::try_from(line).unwrap_or(0));
            }
        });
    let c = ctx.clone();
    let weak = window.as_weak();
    window
        .global::<ui::MainState>()
        .on_file_edited(move |line, text, cursor| {
            let Ok(mut model) = c.model.lock() else {
                return;
            };
            if let Some(window) = weak.upgrade() {
                apply_line_edit(
                    &window,
                    &mut model,
                    usize::try_from(line).unwrap_or(usize::MAX),
                    text.as_str(),
                    usize::try_from(cursor).unwrap_or(0),
                );
            }
        });
    let c = ctx.clone();
    let weak = window.as_weak();
    window.global::<ui::MainState>().on_file_key(
        move |line, cursor, anchor, key, control, shift, alt, preedit| {
            if !preedit.is_empty() {
                return false;
            }
            let Ok(mut model) = c.model.lock() else {
                return false;
            };
            let Some((_, _, editor)) = model.main.file_editor.as_mut() else {
                return false;
            };
            let Ok(line) = usize::try_from(line) else {
                return false;
            };
            sync_native_selection(editor, line, cursor, anchor);
            let old_count = editor.buffer.line_count();
            let old_selection = editor.buffer.selection();
            let old_version = editor.buffer.version();
            let Some(outcome) = dispatch_key(
                editor,
                line,
                usize::try_from(cursor).unwrap_or(0),
                key.as_str(),
                control,
                shift,
                alt,
            ) else {
                return false;
            };
            if let Some(window) = weak.upgrade() {
                if let crate::file_editor::Outcome::Copy(text) = &outcome {
                    let state = window.global::<ui::MainState>();
                    state.set_editor_clipboard(text.as_str().into());
                    state.set_editor_copy_epoch(state.get_editor_copy_epoch().wrapping_add(1));
                }
                update_editor(
                    &window,
                    &mut model,
                    old_count,
                    old_selection,
                    old_version,
                    line,
                );
            }
            if outcome == crate::file_editor::Outcome::Save {
                let AppModel { main, config, .. } = &mut *model;
                let mut cx = ModelCx {
                    tracker: &mut main.tracker,
                    config,
                    now_ms: now_ms(),
                    effects: vec![],
                };
                main.files.save(&mut cx);
                send(&c, cx.effects);
            }
            true
        },
    );
    let c = ctx.clone();
    let weak = window.as_weak();
    window
        .global::<ui::MainState>()
        .on_file_paste(move |line, col, anchor, text| {
            let Ok(mut model) = c.model.lock() else {
                return;
            };
            let Some((_, _, editor)) = model.main.file_editor.as_mut() else {
                return;
            };
            sync_native_selection(editor, usize::try_from(line).unwrap_or(0), col, anchor);
            let old_count = editor.buffer.line_count();
            let old_selection = editor.buffer.selection();
            let old_version = editor.buffer.version();
            let line = editor.buffer.cursor().line;
            editor.paste(text.as_str());
            if let Some(window) = weak.upgrade() {
                update_editor(
                    &window,
                    &mut model,
                    old_count,
                    old_selection,
                    old_version,
                    line,
                );
            }
        });
    let weak = window.as_weak();
    let c = ctx.clone();
    let timer = Box::leak(Box::new(slint::Timer::default()));
    timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_millis(200),
        move || {
            if let Some(window) = weak.upgrade()
                && let Ok(mut model) = c.model.lock()
            {
                view::files::sync(&window, &mut model);
            }
        },
    );
}

/// 行 `first..=last` の表示データを Buffer から作り直す（足された行の印は残す）。
fn refresh_rows(
    rows: &VecModel<ui::FileEditorRow>,
    buffer: &crate::editor::Buffer,
    first: usize,
    last: usize,
) {
    let last = last.min(buffer.line_count().saturating_sub(1));
    for i in first..=last {
        let added = rows.row_data(i).is_some_and(|r| r.added);
        rows.set_row_data(i, view::files::editor_row(buffer, i, added));
    }
}

fn bump_sync(state: &ui::MainState) {
    state.set_editor_sync_epoch(state.get_editor_sync_epoch().wrapping_add(1));
}

/// 行の TextInput からのカーソル・選択の通知。Buffer のあるべき姿と違えば利用者の操作として取り込む。
pub fn apply_cursor_event(
    window: &ui::AppWindow,
    model: &mut AppModel,
    line: usize,
    cursor: usize,
    anchor: usize,
) {
    let Some((_, _, editor)) = model.main.file_editor.as_mut() else {
        return;
    };
    let old_selection = editor.buffer.selection();
    let old_line = editor.buffer.cursor().line;
    if !crate::file_editor::apply_input_cursor(&mut editor.buffer, line, cursor, anchor) {
        return;
    }
    let state = window.global::<ui::MainState>();
    let rows = state.get_editor_rows();
    let Some(rows) = rows.as_any().downcast_ref::<VecModel<ui::FileEditorRow>>() else {
        return;
    };
    let buffer = &editor.buffer;
    let new_selection = buffer.selection();
    let mut first = line.min(old_line);
    let mut last = line.max(old_line);
    for (a, b) in [old_selection, new_selection].into_iter().flatten() {
        first = first.min(a.line);
        last = last.max(b.line);
    }
    refresh_rows(rows, buffer, first, last);
    state.set_editor_selecting(new_selection.is_some());
    bump_sync(&state);
}

/// 選択中に行の上で押された（または押したまま動いた）位置を Buffer に反映する。
/// `line` は押された行、`delta` は行をまたぐ行数、`cols` は表示上の列（半角 1 文字 = 1.0）。
/// `extend` が false なら選択を外してカーソルを置く（押した）、true なら選択を広げる（Shift+クリック・ドラッグ）。
fn pointer_to(
    window: &ui::AppWindow,
    model: &mut AppModel,
    line: i32,
    delta: i32,
    cols: f32,
    extend: bool,
) {
    let Some((_, _, editor)) = model.main.file_editor.as_mut() else {
        return;
    };
    let count = editor.buffer.line_count();
    let target = usize::try_from(line.saturating_add(delta).max(0))
        .unwrap_or(0)
        .min(count - 1);
    let width = if cols.is_finite() && cols > 0.0 {
        cols.round() as usize
    } else {
        0
    };
    let col = crate::editor::col_at_width(editor.buffer.line(target), width);
    let old_selection = editor.buffer.selection();
    let old_line = editor.buffer.cursor().line;
    let old_version = editor.buffer.version();
    editor
        .buffer
        .set_cursor(crate::editor::Pos { line: target, col }, extend);
    update_editor(window, model, count, old_selection, old_version, old_line);
}

/// 変換の開始：選択があれば Buffer から消し、行の表示と TextInput を Buffer に合わせる。
pub fn start_composition(window: &ui::AppWindow, model: &mut AppModel, line: usize) {
    let Some((_, _, editor)) = model.main.file_editor.as_mut() else {
        return;
    };
    let old_count = editor.buffer.line_count();
    let old_selection = editor.buffer.selection();
    let old_version = editor.buffer.version();
    if !crate::file_editor::ime_start(&mut editor.buffer) {
        return;
    }
    update_editor(window, model, old_count, old_selection, old_version, line);
}

fn update_editor(
    window: &ui::AppWindow,
    model: &mut AppModel,
    old_count: usize,
    old_selection: Option<(crate::editor::Pos, crate::editor::Pos)>,
    old_version: u64,
    line: usize,
) {
    let Some((session, path, editor)) = model.main.file_editor.as_mut() else {
        return;
    };
    let state = window.global::<ui::MainState>();
    let rows = state.get_editor_rows();
    let Some(rows) = rows.as_any().downcast_ref::<VecModel<ui::FileEditorRow>>() else {
        return;
    };
    let buffer = &editor.buffer;
    let count = buffer.line_count();
    let new_selection = buffer.selection();
    let start = old_selection
        .map_or(line, |(a, _)| a.line.min(line))
        .min(buffer.cursor().line);
    let old_end = old_selection.map_or(line, |(_, b)| b.line.max(line));
    let new_end = new_selection.map_or(buffer.cursor().line, |(_, b)| {
        b.line.max(buffer.cursor().line)
    });
    // 行を消すとき、キーを受けた行（フォーカスのある部品）が残るようにする。
    let first_removed = if line > start { start } else { start + 1 };
    for _ in count..old_count {
        rows.remove(first_removed);
    }
    for i in 0..count.saturating_sub(old_count) {
        rows.insert(start + 1 + i, ui::FileEditorRow::default());
    }
    let end = old_end
        .max(new_end)
        .saturating_add(count.saturating_sub(old_count))
        .min(count - 1);
    refresh_rows(rows, buffer, start, end);
    state.set_editor_selecting(new_selection.is_some());
    // 前の選択にかかっていた行（表示の選択を消す）。行数が変わったあとの位置に直す。
    let pos = buffer.cursor();
    state.set_editor_focus_line(i32::try_from(pos.line).unwrap_or(i32::MAX));
    state.set_editor_focus_epoch(state.get_editor_focus_epoch().wrapping_add(1));
    if buffer.version() != old_version {
        let (session, path, content) = (session.clone(), path.clone(), buffer.text());
        model.main.files.set_draft(&session, &path, &content);
        state.set_file_dirty(model.main.files.has_draft(&session, &path));
    }
}

/// Apply a native single-line edit (typing, IME commit, deletion inside the line) and update only its row.
pub fn apply_line_edit(
    window: &ui::AppWindow,
    model: &mut AppModel,
    line: usize,
    text: &str,
    cursor: usize,
) {
    let Some((session, path, editor)) = model.main.file_editor.as_mut() else {
        return;
    };
    if line >= editor.buffer.line_count() {
        return;
    }
    let old_selection = editor.buffer.selection();
    editor.buffer.replace_line(line, text, cursor);
    let (session, path, content) = (session.clone(), path.clone(), editor.buffer.text());
    model.main.files.set_draft(&session, &path, &content);
    let state = window.global::<ui::MainState>();
    let rows = state.get_editor_rows();
    if let Some(rows) = rows.as_any().downcast_ref::<VecModel<ui::FileEditorRow>>()
        && let Some((_, _, editor)) = model.main.file_editor.as_ref()
    {
        let buffer = &editor.buffer;
        // 行を分けるテキスト（改行を含む入力）は、行数が変わる。
        let (first, last) = old_selection.map_or((line, line), |(a, b)| (a.line, b.line));
        let count = buffer.line_count();
        if count != rows.row_count() {
            rows.set_vec(
                (0..count)
                    .map(|i| view::files::editor_row(buffer, i, false))
                    .collect::<Vec<_>>(),
            );
        } else {
            refresh_rows(rows, buffer, first.min(line), last.max(line));
        }
    }
    state.set_file_dirty(model.main.files.has_draft(&session, &path));
}

fn sync_native_selection(
    editor: &mut crate::file_editor::FileEditor,
    line: usize,
    cursor: i32,
    anchor: i32,
) {
    crate::file_editor::apply_input_cursor(
        &mut editor.buffer,
        line,
        usize::try_from(cursor).unwrap_or(0),
        usize::try_from(anchor).unwrap_or(0),
    );
}
