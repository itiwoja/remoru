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

/// データディレクトリ（0700）・リポジトリ置き場（0755）・DB（0600、`cfg/repos_root` と `cfg/install_done`）・
/// トークン（0600）を整える。2 回目以降も壊れず、既存のトークンは作り直さない。
/// 実行者として動くので普通の std::fs でよい（リンクを辿っても、実行者の権限を超えない）。
pub async fn run(data_dir: &Path, repos_root: &Path) -> Result<UserStepOutput, String> {
    use std::os::unix::fs::PermissionsExt;

    let fail = |path: &Path, e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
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
            config.repos_root = Some(repos_root.to_string_lossy().into_owned());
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
        let out = run(&data, &repos).await.unwrap();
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
        run(&data, &repos).await.unwrap();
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
        let first = run(&data, &repos).await.unwrap();
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&repos, std::fs::Permissions::from_mode(0o700)).unwrap();
        let second = loop {
            match run(&data, &repos).await {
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
        let out = run(&data, &tmp.path().join("r")).await.unwrap();
        assert_eq!(out.token, None);
        assert_eq!(std::fs::read_to_string(data.join("token")).unwrap(), "");
    }

    #[tokio::test]
    async fn db_opened_by_running_serve_is_reported_not_failed() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("d");
        std::fs::create_dir_all(&data).unwrap();
        let _held = StoreHandle::open(data.join("remoru.redb")).await.unwrap();
        let out = run(&data, &tmp.path().join("r")).await.unwrap();
        assert!(!out.config_saved);
        assert!(out.token.is_some());
    }

    #[tokio::test]
    async fn other_db_errors_fail() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("d");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir(data.join("remoru.redb")).unwrap(); // DB の位置がディレクトリ
        assert!(run(&data, &tmp.path().join("r")).await.is_err());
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
