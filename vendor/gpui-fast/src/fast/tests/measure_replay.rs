//! Integration tests for a custom measured leaf after its inputs change.
//! Uses the public measurement API exercised by rich-text flow layout.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use crate::{
    App, AppContext as _, AvailableSpace, Bounds, Context, Element, ElementId, Entity,
    GlobalElementId, InspectorElementId, IntoElement, LayoutId, LayoutStats, ParentElement, Pixels,
    Render, Size, Style, Styled, TestAppContext, VisualTestContext, Window, div, px, size,
};

#[derive(Default)]
struct ObservedMeasurement {
    calls: RefCell<Vec<Pixels>>,
    last: Cell<Size<Pixels>>,
    painted: Cell<Bounds<Pixels>>,
    prepaints: Cell<usize>,
}

struct FlowLeaf {
    units: f32,
    observed: Rc<ObservedMeasurement>,
}

fn flow_size(width: Pixels, font_size: Pixels, units: f32) -> Size<Pixels> {
    let rows = (f32::from(font_size) * units / f32::from(width))
        .ceil()
        .max(1.);
    size(width, font_size * rows)
}

impl IntoElement for FlowLeaf {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for FlowLeaf {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        _: &mut App,
    ) -> (LayoutId, ()) {
        // Capture typography while the parent's style stack is active, like
        // InlineFlow does before its deferred measurement callback.
        let font_size = window.text_style().font_size.to_pixels(window.rem_size());
        let units = self.units;
        let observed = self.observed.clone();
        let layout =
            window.request_measured_layout(Style::default(), move |known, available, _, _| {
                let width = known
                    .width
                    .unwrap_or(match available.width {
                        AvailableSpace::Definite(width) => width,
                        _ => px(320.),
                    })
                    .max(px(1.));
                let measured = flow_size(width, font_size, units);
                observed.calls.borrow_mut().push(width);
                observed.last.set(measured);
                measured
            });
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
        self.observed.painted.set(bounds);
        self.observed
            .prepaints
            .set(self.observed.prepaints.get() + 1);
        assert_eq!(
            self.observed.last.get(),
            bounds.size,
            "a retained leaf must finish measured for the box it paints"
        );
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

struct FlowView {
    width: Pixels,
    font_size: Pixels,
    units: f32,
    observed: Rc<ObservedMeasurement>,
}

impl Render for FlowView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(self.width)
            .text_size(self.font_size)
            .child(FlowLeaf {
                units: self.units,
                observed: self.observed.clone(),
            })
    }
}

fn draw(cx: &mut VisualTestContext, observed: &ObservedMeasurement) -> LayoutStats {
    observed.calls.borrow_mut().clear();
    let prepaints = observed.prepaints.get();
    // Refresh guarantees the closure is rebound, with exactly one actual draw.
    cx.update(|window, _| window.refresh());
    assert_eq!(observed.prepaints.get(), prepaints + 1);
    cx.update(|window, _| window.layout_stats())
}

fn change(
    view: &Entity<FlowView>,
    cx: &mut VisualTestContext,
    width: Pixels,
    font_size: Pixels,
    units: f32,
) {
    view.update(cx, |view, _| {
        view.width = width;
        view.font_size = font_size;
        view.units = units;
    });
}

fn fresh_size(width: Pixels, font_size: Pixels, units: f32) -> Size<Pixels> {
    let mut app = TestAppContext::single();
    let observed = Rc::<ObservedMeasurement>::default();
    let (_, cx) = app.add_window_view({
        let observed = observed.clone();
        move |_, _| FlowView {
            width,
            font_size,
            units,
            observed,
        }
    });
    draw(cx, &observed);
    observed.painted.get().size
}

#[test]
fn changed_typography_discards_old_width_history_and_preserves_settlement() {
    let mut app = TestAppContext::single();
    let observed = Rc::<ObservedMeasurement>::default();
    let (view, cx) = app.add_window_view({
        let observed = observed.clone();
        move |_, _| FlowView {
            width: px(320.),
            font_size: px(16.),
            units: 200.,
            observed,
        }
    });
    for width in [320., 80., 640., 480.] {
        change(&view, cx, px(width), px(16.), 200.);
        draw(cx, &observed);
        draw(cx, &observed);
    }
    let before = cx.update(|window, _| window.layout_stats());
    let unchanged = draw(cx, &observed);
    for width in [320., 80., 640., 480.] {
        assert!(
            observed.calls.borrow().contains(&px(width)),
            "unchanged input should still validate cached sizes at width {width}"
        );
    }
    assert!(unchanged.measurements_replayed > before.measurements_replayed);

    for (font_size, units) in [(22., 200.), (16., 200.), (16., 360.)] {
        change(&view, cx, px(320.), px(font_size), units);
        draw(cx, &observed);
        let expected = fresh_size(px(320.), px(font_size), units);
        assert_eq!(observed.painted.get().size, expected);
        for _ in 0..3 {
            let before = cx.update(|window, _| window.layout_stats());
            let after = draw(cx, &observed);
            assert!(
                observed
                    .calls
                    .borrow()
                    .iter()
                    .all(|width| *width == px(320.)),
                "a failed replay must forget obsolete width constraints: {:?}",
                observed.calls.borrow()
            );
            assert!(after.measurements_replayed > before.measurements_replayed);
            assert_eq!(observed.painted.get().size, expected);
            assert_eq!(observed.last.get(), expected);
        }
    }
}

#[test]
fn oversized_measurement_history_recovers_and_replays_unchanged_input() {
    let mut app = TestAppContext::single();
    let observed = Rc::<ObservedMeasurement>::default();
    let (view, cx) = app.add_window_view({
        let observed = observed.clone();
        move |_, _| FlowView {
            width: px(320.),
            font_size: px(16.),
            units: 200.,
            observed,
        }
    });
    // More distinct widths than MeasureLog's bound, without changing content
    // or typography. Existing overflow fallback must still reach steady replay.
    for index in 0..24 {
        change(&view, cx, px(160. + index as f32 * 13.), px(16.), 200.);
        draw(cx, &observed);
    }
    change(&view, cx, px(320.), px(22.), 200.);
    draw(cx, &observed);
    let expected = fresh_size(px(320.), px(22.), 200.);
    for _ in 0..3 {
        let before = cx.update(|window, _| window.layout_stats());
        let after = draw(cx, &observed);
        assert!(after.measurements_replayed > before.measurements_replayed);
        assert!(
            observed
                .calls
                .borrow()
                .iter()
                .all(|width| *width == px(320.))
        );
        assert_eq!(observed.painted.get().size, expected);
    }
}
