//! A virtualized list of process rows, shared by `lanes` and `list`: the
//! cursor that survives new rows, the keyboard, focus, clicks and the row
//! menu. Each kind draws its own rows and says what the keys and clicks send.

use super::widget_action::WidgetAction;
use crate::declarative::control::MenuItem;
use crate::ui::context::RightClickMenu as _;
use gpui_kit::component::*;
use gpui_kit::*;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

/// A painted index is a fast hint; identity survives a row refresh.
#[derive(Clone)]
pub(super) struct RowTarget {
    pub(super) index: usize,
    id: Rc<str>,
}

impl RowTarget {
    pub(super) fn new(index: usize, id: &str) -> Self {
        Self {
            index,
            id: id.into(),
        }
    }

    pub(super) fn resolve<T>(&self, rows: &[T], id: impl Fn(&T) -> &str) -> Option<usize> {
        if rows
            .get(self.index)
            .is_some_and(|row| id(row) == self.id.as_ref())
        {
            return Some(self.index);
        }
        let mut found = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| id(row) == self.id.as_ref());
        let (index, _) = found.next()?;
        found.next().is_none().then_some(index)
    }
}

/// What one kind of rows looks like and sends.
pub(super) trait Kind: Default + 'static {
    type Row: Clone + PartialEq + 'static;
    /// Id of the virtualized list.
    const NAME: &'static str;
    /// Event the keyboard sends after it moves the cursor, if any.
    const MOVED: Option<&'static str>;
    /// Where the cursor's row scrolls to when it leaves the view.
    const SCROLL: ScrollStrategy;

    fn id(row: &Self::Row) -> &str;
    fn selected(row: &Self::Row) -> bool;
    fn menu(row: &Self::Row) -> &[MenuItem];
    /// Event of a click with this click count.
    fn clicked(count: usize) -> &'static str;
    /// Layout shared by all rows, recomputed when they change.
    fn measure(&mut self, rows: &[Arc<Self::Row>]);
    /// One row without its click and menu; `ring` marks the cursor.
    fn draw(&self, row: &Arc<Self::Row>, index: usize, ring: bool, cx: &App) -> Stateful<Div>;

    fn frame(&self, frame: Stateful<Div>, _: &Context<Rows<Self>>) -> Stateful<Div>
    where
        Self: Sized,
    {
        frame
    }

    fn header(&self, _: &mut Context<Rows<Self>>) -> Option<AnyElement>
    where
        Self: Sized,
    {
        None
    }
}

pub(super) struct Rows<K: Kind> {
    pub(super) kind: K,
    rows: Arc<Vec<Arc<K::Row>>>,
    cursor: usize,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    view: WeakEntity<super::view::DeclarativeView>,
    pub(super) action: WidgetAction,
}

impl<K: Kind> Rows<K> {
    pub fn new(
        rows: Arc<Vec<Arc<K::Row>>>,
        view: WeakEntity<super::view::DeclarativeView>,
        cx: &mut Context<Self>,
        action: WidgetAction,
    ) -> Self {
        let mut list = Self {
            kind: K::default(),
            rows: Arc::default(),
            cursor: 0,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            view,
            action,
        };
        list.set_rows(rows, cx);
        list
    }

