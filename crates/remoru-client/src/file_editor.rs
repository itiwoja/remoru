//! Slint に依存しない、ファイルエディタのキー操作。
use crate::editor::{Buffer, Motion, Pos};

#[derive(Debug, Clone)]
pub struct FileEditor {
    pub buffer: Buffer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    Enter,
    Backspace,
    Delete,
    Left { shift: bool },
    Right { shift: bool },
    Up { shift: bool },
    Down { shift: bool },
    PageUp { shift: bool },
    PageDown { shift: bool },
    Home { shift: bool },
    End { shift: bool },
    DocStart { shift: bool },
    DocEnd { shift: bool },
    SelectAll,
    Copy,
    Cut,
    Tab { shift: bool },
    Save,
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Handled,
    Copy(String),
    Save,
}

impl FileEditor {
    pub fn new(text: &str) -> Self {
        Self {
            buffer: Buffer::from_text(text),
        }
    }
    pub fn paste(&mut self, text: &str) {
        self.buffer.insert(text);
    }
    pub fn key(&mut self, key: Key) -> Outcome {
        match key {
            Key::Enter => self.buffer.newline(),
            Key::Backspace => self.buffer.backspace(),
            Key::Delete => self.buffer.delete_forward(),
            Key::Left { shift } => self.buffer.move_cursor(Motion::Left, shift),
            Key::Right { shift } => self.buffer.move_cursor(Motion::Right, shift),
            Key::Up { shift } => self.buffer.move_cursor(Motion::Up, shift),
            Key::Down { shift } => self.buffer.move_cursor(Motion::Down, shift),
            Key::PageUp { shift } => self.buffer.move_cursor(Motion::PageUp(20), shift),
            Key::PageDown { shift } => self.buffer.move_cursor(Motion::PageDown(20), shift),
            Key::Home { shift } => self.buffer.move_cursor(Motion::Home, shift),
            Key::End { shift } => self.buffer.move_cursor(Motion::End, shift),
            Key::DocStart { shift } => self.buffer.move_cursor(Motion::DocStart, shift),
            Key::DocEnd { shift } => self.buffer.move_cursor(Motion::DocEnd, shift),
            Key::SelectAll => self.buffer.select_all(),
            Key::Copy => return Outcome::Copy(self.buffer.selected_text().unwrap_or_default()),
            Key::Cut => return Outcome::Copy(self.buffer.cut().unwrap_or_default()),
            Key::Tab { shift } => self.buffer.indent(shift),
            Key::Save => return Outcome::Save,
            Key::Text(text) => self.buffer.insert(&text),
        }
        Outcome::Handled
    }
}

/// 行の TextInput に今あるべき `(cursor, anchor)`（バイト位置）。
/// 複数行の選択は、見えている各行にかかる範囲を Buffer と同じ向きで映す。
/// 選択にかからず、カーソルのある行でもない行は None（何も決まっていない）。
pub fn input_selection(buffer: &Buffer, line: usize) -> Option<(usize, usize)> {
    let cursor = buffer.cursor();
    if let (Some(part), Some((_, end))) = (buffer.line_selection(line), buffer.selection()) {
        let forward = cursor == end;
        return Some(if forward {
            (part.end, part.start)
        } else {
            (part.start, part.end)
        });
    }
    (cursor.line == line).then_some((cursor.col, cursor.col))
}

/// 行の TextInput からの通知 `(line, cursor, anchor)` を取り込む。
/// Buffer から求めた「あるべき姿」と同じなら、プログラムの変更（または遅れて届く通知）なので無視する。
/// 違えば利用者の操作（クリック・ドラッグ・同じ位置のクリックによる選択の解除）として Buffer に反映し、true を返す。
pub fn apply_input_cursor(buffer: &mut Buffer, line: usize, cursor: usize, anchor: usize) -> bool {
    if line >= buffer.line_count() || input_selection(buffer, line) == Some((cursor, anchor)) {
        return false;
    }
    buffer.set_cursor(Pos { line, col: anchor }, false);
    if cursor != anchor {
        buffer.set_cursor(Pos { line, col: cursor }, true);
    }
    true
}

/// IME の変換が始まったとき、選択があれば先に消す（一般的なエディタと同じ）。消したら true。
pub fn ime_start(buffer: &mut Buffer) -> bool {
    if buffer.selection().is_none() {
        return false;
    }
    buffer.insert("");
    true
}
