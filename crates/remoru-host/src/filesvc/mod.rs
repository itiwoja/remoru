//! ワークツリー内のファイル閲覧・編集・変更監視（`file.list` / `file.read` / `file.save` / `file.changed`）。
//!
//! 仕様は docs/design/05_api.md「ファイル・履歴」・
//! docs/design/01_requirements.md「ファイル閲覧・編集」。

mod path;
mod watcher;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nix::dir::Dir;
use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag, openat, renameat};
use nix::sys::stat::{Mode, SFlag, fstatat};
use nix::unistd::{UnlinkatFlags, linkat, unlinkat};
use remoru_protocol::file::{
    EntryKind, FileEntry, FileList, FileListResponse, FileRead, FileReadResponse, FileSave,
};
use remoru_protocol::{Envelope, ErrorCode, ErrorDetails, FileConflictDetails};
use sha2::{Digest, Sha256};

use crate::id::new_ulid;
use crate::session::{DispatchContext, MessageHandler};
use crate::store::error::StoreError;
use crate::store::handle::StoreHandle;

use self::path::{
    PinnedDir, classify_symlink_in_worktree, open_pinned_existing, resolve_pinned_dir,
    resolve_pinned_parent,
};

pub use self::watcher::{FileWatchManager, RunWatchGuard};

/// 読み込み・保存できるテキストファイルの最大サイズ（2 MiB）。
pub const MAX_FILE_SIZE: u64 = 2 * 1024 * 1024;

/// 原子書き込みに使う一時ファイル名の接頭辞（一覧・変更監視から除外する）。
pub(super) const ATOMIC_TMP_PREFIX: &str = ".remoru-tmp-";

/// ストリーミング SHA-256 計算時の読み込みバッファサイズ（64 KiB）。
const HASH_BUF_SIZE: usize = 64 * 1024;

/// ファイル操作のエラー。
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error("{0}")]
    InvalidParam(String),
    #[error("{0}")]
    NotFound(String),
    #[error("ファイルが外部で変更されているため保存できません")]
    Conflict {
        current_rev: String,
        current_content: String,
    },
    #[error("{0}")]
    Internal(String),
}

impl FileError {
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::InvalidParam(_) => ErrorCode::InvalidParam,
            Self::NotFound(_) => ErrorCode::NotFound,
            Self::Conflict { .. } => ErrorCode::FileConflict,
            Self::Internal(_) => ErrorCode::Internal,
        }
    }

    pub fn details(&self) -> Option<ErrorDetails> {
        match self {
            Self::Conflict {
                current_rev,
                current_content,
            } => Some(ErrorDetails::FileConflict(FileConflictDetails {
                current_rev: current_rev.clone(),
                current_content: current_content.clone(),
            })),
            _ => None,
        }
    }
}

/// バイト列の SHA-256 を小文字 16 進文字列（64 文字）で返す。
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    bytes_to_hex(&digest)
}

/// 開き済みのファイル FD をストリーム読み込みして SHA-256（小文字 16 進 64 文字）を返す。
pub(super) fn sha256_opened_file(file: &mut File) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; HASH_BUF_SIZE];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    Ok(bytes_to_hex(&digest))
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// バイナリ判定：NUL バイトを含む、または UTF-8 として不正なバイト列をバイナリとみなす。
fn is_binary(bytes: &[u8]) -> bool {
    bytes.contains(&0) || std::str::from_utf8(bytes).is_err()
}

