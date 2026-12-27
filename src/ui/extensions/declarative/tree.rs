//! Virtualized hierarchical rows; domain actions belong to the process.
//! Virtual rows keep their individual heights as branches open and close.
//! Trees embedded in another scroll area can animate the entire branch.

use super::rows::{RowTarget, cursor_motion};
use super::widget_action::WidgetAction;
use crate::declarative::tree::Row;
use crate::ui::motion;
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Weak};

const LIST_OVERDRAW: Pixels = px(240.);

/// How rows are indented and joined.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Layout {
    pub indent: f32,
    pub chevrons: bool,
    pub guides: bool,
}

pub(super) struct Tree {
    // Only set_rows replaces the snapshot, so fold anchors stay in sync.
    rows: Arc<Vec<Row>>,
    pub layout: Layout,
    pub(super) cursor: usize,
    guide: GuideMemo,
    focus: FocusHandle,
    list: ListState,
    /// Branches opening or closing right now.
    folds: Vec<Fold>,
    /// Keeps the motion keys of this tree apart from other trees'.
    entity: EntityId,
    pub(super) view: WeakEntity<super::view::DeclarativeView>,
    pub(super) action: WidgetAction,
    /// Embedded surfaces belong to the host scroller, so small trees render
    /// existing rows directly instead of requiring a virtual-list viewport.
    natural: bool,
}

/// A branch whose children grow or shrink; a closing one keeps the children
/// the process no longer sends until they have folded away.
struct Fold {
    id: String,
    animation_key: SharedString,
    open: bool,
    gone: Vec<Row>,
    anchor: Option<FoldAnchor>,
}

/// The branch's position in the installed rows snapshot.
struct FoldAnchor {
    branch: usize,
    children: Range<usize>,
}

/// Where a moving fold sits in the current rows.
#[derive(Clone)]
struct Span {
    branch: usize,
    children: Range<usize>,
    fold: usize,
}

impl Tree {
    pub fn new(
        rows: Arc<Vec<Row>>,
        layout: Layout,
        natural: bool,
        view: WeakEntity<super::view::DeclarativeView>,
        cx: &mut Context<Self>,
        action: WidgetAction,
    ) -> Self {
        let list = ListState::new(rows.len(), ListAlignment::Top, LIST_OVERDRAW);
        let mut tree = Self {
            rows,
            layout,
            cursor: 0,
            guide: GuideMemo::default(),
            focus: cx.focus_handle().tab_stop(true),
            list,
            folds: Vec::new(),
            entity: cx.entity_id(),
            view,
            action,
            natural,
        };
        tree.cursor = tree.rows.iter().position(|row| row.selected).unwrap_or(0);
        tree.cursor = tree.step(tree.cursor, 1);
        tree
    }

    pub fn set_rows(&mut self, rows: Arc<Vec<Row>>, layout: Layout, cx: &mut Context<Self>) {
        // Presentation changes must not reinstall the rows and reset a locally moved cursor.
        if Arc::ptr_eq(&self.rows, &rows) || self.rows.as_slice() == rows.as_slice() {
            if self.layout != layout {
                self.layout = layout;
                cx.notify();
            }
            return;
        }
        self.layout = layout;
        let (cursor, moved) = super::rows::refreshed_cursor(
            &self.rows,
            &rows,
            self.cursor,
            |row| row.id.as_str(),
            |row| row.selected,
        );
        self.cursor = cursor;
        if self.natural {
            self.update_folds(&rows, cx);
        } else {
            self.splice_rows(&rows);
        }
        self.rows = rows;
        self.cursor = self.step(self.cursor, 1);
        if moved && !self.natural {
            self.list.scroll_to_reveal_item(self.cursor);
        }
        cx.notify();
    }

    fn splice_rows(&self, rows: &[Row]) {
        let (old, new) = (self.rows.len(), rows.len());
        let (prefix, suffix) = crate::order::shared_ends_by(&self.rows, rows, |a, b| a.id == b.id);
        if prefix == old && prefix == new {
            return;
        }
        let removed = prefix..old - suffix;
        let top = self.list.logical_scroll_top();
        let anchor = if old == 0 {
            Some(ListOffset::default())
        } else if !rows.is_empty() && removed.contains(&top.item_ix) {
            self.anchor_after_splice(rows, &removed, top)
        } else {
            None
        };
        self.list.splice(removed, new - prefix - suffix);
        if let Some(anchor) = anchor {
            self.list.scroll_to(anchor);
        }
    }

