//! ファイル一覧・ファイル表示・衝突確認のモデル（SCR-011〜013）。Slint に依存しない。
//!
//! 手本は web/src/files-ui.ts。状態はセッション（ワークツリー）ごとに持ち、ワークツリーを移っても
//! 下書き・編集の印・衝突の記録は残す。要求は [`ReqKind`] と [`Cx::send`] で送り、応答は
//! `MainModel` が [`Files::on_file_list`] などへ振り分ける。古い応答は世代で捨てる。
//!
//! 下書きは文字列で持つ（エディタのバッファは `editor` が持ち、変わるたびに [`Files::set_draft`] で渡す）。

use std::collections::{BTreeSet, HashMap, HashSet};

use remoru_protocol::chat::ChatChunk;
use remoru_protocol::file::{
    EntryKind, FileChanged, FileEntry, FileList, FileListResponse, FileRead, FileReadResponse,
    FileSave,
};
use remoru_protocol::hist::HistMessage;
use remoru_protocol::part::Part;
use remoru_protocol::{ErrorBody, ErrorCode, ErrorDetails};

use crate::main_model::Cx;
use crate::rpc::ReqKind;

/// 開けるファイルの上限（バイト）。
pub const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;

/// 衝突確認の結果（スレッドに 1 行残す）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictResolution {
    Overwrite,
    Reload,
    Cancel,
}

impl ConflictResolution {
    /// 記録の文言キー（`{path}` を埋める）。
    pub fn message_key(self) -> &'static str {
        match self {
            Self::Overwrite => "files.conflictResultOverwrite",
            Self::Reload => "files.conflictResultReload",
            Self::Cancel => "files.conflictResultCancel",
        }
    }
}

/// 衝突確認の結果の記録 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictNote {
    pub path: String,
    pub resolution: ConflictResolution,
}

/// 未保存の内容。保存の基準（`base_rev`・`base_content`）を一緒に持つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub content: String,
    pub base_rev: String,
    pub base_content: String,
}

/// 開いているファイル。表示する文字列は [`Files::open_text`]。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenFile {
    pub session_id: String,
    pub path: String,
    pub base_rev: String,
    pub base_content: String,
}

/// 開けなかった理由（文言キー）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenError {
    pub path: String,
    pub key: &'static str,
    /// ホストの生のメッセージ（補足）
    pub raw: Option<String>,
}

/// 衝突確認（SCR-013）の状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub session_id: String,
    pub path: String,
    /// 自分の編集
    pub draft_content: String,
    pub current_rev: String,
    pub current_content: String,
    /// 「上書き」の保存中
    pub busy: bool,
    /// 上書きに失敗した理由（文言キー）
    pub error: Option<&'static str>,
}

/// ツリー全体の表示状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeStatus {
    /// ワークツリーが選ばれていない
    NoSession,
    /// 未接続で、まだ一覧がない（`files.offline`）
    Offline,
    /// 読み込み中
    Loading,
    /// 読めなかった（文言キー）
    Error(&'static str),
    /// 一覧が空（`files.empty`）
    Empty,
    Ready,
}

/// ツリーの 1 行の印。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    None,
    /// 未保存の下書きがある（`●`）
    Dirty,
    /// 会話・実行で変わった（`M`）。会話で編集したファイルは増減行数が付く
    Modified {
        stat: Option<(u64, u64)>,
    },
}

/// ツリーの 1 行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    pub path: String,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    /// フォルダが開いているか
    pub open: bool,
    /// 閉じたフォルダの中に印がある（点）
    pub dot: bool,
    pub mark: Mark,
    /// いま開いているファイルか
    pub active: bool,
}

#[derive(Debug, Clone, Default)]
struct SessionFiles {
    /// ディレクトリ（ルートは ""）→ 一覧
    entries: HashMap<String, Vec<FileEntry>>,
    open_dirs: BTreeSet<String>,
    drafts: HashMap<String, Draft>,
    /// 会話で編集したファイル → (増えた行, 減った行)
    conv_edited: HashMap<String, (u64, u64)>,
    /// 実行・保存で変わったパス
    changed: HashSet<String>,
    notes: Vec<ConflictNote>,
}

