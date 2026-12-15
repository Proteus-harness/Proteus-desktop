use super::super::{ChatList, ChatScroller, Direction, HistoryRange, OVERDRAW, wheel::Layout};
use crate::ui::wheel::middle::Owner as _;
use ::gpui::{MouseButton, MouseMoveEvent, TestAppContext, VisualTestContext};
use gpui_kit::{AppContext as _, Context, Entity, IntoElement, ListOffset, Render, Styled, Window};
use gpui_kit::{div, point, px, size};
use std::time::{Duration, Instant};

struct Rows(Entity<ChatScroller>, fn(usize) -> f32);

impl Render for Rows {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let height = self.1;
        ChatList::new("motion-test", self.0.clone(), move |row, _, _| {
            div().w_full().h(px(height(row))).into_any_element()
        })
    }
}

fn fixture(
    cx: &mut VisualTestContext,
    range: HistoryRange,
    top: ListOffset,
    height: fn(usize) -> f32,
) -> (Entity<ChatScroller>, Entity<Rows>) {
    let state = cx.update(|_, cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
        cx.new(|_| {
            let mut state = ChatScroller::new(false);
            state.archived = true;
            state.following = false;
            state.list.splice(0..0, range.rows);
            state.scrollbar.set_range(Some(range), false);
            state.list.scroll_to(top);
            state
        })
    });
    let view = cx.update(|_, cx| cx.new(|_| Rows(state.clone(), height)));
    draw(cx, &view);
    draw(cx, &view);
    (state, view)
}

fn draw(cx: &mut VisualTestContext, view: &Entity<Rows>) {
    cx.draw(point(px(0.), px(0.)), size(px(400.), px(600.)), |_, _| {
        view.clone().into_any_element()
    });
}

#[test]
fn scroll_fades_include_unloaded_history_but_exclude_the_reading_gap() {
    use crate::ui::wheel::fades::Edges;

    let mut app = TestAppContext::single();
    let cx = app.add_empty_window();
    let (state, view) = fixture(
        cx,
        HistoryRange {
            start: 0,
            rows: 20,
            total: 20,
        },
        ListOffset::default(),
        |_| 100.,
    );
    let edges = |cx: &mut VisualTestContext| cx.update(|_, cx| state.read(cx).scroll_fades());
    assert_eq!(
        edges(cx),
        Edges {
            top: false,
            bottom: true
        }
    );
    cx.update(|_, cx| state.read(cx).list.scroll_by(px(150.)));
    draw(cx, &view);
    assert_eq!(
        edges(cx),
        Edges {
            top: true,
            bottom: true
        }
    );
    cx.update(|_, cx| {
        state.update(cx, |state, _| {
            state.set_reading_gap(px(120.));
            state.list.scroll_to_end();
        });
    });
    draw(cx, &view);
    draw(cx, &view);
    assert_eq!(
        edges(cx),
        Edges {
            top: true,
            bottom: false
        }
    );
    cx.update(|_, cx| {
        state.update(cx, |state, _| {
            state.scrollbar.set_range(
                Some(HistoryRange {
                    start: 20,
                    rows: 20,
                    total: 80,
                }),
                false,
            );
            state.list.scroll_to(ListOffset::default());
        });
    });
    draw(cx, &view);
    assert_eq!(
        edges(cx),
        Edges {
            top: true,
            bottom: true
        }
    );
}

