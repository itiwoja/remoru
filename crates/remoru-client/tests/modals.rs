use remoru_client::modals::{ModalKind, Modals, derive_repo_name};

#[test]
fn derive_repo_name_from_https_and_ssh_urls() {
    assert_eq!(
        derive_repo_name("https://github.com/a/project.git"),
        Some("project".into())
    );
    assert_eq!(
        derive_repo_name("git@github.com:a/project.git"),
        Some("project".into())
    );
    assert_eq!(derive_repo_name("not a url"), None);
}

#[test]
fn modal_close_returns_focus_target() {
    let mut modal = Modals::default();
    modal.show(ModalKind::RepoAdd, "add-repo");
    assert_eq!(modal.close().as_deref(), Some("add-repo"));
    assert_eq!(modal.open, ModalKind::None);
}

#[test]
fn invalid_url_and_duplicate_rejected_without_send() {
    use remoru_client::{
        config::Config, conn::IdGen, main_model::Cx, rpc::RequestTracker, sidebar::Sidebar,
    };
    let mut tracker = RequestTracker::new(IdGen::default());
    let mut config = Config::default();
    let mut cx = Cx {
        tracker: &mut tracker,
        config: &mut config,
        now_ms: 0,
        effects: vec![],
    };
    let mut modal = Modals::default();
    assert!(!modal.submit_repo(
        "bad url",
        remoru_protocol::HarnessKind::Pi,
        &Sidebar::default(),
        &mut cx
    ));
    let mut sidebar = Sidebar::default();
    sidebar.repos.push(remoru_protocol::repo::RepoInfo {
        repo_id: "r".into(),
        name: "project".into(),
        default_branch: "main".into(),
        harness: remoru_protocol::HarnessKind::Pi,
        status: remoru_protocol::repo::RepoStatus::Ready,
    });
    assert!(!modal.submit_repo(
        "https://example.com/user/project.git",
        remoru_protocol::HarnessKind::Pi,
        &sidebar,
        &mut cx
    ));
    assert!(cx.effects.is_empty());
}

#[test]
fn clone_progress_updates_and_ready_closes_modal() {
    use remoru_client::{
        config::Config, conn::IdGen, main_model::Cx, rpc::RequestTracker, sidebar::Sidebar,
    };
    use remoru_protocol::repo::{ClonePhase, RepoCloneProgress};
    let mut tracker = RequestTracker::new(IdGen::default());
    let mut config = Config::default();
    let mut cx = Cx {
        tracker: &mut tracker,
        config: &mut config,
        now_ms: 0,
        effects: vec![],
    };
    let mut modal = Modals::default();
    modal.show(ModalKind::RepoAdd, "add");
    modal.pending_clone = Some("r".into());
    let mut sidebar = Sidebar::default();
    modal.on_clone_progress(
        &RepoCloneProgress {
            repo_id: "r".into(),
            phase: ClonePhase::Receiving,
            received_bytes: 42,
            message: None,
        },
        &mut sidebar,
        &mut cx,
    );
    assert_eq!(modal.progress.as_ref().unwrap().received_bytes, 42);
    modal.on_clone_progress(
        &RepoCloneProgress {
            repo_id: "r".into(),
            phase: ClonePhase::Done,
            received_bytes: 42,
            message: None,
        },
        &mut sidebar,
        &mut cx,
    );
    assert_eq!(modal.open, ModalKind::None);
}

#[test]
fn clone_failed_shows_reason_and_retry() {
    use remoru_client::{
        config::Config, conn::IdGen, main_model::Cx, rpc::RequestTracker, sidebar::Sidebar,
    };
    use remoru_protocol::{CloneFailedDetails, ErrorBody, ErrorCode, ErrorDetails};
    let mut tracker = RequestTracker::new(IdGen::default());
    let mut config = Config::default();
    let mut cx = Cx {
        tracker: &mut tracker,
        config: &mut config,
        now_ms: 0,
        effects: vec![],
    };
    let mut modal = Modals::default();
    modal.show(ModalKind::RepoAdd, "add");
    modal.on_repo_add(
        Err(ErrorBody {
            code: ErrorCode::CloneFailed,
            message: "failed".into(),
            details: Some(ErrorDetails::CloneFailed(CloneFailedDetails {
                reason: "network".into(),
            })),
        }),
        &mut Sidebar::default(),
        &mut cx,
    );
    assert_eq!(modal.error.as_deref(), Some("network"));
    assert!(modal.retry_available);
}

