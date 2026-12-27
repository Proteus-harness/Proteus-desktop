//! Project Ghostty's visible viewport into the existing GPUI run contract.
use crate::screen::{Base, Run, Screen, Style, push_cell, trim};
use anyhow::Result;
use ghostty_vt::Terminal;
use ghostty_vt::render::{CellIterator, Dirty, RenderState, RowIteration, RowIterator};
use ghostty_vt::screen::CellWide;
use ghostty_vt::style::{RgbColor, Underline};
use std::sync::Arc;

pub(super) struct Frames {
    render: RenderState,
    rows: RowIterator,
    cells: CellIterator,
    previous: Option<(Colors, Screen)>,
}

#[derive(PartialEq, Eq)]
struct Colors {
    base: Base,
    foreground: [u8; 3],
    background: [u8; 3],
}

impl Frames {
    pub(super) fn new() -> Result<Self> {
        Ok(Self {
            render: RenderState::new()?,
            rows: RowIterator::new()?,
            cells: CellIterator::new()?,
            previous: None,
        })
    }

    pub(super) fn snapshot(&mut self, vt: &Terminal, base: Base) -> Result<Screen> {
        let frame = self.render.update(vt)?;
        let foreground = vt.fg_color()?.map(rgb).unwrap_or(base.foreground);
        let background = vt.bg_color()?.map(rgb).unwrap_or(base.background);
        let colors = Colors {
            base,
            foreground,
            background,
        };
        let columns = frame.cols()? as usize;
        let height = frame.rows()? as usize;
        let scroll = vt.scrollbar()?;
        let history = scroll.total.saturating_sub(scroll.len) as usize;
        let scrolled = scroll
            .total
            .saturating_sub(scroll.offset)
            .saturating_sub(scroll.len) as usize;
        let dirty = frame.dirty()?;
        // Ghostty invalidates globally on a palette change or a different
        // viewport pin. Fall back on our own host-side geometry/colors too.
        let reusable = self.previous.as_ref().filter(|(before, screen)| {
            dirty != Dirty::Full
                && *before == colors
                && screen.columns == columns
                && screen.rows.len() == height
                && screen.history == history
                && screen.scrolled == scrolled
        });
        let mut glyph = String::new();
        let rows = match reusable {
            Some((_, screen)) if dirty == Dirty::Clean => Arc::clone(&screen.rows),
            Some((_, screen)) => {
                // Ghostty can flag a cursor's old row even when its runs did
                // not change. Keep the list shared until a projection differs.
                let mut output = Arc::clone(&screen.rows);
                let mut rows = self.rows.update(&frame)?;
                let empty = Arc::default();
                while let Some((y, row)) = rows.next_dirty() {
                    let y = usize::from(y);
                    let Some(previous) = screen.rows.get(y) else {
                        break;
                    };
                    let next = project(row, &mut self.cells, &mut glyph, &colors, &empty)?;
                    if *previous != next {
                        Arc::make_mut(&mut output)[y] = next;
                    }
                }
                output
            }
            None => {
                let empty = Arc::default();
                let mut output = Vec::with_capacity(height);
                let mut rows = self.rows.update(&frame)?;
                while output.len() < height {
                    let Some(row) = rows.next() else { break };
                    output.push(project(row, &mut self.cells, &mut glyph, &colors, &empty)?);
                }
                output.resize(height, empty);
                output.into()
            }
        };
        let cursor = if frame.cursor_visible()? {
            frame
                .cursor_viewport()?
                .map(|p| (p.y as usize, p.x as usize))
        } else {
            None
        };
        frame.clean()?;
        let screen = Screen {
            columns,
            rows,
            cursor,
            history,
            scrolled,
        };
        self.previous = Some((colors, screen.clone()));
        Ok(screen)
    }
}

fn project(
    row: &RowIteration<'_>,
    cells: &mut CellIterator,
    text: &mut String,
    colors: &Colors,
    empty: &Arc<Vec<Run>>,
) -> Result<Arc<Vec<Run>>> {
    let Colors {
        base,
        foreground,
        background,
    } = *colors;
    let mut out = Vec::new();
    let plain = Style {
        foreground,
        background: None,
        bold: false,
        italic: false,
        underline: false,
        strike: false,
    };
    // Ghostty's row flag can conservatively mark a plain row as styled.
    // On an unstyled row, the foreground and text attributes are default.
    // Background-only erase cells are not styled: still resolve their
    // palette or RGB just as on a styled row.
    let styled = row.raw_row()?.is_styled()?;
    let mut iter = cells.update(row)?;
    let mut x = 0usize;
    while let Some(cell) = iter.next() {
        let wide = cell.raw_cell()?.wide()?;
        if matches!(wide, CellWide::SpacerTail | CellWide::SpacerHead) {
            x += 1;
            continue;
        }
        let width = if wide == CellWide::Wide { 2 } else { 1 };
        let mut background = cell
            .bg_color()?
            .map(rgb)
            .or_else(|| (background != base.background).then_some(background));
        let (style, invisible) = if styled {
            let raw = cell.style()?;
            let mut foreground = cell.fg_color()?.map(rgb).unwrap_or(foreground);
            if raw.faint {
                foreground = foreground.map(|n| (n as f32 * 0.66) as u8);
            }
            if raw.inverse {
                let bg = background.unwrap_or(base.background);
                background = Some(foreground);
                foreground = bg;
            }
            let style = Style {
                foreground,
                background,
                bold: raw.bold,
                italic: raw.italic,
                underline: raw.underline != Underline::None,
                strike: raw.strikethrough,
            };
            (style, raw.invisible)
        } else {
            (
                Style {
                    background,
                    ..plain
                },
                false,
            )
        };
        text.clear();
        cell.graphemes_utf8(text)?;
        if text.is_empty() || invisible {
            text.clear();
            text.extend(std::iter::repeat_n(' ', width));
        }
        push_cell(&mut out, x, width, style, text.len(), |dst| {
            dst.push_str(text)
        });
        x += 1; // The following wide spacer occupies the second column.
    }
    trim(&mut out);
    Ok(if out.is_empty() {
        Arc::clone(empty)
    } else {
        Arc::new(out)
    })
}

fn rgb(v: RgbColor) -> [u8; 3] {
    [v.r, v.g, v.b]
}

#[cfg(test)]
mod tests {
    use super::*;
    use ghostty_vt::terminal::Options;

    #[test]
    fn an_unstyled_erase_row_still_paints_its_palette_background() {
        let mut vt = Terminal::new(Options {
            cols: 22,
            rows: 2,
            max_scrollback: 0,
        })
        .unwrap();
        vt.vt_write(b"\x1b[2;8H\x1b[41m\x1b[1K\x1b[0m");

        let base = Base::DEFAULT;
        let view = Frames::new().unwrap().snapshot(&vt, base).unwrap();
        let [colored] = view.rows[1].as_slice() else {
            panic!("an erased colored row should keep its painted blank run");
        };
        assert_eq!((colored.column, colored.width), (0, 8));
        assert_eq!(&colored.text, "        ");
        assert_eq!(colored.style.background, Some(base.ansi[1]));
        assert_eq!(colored.style.foreground, base.foreground);
    }
}
