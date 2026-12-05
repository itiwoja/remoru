//! 手順の組み立て（副作用なし）。docs/design/03_architecture.md「導入」。
use std::io;
use std::path::{Path, PathBuf};

use crate::gateway::config::DB_FILE_NAME;
use crate::gateway::token::TOKEN_FILE_NAME;

use super::system::CmdOutput;

/// 設計書「導入」の 5。Windows のタスクスケジューラに登録する名前。
pub const WSL_TASK_NAME: &str = "Remoru Host (WSL)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserEntry {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
    pub shell: String,
}

/// `/etc/passwd` の 1 行（`name:x:uid:gid:gecos:home:shell`）を読む。
pub fn parse_passwd_entry(passwd: &str, name: &str) -> Option<UserEntry> {
    passwd.lines().find_map(|line| {
        let f: Vec<&str> = line.split(':').collect();
        if f.len() < 7 || f[0] != name {
            return None;
        }
        let home = f[5];
        if home.is_empty() {
            return None;
        }
        Some(UserEntry {
            name: name.to_string(),
            uid: f[2].parse().ok()?,
            gid: f[3].parse().ok()?,
            home: PathBuf::from(home),
            shell: f[6].to_string(),
        })
    })
}

/// ログインシェルが出力した PATH。rc ファイルの余計な出力があっても最後の空でない行を使う。
pub fn login_path_from_output(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .map(str::to_string)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub data_dir: PathBuf,
    pub repos_root: PathBuf,
    pub db: PathBuf,
    pub token: PathBuf,
}

/// 設計書「配置」の既定（`~/.local/share/remoru`、`~/remoru/repos`）か、指定された絶対パス。
pub fn resolve_paths(
    home: &Path,
    data_dir: Option<&Path>,
    repos_root: Option<&Path>,
) -> Result<Paths, String> {
    if !home.is_absolute() {
        return Err(format!(
            "ホームが絶対パスではありません: {}",
            home.display()
        ));
    }
    let abs = |flag: &str, p: &Path| {
        if p.components().any(|c| c == std::path::Component::ParentDir) {
            Err(format!("{flag} に .. は使えません: {}", p.display()))
        } else if p.is_absolute() {
            Ok(p.to_path_buf())
        } else {
            Err(format!(
                "{flag} は絶対パスで指定してください: {}",
                p.display()
            ))
        }
    };
    let data_dir = match data_dir {
        Some(p) => abs("--data-dir", p)?,
        None => home.join(".local").join("share").join("remoru"),
    };
    let repos_root = match repos_root {
        Some(p) => abs("--repos-root", p)?,
        None => home.join("remoru").join("repos"),
    };
    // 実行者側ステップが両方を作るので、同じ場所や入れ子だと 0700 と 0755 が上書きし合う
    if data_dir.starts_with(&repos_root) || repos_root.starts_with(&data_dir) {
        return Err(format!(
            "--data-dir（{}）と --repos-root（{}）は、同じ場所や一方が他方の中にならないようにしてください",
            data_dir.display(),
            repos_root.display()
        ));
    }
    Ok(Paths {
        db: data_dir.join(DB_FILE_NAME),
        token: data_dir.join(TOKEN_FILE_NAME),
        data_dir,
        repos_root,
    })
}

