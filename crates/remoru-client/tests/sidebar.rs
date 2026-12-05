use remoru_client::sidebar::{Selection, Sidebar};
use remoru_client::{config::Config, conn::IdGen, main_model::Cx, rpc::RequestTracker};

fn context<'a>(tracker: &'a mut RequestTracker, config: &'a mut Config) -> Cx<'a> {
    Cx {
        tracker,
        config,
        now_ms: 0,
        effects: vec![],
    }
}

#[test]
fn expand_repo_requests_tree_list_once() {
    let mut tracker = RequestTracker::new(IdGen::default());
    let mut config = Config::default();
    let mut cx = context(&mut tracker, &mut config);
    let mut sidebar = Sidebar::default();
    sidebar.expand_repo("r", &mut cx);
    sidebar.expand_repo("r", &mut cx);
    assert_eq!(cx.effects.len(), 1);
}

#[test]
fn select_worktree_bumps_gen_and_requests_hist_load() {
    let mut tracker = RequestTracker::new(IdGen::default());
    let mut config = Config::default();
    let mut cx = context(&mut tracker, &mut config);
    let mut sidebar = Sidebar::default();
    sidebar.select_worktree("r", "s", &mut cx);
    assert_eq!(
        sidebar.selected,
        Some(Selection {
            repo_id: "r".into(),
            session_id: "s".into()
        })
    );
    assert_eq!(sidebar.load_gen(), 1);
    assert_eq!(cx.effects.len(), 1);
}

#[test]
fn repo_changed_replaces_list_keeps_selection() {
    use remoru_protocol::repo::RepoChanged;
    let mut tracker = RequestTracker::new(IdGen::default());
    let mut config = Config::default();
    let mut cx = context(&mut tracker, &mut config);
    let mut sidebar = Sidebar::default();
    sidebar.selected = Some(Selection {
        repo_id: "r".into(),
        session_id: "s".into(),
    });
    sidebar.on_repo_changed(RepoChanged { repos: vec![] }, &mut cx);
    assert_eq!(sidebar.selected.as_ref().unwrap().session_id, "s");
    assert!(sidebar.repos.is_empty());
}

#[test]
fn welcome_requests_repo_list() {
    let mut tracker = RequestTracker::new(IdGen::default());
    let mut config = Config::default();
    let mut cx = context(&mut tracker, &mut config);
    Sidebar::default().reload(&mut cx);
    assert!(
        matches!(&cx.effects[0], remoru_client::app::Effect::Send { kind, .. } if kind == "repo.list")
    );
}

#[test]
fn stale_hist_load_for_old_gen_dropped() {
    let mut tracker = RequestTracker::new(IdGen::default());
    let mut config = Config::default();
    let mut cx = context(&mut tracker, &mut config);
    let mut sidebar = Sidebar::default();
    sidebar.select_worktree("r", "a", &mut cx);
    let old = sidebar.load_gen();
    sidebar.select_worktree("r", "b", &mut cx);
    assert!(!sidebar.accepts_history("a", old));
    assert!(sidebar.accepts_history("b", sidebar.load_gen()));
}

#[test]
fn cloning_repo_row_shows_status() {
    use remoru_client::{app::AppModel, config::Language, view::sidebar::display_rows};
    use remoru_protocol::repo::{RepoInfo, RepoStatus};
    let mut app = AppModel::new(Config::default(), Language::En);
    app.main.sidebar.repos.push(RepoInfo {
        repo_id: "r".into(),
        name: "project".into(),
        default_branch: "main".into(),
        harness: remoru_protocol::HarnessKind::Pi,
        status: RepoStatus::Cloning,
    });
    assert!(
        display_rows(&app)[0]
            .status
            .contains(&remoru_client::i18n::text(Language::En, "repo.cloning"))
    );
}

#[test]
fn row_actions_follow_repo_status_and_main_worktree() {
    use remoru_client::{app::AppModel, config::Language, view::sidebar::display_rows};
    use remoru_protocol::repo::{RepoInfo, RepoStatus, WorktreeInfo};
    let mut app = AppModel::new(Config::default(), Language::En);
    app.main.sidebar.repos.push(RepoInfo {
        repo_id: "r".into(),
        name: "project".into(),
        default_branch: "main".into(),
        harness: remoru_protocol::HarnessKind::Pi,
        status: RepoStatus::Cloning,
    });
    app.main.sidebar.expanded.insert("r".into());
    app.main.sidebar.trees.insert(
        "r".into(),
        vec![
            WorktreeInfo {
                branch: "main".into(),
                is_main: true,
                session_id: Some("main".into()),
            },
            WorktreeInfo {
                branch: "feature".into(),
                is_main: false,
                session_id: Some("feature".into()),
            },
        ],
    );
    let rows = display_rows(&app);
    assert!(!rows[0].can_add && !rows[0].can_delete);
    assert!(!rows[1].can_delete && rows[2].can_delete);
    app.main.sidebar.repos[0].status = RepoStatus::Failed;
    let rows = display_rows(&app);
    assert!(!rows[0].can_add && rows[0].can_delete);
    assert!(
        rows[0]
            .status
            .contains(&remoru_client::i18n::text(Language::En, "repo.cloneFailed"))
    );
    app.main.sidebar.repos[0].status = RepoStatus::Ready;
    let rows = display_rows(&app);
    assert!(rows[0].can_add && rows[0].can_delete);
}
