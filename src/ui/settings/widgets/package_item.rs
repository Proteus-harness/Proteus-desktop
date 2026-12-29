// Адаптировано из Zed: crates/extensions_ui/src/components/extension_card.rs.
//! Shared heading for module, extension and catalog cards: an icon beside a title
//! and a separate tag line. Row padding and trailing actions belong to the
//! enclosing item_row, so both pages keep the same geometry.

use gpui_kit::component::*;
use gpui_kit::*;

use crate::ui::{control_metrics, prefs, shared};

pub(in crate::ui::settings) fn package_heading(
    icon: Icon,
    title: impl IntoElement,
    tags: impl IntoIterator<Item = AnyElement>,
) -> Div {
    package_heading_with_icon(package_icon(icon), title, tags)
}

/// The same package layout with an author-provided image column. Callers own
/// image loading and fallback; native-icon callers keep `package_heading`.
pub(in crate::ui::settings) fn package_heading_with_icon(
    icon: impl IntoElement,
    title: impl IntoElement,
    tags: impl IntoIterator<Item = AnyElement>,
) -> Div {
    let mut tags = tags.into_iter().peekable();
    let tag_row = tags
        .peek()
        .is_some()
        .then(|| h_flex().min_w_0().flex_wrap().gap_1().children(tags));
    shared::package_heading(icon, title, tag_row)
}

/// One icon column spans the title and metadata on every package surface.
pub(in crate::ui::settings) fn package_icon(icon: Icon) -> Div {
    shared::package_icon(
        icon.size(prefs::scaled(control_metrics::PACKAGE_ICON))
            .flex_none(),
    )
}
