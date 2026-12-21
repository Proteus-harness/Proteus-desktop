//! Адаптировано из Zed: crates/workspace/src/multi_workspace.rs (activate).
//! A root chat owns one retained pane tree inside the native window. Switching
//! trees moves handles, never clones a transcript, PTY, or extension process.

use std::collections::{HashMap, HashSet};

use gpui_kit::*;

use super::{ShownTab, Workspace};
use crate::conversations::ConversationSummary;
use crate::tabs::{self, ChatKey};
use crate::ui::extensions::{HostEvent, SurfaceView};

/// The view state of either an active or a parked chat area.
#[derive(Default)]
pub(in crate::ui) struct SpaceViews {
    pub(in crate::ui) documents: HashMap<String, SurfaceView>,
    pub(in crate::ui) titles: HashMap<String, SharedString>,
    pub(in crate::ui) navigation: crate::navigation::History<crate::ui::navigation::Destination>,
    /// Scroll and previous selection of each pane's tab strip.
    pub(in crate::ui) strips: HashMap<tabs::PaneId, (ScrollHandle, Option<ShownTab>)>,
    /// Error of a workspace call while no chat is open.
    pub(in crate::ui) notice: Option<SharedString>,
}

impl Workspace {
    pub(in crate::ui) fn retained_documents(
        &self,
    ) -> impl Iterator<Item = (&String, &SurfaceView)> {
        self.space_views.documents.iter().chain(
            self.parked_spaces
                .values()
                .flat_map(|space| space.documents.iter()),
        )
    }

    /// In-flight read results may fill the same retained hidden document, but
    /// cannot fill a closed tab or its replacement after a quick reopen.
    pub(in crate::ui) fn document_current(&self, id: &str, entity: EntityId) -> bool {
        self.space_views
            .documents
            .get(id)
            .is_some_and(|surface| surface.view.entity_id() == entity)
            || self.parked_spaces.values().any(|space| {
                space
                    .documents
                    .get(id)
                    .is_some_and(|surface| surface.view.entity_id() == entity)
            })
    }

    pub(in crate::ui) fn space_root_key(&self) -> Option<ChatKey> {
        self.spaces
            .active_root()
            .and_then(tabs::chat_key)
            .or_else(|| self.active_chat_key())
    }

    pub(in crate::ui) fn space_root_chat_view(&self) -> Option<&Entity<crate::ui::chat::Chat>> {
        match self.spaces.active_root() {
            Some(root) => self.chats.get(root).map(|chat| &chat.view),
            None => self.active_chat_view(),
        }
    }

    pub(in crate::ui) fn set_document_title_for_view(
        &mut self,
        root: Option<&ChatKey>,
        id: &str,
        view: EntityId,
        title: String,
        cx: &mut Context<Self>,
    ) {
        let root = root.map(ChatKey::tab_id);
        let active = self.spaces.active_root() == root.as_deref();
        let space = if active {
            &mut self.space_views
        } else if let Some(parked) = self.parked_spaces.get_mut(&root) {
            parked
        } else {
            return;
        };
        // A late render can still hold the view removed by preview
        // replacement. The replacement may already use the same tab ID.
        if space
            .documents
            .get(id)
            .is_some_and(|surface| surface.view.entity_id() == view)
            && space.titles.get(id).is_none_or(|old| old.as_ref() != title)
        {
            space.titles.insert(id.to_owned(), title.into());
            if active {
                cx.notify();
            }
        }
    }

    fn restore_space_views(&mut self, root: Option<String>) {
        self.space_views = self.parked_spaces.remove(&root).unwrap_or_default();
        self.split_drag = None;
        self.tab_drag = false;
        self.tab_drop = None;
        self.tab_motion = Default::default();
    }

    /// Only an explicit navigation changes areas; late metadata never does.
    pub(in crate::ui) fn chat_space_root(&self, key: &ChatKey) -> String {
        resolve_space_root(&self.sessions, &self.spaces, key)
    }

    pub(in crate::ui) fn select_chat_space(
        &mut self,
        key: &ChatKey,
        cx: &mut Context<Self>,
    ) -> bool {
        let root = self.chat_space_root(key);
        let switched = self.select_space_root(&root, cx);
        // A legacy window could contain several unrelated main chats. Move
        // only this tab out of its former tree; never duplicate its entity.
        self.spaces.extract_chat_except(&key.tab_id(), &root);
        // A successful switch already restored the destination. Extraction
        // only touches other areas; keep the old fallback for a rejected root.
        if !switched || self.spaces.active_root() != Some(root.as_str()) {
            self.layout = self.spaces.active_layout().clone();
        }
        self.windows.persist(cx.entity_id(), &self.spaces, cx);
        switched
    }