    pub fn set_rows(&mut self, rows: Arc<Vec<Arc<K::Row>>>, cx: &mut Context<Self>) {
        let Some((cursor, moved)) =
            adopt_rows(&mut self.rows, rows, self.cursor, K::id, K::selected)
        else {
            return;
        };
        self.cursor = cursor;
        self.kind.measure(&self.rows);
        if moved {
            self.scroll
                .scroll_to_item(self.cursor, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    pub fn focus(&self) -> FocusHandle {
        self.focus.clone()
    }

    fn act_at(&self, index: usize, event: &'static str, cx: &mut App) {
        if let Some(row) = self.rows.get(index) {
            self.action.row(K::id(row), event, cx);
        }
    }

    fn key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let previous = self.cursor;
        match (key, cursor_motion(key, self.cursor, self.rows.len())) {
            (_, Some((cursor, _))) => self.cursor = cursor,
            ("enter", None) => {
                self.act_at(self.cursor, "open", cx);
                cx.stop_propagation();
                return;
            }
            _ => return,
        }
        self.scroll.scroll_to_item(self.cursor, K::SCROLL);
        // A boundary key can reveal the row again without reselecting
        // the same row already confirmed by the extension.
        if let Some(event) = K::MOVED
            && (self.cursor != previous
                || self
                    .rows
                    .get(self.cursor)
                    .is_some_and(|row| !K::selected(row)))
        {
            self.act_at(self.cursor, event, cx);
        }
        cx.notify();
        cx.stop_propagation();
    }

    fn row(&self, index: usize, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let row = self.rows[index].clone();
        let target = RowTarget::new(index, K::id(&row));
        let pressed = target.clone();
        let ring = index == self.cursor && focused && crate::ui::kit::keyboard();
        let element = self
            .kind
            .draw(&row, index, ring, cx)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if let Some(index) = pressed.resolve(&this.rows, |row| K::id(row)) {
                        this.cursor = index;
                        cx.notify();
                    }
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                let Some(index) = target.resolve(&this.rows, |row| K::id(row)) else {
                    return;
                };
                this.cursor = index;
                this.act_at(index, K::clicked(event.click_count()), cx);
                cx.notify();
            }));
        if K::menu(&row).is_empty() {
            return element.into_any_element();
        }
        let view = self.view.clone();
        element
            .right_click_menu(move |menu, _, _| super::menu::fill(menu, K::menu(&row), &view))
            .trigger_style(StyleRefinement::default().w_full())
            .into_any_element()
    }
}

impl<K: Kind> Render for Rows<K> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
        let focused = self.focus.contains_focused(window, cx);
        let header = self.kind.header(cx);
        let list = uniform_list(
            K::NAME,
            self.rows.len(),
            cx.processor(move |this, range: Range<usize>, _, cx| {
                range.map(|index| this.row(index, focused, cx)).collect()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1()
        .min_h_0()
        .w_full();
        let frame = v_flex()
            .id(K::NAME)
            .size_full()
            .track_focus(&self.focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.focus.focus(window, cx)),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| this.key(event, cx)))
            .children(header)
            .child(list);
        crate::ui::wheel::middle::area(
            K::NAME,
            self.kind.frame(frame, cx),
            crate::ui::wheel::middle::Target::Rows(self.scroll.clone()),
        )
        .fade_on(super::view::list_background(&self.view, cx))
        .without_scrollbar()
    }
}

/// The requested row and direction. Trees use the direction to skip headers.
pub(super) fn cursor_motion(key: &str, cursor: usize, len: usize) -> Option<(usize, isize)> {
    let last = len.saturating_sub(1);
    Some(match key {
        "up" => (cursor.saturating_sub(1), -1),
        "down" => ((cursor + 1).min(last), 1),
        "home" => (0, 1),
        "end" => (last, -1),
        "pageup" => (cursor.saturating_sub(12), -1),
        "pagedown" => ((cursor + 12).min(last), 1),
        _ => return None,
    })
}

// Keep the accepted frame and native control on the same immutable row
// allocation. Paint and menu callbacks hold individual rows, never the list.
fn adopt_rows<R: PartialEq>(
    current: &mut Arc<Vec<Arc<R>>>,
    next: Arc<Vec<Arc<R>>>,
    cursor: usize,
    id: impl Fn(&R) -> &str,
    selected: impl Fn(&R) -> bool,
) -> Option<(usize, bool)> {
    if Arc::ptr_eq(current, &next) {
        return None;
    }
    let change = if current.as_slice() == next.as_slice() {
        None
    } else {
        Some(refreshed_cursor::<Arc<R>>(
            current.as_slice(),
            next.as_slice(),
            cursor,
            |row| id(row),
            |row| selected(row),
        ))
    };
    *current = next;
    change
}

/// The extension's selected row wins. Without one, retain the local cursor
/// by identity before falling back to its clamped index. Only a change of
/// the extension's selected ID asks the list to scroll.
pub(super) fn refreshed_cursor<R>(
    old: &[impl std::borrow::Borrow<R>],
    new: &[R],
    cursor: usize,
    id: impl Fn(&R) -> &str,
    selected: impl Fn(&R) -> bool,
) -> (usize, bool) {
    let selected_index = new.iter().position(&selected);
    let old_selected = old.iter().map(|row| row.borrow()).find(|row| selected(row));
    let moved = selected_index.map(|i| id(&new[i])) != old_selected.map(&id);
    let index = selected_index
        .or_else(|| {
            let previous = id(old.get(cursor)?.borrow());
            new.iter().position(|row| id(row) == previous)
        })
        .unwrap_or(cursor)
        .min(new.len().saturating_sub(1));
    (index, moved)
}

