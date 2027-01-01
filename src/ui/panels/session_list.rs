//! Search and keyboard control of the session list: the filter narrows it
//! by title, arrows move the cursor, Enter opens the session under it and
//! F2 renames it. Esc clears the filter, then returns focus to the active tab.

use proteus_tabs::ChatKey;
use std::borrow::Borrow;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;

use crate::preferences::Preferences;
use crate::sessions::SessionPlace;
use crate::ui::workspace::Workspace;
use crate::ui::{kit, motion, prefs};

const LIST_CONTEXT: &str = "ProteusSessionList";
const OVERDRAW: Pixels = px(240.);
/// The whole panel, the filter included.
const PANEL_CONTEXT: &str = "ProteusSessions";

gpui_kit::actions!(
    proteus_sessions,
    [
        SelectNext,
        SelectPrevious,
        SelectFirst,
        SelectLast,
        OpenSession,
        RenameSession,
        FocusFilter,
        Dismiss,
    ]
);

pub(in crate::ui) fn bind_keys(cx: &mut App) {
    let context = Some(LIST_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("down", SelectNext, context),
        KeyBinding::new("up", SelectPrevious, context),
        KeyBinding::new("home", SelectFirst, context),
        KeyBinding::new("end", SelectLast, context),
        KeyBinding::new("enter", OpenSession, context),
        KeyBinding::new("f2", RenameSession, context),
        KeyBinding::new("ctrl-f", FocusFilter, Some(PANEL_CONTEXT)),
        KeyBinding::new("escape", Dismiss, Some(PANEL_CONTEXT)),
    ]);
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum ItemId {
    Heading(&'static str),
    Project(Rc<Path>),
    More(Rc<Path>),
    Archive,
    Session(Rc<ChatKey>, SessionPlace),
    Empty,
}

#[derive(PartialEq, Eq)]
pub(super) enum OrderGroup {
    Pinned,
    Project(Rc<Path>),
    Children(Rc<ChatKey>),
}

pub(super) fn branch_key(path: &ChatKey) -> SharedString {
    format!("session-branch-{path}").into()
}

#[derive(PartialEq, Eq)]
pub(super) struct LayoutSlot {
    pub id: ItemId,
    pub focus: Option<FocusHandle>,
}

impl LayoutSlot {
    pub(super) fn session(&self) -> Option<(&ChatKey, SessionPlace)> {
        match &self.id {
            ItemId::Session(key, place) => Some((key.as_ref(), *place)),
            _ => None,
        }
    }
}

pub(in crate::ui) struct SessionList {
    // Cancel the filter callbacks with their owning list.
    _filter_events: Subscription,
    pub filter: Entity<InputState>,
    /// What the filter holds, trimmed.
    pub search: String,
    /// The row the arrows are on, when they moved.
    pub cursor: Option<(ChatKey, SessionPlace)>,
    /// Positions of session rows in the current layout, including off-screen rows.
    session_slots: Vec<usize>,
    /// Session ordinal of the first direct hit, skipping context-only ancestors.
    first_match: Option<usize>,
    slots: Vec<LayoutSlot>,
    /// A more button clicked at the viewport top. Its new rows belong here
    /// even though they are listed above the button.
    more_at_top: Option<Rc<Path>>,
    pub(super) scroll: ListState,
    row_hint: Pixels,
    moving_branches: Vec<Range<usize>>,
    pub focus: FocusHandle,
    /// Search starts expanded. Folding a result must not edit the unfiltered list.
    search_collapsed: HashSet<PathBuf>,
    /// Project folders showing all their chats, not only the latest.
    pub expanded: HashSet<PathBuf>,
    /// Parent sessions whose child-session branch is open.
    pub branches: HashSet<ChatKey>,
}

impl SessionList {
    pub(in crate::ui) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Поиск по сессиям"));
        let events = cx.subscribe_in(
            &filter,
            window,
            |this, state, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.session_list
                        .set_search(kit::trimmed_input(state.read(cx)));
                    this.continue_codex_catalogs(cx);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.enter_session_list(window, cx),
                _ => {}
            },
        );
        let row_hint = row_height(window);
        Self {
            _filter_events: events,
            filter,
            search: String::new(),
            cursor: None,
            session_slots: Vec::new(),
            first_match: None,
            slots: Vec::new(),
            more_at_top: None,
            scroll: ListState::new(0, ListAlignment::Top, OVERDRAW)
                .with_uniform_item_height(row_hint),
            row_hint,
            moving_branches: Vec::new(),
            focus: cx.focus_handle(),
            search_collapsed: HashSet::new(),
            expanded: HashSet::new(),
            branches: HashSet::new(),
        }
    }

    fn set_search(&mut self, query: String) {
        if self.search != query {
            self.search = query;
            self.search_collapsed.clear();
            self.more_at_top = None;
            // Never select a previous query's result before the next layout.
            self.first_match = None;
        }
    }

    pub(super) fn project_open(&self, path: &Path, prefs: &Preferences) -> bool {
        if self.search.is_empty() {
            !prefs.collapsed_projects.contains(path)
        } else {
            !self.search_collapsed.contains(path)
        }
    }

    pub(super) fn toggle_project(&mut self, path: &Path, cx: &mut App) -> bool {
        let open = !self.project_open(path, prefs::current(cx));
        if self.search.is_empty() {
            prefs::set_project_open(path, open, cx);
        } else if open {
            self.search_collapsed.remove(path);
        } else {
            self.search_collapsed.insert(path.to_path_buf());
        }
        if !open && self.more_at_top.as_deref() == Some(path) {
            self.more_at_top = None;
        }
        open
    }

    pub(super) fn toggle_branch(&mut self, key: &ChatKey, cx: &mut App) {
        // Read the live target, not the state captured by the last paint. Two
        // clicks can arrive before the list has rendered the first one.
        let open = !self.branches.remove(key);
        if open {
            self.branches.insert(key.clone());
        }
        // Workspace::render drives these unscoped clocks, including reversals.
        motion::toggled(branch_key(key), open, cx);
    }

    pub(super) fn animation_row_limit(&self, window: &Window) -> usize {
        let viewport = self.scroll.viewport_bounds().size.height;
        ((viewport + 2. * OVERDRAW) / row_height(window)).ceil() as usize
    }

    pub(super) fn more_toggled(&mut self, path: &Rc<Path>, open: bool) {
        let at_top = open
            && self
                .slots
                .get(self.scroll.logical_scroll_top().item_ix)
                .is_some_and(|slot| matches!(&slot.id, ItemId::More(key) if key == path));
        self.more_at_top = at_top.then(|| path.clone());
    }

    // Existing rows can start closing without a splice. Invalidate them on
    // that first frame too, and clear the last clipped measurement at rest.
    pub(super) fn remeasure_branches(&mut self, moving: impl Iterator<Item = Range<usize>>) {
        let mut dirty = std::mem::take(&mut self.moving_branches);
        self.moving_branches.extend(moving);
        dirty.extend(self.moving_branches.iter().cloned());
        dirty.sort_unstable_by_key(|rows| rows.start);
        // A nested reveal and its parent can cover the same slots.
        let mut end = 0;
        for rows in dirty {
            let start = rows.start.max(end);
            if start < rows.end {
                end = rows.end;
                self.scroll.remeasure_items(start..end);
            }
        }
    }

    pub(super) fn set_layout(
        &mut self,
        slots: Vec<LayoutSlot>,
        session_slots: Vec<usize>,
        first_match: Option<usize>,
        window: &Window,
    ) {
        // GPUI Fast remembers the hint for future splices. Reapplying it
        // on each toggle discards measurements of every unaffected row.
        let hint = row_height(window);
        if self.row_hint != hint {
            self.row_hint = hint;
            self.scroll.clone().with_uniform_item_height(hint);
        }
        let revealed = self.new_rows_at_more(&slots);
        let (prefix, suffix) = crate::order::shared_ends_by(&self.slots, &slots, LayoutSlot::eq);
        if prefix != self.slots.len() || prefix != slots.len() {
            // Old ranges still identify the right rows only *before* the
            // splice. Invalidate this frame's ranges in the new coordinates.
            for rows in self.moving_branches.drain(..) {
                self.scroll.remeasure_items(rows);
            }
            let replacement = &slots[prefix..slots.len() - suffix];
            let removed = prefix..self.slots.len() - suffix;
            let top = self.scroll.logical_scroll_top();
            // Simultaneous folds can bracket the top row. GPUI resets an
            // anchor inside a splice to its start, even when the same row
            // survives between the folds. Preserve that row and pixel offset.
            let anchor = if self.slots.is_empty()
                || (prefix == 0 && top.item_ix == 0 && top.offset_in_item == px(0.))
            {
                // At the very top a new shortcut heading should be visible.
                // GPUI otherwise anchors the old first row (or empty sentinel).
                Some(ListOffset {
                    item_ix: 0,
                    offset_in_item: px(0.),
                })
            } else if removed.contains(&top.item_ix) {
                let id = &self.slots[top.item_ix].id;
                replacement
                    .iter()
                    .position(|slot| &slot.id == id)
                    .map(|index| ListOffset {
                        item_ix: prefix + index,
                        offset_in_item: top.offset_in_item,
                    })
                    .or_else(|| {
                        self.neighbor_after_removal(
                            &slots,
                            top.item_ix,
                            replacement.is_empty().then_some(&removed),
                        )
                    })
            } else {
                None
            };
            self.scroll
                .splice_focusable(removed, replacement.iter().map(|slot| slot.focus.clone()));
            if let Some(anchor) = revealed.or(anchor) {
                self.scroll.scroll_to(anchor);
            }
        }
        self.slots = slots;
        self.session_slots = session_slots;
        self.first_match = first_match.filter(|&index| index < self.session_slots.len());
    }

    fn new_rows_at_more(&mut self, slots: &[LayoutSlot]) -> Option<ListOffset> {
        let path = self.more_at_top.clone()?;
        let more = ItemId::More(path.clone());
        let old_top = self.scroll.logical_scroll_top().item_ix;
        if self.slots.get(old_top).is_none_or(|slot| slot.id != more) {
            self.more_at_top = None;
            return None;
        }
        let folder = ItemId::Project(path);
        let body_start = |slots: &[LayoutSlot]| {
            slots
                .iter()
                .position(|slot| slot.id == folder)
                .map(|index| index + 1)
        };
        let (Some(start), Some(before)) = (body_start(slots), body_start(&self.slots[..old_top]))
        else {
            self.more_at_top = None;
            return None;
        };
        let end = start
            + slots[start..]
                .iter()
                .take_while(|slot| slot.session().is_some())
                .count();
        // An exhausted cursor can remove the button in the very layout that
        // inserts the final chats. Resolve those rows before losing the anchor.
        if slots.get(end).is_none_or(|slot| slot.id != more) {
            self.more_at_top = None;
        }
        if end - start <= old_top - before {
            // A remote page may still be on its way.
            return None;
        }
        let old = &self.slots[before..old_top];
        let next = &slots[start..end];
        let first_appended = &next[old.len()].id;
        // A matching old prefix proves each row is already known. In the
        // append-only case, also prove the first appended row is new.
        let proven = old
            .iter()
            .zip(next)
            .take_while(|(old, next)| old.id == next.id && &old.id != first_appended)
            .count();
        let new = if proven == old.len() {
            proven
        } else {
            let old_rows: HashSet<_> = old.iter().map(|slot| &slot.id).collect();
            proven + next[proven..].iter().position(|slot| !old_rows.contains(&slot.id))?
        };
        self.more_at_top = None;
        Some(ListOffset {
            item_ix: start + new,
            offset_in_item: px(0.),
        })
    }

    /// When closing removes the top row, continue with the nearest old row
    /// below it, or above it at the end. Reset the removed row's inner offset.
    /// Search the old order so another newly opened folder cannot take over.
    fn neighbor_after_removal(
        &self,
        slots: &[LayoutSlot],
        old_top: usize,
        deleted: Option<&std::ops::Range<usize>>,
    ) -> Option<ListOffset> {
        if let Some(deleted) = deleted.filter(|range| range.end == old_top + 1) {
            // The very next old row survived or, for a single last-row
            // deletion, the preceding row survived. Other cases may find a
            // duplicate of a deleted neighbor and need the full lookup.
            let neighbor = self.slots.get(deleted.end).or_else(|| {
                (deleted.start == old_top)
                    .then(|| old_top.checked_sub(1))
                    .flatten()
                    .and_then(|row| self.slots.get(row))
            });
            if let Some(neighbor) = neighbor {
                return slots
                    .iter()
                    .rposition(|slot| slot.id == neighbor.id)
                    .map(|item_ix| ListOffset {
                        item_ix,
                        offset_in_item: px(0.),
                    });
            }
        }
        let positions: HashMap<_, _> = slots
            .iter()
            .enumerate()
            .map(|(index, slot)| (&slot.id, index))
            .collect();
        let neighbor = self.slots[old_top + 1..]
            .iter()
            .chain(self.slots[..old_top].iter().rev())
            .find_map(|slot| positions.get(&slot.id))?;
        Some(ListOffset {
            item_ix: *neighbor,
            offset_in_item: px(0.),
        })
    }

    fn cursor_position<K: Borrow<ChatKey>>(
        &self,
        active: impl FnOnce() -> Option<K>,
    ) -> Option<usize> {
        // Prefer the exact occurrence. If it disappeared (unpin, fold or
        // filter), keep the same chat selected wherever it remains visible.
        let at = |key: &ChatKey, preferred: Option<SessionPlace>| {
            let mut fallback = None;
            for (index, &slot) in self.session_slots.iter().enumerate() {
                if let Some((candidate, place)) = self.slots[slot].session()
                    && candidate == key
                {
                    if preferred.is_none_or(|p| p == place) {
                        return Some(index);
                    }
                    fallback = Some(index);
                }
            }
            fallback
        };
        self.cursor
            .as_ref()
            .and_then(|(key, place)| at(key, Some(*place)))
            .or_else(|| active().and_then(|key| at(key.borrow(), None)))
    }

    fn session_at(&self, ordinal: usize) -> (&ChatKey, SessionPlace, usize) {
        let slot = self.session_slots[ordinal];
        let (key, place) = self.slots[slot].session().expect("session slot");
        (key, place, slot)
    }

    pub(super) fn visible_cursor(&self, active: Option<&ChatKey>) -> Option<(&ChatKey, usize)> {
        self.cursor_position(|| active).map(|row| {
            let (key, _, slot) = self.session_at(row);
            (key, slot)
        })
    }

    fn reveal_slot(&self, index: usize) {
        if self.scroll.bounds_for_item(index).is_some() {
            self.scroll.scroll_to_reveal_item(index);
        } else {
            // Home/End can jump past every measured row. Place the target
            // directly at the anchor when its measured bounds aren't known.
            self.scroll.scroll_to(ListOffset {
                item_ix: index,
                offset_in_item: px(0.),
            });
        }
    }
}

