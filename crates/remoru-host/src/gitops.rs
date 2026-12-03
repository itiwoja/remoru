//! リポジトリとワークツリーの操作（git CLI 子プロセス呼び出し）。
//!
//! 仕様は docs/design/05_api.md「リポジトリ・ワークツリー」・
//! docs/design/01_requirements.md「リポジトリ登録・削除」「ワークツリー」・
//! docs/design/04_data.md「キー」「削除」。
//!
//! - git は CLI 子プロセスで起動し、ホストのユーザーの認証（`~/.ssh`・`gh` 等）をそのまま使う。
//!   `GIT_*` の認証系環境変数の上書きや `-c credential.helper=` による無効化は行わない。
//! - パスの結合にユーザー入力をそのまま使わず、`repo_id` / `session_id`（ULID）を使う。

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use remoru_protocol::repo::{
    ClonePhase, RepoAdd, RepoAddResponse, RepoChanged, RepoCloneProgress, RepoDelete, RepoInfo,
    RepoListResponse, RepoSetHarness, RepoStatus, TreeCreate, TreeDelete, TreeList,
    TreeListResponse, WorktreeInfo,
};
use remoru_protocol::{
    CloneFailedDetails, Envelope, ErrorBody, ErrorCode, ErrorDetails, SessionExistsDetails,
};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::id::new_ulid;
use crate::session::{DispatchContext, MessageHandler};
use crate::store::error::StoreError;
use crate::store::handle::StoreHandle;
use crate::store::model::RepoRecord;

/// clone 失敗時に stderr から保持する最大行数。
const MAX_STDERR_LINES: usize = 64;

/// clone の stderr で改行が来るまで溜める未処理バイトの上限。超過分は捨てる。
const MAX_CLONE_STDERR_PENDING: usize = 64 * 1024;

/// git コマンドの stdout / stderr をそれぞれ保持する上限。超過分は読み捨てる。
const MAX_GIT_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

/// `git clone` の既定タイムアウト（接続・認証ハング防止）。
pub(crate) const DEFAULT_CLONE_TIMEOUT: Duration = Duration::from_secs(600);

/// ワークツリー操作・参照確認など通常の git コマンドの既定タイムアウト。
pub(crate) const DEFAULT_GIT_OP_TIMEOUT: Duration = Duration::from_secs(60);

/// 削除の前に、対象セッションの実行（シェル・AI）が中断されて終わるのを待つ上限。
/// 超えたら warn を出して削除を続ける。
pub(crate) const RUN_ABORT_WAIT_TIMEOUT: Duration = Duration::from_secs(10);

/// `repo.*` / `tree.*` を扱うハンドラ。
pub struct GitOps {
    store: StoreHandle,
    repos_root_override: Option<PathBuf>,
    git_bin: PathBuf,
    clone_timeout: Duration,
    git_op_timeout: Duration,
    cloning_repos: Arc<Mutex<HashSet<String>>>,
    /// ローカルパスの clone を許すか（テストビルドでだけ `true`）。
    allow_local_urls: bool,
}

impl GitOps {
    pub fn new(store: StoreHandle) -> Self {
        Self {
            store,
            repos_root_override: None,
            git_bin: PathBuf::from("git"),
            clone_timeout: DEFAULT_CLONE_TIMEOUT,
            git_op_timeout: DEFAULT_GIT_OP_TIMEOUT,
            cloning_repos: Arc::new(Mutex::new(HashSet::new())),
            allow_local_urls: cfg!(test),
        }
    }

