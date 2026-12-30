//! Saved child chats use document tabs, so focusing one cannot address commands
//! to a foreign, unresumed session. Only the parent owns the workspace runtime.
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui_kit::*;
use proteus_contracts::app_protocol::AppSubagentSession;

use super::super::chat::{Chat, readonly::Target};
use super::super::extensions::SurfaceView;
use super::super::workspace::Workspace;
use crate::{
    api::Api,
    conversations::ConversationSummary,
    tabs::{ChatKey, Edge, PaneId, TabLayout},
};

fn catalog_target(
    summaries: &[crate::conversations::ConversationSummary],
    key: &ChatKey,
    owner: impl FnOnce() -> String,
) -> Option<Target> {
    let ChatKey::Proteus(dir) = key else {
        return None;
    };
    let summary = summaries.iter().find(|summary| &summary.key == key)?;
    let parent = summary.parent.as_ref()?;
    let session_id = summary.proteus_session_id?;
    Some(Target {
        owner: owner(),
        parent: parent.tab_id(),
        child_thread_id: None,
        session: AppSubagentSession {
            session_id,
            session_dir: dir.clone(),
        },
    })
}

fn open_right_document(layout: &mut TabLayout, id: &str, parent: PaneId) {
    // split moves an existing tab. Add it to the parent's pane before moving
    // it right, all within one layout update so no intermediate frame paints.
    layout.open_in(id, parent, |_| false);
    layout.keep(id);
    layout.split(id, parent, Edge::Right);
}

impl Workspace {
    /// Traverse the native catalog as it was at admission, not sidebar groups
    /// (which split at archive boundaries) or paths inferred from task names.
    /// Recheck identity, parent and activity on the acknowledged generation.
    pub(super) fn finished_descendants(
        &self,
        root: &ChatKey,
        before: &[ConversationSummary],
        cx: &App,
    ) -> Vec<ChatKey> {
        let mut archive = Vec::new();
        let Some(root) = root.proteus_dir().map(|dir| dir.as_os_str()) else {
            return archive;
        };
        let mut children = HashMap::<_, Vec<_>>::new();
        let mut root_id = None;
        for row in before {
            let Some(dir) = row.key.proteus_dir() else {
                continue;
            };
            if dir.as_os_str() == root {
                root_id = row.proteus_session_id;
            } else if let Some(ChatKey::Proteus(parent)) = &row.parent {
                children
                    .entry(parent.as_os_str())
                    .or_default()
                    .push((dir.as_os_str(), row));
            }
        }
        if root_id.is_none() || !children.contains_key(root) {
            return archive;
        }
        let current: HashMap<_, _> = self
            .sessions
            .iter()
            .filter_map(|row| Some((row.key.proteus_dir()?.as_os_str(), row)))
            .collect();
        if current
            .get(root)
            .is_some_and(|row| row.proteus_session_id != root_id)
        {
            return archive;
        }
        let mut pending = vec![root];
        let mut visited = HashSet::from([root]);
        while let Some(parent) = pending.pop() {
            for &(dir, old) in children.get(parent).into_iter().flatten() {
                let Some(&row) = current.get(dir) else {
                    continue;
                };
                if row.proteus_session_id.is_none()
                    || row.proteus_session_id != old.proteus_session_id
                    || (row.parent != old.parent
                        && !(row.parent.is_none() && parent == root && !current.contains_key(root)))
                    || !visited.insert(dir)
                {
                    continue;
                }
                // A pin, existing archive mark or running intermediate child is
                // not a reason to skip its independently settled descendants.
                pending.push(dir);
                if row
                    .activity
                    .as_ref()
                    .is_some_and(|activity| !activity.is_idle())
                    || self.child_unsettled(old)
                    || self
                        .chats
                        .get(&row.key.tab_id())
                        .is_some_and(|open| open.view.read(cx).has_unfinished_work(cx))
                {
                    continue;
                }
                archive.push(row.key.clone());
            }
        }
        archive
    }

