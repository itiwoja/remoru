//! ワークツリー内に閉じ込めた安全なパス解決（FD 固定・`openat` ベース）。
//!
//! - `..`・絶対パス・NUL 文字・ワークツリー外を指すシンボリックリンク（ダングリング含む）を
//!   すべて `InvalidParam` として拒否する。
//! - ワークツリールートから `openat(..., O_DIRECTORY | O_NOFOLLOW)` で 1 階層ずつ FD を
//!   固定しながら辿るため、検証後に中間ディレクトリや末尾ファイルをシンボリックリンクへ
//!   差し替える TOCTOU 攻撃でワークツリー外へ脱出できない。

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag, openat, readlinkat};
use nix::sys::stat::{Mode, SFlag, fstatat};
use remoru_protocol::file::EntryKind;

use super::FileError;

/// シンボリックリンクの追跡上限（循環リンクによる無限ループ防止）。
const MAX_SYMLINK_HOPS: usize = 40;

/// ワークツリー内の固定済み親ディレクトリ FD と、その直下の対象エントリ名。
///
/// 後続の `openat` / `renameat` / `linkat` / `unlinkat` は必ずこの `parent_fd` と
/// `leaf_name` に対して `O_NOFOLLOW` 付きで実行する。
pub(super) struct PinnedParent {
    /// 正規化（canonicalize）済みのワークツリールート。
    pub canon_root: PathBuf,
    /// `/` 区切りの正規化済み相対パス（ユーザー要求の表現、空でない）。
    pub normalized_rel: String,
    /// 親ディレクトリの固定 FD（ワークツリー内であることが検証済み）。
    pub parent_fd: OwnedFd,
    /// `parent_fd` 直下の単一セグメント名（`/`・`..`・シンボリックリンクではない）。
    pub leaf_name: OsString,
}

/// ワークツリー内の固定済みディレクトリ FD（`file.list` 用）。
pub(super) struct PinnedDir {
    /// 正規化（canonicalize）済みのワークツリールート。
    pub canon_root: PathBuf,
    /// ワークツリールート自身の固定 FD（ディレクトリ内のシンボリックリンク検証用）。
    pub root_fd: OwnedFd,
    /// 対象ディレクトリの固定 FD（ワークツリー内であることが検証済み）。
    pub dir_fd: OwnedFd,
    /// `root_fd` から `dir_fd` までの相対セグメント列。
    pub dir_segments: Vec<OsString>,
}

#[derive(Debug)]
enum Step {
    Parent,
    Normal(OsString),
}

enum WalkOutcome {
    Dir {
        root_fd: OwnedFd,
        dir_fd: OwnedFd,
        dir_segments: Vec<OsString>,
    },
    Leaf {
        root_fd: OwnedFd,
        parent_fd: OwnedFd,
        parent_segments: Vec<OsString>,
        leaf_name: OsString,
    },
}

/// `rel_path` を `worktree_root` 配下のファイル操作用 `(parent_fd, leaf_name)` へ解決する。
///
/// ルート自身（`""` や `"."`）やディレクトリを直接指すシンボリックリンクは `InvalidParam`。
pub(super) fn resolve_pinned_parent(
    worktree_root: &Path,
    rel_path: &str,
) -> Result<PinnedParent, FileError> {
    let (canon_root, root_fd) = open_worktree_root(worktree_root)?;
    let segments = parse_rel_segments(rel_path)?;
    if segments.is_empty() {
        return Err(FileError::InvalidParam(
            "ファイルパスを指定してください".to_string(),
        ));
    }
    let normalized_rel = join_normalized_rel(&segments);

    match walk_pinned_entry(&canon_root, root_fd, segments)? {
        WalkOutcome::Leaf {
            parent_fd,
            leaf_name,
            ..
        } => Ok(PinnedParent {
            canon_root,
            normalized_rel,
            parent_fd,
            leaf_name,
        }),
        WalkOutcome::Dir { .. } => Err(FileError::InvalidParam(
            "ディレクトリはファイルとして操作できません".to_string(),
        )),
    }
}

