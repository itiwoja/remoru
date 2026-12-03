//! `notify` によるワークツリー監視と、AI・シェル実行終了後の `file.changed` まとめ通知。
//!
//! 仕様は docs/design/05_api.md「ファイル・履歴」・03_architecture.md「技術」。
//!
//! - AI (`chat.send`) やシェル (`shell.exec`) の開始前に `begin_run` で監視を開始し、
//!   実行終了後に `finish_and_emit` で変化したパスを重複除去して `file.changed`（★）を 1 回だけ送る。
//! - 同じセッションで複数実行が重なるときは参照カウントでウォッチャを共有し、
//!   全実行が終わったらウォッチャを破棄して inotify リソースを解放する。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::event::{AccessKind, AccessMode, CreateKind, ModifyKind, RemoveKind};
use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use remoru_protocol::file::{FileChange, FileChanged};

use crate::session::DispatchContext;

use super::path::{
    canonicalize_worktree_root, open_worktree_file_readonly, relative_worktree_path,
};
use super::sha256_opened_file;

/// 実行終了後、inotify スレッドから未着イベントが流れ切るのを待つ最小時間。
const SETTLE_MIN: Duration = Duration::from_millis(60);

/// 直近イベントから静かになるまで待つ時間。
const SETTLE_QUIET: Duration = Duration::from_millis(30);

/// 終了後のイベント待ちの上限時間。
const SETTLE_MAX: Duration = Duration::from_millis(250);

/// 待ち合わせの刻み。
const SETTLE_POLL: Duration = Duration::from_millis(15);

/// 開始時のファイル一覧スナップショットで走査する上限エントリ数（暴走防止）。
const MAX_INITIAL_SCAN_ENTRIES: usize = 200_000;

/// 新規作成ディレクトリを走査する際の上限エントリ数（暴走防止）。
const MAX_NEW_DIR_SCAN_ENTRIES: usize = 10_000;

/// 変更通知で SHA-256 を計算する対象ファイルの最大サイズ（64 MiB）。
const MAX_WATCH_HASH_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Default)]
struct CollectorState {
    active_runs: usize,
    dirty_paths: BTreeSet<PathBuf>,
    /// パスごとに最初に観測したイベントが `Create` だったか（大規模リポで初期スナップショットが打ち切られた場合のフォールバック）。
    first_event_was_create: HashMap<PathBuf, bool>,
    /// 削除・リネームされたパス（ディレクトリ移動時に配下の既知ファイルを消失展開するために記録）。
    removed_or_renamed_paths: BTreeSet<String>,
    /// ディレクトリ削除イベントを受けたパス（初期スナップショット打ち切り時のフォールバック用）。
    removed_dirs: HashSet<PathBuf>,
    created_dirs: HashSet<PathBuf>,
    /// 監視開始時点（および直近の確定変更後）にワークツリー内に存在したファイルの相対パス集合。
    known_files: BTreeSet<String>,
    initial_scan_truncated: bool,
    self_saves: HashMap<String, String>,
    last_event_at: Option<Instant>,
}

struct SessionWatch {
    canon_root: PathBuf,
    state: Arc<Mutex<CollectorState>>,
    /// `active_runs` が 0 になったときに drop して監視を止める。
    _watcher: Mutex<Option<RecommendedWatcher>>,
}

impl std::fmt::Debug for SessionWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionWatch")
            .field("canon_root", &self.canon_root)
            .finish_non_exhaustive()
    }
}

/// セッション単位で `notify` ウォッチャを管理するマネージャ。
#[derive(Debug, Default)]
pub struct FileWatchManager {
    sessions: Mutex<HashMap<String, Arc<SessionWatch>>>,
}