    fn anchor_after_splice(
        &self,
        rows: &[Row],
        removed: &Range<usize>,
        top: ListOffset,
    ) -> Option<ListOffset> {
        let current = &self.rows[top.item_ix];
        let above = &self.rows[..top.item_ix];
        let parent = (current.depth != 0)
            .then(|| above.iter().rfind(|row| row.depth < current.depth))
            .flatten();
        // Reorders usually keep the top row; a collapse usually keeps its
        // nearest parent. Find either without indexing the entire tree.
        // Reverse order still gives the last position for repeated IDs.
        let mut parent_at = None;
        for (item_ix, row) in rows.iter().enumerate().rev() {
            if row.id == current.id {
                return Some(ListOffset { item_ix, ..top });
            }
            if parent_at.is_none() && parent.is_some_and(|parent| row.id == parent.id) {
                parent_at = Some(item_ix);
            }
        }
        if let Some(item_ix) = parent_at {
            return Some(ListOffset {
                item_ix,
                offset_in_item: px(0.),
            });
        }
        self.fallback_anchor(
            rows,
            removed,
            top.item_ix,
            parent.map_or(0, |row| row.depth),
        )
    }

    fn fallback_anchor(
        &self,
        rows: &[Row],
        removed: &Range<usize>,
        top: usize,
        mut depth: usize,
    ) -> Option<ListOffset> {
        let at_start = |item_ix| ListOffset {
            item_ix,
            offset_in_item: px(0.),
        };
        // The nearest parent already missed. Try its ancestors, then the
        // closest following rows, then the closest earlier rows.
        let above = if depth == 0 { &[] } else { &self.rows[..top] };
        let ancestors = above.iter().enumerate().rev().filter_map(|(index, row)| {
            if row.depth >= depth {
                return None;
            }
            depth = row.depth;
            Some(index)
        });
        let mut candidates = ancestors
            .chain(top + 1..self.rows.len())
            .chain((0..top).rev());
        let first = candidates.next()?;

        // The first choice may be in one of the unchanged ends already
        // identified by the splice. A duplicate can only move it further
        // right; no index of the whole replacement is needed in this case.
        let kept = if first < removed.start {
            Some(first)
        } else if first >= removed.end {
            Some(rows.len() - (self.rows.len() - first))
        } else {
            None
        };
        if let Some(start) = kept {
            let id = self.rows[first].id.as_str();
            if let Some(index) = rows[start..].iter().rposition(|row| row.id == id) {
                return Some(at_start(start + index));
            }
        }

        // Wholesale edits may have no known surviving candidate. Index once
        // in that case instead of rescanning for each possible anchor.
        let positions: HashMap<_, _> = rows
            .iter()
            .enumerate()
            .map(|(index, row)| (row.id.as_str(), index))
            .collect();
        std::iter::once(first)
            .chain(candidates)
            .find_map(|index| positions.get(self.rows[index].id.as_str()).copied())
            .map(at_start)
    }

    fn update_folds(&mut self, rows: &[Row], cx: &mut Context<Self>) {
        for (branch, open, child_rows) in fold_changes(&self.rows, rows) {
            let id = &rows[branch].id;
            if let Some(index) = self.folds.iter().position(|fold| fold.id == *id) {
                self.folds.remove(index);
            }
            let gone = if open {
                Vec::new()
            } else {
                self.rows[child_rows]
                    .iter()
                    .map(Row::closing_snapshot)
                    .collect()
            };
            let animation_key = Self::fold_key(self.entity, id);
            motion::toggled_in(self.entity, animation_key.clone(), open, cx);
            self.folds.push(Fold {
                id: id.clone(),
                animation_key,
                open,
                gone,
                anchor: None,
            });
        }
        bind_folds(&mut self.folds, rows);
    }

    fn fold_key(entity: EntityId, id: &str) -> SharedString {
        format!("tree-{entity}-{id}").into()
    }

