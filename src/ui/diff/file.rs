// Адаптировано из Zed: crates/git_ui/src/commit_view.rs, crates/editor/src/split_editor_view.rs
//! File headers and a horizontal viewport for each unified change.

use super::{DiffView, HEADER, lines, stat};
use crate::diff::File;
use crate::ui::fade::caption;
use crate::ui::kit::{self, Pressable as _};
use crate::ui::tip::{Tip as _, TooltipAnchor};
use crate::ui::{motion, prefs};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::rc::Rc;

impl DiffView {
    pub(super) fn file(&self, index: usize, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let file = self.files[index].clone();
        if self.compact() {
            return code(
                file,
                self.syntax[index].clone(),
                self.measured.get(index),
                &self.horizontal[index],
                cx,
            );
        }
        let open = !self.folded.contains(&file.path);
        let embedded = self.list.is_none();
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let hover = if embedded {
            theme.muted.blend(theme.list_hover)
        } else {
            theme.list_hover
        };
        let (name, parent) = file
            .path
            .rsplit_once('/')
            .map_or((file.path.as_str(), ""), |(a, b)| (b, a));
        let (icon, tone) = match file.status.as_str() {
            "added" | "untracked" => (Lucide::FilePlus, IconTone::Success),
            "deleted" => (Lucide::FileMinus, IconTone::Danger),
            "renamed" => (Lucide::FileSymlink, IconTone::Warning),
            "conflict" => (Lucide::TriangleAlert, IconTone::Warning),
            _ => (Lucide::FileDiff, IconTone::Muted),
        };
        let group: SharedString = format!("diff-file-{index}").into();
        let anchor = TooltipAnchor::default();
        let header = h_flex()
            .id(ElementId::NamedInteger("diff-file".into(), index as u64))
            .group(group.clone())
            .tip_anchor(anchor.clone())
            .w_full()
            .flex_none()
            .h(prefs::scaled(HEADER))
            .px_2()
            .gap_2()
            .text_sm()
            .when(!embedded, |header| header.bg(theme.background))
            .border_b_1()
            .border_color(border.opacity(0.6))
            .cursor_pointer()
            .track_focus(&self.file_focus[index])
            .pressable(cx)
            .hover(move |style| style.bg(hover))
            .child(motion::chevron(("chevron", index), open, muted, cx))
            .child(Icon::new(icon).small().flex_none().tone(tone))
            .child(
                div()
                    .min_w_0()
                    .flex_shrink(1.)
                    .child(caption("diff-filename", name).anchor(anchor.clone())),
            )
            .when(!parent.is_empty(), |header| {
                header.child(
                    div().min_w_0().flex_1().text_xs().text_color(muted).child(
                        caption("diff-parent", parent)
                            .fade_start()
                            .anchor(anchor.clone()),
                    ),
                )
            })
            .child(div().flex_1())
            .child(stat(file.added, file.removed, cx))
            .child(
                div()
                    .id(("diff-actions", index))
                    .invisible()
                    .group_hover(group, |style| style.visible())
                    .when(
                        window.last_input_was_keyboard()
                            && self.file_focus[index].contains_focused(window, cx),
                        |actions| actions.visible(),
                    )
                    .child(
                        kit::copy_button(
                            ("copy-patch", index),
                            "Копировать diff файла",
                            {
                                let file = file.clone();
                                move |_| Some(file.patch.as_str().to_owned())
                            },
                        )
                        .disabled(file.patch.is_empty()),
                    ),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.toggle(index, !open, cx)));
        let header = header.when_some(file.old_path.as_ref(), |header, old| {
            header.tip_text(format!("{old} → {}", file.path))
        });
        let width = self.measured.get(index);
        let syntax = self.syntax[index].clone();
        let horizontal = &self.horizontal[index];
        let body = motion::reveal(self.key(index, cx), open, cx, || {
            code(file, syntax, width, horizontal, cx)
        });
        v_flex()
            .w_full()
            .flex_none()
            .child(header)
            .children(body)
            .into_any_element()
    }
}

fn code(
    file: Rc<File>,
    syntax: Rc<super::syntax::Syntax>,
    width: Pixels,
    horizontal: &ScrollHandle,
    cx: &App,
) -> AnyElement {
    let id = SharedString::from(format!("diff-code-{}", file.path));
    let code = div()
        .w_full()
        .min_w_0()
        .font_family(cx.theme().mono_font_family.clone())
        .text_xs()
        .child(lines::Lines::new(file, syntax, width, cx));
    // Vertical wheel input always belongs to the document or outer chat.
    // Keep true horizontal input and the scrollbar for wide source lines.
    div()
        .relative()
        .w_full()
        .min_w_0()
        .overflow_x_hidden()
        .child(
            code.id(id)
                .overflow_x_scroll()
                .lock_scroll_axis()
                .track_scroll(horizontal),
        )
        .horizontal_scrollbar(horizontal)
        .into_any_element()
}
