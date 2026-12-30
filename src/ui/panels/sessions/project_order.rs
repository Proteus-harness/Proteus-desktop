//! Order project headers, never the individual virtual slots below them.

use std::path::Path;

use gpui_kit::*;

use super::{Project, View, Workspace, folder_name, prefs};
use crate::preferences::Preferences;
use crate::ui::reorder;

pub(super) fn sort(projects: &mut [Project], prefs: &Preferences) {
    if prefs.pinned_projects.is_empty() && prefs.project_order.is_empty() {
        return;
    }
    // Stable: new folders keep the catalog's alphabetical order after ranked ones.
    projects.sort_by_cached_key(|project| {
        (
            !prefs.pinned_projects.contains(project.path),
            prefs
                .project_order
                .get(project.path)
                .copied()
                .unwrap_or(usize::MAX),
        )
    });
}

pub(super) fn header(
    row: Stateful<Div>,
    path: &Path,
    pinned: bool,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    // A lossy label is neither a unique drag ID nor a JSON path.
    let Some(id) = path.to_str() else {
        return row;
    };
    let owner = cx.entity_id();
    let workspace = cx.weak_entity();
    let target = path.to_owned();
    // The ordinal controls only sibling displacement. Keep headers stationary
    // during preview: sliding just a title across a variable-height subtree
    // would put the wrong title above its chats. Drop uses the measured header
    // midpoint and the two path IDs, not the preview slot.
    const STATIONARY: usize = 0;
    reorder::virtual_row(
        row,
        (owner, pinned),
        id.to_owned().into(),
        STATIONARY,
        format!("session-project-order:{owner:?}:{id}").into(),
        folder_name(path).into(),
        move |source, after, cx| {
            let _ = workspace.update(cx, |ws, cx| {
                let id: &str = source.as_ref();
                if ws.session_list.search.is_empty() && ws.renaming.is_none() {
                    prefs::update(cx, |prefs| {
                        move_folder(ws, prefs, pinned, Path::new(id), &target, after);
                    });
                    cx.refresh_windows();
                }
            });
        },
        cx,
    )
}

fn move_folder(
    ws: &Workspace,
    prefs: &mut Preferences,
    pinned: bool,
    source: &Path,
    target: &Path,
    after: bool,
) {
    // Revalidate both endpoints against the live catalog, without building
    // descendants or trusting indices from the start of the drag.
    let mut listing = prefs.sessions.arrange_with_limits(
        &ws.sessions,
        &View {
            archived: false,
            search: "",
            active: None,
        },
        |_| None,
    );
    sort(&mut listing.projects, prefs);
    let mut paths: Vec<_> = listing
        .projects
        .iter()
        .map(|project| project.path)
        .filter(|path| prefs.pinned_projects.contains(*path) == pinned && path.to_str().is_some())
        .collect();
    let Some(at) = paths.iter().position(|path| *path == target) else {
        return;
    };
    let before = paths.get(at + usize::from(after)).copied();
    if crate::order::move_before(&mut paths, &source, before.as_ref()) {
        for (rank, path) in paths.into_iter().enumerate() {
            prefs.project_order.insert(path.to_owned(), rank);
        }
    }
}
