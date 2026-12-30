//! Exercise the actual retained scroller and painted quads. A fade is
//! independent of the scroll-translated subtree and cannot take pointer input.
use super::*;
use crate::ui::prefs;
use ::gpui::{TestAppContext, VisualTestContext};

struct Panel {
    scroll: ScrollHandle,
    height: Pixels,
    clicks: usize,
}

fn color() -> Hsla {
    hsla(0.42, 0.4, 0.3, 1.)
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = div()
            .id("test-rows")
            .absolute()
            .left(px(28.))
            .top(px(36.))
            .w(px(260.))
            .h(px(180.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.clicks += 1),
            )
            .child(div().w_full().h(self.height));
        tracked(
            div().relative().size_full().child(rows),
            self.scroll.clone(),
            color(),
            true,
        )
    }
}

fn painted(cx: &mut VisualTestContext, handle: &ScrollHandle) -> Edges {
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let viewport = handle.bounds();
        let scale = window.scale_factor();
        let top = linear_gradient(
            180.,
            linear_color_stop(color(), 0.),
            linear_color_stop(color().opacity(0.), 1.),
        );
        let bottom = linear_gradient(
            180.,
            linear_color_stop(color().opacity(0.), 0.),
            linear_color_stop(color(), 1.),
        );
        let mut result = Edges::default();
        for quad in window.painted_quads() {
            if quad.background != top && quad.background != bottom {
                continue;
            }
            let close =
                |value: f32, logical: Pixels| (value - f32::from(logical) * scale).abs() <= 1.;
            assert!(close(quad.bounds.left().0, viewport.left()));
            assert!(close(
                quad.bounds.right().0,
                viewport.right() - Scrollbar::width()
            ));
            if quad.background == top {
                assert!(close(quad.bounds.top().0, viewport.top()));
                assert!(!result.top);
                result.top = true;
            } else {
                assert!(close(quad.bounds.bottom().0, viewport.bottom()));
                assert!(!result.bottom);
                result.bottom = true;
            }
        }
        result
    })
}

#[::core::prelude::v1::test]
fn scroll_fades_stay_pinned_when_the_native_content_moves_and_pass_clicks() {
    let mut app = TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::init(cx);
        prefs::init_in_memory(cx);
    });
    let (panel, cx) = app.add_window_view(|window, _| {
        window.set_view_retention(true);
        window.set_scroll_layers(true);
        Panel {
            scroll: ScrollHandle::new(),
            height: px(1200.),
            clicks: 0,
        }
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let scroll = panel.read_with(cx, |panel, _| panel.scroll.clone());
    assert_eq!(
        painted(cx, &scroll),
        Edges {
            top: false,
            bottom: true
        }
    );
    let bounds = scroll.bounds();
    assert!(scroll.max_offset().y > px(0.));
    cx.simulate_click(
        point(bounds.center().x, bounds.bottom() - px(2.)),
        Modifiers::default(),
    );
    assert_eq!(panel.read_with(cx, |panel, _| panel.clicks), 1);
    for (offset, bottom) in [(px(-80.), true), (-scroll.max_offset().y, false)] {
        cx.update(|window, _| {
            scroll.set_offset(point(px(0.), offset));
            window.refresh();
        });
        assert_eq!(painted(cx, &scroll), Edges { top: true, bottom });
    }
    cx.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.height = px(60.);
            cx.notify();
        });
    });
    assert_eq!(painted(cx, &scroll), Edges::default());
    assert_eq!(scroll.max_offset().y, px(0.));
}
