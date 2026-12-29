use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::PathBuf,
    rc::Rc,
    time::Instant,
};

use gpui_kit::{component::*, prelude::FluentBuilder as _, *};

#[path = "../../src/ui/chat/composer/gap.rs"]
mod composer;
#[path = "../../src/ui/chat/history_probe.rs"]
mod history_probe;
#[path = "probe.rs"]
mod probe;
#[path = "../../src/ui/chat/scroller.rs"]
mod scroller;

#[path = "../../src/ui/chat/row_layout/coordinates.rs"]
mod coordinates;

mod timeline {
    use gpui_kit::{Empty, Entity};

    pub(super) struct Timeline;

    impl Timeline {
        pub(super) fn gutter(_: Entity<Self>) -> Empty {
            Empty
        }
    }
}

mod row_layout {
    pub(super) use super::coordinates::{Direction, HistoryRange, ScrollTarget};

    #[derive(Default)]
    pub(super) struct RowContext;

    impl RowContext {
        pub(super) fn is_complete(&self, _: usize) -> bool {
            true
        }

        pub(super) fn clipped_run_excess(&self) -> (usize, usize) {
            (0, 0)
        }
    }
}

const ROWS: usize = 400;

fn height_layout_fingerprint(_: &App) -> [u8; 32] {
    // This fixture has fixed native rows, no package configuration, and never
    // binds a persistent archive. Renderer policy belongs to its chat owner.
    [0; 32]
}

fn row_height(row: usize) -> f32 {
    if row % 7 == 0 {
        880.
    } else {
        24. + (row % 3) as f32 * 13.
    }
}

#[derive(Default)]
struct Geometry {
    viewport: Cell<Bounds<Pixels>>,
    rows: RefCell<BTreeMap<usize, Bounds<Pixels>>>,
    footer: Cell<Option<Bounds<Pixels>>>,
    layouts: Cell<u64>,
    frames: RefCell<Vec<serde_json::Value>>,
    touchpad_ends: Cell<u64>,
}

struct Fixture {
    scroller: Entity<scroller::ChatScroller>,
    geometry: Rc<Geometry>,
    heights: Rc<Vec<f32>>,
    thinking: bool,
    renders: u64,
    started_at: Instant,
    scroller_notifications: Rc<Cell<u64>>,
    _observe: Subscription,
}

#[cfg(target_os = "linux")]
#[path = "fps.rs"]
mod fps;

fn initial_scroller(cx: &mut App) -> Entity<scroller::ChatScroller> {
    cx.new(|cx| {
        let mut scroller = scroller::ChatScroller::new(false);
        scroller.splice(0..0, ROWS, cx);
        scroller.set_archived(true, cx);
        scroller.set_history_range(
            Some(row_layout::HistoryRange {
                start: 0,
                rows: ROWS,
                total: ROWS,
            }),
            false,
            false,
            cx,
        );
        scroller.scroll_to_history(
            row_layout::ScrollTarget {
                row: 40,
                fraction: 0.,
            },
            cx,
        );
        scroller
    })
}

impl Fixture {
    fn new(cx: &mut Context<Self>) -> Self {
        let scroller = initial_scroller(cx);
        let scroller_notifications = Rc::new(Cell::new(0));
        let notifications = scroller_notifications.clone();
        let observe = cx.observe(&scroller, move |_, _, cx| {
            notifications.set(notifications.get() + 1);
            cx.notify();
        });
        Self {
            scroller,
            geometry: Rc::default(),
            heights: Rc::new((0..ROWS).map(row_height).collect()),
            thinking: false,
            renders: 0,
            started_at: Instant::now(),
            scroller_notifications,
            _observe: observe,
        }
    }

    fn reset_tail(&mut self, count: usize, thinking: bool, compact: bool, cx: &mut Context<Self>) {
        self.heights = Rc::new(
            (0..count)
                .map(|row| if compact { 32. } else { row_height(row) })
                .collect(),
        );
        self.thinking = thinking;
        self.geometry.rows.borrow_mut().clear();
        self.geometry.footer.set(None);
        self.scroller = cx.new(|cx| {
            let mut scroller = scroller::ChatScroller::new(true);
            scroller.splice(0..0, count, cx);
            scroller
        });
        let notifications = self.scroller_notifications.clone();
        self._observe = cx.observe(&self.scroller, move |_, _, cx| {
            notifications.set(notifications.get() + 1);
            cx.notify();
        });
        cx.notify();
    }

    fn snapshot(&self, cx: &App) -> anyhow::Result<serde_json::Value> {
        let visible = self.scroller.read(cx).visible_rows();
        let bounds = self.geometry.rows.borrow();
        let row = bounds.get(&visible.start);
        anyhow::ensure!(
            self.heights.is_empty() || row.is_some(),
            "visible row {} has no prepaint geometry",
            visible.start
        );
        let viewport = self.geometry.viewport.get();
        anyhow::ensure!(
            viewport.size.height > px(0.),
            "native viewport has not been laid out"
        );
        // Expected heights are part of the synthetic corpus, not a duplicate
        // of the production scroll algorithm. Position comes from prepaint.
        let preceding: f32 = self.heights.iter().take(visible.start).sum();
        let physical = row.map_or(0., |row| preceding - f32::from(row.top() - viewport.top()));
        let last = self
            .heights
            .len()
            .checked_sub(1)
            .and_then(|last| bounds.get(&last));
        Ok(serde_json::json!({
            "observed_elapsed_us": self.started_at.elapsed().as_micros(),
            "physical_offset": physical,
            "first_visible_row": visible.start, "visible_end": visible.end,
            "first_row_y": row.map(|row| f32::from(row.top())),
            "first_row_height": row.map(|row| f32::from(row.size.height)),
            "last_row_bottom": last.map(|row| f32::from(row.bottom())),
            "footer_bottom": self.geometry.footer.get().map(|bounds| f32::from(bounds.bottom())) ,
            "viewport_top": f32::from(viewport.top()),
            "viewport_height": f32::from(viewport.size.height),
            "parent_renders": self.renders, "layouts": self.geometry.layouts.get(),
            "scroller_notifications": self.scroller_notifications.get(),
            "touchpad_end_events": self.geometry.touchpad_ends.get(),
        }))
    }
}

