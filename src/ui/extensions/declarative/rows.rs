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
    fn measure(&mut self, rows: &[Rc<Self::Row>]);
    /// One row without its click and menu; `ring` marks the cursor.
    fn draw(&self, row: &Rc<Self::Row>, index: usize, ring: bool, cx: &App) -> Stateful<Div>;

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
    rows: Vec<Rc<K::Row>>,
    cursor: usize,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    view: WeakEntity<super::view::DeclarativeView>,
    pub(super) action: WidgetAction,
}

impl<K: Kind> Rows<K> {
    pub fn new(
        rows: &[K::Row],
        view: WeakEntity<super::view::DeclarativeView>,
        cx: &mut Context<Self>,
        action: WidgetAction,
    ) -> Self {
        let mut list = Self {
            kind: K::default(),
            rows: Vec::new(),
            cursor: 0,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            view,
            action,
        };
        list.set_rows(rows, cx);
        list
    }

    pub fn set_rows(&mut self, rows: &[K::Row], cx: &mut Context<Self>) {
        let prefix = self
            .rows
            .iter()
            .zip(rows)
            .take_while(|(old, new)| old.as_ref() == *new)
            .count();
        if prefix == self.rows.len() && prefix == rows.len() {
            return;
        }
        let (cursor, moved) = refreshed_cursor(&self.rows, rows, self.cursor, K::id, K::selected);
        self.cursor = cursor;
        // Keep immutable snapshots for unchanged rows and any active paint/menu callback.
        self.rows.truncate(rows.len());
        if rows.len() <= self.rows.capacity() / 4 {
            self.rows.shrink_to_fit();
        }
        let common = self.rows.len();
        for (old, new) in self.rows[prefix..].iter_mut().zip(&rows[prefix..]) {
            if old.as_ref() != new {
                *old = Rc::new(new.clone());
            }
        }
        self.rows
            .extend(rows[common..].iter().cloned().map(Rc::new));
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