/// 保存中の要求。
#[derive(Debug, Clone)]
struct Saving {
    session_id: String,
    path: String,
    content: String,
    /// 保存の通信中に渡された最新の編集内容（元へ戻した場合も含む）
    latest: Option<String>,
}

/// ファイル領域の状態。
#[derive(Debug, Clone, Default)]
pub struct Files {
    connected: bool,
    /// ファイルペインを開いているか。閉じている間は一覧を読まない（開いたときに読む）
    pane_open: bool,
    session: Option<String>,
    /// ワークツリーを選び直すたびに進める（古い `file.list` を捨てる）
    session_gen: u64,
    /// 開く・戻る・選び直しのたびに進める（古い `file.read` を捨てる）
    read_gen: u64,
    sessions: HashMap<String, SessionFiles>,
    pub open: Option<OpenFile>,
    /// 読み込み中のパス
    pub loading: Option<String>,
    pub open_error: Option<OpenError>,
    /// 一覧（ルート）を読めなかった理由
    tree_error: Option<(String, &'static str)>,
    /// 保存に失敗した理由（エディタの上に出す文言キー）
    pub save_error: Option<&'static str>,
    pub conflict: Option<Conflict>,
    /// 保存中の要求
    saving: Option<Saving>,
    /// 一覧の取得中に変更通知を受けた（セッション, ディレクトリ）。応答後に取り直す
    dirty_dirs: HashSet<(String, String)>,
    /// 最後に見たサイドバーの選択回数（同じワークツリーの選び直しを検出する）
    seen_select_gen: u64,
}

impl Files {
    pub fn connected(&self) -> bool {
        self.connected
    }

    /// いま表示しているセッション。
    pub fn session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    /// 一覧を見ている状態（ファイルを開いていない・読み込み中でない・開けなかった表示でもない）。
    pub fn is_viewing_tree(&self) -> bool {
        self.open.is_none() && self.loading.is_none() && self.open_error.is_none()
    }

    fn entry(&mut self, session: &str) -> &mut SessionFiles {
        self.sessions.entry(session.to_string()).or_default()
    }

    // ---------- セッション・接続 ----------

    /// サイドバーの選択に合わせる。ワークツリーも選択回数も変わっていなければ何もしない。
    /// `select_gen` はサイドバーの選択回数。同じワークツリーを選び直したときも増える。
    pub fn sync_selection(&mut self, session: Option<&str>, select_gen: u64, cx: &mut Cx<'_>) {
        if self.session.as_deref() != session || self.seen_select_gen != select_gen {
            self.seen_select_gen = select_gen;
            self.set_session(session, cx);
        }
    }

    /// 表示するワークツリーを選び直す。開いているファイルは閉じ、一覧は読み直す。
    /// 下書き・編集の印・衝突の記録はセッションごとに残る。
    pub fn set_session(&mut self, session: Option<&str>, cx: &mut Cx<'_>) {
        self.session_gen += 1;
        self.read_gen += 1;
        self.dirty_dirs.clear();
        self.session = session.map(str::to_string);
        self.open = None;
        self.loading = None;
        self.open_error = None;
        self.tree_error = None;
        self.save_error = None;
        // 衝突確認は閉じる（下書きは残るので、保存し直せば再び出る）
        self.conflict = None;
        if self.session.is_some() {
            self.refresh_tree(cx);
        }
    }

    /// ファイルペインの開閉。開いたときに一覧を読む。
    pub fn set_pane_open(&mut self, open: bool, cx: &mut Cx<'_>) {
        if self.pane_open == open {
            return;
        }
        self.pane_open = open;
        if open {
            self.refresh_tree(cx);
        }
    }

    /// `conn.welcome`（初回・再接続）。開いているフォルダと開いているファイルを読み直す。下書きは残す。
    pub fn on_welcome(&mut self, cx: &mut Cx<'_>) {
        self.connected = true;
        self.invalidate_closed_dirs();
        self.refresh_all(cx);
    }

    /// `conn.resync` の完了・`SEQ_TOO_OLD`。
    pub fn on_resync(&mut self, cx: &mut Cx<'_>) {
        if self.connected {
            self.invalidate_closed_dirs();
            self.refresh_all(cx);
        }
    }

