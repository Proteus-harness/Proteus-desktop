//! Independent working areas of root conversations within a native window.
//! A root owns its pane tree; a focused child chat never changes that owner.

use std::cell::{Cell, OnceCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{TabLayout, is_chat};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChatSpaces {
    active: Option<String>,
    // A checkpoint can retain any area, including the unbound area,
    // without copying its pane tree or reopen history.
    roots: Arc<BTreeMap<String, Arc<TabLayout>>>,
    loose: Arc<TabLayout>,
}

impl Default for ChatSpaces {
    fn default() -> Self {
        static EMPTY_ROOTS: std::sync::LazyLock<Arc<BTreeMap<String, Arc<TabLayout>>>> =
            std::sync::LazyLock::new(Default::default);
        Self {
            active: None,
            roots: Arc::clone(&EMPTY_ROOTS),
            loose: Arc::default(),
        }
    }
}

/// Read-only membership for reconciling a batch of mounted or opening views.
pub struct TabMembership<'a> {
    spaces: &'a ChatSpaces,
    // An indexed entry may be an open tab, or a detached root still needed
    // by documents and children. Only open tabs count for queued openings.
    tabs: Option<OnceCell<HashMap<&'a str, bool>>>,
    scans: Cell<usize>,
}

impl TabMembership<'_> {
    pub fn contains(&self, id: &str) -> bool {
        if let Some(tabs) = self.tabs.as_ref().and_then(OnceCell::get) {
            return tabs.get(id) == Some(&true);
        }
        if self.spaces.contains_in_root(id, id) {
            return true;
        }
        if let Some(tabs) = &self.tabs {
            let scans = self.scans.get();
            if scans >= 4 {
                return tabs.get_or_init(|| self.spaces.index_tabs()).get(id) == Some(&true);
            }
            self.scans.set(scans + 1);
        }
        self.spaces.contains(id)
    }

    pub fn needs_chat(&self, id: &str) -> bool {
        if let Some(tabs) = self.tabs.as_ref().and_then(OnceCell::get) {
            return tabs.contains_key(id);
        }
        self.spaces.populated_root(id) || self.contains(id)
    }

    pub fn owns_root(&self, id: &str) -> bool {
        is_chat(id) && self.spaces.roots.contains_key(id)
    }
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
                Arc::make_mut(&mut self.roots).insert(root.clone(), layout);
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
        if !self.roots.contains_key(root) {
            let mut layout = TabLayout::default();
            layout.open(root, |_| false);
            Arc::make_mut(&mut self.roots).insert(root.to_owned(), Arc::new(layout));
        }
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
        self.populated_root(id) || self.contains(id)
    }

    fn populated_root(&self, id: &str) -> bool {
        self.roots.get(id).is_some_and(|layout| {
            layout
                .root
                .find_pane(&|pane| !pane.tabs.is_empty())
                .is_some()
        })
    }

    pub fn membership(&self, queries: usize) -> TabMembership<'_> {
        // Cheap root checks and small batches should not build an index at
        // all. Larger batches only switch after several cross-area scans.
        TabMembership {
            spaces: self,
            tabs: (queries >= 16).then(OnceCell::new),
            scans: Cell::new(0),
        }
    }

    fn index_tabs(&self) -> HashMap<&str, bool> {
        let mut tabs = HashMap::new();
        let roots = self.root_layouts().map(|(root, layout)| (Some(root), layout));
        let layouts = std::iter::once((None, self.loose.as_ref())).chain(roots);
        for (root, layout) in layouts {
            let mut populated = false;
            layout.root.for_each_pane(&mut |pane| {
                for id in &pane.tabs {
                    populated = true;
                    tabs.insert(id.as_str(), true);
                }
            });
            if populated && let Some(root) = root {
                tabs.entry(root).or_insert(false);
            }
        }
        tabs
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
        if self.roots.keys().any(|root| ids.contains(root.as_str())) {
            Arc::make_mut(&mut self.roots).retain(|root, _| !ids.contains(root.as_str()));
        }
        if self
            .active
            .as_deref()
            .is_some_and(|root| ids.contains(root))
        {
            self.active = None;
        }
        self.edit_layouts(
            |_, shared| {
                let open = shared
                    .root
                    .find_pane(&|pane| pane.tabs.iter().any(|id| ids.contains(id.as_str())))
                    .is_some();
                (open
                    || shared
                        .closed
                        .iter()
                        .any(|tab| ids.contains(tab.id.as_str())))
                .then_some(open)
            },
            |layout, open| {
                // Unaffected areas stay shared with checkpoints. Removing only
                // a reopen record does not detach that area's pane tree.
                if open {
                    // Cascading deletions can name many chats not in this area.
                    // Scan panes once for a large batch. Each extraction can settle
                    // a split, so apply matches in a stable order, not hash order.
                    let mut matches = Vec::new();
                    if ids.len() >= 32 {
                        layout.root.for_each_pane(&mut |pane| {
                            matches.extend(
                                pane.tabs
                                    .iter()
                                    .filter_map(|tab| ids.get(tab.as_str()).copied()),
                            );
                        });
                    } else {
                        matches.extend(ids.iter().copied().filter(|id| layout.contains(id)));
                    }
                    matches.sort_unstable();
                    matches.dedup();
                    for id in matches {
                        layout.extract(id);
                    }
                }
                layout.closed.retain(|tab| !ids.contains(tab.id.as_str()));
            },
        );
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
        if self.roots.keys().any(|root| drafts.contains(root)) {
            for (id, mut layout) in
                Arc::make_mut(&mut self.roots).extract_if(.., |id, _| drafts.contains(id))
            {
                if self.active.as_ref() == Some(&id) {
                    self.active = None;
                    Arc::make_mut(&mut layout).include_window(&self.loose);
                    self.loose = layout;
                } else {
                    Arc::make_mut(&mut self.loose).include_window(&layout);
                }
            }
        }
        self.edit_layouts(
            |_, shared| {
                let open = shared
                    .root
                    .find_pane(&|pane| pane.tabs.iter().any(|id| drafts.contains(id)))
                    .is_some();
                (open || shared.closed.iter().any(|tab| drafts.contains(&tab.id))).then_some(open)
            },
            |layout, open| {
                // Do not normalize a split tree to remove only a reopen record.
                if open {
                    layout.retain(|id| !drafts.contains(id));
                }
                layout.closed.retain(|tab| !drafts.contains(&tab.id));
            },
        );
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
        self.edit_layouts(
            |owner, layout| {
                ((owner.is_none() || owner != except) && has_chat(layout)).then_some(())
            },
            |layout, ()| extract_chat(layout, id),
        );
    }

    /// Merge corresponding areas across native windows, keeping this window's
    /// focus and active root. Distinct roots retain independent pane trees.
    pub fn include_window(&mut self, other: &Self) {
        TabLayout::include_shared_window(&mut self.loose, &other.loose);
        if other.roots.is_empty() {
            return;
        }
        let roots = Arc::make_mut(&mut self.roots);
        for (root, layout) in other.roots.iter() {
            match roots.get_mut(root) {
                Some(existing) => TabLayout::include_shared_window(existing, layout),
                None => {
                    roots.insert(root.clone(), layout.clone());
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
        self.edit_layouts(
            |_, shared| {
                let keep = |id: &str| is_chat(id) || keep(id);
                let open = shared.plan_retain(keep);
                let closed = shared
                    .closed
                    .iter()
                    .enumerate()
                    .filter_map(|(index, tab)| (!keep(&tab.id)).then_some(index))
                    .collect::<Vec<_>>();
                (open.has_removals() || !closed.is_empty()).then_some((open, closed))
            },
            |layout, (open, closed)| {
                if open.has_removals() {
                    layout.apply_retain(open);
                }
                // Closed-only cleanup does not need to touch the pane tree.
                if !closed.is_empty() {
                    let mut closed = closed.into_iter().peekable();
                    let mut index = 0;
                    layout.closed.retain(|_| {
                        let retain = closed.next_if_eq(&index).is_none();
                        index += 1;
                        retain
                    });
                }
            },
        );
    }

    /// Plan only actual modifications. A read-only scan of a shared catalogue
    /// must not copy all of its keys or detach its unchanged pane trees.
    fn edit_layouts<P>(
        &mut self,
        mut plan: impl FnMut(Option<&str>, &TabLayout) -> Option<P>,
        mut apply: impl FnMut(&mut TabLayout, P),
    ) {
        if let Some(change) = plan(None, &self.loose) {
            apply(Arc::make_mut(&mut self.loose), change);
        }
        if let Some(roots) = Arc::get_mut(&mut self.roots) {
            for (root, layout) in roots {
                if let Some(change) = plan(Some(root), layout) {
                    apply(Arc::make_mut(layout), change);
                }
            }
            return;
        }
        // Find the first real edit before detaching the map. Then continue
        // in key order inside the unique map, without accumulating plans
        // for every changed area or scanning the already-checked prefix.
        let first = self.roots.iter().find_map(|(root, layout)| {
            plan(Some(root), layout).map(|change| (root.clone(), change))
        });
        let Some((first, change)) = first else {
            return;
        };
        let roots = Arc::make_mut(&mut self.roots);
        let layout = roots.get_mut(&first).expect("planned root remains present");
        apply(Arc::make_mut(layout), change);
        for (root, layout) in
            roots.range_mut((std::ops::Bound::Excluded(first), std::ops::Bound::Unbounded))
        {
            if let Some(change) = plan(Some(root), layout) {
                apply(Arc::make_mut(layout), change);
            }
        }
    }

    pub fn retarget_document_to_existing(&mut self, root: &str, from: &str, to: &str) -> bool {
        self.retarget_in_root(root, from, to, true)
    }

    /// Exact retained session area only; another session with identical
    /// document arguments is independent.
    pub fn retarget_document(&mut self, root: &str, from: &str, to: &str) -> bool {
        self.retarget_in_root(root, from, to, false)
    }

    fn retarget_in_root(&mut self, root: &str, from: &str, to: &str, elsewhere: bool) -> bool {
        let Some(shared) = self.roots.get(root) else {
            return false;
        };
        // The return value reports ownership of this area; its parked views
        // can reference the old address even when the layout no longer does.
        if shared.references_for_retarget(from, to, elsewhere) {
            let shared = Arc::make_mut(&mut self.roots)
                .get_mut(root)
                .expect("checked root remains present");
            let layout = Arc::make_mut(shared);
            if elsewhere {
                layout.retarget_document_to_existing(from, to);
            } else {
                layout.retarget_document(from, to);
            }
        }
        true
    }

    pub fn validate(&self) -> Result<(), String> {
        if let Some(root) = &self.active
            && !self.roots.contains_key(root)
        {
            return Err(format!("active root `{root}` has no chat area"));
        }
        self.loose.validate()?;
        for (root, layout) in self.roots.iter() {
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

#[cfg(test)]
mod removal_order_tests {
    use super::*;
    use crate::Edge;

    #[test]
    fn batch_deletion_keeps_the_same_nested_pane_geometry_for_any_input_order() {
        let mut spaces = ChatSpaces::default();
        spaces.select("chat:/root");
        let mut layout = spaces.active_layout().clone();
        for n in 0..8 {
            let id = format!("chat:/child-{n}");
            layout.open(&id, |_| false);
            let panes = layout.pane_ids();
            layout.split(
                &id,
                panes[(n * 3) % panes.len()],
                [Edge::Right, Edge::Bottom, Edge::Left, Edge::Top][(n * 3) % 4],
            );
        }
        spaces.save_active(layout);

        let first = "chat:/child-3";
        let second = "chat:/child-5";
        let mut expected = spaces.clone();
        expected.remove_chats([first]);
        expected.remove_chats([second]);

        let absent: Vec<_> = (0..40).map(|n| format!("chat:/absent-{n}")).collect();
        for extra in [&[][..], absent.as_slice()] {
            for ids in [[first, second], [second, first]] {
                let mut batch = spaces.clone();
                batch.remove_chats(ids.into_iter().chain(extra.iter().map(String::as_str)));
                assert_eq!(
                    batch.active_layout().rects_spaced(1600., 1000., 5.),
                    expected.active_layout().rects_spaced(1600., 1000., 5.),
                );
                assert_eq!(batch, expected);
            }
        }
    }
}
