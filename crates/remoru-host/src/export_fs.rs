//! `remoru host export` の書き出し先。
//! 出力先ルートを開いたディレクトリ FD から 1 段ずつ `O_NOFOLLOW | O_DIRECTORY` で開くので、
//! 確認と作成のあいだにパスを差し替えられても、出力先の外へ書かれない。
use std::fs::File;
use std::io::Write as _;
use std::io::{Error, Result};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Component, Path};

use nix::errno::Errno;
use nix::fcntl::{OFlag, openat, renameat};
use nix::sys::stat::{Mode, mkdirat};
use nix::unistd::{UnlinkatFlags, unlinkat};
use std::sync::atomic::{AtomicU64, Ordering};

pub struct ExportRoot {
    fd: OwnedFd,
}

impl ExportRoot {
    /// ルート自体は利用者が指定したパスなので、リンクをたどってよい。
    pub fn open(path: &Path) -> Result<Self> {
        std::fs::create_dir_all(path)?;
        let fd = nix::fcntl::open(
            path,
            OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC,
            Mode::empty(),
        )?;
        Ok(Self { fd })
    }

    /// `relative`（ルートからの相対パス）へ書く。途中のディレクトリは作る。
    /// 途中や最後にシンボリックリンクがあれば書かずに失敗する。
    #[cfg(test)]
    pub fn write(&self, relative: &Path, content: &[u8]) -> Result<()> {
        let mut file = self.create(relative)?;
        file.write_all(content)?;
        file.commit()
    }

    /// 同じディレクトリに新しい一時ファイルを作って書き、`commit` で置き換える。
    /// 既存のファイル（別名やハードリンクを含む）は切り詰めない。
    pub fn create(&self, relative: &Path) -> Result<ExportFile> {
        let mut names = Vec::new();
        for component in relative.components() {
            match component {
                Component::Normal(name) => names.push(name),
                _ => return Err(Error::other("出力先が不正です")),
            }
        }
        let (file_name, dirs) = names
            .split_last()
            .ok_or_else(|| Error::other("出力先が不正です"))?;
        let mut dir = self.fd.try_clone()?;
        for name in dirs {
            dir = open_dir_nofollow(dir.as_fd(), name)?;
        }
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let tmp_name = format!(
            ".remoru-tmp.{}.{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let fd = openat(
            dir.as_fd(),
            tmp_name.as_str(),
            OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
            Mode::from_bits_truncate(0o644),
        )?;
        Ok(ExportFile {
            file: File::from(fd),
            dir,
            tmp_name,
            final_name: file_name.to_os_string(),
            committed: false,
        })
    }
}

/// 書き込み中の一時ファイル。`commit` するまでは出力先に現れず、捨てると消える。
pub struct ExportFile {
    file: File,
    dir: OwnedFd,
    tmp_name: String,
    final_name: std::ffi::OsString,
    committed: bool,
}

impl ExportFile {
    pub fn write_all(&mut self, data: &[u8]) -> Result<()> {
        self.file.write_all(data)
    }

