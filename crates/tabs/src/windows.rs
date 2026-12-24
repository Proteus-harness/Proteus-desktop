//! Restart state of independent windows. Runtime focus stays in each layout;
//! until window placement is persisted, their tabs reopen together.

use std::{collections::HashSet, sync::Arc};

use super::TabLayout;

impl TabLayout {
    /// Adds tabs from another window without changing this window's focus.
    /// Duplicate ids remain a single tab and pinned tabs stay pinned.
    pub fn include_window(&mut self, other: &Self) {
        let incoming = self.new_tabs_from(other);
        self.include_planned(other, incoming);
    }

    /// Persisted windows often share their parked chat areas. Preflight the
    /// tabs and command context before cloning a whole shared layout.
    pub(super) fn include_shared_window(target: &mut Arc<Self>, other: &Self) {
        let incoming = target.new_tabs_from(other);
        if incoming.is_empty()
            && target.active_chat_ref(None) == target.last_chat.as_deref()
            && (target.active(target.focused).is_some() || other.active(other.focused).is_none())
        {
            return;
        }
        Arc::make_mut(target).include_planned(other, incoming);
    }

    fn include_planned(&mut self, other: &Self, incoming: Vec<(&str, bool)>) {
        let focused = self.focused;
        let had_active_tab = self.active(focused).is_some();
        let command_chat = self.active_chat(None).or_else(|| other.active_chat(None));
        if !incoming.is_empty() {
            // Opening imported tabs consults the active tab, not its visit
            // history. Park the original histories and discard import visits.
            let mut panes = Vec::new();
            self.root_mut().for_each_pane_mut(&mut |pane| {
                if let Some(active) = &pane.active {
                    panes.push((pane.id, active.clone(), std::mem::take(&mut pane.history)));
                }
            });
            for (id, pinned) in incoming {
                self.open_new(id, pinned, |_| false);
                self.keep(id);
            }
            for (id, active, history) in panes {
                let pane = self
                    .root_mut()
                    .pane_mut(id)
                    .expect("existing pane remains open");
                pane.active = Some(active);
                pane.history = history;
            }
        }
        self.focused = focused;
        if !had_active_tab
            && let Some(active) = other.active(other.focused)
            && let Some(pane) = self.pane_of(active)
        {
            self.activate(pane, active);
        }
        self.last_chat = command_chat;
        self.sync_chat_context();
    }

    fn new_tabs_from<'a>(&self, other: &'a Self) -> Vec<(&'a str, bool)> {
        if Arc::ptr_eq(&self.root, &other.root) {
            return Vec::new();
        }
        // Preflight membership against both windows before mutating the pane
        // tree. Opening a fresh tab never removes an existing tab.
        let mut incoming = Vec::new();
        let mut seen = HashSet::new();
        self.root.for_each_pane(&mut |pane| {
            seen.extend(pane.tabs.iter().map(String::as_str));
        });
        other.root.for_each_pane(&mut |pane| {
            for (index, id) in pane.tabs.iter().enumerate() {
                if seen.insert(id.as_str()) {
                    incoming.push((id.as_str(), index < pane.pinned));
                }
            }
        });
        incoming
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transferring_last_tab_does_not_reopen_it_as_closed() {
        let mut source = TabLayout::default();
        source.open("terminal:1", |_| false);
        source.set_pinned("terminal:1", true);
        let mut target = TabLayout::default();
        target.open("terminal:1", |_| false);
        target.set_pinned("terminal:1", source.is_pinned("terminal:1"));
        source.extract("terminal:1");
        assert!(!source.contains("terminal:1"));
        assert_eq!(source.closed_ids().count(), 0);
        assert!(target.is_pinned("terminal:1"));
        assert_eq!(source.validate(), Ok(()));
        assert_eq!(target.validate(), Ok(()));
    }

    #[test]
    fn independent_windows_keep_focus_and_restore_all_tabs_once() {
        let mut source = TabLayout::default();
        source.open("chat:/first", |_| false);
        source.open("files:one.rs", |_| false);
        source.open("files:two.rs", |_| false);
        source.open("files:one.rs", |_| false);
        let mut target = TabLayout::default();
        target.open("terminal:1", |_| false);
        target.set_pinned("terminal:1", true);
        let target_before = target.clone();
        let mut saved = source.clone();
        saved.include_window(&target);
        saved.include_window(&target);
        assert_eq!(saved.active(saved.focused), Some("files:one.rs"));
        assert!(saved.contains("chat:/first"));
        assert!(saved.is_pinned("terminal:1"));
        assert_eq!(
            saved
                .panes()
                .iter()
                .map(|pane| pane.tabs.len())
                .sum::<usize>(),
            4
        );
        // Closing the focused tab follows local visits, not the imported one.
        saved.close("files:one.rs");
        assert_eq!(saved.active(saved.focused), Some("files:two.rs"));
        assert_eq!(target, target_before);
        assert_eq!(saved.validate(), Ok(()));
    }

    #[test]
    fn duplicate_only_checkpoint_keeps_the_shared_pane_tree() {
        let mut source = TabLayout::default();
        source.open("chat:/first", |_| false);
        source.open("files:one.rs", |_| false);
        source.split_active(crate::Edge::Right);
        source.open("files:two.rs", |_| false);
        let frozen = source.clone();
        source.include_window(&frozen);
        assert!(Arc::ptr_eq(&source.root, &frozen.root));
        assert_eq!(source, frozen);

        let mut unrelated_snapshot = source.clone();
        Arc::make_mut(&mut unrelated_snapshot.root);
        assert!(!Arc::ptr_eq(&source.root, &unrelated_snapshot.root));
        source.include_window(&unrelated_snapshot);
        assert!(Arc::ptr_eq(&source.root, &frozen.root));
        assert_eq!(source, frozen);
    }

    #[test]
    fn window_checkpoint_with_no_new_tabs_can_still_repair_its_command_target() {
        let mut layout = TabLayout::default();
        layout.open("chat:/retained", |_| false);
        layout.open("fixture:focused-document", |_| false);
        layout.last_chat = Some("chat:/not-open".into());
        let mut target = Arc::new(layout);
        let snapshot = target.clone();
        TabLayout::include_shared_window(&mut target, &snapshot);
        assert_eq!(target.last_chat.as_deref(), Some("chat:/retained"));
        assert_eq!(target.active(target.focused), Some("fixture:focused-document"));
        assert!(Arc::ptr_eq(&target.root, &snapshot.root));
        assert_eq!(snapshot.last_chat.as_deref(), Some("chat:/not-open"));
    }

    #[test]
    fn checkpoint_accepts_each_id_once_in_source_reading_order_with_original_pins() {
        let mut target = TabLayout::default();
        target.open("files:present", |_| false);
        let mut source = TabLayout::default();
        source.open("files:present", |_| false);
        source.set_pinned("files:present", true);
        source.open("files:incoming-pin", |_| false);
        source.set_pinned("files:incoming-pin", true);
        source.open("files:incoming-normal", |_| false);

        target.include_window(&source);
        let pane = target.pane(target.focused).unwrap();
        assert_eq!(
            pane.tabs,
            [
                "files:incoming-pin",
                "files:present",
                "files:incoming-normal"
            ]
        );
        assert_eq!(pane.pinned, 1);
        assert_eq!(pane.active.as_deref(), Some("files:present"));
        assert_eq!(target.validate(), Ok(()));
    }
}