    /// 接続が切れた。
    pub fn on_disconnected(&mut self) {
        self.connected = false;
    }

    /// 取りこぼした変更があり得るので、閉じたフォルダの一覧は捨てる（開くときに読み直す）。
    fn invalidate_closed_dirs(&mut self) {
        for sf in self.sessions.values_mut() {
            let open = &sf.open_dirs;
            sf.entries
                .retain(|dir, _| dir.is_empty() || open.contains(dir));
        }
    }

    fn refresh_all(&mut self, cx: &mut Cx<'_>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        self.tree_error = None;
        self.refresh_tree(cx);
        if let Some(open) = &self.open
            && open.session_id == session
            && !self.has_draft(&session, &open.path)
        {
            let path = open.path.clone();
            self.reload_open(&path, cx);
        }
    }

    /// ルートと開いているフォルダを読み直す（表示中の一覧は保つ）。
    fn refresh_tree(&mut self, cx: &mut Cx<'_>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        self.fetch_dir(&session, "", cx);
        let dirs: Vec<String> = self.entry(&session).open_dirs.iter().cloned().collect();
        for dir in dirs {
            self.fetch_dir(&session, &dir, cx);
        }
    }

    fn fetch_dir(&mut self, session: &str, dir: &str, cx: &mut Cx<'_>) {
        if !self.connected || !self.pane_open {
            return;
        }
        let kind = ReqKind::FileList {
            session_id: session.to_string(),
            path: dir.to_string(),
            generation: self.session_gen,
        };
        if cx.tracker.is_pending(&kind) {
            return;
        }
        cx.send(
            kind,
            "file.list",
            &FileList {
                session_id: session.to_string(),
                path: dir.to_string(),
            },
        );
    }

    // ---------- ツリー ----------

    /// フォルダを開閉する。開くときに一覧が無ければ読む。
    pub fn toggle_dir(&mut self, path: &str, cx: &mut Cx<'_>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let sf = self.entry(&session);
        if sf.open_dirs.remove(path) {
            return;
        }
        sf.open_dirs.insert(path.to_string());
        if !sf.entries.contains_key(path) {
            self.fetch_dir(&session, path, cx);
        }
    }

    /// ツリー全体の表示状態。
    pub fn tree_status(&self) -> TreeStatus {
        let Some(session) = &self.session else {
            return TreeStatus::NoSession;
        };
        match self.sessions.get(session).and_then(|s| s.entries.get("")) {
            Some(root) if root.is_empty() => TreeStatus::Empty,
            Some(_) => TreeStatus::Ready,
            None => match &self.tree_error {
                Some((s, key)) if s == session => TreeStatus::Error(key),
                _ if !self.connected => TreeStatus::Offline,
                _ => TreeStatus::Loading,
            },
        }
    }

    /// 見えている行（フォルダが先、名前順。開いたフォルダの中身は続けて並ぶ）。
    pub fn tree_rows(&self) -> Vec<TreeRow> {
        let Some(session) = &self.session else {
            return Vec::new();
        };
        let Some(sf) = self.sessions.get(session) else {
            return Vec::new();
        };
        let touched = touched_paths(sf);
        let mut rows = Vec::new();
        self.walk(session, sf, "", 0, &touched, &mut rows);
        rows
    }

