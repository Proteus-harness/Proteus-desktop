//! Size compact badge popups from their captions. A virtual picker does not
//! lay out every option, and its width must stay stable while filtering.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

use crate::declarative::widget::{Direction, Gap, Node, PopupWidth, TextSize};
use crate::ui::prefs;

use super::super::cells;
use super::super::view::DeclarativeView;

#[derive(Default)]
pub(in super::super) struct Width(Option<(Key, Pixels)>);

#[derive(PartialEq)]
struct Key {
    view: EntityId,
    revision: u64,
    font: SharedString,
    mono: SharedString,
    rem: Pixels,
    limit: Pixels,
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

fn needs_caption_slack(node: &Node) -> bool {
    match node {
        Node::Stack { children, .. } => children.iter().any(needs_caption_slack),
        Node::Text { .. } | Node::Cells { legend: false, .. } => false,
        _ => true,
    }
}

impl Width {
    pub(in super::super) fn fit(
        &mut self,
        view: &Entity<DeclarativeView>,
        limit: Pixels,
        window: &Window,
        cx: &App,
    ) -> Pixels {
        let state = view.read(cx);
        let Some(root) = state.popup_tree() else {
            return limit;
        };
        if uses_declared_width(root) {
            return limit;
        }
        let theme = cx.theme();
        let key = Key {
            view: view.entity_id(),
            revision: state.root_revision,
            font: theme.font_family.clone(),
            mono: theme.mono_font_family.clone(),
            rem: window.rem_size(),
            limit,
        };
        if let Some((previous, width)) = &self.0
            && *previous == key
        {
            return *width;
        }
        let measure = Measure { window, key: &key };
        let width = measure.node(root).map_or(limit, |content| {
            let slack = if needs_caption_slack(root) {
                measure.normal("0000")
            } else {
                px(0.)
            };
            (content + key.rem * 0.75 + slack).min(limit)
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
        label.lines().fold(px(0.), |width, line| {
            if width >= self.key.limit || line.len() > 1024 {
                return self.key.limit;
            }
            width.max(
                self.window
                    .text_system()
                    .shape_line(line.into(), font_size, &[style.to_run(line.len())], None)
                    .width()
                    .ceil(),
            )
        })
    }

    fn normal(&self, label: &str) -> Pixels {
        self.label(label, TextSize::Normal, false, false)
    }

    fn node(&self, node: &Node) -> Option<Pixels> {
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
                    gap,
                    self.key.limit,
                    children.iter().map(|child| self.node(child)),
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
            } => self.units(cells::grid_width(*columns, segments)),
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
        Some(width.min(self.key.limit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
        let mut wire = json!({"type":"stack", "children":[
            {"type":"text", "text":"Caption"},
            {"type":"cells", "columns":16, "legend":false, "segments":[]}
        ]});
        assert!(!needs_caption_slack(
            &serde_json::from_value(wire.clone()).unwrap()
        ));
        wire["children"][1] = json!({"type":"button", "label":"Refresh", "action":"refresh"});
        assert!(needs_caption_slack(&serde_json::from_value(wire).unwrap()));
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
