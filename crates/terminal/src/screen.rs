//! Immutable visible-screen contract, independent of the VT engine.

use std::sync::Arc;

/// The host theme's default colors and its ANSI 0–15 palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Base {
    pub foreground: [u8; 3],
    pub background: [u8; 3],
    pub ansi: [[u8; 3]; 16],
}

impl Base {
    /// The default for callers without a host theme.
    pub const DEFAULT: Self = Self {
        foreground: [200; 3],
        background: [0; 3],
        ansi: [
            [0x1d, 0x1f, 0x21],
            [0xcc, 0x66, 0x66],
            [0xa3, 0xbe, 0x8c],
            [0xe5, 0xc0, 0x7b],
            [0x61, 0xaf, 0xef],
            [0xc6, 0x78, 0xdd],
            [0x56, 0xb6, 0xc2],
            [0xc5, 0xc8, 0xc6],
            [0x66, 0x66, 0x66],
            [0xf0, 0x7a, 0x7a],
            [0xb9, 0xd8, 0x9d],
            [0xf3, 0xd4, 0x93],
            [0x82, 0xc4, 0xff],
            [0xd9, 0x9c, 0xee],
            [0x7d, 0xd6, 0xe0],
            [0xff, 0xff, 0xff],
        ],
    };

    pub(crate) fn indexed(&self, index: u8) -> [u8; 3] {
        match index {
            0..=15 => self.ansi[index as usize],
            16..=231 => {
                let value = index - 16;
                let level = |step: u8| if step == 0 { 0 } else { 55 + step * 40 };
                [level(value / 36), level(value / 6 % 6), level(value % 6)]
            }
            _ => [8 + (index - 232) * 10; 3],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Style {
    pub foreground: [u8; 3],
    /// `None` keeps the view's own background.
    pub background: Option<[u8; 3]>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
}

/// Consecutive cells of one row sharing a style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub column: usize,
    /// Number of grid columns the run covers (wide glyphs take two).
    pub width: usize,
    pub text: String,
    pub style: Style,
}

/// Both VT engines use grid columns for adjacency, not UTF-8 byte offsets.
/// Only a fresh run needs the byte hint (zero for a lazy character source).
pub(crate) fn push_cell(
    row: &mut Vec<Run>,
    column: usize,
    width: usize,
    style: Style,
    first_bytes: usize,
    append_cell: impl FnOnce(&mut String),
) {
    match row.last_mut() {
        Some(run) if run.style == style && run.column + run.width == column => {
            append_cell(&mut run.text);
            run.width += width;
        }
        _ => {
            let mut text = String::with_capacity(first_bytes);
            append_cell(&mut text);
            row.push(Run {
                column,
                width,
                text,
                style,
            });
        }
    }
}

/// Drops trailing blank space that paints nothing.
pub(crate) fn trim(row: &mut Vec<Run>) {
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
    // A blank line should not carry a buffer in the published viewport.
    *row = Vec::new();
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screen {
    pub columns: usize,
    /// Clean rows are shared between frames; cursor-only frames can share the list.
    pub rows: Arc<[Arc<Vec<Run>>]>,
    /// Row and column of the cursor when it is visible on screen.
    pub cursor: Option<(usize, usize)>,
    /// Lines scrolled back from the live screen.
    pub scrolled: usize,
    /// Number of rows above the live viewport, regardless of current position.
    pub history: usize,
}

impl Screen {
    pub(crate) fn empty(grid: crate::Grid) -> Self {
        Self {
            columns: grid.columns,
            rows: vec![Arc::default(); grid.rows].into(),
            cursor: None,
            scrolled: 0,
            history: 0,
        }
    }

    #[cfg(test)]
    pub fn text(&self) -> String {
        let lines: Vec<String> = self
            .rows
            .iter()
            .map(|row| row.iter().map(|run| run.text.as_str()).collect())
            .collect();
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_rows_release_their_run_buffers_but_keep_painted_spaces() {
        let plain = Style {
            foreground: [0; 3],
            background: None,
            bold: false,
            italic: false,
            underline: false,
            strike: false,
        };
        let styles = [
            plain,
            Style {
                background: Some([12; 3]),
                ..plain
            },
            Style {
                underline: true,
                ..plain
            },
            Style {
                strike: true,
                ..plain
            },
        ];
        for (index, style) in styles.into_iter().enumerate() {
            let mut row = Vec::new();
            push_cell(&mut row, 0, 1, style, 1, |text| text.push(' '));
            let before = row.clone();
            trim(&mut row);
            if index == 0 {
                assert!(row.is_empty());
                assert_eq!(row.capacity(), 0);
            } else {
                assert_eq!(row, before);
            }
        }
    }
}
