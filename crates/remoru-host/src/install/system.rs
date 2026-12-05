//! 外の世界への入口。実物は [`RealSystem`]、テストでは偽物（`fake.rs`）を使う。

use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use async_trait::async_trait;

use crate::gateway::token::PairingToken;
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

#[async_trait]
pub trait System: Send + Sync {
    /// 環境変数。未設定・空は `None`。
    fn env_var(&self, name: &str) -> Option<String>;
    fn read_file(&self, path: &Path) -> io::Result<String>;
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
    ) -> Result<(), String>;
}

pub struct RealSystem;

fn chown(path: &Path, owner: Owner) -> io::Result<()> {
    // シンボリックリンクの先を root で書き換えないよう lchown を使う
    std::os::unix::fs::lchown(path, Some(owner.uid), Some(owner.gid))
}

fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[async_trait]
impl System for RealSystem {
    fn env_var(&self, name: &str) -> Option<String> {
        std::env::var(name).ok().filter(|v| !v.is_empty())
    }

    fn read_file(&self, path: &Path) -> io::Result<String> {
        std::fs::read_to_string(path)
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
        // root が実行者の持ち物を chown するので、末端がシンボリックリンクなら拒否する
        // （~/.local/share/remoru → /etc のようなリンクで root に chown させないため）
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(io::Error::other(format!(
                    "{} はディレクトリではない（またはシンボリックリンク）です",
                    path.display()
                )));
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let mut missing = Vec::new();
                let mut cur = Some(path);
                while let Some(dir) = cur {
                    if std::fs::symlink_metadata(dir).is_ok() {
                        break;
                    }
                    missing.push(dir);
                    cur = dir.parent();
                }
                for dir in missing.into_iter().rev() {
                    std::fs::create_dir(dir)?;
                    chown(dir, owner)?;
                    set_mode(dir, 0o755)?;
                }
            }
            Err(err) => return Err(err),
        }
        chown(path, owner)?;
        set_mode(path, mode)
    }

    fn write_file(&self, path: &Path, contents: &str, mode: u32, owner: Owner) -> io::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;

        let name = path
            .file_name()
            .ok_or_else(|| io::Error::other("ファイル名がありません"))?
            .to_string_lossy();
        let tmp = path.with_file_name(format!(".{name}.tmp.{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let result = (|| {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(mode)
                .open(&tmp)?;
            file.write_all(contents.as_bytes())?;
            file.sync_all()?;
            drop(file);
            set_mode(&tmp, mode)?;
            chown(&tmp, owner)?;
            std::fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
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
    ) -> Result<(), String> {
        let store = StoreHandle::open(db_path)
            .await
            .map_err(|err| err.to_string())?;
        let mut config = store
            .load_host_config()
            .await
            .map_err(|err| err.to_string())?;
        config.repos_root = Some(repos_root.to_string());
        config.install_done = true;
        store
            .save_host_config(config)
            .await
            .map_err(|err| err.to_string())?;
        drop(store);
        set_mode(db_path, 0o600).map_err(|err| err.to_string())?;
        chown(db_path, owner).map_err(|err| err.to_string())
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
        let mut second = Err(String::new());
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
