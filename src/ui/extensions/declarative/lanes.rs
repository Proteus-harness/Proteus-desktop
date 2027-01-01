// Адаптировано из Zed: crates/git_ui/src/git_graph.rs (table_rows, render_ref_chip)
//! A virtualized graph table. Processes supply columns and data; the native
//! control owns layout, resizing, visibility, selection and keyboard.
use super::lanes_paint::{self, LANE, LEFT};
use super::rows::{Kind, Rows};
use crate::declarative::control::MenuItem;
use crate::declarative::lanes::{Column, ColumnKind, Row};
use crate::tabs::Axis;
use crate::ui::context::RightClickMenu as _;
use crate::ui::fade::faded;
use crate::ui::tip::Tip as _;
use crate::ui::{divider, drag, prefs};
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::rc::{Rc, Weak};
use std::sync::Arc;

pub(super) type Lanes = Rows<LaneRows>;
#[derive(Default)]
pub(super) struct LaneRows {
    lanes: usize,
    columns: Rc<[Column]>,
    weights: Vec<f32>,
    visible: Vec<bool>,
}
#[derive(Clone)]
struct ColumnDrag {
    owner: EntityId,
    columns: Weak<[Column]>,
    index: usize,
}
impl Render for ColumnDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
impl Lanes {
    pub fn set_columns(&mut self, columns: &[Column], cx: &mut Context<Self>) {
        if self.kind.columns.as_ref() == columns {
            return;
        }
        self.kind.columns = Rc::from(columns);
        self.kind.weights = columns.iter().map(|c| c.weight).collect();
        self.kind.visible = vec![true; columns.len()];
        cx.notify();
    }
}
impl LaneRows {
    /// The extension can replace the schema while an old menu or drag is alive.
    fn same_columns(&self, columns: &Weak<[Column]>) -> bool {
        columns.ptr_eq(&Rc::downgrade(&self.columns))
    }

    fn total(&self) -> f32 {
        let sum: f32 = self
            .weights
            .iter()
            .zip(&self.visible)
            .filter(|(_, v)| **v)
            .map(|(w, _)| w)
            .sum();
        if sum > 0. { sum } else { 0.01 }
    }
    fn visible_columns(&self) -> impl DoubleEndedIterator<Item = (usize, &Column)> {
        self.columns
            .iter()
            .enumerate()
            .filter(|(i, _)| self.visible[*i])
    }

    fn slots(&self) -> impl Iterator<Item = (usize, &Column, f32)> {
        let total = self.total();
        self.visible_columns()
            .map(move |(i, column)| (i, column, self.weights[i] / total))
    }

    fn grips(&self) -> impl Iterator<Item = (usize, f32)> {
        let total = self.total();
        let mut columns = self.visible_columns();
        // A separator only belongs between two visible columns.
        let _ = columns.next_back();
        // Match the initial value and order of f32::sum used for a column prefix.
        let mut left = -0.0_f32;
        columns.map(move |(i, _)| {
            left += self.weights[i];
            (i, left / total)
        })
    }

    fn slot(i: usize, width: f32, cx: &App) -> Stateful<Div> {
        div()
            .id(("graph-column", i))
            .relative()
            .flex_none()
            .min_w_0()
            .h_full()
            .w(relative(width))
            .border_r_1()
            .border_color(cx.theme().border.opacity(0.6))
            .overflow_hidden()
    }
    fn graph(&self, row: &Arc<Row>, cx: &App) -> Div {
        let painted = Arc::clone(row);
        let graph = canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                lanes_paint::paint(bounds, &painted, window, prefs::scale(cx))
            },
        )
        .flex_none()
        .h_full()
        .w(prefs::scaled(LEFT * 2. + self.lanes as f32 * LANE));
        h_flex()
            .size_full()
            .justify_end()
            .gap_1()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .pl_2()
                    .gap_1()
                    .overflow_hidden()
                    .children(row.refs.iter().enumerate().map(|(i, chip)| {
                        let color = super::tone::tone_color(chip.tone, cx);
                        div()
                            .id(("lane-ref", i))
                            .min_w_0()
                            .px_1()
                            .rounded(prefs::scaled(3.))
                            .border_1()
                            .border_color(cx.theme().transparent)
                            .bg(color.opacity(0.08))
                            .text_xs()
                            .text_color(color)
                            .child(crate::ui::fade::caption("ref-name", chip.label.as_str()))
                    })),
            )
            .child(graph)
    }
}
// Process frames pass lanes::check before they can mount this control. A
// validated width of LANES is the exact maximum, even when later rows
// contain still more segments. Leave ordinary small frames on the original
// reduction instead of testing every row for saturation.
fn measured_width(rows: &[Arc<Row>]) -> usize {
    if rows.len() < 512 {
        return rows.iter().map(|r| r.width()).max().unwrap_or(1);
    }
    let mut maximum = 1;
    for row in rows {
        let width = row.width();
        if width == crate::declarative::lanes::LANES {
            return width;
        }
        maximum = maximum.max(width);
    }
    maximum
}