impl FileWatchManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// AI / シェル実行の開始前に呼び出し、対象ワークツリーの監視を開始（または参照加算）する。
    ///
    /// inotify の起動に失敗した場合は warn ログだけを出して `None` を返し、実行自体は止めない。
    pub async fn begin_run(
        self: &Arc<Self>,
        session_id: String,
        worktree_path: PathBuf,
    ) -> Option<RunWatchGuard> {
        let canon_root =
            match tokio::task::spawn_blocking(move || canonicalize_worktree_root(&worktree_path))
                .await
            {
                Ok(Ok(p)) => p,
                Ok(Err(err)) => {
                    tracing::warn!(
                        session_id = %session_id,
                        error = %err,
                        "ワークツリーの正規化に失敗したためファイル監視をスキップします"
                    );
                    return None;
                }
                Err(err) => {
                    tracing::warn!(
                        session_id = %session_id,
                        error = %err,
                        "ワークツリーの正規化タスクが異常終了しました"
                    );
                    return None;
                }
            };

        // 既に同一ワークツリーの監視が動いていれば参照カウントだけ増やす
        {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(existing) = guard.get(&session_id)
                && existing.canon_root == canon_root
            {
                let mut st = existing
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if st.active_runs > 0 {
                    st.active_runs += 1;
                    return Some(RunWatchGuard {
                        manager: Arc::clone(self),
                        session_id,
                        watch: Arc::clone(existing),
                        finished: false,
                    });
                }
            }
        }

        // 新規に notify ウォッチャを起動し、開始時点で存在するファイル集合をスナップショットする
        // （spawn_blocking で tokio ワーカーを塞がない）
        let state = Arc::new(Mutex::new(CollectorState {
            active_runs: 1,
            ..CollectorState::default()
        }));
        let cb_state = Arc::clone(&state);
        let cb_root = canon_root.clone();
        let watch_root = canon_root.clone();
        let init_state = Arc::clone(&state);

        let watcher_res = tokio::task::spawn_blocking(move || -> notify::Result<RecommendedWatcher> {
            let (known_files, truncated) = scan_initial_files(&watch_root);
            {
                let mut st = init_state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                st.known_files = known_files;
                st.initial_scan_truncated = truncated;
            }

            // ワークツリー外を指すシンボリックリンク先へ inotify 監視を張らないよう follow_symlinks を無効化する
            let config = Config::default().with_follow_symlinks(false);
            let mut watcher = RecommendedWatcher::new(
                move |res: notify::Result<notify::Event>| match res {
                    Ok(event) => record_notify_event(&cb_root, &cb_state, event),
                    Err(err) => {
                        tracing::debug!(error = %err, "notify の監視イベントでエラーが発生しました");
                    }
                },
                config,
            )?;
            watcher.watch(&watch_root, RecursiveMode::Recursive)?;
            Ok(watcher)
        })
        .await;

        let watcher = match watcher_res {
            Ok(Ok(w)) => w,
            Ok(Err(err)) => {
                tracing::warn!(
                    session_id = %session_id,
                    path = %canon_root.display(),
                    error = %err,
                    "ワークツリーの notify 監視を開始できませんでした"
                );
                return None;
            }
            Err(err) => {
                tracing::warn!(
                    session_id = %session_id,
                    error = %err,
                    "notify 監視の起動タスクが異常終了しました"
                );
                return None;
            }
        };

        let created = Arc::new(SessionWatch {
            canon_root: canon_root.clone(),
            state,
            _watcher: Mutex::new(Some(watcher)),
        });

        // 起動中に別の実行が先に登録していたらそちらを共有し、余分なウォッチャは破棄する
        let chosen = {
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let reused = guard.get(&session_id).and_then(|existing| {
                if existing.canon_root != canon_root {
                    return None;
                }
                let mut st = existing
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if st.active_runs > 0 {
                    st.active_runs += 1;
                    Some(Arc::clone(existing))
                } else {
                    None
                }
            });
            match reused {
                Some(existing) => existing,
                None => {
                    guard.insert(session_id.clone(), Arc::clone(&created));
                    created
                }
            }
        };

        Some(RunWatchGuard {
            manager: Arc::clone(self),
            session_id,
            watch: chosen,
            finished: false,
        })
    }

    /// `file.save` による自身の保存を記録し、進行中の実行監視が誤って外部変更として通知するのを抑える。
    pub fn record_self_save(&self, session_id: &str, rel_path: &str, rev: &str) {
        let watch = {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.get(session_id).cloned()
        };
        if let Some(watch) = watch {
            let mut st = watch
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.self_saves.insert(rel_path.to_string(), rev.to_string());
            st.known_files.insert(rel_path.to_string());
        }
    }

    /// 保存が衝突・失敗したときに、事前登録した自身の保存抑止エントリを取り消す。
    pub fn clear_self_save(&self, session_id: &str, rel_path: &str, rev: &str) {
        let watch = {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.get(session_id).cloned()
        };
        if let Some(watch) = watch {
            let mut st = watch
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if st.self_saves.get(rel_path).map(String::as_str) == Some(rev) {
                st.self_saves.remove(rel_path);
            }
        }
    }

    fn detach_if_unused(&self, session_id: &str, watch: &Arc<SessionWatch>) {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(current) = guard.get(session_id)
            && Arc::ptr_eq(current, watch)
        {
            guard.remove(session_id);
        }
        drop(guard);
        let mut w = watch
            ._watcher
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *w = None;
    }

    fn release_run(&self, session_id: &str, watch: &Arc<SessionWatch>) {
        let should_drop = {
            let mut st = watch
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.active_runs = st.active_runs.saturating_sub(1);
            st.active_runs == 0
        };
        if should_drop {
            self.detach_if_unused(session_id, watch);
        }
    }
}

