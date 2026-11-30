//! Fractional layout for resizing a floating surface when its page changes.
//! The new page and previous extent share the current layout generation.

use gpui_kit::*;

pub(super) struct Reveal {
    id: ElementId,
    /// `None` while the disclosure rests open.
    progress: Option<f32>,
    preview: Option<AnyElement>,
    expanded: bool,
    child: AnyElement,
}

pub(super) enum Flow {
    Content,
    Preview,
    Clipped { content: LayoutId, visible: bool },
}

impl Reveal {
    pub(super) fn new(id: impl Into<ElementId>, progress: Option<f32>, child: AnyElement) -> Self {
        Self {
            id: id.into(),
            progress: progress.map(|progress| progress.clamp(0., 1.)),
            preview: None,
            expanded: true,
            child,
        }
    }

    pub(super) fn preview(
        id: impl Into<ElementId>,
        progress: Option<f32>,
        expanded: bool,
        preview: AnyElement,
        child: AnyElement,
    ) -> Self {
        Self {
            id: id.into(),
            progress: progress.map(|progress| progress.clamp(0., 1.)),
            preview: Some(preview),
            expanded,
            child,
        }
    }
}

impl IntoElement for Reveal {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for Reveal {
    /// Whether the child takes part in the surrounding layout this frame.
    type RequestLayoutState = Flow;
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
    ) -> (LayoutId, Self::RequestLayoutState) {
        let Some(progress) = self.progress else {
            return if !self.expanded
                && let Some(preview) = &mut self.preview
            {
                (preview.request_layout(window, cx), Flow::Preview)
            } else {
                (self.child.request_layout(window, cx), Flow::Content)
            };
        };
        let content = self.child.request_layout(window, cx);
        let mut rows = Vec::with_capacity(2);
        if let Some(preview) = &mut self.preview {
            let preview = preview.request_layout(window, cx);
            rows.push(fractional_row(preview, 1. - progress, window, cx));
        }
        rows.push(fractional_row(content, progress, window, cx));
        let mut style = Style::default();
        style.display = Display::Flex;
        style.flex_direction = FlexDirection::Column;
        style.flex_shrink = 0.;
        style.size.width = relative(1.).into();
        (
            window.request_layout(style, rows, cx),
            Flow::Clipped {
                content,
                visible: false,
            },
        )
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        flow: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        match flow {
            Flow::Content => {
                self.child.prepaint(window, cx);
                return;
            }
            Flow::Preview => {
                self.preview
                    .as_mut()
                    .expect("Preview flow has a preview")
                    .prepaint(window, cx);
                return;
            }
            Flow::Clipped { content, visible } => {
                *visible = bounds.size.width > px(0.) && bounds.size.height > px(0.);
                if !*visible {
                    return;
                }
                // A preview reserves its own interpolated space but never
                // pushes the full content down. Both branches start at the
                // same origin, as at either settled endpoint.
                let content_bounds = window.layout_bounds(*content);
                let offset = bounds.origin - content_bounds.origin;
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    window.with_element_offset(offset, |window| self.child.prepaint(window, cx));
                });
            }
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        flow: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        match flow {
            Flow::Content => return self.child.paint(window, cx),
            Flow::Preview => {
                return self
                    .preview
                    .as_mut()
                    .expect("Preview flow has a preview")
                    .paint(window, cx);
            }
            Flow::Clipped { visible: false, .. } => return,
            Flow::Clipped { visible: true, .. } => {}
        }
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            self.child.paint(window, cx);
        });
    }
}

/// The zero minimum allows the track to shrink; the block inside retains
/// its natural content layout and is clipped by the outer Reveal at paint.
fn fractional_row(content: LayoutId, fraction: f32, window: &mut Window, cx: &mut App) -> LayoutId {
    let mut holder = Style::default();
    holder.display = Display::Block;
    holder.min_size.width = px(0.).into();
    holder.min_size.height = px(0.).into();
    holder.overflow.y = Overflow::Hidden;
    let holder = window.request_layout(holder, [content], cx);
    let mut grid = Style::default();
    grid.display = Display::Grid;
    grid.grid_rows = Some(GridTemplate::fractional(1, fraction));
    grid.size.width = relative(1.).into();
    grid.flex_shrink = 0.;
    window.request_layout(grid, [holder], cx)
}

#[cfg(test)]
#[path = "reveal/layout_tests.rs"]
mod layout_tests;
