use crate::{app::AppModel, i18n, modals::ModalKind, ui};
use slint::ComponentHandle;

pub fn sync(window: &ui::AppWindow, model: &AppModel) {
    let modal = &model.main.modals;
    let g = window.global::<ui::ModalState>();
    let text = |key| i18n::text(model.language, key);
    let (kind, title, detail) = match &modal.open {
        ModalKind::RepoAdd => (1, text("repo.addTitle"), String::new()),
        ModalKind::TreeCreate { .. } => (2, text("tree.createTitle"), String::new()),
        ModalKind::DeleteRepo { repo_id } => {
            let name = model
                .main
                .sidebar
                .repos
                .iter()
                .find(|r| &r.repo_id == repo_id)
                .map_or(repo_id.as_str(), |r| r.name.as_str());
            (
                3,
                text("repo.deleteTitle"),
                text("repo.deleteWarning").replace("{name}", name),
            )
        }
        ModalKind::DeleteTree { session_id } => {
            let name = model
                .main
                .sidebar
                .trees
                .values()
                .flatten()
                .find(|t| t.session_id.as_ref() == Some(session_id))
                .map_or(session_id.as_str(), |t| t.branch.as_str());
            (
                3,
                text("tree.deleteTitle"),
                text("tree.deleteWarning").replace("{name}", name),
            )
        }
        _ => (0, String::new(), String::new()),
    };
    g.set_visible(kind != 0);
    g.set_kind(kind);
    g.set_title(title.into());
    g.set_detail(detail.into());
    let error = modal
        .error
        .as_deref()
        .map(|e| {
            if e.starts_with("repo.") {
                text(e)
            } else {
                e.to_string()
            }
        })
        .unwrap_or_default();
    g.set_error(error.into());
    g.set_existing(modal.existing_session.is_some());
    g.set_progress(
        modal
            .progress
            .as_ref()
            .map(|p| {
                format!(
                    "{} {}",
                    text("repo.progress"),
                    p.message.as_deref().unwrap_or("")
                )
            })
            .unwrap_or_default()
            .into(),
    );
}