/// 1 回の AI / シェル実行の寿命に紐づく監視ガード。
///
/// 正常終了時は [`RunWatchGuard::finish_and_emit`] を呼び、`file.changed` をまとめて 1 回送る。
/// 途中エラーや panic でそのまま drop された場合もウォッチャの参照を確実に解放する。
pub struct RunWatchGuard {
    manager: Arc<FileWatchManager>,
    session_id: String,
    watch: Arc<SessionWatch>,
    finished: bool,
}

struct CollectedBatch {
    dirty_paths: BTreeSet<PathBuf>,
    first_event_was_create: HashMap<PathBuf, bool>,
    removed_or_renamed_paths: BTreeSet<String>,
    removed_dirs: HashSet<PathBuf>,
    created_dirs: HashSet<PathBuf>,
    known_files: BTreeSet<String>,
    initial_scan_truncated: bool,
    self_saves: HashMap<String, String>,
}

impl RunWatchGuard {
    /// 実行終了後に未着の notify イベントを受け切ってから、変更ファイルをまとめて 1 回の `file.changed`（★）で送る。
    pub async fn finish_and_emit(mut self, ctx: &DispatchContext) {
        self.finished = true;

        // 1. inotify スレッドからイベントが流れ切るのを短時間待つ
        let start = Instant::now();
        tokio::time::sleep(SETTLE_MIN).await;
        loop {
            if start.elapsed() >= SETTLE_MAX {
                break;
            }
            let last_ev = {
                let st = self
                    .watch
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                st.last_event_at
            };
            let Some(last) = last_ev else {
                break;
            };
            if last.elapsed() >= SETTLE_QUIET {
                break;
            }
            tokio::time::sleep(SETTLE_POLL).await;
        }

        // 2. 溜まった変更パスを取り出し、同一ロック下で参照カウントを解放する
        let (batch, is_last_run) = {
            let mut st = self
                .watch
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.active_runs = st.active_runs.saturating_sub(1);
            let is_last = st.active_runs == 0;
            let known_files = if is_last {
                std::mem::take(&mut st.known_files)
            } else {
                st.known_files.clone()
            };
            let batch = CollectedBatch {
                dirty_paths: std::mem::take(&mut st.dirty_paths),
                first_event_was_create: std::mem::take(&mut st.first_event_was_create),
                removed_or_renamed_paths: std::mem::take(&mut st.removed_or_renamed_paths),
                removed_dirs: std::mem::take(&mut st.removed_dirs),
                created_dirs: std::mem::take(&mut st.created_dirs),
                known_files,
                initial_scan_truncated: st.initial_scan_truncated,
                self_saves: std::mem::take(&mut st.self_saves),
            };
            st.last_event_at = None;
            (batch, is_last)
        };
        if is_last_run {
            self.manager.detach_if_unused(&self.session_id, &self.watch);
        }

        if batch.dirty_paths.is_empty()
            && batch.created_dirs.is_empty()
            && batch.removed_or_renamed_paths.is_empty()
        {
            return;
        }

        // 3. ワークツリー内の実ファイルについて最新の SHA-256 rev を計算し重複除去する
        let canon_root = self.watch.canon_root.clone();
        let changes =
            match tokio::task::spawn_blocking(move || collect_file_changes(&canon_root, batch))
                .await
            {
                Ok(changes) => changes,
                Err(err) => {
                    tracing::warn!(
                        session_id = %self.session_id,
                        error = %err,
                        "変更ファイルの集計タスクが異常終了しました"
                    );
                    return;
                }
            };

        if !is_last_run {
            let mut st = self
                .watch
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for change in &changes {
                if change.rev.is_empty() {
                    st.known_files.remove(&change.path);
                } else {
                    st.known_files.insert(change.path.clone());
                }
            }
        }

        if changes.is_empty() {
            return;
        }

        // 4. ★ イベントとしてジャーナルに記録し 1 回にまとめて配信する
        let payload = FileChanged {
            session_id: self.session_id.clone(),
            changes,
        };
        let data = serde_json::to_value(&payload).unwrap_or(serde_json::Value::Null);
        if let Err(err) = ctx.journal_event("file.changed", data).await {
            tracing::warn!(
                session_id = %self.session_id,
                error = %err,
                "file.changed のジャーナル記録に失敗しました"
            );
        }
    }
}

