//! Exercise actual InlineFlow requests, Taffy retention, prepaint and paint.
//! Fresh windows are geometry oracles; the counter counts real flow layouts.

use super::*;
use crate::text::inline::test_fonts::{BODY, MONO, WideMonoTextSystem};
use gpui::{Context, Render, TestApp, TestAppWindow, div};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[derive(Clone)]
struct Spec {
    text: SharedString,
    state: Arc<Mutex<InlineState>>,
    width: Pixels,
    offset: Pixels,
    font_size: Pixels,
    nowrap: bool,
    image: Option<ImageSource>,
    object: Option<(Arc<AtomicUsize>, Arc<AtomicUsize>)>,
}

impl Spec {
    fn new(text: &str, width: f32) -> Self {
        Self {
            text: text.to_owned().into(),
            state: Arc::default(),
            width: px(width),
            offset: Pixels::ZERO,
            font_size: px(16.),
            nowrap: false,
            image: None,
            object: None,
        }
    }

    fn items(&self) -> Vec<InlineFlowItem> {
        let highlights = self
            .text
            .find("code")
            .map(|start| {
                (
                    start..start + 4,
                    InlineHighlight {
                        font_family: Some(MONO.into()),
                        font_size_scale: Some(0.875),
                        code_style: Some(Arc::default()),
                        ..Default::default()
                    },
                )
            })
            .into_iter()
            .collect();
        let mut items = vec![InlineFlowItem::Text {
            state: self.state.clone(),
            text: self.text.clone(),
            links: Arc::default(),
            highlights,
            backgrounds: vec![],
            reveal: None,
        }];
        if let Some(source) = &self.image {
            items.push(InlineFlowItem::Image {
                source: source.clone(),
                link: None,
                title: String::new(),
                alt: SharedString::default(),
                vertical_align: VerticalAlign::default(),
                span: None,
                width: None,
                height: None,
            });
        }
        if let Some((width, builds)) = &self.object {
            let width = width.clone();
            let builds = builds.clone();
            items.push(InlineFlowItem::Object {
                text: "object".into(),
                id: 0,
                renderer: Arc::new(move |_, _, _| {
                    builds.fetch_add(1, Relaxed);
                    Some(
                        crate::text::InlineElement::new(
                            div()
                                .w(px(width.load(Relaxed) as f32))
                                .h(px(18.))
                                .bg(gpui::rgb(0x2468ab)),
                        )
                        .with_baseline(px(12.)),
                    )
                }),
                accessibility_label: "object".into(),
                selected: Arc::default(),
                style: Default::default(),
                link: None,
            });
        }
        items
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Piece {
    kind: u8,
    item: usize,
    bounds: Bounds<Pixels>,
    text: SharedString,
    range: Range<usize>,
    font_size: Pixels,
    selection: Option<Bounds<Pixels>>,
}

#[derive(Clone, Debug, PartialEq)]
struct Geometry {
    bounds: Bounds<Pixels>,
    pieces: Vec<Piece>,
    empty_lines: Vec<(usize, Bounds<Pixels>)>,
}

struct Record {
    geometry: Geometry,
    frame_owner: usize,
    sink: usize,
    carried: Option<Rc<FlowMeasureInputs>>,
    clipped: Vec<Range<usize>>,
    recording_row: bool,
}

struct Observed {
    inner: InlineFlow,
    records: Rc<RefCell<Vec<Record>>>,
}

impl Element for Observed {
    type RequestLayoutState = InlineFlowLayoutState;
    type PrepaintState = Vec<FlowPaintItem>;
    fn id(&self) -> Option<ElementId> {
        self.inner.id()
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.inner.request_layout(id, inspector, window, cx)
    }
    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let painted = self
            .inner
            .prepaint(id, inspector, bounds, state, window, cx);
        let layout = state
            .current
            .borrow()
            .clone()
            .expect("the current element has paint data");
        let pieces = layout
            .fragments
            .iter()
            .map(|fragment| match fragment {
                PositionedFragment::Text {
                    item_ix,
                    origin,
                    size,
                    text,
                    source_range,
                    font_size,
                    selection_bounds,
                    ..
                } => Piece {
                    kind: 0,
                    item: *item_ix,
                    bounds: Bounds::new(*origin, *size),
                    text: text.clone(),
                    range: source_range.clone(),
                    font_size: *font_size,
                    selection: Some(*selection_bounds),
                },
                PositionedFragment::Image {
                    item_ix,
                    origin,
                    size,
                } => Piece {
                    kind: 1,
                    item: *item_ix,
                    bounds: Bounds::new(*origin, *size),
                    text: "".into(),
                    range: 0..0,
                    font_size: px(0.),
                    selection: None,
                },
                PositionedFragment::Object {
                    item_ix,
                    origin,
                    object,
                    selection_bounds,
                } => Piece {
                    kind: 2,
                    item: *item_ix,
                    bounds: Bounds::new(*origin, object.metrics.size),
                    text: "".into(),
                    range: 0..0,
                    font_size: px(0.),
                    selection: Some(*selection_bounds),
                },
            })
            .collect();
        self.records.borrow_mut().push(Record {
            geometry: Geometry {
                bounds,
                pieces,
                empty_lines: layout.empty_lines.clone(),
            },
            frame_owner: Rc::as_ptr(&state.frame_state) as usize,
            sink: Rc::as_ptr(&state.current) as usize,
            carried: state.carried.clone(),
            recording_row: window.retained_list_row_region().is_some(),
            clipped: painted
                .iter()
                .filter_map(|item| match &item.element {
                    FlowLeaf::ClippedText { range, .. } => Some(range.clone()),
                    _ => None,
                })
                .collect(),
        });
        painted
    }
    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        painted: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.inner
            .paint(id, inspector, bounds, state, painted, window, cx)
    }
}