#[test]
fn tree_create_session_exists_offers_open_existing() {
    use remoru_client::{
        config::Config, conn::IdGen, main_model::Cx, rpc::RequestTracker, sidebar::Sidebar,
    };
    use remoru_protocol::{ErrorBody, ErrorCode, ErrorDetails, SessionExistsDetails};
    let mut tracker = RequestTracker::new(IdGen::default());
    let mut config = Config::default();
    let mut cx = Cx {
        tracker: &mut tracker,
        config: &mut config,
        now_ms: 0,
        effects: vec![],
    };
    let mut modal = Modals::default();
    modal.show(
        ModalKind::TreeCreate {
            repo_id: "r".into(),
        },
        "create",
    );
    modal.on_tree_create(
        "r",
        Err(ErrorBody {
            code: ErrorCode::SessionExists,
            message: "exists".into(),
            details: Some(ErrorDetails::SessionExists(SessionExistsDetails {
                session_id: "s".into(),
            })),
        }),
        &mut Sidebar::default(),
        &mut remoru_client::thread::Thread::default(),
        &mut cx,
    );
    assert_eq!(modal.existing_session.as_deref(), Some("s"));
}

#[test]
fn deleting_selected_worktree_clears_selection() {
    use remoru_client::{
        config::Config,
        conn::IdGen,
        main_model::Cx,
        rpc::RequestTracker,
        sidebar::{Selection, Sidebar},
        thread::Thread,
    };
    let mut tracker = RequestTracker::new(IdGen::default());
    let mut config = Config::default();
    let mut cx = Cx {
        tracker: &mut tracker,
        config: &mut config,
        now_ms: 0,
        effects: vec![],
    };
    let mut sidebar = Sidebar::default();
    sidebar.selected = Some(Selection {
        repo_id: "r".into(),
        session_id: "s".into(),
    });
    let mut modal = Modals::default();
    modal.show(
        ModalKind::DeleteTree {
            session_id: "s".into(),
        },
        "delete",
    );
    modal.on_tree_delete("s", Ok(()), &mut sidebar, &mut Thread::default(), &mut cx);
    assert!(sidebar.selected.is_none());
    assert_eq!(sidebar.load_gen(), 1);
}

#[test]
fn delete_confirm_texts_and_requests_for_repo_and_tree() {
    use remoru_client::{
        app::Effect, config::Config, conn::IdGen, main_model::Cx, rpc::RequestTracker,
    };
    let mut tracker = RequestTracker::new(IdGen::default());
    let mut config = Config::default();
    let mut cx = Cx {
        tracker: &mut tracker,
        config: &mut config,
        now_ms: 0,
        effects: vec![],
    };
    let mut modal = Modals::default();
    modal.show(
        ModalKind::DeleteRepo {
            repo_id: "r".into(),
        },
        "repo",
    );
    assert_eq!(
        modal.delete_text_keys(),
        Some(("repo.deleteTitle", "repo.deleteWarning"))
    );
    modal.submit_delete(&mut cx);
    assert!(
        matches!(&cx.effects[0], Effect::Send { kind, data, .. } if kind == "repo.delete" && data["repoId"] == "r")
    );
    modal.show(
        ModalKind::DeleteTree {
            session_id: "s".into(),
        },
        "tree",
    );
    assert_eq!(
        modal.delete_text_keys(),
        Some(("tree.deleteTitle", "tree.deleteWarning"))
    );
    modal.submit_delete(&mut cx);
    assert!(
        matches!(&cx.effects[1], Effect::Send { kind, data, .. } if kind == "tree.delete" && data["sessionId"] == "s")
    );
}

#[test]
fn tree_create_clears_previous_history_before_loading_new_session() {
    use remoru_client::{
        config::Config, conn::IdGen, main_model::Cx, rpc::RequestTracker, sidebar::Sidebar,
        thread::Thread,
    };
    use remoru_protocol::repo::WorktreeInfo;
    let mut tracker = RequestTracker::new(IdGen::default());
    let mut config = Config::default();
    let mut cx = Cx {
        tracker: &mut tracker,
        config: &mut config,
        now_ms: 0,
        effects: vec![],
    };
    let mut modal = Modals::default();
    modal.show(
        ModalKind::TreeCreate {
            repo_id: "r".into(),
        },
        "create",
    );
    let mut sidebar = Sidebar::default();
    let mut thread = Thread {
        has_more: true,
        ..Thread::default()
    };
    thread.history.push(serde_json::from_value(serde_json::json!({"seq":1,"role":"user","kind":"chat","content":"old","status":"complete","createdAt":""})).unwrap());
    modal.on_tree_create(
        "r",
        Ok(WorktreeInfo {
            branch: "new".into(),
            is_main: false,
            session_id: Some("new".into()),
        }),
        &mut sidebar,
        &mut thread,
        &mut cx,
    );
    assert!(thread.history.is_empty());
    assert!(!thread.has_more);
}
