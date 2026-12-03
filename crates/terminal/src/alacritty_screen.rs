//! Immutable snapshot of the visible terminal screen with resolved colors.

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::{Term, point_to_viewport};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};

use super::screen::{Base, Run, Screen, Style};

pub(super) fn snapshot<T>(term: &Term<T>, base: Base) -> Screen
where
    T: alacritty_terminal::event::EventListener,
{
    let content = term.renderable_content();
    let columns = term.columns();
    let mut rows: Vec<Vec<Run>> = vec![Vec::new(); term.screen_lines()];
    for indexed in content.display_iter {
        let cell = indexed.cell;
        if cell
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            continue;
        }
        let Some(point) = point_to_viewport(content.display_offset, indexed.point) else {
            continue;
        };
        let Some(row) = rows.get_mut(point.line) else {
            continue;
        };
        let style = style(cell.fg, cell.bg, cell.flags, content.colors, &base);
        let width = if cell.flags.contains(Flags::WIDE_CHAR) {
            2
        } else {
            1
        };
        let append_cell = |text: &mut String| {
            text.push(if cell.flags.contains(Flags::HIDDEN) {
                ' '
            } else {
                cell.c
            });
            if let Some(extra) = cell.zerowidth() {
                text.extend(extra);
            }
        };
        match row.last_mut() {
            Some(run) if run.style == style && run.column + run.width == point.column.0 => {
                append_cell(&mut run.text);
                run.width += width;
            }
            _ => {
                let mut text = String::new();
                append_cell(&mut text);
                row.push(Run {
                    column: point.column.0,
                    width,
                    text,
                    style,
                });
            }
        }
    }
    for row in &mut rows {
        trim(row);
    }
    let cursor = (content.cursor.shape != CursorShape::Hidden)
        .then(|| point_to_viewport(content.display_offset, content.cursor.point))
        .flatten()
        .map(|point| (point.line, point.column.0));
    Screen {
        columns,
        rows,
        cursor,
        scrolled: content.display_offset,
    }
}

/// Drops trailing blank space that paints nothing.
fn trim(row: &mut Vec<Run>) {
    while let Some(run) = row.last_mut() {
        if run.style.background.is_some() || run.style.underline || run.style.strike {
            return;
        }
        let kept = run.text.trim_end_matches(' ').len();
        if kept > 0 {
            let dropped = run.text.len() - kept;
            run.text.truncate(kept);
            run.width -= dropped;
            return;
        }
        row.pop();
    }
}

fn style(fg: Color, bg: Color, flags: Flags, colors: &Colors, base: &Base) -> Style {
    let mut foreground = resolve(fg, colors, base);
    let mut background = match bg {
        Color::Named(NamedColor::Background) => None,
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
