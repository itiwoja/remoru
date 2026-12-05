use remoru_client::app::AppModel;
use remoru_client::config::{Config, Language};
use remoru_client::conn::ConnEvent;
use remoru_protocol::conn::ConnWelcome;
use remoru_protocol::repo::{RepoInfo, RepoStatus, WorktreeInfo};
use remoru_protocol::{Envelope, HarnessKind, PROTOCOL_VERSION};
use serde_json::{Value, json};

fn env(kind: &str, data: Value) -> Envelope {
    Envelope {
        v: PROTOCOL_VERSION,
        id: "host".into(),
        kind: kind.into(),
        r#ref: None,
        seq: None,
        data,
        error: None,
    }
}

fn welcome() -> ConnWelcome {
    ConnWelcome {
        host_version: "0.1.0".into(),
        current_seq: 0,
        capabilities: vec![],
        active_runs: vec![],
    }
}

fn model_with_thread() -> AppModel {
    let mut app = AppModel::new(Config::default(), Language::En);
    app.main.sidebar.repos.push(RepoInfo {
        repo_id: "repo".into(),
        name: "project".into(),
        default_branch: "main".into(),
        harness: HarnessKind::Pi,
        status: RepoStatus::Ready,
    });
    app.main.sidebar.trees.insert(
        "repo".into(),
        vec![WorktreeInfo {
            session_id: Some("s".into()),
            branch: "feat-x".into(),
            is_main: false,
        }],
    );
    app
}

fn run_chunk(app: &mut AppModel, run: &str) {
    app.on_event(&ConnEvent::Message(env(
        "chat.chunk",
        json!({"sessionId":"s","runId":run,"part":{"kind":"text","text":"hi"}}),
    )));
}

fn done(app: &mut AppModel, run: &str, status: &str) {
    app.on_event(&ConnEvent::Message(env(
        "chat.done",
        json!({"sessionId":"s","runId":run,"status":status,"usage":null,"truncated":false}),
    )));
}

#[test]
fn inactive_completion_notifies_once_per_run_with_thread_name() {
    let mut app = model_with_thread();
    app.main.window_active = false;
    run_chunk(&mut app, "r1");
    done(&mut app, "r1", "completed");
    let list = app.main.take_notifications();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].session_id, "s");
    assert_eq!(list[0].run_id, "r1");
    assert_eq!(list[0].thread_label, "feat-x");
    done(&mut app, "r1", "completed");
    assert!(app.main.take_notifications().is_empty());
    assert!(app.main.take_notifications().is_empty());
}

#[test]
fn failed_notifies_but_aborted_and_active_window_do_not() {
    let mut app = model_with_thread();
    app.main.window_active = false;
    run_chunk(&mut app, "r1");
    done(&mut app, "r1", "failed");
    assert_eq!(app.main.take_notifications().len(), 1);
    run_chunk(&mut app, "r2");
    done(&mut app, "r2", "aborted");
    assert!(app.main.take_notifications().is_empty());
    app.main.window_active = true;
    run_chunk(&mut app, "r3");
    done(&mut app, "r3", "completed");
    assert!(app.main.take_notifications().is_empty());
}

#[test]
fn replayed_done_during_resync_and_unknown_runs_do_not_notify() {
    let mut app = model_with_thread();
    app.main.window_active = false;
    // 通常の接続のあとの再接続：welcome から resync 完了までに届いた chat.done は再送
    run_chunk(&mut app, "r1");
    app.on_event(&ConnEvent::Welcome {
        welcome: welcome(),
        reconnect: true,
    });
    done(&mut app, "r1", "completed");
    assert!(app.main.take_notifications().is_empty());
    app.on_event(&ConnEvent::ResyncDone { last_seq: 1 });
    // この接続で見ていない run の done も出さない
    done(&mut app, "unknown", "completed");
    assert!(app.main.take_notifications().is_empty());
    // resync が終われば通常どおり出る
    run_chunk(&mut app, "r2");
    done(&mut app, "r2", "completed");
    assert_eq!(app.main.take_notifications().len(), 1);
}

#[test]
fn shell_exit_does_not_notify() {
    let mut app = model_with_thread();
    app.main.window_active = false;
    app.on_event(&ConnEvent::Message(env(
        "shell.exit",
        json!({"sessionId":"s","runId":"sh","status":"exited","exitCode":0,"truncated":false}),
    )));
    assert!(app.main.take_notifications().is_empty());
}

#[test]
fn thread_label_falls_back_to_session_id_and_main_uses_repo_name() {
    let mut app = model_with_thread();
    app.main.sidebar.trees.get_mut("repo").unwrap()[0].is_main = true;
    assert_eq!(app.main.thread_label("s"), "project");
    assert_eq!(app.main.thread_label("zzz"), "zzz");
}

#[test]
fn notification_click_selects_the_thread_and_expands_its_repo() {
    use remoru_client::app::Effect;
    let mut app = model_with_thread();
    let effects = app.main.select_session("s", &mut app.config, 0);
    let selected = app.main.sidebar.selected.clone().unwrap();
    assert_eq!(
        (selected.repo_id.as_str(), selected.session_id.as_str()),
        ("repo", "s")
    );
    assert!(app.main.sidebar.expanded.contains("repo"));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Send { kind, .. } if kind == "hist.load"))
    );
    assert!(
        app.main
            .select_session("unknown", &mut app.config, 0)
            .is_empty()
    );
}

#[test]
fn run_still_active_at_welcome_notifies_when_it_finishes_before_resync_ends() {
    use remoru_protocol::conn::{ActiveRun, RunKind};
    let mut app = model_with_thread();
    app.main.window_active = false;
    run_chunk(&mut app, "r1");
    let mut w = welcome();
    w.active_runs = vec![ActiveRun {
        run_id: "r1".into(),
        session_id: "s".into(),
        kind: RunKind::Chat,
    }];
    app.on_event(&ConnEvent::Welcome {
        welcome: w,
        reconnect: true,
    });
    done(&mut app, "r1", "completed");
    assert_eq!(app.main.take_notifications().len(), 1);
}

#[test]
fn run_first_seen_during_resync_and_not_active_at_welcome_is_a_replay() {
    let mut app = model_with_thread();
    app.main.window_active = false;
    // chat.send が届いた直後に切断。切断中に完了した実行 R は追跡表にも welcome にも無い
    app.on_event(&ConnEvent::Welcome {
        welcome: welcome(),
        reconnect: true,
    });
    run_chunk(&mut app, "r9");
    done(&mut app, "r9", "completed");
    assert!(app.main.take_notifications().is_empty());
    app.on_event(&ConnEvent::ResyncDone { last_seq: 1 });
    run_chunk(&mut app, "r10");
    done(&mut app, "r10", "completed");
    assert_eq!(app.main.take_notifications().len(), 1);
}