    /// リポジトリ保存先の既定値を差し替えて生成する（テスト用）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_repos_root(store: StoreHandle, repos_root: PathBuf) -> Self {
        Self {
            store,
            repos_root_override: Some(repos_root),
            git_bin: PathBuf::from("git"),
            clone_timeout: DEFAULT_CLONE_TIMEOUT,
            git_op_timeout: DEFAULT_GIT_OP_TIMEOUT,
            cloning_repos: Arc::new(Mutex::new(HashSet::new())),
            allow_local_urls: cfg!(test),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_allow_local_urls(mut self, allow: bool) -> Self {
        self.allow_local_urls = allow;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_git_bin(mut self, git_bin: PathBuf) -> Self {
        self.git_bin = git_bin;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_timeouts(
        mut self,
        clone_timeout: Duration,
        git_op_timeout: Duration,
    ) -> Self {
        self.clone_timeout = clone_timeout;
        self.git_op_timeout = git_op_timeout;
        self
    }

    /// 起動時修復: 前回起動中に中断された `cloning` 状態のリポジトリを検出し、
    /// そのリポジトリが所有する途中実体を削除して `failed` に変更する。
    pub async fn recover_interrupted_clones(&self) -> Result<usize, StoreError> {
        let entries = self.store.list_repos().await?;
        let repos_root = self.resolve_repos_root().await.ok();
        let mut recovered = 0usize;

        for entry in entries {
            if entry.record.clone_state != RepoStatus::Cloning {
                continue;
            }
            match repos_root.as_deref() {
                Some(root) => match owned_repo_cleanup_target(
                    root,
                    &entry.repo_id,
                    Path::new(&entry.record.path),
                ) {
                    Ok(Some(target_dir)) => {
                        if let Err(err) = remove_dir_checked(&target_dir).await {
                            tracing::warn!(
                                repo_id = %entry.repo_id,
                                path = %target_dir.display(),
                                error = %err,
                                "中断された clone の途中ディレクトリ削除に失敗しました"
                            );
                        }
                    }
                    Ok(None) => {}
                    Err(msg) => {
                        tracing::warn!(repo_id = %entry.repo_id, error = %msg, "中断された clone の途中ディレクトリを削除しません");
                    }
                },
                None => {
                    tracing::warn!(
                        repo_id = %entry.repo_id,
                        "保存先が決まらないため中断された clone の途中ディレクトリを削除しません"
                    );
                }
            }

            match self
                .store
                .update_repo_clone_state(entry.repo_id.clone(), RepoStatus::Failed)
                .await
            {
                Ok(_) => {
                    recovered += 1;
                }
                Err(StoreError::NotFound(_)) => {}
                Err(err) => return Err(err),
            }
        }

        Ok(recovered)
    }

    fn is_cloning(&self, repo_id: &str) -> bool {
        let guard = self
            .cloning_repos
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.contains(repo_id)
    }

    fn mark_cloning(&self, repo_id: &str) {
        let mut guard = self
            .cloning_repos
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(repo_id.to_string());
    }

    /// `cfg/repos_root` → テスト用上書き → `~/remoru/repos` の順で保存先を決める。
    async fn resolve_repos_root(&self) -> Result<PathBuf, String> {
        let cfg = self
            .store
            .load_host_config()
            .await
            .map_err(|e| format!("ホスト設定の読み込みに失敗しました: {e}"))?;
        if let Some(root) = cfg.repos_root.filter(|s| !s.trim().is_empty()) {
            return Ok(PathBuf::from(root));
        }
        if let Some(override_root) = &self.repos_root_override {
            return Ok(override_root.clone());
        }
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .ok_or_else(|| "HOME 環境変数が設定されていません".to_string())?;
        Ok(PathBuf::from(home).join("remoru").join("repos"))
    }

    async fn build_repo_infos(&self) -> Result<Vec<RepoInfo>, StoreError> {
        let entries = self.store.list_repos().await?;
        let mut repos = Vec::with_capacity(entries.len());
        for entry in entries {
            let default_branch = if entry.record.clone_state == RepoStatus::Ready {
                detect_default_branch(
                    &self.git_bin,
                    Path::new(&entry.record.path),
                    self.git_op_timeout,
                )
                .await
            } else {
                String::new()
            };
            repos.push(RepoInfo {
                repo_id: entry.repo_id,
                name: entry.record.name,
                default_branch,
                harness: entry.record.default_harness,
                status: entry.record.clone_state,
            });
        }
        Ok(repos)
    }

    async fn emit_repo_changed(&self, ctx: &DispatchContext) {
        emit_repo_changed_with(&self.store, &self.git_bin, self.git_op_timeout, ctx).await;
    }

    async fn handle_repo_list(&self, ctx: &DispatchContext, req: &Envelope) {
        match self.build_repo_infos().await {
            Ok(repos) => {
                let data = serde_json::to_value(RepoListResponse { repos })
                    .unwrap_or(serde_json::Value::Null);
                ctx.reply_ok(req, data).await;
            }
            Err(err) => {
                ctx.reply_error(req, ErrorCode::Internal, err.to_string(), None)
                    .await;
            }
        }
    }

    async fn handle_repo_add(&self, ctx: &DispatchContext, req: &Envelope) {
        let payload: RepoAdd = match serde_json::from_value(req.data.clone()) {
            Ok(v) => v,
            Err(err) => {
                ctx.reply_error(
                    req,
                    ErrorCode::InvalidParam,
                    format!("repo.add のパラメータが不正です: {err}"),
                    None,
                )
                .await;
                return;
            }
        };

        let url = payload.url.trim().to_string();
        if !validate_repo_url(&url, self.allow_local_urls) {
            ctx.reply_error(
                req,
                ErrorCode::InvalidParam,
                "リポジトリの URL が不正です",
                None,
            )
            .await;
            return;
        }
        let Some(name) = extract_repo_name(&url) else {
            ctx.reply_error(
                req,
                ErrorCode::InvalidParam,
                "URL からリポジトリ名を取得できません",
                None,
            )
            .await;
            return;
        };

        let repos_root = match self.resolve_repos_root().await {
            Ok(p) => p,
            Err(msg) => {
                ctx.reply_error(req, ErrorCode::Internal, msg, None).await;
                return;
            }
        };

        let repo_id = new_ulid();
        // パスには ULID のみを用い、ユーザー入力（URL・リポジトリ名）を直接結合しない
        let repo_dir = repos_root.join(&repo_id);
        let main_path = repo_dir.join("main");
        let main_path_str = main_path.to_string_lossy().into_owned();

        let record = RepoRecord {
            name,
            remote_url: url.clone(),
            path: main_path_str,
            default_harness: payload.harness,
            clone_state: RepoStatus::Cloning,
            created_at: now_epoch_ms(),
        };

        self.mark_cloning(&repo_id);
        if let Err(err) = self.store.put_repo(repo_id.clone(), record).await {
            remove_cloning_mark(&self.cloning_repos, &repo_id);
            ctx.reply_error(req, ErrorCode::Internal, err.to_string(), None)
                .await;
            return;
        }

        let resp_data = serde_json::to_value(RepoAddResponse {
            repo_id: repo_id.clone(),
            status: RepoStatus::Cloning,
        })
        .unwrap_or(serde_json::Value::Null);
        ctx.reply_ok(req, resp_data).await;

        self.emit_repo_changed(ctx).await;

        let store = self.store.clone();
        let ctx_bg = ctx.clone();
        let git_bin = self.git_bin.clone();
        let clone_timeout = self.clone_timeout;
        let git_op_timeout = self.git_op_timeout;
        let cloning_repos = Arc::clone(&self.cloning_repos);

        tokio::spawn(async move {
            run_clone_task(
                store,
                ctx_bg,
                git_bin,
                clone_timeout,
                git_op_timeout,
                cloning_repos,
                repo_id,
                url,
                repo_dir,
                main_path,
            )
            .await;
        });
    }

    async fn handle_repo_set_harness(&self, ctx: &DispatchContext, req: &Envelope) {
        let payload: RepoSetHarness = match serde_json::from_value(req.data.clone()) {
            Ok(v) => v,
            Err(err) => {
                ctx.reply_error(
                    req,
                    ErrorCode::InvalidParam,
                    format!("repo.setHarness のパラメータが不正です: {err}"),
                    None,
                )
                .await;
                return;
            }
        };

        if !is_valid_id(&payload.repo_id) {
            ctx.reply_error(req, ErrorCode::InvalidParam, "repoId が不正です", None)
                .await;
            return;
        }

        match self
            .store
            .update_repo_default_harness(payload.repo_id, payload.harness)
            .await
        {
            Ok(_) => {}
            Err(StoreError::NotFound(_)) => {
                ctx.reply_error(req, ErrorCode::NotFound, "リポジトリが見つかりません", None)
                    .await;
                return;
            }
            Err(err) => {
                ctx.reply_error(req, ErrorCode::Internal, err.to_string(), None)
                    .await;
                return;
            }
        }

        ctx.reply_empty(req).await;
        self.emit_repo_changed(ctx).await;
    }

    async fn handle_repo_delete(&self, ctx: &DispatchContext, req: &Envelope) {
        let payload: RepoDelete = match serde_json::from_value(req.data.clone()) {
            Ok(v) => v,
            Err(err) => {
                ctx.reply_error(
                    req,
                    ErrorCode::InvalidParam,
                    format!("repo.delete のパラメータが不正です: {err}"),
                    None,
                )
                .await;
                return;
            }
        };

        if !is_valid_id(&payload.repo_id) {
            ctx.reply_error(req, ErrorCode::InvalidParam, "repoId が不正です", None)
                .await;
            return;
        }

        if self.is_cloning(&payload.repo_id) {
            ctx.reply_error(
                req,
                ErrorCode::InvalidParam,
                "clone 中のリポジトリは削除できません",
                None,
            )
            .await;
            return;
        }

        let record = match self.store.get_repo(payload.repo_id.clone()).await {
            Ok(Some(rec)) => rec,
            Ok(None) => {
                ctx.reply_error(req, ErrorCode::NotFound, "リポジトリが見つかりません", None)
                    .await;
                return;
            }
            Err(err) => {
                ctx.reply_error(req, ErrorCode::Internal, err.to_string(), None)
                    .await;
                return;
            }
        };

        if record.clone_state == RepoStatus::Cloning || self.is_cloning(&payload.repo_id) {
            ctx.reply_error(
                req,
                ErrorCode::InvalidParam,
                "clone 中のリポジトリは削除できません",
                None,
            )
            .await;
            return;
        }

        let worktrees = match self.store.list_worktrees(payload.repo_id.clone()).await {
            Ok(v) => v,
            Err(err) => {
                ctx.reply_error(req, ErrorCode::Internal, err.to_string(), None)
                    .await;
                return;
            }
        };

        let repos_root = match self.resolve_repos_root().await {
            Ok(p) => p,
            Err(msg) => {
                ctx.reply_error(req, ErrorCode::Internal, msg, None).await;
                return;
            }
        };

        // 削除対象はすべて <repos_root>/<repo_id> 配下に限る。外れたものが 1 つでもあれば何も消さずエラー。
        let mut wt_targets = Vec::new();
        for wt in &worktrees {
            if wt.record.path == record.path {
                continue;
            }
            match checked_delete_target(&repos_root, &payload.repo_id, Path::new(&wt.record.path)) {
                Ok(Some(p)) => wt_targets.push(p),
                Ok(None) => {}
                Err(msg) => {
                    ctx.reply_error(req, ErrorCode::Internal, msg, None).await;
                    return;
                }
            }
        }
        let repo_target =
            match owned_repo_cleanup_target(&repos_root, &payload.repo_id, Path::new(&record.path))
            {
                Ok(t) => t,
                Err(msg) => {
                    ctx.reply_error(req, ErrorCode::Internal, msg, None).await;
                    return;
                }
            };

        // 配下の全セッションで動いている実行（シェル・AI）を中断し、終わりを待ってから消す
        let session_ids: Vec<String> = worktrees
            .iter()
            .map(|wt| wt.record.session_id.clone())
            .collect();
        let _ = ctx
            .abort_runs_and_wait(&session_ids, RUN_ABORT_WAIT_TIMEOUT)
            .await;

        // 実体を先に削除し、成功した場合だけ DB から削除する（失敗時は DB の参照を保持してエラー応答）
        let repo_container = repos_root.join(&payload.repo_id);
        let main_expected = repo_container.join("main");
        if Path::new(&record.path) == main_expected {
            for p in &wt_targets {
                if !p.starts_with(&repo_container)
                    && let Err(err) = remove_dir_checked(p).await
                {
                    ctx.reply_error(
                        req,
                        ErrorCode::Internal,
                        format!("ワークツリーディレクトリの削除に失敗しました: {err}"),
                        None,
                    )
                    .await;
                    return;
                }
            }
            if let Err(err) = remove_dir_checked(&repo_container).await {
                ctx.reply_error(
                    req,
                    ErrorCode::Internal,
                    format!("リポジトリディレクトリの削除に失敗しました: {err}"),
                    None,
                )
                .await;
                return;
            }
        } else {
            for p in &wt_targets {
                if let Err(err) = remove_dir_checked(p).await {
                    ctx.reply_error(
                        req,
                        ErrorCode::Internal,
                        format!("ワークツリーディレクトリの削除に失敗しました: {err}"),
                        None,
                    )
                    .await;
                    return;
                }
            }
            if let Some(target_dir) = repo_target
                && let Err(err) = remove_dir_checked(&target_dir).await
            {
                ctx.reply_error(
                    req,
                    ErrorCode::Internal,
                    format!("リポジトリディレクトリの削除に失敗しました: {err}"),
                    None,
                )
                .await;
                return;
            }
        }

        if let Err(err) = self.store.delete_repo(payload.repo_id).await {
            ctx.reply_error(req, ErrorCode::Internal, err.to_string(), None)
                .await;
            return;
        }

        ctx.reply_empty(req).await;
        self.emit_repo_changed(ctx).await;
    }

    async fn handle_tree_list(&self, ctx: &DispatchContext, req: &Envelope) {
        let payload: TreeList = match serde_json::from_value(req.data.clone()) {
            Ok(v) => v,
            Err(err) => {
                ctx.reply_error(
                    req,
                    ErrorCode::InvalidParam,
                    format!("tree.list のパラメータが不正です: {err}"),
                    None,
                )
                .await;
                return;
            }
        };

        if !is_valid_id(&payload.repo_id) {
            ctx.reply_error(req, ErrorCode::InvalidParam, "repoId が不正です", None)
                .await;
            return;
        }

        let repo = match self.store.get_repo(payload.repo_id.clone()).await {
            Ok(Some(r)) => r,
            Ok(None) => {
                ctx.reply_error(req, ErrorCode::NotFound, "リポジトリが見つかりません", None)
                    .await;
                return;
            }
            Err(err) => {
                ctx.reply_error(req, ErrorCode::Internal, err.to_string(), None)
                    .await;
                return;
            }
        };

        let entries = match self.store.list_worktrees(payload.repo_id).await {
            Ok(v) => v,
            Err(err) => {
                ctx.reply_error(req, ErrorCode::Internal, err.to_string(), None)
                    .await;
                return;
            }
        };

        let mut main_entry: Option<WorktreeInfo> = None;
        let mut linked = Vec::new();
        for entry in entries {
            let is_main = entry.record.path == repo.path;
            let info = WorktreeInfo {
                branch: entry.branch,
                is_main,
                session_id: if entry.record.session_id.is_empty() {
                    None
                } else {
                    Some(entry.record.session_id)
                },
            };
            if is_main {
                main_entry = Some(info);
            } else {
                linked.push(info);
            }
        }

        let mut worktrees = Vec::with_capacity(linked.len() + 1);
        if let Some(main) = main_entry {
            worktrees.push(main);
        } else if repo.clone_state == RepoStatus::Ready {
            let branch =
                detect_default_branch(&self.git_bin, Path::new(&repo.path), self.git_op_timeout)
                    .await;
            if !branch.is_empty() {
                worktrees.push(WorktreeInfo {
                    branch,
                    is_main: true,
                    session_id: None,
                });
            }
        }
        worktrees.extend(linked);

        let data =
            serde_json::to_value(TreeListResponse { worktrees }).unwrap_or(serde_json::Value::Null);
        ctx.reply_ok(req, data).await;
    }

    async fn handle_tree_create(&self, ctx: &DispatchContext, req: &Envelope) {
        let payload: TreeCreate = match serde_json::from_value(req.data.clone()) {
            Ok(v) => v,
            Err(err) => {
                ctx.reply_error(
                    req,
                    ErrorCode::InvalidParam,
                    format!("tree.create のパラメータが不正です: {err}"),
                    None,
                )
                .await;
                return;
            }
        };

        if !is_valid_id(&payload.repo_id) {
            ctx.reply_error(req, ErrorCode::InvalidParam, "repoId が不正です", None)
                .await;
            return;
        }
        if !validate_branch_name(&payload.branch) {
            ctx.reply_error(req, ErrorCode::InvalidParam, "ブランチ名が不正です", None)
                .await;
            return;
        }
        let base_branch = payload.base_branch.trim();
        if !base_branch.is_empty() && !validate_branch_name(base_branch) {
            ctx.reply_error(
                req,
                ErrorCode::InvalidParam,
                "基点ブランチ名が不正です",
                None,
            )
            .await;
            return;
        }

        let repo = match self.store.get_repo(payload.repo_id.clone()).await {
            Ok(Some(r)) => r,
            Ok(None) => {
                ctx.reply_error(req, ErrorCode::NotFound, "リポジトリが見つかりません", None)
                    .await;
                return;
            }
            Err(err) => {
                ctx.reply_error(req, ErrorCode::Internal, err.to_string(), None)
                    .await;
                return;
            }
        };

        if repo.clone_state != RepoStatus::Ready {
            ctx.reply_error(
                req,
                ErrorCode::InvalidParam,
                "リポジトリの clone が完了していません",
                None,
            )
            .await;
            return;
        }

        // 同じブランチのワークツリーが既にあれば SESSION_EXISTS を返し、作り直さない
        match self
            .store
            .get_worktree(payload.repo_id.clone(), payload.branch.clone())
            .await
        {
            Ok(Some(existing)) => {
                ctx.reply_error(
                    req,
                    ErrorCode::SessionExists,
                    "同じブランチのワークツリーが既に存在します",
                    Some(ErrorDetails::SessionExists(SessionExistsDetails {
                        session_id: existing.session_id,
                    })),
                )
                .await;
                return;
            }
            Ok(None) => {}
            Err(err) => {
                ctx.reply_error(req, ErrorCode::Internal, err.to_string(), None)
                    .await;
                return;
            }
        }

        let repos_root = match self.resolve_repos_root().await {
            Ok(p) => p,
            Err(msg) => {
                ctx.reply_error(req, ErrorCode::Internal, msg, None).await;
                return;
            }
        };

        let session_id = new_ulid();
        // パスには repo_id・session_id（ULID）のみを使い、ブランチ名を結合しない
        let worktrees_dir = repos_root.join(&payload.repo_id).join("worktrees");
        if let Err(err) = tokio::fs::create_dir_all(&worktrees_dir).await {
            ctx.reply_error(
                req,
                ErrorCode::Internal,
                format!("ワークツリー用ディレクトリの作成に失敗しました: {err}"),
                None,
            )
            .await;
            return;
        }
        let wt_path = worktrees_dir.join(&session_id);
        let wt_path_str = wt_path.to_string_lossy().into_owned();
        let main_path = Path::new(&repo.path);

        if let Err((code, msg)) = add_git_worktree(
            &self.git_bin,
            main_path,
            &wt_path,
            &payload.branch,
            base_branch,
            self.git_op_timeout,
        )
        .await
        {
            if let Err(err) = remove_dir_checked(&wt_path).await {
                tracing::warn!(
                    path = %wt_path.display(),
                    error = %err,
                    "失敗したワークツリーの片付けに失敗しました"
                );
            }
            ctx.reply_error(req, code, msg, None).await;
            return;
        }

        match self
            .store
            .create_worktree_with_session(
                payload.repo_id.clone(),
                payload.branch.clone(),
                session_id.clone(),
                wt_path_str,
                now_epoch_ms(),
            )
            .await
        {
            Ok(_) => {
                let info = WorktreeInfo {
                    branch: payload.branch,
                    is_main: false,
                    session_id: Some(session_id),
                };
                let data = serde_json::to_value(info).unwrap_or(serde_json::Value::Null);
                ctx.reply_ok(req, data).await;
            }
            Err(StoreError::WorktreeAlreadyExists {
                existing_session_id,
                ..
            }) => {
                // 同時リクエストで競合した場合は作成した実体を片付けて既存セッションを返す
                if let Err(err) =
                    remove_git_worktree(&self.git_bin, main_path, &wt_path, self.git_op_timeout)
                        .await
                {
                    tracing::warn!(
                        path = %wt_path.display(),
                        error = %err,
                        "競合時に作成したワークツリーの片付けに失敗しました"
                    );
                }
                ctx.reply_error(
                    req,
                    ErrorCode::SessionExists,
                    "同じブランチのワークツリーが既に存在します",
                    Some(ErrorDetails::SessionExists(SessionExistsDetails {
                        session_id: existing_session_id,
                    })),
                )
                .await;
            }
            Err(err) => {
                if let Err(cleanup_err) =
                    remove_git_worktree(&self.git_bin, main_path, &wt_path, self.git_op_timeout)
                        .await
                {
                    tracing::warn!(
                        path = %wt_path.display(),
                        error = %cleanup_err,
                        "DB 保存失敗時のワークツリー片付けに失敗しました"
                    );
                }
                ctx.reply_error(req, ErrorCode::Internal, err.to_string(), None)
                    .await;
            }
        }
    }

    async fn handle_tree_delete(&self, ctx: &DispatchContext, req: &Envelope) {
        let payload: TreeDelete = match serde_json::from_value(req.data.clone()) {
            Ok(v) => v,
            Err(err) => {
                ctx.reply_error(
                    req,
                    ErrorCode::InvalidParam,
                    format!("tree.delete のパラメータが不正です: {err}"),
                    None,
                )
                .await;
                return;
            }
        };

        if !is_valid_id(&payload.session_id) {
            ctx.reply_error(req, ErrorCode::InvalidParam, "sessionId が不正です", None)
                .await;
            return;
        }

        let session = match self.store.find_session(payload.session_id.clone()).await {
            Ok(Some(s)) => s,
            Ok(None) => {
                ctx.reply_error(req, ErrorCode::NotFound, "セッションが見つかりません", None)
                    .await;
                return;
            }
            Err(err) => {
                ctx.reply_error(req, ErrorCode::Internal, err.to_string(), None)
                    .await;
                return;
            }
        };

        let repo = match self.store.get_repo(session.repo_id.clone()).await {
            Ok(r) => r,
            Err(err) => {
                ctx.reply_error(req, ErrorCode::Internal, err.to_string(), None)
                    .await;
                return;
            }
        };

        if repo
            .as_ref()
            .is_some_and(|r| r.path == session.record.worktree_path)
        {
            ctx.reply_error(
                req,
                ErrorCode::InvalidParam,
                "メインワークツリーは削除できません",
                None,
            )
            .await;
            return;
        }

        // 削除対象は <repos_root>/<repo_id> 配下に限る（外れたら消さずエラー）
        let repos_root = match self.resolve_repos_root().await {
            Ok(p) => p,
            Err(msg) => {
                ctx.reply_error(req, ErrorCode::Internal, msg, None).await;
                return;
            }
        };
        let wt_path = Path::new(&session.record.worktree_path);
        if let Err(msg) = checked_delete_target(&repos_root, &session.repo_id, wt_path) {
            ctx.reply_error(req, ErrorCode::Internal, msg, None).await;
            return;
        }

        // 対象セッションで動いている実行（シェル・AI）を中断し、終わりを待ってから消す
        let _ = ctx
            .abort_runs_and_wait(
                std::slice::from_ref(&session.session_id),
                RUN_ABORT_WAIT_TIMEOUT,
            )
            .await;

        // 実体を先に削除し、成功した場合だけ DB から削除する（失敗時は DB の参照を保持してエラー応答）
        let remove_res = if let Some(repo) = &repo {
            let main_path = Path::new(&repo.path);
            if main_path.is_dir() {
                remove_git_worktree(&self.git_bin, main_path, wt_path, self.git_op_timeout).await
            } else {
                remove_dir_checked(wt_path)
                    .await
                    .map_err(|e| format!("ワークツリーディレクトリの削除に失敗しました: {e}"))
            }
        } else {
            remove_dir_checked(wt_path)
                .await
                .map_err(|e| format!("ワークツリーディレクトリの削除に失敗しました: {e}"))
        };
        if let Err(msg) = remove_res {
            ctx.reply_error(req, ErrorCode::Internal, msg, None).await;
            return;
        }

        if let Err(err) = self
            .store
            .delete_worktree_by_session(payload.session_id)
            .await
        {
            ctx.reply_error(req, ErrorCode::Internal, err.to_string(), None)
                .await;
            return;
        }

        ctx.reply_empty(req).await;
    }
}

#[async_trait]
impl MessageHandler for GitOps {
    async fn handle(&self, ctx: &DispatchContext, envelope: Envelope) {
        match envelope.kind.as_str() {
            "repo.list" => self.handle_repo_list(ctx, &envelope).await,
            "repo.add" => self.handle_repo_add(ctx, &envelope).await,
            "repo.setHarness" => self.handle_repo_set_harness(ctx, &envelope).await,
            "repo.delete" => self.handle_repo_delete(ctx, &envelope).await,
            "tree.list" => self.handle_tree_list(ctx, &envelope).await,
            "tree.create" => self.handle_tree_create(ctx, &envelope).await,
            "tree.delete" => self.handle_tree_delete(ctx, &envelope).await,
            other => {
                let msg = format!("未対応のメッセージ種別です: {other}");
                ctx.reply_error(&envelope, ErrorCode::InvalidParam, msg, None)
                    .await;
            }
        }
    }
}

// =============================================================================
// バックグラウンド clone 実行
// =============================================================================

struct CloningGuard {
    set: Arc<Mutex<HashSet<String>>>,
    repo_id: String,
}

impl Drop for CloningGuard {
    fn drop(&mut self) {
        remove_cloning_mark(&self.set, &self.repo_id);
    }
}

fn remove_cloning_mark(set: &Arc<Mutex<HashSet<String>>>, repo_id: &str) {
    let mut guard = set.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.remove(repo_id);
}

#[allow(clippy::too_many_arguments)]
async fn run_clone_task(
    store: StoreHandle,
    ctx: DispatchContext,
    git_bin: PathBuf,
    clone_timeout: Duration,
    git_op_timeout: Duration,
    cloning_repos: Arc<Mutex<HashSet<String>>>,
    repo_id: String,
    url: String,
    repo_dir: PathBuf,
    main_path: PathBuf,
) {
    let guard = CloningGuard {
        set: Arc::clone(&cloning_repos),
        repo_id: repo_id.clone(),
    };

    let mut current_phase = ClonePhase::Connecting;
    let mut received_bytes = 0u64;

    send_clone_progress(&ctx, &repo_id, ClonePhase::Connecting, 0, None).await;

    if let Err(err) = tokio::fs::create_dir_all(&repo_dir).await {
        finish_clone_failed(
            &store,
            &ctx,
            &git_bin,
            git_op_timeout,
            guard,
            &repo_id,
            &repo_dir,
            current_phase,
            received_bytes,
            format!("clone 先ディレクトリの作成に失敗しました: {err}"),
        )
        .await;
        return;
    }

    let mut cmd = build_git_command(&git_bin);
    // ext:: 等の任意コマンド実行を伴うトランスポートを無効にする
    cmd.args(["-c", "protocol.ext.allow=never"])
        .arg("clone")
        .arg("--progress")
        .arg("--")
        .arg(&url)
        .arg(&main_path)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            finish_clone_failed(
                &store,
                &ctx,
                &git_bin,
                git_op_timeout,
                guard,
                &repo_id,
                &repo_dir,
                current_phase,
                received_bytes,
                format!("git コマンドの起動に失敗しました: {err}"),
            )
            .await;
            return;
        }
    };
    let saved_pgid = SavedPgid::from_child(&child);

    let mut stderr_lines: Vec<String> = Vec::new();
    let mut stderr_opt = child.stderr.take();

    let wait_result = tokio::time::timeout(clone_timeout, async {
        if let Some(mut stderr) = stderr_opt.take() {
            let mut buf = [0u8; 4096];
            let mut pending = Vec::new();

            loop {
                match stderr.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        pending.extend_from_slice(&buf[..n]);
                        while let Some(pos) = pending.iter().position(|&b| b == b'\r' || b == b'\n')
                        {
                            let line_bytes: Vec<u8> = pending.drain(..=pos).collect();
                            let line = String::from_utf8_lossy(&line_bytes).trim().to_string();
                            if line.is_empty() {
                                continue;
                            }
                            push_stderr_line(&mut stderr_lines, line.clone());
                            process_progress_line(
                                &ctx,
                                &repo_id,
                                &line,
                                &mut current_phase,
                                &mut received_bytes,
                            )
                            .await;
                        }
                        // 改行の来ない出力で無制限に太らないよう、超過分は捨てる
                        cap_pending(&mut pending, MAX_CLONE_STDERR_PENDING);
                    }
                    Err(err) => {
                        push_stderr_line(
                            &mut stderr_lines,
                            format!("stderr 読み取りエラー: {err}"),
                        );
                        break;
                    }
                }
            }
            if !pending.is_empty() {
                let line = String::from_utf8_lossy(&pending).trim().to_string();
                if !line.is_empty() {
                    push_stderr_line(&mut stderr_lines, line.clone());
                    process_progress_line(
                        &ctx,
                        &repo_id,
                        &line,
                        &mut current_phase,
                        &mut received_bytes,
                    )
                    .await;
                }
            }
        }
        child.wait().await
    })
    .await;

    let status = match wait_result {
        Ok(Ok(s)) => s,
        Ok(Err(err)) => {
            drop(stderr_opt);
            terminate_and_reap_child(&mut child, saved_pgid).await;
            finish_clone_failed(
                &store,
                &ctx,
                &git_bin,
                git_op_timeout,
                guard,
                &repo_id,
                &repo_dir,
                current_phase,
                received_bytes,
                format!("git clone の完了待機に失敗しました: {err}"),
            )
            .await;
            return;
        }
        Err(_) => {
            drop(stderr_opt);
            terminate_and_reap_child(&mut child, saved_pgid).await;
            finish_clone_failed(
                &store,
                &ctx,
                &git_bin,
                git_op_timeout,
                guard,
                &repo_id,
                &repo_dir,
                current_phase,
                received_bytes,
                format!(
                    "git clone がタイムアウトしました（{} ms）",
                    clone_timeout.as_millis()
                ),
            )
            .await;
            return;
        }
    };

    if !status.success() {
        let reason = format_clone_failure_reason(&stderr_lines, status.code());
        finish_clone_failed(
            &store,
            &ctx,
            &git_bin,
            git_op_timeout,
            guard,
            &repo_id,
            &repo_dir,
            current_phase,
            received_bytes,
            reason,
        )
        .await;
        return;
    }

    // ローカル bare リポジトリ等で git が一部フェーズ出力を省略した場合も
    // connecting -> receiving -> checkout -> done の順を保証する
    if phase_rank(current_phase) < phase_rank(ClonePhase::Receiving) {
        current_phase = ClonePhase::Receiving;
        send_clone_progress(&ctx, &repo_id, ClonePhase::Receiving, received_bytes, None).await;
    }
    if phase_rank(current_phase) < phase_rank(ClonePhase::Checkout) {
        current_phase = ClonePhase::Checkout;
        send_clone_progress(&ctx, &repo_id, ClonePhase::Checkout, received_bytes, None).await;
    }

    // メインワークツリー・セッション作成と ready 保存を 1 トランザクションで確定してから done を通知する
    let default_branch = detect_default_branch(&git_bin, &main_path, git_op_timeout).await;
    if default_branch.is_empty() {
        finish_clone_failed(
            &store,
            &ctx,
            &git_bin,
            git_op_timeout,
            guard,
            &repo_id,
            &repo_dir,
            current_phase,
            received_bytes,
            "既定ブランチを取得できませんでした".to_string(),
        )
        .await;
        return;
    }

    let main_path_str = main_path.to_string_lossy().into_owned();
    if let Err(err) = store
        .complete_repo_clone(
            repo_id.clone(),
            default_branch,
            new_ulid(),
            main_path_str,
            now_epoch_ms(),
        )
        .await
    {
        tracing::error!(repo_id = %repo_id, error = %err, "clone 完了状態の保存に失敗しました");
        finish_clone_failed(
            &store,
            &ctx,
            &git_bin,
            git_op_timeout,
            guard,
            &repo_id,
            &repo_dir,
            current_phase,
            received_bytes,
            format!("clone 完了状態の保存に失敗しました: {err}"),
        )
        .await;
        return;
    }

    send_clone_progress(&ctx, &repo_id, ClonePhase::Done, received_bytes, None).await;

    drop(guard);
    emit_repo_changed_with(&store, &git_bin, git_op_timeout, &ctx).await;
}