fn row_height(window: &Window) -> Pixels {
    (kit::compact_row_height() + kit::compact_row_gap()).to_pixels(window.rem_size())
}

impl Workspace {
    /// Registers the list keys on the panel.
    pub(super) fn session_list_actions(&self, element: Div, cx: &mut Context<Self>) -> Div {
        element
            .key_context(LIST_CONTEXT)
            .track_focus(&self.session_list.focus)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step_session(1, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step_session(-1, cx)))
            .on_action(
                cx.listener(|this, _: &SelectFirst, _, cx| this.step_session(isize::MIN, cx)),
            )
            .on_action(cx.listener(|this, _: &SelectLast, _, cx| this.step_session(isize::MAX, cx)))
            .on_action(cx.listener(|this, _: &OpenSession, window, cx| {
                if let Some((dir, _, _)) = this.session_action_target() {
                    this.select_session(dir, 2, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &RenameSession, window, cx| {
                if let Some((dir, place, slot)) = this.session_action_target() {
                    this.session_list.reveal_slot(slot);
                    this.start_rename(dir, place, window, cx);
                }
            }))
    }

    /// Esc anywhere on the panel, the filter included.
    pub(super) fn session_panel_actions(&self, element: Div, cx: &mut Context<Self>) -> Div {
        element
            .key_context(PANEL_CONTEXT)
            .on_action(cx.listener(|this, _: &FocusFilter, window, cx| {
                crate::ui::search::focus(&this.session_list.filter, window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &Dismiss, window, cx| this.dismiss_session_list(window, cx)),
            )
    }

    fn dismiss_session_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let filter = self.session_list.filter.clone();
        if filter.read(cx).text().len() == 0 {
            self.focus_active(window, cx);
            return;
        }
        filter.update(cx, |filter, cx| filter.set_value("", window, cx));
        self.session_list.set_search(String::new());
        cx.notify();
    }

    /// A key and actual native list slot for the same visible target.
    fn session_action_target(&self) -> Option<(ChatKey, SessionPlace, usize)> {
        let position = self.session_cursor_position()?;
        let (key, place, slot) = self.session_list.session_at(position);
        Some((key.clone(), place, slot))
    }

    fn session_cursor_position(&self) -> Option<usize> {
        self.session_list.cursor_position(|| self.active_chat_key())
    }

    /// Moves the cursor by `offset` rows; `isize::MIN`/`MAX` jump to the ends.
    fn step_session(&mut self, offset: isize, cx: &mut Context<Self>) {
        let count = self.session_list.session_slots.len();
        if count == 0 {
            return;
        }
        // Home and End don't depend on the cursor or on the active tab.
        let current = match offset {
            isize::MIN | isize::MAX => None,
            _ => self.session_cursor_position(),
        };
        let next = cursor_index(count, current, offset);
        self.move_session_cursor(next, cx);
    }

    fn move_session_cursor(&mut self, index: usize, cx: &mut Context<Self>) {
        let (dir, place, slot) = self.session_list.session_at(index);
        self.session_list.reveal_slot(slot);
        self.session_list.cursor = Some((dir.clone(), place));
        cx.notify();
    }

    /// Enter selects the first hit. Keep typing in the filter if there are none.
    fn enter_session_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(first) = self.session_list.first_match else {
            return;
        };
        self.session_list.focus.focus(window, cx);
        self.move_session_cursor(first, cx);
    }
}

fn cursor_index(len: usize, current: Option<usize>, offset: isize) -> usize {
    let last = len.saturating_sub(1) as isize;
    match offset {
        isize::MIN => 0,
        isize::MAX => last as usize,
        _ => match current {
            Some(current) => (current as isize).saturating_add(offset).clamp(0, last) as usize,
            None if offset > 0 => 0,
            None => last as usize,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{SessionPlace, Workspace, cursor_index};
    use crate::conversations::ConversationSummary;
    use crate::ui::{operations, prefs};
    use gpui_kit::*;
    use proteus_tabs::ChatKey;

    #[::core::prelude::v1::test]
    fn final_catalog_page_keeps_the_first_revealed_chat_at_the_more_anchor() {
        use super::{ItemId, LayoutSlot};
        use std::{path::Path, rc::Rc};

        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        app.add_empty_window().update(|window, cx| {
            let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
            workspace.update(cx, |workspace, _| {
                let list = &mut workspace.session_list;
                let path: Rc<Path> = Path::new("/paged").into();
                let next: Rc<Path> = Path::new("/next").into();
                let chat = |name: &str| {
                    ItemId::Session(Rc::new(ChatKey::Codex(name.into())), SessionPlace::Tree)
                };
                let layout = |tail: ItemId| {
                    [
                        ItemId::Project(path.clone()),
                        chat("old1"),
                        chat("old2"),
                        tail,
                        ItemId::Project(next.clone()),
                        chat("other"),
                    ]
                    .map(|id| LayoutSlot { id, focus: None })
                    .into()
                };
                list.set_layout(layout(ItemId::More(path.clone())), vec![], None, window);
                list.scroll.scroll_to(ListOffset {
                    item_ix: 3,
                    offset_in_item: px(0.),
                });
                list.more_toggled(&path, true);
                // A still-pending remote read does not consume the reveal.
                list.set_layout(layout(ItemId::More(path.clone())), vec![], None, window);
                assert!(list.more_at_top.is_some());
                // No next cursor and ≤ 5 roots: the button disappears when
                // the last matching chat arrives, not in a separate layout.
                // A server overlap can place a known chat before the first new one.
                // Test the anchor calculation without installing duplicated rows.
                let mut overlapping = layout(chat("final"));
                overlapping.insert(3, LayoutSlot { id: chat("old2"), focus: None });
                assert_eq!(list.new_rows_at_more(&overlapping).unwrap().item_ix, 4);
                assert!(list.more_at_top.is_none());
                list.more_toggled(&path, true);
                list.set_layout(layout(chat("final")), vec![], None, window);
                assert_eq!(list.scroll.logical_scroll_top().item_ix, 3);
                assert!(list.more_at_top.is_none());
            });
        });
    }

    #[::core::prelude::v1::test]
    fn closing_the_anchor_folder_keeps_the_next_old_row_even_if_another_folder_opens() {
        use super::{ItemId, LayoutSlot};
        use std::path::Path;
        use std::rc::Rc;

        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        app.add_empty_window().update(|window, cx| {
            let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
            workspace.update(cx, |workspace, _| {
                let list = &mut workspace.session_list;
                let folder = |path: &str| LayoutSlot {
                    id: ItemId::Project(Path::new(path).into()),
                    focus: None,
                };
                let chat = |name: &str| LayoutSlot {
                    id: ItemId::Session(Rc::new(ChatKey::Codex(name.into())), SessionPlace::Tree),
                    focus: None,
                };
                list.set_layout(
                    vec![
                        folder("/closed"),
                        folder("/open"),
                        chat("old"),
                        folder("/anchor"),
                    ],
                    vec![],
                    None,
                    window,
                );
                list.scroll.scroll_to(ListOffset {
                    item_ix: 2,
                    offset_in_item: px(9.),
                });
                list.set_layout(
                    vec![
                        folder("/closed"),
                        chat("new"),
                        folder("/open"),
                        folder("/anchor"),
                    ],
                    vec![],
                    None,
                    window,
                );
                assert_eq!(
                    list.scroll.logical_scroll_top(),
                    ListOffset {
                        item_ix: 3,
                        offset_in_item: px(0.),
                    }
                );
            });
        });
    }

    #[::core::prelude::v1::test]
    fn folding_filtered_projects_never_changes_the_normal_list() {
        let mut cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        cx.add_empty_window().update(|window, cx| {
            let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
            workspace.update(cx, |workspace, cx| {
                let list = &mut workspace.session_list;
                let normal = std::path::Path::new("/normal");
                let folded = std::path::Path::new("/folded");
                assert!(!list.toggle_project(folded, cx));
                list.set_search("first".into());
                assert!(list.project_open(folded, prefs::current(cx)));
                assert!(!list.toggle_project(normal, cx));
                assert!(!list.project_open(normal, prefs::current(cx)));
                let saved = &prefs::current(cx).collapsed_projects;
                assert!(saved.contains(folded));
                assert!(!saved.contains(normal));
                list.set_search("second".into());
                assert!(list.project_open(normal, prefs::current(cx)));
                list.set_search(String::new());
                assert!(!list.project_open(folded, prefs::current(cx)));
                assert!(list.project_open(normal, prefs::current(cx)));
            });
        });
    }

    #[::core::prelude::v1::test]
    fn filter_enter_selects_the_first_hit_and_keeps_focus_without_hits() {
        let mut cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        cx.add_empty_window().update(|window, cx| {
            let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
            workspace.update(cx, |workspace, cx| {
                let key = |name: &str| ChatKey::Codex(name.to_owned());
                workspace.sessions = [
                    ("main", None),
                    ("worker", Some("main")),
                    ("needle", Some("worker")),
                ]
                .into_iter()
                .map(|(name, parent)| ConversationSummary {
                    key: key(name),
                    proteus_session_id: None,
                    parent: parent.map(key),
                    workspace_path: "/synthetic/project".into(),
                    message_count: 1,
                    updated_at_ms: None,
                    preview: Some(name.into()),
                    activity: None,
                })
                .collect::<Vec<_>>()
                .into();
                let filter = workspace.session_list.filter.focus_handle(cx);
                filter.focus(window, cx);
                workspace.session_list.search = "needle".into();
                let _ = workspace.render_sessions(window, cx);
                workspace.enter_session_list(window, cx);
                assert!(workspace.session_list.focus.is_focused(window));
                assert_eq!(workspace.session_action_target().unwrap().0, key("needle"));
                workspace.step_session(-1, cx);
                assert_eq!(workspace.session_action_target().unwrap().0, key("worker"));

                filter.focus(window, cx);
                workspace.session_list.search = "missing".into();
                let _ = workspace.render_sessions(window, cx);
                workspace.enter_session_list(window, cx);
                assert!(filter.is_focused(window));
                assert!(workspace.session_action_target().is_none());
            });
        });
    }

    #[::core::prelude::v1::test]
    fn single_click_in_another_space_does_not_request_focus_on_resume() {
        use std::{cell::Cell, rc::Rc};
        let mut cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        cx.add_empty_window().update(|window, cx| {
            let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
            workspace.update(cx, |workspace, cx| {
                let key = ChatKey::Proteus("/test/chat".into());
                // Stand in for a resume already pending, without starting a server.
                let pending = Rc::new(Cell::new(None));
                workspace.opening.insert(key.tab_id(), pending.clone());
                workspace.session_list.focus.focus(window, cx);
                workspace.select_session(key.clone(), 1, window, cx);
                assert!(workspace.session_list.focus.is_focused(window));
                assert!(pending.get().is_some_and(|open| !open.focus));
                workspace.select_session(key, 2, window, cx);
                assert!(pending.get().is_some_and(|open| open.focus));
            });
        });
    }

    #[::core::prelude::v1::test]
    fn shortcut_and_original_have_distinct_keyboard_and_rename_targets() {
        let mut cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        cx.add_empty_window().update(|window, cx| {
            let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
            workspace.update(cx, |workspace, cx| {
                let key = ChatKey::Codex("only".into());
                workspace.sessions.make_mut().push(ConversationSummary {
                    key: key.clone(),
                    proteus_session_id: None,
                    parent: None,
                    workspace_path: "/project".into(),
                    message_count: 1,
                    updated_at_ms: None,
                    preview: Some("Only chat".into()),
                    activity: None,
                });
                let _ = workspace.render_sessions(window, cx);
                workspace.session_list.scroll.scroll_to(ListOffset {
                    item_ix: 0,
                    offset_in_item: px(0.),
                });
                prefs::update(cx, |p| p.sessions.set_pinned(&key, true));
                let _ = workspace.render_sessions(window, cx);
                assert_eq!(
                    workspace.session_list.scroll.logical_scroll_top().item_ix,
                    0
                );
                assert_eq!(workspace.session_list.session_slots.len(), 2);
                for place in [SessionPlace::Shortcut, SessionPlace::Tree] {
                    workspace.step_session(1, cx);
                    let (dir, target, slot) = workspace.session_action_target().unwrap();
                    assert_eq!(dir, key);
                    assert_eq!(target, place);
                    workspace.start_rename(dir, target, window, cx);
                    let _ = workspace.render_sessions(window, cx);
                    let slots = &workspace.session_list.slots;
                    assert!(slots[slot].focus.is_some());
                    assert_eq!(slots.iter().filter(|s| s.focus.is_some()).count(), 1);
                    let input = workspace.renaming.as_ref().unwrap().input.entity_id();
                    assert!(workspace.finish_rename(input, false, cx));
                }
                workspace.step_session(-1, cx);
                assert_eq!(
                    workspace.session_action_target().unwrap().1,
                    SessionPlace::Shortcut
                );
                prefs::update(cx, |p| p.sessions.set_pinned(&key, false));
                let _ = workspace.render_sessions(window, cx);
                assert_eq!(
                    workspace.session_action_target().unwrap().1,
                    SessionPlace::Tree
                );
            });
        });
    }

    #[::core::prelude::v1::test]
    fn dismiss_returns_to_the_focused_document_without_a_chat() {
        let mut cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        cx.add_empty_window().update(|window, cx| {
            let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
            workspace.update(cx, |workspace, cx| {
                workspace.open_operations(window, cx);
                let document = workspace.space_views.documents[operations::TAB]
                    .focus
                    .clone();
                workspace.session_list.focus.focus(window, cx);
                assert!(!document.is_focused(window));
                workspace.dismiss_session_list(window, cx);
                assert!(document.is_focused(window));
            });
        });
    }

    #[cfg(debug_assertions)]
    #[::core::prelude::v1::test]
    fn codex_search_retries_failed_pages_in_place_before_reporting_no_matches() {
        use ::gpui::VisualTestContext;
        use gpui_kit::component::{Root, v_flex};

        // Only thread/list is allowed. Each page fails once and carries its
        // own opaque cursor, so a retry of the wrong project or page fails.
        const PEER: &str = r#"
import json,sys
pages=iter([(None,None),(None,'first'),('opaque:50',None),('opaque:50','second')])
for line in sys.stdin:
    msg=json.loads(line)
    if 'id' not in msg: continue
    if msg['method']=='initialize': result={}
    else:
        assert msg['method']=='thread/list'
        cursor,name=next(pages)
        p=msg['params']
        assert p['cwd']=='/synthetic/other' and p['cursor']==cursor
        if name is None:
            print(json.dumps({'id':msg['id'],'error':{'code':503,'message':'busy'}}),flush=True)
            continue
        result={'data':[{'id':name,'name':'needle '+name,'cwd':p['cwd']}],
                'nextCursor':'opaque:50' if name=='first' else None}
    print(json.dumps({'id':msg['id'],'result':result}),flush=True)
"#;
        let mut launch =
            proteus_codex_client::Launch::codex("python3".into(), std::env::current_dir().unwrap());
        launch.args = vec!["-u".into(), "-c".into(), PEER.into()];
        launch.limits.request_timeout = std::time::Duration::from_secs(3);
        let peer = crate::agents::codex::CodexService::launch(launch).unwrap();

        struct Sidebar(Entity<Workspace>);
        impl Render for Sidebar {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                self.0.update(cx, |workspace, cx| {
                    v_flex()
                        .w(px(248.))
                        .h_full()
                        .child(crate::ui::search::field(&workspace.session_list.filter))
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .child(workspace.render_sessions(window, cx)),
                        )
                })
            }
        }
        fn draw(cx: &mut VisualTestContext) {
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
            cx.run_until_parked();
        }
        let retry = |cx: &mut VisualTestContext| {
            assert!(
                peer.is_connected(),
                "unexpected request to the synthetic server"
            );
            let button = cx.debug_bounds("sessions-catalog-retry").unwrap();
            cx.simulate_click(button.center(), Default::default());
            draw(cx);
        };
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        let cx = app.add_empty_window();
        let workspace = cx.update(|window, cx| {
            let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
            let panel = cx.new(|_| Sidebar(workspace.clone()));
            window.replace_root(cx, |window, cx| Root::new(panel, window, cx));
            workspace.update(cx, |ws, cx| {
                *ws.windows.codex_slot().lock().unwrap() = Some(peer.clone());
                ws.more_codex_sessions("/synthetic/other".into(), cx);
            });
            workspace
        });
        let filter = workspace.read_with(cx, |ws, _| ws.session_list.filter.clone());
        let query = |cx: &mut VisualTestContext, text: &'static str| {
            cx.update(|window, cx| {
                filter.update(cx, |input, cx| input.replace_all(text, window, cx));
            });
            draw(cx);
        };
        draw(cx);
        assert!(cx.debug_bounds("sessions-catalog-retry").is_some());
        query(cx, "needle");
        assert!(cx.debug_bounds("sessions-no-matches").is_none());
        workspace.read_with(cx, |ws, _| assert!(ws.sessions.is_empty()));
        retry(cx);
        assert!(cx.debug_bounds("sessions-catalog-retry").is_some());
        workspace.read_with(cx, |ws, _| {
            assert_eq!(ws.session_list.search, "needle");
            assert_eq!(ws.session_list.session_slots.len(), 1);
            assert_eq!(ws.sessions[0].key, ChatKey::Codex("first".into()));
        });
        query(cx, "missing");
        assert!(cx.debug_bounds("sessions-no-matches").is_none());
        retry(cx);
        assert!(cx.debug_bounds("sessions-catalog-retry").is_none());
        assert!(cx.debug_bounds("sessions-no-matches").is_some());
        cx.update(|window, cx| {
            assert!(filter.focus_handle(cx).is_focused(window));
            assert_eq!(filter.read(cx).text().to_string(), "missing");
        });
        query(cx, "needle");
        workspace.read_with(cx, |ws, _| {
            assert_eq!(ws.session_list.session_slots.len(), 2);
            assert!(ws.chats.is_empty() && ws.space_views.notice.is_none());
        });
    }

    #[::core::prelude::v1::test]
    fn list_ends_do_not_reverse_when_active_chat_is_filtered_out() {
        for current in [None, Some(1)] {
            assert_eq!(cursor_index(3, current, isize::MIN), 0);
            assert_eq!(cursor_index(3, current, isize::MAX), 2);
        }
        assert_eq!(cursor_index(3, None, 1), 0);
        assert_eq!(cursor_index(3, None, -1), 2);
    }
}
