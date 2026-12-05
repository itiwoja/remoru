//! 手順の実行（docs/design/03_architecture.md「導入」の 1〜6）。
//!
//! 外の世界には [`System`] だけを通して触る。表示する文は行のリストで返し、main が出力する。
use std::path::{Path, PathBuf};

use crate::gateway::config::DEFAULT_PORT;
use crate::gateway::link::{local_origin, token_link, web_origin_from_status_json};

use super::env::{EnvProblem, Platform, check_environment, check_paths, collect_facts};
use super::plan::{
    TailscaleState, login_path_from_output, parse_passwd_entry, resolve_paths, schtasks_args,
    schtasks_manual_command, tailscale_state, tool_notices,
};
use super::system::{CmdOutput, ConfigError, Owner, System};
use super::unit::{UNIT_NAME, UNIT_PATH, has_control_chars, unit_text};

#[derive(Debug, Clone, Default)]
pub struct InstallOptions {
    pub port: Option<u16>,
    pub data_dir: Option<PathBuf>,
    pub repos_root: Option<PathBuf>,
    /// unit は書くが、サービスの起動（`enable --now`）と `tailscale serve` はしない。
    /// 手で起動するコマンドを表示する。
    pub no_serve: bool,
    pub no_wsl_task: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("{}", .0.message())]
    Env(EnvProblem),
    #[error("{0}")]
    Other(String),
}

fn other(message: impl Into<String>) -> InstallError {
    InstallError::Other(message.into())
}

/// トークンファイルの状態。
enum TokenState {
    Ready(String),
    /// 空ファイル（`token --revoke` 済み）。作り直さない。
    Revoked,
}

/// `systemctl` を呼ぶ。起動できない・失敗したら中断する（エラー文にトークンは入らない）。
fn systemctl(sys: &dyn System, args: &[&str]) -> Result<(), InstallError> {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let shown = format!("systemctl {}", args.join(" "));
    match sys.run("systemctl", &args) {
        Ok(CmdOutput { success: true, .. }) => Ok(()),
        Ok(output) => Err(other(format!(
            "`{shown}` に失敗しました: {}",
            output.stderr.trim()
        ))),
        Err(err) => Err(other(format!("`{shown}` を実行できません: {err}"))),
    }
}

/// unit を systemd に読ませ、起動する。
fn apply_unit(
    sys: &dyn System,
    unit_changed: bool,
    out: &mut Vec<String>,
) -> Result<(), InstallError> {
    systemctl(sys, &["daemon-reload"])?;
    systemctl(sys, &["enable", "--now", UNIT_NAME])?;
    if unit_changed {
        // 稼働中のサービスは unit が変わっても自分では再読み込みしない
        systemctl(sys, &["restart", UNIT_NAME])?;
    }
    out.push(format!("サービス {UNIT_NAME} を起動しました"));
    Ok(())
}