#[allow(clippy::too_many_arguments)]
async fn finish_clone_failed(
    store: &StoreHandle,
    ctx: &DispatchContext,
    git_bin: &Path,
    git_op_timeout: Duration,
    guard: CloningGuard,
    repo_id: &str,
    repo_dir: &Path,
    last_phase: ClonePhase,
    received_bytes: u64,
    reason: String,
) {
    // 途中のディレクトリ（<repos_root>/<repo_id>）だけを削除し、他リポジトリは一切触らない
    if let Err(err) = remove_dir_checked(repo_dir).await {
        tracing::warn!(
            repo_id = %repo_id,
            path = %repo_dir.display(),
            error = %err,
            "失敗した clone の途中ディレクトリ削除に失敗しました"
        );
    }

    match store
        .update_repo_clone_state(repo_id.to_string(), RepoStatus::Failed)
        .await
    {
        Ok(_) | Err(StoreError::NotFound(_)) => {}
        Err(err) => {
            tracing::error!(repo_id = %repo_id, error = %err, "clone 失敗状態の保存に失敗しました");
        }
    }

    drop(guard);

    let progress_data = serde_json::to_value(RepoCloneProgress {
        repo_id: repo_id.to_string(),
        phase: last_phase,
        received_bytes,
        message: Some(reason.clone()),
    })
    .unwrap_or(serde_json::Value::Null);
    ctx.send_error_event(
        "repo.cloneProgress",
        progress_data,
        ErrorBody {
            code: ErrorCode::CloneFailed,
            message: "clone に失敗しました".to_string(),
            details: Some(ErrorDetails::CloneFailed(CloneFailedDetails { reason })),
        },
    )
    .await;

    emit_repo_changed_with(store, git_bin, git_op_timeout, ctx).await;
}

