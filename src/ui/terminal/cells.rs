//! Cell geometry, colors, runs and cursor for the terminal.
use crate::terminal::{Grid, Run, Screen};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::{cell::Cell, rc::Rc};
pub(in crate::ui) const PADDING: f32 = 8.;
const LINE_HEIGHT: f32 = 1.3;
pub(super) fn color([r, g, b]: [u8; 3]) -> Hsla {
    rgb(u32::from_be_bytes([0, r, g, b])).into()
}

pub(in crate::ui) fn cell_size(font: &Font, size: Pixels, window: &Window) -> Size<Pixels> {
    let system = window.text_system();
    let width = system
        .advance(system.resolve_font(font), size, 'm')
        .map(|advance| advance.width)
        .unwrap_or(size * 0.6);
    Size {
        width,
        height: (size * LINE_HEIGHT).round(),
    }
}

/// Measure the padded cell area for the next resize.
pub(in crate::ui) fn viewport(
    area: Rc<Cell<Option<Size<Pixels>>>>,
    cell: Size<Pixels>,
    changed: impl FnOnce(&mut Window, &mut App) + 'static,
) -> (Option<Grid>, impl IntoElement) {
    let grid = area.get().map(|size| {
        let columns = ((size.width.as_f32() - 2. * PADDING) / cell.width.as_f32()).floor();
        let rows = ((size.height.as_f32() - 2. * PADDING) / cell.height.as_f32()).floor();
        Grid::new(columns.max(0.) as usize, rows.max(0.) as usize)
    });
    let probe = canvas(
        move |bounds, window, cx| {
            if area.replace(Some(bounds.size)) != Some(bounds.size) {
                changed(window, cx);
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full();
    (grid, probe)
}

pub(in crate::ui) fn wheel_lines(
    rest: &mut f32,
    event: &ScrollEvent,
    line: Pixels,
    rows: usize,
) -> Option<i32> {
    *rest += match event.delta {
        ScrollDelta::Pages(pages) => pages.y * rows as f32,
        _ => event.delta.pixel_delta(line).y.as_f32() / line.as_f32(),
    };
    let lines = rest.trunc();
    (lines != 0.).then(|| {
        *rest -= lines;
        lines as i32
    })
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn fractional_page_steps_use_the_visible_grid_and_keep_the_remainder() {
    let mut rest = 0.;
    let page = ScrollEvent {
        delta: ScrollDelta::Pages(point(0., -0.5)),
        ..Default::default()
    };
    assert_eq!(wheel_lines(&mut rest, &page, px(18.), 25), Some(-12));
    assert_eq!(wheel_lines(&mut rest, &page, px(18.), 25), Some(-13));
    assert_eq!(rest, 0.);
}

fn render_run(run: &Run, cell: Size<Pixels>) -> Div {
    let style = &run.style;
    div()
        .absolute()
        .top_0()
        .left(cell.width * run.column as f32)
        .h(cell.height)
        .when_some(style.background, |this, background| {
            this.w(cell.width * run.width as f32).bg(color(background))
        })
        .whitespace_nowrap()
        .text_color(color(style.foreground))
        .when(style.bold, |this| this.font_weight(FontWeight::BOLD))
        .when(style.italic, |this| this.italic())
        .when(style.underline, |this| this.underline())
        .when(style.strike, |this| this.line_through())
        // String's GPUI element is a SharedString already. Borrow the immutable
        // run until that conversion instead of allocating an intermediate clone.
        .child(SharedString::from(run.text.as_str()))
}

pub(in crate::ui) fn screen(
    screen: &Screen,
    cell: Size<Pixels>,
    foreground: Hsla,
    focused: bool,
    cursor: Option<(usize, usize)>,
) -> Div {
    let rows = screen
        .rows
        .iter()
        .enumerate()
        // An empty row neither paints nor affects layout; later rows and the
        // cursor still use their original coordinates.
        .filter(|(_, runs)| !runs.is_empty())
        .map(|(index, runs)| {
            div()
                .absolute()
                .top(px(PADDING) + cell.height * index as f32)
                .left(px(PADDING))
                .right(px(PADDING))
                .h(cell.height)
                .children(runs.iter().map(|run| render_run(run, cell)))
        });
    div()
        .absolute()
        .size_full()
        .children(rows)
        .children(self::cursor(cursor, cell, foreground, focused))
}

pub(super) fn cursor(
    cursor: Option<(usize, usize)>,
    cell: Size<Pixels>,
    foreground: Hsla,
    focused: bool,
) -> Option<Div> {
    cursor.map(|(row, column)| {
        div()
            .absolute()
            .top(px(PADDING) + cell.height * row as f32)
            .left(px(PADDING) + cell.width * column as f32)
            .w(cell.width)
            .h(cell.height)
            .map(|this| {
                if focused {
                    this.bg(foreground.opacity(0.55))
                } else {
                    this.border_1().border_color(foreground.opacity(0.6))
                }
            })
    })
}
