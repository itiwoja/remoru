use remoru_client::signin::{Signin, is_openable_url};
use remoru_client::{
    app::Effect, config::Config, conn::IdGen, main_model::Cx, rpc::RequestTracker,
};
use remoru_protocol::HarnessKind;
use remoru_protocol::chat::{AiSigninBeginResponse, AiSigninStatusResponse, HarnessStatus};

fn status(provider: Option<&str>, signed_in: bool) -> HarnessStatus {
    HarnessStatus {
        harness: HarnessKind::Pi,
        provider: provider.map(str::to_owned),
        signed_in,
    }
}

#[test]
fn begin_returns_url_and_user_code() {
    let mut s = Signin::default();
    s.accept_begin(
        AiSigninBeginResponse {
            auth_url: "https://example.com".into(),
            user_code: Some("ABC".into()),
            expires_in: 10,
        },
        100,
    );
    assert_eq!(s.auth_url.as_deref(), Some("https://example.com"));
    assert_eq!(s.user_code.as_deref(), Some("ABC"));
}
#[test]
fn begin_already_signed_in_returns_statuses() {
    let mut s = Signin::default();
    s.apply_statuses(AiSigninStatusResponse {
        statuses: vec![status(Some("anthropic"), true)],
    });
    assert!(s.statuses[0].signed_in);
}

#[test]
fn begin_already_signed_in_response_routes_through_main_model() {
    use remoru_client::main_model::MainModel;
    use remoru_protocol::{Envelope, PROTOCOL_VERSION};
    let mut config = Config::default();
    let mut model = MainModel::new(IdGen::new(), &config);
    let mut cx = Cx {
        tracker: &mut model.tracker,
        config: &mut config,
        now_ms: 0,
        effects: vec![],
    };
    model
        .signin
        .begin(HarnessKind::Pi, Some("anthropic".into()), &mut cx);
    let id = match &cx.effects[0] {
        Effect::Send { id, .. } => id.clone(),
        _ => unreachable!(),
    };
    drop(cx);
    let env = Envelope {
        v: PROTOCOL_VERSION,
        id: "h-1".into(),
        kind: "ai.signin.begin".into(),
        r#ref: Some(id),
        seq: None,
        data: serde_json::to_value(AiSigninStatusResponse {
            statuses: vec![status(Some("anthropic"), true)],
        })
        .unwrap(),
        error: None,
    };
    model.on_message(&env, &mut config, 0);
    assert!(model.signin.completed);
}
#[test]
fn expiry_timer_resets_state() {
    let mut s = Signin::default();
    s.accept_begin(
        AiSigninBeginResponse {
            auth_url: "https://example.com".into(),
            user_code: None,
            expires_in: 1,
        },
        0,
    );
    s.expire(1000);
    assert!(s.auth_url.is_none());
    assert!(s.expired);
}
#[test]
fn token_submit_sends_and_updates_status() {
    let mut s = Signin::default();
    let mut tracker = RequestTracker::new(IdGen::new());
    let mut config = Config::default();
    let mut cx = Cx {
        tracker: &mut tracker,
        config: &mut config,
        now_ms: 0,
        effects: vec![],
    };
    assert!(s.submit_token(
        HarnessKind::Pi,
        Some("anthropic".into()),
        "  secret  ",
        &mut cx
    ));
    assert!(
        matches!(&cx.effects[0], Effect::Send { kind, data, .. } if kind == "ai.signin.token" && data["token"] == "secret" && data["provider"] == "anthropic")
    );
    s.apply_statuses(AiSigninStatusResponse {
        statuses: vec![status(Some("anthropic"), true)],
    });
    assert!(s.statuses[0].signed_in);
}
#[test]
fn pi_provider_rows() {
    let mut s = Signin::default();
    s.apply_statuses(AiSigninStatusResponse {
        statuses: vec![
            status(Some("anthropic"), true),
            status(Some("openai"), false),
        ],
    });
    assert_eq!(s.statuses.len(), 2);
    assert_ne!(s.statuses[0].provider, s.statuses[1].provider);
}
#[test]
fn only_https_url_openable() {
    assert!(is_openable_url("https://example.com/path"));
    for url in [
        "http://example.com",
        "javascript:alert(1)",
        "https://",
        "https:// example.com",
    ] {
        assert!(!is_openable_url(url));
    }
}
#[test]
fn status_event_marks_signed_in() {
    let mut s = Signin::default();
    s.select(HarnessKind::Pi, Some("anthropic".into()));
    s.apply_statuses(AiSigninStatusResponse {
        statuses: vec![status(Some("anthropic"), true)],
    });
    assert!(s.completed);
}