async fn process_progress_line(
    ctx: &DispatchContext,
    repo_id: &str,
    line: &str,
    current_phase: &mut ClonePhase,
    received_bytes: &mut u64,
) {
    let Some((phase, bytes_opt)) = parse_clone_progress_line(line) else {
        return;
    };
    if let Some(bytes) = bytes_opt {
        *received_bytes = (*received_bytes).max(bytes);
    }
    if phase_rank(phase) < phase_rank(*current_phase) {
        return;
    }
    if phase == ClonePhase::Checkout
        && phase_rank(*current_phase) < phase_rank(ClonePhase::Receiving)
    {
        *current_phase = ClonePhase::Receiving;
        send_clone_progress(ctx, repo_id, ClonePhase::Receiving, *received_bytes, None).await;
    }
    *current_phase = phase;
    send_clone_progress(ctx, repo_id, phase, *received_bytes, Some(line.to_string())).await;
}

async fn send_clone_progress(
    ctx: &DispatchContext,
    repo_id: &str,
    phase: ClonePhase,
    received_bytes: u64,
    message: Option<String>,
) {
    let data = serde_json::to_value(RepoCloneProgress {
        repo_id: repo_id.to_string(),
        phase,
        received_bytes,
        message,
    })
    .unwrap_or(serde_json::Value::Null);
    ctx.send_event("repo.cloneProgress", data).await;
}

