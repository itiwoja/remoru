use remoru_client::{
    editor::Pos,
    file_editor::{FileEditor, Key, Outcome},
};

#[test]
fn cross_line_editing_and_clipboard() {
    let mut e = FileEditor::new("abc\ndef");
    e.buffer.set_cursor(Pos { line: 0, col: 3 }, false);
    assert_eq!(e.key(Key::Enter), Outcome::Handled);
    assert_eq!(e.buffer.text(), "abc\n\ndef");
    e.key(Key::Backspace);
    assert_eq!(e.buffer.text(), "abc\ndef");
    e.key(Key::Down { shift: true });
    assert_eq!(e.key(Key::Copy), Outcome::Copy("\ndef".into()));
    assert_eq!(e.key(Key::Cut), Outcome::Copy("\ndef".into()));
    e.paste("\nx\ny");
    assert_eq!(e.buffer.text(), "abc\nx\ny");
}

#[test]
fn indent_and_save_action() {
    let mut e = FileEditor::new("abc\ndef");
    e.key(Key::SelectAll);
    e.key(Key::Tab { shift: false });
    assert_eq!(e.buffer.text(), "  abc\n  def");
    e.key(Key::Tab { shift: true });
    assert_eq!(e.buffer.text(), "abc\ndef");
    assert_eq!(e.key(Key::Save), Outcome::Save);
}

#[test]
fn key_dispatch_preserves_native_single_line_editing() {
    use remoru_client::wire::files::dispatch_key;
    use slint::platform::Key as S;
    let mut editor = FileEditor::new("abc\ndef");
    assert!(
        dispatch_key(
            &mut editor,
            0,
            3,
            &slint::SharedString::from(S::Return),
            false,
            false,
            false
        )
        .is_some()
    );
    assert_eq!(editor.buffer.text(), "abc\n\ndef");
    assert!(
        dispatch_key(
            &mut editor,
            1,
            0,
            &slint::SharedString::from(S::Backspace),
            false,
            false,
            false
        )
        .is_some()
    );
    assert_eq!(editor.buffer.text(), "abc\ndef");
    assert!(dispatch_key(&mut editor, 0, 1, "x", false, false, false).is_none());
}

#[test]
fn dispatched_selection_navigation_and_indentation() {
    use remoru_client::wire::files::dispatch_key;
    use slint::platform::Key as S;
    let mut e = FileEditor::new("abc\ndef");
    let press = |e: &mut FileEditor, line, col, key: S, ctrl, shift| {
        dispatch_key(
            e,
            line,
            col,
            slint::SharedString::from(key).as_str(),
            ctrl,
            shift,
            false,
        )
    };
    assert!(press(&mut e, 0, 3, S::RightArrow, false, true).is_some());
    assert_eq!(e.buffer.selected_text().as_deref(), Some("\n"));
    assert!(press(&mut e, 1, 0, S::DownArrow, false, true).is_some());
    assert!(press(&mut e, 1, 0, S::Tab, false, false).is_some());
    assert_eq!(e.buffer.text(), "  abc\ndef");
    let pos = e.buffer.cursor();
    assert!(press(&mut e, pos.line, pos.col, S::Backtab, false, true).is_some());
    assert_eq!(e.buffer.text(), "abc\ndef");
    let pos = e.buffer.cursor();
    assert!(press(&mut e, pos.line, pos.col, S::End, true, false).is_some());
    assert_eq!(e.buffer.cursor(), Pos { line: 1, col: 3 });
    assert!(press(&mut e, 1, 3, S::Home, true, false).is_some());
    assert_eq!(e.buffer.cursor(), Pos { line: 0, col: 0 });
    assert!(press(&mut e, 0, 0, S::PageDown, false, false).is_some());
    assert!(press(&mut e, 1, 0, S::PageUp, false, false).is_some());
    assert!(press(&mut e, 0, 3, S::Delete, false, false).is_some());
    assert_eq!(e.buffer.text(), "abcdef");
}

