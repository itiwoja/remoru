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
mod view;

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
    let old = m.config.chat_pref(&session).cloned();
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
            let Some(mut p) = old else { return };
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
            let Some(mut p) = old else { return };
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
        let crate::app::AppModel { main, config, .. } = &mut *m;
        let mut cx = Cx {
            tracker: &mut main.tracker,
            config,
            now_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            effects: vec![],
        };
        if main.composer.button_state(&s, &main.thread) == ButtonState::Send {
            main.composer.submit(&s, connected, &main.thread, &mut cx);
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
            let crate::app::AppModel { main, config, .. } = &mut *m;
            let mut cx = Cx {
                tracker: &mut main.tracker,
                config,
                now_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                effects: vec![],
            };
            let handled = main.composer.on_key(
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
            );
            let out = cx.effects;
            effects(&c, out, config);
            handled
        });
    let c = ctx.clone();
    let weak = window.as_weak();
    window.global::<ComposerState>().on_signin(move || {
        let mut m = c.model.lock().unwrap_or_else(|e| e.into_inner());
        let Some(pref) = session(&m).and_then(|s| m.config.chat_pref(&s).cloned()) else {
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
