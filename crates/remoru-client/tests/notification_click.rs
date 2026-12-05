//! 通知クリックの決まり（`AppModel::open_notification_thread`）を、状態の組み合わせで確かめる。
use remoru_client::app::AppModel;
use remoru_client::config::{Config, HostEntry, Language};
use remoru_client::conn::{ConnCommand, ConnEvent};
use remoru_protocol::conn::ConnWelcome;
use remoru_protocol::repo::{RepoInfo, RepoStatus, WorktreeInfo};
use remoru_protocol::{Envelope, ErrorCode, HarnessKind, PROTOCOL_VERSION};

fn app() -> AppModel {
    let mut cfg = Config::default();
    for n in ["a", "b"] {
        cfg.remember_host(HostEntry {
            name: n.into(),
            address: format!("{n}:4649"),
            token: "t".into(),
        });
    }
    AppModel::new(cfg, Language::En)
}

fn welcome(app: &mut AppModel) {
    let effects = app.on_event(&ConnEvent::Welcome {
        welcome: ConnWelcome {
            host_version: "0.1.0".into(),
            current_seq: 0,
            capabilities: vec![],
            active_runs: vec![],
        },
        reconnect: false,
    });
    // Welcome の repo.list には答えておく（取得中のまま残さない）
    for id in effects.iter().filter_map(|e| match e {
        remoru_client::app::Effect::Send { id, kind, .. } if kind == "repo.list" => {
            Some(id.clone())
        }
        _ => None,
    }) {
        app.on_event(&ConnEvent::Message(Envelope {
            v: PROTOCOL_VERSION,
            id: "h".into(),
            kind: "repo.list".into(),
            r#ref: Some(id),
            seq: None,
            data: serde_json::json!({"repos":[{"repoId":"repo","name":"p","defaultBranch":"main","harness":"pi","status":"ready"}]}),
            error: None,
        }));
    }
}

/// 一覧が届いた状態にする（sessions はすべて 1 つのリポジトリの下）。
fn load_list(app: &mut AppModel, sessions: &[&str]) {
    app.main.sidebar.repos = vec![RepoInfo {
        repo_id: "repo".into(),
        name: "p".into(),
        default_branch: "main".into(),
        harness: HarnessKind::Pi,
        status: RepoStatus::Ready,
    }];
    app.main.sidebar.trees.insert(
        "repo".into(),
        sessions
            .iter()
            .map(|s| WorktreeInfo {
                session_id: Some((*s).into()),
                branch: (*s).into(),
                is_main: false,
            })
            .collect(),
    );
}

fn tick_event(app: &mut AppModel) {
    app.on_event(&ConnEvent::Message(Envelope {
        v: PROTOCOL_VERSION,
        id: "h".into(),
        kind: "unknown".into(),
        r#ref: None,
        seq: None,
        data: serde_json::Value::Null,
        error: None,
    }));
}

fn selected(app: &AppModel) -> Option<String> {
    app.main
        .sidebar
        .selected
        .as_ref()
        .map(|s| s.session_id.clone())
}

fn connect_command(c: &Option<ConnCommand>) -> Option<&str> {
    match c {
        Some(ConnCommand::Connect { address, .. }) => Some(address.as_str()),
        _ => None,
    }
}

#[test]
fn connected_and_listed_selects_immediately() {
    let mut app = app();
    app.switch_host("a").unwrap();
    welcome(&mut app);
    load_list(&mut app, &["s1"]);
    let (_, cmd) = app.open_notification_thread(Some("a"), "s1", 0);
    assert!(cmd.is_none());
    assert_eq!(selected(&app).as_deref(), Some("s1"));
}

