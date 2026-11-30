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
        let selected = rows.iter().position(K::selected);
        let moved = selected.map(|index| K::id(&rows[index]))
            != self
                .rows
                .iter()
                .find(|row| K::selected(row))
                .map(|row| K::id(row));
        let previous = self.rows.get(self.cursor).map(|row| K::id(row).to_owned());
        self.cursor = selected
            .or_else(|| {
                rows.iter()
                    .position(|row| Some(K::id(row)) == previous.as_deref())
            })
            .unwrap_or(self.cursor)
            .min(rows.len().saturating_sub(1));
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
        let last = self.rows.len().saturating_sub(1);
        self.cursor = match event.keystroke.key.as_str() {
            "up" => self.cursor.saturating_sub(1),
            "down" => (self.cursor + 1).min(last),
            "home" => 0,
            "end" => last,
            "pageup" => self.cursor.saturating_sub(12),
            "pagedown" => (self.cursor + 12).min(last),
            "enter" => {
                self.act_at(self.cursor, "open", cx);
                cx.stop_propagation();
                return;
            }
            _ => return,
        };
        self.scroll.scroll_to_item(self.cursor, K::SCROLL);
        if let Some(event) = K::MOVED {
            self.act_at(self.cursor, event, cx);
        }
        cx.notify();
        cx.stop_propagation();
    }

    fn row(&self, index: usize, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let row = self.rows[index].clone();
        let ring = index == self.cursor && focused && crate::ui::kit::keyboard();
        let element = self
            .kind
            .draw(&row, index, ring, cx)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.cursor = index;
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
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
        self.kind.frame(frame, cx)
    }
}