    fn walk(
        &self,
        session: &str,
        sf: &SessionFiles,
        dir: &str,
        depth: usize,
        touched: &HashSet<&str>,
        rows: &mut Vec<TreeRow>,
    ) {
        let Some(entries) = sf.entries.get(dir) else {
            return;
        };
        let mut sorted: Vec<&FileEntry> = entries.iter().collect();
        sorted.sort_by(|a, b| {
            let a_file = a.kind != EntryKind::Dir;
            let b_file = b.kind != EntryKind::Dir;
            a_file
                .cmp(&b_file)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.name.cmp(&b.name))
        });
        for entry in sorted {
            let full = join_path(dir, &entry.name);
            if entry.kind == EntryKind::Dir {
                let open = sf.open_dirs.contains(&full);
                let prefix = format!("{full}/");
                let dot = !open && touched.iter().any(|p| p.starts_with(&prefix));
                rows.push(TreeRow {
                    path: full.clone(),
                    name: entry.name.clone(),
                    depth,
                    is_dir: true,
                    open,
                    dot,
                    mark: Mark::None,
                    active: false,
                });
                if open {
                    self.walk(session, sf, &full, depth + 1, touched, rows);
                }
            } else {
                let mark = if sf.drafts.contains_key(&full) {
                    Mark::Dirty
                } else if sf.conv_edited.contains_key(&full) || sf.changed.contains(&full) {
                    Mark::Modified {
                        stat: sf.conv_edited.get(&full).copied(),
                    }
                } else {
                    Mark::None
                };
                let active = self
                    .open
                    .as_ref()
                    .is_some_and(|o| o.session_id == session && o.path == full);
                rows.push(TreeRow {
                    path: full,
                    name: entry.name.clone(),
                    depth,
                    is_dir: false,
                    open: false,
                    dot: false,
                    mark,
                    active,
                });
            }
        }
    }

    /// `file.list` の応答。古い世代・別のセッションの応答は捨てる。
    pub fn on_file_list(
        &mut self,
        session: &str,
        path: &str,
        generation: u64,
        res: Result<FileListResponse, ErrorBody>,
        cx: &mut Cx<'_>,
    ) {
        if generation != self.session_gen || self.session.as_deref() != Some(session) {
            return;
        }
        // 取得中に変更通知を受けていたら、この応答は古いかもしれないので取り直す
        if self
            .dirty_dirs
            .remove(&(session.to_string(), path.to_string()))
        {
            self.fetch_dir(session, path, cx);
        }
        match res {
            Ok(list) => {
                if path.is_empty() {
                    self.tree_error = None;
                }
                self.entry(session)
                    .entries
                    .insert(path.to_string(), list.entries);
            }
            Err(err) => {
                let has_root = self
                    .sessions
                    .get(session)
                    .is_some_and(|s| s.entries.contains_key(""));
                if path.is_empty() && !has_root {
                    let key = if self.connected {
                        error_key(err.code)
                    } else {
                        "files.offline"
                    };
                    self.tree_error = Some((session.to_string(), key));
                }
            }
        }
    }

    // ---------- 印 ----------

    /// 履歴（`hist.load` / `hist.more`）の `file_edit` から、会話で編集したファイルを覚える。
    pub fn on_history(&mut self, session: &str, messages: &[HistMessage]) {
        let sf = self.entry(session);
        for m in messages {
            for part in m.parts.iter().flatten() {
                if let Part::FileEdit {
                    path,
                    added,
                    removed,
                } = part
                {
                    sf.conv_edited.insert(path.clone(), (*added, *removed));
                }
            }
        }
    }

    /// `chat.chunk` の `file_edit`。
    pub fn on_chat_chunk(&mut self, msg: &ChatChunk) {
        if let Part::FileEdit {
            path,
            added,
            removed,
        } = &msg.part
        {
            self.entry(&msg.session_id)
                .conv_edited
                .insert(path.clone(), (*added, *removed));
        }
    }

