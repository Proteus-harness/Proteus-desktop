//! Built against the host's GPUI (fast on Desktop, pre on Android).
//! Window lifecycle, accessibility, input and hit target size stay in the host.
pub(crate) mod busy_indicator;
pub(crate) mod controls;
pub(crate) mod fades;
pub(crate) mod feedback;
pub(crate) mod model_picker;
pub(crate) mod providers;
pub(crate) mod reorder;
pub(crate) mod reveal;
pub(crate) mod transition;
pub(crate) mod widgets;

/// Disclosure and selector arrows must retain the same velocity on reversal.
pub(crate) const CARET_SPRING: gpui_kit::SpringConfig = gpui_kit::SpringConfig::new(420., 34., 1.);
