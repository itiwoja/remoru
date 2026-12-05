use super::Ctx;
use crate::{
    config,
    layout::{self, Pane},
    ui,
};
use slint::ComponentHandle;

pub fn bind(window: &ui::AppWindow, ctx: &Ctx) {
    let state = window.global::<ui::MainState>();
    if let Ok(mut model) = ctx.model.lock() {
        let sidebar = layout::clamp_width(
            Pane::Sidebar,
            model.main.layout.sidebar_width as f32,
            10_000.0,
            0.0,
        );
        let files = layout::clamp_width(
            Pane::Files,
            model.main.layout.file_pane_width as f32,
            10_000.0,
            0.0,
        );
        model.main.layout.sidebar_width = sidebar;
        model.main.layout.file_pane_width = files;
        state.set_sidebar_width(sidebar as f32);
        state.set_file_pane_width(files as f32);
    }
    let ctx_toggle = ctx.clone();
    let weak = window.as_weak();
    state.on_toggle(move |id| {
        let Ok(mut model) = ctx_toggle.model.lock() else {
            return;
        };
        let Some(window) = weak.upgrade() else { return };
        let state = window.global::<ui::MainState>();
        if id == 0 {
            model.main.layout.sidebar_open = !model.main.layout.sidebar_open;
            state.set_sidebar_open(model.main.layout.sidebar_open);
        } else {
            model.main.layout.files_open = !model.main.layout.files_open;
            state.set_files_open(model.main.layout.files_open);
            let crate::app::AppModel { main, config, .. } = &mut *model;
            super::sidebar::send(
                &ctx_toggle,
                main.sync_files(config, super::sidebar::now_ms()),
            );
        }
    });
    let ctx_width = ctx.clone();
    let weak = window.as_weak();
    state.on_resize(move |id, width, window_width, other, save| {
        let pane = if id == 0 { Pane::Sidebar } else { Pane::Files };
        let width = layout::clamp_width(pane, width, window_width, other);
        let Ok(mut model) = ctx_width.model.lock() else {
            return;
        };
        let Some(window) = weak.upgrade() else { return };
        let state = window.global::<ui::MainState>();
        match pane {
            Pane::Sidebar => {
                model.main.layout.sidebar_width = width;
                state.set_sidebar_width(width as f32);
            }
            Pane::Files => {
                model.main.layout.file_pane_width = width;
                state.set_file_pane_width(width as f32);
            }
        }
        if save {
            match pane {
                Pane::Sidebar => model.config.ui.sidebar_width = width,
                Pane::Files => model.config.ui.file_pane_width = width,
            }
            if let Some(path) = &ctx_width.config_path
                && let Err(err) = config::save(path, &model.config)
            {
                tracing::warn!(error = %err, "設定ファイルの保存に失敗しました");
            }
        }
    });
    let weak = window.as_weak();
    state.on_width_key(move |id, key, window_width, other| {
        let Some(window) = weak.upgrade() else {
            return false;
        };
        let state = window.global::<ui::MainState>();
        let pane = if id == 0 { Pane::Sidebar } else { Pane::Files };
        let Some(key) = layout::width_key(key.as_str()) else {
            return false;
        };
        let current = if id == 0 {
            state.get_sidebar_width()
        } else {
            state.get_file_pane_width()
        };
        let width = layout::key_width(pane, current as u32, key);
        state.invoke_resize(id, width as f32, window_width, other, true);
        true
    });
    let weak = window.as_weak();
    state.on_shortcut(move |key, control, shift, alt| {
        if let Some(pane) = layout::shortcut(key.as_str(), control, shift, alt) {
            if let Some(window) = weak.upgrade() {
                window
                    .global::<ui::MainState>()
                    .invoke_toggle(if pane == Pane::Sidebar { 0 } else { 1 });
            }
            true
        } else {
            false
        }
    });
}