async fn emit_repo_changed_with(
    store: &StoreHandle,
    git_bin: &Path,
    git_op_timeout: Duration,
    ctx: &DispatchContext,
) {
    let entries = match store.list_repos().await {
        Ok(v) => v,
        Err(err) => {
            tracing::error!(error = %err, "repo.changed 用のリポジトリ一覧取得に失敗しました");
            return;
        }
    };
    let mut repos = Vec::with_capacity(entries.len());
    for entry in entries {
        let default_branch = if entry.record.clone_state == RepoStatus::Ready {
            detect_default_branch(git_bin, Path::new(&entry.record.path), git_op_timeout).await
        } else {
            String::new()
        };
        repos.push(RepoInfo {
            repo_id: entry.repo_id,
            name: entry.record.name,
            default_branch,
            harness: entry.record.default_harness,
            status: entry.record.clone_state,
        });
    }
    let data = serde_json::to_value(RepoChanged { repos }).unwrap_or(serde_json::Value::Null);
    if let Err(err) = ctx.journal_event("repo.changed", data).await {
        tracing::error!(error = %err, "repo.changed のジャーナル記録に失敗しました");
    }
}

// =============================================================================
// ファイルシステム削除ヘルパー
// =============================================================================

/// 対象リポジトリが所有する削除対象ディレクトリを安全に特定する。
///
/// 候補が `<repos_root>/<repo_id>` の配下に無ければ `Err`、実体が無ければ `Ok(None)`。
fn owned_repo_cleanup_target(
    repos_root: &Path,
    repo_id: &str,
    record_path: &Path,
) -> Result<Option<PathBuf>, String> {
    if !is_valid_id(repo_id) {
        return Err(format!("repo_id が不正です: {repo_id}"));
    }
    let repo_container = repos_root.join(repo_id);
    let candidate = if record_path == repo_container.join("main") {
        repo_container
    } else if record_path.file_name() == Some(OsStr::new("main"))
        && let Some(parent) = record_path.parent()
        && parent.file_name() == Some(OsStr::new(repo_id))
    {
        parent.to_path_buf()
    } else if !record_path.as_os_str().is_empty() {
        record_path.to_path_buf()
    } else {
        return Ok(None);
    };
    checked_delete_target(repos_root, repo_id, &candidate)
}

