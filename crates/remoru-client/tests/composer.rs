use remoru_client::composer::{Composer, is_shell_mode, should_send_key};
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