impl Kind for LaneRows {
    type Row = Row;
    const NAME: &'static str = "extension-lanes";
    const MOVED: Option<&'static str> = Some("select");
    const SCROLL: ScrollStrategy = ScrollStrategy::Nearest;
    fn id(row: &Row) -> &str {
        &row.id
    }
    fn selected(row: &Row) -> bool {
        row.selected
    }
    fn menu(row: &Row) -> &[MenuItem] {
        &row.menu
    }
    fn clicked(count: usize) -> &'static str {
        if count > 1 { "open" } else { "select" }
    }
    fn measure(&mut self, rows: &[Arc<Row>]) {
        self.lanes = measured_width(rows);
    }
    fn draw(&self, row: &Arc<Row>, index: usize, ring: bool, cx: &App) -> Stateful<Div> {
        h_flex()
            .id(("lanes-row", index))
            .relative()
            .w_full()
            .h(crate::ui::kit::compact_row_height())
            .text_sm()
            .cursor_pointer()
            .group("graph-selection")
            .child(crate::ui::selection::background(
                row.selected,
                false,
                "graph-selection",
                true,
                cx,
            ))
            .children(self.slots().map(|(i, column, width)| {
                let cell = Self::slot(i, width, cx);
                if column.kind == ColumnKind::Graph {
                    return cell.child(self.graph(row, cx));
                }
                let text = row.cells.get(i).map(String::as_str).unwrap_or_default();
                let content = h_flex()
                    .size_full()
                    .gap_1p5()
                    .px_2()
                    .min_w_0()
                    .when(column.kind == ColumnKind::Mono, |r| {
                        r.font_family(cx.theme().mono_font_family.clone()).text_xs()
                    })
                    .when(column.kind == ColumnKind::Person, |r| {
                        r.child(super::person::avatar(text, row.github_user_id, 16.))
                    })
                    .child(
                        div()
                            .min_w_0()
                            .child(crate::ui::fade::caption("cell-caption", text)),
                    );
                cell.child(content)
            }))
            .when(ring, |r| r.child(crate::ui::selection::focus(cx)))
            .when_some(row.hint.as_deref(), |r, hint| r.tip_text(hint))
    }
    fn frame(&self, frame: Stateful<Div>, cx: &Context<Lanes>) -> Stateful<Div> {
        frame
            .relative()
            .on_drag_move::<ColumnDrag>(cx.listener(
                |this, event: &DragMoveEvent<ColumnDrag>, _, cx| {
                    let drag = event.drag(cx);
                    if drag.owner != cx.entity_id() || !this.kind.same_columns(&drag.columns) {
                        return;
                    }
                    let i = drag.index;
                    let Some(j) =
                        ((i + 1)..this.kind.columns.len()).find(|j| this.kind.visible[*j])
                    else {
                        return;
                    };
                    let total = this.kind.total();
                    let before: f32 = this.kind.weights[..i]
                        .iter()
                        .zip(&this.kind.visible[..i])
                        .filter(|(_, v)| **v)
                        .map(|(w, _)| w)
                        .sum();
                    let pair = this.kind.weights[i] + this.kind.weights[j];
                    let width = event.bounds.size.width.as_f32();
                    if width <= 0. {
                        return;
                    }
                    let min = (48. * prefs::scale(cx) / width * total).min(pair / 2.);
                    let at = (event.event.position.x - event.bounds.left()).as_f32() / width
                        * total
                        - before;
                    this.kind.weights[i] = at.clamp(min, pair - min);
                    this.kind.weights[j] = pair - this.kind.weights[i];
                    cx.notify();
                },
            ))
            .children(self.grips().map(|(i, left)| {
                column_grip(cx.entity_id(), Rc::downgrade(&self.columns), i, cx)
                    .left(relative(left))
                    .ml(prefs::scaled(-1.))
            }))
    }
    fn header(&self, cx: &mut Context<Lanes>) -> Option<AnyElement> {
        let view = cx.weak_entity();
        let header = h_flex()
            .id("graph-columns")
            .w_full()
            .flex_none()
            .h(prefs::scaled(32.))
            .border_b_1()
            .border_color(cx.theme().border)
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .children(self.slots().map(|(i, c, width)| {
                Self::slot(i, width, cx)
                    .child(h_flex().size_full().px_2().child(faded(c.label.as_str())))
            }));
        Some(
            header
                .right_click_menu(move |menu, _, cx| {
                    let Some(owner) = view.upgrade() else {
                        return menu;
                    };
                    let rows = &owner.read(cx).kind;
                    let schema = Rc::downgrade(&rows.columns);
                    rows.columns.iter().enumerate().fold(menu, |menu, (i, c)| {
                        let view = view.clone();
                        let columns = schema.clone();
                        menu.item(
                            PopupMenuItem::new(c.label.clone())
                                .checked(rows.visible[i])
                                .disabled(c.kind == ColumnKind::Graph)
                                .on_click(move |_, _, cx| {
                                    let _ = view.update(cx, |v, cx| {
                                        if v.kind.same_columns(&columns) {
                                            v.kind.visible[i] = !v.kind.visible[i];
                                            cx.notify();
                                        }
                                    });
                                }),
                        )
                    })
                })
                .trigger_style(StyleRefinement::default().w_full().flex_none())
                .into_any_element(),
        )
    }
}

