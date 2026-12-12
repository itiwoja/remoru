use crate::{
    app::AppModel,
    composer::{ButtonState, is_shell_mode},
    i18n,
    models::{Models, harness_key},
    ui::{AppWindow, ComposerState, ModelMenuState},
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::rc::Rc;

fn list(values: &[String]) -> ModelRc<SharedString> {
    ModelRc::from(Rc::new(VecModel::from(
        values
            .iter()
            .map(|s| SharedString::from(s.as_str()))
            .collect::<Vec<_>>(),
    )))
}
fn index(values: &[String], value: &str) -> i32 {
    values
        .iter()
        .position(|v| v == value)
        .and_then(|n| i32::try_from(n).ok())
        .unwrap_or(-1)
}
/// Resolve the same transient selection used by the Web composer.
pub fn selection(model: &AppModel, session: &str) -> Option<crate::config::ChatPref> {
    let saved = model.config.chat_pref(session);
    let harness = crate::composer::resolve_harness(
        saved,
        &model.main.capabilities,
        &model.main.sidebar,
        session,
    )?;
    let models = model.main.models.by_harness.get(&harness_key(harness))?;
    let chosen = saved
        .filter(|p| p.harness == harness)
        .and_then(|p| models.iter().find(|m| m.id == p.model))
        .or_else(|| models.first())?;
    let effort = saved
        .filter(|p| p.harness == harness && p.model == chosen.id)
        .and_then(|p| p.effort.as_ref())
        .filter(|e| chosen.efforts.contains(e))
        .cloned()
        .or_else(|| {
            chosen
                .default_effort
                .as_ref()
                .filter(|e| chosen.efforts.contains(e))
                .cloned()
        })
        .or_else(|| chosen.efforts.first().cloned());
    Some(crate::config::ChatPref {
        harness,
        model: chosen.id.clone(),
        effort,
    })
}

pub fn sync(window: &AppWindow, model: &AppModel) {
    let ui = window.global::<ComposerState>();
    let menu = window.global::<ModelMenuState>();
    let Some(session) = model
        .main
        .sidebar
        .selected
        .as_ref()
        .map(|s| s.session_id.as_str())
    else {
        ui.set_visible(true);
        ui.set_enabled(false);
        ui.set_has_content(false);
        ui.set_button_label(i18n::text(model.language, "chat.send").into());
        ui.set_draft("".into());
        ui.set_fresh(false);
        ui.set_signin_required(false);
        ui.set_signin_error("".into());
        return;
    };
    ui.set_visible(true);
    let draft = model.main.composer.draft(session);
    if ui.get_draft().as_str() != draft {
        ui.set_draft(draft.into());
    }
    let shell = is_shell_mode(draft);
    ui.set_shell_mode(shell);
    // シェルのバッジに出す実行先：サイドバーと同じワークツリー名（メインはリポジトリ名、ほかはブランチ）
    let selected_repo = model
        .main
        .sidebar
        .selected
        .as_ref()
        .map(|s| s.repo_id.as_str());
    let where_name = selected_repo
        .and_then(|repo_id| {
            let repo = model
                .main
                .sidebar
                .repos
                .iter()
                .find(|r| r.repo_id == repo_id)?;
            let tree = model
                .main
                .sidebar
                .trees
                .get(repo_id)?
                .iter()
                .find(|t| t.session_id.as_deref() == Some(session))?;
            Some(if tree.is_main {
                repo.name.clone()
            } else {
                tree.branch.clone()
            })
        })
        .unwrap_or_default();
    ui.set_shell_where(where_name.into());
    ui.set_fresh(model.main.models.fresh.contains(session));
    let state = model
        .main
        .composer
        .button_state(session, &model.main.thread);
    let key = match state {
        ButtonState::Send => "chat.send",
        ButtonState::Stop => "chat.abort",
        ButtonState::Stopping => "chat.stopping",
        ButtonState::Abort => "chat.shellAbort",
    };
    ui.set_button_label(i18n::text(model.language, key).into());
    ui.set_enabled(model.conn.can_send() && state != ButtonState::Stopping);
    // 送れる中身があるか（モックの autosize：シェルモードは ! の後ろ、ほかは全体を trim して空でない）
    let body = if shell { &draft[1..] } else { draft };
    ui.set_has_content(!body.trim().is_empty());
    let harnesses: Vec<String> = model
        .main
        .capabilities
        .iter()
        .copied()
        .map(harness_key)
        .collect();
    let pref = selection(model, session);
    let pref = pref.as_ref();
    let h = pref.map(|p| harness_key(p.harness)).unwrap_or_default();
    let models: Vec<String> = model
        .main
        .models
        .model_ids(&h)
        .into_iter()
        .map(str::to_owned)
        .collect();
    let selected_model = pref.map(|p| p.model.as_str()).unwrap_or("");
    let details = model
        .main
        .models
        .by_harness
        .get(&h)
        .and_then(|items| items.iter().find(|m| m.id == selected_model));
    let efforts = details.map(|m| m.efforts.clone()).unwrap_or_default();
    menu.set_harness_index(index(&harnesses, &h));
    menu.set_model_index(index(&models, selected_model));
    menu.set_effort_index(index(
        &efforts,
        pref.and_then(|p| p.effort.as_deref()).unwrap_or(""),
    ));
    menu.set_show_effort(!shell && !efforts.is_empty());
    // 表示名は Web の harnessLabel と同じ
    let harness_labels: Vec<String> = harnesses
        .iter()
        .map(|h| match h.as_str() {
            "pi" => "Pi".to_owned(),
            "opencode" => "OpenCode".to_owned(),
            "claude-code" => "Claude Code".to_owned(),
            other => other.to_owned(),
        })
        .collect();
    menu.set_harnesses(list(&harness_labels));
    menu.set_models(list(&models));
    // 表示は辞書の言葉にする（Web の formatEffortLabel と同じ）。選んだ位置は efforts と同じ並び
    let effort_labels: Vec<String> = efforts
        .iter()
        .map(|e| match e.as_str() {
            "low" => crate::i18n::text(model.language, "chat.effortLow").to_string(),
            "medium" => crate::i18n::text(model.language, "chat.effortMedium").to_string(),
            "high" => crate::i18n::text(model.language, "chat.effortHigh").to_string(),
            "max" => crate::i18n::text(model.language, "chat.effortMax").to_string(),
            other => other.to_string(),
        })
        .collect();
    menu.set_efforts(list(&effort_labels));
    let signin_error = model
        .main
        .thread
        .chat_outcomes
        .get(session)
        .and_then(|(_, e)| e.as_ref())
        .filter(|e| {
            matches!(
                e.code,
                remoru_protocol::ErrorCode::HarnessNotSignedIn
                    | remoru_protocol::ErrorCode::HarnessUnavailable
            )
        });
    ui.set_signin_error(
        signin_error
            .map(|e| i18n::text(model.language, crate::view::thread::error_key(e.code)))
            .unwrap_or_default()
            .into(),
    );
    ui.set_signin_required(
        signin_error.is_some()
            || pref.is_some_and(|p| {
                Models::needs_signin(&model.main.signin.statuses, p.harness, &p.model)
            }),
    );
}
