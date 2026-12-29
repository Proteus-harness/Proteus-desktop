//! Native event coverage for holding, dragging and dropping ordered rows.
use super::*;
use crate::order::move_before;
use ::gpui::{TestAppContext, VisualTestContext};
use std::cell::RefCell;

/// Observe real control geometry in release-profile test runs as well.
#[derive(Default)]
pub(crate) struct ObservedBounds(RefCell<HashMap<String, Bounds<Pixels>>>);

impl Global for ObservedBounds {}

impl ObservedBounds {
    pub fn record(key: &str, bounds: Bounds<Pixels>, cx: &App) {
        if let Some(observed) = cx.try_global::<Self>() {
            observed.0.borrow_mut().insert(key.to_owned(), bounds);
        }
    }

    pub fn capture(key: String) -> impl FnOnce(Bounds<Pixels>, &mut Window, &mut App) {
        move |bounds, _, cx| Self::record(&key, bounds, cx)
    }

    pub fn center(key: &str, cx: &App) -> Point<Pixels> {
        cx.global::<Self>()
            .0
            .borrow()
            .get(key)
            .unwrap_or_else(|| panic!("missing layout bounds for {key}"))
            .center()
    }
}

struct OrderedRows {
    rows: Vec<SharedString>,
    moved: usize,
    drag_on_move: bool,
}

impl Render for OrderedRows {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self
            .rows
            .iter()
            .map(|id| {
                Row::new(
                    id.clone(),
                    id.clone(),
                    div().w(px(96.)).h(px(32.)).child(id.clone()),
                )
            })
            .collect();
        let view = cx.entity().downgrade();
        let mut list = List::new("ordered-rows", rows, move |id, before, _, cx| {
            let _ = view.update(cx, |view, cx| {
                if move_before(&mut view.rows, &id, before.as_ref()) {
                    view.moved += 1;
                    cx.notify();
                }
            });
        });
        if self.drag_on_move {
            list = list.compact().drag_on_move();
        }
        div().w(px(240.)).child(list)
    }
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
}

#[::core::prelude::v1::test]
fn native_hold_moves_from_row_body_and_commits_only_on_drop() {
    let mut app = TestAppContext::single();
    app.update(|cx| {
        gpui_kit::component::theme::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let (view, cx) = app.add_window_view(|_, _| OrderedRows {
        rows: vec!["a".into(), "b".into(), "c".into()],
        moved: 0,
        drag_on_move: false,
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    draw(cx);
    let position = point(px(160.), px(16.));
    cx.simulate_mouse_move(position, None, Modifiers::none());
    for button in [MouseButton::Left, MouseButton::Right] {
        cx.simulate_mouse_down(position, button, Modifiers::none());
        cx.simulate_mouse_up(position, button, Modifiers::none());
        draw(cx);
        assert!(!cx.update(|_, cx| cx.has_active_drag()));
        assert_eq!(view.read_with(cx, |view, _| view.moved), 0);
    }
    cx.simulate_mouse_move(position, None, Modifiers::none());
    cx.simulate_mouse_down(position, MouseButton::Left, Modifiers::none());
    draw(cx);
    cx.executor().advance_clock(motion::HOLD);
    cx.run_until_parked();
    draw(cx);
    let target = point(px(160.), px(90.));
    cx.simulate_mouse_move(target, Some(MouseButton::Left), Modifiers::none());
    draw(cx);
    assert!(
        cx.update(|_, cx| cx.has_active_drag()),
        "hold must start the native drag"
    );
    assert_eq!(view.read_with(cx, |view, _| view.moved), 0);
    cx.simulate_mouse_up(target, MouseButton::Left, Modifiers::none());
    draw(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.rows.clone()),
        ["b", "c", "a"]
    );
    assert_eq!(view.read_with(cx, |view, _| view.moved), 1);
}

#[::core::prelude::v1::test]
fn compact_item_drag_starts_with_the_first_native_move() {
    let mut app = TestAppContext::single();
    app.update(|cx| {
        gpui_kit::component::theme::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let (view, cx) = app.add_window_view(|_, _| OrderedRows {
        rows: vec!["a".into(), "b".into(), "c".into()],
        moved: 0,
        drag_on_move: true,
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    draw(cx);
    let target = point(px(200.), px(90.));
    let blank = point(px(160.), px(16.));
    cx.simulate_mouse_down(blank, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(target, Some(MouseButton::Left), Modifiers::none());
    assert!(!cx.update(|_, cx| cx.has_active_drag()));
    cx.simulate_mouse_up(target, MouseButton::Left, Modifiers::none());
    let tag = point(px(48.), px(16.));
    cx.simulate_mouse_down(tag, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(target, Some(MouseButton::Left), Modifiers::none());
    assert!(cx.update(|_, cx| cx.has_active_drag()));
    assert_eq!(view.read_with(cx, |view, _| view.moved), 0);
    cx.simulate_mouse_up(target, MouseButton::Left, Modifiers::none());
    draw(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.rows.clone()),
        ["b", "c", "a"]
    );
    assert_eq!(view.read_with(cx, |view, _| view.moved), 1);
}

#[::core::prelude::v1::test]
fn virtual_session_hold_drops_once_without_opening_the_chat() {
    #[derive(Default)]
    struct Sessions {
        opened: usize,
        drops: Vec<(SharedString, usize, bool)>,
    }
    impl Render for Sessions {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            v_flex()
                .w(px(220.))
                .children(["a", "b", "c"].into_iter().enumerate().map(|(ix, name)| {
                    let target = cx.entity().downgrade();
                    let body = div()
                        .id(("session", ix))
                        .w_full()
                        .h(px(30.))
                        .child(name)
                        .on_click(cx.listener(|this, _, _, _| this.opened += 1));
                    virtual_row(
                        body,
                        "project",
                        name.into(),
                        ix,
                        name.into(),
                        name.into(),
                        move |id, after, cx| {
                            target
                                .update(cx, |this, _| this.drops.push((id.clone(), ix, after)))
                                .unwrap();
                        },
                        cx,
                    )
                }))
        }
    }
    let mut app = TestAppContext::single();
    app.update(|cx| {
        gpui_kit::component::theme::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let (view, cx) = app.add_window_view(|_, _| Sessions::default());
    cx.update(|window, _| window.activate_window());
    draw(cx);
    let from = point(px(70.), px(15.));
    let to = point(px(70.), px(82.));
    cx.simulate_mouse_move(from, None, Modifiers::none());
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.executor().advance_clock(motion::HOLD);
    draw(cx);
    // The first pointer move can span the entire list.
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    draw(cx);
    assert!(cx.update(|_, cx| cx.has_active_drag()));
    view.read_with(cx, |v, _| assert!(v.drops.is_empty()));
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    draw(cx);
    view.read_with(cx, |v, _| {
        assert_eq!(v.drops, [("a".into(), 2, true)]);
        assert_eq!(v.opened, 0);
    });
}
