//! Independent working areas of root conversations within a native window.
//! A root owns its pane tree; a focused child chat never changes that owner.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{TabLayout, is_chat};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChatSpaces {
    active: Option<String>,
    // A checkpoint can retain any area, including the unbound area,
    // without copying its pane tree or reopen history.
    roots: BTreeMap<String, Arc<TabLayout>>,
    loose: Arc<TabLayout>,
}

impl ChatSpaces {
    /// Saved-file migration: retain the entire former pane tree, including
    /// other conversations and documents, under its last command chat.
    pub fn from_layout(layout: TabLayout) -> Self {
        let mut spaces = Self::default();
        let root = layout.active_chat(None).filter(|root| valid_root(root));
        spaces.set_active(root.as_deref(), layout);
        spaces
    }

    pub fn active_root(&self) -> Option<&str> {
        self.active.as_deref()
    }

    pub fn active_layout(&self) -> &TabLayout {
        self.active_saved_layout()
    }

    /// The saved pane tree outside a chat area, even while a root is active.
    pub fn unbound_layout(&self) -> &TabLayout {
        &self.loose
    }

    /// Re-enter the saved unbound area without replacing its tree.
    pub fn select_unbound(&mut self) {
        self.active = None;
    }

    /// A frozen view for background work, without taking the inactive areas.
    pub fn active_layout_snapshot(&self) -> Arc<TabLayout> {
        Arc::clone(self.active_saved_layout())
    }

    fn active_saved_layout(&self) -> &Arc<TabLayout> {
        self.active
            .as_ref()
            .and_then(|root| self.roots.get(root))
            .unwrap_or(&self.loose)
    }

    /// The UI owns the live layout separately and checkpoints it before a
    /// switch or persistence. Saving an empty detached fragment is valid.
    pub fn save_active(&mut self, layout: TabLayout) {
        let layout = Arc::new(layout);
        match &self.active {
            Some(root) => {
                self.roots.insert(root.clone(), layout);
            }
            None => self.loose = layout,
        }
    }

    /// Enter a root's area. Only a newly created area opens the root tab;
    /// revisiting an area preserves its pane focus and document preview.
    pub fn select(&mut self, root: &str) -> bool {
        if !valid_root(root) {
            return false;
        }
        self.roots.entry(root.to_owned()).or_insert_with(|| {
            let mut layout = TabLayout::default();
            layout.open(root, |_| false);
            Arc::new(layout)
        });
        self.active = Some(root.to_owned());
        true
    }

    /// Install a transferred fragment without reopening the root chat or
    /// creating a second live conversation stream in the destination window.
    pub fn set_active(&mut self, root: Option<&str>, layout: TabLayout) -> bool {
        if root.is_some_and(|id| !valid_root(id)) {
            return false;
        }
        self.active = root.map(str::to_owned);
        self.save_active(layout);
        true
    }

    /// Whether a tab is actually open, independent of a detached root identity.
    pub fn contains(&self, id: &str) -> bool {
        self.all_layouts().any(|layout| layout.contains(id))
    }

    /// A document id may be open in several independent chat areas.
    pub fn contains_in_root(&self, root: &str, id: &str) -> bool {
        self.roots
            .get(root)
            .is_some_and(|layout| layout.contains(id))
    }

    /// A document or child tab can still use its area's root chat as context.
    /// Empty areas retain their layout and reopen history without a live chat.
    pub fn needs_chat(&self, id: &str) -> bool {
        // A populated root is needed even when its own tab is detached. Answer
        // that from the keyed area before searching the other areas.
        self.roots.get(id).is_some_and(|layout| {
            layout
                .root
                .find_pane(&|pane| !pane.tabs.is_empty())
                .is_some()
        }) || self.contains(id)
    }

    pub fn roots(&self) -> impl Iterator<Item = &str> {
        self.roots.keys().map(String::as_str)
    }

    pub fn root_layouts(&self) -> impl Iterator<Item = (&str, &TabLayout)> {
        self.roots
            .iter()
            .map(|(root, layout)| (root.as_str(), layout.as_ref()))
    }

    /// Whether there are no actual tabs, including the unowned area.
    pub fn is_empty(&self) -> bool {
        self.all_tabs().next().is_none()
    }

    /// Root identity takes precedence over a migrated copy in another area.
    pub fn owner_of_chat(&self, id: &str) -> Option<&str> {
        if !is_chat(id) {
            return None;
        }
        if let Some((root, _)) = self.roots.get_key_value(id) {
            return Some(root);
        }
        self.roots
            .iter()
            .find(|(_, layout)| layout.contains(id))
            .map(|(root, _)| root.as_str())
    }