struct Probe {
    specs: Vec<Spec>,
    alias: bool,
    records: Rc<RefCell<Vec<Record>>>,
}

impl Render for Probe {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.records.borrow_mut().clear();
        let children = self
            .specs
            .iter()
            .enumerate()
            .map(|(ix, spec)| {
                let mut parent = div()
                    .relative()
                    .top(spec.offset)
                    .w(spec.width)
                    .font_family(BODY)
                    .text_size(spec.font_size)
                    .line_height(px(23.3));
                if spec.nowrap {
                    parent = parent.whitespace_nowrap();
                }
                let parent = parent.child(Observed {
                    inner: InlineFlow::new("flow", spec.items(), None),
                    records: self.records.clone(),
                });
                if self.alias {
                    parent.into_any_element()
                } else {
                    parent.id(("document", ix)).into_any_element()
                }
            })
            .collect::<Vec<_>>();
        div().children(children)
    }
}

fn open(app: &mut TestApp, specs: &[Spec], alias: bool) -> TestAppWindow<Probe> {
    let mut window = app.open_window(|_, _| Probe {
        specs: specs.to_vec(),
        alias,
        records: Rc::default(),
    });
    // TestPlatform defaults to scale 2. Set the same initial scale for the
    // retained window and the fresh oracle before comparing exact pixels.
    window.simulate_scale_factor_change(1.);
    window
}

fn draw(window: &mut TestAppWindow<Probe>) -> Vec<Geometry> {
    window.update(|_, _, cx| cx.notify());
    window.draw();
    window.read(|probe, _| {
        probe
            .records
            .borrow()
            .iter()
            .map(|record| record.geometry.clone())
            .collect()
    })
}

fn fresh(app: &mut TestApp, specs: &[Spec], alias: bool, scale: f32) -> Vec<Geometry> {
    let mut window = open(app, specs, alias);
    window.simulate_scale_factor_change(scale);
    draw(&mut window);
    app.run_until_parked();
    draw(&mut window)
}

fn layouts() -> usize {
    FLOW_LAYOUTS.with(|count| count.get())
}

const PARAGRAPH: &str = "body code Привет e\u{301} words spread across a paragraph. ";

#[test]
fn clipped_flow_fragments_leave_and_reenter_a_warm_viewport() {
    let mut app = TestApp::with_text_system(Arc::new(WideMonoTextSystem));
    app.update(crate::init);
    let specs = [Spec::new(&PARAGRAPH.repeat(150), 130.)];
    let mut window = open(&mut app, &specs, false);
    draw(&mut window);
    let before = draw(&mut window);
    let clipped = window.read(|probe, _| probe.records.borrow()[0].clipped.clone());
    assert!(clipped.len() > before[0].pieces.len() / 2);
    assert!(!clipped.iter().any(|range| range.contains(&0)));
    let first_hidden = clipped[0].clone();

    // Move that exact row into the viewport without changing its wrap width.
    let row = before[0]
        .pieces
        .iter()
        .find(|piece| piece.range == first_hidden)
        .unwrap();
    window.update(|probe, _, cx| {
        probe.specs[0].offset = -row.bounds.top() + px(30.);
        cx.notify();
    });
    draw(&mut window);
    draw(&mut window);
    window.read(|probe, _| {
        let records = probe.records.borrow();
        assert!(records[0].clipped.iter().any(|range| range.contains(&0)));
        assert!(!records[0].clipped.contains(&first_hidden));
        assert_eq!(records[0].geometry.pieces, before[0].pieces);
    });
}

