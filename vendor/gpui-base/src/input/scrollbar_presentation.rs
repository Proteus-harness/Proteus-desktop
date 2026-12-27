//! Presentation hook for an editor's existing viewport, without a second scroll system.
use crate::{ScrollbarAxis, ScrollbarHandle, ScrollbarPlacement};
use gpui::{AnyElement, App, Bounds, Pixels, Point, ScrollHandle, Size, Window};
use std::rc::Rc;

/// Current-frame editor geometry and its retained scroll offset.
/// The editor applies caret scrolling before invoking the presentation callback.
/// The [`ScrollbarHandle`] geometry includes padding and the scrollbar's trailing
/// presentation margin. Use [`Self::horizontal_scroll_range`] for the text's
/// actual horizontal endpoint rather than deriving it from the track size.
#[derive(Clone)]
pub struct EditorScrollbarContext {
    pub(crate) handle: ScrollHandle,
    pub(crate) viewport: Bounds<Pixels>,
    pub(crate) scroll_viewport: Size<Pixels>,
    pub(crate) content: Size<Pixels>,
    pub(crate) horizontal_scroll_range: Pixels,
    pub(crate) content_height_f64: f64,
    pub(crate) scroll_y_f64: f64,
    pub(crate) axis: ScrollbarAxis,
    pub(crate) placement: ScrollbarPlacement,
}

impl EditorScrollbarContext {
    pub fn axis(&self) -> ScrollbarAxis {
        self.axis
    }

    /// The distance from offset zero to the editor's actual horizontal endpoint.
    ///
    /// Uses the same clamp as wheel and caret scrolling, including alignment's
    /// caret clearance. Unlike the scrollbar track's content extent, this does
    /// not include an extra trailing presentation margin. The current offset
    /// reaches the right endpoint at `-self.horizontal_scroll_range()`.
    pub fn horizontal_scroll_range(&self) -> Pixels {
        self.horizontal_scroll_range
    }

    /// Where the editor places its scrollbars, as set with
    /// `scrollbar_placement`, for a supplied scrollbar to follow.
    pub fn placement(&self) -> ScrollbarPlacement {
        self.placement
    }

    /// Authoritative vertical content height in `f64` pixels (including padding
    /// when combined via `scroll_viewport_size`).
    pub fn content_height_f64(&self) -> f64 {
        self.content_height_f64
    }

    /// Authoritative vertical scroll offset in `f64` pixels (`<= 0.0`).
    pub fn scroll_y_f64(&self) -> f64 {
        self.scroll_y_f64
    }

    /// The editor's viewport without padding, for consumers that need its
    /// text layout size. Scrollbars should use [`ScrollbarHandle::content_size`]
    /// and [`ScrollbarHandle::viewport_bounds`] to calculate the scroll range;
    /// both include the padding around this viewport.
    pub fn scroll_viewport_size(&self) -> Size<Pixels> {
        self.scroll_viewport
    }
}

impl ScrollbarHandle for EditorScrollbarContext {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.viewport
    }
    fn content_size(&self) -> Size<Pixels> {
        self.content + (self.viewport.size - self.scroll_viewport)
    }
    fn offset(&self) -> Point<Pixels> {
        self.handle.offset()
    }
    fn set_offset(&self, offset: Point<Pixels>) {
        self.handle.set_offset(offset);
    }
}

/// Supply a scrollbar from the consuming UI library. None retains Base's default.
pub type EditorScrollbarRenderer =
    Rc<dyn Fn(EditorScrollbarContext, &mut Window, &mut App) -> AnyElement>;
