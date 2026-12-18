//! Render primitives shared verbatim with the Android GPUI client. Only use
//! the common GPUI surface; platform input and interaction stay with callers.
use gpui_kit::{Div, ElementId, Hsla, InteractiveElement, Stateful, Styled, div, px, relative};

pub(crate) fn user_surface(
    id: ElementId,
    background: Hsla,
    ink: Hsla,
    radius: gpui_kit::Pixels,
) -> Stateful<Div> {
    div()
        .flex()
        .flex_col()
        .id(id)
        .px_3()
        .py_2()
        .gap_1()
        .rounded(radius)
        .bg(background)
        .text_color(ink)
        .max_w(relative(0.85))
}

/// The recessed strip slides under the top edge of the editor.
pub(crate) fn dock(background: Hsla, radius: gpui_kit::Pixels) -> Div {
    div()
        .mx_3()
        .pb_2()
        .mb_neg_2()
        .border_1()
        .border_color(gpui_kit::transparent_black())
        .rounded(radius)
        .rounded_b(px(0.))
        .bg(background)
}

pub(crate) fn writing_surface(background: Hsla, radius: gpui_kit::Pixels) -> Div {
    div()
        .relative()
        .border_1()
        .border_color(gpui_kit::transparent_black())
        .rounded(radius)
        .bg(background)
}

pub(crate) fn tool_count(count: usize, reasoning: usize) -> String {
    if reasoning == 0 {
        format!("Tools · {count}")
    } else {
        format!("Tools · {count}   Reasoning · {reasoning}")
    }
}

pub(crate) fn speed(rate: f64) -> String {
    if rate > 0. && rate < 0.05 {
        "<0,1 TPS".into()
    } else {
        format!("{rate:.1} TPS").replace('.', ",")
    }
}

pub(crate) fn cache_hit(hit: u64, input: u64) -> Option<String> {
    if input == 0 || hit > input {
        return None;
    }
    let tenths = (u128::from(hit) * 1000 + u128::from(input) / 2) / u128::from(input);
    Some(match tenths {
        0 if hit != 0 => "Cache hit <0,1 %".into(),
        1000 if hit < input => "Cache hit >99,9 %".into(),
        n if n % 10 == 0 => format!("Cache hit {} %", n / 10),
        n => format!("Cache hit {},{} %", n / 10, n % 10),
    })
}
