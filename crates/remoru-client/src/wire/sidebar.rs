use super::Ctx;
use crate::view::sidebar as view;
use crate::{app::Effect, main_model::Cx, modals::ModalKind, ui};
use slint::ComponentHandle;

pub fn bind(window: &ui::AppWindow, ctx: &Ctx) {
    now_ms();
    let weak = window.as_weak();
    let c = ctx.clone();
    window.global::<ui::SidebarState>().on_add(move || {
        if let Ok(mut m) = c.model.lock() {
            m.main.modals.show(ModalKind::RepoAdd, "add");
        }
        if let Some(w) = weak.upgrade() {
            let g = w.global::<ui::ModalState>();
            g.set_url("".into());
            g.set_harness(0);
        }
    });
    let weak = window.as_weak();
    let c = ctx.clone();
    window
        .global::<ui::SidebarState>()
        .on_action(move |index, action| {
            let Ok(mut m) = c.model.lock() else {
                return;
            };
            let Some((_, repo, session)) = view::rows(&m).get(index as usize).cloned() else {
                return;
            };
            let Some(display) = view::display_rows(&m).get(index as usize).cloned() else {
                return;
            };
            if (action == 1 && !display.can_add) || (action == 2 && !display.can_delete) {
                return;
            }
            if action == 1 && session.is_none() {
                m.main.modals.show(
                    ModalKind::TreeCreate {
                        repo_id: repo.clone(),
                    },
                    "tree-create",
                );
                if let Some(w) = weak.upgrade() {
                    let g = w.global::<ui::ModalState>();
                    g.set_branch("".into());
                    let base = m
                        .main
                        .sidebar
                        .repos
                        .iter()
                        .find(|r| r.repo_id == repo)
                        .map(|r| r.default_branch.as_str())
                        .unwrap_or("main");
                    g.set_base(base.into());
                }
                return;
            }
            if action == 2 {
                let kind = match session {
                    Some(s) if !s.is_empty() => ModalKind::DeleteTree { session_id: s },
                    None => ModalKind::DeleteRepo { repo_id: repo },
                    _ => return,
                };
                m.main.modals.show(kind, "delete");
                return;
            }
            let crate::app::AppModel { main, config, .. } = &mut *m;
            let mut cx = Cx {
                tracker: &mut main.tracker,
                config,
                now_ms: now_ms(),
                effects: vec![],
            };
            match session {
                None => {
                    if !main.sidebar.expanded.remove(&repo) {
                        main.sidebar.expand_repo(&repo, &mut cx);
                    }
                }
                Some(s) if !s.is_empty() => {
                    main.sidebar
                        .select_and_clear(&repo, &s, &mut main.thread, &mut cx);
                }
                _ => {}
            }
            let effects = cx.effects;
            send(&c, effects);
            let crate::app::AppModel { main, config, .. } = &mut *m;
            send(&c, main.sync_files(config, now_ms()));
        });
    let weak = window.as_weak();
    let c = ctx.clone();
    let timer = Box::leak(Box::new(slint::Timer::default()));
    timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_millis(200),
        move || {
            if let Some(w) = weak.upgrade()
                && let Ok(m) = c.model.lock()
            {
                view::sync(&w, &m);
                super::modals::sync(&w, &m);
            }
        },
    );
}
pub(super) fn send(c: &Ctx, effects: Vec<Effect>) {
    for e in effects {
        if let Effect::Send { id, kind, data } = e {
            let _ = c
                .cmd_tx
                .send(crate::conn::ConnCommand::Send { id, kind, data });
        }
    }
}
pub(super) fn now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    u64::try_from(
        START
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}