    /// `file.changed`。印に反映し、開いているファイルは下書きが無ければ読み直す。
    pub fn on_file_changed(&mut self, msg: &FileChanged, cx: &mut Cx<'_>) {
        let session = msg.session_id.as_str();
        let active = self.session.as_deref() == Some(session);
        let viewing_tree = active && self.is_viewing_tree();
        let mut to_refresh: BTreeSet<String> = BTreeSet::new();
        let generation = self.session_gen;
        let mut dirty: Vec<String> = Vec::new();
        {
            let sf = self.entry(session);
            for change in &msg.changes {
                sf.changed.insert(change.path.clone());
                // 取得中（キャッシュが無い初回も含む）の祖先は、変更前の一覧が届くかもしれないので、
                // 届いたら取り直す
                let mut pending_dirs = Vec::new();
                for dir in ancestor_dirs(&change.path) {
                    let pending = cx.tracker.is_pending(&ReqKind::FileList {
                        session_id: session.to_string(),
                        path: dir.clone(),
                        generation,
                    });
                    if pending {
                        pending_dirs.push(dir);
                    }
                }
                let parent = parent_dir(&change.path);
                let candidates = if sf.entries.contains_key(parent) {
                    vec![parent.to_string()]
                } else {
                    ancestor_dirs(&change.path)
                        .into_iter()
                        .filter(|d| sf.entries.contains_key(d))
                        .collect()
                };
                for dir in candidates {
                    if pending_dirs.contains(&dir) {
                        continue;
                    }
                    if viewing_tree && (dir.is_empty() || sf.open_dirs.contains(&dir)) {
                        to_refresh.insert(dir);
                    } else {
                        sf.entries.remove(&dir);
                    }
                }
                dirty.extend(pending_dirs);
            }
        }
        for dir in dirty {
            self.dirty_dirs.insert((session.to_string(), dir));
        }
        if !active {
            return;
        }
        if let Some(open) = &self.open
            && open.session_id == session
        {
            let hit = msg
                .changes
                .iter()
                .find(|c| c.path == open.path)
                .is_some_and(|c| c.rev != open.base_rev);
            if hit && !self.has_draft(session, &open.path) {
                let path = open.path.clone();
                self.reload_open(&path, cx);
            }
        } else if viewing_tree {
            for dir in to_refresh {
                self.fetch_dir(session, &dir, cx);
            }
        }
    }

    // ---------- 開く ----------

    /// ファイルを開く。下書きがあれば読まずに下書きを復元する。
    pub fn open_file(&mut self, path: &str, cx: &mut Cx<'_>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        self.read_gen += 1;
        self.save_error = None;
        if let Some(d) = self.sessions.get(&session).and_then(|s| s.drafts.get(path)) {
            self.open = Some(OpenFile {
                session_id: session,
                path: path.to_string(),
                base_rev: d.base_rev.clone(),
                base_content: d.base_content.clone(),
            });
            self.loading = None;
            self.open_error = None;
            return;
        }
        self.open = None;
        if !self.connected {
            self.loading = None;
            self.open_error = Some(OpenError {
                path: path.to_string(),
                key: "files.offline",
                raw: None,
            });
            return;
        }
        self.loading = Some(path.to_string());
        self.open_error = None;
        self.send_read(&session, path, false, cx);
    }

    /// 開いているファイルを読み直す（下書きが無いときだけ呼ぶ）。表示は保つ。
    fn reload_open(&mut self, path: &str, cx: &mut Cx<'_>) {
        if !self.connected {
            return;
        }
        let Some(session) = self.session.clone() else {
            return;
        };
        self.read_gen += 1;
        self.send_read(&session, path, true, cx);
    }

    fn send_read(&mut self, session: &str, path: &str, reload: bool, cx: &mut Cx<'_>) {
        cx.send(
            ReqKind::FileRead {
                session_id: session.to_string(),
                path: path.to_string(),
                generation: self.read_gen,
                reload,
            },
            "file.read",
            &FileRead {
                session_id: session.to_string(),
                path: path.to_string(),
            },
        );
    }

    /// 一覧に戻る。
    pub fn back_to_tree(&mut self, cx: &mut Cx<'_>) {
        self.read_gen += 1;
        self.open = None;
        self.loading = None;
        self.open_error = None;
        self.save_error = None;
        if let Some(session) = self.session.clone() {
            let dirs: Vec<String> = {
                let sf = self.entry(&session);
                std::iter::once(String::new())
                    .chain(sf.open_dirs.iter().cloned())
                    .filter(|d| !sf.entries.contains_key(d))
                    .collect()
            };
            for dir in dirs {
                self.fetch_dir(&session, &dir, cx);
            }
        }
    }

