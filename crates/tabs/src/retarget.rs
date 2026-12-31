//! Rename a document identity without reopening its pane or navigation state.
use super::TabLayout;

impl TabLayout {
    /// Another native window already owns the destination. Remove the source
    /// without a close visit; its reopened/history address follows the rename.
    pub fn retarget_document_to_existing(&mut self, from: &str, to: &str) {
        if from == to || super::is_chat(from) || super::is_chat(to) {
            return;
        }
        if self.contains(from) {
            self.extract(from);
        }
        self.retarget_closed(from, to);
    }

    /// Keep the existing destination on collision. If the source was the
    /// focused page, its existing destination becomes the focused page.
    pub fn retarget_document(&mut self, from: &str, to: &str) {
        if from == to || super::is_chat(from) || super::is_chat(to) {
            return;
        }
        let focused_source = self.active(self.focused) == Some(from);
        if self.contains(from) && self.contains(to) {
            self.extract(from);
            if focused_source && let Some(pane) = self.pane_of(to) {
                self.activate(pane, to);
            }
        } else {
            if self.panes_reference(from) {
                self.root_mut().for_each_pane_mut(&mut |pane| {
                    for tab in pane.tabs.iter_mut().chain(pane.history.iter_mut()) {
                        replace(tab, from, to);
                    }
                    if let Some(active) = &mut pane.active {
                        replace(active, from, to);
                    }
                });
            }
            if let Some(preview) = &mut self.preview {
                replace(preview, from, to);
            }
        }
        self.retarget_closed(from, to);
    }

    fn panes_reference(&self, from: &str) -> bool {
        self.root()
            .find_pane(&|pane| {
                pane.active.as_deref() == Some(from)
                    || pane.has(from)
                    || pane.history.iter().any(|id| id == from)
            })
            .is_some()
    }

    pub(super) fn references_for_retarget(&self, from: &str, to: &str, elsewhere: bool) -> bool {
        from != to
            && !super::is_chat(from)
            && !super::is_chat(to)
            && (self.closed.iter().any(|tab| tab.id == from)
                || (if elsewhere {
                    self.contains(from)
                } else {
                    self.preview.as_deref() == Some(from) || self.panes_reference(from)
                }))
    }

    fn retarget_closed(&mut self, from: &str, to: &str) {
        // The reopen stack owns one record per id. Only these two records
        // can collide; keep the latest pane, index and pin.
        let mut source = None;
        let mut destination = None;
        for (index, tab) in self.closed.iter().enumerate().rev() {
            if tab.id == from {
                source = Some(index);
            } else if tab.id == to {
                destination = Some(index);
            }
            if source.is_some() && destination.is_some() {
                break;
            }
        }
        let Some(source) = source else {
            return;
        };
        let closed = self.closed.make_mut();
        match destination {
            Some(destination) if destination > source => {
                closed.remove(source);
            }
            Some(destination) => {
                let id = closed.remove(destination).expect("matched record").id;
                closed[source - 1].id = id;
            }
            None => closed[source].id = to.to_owned(),
        }
    }
}

