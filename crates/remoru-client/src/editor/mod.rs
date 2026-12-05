//! 行ごとのエディタの中核（SCR-012）。Slint に依存しない。
//!
//! ファイル表示は1行1要素の `ListView` で描く（docs/design/03_architecture.md「exe の長い文字列」）。
//! 見えている行の TextInput は1行の中の編集（IME を含む）だけを受け持ち、行をまたぐ操作
//! （複数行の選択・行をまたぐカーソル移動・改行と行の結合・複数行の貼り付け・Tab / Shift+Tab）は
//! ここで扱う（docs/design/02_ui.md「exe の注意」）。
//!
//! 位置は (行, 列)。列は行の中の **UTF-8 のバイト位置**（必ず文字の境界）。Slint の TextInput の
//! `cursor-position-byte-offset`・`set-selection-offsets` もバイト位置なので、そのまま渡せる。

/// バッファの中の位置。`col` は行の中の UTF-8 バイト位置（文字の境界）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Pos {
    pub line: usize,
    pub col: usize,
}

/// 行ごとの差分の集計（Web の `lineDiff` と同じ）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LineDiff {
    /// 後の側で足された行（0 始まりの行番号、昇順）
    pub added: Vec<usize>,
    pub add: usize,
    pub del: usize,
}

/// 編集中のテキスト。行の配列と、カーソル・選択の起点を持つ。
#[derive(Debug, Clone)]
pub struct Buffer {
    // E が中身を決める。外から触るのはメソッドだけ。
    lines: Vec<String>,
    crlf: bool,
    endings: Vec<bool>,
    cursor: Pos,
    anchor: Option<Pos>,
    preferred: Option<usize>,
    version: u64,
}