#[test]
fn a_long_upward_burst_keeps_every_pixel_across_unknown_tall_and_folded_rows() {
    // The first four measured rows add up to *exactly* one overdraw.
    // Everything above them initially contributes zero to the native offset.
    let height = |row: usize| {
        if row >= 180 {
            100.
        } else {
            [1800., 24., 0., 0., 51.][row % 5]
        }
    };
    let position =
        |top: ListOffset| px((0..top.item_ix).map(height).sum::<f32>()) + top.offset_in_item;
    let start = ListOffset {
        item_ix: 184,
        offset_in_item: px(0.),
    };
    let mut app = TestAppContext::single();
    let cx = app.add_empty_window();
    let (state, view) = fixture(
        cx,
        HistoryRange {
            start: 0,
            rows: 200,
            total: 200,
        },
        start,
        height,
    );
    let distance = px(58_500.);
    cx.update(|_, cx| {
        state.update(cx, |state, _| {
            assert_eq!(state.scroll_offset(), OVERDRAW);
            state.user_scroll(point(px(0.), distance));
        });
    });
    let mut previous = position(start);
    let target = previous - distance;
    for _ in 0..160 {
        draw(cx, &view);
        let done = cx.update(|_, cx| {
            let state = state.read(cx);
            let top = state.list.logical_scroll_top();
            let current = position(top);
            assert!(top.offset_in_item <= px(height(top.item_ix)));
            assert!(current < previous && previous - current <= OVERDRAW);
            assert_eq!(current - previous, state.wheel.last_step);
            assert_eq!(target - current, state.wheel.pending());
            previous = current;
            current == target
        });
        if done {
            return;
        }
    }
    panic!("the long burst still needed more than 160 layouts");
}

#[test]
fn short_wheel_reversals_at_the_live_tail_do_not_fetch_an_archive() {
    let mut app = TestAppContext::single();
    let cx = app.add_empty_window();
    let (state, view) = fixture(
        cx,
        HistoryRange {
            start: 49_950,
            rows: 50,
            total: 50_000,
        },
        ListOffset {
            item_ix: 44,
            offset_in_item: px(0.),
        },
        |_| 100.,
    );
    cx.update(|_, cx| state.update(cx, |state, _| state.archived = false));
    for _ in 0..6 {
        for delta in [200., 200., 200., -200., -200., -200.] {
            cx.update(|_, cx| {
                state.update(cx, |state, _| {
                    state.user_scroll(point(px(0.), px(delta)));
                });
            });
            draw(cx, &view);
            cx.update(|_, cx| {
                let state = state.read(cx);
                assert_eq!(state.page_edges(), (false, false), "delta={delta}");
            });
        }
    }
    // A long queued gesture still requests the next page on the first step.
    cx.update(|_, cx| {
        state.update(cx, |state, _| {
            state.user_scroll(point(px(0.), px(4_500.)));
        });
    });
    draw(cx, &view);
    cx.update(|_, cx| {
        let state = state.read(cx);
        assert!(state.wheel.pending() < -OVERDRAW);
        assert_eq!(state.page_edges(), (true, false));
    });
}

#[test]
fn a_wheel_turn_inside_the_last_few_tall_rows_stays_local() {
    let mut app = TestAppContext::single();
    let cx = app.add_empty_window();
    let (state, view) = fixture(
        cx,
        HistoryRange {
            start: 49_950,
            rows: 50,
            total: 50_000,
        },
        ListOffset {
            item_ix: 49,
            offset_in_item: px(0.),
        },
        |_| 240.,
    );
    cx.update(|_, cx| state.update(cx, |state, _| state.archived = false));
    // The last fast step has just 21 pixels left. It should not swap
    // in a hundred archived messages right before the wheel reverses.
    for delta in [165., 165., 165., 165., 221.] {
        cx.update(|_, cx| {
            state.update(cx, |state, _| {
                state.user_scroll(point(px(0.), px(delta)));
            });
        });
        draw(cx, &view);
    }
    cx.update(|_, cx| {
        state.update(cx, |state, _| {
            assert!(state.list.logical_scroll_top().item_ix >= 42);
            assert!(state.gap(None) > OVERDRAW * 2.);
            assert_eq!(state.wheel.pending(), px(-21.));
            assert_eq!(state.page_edges(), (false, false));
            // The same position needs the full lead when the queue grows.
            state.user_scroll(point(px(0.), px(240.)));
            assert_eq!(state.page_edges(), (true, false));
            state.user_scroll(point(px(0.), px(-120.)));
        });
    });
    draw(cx, &view);
    cx.update(|_, cx| {
        let state = state.read(cx);
        assert_eq!(state.wheel.last_step, px(120.));
        assert_eq!(state.page_edges(), (false, false));
    });
}

