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
#[derive(Debug, PartialEq, Eq)]
pub struct DisplayRow {
    pub name: String,
    pub branch: String,
    pub selected: bool,
    pub expanded: bool,
    pub tree: bool,
}
pub fn display_rows(model: &AppModel) -> Vec<DisplayRow> {
    let mut out = Vec::new();
    for repo in &model.main.sidebar.repos {
        let expanded = model.main.sidebar.expanded.contains(&repo.repo_id);
        out.push(DisplayRow {
            name: repo.name.clone(),
            branch: String::new(),
            selected: false,
            expanded,
            tree: false,
        });
        if expanded && let Some(trees) = model.main.sidebar.trees.get(&repo.repo_id) {
            for tree in trees {
                out.push(DisplayRow {
                    name: if tree.is_main {
                        repo.name.clone()
                    } else {
                        tree.branch.clone()
                    },
                    branch: tree.branch.clone(),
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
                selected: r.selected,
                expanded: r.expanded,
                tree: r.tree,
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
