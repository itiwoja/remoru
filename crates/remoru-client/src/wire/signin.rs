//! サインイン画面と状態機械の結線。
use super::Ctx;
use crate::{
    app::{AppModel, Effect},
    conn::ConnCommand,
    main_model::Cx,
    ui,
};
use slint::ComponentHandle;
use std::sync::{Arc, Mutex};
#[path = "../view/signin.rs"]
mod view;

fn change(ctx: &Ctx, f: impl FnOnce(&mut crate::signin::Signin, &mut Cx<'_>)) {
    let mut model = ctx.model.lock().unwrap_or_else(|e| e.into_inner());
    if !model.conn.can_send() {
        return;
    }
    let AppModel { main, config, .. } = &mut *model;
    let mut cx = Cx {
        tracker: &mut main.tracker,
        config,
        now_ms: main.signin.now_ms,
        effects: Vec::new(),
    };
    f(&mut main.signin, &mut cx);
    for effect in cx.effects {
        if let Effect::Send { id, kind, data } = effect {
            let _ = ctx.cmd_tx.send(ConnCommand::Send { id, kind, data });
        }
    }
}

pub fn bind(window: &ui::AppWindow, ctx: &Ctx) {
    let state = window.global::<ui::AiSigninState>();
    let c = ctx.clone();
    state.on_refresh(move || change(&c, |s, cx| s.request_status(cx)));
    let model = Arc::clone(&ctx.model);
    state.on_select(move |index| {
        let mut m = model.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = usize::try_from(index)
            .ok()
            .and_then(|i| m.main.signin.statuses.get(i))
            .cloned()
        {
            m.main.signin.select(s.harness, s.provider);
        }
    });
    let c = ctx.clone();
    state.on_begin(move || {
        change(&c, |s, cx| {
            if let Some((h, p)) = s.target.clone() {
                s.begin(h, p, cx);
            }
        })
    });
    let c = ctx.clone();
    state.on_submit(move |token, generation| {
        {
            let mut m = c.model.lock().unwrap_or_else(|e| e.into_inner());
            if generation != m.main.signin.selection_generation {
                return;
            }
            if token.trim().is_empty() {
                m.main.signin.local_error("aiSignin.tokenEmpty");
                return;
            }
            if !m.conn.can_send() {
                m.main.signin.local_error("aiSignin.disconnected");
                return;
            }
        }
        change(&c, |s, cx| {
            s.submit_token_for_generation(generation, token.as_str(), cx);
        })
    });
    let model = Arc::clone(&ctx.model);
    state.on_open_url(move || {
        let m = model.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(url) = &m.main.signin.auth_url
            && crate::signin::is_openable_url(url)
        {
            crate::links::open_in_browser(url);
        }
    });
    let weak = window.as_weak();
    let model: Arc<Mutex<AppModel>> = Arc::clone(&ctx.model);
    let timer = Box::new(slint::Timer::default());
    timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_millis(200),
        move || {
            if let Some(window) = weak.upgrade() {
                let model = model.lock().unwrap_or_else(|e| e.into_inner());
                view::sync(&window, &model);
            }
        },
    );
    Box::leak(timer);
}