#[test]
fn coalesced_wheel_events_only_need_the_live_screen_and_its_overdraw() {
    let mut app = TestAppContext::single();
    let cx = app.add_empty_window();
    let (state, view) = fixture(
        cx,
        HistoryRange {
            start: 49_950,
            rows: 50,
            total: 50_000,
        },
        ListOffset {
            item_ix: 49,
            offset_in_item: px(0.),
        },
        |_| 240.,
    );
    cx.update(|_, cx| state.update(cx, |state, _| state.archived = false));
    // At a low frame rate more than one step can arrive just before
    // reversing. The distance from the tail still fits the same screen.
    for delta in [150., 150., 150., 475.] {
        cx.update(|_, cx| {
            state.update(cx, |state, _| state.user_scroll(point(px(0.), px(delta))));
        });
        draw(cx, &view);
    }
    cx.update(|_, cx| {
        state.update(cx, |state, _| {
            assert_eq!(state.wheel.pending(), px(-275.));
            assert!(state.gap(None) + px(275.) <= px(600.) + OVERDRAW);
            assert_eq!(state.page_edges(), (false, false));
            // Keep the full lead as soon as that combined distance grows.
            state.user_scroll(point(px(0.), px(100.)));
            assert!(state.gap(None) + px(375.) > px(600.) + OVERDRAW);
            assert_eq!(state.page_edges(), (true, false));
        })
    });
}

#[test]
fn the_live_tail_keeps_early_paging_for_sustained_motion_and_folded_heads() {
    let mut app = TestAppContext::single();
    let cx = app.add_empty_window();
    let (state, view) = fixture(
        cx,
        HistoryRange {
            start: 450,
            rows: 50,
            total: 500,
        },
        ListOffset {
            item_ix: 44,
            offset_in_item: px(0.),
        },
        |_| 100.,
    );
    cx.update(|_, cx| state.update(cx, |state, _| state.archived = false));
    for i in 1..=5 {
        cx.update(|_, cx| {
            state.update(cx, |state, _| {
                state.user_scroll(point(px(0.), px(200.)));
            });
        });
        draw(cx, &view);
        cx.update(|_, cx| {
            state.update(cx, |state, _| {
                if i == 1 {
                    assert_eq!(state.page_edges(), (false, false));
                    state.clipped_run_excess = (2, 0);
                    assert_eq!(state.page_edges(), (true, false));
                    state.clipped_run_excess = (0, 0);
                } else if i == 5 {
                    assert!(state.list.logical_scroll_top().item_ix > 25);
                    assert_eq!(state.page_edges(), (true, false));
                }
            });
        });
    }
}

#[test]
fn folded_pages_prefetch_while_the_last_step_still_has_room() {
    for older in [true, false] {
        let mut app = TestAppContext::single();
        let cx = app.add_empty_window();
        let (state, _view) = fixture(
            cx,
            HistoryRange {
                start: 100,
                rows: 150,
                total: 400,
            },
            ListOffset {
                item_ix: if older { 62 } else { 82 },
                offset_in_item: px(40.),
            },
            |row| match row {
                0 | 149 => 60.,
                60..=89 => 100.,
                _ => 0.,
            },
        );
        cx.update(|_, cx| {
            state.update(cx, |state, _| {
                assert_eq!(state.page_edges(), (false, false));
                state.user_scroll(point(px(0.), px(if older { 140. } else { -140. })));
                state.step(Instant::now(), false);
                assert_eq!(state.wheel.pending(), px(0.));
                assert!(state.visible_rows().start >= 50 && state.visible_rows().end <= 100);
                assert!(state.wheel.last_room.unwrap() > px(140.));
                assert_eq!(state.page_edges(), (older, !older));
            });
        });
    }
}