/// A long linked paragraph is one virtual row. Once its layer records it,
/// scrolling into the middle can replay that row without running its leaves.
#[test]
fn retained_inline_flow_records_hidden_fragments_and_their_link_targets() {
    use gpui::{AppContext as _, ListAlignment, ListState, MouseButton};
    struct Page {
        spec: Spec,
        list: ListState,
        records: Rc<RefCell<Vec<Record>>>,
        clicks: Arc<AtomicUsize>,
    }
    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let spec = self.spec.clone();
            let records = self.records.clone();
            let clicks = self.clicks.clone();
            div().size_full().bg(gpui::rgb(0xffffff)).child(
                gpui::list(self.list.clone(), move |ix, _, _| {
                    if ix != 0 {
                        return div().h(px(40.)).into_any_element();
                    }
                    let mut items = spec.items();
                    let InlineFlowItem::Text { links, .. } = &mut items[0] else {
                        unreachable!()
                    };
                    let start = spec.text.find("target").unwrap();
                    *links = Arc::from([(
                        start..start + 6,
                        LinkMark {
                            url: "test:target".into(),
                            ..Default::default()
                        },
                    )]);
                    let clicks = clicks.clone();
                    div()
                        .w(px(220.))
                        .font_family(BODY)
                        .text_size(px(16.))
                        .line_height(px(20.))
                        .child(Observed {
                            inner: InlineFlow::new(
                                "flow",
                                items,
                                Some(Arc::new(move |_, _, _, _| {
                                    clicks.fetch_add(1, Relaxed);
                                })),
                            ),
                            records: records.clone(),
                        })
                        .into_any_element()
                })
                .w(px(220.))
                .h(px(100.)),
            )
        }
    }
    let text = format!(
        "{}target\n{}",
        "body code\n".repeat(18),
        "body\n".repeat(20)
    );
    let spec = Spec::new(&text, 220.);
    let mut app = TestApp::with_text_system(Arc::new(WideMonoTextSystem));
    app.update(crate::init);
    let mut window = app.open_window(|_, _| Page {
        spec,
        records: Rc::default(),
        clicks: Arc::default(),
        list: ListState::new(2, ListAlignment::Top, px(100.)),
    });
    window.update(|_, window, _| window.set_scroll_layers(true));
    window.draw();
    window.draw();
    let target = window.read(|view, _| {
        let records = view.records.borrow();
        records
            .last()
            .unwrap()
            .geometry
            .pieces
            .iter()
            .find(|piece| piece.text.as_ref() == "target")
            .unwrap()
            .bounds
            .center()
    });
    assert!(target.y > px(250.));
    let list = window.read(|view, _| view.list.clone());
    let handle = window.handle();
    // A layer is promoted after consecutive scrolling frames. A synthetic
    // wheel can already draw; inserting a second, stationary frame between
    // each pair of events prevents the real promotion policy from running.
    let position = app
        .update(|cx| {
            cx.update_window(handle.into(), |_, window, cx| {
                (0..64).find_map(|_| {
                    let before = window.layout_stats().frames;
                    window.dispatch_event(
                        gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                            position: point(px(15.), px(30.)),
                            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-10.))),
                            touch_phase: gpui::TouchPhase::Moved,
                            ..Default::default()
                        }),
                        cx,
                    );
                    if before == window.layout_stats().frames {
                        window.draw(cx).clear(cx);
                    }
                    let p = list.bounds_for_item(0)?.origin + target;
                    (px(20.) < p.y && p.y < px(80.)).then_some(p)
                })
            })
            .unwrap()
        })
        .expect("previously hidden linked line enters the viewport");
    window.read(|view, _| {
        let records = view.records.borrow();
        assert!(
            records.iter().any(|record| record.recording_row),
            "exercise actual layer recording"
        );
        for record in records.iter().filter(|record| record.recording_row) {
            assert!(
                record.clipped.is_empty(),
                "the stored row needs all its fragment paint and input"
            );
        }
    });
    window.simulate_click(position, MouseButton::Left);
    window.read(|view, _| assert_eq!(view.clicks.load(Relaxed), 1));
}