    pub fn commit(mut self) -> Result<()> {
        renameat(
            self.dir.as_fd(),
            self.tmp_name.as_str(),
            self.dir.as_fd(),
            self.final_name.as_os_str(),
        )?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for ExportFile {
    fn drop(&mut self) {
        if !self.committed {
            let _ = unlinkat(
                self.dir.as_fd(),
                self.tmp_name.as_str(),
                UnlinkatFlags::NoRemoveDir,
            );
        }
    }
}

fn open_dir_nofollow(
    parent: std::os::fd::BorrowedFd<'_>,
    name: &std::ffi::OsStr,
) -> Result<OwnedFd> {
    let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    match openat(parent, name, flags, Mode::empty()) {
        Err(Errno::ENOENT) => {
            match mkdirat(parent, name, Mode::from_bits_truncate(0o755)) {
                Ok(()) | Err(Errno::EEXIST) => {}
                Err(e) => return Err(e.into()),
            }
            Ok(openat(parent, name, flags, Mode::empty())?)
        }
        other => Ok(other?),
    }
}

#[cfg(test)]
mod tests {
    use super::ExportRoot;
    use std::os::unix::fs::symlink;
    use std::path::Path;

    #[test]
    fn writes_nested_files_and_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let root = ExportRoot::open(&dir.path().join("out")).unwrap();
        root.write(Path::new("repo/main.md"), b"one").unwrap();
        root.write(Path::new("repo/main.md"), b"2").unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("out/repo/main.md")).unwrap(),
            b"2"
        );
    }

    #[test]
    fn rejects_parent_dir_and_absolute_components() {
        let dir = tempfile::tempdir().unwrap();
        let root = ExportRoot::open(dir.path()).unwrap();
        assert!(root.write(Path::new("../x.md"), b"x").is_err());
        assert!(root.write(Path::new("/tmp/x.md"), b"x").is_err());
        assert!(root.write(Path::new(""), b"x").is_err());
    }

    #[test]
    fn rejects_symlinked_directory_and_file() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = ExportRoot::open(dir.path()).unwrap();
        symlink(outside.path(), dir.path().join("repo")).unwrap();
        assert!(root.write(Path::new("repo/main.md"), b"x").is_err());
        assert!(!outside.path().join("main.md").exists());
        let target = outside.path().join("t.md");
        std::fs::write(&target, "keep").unwrap();
        std::fs::create_dir(dir.path().join("d")).unwrap();
        symlink(&target, dir.path().join("d/f.md")).unwrap();
        // リンクの先は触らず、リンク自体が普通のファイルに置き換わる。
        root.write(Path::new("d/f.md"), b"x").unwrap();
        assert_eq!(std::fs::read_to_string(target).unwrap(), "keep");
        assert!(
            !std::fs::symlink_metadata(dir.path().join("d/f.md"))
                .unwrap()
                .is_symlink()
        );
    }

    /// 開いたあとにルートのパスをリンクへ差し替えられても、書き込みは元のディレクトリに入る。
    #[test]
    fn swap_after_open_cannot_redirect_writes() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let root = ExportRoot::open(&out).unwrap();
        let moved = dir.path().join("moved");
        std::fs::rename(&out, &moved).unwrap();
        symlink(outside.path(), &out).unwrap();
        root.write(Path::new("repo/main.md"), b"x").unwrap();
        assert!(moved.join("repo/main.md").exists());
        assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
    }

    /// 途中のディレクトリを書き込みの合間にリンクへ差し替えられても、たどらない。
    #[test]
    fn swapped_intermediate_directory_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = ExportRoot::open(dir.path()).unwrap();
        root.write(Path::new("repo/a.md"), b"a").unwrap();
        std::fs::remove_dir_all(dir.path().join("repo")).unwrap();
        symlink(outside.path(), dir.path().join("repo")).unwrap();
        assert!(root.write(Path::new("repo/b.md"), b"b").is_err());
        assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
    }

    #[test]
    fn replaces_fifo_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        nix::unistd::mkfifo(
            &dir.path().join("p.md"),
            nix::sys::stat::Mode::from_bits_truncate(0o644),
        )
        .unwrap();
        let root = ExportRoot::open(dir.path()).unwrap();
        root.write(Path::new("p.md"), b"x").unwrap();
        assert_eq!(std::fs::read(dir.path().join("p.md")).unwrap(), b"x");
    }

    #[test]
    fn hardlink_target_is_not_truncated_and_failed_write_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "precious").unwrap();
        std::fs::hard_link(&victim, dir.path().join("a.md")).unwrap();
        let root = ExportRoot::open(dir.path()).unwrap();
        root.write(Path::new("a.md"), b"new").unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.md")).unwrap(),
            "new"
        );
        // commit せずに捨てると、一時ファイルも出力先の変更も残らない。
        let mut f = root.create(Path::new("a.md")).unwrap();
        f.write_all(b"half").unwrap();
        drop(f);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.md")).unwrap(),
            "new"
        );
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(
            names
                .iter()
                .all(|n| !n.to_string_lossy().contains(".remoru-tmp.")),
            "{names:?}"
        );
    }
}