    pub(in crate::ui) fn select_space_root(&mut self, root: &str, cx: &mut Context<Self>) -> bool {
        self.select_tab_area(Some(root), cx)
    }

    pub(super) fn select_tab_area(&mut self, root: Option<&str>, cx: &mut Context<Self>) -> bool {
        if self.spaces.active_root() == root {
            return false;
        }
        self.creating_chat = None;
        // Tab edits already checkpoint the active area. Keep its shared tree
        // unless the live layout (including visit and close history) diverged.
        if self.spaces.active_layout() != &self.layout {
            self.spaces.save_active(self.layout.clone());
        }
        let previous = self.spaces.active_root().map(str::to_owned);
        let views = std::mem::take(&mut self.space_views);
        self.parked_spaces.insert(previous, views);
        if let Some(root) = root {
            self.spaces.select(root);
        } else {
            self.spaces.select_unbound();
        }
        self.layout = self.spaces.active_layout().clone();
        self.restore_space_views(root.map(str::to_owned));
        let notice = self.space_views.notice.take();
        let session_opened = self.sync_chats(None, cx);
        self.space_views.notice = notice;
        self.windows.persist(cx.entity_id(), &self.spaces, cx);
        Self::announce_space_navigation(session_opened, cx);
        true
    }

    /// Preserve readable history on a failed resume. A tab that never received
    /// any history still closes with a notice in its own area.
    pub(in crate::ui) fn fail_chat_resume(
        &mut self,
        id: &str,
        message: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.opening_views.get(id) {
            view.update(cx, |chat, cx| chat.resume_failed(message, cx));
            return;
        }
        let owner = self.spaces.owner_of_chat(id).map(str::to_owned);
        self.spaces.extract_chat(id);
        self.layout = self.spaces.active_layout().clone();
        self.sync_chats(None, cx);
        if owner.as_deref() == self.spaces.active_root() {
            self.space_views.notice = Some(message.into());
        } else if let Some(parked) = self.parked_spaces.get_mut(&owner) {
            parked.notice = Some(message.into());
        }
        self.windows.persist(cx.entity_id(), &self.spaces, cx);
        cx.notify();
    }

    pub(in crate::ui) fn remove_space_chats(
        &mut self,
        ids: &HashSet<String>,
        cx: &mut Context<Self>,
    ) {
        self.spaces.save_active(self.layout.clone());
        let before = self.spaces.active_root().map(str::to_owned);
        self.spaces.remove_chats(ids.iter().map(String::as_str));
        let keep_document = |id: &str| {
            crate::ui::chat::readonly::Target::parse(id)
                .is_none_or(|target| !ids.contains(&tabs::chat(&target.session.session_dir)))
        };
        self.spaces.retain_documents(keep_document);
        self.windows
            .reuse_unchanged_layout(cx.entity_id(), &mut self.spaces);
        self.space_views.documents.retain(|id, _| keep_document(id));
        for parked in self.parked_spaces.values_mut() {
            parked.documents.retain(|id, _| keep_document(id));
            parked.titles.retain(|id, _| keep_document(id));
        }
        self.space_views.titles.retain(|id, _| keep_document(id));
        let after = self.spaces.active_root().map(str::to_owned);
        if before != after {
            // Explicit deletion closes the area's resources; hiding never does.
            drop(std::mem::take(&mut self.space_views));
            self.restore_space_views(after);
        }
        self.parked_spaces
            .retain(|root, _| root.as_ref().is_none_or(|root| !ids.contains(root)));
        self.layout = self.spaces.active_layout().clone();
        let session_opened = self.sync_chats(None, cx);
        self.windows.persist(cx.entity_id(), &self.spaces, cx);
        Self::announce_space_navigation(session_opened, cx);
    }

    fn announce_space_navigation(session_opened: bool, cx: &mut Context<Self>) {
        // A changed active chat was already announced by sync_chats.
        // With an unchanged ID, the area can still change extension context.
        if !session_opened {
            cx.emit(HostEvent::SessionOpened);
        }
        cx.emit(HostEvent::NavigationChanged);
        cx.notify();
    }
}

fn resolve_space_root(
    summaries: &[ConversationSummary],
    spaces: &tabs::ChatSpaces,
    key: &ChatKey,
) -> String {
    if let Some(root) = chat_root(summaries, key) {
        return root.tab_id();
    }
    let id = key.tab_id();
    spaces.owner_of_chat(&id).map(str::to_owned).unwrap_or(id)
}