    /// `file.read` の応答。`reload` は自動の読み直し（失敗しても表示を壊さない）。
    pub fn on_file_read(
        &mut self,
        session: &str,
        path: &str,
        generation: u64,
        reload: bool,
        res: Result<FileReadResponse, ErrorBody>,
    ) {
        if generation != self.read_gen || self.session.as_deref() != Some(session) {
            return;
        }
        if reload {
            let Some(open) = &self.open else { return };
            if open.session_id != session || open.path != path || self.has_draft(session, path) {
                return;
            }
            let Ok(read) = res else { return };
            if is_binary_or_too_large(&read.content) {
                self.fail_open(path, "files.cannotOpen", None);
                return;
            }
            self.open = Some(OpenFile {
                session_id: session.to_string(),
                path: if read.path.is_empty() {
                    path.to_string()
                } else {
                    read.path
                },
                base_rev: read.rev,
                base_content: read.content,
            });
            return;
        }
        if self.loading.as_deref() != Some(path) {
            return;
        }
        match res {
            Ok(read) => {
                if is_binary_or_too_large(&read.content) {
                    self.fail_open(path, "files.cannotOpen", None);
                    return;
                }
                // 読み込み中に作られた下書きは上書きしない
                let late = self
                    .sessions
                    .get(session)
                    .and_then(|s| s.drafts.get(path))
                    .cloned();
                let (base_rev, base_content) = match late {
                    Some(d) => (d.base_rev, d.base_content),
                    None => (read.rev, read.content),
                };
                self.loading = None;
                self.open_error = None;
                self.open = Some(OpenFile {
                    session_id: session.to_string(),
                    path: path.to_string(),
                    base_rev,
                    base_content,
                });
            }
            Err(err) => {
                if err.code == ErrorCode::InvalidParam {
                    self.fail_open(path, "files.cannotOpen", Some(err.message));
                } else {
                    let key = if self.connected {
                        error_key(err.code)
                    } else {
                        "files.offline"
                    };
                    self.fail_open(path, key, Some(err.message));
                }
            }
        }
    }

    fn fail_open(&mut self, path: &str, key: &'static str, raw: Option<String>) {
        self.open = None;
        self.loading = None;
        self.open_error = Some(OpenError {
            path: path.to_string(),
            key,
            raw,
        });
    }

    // ---------- 下書き ----------

    /// エディタの内容を渡す。開いているファイル（または既存の下書き）の基準と同じ内容なら下書きを消す。
    pub fn set_draft(&mut self, session: &str, path: &str, text: &str) {
        if let Some(saving) = self.saving.as_mut()
            && saving.session_id == session
            && saving.path == path
        {
            saving.latest = Some(text.to_string());
        }
        let base = match &self.open {
            Some(o) if o.session_id == session && o.path == path => {
                Some((o.base_rev.clone(), o.base_content.clone()))
            }
            _ => self
                .sessions
                .get(session)
                .and_then(|s| s.drafts.get(path))
                .map(|d| (d.base_rev.clone(), d.base_content.clone())),
        };
        let Some((base_rev, base_content)) = base else {
            return;
        };
        let sf = self.entry(session);
        if text == base_content {
            sf.drafts.remove(path);
        } else {
            sf.drafts.insert(
                path.to_string(),
                Draft {
                    content: text.to_string(),
                    base_rev,
                    base_content,
                },
            );
        }
        self.save_error = None;
    }

    pub fn draft(&self, session: &str, path: &str) -> Option<&str> {
        self.sessions
            .get(session)
            .and_then(|s| s.drafts.get(path))
            .map(|d| d.content.as_str())
    }

    pub fn has_draft(&self, session: &str, path: &str) -> bool {
        self.draft(session, path).is_some()
    }

    /// エディタに出す文字列（下書きがあれば下書き）。
    pub fn open_text(&self) -> Option<&str> {
        let open = self.open.as_ref()?;
        Some(
            self.draft(&open.session_id, &open.path)
                .unwrap_or(&open.base_content),
        )
    }

    /// 会話から報告された開いているファイルの増減。
    pub fn open_conversation_stat(&self) -> Option<(u64, u64)> {
        let open = self.open.as_ref()?;
        self.sessions
            .get(&open.session_id)?
            .conv_edited
            .get(&open.path)
            .copied()
    }

    // ---------- 保存・衝突 ----------

    /// 開いているファイルを保存する（`baseRev` 付き）。送ったら true。
    pub fn save(&mut self, cx: &mut Cx<'_>) -> bool {
        if self.saving.is_some() || self.conflict.is_some() {
            return false;
        }
        let Some(open) = self.open.clone() else {
            return false;
        };
        let Some(content) = self.draft(&open.session_id, &open.path).map(str::to_string) else {
            return false;
        };
        if content == open.base_content {
            return false;
        }
        if !self.connected {
            self.save_error = Some("files.offline");
            return false;
        }
        self.save_error = None;
        self.send_save(
            &open.session_id,
            &open.path,
            &open.base_rev,
            content,
            false,
            cx,
        );
        true
    }

