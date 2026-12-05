//! 外の世界への入口。実物は [`RealSystem`]、テストでは偽物（`fake.rs`）を使う。

use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use async_trait::async_trait;

use crate::gateway::token::PairingToken;
use crate::store::error::StoreError;
use crate::store::handle::StoreHandle;

/// ファイルの所有者。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Owner {
    pub uid: u32,
    pub gid: u32,
}

impl Owner {
    pub const ROOT: Owner = Owner { uid: 0, gid: 0 };
}

/// コマンドの実行結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// DB 設定の書き込み失敗。稼働中の serve が DB を開いているときだけ `Locked`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Locked,
    Other(String),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::Locked => f.write_str("DB が別のプロセスに開かれています"),
            ConfigError::Other(m) => f.write_str(m),
        }
    }
}

#[async_trait]
pub trait System: Send + Sync {
    /// 環境変数。未設定・空は `None`。
    fn env_var(&self, name: &str) -> Option<String>;
    fn read_file(&self, path: &Path) -> io::Result<String>;
    /// 実行者のデータ（トークン）を root で読む。リンクを追わず、通常ファイル・所有者を確かめ、0600 に整える。
    fn read_private_file(&self, path: &Path, owner: Owner) -> io::Result<String>;
    fn path_exists(&self, path: &Path) -> bool;
    /// root（実効 uid 0）で動いているか。
    fn is_root(&self) -> bool;
    fn current_exe(&self) -> io::Result<PathBuf>;
    /// ディレクトリを作り（途中の親は 0755）、末端の権限と所有者をそろえる。既にあっても整える。
    fn create_dir(&self, path: &Path, mode: u32, owner: Owner) -> io::Result<()>;
    /// 一時ファイル＋ rename でファイルを置く。
    fn write_file(&self, path: &Path, contents: &str, mode: u32, owner: Owner) -> io::Result<()>;
    /// コマンドを実行する。起動できなかった（無い・権限）ときは `Err`。
    fn run(&self, program: &str, args: &[String]) -> io::Result<CmdOutput>;
    /// 新しいペアリングトークンの文字列。
    fn generate_token(&self) -> Result<String, String>;
    /// DB に `cfg/repos_root` と `cfg/install_done` を書き、DB を `owner`・0600 にする。
    async fn save_host_config(
        &self,
        db_path: &Path,
        repos_root: &str,
        owner: Owner,
    ) -> Result<(), ConfigError>;
}

pub struct RealSystem;

// ---- root が実行者のデータに触るための、リンクを追わないファイル操作 ----
//
// root で動く install が実行者の持ち物（~/remoru → / のようなリンクや、検査後の差し替え）に
// 騙されて他人のファイルを chown・読み書きしないよう、パスを名前で何度も引かず、
// 親から 1 段ずつ O_NOFOLLOW で開いた FD を基準に openat / fchown / fchmod を行う。

use std::os::fd::{AsRawFd, OwnedFd};

use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag, open, openat, renameat};
use nix::sys::stat::{Mode, SFlag, fchmod, fstat, fstatat, mkdirat};
use nix::unistd::{Gid, Uid, UnlinkatFlags, fchown, unlinkat};

fn errno(e: Errno) -> io::Error {
    io::Error::from(e)
}

fn chown_fd(fd: &OwnedFd, owner: Owner) -> io::Result<()> {
    fchown(
        fd,
        Some(Uid::from_raw(owner.uid)),
        Some(Gid::from_raw(owner.gid)),
    )
    .map_err(errno)
}

fn chmod_fd(fd: &OwnedFd, mode: u32) -> io::Result<()> {
    fchmod(fd, Mode::from_bits_truncate(mode)).map_err(errno)
}

fn is_kind(mode: u32, kind: SFlag) -> bool {
    mode & SFlag::S_IFMT.bits() == kind.bits()
}