/// Use raw server ancestry, independent of sidebar pin/archive grouping.
/// Cycles have a stable fallback and never spin while drawing the sidebar.
fn chat_root<'a>(summaries: &'a [ConversationSummary], key: &'a ChatKey) -> Option<&'a ChatKey> {
    let mut current = summaries.iter().find(|row| &row.key == key)?;
    let mut seen = HashSet::new();
    let mut index = None;
    while let Some(parent) = &current.parent {
        if !seen.insert(&current.key) {
            return Some(key);
        }
        // A short chain needs no catalog-wide allocation. Beyond that, avoid
        // rescanning the catalog per edge. As with find(), the first key wins.
        if seen.len() == 8 {
            index = Some(
                summaries
                    .iter()
                    .rev()
                    .map(|row| (&row.key, row))
                    .collect::<HashMap<_, _>>(),
            );
        }
        let next = match &index {
            Some(map) => map.get(parent).copied(),
            None => summaries.iter().find(|row| &row.key == parent),
        };
        let Some(row) = next else {
            return Some(parent);
        };
        current = row;
    }
    Some(&current.key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, parent: Option<&str>) -> ConversationSummary {
        ConversationSummary {
            key: ChatKey::Codex(id.into()),
            proteus_session_id: None,
            parent: parent.map(|id| ChatKey::Codex(id.into())),
            workspace_path: "/project".into(),
            message_count: 0,
            updated_at_ms: None,
            preview: None,
            activity: None,
        }
    }

    #[::core::prelude::v1::test]
    fn deep_chains_preserve_first_duplicate_unknown_parent_and_cycle_fallback() {
        let mut rows = vec![row("0", Some("missing")), row("0", None)];
        for i in 1..1000 {
            rows.push(row(&i.to_string(), Some(&(i - 1).to_string())));
        }
        let leaf = ChatKey::Codex("999".into());
        assert_eq!(
            chat_root(&rows, &leaf),
            Some(&ChatKey::Codex("missing".into()))
        );
        rows[0].parent = Some(ChatKey::Codex("500".into()));
        assert_eq!(chat_root(&rows, &leaf), Some(&leaf));
    }

    #[::core::prelude::v1::test]
    fn subagent_space_follows_raw_ancestors_and_unknown_parent() {
        let rows = [
            row("root", None),
            row("child", Some("root")),
            row("nested", Some("child")),
        ];
        assert_eq!(
            chat_root(&rows, &ChatKey::Codex("nested".into())),
            Some(&ChatKey::Codex("root".into()))
        );
        assert_eq!(
            chat_root(
                &[row("child", Some("outside"))],
                &ChatKey::Codex("child".into())
            ),
            Some(&ChatKey::Codex("outside".into()))
        );
        assert_eq!(chat_root(&rows, &ChatKey::Codex("unlisted".into())), None);
    }

    #[::core::prelude::v1::test]
    fn corrupt_parent_cycle_is_bounded() {
        let rows = [row("a", Some("b")), row("b", Some("a"))];
        assert_eq!(
            chat_root(&rows, &ChatKey::Codex("a".into())),
            Some(&ChatKey::Codex("a".into()))
        );
    }

    #[::core::prelude::v1::test]
    fn old_main_tab_chooses_its_own_area_while_child_keeps_parent() {
        let mut old = tabs::TabLayout::default();
        old.open("codex:a", |_| false);
        old.open("codex:b", |_| false);
        old.open("codex:child", |_| false);
        old.activate(old.pane_of("codex:a").unwrap(), "codex:a");
        let spaces = tabs::ChatSpaces::from_layout(old);
        let rows = [row("a", None), row("b", None), row("child", Some("a"))];
        assert_eq!(spaces.owner_of_chat("codex:b"), Some("codex:a"));
        assert_eq!(
            resolve_space_root(&rows, &spaces, &ChatKey::Codex("b".into())),
            "codex:b"
        );
        assert_eq!(
            resolve_space_root(&rows, &spaces, &ChatKey::Codex("child".into())),
            "codex:a"
        );
        assert_eq!(
            resolve_space_root(&[], &spaces, &ChatKey::Codex("child".into())),
            "codex:a"
        );
    }

    #[cfg(unix)]
    #[::core::prelude::v1::test]
    fn space_root_preserves_the_returned_path_spelling() {
        let requested = ChatKey::Proteus("/synthetic//session/".into());
        let key = ChatKey::Proteus("/synthetic/session".into());
        let rows = [ConversationSummary {
            key: key.clone(),
            ..row("unused", None)
        }];
        assert_eq!(requested, key);
        assert_eq!(
            resolve_space_root(&rows, &tabs::ChatSpaces::default(), &requested),
            "chat:/synthetic/session"
        );
        let circular = [ConversationSummary {
            key: key.clone(),
            parent: Some(key),
            ..row("unused", None)
        }];
        assert_eq!(
            resolve_space_root(&circular, &tabs::ChatSpaces::default(), &requested),
            "chat:/synthetic//session/"
        );
    }
}
