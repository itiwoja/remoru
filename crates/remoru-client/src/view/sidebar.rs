use crate::{app::AppModel, ui};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::rc::Rc;

pub fn rows(model: &AppModel) -> Vec<(String, String, Option<String>)> {
    let mut out = Vec::new();
    for repo in &model.main.sidebar.repos {
        let expanded = model.main.sidebar.expanded.contains(&repo.repo_id);
        out.push((
            format!("{} {}", if expanded { "▾" } else { "▸" }, repo.name),
            repo.repo_id.clone(),
            None,
        ));
        if expanded && let Some(trees) = model.main.sidebar.trees.get(&repo.repo_id) {
            for tree in trees {
                let selected = tree.session_id.as_ref().is_some_and(|id| {
                    model
                        .main
                        .sidebar
                        .selected
                        .as_ref()
                        .is_some_and(|s| &s.session_id == id)
                });
                out.push((
                    format!("  {} {}", if selected { "●" } else { "○" }, tree.branch),
                    repo.repo_id.clone(),
                    tree.session_id.clone().or_else(|| Some(String::new())),
                ));
            }
        }
    }
    out
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayRow {
    pub name: String,
    pub branch: String,
    pub status: String,
    pub selected: bool,
    pub expanded: bool,
    pub tree: bool,
    /// ワークツリーの並びの最後（モックでは下に 6px の余白が付く）
    pub last: bool,
    pub can_add: bool,
    pub can_delete: bool,
}
pub fn display_rows(model: &AppModel) -> Vec<DisplayRow> {
    let mut out = Vec::new();
    for repo in &model.main.sidebar.repos {
        let expanded = model.main.sidebar.expanded.contains(&repo.repo_id);
        out.push(DisplayRow {
            name: repo.name.clone(),
            status: match repo.status {
                remoru_protocol::repo::RepoStatus::Cloning => {
                    crate::i18n::text(model.language, "repo.cloning")
                }
                remoru_protocol::repo::RepoStatus::Failed => {
                    crate::i18n::text(model.language, "repo.cloneFailed")
                }
                remoru_protocol::repo::RepoStatus::Ready => String::new(),
            },
            can_add: repo.status == remoru_protocol::repo::RepoStatus::Ready,
            can_delete: repo.status != remoru_protocol::repo::RepoStatus::Cloning,
            branch: String::new(),
            selected: false,
            expanded,
            tree: false,
            last: false,
        });
        if expanded && let Some(trees) = model.main.sidebar.trees.get(&repo.repo_id) {
            for (i, tree) in trees.iter().enumerate() {
                out.push(DisplayRow {
                    name: if tree.is_main {
                        repo.name.clone()
                    } else {
                        tree.branch.clone()
                    },
                    branch: tree.branch.clone(),
                    status: String::new(),
                    selected: tree.session_id.as_ref().is_some_and(|id| {
                        model
                            .main
                            .sidebar
                            .selected
                            .as_ref()
                            .is_some_and(|s| s.repo_id == repo.repo_id && &s.session_id == id)
                    }),
                    expanded: false,
                    tree: true,
                    last: i + 1 == trees.len(),
                    can_add: false,
                    can_delete: !tree.is_main
                        && tree.session_id.as_ref().is_some_and(|s| !s.is_empty()),
                });
            }
        }
    }
    out
}
pub fn sync(window: &ui::AppWindow, model: &AppModel) {
    let rows = rows(model);
    let global = window.global::<ui::SidebarState>();
    let display = display_rows(model);
    global.set_items(ModelRc::from(Rc::new(VecModel::from(
        display
            .into_iter()
            .map(|r| ui::SidebarRowView {
                name: r.name.into(),
                branch: r.branch.into(),
                status: r.status.into(),
                selected: r.selected,
                expanded: r.expanded,
                tree: r.tree,
                last: r.last,
                can_add: r.can_add,
                can_delete: r.can_delete,
            })
            .collect::<Vec<_>>(),
    ))));
    global.set_rows(ModelRc::from(Rc::new(VecModel::from(
        rows.iter()
            .map(|r| SharedString::from(r.0.as_str()))
            .collect::<Vec<_>>(),
    ))));
    global.set_kinds(ModelRc::from(Rc::new(VecModel::from(
        rows.iter()
            .map(|r| i32::from(r.2.is_some()))
            .collect::<Vec<_>>(),
    ))));
}
