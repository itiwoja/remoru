//! 実行者の権限で行う作業（docs/design/03_architecture.md「導入」）。
//!
//! データディレクトリ・リポジトリ置き場の作成、DB への設定、トークンの読み書きは、root ではなく
//! 実行者として動く `remoru host install-user-step`（隠しサブコマンド）で行う。実行者の権限なので、
//! リンクや差し替えで他人のファイルに触れることがなく、root が chown する場面も無い。

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::gateway::config::DB_FILE_NAME;
use crate::gateway::error::GatewayError;
use crate::gateway::token::load_or_create_token;
use crate::store::error::StoreError;
use crate::store::handle::StoreHandle;

/// root 側へ標準出力の 1 行（JSON）で返す結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserStepOutput {
    /// 表示するトークン。失効済み（空ファイル）なら `None`（作り直さない）
    pub token: Option<String>,
    /// DB に設定を書けたか。稼働中の serve が DB を開いているときは `false`
    pub config_saved: bool,
}

/// 導入の記録。DB がロックされていても読めるよう、成功したときの `repos_root` をここにも残す。
pub const RECORD_FILE: &str = "install.json";

#[derive(Serialize, Deserialize)]
struct InstallRecord {
    repos_root: String,
}

fn recorded_repos_root(data_dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(data_dir.join(RECORD_FILE)).ok()?;
    serde_json::from_str::<InstallRecord>(&raw)
        .ok()
        .map(|r| r.repos_root)
}

fn write_record(data_dir: &Path, repos_root: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let record = InstallRecord {
        repos_root: repos_root.to_string(),
    };
    let tmp = data_dir.join(format!(".{RECORD_FILE}.tmp"));
    let _ = std::fs::remove_file(&tmp);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(serde_json::to_string(&record)?.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&tmp, data_dir.join(RECORD_FILE))
}

/// 存在する部分のシンボリックリンクを（宙に浮いたものも）解決した絶対パス。
/// まだ無い部分はそのまま付ける。`..` も畳む。
fn resolve_real(path: &Path) -> std::io::Result<std::path::PathBuf> {
    use std::collections::VecDeque;
    use std::ffi::OsString;
    use std::path::{Component, PathBuf};

    if !path.is_absolute() {
        return Err(std::io::Error::other("絶対パスではありません"));
    }
    let push_components = |pending: &mut VecDeque<OsString>, p: &Path| {
        for c in p.components().rev() {
            match c {
                Component::Normal(n) => pending.push_front(n.to_os_string()),
                Component::ParentDir => pending.push_front("..".into()),
                _ => {}
            }
        }
    };
    let mut pending = VecDeque::new();
    push_components(&mut pending, path);
    let mut resolved = PathBuf::from("/");
    let mut hops = 0;
    while let Some(name) = pending.pop_front() {
        if name == ".." {
            resolved.pop();
            continue;
        }
        let next = resolved.join(&name);
        match std::fs::symlink_metadata(&next) {
            Ok(meta) if meta.file_type().is_symlink() => {
                hops += 1;
                if hops > 40 {
                    return Err(std::io::Error::other("シンボリックリンクが深すぎます"));
                }
                let target = std::fs::read_link(&next)?;
                if target.is_absolute() {
                    resolved = PathBuf::from("/");
                }
                push_components(&mut pending, &target);
            }
            _ => resolved = next,
        }
    }
    Ok(resolved)
}