fn column_grip(owner: EntityId, columns: Weak<[Column]>, index: usize, cx: &App) -> Div {
    let name = SharedString::from(format!("column-divider-{owner:?}-{index}"));
    let grip = divider::grip(name.clone(), Axis::Row, cx)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation())
        .on_drag(
            ColumnDrag {
                owner,
                columns,
                index,
            },
            move |d, _, _, cx| {
                drag::start(name.clone(), cx);
                cx.new(|_| d.clone())
            },
        );
    divider::resizable(Axis::Row, grip, cx)
        .absolute()
        .top_0()
        .bottom_0()
}

#[cfg(test)]
mod tests {
    use super::{Kind, LaneRows, measured_width};
    use crate::declarative::widget::Node;
    use serde_json::{Value, json};
    use std::sync::Arc;

    fn graph_rows(count: usize, widest: Option<usize>, invalid: Option<usize>) -> Node {
        let rows: Vec<Value> = (0..count)
            .map(|index| {
                let edge = if widest == Some(index) { 63 } else { 7 };
                let lane = if invalid == Some(index) {
                    64
                } else {
                    index % 8
                };
                json!({
                    "id": format!("c-{index}"), "label": "Commit",
                    "lane": lane, "color": index % 8,
                    "up": [{"from":edge,"to":0,"color":1}],
                    "down": [{"from":0,"to":edge,"color":1}],
                    "cells": [""],
                })
            })
            .collect();
        serde_json::from_value(json!({
            "type":"lanes", "id":"graph", "action":"graph_log",
            "columns":[{"label":"Graph","kind":"graph","weight":1}],
            "rows":rows
        }))
        .unwrap()
    }

    #[test]
    fn large_validated_lane_frames_have_the_same_exact_width() {
        for count in [0_usize, 1, 100, 511, 512, 513, 3200] {
            for widest in [None, Some(0), Some(count / 2), count.checked_sub(1)] {
                let node = graph_rows(count, widest, None);
                node.validate().unwrap();
                let Node::Lanes { rows, .. } = node else {
                    panic!("expected lanes");
                };
                let expected = rows.iter().map(|row| row.width()).max().unwrap_or(1);
                assert_eq!(measured_width(&rows), expected);
                let mut lane_rows = LaneRows::default();
                lane_rows.measure(&rows);
                assert_eq!(lane_rows.lanes, expected);
            }
        }
    }

    #[test]
    fn max_width_does_not_allow_later_invalid_lanes_into_rendering() {
        let node = graph_rows(512, Some(0), Some(511));
        assert!(
            node.validate()
                .unwrap_err()
                .to_string()
                .contains("lanes must be below 64")
        );
        let Node::Lanes { rows, .. } = &node else {
            panic!("expected lanes");
        };
        let mut rows = rows.as_ref().clone();
        let last = Arc::make_mut(&mut rows[511]);
        last.lane = 0;
        last.down[0].to = 64;
        let valid = graph_rows(512, Some(0), None);
        let Node::Lanes { columns, .. } = &valid else {
            panic!("expected lanes");
        };
        assert!(crate::declarative::lanes::check(columns, &rows).is_err());
    }

    #[test]
    fn visible_columns_fill_the_width_even_with_small_weights() {
        let mut lanes = LaneRows {
            weights: vec![0.001, 0.002, 1.],
            visible: vec![true, true, false],
            ..Default::default()
        };
        assert!((lanes.weights[0] / lanes.total() - 1. / 3.).abs() < 1e-6);
        assert!((lanes.weights[1] / lanes.total() - 2. / 3.).abs() < 1e-6);

        lanes.visible[0] = false;
        assert_eq!(lanes.weights[1] / lanes.total(), 1.);
        assert_eq!(LaneRows::default().total(), 0.01);
    }
}