/// 絶対パスを `/` から 1 段ずつ開く。戻り値は末端ディレクトリの FD と、末端をこの呼び出しで作ったか。
///
/// - 途中・末端がリンクなら拒否する。ただし root 所有で、他人が書き込めないディレクトリの中の
///   リンク（`/home → /usr/home` など、管理者が作ったもの）は辿る
/// - `create` があれば無い階層を作る（作った階層は `owner`・0755）
fn open_dir_nofollow(path: &Path, create: Option<Owner>) -> io::Result<(OwnedFd, bool)> {
    use std::path::Component;

    if !path.is_absolute() {
        return Err(io::Error::other(format!(
            "絶対パスではありません: {}",
            path.display()
        )));
    }
    let dir_flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC;
    let mut dir = open("/", dir_flags, Mode::empty()).map_err(errno)?;
    let mut created = false;
    for component in path.components() {
        let name = match component {
            Component::RootDir | Component::CurDir => continue,
            Component::Normal(name) => name,
            _ => {
                return Err(io::Error::other(format!(
                    "パスに .. は使えません: {}",
                    path.display()
                )));
            }
        };
        created = false;
        match openat(&dir, name, dir_flags | OFlag::O_NOFOLLOW, Mode::empty()) {
            Ok(fd) => dir = fd,
            Err(Errno::ENOENT) if create.is_some() => {
                mkdirat(&dir, name, Mode::from_bits_truncate(0o700)).map_err(errno)?;
                let fd = openat(&dir, name, dir_flags | OFlag::O_NOFOLLOW, Mode::empty())
                    .map_err(errno)?;
                if let Some(owner) = create {
                    chown_fd(&fd, owner)?;
                }
                chmod_fd(&fd, 0o755)?;
                created = true;
                dir = fd;
            }
            Err(Errno::ELOOP | Errno::ENOTDIR) => {
                let link = fstatat(&dir, name, AtFlags::AT_SYMLINK_NOFOLLOW).map_err(errno)?;
                let parent = fstat(&dir).map_err(errno)?;
                let trusted = is_kind(link.st_mode, SFlag::S_IFLNK)
                    && parent.st_uid == 0
                    && parent.st_mode & 0o022 == 0;
                if !trusted {
                    return Err(io::Error::other(format!(
                        "{} の途中にシンボリックリンクまたはディレクトリでないものがあります",
                        path.display()
                    )));
                }
                dir = openat(&dir, name, dir_flags, Mode::empty()).map_err(errno)?;
            }
            Err(other) => return Err(errno(other)),
        }
    }
    Ok((dir, created))
}

fn split_parent(path: &Path) -> io::Result<(&Path, &std::ffi::OsStr)> {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => Ok((parent, name)),
        _ => Err(io::Error::other(format!(
            "ファイルのパスではありません: {}",
            path.display()
        ))),
    }
}

/// 開いた FD が通常ファイルで、所有者が期待どおりかを確かめる（`allow_root` なら root 所有も可）。
fn check_regular_file(fd: &OwnedFd, path: &Path, owner: Owner, allow_root: bool) -> io::Result<()> {
    let st = fstat(fd).map_err(errno)?;
    if !is_kind(st.st_mode, SFlag::S_IFREG) {
        return Err(io::Error::other(format!(
            "{} は通常ファイルではありません",
            path.display()
        )));
    }
    if st.st_uid != owner.uid && !(allow_root && st.st_uid == 0) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} の所有者が実行者ではありません", path.display()),
        ));
    }
    Ok(())
}

#[async_trait]
impl System for RealSystem {
    fn env_var(&self, name: &str) -> Option<String> {
        std::env::var(name).ok().filter(|v| !v.is_empty())
    }

    fn read_file(&self, path: &Path) -> io::Result<String> {
        std::fs::read_to_string(path)
    }

    fn read_private_file(&self, path: &Path, owner: Owner) -> io::Result<String> {
        use std::io::Read;

        let (parent, name) = split_parent(path)?;
        let (dir, _) = open_dir_nofollow(parent, None)?;
        let fd = openat(
            &dir,
            name,
            OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC,
            Mode::empty(),
        )
        .map_err(errno)?;
        check_regular_file(&fd, path, owner, false)?;
        if fstat(&fd).map_err(errno)?.st_mode & 0o7777 != 0o600 {
            chmod_fd(&fd, 0o600)?;
        }
        let mut text = String::new();
        std::fs::File::from(fd).read_to_string(&mut text)?;
        Ok(text)
    }

    fn path_exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn is_root(&self) -> bool {
        nix::unistd::geteuid().is_root()
    }

    fn current_exe(&self) -> io::Result<PathBuf> {
        std::env::current_exe()
    }

