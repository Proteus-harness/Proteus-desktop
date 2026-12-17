//! Decorations use their child's layout and hit testing. They may observe its
//! bounds before prepaint or surround its paint, never add a second layout node.

use gpui_kit::*;

pub(super) trait Decoration: Sized + 'static {
    fn decorate(self, child: AnyElement) -> impl IntoElement {
        Decorated {
            decoration: self,
            child,
        }
    }

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn before_prepaint(&self, _: Bounds<Pixels>, _: &mut Window, _: &mut App) {}

    fn paint(
        &self,
        child: &mut AnyElement,
        _: Option<&GlobalElementId>,
        _: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        child.paint(window, cx);
    }
}

struct Decorated<D> {
    decoration: D,
    child: AnyElement,
}

impl<D: Decoration> Element for Decorated<D> {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        self.decoration.id()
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
    ) {
        self.decoration.before_prepaint(bounds, window, cx);
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.decoration
            .paint(&mut self.child, id, bounds, window, cx);
    }
}
