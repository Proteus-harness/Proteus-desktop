//! Generic interactive graph: local pan, zoom and node dragging.

use super::widget_action::WidgetAction;
use crate::declarative::graph::{Edge, Node};
use crate::ui::kit::ButtonLabel as _;
use crate::ui::{fade::faded, kit, kit::Pressable as _, prefs};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::{cell::Cell, collections::HashMap, rc::Rc, sync::Arc};

const NODE_WIDTH: f32 = 180.;
const NODE_HEIGHT: f32 = 64.;

type EdgeLine = (Point<f32>, Point<f32>, Hsla, bool, bool);
type EdgeFrame = (Rc<Vec<EdgeLine>>, bool);

fn paint_order(lines: &[EdgeLine], mixed: bool) -> impl Iterator<Item = &EdgeLine> {
    // Keep source order within each priority, with only one pass for uniform edges.
    lines.iter().filter(move |line| !mixed || !line.3).chain(
        mixed
            .then_some(lines)
            .into_iter()
            .flatten()
            .filter(|line| line.3),
    )
}

enum Drag {
    Pan(Point<Pixels>, Point<Pixels>),
    Node(String, Point<Pixels>, Point<f32>),
}

pub(super) struct Graph {
    nodes: Arc<Vec<Node>>,
    edges: Arc<Vec<Edge>>,
    offset: Point<Pixels>,
    zoom: f32,
    positions: HashMap<String, Point<f32>>,
    edge_frame: Option<([Hsla; 2], EdgeFrame)>,
    drag: Option<Drag>,
    area: Rc<Cell<Option<Bounds<Pixels>>>>,
    fit: bool,
    pub(super) action: WidgetAction,
}

impl Graph {
    pub fn new(nodes: Arc<Vec<Node>>, edges: Arc<Vec<Edge>>, action: WidgetAction) -> Self {
        Self {
            nodes,
            edges,
            offset: point(px(0.), px(0.)),
            zoom: 1.,
            positions: HashMap::new(),
            edge_frame: None,
            drag: None,
            area: Rc::default(),
            fit: true,
            action,
        }
    }
    pub fn set_data(
        &mut self,
        nodes: Arc<Vec<Node>>,
        edges: Arc<Vec<Edge>>,
        cx: &mut Context<Self>,
    ) {
        if self.nodes != nodes {
            // Move matching entries directly, so a large set of dragged cards
            // needs one node scan and no extra index of untouched cards.
            let present = |id: &str| nodes.iter().any(|node| node.id == id);
            if self.positions.len() >= 16 {
                let mut old = std::mem::take(&mut self.positions);
                for node in nodes.iter() {
                    if let Some((id, point)) = old.remove_entry(&node.id) {
                        self.positions.insert(id, point);
                        if old.is_empty() {
                            break;
                        }
                    }
                }
            } else {
                self.positions.retain(|id, _| present(id));
            }
            if matches!(&self.drag, Some(Drag::Node(id, ..)) if !present(id)) {
                self.drag = None;
            }
            if self.nodes.is_empty() && !nodes.is_empty() {
                self.fit = true;
            }
        } else if self.edges == edges {
            return;
        }
        self.nodes = nodes;
        self.edges = edges;
        self.edge_frame = None;
        cx.notify();
    }

    fn begin_node_drag(&mut self, index: usize, id: &str, start: Point<Pixels>) {
        // A retained hit target may outlive a graph update. Resolve its id
        // against the current nodes, using the painted index as a hint.
        let node = self
            .nodes
            .get(index)
            .filter(|node| node.id == id)
            .or_else(|| {
                let mut matches = self.nodes.iter().filter(|node| node.id == id);
                let first = matches.next()?;
                matches.next().is_none().then_some(first)
            });
        self.drag = node.map(|node| Drag::Node(node.id.clone(), start, self.position(node)));
    }