#[test]
fn a_lingering_measurement_does_not_own_the_retired_flow_cache() {
    let mut app = TestApp::with_text_system(Arc::new(WideMonoTextSystem));
    app.update(crate::init);
    let specs = [Spec::new(&PARAGRAPH.repeat(6), 220.)];
    let mut window = open(&mut app, &specs, false);
    let expected = draw(&mut window);
    // Keep the callback inputs alive after the element goes away, just as
    // the list does while waiting for a scrolled-out row to return.
    let retained = window.read(|view, _| view.records.borrow()[0].carried.clone().unwrap());
    let owner = &retained.frame_state;
    assert!(!owner.upgrade().unwrap().borrow().layouts.is_empty());
    // A Taffy probe of the old node must still return a real size, even at a
    // width that isn't cached and even when no element will paint the result.
    struct LateQuery(Rc<FlowMeasureInputs>, Rc<Cell<Size<Pixels>>>);
    impl Render for LateQuery {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let inputs = self.0.clone();
            let result = self.1.clone();
            canvas(
                move |_, window, cx| {
                    result.set(measure_flow(
                        &inputs,
                        size(Some(px(143.)), None),
                        size(
                            AvailableSpace::Definite(px(143.)),
                            AvailableSpace::MinContent,
                        ),
                        window,
                        cx,
                    ));
                },
                |_, _, _, _| {},
            )
            .size_full()
        }
    }
    let query = |app: &mut TestApp| {
        let result = Rc::new(Cell::new(Size::default()));
        let mut probe = app.open_window(|_, _| LateQuery(retained.clone(), result.clone()));
        probe.draw();
        result.get()
    };
    let before = query(&mut app);
    assert!(before.height > Pixels::ZERO);
    window.update(|view, _, cx| {
        view.specs.clear();
        cx.notify();
    });
    for _ in 0..3 {
        assert!(draw(&mut window).is_empty());
    }
    assert!(owner.upgrade().is_none(), "retired flow cache still pinned");
    assert_eq!(query(&mut app), before);
    window.update(|view, _, cx| {
        view.specs = specs.to_vec();
        cx.notify();
    });
    assert_eq!(draw(&mut window), expected);
    window.read(|view, _| {
        let records = view.records.borrow();
        let fresh = records[0].carried.as_ref().unwrap();
        assert!(matches!(
            adopt_flow_measurement(fresh, &retained),
            gpui::MeasuredLayoutAdoption::No
        ));
    });
}

#[test]
fn four_width_history_and_resize_back_keep_unchanged_flow_work_zero() {
    let mut app = TestApp::with_text_system(Arc::new(WideMonoTextSystem));
    app.update(crate::init);
    let mut specs = vec![Spec::new(&PARAGRAPH.repeat(12), 320.)];
    let mut window = open(&mut app, &specs, false);
    // Zero is a real constraint with visible overflow, not evidence that a
    // leaf is hidden. A cached zero-width revisit still needs fresh fragments.
    for width in [320., 80., 640., 480., 320., 80., 480., 0., 320., 0.] {
        specs[0].width = px(width);
        window.update(|view, _, cx| {
            view.specs = specs.clone();
            cx.notify();
        });
        let actual = draw(&mut window);
        let expected = fresh(&mut app, &specs, false, 1.);
        assert_eq!(actual, expected, "first placed geometry at width {width}");
        for _ in 0..4 {
            let before = layouts();
            assert_eq!(draw(&mut window), expected, "warm width {width}");
            assert_eq!(
                layouts(),
                before,
                "unchanged width {width} must not replay old widths"
            );
        }
    }
}