/// データディレクトリ（0700）・リポジトリ置き場（0755）・DB（0600、`cfg/repos_root` と `cfg/install_done`）・
/// トークン（0600）を整える。2 回目以降も壊れず、既存のトークンは作り直さない。
/// 実行者として動くので普通の std::fs でよい（リンクを辿っても、実行者の権限を超えない）。
pub async fn run(
    data_dir: &Path,
    repos_root: &Path,
    service_running: bool,
) -> Result<UserStepOutput, String> {
    use std::os::unix::fs::PermissionsExt;

    let fail = |path: &Path, e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    // DB や記録に書く文字列が元のパスと食い違わないよう、UTF-8 でないパスは何もせず拒否する
    let (Some(_), Some(repos_str)) = (data_dir.to_str(), repos_root.to_str()) else {
        return Err("--data-dir と --repos-root は UTF-8 の文字だけで指定してください".to_string());
    };

    // 何かを作る・変える前に確かめる。リンクを解決した実体で見る（~/windows → /mnt/c や
    // repos → data のリンクで、/mnt の禁止や重なりの検査をすり抜けさせない）
    let real_data = resolve_real(data_dir).map_err(|e| fail(data_dir, &e))?;
    let real_repos = resolve_real(repos_root).map_err(|e| fail(repos_root, &e))?;
    for (flag, given, real) in [
        ("--data-dir", data_dir, &real_data),
        ("--repos-root", repos_root, &real_repos),
    ] {
        if real.starts_with("/mnt") {
            return Err(format!(
                "{flag}（{}）の実体が /mnt 配下（{}）です。WSL2 の ext4 上を指定してください",
                given.display(),
                real.display()
            ));
        }
    }
    if real_data.starts_with(&real_repos) || real_repos.starts_with(&real_data) {
        return Err(format!(
            "--data-dir（{}）と --repos-root（{}）の実体が同じ場所か入れ子です（{} と {}）",
            data_dir.display(),
            repos_root.display(),
            real_data.display(),
            real_repos.display()
        ));
    }
    // 稼働中のサービスは DB を開いているので repos_root を変えられない。前回の導入の記録と同じなら通す
    if service_running && recorded_repos_root(data_dir).as_deref() != Some(repos_str) {
        return Err(
            "サービスが稼働中のため --repos-root を変えられません（DB を serve が開いています）。`sudo systemctl stop remoru` してからやり直してください".to_string(),
        );
    }
    // 途中の親は通常の権限で作り、データディレクトリ自体は load_or_create_token が 0700 で作る・直す
    if let Some(parent) = data_dir.parent() {
        std::fs::create_dir_all(parent).map_err(|e| fail(parent, &e))?;
    }
    let token = match load_or_create_token(data_dir) {
        Ok(token) => Some(token.as_str().to_string()),
        // 空ファイル（token --revoke 済み）。作り直さず、再発行を案内させる
        Err(GatewayError::InvalidTokenFile { .. }) => None,
        Err(err) => return Err(err.to_string()),
    };

    std::fs::create_dir_all(repos_root).map_err(|e| fail(repos_root, &e))?;
    std::fs::set_permissions(repos_root, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| fail(repos_root, &e))?;

    let db = data_dir.join(DB_FILE_NAME);
    let config_saved = match StoreHandle::open(&db).await {
        Ok(store) => {
            let mut config = store.load_host_config().await.map_err(|e| e.to_string())?;
            config.repos_root = Some(repos_str.to_string());
            config.install_done = true;
            store
                .save_host_config(config)
                .await
                .map_err(|e| e.to_string())?;
            true
        }
        // 稼働中の serve が DB を開いている
        Err(StoreError::Database(redb::DatabaseError::DatabaseAlreadyOpen)) => false,
        Err(err) => return Err(fail(&db, &err)),
    };
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| fail(&db, &e))?;
    if config_saved {
        write_record(data_dir, repos_str).map_err(|e| fail(&data_dir.join(RECORD_FILE), &e))?;
    }
    Ok(UserStepOutput {
        token,
        config_saved,
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use tempfile::TempDir;

    use super::*;
    use crate::store::handle::StoreHandle;

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o7777
    }

    #[tokio::test]
    async fn creates_dirs_db_and_token_with_private_modes() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join(".local/share/remoru");
        let repos = tmp.path().join("remoru/repos");
        let out = run(&data, &repos, false).await.unwrap();
        assert!(out.config_saved);
        let token = out.token.expect("トークンを発行する");
        assert_eq!(
            std::fs::read_to_string(data.join("token")).unwrap().trim(),
            token
        );
        assert_eq!(mode(&data), 0o700);
        assert_eq!(mode(&data.join("token")), 0o600);
        assert_eq!(mode(&data.join("remoru.redb")), 0o600);
        assert_eq!(mode(&repos), 0o755);
        // 途中の親は 0700 にしない
        assert_eq!(mode(&tmp.path().join(".local/share")), 0o755);
    }

    #[tokio::test]
    async fn writes_repos_root_and_install_done_to_db() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("d");
        let repos = tmp.path().join("r");
        run(&data, &repos, false).await.unwrap();
        let store = loop {
            if let Ok(s) = StoreHandle::open(data.join("remoru.redb")).await {
                break s;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        let cfg = store.load_host_config().await.unwrap();
        assert_eq!(cfg.repos_root.as_deref(), repos.to_str());
        assert!(cfg.install_done);
    }

    #[tokio::test]
    async fn rerun_reuses_token_and_fixes_modes() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("d");
        let repos = tmp.path().join("r");
        let first = run(&data, &repos, false).await.unwrap();
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&repos, std::fs::Permissions::from_mode(0o700)).unwrap();
        let second = loop {
            match run(&data, &repos, false).await {
                Ok(o) if o.config_saved => break o,
                _ => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
            }
        };
        assert_eq!(first.token, second.token, "トークンを作り直さない");
        assert_eq!(mode(&data), 0o700);
        assert_eq!(mode(&repos), 0o755);
    }

    #[tokio::test]
    async fn revoked_token_is_not_reissued() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("d");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("token"), "").unwrap();
        let out = run(&data, &tmp.path().join("r"), false).await.unwrap();
        assert_eq!(out.token, None);
        assert_eq!(std::fs::read_to_string(data.join("token")).unwrap(), "");
    }

    #[tokio::test]
    async fn db_opened_by_running_serve_is_reported_not_failed() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("d");
        std::fs::create_dir_all(&data).unwrap();
        let _held = StoreHandle::open(data.join("remoru.redb")).await.unwrap();
        let out = run(&data, &tmp.path().join("r"), false).await.unwrap();
        assert!(!out.config_saved);
        assert!(out.token.is_some());
    }

    #[tokio::test]
    async fn other_db_errors_fail() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("d");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir(data.join("remoru.redb")).unwrap(); // DB の位置がディレクトリ
        assert!(run(&data, &tmp.path().join("r"), false).await.is_err());
    }

    use std::os::unix::fs::symlink;

    #[tokio::test]
    async fn repos_root_link_into_data_dir_is_rejected_before_any_change() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("data");
        let alias = tmp.path().join("alias");
        symlink(&data, &alias).unwrap(); // まだ無い data へのリンク
        assert!(run(&data, &alias, false).await.is_err(), "同一");
        assert!(!data.exists(), "作成前に拒否する");

        let nested = tmp.path().join("nested");
        symlink(data.join("sub"), &nested).unwrap();
        assert!(run(&data, &nested, false).await.is_err(), "入れ子");
        assert!(!data.exists());

        // 逆向き：data 側がリンクで repos の中に入る
        let repos = tmp.path().join("repos");
        let data_link = tmp.path().join("data-link");
        symlink(repos.join("d"), &data_link).unwrap();
        assert!(run(&data_link, &repos, false).await.is_err());
        assert!(!repos.exists());
    }

    #[tokio::test]
    async fn paths_that_resolve_under_mnt_are_rejected_before_any_change() {
        let tmp = TempDir::new().unwrap();
        let windows = tmp.path().join("windows");
        symlink("/mnt/c", &windows).unwrap();
        let data = tmp.path().join("data");
        let e = run(&data, &windows.join("repos"), false).await.unwrap_err();
        assert!(e.contains("/mnt"), "{e}");
        assert!(!data.exists(), "作成前に拒否する");
        let repos = tmp.path().join("repos");
        assert!(run(&windows.join("data"), &repos, false).await.is_err());
        assert!(!repos.exists());
        // 相対リンクや .. を経由しても同じ
        let sneaky = tmp.path().join("sneaky");
        symlink("../../../mnt/c", &sneaky).unwrap();
        assert!(run(&data, &sneaky, false).await.is_err());
        assert!(!data.exists());
    }

    #[tokio::test]
    async fn install_record_is_written_0600_and_gates_changes_while_running() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("d");
        let repos = tmp.path().join("r");
        run(&data, &repos, false).await.unwrap();
        let record = data.join("install.json");
        assert_eq!(mode(&record), 0o600);
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
        assert_eq!(v["repos_root"], repos.to_str().unwrap());

        // 稼働中でも、同じ --repos-root の再実行は通る（冪等）。DB が開かれていても読める
        let _held = loop {
            if let Ok(s) = StoreHandle::open(data.join("remoru.redb")).await {
                break s;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        let out = run(&data, &repos, true).await.unwrap();
        assert!(!out.config_saved);

        // 違う値は、何も作らずに拒否する
        let other = tmp.path().join("other");
        let e = run(&data, &other, true).await.unwrap_err();
        assert!(e.contains("systemctl stop remoru"), "{e}");
        assert!(!other.exists());
    }

    #[tokio::test]
    async fn running_without_install_record_rejects_changes() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("d");
        std::fs::create_dir_all(&data).unwrap(); // 古い導入（install.json なし）
        let repos = tmp.path().join("r");
        let e = run(&data, &repos, true).await.unwrap_err();
        assert!(e.contains("systemctl stop remoru"));
        assert!(!repos.exists());
    }

    #[tokio::test]
    async fn non_utf8_paths_are_rejected_before_any_change() {
        use std::os::unix::ffi::OsStringExt;
        let tmp = TempDir::new().unwrap();
        let mut raw = tmp.path().join("bad").into_os_string().into_vec();
        raw.push(0xff);
        let bad = std::path::PathBuf::from(std::ffi::OsString::from_vec(raw));
        let good = tmp.path().join("good");
        assert!(run(&good, &bad, false).await.is_err());
        assert!(!good.exists());
        assert!(run(&bad, &good, false).await.is_err());
        assert!(!good.exists());
    }

    #[test]
    fn output_is_one_json_line() {
        let out = UserStepOutput {
            token: Some("t".into()),
            config_saved: true,
        };
        let line = serde_json::to_string(&out).unwrap();
        assert!(!line.contains('\n'));
        assert_eq!(serde_json::from_str::<UserStepOutput>(&line).unwrap(), out);
    }
}
