//! Logical pixels at Desktop's default 16px rem. The native controls own
//! interaction; a touch host may allocate a larger slot around their paint.

pub(crate) const SETTING_HEIGHT: f32 = 35.; // plus the card's 1px row rule
pub(crate) const SETTING_PAD_Y: f32 = 4.;
pub(crate) const COMPACT_ROW_HEIGHT: f32 = 28.;
pub(crate) const COMPACT_ROW_GAP: f32 = 2.;
pub(crate) const CAPTION_LINE: f32 = 23.;
pub(crate) const SWITCH_WIDTH: f32 = 36.;
pub(crate) const PACKAGE_ICON: f32 = 20.;

// gpui-component Button::Small (h_6, gap_1) with our px_1p5 and XSmall caret.
pub(crate) const FACE_HEIGHT: f32 = 24.;
pub(crate) const FACE_PAD_X: f32 = 6.;
pub(crate) const CARET: f32 = 12.;
pub(crate) const CARET_GAP: f32 = 4.;

// PopupMenu supplies the item's horizontal padding and the panel's p_1.
// Neither belongs in the intrinsic width of the custom item itself.
pub(crate) const MENU_PAD: f32 = 4.;
pub(crate) const OPTION_PAD_X: f32 = 8.;
pub(crate) const OPTION_HEIGHT: f32 = 26.;
// Native PopupMenu applies gap_y_0p5 itself; only the touch host lays out the panel.
#[cfg(target_os = "android")]
pub(crate) const OPTION_GAP: f32 = 2.;
pub(crate) const CHECK: f32 = 14.;
pub(crate) const CHECK_GAP: f32 = 8.;
pub(crate) const MENU_MAX_WIDTH: f32 = 560.;
pub(crate) const MENU_MAX_HEIGHT: f32 = 360.;
pub(crate) const SLIDER_WIDTH: f32 = 240.;

#[derive(Clone, Copy)]
pub(crate) struct CornersFor(pub f32);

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