impl Buffer {
    /// テキストから作る。改行は `\n` と `\r\n` を受け付け、`text()` で元の改行コードに戻す。
    /// 末尾の改行の有無も `text()` で保つ。カーソルは先頭、選択なし。
    pub fn from_text(text: &str) -> Self {
        let crlf = text.contains("\r\n");
        Self {
            lines: split_lines(text),
            crlf,
            endings: line_endings(text),
            cursor: Pos::default(),
            anchor: None,
            preferred: None,
            version: 0,
        }
    }
    /// 今の内容（元の改行コード・末尾の改行の有無を保つ）。
    pub fn text(&self) -> String {
        let mut result = String::new();
        for (i, line) in self.lines.iter().enumerate() {
            result.push_str(line);
            if let Some(&crlf) = self.endings.get(i) {
                result.push_str(if crlf { "\r\n" } else { "\n" });
            }
        }
        result
    }
    /// 行数（空のファイルでも 1）。
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }
    /// `i` 行目（改行を含まない）。範囲外は空文字。
    pub fn line(&self, i: usize) -> &str {
        self.lines.get(i).map_or("", String::as_str)
    }
    /// 内容が変わるたびに増える数。view が作り直すかどうかの判断に使う。
    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn cursor(&self) -> Pos {
        self.cursor
    }
    /// 選択範囲（前, 後）。選択が無ければ None（起点とカーソルが同じときも None）。
    pub fn selection(&self) -> Option<(Pos, Pos)> {
        self.anchor
            .filter(|&a| a != self.cursor)
            .map(|a| (a.min(self.cursor), a.max(self.cursor)))
    }
    /// `i` 行目の中で選ばれているバイト範囲（行末の改行まで選ばれていれば `to_eol` が true）。
    /// 選択が無い、またはこの行にかからなければ None。
    pub fn line_selection(&self, i: usize) -> Option<LineSelection> {
        let (start, end) = self.selection()?;
        if i < start.line || i > end.line || (i == end.line && end.col == 0) {
            return None;
        }
        Some(LineSelection {
            start: if i == start.line { start.col } else { 0 },
            end: if i == end.line {
                end.col
            } else {
                self.line(i).len()
            },
            to_eol: i < end.line,
        })
    }

    /// カーソルを置く。`extend` が true なら選択の起点を残す（Shift+クリック）。
    /// 範囲外・文字の途中は最も近い境界に丸める。
    pub fn set_cursor(&mut self, pos: Pos, extend: bool) {
        let pos = self.clamp(pos);
        if extend {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = pos;
        self.preferred = None;
    }
    /// 矢印・Home・End・Ctrl+Home・Ctrl+End。`extend` は Shift。
    /// 上下は、最後に左右へ動かしたときの表示上の列を覚えて保つ（全角は2列）。
    /// 選択があって `extend` が false の左右は、選択の端へ寄せて選択を消す。
    pub fn move_cursor(&mut self, motion: Motion, extend: bool) {
        if !extend
            && matches!(motion, Motion::Left | Motion::Right)
            && let Some((start, end)) = self.selection()
        {
            self.set_cursor(if motion == Motion::Left { start } else { end }, false);
            return;
        }
        let cur = self.cursor;
        let vertical = matches!(
            motion,
            Motion::Up | Motion::Down | Motion::PageUp(_) | Motion::PageDown(_)
        );
        let target = if vertical {
            let width = self
                .preferred
                .unwrap_or_else(|| display_width(&self.lines[cur.line][..cur.col]));
            self.preferred = Some(width);
            let line = match motion {
                Motion::Up => cur.line.saturating_sub(1),
                Motion::Down => (cur.line + 1).min(self.lines.len() - 1),
                Motion::PageUp(n) => cur.line.saturating_sub(n),
                Motion::PageDown(n) => cur.line.saturating_add(n).min(self.lines.len() - 1),
                _ => unreachable!(),
            };
            Pos {
                line,
                col: col_at_width(&self.lines[line], width),
            }
        } else {
            self.preferred = None;
            match motion {
                Motion::Left if cur.col > 0 => Pos {
                    col: self.lines[cur.line][..cur.col]
                        .char_indices()
                        .next_back()
                        .unwrap()
                        .0,
                    ..cur
                },
                Motion::Left if cur.line > 0 => Pos {
                    line: cur.line - 1,
                    col: self.lines[cur.line - 1].len(),
                },
                Motion::Right if cur.col < self.lines[cur.line].len() => Pos {
                    col: cur.col
                        + self.lines[cur.line][cur.col..]
                            .chars()
                            .next()
                            .unwrap()
                            .len_utf8(),
                    ..cur
                },
                Motion::Right if cur.line + 1 < self.lines.len() => Pos {
                    line: cur.line + 1,
                    col: 0,
                },
                Motion::Home => Pos { col: 0, ..cur },
                Motion::End => Pos {
                    col: self.lines[cur.line].len(),
                    ..cur
                },
                Motion::DocStart => Pos::default(),
                Motion::DocEnd => Pos {
                    line: self.lines.len() - 1,
                    col: self.lines.last().unwrap().len(),
                },
                _ => cur,
            }
        };
        if extend {
            self.anchor.get_or_insert(cur);
        } else {
            self.anchor = None;
        }
        self.cursor = target;
    }
    pub fn select_all(&mut self) {
        self.anchor = Some(Pos::default());
        self.cursor = Pos {
            line: self.lines.len() - 1,
            col: self.lines.last().unwrap().len(),
        };
        self.preferred = None;
    }
    /// 選ばれている文字列（改行は `\n`）。選択が無ければ None。
    pub fn selected_text(&self) -> Option<String> {
        let (start, end) = self.selection()?;
        if start.line == end.line {
            return Some(self.lines[start.line][start.col..end.col].to_owned());
        }
        let mut result = self.lines[start.line][start.col..].to_owned();
        for line in &self.lines[start.line + 1..end.line] {
            result.push('\n');
            result.push_str(line);
        }
        result.push('\n');
        result.push_str(&self.lines[end.line][..end.col]);
        Some(result)
    }

    /// 選択を消してから `text` を入れる（貼り付け・1文字の入力の両方）。`\n`・`\r\n` で行を分ける。
    /// カーソルは入れた文字の後ろへ。
    pub fn insert(&mut self, text: &str) {
        let changed = self.remove_selection();
        if text.is_empty() {
            if changed {
                self.version += 1;
            }
            return;
        }
        let parts = split_lines(text);
        let pos = self.cursor;
        if parts.len() == 1 {
            self.lines[pos.line].insert_str(pos.col, &parts[0]);
            self.cursor.col += parts[0].len();
        } else {
            let tail = self.lines[pos.line].split_off(pos.col);
            self.lines[pos.line].push_str(&parts[0]);
            let count = parts.len();
            let last_len = parts.last().unwrap().len();
            let mut rest = parts.into_iter().skip(1).collect::<Vec<_>>();
            rest.last_mut().unwrap().push_str(&tail);
            self.lines.splice(pos.line + 1..pos.line + 1, rest);
            self.endings.splice(
                pos.line..pos.line,
                std::iter::repeat_n(self.crlf, count - 1),
            );
            self.cursor = Pos {
                line: pos.line + count - 1,
                col: last_len,
            };
        }
        self.anchor = None;
        self.preferred = None;
        self.version += 1;
    }
    /// Enter。選択を消してから行を分ける（字下げの引き継ぎはしない。Web と同じ）。
    pub fn newline(&mut self) {
        self.insert("\n");
    }
    /// Backspace。選択があれば消す。行頭なら前の行と結合する。
    pub fn backspace(&mut self) {
        if self.remove_selection() {
            self.version += 1;
            return;
        }
        let p = self.cursor;
        if p.col > 0 {
            let prev = self.lines[p.line][..p.col]
                .char_indices()
                .next_back()
                .unwrap()
                .0;
            self.lines[p.line].replace_range(prev..p.col, "");
            self.cursor.col = prev;
        } else if p.line > 0 {
            let line = self.lines.remove(p.line);
            self.endings.remove(p.line - 1);
            self.cursor = Pos {
                line: p.line - 1,
                col: self.lines[p.line - 1].len(),
            };
            self.lines[p.line - 1].push_str(&line);
        } else {
            return;
        }
        self.preferred = None;
        self.version += 1;
    }
    /// Delete。選択があれば消す。行末なら次の行と結合する。
    pub fn delete_forward(&mut self) {
        if self.remove_selection() {
            self.version += 1;
            return;
        }
        let p = self.cursor;
        if p.col < self.lines[p.line].len() {
            let len = self.lines[p.line][p.col..]
                .chars()
                .next()
                .unwrap()
                .len_utf8();
            self.lines[p.line].replace_range(p.col..p.col + len, "");
        } else if p.line + 1 < self.lines.len() {
            let line = self.lines.remove(p.line + 1);
            self.endings.remove(p.line);
            self.lines[p.line].push_str(&line);
        } else {
            return;
        }
        self.preferred = None;
        self.version += 1;
    }
    /// 選択を切り取る（Ctrl+X）。切り取った文字列を返す。
    pub fn cut(&mut self) -> Option<String> {
        let text = self.selected_text()?;
        self.remove_selection();
        self.version += 1;
        Some(text)
    }
    /// Tab（`shift` が false）/ Shift+Tab。Web の `applyTabIndent` と同じ規則：
    /// 選択が1行の中なら2つの空白を入れる。複数行なら選択にかかる各行の先頭に2つ足す。
    /// Shift+Tab は各行の先頭から「空白2つ」か「空白1つ・タブ1つ」を取る。
    pub fn indent(&mut self, shift: bool) {
        let (start, end) = self.selection().unwrap_or((self.cursor, self.cursor));
        if !shift && start.line == end.line {
            self.insert("  ");
            return;
        }
        let last = if end.line > start.line && end.col == 0 {
            end.line - 1
        } else {
            end.line
        };
        let mut removed = Vec::new();
        for line in &mut self.lines[start.line..=last] {
            if shift {
                let n = if line.starts_with("  ") {
                    2
                } else if line.starts_with([' ', '\t']) {
                    1
                } else {
                    0
                };
                line.drain(..n);
                removed.push(n);
            } else {
                line.insert_str(0, "  ");
                removed.push(0);
            }
        }
        let (new_start, mut new_end) = if shift {
            let first = removed[0].min(start.col);
            let total: usize = removed.iter().sum();
            if total == 0 {
                return;
            }
            let start_pos = Pos {
                line: start.line,
                col: start.col - first,
            };
            // Removing prefixes before the final line already shifts its start.
            // Only the removal on that line can move the end across a newline.
            let end_removed = if end.line <= last {
                removed[end.line - start.line]
            } else {
                0
            };
            let end_pos = if end.col >= end_removed {
                Pos {
                    col: end.col - end_removed,
                    ..end
                }
            } else if end.line == start.line {
                start_pos
            } else {
                let mut remaining = end_removed - end.col;
                let mut line = end.line;
                while line > start.line && remaining > 0 {
                    line -= 1;
                    remaining -= 1; // newline
                    let len = self.lines[line].len();
                    if remaining <= len {
                        break;
                    }
                    remaining -= len;
                }
                Pos {
                    line,
                    col: self.lines[line].len().saturating_sub(remaining),
                }
            };
            (start_pos, self.clamp(end_pos))
        } else {
            (
                Pos {
                    line: start.line,
                    col: start.col + 2,
                },
                Pos {
                    line: end.line,
                    col: if end.line <= last {
                        end.col + 2
                    } else {
                        end.col
                    },
                },
            )
        };
        if new_end < new_start {
            new_end = new_start;
        }
        self.anchor = if new_start == new_end {
            None
        } else {
            Some(new_start)
        };
        self.cursor = new_end;
        self.preferred = None;
        if !shift || removed.iter().any(|&n| n > 0) {
            self.version += 1;
        }
    }
    /// 1行の TextInput で編集された結果を取り込む（IME の確定・1行内の削除など）。
    /// `text` に改行が入っていれば行を分ける。カーソルはその行の `cursor_col` へ。選択は消す。
    pub fn replace_line(&mut self, line: usize, text: &str, cursor_col: usize) {
        if line >= self.lines.len() {
            return;
        }
        let parts = split_lines(text);
        let changed = parts.len() != 1 || parts[0] != self.lines[line];
        self.endings
            .splice(line..line, std::iter::repeat_n(self.crlf, parts.len() - 1));
        self.lines.splice(line..=line, parts);
        self.cursor = self.clamp(Pos {
            line,
            col: cursor_col,
        });
        self.anchor = None;
        self.preferred = None;
        if changed {
            self.version += 1;
        }
    }
    /// 外から内容を差し替える（開き直し）。カーソルはできるだけ同じ行・列に残す。
    pub fn reset_text(&mut self, text: &str) {
        let lines = split_lines(text);
        let crlf = text.contains("\r\n");
        let endings = line_endings(text);
        if self.lines != lines || self.endings != endings {
            self.version += 1;
        }
        self.lines = lines;
        self.crlf = crlf;
        self.endings = endings;
        self.cursor = self.clamp(self.cursor);
        self.anchor = None;
        self.preferred = None;
    }
}