    /// Sidebar/project navigation uses the same saved document as a task link.
    /// Catalog metadata never resumes the child's writer just to view its history.
    pub(super) fn open_catalog_subagent(
        &mut self,
        key: &ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(target) = catalog_target(&self.sessions, key, || self.chat_space_root(key)) else {
            return false;
        };
        if !self.begin_navigation(cx) {
            return true;
        }
        if target.owner == key.tab_id() {
            self.report(
                "Не удалось определить родительский чат субагента".into(),
                cx,
            );
            return true;
        }
        self.select_space_root(&target.owner, cx);
        if let Some(root) = crate::tabs::chat_key(&target.owner)
            && !self.chats.contains_key(&target.owner)
        {
            self.ensure_chat(root, window, cx);
        }
        self.open_subagent_target(target, window, cx);
        true
    }

    pub(in crate::ui) fn defer_open_subagent(
        &self,
        owner: String,
        parent: String,
        child_thread_id: String,
        session: AppSubagentSession,
        cx: &mut Context<Self>,
    ) {
        let workspace = cx.weak_entity();
        let window = self.window_handle;
        let navigation = self.navigation_generation;
        cx.defer(move |cx| {
            window
                .update(cx, |_, window, cx| {
                    workspace
                        .update(cx, |this, cx| {
                            if this.navigation_generation == navigation {
                                this.open_subagent(
                                    owner,
                                    parent,
                                    child_thread_id,
                                    session,
                                    window,
                                    cx,
                                );
                            }
                        })
                        .ok();
                })
                .ok();
        });
    }

    fn open_subagent(
        &mut self,
        owner: String,
        parent: String,
        child_thread_id: String,
        session: AppSubagentSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A delayed click cannot change workspaces after the user switched.
        if self.spaces.active_root() != Some(owner.as_str()) || !session.session_dir.is_absolute() {
            return;
        }
        let target = Target {
            owner,
            parent,
            child_thread_id: Some(child_thread_id),
            session,
        };
        self.open_subagent_target(target, window, cx);
    }

    fn open_subagent_target(
        &mut self,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.begin_navigation(cx) {
            return;
        }
        // A task link and the catalog carry different optional task metadata,
        // but address one exact durable session. Reuse even an unloaded tab.
        let id = if let Some(id) = target.retained_id(&self.layout) {
            id.to_owned()
        } else {
            if self.show_external_subagent_tab(&target, cx) {
                return;
            }
            target.id()
        };
        self.retry_subagent_document(&id, cx);
        if self.layout.contains(&id) {
            self.show_tab_in(&id, None, window, cx);
            return;
        }
        // Reuse the existing right-hand pane; a first child creates it beside
        // the parent instead of covering the conversation with another card.
        let parent_pane = self
            .layout
            .pane_of(&target.owner)
            .unwrap_or(self.layout.focused);
        if let Some(pane) = self.layout.neighbor(parent_pane, Edge::Right) {
            self.show_tab_in(&id, Some(pane), window, cx);
        } else {
            self.update_tabs(cx, |layout| open_right_document(layout, &id, parent_pane));
            self.focus_active(window, cx);
        }
    }

    pub(in crate::ui) fn retry_subagent_document(&self, id: &str, cx: &mut Context<Self>) {
        if let Some(surface) = self.space_views.documents.get(id)
            && let Ok(chat) = surface.view.clone().downcast::<Chat>()
        {
            chat.update(cx, |chat, cx| chat.retry_failed_readonly_history(cx));
        }
    }