impl Drop for RunWatchGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.manager.release_run(&self.session_id, &self.watch);
        }
    }
}

fn record_notify_event(
    canon_root: &Path,
    state: &Arc<Mutex<CollectorState>>,
    event: notify::Event,
) {
    let is_create = matches!(event.kind, EventKind::Create(_));
    let is_remove_or_rename = matches!(
        event.kind,
        EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
    );
    let is_remove_dir = matches!(event.kind, EventKind::Remove(RemoveKind::Folder));
    let is_possible_new_dir = matches!(
        event.kind,
        EventKind::Create(CreateKind::Folder | CreateKind::Any | CreateKind::Other)
            | EventKind::Modify(ModifyKind::Name(_))
    );
    let relevant = match event.kind {
        EventKind::Create(_) | EventKind::Remove(_) => true,
        EventKind::Modify(ModifyKind::Metadata(_)) => false,
        EventKind::Modify(_) => true,
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => true,
        EventKind::Access(_) | EventKind::Any | EventKind::Other => false,
    };
    if !relevant {
        return;
    }

    let mut st = state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut recorded = false;
    for path in event.paths {
        let Some(rel) = relative_worktree_path(canon_root, &path) else {
            continue;
        };
        st.first_event_was_create
            .entry(path.clone())
            .or_insert(is_create);
        if is_remove_or_rename {
            st.removed_or_renamed_paths.insert(rel);
        }
        if is_remove_dir {
            st.removed_dirs.insert(path.clone());
        }
        if is_possible_new_dir {
            st.created_dirs.insert(path.clone());
        }
        st.dirty_paths.insert(path);
        recorded = true;
    }
    if recorded {
        st.last_event_at = Some(Instant::now());
    }
}

