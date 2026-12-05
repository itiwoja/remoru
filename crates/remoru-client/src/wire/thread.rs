//! Thread callbacks and display synchronization.
use super::Ctx;
use crate::{conn::ConnCommand, main_model::Cx as ModelCx, rpc::ReqKind, ui::AppWindow};
use remoru_protocol::hist::HistMore;
use slint::ComponentHandle;
use std::{sync::Arc, time::Duration};
#[path = "../view/thread.rs"]
mod view;

pub fn bind(window: &AppWindow, ctx: &Ctx) {
    let model = Arc::clone(&ctx.model);
    window
        .global::<crate::ui::ThreadState>()
        .on_cancel_edit(move || {
            let mut guard = model.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(session) = guard
                .main
                .sidebar
                .selected
                .as_ref()
                .map(|s| s.session_id.clone())
                && guard
                    .main
                    .composer
                    .button_state(&session, &guard.main.thread)
                    == crate::composer::ButtonState::Send
            {
                guard.main.thread.finish_rewind(false);
            }
        });
    let model = Arc::clone(&ctx.model);
    window
        .global::<crate::ui::ThreadState>()
        .on_edit(move |seq| {
            let Ok(seq) = seq.parse::<u64>() else { return };
            let mut guard = model.lock().unwrap_or_else(|e| e.into_inner());
            let Some(session) = guard
                .main
                .sidebar
                .selected
                .as_ref()
                .map(|s| s.session_id.clone())
            else {
                return;
            };
            if guard
                .main
                .composer
                .button_state(&session, &guard.main.thread)
                != crate::composer::ButtonState::Send
            {
                return;
            }
            if let Some(text) = guard.main.thread.edit(&session, seq) {
                guard.main.composer.set_draft(&session, &text);
            }
        });
    let weak = window.as_weak();
    let model = Arc::clone(&ctx.model);
    let timer = Box::new(slint::Timer::default());
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(200),
        move || {
            if let Some(window) = weak.upgrade() {
                let guard = model.lock().unwrap_or_else(|e| e.into_inner());
                view::sync(&window, &guard);
            }
        },
    );
    Box::leak(timer);
    let model = Arc::clone(&ctx.model);
    let started = std::time::Instant::now();
    let tx = ctx.cmd_tx.clone();
    window
        .global::<crate::ui::ThreadState>()
        .on_load_more(move || {
            let mut guard = model.lock().unwrap_or_else(|e| e.into_inner());
            let Some(session) = guard
                .main
                .sidebar
                .selected
                .as_ref()
                .map(|s| s.session_id.clone())
            else {
                return;
            };
            let Some(before_seq) = guard.main.thread.history.first().map(|m| m.seq) else {
                return;
            };
            let generation = guard.main.sidebar.load_gen();
            let crate::app::AppModel { main, config, .. } = &mut *guard;
            let mut cx = ModelCx {
                tracker: &mut main.tracker,
                config,
                now_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                effects: Vec::new(),
            };
            cx.send(
                ReqKind::HistMore {
                    session_id: session.clone(),
                    generation,
                },
                "hist.more",
                &HistMore {
                    session_id: session,
                    before_seq,
                    limit: 50,
                },
            );
            for effect in cx.effects {
                if let crate::app::Effect::Send { id, kind, data } = effect {
                    let _ = tx.send(ConnCommand::Send { id, kind, data });
                }
            }
        });
}
