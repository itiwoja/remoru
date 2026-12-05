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
        ModalKind::DeleteHost { name } => (
            3,
            text("hosts.deleteTitle"),
            text("hosts.deleteWarning").replace("{name}", name),
        ),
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
            if let Some((key, reason)) = e.split_once(": ") {
                format!("{}: {}", text(key), reason)
            } else {
                text(e)
            }
        })
        .unwrap_or_default();
    g.set_error(error.into());
    g.set_existing(modal.existing_session.is_some());
    g.set_retry(modal.retry_available);
    g.set_derived_name(
        crate::modals::derive_repo_name(g.get_url().as_str())
            .unwrap_or_default()
            .into(),
    );
    let pending = match &modal.open {
        ModalKind::RepoAdd => {
            model.main.tracker.is_pending(&crate::rpc::ReqKind::RepoAdd)
                || modal.pending_clone.is_some()
        }
        ModalKind::TreeCreate { repo_id } => {
            model
                .main
                .tracker
                .is_pending(&crate::rpc::ReqKind::TreeCreate {
                    repo_id: repo_id.clone(),
                })
        }
        ModalKind::DeleteRepo { repo_id } => {
            model
                .main
                .tracker
                .is_pending(&crate::rpc::ReqKind::RepoDelete {
                    repo_id: repo_id.clone(),
                })
        }
        ModalKind::DeleteTree { session_id } => {
            model
                .main
                .tracker
                .is_pending(&crate::rpc::ReqKind::TreeDelete {
                    session_id: session_id.clone(),
                })
        }
        _ => false,
    };
    g.set_pending(pending);
    g.set_progress(
        modal
            .progress
            .as_ref()
            .map(|p| {
                let key = match p.phase {
                    remoru_protocol::repo::ClonePhase::Connecting => "repo.progressConnecting",
                    remoru_protocol::repo::ClonePhase::Receiving => "repo.progressReceiving",
                    remoru_protocol::repo::ClonePhase::Checkout => "repo.progressCheckout",
                    remoru_protocol::repo::ClonePhase::Done => "repo.progressDone",
                };
                let label = text(key);
                p.message
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map_or_else(|| label.clone(), |message| format!("{label} ({message})"))
            })
            .unwrap_or_else(|| {
                if pending && matches!(modal.open, ModalKind::RepoAdd) {
                    text("repo.progress")
                } else {
                    String::new()
                }
            })
            .into(),
    );
}