impl Render for Fixture {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let geometry = self.geometry.clone();
        let rows = self.geometry.clone();
        let frames = self.geometry.clone();
        let scroller = self.scroller.clone();
        let heights = self.heights.clone();
        let trace_heights = self.heights.clone();
        let footer = self.geometry.clone();
        let thinking = self.thinking;
        let started_at = self.started_at;
        let phases = self.geometry.clone();
        v_flex()
            .size_full()
            .relative()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            // Match the production order: the root capture layer is painted
            // before content; nested scroll listeners are installed after it.
            .child(super::wheel::layer())
            .child(
                div()
                    .h(px(60.))
                    .flex_shrink_0()
                    .p_3()
                    .child("Production root wheel/fling + ChatList · input/geometry probe"),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .on_prepaint(move |bounds, _, _| {
                        geometry.viewport.set(bounds);
                        geometry.rows.borrow_mut().clear();
                        geometry.footer.set(None);
                        geometry.layouts.set(geometry.layouts.get() + 1);
                    })
                    .child(scroller::ChatList::new(
                        "probe-chat",
                        self.scroller.clone(),
                        move |row, _, cx| {
                            let bounds = rows.clone();
                            div()
                                .w_full()
                                .h(px(heights[row]))
                                .overflow_hidden()
                                .border_b_1()
                                .border_color(cx.theme().border)
                                .bg(if row % 7 == 0 {
                                    cx.theme().muted
                                } else {
                                    cx.theme().background
                                })
                                .on_prepaint(move |geometry, _, _| {
                                    bounds.rows.borrow_mut().insert(row, geometry);
                                })
                                .child(format!("Row {row}: {} physical pixels", heights[row]))
                                .into_any_element()
                        },
                    ).step_on_frame().footer(scroller::FooterState { thinking, ..Default::default() }, move |_, _| {
                        let geometry = footer.clone();
                        div().w_full().when(thinking, |this| {
                            this.child(div().h(px(32.)).on_prepaint(move |bounds, _, _| {
                                geometry.footer.set(Some(bounds));
                            }).child("Думаю"))
                        }).into_any_element()
                    }))
                    .child(canvas(move |_, _, cx| {
                        let visible = scroller.read(cx).visible_rows();
                        if let Some(row) = frames.rows.borrow().get(&visible.start) {
                            let physical = trace_heights.iter().take(visible.start).sum::<f32>()
                                - f32::from(row.top() - frames.viewport.get().top());
                            let mut trace = frames.frames.borrow_mut();
                            // Bound memory even when left open for manual input.
                            if trace.len() < 4096 {
                                trace.push(serde_json::json!({
                                    "layout":frames.layouts.get(), "first_visible_row":visible.start,
                                    "physical_offset":physical,
                                    "observed_elapsed_us":started_at.elapsed().as_micros(),
                                }));
                            }
                        }
                    }, move |_, _, window, _| {
                        let phases = phases.clone();
                        window.on_mouse_event(move |event: &ScrollEvent, phase, _, _| {
                            if phase.capture()
                                && event.source == ScrollSource::Touchpad
                                && event.touch_phase == TouchPhase::Ended
                            {
                                phases.touchpad_ends.set(phases.touchpad_ends.get() + 1);
                            }
                        });
                    }).absolute().top_0().left_0().size_full()),
            )
            // The release test targets this sibling, outside the chat hitbox.
            .child(
                div()
                    .h(px(60.))
                    .flex_shrink_0()
                    .p_3()
                    .child("Release outside the list here"),
            )
    }
}

pub(crate) fn run() {
    let args: Vec<_> = std::env::args().collect();
    #[cfg(target_os = "linux")]
    if args.get(1).is_some_and(|arg| arg == "--fps") {
        fps::run(&args[2..]).expect("headless scroll benchmark");
        return;
    }
    let report = args
        .iter()
        .position(|arg| arg == "--verify")
        .and_then(|index| args.get(index + 1))
        .map(PathBuf::from);
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let opening = gpui_kit::open_window(
                WindowOptions {
                    app_id: Some("dev.proteus.chat-scrolling-fixture".into()),
                    window_bounds: Some(WindowBounds::centered(
                        None,
                        size(px(1000.), px(780.)),
                        cx,
                    )),
                    inactive_frame_interval: None,
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    cx.new(|cx| {
                        if let Some(report) = report {
                            // A retained row can move without another on_prepaint.
                            // Measure fresh geometry for every verified layout.
                            window.set_scroll_layers(false);
                            probe::start(report, window.window_handle(), cx);
                        }
                        Fixture::new(cx)
                    })
                },
            );
            cx.spawn(async move |_| {
                opening.await.expect("open chat scrolling fixture");
            })
            .detach();
        });
}