    /// Moving folds by row, dropping the ones that have settled.
    fn spans(&mut self, cx: &App) -> Vec<Span> {
        if self.folds.is_empty() {
            return Vec::new();
        }
        let mut spans = Vec::new();
        self.folds.retain(|fold| {
            let Some(FoldAnchor { branch, children }) = &fold.anchor else {
                return false;
            };
            if !motion::moving(&fold.animation_key, fold.open, cx) {
                return false;
            }
            spans.push(Span {
                branch: *branch,
                children: children.clone(),
                fold: spans.len(),
            });
            true
        });
        spans
    }

    /// Row `index`, or the branch with its moving children, or nothing for
    /// a child drawn by its moving branch.
    fn entry(
        &self,
        index: usize,
        spans: &[Span],
        focused: bool,
        guide: Option<(Range<usize>, usize)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if spans
            .iter()
            .any(|span| self.folds[span.fold].open && span.children.contains(&index))
        {
            return div().into_any_element();
        }
        let row = self.row(index, focused, guide.clone(), cx);
        let Some(span) = spans.iter().find(|span| span.branch == index) else {
            return row;
        };
        let fold = &self.folds[span.fold];
        let block: Vec<AnyElement> = if fold.open {
            span.children
                .clone()
                .map(|child| self.row(child, focused, guide.clone(), cx))
                .collect()
        } else {
            fold.gone
                .iter()
                .enumerate()
                .map(|(n, gone)| self.ghost(gone, n, cx))
                .collect()
        };
        let block = motion::reveal(fold.animation_key.clone(), fold.open, cx, || {
            v_flex().w_full().children(block).into_any_element()
        });
        v_flex()
            .w_full()
            .child(row)
            .children(block)
            .into_any_element()
    }

    pub(super) fn resolve_target(&self, target: &RowTarget) -> Option<usize> {
        target.resolve(&self.rows, |row| row.id.as_str())
    }

    pub(super) fn row_data(&self, index: usize) -> &Row {
        &self.rows[index]
    }

    pub fn focus(&self) -> FocusHandle {
        self.focus.clone()
    }

    pub(super) fn act_at(&self, index: usize, event: &'static str, cx: &mut App) {
        if let Some(row) = self.rows.get(index) {
            self.action.row(&row.id, event, cx);
        }
    }

    fn act(&self, event: &'static str, cx: &mut App) {
        // Only a header-only tree can have keyboard focus on a section.
        // Navigation stays local; activation uses the section's mouse events.
        let event = match self.rows.get(self.cursor).filter(|row| row.header()) {
            Some(_) if event == "preview" => return,
            Some(row) if matches!(event, "open" | "select") => {
                if row.expanded == Some(true) {
                    "collapse"
                } else {
                    "expand"
                }
            }
            _ => event,
        };
        self.act_at(self.cursor, event, cx);
    }

    /// The nearest item from `index` in the direction of `toward` (±1),
    /// passing headers by; the other way when none is there.
    fn step(&self, index: usize, toward: isize) -> usize {
        let item = |index: &usize| self.rows.get(*index).is_some_and(|row| !row.header());
        let index = index.min(self.rows.len().saturating_sub(1));
        let found = if toward >= 0 {
            (index..self.rows.len()).chain((0..index).rev()).find(item)
        } else {
            (0..=index)
                .rev()
                .chain(index + 1..self.rows.len())
                .find(item)
        };
        // If no items remain, let the keyboard reach each section to reopen it.
        found.unwrap_or(index)
    }

    /// Rows under the open branch nearest to the cursor and that branch's
    /// depth: its guide is drawn brighter.
    fn active_guide(&mut self) -> Option<Guide> {
        if !self.layout.guides {
            return None;
        }
        self.guide.at(&self.rows, self.cursor)
    }