#[cfg(test)]
mod owner_tests {
    use super::*;

    #[derive(Clone, PartialEq, Eq, Debug)]
    struct Item {
        id: String,
        selected: bool,
    }

    fn items(ids: &[(&str, bool)]) -> Arc<Vec<Arc<Item>>> {
        Arc::new(
            ids.iter()
                .map(|(id, selected)| {
                    Arc::new(Item {
                        id: (*id).into(),
                        selected: *selected,
                    })
                })
                .collect(),
        )
    }

    #[::core::prelude::v1::test]
    fn equal_new_frames_share_rows_without_resetting_local_cursor() {
        let mut current = items(&[("a", false), ("b", false)]);
        let old = Arc::downgrade(&current);
        let callback = Arc::clone(&current[1]);
        let next = items(&[("a", false), ("b", false)]);
        assert!(!Arc::ptr_eq(&current, &next));
        assert_eq!(
            adopt_rows(
                &mut current,
                Arc::clone(&next),
                1,
                |row| &row.id,
                |row| row.selected
            ),
            None
        );
        assert!(Arc::ptr_eq(&current, &next));
        assert!(old.upgrade().is_none());
        assert_eq!(callback.id, "b");
        assert!(!Arc::ptr_eq(&callback, &current[1]));
        assert_eq!(
            adopt_rows(&mut current, next, 1, |row| &row.id, |row| row.selected),
            None
        );
    }

    #[::core::prelude::v1::test]
    fn changed_rows_keep_cursor_and_selection_rules() {
        let mut current = items(&[("a", false), ("b", false)]);
        let next = items(&[("b", false), ("a", false), ("c", false)]);
        assert_eq!(
            adopt_rows(&mut current, next, 1, |r| &r.id, |r| r.selected),
            Some((0, false))
        );
        let next = items(&[("b", false), ("a", true), ("c", false)]);
        assert_eq!(
            adopt_rows(&mut current, next, 0, |r| &r.id, |r| r.selected),
            Some((1, true))
        );
        let next = items(&[]);
        assert_eq!(
            adopt_rows(&mut current, next, 1, |r| &r.id, |r| r.selected),
            Some((0, true))
        );
    }
}

#[cfg(test)]
mod mounted_owner_tests {
    use super::super::{lanes::Lanes, list::List};
    use super::*;
    use crate::declarative::widget::Node;
    use serde_json::{Value, json};
    use std::cell::RefCell;

    fn list_frame(changed: bool) -> Arc<Vec<Arc<crate::declarative::list::Row>>> {
        let rows = (0..100)
            .map(|i| {
                json!({
                    "id": format!("commit-{i}"),
                    "label": format!("Commit {i}"),
                    "chips": ["tag", "branch", "head", "extra"],
                    "meta": ["author", "date"],
                    "menu": [{"label": if changed && i == 50 { "New" } else { "Old" },
                              "action":"copy", "value":i}]
                })
            })
            .collect::<Vec<_>>();
        let node: Node = serde_json::from_value(json!({
            "type":"list", "id":"history", "action":"history", "rows":rows
        }))
        .unwrap();
        node.validate().unwrap();
        let Node::List { rows, .. } = node else {
            panic!("list")
        };
        rows
    }

