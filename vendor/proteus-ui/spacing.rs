//! Shared GPUI transcript geometry. Padding is measured in 4px units, with
//! separate edges: rounding their sum changes the height at fractional scales.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spacing {
    pub top: f32,
    pub bottom: f32,
}

/// The last row owns the reading space, not the fixed edge of the viewport.
pub const INPUT_GAP: f32 = 8.;

pub const TOOL_SPACING: Spacing = Spacing {
    top: 1.,
    bottom: 1.,
};
pub const NOTE_SPACING: Spacing = Spacing {
    top: 2.,
    bottom: 2.,
};
pub const USER_SPACING: Spacing = Spacing {
    top: 4.,
    bottom: 0.,
};
pub const ANSWER_SPACING: Spacing = Spacing {
    top: 2.,
    bottom: 0.,
};

impl Spacing {
    pub fn after_user(mut self, after: bool) -> Self {
        if after {
            self.top = USER_SPACING.top;
        }
        self
    }

    /// Only the start of the document gets a margin, not a moving page edge.
    pub fn top_px(self, first: bool) -> f32 {
        if first { 24. } else { self.top * 4. }
    }

    pub fn bottom_px(self) -> f32 {
        self.bottom * 4.
    }
}
