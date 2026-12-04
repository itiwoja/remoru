//! サイドバー（SCR-003）の状態。**U2 が埋める**（U1 は骨組みと再読み込みだけ）。
//!
//! 担当ファイル：このファイル・`view/sidebar.rs`・`wire/sidebar.rs`・`ui/sidebar.slint`。

use std::collections::HashMap;

use remoru_protocol::ErrorBody;
use remoru_protocol::hist::HistLoad;
use remoru_protocol::repo::{
    RepoChanged, RepoCloneProgress, RepoInfo, RepoListResponse, TreeList, TreeListResponse,
    WorktreeInfo,
};

use crate::main_model::Cx;
use crate::rpc::ReqKind;

/// 選択中のワークツリー。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub repo_id: String,
    pub session_id: String,
}

/// リポジトリとワークツリーの木。
#[derive(Debug, Clone, Default)]
pub struct Sidebar {
    pub repos: Vec<RepoInfo>,
    /// `repoId` → ワークツリー
    pub trees: HashMap<String, Vec<WorktreeInfo>>,
    pub selected: Option<Selection>,
    /// 読み込みの世代。選択を変えるたびに進め、古い `hist.load` の応答を捨てる
    load_gen: u64,
}

impl Sidebar {
    /// 読み込みの世代（`MainModel` が `hist.load` の応答の採否に使う）。
    pub fn load_gen(&self) -> u64 {
        self.load_gen
    }

    /// 世代を進める（選択を変えたとき）。
    pub fn bump_load_gen(&mut self) -> u64 {
        self.load_gen = self.load_gen.saturating_add(1);
        self.load_gen
    }

    /// `repo.list` を要求する。
    pub fn request_repo_list(&mut self, cx: &mut Cx<'_>) {
        if cx.tracker.is_pending(&ReqKind::RepoList) {
            return;
        }
        cx.send(ReqKind::RepoList, "repo.list", &serde_json::json!({}));
    }

    /// `tree.list` を要求する。
    pub fn request_tree_list(&mut self, repo_id: &str, cx: &mut Cx<'_>) {
        if cx.tracker.is_pending(&ReqKind::TreeList {
            repo_id: repo_id.to_string(),
        }) {
            return;
        }
        cx.send(
            ReqKind::TreeList {
                repo_id: repo_id.to_string(),
            },
            "tree.list",
            &TreeList {
                repo_id: repo_id.to_string(),
            },
        );
    }

    /// 選択中のワークツリーの履歴を読む（世代を進めてから）。
    pub fn request_hist_load(&mut self, cx: &mut Cx<'_>) {
        let Some(sel) = self.selected.clone() else {
            return;
        };
        if cx.tracker.is_pending(&ReqKind::HistLoad {
            session_id: sel.session_id.clone(),
            generation: self.load_gen,
        }) {
            return;
        }
        let generation = self.bump_load_gen();
        cx.send(
            ReqKind::HistLoad {
                session_id: sel.session_id.clone(),
                generation,
            },
            "hist.load",
            &HistLoad {
                session_id: sel.session_id,
            },
        );
    }

    /// 再接続・`SEQ_TOO_OLD` のあと：一覧・選択中のワークツリー・履歴を取り直す。
    pub fn reload(&mut self, cx: &mut Cx<'_>) {
        self.request_repo_list(cx);
        if let Some(sel) = self.selected.clone() {
            self.request_tree_list(&sel.repo_id, cx);
            self.request_hist_load(cx);
        }
    }

    /// `repo.list` の応答。
    pub fn on_repo_list(&mut self, res: Result<RepoListResponse, ErrorBody>, _cx: &mut Cx<'_>) {
        if let Ok(list) = res {
            self.repos = list.repos;
        }
    }

    /// `repo.changed`（一覧を差し替える。選択は残す）。
    pub fn on_repo_changed(&mut self, msg: RepoChanged, _cx: &mut Cx<'_>) {
        self.repos = msg.repos;
    }

    /// `repo.cloneProgress`。
    pub fn on_clone_progress(&mut self, _msg: &RepoCloneProgress, _cx: &mut Cx<'_>) {}

    /// `tree.list` の応答。
    pub fn on_tree_list(
        &mut self,
        repo_id: &str,
        res: Result<TreeListResponse, ErrorBody>,
        _cx: &mut Cx<'_>,
    ) {
        if let Ok(list) = res {
            self.trees.insert(repo_id.to_string(), list.worktrees);
        }
    }
}