/// `target` が `<repos_root>/<repo_id>`（それ自体を含む）の配下にあるか、
/// 実パス（canonicalize）で確かめる。
///
/// - 配下なら `Ok(Some(target))`（削除は元のパスで行い、末端のシンボリックリンクはリンクだけ消す）
/// - 実体が無ければ `Ok(None)`（消すものが無い）
/// - 配下でない・確かめられないときは `Err`（消さない）
fn checked_delete_target(
    repos_root: &Path,
    repo_id: &str,
    target: &Path,
) -> Result<Option<PathBuf>, String> {
    let outside = || {
        format!(
            "削除対象がリポジトリの保存先の外にあるため削除しません: {}",
            target.display()
        )
    };
    if !is_valid_id(repo_id) {
        return Err(outside());
    }
    match std::fs::symlink_metadata(target) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("{}: {err}", outside())),
    }
    let root = std::fs::canonicalize(repos_root).map_err(|e| format!("{}: {e}", outside()))?;
    let container = root.join(repo_id);
    let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else {
        return Err(outside());
    };
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let resolved = std::fs::canonicalize(parent)
        .map_err(|e| format!("{}: {e}", outside()))?
        .join(name);
    if resolved.starts_with(&container) {
        Ok(Some(target.to_path_buf()))
    } else {
        Err(outside())
    }
}

/// 未処理バッファが上限を超えたら超過分を捨てる。
fn cap_pending(pending: &mut Vec<u8>, max: usize) {
    if pending.len() > max {
        pending.truncate(max);
    }
}

/// `reader` を EOF まで読み、先頭 `max` バイトだけ保持する。
///
/// 子プロセスがパイプ詰まりで止まらないよう、超過分も読み続けて捨てる。
async fn read_capped<R: tokio::io::AsyncRead + Unpin>(mut reader: R, max: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = max.saturating_sub(out.len());
                out.extend_from_slice(&buf[..n.min(room)]);
            }
        }
    }
    out
}