#[test]
fn an_edge_run_can_request_context_before_entering_the_measured_strip() {
    for older in [true, false] {
        let mut app = TestAppContext::single();
        let cx = app.add_empty_window();
        let (state, _view) = fixture(
            cx,
            HistoryRange {
                start: 100,
                rows: 150,
                total: 400,
            },
            ListOffset {
                item_ix: if older { 70 } else { 74 },
                offset_in_item: px(50.),
            },
            |row| match row {
                0 | 86 => 35.,
                64..=85 => 100.,
                _ => 0.,
            },
        );
        cx.update(|_, cx| {
            state.update(cx, |state, _| {
                state.clipped_run_excess = (63, 63);
                state.scroll_direction = Some(if older {
                    Direction::Older
                } else {
                    Direction::Newer
                });
                assert_eq!(state.page_edges(), (false, false), "idle");
                state.user_scroll(point(px(0.), px(if older { 40. } else { -40. })));
                state.step(Instant::now(), false);
                assert_eq!(state.page_edges(), (older, !older));
                state.clipped_run_excess = (0, 0);
                assert_eq!(
                    state.page_edges(),
                    (false, false),
                    "no raw or pixel edge yet"
                );
            });
        });
    }
}

#[test]
fn replacing_a_partial_header_does_not_spend_its_offset_twice() {
    let mut app = TestAppContext::single();
    let cx = app.add_empty_window();
    let (state, view) = fixture(
        cx,
        HistoryRange {
            start: 50,
            rows: 50,
            total: 100,
        },
        ListOffset {
            item_ix: 0,
            offset_in_item: px(25.),
        },
        // The former header at 0 becomes hidden at 50 after the prepend.
        |row| match row {
            0 => 35.,
            1..=4 | 50..=54 => 0.,
            _ => 100.,
        },
    );
    cx.update(|_, cx| {
        state.update(cx, |state, cx| {
            state.user_scroll(point(px(0.), px(225.)));
            state.splice(0..0, 50, cx);
            state.remeasure_splice_rows(50..55);
            state.set_history_range(
                Some(HistoryRange {
                    start: 0,
                    rows: 100,
                    total: 100,
                }),
                false,
                false,
                cx,
            );
        });
    });
    draw(cx, &view);
    cx.update(|_, cx| {
        let state = state.read(cx);
        assert_eq!(state.wheel.pending(), px(-200.));
        assert_eq!(state.list.logical_scroll_top().offset_in_item, px(0.));
    });
    draw(cx, &view);
    cx.update(|_, cx| {
        let state = state.read(cx);
        assert_eq!(state.wheel.pending(), px(0.));
        assert_eq!(state.list.logical_scroll_top().item_ix, 48);
        assert_eq!(state.list.logical_scroll_top().offset_in_item, px(0.));
    });
}

