use remoru_client::models::Models;
use remoru_protocol::chat::AiModel;

#[test]
fn models_three_levels_hide_effort_when_empty() {
    let model = AiModel {
        id: "m".into(),
        efforts: vec![],
        default_effort: None,
    };
    assert!(!Models::show_effort(&model, false));
    let model = AiModel {
        efforts: vec!["high".into()],
        ..model
    };
    assert!(Models::show_effort(&model, false));
    assert!(!Models::show_effort(&model, true));
}

#[test]
fn pi_model_id_kept_with_provider() {
    let model = AiModel {
        id: "anthropic/model".into(),
        efforts: vec![],
        default_effort: None,
    };
    let mut models = Models::default();
    models.by_harness.insert("pi".into(), vec![model]);
    assert_eq!(models.model_ids("pi"), vec!["anthropic/model"]);
}

use remoru_client::{
    config::{ChatPref, Config},
    conn::IdGen,
    main_model::Cx,
    rpc::RequestTracker,
};
use remoru_protocol::{HarnessKind, chat::HarnessStatus};
#[test]
fn not_signed_in_shows_notice_and_link() {
    let statuses = vec![HarnessStatus {
        harness: HarnessKind::Pi,
        provider: Some("anthropic".into()),
        signed_in: false,
    }];
    assert!(Models::needs_signin(
        &statuses,
        HarnessKind::Pi,
        "anthropic/model"
    ));
    assert!(!Models::needs_signin(
        &statuses,
        HarnessKind::Pi,
        "other/model"
    ));
}
#[test]
fn harness_fresh_notice_from_response() {
    let mut m = Models::default();
    m.set_context_fresh("s", true);
    assert!(m.fresh.contains("s"));
    m.set_context_fresh("s", false);
    assert!(!m.fresh.contains("s"));
}
#[test]
fn selection_saved_per_session() {
    let mut cfg = Config::default();
    let mut tracker = RequestTracker::new(IdGen::new());
    let mut cx = Cx {
        tracker: &mut tracker,
        config: &mut cfg,
        now_ms: 0,
        effects: vec![],
    };
    let p = ChatPref {
        harness: HarnessKind::Pi,
        model: "provider/model".into(),
        effort: None,
    };
    Models::select("a", p.clone(), &mut cx);
    assert_eq!(cx.config.chat_pref("a"), Some(&p));
    assert!(cx.config.chat_pref("b").is_none());
    assert_eq!(cx.effects, vec![remoru_client::app::Effect::SaveConfig]);
}

#[test]
fn composer_signin_opens_selected_provider_and_refreshes_status() {
    use remoru_client::{
        app::Effect,
        config::{ChatPref, Config},
        conn::IdGen,
        main_model::Cx,
        models::Models,
        rpc::RequestTracker,
        signin::Signin,
    };
    use remoru_protocol::HarnessKind;
    let mut tracker = RequestTracker::new(IdGen::default());
    let mut config = Config::default();
    let mut cx = Cx {
        tracker: &mut tracker,
        config: &mut config,
        now_ms: 0,
        effects: vec![],
    };
    let mut signin = Signin::default();
    let pref = ChatPref {
        harness: HarnessKind::Pi,
        model: "anthropic/claude".into(),
        effort: None,
    };
    Models::open_signin(&pref, &mut signin, true, &mut cx);
    assert_eq!(
        signin.target,
        Some((HarnessKind::Pi, Some("anthropic".into())))
    );
    assert!(
        cx.effects
            .iter()
            .any(|e| matches!(e, Effect::Send { kind, .. } if kind == "ai.signin.status"))
    );
}

#[test]
fn failed_models_response_clears_previous_models() {
    let mut models = Models::default();
    models.by_harness.insert(
        "pi".into(),
        vec![AiModel {
            id: "old".into(),
            efforts: vec![],
            default_effort: None,
        }],
    );
    let mut config = Config::default();
    let mut tracker = RequestTracker::new(IdGen::new());
    let mut cx = Cx {
        tracker: &mut tracker,
        config: &mut config,
        now_ms: 0,
        effects: vec![],
    };
    models.on_ai_models(
        HarnessKind::Pi,
        Err(remoru_protocol::ErrorBody {
            code: remoru_protocol::ErrorCode::Internal,
            message: "failed".into(),
            details: None,
        }),
        &mut cx,
    );
    assert!(models.model_ids("pi").is_empty());
}
