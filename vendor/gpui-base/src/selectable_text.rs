use std::ops::Range;

use gpui::{
    App, BorderStyle, Bounds, Corners, CursorStyle, Edges, Element, ElementId, EntityId,
    GlobalElementId, HighlightStyle, Hitbox, HitboxBehavior, Hsla, InspectorElementId, LayoutId,
    PaintQuad, Pixels, Point, SharedString, StyledText, Subscription, TextStyleRefinement, Window,
    transparent_black,
};

use crate::text::{RevealHandlerFn, cursor::text_cursor_bounds};
use crate::{TextSelectionEvent, TextSelectionHandle, TextSelectionRegistration, TextSelectionRun};

/// Plain text that participates in the window-scoped [`crate::TextSelection`].
///
/// Use [`Self::new`] for an independent run, or [`Self::with_handle`] when
/// several elements form one selectable document.
///
/// Applications must render one [`crate::TextSelectionLayer`] above their
/// content and call [`crate::init`] during startup. Selection and copy then
/// work without depending on `gpui-component`.
pub struct SelectableText {
    id: ElementId,
    handle: Option<TextSelectionHandle>,
    text: SharedString,
    // A partially mounted plain-text document may have a longer whole-row copy.
    whole_text: Option<SharedString>,
    styled_text: StyledText,
    document_order: Option<u64>,
    synthetic_auto_scroll: bool,
    text_style: Option<TextStyleRefinement>,
    selection_color: Option<Hsla>,
    reveal_range: Option<Range<usize>>,
    reveal_handler: Option<Box<RevealHandlerFn>>,
}

/// Retain the element's selection participant and the view that paints it.
struct SelectionState {
    handle: TextSelectionHandle,
    // Shared handles own their document-wide copy text; only an independent
    // run can replace its handle's fallback.
    owned_text: Option<SharedString>,
    owner: EntityId,
    _subscription: Subscription,
}

/// The range last revealed by a [`SelectableText`], so a reveal only runs
/// when the requested range changes.
struct RevealedRange(Range<usize>);

