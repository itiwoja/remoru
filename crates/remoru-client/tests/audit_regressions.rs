use remoru_client::{
    app::{AppModel, Effect},
    config::{ChatPref, Config, Language},
    main_model::Cx,
    rpc::ReqKind,
    sidebar::Selection,
    ui::{AppWindow, ThreadState},
    view,
};
use remoru_protocol::{Envelope, ErrorBody, ErrorCode, HarnessKind, PROTOCOL_VERSION};
use serde_json::{Value, json};
use slint::{ComponentHandle, Model};

fn message(
    kind: &str,
    reference: Option<String>,
    data: Value,
    error: Option<ErrorBody>,
) -> Envelope {
    Envelope {
        v: PROTOCOL_VERSION,
        id: "host".into(),
        kind: kind.into(),
        r#ref: reference,
        seq: None,
        data,
        error,
    }
}
fn failure(code: ErrorCode) -> Option<ErrorBody> {
    Some(ErrorBody {
        code,
        message: "failed".into(),
        details: None,
    })
}
fn submit(model: &mut AppModel, session: &str, harness: HarnessKind, text: &str) -> String {
    model.main.composer.set_draft(session, text);
    let mut cx = Cx {
        tracker: &mut model.main.tracker,
        config: &mut model.config,
        now_ms: 0,
        effects: vec![],
    };
    model.main.composer.submit_with_pref(
        session,
        true,
        &model.main.thread,
        &mut cx,
        Some(ChatPref {
            harness,
            model: "anthropic/model".into(),
            effort: None,
        }),
    );
    match &cx.effects[0] {
        Effect::Send { id, .. } => id.clone(),
        _ => unreachable!(),
    }
}
/// 画面の入力欄と同じく、そのセッションで選んだハーネスを設定に保存する。
fn save_pref(model: &mut AppModel, session: &str, harness: HarnessKind) {
    model.config.set_chat_pref(
        session,
        ChatPref {
            harness,
            model: "anthropic/model".into(),
            effort: None,
        },
    );
}
fn receive(model: &mut AppModel, env: Envelope) {
    model.main.on_message(&env, &mut model.config, 1);
}

#[test]
fn failed_history_and_signin_recover_through_screen_message_path() {
    slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            mock_time: true,
            threading: false,
            renderer_name: Some("software".into()),
        },
    )))
    .unwrap();
    let window = AppWindow::new().unwrap();
    let mut model = AppModel::new(Config::default(), Language::En);
    model.main.sidebar.selected = Some(Selection {
        repo_id: "repo".into(),
        session_id: "s".into(),
    });
    save_pref(&mut model, "s", HarnessKind::Pi);
    save_pref(&mut model, "other", HarnessKind::Opencode);
    let mut cleared = Vec::new();
    for event in [true, false] {
        let id = submit(&mut model, "s", HarnessKind::Pi, "hello");
        receive(
            &mut model,
            message(
                "chat.send",
                Some(id),
                json!({}),
                failure(ErrorCode::HarnessNotSignedIn),
            ),
        );
        assert!(model.main.thread.chat_outcomes.contains_key("s"));
        let reference = if event {
            None
        } else {
            Some(model.main.tracker.issue(ReqKind::AiSigninStatus, 0))
        };
        receive(
            &mut model,
            message(
                "ai.signin.status",
                reference,
                json!({"statuses":[{"harness":"pi","provider":"anthropic","signedIn":true}]}),
                None,
            ),
        );
        cleared.push(!model.main.thread.chat_outcomes.contains_key("s"));
    }
    let other_id = submit(&mut model, "other", HarnessKind::Opencode, "other");
    receive(
        &mut model,
        message(
            "chat.send",
            Some(other_id),
            json!({}),
            failure(ErrorCode::HarnessNotSignedIn),
        ),
    );
    receive(
        &mut model,
        message(
            "ai.signin.status",
            None,
            json!({"statuses":[{"harness":"pi","provider":null,"signedIn":true}]}),
            None,
        ),
    );
    assert!(model.main.thread.chat_outcomes.contains_key("other"));
    receive(
        &mut model,
        message(
            "ai.signin.status",
            None,
            json!({"statuses":[{"harness":"opencode","provider":null,"signedIn":true}]}),
            failure(ErrorCode::Internal),
        ),
    );
    assert!(model.main.thread.chat_outcomes.contains_key("other"));
    receive(
        &mut model,
        message(
            "ai.signin.status",
            None,
            json!({"statuses":[{"harness":"opencode","provider":null,"signedIn":true}]}),
            None,
        ),
    );
    assert!(!model.main.thread.chat_outcomes.contains_key("other"));
    let id = submit(&mut model, "other", HarnessKind::Opencode, "retry");
    receive(
        &mut model,
        message(
            "chat.send",
            Some(id),
            json!({}),
            failure(ErrorCode::Internal),
        ),
    );
    receive(
        &mut model,
        message(
            "ai.signin.status",
            None,
            json!({"statuses":[{"harness":"opencode","provider":null,"signedIn":true}]}),
            None,
        ),
    );
    assert!(model.main.thread.chat_outcomes.contains_key("other"));
    let id = model.main.tracker.issue(
        ReqKind::HistLoad {
            session_id: "s".into(),
            generation: model.main.sidebar.load_gen(),
        },
        0,
    );
    receive(
        &mut model,
        message(
            "hist.load",
            Some(id),
            json!({}),
            failure(ErrorCode::Internal),
        ),
    );
    let id = submit(&mut model, "s", HarnessKind::Pi, "hello again");
    receive(
        &mut model,
        message(
            "chat.send",
            Some(id),
            json!({"runId":"r","harnessContextFresh":false}),
            None,
        ),
    );
    receive(
        &mut model,
        message(
            "chat.chunk",
            None,
            json!({"sessionId":"s","runId":"r","part":{"kind":"text","text":"streamed answer"}}),
            None,
        ),
    );
    view::thread::sync(&window, &model);
    let rows = window.global::<ThreadState>().get_rows();
    assert!((0..rows.row_count()).any(|i| rows.row_data(i).unwrap().kind == "HistoryError"));
    let answer_visible =
        (0..rows.row_count()).any(|i| rows.row_data(i).unwrap().text == "streamed answer");
    model.main.sidebar.selected.as_mut().unwrap().session_id = "shell".into();
    let id = model.main.tracker.issue(
        ReqKind::HistLoad {
            session_id: "shell".into(),
            generation: model.main.sidebar.load_gen(),
        },
        0,
    );
    receive(
        &mut model,
        message(
            "hist.load",
            Some(id),
            json!({}),
            failure(ErrorCode::Internal),
        ),
    );
    let id = submit(&mut model, "shell", HarnessKind::Pi, "!echo hello");
    receive(
        &mut model,
        message("shell.exec", Some(id), json!({"runId":"sh"}), None),
    );
    receive(
        &mut model,
        message(
            "shell.chunk",
            None,
            json!({"sessionId":"shell","runId":"sh","data":"shell output"}),
            None,
        ),
    );
    view::thread::sync(&window, &model);
    let rows = window.global::<ThreadState>().get_rows();
    assert!((0..rows.row_count()).any(|i| rows.row_data(i).unwrap().kind == "HistoryError"));
    let shell_visible =
        (0..rows.row_count()).any(|i| rows.row_data(i).unwrap().text == "shell output");
    assert_eq!(
        (cleared, answer_visible, shell_visible),
        (vec![true, true], true, true)
    );
}