    fn position(&self, node: &Node) -> Point<f32> {
        self.positions
            .get(&node.id)
            .copied()
            .unwrap_or(point(node.x, node.y))
    }
    fn edge_lines(&self, border: Hsla, primary: Hsla) -> (Vec<EdgeLine>, bool) {
        if self.edges.is_empty() {
            return (Vec::new(), false);
        }

        let mut positions: HashMap<&str, (Point<f32>, bool)> =
            HashMap::with_capacity(self.nodes.len());
        let mut any_selected = false;
        for node in self.nodes.iter() {
            let (at, selected) = positions.entry(node.id.as_str()).or_default();
            // Duplicate ids still use the last position and count as selected
            // if any occurrence is selected.
            *at = self.position(node);
            *selected |= node.selected;
            any_selected |= node.selected;
        }

        let mut classes = 0u8;
        let lines = self
            .edges
            .iter()
            .filter_map(|edge| {
                let &(from, from_selected) = positions.get(edge.from.as_str())?;
                let &(to, to_selected) = positions.get(edge.to.as_str())?;
                let linked = from_selected || to_selected;
                classes |= 1 << u8::from(linked);
                let color = match (any_selected, linked) {
                    (false, _) => border,
                    (true, true) => primary,
                    (true, false) => border.opacity(0.35),
                };
                Some((from, to, color, linked, edge.from == edge.to))
            })
            .collect();
        (lines, classes == 3)
    }

    fn edge_frame(&mut self, border: Hsla, primary: Hsla) -> EdgeFrame {
        // Pan and zoom change only the later viewport transform.
        let key = [border, primary];
        if let Some((colors, frame)) = &self.edge_frame
            && *colors == key
        {
            return frame.clone();
        }
        let (lines, mixed) = self.edge_lines(border, primary);
        let frame = (Rc::new(lines), mixed);
        self.edge_frame = Some((key, frame.clone()));
        frame
    }

    fn zoom_at(&mut self, factor: f32, position: Option<Point<Pixels>>) {
        let Some(area) = self.area.get() else {
            return;
        };
        let at = position.unwrap_or(area.center()) - area.origin;
        let next = (self.zoom * factor).clamp(0.15, 3.);
        self.offset = at - (at - self.offset) * (next / self.zoom);
        self.zoom = next;
    }
    fn fit(&mut self) {
        let Some(area) = self.area.get() else {
            return;
        };
        if self.nodes.is_empty() {
            self.fit = false;
            return;
        }
        let (mut left, mut top) = (f32::MAX, f32::MAX);
        let (mut right, mut bottom) = (f32::MIN, f32::MIN);
        for node in self.nodes.iter() {
            let at = self.position(node);
            left = left.min(at.x);
            top = top.min(at.y);
            right = right.max(at.x + NODE_WIDTH);
            bottom = bottom.max(at.y + NODE_HEIGHT);
        }
        let (width, height) = (right - left + 64., bottom - top + 64.);
        let size = (f32::from(area.size.width), f32::from(area.size.height));
        self.zoom = (size.0 / width).min(size.1 / height).clamp(0.15, 1.);
        // Centers the bounding box of the nodes in the visible area.
        self.offset = point(
            px((size.0 - (right - left) * self.zoom) / 2. - left * self.zoom),
            px((size.1 - (bottom - top) * self.zoom) / 2. - top * self.zoom),
        );
        self.fit = false;
    }
}