    fn key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        match (key, cursor_motion(key, self.cursor, self.rows.len())) {
            (_, Some((cursor, toward))) => self.cursor = self.step(cursor, toward),
            ("space", None) => {
                self.act("select", cx);
                cx.stop_propagation();
                return;
            }
            ("enter", None) => {
                self.act("open", cx);
                cx.stop_propagation();
                return;
            }
            ("left", None) => {
                let Some(row) = self.rows.get(self.cursor) else {
                    return;
                };
                if row.expanded == Some(true) {
                    self.act("collapse", cx);
                    cx.stop_propagation();
                    return;
                }
                let depth = row.depth;
                match self.rows[..self.cursor]
                    .iter()
                    .rposition(|row| row.depth < depth && !row.header())
                {
                    Some(parent) => self.cursor = parent,
                    None => return,
                }
            }
            ("right", None) => {
                let Some(row) = self.rows.get(self.cursor) else {
                    return;
                };
                let child = self
                    .rows
                    .get(self.cursor + 1)
                    .is_some_and(|next| next.depth > row.depth && !next.header());
                if row.expanded != Some(true) || !child {
                    self.act("expand", cx);
                    cx.stop_propagation();
                    return;
                }
                self.cursor += 1;
            }
            _ => return,
        }
        if !self.natural {
            self.list.scroll_to_reveal_item(self.cursor);
        }
        self.act("preview", cx);
        cx.notify();
        cx.stop_propagation();
    }
}

impl Render for Tree {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
        let focused = self.focus.contains_focused(window, cx);
        let guide = self.active_guide();
        let body = if self.natural {
            motion::drive_owned(window, cx);
            let spans = self.spans(cx);
            v_flex()
                .w_full()
                .children(
                    (0..self.rows.len())
                        .map(|index| self.entry(index, &spans, focused, guide.clone(), cx)),
                )
                .into_any_element()
        } else {
            list(
                self.list.clone(),
                cx.processor(move |this, index: usize, _, cx| {
                    this.row(index, focused, guide.clone(), cx)
                }),
            )
            .flex_1()
            .min_h_0()
            .w_full()
            .into_any_element()
        };
        let frame = v_flex()
            .w_full()
            .when(!self.natural, |view| view.h_full())
            .track_focus(&self.focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.focus.focus(window, cx)),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| this.key(event, cx)))
            .child(body);
        if self.natural {
            frame.into_any_element()
        } else {
            crate::ui::wheel::middle::area(
                "tree-list",
                frame,
                crate::ui::wheel::middle::Target::List(self.list.clone()),
            )
            .fade_on(super::view::list_background(&self.view, cx))
            .without_scrollbar()
            .into_any_element()
        }
    }
}

/// Resolve moving branches once per installed snapshot, not per paint.
fn bind_folds(folds: &mut [Fold], rows: &[Row]) {
    if folds.is_empty() {
        return;
    }
    let mut anchors: HashMap<_, _> = folds
        .iter_mut()
        .map(|fold| (fold.id.as_str(), &mut fold.anchor))
        .collect();
    // The last occurrence wins, just as in the previous full row index.
    for (branch, row) in rows.iter().enumerate().rev() {
        let Some(anchor) = anchors.remove(row.id.as_str()) else {
            continue;
        };
        *anchor = Some(FoldAnchor {
            branch,
            children: children(rows, branch),
        });
        if anchors.is_empty() {
            return;
        }
    }
    for anchor in anchors.into_values() {
        *anchor = None;
    }
}

type Guide = (Range<usize>, usize);

/// One scalar projection of a particular immutable rows snapshot. The
/// weak key prevents reuse after replacement without retaining any rows.
#[derive(Default)]
struct GuideMemo {
    snapshot: Weak<Vec<Row>>,
    cursor: usize,
    result: Option<Guide>,
}

impl GuideMemo {
    fn at(&mut self, rows: &Arc<Vec<Row>>, cursor: usize) -> Option<Guide> {
        let same_snapshot = self.snapshot.as_ptr() == Arc::as_ptr(rows);
        if same_snapshot {
            if self.cursor == cursor {
                return self.result.clone();
            }
            // A direct child inside this extent has the same nearest parent:
            // intervening rows cannot be shallower than the direct child. An
            // open or deeper nested child can need a different guide.
            if let Some((children, depth)) = &self.result
                && children.contains(&cursor)
                && rows[cursor].depth.checked_sub(*depth) == Some(1)
                && !opens_branch(rows, cursor, &rows[cursor])
            {
                self.cursor = cursor;
                return self.result.clone();
            }
        } else {
            self.snapshot = Arc::downgrade(rows);
        }
        self.cursor = cursor;
        self.result = guide_at(rows, cursor);
        self.result.clone()
    }
}

