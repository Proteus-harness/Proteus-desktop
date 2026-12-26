//! Loading fills an existing selection; network completion never navigates.
use std::{cell::Cell, collections::HashMap, rc::Rc};

use super::OpenDocument;
use crate::tabs::{ChatKey, ChatSpaces, TabLayout};

/// A deletion notification can retire a request before its RPC returns.
/// A later delete of the same key must not inherit that acknowledgement.
#[derive(Default)]
pub(in crate::ui) struct PendingDeletes(HashMap<ChatKey, Rc<()>>);

impl PendingDeletes {
    pub(in crate::ui) fn contains(&self, key: &ChatKey) -> bool {
        self.0.contains_key(key)
    }

    pub(in crate::ui) fn iter(&self) -> impl Iterator<Item = &ChatKey> {
        self.0.keys()
    }

    pub(in crate::ui) fn insert(&mut self, key: ChatKey) -> Option<Rc<()>> {
        let std::collections::hash_map::Entry::Vacant(entry) = self.0.entry(key) else {
            return None;
        };
        Some(entry.insert(Rc::new(())).clone())
    }

    pub(super) fn take(&mut self, key: &ChatKey, token: &Rc<()>) -> bool {
        if !self
            .0
            .get(key)
            .is_some_and(|active| Rc::ptr_eq(active, token))
        {
            return false;
        }
        self.forget(key);
        true
    }

    pub(super) fn forget(&mut self, key: &ChatKey) {
        self.0.remove(key);
    }
}

/// Only the first caller starts a resume. A later click may keep the tab or
/// request focus; rendering the loading view alone changes neither.
pub(super) fn claim(
    opening: &mut HashMap<String, Rc<Cell<Option<OpenDocument>>>>,
    id: &str,
    open: Option<OpenDocument>,
) -> Option<Rc<Cell<Option<OpenDocument>>>> {
    if let Some(pending) = opening.get(id) {
        if let Some(open) = open {
            let previous = pending.get().unwrap_or(open);
            pending.set(Some(OpenDocument {
                preview: previous.preview && open.preview,
                focus: previous.focus || open.focus,
            }));
        }
        return None;
    }
    let pending = Rc::new(Cell::new(open));
    opening.insert(id.to_owned(), pending.clone());
    Some(pending)
}

/// Consume only this load's acknowledgement. An old request of the same
/// thread cannot consume a newer request or restore a tab the user closed.
pub(super) fn take<T: Copy>(
    opening: &mut HashMap<String, Rc<Cell<T>>>,
    id: &str,
    pending: &Rc<Cell<T>>,
    spaces: &ChatSpaces,
) -> Option<T> {
    if !opening
        .get(id)
        .is_some_and(|active| Rc::ptr_eq(active, pending))
    {
        return None;
    }
    opening.remove(id);
    spaces.needs_chat(id).then(|| pending.get())
}

pub(super) fn may_focus(
    layout: &TabLayout,
    id: &str,
    settings_open: bool,
    requested: bool,
) -> bool {
    requested && !settings_open && layout.active(layout.focused) == Some(id)
}

/// The workspace and its completion each hold one half. Dropping either
/// releases the saved layout, not the request: creating the chat still succeeds.
pub(in crate::ui) struct CreationTicket(Rc<Cell<Option<TabLayout>>>);

impl CreationTicket {
    pub(super) fn begin(current: &mut Option<Self>, layout: &TabLayout) -> Self {
        let snapshot = Rc::new(Cell::new(Some(layout.clone())));
        *current = Some(Self(Rc::clone(&snapshot)));
        Self(snapshot)
    }

    pub(super) fn take(&self, current: &mut Option<Self>) -> Option<TabLayout> {
        let _workspace = current.take_if(|active| Rc::ptr_eq(&active.0, &self.0))?;
        self.0.take()
    }
}