impl SelectableText {
    /// Creates a run that owns its own selection.
    pub fn new(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Self {
        Self::build(id.into(), None, text.into())
    }

    /// Mount only a UTF-8 prefix while keeping the full text for whole-row
    /// selection. The painted run, hit testing and its layout must all refer
    /// to the same prefix; the fallback is not an extra painted run.
    ///
    /// # Panics
    /// Panics unless `end` is a character boundary in `text`.
    pub fn new_prefix(id: impl Into<ElementId>, text: SharedString, end: usize) -> Self {
        if end == text.len() {
            return Self::new(id, text);
        }
        let mut element = Self::new(id, &text[..end]);
        element.whole_text = Some(text);
        element
    }

    /// Creates a run that joins the document `handle` belongs to.
    pub fn with_handle(
        id: impl Into<ElementId>,
        handle: TextSelectionHandle,
        text: impl Into<SharedString>,
    ) -> Self {
        Self::build(id.into(), Some(handle), text.into())
    }

    fn build(id: ElementId, handle: Option<TextSelectionHandle>, text: SharedString) -> Self {
        Self {
            id,
            handle,
            styled_text: StyledText::new(text.clone()),
            text,
            whole_text: None,
            document_order: Some(0),
            synthetic_auto_scroll: true,
            text_style: None,
            selection_color: None,
            reveal_range: None,
            reveal_handler: None,
        }
    }

    /// Style byte ranges without changing the source used by selection or copy.
    pub fn with_highlights(
        self,
        highlights: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
    ) -> Self {
        self.highlights(highlights)
    }

    /// Places this run in reading order among the others sharing its handle.
    pub fn document_order(mut self, order: u64) -> Self {
        self.document_order = Some(order);
        self
    }

    /// Places an independent run in paint order alongside selectable `TextView`s.
    ///
    /// Use this with [`Self::new`] when the window mixes text renderers.
    /// For runs sharing a handle, use [`Self::document_order`] to set their order.
    pub fn in_paint_order(mut self) -> Self {
        self.document_order = None;
        self
    }

    /// Keeps a clipped embedded run from using its own bounds as a viewport.
    pub fn without_synthetic_auto_scroll(mut self) -> Self {
        self.synthetic_auto_scroll = false;
        self
    }

    /// Sets the text style the run is laid out and painted with.
    pub fn text_style(mut self, style: TextStyleRefinement) -> Self {
        self.text_style = Some(style);
        self
    }

    /// Styles ranges of the text, such as the matches of a search, as
    /// [`StyledText::with_highlights`] does. The ranges are UTF-8 offsets, in
    /// order and without overlap.
    pub fn highlights(
        mut self,
        highlights: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
    ) -> Self {
        self.styled_text = self.styled_text.with_highlights(highlights);
        self
    }

    /// Overrides the selection background, which defaults to the theme's
    /// `colors.selection` token.
    pub fn selection_color(mut self, color: Hsla) -> Self {
        self.selection_color = Some(color);
        self
    }

    /// Request that the visual line containing the start of this UTF-8 byte
    /// range scroll into view. The line is revealed once when the range is
    /// first supplied or changes, matching `TextViewState::reveal_range`, so
    /// the user can scroll away afterwards. Invalid ranges are ignored.
    pub fn reveal_range(mut self, range: Range<usize>) -> Self {
        self.reveal_range = Some(range);
        self
    }

    /// Receive the requested line's bounds in window coordinates during
    /// prepaint, for containers that manage scrolling through a custom handle.
    /// Without a handler, the element requests GPUI autoscroll.
    pub fn on_reveal(
        mut self,
        handler: impl Fn(Bounds<Pixels>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.reveal_handler = Some(Box::new(handler));
        self
    }

    fn reveal(
        &self,
        global_id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (Some(range), Some(global_id)) = (self.reveal_range.as_ref(), global_id) else {
            return;
        };
        if self.text.get(range.clone()).is_none() {
            return;
        }
        let changed = window.with_element_state(global_id, |revealed: Option<RevealedRange>, _| {
            let changed = revealed.is_none_or(|revealed| revealed.0 != *range);
            (changed, RevealedRange(range.clone()))
        });
        if !changed {
            return;
        }
        let layout = self.styled_text.layout();
        let Some(position) = layout.position_for_index(range.start) else {
            return;
        };
        let line = Bounds::new(
            gpui::point(bounds.left(), position.y),
            gpui::size(bounds.size.width, layout.line_height()),
        );
        if let Some(handler) = self.reveal_handler.as_ref() {
            handler(line, window, cx);
        } else {
            window.request_autoscroll(line);
        }
    }

    fn register_selection(
        &self,
        global_id: Option<&GlobalElementId>,
        hitbox: Hitbox,
        bounds: Bounds<Pixels>,
        handle: &TextSelectionHandle,
        window: &mut Window,
        cx: &mut App,
    ) {
        let registration = TextSelectionRegistration::new(hitbox, bounds)
            .with_scroll_key(global_id)
            .with_synthetic_auto_scroll(self.synthetic_auto_scroll)
            .with_text_bounds(vec![bounds])
            .with_rendered_element(handle, window, cx);
        let registration = match self.document_order {
            Some(order) => registration.with_document_order(order),
            None => registration.in_paint_order(),
        };
        handle.register(registration, window, cx);
    }

    fn paint_selection(
        layout: &gpui::TextLayout,
        range: Range<usize>,
        color: Hsla,
        window: &mut Window,
    ) {
        let (Some(start), Some(end)) = (
            layout.position_for_index(range.start),
            layout.position_for_index(range.end),
        ) else {
            return;
        };
        for bounds in selection_quad_bounds(start, end, layout.bounds(), layout.line_height()) {
            window.paint_quad(PaintQuad {
                bounds,
                background: color.into(),
                corner_radii: Corners::default(),
                border_widths: Edges::default(),
                border_color: transparent_black(),
                border_style: BorderStyle::default(),
            });
        }
    }
}

fn selection_quad_bounds(
    start: Point<Pixels>,
    end: Point<Pixels>,
    bounds: Bounds<Pixels>,
    line_height: Pixels,
) -> Vec<Bounds<Pixels>> {
    if start.y == end.y {
        return vec![Bounds::from_corners(
            start,
            Point::new(end.x, end.y + line_height),
        )];
    }

    let mut quads = vec![Bounds::from_corners(
        start,
        Point::new(bounds.right(), start.y + line_height),
    )];
    if end.y > start.y + line_height {
        quads.push(Bounds::from_corners(
            Point::new(bounds.left(), start.y + line_height),
            Point::new(bounds.right(), end.y),
        ));
    }
    quads.push(Bounds::from_corners(
        Point::new(bounds.left(), end.y),
        Point::new(end.x, end.y + line_height),
    ));
    quads
}

impl Element for SelectableText {
    type RequestLayoutState = TextSelectionHandle;
    type PrepaintState = (Option<Hitbox>, smallvec::SmallVec<[Hitbox; 1]>);

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let whole_text = self.whole_text.as_ref().unwrap_or(&self.text);
        let handle = window.with_element_state(
            global_id.expect("SelectableText must have a stable element id"),
            |retained: Option<SelectionState>, window| {
                let retained = retained.filter(|state| {
                    state.owned_text.is_none() == self.handle.is_some()
                        && self
                            .handle
                            .as_ref()
                            .is_none_or(|handle| state.handle.entity_id() == handle.entity_id())
                });
                let owner = window.current_view();
                let mut state = match retained {
                    Some(state) if state.owner == owner => state,
                    previous => {
                        let (handle, owned_text) = if let Some(previous) = previous {
                            (previous.handle, previous.owned_text)
                        } else if let Some(handle) = &self.handle {
                            (handle.clone(), None)
                        } else {
                            (
                                TextSelectionHandle::new(whole_text.clone(), cx),
                                Some(whole_text.clone()),
                            )
                        };
                        let subscription = handle.subscribe(
                            move |event, cx| {
                                if matches!(event, TextSelectionEvent::SelectionChanged(_)) {
                                    cx.notify(owner);
                                }
                            },
                            cx,
                        );
                        SelectionState {
                            handle,
                            owned_text,
                            owner,
                            _subscription: subscription,
                        }
                    }
                };
                if let Some(owned_text) = &mut state.owned_text
                    && owned_text != whole_text
                {
                    // Whole-row selection uses the fallback, not the runs
                    // projected by the next paint.
                    state.handle.set_fallback_copy_text(whole_text.clone(), cx);
                    *owned_text = whole_text.clone();
                }
                (state.handle.clone(), state)
            },
        );
        let (layout_id, ()) = if let Some(style) = self.text_style.clone() {
            window.with_text_style(Some(style), |window| {
                self.styled_text
                    .request_layout(global_id, inspector_id, window, cx)
            })
        } else {
            self.styled_text
                .request_layout(global_id, inspector_id, window, cx)
        };
        (layout_id, handle)
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        handle: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.styled_text
            .prepaint(global_id, inspector_id, bounds, &mut (), window, cx);
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        // Rich text registers during paint. Keep its plain siblings in the same phase.
        let paint_order_hitbox = if self.document_order.is_none() {
            Some(hitbox)
        } else {
            self.register_selection(global_id, hitbox, bounds, handle, window, cx);
            None
        };
        self.reveal(global_id, bounds, window, cx);
        let text_hitboxes = text_cursor_bounds(
            self.styled_text.layout(),
            window.text_style().text_align,
            window.content_mask().bounds,
        )
        .into_iter()
        .map(|bounds| window.insert_hitbox(bounds, HitboxBehavior::Normal))
        .collect();
        (paint_order_hitbox, text_hitboxes)
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        handle: &mut Self::RequestLayoutState,
        (hitbox, text_hitboxes): &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(hitbox) = hitbox.take() {
            self.register_selection(global_id, hitbox, bounds, handle, window, cx);
        }
        for hitbox in text_hitboxes {
            window.set_cursor_style(CursorStyle::IBeam, hitbox);
        }
        let layout = self.styled_text.layout().clone();
        // Publish only this participant's projection. Registering its geometry
        // already schedules selection changes after the frame; resolving the
        // whole window's copy text here would visit every participant twice
        // for every painted run (and invoke rich-text copy serializers).
        let projection = handle.update_painted_runs(
            &[
                TextSelectionRun::new(self.text.clone(), layout.clone(), bounds)
                    .with_document_order(self.document_order.unwrap_or_default()),
            ],
            window,
            cx,
        );
        let color = self
            .selection_color
            .unwrap_or_else(|| crate::Theme::global(cx).tokens.colors.selection);
        for range in projection.ranges().iter().flatten().cloned() {
            Self::paint_selection(&layout, range, color, window);
        }
        self.styled_text.paint(
            global_id,
            inspector_id,
            bounds,
            &mut (),
            &mut (),
            window,
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use gpui::{
        AppContext as _, AvailableSpace, Bounds, Context, Element as _, IntoElement, Modifiers,
        MouseButton, ParentElement as _, Render, Styled as _, TestAppContext, TextAlign,
        TextStyleRefinement, Window, canvas, div, point, px, size,
    };

    use super::SelectableText;
    use crate::{TextSelection, TextSelectionHandle, TextSelectionLayer};

    struct SelectableTextTestView;

    impl Render for SelectableTextTestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(TextSelectionLayer).child(
                div()
                    .w(px(240.))
                    .h(px(32.))
                    .child(SelectableText::new("local", "alpha beta")),
            )
        }
    }

    #[gpui::test]
    fn explicit_handle_constructor_preserves_document_contract(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let handle = TextSelectionHandle::new("alpha beta", cx);
            let _ = SelectableText::with_handle("plain", handle, "alpha beta").document_order(42);
        });
    }

    #[gpui::test]
    fn local_handle_participates_in_window_selection(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| SelectableTextTestView);
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        cx.simulate_mouse_down(
            gpui::point(px(1.), px(12.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        cx.simulate_mouse_move(
            gpui::point(px(220.), px(12.)),
            Some(MouseButton::Left),
            Modifiers::default(),
        );
        cx.simulate_mouse_up(
            gpui::point(px(220.), px(12.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        cx.update(|window, cx| {
            let _ = window.draw(cx);
            assert_eq!(TextSelection::selected_text(window, cx), "alpha beta");
        });
    }

    struct FixedOrderTextView;

    impl Render for FixedOrderTextView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(TextSelectionLayer).children(
                [("start", 0), ("third", 2), ("second", 1), ("end", 3)]
                    .into_iter()
                    .map(|(text, order)| {
                        div()
                            .h(px(32.))
                            .child(SelectableText::new(text, text).document_order(order))
                    }),
            )
        }
    }

    #[gpui::test]
    fn explicit_document_order_still_overrides_paint_order(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| FixedOrderTextView);
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        let start = point(px(1.), px(12.));
        let end = point(px(220.), px(108.));
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        cx.update(|window, cx| {
            let _ = window.draw(cx);
            assert_eq!(
                TextSelection::selected_text(window, cx),
                "start\nsecond\nthird\nend"
            );
        });
    }

    struct PrefixTestView;

    impl Render for PrefixTestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(TextSelectionLayer)
                .child(
                    div()
                        .h(px(32.))
                        .child(SelectableText::new("start", "start")),
                )
                .child(div().h(px(32.)).child(SelectableText::new_prefix(
                    "part",
                    "front\nхвост".into(),
                    5,
                )))
                .child(div().h(px(32.)).child(SelectableText::new("end", "end")))
        }
    }

    #[gpui::test]
    fn new_prefix_keeps_the_whole_row_between_drag_endpoints(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| PrefixTestView);
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let start = point(px(1.), px(12.));
        let end = point(px(220.), px(76.));
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        cx.update(|window, cx| {
            let _ = window.draw(cx);
            assert_eq!(
                TextSelection::selected_text(window, cx),
                "start\nfront\nхвост\nend"
            );
        });
    }

    struct HighlightedTestView;

    impl Render for HighlightedTestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let mark = gpui::HighlightStyle {
                background_color: Some(gpui::red()),
                font_weight: Some(gpui::FontWeight::BOLD),
                ..Default::default()
            };
            div().size_full().child(TextSelectionLayer).child(
                div()
                    .w(px(240.))
                    .h(px(32.))
                    .child(SelectableText::new("local", "alpha beta").highlights([(6..10, mark)])),
            )
        }
    }

    #[gpui::test]
    fn highlighted_text_selects_and_copies_as_plain_text(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| HighlightedTestView);
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        cx.simulate_mouse_down(
            gpui::point(px(1.), px(12.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        cx.simulate_mouse_move(
            gpui::point(px(220.), px(12.)),
            Some(MouseButton::Left),
            Modifiers::default(),
        );
        cx.simulate_mouse_up(
            gpui::point(px(220.), px(12.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        cx.update(|window, cx| {
            let _ = window.draw(cx);
            assert_eq!(TextSelection::selected_text(window, cx), "alpha beta");
        });
    }

    struct RevealTestView {
        first: Rc<Cell<Option<Bounds<gpui::Pixels>>>>,
        last: Rc<Cell<Option<Bounds<gpui::Pixels>>>>,
        invalid: Rc<Cell<Option<Bounds<gpui::Pixels>>>>,
    }

    impl Render for RevealTestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let text = "é alpha beta gamma delta epsilon";
            let reveal = |id, range, observed: Rc<Cell<_>>| {
                div().w(px(80.)).child(
                    SelectableText::new(id, text)
                        .reveal_range(range)
                        .on_reveal(move |bounds, _, _| observed.set(Some(bounds))),
                )
            };
            div()
                .flex()
                .items_start()
                .child(TextSelectionLayer)
                .child(reveal("first", 0..2, self.first.clone()))
                .child(reveal("last", 26..33, self.last.clone()))
                .child(reveal("invalid", 1..2, self.invalid.clone()))
        }
    }

    #[gpui::test]
    fn reveal_reports_the_wrapped_line_and_ignores_invalid_utf8(cx: &mut TestAppContext) {
        let first = Rc::new(Cell::new(None));
        let last = Rc::new(Cell::new(None));
        let invalid = Rc::new(Cell::new(None));
        let (_, cx) = cx.add_window_view(|_, _| RevealTestView {
            first: first.clone(),
            last: last.clone(),
            invalid: invalid.clone(),
        });
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        let first = first.get().expect("first line bounds");
        let last = last.get().expect("last line bounds");
        assert!(last.top() >= first.bottom());
        assert_eq!(last.size.height, first.size.height);
        assert_eq!(invalid.get(), None);
    }

    #[gpui::test]
    fn reveal_runs_once_per_range(cx: &mut TestAppContext) {
        let first = Rc::new(Cell::new(None));
        let last = Rc::new(Cell::new(None));
        let invalid = Rc::new(Cell::new(None));
        let (view, cx) = cx.add_window_view(|_, _| RevealTestView {
            first: first.clone(),
            last: last.clone(),
            invalid: invalid.clone(),
        });
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(first.take().is_some());

        // Redrawing with the same range must not reveal again.
        cx.update(|window, cx| {
            view.update(cx, |_, cx| cx.notify());
            let _ = window.draw(cx);
        });
        assert_eq!(first.get(), None);
    }

    struct CachedText {
        renders: Rc<Cell<usize>>,
    }

    impl Render for CachedText {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            SelectableText::new("local", "alpha beta")
        }
    }

    struct CachedTextParent {
        text: gpui::Entity<CachedText>,
    }

    impl Render for CachedTextParent {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(TextSelectionLayer).child(
                gpui::AnyView::from(self.text.clone())
                    .cached(gpui::StyleRefinement::default().w(px(240.)).h(px(32.))),
            )
        }
    }

    #[gpui::test]
    fn a_drag_redraws_the_text_before_the_button_is_released(cx: &mut TestAppContext) {
        let renders = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view({
            let renders = renders.clone();
            move |_, cx| CachedTextParent {
                text: gpui::AppContext::new(cx, |_| CachedText { renders }),
            }
        });
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                let _ = window.draw(cx);
            });
        };
        draw(cx);
        let before = renders.get();
        draw(cx);
        assert_eq!(
            renders.get(),
            before,
            "the text is cached while nothing changes"
        );

        cx.simulate_mouse_down(
            gpui::point(px(1.), px(12.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        draw(cx);
        let pressed = renders.get();
        cx.simulate_mouse_move(
            gpui::point(px(220.), px(12.)),
            Some(MouseButton::Left),
            Modifiers::default(),
        );
        draw(cx);
        assert!(
            renders.get() > pressed,
            "the selection is drawn as the pointer moves"
        );
    }

    struct CopyCallbackTestView {
        handle: TextSelectionHandle,
    }

    impl Render for CopyCallbackTestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(TextSelectionLayer)
                .child(SelectableText::new("local", "alpha beta"))
                .child(SelectableText::with_handle(
                    "custom",
                    self.handle.clone(),
                    "gamma",
                ))
        }
    }

    #[gpui::test]
    fn paint_does_not_resolve_window_selected_text(cx: &mut TestAppContext) {
        let copies = Rc::new(Cell::new(0));
        let handle = cx.update(|cx| {
            let handle = TextSelectionHandle::new("gamma", cx);
            let copies = copies.clone();
            handle.copy_with(
                move |_| {
                    copies.set(copies.get() + 1);
                    "gamma".into()
                },
                cx,
            );
            handle.set_local_selection(true, cx);
            handle
        });
        let (_, cx) = cx.add_window_view(|_, _| CopyCallbackTestView { handle });
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        copies.set(0);

        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        assert_eq!(copies.get(), 0);
    }

    struct CursorHitboxTestView;

    impl Render for CursorHitboxTestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            canvas(
                |_, window, cx| {
                    for align in [TextAlign::Left, TextAlign::Center, TextAlign::Right] {
                        window.with_text_style(
                            Some(TextStyleRefinement {
                                text_align: Some(align),
                                ..Default::default()
                            }),
                            |window| {
                                let text = "short\n\nxy";
                                let mut element = SelectableText::new("cursor-probe", text);
                                let (id, ()) =
                                    element.styled_text.request_layout(None, None, window, cx);
                                window.compute_layout(
                                    id,
                                    size(
                                        AvailableSpace::Definite(px(240.)),
                                        AvailableSpace::MinContent,
                                    ),
                                    cx,
                                );
                                let bounds =
                                    Bounds::new(point(px(10.), px(20.)), size(px(240.), px(120.)));
                                let mut handle = TextSelectionHandle::new(text, cx);
                                let (_, rows) =
                                    element.prepaint(None, None, bounds, &mut handle, window, cx);
                                let line_height = element.styled_text.layout().line_height();
                                assert_eq!(rows.len(), 2, "a blank line must not receive IBeam");
                                assert!(rows.iter().all(|row| row.size.width > px(0.)
                                    && row.size.width < bounds.size.width));
                                assert_eq!(rows[1].top(), rows[0].top() + line_height * 2.);
                                assert!(!rows.iter().any(|row| row.contains(&point(
                                    bounds.center().x,
                                    bounds.bottom() - px(1.)
                                ))));
                                if align != TextAlign::Left {
                                    assert!(rows.iter().all(|row| row.left() > bounds.left()));
                                }
                                let mask = Bounds::new(
                                    point(rows[1].left() + px(1.), rows[1].top() + px(1.)),
                                    size(px(2.), line_height - px(2.)),
                                );
                                let (_, clipped) = window.with_content_mask(
                                    Some(gpui::ContentMask { bounds: mask }),
                                    |window| {
                                        element.prepaint(
                                            None,
                                            None,
                                            bounds,
                                            &mut handle,
                                            window,
                                            cx,
                                        )
                                    },
                                );
                                assert_eq!(clipped.len(), 1);
                                assert_eq!(clipped[0].bounds, mask);
                            },
                        );
                    }
                },
                |_, _, _, _| {},
            )
            .size_full()
        }
    }

    #[gpui::test]
    fn selectable_text_cursor_hitboxes_follow_real_rows_not_the_selection_container(
        cx: &mut TestAppContext,
    ) {
        cx.update(crate::init);
        let (_, cx) = cx.add_window_view(|_, _| CursorHitboxTestView);
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    struct LiveSelectionTestView {
        handle: Option<TextSelectionHandle>,
        renders: Rc<Cell<usize>>,
    }

    impl Render for LiveSelectionTestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            let text = "alpha beta gamma delta";
            let element = if let Some(handle) = &self.handle {
                SelectableText::with_handle("live", handle.clone(), text)
            } else {
                SelectableText::new("live", text)
            };
            div()
                .size_full()
                .child(TextSelectionLayer)
                .child(div().w(px(320.)).h(px(32.)).child(element))
        }
    }

    #[gpui::test]
    fn audit_paint_publishes_selection_without_resolving_window_copy(cx: &mut TestAppContext) {
        let copies = Rc::new(Cell::new(0));
        let (view, cx) = cx.add_window_view(|_, cx| {
            let handle = TextSelectionHandle::new("alpha beta gamma delta", cx);
            let calls = copies.clone();
            handle.copy_with(
                move |_| {
                    calls.set(calls.get() + 1);
                    "participant copy".to_string()
                },
                cx,
            );
            LiveSelectionTestView {
                handle: Some(handle),
                renders: Rc::new(Cell::new(0)),
            }
        });
        cx.update(|window, cx| {
            let _ = window.draw(cx);
            let handle = view.read(cx).handle.as_ref().unwrap().clone();
            handle.set_local_selection(true, cx);
        });
        for _ in 0..3 {
            view.update(cx, |_, cx| cx.notify());
            cx.update(|window, cx| {
                let _ = window.draw(cx);
            });
        }
        assert_eq!(copies.get(), 0, "painting must not request clipboard text");
        cx.update(|window, cx| {
            assert_eq!(TextSelection::selected_text(window, cx), "participant copy");
        });
        assert_eq!(
            copies.get(),
            1,
            "explicit copy still resolves its participant"
        );
    }

    #[gpui::test]
    fn drag_repaints_plain_text_before_mouse_release(cx: &mut TestAppContext) {
        for shared in [false, true] {
            let renders = Rc::new(Cell::new(0));
            let (_, cx) = cx.add_window_view(|_, cx| LiveSelectionTestView {
                handle: shared.then(|| TextSelectionHandle::new("alpha beta gamma delta", cx)),
                renders: renders.clone(),
            });
            cx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            cx.run_until_parked();
            cx.simulate_mouse_down(
                point(px(1.), px(12.)),
                MouseButton::Left,
                Modifiers::default(),
            );
            let before = renders.get();
            cx.simulate_mouse_move(
                point(px(70.), px(12.)),
                Some(MouseButton::Left),
                Modifiers::default(),
            );
            assert!(
                renders.get() > before,
                "drag must invalidate the rendered text"
            );
            let selection = cx.update(TextSelection::selected_text);
            assert!(!selection.is_empty());
            assert_ne!(selection, "alpha beta gamma delta");
            cx.simulate_mouse_up(
                point(px(70.), px(12.)),
                MouseButton::Left,
                Modifiers::default(),
            );
            assert_eq!(cx.update(TextSelection::selected_text), selection);
        }
    }

    #[test]
    fn wrapped_selection_paints_full_width_middle_lines() {
        let bounds = Bounds::new(point(px(10.), px(20.)), size(px(100.), px(100.)));
        let quads = super::selection_quad_bounds(
            point(px(40.), px(20.)),
            point(px(30.), px(80.)),
            bounds,
            px(20.),
        );

        assert_eq!(
            quads,
            vec![
                Bounds::from_corners(point(px(40.), px(20.)), point(px(110.), px(40.))),
                Bounds::from_corners(point(px(10.), px(40.)), point(px(110.), px(80.))),
                Bounds::from_corners(point(px(10.), px(80.)), point(px(30.), px(100.))),
            ]
        );
    }

    /// A selectable line, and under it a control that acts on the selection,
    /// drawn by a view of its own: cached when `cached`.
    struct ControlTestView {
        control: gpui::Entity<ControlView>,
        cached: bool,
    }

    struct ControlView {
        renders: Rc<Cell<usize>>,
    }

    impl Render for ControlView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            use crate::ElementExt as _;
            self.renders.set(self.renders.get() + 1);
            div().w(px(60.)).h(px(20.)).keep_text_selection("control")
        }
    }

    impl Render for ControlTestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let control = gpui::AnyView::from(self.control.clone());
            let control = if self.cached {
                control
                    .cached(gpui::StyleRefinement::default().w(px(60.)).h(px(20.)))
                    .into_any_element()
            } else {
                control.into_any_element()
            };
            div()
                .size_full()
                .child(TextSelectionLayer)
                .child(
                    div()
                        .w(px(240.))
                        .h(px(32.))
                        .child(SelectableText::new("local", "alpha beta")),
                )
                .child(control)
        }
    }

    fn press(position: gpui::Point<gpui::Pixels>, cx: &mut gpui::VisualTestContext) {
        cx.simulate_mouse_down(position, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
    }

    fn select_line(cx: &mut gpui::VisualTestContext) {
        cx.simulate_mouse_down(
            point(px(1.), px(12.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        cx.simulate_mouse_move(
            point(px(220.), px(12.)),
            Some(MouseButton::Left),
            Modifiers::default(),
        );
        cx.simulate_mouse_up(
            point(px(220.), px(12.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        cx.update(|window, cx| {
            let _ = window.draw(cx);
            assert_eq!(TextSelection::selected_text(window, cx), "alpha beta");
        });
    }

    fn selected(cx: &mut gpui::VisualTestContext) -> String {
        cx.update(|window, cx| {
            let _ = window.draw(cx);
            TextSelection::selected_text(window, cx)
        })
    }

    #[gpui::test]
    fn a_press_on_an_element_marked_keep_text_selection_keeps_it(cx: &mut TestAppContext) {
        for cached in [false, true] {
            let renders = Rc::new(Cell::new(0));
            let (view, cx) = cx.add_window_view(|_, cx| ControlTestView {
                control: cx.new(|_| ControlView {
                    renders: renders.clone(),
                }),
                cached,
            });
            cx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            select_line(cx);
            // drawn again: a cached control is replayed, not drawn
            let drawn = renders.get();
            view.update(cx, |_, cx| cx.notify());
            assert_eq!(selected(cx), "alpha beta");
            assert_eq!(renders.get() == drawn, cached);

            press(point(px(30.), px(42.)), cx);
            assert_eq!(selected(cx), "alpha beta", "cached: {cached}");
            // beside the control, the press clears it as before
            press(point(px(120.), px(42.)), cx);
            assert_eq!(selected(cx), "", "cached: {cached}");
        }
    }
}