#[test]
fn held_up_at_the_old_head_measures_the_prepend_in_the_first_layout_only() {
    for (short, released) in [(false, false), (true, false), (false, true)] {
        let mut app = TestAppContext::single();
        let cx = app.add_empty_window();
        let height: fn(usize) -> f32 = if short {
            |row| match row {
                0 | 50 => 31.,
                1..=49 => 0.,
                _ => 100.,
            }
        } else {
            |row| match row {
                45 => 600.,
                46..=48 => 0.,
                49 => 31.,
                _ => 100.,
            }
        };
        let (state, view) = fixture(
            cx,
            HistoryRange {
                start: 50,
                rows: 50,
                total: 100,
            },
            ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            },
            height,
        );
        cx.update(|window, cx| {
            state.update(cx, |state, cx| {
                state.begin_middle(point(px(50.), px(300.)), window, cx);
                state.move_middle(
                    &MouseMoveEvent {
                        position: point(px(50.), px(0.)),
                        pressed_button: Some(MouseButton::Middle),
                        ..Default::default()
                    },
                    cx,
                );
                state.wheel.layout.set(Layout::Ready);
                state.splice(0..0, 50, cx);
                state.remeasure_splice_rows(50..100);
                state.set_history_range(
                    Some(HistoryRange {
                        start: 0,
                        rows: 100,
                        total: 100,
                    }),
                    false,
                    false,
                    cx,
                );
                assert_eq!(state.scroll_offset(), px(0.));
                let now = Instant::now() + Duration::from_millis(50);
                assert!(state.step_middle(now, true, cx));
                if released {
                    assert!(state.stop_middle(cx));
                }
                state.step(now, false);
                assert_eq!(state.wheel.pending(), px(0.));
                assert_eq!(state.wheel.last_step < px(0.), !released);
                // A second callback before the actual list layout cannot
                // spend another step or replace the stored backward anchor.
                state.step(now, false);
                assert_eq!(state.wheel.last_step, px(0.));
                state.stop_middle(cx);
            });
        });
        let expected = if released {
            0.
        } else if short {
            31.
        } else {
            300.
        };
        for _ in 0..2 {
            draw(cx, &view);
            cx.update(|_, cx| {
                let list = &state.read(cx).list;
                let shifted =
                    list.bounds_for_item(50).unwrap().top() - list.viewport_bounds().top();
                assert!(
                    (shifted - px(expected)).abs() < px(0.02),
                    "{shifted:?} vs {expected}"
                );
                if !released && !short {
                    let top = list.logical_scroll_top();
                    assert_eq!(top.item_ix, 45);
                    assert!((top.offset_in_item - px(331.)).abs() < px(0.02));
                }
            });
        }
    }
}

#[test]
fn a_page_between_held_samples_keeps_the_next_full_step_in_retained_rows() {
    for older in [true, false] {
        let mut app = TestAppContext::single();
        let cx = app.add_empty_window();
        let (state, _view) = fixture(
            cx,
            HistoryRange {
                start: 100,
                rows: 50,
                total: 300,
            },
            ListOffset {
                item_ix: 25,
                offset_in_item: px(50.),
            },
            |_| 100.,
        );
        cx.update(|window, cx| {
            state.update(cx, |state, cx| {
                state.begin_middle(point(px(50.), px(300.)), window, cx);
                state.move_middle(
                    &MouseMoveEvent {
                        position: point(px(50.), px(if older { 0. } else { 600. })),
                        pressed_button: Some(MouseButton::Middle),
                        ..Default::default()
                    },
                    cx,
                );
                state.wheel.layout.set(Layout::Ready);
                assert_eq!(state.wheel.pending(), px(0.));
                let at = if older { 0 } else { 50 };
                state.splice(at..at, 50, cx);
                state.set_history_range(
                    Some(HistoryRange {
                        start: if older { 50 } else { 100 },
                        rows: 100,
                        total: 300,
                    }),
                    false,
                    false,
                    cx,
                );
                let now = Instant::now() + Duration::from_millis(50);
                assert!(state.step_middle(now, true, cx));
                state.step(now, false);
                assert_eq!(state.wheel.pending(), px(0.));
                assert!((state.wheel.last_step.abs() - px(300.)).abs() < px(0.01));
                let top = state.list.logical_scroll_top();
                assert_eq!(top.item_ix, if older { 72 } else { 28 });
                assert!((top.offset_in_item - px(50.)).abs() < px(0.01));
            });
        });
    }
}

