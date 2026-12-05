//! サインイン状態の表示への変換。
use crate::{app::AppModel, i18n, ui};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::rc::Rc;

pub fn sync(window: &ui::AppWindow, model: &AppModel) {
    let state = window.global::<ui::AiSigninState>();
    let signin = &model.main.signin;
    let rows: Vec<slint::SharedString> = signin
        .statuses
        .iter()
        .map(|s| {
            let name = label(s.harness, s.provider.as_deref());
            let key = if s.signed_in {
                "aiSignin.signedIn"
            } else {
                "aiSignin.notSignedIn"
            };
            format!("{}  ·  {}", name, i18n::text(model.language, key)).into()
        })
        .collect();
    state.set_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
    let token = crate::signin::token_for_target(
        state.get_token_generation(),
        signin.selection_generation,
        state.get_token().as_str(),
    );
    state.set_token(token.into());
    state.set_token_generation(signin.selection_generation);
    state.set_target(
        signin
            .target
            .as_ref()
            .map(|(h, p)| label(*h, p.as_deref()))
            .unwrap_or_default()
            .into(),
    );
    state.set_url(signin.auth_url.clone().unwrap_or_default().into());
    state.set_code(signin.user_code.clone().unwrap_or_default().into());
    state.set_expired(signin.expired);
    state.set_completed(signin.completed);
    state.set_error(
        signin
            .error
            .as_ref()
            .map(|e| {
                let key = if e.message.starts_with("aiSignin.") {
                    e.message.as_str()
                } else {
                    crate::modals::error_message_key(e.code)
                };
                i18n::text(model.language, key)
            })
            .unwrap_or_default()
            .into(),
    );
}
fn label(h: remoru_protocol::HarnessKind, provider: Option<&str>) -> String {
    let name = match h {
        remoru_protocol::HarnessKind::Pi => "Pi",
        remoru_protocol::HarnessKind::Opencode => "OpenCode",
        remoru_protocol::HarnessKind::ClaudeCode => "Claude Code",
    };
    provider.map_or_else(|| name.to_string(), |p| format!("{name} / {p}"))
}