#[test]
fn home_end_move_within_line_and_ctrl_moves_document() {
    use remoru_client::wire::files::dispatch_key;
    use slint::platform::Key as S;
    let mut e = FileEditor::new("abc\ndef\nghi");
    e.buffer.set_cursor(Pos { line: 1, col: 1 }, false);
    let key = |e: &mut FileEditor, col, k, ctrl| {
        dispatch_key(
            e,
            1,
            col,
            slint::SharedString::from(k).as_str(),
            ctrl,
            false,
            false,
        )
    };
    assert!(key(&mut e, 1, S::Home, false).is_some());
    assert_eq!(e.buffer.cursor(), Pos { line: 1, col: 0 });
    assert!(key(&mut e, 0, S::End, false).is_some());
    assert_eq!(e.buffer.cursor(), Pos { line: 1, col: 3 });
    assert!(key(&mut e, 3, S::Home, true).is_some());
    assert_eq!(e.buffer.cursor(), Pos { line: 0, col: 0 });
}

#[test]
fn input_selection_mirrors_buffer_onto_each_line() {
    use remoru_client::file_editor::input_selection;
    let mut e = FileEditor::new("abc\ndef\nghi");
    e.buffer.set_cursor(Pos { line: 0, col: 1 }, false);
    // 選択なし：カーソルの行だけ (cursor, anchor)。
    assert_eq!(input_selection(&e.buffer, 0), Some((1, 1)));
    assert_eq!(input_selection(&e.buffer, 1), None);
    // 前向きの選択。
    e.buffer.set_cursor(Pos { line: 2, col: 2 }, true);
    assert_eq!(input_selection(&e.buffer, 0), Some((3, 1)));
    assert_eq!(input_selection(&e.buffer, 1), Some((3, 0)));
    assert_eq!(input_selection(&e.buffer, 2), Some((2, 0)));
    // 後ろ向きの選択（カーソルが先頭側）。
    e.buffer.set_cursor(Pos { line: 2, col: 2 }, false);
    e.buffer.set_cursor(Pos { line: 0, col: 1 }, true);
    assert_eq!(input_selection(&e.buffer, 0), Some((1, 3)));
    assert_eq!(input_selection(&e.buffer, 2), Some((0, 2)));
}

#[test]
fn input_cursor_event_is_ignored_when_it_matches_the_buffer() {
    use remoru_client::file_editor::apply_input_cursor;
    let mut e = FileEditor::new("abc\ndef");
    e.key(Key::SelectAll);
    let sel = e.buffer.selection();
    // プログラムの変更（Buffer と同じ見え方）の通知は何もしない。
    assert!(!apply_input_cursor(&mut e.buffer, 0, 3, 0));
    assert_eq!(e.buffer.selection(), sel);
    // 同じ位置のクリック（選択がつぶれる通知）は選択を消す。
    assert!(apply_input_cursor(&mut e.buffer, 1, 3, 3));
    assert!(e.buffer.selection().is_none());
    assert_eq!(e.buffer.cursor(), Pos { line: 1, col: 3 });
    // 別の行のクリック。
    assert!(apply_input_cursor(&mut e.buffer, 0, 1, 1));
    assert_eq!(e.buffer.cursor(), Pos { line: 0, col: 1 });
    // ドラッグで選択。
    assert!(apply_input_cursor(&mut e.buffer, 0, 3, 1));
    assert_eq!(
        e.buffer.selection(),
        Some((Pos { line: 0, col: 1 }, Pos { line: 0, col: 3 }))
    );
}

#[test]
fn ime_start_removes_the_selection_first() {
    use remoru_client::file_editor::ime_start;
    let mut e = FileEditor::new("abc\ndef\nghi");
    e.buffer.set_cursor(Pos { line: 0, col: 1 }, false);
    e.buffer.set_cursor(Pos { line: 1, col: 2 }, true);
    assert!(ime_start(&mut e.buffer));
    assert_eq!(e.buffer.text(), "af\nghi");
    assert_eq!(e.buffer.cursor(), Pos { line: 0, col: 1 });
    assert!(!ime_start(&mut e.buffer), "選択が無ければ何もしない");
}
