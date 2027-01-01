//! Size compact badge popups from their captions. A virtual picker does not
//! lay out every option, and its width must stay stable while filtering.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

use crate::declarative::widget::{Direction, Gap, Node, PopupWidth, TextSize};
use crate::ui::prefs;

use super::super::cells;
use super::super::view::DeclarativeView;

#[derive(Default)]
pub(super) struct Width(Option<(Key, Pixels)>);

#[derive(PartialEq)]
struct Key {
    revision: u64,
    font: SharedString,
    mono: SharedString,
    rem: Pixels,
    scale: f32,
    limit: Pixels,
}

impl Key {
    #[cold]
    #[inline(never)]
    fn reuse_width(&self, width: Pixels, next: &Self) -> Option<Pixels> {
        if *self == *next {
            return Some(width);
        }
        if self.revision != next.revision
            || self.font != next.font
            || self.mono != next.mono
            || self.rem != next.rem
            || self.scale != next.scale
            || ![self.rem, self.limit, next.limit].into_iter().all(|v| {
                f32::from(v).is_finite() && v > px(0.)
            })
            || !self.scale.is_finite()
            || self.scale <= 0.
            || !f32::from(width).is_finite()
            || width < px(0.)
        {
            return None;
        }
        // All measured widths, padding and gaps are nonnegative. Below the
        // old cap, no subtree or label could have saturated early: this is
        // the exact natural width. A saturated result remains saturated at
        // any smaller cap (including an unmeasurable child). Keep the wider
        // witness when clamping for a temporary narrow window.
        (width < self.limit || next.limit <= self.limit).then(|| width.min(next.limit))
    }
}

// None selects the declared limit, both for an unmeasurable child and when
// no remaining sibling can affect the fitted width.
fn stack_width(
    direction: Direction,
    gap: Pixels,
    limit: Pixels,
    widths: impl Iterator<Item = Option<Pixels>>,
) -> Option<Pixels> {
    let mut width = px(0.);
    for (index, child) in widths.enumerate() {
        let child = child?;
        width = match direction {
            Direction::Row => width + child + if index == 0 { px(0.) } else { gap },
            Direction::Column => width.max(child),
        };
        if width >= limit {
            return None;
        }
    }
    Some(width)
}

fn uses_declared_width(root: &Node) -> bool {
    match root {
        Node::Stack {
            popup_layout: Some(layout),
            ..
        } => layout.width == PopupWidth::Fixed,
        // Compatibility with packages that used a transition to keep one width.
        Node::Stack { transition, .. } => transition.is_some(),
        _ => false,
    }
}

fn leaf_needs_caption_slack(node: &Node) -> bool {
    match node {
        Node::Stack { .. }
        | Node::Text { .. }
        | Node::Cells { legend: false, .. }
        | Node::Progress { label: None, .. } => false,
        Node::Button {
            label, icon, menu, ..
        } if label.is_empty() && icon.is_some() && menu.is_empty() => false,
        _ => true,
    }
}

// GPUI snaps the two p_1p5 insets separately. At 110%, each 6.6px inset
// takes 7px. Rounding the sum instead can wrap the last word of a caption.
fn padded_width(content: Pixels, rem: Pixels, snap: impl Fn(Pixels) -> Pixels) -> Pixels {
    content + snap(rem * 0.375) * 2.
}

fn measure_label_width(label: &str, limit: Pixels, mut measure: impl FnMut(&str) -> Pixels) -> Pixels {
    const MAX_LINE: usize = 1024;
    let mut remaining = label;
    let mut width = px(0.);
    while !remaining.is_empty() {
        if width >= limit {
            return limit;
        }
        // A line can fit only if its LF occurs within the byte cap plus
        // an optional CR. Do not scan a huge line just to reject it.
        let inspect = remaining.len().min(MAX_LINE + 2);
        let line = if let Some(end) = memchr::memchr(b'\n', &remaining.as_bytes()[..inspect]) {
            let line = &remaining[..end];
            remaining = &remaining[end + 1..];
            line.strip_suffix('\r').unwrap_or(line)
        } else if remaining.len() <= MAX_LINE {
            std::mem::take(&mut remaining)
        } else {
            return limit;
        };
        if line.len() > MAX_LINE {
            return limit;
        }
        width = width.max(measure(line));
    }
    width
}