#[test]
fn connected_but_not_listed_waits_then_applies_when_the_list_arrives() {
    let mut app = app();
    app.switch_host("a").unwrap();
    welcome(&mut app);
    let (_, cmd) = app.open_notification_thread(Some("a"), "s1", 0);
    assert!(cmd.is_none());
    assert_eq!(selected(&app), None);
    load_list(&mut app, &["s1"]);
    tick_event(&mut app);
    assert_eq!(selected(&app).as_deref(), Some("s1"));
}

#[test]
fn clicking_while_connecting_to_the_same_host_waits_and_the_last_click_wins() {
    let mut app = app();
    // 普通の切替で A へ接続中（Welcome 前）
    app.switch_host("a").unwrap();
    let (_, c1) = app.open_notification_thread(Some("a"), "s1", 0);
    let (_, c2) = app.open_notification_thread(Some("a"), "s2", 0);
    assert!(c1.is_none() && c2.is_none(), "接続中は張り直さない");
    welcome(&mut app);
    load_list(&mut app, &["s1", "s2"]);
    tick_event(&mut app);
    assert_eq!(selected(&app).as_deref(), Some("s2"));
}

#[test]
fn other_host_switches_and_applies_after_the_new_connection_lists() {
    let mut app = app();
    app.switch_host("a").unwrap();
    welcome(&mut app);
    let (_, cmd) = app.open_notification_thread(Some("b"), "s1", 0);
    assert_eq!(connect_command(&cmd), Some("b:4649"));
    welcome(&mut app);
    load_list(&mut app, &["s1"]);
    tick_event(&mut app);
    assert_eq!(selected(&app).as_deref(), Some("s1"));
}

#[test]
fn after_auth_failure_on_the_current_host_it_reconnects() {
    let mut app = app();
    app.switch_host("a").unwrap();
    app.on_event(&ConnEvent::Denied(ErrorCode::AuthFailed));
    let (_, cmd) = app.open_notification_thread(Some("a"), "s1", 0);
    assert_eq!(connect_command(&cmd), Some("a:4649"));
}

#[test]
fn a_click_during_a_switch_to_another_host_reconnects_to_the_clicked_host() {
    let mut app = app();
    app.switch_host("a").unwrap();
    welcome(&mut app);
    app.switch_host("b").unwrap(); // B へ接続中
    let (_, cmd) = app.open_notification_thread(Some("a"), "s1", 0);
    assert_eq!(connect_command(&cmd), Some("a:4649"));
    welcome(&mut app);
    load_list(&mut app, &["s1"]);
    tick_event(&mut app);
    assert_eq!(selected(&app).as_deref(), Some("s1"));
}

fn tree_requests(effects: &[remoru_client::app::Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| match e {
            remoru_client::app::Effect::Send { id, kind, .. } if kind == "tree.list" => {
                Some(id.clone())
            }
            _ => None,
        })
        .collect()
}

#[test]
fn disconnect_while_the_tree_list_is_loading_refetches_it_on_reconnect() {
    let mut app = app();
    app.switch_host("a").unwrap();
    welcome(&mut app);
    // repo.list は届いたが、tree.list はまだ（通知クリックが展開を要求した）
    app.main.sidebar.repos = vec![RepoInfo {
        repo_id: "repo".into(),
        name: "p".into(),
        default_branch: "main".into(),
        harness: HarnessKind::Pi,
        status: RepoStatus::Ready,
    }];
    let (effects, _) = app.open_notification_thread(Some("a"), "s1", 0);
    assert_eq!(tree_requests(&effects).len(), 1);
    // 応答の前に切断 → 再接続
    app.on_event(&ConnEvent::Closed);
    let effects = app.on_event(&ConnEvent::Welcome {
        welcome: ConnWelcome {
            host_version: "0.1.0".into(),
            current_seq: 0,
            capabilities: vec![],
            active_runs: vec![],
        },
        reconnect: true,
    });
    let ids = tree_requests(&effects);
    assert_eq!(ids.len(), 1, "展開済みで未取得のツリーは取り直す");
    app.main.sidebar.repos = vec![RepoInfo {
        repo_id: "repo".into(),
        name: "p".into(),
        default_branch: "main".into(),
        harness: HarnessKind::Pi,
        status: RepoStatus::Ready,
    }];
    app.on_event(&ConnEvent::Message(Envelope {
        v: PROTOCOL_VERSION,
        id: "h".into(),
        kind: "tree.list".into(),
        r#ref: Some(ids[0].clone()),
        seq: None,
        data: serde_json::json!({"worktrees":[{"branch":"s1","isMain":false,"sessionId":"s1"}]}),
        error: None,
    }));
    assert_eq!(selected(&app).as_deref(), Some("s1"));
}

