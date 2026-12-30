//! Interactive previews use the same popup host as selectors and widgets.
//! Only mount the contents after the dwell delay: a closed row may represent
//! an archived message whose preview needs a history read.

use std::{cell::Cell, collections::HashMap, rc::Rc, time::Duration};

use gpui_kit::base::ElementExt as _;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::ui::{motion, tip};

/// One cancellable timer bridges the trigger and the floating surface in
/// either direction. Widget owners can promote a preview to a pinned popup.
#[derive(Default)]
pub(in crate::ui) struct HoverPreview {
    pub trigger: bool,
    pub panel: bool,
    timer: Option<Task<()>>,
}

impl HoverPreview {
    pub fn cancel(&mut self) {
        self.timer = None;
    }

    pub fn schedule<T: 'static>(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<T>,
        apply: fn(&mut T, &mut Window, &mut Context<T>),
    ) {
        self.cancel();
        let delay = if !open && self.trigger {
            tip::show_delay(cx)
        } else if open && !self.trigger && !self.panel {
            Duration::from_millis(130)
        } else {
            return;
        };
        self.timer = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update_in(cx, apply);
        }));
    }
}

#[derive(Default)]
struct State {
    bounds: Rc<Cell<Bounds<Pixels>>>,
    hover: HoverPreview,
    popup: motion::Popup<()>,
}

// A new preview replaces even an exiting neighbor. Never stack two cards
// or let one window cancel another window's interaction.
#[derive(Default)]
struct Active(HashMap<WindowId, WeakEntity<State>>);
impl Global for Active {}

impl State {
    fn schedule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hover
            .schedule(self.popup.is_open(), window, cx, Self::apply);
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.hover.trigger && !self.popup.is_open() {
            if cx.has_active_drag() || !self.bounds.get().contains(&window.mouse_position()) {
                return;
            }
            let owner = cx.weak_entity();
            let active = &mut cx.default_global::<Active>().0;
            active.retain(|_, card| card.is_upgradable());
            if let Some(previous) = active.insert(window.window_handle().window_id(), owner)
                && previous.entity_id() != cx.entity_id()
            {
                let _ = previous.update(cx, State::dismiss);
            }
            self.popup.show(());
            cx.notify();
        } else if !self.hover.trigger && !self.hover.panel && self.popup.close() {
            cx.notify();
        }
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.hover = HoverPreview::default();
        if self.popup.value().is_some() {
            self.popup.clear();
            cx.notify();
        }
    }
}

type Content = Box<dyn FnOnce(&mut Window, &mut App) -> Stateful<Div>>;

#[derive(IntoElement)]
pub(in crate::ui) struct Row {
    id: ElementId,
    trigger: AnyElement,
    content: Content,
    style: StyleRefinement,
}

pub(in crate::ui) fn row(
    id: ElementId,
    trigger: impl IntoElement,
    content: impl FnOnce(&mut Window, &mut App) -> Stateful<Div> + 'static,
) -> Row {
    Row {
        id,
        trigger: trigger.into_any_element(),
        content: Box::new(content),
        style: StyleRefinement::default(),
    }
    .w_full()
}

impl Styled for Row {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for Row {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id.clone(), cx, |_, _| State::default());
        let bounds = state.read(cx).bounds.clone();
        let mut root = div().id(self.id);
        root.style().refine(&self.style);
        let root = root
            .on_prepaint(move |rect, _, _| bounds.set(rect))
            .on_hover(window.listener_for(&state, |this, entered, window, cx| {
                this.hover.trigger = *entered;
                this.schedule(window, cx);
            }))
            .capture_any_mouse_down(window.listener_for(&state, |this, _, _, cx| {
                // Leave the original press to the trigger (including drags and menus).
                this.dismiss(cx);
            }))
            .child(self.trigger);
        if state.read(cx).popup.value().is_none() {
            return root;
        }
        let Some(frame) = state.update(cx, |this, cx| {
            this.popup.frame(this.bounds.get(), window, cx)
        }) else {
            return root;
        };
        let generation = state.read(cx).popup.generation();
        let content = (self.content)(window, cx).when(frame.open, |content| {
            content.on_hover(
                window.listener_for(&state, move |this, entered, window, cx| {
                    if this.popup.is_current(generation) {
                        this.hover.panel = *entered;
                        this.schedule(window, cx);
                    }
                }),
            )
        });
        root.child(motion::popup(
            content,
            "hover-preview",
            frame.hover_card(),
            cx,
        ))
    }
}

pub(in crate::ui) fn surface(
    title: impl Into<SharedString>,
    action: Option<AnyElement>,
    detail: impl IntoIterator<Item = String>,
    window: &Window,
    cx: &App,
) -> Stateful<Div> {
    let width = rems(21.)
        .to_pixels(window.rem_size())
        .min(motion::popup_inner_width(window));
    div()
        .id("hover-content")
        .tab_group()
        .w(width)
        .p_2()
        .text_sm()
        .whitespace_normal()
        .child(
            h_flex()
                .items_start()
                .gap_2()
                .child(div().flex_1().min_w_0().child(title.into()))
                .children(action),
        )
        .child(
            v_flex()
                .gap_0p5()
                .pt_1()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .children(detail.into_iter().map(|line| div().child(line))),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::gpui::{TestAppContext, VisualTestContext};

    struct Host(Rc<Cell<usize>>);
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            v_flex().w(px(100.)).children(["one", "two"].map(|id| {
                let count = self.0.clone();
                row(id.into(), div().w_full().h(px(32.)), move |_, _| {
                    count.set(count.get() + 1);
                    div()
                        .id("body")
                        .debug_selector(move || id.into())
                        .w(px(90.))
                        .h(px(40.))
                })
            }))
        }
    }

    fn advance(cx: &mut VisualTestContext, ms: u64) {
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(ms));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
    }

    #[::core::prelude::v1::test]
    fn lazy_hover_transfers_to_the_card_and_press_cancels_pending_and_open_previews() {
        let mut app = TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
            cx.set_reduce_motion(true);
        });
        let count = Rc::new(Cell::new(0));
        let window = app.add_window(|_, _| Host(count.clone()));
        let mut cx = VisualTestContext::from_window(window.into(), &app);
        cx.simulate_resize(size(px(480.), px(300.)));
        let first = point(px(50.), px(16.));
        let second = point(px(50.), px(48.));
        cx.simulate_mouse_move(point(px(310.), px(120.)), None, Default::default());
        advance(&mut cx, 10);
        cx.simulate_mouse_move(first, None, Default::default());
        advance(&mut cx, 50);
        cx.simulate_click(first, Default::default());
        advance(&mut cx, 250);
        assert_eq!(count.get(), 0);
        cx.simulate_mouse_move(second, None, Default::default());
        advance(&mut cx, 125);
        let popup = cx.debug_bounds("two").expect("second row opened");
        cx.simulate_mouse_move(popup.center(), None, Default::default());
        advance(&mut cx, 300);
        assert_eq!(cx.debug_bounds("two"), Some(popup));
        cx.simulate_mouse_move(first, None, Default::default());
        // The new row is ready before the old card's bridge timer expires.
        advance(&mut cx, 125);
        assert!(cx.debug_bounds("one").is_some());
        assert!(cx.debug_bounds("two").is_none());
        advance(&mut cx, 240);
        assert!(cx.debug_bounds("one").is_some());
        cx.simulate_click(first, Default::default());
        advance(&mut cx, 1);
        assert!(cx.debug_bounds("one").is_none());
    }
}
