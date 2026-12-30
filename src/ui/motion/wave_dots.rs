//! Three quiet status dots on the shared clock. Mount inside a retained view,
//! so the ticker invalidates only that small control, as with `Shimmer`.

use crate::primitives::motion::{PERIOD, wave_lift};

use gpui_kit::component::{ActiveTheme as _, h_flex};
use gpui_kit::*;

use crate::ui::prefs;

/// Evaluate on the retained owner's render, where `current_view` is that
/// small owner. A lazy RenderOnce child runs after that scope and can ask
/// the ticker to invalidate an ancestor while its owner stays cached.
pub(in crate::ui) fn wave_dots(window: &mut Window, cx: &mut App) -> Div {
    let moving = super::moves(cx) && !cx.reduce_motion();
    let phase = if moving {
        super::ticker::next_tick(window, cx);
        Some(super::ticker::phase(PERIOD))
    } else {
        None
    };
    h_flex()
        .gap(prefs::scaled(2.))
        .items_center()
        .children((0..3).map(|index| {
            let lift = wave_lift(phase, index);
            div()
                .relative()
                .top(prefs::scaled(-2. * lift))
                .size(prefs::scaled(3.))
                .rounded(cx.theme().radius_full())
                .bg(cx.theme().muted_foreground.opacity(0.65 + 0.35 * lift))
        }))
}
