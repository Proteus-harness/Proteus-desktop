//! Logical pixels at Desktop's default 16px rem. The native controls own
//! interaction; a touch host may allocate a larger slot around their paint.

pub const SETTING_HEIGHT: f32 = 35.; // plus the card's 1px row rule
pub const SETTING_PAD_Y: f32 = 4.;
pub const COMPACT_ROW_HEIGHT: f32 = 28.;
pub const COMPACT_ROW_GAP: f32 = 2.;
pub const CAPTION_LINE: f32 = 23.;
// Native XSmall copy button and icon; input hitboxes may extend beyond it.
pub const COPY_CELL: f32 = 20.;
pub const COPY_ICON: f32 = 12.;
pub const SWITCH_WIDTH: f32 = 36.;
pub const PACKAGE_ICON: f32 = 20.;

// gpui-component Button::Small (h_6, gap_1) with our px_1p5 and XSmall caret.
pub const FACE_HEIGHT: f32 = 24.;
pub const FACE_PAD_X: f32 = 6.;
// The Small native icon button sits on the same pitch as a composer badge.
pub const ACTION_ICON: f32 = 14.;
pub const ACTION_SLOT: f32 = COMPACT_ROW_HEIGHT;
pub const CARET: f32 = 12.;
pub const CARET_GAP: f32 = 4.;

/// When choices fill a page, both clients switch to a searchable picker.
/// Decide before filtering: a single result must not make search disappear.
pub const PICKER_ROWS: usize = 8;
pub const PICKER_WIDTH: f32 = 300.;
pub const PICKER_PAD: f32 = 6.;
pub const PICKER_GAP: f32 = 4.;
pub const SEARCH: &str = "Поиск";
pub const NO_MATCHES: &str = "Ничего не найдено";

pub const fn searchable(choices: usize) -> bool {
    choices >= PICKER_ROWS
}

#[test]
fn palettes_use_a_picker_even_at_exactly_one_page() {
    assert!(searchable(8) && searchable(9));
    assert!(!searchable(7) && !searchable(2));
    assert_eq!(OPTION_HEIGHT + OPTION_GAP, COMPACT_ROW_HEIGHT);
}

pub const MENU_PAD: f32 = 4.;
pub const OPTION_PAD_X: f32 = 8.;
pub const OPTION_HEIGHT: f32 = 26.;
// Native PopupMenu applies gap_y_0p5 itself; only the touch host lays out the panel.
pub const OPTION_GAP: f32 = 2.;
pub const CHECK: f32 = 14.;
pub const CHECK_GAP: f32 = 8.;
pub const MENU_MAX_WIDTH: f32 = 560.;
pub const MENU_MAX_HEIGHT: f32 = 360.;
pub const SLIDER_WIDTH: f32 = 240.;

#[derive(Clone, Copy)]
pub struct CornersFor(pub f32);

impl CornersFor {
    pub fn control(self) -> f32 {
        self.0 / 2.
    }

    pub fn menu_padding(self) -> f32 {
        (self.0 * 0.3).ceil().max(MENU_PAD)
    }

    pub fn menu_inset(self) -> f32 {
        self.menu_padding() - MENU_PAD
    }
}

/// A face owns its internal padding. The transparent slot around each face
/// supplies half the distance to the next one, including at a scroll edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidgetBar {
    Header,
    Composer,
}

impl WidgetBar {
    pub fn inset(self) -> f32 {
        match self {
            Self::Header => 1.,
            Self::Composer => 2.,
        }
    }

    pub fn font(self) -> f32 {
        match self {
            Self::Header => 12.,
            Self::Composer => 14.,
        }
    }
}

/// A drop can miss the painted target, but the outline must stay in the bar.
pub const DROP_REACH: (f32, f32) = (20., 14.);
pub const DROP_ZONE: (f32, f32) = (3., 2.);
pub const SOURCE_OPACITY: f32 = 0.35;

#[cfg(test)]
mod widget_tests {
    use super::*;

    #[test]
    fn actions_and_badges_use_the_same_pitch() {
        let inset = WidgetBar::Composer.inset();
        assert_eq!(FACE_HEIGHT + 2. * inset, ACTION_SLOT);
        assert_eq!(ACTION_SLOT, COMPACT_ROW_HEIGHT);
        assert_eq!((ACTION_SLOT - ACTION_ICON) / 2., 7.);
    }

    #[test]
    fn widget_spacing_comes_from_both_slots_not_from_an_extra_row_gap() {
        assert_eq!(WidgetBar::Header.inset() * 2., 2.);
        assert_eq!(WidgetBar::Composer.inset() * 2., 4.);
        assert_eq!(
            (WidgetBar::Header.font(), WidgetBar::Composer.font()),
            (12., 14.)
        );
        assert!(DROP_ZONE.0 < DROP_REACH.0 && DROP_ZONE.1 < DROP_REACH.1);
    }
}
