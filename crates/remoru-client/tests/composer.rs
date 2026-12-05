use remoru_client::composer::{Composer, KeyInput, is_shell_mode, should_send_key};
use remoru_client::config::SendKey;

#[test]
fn bang_prefix_enters_shell_mode() {
    assert!(is_shell_mode("!ls"));
    assert!(!is_shell_mode(" !ls"));
}

#[test]
fn send_key_matrix_enter_ctrl_shift() {
    assert!(should_send_key(SendKey::Enter, false, false, false));
    assert!(!should_send_key(SendKey::Enter, true, false, false));
    assert!(should_send_key(SendKey::CtrlEnter, true, false, false));
    assert!(should_send_key(SendKey::ShiftEnter, false, true, false));
    assert!(!should_send_key(SendKey::ShiftEnter, true, true, false));
}

#[test]
fn preedit_blocks_send() {
    assert!(!should_send_key(SendKey::Enter, false, false, true));
}

#[test]
fn draft_per_session_survives_switch() {
    let mut composer = Composer::default();
    composer.set_draft("a", "first");
    composer.set_draft("b", "second");
    assert_eq!(composer.draft("a"), "first");
    assert_eq!(composer.draft("b"), "second");
}

use remoru_client::{
    app::Effect,
    config::{ChatPref, Config},
    conn::IdGen,
    main_model::Cx,
    rpc::RequestTracker,
    thread::Thread,
};
use remoru_protocol::{HarnessKind, chat::ChatSendResponse};

