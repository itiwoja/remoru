//! Thread callbacks and display synchronization.
use super::Ctx;
use crate::view::thread as view;
use crate::{conn::ConnCommand, main_model::Cx as ModelCx, rpc::ReqKind, ui::AppWindow};
use remoru_protocol::hist::HistMore;
use slint::ComponentHandle;
use std::{sync::Arc, time::Duration};

fn resend(model: &mut crate::app::AppModel, seq: u64, now_ms: u64) -> Vec<crate::app::Effect> {
    let Some(session) = model
        .main
        .sidebar
        .selected
        .as_ref()
        .map(|s| s.session_id.clone())
    else {
        return vec![];
    };
    let connected = model.conn.can_send();
    if !connected
        || model.config.chat_pref(&session).is_none()
        || model
            .main
            .composer
            .button_state(&session, &model.main.thread)
            != crate::composer::ButtonState::Send
    {
        return vec![];
    }
    let crate::app::AppModel { main, config, .. } = model;
    let Some(text) = main.thread.edit(&session, seq) else {
        return vec![];
    };
    main.composer.set_draft(&session, &text);
    let mut cx = ModelCx {
        tracker: &mut main.tracker,
        config,
        now_ms,
        effects: vec![],
    };
    main.composer
        .submit(&session, connected, &main.thread, &mut cx);
    cx.effects
}

pub fn bind(window: &AppWindow, ctx: &Ctx) {
    let c = ctx.clone();
    let started = std::time::Instant::now();
    window
        .global::<crate::ui::ThreadState>()
        .on_resend(move |seq| {
            let Ok(seq) = seq.parse::<u64>() else { return };
            let mut model = c.model.lock().unwrap_or_else(|e| e.into_inner());
            let now_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            for effect in resend(&mut model, seq, now_ms) {
                if let crate::app::Effect::Send { id, kind, data } = effect {
                    let _ = c.cmd_tx.send(ConnCommand::Send { id, kind, data });
                }
            }
        });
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::AppModel,
        composer::ButtonState,
        config::{ChatPref, Config, Language},
        sidebar::Selection,
        state::ConnPhase,
    };

    fn model() -> AppModel {
        let mut model = AppModel::new(Config::default(), Language::Ja);
        model.conn.phase = ConnPhase::Connected;
        model.main.sidebar.selected = Some(Selection {
            repo_id: "repo".into(),
            session_id: "s".into(),
        });
        model.config.set_chat_pref(
            "s",
            ChatPref {
                harness: remoru_protocol::HarnessKind::Pi,
                model: "m".into(),
                effort: None,
            },
        );
        model.main.thread.history_session = Some("s".into());
        model.main.thread.history = vec![serde_json::from_value(serde_json::json!({"seq":1,"role":"user","kind":"chat","content":"original","status":"complete","createdAt":""})).unwrap()];
        model
    }

    #[test]
    fn resend_during_pending_send_does_not_request_stop() {
        let mut model = model();
        model.main.composer.set_draft("s", "first");
        let crate::app::AppModel { main, config, .. } = &mut model;
        let mut cx = ModelCx {
            tracker: &mut main.tracker,
            config,
            now_ms: 0,
            effects: vec![],
        };
        main.composer.submit("s", true, &main.thread, &mut cx);
        assert_eq!(
            main.composer.button_state("s", &main.thread),
            ButtonState::Stop
        );
        assert!(resend(&mut model, 1, 0).is_empty());
        assert_eq!(
            model.main.composer.button_state("s", &model.main.thread),
            ButtonState::Stop
        );
        assert_eq!(model.main.thread.rewind_for("s"), None);
        let crate::app::AppModel { main, config, .. } = &mut model;
        let mut cx = ModelCx {
            tracker: &mut main.tracker,
            config,
            now_ms: 1,
            effects: vec![],
        };
        main.composer.on_chat_send(
            "s",
            Ok(remoru_protocol::chat::ChatSendResponse {
                run_id: "run".into(),
                harness_context_fresh: false,
            }),
            &mut main.thread,
            &mut main.models,
            &mut cx,
        );
        assert!(cx.effects.iter().all(|effect| !matches!(effect, crate::app::Effect::Send { kind, .. } if kind == "chat.abort")));
    }

    #[test]
    fn resend_sends_selected_message_with_rewind() {
        let mut model = model();
        let effects = resend(&mut model, 1, 0);
        let data = effects
            .iter()
            .find_map(|effect| match effect {
                crate::app::Effect::Send { kind, data, .. } if kind == "chat.send" => Some(data),
                _ => None,
            })
            .unwrap();
        assert_eq!(data["text"], "original");
        assert_eq!(data["rewindFromSeq"], 1);
    }

    #[test]
    fn resend_while_running_does_not_abort_or_modify_draft() {
        let mut model = model();
        model.main.thread.chat_runs.insert("s".into(), "run".into());
        model.main.composer.set_draft("s", "keep me");
        assert!(resend(&mut model, 1, 0).is_empty());
        assert_eq!(
            model.main.composer.button_state("s", &model.main.thread),
            ButtonState::Stop
        );
        assert_eq!(model.main.composer.draft("s"), "keep me");
    }

    #[test]
    fn resend_ignores_missing_message_and_disconnected_session() {
        let mut model = model();
        model.main.composer.set_draft("s", "keep me");
        assert!(resend(&mut model, 99, 0).is_empty());
        model.conn.phase = ConnPhase::Disconnected;
        assert!(resend(&mut model, 1, 0).is_empty());
        assert_eq!(model.main.composer.draft("s"), "keep me");
        assert_eq!(model.main.thread.rewind_for("s"), None);
    }
}
