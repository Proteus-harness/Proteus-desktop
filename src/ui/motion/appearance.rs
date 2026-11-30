//! A full-size surface that fades in and moves a short distance as one unit.

use std::{cell::Cell, rc::Rc};

use gpui_kit::base::{Placement, ResolvedPosition};
use gpui_kit::*;

const TRAVEL: Pixels = px(6.);

pub(super) struct Appearance {
    id: ElementId,
    progress: f32,
    position: Rc<Cell<Option<ResolvedPosition>>>,
    fallback: Placement,
    child: AnyElement,
}

impl Appearance {
    pub(super) fn popup(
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
            position,
            fallback,
            child: child.into_any_element(),
        }
    }

    fn offset(&self) -> Point<Pixels> {
        let travel = TRAVEL * (1. - self.progress);
        let placement = self
            .position
            .get()
            .and_then(|resolved| resolved.placement)
            .unwrap_or(self.fallback);
        match placement {
            Placement::Top => point(px(0.), -travel),
            Placement::Bottom => point(px(0.), travel),
            Placement::Left => point(-travel, px(0.)),
            Placement::Right => point(travel, px(0.)),
        }
    }
}

impl IntoElement for Appearance {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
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
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.progress > 0. {
            // GPUI records shifted child bounds for paint and hit-testing.
            window.with_element_offset(self.offset(), |window| self.child.prepaint(window, cx));
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.progress > 0. {
            self.child.paint(window, cx);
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
                    .child(Appearance::popup(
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
        let appearance =
            Appearance::popup("popup", 0.5, div(), position.clone(), Placement::Bottom);
        assert_eq!(appearance.offset(), point(px(0.), px(3.)));
        for (placement, offset) in [
            (Placement::Top, point(px(0.), px(-3.))),
            (Placement::Left, point(px(-3.), px(0.))),
            (Placement::Right, point(px(3.), px(0.))),
        ] {
            position.set(Some(ResolvedPosition {
                bounds: Bounds::default(),
                placement: Some(placement),
            }));
            assert_eq!(appearance.offset(), offset);
        }
    }
}
