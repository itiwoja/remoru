//! サイドバー（SCR-003）の状態。**U2 が埋める**（U1 は骨組みと再読み込みだけ）。
//!
//! 担当ファイル：このファイル・`view/sidebar.rs`・`wire/sidebar.rs`・`ui/sidebar.slint`。

use std::collections::{HashMap, HashSet};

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
    pub expanded: HashSet<String>,
    /// `repoId` → ワークツリー
    pub trees: HashMap<String, Vec<WorktreeInfo>>,
    pub selected: Option<Selection>,
    /// `repo.list`（または `repo.changed`）を一度でも受け取ったか
    repos_loaded: bool,
    /// 読み込みの世代。選択を変えるたびに進め、古い `hist.load` の応答を捨てる
    load_gen: u64,
    /// `select_worktree` を呼んだ回数（同じワークツリーの選び直しも数える）
    select_gen: u64,
}

impl Sidebar {
    pub fn expand_repo(&mut self, repo_id: &str, cx: &mut Cx<'_>) {
        self.expanded.insert(repo_id.to_owned());
        // 展開済みでも中身が未取得（失敗・タイムアウト後）なら取り直す。要求待ちなら request_tree_list が見送る
        if !self.trees.contains_key(repo_id) {
            self.request_tree_list(repo_id, cx);
        }
    }

    pub fn select_worktree(&mut self, repo_id: &str, session_id: &str, cx: &mut Cx<'_>) {
        self.selected = Some(Selection {
            repo_id: repo_id.to_owned(),
            session_id: session_id.to_owned(),
        });
        self.select_gen = self.select_gen.saturating_add(1);
        self.bump_load_gen();
        self.send_hist_load(cx);
    }

    /// 選択の回数（`Files` が同じワークツリーの選び直しを見分ける）。
    pub fn select_gen(&self) -> u64 {
        self.select_gen
    }

    /// 選択変更時は前の履歴を消してから新しい履歴を要求する。
    pub fn select_and_clear(
        &mut self,
        repo_id: &str,
        session_id: &str,
        thread: &mut crate::thread::Thread,
        cx: &mut Cx<'_>,
    ) {
        thread.on_hist_load(
            session_id,
            true,
            Ok(remoru_protocol::hist::HistLoadResponse {
                messages: Vec::new(),
                oldest_seq: None,
                has_more: false,
            }),
            cx,
        );
        self.select_worktree(repo_id, session_id, cx);
    }

    pub fn accepts_history(&self, session: &str, generation: u64) -> bool {
        self.load_gen == generation
            && self
                .selected
                .as_ref()
                .is_some_and(|s| s.session_id == session)
    }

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
        let Some(sel) = &self.selected else {
            return;
        };
        if cx.tracker.is_pending(&ReqKind::HistLoad {
            session_id: sel.session_id.clone(),
            generation: self.load_gen,
        }) {
            return;
        }
        self.bump_load_gen();
        self.send_hist_load(cx);
    }

    fn send_hist_load(&mut self, cx: &mut Cx<'_>) {
        let Some(sel) = self.selected.clone() else {
            return;
        };
        let generation = self.load_gen;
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
        self.ensure_loaded(cx);
    }

    /// 一覧の取り直しを 1 か所で行う。未取得（受け取っていない）で、要求待ちでもないものをすべて要求する：
    /// `repo.list`、展開済みなのに中身が無い `tree.list`。再接続と通知クリックが使う。
    pub fn ensure_loaded(&mut self, cx: &mut Cx<'_>) {
        if !self.repos_loaded && self.repos.is_empty() {
            self.request_repo_list(cx);
        }
        let mut missing: Vec<String> = self
            .expanded
            .iter()
            .filter(|id| !self.trees.contains_key(*id))
            .cloned()
            .collect();
        missing.sort();
        for repo_id in missing {
            self.request_tree_list(&repo_id, cx);
        }
    }

    /// `repo.list` の応答。
    pub fn on_repo_list(&mut self, res: Result<RepoListResponse, ErrorBody>, _cx: &mut Cx<'_>) {
        if let Ok(list) = res {
            self.repos = list.repos;
            self.repos_loaded = true;
        }
    }

    /// `repo.changed`（一覧を差し替える。選択は残す）。
    pub fn on_repo_changed(&mut self, msg: RepoChanged, _cx: &mut Cx<'_>) {
        self.repos = msg.repos;
        self.repos_loaded = true;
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