impl Render for Graph {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.fit {
            self.fit();
        }
        let zoom = self.zoom;
        let offset = self.offset;
        let theme = cx.theme();
        let (border, background, muted, primary) = (
            theme.border,
            theme.background,
            theme.muted_foreground,
            theme.primary,
        );
        let (lines, mixed) = self.edge_frame(border, primary);
        let area = self.area.clone();
        let view = cx.entity_id();
        let edges = canvas(
            move |bounds, window, _| {
                // The initial fit needs measured bounds, not speculative redraws.
                if area.replace(Some(bounds)).is_none() {
                    window.on_next_frame(move |_, cx| cx.notify(view));
                }
            },
            move |bounds, _, window, _| {
                for (from, to, color, _, self_loop) in paint_order(&lines, mixed) {
                    paint_edge(
                        window,
                        bounds.origin + offset,
                        zoom,
                        *from,
                        *to,
                        *self_loop,
                        *color,
                    );
                }
            },
        )
        .absolute()
        .size_full();
        let nodes: Vec<_> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(index, node)| {
                let at = self.position(node);
                let (select, drag) = (node.id.clone(), node.id.clone());
                let accent = super::tone::tone_color(node.tone, cx);
                h_flex()
                    .id(SharedString::from(format!("graph-node-{}", node.id)))
                    .absolute()
                    .left(offset.x + px(at.x * zoom))
                    .top(offset.y + px(at.y * zoom))
                    .w(px(NODE_WIDTH * zoom))
                    .h(px(NODE_HEIGHT * zoom))
                    .rounded(px(6. * zoom))
                    .border_1()
                    .border_color(if node.selected { primary } else { border })
                    .bg(background)
                    .overflow_hidden()
                    .cursor_pointer()
                    .pressable(cx)
                    .when(node.dimmed, |node| node.opacity(0.4))
                    .child(div().w(px(4. * zoom)).h_full().bg(accent))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .px(px(8. * zoom))
                            .justify_center()
                            .child(
                                div()
                                    .text_size(px(12. * zoom))
                                    .font_semibold()
                                    .child(faded(node.label.as_str())),
                            )
                            .child(
                                div()
                                    .text_size(px(10. * zoom))
                                    .text_color(muted)
                                    .child(faded(node.subtitle.as_str())),
                            ),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            this.begin_node_drag(index, &drag, event.position);
                            cx.stop_propagation();
                        }),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.action.emit(select.clone().into(), cx);
                    }))
                    .into_any_element()
            })
            .collect();
        let graph = div()
            .id("extension-graph")
            .relative()
            .flex_1()
            .min_h(prefs::scaled(240.))
            .w_full()
            .overflow_hidden()
            .bg(background)
            .child(edges)
            .children(nodes)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, _| {
                    this.drag = Some(Drag::Pan(event.position, this.offset))
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                match &this.drag {
                    Some(Drag::Pan(start, offset)) => {
                        this.offset = *offset + (event.position - *start)
                    }
                    Some(Drag::Node(id, start, at)) => {
                        let delta = event.position - *start;
                        let next = *at
                            + point(
                                f32::from(delta.x) / this.zoom,
                                f32::from(delta.y) / this.zoom,
                            );
                        if let Some(position) = this.positions.get_mut(id) {
                            *position = next;
                        } else {
                            this.positions.insert(id.clone(), next);
                        }
                        this.edge_frame = None;
                    }
                    None => return,
                }
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let delta = event.delta.pixel_delta(px(16.));
                this.zoom_at((f32::from(delta.y) * 0.002).exp(), Some(event.position));
                cx.notify();
                cx.stop_propagation();
            }));
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        kit::button("graph-minus")
                            .small()
                            .faded_label("−")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.zoom_at(1. / 1.2, None);
                                cx.notify();
                            })),
                    )
                    .child(div().text_xs().child(format!("{:.0}%", zoom * 100.)))
                    .child(kit::button("graph-plus").small().faded_label("+").on_click(
                        cx.listener(|this, _, _, cx| {
                            this.zoom_at(1.2, None);
                            cx.notify();
                        }),
                    ))
                    .child(
                        kit::button("graph-fit")
                            .small()
                            .faded_label("Вписать")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.fit = true;
                                cx.notify();
                            })),
                    ),
            )
            .child(graph)
    }
}