fn guide_at(rows: &[Row], cursor: usize) -> Option<Guide> {
    let row = rows.get(cursor)?;
    let anchor = if opens_branch(rows, cursor, row) {
        cursor
    } else {
        rows[..cursor]
            .iter()
            .rposition(|parent| parent.depth < row.depth)?
    };
    Some((children(rows, anchor), rows[anchor].depth))
}

fn opens_branch(rows: &[Row], cursor: usize, row: &Row) -> bool {
    row.expanded == Some(true)
        && rows
            .get(cursor + 1)
            .is_some_and(|next| next.depth > row.depth)
}

#[cfg(test)]
mod guide_tests {
    use super::*;
    use serde_json::json;

    fn row(id: &str, depth: usize, expanded: Option<bool>) -> Row {
        serde_json::from_value(json!({
            "id": id, "label": id, "depth": depth, "expanded": expanded
        }))
        .unwrap()
    }

    #[::core::prelude::v1::test]
    fn guide_tracks_cursor_and_does_not_treat_a_closed_branch_as_open() {
        let mut cache = GuideMemo::default();
        let rows = Arc::new(vec![
            row("root", 0, Some(true)),
            row("a", 1, None),
            row("nested", 1, Some(true)),
            row("b", 2, None),
            row("closed", 1, Some(false)),
            row("outside", 0, None),
        ]);
        for (index, expected) in [
            (0, Some((1..5, 0))),
            (0, Some((1..5, 0))),
            (1, Some((1..5, 0))),
            (2, Some((3..4, 1))),
            (3, Some((3..4, 1))),
            (4, Some((1..5, 0))),
            (5, None),
            (5, None),
            (usize::MAX, None),
        ] {
            assert_eq!(cache.at(&rows, index), expected);
        }
    }

    #[::core::prelude::v1::test]
    fn replacing_rows_discards_a_guide_for_the_same_cursor_index() {
        let mut rows = Arc::new(vec![
            row("root", 0, Some(true)),
            row("a", 1, None),
            row("b", 1, None),
        ]);
        let mut cache = GuideMemo::default();
        assert_eq!(cache.at(&rows, 0), Some((1..3, 0)));
        assert_eq!(Arc::strong_count(&rows), 1);

        // Even an exact owner-local edit dissociates the weak snapshot. The
        // same cursor index must now pick the new branch extent.
        Arc::make_mut(&mut rows)[2] = row("c", 0, None);
        assert!(cache.snapshot.upgrade().is_none());
        assert_eq!(cache.at(&rows, 0), Some((1..2, 0)));
        assert_eq!(cache.at(&rows, 1), Some((1..2, 0)));

        let removed = std::mem::replace(&mut rows, Arc::new(Vec::new()));
        assert_eq!(Arc::strong_count(&removed), 1);
        drop(removed);
        assert!(cache.snapshot.upgrade().is_none());
        assert_eq!(cache.at(&rows, 1), None);
    }
}

/// Rows under the branch at `at`.
fn children(rows: &[Row], at: usize) -> Range<usize> {
    let depth = rows[at].depth;
    let end = rows[at + 1..]
        .iter()
        .position(|row| row.depth <= depth)
        .map_or(rows.len(), |offset| at + 1 + offset);
    at + 1..end
}

/// Each changed branch in the new list and its revealed/removed child range.
fn fold_changes<'a>(
    old: &'a [Row],
    new: &'a [Row],
) -> impl Iterator<Item = (usize, bool, Range<usize>)> + 'a {
    let before: HashMap<&str, (usize, bool)> = old
        .iter()
        .enumerate()
        .filter_map(|(index, row)| Some((row.id.as_str(), (index, row.expanded?))))
        .collect();
    new.iter().enumerate().filter_map(move |(index, row)| {
        let open = row.expanded?;
        let &(was_at, was_open) = before.get(row.id.as_str())?;
        if was_open == open {
            return None;
        }
        let range = if open {
            children(new, index)
        } else {
            children(old, was_at)
        };
        (!range.is_empty()).then_some((index, open, range))
    })
}

