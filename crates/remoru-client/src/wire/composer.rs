//! 入力欄とモデル選択の結線。
use super::Ctx as WireCtx;
use crate::{
    app::Effect,
    composer::{ButtonState, KeyInput},
    config::{self, ChatPref},
    conn::ConnCommand,
    main_model::Cx,
    models::{Models, harness_key},
    ui::{AppWindow, ComposerState, ModelMenuState},
};
use slint::ComponentHandle;
use std::time::Duration;
#[path = "../view/composer.rs"]
pub(super) mod view;

fn session(model: &crate::app::AppModel) -> Option<String> {
    model
        .main
        .sidebar
        .selected
        .as_ref()
        .map(|s| s.session_id.clone())
}
fn effects(ctx: &WireCtx, effects: Vec<Effect>, config: &config::Config) {
    for e in effects {
        match e {
            Effect::Send { id, kind, data } => {
                let _ = ctx.cmd_tx.send(ConnCommand::Send { id, kind, data });
            }
            Effect::SaveConfig => {
                if let Some(path) = &ctx.config_path
                    && let Err(e) = config::save(path, config)
                {
                    tracing::warn!(error = %e, "設定の保存に失敗しました");
                }
            }
            _ => {}
        }
    }
}
fn choose(ctx: &WireCtx, kind: u8, index: i32) {
    let Ok(index) = usize::try_from(index) else {
        return;
    };
    let mut m = ctx.model.lock().unwrap_or_else(|e| e.into_inner());
    let Some(session) = session(&m) else { return };
    let old = view::selection(&m, &session);
    let pref = match kind {
        0 => {
            let Some(&harness) = m.main.capabilities.get(index) else {
                return;
            };
            let key = harness_key(harness);
            let Some(model) = m.main.models.by_harness.get(&key).and_then(|v| v.first()) else {
                return;
            };
            ChatPref {
                harness,
                model: model.id.clone(),
                effort: model.default_effort.clone(),
            }
        }
        1 => {
            let Some(mut p) = old.clone() else { return };
            let Some(model) = m
                .main
                .models
                .by_harness
                .get(&harness_key(p.harness))
                .and_then(|v| v.get(index))
            else {
                return;
            };
            p.model = model.id.clone();
            p.effort = model.default_effort.clone();
            p
        }
        _ => {
            let Some(mut p) = old.clone() else { return };
            let Some(effort) = m
                .main
                .models
                .by_harness
                .get(&harness_key(p.harness))
                .and_then(|v| v.iter().find(|v| v.id == p.model))
                .and_then(|v| v.efforts.get(index))
            else {
                return;
            };
            p.effort = Some(effort.clone());
            p
        }
    };
    if kind == 0
        && old
            .as_ref()
            .is_some_and(|previous| previous.harness != pref.harness)
        && m.main
            .thread
            .chat_outcomes
            .get(&session)
            .and_then(|(_, e)| e.as_ref())
            .is_some_and(|e| {
                matches!(
                    e.code,
                    remoru_protocol::ErrorCode::HarnessNotSignedIn
                        | remoru_protocol::ErrorCode::HarnessUnavailable
                )
            })
    {
        m.main.thread.chat_outcomes.remove(&session);
    }
    let crate::app::AppModel { main, config, .. } = &mut *m;
    let mut cx = Cx {
        tracker: &mut main.tracker,
        config,
        now_ms: 0,
        effects: vec![],
    };
    Models::select(&session, pref, &mut cx);
    let out = cx.effects;
    effects(ctx, out, config);
}
pub fn bind(window: &AppWindow, ctx: &WireCtx) {
    let c = ctx.clone();
    window
        .global::<ComposerState>()
        .on_draft_changed(move |text| {
            let mut m = c.model.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(s) = session(&m) {
                m.main.composer.set_draft(&s, text.as_str());
            }
        });
    let started = std::time::Instant::now();
    let c = ctx.clone();
    window.global::<ComposerState>().on_action(move || {
        let mut m = c.model.lock().unwrap_or_else(|e| e.into_inner());
        let Some(s) = session(&m) else { return };
        let connected = m.conn.can_send();
        let pref = view::selection(&m, &s);
        let crate::app::AppModel { main, config, .. } = &mut *m;
        let mut cx = Cx {
            tracker: &mut main.tracker,
            config,
            now_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            effects: vec![],
        };
        if main.composer.button_state(&s, &main.thread) == ButtonState::Send {
            main.composer
                .submit_with_pref(&s, connected, &main.thread, &mut cx, pref);
        } else {
            main.composer.abort(&s, connected, &main.thread, &mut cx);
        }
        let out = cx.effects;
        effects(&c, out, config);
    });
    let c = ctx.clone();
    window
        .global::<ComposerState>()
        .on_key_action(move |ctrl, shift, alt, preedit| {
            let mut m = c.model.lock().unwrap_or_else(|e| e.into_inner());
            let Some(s) = session(&m) else { return false };
            let connected = m.conn.can_send();
            let pref = view::selection(&m, &s);
            let crate::app::AppModel { main, config, .. } = &mut *m;
            let mut cx = Cx {
                tracker: &mut main.tracker,
                config,
                now_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                effects: vec![],
            };
            let handled = main.composer.on_key_with_pref(
                &s,
                connected,
                &main.thread,
                &mut cx,
                KeyInput {
                    ctrl,
                    shift,
                    alt,
                    preedit: preedit.as_str(),
                },
                pref,
            );
            let out = cx.effects;
            effects(&c, out, config);
            handled
        });
    let c = ctx.clone();
    let weak = window.as_weak();
    window.global::<ComposerState>().on_signin(move || {
        let mut m = c.model.lock().unwrap_or_else(|e| e.into_inner());
        let Some(pref) = session(&m).and_then(|s| view::selection(&m, &s)) else {
            return;
        };
        let connected = m.conn.can_send();
        let crate::app::AppModel { main, config, .. } = &mut *m;
        let mut cx = Cx {
            tracker: &mut main.tracker,
            config,
            now_ms: main.signin.now_ms,
            effects: vec![],
        };
        Models::open_signin(&pref, &mut main.signin, connected, &mut cx);
        effects(&c, cx.effects, config);
        if let Some(w) = weak.upgrade() {
            w.global::<crate::ui::AiSigninState>().set_visible(true);
        }
    });
    let c = ctx.clone();
    window
        .global::<ModelMenuState>()
        .on_select_harness(move |i| choose(&c, 0, i));
    let c = ctx.clone();
    window
        .global::<ModelMenuState>()
        .on_select_model(move |i| choose(&c, 1, i));
    let c = ctx.clone();
    window
        .global::<ModelMenuState>()
        .on_select_effort(move |i| choose(&c, 2, i));
    let weak = window.as_weak();
    let c = ctx.clone();
    let timer = Box::leak(Box::new(slint::Timer::default()));
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(200),
        move || {
            if let Some(w) = weak.upgrade() {
                let m = c.model.lock().unwrap_or_else(|e| e.into_inner());
                view::sync(&w, &m);
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app::AppModel, config::Language, sidebar::Selection, state::ConnPhase};
    use remoru_protocol::{ErrorBody, ErrorCode, HarnessKind, chat::AiModel};

    #[test]
    fn default_send_and_signin_error_reach_composer_view() {
        slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
            i_slint_backend_testing::TestingBackendOptions {
                mock_time: true,
                threading: false,
                renderer_name: Some("software".into()),
            },
        )))
        .unwrap();
        let window = AppWindow::new().unwrap();
        let mut m = AppModel::new(config::Config::default(), Language::En);
        m.conn.phase = ConnPhase::Connected;
        m.main.sidebar.selected = Some(Selection {
            repo_id: "repo".into(),
            session_id: "s".into(),
        });
        m.main.capabilities = vec![HarnessKind::Pi];
        m.main.models.by_harness.insert(
            "pi".into(),
            vec![AiModel {
                id: "provider/model".into(),
                efforts: vec![],
                default_effort: None,
            }],
        );
        view::sync(&window, &m);
        let menu = window.global::<ModelMenuState>();
        assert_eq!(menu.get_model_index(), 0);
        let pref = view::selection(&m, "s");
        m.main.composer.set_draft("s", "hello");
        let AppModel { main, config, .. } = &mut m;
        let mut cx = Cx {
            tracker: &mut main.tracker,
            config,
            now_ms: 0,
            effects: vec![],
        };
        main.composer
            .submit_with_pref("s", true, &main.thread, &mut cx, pref);
        assert!(cx.effects.iter().any(|e| matches!(e, Effect::Send {kind, data, ..} if kind == "chat.send" && data["model"] == "provider/model")));
        main.composer.on_chat_send(
            "s",
            Err(ErrorBody {
                code: ErrorCode::HarnessNotSignedIn,
                message: "missing".into(),
                details: None,
            }),
            &mut main.thread,
            &mut main.models,
            &mut cx,
        );
        assert!(cx.config.chat_pref("s").is_none());
        view::sync(&window, &m);
        let composer = window.global::<ComposerState>();
        assert!(composer.get_signin_required());
        assert_eq!(
            composer.get_signin_error().as_str(),
            "Not signed in to the AI tool"
        );
        assert_eq!(composer.get_draft().as_str(), "hello");
    }
}