/// パスが存在すれば削除し、存在しない（`NotFound`）ときのみ成功とする。
///
/// 権限不足などで `symlink_metadata` や削除が失敗した場合は必ず `Err` を返す。
async fn remove_dir_checked(path: &Path) -> Result<(), std::io::Error> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(meta) => {
            let res = if meta.is_dir() {
                tokio::fs::remove_dir_all(path).await
            } else {
                tokio::fs::remove_file(path).await
            };
            match res {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err),
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

// =============================================================================
// git CLI 呼び出しヘルパー
// =============================================================================

#[derive(Debug)]
enum GitExecError {
    Spawn(std::io::Error),
    Wait(std::io::Error),
    Timeout,
}

/// ホストユーザーの認証設定（`~/.ssh`・`gh` 等）をそのまま引き継ぐ git コマンドを構築する。
///
/// `GIT_*` 環境変数の上書きや `-c credential.helper=` は一切行わない。
fn build_git_command(git_bin: &Path) -> Command {
    let mut cmd = Command::new(git_bin);
    cmd.stdin(Stdio::null());
    cmd.kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    cmd
}

/// `spawn` 直後に確保したプロセスグループ ID（Unix のみ有効）。
#[derive(Clone, Copy, Debug)]
struct SavedPgid {
    #[cfg(unix)]
    pgid: Option<nix::unistd::Pid>,
}

impl SavedPgid {
    fn from_child(child: &tokio::process::Child) -> Self {
        #[cfg(unix)]
        {
            let pgid = child
                .id()
                .and_then(|pid| i32::try_from(pid).ok())
                .filter(|&raw| raw > 0)
                .map(nix::unistd::Pid::from_raw);
            Self { pgid }
        }
        #[cfg(not(unix))]
        {
            let _ = child;
            Self {}
        }
    }
}

/// タイムアウト・エラー時に子プロセス（および Unix ではプロセスグループ配下のヘルパー）を終了・回収する。
///
/// 呼び出し側は `child.wait()` で子プロセスを回収する前に本関数を呼ぶこと。
/// 親プロセスが子プロセス（ゾンビ含む）を未回収のまま保持している間は、OS が同じ PID/PGID を
/// 別プロセスへ再利用しないため、保存した PGID への `killpg` が無関係なプロセスを誤殺しない。
async fn terminate_and_reap_child(child: &mut tokio::process::Child, saved_pgid: SavedPgid) {
    #[cfg(unix)]
    if let Some(pgid) = saved_pgid.pgid
        && pgid.as_raw() > 0
        && pgid != nix::unistd::getpgrp()
    {
        match nix::sys::signal::killpg(pgid, nix::sys::signal::Signal::SIGKILL) {
            Ok(()) | Err(nix::errno::Errno::ESRCH) => {}
            Err(err) => {
                tracing::debug!(pgid = pgid.as_raw(), error = %err, "killpg に失敗しました");
            }
        }
    }
    #[cfg(not(unix))]
    let _ = saved_pgid;

    let _ = child.start_kill();
    let _ = child.wait().await;
}

async fn run_git_output_until(
    mut cmd: Command,
    deadline: tokio::time::Instant,
) -> Result<std::process::Output, GitExecError> {
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if remaining.is_zero() {
        return Err(GitExecError::Timeout);
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(GitExecError::Spawn)?;
    let saved_pgid = SavedPgid::from_child(&child);
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let res = tokio::time::timeout(remaining, async {
        let read_stdout = async {
            match stdout {
                Some(s) => read_capped(s, MAX_GIT_OUTPUT_BYTES).await,
                None => Vec::new(),
            }
        };
        let read_stderr = async {
            match stderr {
                Some(s) => read_capped(s, MAX_GIT_OUTPUT_BYTES).await,
                None => Vec::new(),
            }
        };
        // パイプが EOF になるまで child.wait() で回収しないことで、本体終了後も
        // 子孫がパイプを保持する間に保存した PGID が OS により再利用されるのを防ぐ
        let (out_buf, err_buf) = tokio::join!(read_stdout, read_stderr);
        let status = child.wait().await?;
        Ok(std::process::Output {
            status,
            stdout: out_buf,
            stderr: err_buf,
        })
    })
    .await;

    match res {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(err)) => {
            terminate_and_reap_child(&mut child, saved_pgid).await;
            Err(GitExecError::Wait(err))
        }
        Err(_) => {
            terminate_and_reap_child(&mut child, saved_pgid).await;
            Err(GitExecError::Timeout)
        }
    }
}

async fn run_git_status_until(
    mut cmd: Command,
    deadline: tokio::time::Instant,
) -> Result<std::process::ExitStatus, GitExecError> {
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if remaining.is_zero() {
        return Err(GitExecError::Timeout);
    }
    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(GitExecError::Spawn)?;
    let saved_pgid = SavedPgid::from_child(&child);
    match tokio::time::timeout(remaining, child.wait()).await {
        Ok(Ok(status)) => Ok(status),
        Ok(Err(err)) => {
            terminate_and_reap_child(&mut child, saved_pgid).await;
            Err(GitExecError::Wait(err))
        }
        Err(_) => {
            terminate_and_reap_child(&mut child, saved_pgid).await;
            Err(GitExecError::Timeout)
        }
    }
}

async fn detect_default_branch(git_bin: &Path, repo_path: &Path, op_timeout: Duration) -> String {
    if !repo_path.is_dir() {
        return String::new();
    }
    let deadline = tokio::time::Instant::now() + op_timeout;

    // 1. origin/HEAD が指す既定ブランチ（例: origin/main -> main）
    if let Some(sym) = git_output_stdout(
        git_bin,
        repo_path,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
        deadline,
    )
    .await
    {
        let stripped = sym.strip_prefix("origin/").unwrap_or(&sym);
        if !stripped.is_empty() {
            return stripped.to_string();
        }
    }

    // 2. 現在の HEAD ブランチ（空リポジトリや origin/HEAD 未設定時も含む）
    if let Some(sym) = git_output_stdout(
        git_bin,
        repo_path,
        &["symbolic-ref", "--short", "HEAD"],
        deadline,
    )
    .await
        && !sym.is_empty()
    {
        return sym;
    }

    String::new()
}

async fn git_output_stdout(
    git_bin: &Path,
    repo_path: &Path,
    args: &[&str],
    deadline: tokio::time::Instant,
) -> Option<String> {
    let mut cmd = build_git_command(git_bin);
    cmd.arg("-C").arg(repo_path).args(args);
    let out = run_git_output_until(cmd, deadline).await.ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

async fn git_ref_exists(
    git_bin: &Path,
    repo_path: &Path,
    full_ref: &str,
    deadline: tokio::time::Instant,
) -> Result<bool, GitExecError> {
    let mut cmd = build_git_command(git_bin);
    cmd.arg("-C")
        .arg(repo_path)
        .args(["show-ref", "--verify", "--quiet", "--", full_ref]);
    match run_git_status_until(cmd, deadline).await {
        Ok(status) => Ok(status.success()),
        Err(GitExecError::Timeout) => Err(GitExecError::Timeout),
        Err(GitExecError::Spawn(err)) => Err(GitExecError::Spawn(err)),
        Err(GitExecError::Wait(err)) => Err(GitExecError::Wait(err)),
    }
}

async fn add_git_worktree(
    git_bin: &Path,
    main_path: &Path,
    wt_path: &Path,
    branch: &str,
    base_branch: &str,
    op_timeout: Duration,
) -> Result<(), (ErrorCode, String)> {
    let deadline = tokio::time::Instant::now() + op_timeout;
    let map_exec_err = |err: GitExecError| match err {
        GitExecError::Timeout => (
            ErrorCode::Internal,
            "git worktree add がタイムアウトしました".to_string(),
        ),
        GitExecError::Spawn(e) | GitExecError::Wait(e) => (
            ErrorCode::Internal,
            format!("git worktree add の実行に失敗しました: {e}"),
        ),
    };

    let local_ref = format!("refs/heads/{branch}");
    let local_exists = git_ref_exists(git_bin, main_path, &local_ref, deadline)
        .await
        .map_err(map_exec_err)?;

    let out = if local_exists {
        let mut cmd = build_git_command(git_bin);
        cmd.arg("-C")
            .arg(main_path)
            .args(["worktree", "add", "--"])
            .arg(wt_path)
            .arg(branch);
        run_git_output_until(cmd, deadline).await
    } else {
        let start_point = if !base_branch.is_empty() {
            let base_local = format!("refs/heads/{base_branch}");
            let base_remote = format!("refs/remotes/origin/{base_branch}");
            if git_ref_exists(git_bin, main_path, &base_local, deadline)
                .await
                .map_err(map_exec_err)?
            {
                base_local
            } else if git_ref_exists(git_bin, main_path, &base_remote, deadline)
                .await
                .map_err(map_exec_err)?
            {
                base_remote
            } else {
                return Err((
                    ErrorCode::InvalidParam,
                    format!("基点ブランチが見つかりません: {base_branch}"),
                ));
            }
        } else {
            let remote_ref = format!("refs/remotes/origin/{branch}");
            if git_ref_exists(git_bin, main_path, &remote_ref, deadline)
                .await
                .map_err(map_exec_err)?
            {
                remote_ref
            } else {
                "HEAD".to_string()
            }
        };

        let mut cmd = build_git_command(git_bin);
        cmd.arg("-C")
            .arg(main_path)
            .args(["worktree", "add", "-b", branch, "--"])
            .arg(wt_path)
            .arg(&start_point);
        run_git_output_until(cmd, deadline).await
    };

    match out {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => {
            let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
            let msg = if stderr.is_empty() {
                "git worktree add に失敗しました".to_string()
            } else {
                format!("ワークツリーの作成に失敗しました: {stderr}")
            };
            Err((ErrorCode::InvalidParam, msg))
        }
        Err(err) => Err(map_exec_err(err)),
    }
}

async fn remove_git_worktree(
    git_bin: &Path,
    main_path: &Path,
    wt_path: &Path,
    op_timeout: Duration,
) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + op_timeout;

    let mut remove_cmd = build_git_command(git_bin);
    remove_cmd
        .arg("-C")
        .arg(main_path)
        .args(["worktree", "remove", "--force", "--"])
        .arg(wt_path);
    let git_remove_err = match run_git_output_until(remove_cmd, deadline).await {
        Ok(out) if out.status.success() => None,
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Some(if stderr.is_empty() {
                "git worktree remove に失敗しました".to_string()
            } else {
                stderr
            })
        }
        Err(GitExecError::Timeout) => {
            return Err("git worktree remove がタイムアウトしました".to_string());
        }
        Err(GitExecError::Spawn(err) | GitExecError::Wait(err)) => {
            Some(format!("git worktree remove の実行に失敗しました: {err}"))
        }
    };

    if let Err(err) = remove_dir_checked(wt_path).await {
        return Err(match git_remove_err {
            Some(git_err) => {
                format!("ワークツリーディレクトリの削除に失敗しました: {err} ({git_err})")
            }
            None => format!("ワークツリーディレクトリの削除に失敗しました: {err}"),
        });
    }

    let mut prune_cmd = build_git_command(git_bin);
    prune_cmd
        .arg("-C")
        .arg(main_path)
        .args(["worktree", "prune"]);
    if let Err(err) = run_git_status_until(prune_cmd, deadline).await {
        tracing::warn!(
            main_path = %main_path.display(),
            wt_path = %wt_path.display(),
            error = ?err,
            "git worktree prune に失敗しました"
        );
    }

    Ok(())
}

