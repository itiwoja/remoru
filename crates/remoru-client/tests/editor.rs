use remoru_client::editor::{Buffer, LineDiff, Motion, Pos, line_diff};
use std::time::{Duration, Instant};

fn p(line: usize, col: usize) -> Pos {
    Pos { line, col }
}

#[test]
fn roundtrip_and_replace() {
    let mut b = Buffer::from_text("あ\r\nb\r\n");
    assert_eq!(b.text(), "あ\r\nb\r\n");
    assert_eq!(b.line_count(), 3);
    b.replace_line(1, "x\ny", 1);
    assert_eq!(b.text(), "あ\r\nx\r\ny\r\n");
    assert_eq!(b.cursor(), p(1, 1));
    b.reset_text("z\n");
    assert_eq!(b.text(), "z\n");
}

#[test]
fn editing_selection_and_movement() {
    let mut b = Buffer::from_text("abc\ndef");
    b.set_cursor(p(0, 1), false);
    b.insert("X\r\nY");
    assert_eq!(b.text(), "aX\nYbc\ndef");
    b.backspace();
    assert_eq!(b.text(), "aX\nbc\ndef");
    b.backspace();
    assert_eq!(b.text(), "aXbc\ndef");
    b.set_cursor(p(0, 4), false);
    b.delete_forward();
    assert_eq!(b.text(), "aXbcdef");
    b.set_cursor(p(0, 2), false);
    b.newline();
    b.move_cursor(Motion::Left, true);
    assert_eq!(b.selected_text().as_deref(), Some("\n"));
    assert!(b.line_selection(0).unwrap().to_eol);
    assert_eq!(b.cut().as_deref(), Some("\n"));
    assert_eq!(b.text(), "aXbcdef");
    b.select_all();
    b.insert("ok");
    assert_eq!(b.text(), "ok");
}

#[test]
fn vertical_width_and_boundaries() {
    let mut b = Buffer::from_text("a界b\n12345\na界b");
    b.set_cursor(p(0, 4), false);
    b.move_cursor(Motion::Down, false);
    assert_eq!(b.cursor(), p(1, 3));
    b.move_cursor(Motion::Down, false);
    assert_eq!(b.cursor(), p(2, 4));
    b.move_cursor(Motion::Up, true);
    assert_eq!(b.selection(), Some((p(1, 3), p(2, 4))));
    b.move_cursor(Motion::Left, false);
    assert_eq!(b.cursor(), p(1, 3));
}

#[test]
fn indent_matches_web() {
    let mut b = Buffer::from_text("abc\ndef\nghi");
    b.set_cursor(p(0, 1), false);
    b.indent(false);
    assert_eq!(b.text(), "a  bc\ndef\nghi");
    b.set_cursor(p(0, 1), false);
    b.set_cursor(p(2, 0), true);
    b.indent(false);
    assert_eq!(b.text(), "  a  bc\n  def\nghi");
    assert_eq!(b.selection(), Some((p(0, 3), p(2, 0))));
    b.indent(true);
    assert_eq!(b.text(), "a  bc\ndef\nghi");
    assert_eq!(b.selection(), Some((p(0, 1), p(2, 0))));
    let mut c = Buffer::from_text("\tfoo");
    c.set_cursor(p(0, 2), false);
    c.indent(true);
    assert_eq!(c.text(), "foo");
    assert_eq!(c.cursor(), p(0, 1));
}

#[test]
fn diff_matches_web() {
    assert_eq!(
        line_diff("a\nb\nc\n", "a\nx\nc\ny\n"),
        LineDiff {
            added: vec![1, 3],
            add: 2,
            del: 1
        }
    );
    assert_eq!(
        line_diff("", "\n"),
        LineDiff {
            added: vec![0],
            add: 1,
            del: 0
        }
    );
    assert_eq!(line_diff("a\n", "a"), LineDiff::default());
}