    fn create_dir(&self, path: &Path, mode: u32, owner: Owner) -> io::Result<()> {
        let (leaf, created) = open_dir_nofollow(path, Some(owner))?;
        let st = fstat(&leaf).map_err(errno)?;
        if !created && st.st_uid != owner.uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{} は実行者の所有ではありません。実行者のものにしてから（chown）やり直してください",
                    path.display()
                ),
            ));
        }
        chown_fd(&leaf, owner)?;
        chmod_fd(&leaf, mode)
    }

    fn write_file(&self, path: &Path, contents: &str, mode: u32, owner: Owner) -> io::Result<()> {
        use std::io::Write;

        let (parent, name) = split_parent(path)?;
        let (dir, _) = open_dir_nofollow(parent, None)?;
        let tmp_name = format!(".{}.tmp.{}", name.to_string_lossy(), std::process::id());
        let _ = unlinkat(&dir, tmp_name.as_str(), UnlinkatFlags::NoRemoveDir);
        let fd = openat(
            &dir,
            tmp_name.as_str(),
            OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
            Mode::from_bits_truncate(0o600),
        )
        .map_err(errno)?;
        let result = (|| {
            chown_fd(&fd, owner)?;
            chmod_fd(&fd, mode)?;
            let mut file = std::fs::File::from(fd.try_clone()?);
            file.write_all(contents.as_bytes())?;
            file.sync_all()?;
            renameat(&dir, tmp_name.as_str(), &dir, name).map_err(errno)
        })();
        if result.is_err() {
            let _ = unlinkat(&dir, tmp_name.as_str(), UnlinkatFlags::NoRemoveDir);
        }
        result
    }

    fn run(&self, program: &str, args: &[String]) -> io::Result<CmdOutput> {
        let output = std::process::Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .output()?;
        Ok(CmdOutput {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn generate_token(&self) -> Result<String, String> {
        PairingToken::generate()
            .map(|token| token.as_str().to_string())
            .map_err(|err| err.to_string())
    }

    async fn save_host_config(
        &self,
        db_path: &Path,
        repos_root: &str,
        owner: Owner,
    ) -> Result<(), ConfigError> {
        let fail = |e: io::Error| ConfigError::Other(format!("{}: {e}", db_path.display()));
        // DB ファイルを名前で開き直さない。リンクを追わずに開いた FD を検査・chown し、
        // redb にはその FD（/proc/self/fd/N）を渡す。検査後の差し替えで root が別のファイルを書かない
        let (parent, name) = split_parent(db_path).map_err(fail)?;
        let (dir, _) = open_dir_nofollow(parent, None).map_err(fail)?;
        let base = OFlag::O_RDWR | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
        let fd = match openat(&dir, name, base, Mode::empty()) {
            Ok(fd) => fd,
            Err(Errno::ENOENT) => openat(
                &dir,
                name,
                base | OFlag::O_CREAT | OFlag::O_EXCL,
                Mode::from_bits_truncate(0o600),
            )
            .map_err(|e| fail(errno(e)))?,
            Err(e) => return Err(fail(errno(e))),
        };
        // 前回の install（root）が作った DB も許す。ハードリンクされたものは拒否する
        check_regular_file(&fd, db_path, owner, true).map_err(fail)?;
        if fstat(&fd).map_err(|e| fail(errno(e)))?.st_nlink != 1 {
            return Err(fail(io::Error::other("ハードリンクされたファイルです")));
        }
        chown_fd(&fd, owner).map_err(fail)?;
        chmod_fd(&fd, 0o600).map_err(fail)?;

        let store = StoreHandle::open(format!("/proc/self/fd/{}", fd.as_raw_fd()))
            .await
            .map_err(|err| match err {
                StoreError::Database(redb::DatabaseError::DatabaseAlreadyOpen) => {
                    ConfigError::Locked
                }
                other => ConfigError::Other(other.to_string()),
            })?;
        let mut config = store
            .load_host_config()
            .await
            .map_err(|err| ConfigError::Other(err.to_string()))?;
        config.repos_root = Some(repos_root.to_string());
        config.install_done = true;
        store
            .save_host_config(config)
            .await
            .map_err(|err| ConfigError::Other(err.to_string()))?;
        drop(store);
        chown_fd(&fd, owner).map_err(fail)?;
        chmod_fd(&fd, 0o600).map_err(fail)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    use super::*;

    /// 自分自身への chown は一般ユーザーでも通る
    fn me() -> Owner {
        let uid = nix::unistd::geteuid().as_raw();
        let gid = nix::unistd::getegid().as_raw();
        Owner { uid, gid }
    }

    #[test]
    fn create_dir_sets_mode_and_creates_parents_as_0755() {
        let tmp = tempfile::TempDir::new().unwrap();
        let leaf = tmp.path().join("a").join("b");
        RealSystem.create_dir(&leaf, 0o700, me()).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&leaf), 0o700);
        assert_eq!(mode(&tmp.path().join("a")), 0o755);
        // 2 回目も壊れず、権限を整え直す
        std::fs::set_permissions(&leaf, std::fs::Permissions::from_mode(0o777)).unwrap();
        RealSystem.create_dir(&leaf, 0o700, me()).unwrap();
        assert_eq!(mode(&leaf), 0o700);
    }

    #[test]
    fn create_dir_refuses_symlink_and_files() {
        let tmp = tempfile::TempDir::new().unwrap();
        let target = tmp.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let link = tmp.path().join("link");
        symlink(&target, &link).unwrap();
        assert!(RealSystem.create_dir(&link, 0o700, me()).is_err());
        let file = tmp.path().join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(RealSystem.create_dir(&file, 0o700, me()).is_err());
    }

    #[test]
    fn create_dir_refuses_symlinked_parent() {
        // ~/remoru → 別の場所 のようなリンクの先に、root がディレクトリを作って譲渡しない
        let tmp = tempfile::TempDir::new().unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let link = tmp.path().join("remoru");
        symlink(&outside, &link).unwrap();
        let result = RealSystem.create_dir(&link.join("repos"), 0o755, me());
        assert!(result.is_err());
        assert!(!outside.join("repos").exists());
    }

    #[test]
    fn write_file_refuses_symlinked_parent() {
        let tmp = tempfile::TempDir::new().unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let link = tmp.path().join("data");
        symlink(&outside, &link).unwrap();
        assert!(
            RealSystem
                .write_file(&link.join("token"), "x", 0o600, me())
                .is_err()
        );
        assert!(!outside.join("token").exists());
    }

    #[test]
    fn read_private_file_refuses_symlink_and_non_regular_files() {
        let tmp = tempfile::TempDir::new().unwrap();
        let secret = tmp.path().join("secret");
        std::fs::write(&secret, "SECRET").unwrap();
        let token = tmp.path().join("token");
        symlink(&secret, &token).unwrap();
        assert!(RealSystem.read_private_file(&token, me()).is_err());
        let dir = tmp.path().join("dir");
        std::fs::create_dir(&dir).unwrap();
        assert!(RealSystem.read_private_file(&dir, me()).is_err());
        let missing = RealSystem
            .read_private_file(&tmp.path().join("none"), me())
            .unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn read_private_file_reads_and_fixes_mode() {
        let tmp = tempfile::TempDir::new().unwrap();
        let token = tmp.path().join("token");
        std::fs::write(&token, "abc\n").unwrap();
        std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(RealSystem.read_private_file(&token, me()).unwrap(), "abc\n");
        assert_eq!(
            std::fs::metadata(&token).unwrap().permissions().mode() & 0o7777,
            0o600
        );
        // 所有者が違うものは拒否
        let other = Owner {
            uid: me().uid + 1,
            gid: me().gid,
        };
        assert!(RealSystem.read_private_file(&token, other).is_err());
    }

    #[tokio::test]
    async fn save_host_config_refuses_symlinked_db_and_reports_lock() {
        let tmp = tempfile::TempDir::new().unwrap();
        let target = tmp.path().join("target");
        std::fs::write(&target, "KEEP").unwrap();
        let db = tmp.path().join("remoru.redb");
        symlink(&target, &db).unwrap();
        let result = RealSystem.save_host_config(&db, "/r", me()).await;
        assert!(matches!(result, Err(ConfigError::Other(_))), "{result:?}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "KEEP");

        // 別のプロセス（ここでは別ハンドル）が開いている DB はロックとして区別する
        let db2 = tmp.path().join("locked.redb");
        let _held = StoreHandle::open(&db2).await.unwrap();
        let result = RealSystem.save_host_config(&db2, "/r", me()).await;
        assert_eq!(result, Err(ConfigError::Locked));
    }

    #[test]
    fn write_file_replaces_atomically_with_mode_and_leaves_no_temp() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("token");
        RealSystem.write_file(&path, "one\n", 0o600, me()).unwrap();
        RealSystem.write_file(&path, "two\n", 0o600, me()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two\n");
        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!(meta.permissions().mode() & 0o7777, 0o600);
        assert_eq!(meta.uid(), me().uid);
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
    }

    #[test]
    fn run_reports_missing_command_as_error_and_failure_as_not_success() {
        assert!(RealSystem.run("remoru-no-such-command", &[]).is_err());
        let out = RealSystem
            .run("sh", &["-c".into(), "echo hi; exit 3".into()])
            .unwrap();
        assert!(!out.success);
        assert_eq!(out.stdout.trim(), "hi");
    }

    #[tokio::test]
    async fn save_host_config_writes_repos_root_and_install_done_with_0600() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db = tmp.path().join("remoru.redb");
        RealSystem
            .save_host_config(&db, "/home/alice/remoru/repos", me())
            .await
            .unwrap();
        assert_eq!(
            std::fs::metadata(&db).unwrap().permissions().mode() & 0o7777,
            0o600
        );
        // 2 回目（冪等）。既存の default_harness などは読み込んで保つ
        // StoreHandle の書き込みタスクは drop の少し後に DB を手放す。実際の再実行は別プロセスなので影響しない
        let mut second = Err(ConfigError::Locked);
        for _ in 0..50 {
            second = RealSystem.save_host_config(&db, "/srv/repos", me()).await;
            if second.is_ok() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        second.unwrap();
        let store = loop {
            if let Ok(store) = StoreHandle::open(&db).await {
                break store;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        let cfg = store.load_host_config().await.unwrap();
        assert_eq!(cfg.repos_root.as_deref(), Some("/srv/repos"));
        assert!(cfg.install_done);
    }
}