#[test]
fn same_content_different_documents_and_aliases_keep_their_own_paint_outputs() {
    let mut app = TestApp::with_text_system(Arc::new(WideMonoTextSystem));
    app.update(crate::init);
    for alias in [false, true] {
        let mut specs = vec![
            Spec::new(&PARAGRAPH.repeat(4), 320.),
            Spec::new(&PARAGRAPH.repeat(4), 80.),
        ];
        // The alias case also shares the document-owned selection state, as a
        // preview of the same document does. Output sinks must still differ.
        if alias {
            specs[1].state = specs[0].state.clone();
        }
        let mut window = open(&mut app, &specs, alias);
        for (step, (left, right)) in [(320., 80.), (640., 480.), (80., 320.), (320., 80.)]
            .into_iter()
            .enumerate()
        {
            if alias && step == 2 {
                // Spanless HTML can also give different leaves one fallback
                // id. The shared cache owner must not replace either request's
                // captured source while deferred callbacks run.
                specs[1].state = Arc::default();
                specs[1].text = "other code источник and its separate trailing words "
                    .repeat(7)
                    .into();
            } else if alias && step == 3 {
                let left_text = specs[0].text.clone();
                specs[0].text = specs[1].text.clone();
                specs[1].text = left_text;
            }
            specs[0].width = px(left);
            specs[1].width = px(right);
            window.update(|view, _, cx| {
                view.specs = specs.clone();
                cx.notify();
            });
            let expected = fresh(&mut app, &specs, alias, 1.);
            for _ in 0..3 {
                let actual = draw(&mut window);
                assert_eq!(actual, expected, "alias={alias}, widths={left}/{right}");
                window.read(|probe, _| {
                    let records = probe.records.borrow();
                    assert_eq!(records.len(), 2);
                    assert_ne!(records[0].sink, records[1].sink);
                    if alias {
                        assert_eq!(
                            records[0].frame_owner, records[1].frame_owner,
                            "the fixture exercises a genuinely shared fallback state"
                        );
                    } else {
                        assert_ne!(records[0].frame_owner, records[1].frame_owner);
                    }
                });
            }
        }
    }
}

#[test]
fn source_typography_font_revision_and_scale_invalidate_carried_geometry() {
    let mut app = TestApp::with_text_system(Arc::new(WideMonoTextSystem));
    app.update(crate::init);
    let mut specs = vec![Spec::new(&PARAGRAPH.repeat(4), 320.)];
    let mut window = open(&mut app, &specs, false);
    draw(&mut window);
    for (text, font_size, scale, install) in [
        (PARAGRAPH.repeat(5), 16., 1., false),
        (PARAGRAPH.repeat(5), 22., 1., false),
        (PARAGRAPH.repeat(5), 22., 1.25, false),
        (PARAGRAPH.repeat(5), 22., 1.25, true),
    ] {
        specs[0].text = text.into();
        specs[0].font_size = px(font_size);
        let before = layouts();
        if install {
            // TestApp also has a standalone helper TextSystem. Install into
            // the actual App's system, whose revision the window observes.
            app.update(|cx| cx.text_system().add_fonts(vec![]).unwrap());
        }
        window.simulate_scale_factor_change(scale);
        window.update(|view, _, cx| {
            view.specs = specs.clone();
            cx.notify();
        });
        let actual = draw(&mut window);
        assert!(
            layouts() > before,
            "changed captured input invalidates layout: font={font_size}, scale={scale}, install={install}"
        );
        assert_eq!(actual, fresh(&mut app, &specs, false, scale));
        let before = layouts();
        assert_eq!(draw(&mut window), actual);
        assert_eq!(layouts(), before, "changed inputs become reusable");
    }
}

#[test]
fn intrinsic_short_hard_break_and_nowrap_flows_match_fresh_placement() {
    let mut app = TestApp::with_text_system(Arc::new(WideMonoTextSystem));
    app.update(crate::init);
    for (text, nowrap) in [
        ("code", false),
        ("code\n\nend", false),
        (PARAGRAPH, true),
        ("", false),
    ] {
        let mut spec = Spec::new(text, 320.);
        spec.nowrap = nowrap;
        let mut window = open(&mut app, &[spec.clone()], false);
        for width in [320., 80., 640., 480., 320.] {
            spec.width = px(width);
            window.update(|view, _, cx| {
                view.specs[0] = spec.clone();
                cx.notify();
            });
            let actual = draw(&mut window);
            assert_eq!(actual, fresh(&mut app, &[spec.clone()], false, 1.));
            let before = layouts();
            assert_eq!(draw(&mut window), actual);
            assert_eq!(layouts(), before, "short/nowrap placement settles");
        }
    }
}