    fn send_save(
        &mut self,
        session: &str,
        path: &str,
        base_rev: &str,
        content: String,
        overwrite: bool,
        cx: &mut Cx<'_>,
    ) {
        cx.send(
            ReqKind::FileSave {
                session_id: session.to_string(),
                path: path.to_string(),
                overwrite,
            },
            "file.save",
            &FileSave {
                session_id: session.to_string(),
                path: path.to_string(),
                base_rev: base_rev.to_string(),
                content: content.clone(),
            },
        );
        self.saving = Some(Saving {
            session_id: session.to_string(),
            path: path.to_string(),
            content,
            latest: None,
        });
    }

    /// 保存中か。
    pub fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    /// `file.save` の応答。`overwrite` は衝突確認からの上書き。
    pub fn on_file_save(
        &mut self,
        session: &str,
        path: &str,
        overwrite: bool,
        res: Result<serde_json::Value, ErrorBody>,
    ) {
        let saving = self.saving.take();
        let latest = saving.as_ref().and_then(|s| s.latest.clone());
        let content = saving.map(|s| s.content);
        match res {
            Ok(data) => {
                let Some(content) = content else { return };
                let rev = data
                    .get("rev")
                    .and_then(|v| v.as_str())
                    .filter(|r| !r.is_empty())
                    .map_or_else(|| sha256_hex(content.as_bytes()), str::to_string);
                self.commit_saved(session, path, &content, &rev, latest);
                if overwrite {
                    if self.conflict_matches(session, path) {
                        self.conflict = None;
                    }
                    // セッションを切り替えたあとでも、成功した選択結果は残す
                    self.record_note(session, path, ConflictResolution::Overwrite);
                }
            }
            Err(err) => {
                let details = match (&err.code, &err.details) {
                    (ErrorCode::FileConflict, Some(ErrorDetails::FileConflict(d))) => {
                        Some(d.clone())
                    }
                    _ => None,
                };
                if overwrite {
                    if let Some(c) = self.conflict.as_mut()
                        && c.session_id == session
                        && c.path == path
                    {
                        c.busy = false;
                        match details {
                            Some(d) => {
                                c.current_rev = d.current_rev;
                                c.current_content = d.current_content;
                                c.error = Some("error.fileConflict");
                            }
                            None => c.error = Some(error_key(err.code)),
                        }
                    }
                } else if let Some(d) = details {
                    if let Some(content) = content {
                        self.conflict = Some(Conflict {
                            session_id: session.to_string(),
                            path: path.to_string(),
                            draft_content: content,
                            current_rev: d.current_rev,
                            current_content: d.current_content,
                            busy: false,
                            error: None,
                        });
                    }
                } else {
                    self.save_error = Some(error_key(err.code));
                }
            }
        }
    }

    fn conflict_matches(&self, session: &str, path: &str) -> bool {
        self.conflict
            .as_ref()
            .is_some_and(|c| c.session_id == session && c.path == path)
    }

    fn commit_saved(
        &mut self,
        session: &str,
        path: &str,
        saved: &str,
        next_rev: &str,
        latest: Option<String>,
    ) {
        let sf = self.entry(session);
        sf.changed.insert(path.to_string());
        // 保存の通信中に編集していれば（元へ戻した場合も）、新しい基準で下書きを残す
        let latest = latest.unwrap_or_else(|| {
            sf.drafts
                .get(path)
                .map_or_else(|| saved.to_string(), |d| d.content.clone())
        });
        if latest == saved {
            sf.drafts.remove(path);
        } else {
            sf.drafts.insert(
                path.to_string(),
                Draft {
                    content: latest,
                    base_rev: next_rev.to_string(),
                    base_content: saved.to_string(),
                },
            );
        }
        if let Some(open) = self.open.as_mut()
            && open.session_id == session
            && open.path == path
        {
            open.base_rev = next_rev.to_string();
            open.base_content = saved.to_string();
            // 保存より前に出した読み直しの応答で巻き戻さない
            self.read_gen += 1;
        }
        self.save_error = None;
    }