impl Buffer {
    fn clamp(&self, p: Pos) -> Pos {
        let line = p.line.min(self.lines.len() - 1);
        let text = &self.lines[line];
        let col = p.col.min(text.len());
        let mut lo = col;
        while !text.is_char_boundary(lo) {
            lo -= 1;
        }
        let mut hi = col;
        while !text.is_char_boundary(hi) {
            hi += 1;
        }
        Pos {
            line,
            col: if col - lo <= hi - col { lo } else { hi },
        }
    }
    fn remove_selection(&mut self) -> bool {
        let Some((a, b)) = self.selection() else {
            self.anchor = None;
            return false;
        };
        if a.line == b.line {
            self.lines[a.line].replace_range(a.col..b.col, "");
        } else {
            let tail = self.lines[b.line][b.col..].to_owned();
            self.lines[a.line].truncate(a.col);
            self.lines[a.line].push_str(&tail);
            self.lines.drain(a.line + 1..=b.line);
            self.endings.drain(a.line..b.line);
        }
        self.cursor = a;
        self.anchor = None;
        self.preferred = None;
        true
    }
}
fn line_endings(text: &str) -> Vec<bool> {
    text.bytes()
        .enumerate()
        .filter(|&(_, byte)| byte == b'\n')
        .map(|(i, _)| i > 0 && text.as_bytes()[i - 1] == b'\r')
        .collect()
}
fn split_lines(text: &str) -> Vec<String> {
    let mut parts = text.split('\n').peekable();
    let mut lines = Vec::new();
    while let Some(line) = parts.next() {
        lines.push(
            if parts.peek().is_some() {
                line.strip_suffix('\r').unwrap_or(line)
            } else {
                line
            }
            .to_owned(),
        );
    }
    lines
}
fn char_width(c: char) -> usize {
    let n = c as u32;
    if matches!(n, 0x1100..=0x115f | 0x2329..=0x232a | 0x2e80..=0xa4cf | 0xac00..=0xd7a3 | 0xf900..=0xfaff | 0xfe10..=0xfe19 | 0xfe30..=0xfe6f | 0xff01..=0xff60 | 0xffe0..=0xffe6 | 0x1f300..=0x1faff | 0x20000..=0x3fffd)
    {
        2
    } else {
        1
    }
}
fn display_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}
/// 表示上の列（半角 1・全角 2）から、行の中のバイト位置を求める。文字の途中は前の境界。
pub fn col_at_width(s: &str, width: usize) -> usize {
    let mut col = 0;
    for (i, c) in s.char_indices() {
        let next = col + char_width(c);
        if next > width {
            return i;
        }
        col = next;
    }
    s.len()
}

