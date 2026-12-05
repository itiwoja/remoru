//! テスト用の偽の System。ファイル・コマンド・DB 書き込みを記録するだけで、実際には何もしない。

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use async_trait::async_trait;

use super::system::{CmdOutput, ConfigError, Owner, System};

#[derive(Clone)]
pub enum Rule {
    /// 成功して stdout を返す
    Ok(String),
    /// 起動できたが失敗（終了コード非 0）
    Fail(String),
    /// コマンドが無い（起動できない）
    Missing,
}

pub const ALICE: Owner = Owner {
    uid: 1000,
    gid: 1000,
};

pub const TS_RUNNING: &str =
    r#"{"BackendState":"Running","Self":{"DNSName":"box.tail1234.ts.net."}}"#;
pub const TS_LOGGED_OUT: &str = r#"{"BackendState":"NeedsLogin","Self":{"DNSName":""}}"#;

#[derive(Default)]
pub struct State {
    pub env: HashMap<String, String>,
    pub files: HashMap<PathBuf, String>,
    pub existing: HashSet<PathBuf>,
    pub root: bool,
    pub exe: PathBuf,
    pub dirs: Vec<(PathBuf, u32, Owner)>,
    pub writes: Vec<(PathBuf, String, u32, Owner)>,
    pub commands: Vec<String>,
    pub rules: Vec<(String, Rule)>,
    pub configs: Vec<(PathBuf, String, Owner)>,
    pub config_error: Option<ConfigError>,
    pub tokens_generated: u32,
}

pub struct FakeSystem {
    pub state: Mutex<State>,
}

impl FakeSystem {
    /// 素の Linux（systemd 稼働、root、`sudo` 経由の alice）。pi・opencode・claude は alice の PATH にある。
    pub fn linux() -> Self {
        let mut s = State {
            root: true,
            exe: PathBuf::from("/usr/local/bin/remoru"),
            ..State::default()
        };
        s.env.insert("SUDO_USER".into(), "alice".into());
        s.env.insert("PATH".into(), "/usr/sbin:/usr/bin".into());
        s.existing.insert(PathBuf::from("/run/systemd/system"));
        s.files.insert(
            PathBuf::from("/proc/version"),
            "Linux version 6.1.0 (gcc)".into(),
        );
        s.files
            .insert(PathBuf::from("/proc/1/comm"), "systemd\n".into());
        s.files.insert(
            PathBuf::from("/etc/passwd"),
            "root:x:0:0:root:/root:/bin/bash\nalice:x:1000:1000:Alice:/home/alice:/bin/bash\n"
                .into(),
        );
        for tool in ["pi", "opencode", "claude"] {
            s.existing
                .insert(PathBuf::from(format!("/home/alice/.local/bin/{tool}")));
        }
        s.rules.push((
            "sudo -u alice -i printenv PATH".into(),
            Rule::Ok("/home/alice/.local/bin:/usr/bin\n".into()),
        ));
        s.rules
            .push(("tailscale status".into(), Rule::Ok(TS_RUNNING.into())));
        // systemctl is-active は既定で「動いていない」
        s.rules
            .push(("systemctl is-active".into(), Rule::Fail(String::new())));
        FakeSystem {
            state: Mutex::new(s),
        }
    }