    /// 衝突確認：自分の編集で上書き（`currentRev` を `baseRev` にして保存し直す）。
    pub fn conflict_overwrite(&mut self, cx: &mut Cx<'_>) {
        let Some(c) = self.conflict.as_mut() else {
            return;
        };
        if c.busy {
            return;
        }
        c.busy = true;
        c.error = None;
        let (session, path, rev, content) = (
            c.session_id.clone(),
            c.path.clone(),
            c.current_rev.clone(),
            c.draft_content.clone(),
        );
        self.send_save(&session, &path, &rev, content, true, cx);
    }

    /// 衝突確認：最新を開き直す（下書きを捨てて `currentContent` を表示する）。
    pub fn conflict_reload(&mut self) {
        let Some(c) = self.conflict.as_ref() else {
            return;
        };
        if c.busy {
            return;
        }
        let c = self.conflict.take().expect("checked above");
        let sf = self.entry(&c.session_id);
        sf.drafts.remove(&c.path);
        sf.changed.insert(c.path.clone());
        if let Some(open) = self.open.as_mut()
            && open.session_id == c.session_id
            && open.path == c.path
        {
            open.base_rev = c.current_rev;
            open.base_content = c.current_content;
        }
        self.save_error = None;
        self.record_note(&c.session_id, &c.path, ConflictResolution::Reload);
    }

    /// 衝突確認：キャンセル（下書きは残す）。
    pub fn conflict_cancel(&mut self) {
        let Some(c) = self.conflict.as_ref() else {
            return;
        };
        if c.busy {
            return;
        }
        let c = self.conflict.take().expect("checked above");
        self.record_note(&c.session_id, &c.path, ConflictResolution::Cancel);
    }

    fn record_note(&mut self, session: &str, path: &str, resolution: ConflictResolution) {
        self.entry(session).notes.push(ConflictNote {
            path: path.to_string(),
            resolution,
        });
    }

    /// そのセッションの衝突解決の記録（スレッドに 1 行ずつ出す。表示は view の担当）。
    pub fn conflict_notes(&self, session: &str) -> &[ConflictNote] {
        self.sessions
            .get(session)
            .map_or(&[][..], |s| s.notes.as_slice())
    }
}

fn touched_paths(sf: &SessionFiles) -> HashSet<&str> {
    sf.conv_edited
        .keys()
        .chain(sf.changed.iter())
        .chain(sf.drafts.keys())
        .map(String::as_str)
        .collect()
}

fn join_path(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

fn parent_dir(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..i])
}

/// 親をたどった祖先（近い順、最後はルート ""）。
fn ancestor_dirs(path: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = parent_dir(path);
    loop {
        out.push(cur.to_string());
        if cur.is_empty() {
            break;
        }
        cur = parent_dir(cur);
    }
    out
}

/// バイナリ（NUL を含む）または 2MB 超。
pub fn is_binary_or_too_large(content: &str) -> bool {
    content.contains('\0') || content.len() > MAX_FILE_BYTES
}

/// エラーコードに対応する文言キー（Web の `errorMessageKey`）。
pub fn error_key(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::AuthFailed => "error.authFailed",
        ErrorCode::ProtocolVersionMismatch => "error.protocolMismatch",
        ErrorCode::Superseded => "error.superseded",
        ErrorCode::InvalidParam => "error.invalidParam",
        ErrorCode::NotFound => "error.notFound",
        ErrorCode::CloneFailed => "error.cloneFailed",
        ErrorCode::HarnessNotSignedIn => "error.harnessNotSignedIn",
        ErrorCode::HarnessUnavailable => "error.harnessUnavailable",
        ErrorCode::FileConflict => "error.fileConflict",
        ErrorCode::SessionExists => "error.sessionExists",
        ErrorCode::SeqTooOld => "error.seqTooOld",
        ErrorCode::Internal => "error.internal",
    }
}

/// 内容の SHA-256（16進）。`file.save` の応答に `rev` が無いので、保存した内容から求める
/// （ホストの `rev` も内容の SHA-256）。
pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    Sha256::digest(data)
        .iter()
        .fold(String::with_capacity(64), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}