    /// Deleting a root deletes its workspace; deleting a child extracts only
    /// that chat from every area. Recently closed entries cannot resurrect it.
    pub fn remove_chats<'a>(&mut self, ids: impl IntoIterator<Item = &'a str>) {
        let ids: HashSet<_> = ids.into_iter().filter(|id| is_chat(id)).collect();
        if ids.is_empty() {
            return;
        }
        self.roots.retain(|root, _| !ids.contains(root.as_str()));
        if self
            .active
            .as_deref()
            .is_some_and(|root| ids.contains(root))
        {
            self.active = None;
        }
        for shared in self.shared_layouts_mut() {
            let open = shared
                .root
                .find_pane(&|pane| pane.tabs.iter().any(|id| ids.contains(id.as_str())))
                .is_some();
            if !open
                && !shared
                    .closed
                    .iter()
                    .any(|tab| ids.contains(tab.id.as_str()))
            {
                continue;
            }
            // Unaffected areas stay shared with checkpoints. Removing only
            // a reopen record does not detach that area's pane tree.
            let layout = Arc::make_mut(shared);
            if open {
                for id in &ids {
                    if layout.contains(id) {
                        layout.extract(id);
                    }
                }
            }
            layout.closed.retain(|tab| !ids.contains(tab.id.as_str()));
        }
    }

    /// A failed resume invalidates the chat tab, not its area's documents or
    /// ownership. This also works when the affected area is not selected.
    pub fn extract_chat(&mut self, id: &str) {
        self.extract_from_areas(id, None);
    }

    /// Drop unsent chat identities from the saved layout, keeping other tabs
    /// opened in those areas.
    pub fn omit_drafts(&mut self, drafts: &HashSet<String>) {
        if drafts.is_empty() {
            return;
        }
        for (id, mut layout) in self.roots.extract_if(.., |id, _| drafts.contains(id)) {
            if self.active.as_ref() == Some(&id) {
                self.active = None;
                Arc::make_mut(&mut layout).include_window(&self.loose);
                self.loose = layout;
            } else {
                Arc::make_mut(&mut self.loose).include_window(&layout);
            }
        }
        let omit = |layout: &mut TabLayout| {
            layout.retain(|id| !drafts.contains(id));
            layout.closed.retain(|tab| !drafts.contains(&tab.id));
        };
        omit(Arc::make_mut(&mut self.loose));
        for layout in self.roots.values_mut() {
            if drafts.iter().any(|id| layout.contains(id))
                || layout.closed.iter().any(|tab| drafts.contains(&tab.id))
            {
                omit(Arc::make_mut(layout));
            }
        }
    }

    /// Move a migrated chat into its explicit area without leaving its old
    /// tab in another root. The destination's pane state is left untouched.
    pub fn extract_chat_except(&mut self, id: &str, root: &str) {
        self.extract_from_areas(id, Some(root));
    }

    fn extract_from_areas(&mut self, id: &str, except: Option<&str>) {
        if !is_chat(id) {
            return;
        }
        let has_chat = |layout: &TabLayout| {
            layout.contains(id) || layout.closed_ids().any(|closed| closed == id)
        };
        if has_chat(&self.loose) {
            extract_chat(Arc::make_mut(&mut self.loose), id);
        }
        for (owner, layout) in &mut self.roots {
            if Some(owner.as_str()) != except && has_chat(layout) {
                // Unrelated saved areas stay shared with other snapshots.
                extract_chat(Arc::make_mut(layout), id);
            }
        }
    }

    /// Merge corresponding areas across native windows, keeping this window's
    /// focus and active root. Distinct roots retain independent pane trees.
    pub fn include_window(&mut self, other: &Self) {
        Arc::make_mut(&mut self.loose).include_window(&other.loose);
        for (root, layout) in &other.roots {
            match self.roots.get_mut(root) {
                Some(existing) => Arc::make_mut(existing).include_window(layout),
                None => {
                    self.roots.insert(root.clone(), layout.clone());
                }
            }
        }
    }

    pub fn all_layouts(&self) -> impl Iterator<Item = &TabLayout> {
        std::iter::once(&self.loose)
            .chain(self.roots.values())
            .map(Arc::as_ref)
    }

    /// Actual tabs, excluding root identities whose tabs were detached.
    pub fn all_tabs(&self) -> impl Iterator<Item = &str> {
        self.all_layouts().flat_map(|layout| {
            layout
                .panes()
                .into_iter()
                .flat_map(|pane| pane.tabs.iter().map(String::as_str))
        })
    }

    /// Remove invalid documents from every retained area, including its closed
    /// tab history. Root ownership is unaffected by document cleanup.
    pub fn retain_documents(&mut self, keep: impl Fn(&str) -> bool) {
        for layout in self.shared_layouts_mut().map(Arc::make_mut) {
            layout.retain(|id| is_chat(id) || keep(id));
            layout
                .closed
                .retain(|tab| is_chat(&tab.id) || keep(&tab.id));
        }
    }

    fn shared_layouts_mut(&mut self) -> impl Iterator<Item = &mut Arc<TabLayout>> {
        std::iter::once(&mut self.loose).chain(self.roots.values_mut())
    }

    pub(super) fn root_layout_mut(&mut self, root: &str) -> Option<&mut TabLayout> {
        self.roots.get_mut(root).map(Arc::make_mut)
    }

    pub fn validate(&self) -> Result<(), String> {
        if let Some(root) = &self.active
            && !self.roots.contains_key(root)
        {
            return Err(format!("active root `{root}` has no chat area"));
        }
        self.loose.validate()?;
        for (root, layout) in &self.roots {
            if !valid_root(root) {
                return Err(format!("invalid chat area root `{root}`"));
            }
            layout
                .validate()
                .map_err(|error| format!("chat area `{root}`: {error}"))?;
        }
        Ok(())
    }
}

fn extract_chat(layout: &mut TabLayout, id: &str) {
    layout.extract(id);
    layout.closed.retain(|tab| tab.id != id);
}

fn valid_root(id: &str) -> bool {
    is_chat(id)
        && id
            .split_once(':')
            .is_some_and(|(_, value)| !value.is_empty())
}

#[cfg(test)]
mod tests;