/// pi・opencode・claude が実行者の PATH に無いときの案内。pi は既定のハーネスなので強めに出す。
pub fn tool_notices(login_path: &str, exists: &dyn Fn(&Path) -> bool) -> Vec<String> {
    let found = |cmd: &str| {
        login_path
            .split(':')
            .filter(|d| !d.is_empty())
            .any(|d| exists(&Path::new(d).join(cmd)))
    };
    let mut notices = Vec::new();
    if !found("pi") {
        notices.push("【重要】pi が実行者の PATH に見つかりません。既定のハーネスなので、入れるまで AI の会話が始められません。入れ方の例: npm install -g @mariozechner/pi-coding-agent".to_string());
    }
    if !found("opencode") {
        notices.push("opencode が見つかりません。使うなら入れてください。入れ方の例: npm install -g opencode-ai".to_string());
    }
    if !found("claude") {
        notices.push("claude が見つかりません。使うなら入れてください。入れ方の例: npm install -g @anthropic-ai/claude-code".to_string());
    }
    notices
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TailscaleState {
    /// コマンドが無い（起動できない）
    NotInstalled,
    /// 入っているがログインしていない・止まっている・出力を読めない
    NotLoggedIn,
    LoggedIn,
}

/// `tailscale status --json` の結果から状態を決める。`BackendState` が `Running` で DNS 名があればログイン済み。
pub fn tailscale_state(status: &io::Result<CmdOutput>) -> TailscaleState {
    let Ok(output) = status else {
        return TailscaleState::NotInstalled;
    };
    if !output.success {
        return TailscaleState::NotLoggedIn;
    }
    let running = serde_json::from_str::<serde_json::Value>(&output.stdout)
        .ok()
        .and_then(|v| v.get("BackendState")?.as_str().map(|s| s == "Running"))
        .unwrap_or(false);
    if running
        && crate::gateway::link::web_origin_from_status_json(output.stdout.as_bytes()).is_some()
    {
        TailscaleState::LoggedIn
    } else {
        TailscaleState::NotLoggedIn
    }
}

fn wsl_command(distro: &str) -> String {
    let distro = if distro.contains(char::is_whitespace) {
        format!("\"{distro}\"")
    } else {
        distro.to_string()
    };
    format!("conhost.exe --headless wsl.exe -d {distro} --exec /bin/sleep infinity")
}

/// `schtasks.exe` の引数。ログオン時に、ウィンドウなし（`conhost --headless`）で WSL2 を起こし続ける。
/// 同名のタスクがあれば `/F` で置き換える（2 回目の実行でも壊れない）。
pub fn schtasks_args(distro: &str) -> Vec<String> {
    [
        "/Create",
        "/TN",
        WSL_TASK_NAME,
        "/SC",
        "ONLOGON",
        "/TR",
        &wsl_command(distro),
        "/F",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// 登録に失敗したとき、利用者が Windows 側で貼れるコマンド。
pub fn schtasks_manual_command(distro: &str) -> String {
    let tr = wsl_command(distro).replace('"', "\\\"");
    format!("schtasks.exe /Create /TN \"{WSL_TASK_NAME}\" /SC ONLOGON /TR \"{tr}\" /F")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwd_entry_is_parsed() {
        let passwd = "root:x:0:0:root:/root:/bin/bash\nalice:x:1000:1001:Alice,,,:/home/alice:/usr/bin/zsh\n";
        assert_eq!(
            parse_passwd_entry(passwd, "alice"),
            Some(UserEntry {
                name: "alice".into(),
                uid: 1000,
                gid: 1001,
                home: "/home/alice".into(),
                shell: "/usr/bin/zsh".into()
            })
        );
        assert_eq!(parse_passwd_entry(passwd, "bob"), None);
        assert_eq!(parse_passwd_entry("alice:x:abc:1:::\n", "alice"), None);
        assert_eq!(
            parse_passwd_entry("alice:x:1:1:x::/bin/sh\n", "alice"),
            None,
            "home が空"
        );
        assert_eq!(parse_passwd_entry("# c\nalice:x\n", "alice"), None);
    }

    #[test]
    fn login_path_takes_last_nonempty_line() {
        assert_eq!(login_path_from_output("/a:/b\n").as_deref(), Some("/a:/b"));
        assert_eq!(
            login_path_from_output("noise\n/a:/b\n\n").as_deref(),
            Some("/a:/b")
        );
        assert_eq!(login_path_from_output("\n \n"), None);
        assert_eq!(login_path_from_output(""), None);
    }

    #[test]
    fn default_and_explicit_paths() {
        let p = resolve_paths(Path::new("/home/alice"), None, None).unwrap();
        assert_eq!(p.data_dir, Path::new("/home/alice/.local/share/remoru"));
        assert_eq!(p.repos_root, Path::new("/home/alice/remoru/repos"));
        assert_eq!(
            p.db,
            Path::new("/home/alice/.local/share/remoru/remoru.redb")
        );
        assert_eq!(p.token, Path::new("/home/alice/.local/share/remoru/token"));

        let p = resolve_paths(
            Path::new("/home/alice"),
            Some(Path::new("/srv/r")),
            Some(Path::new("/srv/repos")),
        )
        .unwrap();
        assert_eq!(p.data_dir, Path::new("/srv/r"));
        assert_eq!(p.db, Path::new("/srv/r/remoru.redb"));
        assert_eq!(p.repos_root, Path::new("/srv/repos"));

        assert!(resolve_paths(Path::new("/home/alice"), Some(Path::new("rel")), None).is_err());
        assert!(resolve_paths(Path::new("/home/alice"), None, Some(Path::new("rel"))).is_err());
        assert!(resolve_paths(Path::new("home"), None, None).is_err());
    }

    #[test]
    fn overlapping_or_parent_dir_paths_are_rejected() {
        let home = Path::new("/home/alice");
        let r = |d: &str, r: &str| resolve_paths(home, Some(Path::new(d)), Some(Path::new(r)));
        assert!(r("/srv/x", "/srv/x").is_err(), "同じ");
        assert!(r("/srv/x", "/srv/x/repos").is_err(), "repos が data の中");
        assert!(r("/srv/x/data", "/srv/x").is_err(), "data が repos の中");
        assert!(r("/srv/x/", "/srv/x").is_err(), "末尾の / は無視");
        assert!(r("/srv/x", "/srv/xy").is_ok(), "名前の前方一致は別");
        assert!(r("/srv/../etc", "/srv/y").is_err(), ".. は拒否");
        assert!(r("/srv/a", "/srv/b/../c").is_err());
        // 既定同士は重ならない
        assert!(resolve_paths(home, None, None).is_ok());
        // 片方だけ指定して既定と重なる場合
        assert!(resolve_paths(home, Some(Path::new("/home/alice/remoru/repos/d")), None).is_err());
    }

    #[test]
    fn tool_notices_search_login_path_and_make_pi_strong() {
        let all = |p: &Path| p.starts_with("/x/bin");
        assert!(tool_notices("/y:/x/bin", &all).is_empty());

        let none = |_: &Path| false;
        let notices = tool_notices("/y", &none);
        assert_eq!(notices.len(), 3);
        assert!(notices[0].contains("pi") && notices[0].contains("重要"));
        assert!(notices[1].contains("opencode") && !notices[1].contains("重要"));
        assert!(notices[2].contains("claude") && !notices[2].contains("重要"));
        assert!(notices.iter().all(|n| n.contains("npm install")));

        let only_opencode = |p: &Path| p == Path::new("/y/opencode");
        let notices = tool_notices("/y:", &only_opencode);
        assert_eq!(notices.len(), 2);
    }

    fn ok(stdout: &str) -> io::Result<CmdOutput> {
        Ok(CmdOutput {
            success: true,
            stdout: stdout.into(),
            stderr: String::new(),
        })
    }

    #[test]
    fn tailscale_states() {
        let running = r#"{"BackendState":"Running","Self":{"DNSName":"a.ts.net."}}"#;
        assert_eq!(tailscale_state(&ok(running)), TailscaleState::LoggedIn);
        assert_eq!(
            tailscale_state(&ok(
                r#"{"BackendState":"NeedsLogin","Self":{"DNSName":"a.ts.net."}}"#
            )),
            TailscaleState::NotLoggedIn
        );
        assert_eq!(
            tailscale_state(&ok(r#"{"BackendState":"Running","Self":{"DNSName":""}}"#)),
            TailscaleState::NotLoggedIn
        );
        assert_eq!(tailscale_state(&ok("garbage")), TailscaleState::NotLoggedIn);
        let failed = Ok(CmdOutput {
            success: false,
            stdout: String::new(),
            stderr: "x".into(),
        });
        assert_eq!(tailscale_state(&failed), TailscaleState::NotLoggedIn);
        let missing = Err(io::Error::from(io::ErrorKind::NotFound));
        assert_eq!(tailscale_state(&missing), TailscaleState::NotInstalled);
    }

    #[test]
    fn schtasks_arguments() {
        let args = schtasks_args("Ubuntu");
        assert_eq!(
            args,
            vec![
                "/Create",
                "/TN",
                "Remoru Host (WSL)",
                "/SC",
                "ONLOGON",
                "/TR",
                "conhost.exe --headless wsl.exe -d Ubuntu --exec /bin/sleep infinity",
                "/F"
            ]
        );
        let spaced = schtasks_args("Ubuntu 22.04");
        assert!(spaced[6].contains("-d \"Ubuntu 22.04\" --exec"));
    }

    #[test]
    fn schtasks_manual_command_is_pasteable() {
        assert_eq!(
            schtasks_manual_command("Ubuntu"),
            "schtasks.exe /Create /TN \"Remoru Host (WSL)\" /SC ONLOGON /TR \"conhost.exe --headless wsl.exe -d Ubuntu --exec /bin/sleep infinity\" /F"
        );
        assert!(schtasks_manual_command("Ubuntu 22.04").contains("-d \\\"Ubuntu 22.04\\\" --exec"));
    }
}