/// `rel_path` を `worktree_root` 配下のディレクトリ FD（`PinnedDir`）へ解決する。
pub(super) fn resolve_pinned_dir(
    worktree_root: &Path,
    rel_path: &str,
) -> Result<PinnedDir, FileError> {
    let (canon_root, root_fd) = open_worktree_root(worktree_root)?;
    let segments = parse_rel_segments(rel_path)?;

    match walk_pinned_entry(&canon_root, root_fd, segments)? {
        WalkOutcome::Dir {
            root_fd,
            dir_fd,
            dir_segments,
        } => Ok(PinnedDir {
            canon_root,
            root_fd,
            dir_fd,
            dir_segments,
        }),
        WalkOutcome::Leaf {
            root_fd,
            parent_fd,
            mut parent_segments,
            leaf_name,
        } => {
            let dir_fd = openat(
                &parent_fd,
                leaf_name.as_os_str(),
                OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
                Mode::empty(),
            )
            .map_err(|errno| match errno {
                Errno::ENOENT => {
                    FileError::NotFound("指定されたディレクトリが見つかりません".to_string())
                }
                Errno::ENOTDIR => FileError::InvalidParam(
                    "指定されたパスはディレクトリではありません".to_string(),
                ),
                Errno::ELOOP => {
                    FileError::InvalidParam("シンボリックリンクが途中で変更されました".to_string())
                }
                other => FileError::Internal(format!(
                    "ディレクトリの確認に失敗しました: {}",
                    io::Error::from(other)
                )),
            })?;
            verify_fd_inside_root(&canon_root, &dir_fd)?;
            parent_segments.push(leaf_name);
            Ok(PinnedDir {
                canon_root,
                root_fd,
                dir_fd,
                dir_segments: parent_segments,
            })
        }
    }
}

/// `file.list` で見つけたシンボリックリンクがワークツリー内を指す場合だけその種別を返す。
///
/// ワークツリー外・循環リンク・ダングリングリンク・通常ファイル/ディレクトリ以外は `None`。
pub(super) fn classify_symlink_in_worktree(
    canon_root: &Path,
    root_fd: &OwnedFd,
    dir_segments: &[OsString],
    entry_name: &OsStr,
) -> Option<EntryKind> {
    let cloned_root = root_fd.try_clone().ok()?;
    let mut segments = dir_segments.to_vec();
    segments.push(entry_name.to_os_string());
    match walk_pinned_entry(canon_root, cloned_root, segments).ok()? {
        WalkOutcome::Dir { .. } => Some(EntryKind::Dir),
        WalkOutcome::Leaf {
            parent_fd,
            leaf_name,
            ..
        } => {
            let st = fstatat(
                &parent_fd,
                leaf_name.as_os_str(),
                AtFlags::AT_SYMLINK_NOFOLLOW,
            )
            .ok()?;
            let kind_bits = SFlag::from_bits_truncate(st.st_mode & SFlag::S_IFMT.bits());
            if kind_bits == SFlag::S_IFDIR {
                Some(EntryKind::Dir)
            } else if kind_bits == SFlag::S_IFREG {
                Some(EntryKind::File)
            } else {
                None
            }
        }
    }
}

/// 固定済み親ディレクトリ FD 直下の既存エントリを `O_NOFOLLOW | O_NONBLOCK` で読み取り専用オープンする。
///
/// 存在しない場合は `Ok(None)`。シンボリックリンクへ差し替えられていた場合は `InvalidParam`。
pub(super) fn open_pinned_existing(
    canon_root: &Path,
    parent_fd: &OwnedFd,
    leaf_name: &OsStr,
) -> Result<Option<File>, FileError> {
    match openat(
        parent_fd,
        leaf_name,
        OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK,
        Mode::empty(),
    ) {
        Ok(fd) => {
            verify_fd_inside_root(canon_root, &fd)?;
            Ok(Some(File::from(fd)))
        }
        Err(Errno::ENOENT) => Ok(None),
        Err(Errno::ELOOP) => Err(FileError::InvalidParam(
            "シンボリックリンクが途中で変更されました".to_string(),
        )),
        Err(Errno::ENXIO) => Err(FileError::InvalidParam(
            "通常ファイル以外は操作できません".to_string(),
        )),
        Err(other) => Err(FileError::Internal(format!(
            "ファイルを開けませんでした: {}",
            io::Error::from(other)
        ))),
    }
}

/// ワークツリー内の相対パス `rel_path` を FD 固定で読み取り専用オープンする（watcher のハッシュ計算用）。
pub(super) fn open_worktree_file_readonly(
    canon_root: &Path,
    rel_path: &str,
) -> Result<Option<File>, FileError> {
    let pinned = resolve_pinned_parent(canon_root, rel_path)?;
    open_pinned_existing(&pinned.canon_root, &pinned.parent_fd, &pinned.leaf_name)
}

/// ワークツリールートを正規化し、ディレクトリとして存在することを確認する。
pub(super) fn canonicalize_worktree_root(worktree_root: &Path) -> Result<PathBuf, FileError> {
    let canon = match std::fs::canonicalize(worktree_root) {
        Ok(p) => p,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(FileError::NotFound(
                "ワークツリーのディレクトリが存在しません".to_string(),
            ));
        }
        Err(err) => {
            return Err(FileError::Internal(format!(
                "ワークツリーの解決に失敗しました: {err}"
            )));
        }
    };
    if !canon.is_dir() {
        return Err(FileError::NotFound(
            "ワークツリーのディレクトリが存在しません".to_string(),
        ));
    }
    Ok(canon)
}