#[cfg(test)]
mod navigation_tests {
    use super::*;
    use serde_json::json;
    use std::{cell::RefCell, rc::Rc};

    fn file(id: &str, depth: usize) -> Row {
        serde_json::from_value(json!({"id": id, "label": id, "depth": depth})).unwrap()
    }

    fn folder(id: &str, depth: usize, open: bool) -> Row {
        let mut row = file(id, depth);
        row.expanded = Some(open);
        row
    }

    fn append_tail(rows: &mut Vec<Row>) {
        rows.extend((0..20).map(|i| file(&format!("tail-{i}"), 0)));
    }

    fn tree(cx: &mut ::gpui::VisualTestContext, rows: Vec<Row>) -> Entity<Tree> {
        cx.update(|_, cx| {
            cx.new(|cx| {
                Tree::new(
                    Arc::new(rows),
                    Layout {
                        indent: 16.,
                        chevrons: true,
                        guides: true,
                    },
                    false,
                    WeakEntity::new_invalid(),
                    cx,
                    WidgetAction::new("files", |_, _, _| {}),
                )
            })
        })
    }

    fn draw(cx: &mut ::gpui::VisualTestContext, tree: &Entity<Tree>) {
        cx.draw(point(px(0.), px(0.)), size(px(320.), px(240.)), |_, _| {
            tree.clone().into_any_element()
        });
    }

    fn update_rows(cx: &mut ::gpui::VisualTestContext, tree: &Entity<Tree>, rows: Vec<Row>) {
        cx.update(|_, cx| {
            tree.update(cx, |tree, cx| {
                tree.set_rows(Arc::new(rows), tree.layout, cx)
            })
        });
    }

    fn viewport_anchor(
        cx: &mut ::gpui::VisualTestContext,
        tree: &Entity<Tree>,
    ) -> (String, Pixels, Pixels) {
        tree.read_with(cx, |tree, _| {
            let top = tree.list.logical_scroll_top();
            let bounds = tree.list.bounds_for_item(top.item_ix).unwrap();
            (
                tree.rows[top.item_ix].id.clone(),
                top.offset_in_item,
                bounds.origin.y - tree.list.viewport_bounds().origin.y,
            )
        })
    }

    #[::core::prelude::v1::test]
    fn opened_branch_keeps_its_children_in_individual_virtual_rows() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let cx = app.add_empty_window();
        let mut closed = vec![folder("folder", 0, false)];
        append_tail(&mut closed);
        let tree = tree(cx, closed.clone());
        draw(cx, &tree);

        let mut opened = vec![folder("folder", 0, true)];
        opened.extend((0..28).map(|i| file(&format!("child-{i}"), 1)));
        opened.extend_from_slice(&closed[1..]);
        update_rows(cx, &tree, opened);
        draw(cx, &tree);

        let height = tree.read_with(cx, |tree, _| {
            let parent = tree.list.bounds_for_item(0).unwrap();
            let child = tree.list.bounds_for_item(1).unwrap();
            assert_eq!(parent.size.height, child.size.height);
            assert_eq!(parent.bottom(), child.origin.y);
            parent.size.height
        });
        cx.update(|_, cx| {
            tree.read(cx).list.scroll_by(height * 8. + px(7.));
        });
        draw(cx, &tree);
        assert_eq!(
            viewport_anchor(cx, &tree),
            ("child-7".into(), px(7.), px(-7.))
        );
        draw(cx, &tree);
        assert_eq!(
            viewport_anchor(cx, &tree),
            ("child-7".into(), px(7.), px(-7.))
        );