// =============================================================================
// 検証・パース用純粋関数
// =============================================================================

fn is_valid_id(id: &str) -> bool {
    !id.is_empty() && !id.contains('/') && !id.contains('\0') && id != "." && id != ".."
}

/// repo.add で受け付ける URL か確かめる。
///
/// `https://`・`ssh://`・`user@host:path`（scp 形式）だけを許し、`file://`・ローカルパス・
/// `ext::` などは拒否する。`allow_local` はテストでローカルの bare リポジトリを使うためのもの。
fn validate_repo_url(url: &str, allow_local: bool) -> bool {
    if url.is_empty()
        || url.starts_with('-')
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    if allow_local && Path::new(url).is_absolute() {
        return true;
    }
    if url.contains("::") {
        return false;
    }
    let lower = url.to_ascii_lowercase();
    for scheme in ["https://", "ssh://"] {
        if lower.starts_with(scheme) {
            let rest = &url[scheme.len()..];
            let host = rest.split(['/', '?', '#']).next().unwrap_or("");
            return !host.is_empty() && !host.starts_with('-');
        }
    }
    if lower.contains("://") {
        return false;
    }
    // scp 形式: user@host:path（最初の ':' より前に '/' が無く、'@' がある）
    let Some((user_host, path)) = url.split_once(':') else {
        return false;
    };
    if user_host.contains('/') || path.is_empty() {
        return false;
    }
    let Some((user, host)) = user_host.split_once('@') else {
        return false;
    };
    !user.is_empty() && !host.is_empty() && !host.contains('@') && !host.starts_with('-')
}

/// ブランチ名が `git check-ref-format --branch` 相当の規則を満たすか検証する。
pub(crate) fn validate_branch_name(branch: &str) -> bool {
    if branch.is_empty()
        || branch == "@"
        || branch == "HEAD"
        || branch.starts_with('-')
        || branch.starts_with('/')
        || branch.ends_with('/')
        || branch.ends_with('.')
        || branch.contains("//")
        || branch.contains("..")
        || branch.contains("@{")
    {
        return false;
    }

    for ch in branch.chars() {
        if ch.is_ascii_control()
            || matches!(ch, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\' | '\x7f')
        {
            return false;
        }
    }

    for component in branch.split('/') {
        if component.is_empty() || component.starts_with('.') || component.ends_with(".lock") {
            return false;
        }
    }

    true
}

/// リモート URL（またはローカルパス）からリポジトリ表示名を抽出する。
pub(crate) fn extract_repo_name(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let last_sep = trimmed.rfind(['/', ':']);
    let segment = match last_sep {
        Some(idx) => &trimmed[idx + 1..],
        None => trimmed,
    };
    let name = segment.strip_suffix(".git").unwrap_or(segment);
    if name.is_empty() || name == "." || name == ".." || name.contains('\0') {
        return None;
    }
    Some(name.to_string())
}

/// `git clone --progress` の標準エラー出力 1 行から進捗フェーズと受信バイト数を読み取る。
pub(crate) fn parse_clone_progress_line(line: &str) -> Option<(ClonePhase, Option<u64>)> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("Updating files:")
        || trimmed.contains("Checking out files:")
        || trimmed.contains("Filtering content:")
        || trimmed.contains("ファイルを更新中:")
        || trimmed.contains("ファイルをチェックアウト中:")
    {
        return Some((ClonePhase::Checkout, None));
    }
    if trimmed.contains("Receiving objects:")
        || trimmed.contains("Enumerating objects:")
        || trimmed.contains("Counting objects:")
        || trimmed.contains("Compressing objects:")
        || trimmed.contains("Resolving deltas:")
        || trimmed.contains("remote:")
        || trimmed.contains("オブジェクトを受信中:")
    {
        let bytes = parse_transferred_bytes(trimmed);
        return Some((ClonePhase::Receiving, bytes));
    }
    if trimmed.starts_with("Cloning into ") || trimmed.contains("へ Clone しています") {
        return Some((ClonePhase::Connecting, None));
    }
    None
}

/// `"Receiving objects: 50% (10/20), 1.50 MiB | 500.00 KiB/s"` のような行から受信バイト数を読む。
fn parse_transferred_bytes(line: &str) -> Option<u64> {
    // 転送速度（`| 500 KiB/s`）の手前だけを対象にする
    let before_pipe = line.split('|').next().unwrap_or(line);
    let tokens: Vec<&str> = before_pipe
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
        .collect();
    for pair in tokens.windows(2) {
        let num_str = pair[0];
        let unit = pair[1].trim_end_matches('.');
        let Ok(value) = num_str.parse::<f64>() else {
            continue;
        };
        if !value.is_finite() || value < 0.0 {
            continue;
        }
        let mult: f64 = match unit {
            "bytes" | "B" => 1.0,
            "KiB" => 1024.0,
            "MiB" => 1024.0 * 1024.0,
            "GiB" => 1024.0 * 1024.0 * 1024.0,
            "KB" => 1000.0,
            "MB" => 1_000_000.0,
            "GB" => 1_000_000_000.0,
            _ => continue,
        };
        return Some((value * mult).round() as u64);
    }
    None
}

fn phase_rank(phase: ClonePhase) -> u8 {
    match phase {
        ClonePhase::Connecting => 0,
        ClonePhase::Receiving => 1,
        ClonePhase::Checkout => 2,
        ClonePhase::Done => 3,
    }
}

fn push_stderr_line(lines: &mut Vec<String>, line: String) {
    if lines.len() >= MAX_STDERR_LINES {
        lines.remove(0);
    }
    lines.push(line);
}

fn format_clone_failure_reason(stderr_lines: &[String], exit_code: Option<i32>) -> String {
    let important: Vec<&str> = stderr_lines
        .iter()
        .map(String::as_str)
        .filter(|l| l.starts_with("fatal:") || l.starts_with("error:") || l.starts_with("remote:"))
        .collect();
    if !important.is_empty() {
        return important.join("\n");
    }
    if !stderr_lines.is_empty() {
        return stderr_lines.join("\n");
    }
    match exit_code {
        Some(code) => format!("git clone が終了コード {code} で失敗しました"),
        None => "git clone がシグナルにより中断されました".to_string(),
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
