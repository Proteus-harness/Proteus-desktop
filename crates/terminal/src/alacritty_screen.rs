//! Immutable snapshot of the visible terminal screen with resolved colors.

use std::sync::Arc;

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::Line;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::{Term, TermDamage, point_to_viewport};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};

use super::screen::{Base, Run, Screen, Style, push_cell, trim};

/// One cache belongs to one terminal. The VT damage receipt and the cached
/// immutable rows are committed together, while the caller owns the term.
#[derive(Default)]
pub(super) struct Frames {
    previous: Option<(Base, Screen)>,
    dirty: Vec<usize>,
}

impl Frames {
    pub(super) fn snapshot<T>(&mut self, term: &mut Term<T>, base: Base) -> Screen
    where
        T: alacritty_terminal::event::EventListener,
    {
        let reusable = self.previous.as_ref().filter(|(before, screen)| {
            *before == base
                && screen.columns == term.columns()
                && screen.rows.len() == term.screen_lines()
                && screen.scrolled == term.grid().display_offset()
                && screen.history == term.history_size()
        });
        self.dirty.clear();
        let full = match term.damage() {
            TermDamage::Full => true,
            TermDamage::Partial(rows) => {
                if let Some((_, screen)) = reusable {
                    for row in rows {
                        // Term::write_at_cursor can clear a leading wide
                        // spacer on the preceding row when overwriting a
                        // wide cell at columns 0–1. Its damage marks only
                        // the current row, so include that neighbour.
                        if let Some(before) = row.line.checked_sub(1)
                            && self.dirty.last() != Some(&before)
                        {
                            self.dirty.push(before);
                        }
                        if self.dirty.last() != Some(&row.line) {
                            self.dirty.push(row.line);
                        }
                    }
                    // While scrolled back, the iterator omits hidden live
                    // rows. The first hidden row can clear a visible wide
                    // spacer at the bottom boundary.
                    if screen.scrolled > 0
                        && let Some(last) = screen.rows.len().checked_sub(1)
                        && self.dirty.last() != Some(&last)
                    {
                        self.dirty.push(last);
                    }
                }
                false
            }
        };
        // Reproject a whole dirty row: a wide or combining glyph and offsets
        // can cross the damaged column range. Cursor geometry is always fresh.
        let previous = reusable
            .filter(|(_, screen)| !full && self.dirty.iter().all(|&row| row < screen.rows.len()));
        let screen = snapshot_rows(
            term,
            base,
            previous.map(|(_, screen)| (screen, self.dirty.as_slice())),
        );
        term.reset_damage();
        self.previous = Some((base, screen.clone()));
        screen
    }
}

#[cfg(test)]
pub(super) fn snapshot<T>(term: &Term<T>, base: Base) -> Screen
where
    T: alacritty_terminal::event::EventListener,
{
    snapshot_rows(term, base, None)
}

