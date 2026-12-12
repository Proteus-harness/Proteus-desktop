//! Fixed viewport decorations. Only the live scroll geometry is read after
//! layout. A gradient is one GPU quad, without a hitbox, timer or retained
//! visibility state. Do not put it in the scroll-translated content layer.

#[path = "fades/geometry.rs"]
mod geometry;

use gpui_kit::component::scroll::{Scrollbar, ScrollbarHandle};
use gpui_kit::*;

use super::super::prefs;
pub(in crate::ui) use geometry::Edges;

pub(in crate::ui) const PANEL: f32 = 22.;
pub(in crate::ui) const CHAT: f32 = 32.;

/// Also used directly in the existing chat and editor canvases, before
/// painting their native scrollbars and floating controls.
pub(in crate::ui) fn paint(
    bounds: Bounds<Pixels>,
    edges: Edges,
    background: Hsla,
    nominal: f32,
    window: &mut Window,
) {
    if edges == Edges::default() || bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
        return;
    }
    let requested = prefs::scaled(nominal).to_pixels(window.rem_size());
    let height = px(geometry::depth(bounds.size.height.into(), requested.into()));
    let clear = background.opacity(0.);
    for (visible, y, from, to) in [
        (edges.top, bounds.top(), background, clear),
        (edges.bottom, bounds.bottom() - height, clear, background),
    ] {
        if visible {
            window.paint_quad(fill(
                Bounds::new(point(bounds.left(), y), size(bounds.size.width, height)),
                linear_gradient(180., linear_color_stop(from, 0.), linear_color_stop(to, 1.)),
            ));
        }
    }
}

/// Preserve the child's own layout ID. In particular, Scrollable::child
/// appends to the moving document, which GPUI Fast may composite without
/// painting its children again. Keep this layer outside that document.
pub(in crate::ui) fn tracked<H: ScrollbarHandle>(
    child: impl IntoElement,
    handle: H,
    background: Hsla,
    scrollbar: bool,
) -> AnyElement {
    Viewport {
        child: child.into_any_element(),
        handle,
        background,
        scrollbar,
    }
    .into_any_element()
}

struct Viewport<H> {
    child: AnyElement,
    handle: H,
    background: Hsla,
    scrollbar: bool,
}

fn visible_area(
    viewport: Bounds<Pixels>,
    frame: Bounds<Pixels>,
    scrollbar: bool,
) -> Bounds<Pixels> {
    // A list may have a fixed header in the same frame. The scroll handle
    // owns only the rows. Reserve the full hover track, even while hidden.
    let mut clipped = viewport.intersect(&frame);
    if scrollbar {
        clipped.size.width = (clipped.size.width - Scrollbar::width()).max(px(0.));
    }
    clipped
}

impl<H: ScrollbarHandle> Element for Viewport<H> {
    type RequestLayoutState = ();
    type PrepaintState = (Bounds<Pixels>, Edges);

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
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.child.prepaint(window, cx);
        let viewport = self.handle.viewport_bounds();
        let edges = Edges::from_scroll(
            viewport.size.height.into(),
            self.handle.content_size().height.into(),
            self.handle.offset().y.into(),
        );
        (visible_area(viewport, bounds, self.scrollbar), edges)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        state: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
        paint(state.0, state.1, self.background, PANEL, window);
    }
}

/// Give an existing overflow-y-scroll area a readable native handle without
/// adding a second scroller or changing its original input behavior.
pub(in crate::ui) fn plain(
    id: impl Into<ElementId>,
    element: Stateful<Div>,
    background: Hsla,
) -> impl IntoElement {
    Plain {
        id: id.into(),
        element,
        background,
    }
}

#[derive(IntoElement)]
struct Plain {
    id: ElementId,
    element: Stateful<Div>,
    background: Hsla,
}

impl RenderOnce for Plain {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let scroll =
            window.use_keyed_state((self.id, "fade-scroll"), cx, |_, _| ScrollHandle::new());
        let scroll = scroll.read(cx).clone();
        tracked(
            self.element.track_scroll(&scroll),
            scroll,
            self.background,
            false,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn scroll_fades_exclude_fixed_headers_and_the_native_track() {
        let frame = Bounds::new(point(px(20.), px(30.)), size(px(300.), px(200.)));
        let rows = Bounds::new(point(px(20.), px(70.)), size(px(300.), px(160.)));
        assert_eq!(visible_area(rows, frame, false), rows);
        let area = visible_area(rows, frame, true);
        assert_eq!(area.top(), rows.top());
        assert_eq!(area.bottom(), rows.bottom());
        assert_eq!(area.right(), rows.right() - Scrollbar::width());
        assert_eq!(area.left(), rows.left());
        let narrow = Bounds::new(rows.origin, size(px(2.), rows.size.height));
        assert_eq!(visible_area(narrow, frame, true).size.width, px(0.));
    }
}

#[cfg(test)]
#[path = "fades/viewport_tests.rs"]
mod viewport_tests;