#[test]
fn signin_clears_auth_error_from_chat_done() {
    let mut model = AppModel::new(Config::default(), Language::En);
    save_pref(&mut model, "s", HarnessKind::Pi);
    let id = submit(&mut model, "s", HarnessKind::Pi, "hello");
    receive(
        &mut model,
        message(
            "chat.send",
            Some(id),
            json!({"runId":"r1","harnessContextFresh":false}),
            None,
        ),
    );
    receive(
        &mut model,
        message(
            "chat.done",
            None,
            json!({
                "sessionId":"s","runId":"r1","status":"failed",
                "error":{"code":"HARNESS_NOT_SIGNED_IN","message":"failed"},
                "usage":null,"truncated":false
            }),
            None,
        ),
    );
    assert!(model.main.thread.chat_outcomes.contains_key("s"));
    receive(
        &mut model,
        message(
            "ai.signin.status",
            None,
            json!({"statuses":[{"harness":"opencode","provider":null,"signedIn":true}]}),
            None,
        ),
    );
    assert!(model.main.thread.chat_outcomes.contains_key("s"));
    receive(
        &mut model,
        message(
            "ai.signin.status",
            None,
            json!({"statuses":[{"harness":"pi","provider":null,"signedIn":true}]}),
            None,
        ),
    );
    assert!(!model.main.thread.chat_outcomes.contains_key("s"));
}

#[test]
fn signin_clears_auth_error_from_restored_run() {
    use remoru_protocol::conn::{ActiveRun, ConnWelcome, RunKind};
    let mut config = Config::default();
    config.set_chat_pref(
        "s",
        ChatPref {
            harness: HarnessKind::Pi,
            model: "anthropic/model".into(),
            effort: None,
        },
    );
    let mut model = AppModel::new(config, Language::En);
    let welcome = ConnWelcome {
        host_version: "0.1.0".into(),
        current_seq: 0,
        capabilities: vec![],
        active_runs: vec![ActiveRun {
            run_id: "r1".into(),
            session_id: "s".into(),
            kind: RunKind::Chat,
        }],
    };
    model.main.on_welcome(&welcome, &mut model.config, 0);
    assert_eq!(
        model.main.thread.chat_runs.get("s").map(String::as_str),
        Some("r1")
    );
    receive(
        &mut model,
        message(
            "chat.done",
            None,
            json!({
                "sessionId":"s","runId":"r1","status":"failed",
                "error":{"code":"HARNESS_NOT_SIGNED_IN","message":"failed"},
                "usage":null,"truncated":false
            }),
            None,
        ),
    );
    assert!(model.main.thread.chat_outcomes.contains_key("s"));
    receive(
        &mut model,
        message(
            "ai.signin.status",
            None,
            json!({"statuses":[{"harness":"pi","provider":null,"signedIn":true}]}),
            None,
        ),
    );
    assert!(!model.main.thread.chat_outcomes.contains_key("s"));
}