#[test]
fn stale_begin_response_is_ignored_after_retry_and_reselection() {
    use remoru_client::main_model::MainModel;
    use remoru_protocol::{Envelope, PROTOCOL_VERSION};
    let mut config = Config::default();
    let mut model = MainModel::new(IdGen::new(), &config);
    let mut cx = Cx {
        tracker: &mut model.tracker,
        config: &mut config,
        now_ms: 0,
        effects: vec![],
    };
    let a = Some("anthropic".to_owned());
    model.signin.begin(HarnessKind::Pi, a.clone(), &mut cx);
    let first = match &cx.effects[0] {
        Effect::Send { id, .. } => id.clone(),
        _ => unreachable!(),
    };
    model.signin.begin(HarnessKind::Pi, a.clone(), &mut cx);
    let second = match &cx.effects[1] {
        Effect::Send { id, .. } => id.clone(),
        _ => unreachable!(),
    };
    drop(cx);
    let response = |id: String, url: &str| Envelope {
        v: PROTOCOL_VERSION,
        id: "host".into(),
        kind: "ai.signin.begin".into(),
        r#ref: Some(id),
        seq: None,
        data: serde_json::json!({"authUrl": url, "expiresIn": 60}),
        error: None,
    };
    model.on_message(&response(first, "https://old.example"), &mut config, 1);
    assert!(model.signin.auth_url.is_none());
    model.on_message(&response(second, "https://new.example"), &mut config, 2);
    assert_eq!(
        model.signin.auth_url.as_deref(),
        Some("https://new.example")
    );
    let mut cx = Cx {
        tracker: &mut model.tracker,
        config: &mut config,
        now_ms: 3,
        effects: vec![],
    };
    model.signin.begin(HarnessKind::Pi, a.clone(), &mut cx);
    let third = match &cx.effects[0] {
        Effect::Send { id, .. } => id.clone(),
        _ => unreachable!(),
    };
    model.signin.select(HarnessKind::Pi, Some("openai".into()));
    model.signin.select(HarnessKind::Pi, a);
    drop(cx);
    model.on_message(&response(third, "https://stale.example"), &mut config, 4);
    assert!(model.signin.auth_url.is_none());
}

#[test]
fn changing_signin_target_clears_token_draft() {
    use remoru_client::signin::token_for_target;
    let mut signin = Signin::default();
    signin.select(HarnessKind::Pi, Some("anthropic".into()));
    let previous = signin.selection_generation;
    assert_eq!(
        token_for_target(previous, signin.selection_generation, "secret"),
        "secret"
    );
    signin.select(HarnessKind::Pi, Some("openai".into()));
    signin.select(HarnessKind::Pi, Some("anthropic".into()));
    assert_eq!(
        token_for_target(previous, signin.selection_generation, "secret"),
        ""
    );
}

#[test]
fn stale_token_draft_cannot_be_sent_to_new_target() {
    let mut signin = Signin::default();
    signin.select(HarnessKind::Pi, Some("anthropic".into()));
    let previous = signin.selection_generation;
    signin.select(HarnessKind::Pi, Some("openai".into()));
    let mut tracker = RequestTracker::new(IdGen::new());
    let mut config = Config::default();
    let mut cx = Cx {
        tracker: &mut tracker,
        config: &mut config,
        now_ms: 0,
        effects: vec![],
    };
    assert!(!signin.submit_token_for_generation(previous, "secret", &mut cx));
    assert!(cx.effects.is_empty());
}

