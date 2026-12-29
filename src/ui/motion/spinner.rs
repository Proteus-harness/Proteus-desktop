//! A spinner belongs to its own retained view, not to the session list or chat.
//! Scene animation IDs and absolute pivots do not survive replaying a list row
//! into another layer. Rotate *inside* the icon instead: every frame is a
//! plain, stationary sprite, including during scroll, hover and tab switches.

use std::sync::LazyLock;
use std::time::Duration;

use gpui_kit::component::{Sizable, Size};
use gpui_kit::*;

use super::ticker;

const TURN: Duration = Duration::from_millis(1_200);
// One turn at the shared active cadence. Bound the SVG atlas keys regardless
// of uptime or how many simultaneous sessions are running.
const STEPS: usize = 36;
static FRAMES: LazyLock<[String; STEPS]> = LazyLock::new(|| {
    std::array::from_fn(|step| {
        let angle = step * 360 / STEPS;
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24"><path transform="rotate({angle} 12 12)" d="M12 3a9 9 0 1 0 9 9" fill="none" stroke="black" stroke-linecap="round" stroke-width="3"/></svg>"#
        )
    })
});

#[derive(IntoElement)]
pub(in crate::ui) struct Spinner {
    size: Size,
    id: ElementId,
}

impl Spinner {
    #[track_caller]
    pub(in crate::ui) fn new() -> Self {
        Self {
            size: Size::Medium,
            id: ElementId::CodeLocation(*std::panic::Location::caller()),
        }
    }
}

impl Sizable for Spinner {
    fn with_size(mut self, size: impl Into<Size>) -> Self {
        self.size = size.into();
        self
    }
}

impl RenderOnce for Spinner {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let view = window.with_global_id(self.id, |id, window| {
            window.with_element_state(id, |view: Option<Entity<SpinnerView>>, _| {
                let view = view.unwrap_or_else(|| cx.new(|_| SpinnerView { size: self.size }));
                if view.read(cx).size != self.size {
                    view.update(cx, |view, cx| {
                        view.size = self.size;
                        cx.notify();
                    });
                }
                (view.clone(), view)
            })
        });
        div().flex_shrink_0().child(view)
    }
}

struct SpinnerView {
    size: Size,
}

impl Render for SpinnerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let frame = if super::moves(cx) && !cx.reduce_motion() {
            ticker::next_tick(window, cx);
            (ticker::phase(TURN) * STEPS as f32) as usize % STEPS
        } else {
            0
        };
        let arc = svg()
            .data(FRAMES[frame].as_bytes())
            .flex_shrink_0()
            .text_color(window.text_style().color);
        match self.size {
            Size::XSmall => arc.size_3(),
            Size::Small => arc.size_3p5(),
            Size::Medium => arc.size_4(),
            Size::Large => arc.size_6(),
            Size::Size(px) => arc.size(px),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::gpui::{TestAppContext, VisualTestContext};
    use std::{cell::Cell, rc::Rc};

    struct Row(Entity<SpinnerView>, Rc<Cell<usize>>);

    impl Render for Row {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.1.set(self.1.get() + 1);
            div()
                .id("session-row")
                .w(px(240.))
                .h(px(32.))
                .hover(|row| row.bg(rgb(0x222222)))
                .child(self.0.clone())
        }
    }

    #[::core::prelude::v1::test]
    fn hovered_background_spinner_ticks_without_rendering_the_session_row() {
        let mut app = TestAppContext::single();
        app.update(|cx| {
            gpui_kit::component::theme::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let spinner = app.new(|_| SpinnerView { size: Size::XSmall });
        let ticks = Rc::new(Cell::new(0));
        let renders = Rc::new(Cell::new(0));
        let _observer = app.update(|cx| {
            cx.observe(&spinner, {
                let ticks = ticks.clone();
                move |_, _| ticks.set(ticks.get() + 1)
            })
        });
        let row = app.new(|_| Row(spinner.clone(), renders.clone()));
        let window = app.add_window(|_, _| RowHost(row));
        let mut cx = VisualTestContext::from_window(window.into(), &app);
        let draw = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.run_until_parked();
        };
        cx.simulate_resize(size(px(400.), px(100.)));
        draw(&mut cx);
        for x in [115., 6., 360.] {
            cx.simulate_mouse_move(point(px(x), px(6.)), None, Default::default());
            draw(&mut cx);
            draw(&mut cx);
            let settled = renders.get();
            for _ in 0..3 {
                let before = ticks.get();
                cx.executor().advance_clock(Duration::from_millis(150));
                cx.run_until_parked();
                draw(&mut cx);
                assert!(ticks.get() > before, "spinner stalled at x={x}");
                assert_eq!(renders.get(), settled, "spinner repainted its owner");
            }
        }
        app.quit();
    }

    struct RowHost(Entity<Row>);

    impl Render for RowHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }
}