#[test]
fn the_first_document_row_does_not_emit_older_page_events_on_repeated_input() {
    for start in [0, 50] {
        let mut app = TestAppContext::single();
        let cx = app.add_empty_window();
        let (state, view) = fixture(
            cx,
            HistoryRange {
                start,
                rows: 50,
                total: 5_000,
            },
            ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            },
            |_| 100.,
        );
        let hits = std::rc::Rc::new(std::cell::Cell::new(0));
        let _watch = cx.update(|_, cx| {
            let hits = hits.clone();
            cx.subscribe(&state, move |_, event: &super::super::HistoryEdge, _| {
                if matches!(event, super::super::HistoryEdge::Page(Direction::Older)) {
                    hits.set(hits.get() + 1);
                }
            })
        });
        for _ in 0..5 {
            cx.update(|window, cx| {
                state.update(cx, |state, cx| {
                    state.user_scroll(point(px(0.), px(180.)));
                    state.step_frame(Instant::now(), window, cx);
                })
            });
            draw(cx, &view);
            cx.update(|_, cx| assert_eq!(state.read(cx).page_edges(), (start > 0, false)));
        }
        if start == 0 {
            assert_eq!(hits.get(), 0);
        } else {
            assert!(hits.get() > 0);
        }
    }
}

#[test]
fn hiding_a_moving_chat_discards_only_unspent_wheel_travel() {
    for direction in [-1., 1.] {
        let mut app = TestAppContext::single();
        let cx = app.add_empty_window();
        let (state, view) = fixture(
            cx,
            HistoryRange {
                start: 50,
                rows: 50,
                total: 150,
            },
            ListOffset {
                item_ix: 24,
                offset_in_item: px(21.),
            },
            |_| 100.,
        );
        cx.update(|window, cx| {
            state.update(cx, |scroller, cx| {
                scroller.user_scroll(point(px(0.), px(3_240. * direction)));
                scroller.step_frame(Instant::now(), window, cx);
                assert_ne!(scroller.wheel.pending(), px(0.));
            })
        });
        draw(cx, &view);
        let anchor = cx.update(|_, cx| {
            let anchor = state.read(cx).list.logical_scroll_top();
            assert_ne!(anchor.item_ix, 24);
            ChatScroller::on_hidden(&state, cx);
            ChatScroller::on_hidden(&state, cx);
            assert_eq!(state.read(cx).wheel.pending(), px(0.));
            anchor
        });
        for _ in 0..3 {
            draw(cx, &view);
            cx.update(|_, cx| {
                let scroller = state.read(cx);
                assert_eq!(scroller.list.logical_scroll_top(), anchor);
                assert!(scroller.reading_paused());
            });
        }
    }
}

#[test]
fn hiding_a_held_chat_cancels_motion_even_if_release_is_delivered_elsewhere() {
    let mut app = TestAppContext::single();
    let cx = app.add_empty_window();
    let (state, view) = fixture(
        cx,
        HistoryRange {
            start: 100,
            rows: 50,
            total: 150,
        },
        ListOffset {
            item_ix: 20,
            offset_in_item: px(0.),
        },
        |_| 100.,
    );
    cx.update(|window, cx| {
        state.update(cx, |state, cx| {
            state.begin_middle(point(px(50.), px(300.)), window, cx);
            state.move_middle(
                &MouseMoveEvent {
                    position: point(px(50.), px(30.)),
                    pressed_button: Some(MouseButton::Middle),
                    ..Default::default()
                },
                cx,
            );
            assert!(state.step_middle(Instant::now() + Duration::from_millis(25), true, cx));
            assert!(state.middle.marker().is_some());
        });
        ChatScroller::on_hidden(&state, cx);
        ChatScroller::on_hidden(&state, cx);
        state.update(cx, |state, cx| {
            assert!(state.middle.marker().is_none());
            assert!(!state.step_middle(Instant::now() + Duration::from_secs(2), true, cx));
            assert_eq!(state.wheel.pending(), px(0.));
        });
    });
    draw(cx, &view);
    cx.update(|_, cx| assert_eq!(state.read(cx).list.logical_scroll_top().item_ix, 20));
}
