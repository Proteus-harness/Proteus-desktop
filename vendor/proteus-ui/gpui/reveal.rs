//! Height transitions for in-flow disclosures.
//! A fractional grid row keeps the child in the parent's current layout
//! while its visible height opens or closes.
//! Nested disclosures, wrapping and width changes therefore share one layout
//! generation instead of following heights cached from the previous frame.

use gpui_kit::*;

pub(in crate::ui) struct Reveal {
    id: ElementId,
    /// `None` at either settled endpoint.
    progress: Option<f32>,
    preview: Option<AnyElement>,
    expanded: bool,
    child: AnyElement,
}

pub(in crate::ui) enum Flow {
    Settled,
    Clipped { content: LayoutId, visible: bool },
}

impl Reveal {
    pub(in crate::ui) fn new(
        id: impl Into<ElementId>,
        progress: Option<f32>,
        child: AnyElement,
    ) -> Self {
        Self {
            id: id.into(),
            progress: progress.map(|progress| progress.clamp(0., 1.)),
            preview: None,
            expanded: true,
            child,
        }
    }

    pub(in crate::ui) fn preview(
        id: impl Into<ElementId>,
        progress: Option<f32>,
        expanded: bool,
        preview: AnyElement,
        child: AnyElement,
    ) -> Self {
        Self {
            preview: Some(preview),
            expanded,
            ..Self::new(id, progress, child)
        }
    }

    // Layout, hitboxes and paint must use the same mounted element.
    fn settled(&mut self) -> &mut AnyElement {
        match (&mut self.preview, self.expanded) {
            (Some(preview), false) => preview,
            _ => &mut self.child,
        }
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
            return (self.settled().request_layout(window, cx), Flow::Settled);
        };
        let content = self.child.request_layout(window, cx);
        // Bound the moving track, not the whole disclosure. A long result may
        // span hundreds of screens, but its leading edge only needs to cross
        // one viewport. The persistent preview contributes its own height.
        let viewport = window.viewport_size().height;
        let limit = (viewport > px(0.)).then_some(viewport);
        let mut rows = Vec::with_capacity(2);
        if let Some(preview) = &mut self.preview {
            let preview = preview.request_layout(window, cx);
            rows.push(fractional_row(preview, 1. - progress, None, window, cx));
        }
        rows.push(fractional_row(content, progress, limit, window, cx));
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
        let Flow::Clipped { content, visible } = flow else {
            self.settled().prepaint(window, cx);
            return;
        };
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
            Flow::Settled => self.settled().paint(window, cx),
            Flow::Clipped { visible: false, .. } => {}
            Flow::Clipped { visible: true, .. } => {
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    self.child.paint(window, cx);
                });
            }
        }
    }
}

/// The zero minimum allows the track to shrink; the block inside retains
/// its natural content layout and is clipped by the outer Reveal at paint.
fn fractional_row(
    content: LayoutId,
    fraction: f32,
    limit: Option<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> LayoutId {
    let mut holder = Style::default();
    holder.display = Display::Block;
    holder.min_size.width = px(0.).into();
    holder.min_size.height = px(0.).into();
    holder.overflow.y = Overflow::Hidden;
    // Limit the intrinsic contribution *before* the fractional track is
    // resolved. Capping the grid itself makes it switch sizing modes mid-tween.
    if let Some(limit) = limit {
        holder.max_size.height = limit.into();
    }
    let holder = window.request_layout(holder, [content], cx);
    let mut grid = Style::default();
    grid.display = Display::Grid;
    grid.grid_rows = Some(GridTemplate::fractional(1, fraction));
    grid.size.width = relative(1.).into();
    grid.flex_shrink = 0.;
    window.request_layout(grid, [holder], cx)
}

pub(in crate::ui) fn preview_with_progress<P: IntoElement, E: IntoElement>(
    key: SharedString,
    open: bool,
    progress: Option<f32>,
    preview: impl FnOnce() -> P,
    content: impl FnOnce() -> E,
) -> AnyElement {
    // Both endpoints are needed while moving, including a closing or reversed
    // transition. At rest, neither hidden branch needs to be constructed.
    // Consume the builders now; Reveal retains only the resulting elements.
    let preview = (!open || progress.is_some()).then(|| {
        div()
            .id("preview")
            .w_full()
            .child(preview())
            .into_any_element()
    });
    let content = (open || progress.is_some()).then(content);
    let content = div()
        .id("content")
        .w_full()
        .children(content)
        .into_any_element();
    let id = ElementId::Name(key);
    match preview {
        Some(preview) => Reveal::preview(id, progress, open, preview, content),
        None => Reveal::new(id, None, content),
    }
    .into_any_element()
}
