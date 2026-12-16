//! Popup motion reserves full layout from the first frame, even before it is visible.

use std::{cell::Cell, rc::Rc};

use gpui_kit::base::{Placement, ResolvedPosition};
use gpui_kit::*;

const TRAVEL: Pixels = px(6.);

pub(super) struct Appearance {
    id: ElementId,
    progress: f32,
    movement: Movement,
    child: AnyElement,
}

/// The edge attached to a popup's control. Anchor chooses the actual side
/// after positioning/flipping, so an upward popup uncovers from its bottom.
#[derive(Clone, Copy)]
pub(super) enum PopupOrigin {
    Bottom,
    Anchor(Bounds<Pixels>),
}

enum Movement {
    Reveal(PopupOrigin),
    Float(Rc<Cell<Option<ResolvedPosition>>>, Placement),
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
            movement: Movement::Reveal(origin),
            child,
        }
    }

    pub(super) fn floating(
        id: impl Into<ElementId>,
        progress: f32,
        child: impl IntoElement + Styled,
        position: Rc<Cell<Option<ResolvedPosition>>>,
        fallback: Placement,
    ) -> Self {
        let progress = progress.clamp(0., 1.);
        let child = if progress < 1. {
            child.opacity(progress)
        } else {
            child
        };
        Self {
            id: id.into(),
            progress,
            movement: Movement::Float(position, fallback),
            child: child.into_any_element(),
        }
    }
}

fn float_offset(
    progress: f32,
    position: Option<ResolvedPosition>,
    fallback: Placement,
) -> Point<Pixels> {
    let travel = TRAVEL * (1. - progress);
    match position
        .and_then(|resolved| resolved.placement)
        .unwrap_or(fallback)
    {
        Placement::Top => point(px(0.), -travel),
        Placement::Bottom => point(px(0.), travel),
        Placement::Left => point(-travel, px(0.)),
        Placement::Right => point(travel, px(0.)),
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
        match &self.movement {
            Movement::Reveal(origin) => {
                window.with_content_mask(reveal_mask(*origin, self.progress, bounds), |window| {
                    self.child.prepaint(window, cx);
                });
            }
            Movement::Float(position, fallback) if self.progress > 0. => {
                // GPUI records shifted child bounds for paint and hit-testing.
                let offset = float_offset(self.progress, position.get(), *fallback);
                window.with_element_offset(offset, |window| self.child.prepaint(window, cx));
            }
            Movement::Float(..) => {}
        }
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
        match self.movement {
            Movement::Reveal(origin) => {
                window.with_content_mask(reveal_mask(origin, self.progress, bounds), |window| {
                    self.child.paint(window, cx);
                });
            }
            Movement::Float(..) if self.progress > 0. => self.child.paint(window, cx),
            Movement::Float(..) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::gpui::TestAppContext;
    use gpui_kit::base::ElementExt as _;

    #[::core::prelude::v1::test]
    fn full_size_is_reserved_and_no_edge_masks_the_surface_mid_appearance() {
        let mut app = TestAppContext::single();
        let cx = app.add_empty_window();
        for (progress, visible_offset) in [(0., None), (0.5, Some(3.)), (1., Some(0.))] {
            let bottom = Rc::new(Cell::new(None));
            let hits = Rc::new(Cell::new(None));
            cx.draw(point(px(0.), px(0.)), size(px(300.), px(500.)), |_, _| {
                let hitboxes = hits.clone();
                div()
                    .flex()
                    .flex_col()
                    .child(Appearance::floating(
                        "appearance",
                        progress,
                        div()
                            .w(px(200.))
                            .h(px(100.))
                            .on_prepaint(move |bounds, window, _| {
                                hitboxes.set(Some((bounds, window.content_mask().bounds)));
                            }),
                        Rc::default(),
                        Placement::Bottom,
                    ))
                    .child(div().h(px(1.)).on_prepaint({
                        let bottom = bottom.clone();
                        move |bounds, _, _| bottom.set(Some(bounds.top()))
                    }))
                    .into_any_element()
            });
            assert_eq!(bottom.get(), Some(px(100.)));
            if let Some(offset) = visible_offset {
                let (bounds, mask) = hits.get().unwrap();
                assert_eq!(
                    bounds,
                    Bounds::new(point(px(0.), px(offset)), size(px(200.), px(100.)))
                );
                assert!(mask.top() <= bounds.top() && mask.bottom() >= bounds.bottom());
            } else {
                assert!(hits.get().is_none());
            }
        }
    }

    #[::core::prelude::v1::test]
    fn popup_motion_follows_the_resolved_side() {
        let position = Rc::new(Cell::new(None));
        let offset = || float_offset(0.5, position.get(), Placement::Bottom);
        assert_eq!(offset(), point(px(0.), px(3.)));
        for (placement, offset) in [
            (Placement::Top, point(px(0.), px(-3.))),
            (Placement::Left, point(px(-3.), px(0.))),
            (Placement::Right, point(px(3.), px(0.))),
        ] {
            position.set(Some(ResolvedPosition {
                bounds: Bounds::default(),
                placement: Some(placement),
            }));
            assert_eq!(float_offset(0.5, position.get(), Placement::Bottom), offset);
        }
    }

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
            let popup = |progress| {
                reveal_mask(origin, progress, bounds).map_or(bounds, |mask| mask.bounds)
            };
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
