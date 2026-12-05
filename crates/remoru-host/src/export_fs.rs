//! `remoru host export` の書き出し先。
//! 出力先ルートを開いたディレクトリ FD から 1 段ずつ `O_NOFOLLOW | O_DIRECTORY` で開くので、
//! 確認と作成のあいだにパスを差し替えられても、出力先の外へ書かれない。
use std::fs::File;
#[cfg(test)]
use std::io::Write as _;
use std::io::{Error, ErrorKind, Result};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Component, Path};

use nix::errno::Errno;
use nix::fcntl::{OFlag, openat};
use nix::sys::stat::{Mode, mkdirat};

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
        self.create(relative)?.write_all(content)
    }

    /// 書き込み用に開く（既存なら空にする）。リンクはたどらない。
    pub fn create(&self, relative: &Path) -> Result<File> {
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
        let mut current: Option<OwnedFd> = None;
        for name in dirs {
            let parent = current.as_ref().map_or(self.fd.as_fd(), |fd| fd.as_fd());
            let next = open_dir_nofollow(parent, name)?;
            current = Some(next);
        }
        let parent = current.as_ref().map_or(self.fd.as_fd(), |fd| fd.as_fd());
        // O_NONBLOCK は FIFO などで open が止まらないようにするため。普通のファイルだけを切り詰めて書く。
        let fd = openat(
            parent,
            *file_name,
            OFlag::O_WRONLY
                | OFlag::O_CREAT
                | OFlag::O_NOFOLLOW
                | OFlag::O_NONBLOCK
                | OFlag::O_CLOEXEC,
            Mode::from_bits_truncate(0o644),
        )?;
        let file = File::from(fd);
        if !file.metadata()?.is_file() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "出力先が普通のファイルではありません",
            ));
        }
        file.set_len(0)?;
        Ok(file)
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
        assert!(root.write(Path::new("d/f.md"), b"x").is_err());
        assert_eq!(std::fs::read_to_string(target).unwrap(), "keep");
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
    fn refuses_fifo_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        nix::unistd::mkfifo(
            &dir.path().join("p.md"),
            nix::sys::stat::Mode::from_bits_truncate(0o644),
        )
        .unwrap();
        let root = ExportRoot::open(dir.path()).unwrap();
        assert!(root.write(Path::new("p.md"), b"x").is_err());
    }
}
