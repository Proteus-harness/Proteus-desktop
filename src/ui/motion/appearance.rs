//! Popup motion reserves full layout from the first frame, even before it is visible.

use gpui_kit::*;

pub(super) struct Appearance {
    id: ElementId,
    progress: f32,
    origin: PopupOrigin,
    child: AnyElement,
}

/// The edge attached to a popup's control. Anchor chooses the actual side
/// after positioning/flipping, so an upward popup uncovers from its bottom.
#[derive(Clone, Copy)]
pub(super) enum PopupOrigin {
    Bottom,
    Anchor(Bounds<Pixels>),
}

impl Appearance {
    pub(super) fn reveal(
        id: impl Into<ElementId>,
        progress: f32,
        origin: PopupOrigin,
        child: AnyElement,
    ) -> Self {
        Self {
            id: id.into(),
            progress: if progress < 1. {
                progress.clamp(0., 1.)
            } else {
                1.
            },
            origin,
            child,
        }
    }
}

fn reveal_mask(
    origin: PopupOrigin,
    progress: f32,
    mut bounds: Bounds<Pixels>,
) -> Option<ContentMask<Pixels>> {
    if progress >= 1. {
        return None;
    }
    let from_bottom = match origin {
        PopupOrigin::Bottom => true,
        PopupOrigin::Anchor(anchor) => bounds.center().y < anchor.center().y,
    };
    let height = bounds.size.height * progress;
    if from_bottom {
        bounds.origin.y += bounds.size.height - height;
    }
    bounds.size.height = height;
    Some(ContentMask { bounds })
}

impl Element for Appearance {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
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
        window.with_content_mask(reveal_mask(self.origin, self.progress, bounds), |window| {
            self.child.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_content_mask(reveal_mask(self.origin, self.progress, bounds), |window| {
            self.child.paint(window, cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn popup_reveals_from_its_control_after_placement_flips() {
        let anchor = Bounds::new(point(px(20.), px(200.)), size(px(80.), px(24.)));
        let origin = PopupOrigin::Anchor(anchor);
        let below = Bounds::new(point(px(20.), px(228.)), size(px(200.), px(160.)));
        assert_eq!(
            reveal_mask(origin, 0.5, below).unwrap().bounds,
            Bounds::new(point(px(20.), px(228.)), size(px(200.), px(80.)))
        );
        let above = Bounds::new(point(px(20.), px(36.)), size(px(200.), px(160.)));
        assert_eq!(
            reveal_mask(origin, 0.5, above).unwrap().bounds,
            Bounds::new(point(px(20.), px(116.)), size(px(200.), px(80.)))
        );
        assert!(reveal_mask(origin, 1., above).is_none());
    }

    #[::core::prelude::v1::test]
    fn popup_clip_is_empty_at_zero_and_continuous_at_rest() {
        let bounds = Bounds::new(point(px(20.), px(36.)), size(px(200.), px(160.)));
        for origin in [
            PopupOrigin::Anchor(Bounds::new(point(px(20.), px(0.)), size(px(80.), px(24.)))),
            PopupOrigin::Bottom,
        ] {
            let popup =
                |progress| reveal_mask(origin, progress, bounds).map_or(bounds, |mask| mask.bounds);
            assert_eq!(popup(0.).size.height, px(0.));
            let almost = popup(0.999);
            let settled = popup(1.);
            assert_eq!(settled, bounds);
            assert_eq!(almost.left(), bounds.left());
            assert_eq!(almost.right(), bounds.right());
            assert!(almost.top() >= bounds.top());
            assert!(almost.bottom() <= bounds.bottom());
            assert!((settled.top() - almost.top()).abs() < px(0.2));
            assert!((settled.bottom() - almost.bottom()).abs() < px(0.2));
        }
    }
}