fn pref() -> ChatPref {
    ChatPref {
        harness: HarnessKind::Pi,
        model: "provider/model".into(),
        effort: Some("high".into()),
    }
}
fn with_cx(f: impl FnOnce(&mut Composer, &mut Thread, &mut Cx<'_>)) -> Vec<Effect> {
    let mut composer = Composer::default();
    let mut thread = Thread::default();
    let mut config = Config::default();
    config.set_chat_pref("s", pref());
    let mut tracker = RequestTracker::new(IdGen::new());
    let mut cx = Cx {
        tracker: &mut tracker,
        config: &mut config,
        now_ms: 0,
        effects: vec![],
    };
    f(&mut composer, &mut thread, &mut cx);
    cx.effects
}
#[test]
fn disconnected_keeps_draft_no_send() {
    let effects = with_cx(|c, t, cx| {
        c.set_draft("s", "hello");
        c.submit("s", false, t, cx);
        assert_eq!(c.draft("s"), "hello");
    });
    assert!(effects.is_empty());
}
#[test]
fn chat_send_payload_from_selection() {
    let effects = with_cx(|c, t, cx| {
        c.set_draft("s", "hello");
        c.submit("s", true, t, cx);
    });
    assert!(
        matches!(&effects[0], Effect::Send {kind,data,..} if kind == "chat.send" && data["model"] == "provider/model" && data["effort"] == "high" && data["text"] == "hello")
    );
}
#[test]
fn shell_exec_strips_bang() {
    let effects = with_cx(|c, t, cx| {
        c.set_draft("s", "!ls");
        c.submit("s", true, t, cx);
    });
    assert!(
        matches!(&effects[0], Effect::Send {kind,data,..} if kind == "shell.exec" && data["command"] == "ls")
    );
}
#[test]
fn button_states_send_stop_stopping_abort() {
    use remoru_client::composer::ButtonState;
    with_cx(|c, t, cx| {
        assert_eq!(c.button_state("s", t), ButtonState::Send);
        c.set_draft("s", "hello");
        c.submit("s", true, t, cx);
        assert_eq!(c.button_state("s", t), ButtonState::Stop);
        c.abort("s", true, t, cx);
        assert_eq!(c.button_state("s", t), ButtonState::Stopping);
    });
    with_cx(|c, t, _| {
        t.shell_runs.insert("s".into(), "r".into());
        assert_eq!(c.button_state("s", t), ButtonState::Abort);
    });
}
#[test]
fn abort_before_run_id_is_deferred_then_sent() {
    let effects = with_cx(|c, t, cx| {
        c.set_draft("s", "hello");
        c.submit("s", true, t, cx);
        c.abort("s", true, t, cx);
        assert_eq!(cx.effects.len(), 1);
        c.on_chat_send(
            "s",
            Ok(ChatSendResponse {
                run_id: "r".into(),
                harness_context_fresh: false,
            }),
            t,
            &mut Default::default(),
            cx,
        );
    });
    assert!(
        matches!(&effects[1], Effect::Send {kind,data,..} if kind == "chat.abort" && data["runId"] == "r")
    );
}
#[test]
fn one_ai_run_per_thread() {
    let effects = with_cx(|c, t, cx| {
        c.set_draft("s", "one");
        c.submit("s", true, t, cx);
        c.set_draft("s", "two");
        c.submit("s", true, t, cx);
        assert_eq!(c.draft("s"), "two");
    });
    assert_eq!(effects.len(), 1);
}

#[test]
fn welcome_reconciles_stopping_with_active_runs() {
    use remoru_client::{composer::ButtonState, main_model::MainModel};
    use remoru_protocol::conn::{ActiveRun, ConnWelcome, RunKind};
    let mut config = Config::default();
    let mut main = MainModel::new(IdGen::new(), &config);
    main.thread
        .chat_runs
        .insert("finished".into(), "old".into());
    main.thread.chat_runs.insert("active".into(), "live".into());
    main.thread
        .chat_runs
        .insert("replaced".into(), "old-run".into());
    {
        let mut cx = Cx {
            tracker: &mut main.tracker,
            config: &mut config,
            now_ms: 0,
            effects: vec![],
        };
        main.composer.abort("finished", true, &main.thread, &mut cx);
        main.composer.abort("active", true, &main.thread, &mut cx);
        main.composer.abort("replaced", true, &main.thread, &mut cx);
    }
    let welcome = ConnWelcome {
        host_version: "1".into(),
        current_seq: 0,
        capabilities: vec![],
        active_runs: vec![
            ActiveRun {
                run_id: "live".into(),
                session_id: "active".into(),
                kind: RunKind::Chat,
            },
            ActiveRun {
                run_id: "new-run".into(),
                session_id: "replaced".into(),
                kind: RunKind::Chat,
            },
        ],
    };
    main.on_welcome(&welcome, &mut config, 0);
    assert_eq!(
        main.composer.button_state("finished", &main.thread),
        ButtonState::Send
    );
    assert_eq!(
        main.composer.button_state("active", &main.thread),
        ButtonState::Stopping
    );
    assert_eq!(
        main.composer.button_state("replaced", &main.thread),
        ButtonState::Stop
    );
}

#[test]
fn key_callback_obeys_setting_and_preedit() {
    with_cx(|c, t, cx| {
        cx.config.ui.send_key = SendKey::CtrlEnter;
        c.set_draft("s", "hello");
        assert!(!c.on_key(
            "s",
            true,
            t,
            cx,
            KeyInput {
                ctrl: false,
                shift: false,
                alt: false,
                preedit: ""
            }
        ));
        assert!(!c.on_key(
            "s",
            true,
            t,
            cx,
            KeyInput {
                ctrl: true,
                shift: false,
                alt: false,
                preedit: "変換中"
            }
        ));
        assert!(cx.effects.is_empty());
        assert!(c.on_key(
            "s",
            true,
            t,
            cx,
            KeyInput {
                ctrl: true,
                shift: false,
                alt: false,
                preedit: ""
            }
        ));
        assert_eq!(cx.effects.len(), 1);
    });
    for (setting, ctrl, shift) in [
        (SendKey::Enter, false, false),
        (SendKey::ShiftEnter, false, true),
    ] {
        with_cx(|c, t, cx| {
            cx.config.ui.send_key = setting;
            c.set_draft("s", "hello");
            assert!(!c.on_key(
                "s",
                true,
                t,
                cx,
                KeyInput {
                    ctrl,
                    shift,
                    alt: true,
                    preedit: ""
                }
            ));
            assert!(c.on_key(
                "s",
                true,
                t,
                cx,
                KeyInput {
                    ctrl,
                    shift,
                    alt: false,
                    preedit: ""
                }
            ));
            assert_eq!(cx.effects.len(), 1);
        });
    }
}

#[test]
fn chat_send_failure_is_visible_in_thread() {
    with_cx(|c, t, cx| {
        c.set_draft("s", "hello");
        c.submit("s", true, t, cx);
        c.on_chat_send(
            "s",
            Err(remoru_protocol::ErrorBody {
                code: remoru_protocol::ErrorCode::Internal,
                message: "failed".into(),
                details: None,
            }),
            t,
            &mut Default::default(),
            cx,
        );
        assert_eq!(c.draft("s"), "hello");
        assert_eq!(
            t.chat_outcomes
                .get("s")
                .and_then(|(_, e)| e.as_ref())
                .map(|e| e.message.as_str()),
            Some("failed")
        );
    });
}