#[test]
fn signin_clears_auth_error_from_restored_run_without_saved_pref() {
    use remoru_protocol::conn::{ActiveRun, ConnWelcome, RunKind};
    use remoru_protocol::repo::{RepoInfo, RepoStatus};
    let mut model = AppModel::new(Config::default(), Language::En);
    let welcome = ConnWelcome {
        host_version: "0.1.0".into(),
        current_seq: 0,
        capabilities: vec![HarnessKind::Pi, HarnessKind::Opencode],
        active_runs: vec![ActiveRun {
            run_id: "r1".into(),
            session_id: "s".into(),
            kind: RunKind::Chat,
        }],
    };
    model.main.on_welcome(&welcome, &mut model.config, 0);
    // 保存した設定は無く、リポジトリの既定が OpenCode（使える先頭の Pi とは違う）
    model.main.sidebar.repos.push(RepoInfo {
        repo_id: "repo".into(),
        name: "project".into(),
        default_branch: "main".into(),
        harness: HarnessKind::Opencode,
        status: RepoStatus::Ready,
    });
    model.main.sidebar.selected = Some(Selection {
        repo_id: "repo".into(),
        session_id: "s".into(),
    });
    receive(
        &mut model,
        message(
            "chat.done",
            None,
            json!({
                "sessionId":"s","runId":"r1","status":"failed",
                "error":{"code":"HARNESS_NOT_SIGNED_IN","message":"failed"},
                "usage":null,"truncated":false
            }),
            None,
        ),
    );
    assert!(model.main.thread.chat_outcomes.contains_key("s"));
    receive(
        &mut model,
        message(
            "ai.signin.status",
            None,
            json!({"statuses":[{"harness":"pi","provider":null,"signedIn":true}]}),
            None,
        ),
    );
    assert!(model.main.thread.chat_outcomes.contains_key("s"));
    receive(
        &mut model,
        message(
            "ai.signin.status",
            None,
            json!({"statuses":[{"harness":"opencode","provider":null,"signedIn":true}]}),
            None,
        ),
    );
    assert!(!model.main.thread.chat_outcomes.contains_key("s"));
}

#[test]
fn signin_clears_auth_error_of_unselected_session_by_its_repo_harness() {
    use remoru_protocol::conn::{ActiveRun, ConnWelcome, RunKind};
    use remoru_protocol::repo::{RepoInfo, RepoStatus, WorktreeInfo};
    let mut model = AppModel::new(Config::default(), Language::En);
    let welcome = ConnWelcome {
        host_version: "0.1.0".into(),
        current_seq: 0,
        capabilities: vec![HarnessKind::Pi, HarnessKind::Opencode],
        active_runs: vec![ActiveRun {
            run_id: "r1".into(),
            session_id: "s".into(),
            kind: RunKind::Chat,
        }],
    };
    model.main.on_welcome(&welcome, &mut model.config, 0);
    for (repo, harness) in [("a", HarnessKind::Pi), ("b", HarnessKind::Opencode)] {
        model.main.sidebar.repos.push(RepoInfo {
            repo_id: repo.into(),
            name: repo.into(),
            default_branch: "main".into(),
            harness,
            status: RepoStatus::Ready,
        });
    }
    // s はリポジトリ b（既定 OpenCode）のセッション。表示中なのは a の別セッション
    model.main.sidebar.trees.insert(
        "b".into(),
        vec![WorktreeInfo {
            branch: "feature".into(),
            is_main: false,
            session_id: Some("s".into()),
        }],
    );
    model.main.sidebar.selected = Some(Selection {
        repo_id: "a".into(),
        session_id: "shown".into(),
    });
    receive(
        &mut model,
        message(
            "chat.done",
            None,
            json!({
                "sessionId":"s","runId":"r1","status":"failed",
                "error":{"code":"HARNESS_NOT_SIGNED_IN","message":"failed"},
                "usage":null,"truncated":false
            }),
            None,
        ),
    );
    assert!(model.main.thread.chat_outcomes.contains_key("s"));
    receive(
        &mut model,
        message(
            "ai.signin.status",
            None,
            json!({"statuses":[{"harness":"pi","provider":null,"signedIn":true}]}),
            None,
        ),
    );
    assert!(model.main.thread.chat_outcomes.contains_key("s"));
    receive(
        &mut model,
        message(
            "ai.signin.status",
            None,
            json!({"statuses":[{"harness":"opencode","provider":null,"signedIn":true}]}),
            None,
        ),
    );
    assert!(!model.main.thread.chat_outcomes.contains_key("s"));
}