        update_rows(cx, &tree, closed);
        draw(cx, &tree);
        assert_eq!(
            viewport_anchor(cx, &tree),
            ("folder".into(), px(0.), px(0.))
        );
    }

    #[::core::prelude::v1::test]
    fn tree_anchor_prefers_the_last_match_before_falling_back_to_parent() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let cx = app.add_empty_window();
        let tree = tree(
            cx,
            vec![
                folder("parent", 0, true),
                file("visible", 1),
                file("tail", 0),
            ],
        );
        tree.read_with(cx, |tree, _| {
            let top = ListOffset {
                item_ix: 1,
                offset_in_item: px(7.),
            };
            let rewritten = [
                file("visible", 1),
                file("visible", 1),
                folder("parent", 0, true),
                file("tail", 0),
            ];
            let kept = tree.anchor_after_splice(&rewritten, &(0..2), top).unwrap();
            assert_eq!((kept.item_ix, kept.offset_in_item), (1, px(7.)));
            let collapsed = [
                folder("parent", 0, false),
                file("tail", 0),
                folder("parent", 0, false),
            ];
            let parent = tree.anchor_after_splice(&collapsed, &(1..3), top).unwrap();
            assert_eq!((parent.item_ix, parent.offset_in_item), (2, px(0.)));
        });
    }

    #[::core::prelude::v1::test]
    fn tree_updates_keep_the_top_row_between_changed_branches() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let cx = app.add_empty_window();
        let tree = tree(cx, Vec::new());
        cx.update(|_, cx| tree.read(cx).list.scroll_to(ListOffset::default()));
        draw(cx, &tree);

        let mut old = vec![
            folder("a", 0, true),
            file("a/1", 1),
            file("a/2", 1),
            file("keep", 0),
            folder("b", 0, false),
        ];
        append_tail(&mut old);
        update_rows(cx, &tree, old);
        draw(cx, &tree);
        assert_eq!(viewport_anchor(cx, &tree), ("a".into(), px(0.), px(0.)));

        cx.update(|_, cx| {
            tree.read(cx).list.scroll_to(ListOffset {
                item_ix: 3,
                offset_in_item: px(7.),
            });
        });
        draw(cx, &tree);
        let anchored = ("keep".into(), px(7.), px(-7.));
        assert_eq!(viewport_anchor(cx, &tree), anchored);

        let mut new = vec![
            folder("a", 0, false),
            file("keep", 0),
            folder("b", 0, true),
            file("b/1", 1),
            file("b/2", 1),
        ];
        append_tail(&mut new);
        update_rows(cx, &tree, new.clone());
        draw(cx, &tree);
        assert_eq!(viewport_anchor(cx, &tree), anchored);

        new.remove(1);
        update_rows(cx, &tree, new);
        draw(cx, &tree);
        assert_eq!(viewport_anchor(cx, &tree), ("b".into(), px(0.), px(0.)));
    }

    #[::core::prelude::v1::test]
    fn tree_without_its_visible_branch_keeps_the_last_surviving_ancestor_at_the_top() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let cx = app.add_empty_window();
        let mut old = vec![
            folder("outer", 0, true),
            folder("removed", 1, true),
            file("visible", 2),
            file("next", 0),
            folder("outer", 0, true),
        ];
        append_tail(&mut old);
        let mut new = old.clone();
        new.drain(1..3);
        let tree = tree(cx, old);
        draw(cx, &tree);
        cx.update(|_, cx| {
            tree.read(cx).list.scroll_to(ListOffset {
                item_ix: 2,
                offset_in_item: px(7.),
            });
        });
        draw(cx, &tree);
        assert_eq!(
            viewport_anchor(cx, &tree),
            ("visible".into(), px(7.), px(-7.))
        );

        update_rows(cx, &tree, new);
        draw(cx, &tree);
        assert_eq!(viewport_anchor(cx, &tree), ("outer".into(), px(0.), px(0.)));
        tree.read_with(cx, |tree, _| {
            assert_eq!(tree.list.logical_scroll_top().item_ix, 2);
        });
    }

    #[::core::prelude::v1::test]
    fn large_folders_keep_virtual_rows_and_preserve_the_cursor() {
        let rows = |open: bool, count: usize| {
            let mut rows = vec![
                serde_json::from_value(json!({
                    "id":"folder", "label":"folder", "expanded":open
                }))
                .unwrap(),
            ];
            rows.extend((0..count).map(|index| {
                serde_json::from_value(json!({
                    "id":format!("file-{index}"), "label":"file", "depth":1
                }))
                .unwrap()
            }));
            rows.push(serde_json::from_value(json!({"id":"sibling","label":"sibling"})).unwrap());
            Arc::new(rows)
        };
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let window = app.add_empty_window();
        window.update(|_, cx| {
            let tree = cx.new(|cx| {
                Tree::new(
                    rows(false, 0),
                    Layout {
                        indent: 16.,
                        chevrons: true,
                        guides: false,
                    },
                    false,
                    WeakEntity::new_invalid(),
                    cx,
                    WidgetAction::new("files", |_, _, _| {}),
                )
            });
            tree.update(cx, |tree, cx| {
                tree.cursor = 1;
                tree.set_rows(rows(true, 2), tree.layout, cx);
                assert!(tree.folds.is_empty());
                tree.set_rows(rows(false, 0), tree.layout, cx);
                assert!(tree.folds.is_empty());

                tree.set_rows(rows(true, 100), tree.layout, cx);
                assert!(tree.folds.is_empty());
                assert_eq!(tree.list.item_count(), 102);
                assert_eq!(tree.rows[tree.cursor].id, "sibling");
                tree.set_rows(rows(false, 0), tree.layout, cx);
                assert!(tree.folds.is_empty());
                assert_eq!(tree.list.item_count(), 2);
                assert_eq!(tree.rows[tree.cursor].id, "sibling");

                // A cosmetic refresh must not move the keyboard back to the extension's selection.
                let mut selected = rows(false, 0);
                Arc::make_mut(&mut selected)[1].selected = true;
                tree.set_rows(Arc::clone(&selected), tree.layout, cx);
                tree.key(
                    &KeyDownEvent {
                        keystroke: Keystroke::parse("home").unwrap(),
                        is_held: false,
                        prefer_character_input: false,
                    },
                    cx,
                );
                let layout = Layout {
                    guides: !tree.layout.guides,
                    ..tree.layout
                };
                let equal_rows = Arc::new((*selected).clone());
                tree.set_rows(equal_rows, layout, cx);
                assert_eq!(tree.rows[tree.cursor].id, "folder");
                assert_eq!(tree.layout.guides, layout.guides);
            });
        });
    }

    #[::core::prelude::v1::test]
    fn all_collapsed_sections_remain_keyboard_reachable_and_expandable() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let window = app.add_empty_window();
        let sent = Rc::new(RefCell::new(Vec::new()));
        window.update(|_, cx| {
            let observed = sent.clone();
            let action = WidgetAction::new("sections", move |_, value, _| {
                observed.borrow_mut().push(value)
            });
            let row = |id| {
                serde_json::from_value(json!({
                    "id":id, "label":id, "kind":"header", "expanded":false
                }))
                .unwrap()
            };
            let tree = cx.new(|cx| {
                Tree::new(
                    Arc::new(vec![row("staged"), row("unstaged")]),
                    Layout {
                        indent: 16.,
                        chevrons: true,
                        guides: false,
                    },
                    false,
                    WeakEntity::new_invalid(),
                    cx,
                    action,
                )
            });
            tree.update(cx, |tree, cx| {
                tree.key(
                    &KeyDownEvent {
                        keystroke: Keystroke::parse("down").unwrap(),
                        is_held: false,
                        prefer_character_input: false,
                    },
                    cx,
                );
                assert_eq!(tree.cursor, 1);
                tree.key(
                    &KeyDownEvent {
                        keystroke: Keystroke::parse("enter").unwrap(),
                        is_held: false,
                        prefer_character_input: false,
                    },
                    cx,
                );
                tree.key(
                    &KeyDownEvent {
                        keystroke: Keystroke::parse("up").unwrap(),
                        is_held: false,
                        prefer_character_input: false,
                    },
                    cx,
                );
                assert_eq!(tree.cursor, 0);
                tree.key(
                    &KeyDownEvent {
                        keystroke: Keystroke::parse("space").unwrap(),
                        is_held: false,
                        prefer_character_input: false,
                    },
                    cx,
                );
            });
        });
        assert_eq!(
            *sent.borrow(),
            vec![
                json!({"id":"unstaged","event":"expand"}),
                json!({"id":"staged","event":"expand"}),
            ]
        );
    }
}
