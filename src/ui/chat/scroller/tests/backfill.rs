//! A hidden reply can finish formatting before its first visible prepaint.
use super::super::wheel::WheelScroll;
use ::gpui::{
    AppContext as _, Context, IntoElement, ListAlignment, ListOffset, ListState,
    ParentElement as _, Render, Styled as _, TestAppContext, Window, div, list, px, rgb, size,
};
use std::{cell::RefCell, rc::Rc};

const ORIGIN: usize = 8;

struct Rows {
    list: ListState,
    heights: Rc<RefCell<Vec<f32>>>,
}

impl Render for Rows {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let heights = self.heights.clone();
        div().size_full().bg(rgb(0xffffff)).child(
            list(self.list.clone(), move |row, _, _| {
                div()
                    .w_full()
                    .h(px(heights.borrow()[row]))
                    .bg(rgb(0x101010 + row as u32))
                    .into_any_element()
            })
            .with_wheel_scrolling(false)
            .with_raster_tiles(cfg!(target_os = "linux"))
            .size_full(),
        )
    }
}

fn offset(item_ix: usize, pixels: f32) -> ListOffset {
    ListOffset {
        item_ix,
        offset_in_item: px(pixels),
    }
}

/// Use real window frames. VisualTestContext::draw disables retained layers.
fn cross(
    old: &[f32],
    ready: &[f32],
    before_layout: impl FnOnce(&ListState, &mut Vec<f32>),
) -> ListState {
    let mut app = TestAppContext::single();
    let list = ListState::new(30, ListAlignment::Top, px(400.));
    list.scroll_to(offset(ORIGIN, 10.));
    let heights = Rc::new(RefCell::new(vec![100.; 30]));
    let entering = ORIGIN - old.len()..ORIGIN;
    heights.borrow_mut()[entering.clone()].copy_from_slice(old);
    let window = app.open_window(size(px(300.), px(400.)), |window, _| {
        window.set_view_retention(true);
        window.set_scroll_layers(true);
        Rows {
            list: list.clone(),
            heights: heights.clone(),
        }
    });
    app.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
        .unwrap();
    let mut scroll_frame = || {
        // TestAppContext draws dirty windows at the end of update_window.
        // An extra draw here would break the consecutive scroll frames
        // needed for GPUI to promote this list to a retained layer.
        app.update_window(window.into(), |root, window, cx| {
            list.notify_scrolled(root.entity_id(), window, cx);
        })
        .unwrap();
        app.update_window(window.into(), |_, window, _| window.layout_stats())
            .unwrap()
    };
    for _ in 0..5 {
        list.scroll_by(px(5.));
        scroll_frame();
    }
    list.scroll_by(px(5.));
    let warm = scroll_frame();
    assert_eq!(list.logical_scroll_top(), offset(ORIGIN, 40.));
    assert_eq!(
        list.bounds_for_item(ORIGIN).unwrap().top() - list.viewport_bounds().top(),
        px(-40.)
    );
    // No remeasure_items here. The native overdraw still contains the old
    // heights when the wheel moves, as it does before a body emits LayoutChanged.
    heights.borrow_mut()[entering].copy_from_slice(ready);
    let mut wheel = WheelScroll::default();
    wheel.layout.set(super::super::wheel::Layout::Ready);
    wheel.push(px(140.));
    assert!(!wheel.step(&list, px(400.), px(400.), None));
    before_layout(&list, &mut heights.borrow_mut());
    let crossed = scroll_frame();
    if cfg!(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "windows"
    )) {
        assert!(warm.layer_frames_composited > warm.layer_frames_repainted);
        assert!(crossed.layer_frames_composited > warm.layer_frames_composited);
    }
    list
}

#[test]
fn first_upward_frame_uses_the_current_bottom_of_the_entering_reply() {
    for (old, ready) in [(800., 100.), (100., 800.)] {
        let list = cross(&[old], &[ready], |_, _| {});
        assert_eq!(list.logical_scroll_top(), offset(ORIGIN - 1, ready - 100.));
        assert_eq!(
            list.bounds_for_item(ORIGIN).unwrap().top() - list.viewport_bounds().top(),
            px(100.)
        );
    }
}

#[test]
fn backward_step_crosses_multiple_changed_and_folded_rows_after_a_prepend() {
    let list = cross(
        &[30., 60., 0., 180.],
        &[80., 30., 0., 25.],
        |list, heights| {
            heights.splice(0..0, [100.; 50]);
            list.splice(0..0, 50);
        },
    );
    assert_eq!(list.logical_scroll_top(), offset(ORIGIN + 50 - 4, 35.));
    assert_eq!(
        list.bounds_for_item(ORIGIN + 50).unwrap().top() - list.viewport_bounds().top(),
        px(100.)
    );
}

#[test]
fn explicit_seek_supersedes_a_backward_step_before_layout() {
    let target = offset(15, 27.);
    let list = cross(&[800.], &[100.], |list, _| list.scroll_to(target));
    assert_eq!(list.logical_scroll_top(), target);
}
