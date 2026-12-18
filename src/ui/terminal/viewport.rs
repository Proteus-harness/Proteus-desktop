//! The VT owns scrollback. Keep only the visible page here, including when
//! output continues to arrive while the user is selecting that page.
use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui_kit::base::{SelectableText, TextSelection, TextSelectionHandle};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarHandle, ScrollbarMode};
use gpui_kit::*;

use super::cells::{PADDING, color};
use crate::terminal::{Display, Screen};
use crate::ui::{kit::SelectionCopyMenu as _, wheel::middle};

pub(super) struct Viewport {
    selection: TextSelectionHandle,
    shown: Option<Arc<Screen>>,
    remainder: Rc<Cell<f32>>,
}

/// The scrollbar counts pixels down from the top, both VT engines count
/// lines up from the bottom. Only the VT worker can change the real offset.
#[derive(Clone)]
struct Track {
    display: Rc<Display>,
    viewport: Size<Pixels>,
    history: usize,
    scrolled: usize,
    line: Pixels,
}

fn from_top(y: Pixels, line: Pixels, history: usize) -> usize {
    history.saturating_sub(((-y).as_f32() / line.as_f32()).round() as usize)
}

impl ScrollbarHandle for Track {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        Bounds::new(Point::default(), self.viewport)
    }
    fn content_size(&self) -> Size<Pixels> {
        size(
            self.viewport.width,
            self.viewport.height + self.line * self.history as f32,
        )
    }
    fn offset(&self) -> Point<Pixels> {
        point(
            px(0.),
            -self.line * self.history.saturating_sub(self.scrolled) as f32,
        )
    }
    fn set_offset(&self, offset: Point<Pixels>) {
        self.display
            .scroll_to(from_top(offset.y, self.line, self.history));
    }
}

fn slide(display: &Display, rest: &Cell<f32>, lines: f32) {
    let total = rest.get() + lines;
    rest.set(total.fract());
    if total.abs() >= 1. {
        display.scroll(total as i32);
    }
}

impl Viewport {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            selection: TextSelectionHandle::new("", cx),
            shown: None,
            remainder: Rc::default(),
        }
    }

    pub(super) fn selected(&self, cx: &App) -> bool {
        self.selection.snapshot(cx).is_some()
    }

    pub(super) fn current(&mut self, live: Arc<Screen>, cx: &App) -> Arc<Screen> {
        if self.selected(cx)
            && let Some(previous) = &self.shown
        {
            return previous.clone();
        }
        self.shown = Some(live.clone());
        live
    }

    pub(super) fn wheel(
        &self,
        event: &ScrollEvent,
        line: Pixels,
        display: &Display,
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.selected(cx) {
            TextSelection::clear(window, cx);
        }
        slide(
            display,
            &self.remainder,
            event.delta.pixel_delta(line).y.as_f32() / line.as_f32(),
        );
    }

    pub(super) fn render(
        &self,
        body: Stateful<Div>,
        display: &Rc<Display>,
        screen: &Screen,
        cell: Size<Pixels>,
        foreground: Hsla,
        running: bool,
        focused: bool,
    ) -> AnyElement {
        let track = Track {
            display: display.clone(),
            history: screen.history,
            scrolled: screen.scrolled,
            viewport: size(
                cell.width * screen.columns as f32,
                cell.height * screen.rows.len() as f32,
            ),
            line: cell.height,
        };
        let (text, styles) = page(screen);
        let select = SelectableText::with_handle("terminal-page", self.selection.clone(), text)
            .without_synthetic_auto_scroll()
            .with_highlights(styles);
        let cursor = if running { screen.cursor } else { None };
        let page = div()
            .absolute()
            .top(px(PADDING))
            .left(px(PADDING))
            .whitespace_nowrap()
            .text_color(foreground)
            .child(select)
            .selection_copy_menu();
        let selection = self.selection.clone();
        let body = body
            .on_mouse_down(MouseButton::Middle, move |_, window, cx| {
                if selection.snapshot(cx).is_some() {
                    TextSelection::clear(window, cx);
                }
            })
            .child(page)
            .children(super::cells::cursor(cursor, cell, foreground, focused))
            .child(
                Scrollbar::vertical(&track)
                    .id("terminal-scrollbar")
                    .viewport_from_layout()
                    .scroll_viewport_from_handle()
                    .mode(ScrollbarMode::Always),
            );
        let display = display.clone();
        let rest = self.remainder.clone();
        middle::area(
            "agent-terminal-scroll",
            body,
            middle::Target::Terminal(Rc::new(move |distance| {
                slide(&display, &rest, -distance.as_f32() / cell.height.as_f32());
            })),
        )
        .into_any_element()
    }
}

/// One selectable document, not a series of independent ANSI fragments.
/// Missing cells are spaces; wide glyphs occupy columns, not UTF-8 bytes.
fn page(screen: &Screen) -> (String, Vec<(std::ops::Range<usize>, HighlightStyle)>) {
    let mut text = String::new();
    let mut spans = Vec::new();
    for (index, row) in screen.rows.iter().enumerate() {
        if index > 0 {
            text.push('\n');
        }
        let mut column = 0;
        for run in row {
            text.extend(std::iter::repeat_n(' ', run.column.saturating_sub(column)));
            let start = text.len();
            text.push_str(&run.text);
            column = run.column + run.width;
            let s = run.style;
            spans.push((
                start..text.len(),
                HighlightStyle {
                    color: Some(color(s.foreground)),
                    background_color: s.background.map(color),
                    font_weight: s.bold.then_some(FontWeight::BOLD),
                    font_style: s.italic.then_some(FontStyle::Italic),
                    underline: s.underline.then(|| UnderlineStyle {
                        thickness: px(1.),
                        ..Default::default()
                    }),
                    strikethrough: s.strike.then(|| StrikethroughStyle {
                        thickness: px(1.),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ));
        }
    }
    (text, spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn thumb_clamps_at_both_ends_and_rounds_to_nearest_row() {
        for (y, n) in [(16., 10), (0., 10), (-81., 5), (-160., 0), (-900., 0)] {
            assert_eq!(from_top(px(y), px(16.), 10), n);
        }
        assert_eq!(from_top(px(-81.), px(16.), 0), 0);
    }
}
