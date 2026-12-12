// Адаптировано из Zed: crates/editor/src/element.rs (diff gutters and spacer blocks)
use crate::diff::{File, Kind, Line};
use crate::ui::fade::faded;
use crate::ui::prefs;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub(super) fn row(file: &File, syntax: &super::syntax::Syntax, index: usize, cx: &App) -> Div {
    let row = h_flex().w_full().h(prefs::scaled(super::LINE)).flex_none();
    let at = file.unified[index];
    let line = &file.lines[at];
    match line.kind {
        Kind::Hunk | Kind::Note => row.child(full(line, cx)),
        _ => row.child(cell(file, at, index + 1, syntax, cx)),
    }
}

fn labels(line: &Line, ordinal: usize) -> (String, String) {
    // A bare apply_patch anchor gives no file coordinates. Distinguish the
    // visible patch row from a verified line in the original or new file.
    match (line.old, line.new) {
        (None, None) => (String::new(), format!("#{ordinal}")),
        (old, new) => (
            old.map(|n| n.to_string()).unwrap_or_default(),
            new.map(|n| n.to_string()).unwrap_or_default(),
        ),
    }
}

fn full(line: &Line, cx: &App) -> Div {
    h_flex()
        .w_full()
        .h_full()
        .px_3()
        .text_xs()
        .bg(cx.theme().muted.opacity(0.5))
        .text_color(cx.theme().muted_foreground)
        .child(faded(line.text.as_str()))
}

fn number(value: String, cx: &App) -> Div {
    div()
        .flex_none()
        .w(prefs::scaled(44.))
        .pr_2()
        .text_right()
        .text_color(cx.theme().muted_foreground)
        .child(value)
}

fn cell(
    file: &File,
    index: usize,
    ordinal: usize,
    syntax: &super::syntax::Syntax,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    let line = &file.lines[index];
    let (before, after) = labels(line, ordinal);
    let tint = match line.kind {
        Kind::Added => Some(theme.success),
        Kind::Removed => Some(theme.danger),
        _ => None,
    };
    h_flex()
        .flex_1()
        .flex_basis(px(0.))
        .min_w_0()
        .h_full()
        .overflow_hidden()
        .border_l_2()
        .border_color(tint.unwrap_or(theme.border.opacity(0.)))
        .when_some(tint, |cell, color| cell.bg(color.opacity(0.09)))
        .child(number(before, cx))
        .child(number(after, cx))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .pl_2()
                .gap_2()
                .whitespace_nowrap()
                .child(super::syntax::code(
                    ElementId::Name(format!("{}-{index}", file.path).into()),
                    super::syntax::expand_tabs(&line.text).into(),
                    syntax.line(index, line.kind == Kind::Removed),
                ))
                .when(line.no_newline, |cell| {
                    cell.child(
                        div()
                            .flex_none()
                            .text_color(theme.muted_foreground)
                            .child("Нет перевода строки"),
                    )
                }),
        )
}

#[cfg(test)]
mod tests {
    use super::labels;
    use crate::diff::parse;

    #[test]
    fn unified_gutter_preserves_real_coordinates_and_distinguishes_relative_patch_rows() {
        let cases = [
            (
                "--- a/demo
+++ b/demo
@@ -780,2 +820,2 @@
 same
-old
+new
",
                [("780", "820"), ("781", ""), ("", "821")],
            ),
            (
                "*** Update File: demo
@@ fn demo
 same
-old
+new
",
                [("", "#1"), ("", "#2"), ("", "#3")],
            ),
        ];
        for (patch, expected) in cases {
            let file = &parse(patch, &[])[0];
            let columns = file
                .unified
                .iter()
                .enumerate()
                .map(|(n, &i)| labels(&file.lines[i], n + 1))
                .collect::<Vec<_>>();
            assert_eq!(
                columns,
                expected.map(|(old, new)| (old.to_owned(), new.to_owned()))
            );
            assert_eq!(file.patch.as_str(), patch);
        }
    }
}
