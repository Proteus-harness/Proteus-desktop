// Адаптировано из Zed: crates/editor/src/element.rs (visible rows, render_spacer_block)
//! A naturally tall block that lays out and paints only rows intersecting
//! the current content mask. Unlike a nested scrolling list it also stays
//! virtualized inside a disclosure during its height animation.

use crate::diff::File;
use crate::ui::prefs;
use gpui_kit::*;
use std::sync::Arc;

pub(super) fn gutter_width(window: &Window) -> Pixels {
    prefs::scaled(112.).to_pixels(window.rem_size())
}

pub(super) struct Lines {
    file: Arc<File>,
    syntax: super::syntax::Cached,
    code_width: Pixels,
}

impl Lines {
    pub fn new(
        file: Arc<File>,
        syntax: super::syntax::Cached,
        code_width: Pixels,
        _: &App,
    ) -> Self {
        Self {
            file,
            syntax,
            code_width,
        }
    }
}

impl Element for Lines {
    type RequestLayoutState = ();
    type PrepaintState = Vec<AnyElement>;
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
        let width = self.code_width + gutter_width(window);
        let count = self.file.lines.len();
        let height = prefs::scaled(super::LINE).to_pixels(window.rem_size()) * count as f32;
        let mut style = Style::default();
        style.min_size.width = width.into();
        style.size.height = height.into();
        (
            window.request_measured_layout(style, move |known, available, _, _| {
                let room = known.width.unwrap_or(match available.width {
                    AvailableSpace::Definite(room) => room,
                    _ => width,
                });
                size(room.max(width), height)
            }),
            (),
        )
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<AnyElement> {
        let mask = window.content_mask().bounds.intersect(&bounds);
        // A very tall file is one virtual list row, even in a chat tool.
        // Its recording is sparse: translating it cannot expose new lines.
        // Include wholly clipped overdraw rows so they paint on entry.
        if mask.top() > bounds.top() || mask.bottom() < bounds.bottom() {
            window.mark_list_row_partial();
        }
        if mask.size.height <= px(0.) {
            return Vec::new();
        }
        let height = prefs::scaled(super::LINE).to_pixels(window.rem_size());
        let count = self.file.lines.len();
        let start = ((mask.top() - bounds.top()) / height).floor().max(0.) as usize;
        let end = (((mask.bottom() - bounds.top()) / height).ceil() as usize).min(count);
        let mut visible = Vec::with_capacity(end.saturating_sub(start));
        if start >= end {
            return visible;
        }
        let syntax = self.syntax.visible(&self.file, window.current_view(), cx);
        for index in start..end {
            let mut row = super::row::row(&self.file, syntax, index, cx).into_any_element();
            row.layout_as_root(
                size(
                    AvailableSpace::Definite(bounds.size.width),
                    AvailableSpace::Definite(height),
                ),
                window,
                cx,
            );
            row.prepaint_at(
                bounds.origin + point(px(0.), height * index as f32),
                window,
                cx,
            );
            visible.push(row);
        }
        visible
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        rows: &mut Vec<AnyElement>,
        window: &mut Window,
        cx: &mut App,
    ) {
        for row in rows {
            row.paint(window, cx);
        }
    }
}