    pub(in crate::ui) fn ensure_subagent_document(
        &mut self,
        id: &str,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<SurfaceView> {
        if self.spaces.active_root() != Some(target.owner.as_str()) {
            return None;
        }
        if let Some(surface) = self.space_views.documents.get(id) {
            if let Ok(chat) = surface.view.clone().downcast::<Chat>() {
                let (source, child) = self.subagent_document_state(
                    &target,
                    chat.read(cx).readonly_child_thread_id(),
                    cx,
                );
                chat.update(cx, |chat, cx| {
                    chat.readonly_thread_bound(child);
                    chat.readonly_source_changed(source, false, true, cx)
                });
            }
            return Some(surface.clone());
        }
        let api = self.api()?;
        let (source, child) =
            self.subagent_document_state(&target, target.child_thread_id.as_deref(), cx);
        let owner = cx.weak_entity();
        let chat = cx.new(|cx| {
            let mut chat = Chat::saved_subagent(api, owner, id, target, source, window, cx);
            chat.readonly_thread_bound(child);
            chat
        });
        let rehost = chat.clone();
        let surface = SurfaceView {
            view: chat.clone().into(),
            focus: chat.focus_handle(cx),
            rehost: Rc::new(move |workspace, window, cx| {
                rehost.update(cx, |chat, cx| chat.rehost_window(workspace, window, cx));
            }),
        };
        self.space_views
            .documents
            .insert(id.to_owned(), surface.clone());
        Some(surface)
    }

    pub(in crate::ui) fn document_visible(&self, id: &str, entity: EntityId) -> bool {
        self.settings.is_none()
            && self
                .space_views
                .documents
                .get(id)
                .is_some_and(|surface| surface.view.entity_id() == entity)
            && self.layout.is_visible(id)
    }

    fn retained_chat_documents(&self) -> impl Iterator<Item = (&str, Entity<Chat>)> {
        self.retained_documents().filter_map(|(id, surface)| {
            let chat = surface.view.clone().downcast::<Chat>().ok()?;
            Some((id.as_str(), chat))
        })
    }

    pub(in crate::ui) fn rebind_saved_subagents(
        &self,
        previous: u64,
        api: &Api,
        cx: &mut Context<Self>,
    ) {
        for (_, chat) in self.retained_chat_documents() {
            chat.update(cx, |chat, cx| chat.rebind_readonly_core(previous, api, cx));
        }
    }

    pub(super) fn refresh_subagent_documents(
        &self,
        parent: &str,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        self.refresh_subagent_targets(force, cx, |target, chat, cx| {
            (target.parent == parent || (force && target.owner == parent))
                .then(|| self.subagent_document_state(target, chat.readonly_child_thread_id(), cx))
        });
    }

    pub(super) fn refresh_subagent_lifecycle(
        &self,
        parent: &str,
        child_thread_id: &str,
        status: &str,
        cx: &mut Context<Self>,
    ) {
        self.refresh_subagent_status(
            crate::transcript::subagent::status(status),
            cx,
            |target, chat, cx| {
                (target.parent == parent || target.owner == parent)
                    && (chat.readonly_child_thread_id() == Some(child_thread_id)
                        || self.subagent_matches(target, parent, child_thread_id, cx))
            },
        );
    }

    fn subagent_parent(&self, parent: &str, cx: &App) -> Option<Entity<Chat>> {
        self.chats
            .get(parent)
            .map(|chat| chat.view.clone())
            .or_else(|| {
                self.retained_chat_documents().find_map(|(_, chat)| {
                    chat.read(cx)
                        .readonly_target()
                        .is_some_and(|target| {
                            crate::tabs::chat(&target.session.session_dir) == parent
                        })
                        .then_some(chat)
                })
            })
    }

    fn subagent_matches(&self, target: &Target, parent: &str, child: &str, cx: &App) -> bool {
        use crate::transcript::subagent::matching_task_child;
        self.chats.get(parent).is_some_and(|chat| {
            chat.view
                .read(cx)
                .session
                .transcript
                .entries()
                .iter()
                .any(|entry| {
                    entry.subagent.as_ref().is_some_and(|agent| {
                        agent.child_thread_id == child
                            && agent.session.as_ref() == Some(&target.session)
                    }) || entry.tool.as_ref().is_some_and(|tool| {
                        matching_task_child(tool, &target.session, Some(child)).is_some()
                    })
                })
        })
    }

    pub(super) fn refresh_subagent_activity(
        &self,
        dir: &std::path::Path,
        status: proteus_contracts::app_protocol::AppSessionActivityStatus,
        cx: &mut Context<Self>,
    ) {
        self.refresh_subagent_status(status.as_str(), cx, |target, _, _| {
            target.session.session_dir == dir
        });
    }

    fn refresh_subagent_status(
        &self,
        status: &str,
        cx: &mut Context<Self>,
        matches: impl Fn(&Target, &Chat, &App) -> bool,
    ) {
        self.refresh_subagent_targets(false, cx, |target, chat, cx| {
            matches(target, chat, cx).then(|| (Some(status.to_owned()), None))
        });
    }

    fn refresh_subagent_targets(
        &self,
        force: bool,
        cx: &mut Context<Self>,
        project: impl Fn(&Target, &Chat, &App) -> Option<(Option<String>, Option<String>)>,
    ) {
        for (id, view) in self.retained_chat_documents() {
            let chat = view.read(cx);
            if let Some((source, child)) = chat
                .readonly_target()
                .and_then(|target| project(target, chat, cx))
            {
                let visible = self.document_visible(id, view.entity_id());
                view.update(cx, |chat, cx| {
                    chat.readonly_thread_bound(child);
                    chat.readonly_source_changed(source, force, visible, cx)
                });
            }
        }
    }

    fn subagent_document_state(
        &self,
        target: &Target,
        known_child: Option<&str>,
        cx: &App,
    ) -> (Option<String>, Option<String>) {
        let activity = || {
            self.sessions
                .iter()
                .find(|summary| {
                    summary.key.proteus_dir() == Some(target.session.session_dir.as_path())
                        && summary.proteus_session_id == Some(target.session.session_id)
                })
                .and_then(|summary| summary.activity.as_ref())
                .map(|activity| activity.status.as_str().to_owned())
        };
        let Some(parent_chat) = self.subagent_parent(&target.parent, cx) else {
            return (activity(), None);
        };
        let entries = parent_chat.read(cx).session.transcript.entries();
        let Some((child, lifecycle)) = document_binding(entries, &target.session) else {
            return (activity(), None);
        };
        let source = if matches!(lifecycle, "completed" | "failed" | "cancelled") {
            lifecycle.to_owned()
        } else {
            activity().unwrap_or_else(|| lifecycle.to_owned())
        };
        let changed_child = (Some(child) != known_child).then(|| child.to_owned());
        (Some(source), changed_child)
    }
}

/// Thread identity follows the newest matching row. For status, a live child's
/// lifecycle outranks even a newer task acknowledgement.
fn document_binding<'a>(
    entries: &'a [crate::transcript::Entry],
    session: &AppSubagentSession,
) -> Option<(&'a str, &'a str)> {
    use crate::transcript::subagent::{matching_task_child, status, task_status};
    let mut newest_task = None;
    for entry in entries.iter().rev() {
        if let Some(agent) = &entry.subagent
            && agent.session.as_ref() == Some(session)
        {
            let child = newest_task.map_or(agent.child_thread_id.as_str(), |(id, _)| id);
            return Some((child, status(&agent.status)));
        }
        if newest_task.is_none()
            && let Some(tool) = &entry.tool
            && let Some(child) = matching_task_child(tool, session, None)
        {
            newest_task = Some((child, task_status(tool)));
        }
    }
    newest_task
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tabs;

    #[::core::prelude::v1::test]
    fn newer_task_supplies_identity_without_masking_child_lifecycle() {
        use crate::transcript::{Entry, Role};
        use serde_json::json;
        let child = AppSubagentSession {
            session_id: uuid::Uuid::from_u128(2),
            session_dir: "/saved/child".into(),
        };
        let mut row = Entry {
            key: 1,
            message_id: None,
            role: Role::System,
            text: "".into(),
            images: vec![],
            tool: None,
            subagent: None,
            turn_metrics: None,
            streaming: false,
            time: None,
        };
        row.tool = Some(std::sync::Arc::new(
            serde_json::from_value(json!({
                "call_id":"fixture","name":"task","args":{},"status":"errored",
                "metadata":{"tool":"task","child_thread_id":"task-id","subagent_session":child},
            }))
            .unwrap(),
        ));
        let task = row.clone();
        row.tool = None;
        row.subagent = Some(std::sync::Arc::new(
            serde_json::from_value(json!({
                "child_thread_id":"live-id","session":child,"role":"child",
                "status":"done","tools":[],
            }))
            .unwrap(),
        ));
        assert_eq!(
            document_binding(std::slice::from_ref(&task), &child),
            Some(("task-id", "failed"))
        );
        assert_eq!(
            document_binding(&[row.clone(), task.clone()], &child),
            Some(("task-id", "completed"))
        );
        assert_eq!(
            document_binding(&[task, row.clone()], &child),
            Some(("live-id", "completed"))
        );
        let other = AppSubagentSession {
            session_dir: "/saved/other".into(),
            ..child
        };
        assert_eq!(document_binding(&[row], &other), None);
    }

    #[::core::prelude::v1::test]
    fn sidebar_child_uses_catalog_identity_without_guessing_a_task_thread() {
        let summary = |id: u128, parent: Option<u128>| {
            let mut summary = proteus_contracts::app_protocol::AppSessionSummary::new(
                format!("/saved/{id}").into(),
                uuid::Uuid::from_u128(id),
                "/project".into(),
                0,
                None,
                None,
            );
            summary.parent_session_id = parent.map(uuid::Uuid::from_u128);
            summary
        };
        let summaries =
            crate::conversations::from_proteus(vec![summary(1, None), summary(2, Some(1))]);
        let root = summaries[0].key.tab_id();
        let target = catalog_target(&summaries, &summaries[1].key, || root.clone()).unwrap();
        assert_eq!(target.owner, root);
        assert_eq!(target.parent, root);
        assert_eq!(target.child_thread_id, None);
        assert_eq!(target.session.session_id, uuid::Uuid::from_u128(2));
        assert_eq!(target.session.session_dir, std::path::Path::new("/saved/2"));
        assert_eq!(Target::parse(&target.id()), Some(target));
        assert!(catalog_target(&summaries, &summaries[0].key, || root).is_none());
    }
    #[::core::prelude::v1::test]
    fn child_document_reuses_right_pane_and_keeps_parent_command_context() {
        let parent = tabs::chat(std::path::Path::new("/saved/parent"));
        let target = Target {
            owner: parent.clone(),
            parent: parent.clone(),
            child_thread_id: Some("logical-task".into()),
            session: AppSubagentSession {
                session_id: uuid::Uuid::from_u128(2),
                session_dir: "/saved/child".into(),
            },
        };
        let mut layout = tabs::TabLayout::default();
        layout.open(&parent, |_| false);
        let pane = layout.focused;
        open_right_document(&mut layout, &target.id(), pane);
        let child_pane = layout.pane_of(&target.id()).unwrap();
        assert_eq!(layout.neighbor(pane, Edge::Right), Some(child_pane));
        layout.open(&target.id(), |_| true);
        assert_eq!(layout.pane_count(), 2);
        assert_eq!(layout.active_chat(Some(&parent)), Some(parent));
        assert!(!tabs::is_chat(&target.id()));
    }

    #[::core::prelude::v1::test]
    fn nested_source_parent_is_separate_from_workspace_owner() {
        let root = tabs::chat(std::path::Path::new("/saved/root"));
        let parent = tabs::chat(std::path::Path::new("/saved/normal-child"));
        let mut spaces = tabs::ChatSpaces::default();
        spaces.select(&root);
        let mut layout = spaces.active_layout().clone();
        layout.open(&parent, |_| true);
        spaces.save_active(layout);
        let target = Target {
            owner: spaces.owner_of_chat(&parent).unwrap().to_owned(),
            parent: parent.clone(),
            child_thread_id: Some("logical-grandchild".into()),
            session: AppSubagentSession {
                session_id: uuid::Uuid::from_u128(3),
                session_dir: "/saved/grandchild".into(),
            },
        };
        assert_eq!(target.owner, root);
        assert_eq!(target.parent, parent);
        assert_eq!(spaces.active_root(), Some(target.owner.as_str()));
        assert_eq!(Target::parse(&target.id()), Some(target));
    }

    #[::core::prelude::v1::test]
    fn retained_child_address_uses_owner_and_durable_session() {
        let parent = tabs::chat(std::path::Path::new("/saved/parent"));
        let sent = Target {
            owner: parent.clone(),
            parent,
            child_thread_id: Some("logical-child".into()),
            session: AppSubagentSession {
                session_id: uuid::Uuid::from_u128(2),
                session_dir: "/saved/child".into(),
            },
        };
        let mut layout = TabLayout::default();
        let id = sent.id();
        layout.open(&id, |_| false);
        let mut catalog = Target {
            child_thread_id: None,
            ..sent
        };
        assert_ne!(catalog.id(), id);
        assert_eq!(catalog.retained_id(&layout), Some(id.as_str()));
        catalog.session.session_id = uuid::Uuid::from_u128(3);
        assert_eq!(catalog.retained_id(&layout), None);
    }
}
