//! 環境の判定（docs/design/03_architecture.md「導入」の 1）。
use std::path::{Component, Path};

use super::system::System;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Platform {
    Linux,
    Wsl1,
    Wsl2,
}

/// 素の Linux・WSL1・WSL2 を見分ける。
///
/// - WSL1 のカーネル文字列は `…-Microsoft`（大文字 M）で `WSL2` を含まない。
///   WSL1 も `WSL_DISTRO_NAME` と `WSLInterop` を持つので、`/proc/version` を先に見る
/// - WSL2 は `/proc/sys/fs/binfmt_misc/WSLInterop` か `WSL_DISTRO_NAME` があれば WSL2（設計書「導入」）
pub fn detect_platform(
    proc_version: Option<&str>,
    interop_exists: bool,
    distro_name: Option<&str>,
) -> Platform {
    let version = proc_version.unwrap_or("");
    if version.contains("Microsoft") && !version.contains("WSL2") {
        Platform::Wsl1
    } else if interop_exists || distro_name.is_some_and(|d| !d.is_empty()) {
        Platform::Wsl2
    } else {
        Platform::Linux
    }
}

/// systemd が動いているか。
///
/// - WSL2 は PID 1 が systemd であることを必須にする（設計書「導入」）。`/run/systemd/system` だけでは
///   起動途中や残骸のことがあり、systemctl が失敗するため
/// - それ以外は PID 1 が systemd か `/run/systemd/system` がある（`sd_booted` と同じ見方）
pub fn systemd_running(
    platform: Platform,
    pid1_comm: Option<&str>,
    run_systemd_exists: bool,
) -> bool {
    let pid1_systemd = pid1_comm.is_some_and(|c| c.trim() == "systemd");
    if platform == Platform::Wsl2 {
        pid1_systemd
    } else {
        run_systemd_exists || pid1_systemd
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvFacts {
    pub platform: Platform,
    pub distro: Option<String>,
    pub systemd_running: bool,
    pub is_root: bool,
    pub sudo_user: Option<String>,
}

/// 中断する理由。[`EnvProblem::message`] が直し方まで含む。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvProblem {
    Wsl1 { distro: Option<String> },
    Wsl2NoSystemd,
    NoSystemd,
    NotRoot,
    NoSudoUser,
    MntPath { flag: &'static str, path: String },
}

impl EnvProblem {
    pub fn message(&self) -> String {
        match self {
            EnvProblem::Wsl1 { distro } => format!(
                "WSL1 では動かせません。PowerShell で `wsl --set-version {} 2` を実行して WSL2 に変えてください",
                distro.as_deref().unwrap_or("<ディストロ>")
            ),
            EnvProblem::Wsl2NoSystemd => "WSL2 で systemd が無効です。/etc/wsl.conf に `[boot]` と `systemd=true` を書き、Windows 側で `wsl --shutdown` を実行してから、WSL を開き直してください".to_string(),
            EnvProblem::NoSystemd => "systemd がありません。systemd のある Linux で動かしてください".to_string(),
            EnvProblem::NotRoot => "権限が足りません。`sudo remoru host install` のように sudo で実行し直してください".to_string(),
            EnvProblem::NoSudoUser => "SUDO_USER がありません（root で直接実行したようです）。ホストを動かす普段使うユーザーから `sudo remoru host install` を実行し直してください".to_string(),
            EnvProblem::MntPath { flag, path } => format!(
                "{flag} が /mnt 配下（{path}）です。WSL2 の ext4 上（例: ~/ の下）を指定してください。/mnt は遅く、権限も保てません"
            ),
        }
    }
}

pub fn collect_facts(sys: &dyn System) -> EnvFacts {
    let distro = sys.env_var("WSL_DISTRO_NAME");
    let version = sys.read_file(Path::new("/proc/version")).ok();
    let interop = sys.path_exists(Path::new("/proc/sys/fs/binfmt_misc/WSLInterop"));
    let pid1 = sys.read_file(Path::new("/proc/1/comm")).ok();
    let run_systemd = sys.path_exists(Path::new("/run/systemd/system"));
    let platform = detect_platform(version.as_deref(), interop, distro.as_deref());
    EnvFacts {
        platform: platform.clone(),
        distro,
        systemd_running: systemd_running(platform, pid1.as_deref(), run_systemd),
        is_root: sys.is_root(),
        sudo_user: sys.env_var("SUDO_USER"),
    }
}

/// 設計書「導入」の表の順に調べる。`SUDO_USER` が無い・`root` のときは実行者を決められない。
pub fn check_environment(facts: &EnvFacts) -> Result<(), EnvProblem> {
    if facts.platform == Platform::Wsl1 {
        return Err(EnvProblem::Wsl1 {
            distro: facts.distro.clone(),
        });
    }
    if !facts.systemd_running {
        return Err(if facts.platform == Platform::Wsl2 {
            EnvProblem::Wsl2NoSystemd
        } else {
            EnvProblem::NoSystemd
        });
    }
    if !facts.is_root {
        return Err(EnvProblem::NotRoot);
    }
    match facts.sudo_user.as_deref() {
        None | Some("") | Some("root") => Err(EnvProblem::NoSudoUser),
        Some(_) => Ok(()),
    }
}

/// `/mnt/*`（Windows のドライブ）を指していたら拒否する。`..` は畳んでから見る。
pub fn check_paths(paths: &[(&'static str, &Path)]) -> Result<(), EnvProblem> {
    for (flag, path) in paths {
        let mut normalized = std::path::PathBuf::new();
        for component in path.components() {
            match component {
                Component::ParentDir => {
                    normalized.pop();
                }
                other => normalized.push(other),
            }
        }
        if normalized.starts_with("/mnt") {
            return Err(EnvProblem::MntPath {
                flag,
                path: path.display().to_string(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> EnvFacts {
        EnvFacts {
            platform: Platform::Linux,
            distro: None,
            systemd_running: true,
            is_root: true,
            sudo_user: Some("alice".into()),
        }
    }

    #[test]
    fn platform_detection() {
        let wsl2_ver = "Linux version 5.15.153.1-microsoft-standard-WSL2";
        let wsl1_ver = "Linux version 4.4.0-19041-Microsoft";
        assert_eq!(
            detect_platform(Some("Linux version 6.1.0"), false, None),
            Platform::Linux
        );
        assert_eq!(detect_platform(None, false, None), Platform::Linux);
        assert_eq!(
            detect_platform(Some(wsl2_ver), true, Some("Ubuntu")),
            Platform::Wsl2
        );
        assert_eq!(
            detect_platform(Some("Linux version 6.1.0"), true, None),
            Platform::Wsl2
        );
        assert_eq!(
            detect_platform(Some("Linux version 6.1.0"), false, Some("Ubuntu")),
            Platform::Wsl2
        );
        // WSL1 も WSL_DISTRO_NAME・WSLInterop を持つので、/proc/version を先に見る
        assert_eq!(
            detect_platform(Some(wsl1_ver), true, Some("Ubuntu")),
            Platform::Wsl1
        );
        assert_eq!(detect_platform(Some(wsl1_ver), false, None), Platform::Wsl1);
    }

    #[test]
    fn systemd_detection() {
        use Platform::{Linux, Wsl2};
        assert!(systemd_running(Linux, Some("systemd\n"), false));
        assert!(systemd_running(Linux, Some("init"), true));
        assert!(!systemd_running(Linux, Some("init\n"), false));
        assert!(!systemd_running(Linux, None, false));
        // WSL2 は PID 1 が systemd であることが必須（/run/systemd/system だけでは足りない）
        assert!(systemd_running(Wsl2, Some("systemd\n"), false));
        assert!(!systemd_running(Wsl2, Some("init\n"), true));
        assert!(!systemd_running(Wsl2, None, true));
    }

    #[test]
    fn every_problem_branch_is_reported() {
        assert_eq!(check_environment(&facts()), Ok(()));

        let mut f = facts();
        f.systemd_running = false;
        assert_eq!(check_environment(&f), Err(EnvProblem::NoSystemd));

        let mut f = facts();
        f.platform = Platform::Wsl2;
        f.systemd_running = false;
        assert_eq!(check_environment(&f), Err(EnvProblem::Wsl2NoSystemd));

        let mut f = facts();
        f.platform = Platform::Wsl1;
        f.distro = Some("Debian".into());
        assert_eq!(
            check_environment(&f),
            Err(EnvProblem::Wsl1 {
                distro: Some("Debian".into())
            })
        );

        let mut f = facts();
        f.is_root = false;
        assert_eq!(check_environment(&f), Err(EnvProblem::NotRoot));

        for user in [None, Some("root".to_string()), Some(String::new())] {
            let mut f = facts();
            f.sudo_user = user;
            assert_eq!(check_environment(&f), Err(EnvProblem::NoSudoUser));
        }
    }

    #[test]
    fn wsl1_takes_priority_over_missing_systemd() {
        let mut f = facts();
        f.platform = Platform::Wsl1;
        f.systemd_running = false;
        assert!(matches!(
            check_environment(&f),
            Err(EnvProblem::Wsl1 { .. })
        ));
    }

    #[test]
    fn mnt_paths_are_rejected() {
        assert_eq!(
            check_paths(&[("--data-dir", Path::new("/home/a/x"))]),
            Ok(())
        );
        assert_eq!(check_paths(&[("--data-dir", Path::new("/mntx/a"))]), Ok(()));
        for p in ["/mnt/c/x", "/mnt/wsl", "/mnt/c/../c/x"] {
            assert!(
                matches!(
                    check_paths(&[("--repos-root", Path::new(p))]),
                    Err(EnvProblem::MntPath {
                        flag: "--repos-root",
                        ..
                    })
                ),
                "{p}"
            );
        }
    }

    #[test]
    fn messages_include_fix() {
        assert!(EnvProblem::NoSystemd.message().contains("systemd"));
        assert!(EnvProblem::Wsl2NoSystemd.message().contains("[boot]"));
        assert!(
            EnvProblem::Wsl2NoSystemd
                .message()
                .contains("wsl --shutdown")
        );
        assert!(
            EnvProblem::Wsl1 { distro: None }
                .message()
                .contains("wsl --set-version <ディストロ> 2")
        );
        assert!(EnvProblem::NotRoot.message().contains("sudo"));
        assert!(EnvProblem::NoSudoUser.message().contains("sudo"));
        let m = EnvProblem::MntPath {
            flag: "--data-dir",
            path: "/mnt/c/x".into(),
        }
        .message();
        assert!(m.contains("/mnt/c/x") && m.contains("ext4"));
    }
}