fn open_worktree_root(worktree_root: &Path) -> Result<(PathBuf, OwnedFd), FileError> {
    let canon_root = canonicalize_worktree_root(worktree_root)?;
    let root_file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_DIRECTORY | OFlag::O_CLOEXEC).bits())
        .open(&canon_root)
        .map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                FileError::NotFound("ワークツリーのディレクトリが存在しません".to_string())
            } else {
                FileError::Internal(format!("ワークツリーを開けませんでした: {err}"))
            }
        })?;
    Ok((canon_root, OwnedFd::from(root_file)))
}

fn parse_rel_segments(rel_path: &str) -> Result<Vec<OsString>, FileError> {
    if rel_path.contains('\0') {
        return Err(FileError::InvalidParam(
            "パスに不正な文字が含まれています".to_string(),
        ));
    }

    let mut segments: Vec<OsString> = Vec::new();
    for comp in Path::new(rel_path).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => segments.push(seg.to_os_string()),
            Component::RootDir | Component::Prefix(_) | Component::ParentDir => {
                return Err(FileError::InvalidParam(
                    "ワークツリー外のパスは指定できません".to_string(),
                ));
            }
        }
    }
    Ok(segments)
}

fn join_normalized_rel(segments: &[OsString]) -> String {
    segments
        .iter()
        .map(|s| s.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn walk_pinned_entry(
    canon_root: &Path,
    root_fd: OwnedFd,
    initial_segments: Vec<OsString>,
) -> Result<WalkOutcome, FileError> {
    let mut dir_stack: Vec<OwnedFd> = vec![root_fd];
    let mut dir_segments: Vec<OsString> = Vec::new();
    let mut pending: VecDeque<Step> = initial_segments.into_iter().map(Step::Normal).collect();
    let mut hops: usize = 0;

    while let Some(step) = pending.pop_front() {
        match step {
            Step::Parent => {
                if dir_stack.len() <= 1 {
                    return Err(FileError::InvalidParam(
                        "シンボリックリンク先がワークツリー外を指しています".to_string(),
                    ));
                }
                dir_stack.pop();
                dir_segments.pop();
            }
            Step::Normal(seg) => {
                let is_last = pending.is_empty();
                let cur_fd = dir_stack.last().expect("dir_stack always has root_fd");
                if !is_last {
                    match openat(
                        cur_fd,
                        seg.as_os_str(),
                        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
                        Mode::empty(),
                    ) {
                        Ok(next_fd) => {
                            verify_fd_inside_root(canon_root, &next_fd)?;
                            dir_stack.push(next_fd);
                            dir_segments.push(seg);
                        }
                        Err(Errno::ELOOP | Errno::ENOTDIR) => {
                            match readlinkat(cur_fd, seg.as_os_str()) {
                                Ok(target) => {
                                    expand_symlink(
                                        canon_root,
                                        Path::new(&target),
                                        &mut dir_stack,
                                        &mut dir_segments,
                                        &mut pending,
                                        &mut hops,
                                    )?;
                                }
                                Err(Errno::EINVAL | Errno::ENOENT) => {
                                    return Err(FileError::NotFound(
                                        "指定されたパスが見つかりません".to_string(),
                                    ));
                                }
                                Err(errno) => {
                                    return Err(FileError::Internal(format!(
                                        "シンボリックリンクの読み取りに失敗しました: {}",
                                        io::Error::from(errno)
                                    )));
                                }
                            }
                        }
                        Err(Errno::ENOENT) => {
                            return Err(FileError::NotFound(
                                "指定されたパスが見つかりません".to_string(),
                            ));
                        }
                        Err(errno) => {
                            return Err(FileError::Internal(format!(
                                "パスの確認に失敗しました: {}",
                                io::Error::from(errno)
                            )));
                        }
                    }
                } else {
                    match readlinkat(cur_fd, seg.as_os_str()) {
                        Ok(target) => {
                            expand_symlink(
                                canon_root,
                                Path::new(&target),
                                &mut dir_stack,
                                &mut dir_segments,
                                &mut pending,
                                &mut hops,
                            )?;
                        }
                        Err(Errno::EINVAL | Errno::ENOENT) => {
                            verify_fd_inside_root(canon_root, cur_fd)?;
                            let (root_fd, parent_fd) = split_root_and_top(dir_stack)?;
                            return Ok(WalkOutcome::Leaf {
                                root_fd,
                                parent_fd,
                                parent_segments: dir_segments,
                                leaf_name: seg,
                            });
                        }
                        Err(errno) => {
                            return Err(FileError::Internal(format!(
                                "パスの確認に失敗しました: {}",
                                io::Error::from(errno)
                            )));
                        }
                    }
                }
            }
        }
    }

    let cur_fd = dir_stack.last().expect("dir_stack always has root_fd");
    verify_fd_inside_root(canon_root, cur_fd)?;
    let (root_fd, dir_fd) = split_root_and_top(dir_stack)?;
    Ok(WalkOutcome::Dir {
        root_fd,
        dir_fd,
        dir_segments,
    })
}

fn split_root_and_top(mut dir_stack: Vec<OwnedFd>) -> Result<(OwnedFd, OwnedFd), FileError> {
    if dir_stack.len() == 1 {
        let root_fd = dir_stack.remove(0);
        let top_fd = root_fd.try_clone().map_err(|err| {
            FileError::Internal(format!("ディレクトリ FD の複製に失敗しました: {err}"))
        })?;
        Ok((root_fd, top_fd))
    } else {
        let top_fd = dir_stack.pop().expect("dir_stack len >= 2");
        let root_fd = dir_stack.remove(0);
        Ok((root_fd, top_fd))
    }
}

fn expand_symlink(
    canon_root: &Path,
    target: &Path,
    dir_stack: &mut Vec<OwnedFd>,
    dir_segments: &mut Vec<OsString>,
    pending: &mut VecDeque<Step>,
    hops: &mut usize,
) -> Result<(), FileError> {
    *hops += 1;
    if *hops > MAX_SYMLINK_HOPS {
        return Err(FileError::InvalidParam(
            "シンボリックリンクの参照が深すぎるか循環しています".to_string(),
        ));
    }

    if target.is_absolute() {
        let rel_inside = if let Ok(rel) = target.strip_prefix(canon_root) {
            rel.to_path_buf()
        } else {
            let Some(norm_abs) = lexical_normalize_absolute(target) else {
                return Err(FileError::InvalidParam(
                    "シンボリックリンク先がワークツリー外を指しています".to_string(),
                ));
            };
            let Ok(rel) = norm_abs.strip_prefix(canon_root) else {
                return Err(FileError::InvalidParam(
                    "シンボリックリンク先がワークツリー外を指しています".to_string(),
                ));
            };
            rel.to_path_buf()
        };
        dir_stack.truncate(1);
        dir_segments.clear();
        prepend_target_steps(pending, &rel_inside)?;
    } else {
        prepend_target_steps(pending, target)?;
    }
    Ok(())
}

/// 開いた FD の実パスが `canon_root` 配下に留まっていることを二重確認する（Linux procfs 補助検証）。
pub(super) fn verify_fd_inside_root<Fd: AsFd>(canon_root: &Path, fd: &Fd) -> Result<(), FileError> {
    #[cfg(target_os = "linux")]
    {
        let proc_link = format!("/proc/self/fd/{}", fd.as_fd().as_raw_fd());
        if let Ok(resolved) = std::fs::read_link(&proc_link) {
            // 直前に削除されたファイル（" (deleted)" 付与）はスキップし、通常パスのみ厳格検証する
            let deleted_suffix = resolved.to_str().is_some_and(|s| s.ends_with(" (deleted)"));
            if !deleted_suffix && !resolved.starts_with(canon_root) {
                return Err(FileError::InvalidParam(
                    "ワークツリー外のパスは指定できません".to_string(),
                ));
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (canon_root, fd);
    }
    Ok(())
}

/// シンボリックリンクのターゲットのコンポーネントを `pending` の先頭へ順を保って積む。
fn prepend_target_steps(pending: &mut VecDeque<Step>, target: &Path) -> Result<(), FileError> {
    let mut steps = Vec::new();
    for comp in target.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => steps.push(Step::Parent),
            Component::Normal(s) => steps.push(Step::Normal(s.to_os_string())),
            Component::RootDir | Component::Prefix(_) => {
                return Err(FileError::InvalidParam(
                    "シンボリックリンク先がワークツリー外を指しています".to_string(),
                ));
            }
        }
    }
    for step in steps.into_iter().rev() {
        pending.push_front(step);
    }
    Ok(())
}

/// 絶対パスをファイルシステムに触れず字句正規化する（ルートより上へ出たら `None`）。
fn lexical_normalize_absolute(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => out.push(comp.as_os_str()),
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::CurDir => {}
            Component::Normal(s) => out.push(s),
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
        }
    }
    Some(out)
}

/// 監視イベントなどで得た絶対パス `candidate` を、`canon_root` からの `/` 区切り相対パスへ変換する。
///
/// ワークツリー外・ルート自身・`.git` 配下・remoru の一時ファイル・非 UTF-8 パスは `None`。
pub(super) fn relative_worktree_path(canon_root: &Path, candidate: &Path) -> Option<String> {
    let rel = candidate.strip_prefix(canon_root).ok()?;
    let mut parts = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str()?;
                if s == ".git" {
                    return None;
                }
                parts.push(s);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    let last = *parts.last()?;
    if last.starts_with(super::ATOMIC_TMP_PREFIX) {
        return None;
    }
    Some(parts.join("/"))
}