impl Width {
    pub(super) fn fit(
        &mut self,
        state: &DeclarativeView,
        limit: Pixels,
        window: &Window,
        cx: &App,
    ) -> Pixels {
        let Some(root) = state.popup_tree() else {
            return limit;
        };
        if uses_declared_width(root) {
            return limit;
        }
        let theme = cx.theme();
        let key = Key {
            revision: state.root_revision,
            font: theme.font_family.clone(),
            mono: theme.mono_font_family.clone(),
            rem: window.rem_size(),
            scale: window.scale_factor(),
            limit,
        };
        if let Some((previous, width)) = &self.0 {
            if *previous == key {
                return *width;
            }
            if previous.revision == key.revision
                && let Some(width) = previous.reuse_width(*width, &key)
            {
                return width;
            }
        }
        let measure = Measure { window, key: &key };
        let mut caption_slack = false;
        let width = measure
            .node(root, &mut caption_slack)
            .map_or(limit, |content| {
                let slack = if caption_slack {
                    measure.normal("0000")
                } else {
                    px(0.)
                };
                padded_width(content + slack, key.rem, |width| window.pixel_snap(width)).min(limit)
            });
        self.0 = Some((key, width));
        width
    }
}

struct Measure<'a> {
    window: &'a Window,
    key: &'a Key,
}

// An untitled picker shows its placeholder only when it renders a search control.
fn picker_caption<'a>(title: Option<&'a str>, hint: &'a str, search: bool) -> Option<&'a str> {
    title.or_else(|| search.then_some(hint))
}