fn replace(value: &mut String, from: &str, to: &str) {
    if value == from {
        *value = to.to_owned();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChatSpaces, Edge, PaneId};

    #[test]
    fn parked_rename_preserves_shared_layout_when_absent_and_panes_when_closed() {
        const ROOT: &str = "chat:/parked";
        const CLOSED: &str = "fixture:closed";
        const RENAMED: &str = "fixture:renamed";
        let mut shared_areas = 0;
        let mut shared_trees = 0;
        for destination_elsewhere in [false, true] {
            let mut spaces = ChatSpaces::default();
            spaces.select(ROOT);
            let mut layout = spaces.active_layout().clone();
            for index in 0..64 {
                let id = format!("fixture:document-{index}");
                layout.open(&id, |_| false);
                layout.split(&id, PaneId(0), Edge::Right);
            }
            layout.open(CLOSED, |_| false);
            layout.set_pinned(CLOSED, true);
            layout.close(CLOSED);
            spaces.save_active(layout);
            let saved = spaces.active_layout_snapshot();
            spaces.select("chat:/foreground");
            let rename = |spaces: &mut ChatSpaces, from, to| {
                if destination_elsewhere {
                    spaces.retarget_document_to_existing(ROOT, from, to)
                } else {
                    spaces.retarget_document(ROOT, from, to)
                }
            };
            assert!(rename(&mut spaces, "fixture:already-gone", RENAMED));
            spaces.select(ROOT);
            shared_areas += usize::from(std::sync::Arc::ptr_eq(
                &saved,
                &spaces.active_layout_snapshot(),
            ));
            spaces.select("chat:/foreground");
            assert!(rename(&mut spaces, CLOSED, RENAMED));
            spaces.select(ROOT);
            let parked = spaces.active_layout();
            shared_trees += usize::from(std::ptr::eq(parked.root(), saved.root()));
            assert_eq!(parked.pane_count(), saved.pane_count());
            let mut expected = saved.closed.clone();
            expected.make_mut().back_mut().unwrap().id = RENAMED.to_owned();
            assert_eq!(parked.closed, expected);
            assert_eq!(spaces.validate(), Ok(()));
        }
        assert_eq!((shared_areas, shared_trees), (2, 2));
    }

    #[test]
    fn retarget_keeps_the_newest_closed_record_without_reordering_neighbors() {
        const FROM: &str = "fixture:old";
        const TO: &str = "fixture:new";
        for source_is_newer in [false, true] {
            let mut layout = TabLayout::default();
            layout.open("chat:/session", |_| false);
            layout.open("fixture:second-pane", |_| false);
            layout.split("fixture:second-pane", PaneId(0), Edge::Right);
            let right = layout.pane_of("fixture:second-pane").unwrap();
            let (earlier, later) = if source_is_newer {
                (TO, FROM)
            } else {
                (FROM, TO)
            };

            for (id, pane, pinned) in [
                ("fixture:older-unrelated", PaneId(0), false),
                (earlier, PaneId(0), false),
                ("fixture:middle-unrelated", right, true),
                (later, right, true),
                ("fixture:newer-unrelated", PaneId(0), false),
            ] {
                layout.open_in(id, pane, |_| false);
                layout.set_pinned(id, pinned);
                layout.close(id);
            }
            let mut expected = layout.closed.clone();
            expected.make_mut().remove(1);
            expected.make_mut()[2].id = TO.to_owned();
            layout.retarget_document(FROM, TO);
            assert_eq!(layout.closed, expected);
            assert_eq!(layout.validate(), Ok(()));
        }
    }

    #[test]
    fn document_retarget_preserves_panes_preview_pins_focus_and_closed_history() {
        let mut layout = TabLayout::default();
        layout.open("chat:/session", |_| false);
        layout.open("fixture:old", |_| false);
        layout.split("fixture:old", PaneId(0), Edge::Right);
        let pane = layout.pane_of("fixture:old").unwrap();
        layout.preview = Some("fixture:old".into());
        let before = layout.clone();
        layout.retarget_document("fixture:old", "fixture:new");
        assert_eq!(layout.pane_of("fixture:new"), Some(pane));
        assert_eq!(layout.focused, before.focused);
        assert_eq!(layout.preview.as_deref(), Some("fixture:new"));
        let restored: TabLayout =
            serde_json::from_str(&serde_json::to_string(&layout).unwrap()).unwrap();
        assert_eq!(restored.pane_of("fixture:new"), Some(pane));
        assert_eq!(restored.preview.as_deref(), Some("fixture:new"));
        assert_eq!(restored.focused, layout.focused);
        layout.keep("fixture:new");
        layout.set_pinned("fixture:new", true);
        layout.retarget_document("fixture:new", "fixture:kept");
        assert!(layout.is_pinned("fixture:kept"));
        assert!(layout.preview.is_none());
        layout.close("fixture:kept");
        layout.retarget_document("fixture:kept", "fixture:reopen");
        assert_eq!(layout.closed_ids().collect::<Vec<_>>(), ["fixture:reopen"]);
        assert!(layout.validate().is_ok());
        let saved = serde_json::to_string(&layout).unwrap();
        let restored: TabLayout = serde_json::from_str(&saved).unwrap();
        assert!(restored.validate().is_ok());
    }

    #[test]
    fn retarget_keeps_nested_pane_layout_and_visits_on_rename() {
        let mut layout = TabLayout::default();
        layout.open("chat:/session", |_| false);
        layout.open("fixture:left", |_| false);
        layout.split("fixture:left", PaneId(0), Edge::Left);
        let left = layout.pane_of("fixture:left").unwrap();
        layout.open("fixture:top", |_| false);
        layout.split("fixture:top", left, Edge::Top);
        let top = layout.pane_of("fixture:top").unwrap();
        layout.set_pinned("fixture:top", true);
        let ids = layout.pane_ids();
        let focus = layout.focused;
        layout.retarget_document("fixture:top", "fixture:renamed");
        assert_eq!(layout.pane_ids(), ids);
        assert_eq!(layout.focused, focus);
        assert_eq!(layout.pane_of("fixture:renamed"), Some(top));
        assert_eq!(layout.active(top), Some("fixture:renamed"));
        assert!(layout.is_pinned("fixture:renamed"));
        assert!(
            layout
                .pane(top)
                .unwrap()
                .history
                .iter()
                .any(|id| id == "fixture:renamed")
        );
        assert!(!layout.contains("fixture:top"));
        assert!(layout.validate().is_ok());
    }

    #[test]
    fn existing_destination_is_reused_and_other_session_is_untouched() {
        let mut spaces = ChatSpaces::default();
        spaces.select("chat:/one");
        let mut layout = spaces.active_layout().clone();
        layout.open("fixture:new", |_| false);
        layout.set_pinned("fixture:new", true);
        layout.open("fixture:old", |_| false);
        layout.split("fixture:old", PaneId(0), Edge::Right);
        let destination = layout.pane_of("fixture:new").unwrap();
        layout.preview = Some("fixture:old".into());
        spaces.save_active(layout);
        spaces.select("chat:/two");
        let mut other = spaces.active_layout().clone();
        other.open("fixture:old", |_| false);
        spaces.save_active(other.clone());
        assert!(spaces.retarget_document("chat:/one", "fixture:old", "fixture:new"));
        assert_eq!(spaces.active_layout(), &other);
        spaces.select("chat:/one");
        let layout = spaces.active_layout();
        assert!(!layout.contains("fixture:old"));
        assert_eq!(layout.pane_of("fixture:new"), Some(destination));
        assert!(layout.is_pinned("fixture:new"));
        assert!(layout.preview.is_none());
        assert_eq!(layout.active(layout.focused), Some("fixture:new"));
        assert!(spaces.validate().is_ok());
    }
}