/// Bezier from the source's right side to the target's left side, or top to
/// bottom when both sit in one column.
fn paint_edge(
    window: &mut Window,
    origin: Point<Pixels>,
    zoom: f32,
    from: Point<f32>,
    to: Point<f32>,
    self_loop: bool,
    color: Hsla,
) {
    let at = |x: f32, y: f32| point(origin.x + px(x * zoom), origin.y + px(y * zoom));
    let [start, control_a, control_b, end] = edge_curve(from, to, self_loop);
    let mut path = PathBuilder::stroke(px(1.5));
    path.move_to(at(start.0, start.1));
    path.cubic_bezier_to(
        at(end.0, end.1),
        at(control_a.0, control_a.1),
        at(control_b.0, control_b.1),
    );
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

/// Cubic points in graph coordinates, ordered from start to end.
fn edge_curve(from: Point<f32>, to: Point<f32>, self_loop: bool) -> [(f32, f32); 4] {
    if self_loop {
        // Keep the original bottom/top anchors, but run the curve around the
        // card. A neighbor flush with its right edge won't hide both ends.
        let middle = from.x + NODE_WIDTH / 2.;
        let outer = from.x + NODE_WIDTH + 64.;
        let bottom = from.y + NODE_HEIGHT;
        [
            (middle, bottom),
            (outer, bottom + 64.),
            (outer, from.y - 64.),
            (middle, from.y),
        ]
    } else if (to.x - from.x).abs() < 1. {
        let (top, bottom) = if from.y < to.y {
            (from, to)
        } else {
            (to, from)
        };
        let start = (top.x + NODE_WIDTH / 2., top.y + NODE_HEIGHT);
        let end = (bottom.x + NODE_WIDTH / 2., bottom.y);
        let bend = ((end.1 - start.1) / 2.).max(20.);
        [
            start,
            (start.0 + 30., start.1 + bend),
            (end.0 + 30., end.1 - bend),
            end,
        ]
    } else {
        let forward = to.x > from.x;
        let start = if forward {
            (from.x + NODE_WIDTH, from.y + NODE_HEIGHT / 2.)
        } else {
            (from.x, from.y + NODE_HEIGHT / 2.)
        };
        let end = if forward {
            (to.x, to.y + NODE_HEIGHT / 2.)
        } else {
            (to.x + NODE_WIDTH, to.y + NODE_HEIGHT / 2.)
        };
        let bend = ((end.0 - start.0).abs() / 2.).max(40.);
        let sign = if forward { 1. } else { -1. };
        [
            start,
            (start.0 + bend * sign, start.1),
            (end.0 - bend * sign, end.1),
            end,
        ]
    }
}

#[cfg(test)]
mod fit_tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn self_loop_stays_outside_the_card_between_distinct_anchors() {
        let at = point(12., -8.);
        let [a, b, c, d] = edge_curve(at, at, true);
        assert_eq!(a, (at.x + NODE_WIDTH / 2., at.y + NODE_HEIGHT));
        assert_eq!(d, (a.0, at.y));
        for i in 1..32 {
            let t = i as f32 / 32.;
            let u = 1. - t;
            let sample = |a, b, c, d| {
                u * u * u * a + 3. * u * u * t * b + 3. * u * t * t * c + t * t * t * d
            };
            let x = sample(a.0, b.0, c.0, d.0);
            let y = sample(a.1, b.1, c.1, d.1);
            assert!(x > at.x + NODE_WIDTH || y > at.y + NODE_HEIGHT || y < at.y);
        }
        // Distinct nodes can occupy the same position without forming a loop.
        assert_ne!(edge_curve(at, at, false), [a, b, c, d]);
    }

    #[::core::prelude::v1::test]
    fn empty_graph_quiesces_and_first_data_reenables_fit() {
        let cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            let graph = cx.new(|_| {
                Graph::new(
                    Arc::default(),
                    Arc::default(),
                    WidgetAction::new("select", |_, _, _| {}),
                )
            });
            graph.update(cx, |graph, cx| {
                graph.area.set(Some(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(500.), px(400.)),
                )));
                graph.fit();
                assert!(!graph.fit);
                let node = serde_json::from_value(
                    serde_json::json!({"id":"first","label":"First","subtitle":"", "x":0,"y":0}),
                )
                .unwrap();
                let nodes = Arc::new(vec![node]);
                let edges = Arc::default();
                graph.set_data(Arc::clone(&nodes), Arc::clone(&edges), cx);
                assert!(Arc::ptr_eq(&nodes, &graph.nodes));
                assert!(Arc::ptr_eq(&edges, &graph.edges));
                assert!(graph.fit);
                graph.fit();
                assert!(!graph.fit);

                graph.positions.insert("first".into(), point(10., 20.));
                let equal_nodes = Arc::new(nodes.as_ref().clone());
                let equal_edges = Arc::new(Vec::new());
                graph.set_data(equal_nodes, equal_edges, cx);
                assert!(Arc::ptr_eq(&nodes, &graph.nodes));
                assert!(Arc::ptr_eq(&edges, &graph.edges));
                assert_eq!(graph.position(&nodes[0]), point(10., 20.));
                graph.fit();
                assert_eq!(graph.zoom, 1.);
                assert_eq!(graph.offset, point(px(150.), px(148.)));

                graph.begin_node_drag(0, "first", point(px(0.), px(0.)));
                assert!(matches!(graph.drag, Some(Drag::Node(..))));
                for i in 0..64 {
                    graph.positions.insert(format!("old-{i}"), point(0., 0.));
                }
                let mut other = nodes[0].clone();
                other.id = "old-9".into();
                graph.set_data(Arc::new(vec![other]), Arc::default(), cx);
                assert_eq!(graph.positions.len(), 1);
                assert_eq!(graph.positions["old-9"], point(0., 0.));
                assert!(graph.drag.is_none());
                graph.set_data(Arc::default(), Arc::default(), cx);
                assert!(graph.positions.is_empty());
                assert!(graph.drag.is_none());
                graph.begin_node_drag(0, "first", point(px(0.), px(0.)));
                assert!(graph.drag.is_none());
                assert_eq!(nodes[0].id, "first");
            });
        });
    }
}
