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
    _private: (),
}

impl Buffer {
    /// テキストから作る。改行は `\n` と `\r\n` を受け付け、`text()` で元の改行コードに戻す。
    /// 末尾の改行の有無も `text()` で保つ。カーソルは先頭、選択なし。
    pub fn from_text(_text: &str) -> Self {
        todo!()
    }
    /// 今の内容（元の改行コード・末尾の改行の有無を保つ）。
    pub fn text(&self) -> String {
        todo!()
    }
    /// 行数（空のファイルでも 1）。
    pub fn line_count(&self) -> usize {
        todo!()
    }
    /// `i` 行目（改行を含まない）。範囲外は空文字。
    pub fn line(&self, _i: usize) -> &str {
        todo!()
    }
    /// 内容が変わるたびに増える数。view が作り直すかどうかの判断に使う。
    pub fn version(&self) -> u64 {
        todo!()
    }

    pub fn cursor(&self) -> Pos {
        todo!()
    }
    /// 選択範囲（前, 後）。選択が無ければ None（起点とカーソルが同じときも None）。
    pub fn selection(&self) -> Option<(Pos, Pos)> {
        todo!()
    }
    /// `i` 行目の中で選ばれているバイト範囲（行末の改行まで選ばれていれば `to_eol` が true）。
    /// 選択が無い、またはこの行にかからなければ None。
    pub fn line_selection(&self, _i: usize) -> Option<LineSelection> {
        todo!()
    }

    /// カーソルを置く。`extend` が true なら選択の起点を残す（Shift+クリック）。
    /// 範囲外・文字の途中は最も近い境界に丸める。
    pub fn set_cursor(&mut self, _pos: Pos, _extend: bool) {
        todo!()
    }
    /// 矢印・Home・End・Ctrl+Home・Ctrl+End。`extend` は Shift。
    /// 上下は、最後に左右へ動かしたときの表示上の列を覚えて保つ（全角は2列）。
    /// 選択があって `extend` が false の左右は、選択の端へ寄せて選択を消す。
    pub fn move_cursor(&mut self, _motion: Motion, _extend: bool) {
        todo!()
    }
    pub fn select_all(&mut self) {
        todo!()
    }
    /// 選ばれている文字列（改行は `\n`）。選択が無ければ None。
    pub fn selected_text(&self) -> Option<String> {
        todo!()
    }

    /// 選択を消してから `text` を入れる（貼り付け・1文字の入力の両方）。`\n`・`\r\n` で行を分ける。
    /// カーソルは入れた文字の後ろへ。
    pub fn insert(&mut self, _text: &str) {
        todo!()
    }
    /// Enter。選択を消してから行を分ける（字下げの引き継ぎはしない。Web と同じ）。
    pub fn newline(&mut self) {
        self.insert("\n");
    }
    /// Backspace。選択があれば消す。行頭なら前の行と結合する。
    pub fn backspace(&mut self) {
        todo!()
    }
    /// Delete。選択があれば消す。行末なら次の行と結合する。
    pub fn delete_forward(&mut self) {
        todo!()
    }
    /// 選択を切り取る（Ctrl+X）。切り取った文字列を返す。
    pub fn cut(&mut self) -> Option<String> {
        todo!()
    }
    /// Tab（`shift` が false）/ Shift+Tab。Web の `applyTabIndent` と同じ規則：
    /// 選択が1行の中なら2つの空白を入れる。複数行なら選択にかかる各行の先頭に2つ足す。
    /// Shift+Tab は各行の先頭から「空白2つ」か「空白1つ・タブ1つ」を取る。
    pub fn indent(&mut self, _shift: bool) {
        todo!()
    }
    /// 1行の TextInput で編集された結果を取り込む（IME の確定・1行内の削除など）。
    /// `text` に改行が入っていれば行を分ける。カーソルはその行の `cursor_col` へ。選択は消す。
    pub fn replace_line(&mut self, _line: usize, _text: &str, _cursor_col: usize) {
        todo!()
    }
    /// 外から内容を差し替える（開き直し）。カーソルはできるだけ同じ行・列に残す。
    pub fn reset_text(&mut self, _text: &str) {
        todo!()
    }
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
pub fn line_diff(_before: &str, _after: &str) -> LineDiff {
    todo!()
}