/// `file.list` / `file.read` / `file.save` を扱うサービス兼ディスパッチャハンドラ。
pub struct FileService {
    store: StoreHandle,
    watcher: Arc<FileWatchManager>,
    save_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl FileService {
    pub fn new(store: StoreHandle, watcher: Arc<FileWatchManager>) -> Self {
        Self {
            store,
            watcher,
            save_locks: Mutex::new(HashMap::new()),
        }
    }

    async fn resolve_session_worktree(&self, session_id: &str) -> Result<PathBuf, FileError> {
        let found = self
            .store
            .find_session(session_id.to_string())
            .await
            .map_err(map_store_err)?;
        let Some(entry) = found else {
            return Err(FileError::NotFound(format!(
                "セッションが見つかりません: {session_id}"
            )));
        };
        Ok(PathBuf::from(entry.record.worktree_path))
    }

    fn session_save_lock(&self, session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut guard = self
            .save_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            guard
                .entry(session_id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    /// `file.list`：ワークツリー内の指定ディレクトリ直下の 1 階層を返す。
    pub async fn list(&self, req: FileList) -> Result<FileListResponse, FileError> {
        let worktree_root = self.resolve_session_worktree(&req.session_id).await?;
        let rel_path = req.path;
        tokio::task::spawn_blocking(move || list_blocking(&worktree_root, &rel_path))
            .await
            .map_err(|err| {
                FileError::Internal(format!("ファイル一覧タスクの実行に失敗しました: {err}"))
            })?
    }

    /// `file.read`：テキストファイルを読み込み、`rev`（SHA-256 16 進）とともに返す。
    pub async fn read(&self, req: FileRead) -> Result<FileReadResponse, FileError> {
        let worktree_root = self.resolve_session_worktree(&req.session_id).await?;
        let rel_path = req.path;
        tokio::task::spawn_blocking(move || read_blocking(&worktree_root, &rel_path))
            .await
            .map_err(|err| {
                FileError::Internal(format!("ファイル読み込みタスクの実行に失敗しました: {err}"))
            })?
    }

    /// `file.save`：`baseRev` を照合し、一致すれば原子的に保存する。不一致なら `FILE_CONFLICT`。
    pub async fn save(&self, req: FileSave) -> Result<(), FileError> {
        if req.content.len() as u64 > MAX_FILE_SIZE {
            return Err(FileError::InvalidParam(
                "ファイルサイズが 2MB を超えています".to_string(),
            ));
        }
        if req.content.as_bytes().contains(&0) {
            return Err(FileError::InvalidParam(
                "バイナリデータは保存できません".to_string(),
            ));
        }

        let worktree_root = self.resolve_session_worktree(&req.session_id).await?;
        let session_lock = self.session_save_lock(&req.session_id);
        let _guard = session_lock.lock().await;

        let session_id = req.session_id;
        let rel_path = req.path;
        let base_rev = req.base_rev;
        let content = req.content;

        let watcher = Arc::clone(&self.watcher);
        tokio::task::spawn_blocking(move || {
            save_blocking(
                &worktree_root,
                &session_id,
                &rel_path,
                &base_rev,
                &content,
                &watcher,
            )
        })
        .await
        .map_err(|err| {
            FileError::Internal(format!("ファイル保存タスクの実行に失敗しました: {err}"))
        })??;

        Ok(())
    }

    async fn handle_list(&self, ctx: &DispatchContext, req: &Envelope) {
        let payload: FileList = match serde_json::from_value(req.data.clone()) {
            Ok(v) => v,
            Err(err) => {
                ctx.reply_error(
                    req,
                    ErrorCode::InvalidParam,
                    format!("file.list のパラメータが不正です: {err}"),
                    None,
                )
                .await;
                return;
            }
        };
        match self.list(payload).await {
            Ok(resp) => match serde_json::to_value(resp) {
                Ok(data) => ctx.reply_ok(req, data).await,
                Err(err) => {
                    ctx.reply_error(req, ErrorCode::Internal, err.to_string(), None)
                        .await;
                }
            },
            Err(err) => {
                ctx.reply_error(req, err.code(), err.to_string(), err.details())
                    .await;
            }
        }
    }

    async fn handle_read(&self, ctx: &DispatchContext, req: &Envelope) {
        let payload: FileRead = match serde_json::from_value(req.data.clone()) {
            Ok(v) => v,
            Err(err) => {
                ctx.reply_error(
                    req,
                    ErrorCode::InvalidParam,
                    format!("file.read のパラメータが不正です: {err}"),
                    None,
                )
                .await;
                return;
            }
        };
        match self.read(payload).await {
            Ok(resp) => match serde_json::to_value(resp) {
                Ok(data) => ctx.reply_ok(req, data).await,
                Err(err) => {
                    ctx.reply_error(req, ErrorCode::Internal, err.to_string(), None)
                        .await;
                }
            },
            Err(err) => {
                ctx.reply_error(req, err.code(), err.to_string(), err.details())
                    .await;
            }
        }
    }

    async fn handle_save(&self, ctx: &DispatchContext, req: &Envelope) {
        let payload: FileSave = match serde_json::from_value(req.data.clone()) {
            Ok(v) => v,
            Err(err) => {
                ctx.reply_error(
                    req,
                    ErrorCode::InvalidParam,
                    format!("file.save のパラメータが不正です: {err}"),
                    None,
                )
                .await;
                return;
            }
        };
        match self.save(payload).await {
            Ok(()) => ctx.reply_empty(req).await,
            Err(err) => {
                ctx.reply_error(req, err.code(), err.to_string(), err.details())
                    .await;
            }
        }
    }
}

#[async_trait]
impl MessageHandler for FileService {
    async fn handle(&self, ctx: &DispatchContext, envelope: Envelope) {
        match envelope.kind.as_str() {
            "file.list" => self.handle_list(ctx, &envelope).await,
            "file.read" => self.handle_read(ctx, &envelope).await,
            "file.save" => self.handle_save(ctx, &envelope).await,
            other => {
                ctx.reply_error(
                    &envelope,
                    ErrorCode::InvalidParam,
                    format!("未対応のメッセージ種別です: {other}"),
                    None,
                )
                .await;
            }
        }
    }
}

fn list_blocking(worktree_root: &Path, rel_path: &str) -> Result<FileListResponse, FileError> {
    let PinnedDir {
        canon_root,
        root_fd,
        dir_fd,
        dir_segments,
    } = resolve_pinned_dir(worktree_root, rel_path)?;

    let mut dir = Dir::from_fd(dir_fd).map_err(|errno| {
        FileError::Internal(format!(
            "ディレクトリの読み込みに失敗しました: {}",
            io::Error::from(errno)
        ))
    })?;

    let mut raw_entries: Vec<(String, Option<nix::dir::Type>)> = Vec::new();
    for entry_res in dir.iter() {
        let Ok(entry) = entry_res else {
            continue;
        };
        let Ok(name) = entry.file_name().to_str() else {
            continue;
        };
        if name == "." || name == ".." || name == ".git" || name.starts_with(ATOMIC_TMP_PREFIX) {
            continue;
        }
        raw_entries.push((name.to_string(), entry.file_type()));
    }

    let mut entries = Vec::new();
    for (name, file_type) in raw_entries {
        let kind = match file_type {
            Some(nix::dir::Type::Directory) => EntryKind::Dir,
            Some(nix::dir::Type::File) => EntryKind::File,
            Some(nix::dir::Type::Symlink) => {
                let Some(k) = classify_symlink_in_worktree(
                    &canon_root,
                    &root_fd,
                    &dir_segments,
                    OsStr::new(&name),
                ) else {
                    continue;
                };
                k
            }
            Some(_) => continue,
            None => {
                let Ok(st) = fstatat(&dir, name.as_str(), AtFlags::AT_SYMLINK_NOFOLLOW) else {
                    continue;
                };
                let ft = SFlag::from_bits_truncate(st.st_mode & SFlag::S_IFMT.bits());
                if ft == SFlag::S_IFDIR {
                    EntryKind::Dir
                } else if ft == SFlag::S_IFREG {
                    EntryKind::File
                } else if ft == SFlag::S_IFLNK {
                    let Some(k) = classify_symlink_in_worktree(
                        &canon_root,
                        &root_fd,
                        &dir_segments,
                        OsStr::new(&name),
                    ) else {
                        continue;
                    };
                    k
                } else {
                    continue;
                }
            }
        };
        entries.push(FileEntry { name, kind });
    }

    entries.sort_by(|a, b| {
        let kind_rank = |k: EntryKind| match k {
            EntryKind::Dir => 0u8,
            EntryKind::File => 1u8,
        };
        kind_rank(a.kind)
            .cmp(&kind_rank(b.kind))
            .then_with(|| a.name.cmp(&b.name))
    });

    Ok(FileListResponse { entries })
}

fn read_blocking(worktree_root: &Path, rel_path: &str) -> Result<FileReadResponse, FileError> {
    read_blocking_with_hook(worktree_root, rel_path, || {})
}

pub(super) fn read_blocking_with_hook<F>(
    worktree_root: &Path,
    rel_path: &str,
    after_resolve: F,
) -> Result<FileReadResponse, FileError>
where
    F: FnOnce(),
{
    let pinned = resolve_pinned_parent(worktree_root, rel_path)?;
    after_resolve();
    let Some(file) =
        open_pinned_existing(&pinned.canon_root, &pinned.parent_fd, &pinned.leaf_name)?
    else {
        return Err(FileError::NotFound(
            "指定されたファイルが見つかりません".to_string(),
        ));
    };

    let (content, rev) = read_text_from_opened_file(file)?;
    Ok(FileReadResponse {
        path: pinned.normalized_rel,
        rev,
        content,
    })
}

/// テストで保存途中の競合・権限・リンク差し替えを決定論的に検証するためのフック。
#[derive(Default)]
pub(super) struct SaveHooks<'a> {
    /// パス解決直後・初回オープン前に呼ばれる。
    pub after_resolve: Option<&'a mut dyn FnMut()>,
    /// 一時ファイル作成＋権限設定直後・本文 `write_all` 前に呼ばれる（引数は一時ファイル名）。
    pub before_write_body: Option<&'a mut dyn FnMut(&str)>,
    /// 本文書き出し完了後・置換直前の `baseRev` 再照合（または `linkat`）直前に呼ばれる。
    pub before_commit: Option<&'a mut dyn FnMut(&str)>,
}

fn save_blocking(
    worktree_root: &Path,
    session_id: &str,
    rel_path: &str,
    base_rev: &str,
    content: &str,
    watcher: &FileWatchManager,
) -> Result<(), FileError> {
    save_blocking_with_hooks(
        worktree_root,
        session_id,
        rel_path,
        base_rev,
        content,
        watcher,
        SaveHooks::default(),
    )
}

pub(super) fn save_blocking_with_hooks(
    worktree_root: &Path,
    session_id: &str,
    rel_path: &str,
    base_rev: &str,
    content: &str,
    watcher: &FileWatchManager,
    mut hooks: SaveHooks<'_>,
) -> Result<(), FileError> {
    let pinned = resolve_pinned_parent(worktree_root, rel_path)?;
    if let Some(cb) = hooks.after_resolve.as_deref_mut() {
        cb();
    }

    let existing_mode =
        match open_pinned_existing(&pinned.canon_root, &pinned.parent_fd, &pinned.leaf_name)? {
            Some(file) => {
                let meta = file.metadata().map_err(|err| {
                    FileError::Internal(format!("ファイルの確認に失敗しました: {err}"))
                })?;
                if meta.is_dir() {
                    return Err(FileError::InvalidParam(
                        "ディレクトリへは保存できません".to_string(),
                    ));
                }
                if !meta.is_file() {
                    return Err(FileError::InvalidParam(
                        "通常ファイル以外へは保存できません".to_string(),
                    ));
                }
                let mode = meta.permissions().mode() & 0o777;
                let (current_content, current_rev) = read_text_from_opened_file(file)?;
                if current_rev != base_rev {
                    return Err(FileError::Conflict {
                        current_rev,
                        current_content,
                    });
                }
                Some(mode)
            }
            None => {
                if !base_rev.is_empty() {
                    return Err(FileError::NotFound(
                        "保存先のファイルが見つかりません".to_string(),
                    ));
                }
                None
            }
        };

    let target_mode = existing_mode.unwrap_or(0o600);
    let tmp_name = format!("{ATOMIC_TMP_PREFIX}{}", new_ulid());

    // 一時ファイルは作成時点から 0600 とし、本文を書き込む前に最終権限（元ファイルの権限 / 新規は 0600）を設定する。
    let tmp_fd = openat(
        &pinned.parent_fd,
        tmp_name.as_str(),
        OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
        Mode::from_bits_truncate(0o600),
    )
    .map_err(|errno| {
        FileError::Internal(format!(
            "一時ファイルの作成に失敗しました: {}",
            io::Error::from(errno)
        ))
    })?;
    let mut tmp_guard = TempFileGuard::new(&pinned.parent_fd, &tmp_name);

    {
        let mut tmp = File::from(tmp_fd);
        tmp.set_permissions(fs::Permissions::from_mode(target_mode))
            .map_err(|err| {
                FileError::Internal(format!("一時ファイルの権限設定に失敗しました: {err}"))
            })?;
        if let Some(cb) = hooks.before_write_body.as_deref_mut() {
            cb(&tmp_name);
        }
        tmp.write_all(content.as_bytes()).map_err(|err| {
            FileError::Internal(format!("ファイルの書き込みに失敗しました: {err}"))
        })?;
        tmp.flush().map_err(|err| {
            FileError::Internal(format!("ファイルのフラッシュに失敗しました: {err}"))
        })?;
    }

    if let Some(cb) = hooks.before_commit.as_deref_mut() {
        cb(&tmp_name);
    }

    let new_rev = sha256_hex(content.as_bytes());
    if existing_mode.is_none() {
        commit_new_file(
            &pinned.canon_root,
            &pinned.parent_fd,
            &pinned.leaf_name,
            &pinned.normalized_rel,
            &tmp_name,
            &mut tmp_guard,
            session_id,
            &new_rev,
            watcher,
        )
    } else {
        commit_existing_file(
            &pinned.canon_root,
            &pinned.parent_fd,
            &pinned.leaf_name,
            &pinned.normalized_rel,
            &tmp_name,
            &mut tmp_guard,
            session_id,
            base_rev,
            &new_rev,
            watcher,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn commit_new_file(
    canon_root: &Path,
    parent_fd: &OwnedFd,
    leaf_name: &OsString,
    normalized_rel: &str,
    tmp_name: &str,
    tmp_guard: &mut TempFileGuard<'_>,
    session_id: &str,
    new_rev: &str,
    watcher: &FileWatchManager,
) -> Result<(), FileError> {
    watcher.record_self_save(session_id, normalized_rel, new_rev);
    match linkat(
        parent_fd,
        tmp_name,
        parent_fd,
        leaf_name.as_os_str(),
        AtFlags::empty(),
    ) {
        Ok(()) => {
            // linkat 成功後は一時ファイル名だけ unlink する（tmp_guard.drop で実施）
            Ok(())
        }
        Err(Errno::EEXIST) => {
            watcher.clear_self_save(session_id, normalized_rel, new_rev);
            conflict_from_existing_target(canon_root, parent_fd, leaf_name)
        }
        Err(errno) if io::Error::from(errno).kind() == ErrorKind::Unsupported => {
            // ハードリンク非対応 FS 向けフォールバック：直前に未存在を再確認してから renameat
            match open_pinned_existing(canon_root, parent_fd, leaf_name)? {
                Some(file) => {
                    watcher.clear_self_save(session_id, normalized_rel, new_rev);
                    let (current_content, current_rev) = read_text_from_opened_file(file)?;
                    Err(FileError::Conflict {
                        current_rev,
                        current_content,
                    })
                }
                None => {
                    renameat(parent_fd, tmp_name, parent_fd, leaf_name.as_os_str()).map_err(
                        |rename_err| {
                            watcher.clear_self_save(session_id, normalized_rel, new_rev);
                            FileError::Internal(format!(
                                "ファイルの保存に失敗しました: {}",
                                io::Error::from(rename_err)
                            ))
                        },
                    )?;
                    tmp_guard.disarm();
                    Ok(())
                }
            }
        }
        Err(errno) => {
            watcher.clear_self_save(session_id, normalized_rel, new_rev);
            Err(FileError::Internal(format!(
                "ファイルの保存に失敗しました: {}",
                io::Error::from(errno)
            )))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn commit_existing_file(
    canon_root: &Path,
    parent_fd: &OwnedFd,
    leaf_name: &OsString,
    normalized_rel: &str,
    tmp_name: &str,
    tmp_guard: &mut TempFileGuard<'_>,
    session_id: &str,
    base_rev: &str,
    new_rev: &str,
    watcher: &FileWatchManager,
) -> Result<(), FileError> {
    // 置換直前に現在の対象を FD 固定で開き直し、baseRev を再照合して外部更新の競合窓を最小化する。
    let Some(latest_file) = open_pinned_existing(canon_root, parent_fd, leaf_name)? else {
        return Err(FileError::NotFound(
            "保存先のファイルが見つかりません".to_string(),
        ));
    };
    let (latest_content, latest_rev) = read_text_from_opened_file(latest_file)?;
    if latest_rev != base_rev {
        return Err(FileError::Conflict {
            current_rev: latest_rev,
            current_content: latest_content,
        });
    }

    watcher.record_self_save(session_id, normalized_rel, new_rev);
    renameat(parent_fd, tmp_name, parent_fd, leaf_name.as_os_str()).map_err(|errno| {
        watcher.clear_self_save(session_id, normalized_rel, new_rev);
        FileError::Internal(format!(
            "ファイルの保存に失敗しました: {}",
            io::Error::from(errno)
        ))
    })?;
    tmp_guard.disarm();
    Ok(())
}

fn conflict_from_existing_target(
    canon_root: &Path,
    parent_fd: &OwnedFd,
    leaf_name: &OsString,
) -> Result<(), FileError> {
    match open_pinned_existing(canon_root, parent_fd, leaf_name)? {
        Some(file) => {
            let (current_content, current_rev) = read_text_from_opened_file(file)?;
            Err(FileError::Conflict {
                current_rev,
                current_content,
            })
        }
        None => Err(FileError::Conflict {
            current_rev: String::new(),
            current_content: String::new(),
        }),
    }
}

/// 開き済みの通常ファイル FD から 2 MiB 上限とバイナリ判定を行いつつ読み込む。
fn read_text_from_opened_file(file: File) -> Result<(String, String), FileError> {
    let meta = file
        .metadata()
        .map_err(|err| FileError::Internal(format!("ファイルの確認に失敗しました: {err}")))?;
    if meta.is_dir() {
        return Err(FileError::InvalidParam(
            "ディレクトリは読み込めません".to_string(),
        ));
    }
    if !meta.is_file() {
        return Err(FileError::InvalidParam(
            "通常ファイル以外は読み込めません".to_string(),
        ));
    }
    if meta.len() > MAX_FILE_SIZE {
        return Err(FileError::InvalidParam(
            "ファイルサイズが 2MB を超えています".to_string(),
        ));
    }

    let mut buf = Vec::with_capacity((meta.len() as usize).min(MAX_FILE_SIZE as usize));
    file.take(MAX_FILE_SIZE + 1)
        .read_to_end(&mut buf)
        .map_err(|err| FileError::Internal(format!("ファイルの読み込みに失敗しました: {err}")))?;

    if buf.len() as u64 > MAX_FILE_SIZE {
        return Err(FileError::InvalidParam(
            "ファイルサイズが 2MB を超えています".to_string(),
        ));
    }
    if is_binary(&buf) {
        return Err(FileError::InvalidParam(
            "バイナリファイルは読み込めません".to_string(),
        ));
    }

    let rev = sha256_hex(&buf);
    let content = String::from_utf8(buf)
        .map_err(|_| FileError::InvalidParam("バイナリファイルは読み込めません".to_string()))?;
    Ok((content, rev))
}

struct TempFileGuard<'a> {
    parent_fd: &'a OwnedFd,
    tmp_name: &'a str,
    active: bool,
}

impl<'a> TempFileGuard<'a> {
    fn new(parent_fd: &'a OwnedFd, tmp_name: &'a str) -> Self {
        Self {
            parent_fd,
            tmp_name,
            active: true,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempFileGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = unlinkat(self.parent_fd, self.tmp_name, UnlinkatFlags::NoRemoveDir);
        }
    }
}

fn map_store_err(err: StoreError) -> FileError {
    match err {
        StoreError::InvalidKey(msg) => FileError::InvalidParam(msg),
        StoreError::NotFound(msg) => FileError::NotFound(msg),
        other => FileError::Internal(other.to_string()),
    }
}