#[test]
fn large_buffer_edits_are_local() {
    let mut b =
        Buffer::from_text(&"01234567890123456789012345678901234567890123456789\n".repeat(40_000));
    b.set_cursor(p(20_000, 20), false);
    let start = Instant::now();
    for _ in 0..1000 {
        b.insert("x");
        b.backspace();
    }
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn large_buffer_outdent_is_local() {
    let mut b =
        Buffer::from_text(&"  012345678901234567890123456789012345678901234567\n".repeat(40_000));
    let start = Instant::now();
    for _ in 0..1000 {
        b.replace_line(39_999, "  abc", 4);
        b.indent(true);
        assert_eq!(b.line(39_999), "abc");
        assert_eq!(b.cursor(), p(39_999, 2));
    }
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn large_buffer_noop_outdent_is_local() {
    let mut b =
        Buffer::from_text(&"01234567890123456789012345678901234567890123456789\n".repeat(40_000));
    b.set_cursor(p(39_999, 2), false);
    let start = Instant::now();
    for _ in 0..1000 {
        b.indent(true);
    }
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(b.cursor(), p(39_999, 2));
}

#[test]
fn outdent_cost_does_not_depend_on_preceding_lines() {
    let mut b =
        Buffer::from_text(&"  abcdefghijklmnopqrstuvwxyz012345678901234567890\n".repeat(40_000));
    let measure = |b: &mut Buffer, line| {
        let start = Instant::now();
        for _ in 0..1000 {
            b.replace_line(line, "  abc", 4);
            b.indent(true);
            b.indent(true);
        }
        start.elapsed()
    };
    let near_start = measure(&mut b, 1);
    let near_end = measure(&mut b, 39_999);
    assert!(
        near_end < near_start * 50 + Duration::from_millis(30),
        "start: {near_start:?}, end: {near_end:?}"
    );
}

#[test]
fn selection_copy_delete_and_navigation() {
    let mut b = Buffer::from_text("あい\nsecond\n終");
    b.set_cursor(p(2, 3), false);
    b.set_cursor(p(0, 3), true);
    assert_eq!(b.selected_text().as_deref(), Some("い\nsecond\n終"));
    assert_eq!(b.line_selection(1).unwrap().end, 6);
    b.delete_forward();
    assert_eq!(b.text(), "あ");
    assert_eq!(b.cursor(), p(0, 3));
    b.move_cursor(Motion::DocStart, false);
    b.move_cursor(Motion::Right, true);
    assert_eq!(b.selected_text().as_deref(), Some("あ"));
    b.move_cursor(Motion::Right, false);
    assert_eq!(b.cursor(), p(0, 3));
}

#[test]
fn indent_selection_edges_and_noop() {
    let mut b = Buffer::from_text("  abc\n\tdef\n ghi");
    b.set_cursor(p(0, 0), false);
    b.set_cursor(p(1, 0), true);
    b.indent(true);
    assert_eq!(b.text(), "abc\n\tdef\n ghi");
    assert_eq!(b.selection(), Some((p(0, 0), p(1, 0))));
    b.indent(true);
    assert_eq!(b.text(), "abc\n\tdef\n ghi");
    b.set_cursor(p(1, 1), false);
    b.set_cursor(p(2, 2), true);
    b.indent(true);
    assert_eq!(b.text(), "abc\ndef\nghi");
    assert_eq!(b.selection(), Some((p(1, 0), p(2, 1))));
}

#[test]
fn outdent_end_can_move_across_newline() {
    let mut b = Buffer::from_text("x\n  界");
    b.set_cursor(p(0, 0), false);
    b.set_cursor(p(1, 1), true);
    b.indent(true);
    assert_eq!(b.text(), "x\n界");
    assert_eq!(b.selection(), Some((p(0, 0), p(0, 1))));
    b.indent(true);
    assert_eq!(b.selection(), Some((p(0, 0), p(0, 1))));
}

#[test]
fn diff_large_multiset_fallback() {
    let before = (0..600).map(|i| format!("{i}\n")).collect::<String>();
    let after = (0..600).rev().map(|i| format!("{i}\n")).collect::<String>();
    assert_eq!(line_diff(&before, &after), LineDiff::default());
}

#[test]
fn clamp_and_change_version() {
    let mut b = Buffer::from_text("a界\r");
    assert_eq!(b.text(), "a界\r");
    b.set_cursor(p(0, 3), false);
    assert_eq!(b.cursor(), p(0, 4));
    let v = b.version();
    b.replace_line(0, "a界\r", 0);
    assert_eq!(b.version(), v);
    b.delete_forward();
    assert!(b.version() > v);
    b.set_cursor(p(100, 100), false);
    assert_eq!(b.cursor(), p(0, 4));
}

#[test]
fn mixed_newlines_roundtrip_after_local_edit() {
    let mut b = Buffer::from_text("a\r\nb\nc\r\n");
    assert_eq!(b.text(), "a\r\nb\nc\r\n");
    b.set_cursor(p(1, 1), false);
    b.insert("!");
    assert_eq!(b.text(), "a\r\nb!\nc\r\n");
    b.set_cursor(p(1, 0), false);
    b.backspace();
    assert_eq!(b.text(), "ab!\nc\r\n");
}