#[test]
fn clicking_again_after_a_failed_tree_list_requests_it_again() {
    let mut app = app();
    app.switch_host("a").unwrap();
    welcome(&mut app);
    app.main.sidebar.repos = vec![RepoInfo {
        repo_id: "repo".into(),
        name: "p".into(),
        default_branch: "main".into(),
        harness: HarnessKind::Pi,
        status: RepoStatus::Ready,
    }];
    let (effects, _) = app.open_notification_thread(Some("a"), "s1", 0);
    let first = tree_requests(&effects);
    assert_eq!(first.len(), 1);
    // tree.list がエラーで失敗（接続は生きている）
    app.on_event(&ConnEvent::Message(Envelope {
        v: PROTOCOL_VERSION,
        id: "h".into(),
        kind: "tree.list".into(),
        r#ref: Some(first[0].clone()),
        seq: None,
        data: serde_json::Value::Null,
        error: Some(remoru_protocol::ErrorBody {
            code: ErrorCode::Internal,
            message: "failed".into(),
            details: None,
        }),
    }));
    assert_eq!(selected(&app), None);
    // 同じ通知を押し直す → 再要求される
    let (effects, _) = app.open_notification_thread(Some("a"), "s1", 0);
    let second = tree_requests(&effects);
    assert_eq!(second.len(), 1, "展開済みでも未取得なら取り直す");
    app.on_event(&ConnEvent::Message(Envelope {
        v: PROTOCOL_VERSION,
        id: "h".into(),
        kind: "tree.list".into(),
        r#ref: Some(second[0].clone()),
        seq: None,
        data: serde_json::json!({"worktrees":[{"branch":"s1","isMain":false,"sessionId":"s1"}]}),
        error: None,
    }));
    assert_eq!(selected(&app).as_deref(), Some("s1"));
}

fn reply(
    app: &mut AppModel,
    kind: &str,
    id: &str,
    data: serde_json::Value,
    failed: bool,
) -> Vec<remoru_client::app::Effect> {
    app.on_event(&ConnEvent::Message(Envelope {
        v: PROTOCOL_VERSION,
        id: "h".into(),
        kind: kind.into(),
        r#ref: Some(id.into()),
        seq: None,
        data,
        error: failed.then(|| remoru_protocol::ErrorBody {
            code: ErrorCode::Internal,
            message: "failed".into(),
            details: None,
        }),
    }))
}