fn snapshot_rows<T>(term: &Term<T>, base: Base, previous: Option<(&Screen, &[usize])>) -> Screen
where
    T: alacritty_terminal::event::EventListener,
{
    let content = term.renderable_content();
    let columns = term.columns();
    let empty = Arc::default();
    let grid = term.grid();
    let padding = Cell::default();
    let plain = style(padding.fg, padding.bg, padding.flags, content.colors, &base);
    let trim_padding = plain.background.is_none();
    let mut previous_style = None;
    let mut project = |line: usize| {
        let cells = &grid[Line(line as i32 - content.display_offset as i32)];
        // The ordinary blank suffix paints nothing. Do not build its text
        // or run allocations just to throw them away in trim. Leave all
        // unusual cells (styles, wide spacers, combining text) to the
        // existing projection and final semantic trim.
        let end = if trim_padding {
            cells
                .into_iter()
                .rposition(|cell| cell != &padding)
                .map_or(0, |i| i + 1)
        } else {
            columns
        };
        let mut row = Vec::<Run>::new();
        for (column, cell) in cells.into_iter().take(end).enumerate() {
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let style = if cell.fg == padding.fg && cell.bg == padding.bg && cell.flags.is_empty() {
                plain
            } else {
                let key = (cell.fg, cell.bg, cell.flags);
                match previous_style {
                    Some((previous, resolved)) if previous == key => resolved,
                    _ => {
                        let resolved = style(cell.fg, cell.bg, cell.flags, content.colors, &base);
                        previous_style = Some((key, resolved));
                        resolved
                    }
                }
            };
            let width = if cell.flags.contains(Flags::WIDE_CHAR) {
                2
            } else {
                1
            };
            let append_cell = |text: &mut String| {
                if cell.flags.contains(Flags::HIDDEN) {
                    // A concealed wide glyph still occupies two columns.
                    // Match the run's grid geometry and trailing-blank trim.
                    text.push_str(if width == 2 { "  " } else { " " });
                } else {
                    text.push(cell.c);
                    // Combining marks are part of the same glyph and
                    // must disappear with its concealed base.
                    if let Some(extra) = cell.zerowidth() {
                        text.extend(extra);
                    }
                }
            };
            push_cell(&mut row, column, width, style, 0, append_cell);
        }
        trim(&mut row);
        if row.is_empty() {
            Arc::clone(&empty)
        } else {
            Arc::new(row)
        }
    };

    let rows: Arc<[_]> = if let Some((previous, dirty)) = previous {
        let mut rows = Arc::clone(&previous.rows);
        for &line in dirty {
            let next = project(line);
            // Cursor damage is conservative. Leave the previous row and
            // outer list shared when its actual paint data did not change.
            if rows[line] != next {
                Arc::make_mut(&mut rows)[line] = next;
            }
        }
        rows
    } else {
        (0..term.screen_lines())
            .map(project)
            .collect::<Vec<_>>()
            .into()
    };
    let cursor = (content.cursor.shape != CursorShape::Hidden)
        .then(|| point_to_viewport(content.display_offset, content.cursor.point))
        .flatten()
        // Alacritty's conversion rejects points above the viewport, but a
        // live cursor may also sit below the last painted scrollback row.
        .filter(|point| point.line < rows.len() && point.column.0 < columns)
        .map(|point| (point.line, point.column.0));
    Screen {
        columns,
        rows,
        cursor,
        scrolled: content.display_offset,
        history: term.history_size(),
    }
}

fn style(fg: Color, bg: Color, flags: Flags, colors: &Colors, base: &Base) -> Style {
    let mut foreground = resolve(fg, colors, base);
    let mut background = match bg {
        // Keep the host-painted background unless OSC 11 changed it.
        // This also makes inverse cells use the configured background as ink.
        Color::Named(NamedColor::Background) => colors[NamedColor::Background]
            .map(rgb_array)
            .filter(|rgb| *rgb != base.background),
        color => Some(resolve(color, colors, base)),
    };
    if flags.contains(Flags::DIM) {
        foreground = dim(foreground);
    }
    if flags.contains(Flags::INVERSE) {
        let back = background.unwrap_or(base.background);
        background = Some(foreground);
        foreground = back;
    }
    Style {
        foreground,
        background,
        bold: flags.contains(Flags::BOLD),
        italic: flags.contains(Flags::ITALIC),
        underline: flags.intersects(Flags::ALL_UNDERLINES),
        strike: flags.contains(Flags::STRIKEOUT),
    }
}

fn resolve(color: Color, colors: &Colors, base: &Base) -> [u8; 3] {
    match color {
        Color::Spec(rgb) => rgb_array(rgb),
        Color::Indexed(index) => colors[index as usize]
            .map(rgb_array)
            .unwrap_or_else(|| base.indexed(index)),
        Color::Named(name) => {
            if let Some(rgb) = colors[name] {
                return rgb_array(rgb);
            }
            match name {
                NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::Cursor => {
                    base.foreground
                }
                NamedColor::DimForeground => dim(base.foreground),
                NamedColor::Background => base.background,
                other => {
                    let value = other as usize;
                    if value < 16 {
                        base.ansi[value]
                    } else {
                        // Dim variants follow the 16 base colors in order.
                        let dimmed = value - NamedColor::DimBlack as usize;
                        dim(base.ansi[dimmed.min(7)])
                    }
                }
            }
        }
    }
}

fn rgb_array(rgb: Rgb) -> [u8; 3] {
    [rgb.r, rgb.g, rgb.b]
}

