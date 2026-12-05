use super::Ctx;
use crate::{main_model::Cx, modals::ModalKind, ui};
use slint::ComponentHandle;
#[path = "../view/modals.rs"]
mod view;
pub(super) fn sync(w: &ui::AppWindow, m: &crate::app::AppModel) {
    view::sync(w, m);
}
pub fn bind(window: &ui::AppWindow, ctx: &Ctx) {
    let c = ctx.clone();
    window.global::<ui::ModalState>().on_close(move || {
        if let Ok(mut m) = c.model.lock() {
            m.main.modals.close();
        }
    });
    let weak = window.as_weak();
    let c = ctx.clone();
    window.global::<ui::ModalState>().on_submit(move || {
        let Some(w) = weak.upgrade() else {
            return;
        };
        let g = w.global::<ui::ModalState>();
        let Ok(mut m) = c.model.lock() else {
            return;
        };
        if let ModalKind::DeleteHost { name } = m.main.modals.open.clone() {
            let effects = m.remove_host(&name);
            m.main.modals.close();
            if !effects.is_empty() {
                super::save_config(&c, &m.config);
            }
            return;
        }
        let crate::app::AppModel { main, config, .. } = &mut *m;
        let mut cx = Cx {
            tracker: &mut main.tracker,
            config,
            now_ms: super::sidebar::now_ms(),
            effects: vec![],
        };
        match main.modals.open {
            ModalKind::RepoAdd => {
                let h = match g.get_harness() {
                    1 => remoru_protocol::HarnessKind::Opencode,
                    2 => remoru_protocol::HarnessKind::ClaudeCode,
                    _ => remoru_protocol::HarnessKind::Pi,
                };
                main.modals
                    .submit_repo(g.get_url().as_str(), h, &main.sidebar, &mut cx);
            }
            ModalKind::TreeCreate { .. } => {
                main.modals
                    .submit_tree(g.get_branch().as_str(), g.get_base().as_str(), &mut cx)
            }
            ModalKind::DeleteRepo { .. } | ModalKind::DeleteTree { .. } => {
                main.modals.submit_delete(&mut cx)
            }
            _ => {}
        }
        super::sidebar::send(&c, cx.effects);
    });
    let c = ctx.clone();
    window.global::<ui::ModalState>().on_open_existing(move || {
        let Ok(mut m) = c.model.lock() else {
            return;
        };
        let crate::app::AppModel { main, config, .. } = &mut *m;
        if let (ModalKind::TreeCreate { repo_id }, Some(session)) =
            (&main.modals.open, &main.modals.existing_session)
        {
            let repo = repo_id.clone();
            let session = session.clone();
            main.modals.close();
            let mut cx = Cx {
                tracker: &mut main.tracker,
                config,
                now_ms: super::sidebar::now_ms(),
                effects: vec![],
            };
            main.sidebar
                .select_and_clear(&repo, &session, &mut main.thread, &mut cx);
            super::sidebar::send(&c, cx.effects);
        }
    });
}
