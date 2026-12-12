//! The same compact avatar in list rows, person columns and profile headers.
use crate::ui::{prefs, render_image};
use gpui_kit::component::*;
use gpui_kit::*;
use std::num::NonZeroU64;

mod pictures;

#[derive(IntoElement)]
struct Avatar {
    initials: String,
    color: Hsla,
    github_user_id: Option<NonZeroU64>,
    size: f32,
}

pub(super) fn avatar(
    name: &str,
    github_user_id: Option<NonZeroU64>,
    size: f32,
) -> impl IntoElement + use<> {
    let name = name.trim();
    let initials = name
        .split_whitespace()
        .filter_map(|word| word.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .take(2)
        .collect();
    // Palette and identity stay stable across Git surfaces and refreshes.
    let color = name.bytes().fold(5381usize, |acc, byte| {
        acc.wrapping_mul(33) ^ usize::from(byte)
    });
    Avatar {
        initials,
        color: super::lanes_paint::color(color),
        github_user_id,
        size,
    }
}

impl RenderOnce for Avatar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let frame = h_flex()
            .flex_none()
            .size(prefs::scaled(self.size))
            .justify_center()
            .rounded_full()
            .overflow_hidden()
            .bg(cx.theme().secondary.blend(self.color.opacity(0.32)));
        if let Some(id) = self.github_user_id
            && let Some(bitmap) = pictures::picture(id, window.current_view(), cx)
        {
            let source = bitmap.clone();
            let picture =
                img(move |_: &mut Window, _: &mut App| render_image::load(&source).map(Ok))
                    .size_full()
                    .rounded_full()
                    .object_fit(ObjectFit::Cover);
            return frame.child(render_image::retain(
                ElementId::NamedInteger("author-picture".into(), id.get()),
                id,
                bitmap,
                picture,
            ));
        }
        frame
            .text_size(prefs::scaled(self.size * 0.45))
            .text_color(cx.theme().foreground)
            .child(if self.initials.is_empty() {
                "?".to_owned()
            } else {
                self.initials
            })
    }
}