#[test]
fn native_objects_still_rebuild_and_paint_the_current_frame_element() {
    let mut app = TestApp::with_text_system(Arc::new(WideMonoTextSystem));
    app.update(crate::init);
    let width = Arc::new(AtomicUsize::new(30));
    let builds = Arc::new(AtomicUsize::new(0));
    let mut spec = Spec::new("code body ", 320.);
    spec.object = Some((width.clone(), builds.clone()));
    let mut window = open(&mut app, &[spec.clone()], false);
    for object_width in [30, 30, 80, 80, 30] {
        width.store(object_width, Relaxed);
        let before = builds.load(Relaxed);
        let actual = draw(&mut window);
        assert!(builds.load(Relaxed) > before);
        assert_eq!(actual, fresh(&mut app, &[spec.clone()], false, 1.));
        window.update(|view, window, _| {
            assert!(
                view.records.borrow()[0].carried.is_none(),
                "native objects never opt in"
            );
            let background: gpui::Background = gpui::rgb(0x2468ab).into();
            let quads = window.painted_quads();
            let boxes = quads
                .iter()
                .filter(|quad| quad.background == background)
                .collect::<Vec<_>>();
            assert_eq!(
                boxes.len(),
                1,
                "exactly one current-frame native object paints"
            );
            assert_eq!(
                boxes[0].bounds.size.width,
                px(object_width as f32).scale(window.scale_factor())
            );
        });
    }
}

// Original tiny solid-color PNGs, generated from RGBA pixels for this test.
const IMAGE_2_BY_3: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 3, 8, 6, 0,
    0, 0, 185, 234, 222, 129, 0, 0, 0, 17, 73, 68, 65, 84, 120, 156, 99, 8, 232, 57, 241, 31, 132,
    25, 48, 24, 0, 206, 211, 15, 211, 243, 180, 255, 82, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96,
    130,
];
const IMAGE_10_BY_5: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 10, 0, 0, 0, 5, 8, 6, 0,
    0, 0, 124, 100, 125, 104, 0, 0, 0, 19, 73, 68, 65, 84, 120, 156, 99, 8, 232, 57, 241, 159, 24,
    204, 48, 4, 20, 2, 0, 147, 231, 131, 215, 34, 179, 161, 62, 0, 0, 0, 0, 73, 69, 78, 68, 174,
    66, 96, 130,
];

#[test]
fn newly_loaded_image_dimensions_invalidate_the_same_source_flow() {
    use std::cell::Cell;
    let mut app = TestApp::with_text_system(Arc::new(WideMonoTextSystem));
    app.update(crate::init);
    let images = [IMAGE_2_BY_3, IMAGE_10_BY_5].map(|bytes| {
        Arc::new(gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            bytes.to_vec(),
        ))
    });
    let available = Rc::new(Cell::new(0usize));
    let source = ImageSource::Custom(Arc::new({
        let available = available.clone();
        move |window, cx| {
            let index = available.get();
            if index == 0 {
                None
            } else {
                images[index - 1]
                    .clone()
                    .use_render_image(window, cx)
                    .map(Ok)
            }
        }
    }));
    let mut spec = Spec::new("code image ", 320.);
    spec.image = Some(source);
    let mut window = open(&mut app, &[spec.clone()], false);
    let pending = draw(&mut window);
    let image_size = |flow: &Geometry| {
        flow.pieces
            .iter()
            .find(|piece| piece.kind == 1)
            .unwrap()
            .bounds
            .size
    };
    // Only the pending placeholder uses three quarters of the 23px line height.
    assert_eq!(image_size(&pending[0]), size(px(17.25), px(17.25)));
    for (index, expected_size) in [
        (1, size(px(2.), px(3.))),
        (2, size(px(10.), px(5.))),
        (1, size(px(2.), px(3.))),
    ] {
        let before = layouts();
        available.set(index);
        draw(&mut window);
        app.run_until_parked();
        let actual = draw(&mut window);
        assert!(
            layouts() > before,
            "new intrinsic dimensions invalidate geometry"
        );
        assert_eq!(
            image_size(&actual[0]),
            expected_size,
            "an unsized image uses its intrinsic dimensions once loaded"
        );
        assert_ne!(actual, pending, "placeholder dimensions are replaced");
        assert_eq!(actual, fresh(&mut app, &[spec.clone()], false, 1.));
        let before = layouts();
        assert_eq!(draw(&mut window), actual);
        assert_eq!(layouts(), before, "unchanged image geometry is reusable");
    }
}