impl Drop for CreationTicket {
    fn drop(&mut self) {
        self.0.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delete_notification_then_retry_ignores_the_first_acknowledgement() {
        let mut deletes = PendingDeletes::default();
        let key = ChatKey::Codex("thread".into());
        let first = deletes.insert(key.clone()).unwrap();
        assert!(deletes.insert(key.clone()).is_none());
        deletes.forget(&key);
        let retry = deletes.insert(key.clone()).unwrap();
        assert!(!deletes.take(&key, &first));
        assert!(deletes.take(&key, &retry));
        assert!(!deletes.contains(&key));
    }

    #[test]
    fn replies_in_reverse_order_do_not_change_the_latest_selection() {
        let mut layout = TabLayout::default();
        let first = Rc::new(Cell::new(true));
        let second = Rc::new(Cell::new(true));
        let mut opening = HashMap::from([
            ("codex:a".into(), first.clone()),
            ("codex:b".into(), second.clone()),
        ]);
        layout.open("codex:a", |_| false);
        layout.open("codex:b", |_| false);
        assert_eq!(
            take(
                &mut opening,
                "codex:b",
                &second,
                &ChatSpaces::from_layout(layout.clone())
            ),
            Some(true)
        );
        assert!(may_focus(&layout, "codex:b", false, true));
        assert_eq!(
            take(
                &mut opening,
                "codex:a",
                &first,
                &ChatSpaces::from_layout(layout.clone())
            ),
            Some(true)
        );
        assert!(!may_focus(&layout, "codex:a", false, true));
        assert_eq!(layout.active(layout.focused), Some("codex:b"));
    }

    #[test]
    fn replaced_preview_and_closed_chat_ignore_delayed_replies() {
        for close in [false, true] {
            let mut layout = TabLayout::default();
            let pending = Rc::new(Cell::new(true));
            let mut opening = HashMap::from([("codex:a".into(), pending.clone())]);
            layout.open_preview("codex:a", |_| false);
            if close {
                layout.close("codex:a");
            } else {
                layout.open_preview("codex:b", |_| false);
            }
            assert_eq!(
                take(
                    &mut opening,
                    "codex:a",
                    &pending,
                    &ChatSpaces::from_layout(layout.clone())
                ),
                None
            );
            assert!(opening.is_empty());
            assert!(!layout.contains("codex:a"));
        }
    }

    #[test]
    fn old_reply_cannot_consume_reopened_chat_request() {
        let mut layout = TabLayout::default();
        layout.open("codex:a", |_| false);
        let old = Rc::new(Cell::new(true));
        let replacement = Rc::new(Cell::new(false));
        let mut opening = HashMap::from([("codex:a".into(), replacement.clone())]);
        assert_eq!(
            take(
                &mut opening,
                "codex:a",
                &old,
                &ChatSpaces::from_layout(layout.clone())
            ),
            None
        );
        assert_eq!(
            take(
                &mut opening,
                "codex:a",
                &replacement,
                &ChatSpaces::from_layout(layout.clone())
            ),
            Some(false)
        );
    }

    #[test]
    fn background_area_reply_fills_original_tab_without_focus() {
        let mut spaces = ChatSpaces::default();
        spaces.select("codex:a");
        spaces.select("codex:b");
        let pending = Rc::new(Cell::new(true));
        let mut opening = HashMap::from([("codex:a".into(), pending.clone())]);
        assert_eq!(take(&mut opening, "codex:a", &pending, &spaces), Some(true));
        assert!(!may_focus(spaces.active_layout(), "codex:a", false, true));
        assert_eq!(spaces.active_root(), Some("codex:b"));
    }

    #[test]
    fn opening_settings_or_previewing_preserves_keyboard_focus() {
        let mut layout = TabLayout::default();
        layout.open("codex:a", |_| false);
        assert!(!may_focus(&layout, "codex:a", true, true));
        assert!(!may_focus(&layout, "codex:a", false, false));
        assert!(may_focus(&layout, "codex:a", false, true));
    }

    #[test]
    fn only_latest_new_chat_may_select_even_when_layout_did_not_change() {
        let layout = TabLayout::default();
        let mut current = None;
        let first = CreationTicket::begin(&mut current, &layout);
        let latest = CreationTicket::begin(&mut current, &layout);
        assert!(first.take(&mut current).is_none());
        assert_eq!(latest.take(&mut current), Some(layout));
        assert!(first.take(&mut current).is_none());
        assert!(latest.take(&mut current).is_none());
    }

    #[test]
    fn completing_in_a_different_window_keeps_both_choices() {
        let layout = TabLayout::default();
        let (mut one, mut two) = (None, None);
        let a = CreationTicket::begin(&mut one, &layout);
        let b = CreationTicket::begin(&mut two, &layout);
        assert!(a.take(&mut two).is_none());
        assert!(a.take(&mut one).is_some());
        assert!(b.take(&mut two).is_some());
    }

    #[test]
    fn either_side_dropping_releases_the_pending_layout() {
        let layout = TabLayout::default();
        let mut current = None;
        let completion = CreationTicket::begin(&mut current, &layout);
        drop(current.take());
        assert!(completion.take(&mut current).is_none());

        let completion = CreationTicket::begin(&mut current, &layout);
        drop(completion);
        assert!(current.as_ref().unwrap().0.take().is_none());
    }
}
