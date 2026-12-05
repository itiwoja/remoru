//! 外の世界への入口。実物は [`RealSystem`]、テストでは偽物（`fake.rs`）を使う。
//!
//! root で行うのは `/etc/systemd/system/remoru.service` の書き込みと、`systemctl`・`tailscale`・
//! `schtasks.exe` の実行だけ。実行者のパス（データディレクトリ・DB・トークン）に root は触れず、
//! [`System::run_as_user`] で実行者として動かす（chown は一切しない）。

use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use super::plan::UserEntry;

/// コマンドの実行結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

pub trait System: Send + Sync {
    /// 環境変数。未設定・空は `None`。
    fn env_var(&self, name: &str) -> Option<String>;
    fn read_file(&self, path: &Path) -> io::Result<String>;
    fn path_exists(&self, path: &Path) -> bool;
    /// root（実効 uid 0）で動いているか。
    fn is_root(&self) -> bool;
    fn current_exe(&self) -> io::Result<PathBuf>;
    /// root 所有のファイルを一時ファイル＋ rename で置く（`/etc` の下だけに使う）。
    fn write_file(&self, path: &Path, contents: &str, mode: u32) -> io::Result<()>;
    /// コマンドを実行する。起動できなかった（無い・権限）ときは `Err`。
    fn run(&self, program: &str, args: &[String]) -> io::Result<CmdOutput>;
    /// 今の実行ファイルを `user` の権限・ホーム・環境で `args` を付けて再実行する。
    /// 起動の手段（runuser・setpriv・sudo）が一つも無ければ `Err`。
    fn run_as_user(&self, user: &UserEntry, args: &[String]) -> io::Result<CmdOutput>;
}

pub struct RealSystem;

fn output_of(output: std::process::Output) -> CmdOutput {
    CmdOutput {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// 実行者として動かすコマンド列の候補（runuser → setpriv → sudo の順）。
/// root の環境変数（HOME・SUDO_*・PATH など）は引き継がず、実行者のものにする。
pub fn user_command_candidates(user: &UserEntry, exe: &Path, args: &[String]) -> Vec<Vec<String>> {
    let env: Vec<String> = [
        "env".to_string(),
        "-i".to_string(),
        format!("HOME={}", user.home.display()),
        format!("USER={}", user.name),
        format!("LOGNAME={}", user.name),
        "PATH=/usr/local/bin:/usr/bin:/bin".to_string(),
        exe.display().to_string(),
    ]
    .into_iter()
    .chain(args.iter().cloned())
    .collect();
    let with = |prefix: Vec<String>| prefix.into_iter().chain(env.iter().cloned()).collect();
    vec![
        with(vec![
            "runuser".into(),
            "-u".into(),
            user.name.clone(),
            "--".into(),
        ]),
        with(vec![
            "setpriv".into(),
            format!("--reuid={}", user.uid),
            format!("--regid={}", user.gid),
            "--init-groups".into(),
        ]),
        with(vec![
            "sudo".into(),
            "-u".into(),
            user.name.clone(),
            "-H".into(),
            "--".into(),
        ]),
    ]
}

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

    fn write_file(&self, path: &Path, contents: &str, mode: u32) -> io::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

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
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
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
        Ok(output_of(output))
    }

    fn run_as_user(&self, user: &UserEntry, args: &[String]) -> io::Result<CmdOutput> {
        let exe = self.current_exe()?;
        let mut last = io::Error::from(io::ErrorKind::NotFound);
        for command in user_command_candidates(user, &exe, args) {
            match self.run(&command[0], &command[1..]) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => last = e,
                other => return other,
            }
        }
        Err(last)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn alice() -> UserEntry {
        UserEntry {
            name: "alice".into(),
            uid: 1000,
            gid: 1001,
            home: "/home/alice".into(),
            shell: "/bin/bash".into(),
        }
    }

    #[test]
    fn user_commands_run_exe_as_user_with_clean_user_env() {
        let args = ["host".to_string(), "install-user-step".to_string()];
        let c = user_command_candidates(&alice(), Path::new("/usr/bin/remoru"), &args);
        assert_eq!(c.len(), 3);
        let tail = [
            "env",
            "-i",
            "HOME=/home/alice",
            "USER=alice",
            "LOGNAME=alice",
            "PATH=/usr/local/bin:/usr/bin:/bin",
            "/usr/bin/remoru",
            "host",
            "install-user-step",
        ];
        assert_eq!(&c[0][..4], ["runuser", "-u", "alice", "--"]);
        assert_eq!(c[0][4..], tail);
        assert_eq!(
            &c[1][..4],
            ["setpriv", "--reuid=1000", "--regid=1001", "--init-groups"]
        );
        assert_eq!(c[1][4..], tail);
        assert_eq!(&c[2][..5], ["sudo", "-u", "alice", "-H", "--"]);
        assert_eq!(c[2][5..], tail);
    }

    #[test]
    fn write_file_replaces_atomically_with_mode_and_leaves_no_temp() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("remoru.service");
        RealSystem.write_file(&path, "one\n", 0o644).unwrap();
        RealSystem.write_file(&path, "two\n", 0o644).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two\n");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o644);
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
}
