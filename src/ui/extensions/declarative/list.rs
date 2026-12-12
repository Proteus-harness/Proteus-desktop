// Адаптировано из Zed: crates/git_ui/src/git_panel.rs (render_commit_history), crates/git_ui/src/commit_tooltip.rs (CommitAvatar)
//! The `list` node: a virtualized list of two-line rows like the commit
//! history of Zed's git panel. A click previews a row, double click or Enter
//! keeps it; the arrows move the cursor without sending anything.

use super::rows::{Kind, Rows};
use crate::declarative::control::MenuItem;
use crate::declarative::list::Row;
use crate::ui::fade::caption;
use crate::ui::prefs;
use crate::ui::tip::{Tip as _, TooltipAnchor};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::rc::Rc;

/// Chips shown before the «+k» one, Zed's `MAX_HISTORY_TAG_CHIPS`.
const CHIPS: usize = 3;
/// Zed's commit avatar: 14 px and a transparent 1 px layout edge.
const AVATAR: f32 = 14.;

pub(super) type List = Rows<ListRows>;

#[derive(Default)]
pub(super) struct ListRows;

impl Kind for ListRows {
    type Row = Row;
    const NAME: &'static str = "extension-list";
    const MOVED: Option<&'static str> = None;
    const SCROLL: ScrollStrategy = ScrollStrategy::Top;

    fn id(row: &Row) -> &str {
        &row.id
    }

    fn selected(_: &Row) -> bool {
        false
    }

    fn menu(row: &Row) -> &[MenuItem] {
        &row.menu
    }

    fn clicked(count: usize) -> &'static str {
        if count > 1 { "open" } else { "preview" }
    }

    fn measure(&mut self, _: &[Rc<Row>]) {}

    fn draw(&self, row: &Rc<Row>, index: usize, ring: bool, cx: &App) -> Stateful<Div> {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let hidden = row.chips.len().saturating_sub(CHIPS);
        let anchor = TooltipAnchor::default();
        let chips = (!row.chips.is_empty()).then(|| {
            h_flex()
                .min_w_0()
                .gap_1()
                .children(row.chips.iter().take(CHIPS).enumerate().map(|(n, chip)| {
                    super::toggle::label_chip(chip.as_str(), cx).id(("list-chip", n))
                }))
                .when(hidden > 0, |chips| {
                    let names = row.chips[CHIPS..].join(", ");
                    chips.child(
                        super::toggle::label_chip(format!("+{hidden}"), cx)
                            .flex_none()
                            .id("list-chip-more")
                            .tip_text(names),
                    )
                })
        });
        let mark = row
            .mark
            .as_deref()
            .and_then(crate::declarative::icons::lucide);
        let first = h_flex()
            .w_full()
            .min_w_0()
            .gap_1()
            .child(
                div()
                    .min_w_0()
                    .child(caption("list-label", row.label.as_str()).anchor(anchor.clone())),
            )
            .children(chips)
            .children(mark.map(|icon| {
                h_flex()
                    .size_4()
                    .flex_none()
                    .justify_center()
                    .rounded(px(3.))
                    .border_1()
                    .border_color(theme.transparent)
                    .bg(theme.secondary)
                    .child(Icon::new(icon).xsmall())
            }));
        let mut parts = row.meta.iter().filter(|part| !part.is_empty()).peekable();
        let parts = std::iter::from_fn(|| {
            let part = parts.next()?;
            Some((part, parts.peek().is_some()))
        });
        let dot = || div().flex_none().opacity(0.5).child("•");
        let second = h_flex()
            .w_full()
            .min_w_0()
            .gap_1p5()
            .text_xs()
            .text_color(muted)
            .when(row.avatar, |line| line.child(avatar(cx)))
            .when(!row.meta.is_empty(), |line| {
                line.children(parts.enumerate().flat_map(|(n, (part, has_next))| {
                    let text = div()
                        .when(n == 0 && has_next, |text| text.min_w_0())
                        .when(n > 0 || !has_next, |text| text.flex_none())
                        .child(caption(("list-meta", n), part.as_str()).anchor(anchor.clone()));
                    std::iter::once(text.into_any_element())
                        .chain(has_next.then(|| dot().into_any_element()))
                }))
            });
        let additional = |hint: &str| {
            let hint = hint.trim();
            !hint.is_empty()
                && hint != row.label.trim()
                && !row.meta.iter().any(|part| hint == part.trim())
        };
        let hint = row
            .hint
            .as_deref()
            .filter(|hint| additional(hint))
            .map(SharedString::from);
        let detail = row
            .hint_detail
            .as_deref()
            .filter(|hint| additional(hint))
            .map(SharedString::from);
        v_flex()
            .id(("list-row", index))
            .tip_anchor(anchor)
            .cursor_pointer()
            .w_full()
            .py_1()
            .px_2()
            .gap_0p5()
            .border_1()
            .border_color(transparent_black())
            .when(ring, |element| {
                element.child(crate::ui::selection::focus(cx))
            })
            .text_sm()
            .relative()
            .group("list-selection")
            .child(crate::ui::selection::background(
                false,
                ring,
                "list-selection",
                true,
                cx,
            ))
            .child(first)
            .child(second)
            .when(hint.is_some() || detail.is_some(), |element| {
                element.tip_element(move |_, cx| {
                    v_flex()
                        .gap_0p5()
                        .children(hint.clone())
                        .children(detail.clone().map(|detail| {
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(detail)
                        }))
                })
            })
    }
}

/// Zed's avatar without a picture: a person in a small muted circle.
fn avatar(cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .flex_none()
        .size(prefs::scaled(AVATAR + 2.))
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(theme.transparent)
        .bg(theme.muted)
        .child(Icon::new(Lucide::User).xsmall().tone(IconTone::Muted))
}
