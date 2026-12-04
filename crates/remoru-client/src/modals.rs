//! モーダル（SCR-008 リポジトリ登録・SCR-009 ワークツリー作成・SCR-010 削除確認・共通動作）の状態。
//! **U2 が埋める**。担当ファイル：このファイル・`view/modals.rs`・`wire/modals.rs`・
//! `ui/modal.slint`・`ui/repo-add.slint`・`ui/tree-create.slint`・`ui/delete-confirm.slint`。

use remoru_protocol::ErrorBody;
use remoru_protocol::repo::{RepoAddResponse, RepoCloneProgress, WorktreeInfo};

use crate::main_model::Cx;
use crate::sidebar::Sidebar;
use crate::thread::Thread;

/// 開いているモーダル。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ModalKind {
    #[default]
    None,
    RepoAdd,
    TreeCreate {
        repo_id: String,
    },
    DeleteRepo {
        repo_id: String,
    },
    DeleteTree {
        session_id: String,
    },
    /// SCR-007（決 9：#21 では単独のモーダルで出す）
    AiSignin,
}

#[derive(Debug, Clone, Default)]
pub struct Modals {
    pub open: ModalKind,
}

impl Modals {
    /// `repo.cloneProgress`（開いている登録モーダルの進捗・自動で閉じる）。
    pub fn on_clone_progress(
        &mut self,
        _msg: &RepoCloneProgress,
        _sidebar: &mut Sidebar,
        _cx: &mut Cx<'_>,
    ) {
    }

    /// `repo.add` の応答。
    pub fn on_repo_add(
        &mut self,
        _res: Result<RepoAddResponse, ErrorBody>,
        _sidebar: &mut Sidebar,
        _cx: &mut Cx<'_>,
    ) {
    }

    /// `repo.delete` の応答。
    pub fn on_repo_delete(
        &mut self,
        _repo_id: &str,
        _res: Result<(), ErrorBody>,
        _sidebar: &mut Sidebar,
        _thread: &mut Thread,
        _cx: &mut Cx<'_>,
    ) {
    }

    /// `tree.create` の応答（`SESSION_EXISTS` なら「既存セッションを開く」）。
    pub fn on_tree_create(
        &mut self,
        _repo_id: &str,
        _res: Result<WorktreeInfo, ErrorBody>,
        _sidebar: &mut Sidebar,
        _cx: &mut Cx<'_>,
    ) {
    }

    /// `tree.delete` の応答。
    pub fn on_tree_delete(
        &mut self,
        _session_id: &str,
        _res: Result<(), ErrorBody>,
        _sidebar: &mut Sidebar,
        _thread: &mut Thread,
        _cx: &mut Cx<'_>,
    ) {
    }
}
