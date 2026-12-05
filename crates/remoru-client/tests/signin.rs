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
    use remoru_client::rpc::ReqKind;
    use remoru_protocol::{Envelope, PROTOCOL_VERSION};
    let mut config = Config::default();
    let mut model = MainModel::new(IdGen::new(), &config);
    model
        .signin
        .select(HarnessKind::Pi, Some("anthropic".into()));
    let id = model.tracker.issue(
        ReqKind::AiSigninBegin {
            harness: HarnessKind::Pi,
            provider: Some("anthropic".into()),
        },
        0,
    );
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