/// 設計書「導入」の手順 1〜6 を行い、利用者に見せる行を返す。
pub async fn run(sys: &dyn System, opts: &InstallOptions) -> Result<Vec<String>, InstallError> {
    let mut out: Vec<String> = Vec::new();

    // 1. 環境を調べる（問題があれば何も変えずに中断）
    let facts = collect_facts(sys);
    check_environment(&facts).map_err(InstallError::Env)?;
    let user_name = facts
        .sudo_user
        .clone()
        .ok_or(InstallError::Env(EnvProblem::NoSudoUser))?;
    let passwd = sys
        .read_file(Path::new("/etc/passwd"))
        .map_err(|e| other(format!("/etc/passwd を読めません: {e}")))?;
    let user = parse_passwd_entry(&passwd, &user_name).ok_or_else(|| {
        other(format!(
            "ユーザー {user_name} が /etc/passwd に見つかりません"
        ))
    })?;
    let owner = Owner {
        uid: user.uid,
        gid: user.gid,
    };
    let paths = resolve_paths(
        &user.home,
        opts.data_dir.as_deref(),
        opts.repos_root.as_deref(),
    )
    .map_err(other)?;
    check_paths(&[
        ("--data-dir", paths.data_dir.as_path()),
        ("--repos-root", paths.repos_root.as_path()),
    ])
    .map_err(InstallError::Env)?;
    // unit に埋め込む値に改行などがあると設定を注入できるので、副作用の前に弾く
    for (label, value) in [
        ("--data-dir", paths.data_dir.to_string_lossy()),
        ("--repos-root", paths.repos_root.to_string_lossy()),
    ] {
        if has_control_chars(&value) {
            return Err(other(format!("{label} に改行などの制御文字は使えません")));
        }
    }
    let exe = sys
        .current_exe()
        .map_err(|e| other(format!("実行ファイルのパスを取れません: {e}")))?;
    if has_control_chars(&exe.to_string_lossy()) {
        return Err(other("実行ファイルのパスに改行などの制御文字があります"));
    }
    let port = opts.port.unwrap_or(DEFAULT_PORT);
    if port == 0 {
        return Err(other("--port には 1 以上を指定してください"));
    }

    // 稼働中の serve は DB を開いたままなので、保存先（cfg/repos_root）を後から書き換えられない。
    // 何かを変える前に止める
    let running = matches!(
        sys.run(
            "systemctl",
            &["is-active", "--quiet", UNIT_NAME].map(String::from)
        ),
        Ok(CmdOutput { success: true, .. })
    );
    if running && opts.repos_root.is_some() {
        return Err(other(
            "サービスが稼働中のため --repos-root を変えられません（DB を serve が開いています）。`sudo systemctl stop remoru` してからやり直してください",
        ));
    }

    // 実行者のログインシェルの PATH（nvm や ~/.local/bin の CLI を systemd からも見つけるため）
    let login_path = match sys.run(
        "sudo",
        &["-u", &user.name, "-i", "printenv", "PATH"].map(String::from),
    ) {
        Ok(output) if output.success => {
            login_path_from_output(&output.stdout).filter(|p| !has_control_chars(p))
        }
        _ => None,
    };
    let login_path = match login_path {
        Some(path) => path,
        None => {
            let fallback = sys
                .env_var("PATH")
                .unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".to_string());
            out.push(format!(
                "警告: {} のログインシェルの PATH を取れなかったので、今の PATH を unit に書きます。pi などが見つからないときは unit の Environment=PATH= を直してください",
                user.name
            ));
            fallback
        }
    };
    out.extend(tool_notices(&login_path, &|p| sys.path_exists(p)));

    // 2. データディレクトリ・リポジトリ置き場・DB の設定
    let io_err = |path: &Path, e: std::io::Error| other(format!("{}: {e}", path.display()));
    sys.create_dir(&paths.data_dir, 0o700, owner)
        .map_err(|e| io_err(&paths.data_dir, e))?;
    sys.create_dir(&paths.repos_root, 0o755, owner)
        .map_err(|e| io_err(&paths.repos_root, e))?;
    let repos_root = paths.repos_root.to_string_lossy().into_owned();
    match sys.save_host_config(&paths.db, &repos_root, owner).await {
        Ok(()) => {}
        // 稼働中の serve が DB を開いているだけなら、設定は前回のまま続けてよい（--repos-root は上で弾いた）
        Err(ConfigError::Locked) if running => out.push(
            "警告: サービスが DB を開いているため、DB の設定は更新していません（前回の設定のままです）。更新したいときは `sudo systemctl stop remoru` してからやり直してください".to_string(),
        ),
        Err(err) => return Err(other(format!("DB に設定を書けませんでした: {err}"))),
    }

    // 3. トークン。あれば使い回す（2 回目の実行で作り直さない）
    let token = match sys.read_private_file(&paths.token, owner) {
        Ok(raw) if raw.trim().is_empty() => TokenState::Revoked,
        Ok(raw) => TokenState::Ready(raw.trim().to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let fresh = sys.generate_token().map_err(other)?;
            sys.write_file(&paths.token, &format!("{fresh}\n"), 0o600, owner)
                .map_err(|e| io_err(&paths.token, e))?;
            TokenState::Ready(fresh)
        }
        Err(e) => return Err(io_err(&paths.token, e)),
    };

    // 4. unit を書き、systemd に読ませる
    let unit = unit_text(
        &user.name,
        &exe.to_string_lossy(),
        &login_path,
        opts.port,
        opts.data_dir
            .as_deref()
            .map(|p| p.to_str().unwrap_or_default()),
    );
    let previous_unit = sys.read_file(Path::new(UNIT_PATH)).ok();
    let unit_changed = previous_unit.as_deref().is_some_and(|prev| prev != unit);
    if previous_unit.as_deref() != Some(unit.as_str()) {
        sys.write_file(Path::new(UNIT_PATH), &unit, 0o644, Owner::ROOT)
            .map_err(|e| io_err(Path::new(UNIT_PATH), e))?;
    }
    let applied = apply_unit(sys, unit_changed, &mut out);
    if let Err(err) = applied {
        // 新しい unit が systemd に反映できなかったら旧 unit に戻す。戻さないと、同じ指定で再実行しても
        // 「unit は変わっていない」とみなされ、稼働中のサービスが再起動されないまま成功してしまう
        if let Some(prev) = previous_unit.as_deref().filter(|p| *p != unit)
            && sys
                .write_file(Path::new(UNIT_PATH), prev, 0o644, Owner::ROOT)
                .is_ok()
        {
            let _ = systemctl(sys, &["daemon-reload"]);
        }
        return Err(err);
    }

    match &token {
        TokenState::Ready(t) => out.push(format!("トークン: {t}")),
        TokenState::Revoked => out.push(
            "トークンは失効済みです（作り直していません）。`remoru host token --reissue` で再発行してください"
                .to_string(),
        ),
    }
    if opts.data_dir.is_some() || opts.port.is_some() {
        let mut vars = Vec::new();
        if let Some(dir) = &opts.data_dir {
            vars.push(format!("REMORU_DATA_DIR={}", dir.display()));
        }
        if let Some(port) = opts.port {
            vars.push(format!("REMORU_PORT={port}"));
        }
        out.push(format!(
            "unit に {} を書きました。`remoru host token` などを手で実行するときも同じ環境変数を付けてください",
            vars.join(" ")
        ));
    }

    // 5. tailscale
    let serve_cmd = format!("tailscale serve --bg {port}");
    let mut https_origin: Option<String> = None;
    if opts.no_serve {
        out.push(format!(
            "--no-serve のため tailscale serve は実行していません。公開するには: sudo {serve_cmd}"
        ));
    } else {
        let status = sys.run("tailscale", &["status", "--json"].map(String::from));
        match tailscale_state(&status) {
            TailscaleState::NotInstalled => out.push(format!(
                "tailscale が見つかりません。入れてログインしたあと、次を実行してください: sudo {serve_cmd}"
            )),
            TailscaleState::NotLoggedIn => out.push(format!(
                "tailscale にログインしていません。`sudo tailscale up` でログインしたあと、次を実行してください: sudo {serve_cmd}"
            )),
            TailscaleState::LoggedIn => {
                let args = ["serve", "--bg", &port.to_string()].map(String::from);
                match sys.run("tailscale", &args) {
                    Ok(CmdOutput { success: true, .. }) => {
                        out.push(format!("`{serve_cmd}` を実行しました"));
                        https_origin = status
                            .ok()
                            .and_then(|o| web_origin_from_status_json(o.stdout.as_bytes()));
                    }
                    other_result => {
                        let reason = match other_result {
                            Ok(o) => o.stderr.trim().to_string(),
                            Err(e) => e.to_string(),
                        };
                        out.push(format!(
                            "警告: `{serve_cmd}` に失敗しました（{reason}）。Tailscale の管理画面で MagicDNS と HTTPS 証明書が有効か確かめ、手で実行してください: sudo {serve_cmd}"
                        ));
                    }
                }
            }
        }
    }

    // 6. WSL2 のタスク（失敗しても続ける）
    let wsl2 = facts.platform == Platform::Wsl2;
    if wsl2 && !opts.no_wsl_task {
        match facts.distro.as_deref() {
            Some(distro) => {
                let result = sys.run("schtasks.exe", &schtasks_args(distro));
                match result {
                    Ok(CmdOutput { success: true, .. }) => out.push(
                        "Windows のタスク「Remoru Host (WSL)」を登録しました（ログオン時に WSL2 を起こして止めません）".to_string(),
                    ),
                    other_result => {
                        let reason = match other_result {
                            Ok(o) => format!("{}{}", o.stderr.trim(), o.stdout.trim()),
                            Err(e) => e.to_string(),
                        };
                        out.push(format!(
                            "警告: Windows のタスクを登録できませんでした（{reason}）。常駐は続けます。Windows 側の PowerShell（必要なら管理者）で手で登録してください: {}",
                            schtasks_manual_command(distro)
                        ));
                    }
                }
            }
            None => out.push(format!(
                "警告: WSL のディストロ名（WSL_DISTRO_NAME）が分からないため、Windows のタスクを登録していません。Windows 側で手で登録してください: {}",
                schtasks_manual_command("<ディストロ名>")
            )),
        }
    }

    // 7. Web リンク
    if let TokenState::Ready(t) = &token {
        let origin = https_origin.unwrap_or_else(|| local_origin(port));
        out.push(format!("Web リンク: {}", token_link(&origin, t)));
        out.push("このリンクにはトークンが含まれます。人に送らないでください。".to_string());
    }
    if wsl2 {
        out.push("WSL2 は Windows のスリープ中は止まります。常に使うなら Windows の電源設定でスリープを切ってください".to_string());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::super::fake::{ALICE, FakeSystem, Rule, TS_LOGGED_OUT};
    use super::super::system::{ConfigError, Owner};
    use super::*;

    fn opts() -> InstallOptions {
        InstallOptions::default()
    }

    async fn ok(fake: &FakeSystem, opts: &InstallOptions) -> String {
        run(fake, opts)
            .await
            .unwrap_or_else(|e| panic!("install が失敗: {e}"))
            .join("\n")
    }

    async fn err(fake: &FakeSystem, opts: &InstallOptions) -> InstallError {
        run(fake, opts).await.expect_err("中断するはず")
    }

    fn position(cmds: &[String], prefix: &str) -> usize {
        cmds.iter()
            .position(|c| c.starts_with(prefix))
            .unwrap_or_else(|| panic!("{prefix} が実行されていない: {cmds:?}"))
    }

    // ---- 環境チェック：各分岐で中断し、何も変えない ----

    #[tokio::test]
    async fn aborts_without_systemd() {
        let fake = FakeSystem::linux();
        fake.with(|s| {
            s.existing.clear();
            s.files
                .insert(PathBuf::from("/proc/1/comm"), "init\n".into());
        });
        let e = err(&fake, &opts()).await;
        assert!(matches!(e, InstallError::Env(EnvProblem::NoSystemd)), "{e}");
        assert!(fake.nothing_changed());
    }

    #[tokio::test]
    async fn aborts_on_wsl2_without_systemd() {
        let fake = FakeSystem::wsl2();
        fake.with(|s| {
            s.existing.remove(Path::new("/run/systemd/system"));
            s.files
                .insert(PathBuf::from("/proc/1/comm"), "init\n".into());
        });
        let e = err(&fake, &opts()).await;
        assert!(matches!(e, InstallError::Env(EnvProblem::Wsl2NoSystemd)));
        assert!(e.to_string().contains("systemd=true"));
        assert!(fake.nothing_changed());
    }

    #[tokio::test]
    async fn aborts_on_wsl1() {
        let fake = FakeSystem::linux();
        fake.with(|s| {
            s.files.insert(
                PathBuf::from("/proc/version"),
                "Linux version 4.4.0-19041-Microsoft".into(),
            );
            s.env.insert("WSL_DISTRO_NAME".into(), "Ubuntu".into());
        });
        let e = err(&fake, &opts()).await;
        assert!(matches!(e, InstallError::Env(EnvProblem::Wsl1 { .. })));
        assert!(e.to_string().contains("wsl --set-version Ubuntu 2"));
        assert!(fake.nothing_changed());
    }

    #[tokio::test]
    async fn aborts_when_not_root() {
        let fake = FakeSystem::linux();
        fake.with(|s| s.root = false);
        let e = err(&fake, &opts()).await;
        assert!(matches!(e, InstallError::Env(EnvProblem::NotRoot)));
        assert!(e.to_string().contains("sudo"));
        assert!(fake.nothing_changed());
    }

    #[tokio::test]
    async fn aborts_without_sudo_user_or_when_it_is_root() {
        for value in [None, Some("root"), Some("")] {
            let fake = FakeSystem::linux();
            fake.with(|s| {
                s.env.remove("SUDO_USER");
                if let Some(v) = value {
                    s.env.insert("SUDO_USER".into(), v.into());
                }
            });
            let e = err(&fake, &opts()).await;
            assert!(
                matches!(e, InstallError::Env(EnvProblem::NoSudoUser)),
                "SUDO_USER={value:?}"
            );
            assert!(fake.nothing_changed());
        }
    }

    #[tokio::test]
    async fn aborts_when_data_dir_or_repos_root_is_under_mnt() {
        let fake = FakeSystem::linux();
        let o = InstallOptions {
            data_dir: Some("/mnt/c/remoru".into()),
            ..opts()
        };
        let e = err(&fake, &o).await;
        assert!(matches!(
            e,
            InstallError::Env(EnvProblem::MntPath {
                flag: "--data-dir",
                ..
            })
        ));
        assert!(fake.nothing_changed());

        let o = InstallOptions {
            repos_root: Some("/mnt/d/repos".into()),
            ..opts()
        };
        let e = err(&fake, &o).await;
        assert!(matches!(
            e,
            InstallError::Env(EnvProblem::MntPath {
                flag: "--repos-root",
                ..
            })
        ));
        assert!(fake.nothing_changed());
    }

    #[tokio::test]
    async fn aborts_when_default_paths_fall_under_mnt() {
        // 実行者のホームが /mnt 上（WSL で /mnt/c を HOME にしている）
        let fake = FakeSystem::linux();
        fake.with(|s| {
            s.files.insert(
                PathBuf::from("/etc/passwd"),
                "alice:x:1000:1000::/mnt/c/Users/alice:/bin/bash\n".into(),
            );
        });
        let e = err(&fake, &opts()).await;
        assert!(matches!(e, InstallError::Env(EnvProblem::MntPath { .. })));
        assert!(fake.nothing_changed());
    }

    #[tokio::test]
    async fn aborts_when_sudo_user_is_unknown_or_paths_are_relative() {
        let fake = FakeSystem::linux();
        fake.with(|s| {
            s.env.insert("SUDO_USER".into(), "bob".into());
        });
        let e = err(&fake, &opts()).await;
        assert!(matches!(e, InstallError::Other(_)));
        assert!(e.to_string().contains("bob"));

        let fake = FakeSystem::linux();
        let o = InstallOptions {
            data_dir: Some("relative/dir".into()),
            ..opts()
        };
        let e = err(&fake, &o).await;
        assert!(matches!(e, InstallError::Other(_)));
        assert!(fake.nothing_changed());
    }

    // ---- 素の Linux の通常の流れ ----

    #[tokio::test]
    async fn linux_install_creates_dirs_config_token_unit_and_starts_service() {
        let fake = FakeSystem::linux();
        let out = ok(&fake, &opts()).await;

        fake.with(|s| {
            assert!(s.dirs.contains(&(
                PathBuf::from("/home/alice/.local/share/remoru"),
                0o700,
                ALICE
            )));
            assert!(
                s.dirs
                    .contains(&(PathBuf::from("/home/alice/remoru/repos"), 0o755, ALICE))
            );
            assert_eq!(
                s.configs,
                vec![(
                    PathBuf::from("/home/alice/.local/share/remoru/remoru.redb"),
                    "/home/alice/remoru/repos".to_string(),
                    ALICE
                )]
            );
            // トークンは実行者所有の 0600
            let token = s
                .writes
                .iter()
                .find(|w| w.0 == Path::new("/home/alice/.local/share/remoru/token"))
                .expect("トークンを書く");
            assert_eq!((token.2, token.3), (0o600, ALICE));
            assert_eq!(token.1.trim(), "TOKEN1");
            // unit は root 所有の 0644
            let unit = s
                .writes
                .iter()
                .find(|w| w.0 == Path::new("/etc/systemd/system/remoru.service"))
                .expect("unit を書く");
            assert_eq!((unit.2, unit.3), (0o644, Owner::ROOT));
            assert!(unit.1.contains("User=alice\n"));
            assert!(
                unit.1
                    .contains("ExecStart=\"/usr/local/bin/remoru\" host serve\n")
            );
            assert!(unit.1.contains("Restart=on-failure\n"));
            assert!(unit.1.contains("WantedBy=multi-user.target\n"));
            assert!(!unit.1.contains("REMORU_PORT"));
            assert!(!unit.1.contains("REMORU_DATA_DIR"));
        });

        let cmds = fake.commands();
        assert!(
            position(&cmds, "systemctl daemon-reload")
                < position(&cmds, "systemctl enable --now remoru.service")
        );
        // unit を置いてから systemctl を呼ぶ
        assert!(cmds.iter().any(|c| c == "tailscale serve --bg 4649"));
        assert!(
            !fake.ran("schtasks.exe"),
            "素の Linux ではタスクを登録しない"
        );

        assert!(out.contains("TOKEN1"));
        assert!(out.contains("https://box.tail1234.ts.net/#t=TOKEN1"));
        assert!(
            !out.contains("スリープ"),
            "WSL2 でなければスリープの注意は出さない"
        );
    }

    #[tokio::test]
    async fn unit_gets_login_shell_path() {
        let fake = FakeSystem::linux();
        fake.set_rule(
            "sudo -u alice -i printenv PATH",
            Rule::Ok("motd noise\n/home/alice/.nvm/bin:/usr/bin\n".into()),
        );
        ok(&fake, &opts()).await;
        let unit = fake.file("/etc/systemd/system/remoru.service").unwrap();
        assert!(unit.contains("Environment=\"PATH=/home/alice/.nvm/bin:/usr/bin\""));
    }

    #[tokio::test]
    async fn falls_back_to_current_path_with_warning_when_login_path_fails() {
        let fake = FakeSystem::linux();
        fake.set_rule("sudo -u alice -i printenv PATH", Rule::Fail("no".into()));
        let out = ok(&fake, &opts()).await;
        let unit = fake.file("/etc/systemd/system/remoru.service").unwrap();
        assert!(unit.contains("Environment=\"PATH=/usr/sbin:/usr/bin\""));
        assert!(
            out.contains("PATH"),
            "代わりの PATH を使ったと知らせる: {out}"
        );
    }

    #[tokio::test]
    async fn port_and_data_dir_options_go_to_unit_and_paths() {
        let fake = FakeSystem::linux();
        let o = InstallOptions {
            port: Some(5000),
            data_dir: Some("/home/alice/rdata".into()),
            repos_root: Some("/home/alice/code".into()),
            ..opts()
        };
        let out = ok(&fake, &o).await;
        let unit = fake.file("/etc/systemd/system/remoru.service").unwrap();
        assert!(unit.contains("Environment=\"REMORU_PORT=5000\""));
        assert!(unit.contains("Environment=\"REMORU_DATA_DIR=/home/alice/rdata\""));
        fake.with(|s| {
            assert!(
                s.dirs
                    .contains(&(PathBuf::from("/home/alice/rdata"), 0o700, ALICE))
            );
            assert!(
                s.dirs
                    .contains(&(PathBuf::from("/home/alice/code"), 0o755, ALICE))
            );
            assert_eq!(s.configs[0].0, Path::new("/home/alice/rdata/remoru.redb"));
            assert_eq!(s.configs[0].1, "/home/alice/code");
            assert!(s.files.contains_key(Path::new("/home/alice/rdata/token")));
        });
        assert!(fake.ran("tailscale serve --bg 5000"));
        assert!(
            out.contains("REMORU_DATA_DIR"),
            "token 等には同じ環境変数が要ると案内する"
        );
    }

    // ---- pi・opencode・claude ----

    #[tokio::test]
    async fn missing_tools_are_reported_but_install_continues() {
        let fake = FakeSystem::linux();
        fake.with(|s| {
            s.existing.remove(Path::new("/home/alice/.local/bin/pi"));
            s.existing
                .remove(Path::new("/home/alice/.local/bin/claude"));
        });
        let out = ok(&fake, &opts()).await;
        assert!(out.contains("pi"));
        assert!(out.contains("claude"));
        assert!(!out.contains("opencode が見つかりません"));
        assert!(fake.ran("systemctl enable --now"), "続行して起動する");
    }

    // ---- --no-serve ----

    #[tokio::test]
    async fn no_serve_starts_service_but_skips_tailscale_serve() {
        let fake = FakeSystem::linux();
        let o = InstallOptions {
            no_serve: true,
            ..opts()
        };
        let out = ok(&fake, &o).await;
        assert!(fake.file("/etc/systemd/system/remoru.service").is_some());
        assert!(fake.ran("systemctl daemon-reload"));
        assert!(fake.ran("systemctl enable --now"), "常駐はさせる");
        assert!(!fake.ran("tailscale serve"));
        assert!(
            out.contains("tailscale serve --bg 4649"),
            "手で公開するコマンドを出す"
        );
        assert!(out.contains("http://127.0.0.1:4649/#t=TOKEN1"));
    }

    // ---- tailscale ----

    #[tokio::test]
    async fn without_tailscale_prints_command_and_uses_local_link() {
        let fake = FakeSystem::linux();
        fake.set_rule("tailscale", Rule::Missing);
        let out = ok(&fake, &opts()).await;
        assert!(!fake.ran("tailscale serve"));
        assert!(out.contains("tailscale serve --bg 4649"));
        assert!(out.contains("http://127.0.0.1:4649/#t=TOKEN1"));
    }

    #[tokio::test]
    async fn tailscale_not_logged_in_prints_command_only() {
        let fake = FakeSystem::linux();
        fake.set_rule("tailscale status", Rule::Ok(TS_LOGGED_OUT.into()));
        let out = ok(&fake, &opts()).await;
        assert!(!fake.ran("tailscale serve"));
        assert!(out.contains("tailscale up"));
        assert!(out.contains("tailscale serve --bg 4649"));
        assert!(out.contains("http://127.0.0.1:4649/#t=TOKEN1"));
    }

    #[tokio::test]
    async fn tailscale_serve_failure_continues_with_local_link() {
        let fake = FakeSystem::linux();
        fake.set_rule("tailscale serve", Rule::Fail("HTTPS not enabled".into()));
        let out = ok(&fake, &opts()).await;
        assert!(out.contains("tailscale serve --bg 4649"));
        assert!(out.contains("http://127.0.0.1:4649/#t=TOKEN1"));
    }

    // ---- WSL2 ----

    #[tokio::test]
    async fn wsl2_registers_scheduled_task_and_warns_about_sleep() {
        let fake = FakeSystem::wsl2();
        let out = ok(&fake, &opts()).await;
        let cmd = fake
            .commands()
            .into_iter()
            .find(|c| c.starts_with("schtasks.exe"))
            .expect("schtasks.exe を呼ぶ");
        assert!(cmd.contains("/Create"));
        assert!(cmd.contains("Remoru Host (WSL)"));
        assert!(cmd.contains("ONLOGON"));
        assert!(cmd.contains("wsl.exe -d Ubuntu --exec /bin/sleep infinity"));
        assert!(cmd.contains("--headless"), "ウィンドウを出さない");
        assert!(out.contains("スリープ"));
        assert!(out.contains("https://box.tail1234.ts.net/#t=TOKEN1"));
    }

    #[tokio::test]
    async fn no_wsl_task_skips_registration_but_keeps_sleep_note() {
        let fake = FakeSystem::wsl2();
        let o = InstallOptions {
            no_wsl_task: true,
            ..opts()
        };
        let out = ok(&fake, &o).await;
        assert!(!fake.ran("schtasks.exe"));
        assert!(out.contains("スリープ"));
    }

    #[tokio::test]
    async fn wsl2_task_failure_continues_and_prints_manual_command() {
        for rule in [Rule::Fail("Access is denied".into()), Rule::Missing] {
            let fake = FakeSystem::wsl2();
            fake.set_rule("schtasks.exe", rule);
            let out = ok(&fake, &opts()).await;
            assert!(
                out.contains("schtasks.exe /Create"),
                "手で登録するコマンド: {out}"
            );
            assert!(
                out.contains("https://box.tail1234.ts.net/#t=TOKEN1"),
                "リンクまで続く"
            );
            assert!(fake.ran("systemctl enable --now"));
        }
    }

    #[tokio::test]
    async fn wsl2_without_distro_name_skips_task_with_manual_hint() {
        let fake = FakeSystem::wsl2();
        fake.with(|s| {
            s.env.remove("WSL_DISTRO_NAME");
        });
        let out = ok(&fake, &opts()).await;
        assert!(!fake.ran("schtasks.exe"));
        assert!(out.contains("schtasks.exe /Create"));
    }

    // ---- 冪等 ----

    #[tokio::test]
    async fn second_run_reuses_token_and_does_not_restart() {
        let fake = FakeSystem::linux();
        let first = ok(&fake, &opts()).await;
        let token_writes =
            fake.with(|s| s.writes.iter().filter(|w| w.0.ends_with("token")).count());
        assert_eq!(token_writes, 1);
        fake.with(|s| s.commands.clear());

        let second = ok(&fake, &opts()).await;
        fake.with(|s| {
            assert_eq!(s.tokens_generated, 1, "トークンを作り直さない");
            let token_writes = s.writes.iter().filter(|w| w.0.ends_with("token")).count();
            assert_eq!(token_writes, 1, "トークンを書き直さない");
        });
        assert!(first.contains("TOKEN1") && second.contains("TOKEN1"));
        assert!(
            !fake.ran("systemctl restart"),
            "unit が同じなら再起動しない"
        );
        assert!(fake.ran("systemctl enable --now remoru.service"));
    }

    #[tokio::test]
    async fn second_run_with_changed_unit_restarts_service() {
        let fake = FakeSystem::linux();
        ok(&fake, &opts()).await;
        fake.with(|s| s.commands.clear());
        let o = InstallOptions {
            port: Some(5000),
            ..opts()
        };
        ok(&fake, &o).await;
        let cmds = fake.commands();
        assert!(
            position(&cmds, "systemctl daemon-reload")
                < position(&cmds, "systemctl restart remoru.service")
        );
    }

    #[tokio::test]
    async fn revoked_token_is_not_reissued() {
        let fake = FakeSystem::linux();
        fake.with(|s| {
            s.files.insert(
                PathBuf::from("/home/alice/.local/share/remoru/token"),
                String::new(),
            );
        });
        let out = ok(&fake, &opts()).await;
        fake.with(|s| assert_eq!(s.tokens_generated, 0));
        assert!(out.contains("token --reissue"));
        assert!(!out.contains("#t="), "失効中はトークン付きリンクを出さない");
    }

    // ---- DB・systemctl の失敗 ----

    #[tokio::test]
    async fn config_failure_is_fatal_when_service_is_not_running() {
        let fake = FakeSystem::linux();
        fake.with(|s| s.config_error = Some(ConfigError::Other("boom".into())));
        let e = err(&fake, &opts()).await;
        assert!(e.to_string().contains("boom"));
        assert!(!fake.ran("systemctl enable"));
    }

    #[tokio::test]
    async fn config_failure_while_service_is_running_warns_and_continues() {
        let fake = FakeSystem::linux();
        fake.with(|s| s.config_error = Some(ConfigError::Locked));
        fake.set_rule("systemctl is-active", Rule::Ok("active\n".into()));
        let out = ok(&fake, &opts()).await;
        assert!(out.contains("systemctl stop remoru"));
        assert!(fake.ran("systemctl enable --now"));
    }

    #[tokio::test]
    async fn systemctl_failure_aborts() {
        let fake = FakeSystem::linux();
        fake.set_rule("systemctl enable", Rule::Fail("denied".into()));
        let e = err(&fake, &opts()).await;
        assert!(matches!(e, InstallError::Other(_)));
        assert!(e.to_string().contains("systemctl enable"));
    }

    #[tokio::test]
    async fn token_never_appears_in_error_messages() {
        let fake = FakeSystem::linux();
        fake.set_rule("systemctl enable", Rule::Fail("denied".into()));
        let e = err(&fake, &opts()).await;
        assert!(!e.to_string().contains("TOKEN1"));
    }

    // ---- レビュー指摘の修正 ----

    #[tokio::test]
    async fn control_characters_in_values_are_rejected_before_any_change() {
        // 改行を含む --data-dir で unit に `User=root` を注入されない
        let o = InstallOptions {
            data_dir: Some("/home/alice/data\nUser=root\n#".into()),
            ..opts()
        };
        let fake = FakeSystem::linux();
        let e = err(&fake, &o).await;
        assert!(matches!(e, InstallError::Other(_)), "{e}");
        assert!(fake.nothing_changed());
        assert!(fake.file("/etc/systemd/system/remoru.service").is_none());

        let o = InstallOptions {
            repos_root: Some("/home/alice/r\rx".into()),
            ..opts()
        };
        let fake = FakeSystem::linux();
        err(&fake, &o).await;
        assert!(fake.nothing_changed());

        // 実行ファイルのパス
        let fake = FakeSystem::linux();
        fake.with(|s| s.exe = PathBuf::from("/opt/re\nmoru"));
        err(&fake, &opts()).await;
        assert!(fake.nothing_changed());
    }

    #[tokio::test]
    async fn login_path_with_control_characters_falls_back() {
        let fake = FakeSystem::linux();
        fake.set_rule(
            "sudo -u alice -i printenv PATH",
            Rule::Ok("/a:/b\x07\n".into()),
        );
        let out = ok(&fake, &opts()).await;
        let unit = fake.file("/etc/systemd/system/remoru.service").unwrap();
        assert!(unit.contains("PATH=/usr/sbin:/usr/bin"));
        assert!(out.contains("警告"));
    }

    #[tokio::test]
    async fn failed_restart_restores_previous_unit_so_rerun_applies_it() {
        let fake = FakeSystem::linux();
        ok(&fake, &opts()).await;
        let before = fake.file("/etc/systemd/system/remoru.service").unwrap();
        fake.with(|s| s.commands.clear());

        let o = InstallOptions {
            port: Some(5000),
            ..opts()
        };
        fake.set_rule("systemctl restart", Rule::Fail("busy".into()));
        err(&fake, &o).await;
        assert_eq!(
            fake.file("/etc/systemd/system/remoru.service").unwrap(),
            before,
            "反映に失敗したら旧 unit に戻す"
        );
        // 旧 unit を systemd に読み直させる
        let cmds = fake.commands();
        assert!(
            cmds.iter()
                .filter(|c| *c == "systemctl daemon-reload")
                .count()
                >= 2
        );

        // 直ったあとの再実行で restart まで進む
        fake.with(|s| {
            s.rules.remove(0);
            s.commands.clear();
        });
        ok(&fake, &o).await;
        assert!(fake.ran("systemctl restart remoru.service"));
        assert!(
            fake.file("/etc/systemd/system/remoru.service")
                .unwrap()
                .contains("REMORU_PORT=5000")
        );
    }

    #[tokio::test]
    async fn failed_daemon_reload_restores_previous_unit() {
        let fake = FakeSystem::linux();
        ok(&fake, &opts()).await;
        let before = fake.file("/etc/systemd/system/remoru.service").unwrap();
        let o = InstallOptions {
            port: Some(5000),
            ..opts()
        };
        fake.set_rule("systemctl daemon-reload", Rule::Fail("x".into()));
        err(&fake, &o).await;
        assert_eq!(
            fake.file("/etc/systemd/system/remoru.service").unwrap(),
            before
        );
    }

    #[tokio::test]
    async fn changing_repos_root_while_running_aborts_before_any_change() {
        let fake = FakeSystem::linux();
        fake.set_rule("systemctl is-active", Rule::Ok("active\n".into()));
        let o = InstallOptions {
            repos_root: Some("/srv/new-repos".into()),
            ..opts()
        };
        let e = err(&fake, &o).await;
        assert!(e.to_string().contains("systemctl stop remoru"));
        assert!(fake.nothing_changed());
    }

    #[tokio::test]
    async fn non_lock_config_error_while_running_aborts() {
        let fake = FakeSystem::linux();
        fake.with(|s| s.config_error = Some(ConfigError::Other("corrupt".into())));
        fake.set_rule("systemctl is-active", Rule::Ok("active\n".into()));
        let e = err(&fake, &opts()).await;
        assert!(e.to_string().contains("corrupt"));
        assert!(!fake.ran("systemctl enable"));
    }

    #[tokio::test]
    async fn wsl2_requires_pid1_systemd_even_if_run_systemd_exists() {
        let fake = FakeSystem::wsl2();
        fake.with(|s| {
            // /run/systemd/system は残っているが PID 1 は init
            s.existing.insert(PathBuf::from("/run/systemd/system"));
            s.files
                .insert(PathBuf::from("/proc/1/comm"), "init\n".into());
        });
        let e = err(&fake, &opts()).await;
        assert!(matches!(e, InstallError::Env(EnvProblem::Wsl2NoSystemd)));
        assert!(fake.nothing_changed());
    }
}