fn dim([r, g, b]: [u8; 3]) -> [u8; 3] {
    let scale = |value: u8| (value as f32 * 0.66) as u8;
    [scale(r), scale(g), scale(b)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_covers_cube_and_grays() {
        assert_eq!(Base::DEFAULT.indexed(16), [0, 0, 0]);
        assert_eq!(Base::DEFAULT.indexed(231), [255, 255, 255]);
        assert_eq!(Base::DEFAULT.indexed(232), [8, 8, 8]);
        assert_eq!(Base::DEFAULT.indexed(255), [238, 238, 238]);
    }

    #[test]
    fn inverse_swaps_default_colors() {
        let base = Base {
            foreground: [1, 1, 1],
            background: [9, 9, 9],
            ..Base::DEFAULT
        };
        let style = style(
            Color::Named(NamedColor::Foreground),
            Color::Named(NamedColor::Background),
            Flags::INVERSE,
            &Colors::default(),
            &base,
        );
        assert_eq!(style.foreground, [9, 9, 9]);
        assert_eq!(style.background, Some([1, 1, 1]));
    }

    #[test]
    fn damage_frames_reuse_rows_and_preserve_cross_row_wide_spacers() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::grid::Scroll;
        use alacritty_terminal::vte::ansi::Processor;

        let base = Base::DEFAULT;
        let mut term = Term::new(Default::default(), &crate::Grid::new(4, 4), VoidListener);
        let mut parser: Processor = Processor::new();
        let mut frames = Frames::default();
        parser.advance(&mut term, "abc\x1b[41m界\x1b[0m".as_bytes());
        let before = frames.snapshot(&mut term, base);
        assert_eq!(before, snapshot(&term, base));
        let same = frames.snapshot(&mut term, base);
        assert!(Arc::ptr_eq(&before.rows, &same.rows));

        // Overwriting the wide glyph also clears the leading spacer on
        // the preceding row, even though damage reports the write row.
        parser.advance(&mut term, b"\x1b[2;1HX");
        let after = frames.snapshot(&mut term, base);
        assert_eq!(after, snapshot(&term, base));
        assert_ne!(before.rows[0], after.rows[0]);
        assert!(Arc::ptr_eq(&before.rows[3], &after.rows[3]));

        let changed = Base {
            background: [1, 2, 3],
            ..base
        };
        for bytes in [
            b"\x1b]11;#334455\x07".as_slice(),
            b"\x1b[?1049h\x1b[32mnew",
            b"\x1b[?1049l",
            b"\r\n1\r\n2\r\n3\r\n4",
        ] {
            parser.advance(&mut term, bytes);
            assert_eq!(
                frames.snapshot(&mut term, changed),
                snapshot(&term, changed)
            );
        }
        term.scroll_display(Scroll::Top);
        assert_eq!(
            frames.snapshot(&mut term, changed),
            snapshot(&term, changed)
        );
        term.resize(crate::Grid::new(8, 3));
        assert_eq!(frames.snapshot(&mut term, base), snapshot(&term, base));
    }

    #[test]
    fn terminal_default_background_recolors_existing_cells_and_inverse() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::vte::ansi::Processor;

        let base = Base::DEFAULT;
        let mut term = Term::new(Default::default(), &crate::Grid::new(8, 2), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, b"A\x1b[7mB\x1b[0m");
        let original = snapshot(&term, base);
        assert_eq!(original.rows[0][0].style.background, None);
        assert_eq!(original.rows[0][1].style.foreground, base.background);

        parser.advance(&mut term, b"\x1b]11;#234567\x07");
        let changed = snapshot(&term, base);
        let rgb = [0x23, 0x45, 0x67];
        assert_eq!(changed.rows[0][0].style.background, Some(rgb));
        assert_eq!(changed.rows[0][1].style.foreground, rgb);
        assert_eq!(changed.rows[0][1].style.background, Some(base.foreground));
        // Untouched blank cells also paint the terminal-provided backdrop.
        assert_eq!(changed.rows[1][0].style.background, Some(rgb));
        assert_eq!(changed.rows[1][0].width, 8);

        parser.advance(&mut term, b"\x1b]111\x07");
        assert_eq!(snapshot(&term, base), original);
    }

    #[test]
    fn merged_cells_preserve_glyphs_widths_and_styled_spaces() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::vte::ansi::Processor;

        let mut term = Term::new(Default::default(), &crate::Grid::new(18, 2), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(
            &mut term,
            "a界e\u{301}\x1b[8mX\x1b[0m!\x1b[4m \x1b[0m  ".as_bytes(),
        );
        let screen = snapshot(&term, Base::DEFAULT);
        let runs = &screen.rows[0];
        assert_eq!(runs.len(), 2);
        assert_eq!(
            (runs[0].column, runs[0].width, runs[0].text.as_str()),
            (0, 6, "a界e\u{301} !")
        );
        assert_eq!(
            (runs[1].column, runs[1].width, runs[1].text.as_str()),
            (6, 1, " ")
        );
        assert!(runs[1].style.underline);
        assert_eq!(screen.cursor, Some((0, 9)));
    }

    #[test]
    fn wide_concealed_cell_keeps_its_grid_width_in_the_snapshot() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::vte::ansi::Processor;

        let mut term = Term::new(Default::default(), &crate::Grid::new(18, 3), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(
            &mut term,
            "a\x1b[8m界\x1b[0mb\r\nx\x1b[8m界\x1b[0m\r\n\x1b[8;41m界\x1b[0m!".as_bytes(),
        );
        let screen = snapshot(&term, Base::DEFAULT);
        let first = &screen.rows[0][0];
        assert_eq!(
            (first.column, first.width, first.text.as_str()),
            (0, 4, "a  b")
        );
        let second = &screen.rows[1][0];
        assert_eq!(
            (second.column, second.width, second.text.as_str()),
            (0, 1, "x")
        );
        let [painted, following] = screen.rows[2].as_slice() else {
            panic!("expected painted blank and following text");
        };
        assert_eq!(
            (painted.column, painted.width, painted.text.as_str()),
            (0, 2, "  ")
        );
        assert_eq!(painted.style.background, Some(Base::DEFAULT.ansi[1]));
        assert_eq!((following.column, following.text.as_str()), (2, "!"));
        assert_eq!(screen.cursor, Some((2, 3)));
    }

    #[test]
    fn concealed_graphemes_leave_only_their_painted_cell_geometry() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::vte::ansi::Processor;

        let mut term = Term::new(Default::default(), &crate::Grid::new(18, 3), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(
            &mut term,
            "a\x1b[8me\u{301}\u{323}\x1b[0mb\r\nx\x1b[8me\u{301}\x1b[0m\r\n\x1b[8;41m界\u{301}\x1b[0m!"
                .as_bytes(),
        );
        let screen = snapshot(&term, Base::DEFAULT);
        let [middle] = screen.rows[0].as_slice() else {
            panic!("expected one text run");
        };
        assert_eq!(
            (middle.column, middle.width, middle.text.as_str()),
            (0, 3, "a b")
        );
        let [trailing] = screen.rows[1].as_slice() else {
            panic!("expected one trimmed text run");
        };
        assert_eq!(
            (trailing.column, trailing.width, trailing.text.as_str()),
            (0, 1, "x")
        );
        let [painted, following] = screen.rows[2].as_slice() else {
            panic!("expected painted blank and following text");
        };
        assert_eq!(
            (painted.column, painted.width, painted.text.as_str()),
            (0, 2, "  ")
        );
        assert_eq!(painted.style.background, Some(Base::DEFAULT.ansi[1]));
        assert_eq!((following.column, following.text.as_str()), (2, "!"));
    }

    #[test]
    fn sparse_scrollback_keeps_styled_padding_and_document_coordinates() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::grid::Scroll;
        use alacritty_terminal::vte::ansi::Processor;

        let mut term = Term::new(Default::default(), &crate::Grid::new(32, 3), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(
            &mut term,
            "first\r\n\r\n界e\u{301}\x1b[41m \x1b[0m\r\nlatest\x1b[?25l".as_bytes(),
        );
        term.scroll_display(Scroll::Delta(1));

        let screen = snapshot(&term, Base::DEFAULT);
        assert_eq!((screen.scrolled, screen.history), (1, 1));
        assert_eq!(screen.rows[0][0].text, "first");
        assert!(screen.rows[1].is_empty());
        let [text, painted] = screen.rows[2].as_slice() else {
            panic!("expected text and one painted blank");
        };
        assert_eq!(
            (text.column, text.width, text.text.as_str()),
            (0, 3, "界e\u{301}")
        );
        assert_eq!(
            (painted.column, painted.width, painted.text.as_str()),
            (3, 1, " ")
        );
        assert_eq!(painted.style.background, Some(Base::DEFAULT.ansi[1]));
        assert_eq!(screen.cursor, None);
    }

    #[test]
    fn scrolled_snapshot_only_reports_a_cursor_inside_the_viewport() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::grid::Scroll;
        use alacritty_terminal::vte::ansi::Processor;

        let mut term = Term::new(Default::default(), &crate::Grid::new(18, 2), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, b"first\r\nsecond\r\nlatest\x1b[2;4H");
        assert_eq!(snapshot(&term, Base::DEFAULT).cursor, Some((1, 3)));
        term.scroll_display(Scroll::Delta(1));
        let past = snapshot(&term, Base::DEFAULT);
        assert_eq!(past.scrolled, 1);
        assert_eq!(past.cursor, None, "live cursor is below this viewport");
        term.scroll_display(Scroll::Bottom);
        assert_eq!(snapshot(&term, Base::DEFAULT).cursor, Some((1, 3)));

        // An application can leave its cursor on an earlier live row. If
        // that row still intersects the history viewport, keep the cursor.
        parser.advance(&mut term, b"\x1b[1;2H");
        term.scroll_display(Scroll::Delta(1));
        assert_eq!(snapshot(&term, Base::DEFAULT).cursor, Some((1, 1)));
    }

    #[test]
    fn trailing_blanks_are_trimmed() {
        let plain = Style {
            foreground: [0; 3],
            background: None,
            bold: false,
            italic: false,
            underline: false,
            strike: false,
        };
        let mut row = vec![
            Run {
                column: 0,
                width: 4,
                text: "ab  ".into(),
                style: plain,
            },
            Run {
                column: 4,
                width: 2,
                text: "  ".into(),
                style: Style {
                    bold: true,
                    ..plain
                },
            },
        ];
        trim(&mut row);
        assert_eq!(row.len(), 1);
        assert_eq!(row[0].text, "ab");
        assert_eq!(row[0].width, 2);
    }
}