    /// WSL2（systemd 有効、ディストロ名 Ubuntu）。
    pub fn wsl2() -> Self {
        let fake = Self::linux();
        {
            let mut s = fake.state.lock().unwrap();
            s.files.insert(
                PathBuf::from("/proc/version"),
                "Linux version 5.15.153.1-microsoft-standard-WSL2".into(),
            );
            s.existing
                .insert(PathBuf::from("/proc/sys/fs/binfmt_misc/WSLInterop"));
            s.env.insert("WSL_DISTRO_NAME".into(), "Ubuntu".into());
        }
        fake
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self.state.lock().unwrap())
    }

    pub fn set_rule(&self, prefix: &str, rule: Rule) {
        self.with(|s| s.rules.insert(0, (prefix.to_string(), rule)));
    }

    pub fn commands(&self) -> Vec<String> {
        self.with(|s| s.commands.clone())
    }

    pub fn ran(&self, prefix: &str) -> bool {
        self.commands().iter().any(|c| c.starts_with(prefix))
    }

    pub fn file(&self, path: &str) -> Option<String> {
        self.with(|s| s.files.get(Path::new(path)).cloned())
    }

    pub fn nothing_changed(&self) -> bool {
        self.with(|s| {
            s.dirs.is_empty()
                && s.writes.is_empty()
                && s.configs.is_empty()
                && s.commands.iter().all(|c| {
                    c.starts_with("sudo -u")
                        || c.starts_with("tailscale status")
                        || c.starts_with("systemctl is-active")
                })
        })
    }
}

#[async_trait]
impl System for FakeSystem {
    fn env_var(&self, name: &str) -> Option<String> {
        self.with(|s| s.env.get(name).cloned())
    }

    fn read_file(&self, path: &Path) -> io::Result<String> {
        self.with(|s| s.files.get(path).cloned())
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn read_private_file(&self, path: &Path, _owner: Owner) -> io::Result<String> {
        self.read_file(path)
    }

    fn path_exists(&self, path: &Path) -> bool {
        self.with(|s| s.existing.contains(path) || s.files.contains_key(path))
    }

    fn is_root(&self) -> bool {
        self.with(|s| s.root)
    }

    fn current_exe(&self) -> io::Result<PathBuf> {
        Ok(self.with(|s| s.exe.clone()))
    }

    fn create_dir(&self, path: &Path, mode: u32, owner: Owner) -> io::Result<()> {
        self.with(|s| {
            s.dirs.push((path.to_path_buf(), mode, owner));
            s.existing.insert(path.to_path_buf());
        });
        Ok(())
    }

    fn write_file(&self, path: &Path, contents: &str, mode: u32, owner: Owner) -> io::Result<()> {
        self.with(|s| {
            s.writes
                .push((path.to_path_buf(), contents.to_string(), mode, owner));
            s.files.insert(path.to_path_buf(), contents.to_string());
        });
        Ok(())
    }

    fn run(&self, program: &str, args: &[String]) -> io::Result<CmdOutput> {
        let line = std::iter::once(program.to_string())
            .chain(args.iter().cloned())
            .collect::<Vec<_>>()
            .join(" ");
        let rule = self.with(|s| {
            s.commands.push(line.clone());
            s.rules
                .iter()
                .find(|(prefix, _)| line.starts_with(prefix.as_str()))
                .map(|(_, rule)| rule.clone())
        });
        match rule {
            None => Ok(CmdOutput {
                success: true,
                stdout: String::new(),
                stderr: String::new(),
            }),
            Some(Rule::Ok(stdout)) => Ok(CmdOutput {
                success: true,
                stdout,
                stderr: String::new(),
            }),
            Some(Rule::Fail(stderr)) => Ok(CmdOutput {
                success: false,
                stdout: String::new(),
                stderr,
            }),
            Some(Rule::Missing) => Err(io::Error::from(io::ErrorKind::NotFound)),
        }
    }

    fn generate_token(&self) -> Result<String, String> {
        Ok(self.with(|s| {
            s.tokens_generated += 1;
            format!("TOKEN{}", s.tokens_generated)
        }))
    }

    async fn save_host_config(
        &self,
        db_path: &Path,
        repos_root: &str,
        owner: Owner,
    ) -> Result<(), ConfigError> {
        self.with(|s| {
            if let Some(err) = &s.config_error {
                return Err(err.clone());
            }
            s.configs
                .push((db_path.to_path_buf(), repos_root.to_string(), owner));
            Ok(())
        })
    }
}