#[test]
fn completed_status_rejects_pending_begin_response() {
    use remoru_client::main_model::MainModel;
    use remoru_protocol::{Envelope, PROTOCOL_VERSION};
    let mut config = Config::default();
    let mut model = MainModel::new(IdGen::new(), &config);
    let mut cx = Cx {
        tracker: &mut model.tracker,
        config: &mut config,
        now_ms: 0,
        effects: vec![],
    };
    model
        .signin
        .begin(HarnessKind::Pi, Some("anthropic".into()), &mut cx);
    let id = match &cx.effects[0] {
        Effect::Send { id, .. } => id.clone(),
        _ => unreachable!(),
    };
    drop(cx);
    model.signin.apply_statuses(AiSigninStatusResponse {
        statuses: vec![status(Some("anthropic"), true)],
    });
    let env = Envelope {
        v: PROTOCOL_VERSION,
        id: "h".into(),
        kind: "ai.signin.begin".into(),
        r#ref: Some(id),
        seq: None,
        data: serde_json::json!({"authUrl":"https://stale.example", "expiresIn":60}),
        error: None,
    };
    model.on_message(&env, &mut config, 0);
    assert!(model.signin.completed);
    assert!(model.signin.auth_url.is_none());
}

#[test]
fn empty_token_reports_error() {
    let mut signin = Signin::default();
    let mut tracker = RequestTracker::new(IdGen::default());
    let mut config = Config::default();
    let mut cx = Cx {
        tracker: &mut tracker,
        config: &mut config,
        now_ms: 0,
        effects: vec![],
    };
    signin.select(HarnessKind::Pi, None);
    signin.submit_token_for_generation(signin.selection_generation, "  ", &mut cx);
    assert!(signin.error.is_some());
}

#[test]
fn token_response_that_is_not_signed_in_reports_error() {
    let mut signin = Signin::default();
    let mut tracker = RequestTracker::new(IdGen::default());
    let mut config = Config::default();
    let mut cx = Cx {
        tracker: &mut tracker,
        config: &mut config,
        now_ms: 0,
        effects: vec![],
    };
    signin.submit_token(HarnessKind::Pi, None, "secret", &mut cx);
    let id = match &cx.effects[0] {
        Effect::Send { id, .. } => id.clone(),
        _ => unreachable!(),
    };
    signin.on_token(
        &id,
        HarnessKind::Pi,
        None,
        Ok(AiSigninStatusResponse {
            statuses: vec![status(None, false)],
        }),
        &mut cx,
    );
    assert_eq!(
        signin.error.as_ref().map(|e| e.code),
        Some(remoru_protocol::ErrorCode::HarnessNotSignedIn)
    );
}

#[test]
fn disconnected_token_callback_reports_localized_error() {
    use remoru_client::{
        app::AppModel,
        config::Language,
        ui::{AiSigninState, AppWindow},
        wire::{self, Ctx},
    };
    use slint::ComponentHandle;
    use std::sync::{Arc, Mutex};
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
    model.main.signin.select(HarnessKind::Pi, None);
    let generation = model.main.signin.selection_generation;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = Ctx {
        model: Arc::new(Mutex::new(model)),
        cmd_tx: tx,
        config_path: None,
    };
    wire::signin::bind(&window, &ctx);
    window
        .global::<AiSigninState>()
        .invoke_submit("secret".into(), generation);
    assert_eq!(
        ctx.model
            .lock()
            .unwrap()
            .main
            .signin
            .error
            .as_ref()
            .unwrap()
            .message,
        "aiSignin.disconnected"
    );
    assert!(rx.try_recv().is_err());
}