#[cfg(test)]
mod default_style_tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::vte::ansi::Processor;

    #[test]
    fn configured_background_paints_blank_cells_and_supplies_inverse_ink() {
        let mut term = Term::new(Default::default(), &crate::Grid::new(8, 2), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, b"a\x1b[7mb\x1b[0m\x1b[41mc\x1b[0m");
        let before = snapshot(&term, Base::DEFAULT);
        assert_eq!(before.rows[0][0].style.background, None);
        assert!(before.rows[1].is_empty());

        parser.advance(&mut term, b"\x1b]11;#224466\x07");
        let overridden = snapshot(&term, Base::DEFAULT);
        let [plain, inverse, red, padding] = overridden.rows[0].as_slice() else {
            panic!("default background must paint written cells and trailing padding");
        };
        assert_eq!(plain.style.background, Some([34, 68, 102]));
        assert_eq!(inverse.style.foreground, [34, 68, 102]);
        assert_eq!(inverse.style.background, Some(Base::DEFAULT.foreground));
        assert_eq!(red, &before.rows[0][2]);
        assert_eq!((padding.column, padding.width), (3, 5));
        assert_eq!(padding.style.background, plain.style.background);
        assert_eq!(overridden.rows[1][0].width, 8);

        parser.advance(&mut term, b"\x1b]111\x07");
        assert_eq!(snapshot(&term, Base::DEFAULT), before);
    }

    #[test]
    fn default_foreground_changes_per_snapshot_without_affecting_explicit_styles() {
        let mut term = Term::new(Default::default(), &crate::Grid::new(40, 2), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, b"plain\x1b[31mred\x1b[0mend");
        let before = snapshot(&term, Base::DEFAULT);
        assert_eq!(
            before.rows[0]
                .iter()
                .map(|run| run.text.as_str())
                .collect::<Vec<_>>(),
            ["plain", "red", "end"]
        );
        parser.advance(&mut term, b"\x1b]10;#224466\x07");
        let after = snapshot(&term, Base::DEFAULT);
        assert_eq!(after.rows[0][0].style.foreground, [34, 68, 102]);
        assert_eq!(after.rows[0][2].style.foreground, [34, 68, 102]);
        assert_eq!(after.rows[0][1], before.rows[0][1]);
    }
}
