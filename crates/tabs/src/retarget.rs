//! Rename a document identity without reopening its pane or navigation state.
use super::{ChatSpaces, TabLayout};

impl TabLayout {
    /// Another native window already owns the destination. Remove the source
    /// without a close visit; its reopened/history address follows the rename.
    pub fn retarget_document_to_existing(&mut self, from: &str, to: &str) {
        if from == to || super::is_chat(from) || super::is_chat(to) {
            return;
        }
        self.extract(from);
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
            self.root_mut().for_each_pane_mut(&mut |pane| {
                for tab in pane.tabs.iter_mut().chain(pane.history.iter_mut()) {
                    replace(tab, from, to);
                }
                if let Some(active) = &mut pane.active {
                    replace(active, from, to);
                }
            });
            if let Some(preview) = &mut self.preview {
                replace(preview, from, to);
            }
        }
        self.retarget_closed(from, to);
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
        match destination {
            Some(destination) if destination > source => {
                self.closed.remove(source);
            }
            Some(destination) => {
                let id = self.closed.remove(destination).expect("matched record").id;
                self.closed[source - 1].id = id;
            }
            None => self.closed[source].id = to.to_owned(),
        }
    }
}

impl ChatSpaces {
    pub fn retarget_document_to_existing(&mut self, root: &str, from: &str, to: &str) -> bool {
        let Some(layout) = self.root_layout_mut(root) else {
            return false;
        };
        layout.retarget_document_to_existing(from, to);
        true
    }

    /// Exact retained session area only; another session with identical
    /// document arguments is independent.
    pub fn retarget_document(&mut self, root: &str, from: &str, to: &str) -> bool {
        let Some(layout) = self.root_layout_mut(root) else {
            return false;
        };
        layout.retarget_document(from, to);
        true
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
    use crate::{Edge, PaneId};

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
            expected.remove(1);
            expected[2].id = TO.to_owned();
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