    #[::core::prelude::v1::test]
    fn mounted_list_adopts_equal_frame_and_retains_only_individual_menu_snapshot() {
        let previous = list_frame(false);
        let next = list_frame(false);
        let old = Arc::downgrade(&previous);
        let held = Arc::clone(&previous[50]);
        let sent = Rc::new(RefCell::new(Vec::<(String, Value)>::new()));
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let cx = app.add_empty_window();
        let list = cx.update(|_, cx| {
            let sent = sent.clone();
            cx.new(|cx| {
                List::new(
                    previous,
                    WeakEntity::new_invalid(),
                    cx,
                    WidgetAction::new("history", move |action, value, _| {
                        sent.borrow_mut().push((action, value));
                    }),
                )
            })
        });
        cx.draw(point(px(0.), px(0.)), size(px(480.), px(320.)), |_, _| {
            list.clone().into_any_element()
        });
        cx.update(|_, cx| {
            list.update(cx, |list, cx| {
                list.cursor = 50;
                list.scroll.scroll_to_item(50, ScrollStrategy::Top);
                let top = list.scroll.logical_scroll_top_index();
                assert_eq!(top, 50);
                list.set_rows(Arc::clone(&next), cx);
                assert!(Arc::ptr_eq(&list.rows, &next));
                assert!(old.upgrade().is_none());
                assert_eq!(list.cursor, 50);
                assert_eq!(list.scroll.logical_scroll_top_index(), top);
                list.act_at(50, "open", cx);
            });
        });
        cx.draw(point(px(0.), px(0.)), size(px(480.), px(320.)), |_, _| {
            list.clone().into_any_element()
        });
        cx.update(|_, cx| {
            list.update(cx, |list, cx| {
                list.set_rows(list_frame(true), cx);
                assert_eq!(list.rows[50].menu[0].label, "New");
                assert_eq!(held.menu[0].label, "Old");
                assert_eq!(held.menu[0].value, Some(json!(50)));
                assert_eq!(list.cursor, 50);
            });
        });
        assert_eq!(
            *sent.borrow(),
            vec![("history".into(), json!({"id":"commit-50","event":"open"}))]
        );
    }

    fn lanes_frame(
        selected: usize,
        rotate: bool,
    ) -> (
        Vec<crate::declarative::lanes::Column>,
        Arc<Vec<Arc<crate::declarative::lanes::Row>>>,
    ) {
        let rows = (0..100)
            .map(|i| {
                let i = if rotate { (i + 1) % 100 } else { i };
                json!({
                    "id":format!("commit-{i}"),
                    "label":"Commit",
                    "lane":i%3,
                    "color":i%8,
                    "cells":["","message"],
                    "selected":i==selected,
                    "menu":[{"label":"Copy","action":"copy","value":i}]
                })
            })
            .collect::<Vec<_>>();
        let node: Node = serde_json::from_value(json!({
            "type":"lanes","id":"graph","action":"graph",
            "columns":[{"label":"Graph","kind":"graph","weight":1},{"label":"Description","weight":1}],
            "rows":rows
        })).unwrap();
        node.validate().unwrap();
        let Node::Lanes { columns, rows, .. } = node else {
            panic!("lanes")
        };
        (columns, rows)
    }

    #[::core::prelude::v1::test]
    fn mounted_lanes_preserve_selected_identity_and_old_row_snapshot_across_reorder() {
        let (columns, previous) = lanes_frame(50, false);
        let old = Arc::downgrade(&previous);
        let held = Arc::clone(&previous[50]);
        let sent = Rc::new(RefCell::new(Vec::<(String, Value)>::new()));
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let (lanes, cx) = app.add_window_view(|_, cx| {
            let sent = sent.clone();
            let mut lanes = Lanes::new(
                previous,
                WeakEntity::new_invalid(),
                cx,
                WidgetAction::new("graph", move |action, value, _| {
                    sent.borrow_mut().push((action, value))
                }),
            );
            lanes.set_columns(&columns, cx);
            lanes
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        let (_, next) = lanes_frame(50, true);
        cx.update(|_, cx| {
            lanes.update(cx, |lanes, cx| {
                assert_eq!(lanes.cursor, 50);
                lanes.set_rows(Arc::clone(&next), cx);
                assert!(Arc::ptr_eq(&lanes.rows, &next));
                assert!(old.upgrade().is_none());
                assert_eq!(lanes.cursor, 49);
                assert_eq!(lanes.rows[49].id, held.id);
                lanes.act_at(lanes.cursor, "preview", cx);
                let (_, changed) = lanes_frame(90, true);
                lanes.set_rows(changed, cx);
                assert_eq!(lanes.cursor, 89);
                assert_eq!(lanes.rows[89].id, "commit-90");
                assert_eq!(held.menu[0].value, Some(json!(50)));
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        assert_eq!(
            *sent.borrow(),
            vec![("graph".into(), json!({"id":"commit-50","event":"preview"}))]
        );
    }
}