impl Measure<'_> {
    fn units(&self, value: f32) -> Pixels {
        prefs::scaled(value).to_pixels(self.key.rem)
    }

    fn label(&self, label: &str, size: TextSize, mono: bool, bold: bool) -> Pixels {
        let font_size = self.key.rem
            * match size {
                TextSize::Small => 0.75,
                TextSize::Normal => 0.875,
                TextSize::Large => 1.125,
            };
        let style = TextStyle {
            font_family: if mono {
                self.key.mono.clone()
            } else {
                self.key.font.clone()
            },
            font_weight: if bold || size == TextSize::Large {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            },
            ..Default::default()
        };
        measure_label_width(label, self.key.limit, |line| {
            let measured = self
                .window
                .text_system()
                .shape_line(line.into(), font_size, &[style.to_run(line.len())], None)
                .width()
                .ceil();
            // Native text measures in whole logical pixels. Allow the whole
            // result to fit even when its device width is fractional.
            (measured * self.key.scale).ceil() / self.key.scale
        })
    }

    fn normal(&self, label: &str) -> Pixels {
        self.label(label, TextSize::Normal, false, false)
    }

    fn node(&self, node: &Node, caption_slack: &mut bool) -> Option<Pixels> {
        let width = match node {
            Node::Stack {
                direction,
                gap,
                children,
                ..
            } => {
                let gap = self.key.rem
                    * match gap {
                        Gap::None => 0.,
                        Gap::Small => 0.375,
                        Gap::Medium => 0.75,
                        Gap::Large => 1.25,
                    };
                stack_width(
                    *direction,
                    self.window.pixel_snap(gap),
                    self.key.limit,
                    children.iter().map(|child| self.node(child, caption_slack)),
                )?
            }
            Node::Picker {
                title,
                placeholder,
                options,
                search,
                back_action,
                empty,
                ..
            } => {
                let title = picker_caption(title.as_deref(), placeholder, *search)
                    .map_or(px(0.), |caption| {
                        self.label(caption, TextSize::Normal, false, *search)
                    });
                let buttons = usize::from(*search) + usize::from(back_action.is_some());
                let header = title + self.units(28.) * buttons;
                let mut rows = if options.is_empty() {
                    self.normal(empty)
                } else {
                    px(0.)
                };
                // Options repeat their group heading. Its width is already
                // in the maximum for this pass, even across ungrouped options.
                let mut last_group = None;
                for option in options {
                    rows = rows.max(self.normal(&option.label));
                    if let Some(group) = option.group.as_deref()
                        && last_group != Some(group)
                    {
                        rows = rows.max(self.label(group, TextSize::Small, false, false));
                        last_group = Some(group);
                    }
                    if rows >= self.key.limit {
                        break;
                    }
                }
                (rows + self.key.rem).max(header).max(self.units(104.))
            }
            Node::Text {
                text, size, mono, ..
            } => self.label(text, *size, *mono, false),
            Node::Cells {
                columns,
                legend: false,
                segments,
            } => cells::grid_width(*columns, segments, |length| {
                self.window.pixel_snap(self.units(length))
            }),
            Node::Progress { label: None, .. } => self.units(104.),
            Node::Button {
                label, icon, menu, ..
            } => {
                let icons = usize::from(icon.is_some()) + usize::from(!menu.is_empty());
                let padding = if label.is_empty() { 10. } else { 20. };
                self.normal(label) + self.units(padding + 20. * icons as f32)
            }
            Node::Select { label, .. } | Node::Disclosure { label, .. } => {
                self.normal(label) + self.units(34.)
            }
            Node::Steps {
                options,
                selected,
                empty_label,
                ..
            } => {
                // Allow every thumb position to remain reachable.
                let track = self
                    .units(28. + 10. * options.len().saturating_sub(1) as f32)
                    .max(self.units(104.));
                if let (None, Some(label)) = (selected, empty_label) {
                    track.max(self.label(label, TextSize::Small, false, false))
                } else {
                    track
                }
            }
            Node::Divider {} => px(0.),
            _ => return None,
        };
        *caption_slack = *caption_slack || leaf_needs_caption_slack(node);
        Some(width.min(self.key.limit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[::core::prelude::v1::test]
    fn cap_only_resize_reuses_a_wider_witness_without_reusing_changed_measurements() {
        let key = |limit| Key {
            revision: 1,
            font: "font".into(),
            mono: "mono".into(),
            rem: px(16.),
            scale: 1.,
            limit: px(limit),
        };
        let measured = key(300.);
        // An exact natural width remains a witness even after shrinking.
        for limit in [100., 200., 300., 400.] {
            assert_eq!(
                measured.reuse_width(px(150.), &key(limit)),
                Some(px(150_f32.min(limit)))
            );
        }
        // An early saturation or an unknown child can only certify lower caps.
        assert_eq!(measured.reuse_width(px(300.), &key(200.)), Some(px(200.)));
        assert_eq!(measured.reuse_width(px(300.), &key(300.)), Some(px(300.)));
        assert_eq!(measured.reuse_width(px(300.), &key(301.)), None);
        for limit in [0., -1., f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
            assert_eq!(measured.reuse_width(px(150.), &key(limit)), None);
        }
        let mut changed = key(200.);
        changed.revision += 1;
        assert_eq!(measured.reuse_width(px(150.), &changed), None);
        changed = key(200.);
        changed.font = "different".into();
        assert_eq!(measured.reuse_width(px(150.), &changed), None);
        changed = key(200.);
        changed.mono = "different".into();
        assert_eq!(measured.reuse_width(px(150.), &changed), None);
        changed = key(200.);
        changed.rem = px(17.);
        assert_eq!(measured.reuse_width(px(150.), &changed), None);
        changed = key(200.);
        changed.scale = 2.;
        assert_eq!(measured.reuse_width(px(150.), &changed), None);
        for scale in [0., -1., f32::INFINITY, f32::NAN] {
            changed = key(200.);
            changed.scale = scale;
            assert_eq!(measured.reuse_width(px(150.), &changed), None);
        }
    }

    #[::core::prelude::v1::test]
    fn bounded_label_width_keeps_exact_lines_and_measurement_order() {
        let mut fixtures = vec![
            String::new(), "\n".into(), "\r".into(), "\r\n".into(),
            "a\r".into(), "a\r\n".into(), "a\n\n".into(),
            "a\r\r\n".into(), "🦀\r\nx".into(), "текст\n".into(),
            "\r\n\r\n".into(), "abc".into(),
        ];
        for n in [1023, 1024, 1025, 1026, 1027] {
            for ending in ["", "\n", "\r", "\r\n", "\nshort", "\r\nnext\r\n"] {
                fixtures.push("x".repeat(n) + ending);
            }
        }
        fixtures.push("🦀".repeat(256) + "\r\n");
        fixtures.push("🦀".repeat(257) + "\r\n");
        fixtures.push("x".repeat(1024 * 1024));
        fixtures.push("x".repeat(1000) + "\r\n" + &"x".repeat(1024 * 1024));
        for label in fixtures {
            for limit in [px(0.), px(1.), px(20.), px(1024.), px(2000.)] {
                let mut expected_lines = Vec::new();
                let expected = label.lines().try_fold(px(0.), |width, line| {
                    if width >= limit || line.len() > 1024 {
                        return Err(limit);
                    }
                    expected_lines.push(line.to_owned());
                    Ok(width.max(px(line.len() as f32)))
                }).unwrap_or_else(|limit| limit);
                let mut actual_lines = Vec::new();
                let actual = measure_label_width(&label, limit, |line| {
                    actual_lines.push(line.to_owned());
                    px(line.len() as f32)
                });
                assert_eq!(actual, expected);
                assert_eq!(actual_lines, expected_lines);
            }
        }
    }

    #[::core::prelude::v1::test]
    fn saturated_stacks_do_not_measure_remaining_siblings() {
        for (direction, limit) in [(Direction::Row, 35.), (Direction::Column, 20.)] {
            let widths = [Some(px(10.)), Some(px(20.))]
                .into_iter()
                .chain(std::iter::once_with(|| panic!("already at the limit")));
            assert_eq!(stack_width(direction, px(5.), px(limit), widths), None);
        }
        let widths = [Some(px(10.)), Some(px(20.))];
        assert_eq!(
            stack_width(Direction::Row, px(5.), px(36.), widths.into_iter()),
            Some(px(35.))
        );
    }

    #[::core::prelude::v1::test]
    fn text_and_legendless_grids_fit_without_control_slack() {
        for leaf in [
            json!({"type":"text", "text":"Caption"}),
            json!({"type":"cells", "columns":16, "legend":false, "segments":[]}),
        ] {
            assert!(!leaf_needs_caption_slack(
                &serde_json::from_value(leaf).unwrap()
            ));
        }
        let button = json!({"type":"button", "label":"Refresh", "action":"refresh"});
        assert!(leaf_needs_caption_slack(
            &serde_json::from_value(button).unwrap()
        ));
    }

    #[::core::prelude::v1::test]
    fn scaled_popup_keeps_both_insets_and_the_full_text_width() {
        let rem = px(16. * 1.1);
        let full = padded_width(px(181.), rem, |width| width.round());
        assert_eq!(full, px(195.));
        assert_eq!(full - px(7.) * 2., px(181.));
    }

    #[::core::prelude::v1::test]
    fn an_unlabelled_meter_and_refresh_icon_need_no_extra_caption_space() {
        for leaf in [
            json!({"type":"button","label":"","icon":"refresh-cw","action":"refresh"}),
            json!({"type":"text","text":"7 дн. · осталось 11% · сброс через 5 дн. 4 ч 10 мин"}),
            json!({"type":"progress","value":11,"max":100}),
        ] {
            assert!(!leaf_needs_caption_slack(
                &serde_json::from_value(leaf).unwrap()
            ));
        }
    }

    #[::core::prelude::v1::test]
    fn picker_width_only_measures_its_visible_caption() {
        assert_eq!(picker_caption(None, "search", false), None);
        assert_eq!(picker_caption(None, "search", true), Some("search"));
        assert_eq!(picker_caption(Some("page"), "search", false), Some("page"));
        assert_eq!(picker_caption(Some("page"), "search", true), Some("page"));
    }

    #[::core::prelude::v1::test]
    fn an_explicit_popup_width_does_not_follow_the_transition() {
        let mut wire = json!({"type": "stack", "transition": "page"});
        let root = serde_json::from_value(wire.clone()).unwrap();
        assert!(uses_declared_width(&root));

        wire["popup_layout"] = json!({"width": "fit_content"});
        let root = serde_json::from_value(wire.clone()).unwrap();
        assert!(!uses_declared_width(&root));

        wire["transition"] = serde_json::Value::Null;
        wire["popup_layout"] = json!({"width": "fixed"});
        let root = serde_json::from_value(wire).unwrap();
        assert!(uses_declared_width(&root));
    }
}