/// 1行の中の選択範囲（バイト位置）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineSelection {
    pub start: usize,
    pub end: usize,
    /// 行末の改行も選択に含まれる（次の行まで選択が続く）
    pub to_eol: bool,
}

/// カーソルの動き。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Motion {
    Left,
    Right,
    Up,
    Down,
    /// 行頭
    Home,
    /// 行末
    End,
    /// 文書の先頭（Ctrl+Home）
    DocStart,
    /// 文書の末尾（Ctrl+End）
    DocEnd,
    /// `n` 行ぶん上下（PageUp / PageDown）
    PageUp(usize),
    PageDown(usize),
}

/// 行ごとの差分（Web の `lineDiff` と同じ結果。LCS、大きいときは多重集合で概算）。
pub fn line_diff(before: &str, after: &str) -> LineDiff {
    if before == after {
        return LineDiff::default();
    }
    fn parse(s: &str) -> Vec<&str> {
        if s.is_empty() {
            vec![]
        } else {
            s.strip_suffix('\n').unwrap_or(s).split('\n').collect()
        }
    }
    let a = parse(before);
    let b = parse(after);
    let mut prefix = 0;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < a.len() - prefix
        && suffix < b.len() - prefix
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let a = &a[prefix..a.len() - suffix];
    let b = &b[prefix..b.len() - suffix];
    let mut added = Vec::new();
    let mut del = 0;
    if a.len().saturating_mul(b.len()) <= 250_000 {
        let m = b.len();
        let mut dp = vec![0u32; (a.len() + 1) * (m + 1)];
        for i in (0..a.len()).rev() {
            for j in (0..m).rev() {
                dp[i * (m + 1) + j] = if a[i] == b[j] {
                    dp[(i + 1) * (m + 1) + j + 1] + 1
                } else {
                    dp[(i + 1) * (m + 1) + j].max(dp[i * (m + 1) + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < a.len() && j < m {
            if a[i] == b[j] {
                i += 1;
                j += 1;
            } else if dp[(i + 1) * (m + 1) + j] >= dp[i * (m + 1) + j + 1] {
                del += 1;
                i += 1;
            } else {
                added.push(prefix + j);
                j += 1;
            }
        }
        del += a.len() - i;
        added.extend((j..m).map(|j| prefix + j));
    } else {
        let mut counts = std::collections::HashMap::new();
        for line in a {
            *counts.entry(*line).or_insert(0usize) += 1;
        }
        let mut matched = 0;
        for (j, line) in b.iter().enumerate() {
            let count = counts.entry(*line).or_default();
            if *count > 0 {
                *count -= 1;
                matched += 1;
            } else {
                added.push(prefix + j);
            }
        }
        del = a.len() - matched;
    }
    LineDiff {
        add: added.len(),
        added,
        del,
    }
}