fn requests(effects: &[remoru_client::app::Effect], kind: &str) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| match e {
            remoru_client::app::Effect::Send { id, kind: k, .. } if k == kind => Some(id.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn clicking_again_after_a_failed_repo_list_requests_everything_again() {
    let mut app = app();
    app.switch_host("a").unwrap();
    // Welcome の repo.list は応答が来ないまま失敗する（このテストでは Welcome の要求を捨てる）
    let effects = app.on_event(&ConnEvent::Welcome {
        welcome: ConnWelcome {
            host_version: "0.1.0".into(),
            current_seq: 0,
            capabilities: vec![],
            active_runs: vec![],
        },
        reconnect: false,
    });
    let first = requests(&effects, "repo.list");
    assert_eq!(first.len(), 1);
    reply(
        &mut app,
        "repo.list",
        &first[0],
        serde_json::Value::Null,
        true,
    );
    assert!(app.main.sidebar.repos.is_empty());
    // 押し直す → repo.list が再要求される
    let (effects, _) = app.open_notification_thread(Some("a"), "s1", 0);
    let second = requests(&effects, "repo.list");
    assert_eq!(second.len(), 1, "未取得で要求待ちでもない一覧は取り直す");
    let effects = reply(
        &mut app,
        "repo.list",
        &second[0],
        serde_json::json!({"repos":[{"repoId":"repo","name":"p","defaultBranch":"main","harness":"pi","status":"ready"}]}),
        false,
    );
    // 一覧が届いたら tree.list を要求する
    let trees = requests(&effects, "tree.list");
    assert_eq!(trees.len(), 1);
    reply(
        &mut app,
        "tree.list",
        &trees[0],
        serde_json::json!({"worktrees":[{"branch":"s1","isMain":false,"sessionId":"s1"}]}),
        false,
    );
    assert_eq!(selected(&app).as_deref(), Some("s1"));
}

const REPO: &str = r#"{"repos":[{"repoId":"repo","name":"p","defaultBranch":"main","harness":"pi","status":"ready"}]}"#;

fn trees_json(sessions: &[&str]) -> serde_json::Value {
    serde_json::json!({"worktrees": sessions.iter().map(|s| serde_json::json!({"branch": s, "isMain": false, "sessionId": s})).collect::<Vec<_>>()})
}

#[test]
fn stale_cached_tree_is_refetched_once_and_the_new_thread_is_selected() {
    let mut app = app();
    app.switch_host("a").unwrap();
    welcome(&mut app);
    load_list(&mut app, &["old"]); // 古いキャッシュ
    let (effects, _) = app.open_notification_thread(Some("a"), "new", 0);
    let repo = requests(&effects, "repo.list");
    let trees = requests(&effects, "tree.list");
    assert_eq!(
        (repo.len(), trees.len()),
        (1, 1),
        "キャッシュに無ければ取り直す"
    );
    assert_eq!(selected(&app), None);
    reply(
        &mut app,
        "repo.list",
        &repo[0],
        serde_json::from_str(REPO).unwrap(),
        false,
    );
    reply(
        &mut app,
        "tree.list",
        &trees[0],
        trees_json(&["old", "new"]),
        false,
    );
    assert_eq!(selected(&app).as_deref(), Some("new"));
}

#[test]
fn a_session_missing_even_after_the_refetch_is_dropped_and_clicking_again_refetches_once_more() {
    let mut app = app();
    app.switch_host("a").unwrap();
    welcome(&mut app);
    load_list(&mut app, &["old"]);
    let (effects, _) = app.open_notification_thread(Some("a"), "gone", 0);
    let repo = requests(&effects, "repo.list");
    let trees = requests(&effects, "tree.list");
    reply(
        &mut app,
        "repo.list",
        &repo[0],
        serde_json::from_str(REPO).unwrap(),
        false,
    );
    let effects = reply(
        &mut app,
        "tree.list",
        &trees[0],
        trees_json(&["old"]),
        false,
    );
    assert!(
        requests(&effects, "tree.list").is_empty(),
        "取り直しは 1 回だけ"
    );
    // 選択待ちは消えている（取り直しは 1 回だけ）
    let effects = app.on_event(&ConnEvent::Message(Envelope {
        v: PROTOCOL_VERSION,
        id: "h".into(),
        kind: "unknown".into(),
        r#ref: None,
        seq: None,
        data: serde_json::Value::Null,
        error: None,
    }));
    assert!(requests(&effects, "tree.list").is_empty());
    assert_eq!(selected(&app), None);
    // 押し直すと、印が戻ってもう 1 回取り直す
    let (effects, _) = app.open_notification_thread(Some("a"), "gone", 0);
    assert_eq!(requests(&effects, "tree.list").len(), 1);
}
