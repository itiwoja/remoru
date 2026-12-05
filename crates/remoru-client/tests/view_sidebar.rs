use remoru_client::{
    app::AppModel,
    config::{Config, Language},
    sidebar::Selection,
    view::sidebar::display_rows,
};
use remoru_protocol::{
    HarnessKind,
    repo::{RepoInfo, RepoStatus, WorktreeInfo},
};

#[test]
fn tree_rows_show_name_branch_and_selection() {
    let mut app = AppModel::new(Config::default(), Language::Ja);
    app.main.sidebar.repos.push(RepoInfo {
        repo_id: "r".into(),
        name: "web".into(),
        default_branch: "main".into(),
        harness: HarnessKind::Pi,
        status: RepoStatus::Ready,
    });
    app.main.sidebar.expanded.insert("r".into());
    app.main.sidebar.trees.insert(
        "r".into(),
        vec![WorktreeInfo {
            branch: "fix/login".into(),
            is_main: false,
            session_id: Some("s".into()),
        }],
    );
    app.main.sidebar.selected = Some(Selection {
        repo_id: "r".into(),
        session_id: "s".into(),
    });
    let rows = display_rows(&app);
    assert_eq!(rows[1].name, "fix/login");
    assert_eq!(rows[1].branch, "fix/login");
    assert!(rows[1].selected);
}