fn collect_file_changes(canon_root: &Path, mut batch: CollectedBatch) -> Vec<FileChange> {
    // 1. 新規作成・移動先ディレクトリ配下のファイルも拾う（inotify の mkdir 直後レース・mv 対策）
    let mut scanned = 0usize;
    for dir in &batch.created_dirs {
        if scanned >= MAX_NEW_DIR_SCAN_ENTRIES {
            break;
        }
        if let Ok(meta) = std::fs::symlink_metadata(dir)
            && meta.is_dir()
            && !meta.file_type().is_symlink()
        {
            scan_new_dir(canon_root, dir, &mut batch.dirty_paths, &mut scanned);
        }
    }

    // 2. ディレクトリ移動（mv old new）やディレクトリ削除で配下のファイルに個別 Remove イベントが
    //    来ないケースを補うため、開始時に存在した配下ファイルを dirty_paths へ展開する。
    for removed_rel in &batch.removed_or_renamed_paths {
        let prefix = format!("{removed_rel}/");
        for known_rel in batch.known_files.range(prefix.clone()..) {
            if !known_rel.starts_with(&prefix) {
                break;
            }
            batch.dirty_paths.insert(canon_root.join(known_rel));
        }
    }

    let mut changes: BTreeMap<String, String> = BTreeMap::new();
    for abs_path in batch.dirty_paths {
        let Some(rel) = relative_worktree_path(canon_root, &abs_path) else {
            continue;
        };
        match std::fs::symlink_metadata(&abs_path) {
            Ok(meta) => {
                if !meta.file_type().is_symlink() && !meta.is_file() {
                    continue;
                }
                let Ok(Some(mut file)) = open_worktree_file_readonly(canon_root, &rel) else {
                    continue;
                };
                let Ok(file_meta) = file.metadata() else {
                    continue;
                };
                if !file_meta.is_file() || file_meta.len() > MAX_WATCH_HASH_BYTES {
                    continue;
                }
                let Ok(rev) = sha256_opened_file(&mut file) else {
                    continue;
                };
                if batch.self_saves.get(&rel).map(String::as_str) == Some(rev.as_str()) {
                    continue;
                }
                changes.insert(rel, rev);
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                // 開始前から存在していたファイルだけ削除（rev=""）として通知する。
                // 実行中に作成してそのまま消した一時ファイルやディレクトリ自身は除外する。
                let existed_before_run = if batch.known_files.contains(&rel) {
                    true
                } else if !batch.initial_scan_truncated {
                    false
                } else {
                    !batch
                        .first_event_was_create
                        .get(&abs_path)
                        .copied()
                        .unwrap_or(false)
                        && !batch.removed_dirs.contains(&abs_path)
                };
                if !existed_before_run {
                    continue;
                }
                changes.insert(rel, String::new());
            }
            Err(_) => {}
        }
    }

    changes
        .into_iter()
        .map(|(path, rev)| FileChange { path, rev })
        .collect()
}

/// 監視開始時点でワークツリー内に存在するファイル一覧をシンボリックリンクを辿らずに収集する。
fn scan_initial_files(canon_root: &Path) -> (BTreeSet<String>, bool) {
    let mut files = BTreeSet::new();
    let mut scanned = 0usize;
    let mut truncated = false;
    scan_initial_dir(
        canon_root,
        canon_root,
        &mut files,
        &mut scanned,
        &mut truncated,
    );
    (files, truncated)
}

fn scan_initial_dir(
    canon_root: &Path,
    dir: &Path,
    files: &mut BTreeSet<String>,
    scanned: &mut usize,
    truncated: &mut bool,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *scanned >= MAX_INITIAL_SCAN_ENTRIES {
            *truncated = true;
            break;
        }
        *scanned += 1;
        let path = entry.path();
        let Some(rel) = relative_worktree_path(canon_root, &path) else {
            continue;
        };
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            // ディレクトリシンボリックリンクは辿らず、ワークツリー内の通常ファイルを指す場合のみ記録する
            if let Ok(Some(file)) = open_worktree_file_readonly(canon_root, &rel)
                && let Ok(meta) = file.metadata()
                && meta.is_file()
            {
                files.insert(rel);
            }
            continue;
        }
        if ft.is_dir() {
            scan_initial_dir(canon_root, &path, files, scanned, truncated);
        } else if ft.is_file() {
            files.insert(rel);
        }
    }
}

fn scan_new_dir(canon_root: &Path, dir: &Path, out: &mut BTreeSet<PathBuf>, scanned: &mut usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *scanned >= MAX_NEW_DIR_SCAN_ENTRIES {
            break;
        }
        *scanned += 1;
        let path = entry.path();
        if relative_worktree_path(canon_root, &path).is_none() {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            scan_new_dir(canon_root, &path, out, scanned);
        } else if ft.is_file() {
            out.insert(path);
        }
    }
}
