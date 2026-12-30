use super::{ChatScroller, Direction, FooterState, HistoryRange, Hold, ScrollTarget, StartupFill};
use gpui_kit::component::scroll::ScrollbarHandle as _;
use gpui_kit::{AppContext as _, ListOffset, point, px, size};
use gpui_kit::{Context, Entity, IntoElement, Render, Styled, Window, div};
use std::time::{Duration, Instant};

use super::jump::JumpStatus;

#[path = "tests/backfill.rs"]
mod backfill;

#[path = "tests/motion.rs"]
mod motion;

#[test]
fn timeline_counts_only_measured_rows_that_intersect_the_padded_viewport() {
    let bounds =
        |top, height| gpui_kit::Bounds::new(point(px(0.), px(top)), size(px(100.), px(height)));
    let viewport = bounds(100., 50.);
    let rows = [
        bounds(65., 22.),
        bounds(90., 8.),
        bounds(98., 0.),
        bounds(98., 22.),
        bounds(120., 0.),
        bounds(144., 12.),
    ];
    let measured = |row| rows.get(row).copied();

    let visible = super::measured_timeline_viewport(0..6, viewport, measured);
    assert_eq!(visible.rows, 1..4);
    assert_eq!(visible.clipped_top, 0.25);
    assert_eq!(visible.clipped_bottom, 0.);
    let tall = super::measured_timeline_viewport(0..1, viewport, |_| Some(bounds(67., 100.)));
    assert_eq!(tall.rows, 0..1);
    assert_eq!((tall.clipped_top, tall.clipped_bottom), (0.25, 0.25));
    assert_eq!(
        super::measured_timeline_viewport(0..6, viewport, |_| None).rows,
        0..0
    );
    assert_eq!(
        super::measured_timeline_viewport(0..6, bounds(100., 16.), measured).rows,
        0..0
    );
}

struct DisclosureRows {
    scroller: Entity<ChatScroller>,
    height: std::rc::Rc<std::cell::Cell<gpui_kit::Pixels>>,
}

#[test]
fn cold_preview_does_not_spend_the_first_verified_fill_with_autoscroll_off() {
    use crate::connection::PumpItem;
    use crate::ui::chat::{Chat, Session};
    use proteus_contracts::app_protocol::{
        AppServerEvent, AppSessionSnapshot, AppTranscriptCursor, AppTranscriptMessage,
    };

    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = app.add_empty_window();
    window.update(|window, cx| {
        let chat = cx.new(|cx| {
            Chat::base(
                None,
                gpui_kit::WeakEntity::new_invalid(),
                Session::new("/synthetic/cold".into()),
                std::rc::Rc::new(|_, _, _| None),
                window,
                cx,
            )
        });
        let snapshot = |seq, history| {
            PumpItem::Event(Box::new(AppServerEvent::SessionSnapshot {
                snapshot: Box::new(AppSessionSnapshot {
                    session_id: uuid::Uuid::from_u128(1),
                    stream_id: "cold".into(),
                    seq,
                    root_thread_id: None,
                    transcript: vec![AppTranscriptMessage {
                        role: "assistant".into(),
                        text: "last reply".into(),
                        message_id: None,
                        timestamp_ms: None,
                        phase: None,
                        images: Vec::new(),
                        tool: None,
                        subagent: None,
                        turn_metrics: None,
                        streaming: false,
                    }],
                    history,
                    execution: Default::default(),
                }),
            }))
        };
        chat.update(cx, |chat, cx| {
            chat.scroller
                .update(cx, |state, _| state.autoscroll = false);
            chat.apply(PumpItem::Connected, cx);
            chat.apply(snapshot(1, None), cx);
            chat.scroller.update(cx, |state, _| {
                // The preview has settled. No user input paused the reader.
                state.following = false;
                assert!(matches!(state.startup_fill, StartupFill::Waiting));
            });
            let cursor = AppTranscriptCursor {
                revision: "verified".into(),
                before: 200,
                base: None,
            };
            chat.apply(snapshot(2, Some(cursor.clone())), cx);
            let state = chat.scroller.read(cx);
            assert!(matches!(state.startup_fill, StartupFill::Measure(_)));
            assert!(!state.following);
            chat.scroller.update(cx, |state, cx| {
                state.startup_fill = StartupFill::Loading(1);
                state.history_cancelled(cx);
                assert!(matches!(state.startup_fill, StartupFill::Done));
                state.user_scroll(point(px(0.), px(20.)));
            });
            chat.apply(snapshot(3, Some(cursor)), cx);
            assert!(matches!(
                chat.scroller.read(cx).startup_fill,
                StartupFill::Done
            ));
        });
    });
}

#[test]
fn startup_fill_measures_folded_tail_and_yields_to_the_reader() {
    struct Rows(gpui_kit::ListState);

    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            gpui_kit::list(self.0.clone(), |row, _, _| {
                div()
                    .h(px(if row % 10 == 0 { 20. } else { 0. }))
                    .into_any_element()
            })
            .size_full()
        }
    }

    let mut app = ::gpui::TestAppContext::single();
    let cx = app.add_empty_window();
    let scroller = cx.update(|_, cx| {
        cx.new(|cx| {
            let mut state = ChatScroller::new(false);
            state.list.splice(0..0, 50);
            state.align_short_tail(true, cx);
            state.start_tail_fill(true, cx);
            assert!(!state.startup_tail_underfilled(), "requires real layout");
            state
        })
    });
    let view = cx.update(|_, cx| cx.new(|cx| Rows(scroller.read(cx).list.clone())));
    let draw = |cx: &mut ::gpui::VisualTestContext, height| {
        cx.draw(point(px(0.), px(0.)), size(px(300.), px(height)), |_, _| {
            view.clone().into_any_element()
        });
    };
    for _ in 0..super::STARTUP_FILL_PAGES {
        draw(cx, 600.);
        cx.update(|_, cx| {
            scroller.update(cx, |state, cx| {
                let footer = state.list.bounds_for_item(state.row_count()).unwrap();
                assert_eq!(footer.bottom(), state.list.viewport_bounds().bottom());
                state.measure_startup_tail(cx);
                assert!(state.accepting_tail_fill());
                state.list.splice(0..0, 50);
                state.finish_tail_fill(true, true, cx);
            });
        });
    }
    draw(cx, 600.);
    cx.update(|_, cx| {
        scroller.update(cx, |state, cx| {
            assert!(state.startup_tail_underfilled());
            state.measure_startup_tail(cx);
            assert!(
                !state.accepting_tail_fill(),
                "the request budget is exhausted"
            );

            state.start_tail_fill(true, cx);
            assert!(
                matches!(state.startup_fill, StartupFill::Measure(_)),
                "a replacement live baseline can lose earlier pages"
            );
        });
    });
    draw(cx, 600.);
    cx.update(|_, cx| {
        scroller.update(cx, |state, cx| {
            state.measure_startup_tail(cx);
            assert!(state.accepting_tail_fill());
            state.scrollbar.set_range(
                Some(HistoryRange {
                    start: 20,
                    rows: state.row_count(),
                    total: 20 + state.row_count(),
                }),
                false,
            );
            assert!(!state.browsing_older_tail());
            state.user_scroll(point(px(0.), px(20.)));
            assert!(
                !state.accepting_tail_fill(),
                "a wheel gesture owns the viewport"
            );
            assert!(state.browsing_older_tail(), "reuse the in-flight page");
            state.user_scroll(point(px(0.), px(-40.)));
            assert!(
                !state.browsing_older_tail(),
                "the reader reversed direction"
            );
            state.user_scroll(point(px(0.), px(40.)));
            state.history_edges = (true, false);
            state.finish_tail_fill(false, true, cx);
            assert_eq!(state.history_edges, (false, false));

            state.start_tail_fill(true, cx);
            assert!(
                matches!(state.startup_fill, StartupFill::Done),
                "a new snapshot must not override a reader"
            );
            state.set_archived(true, cx);
            state.start_tail_fill(true, cx);
            assert!(matches!(state.startup_fill, StartupFill::Done));
            state.set_archived(false, cx);
            state.scroll_to_end(cx);
            assert!(matches!(state.startup_fill, StartupFill::Measure(_)));
            state.toggled(3..4, true, cx);
            state.start_tail_fill(true, cx);
            assert!(matches!(state.startup_fill, StartupFill::Done));
            state.scroll_to_end(cx);
            state.start_tail_fill(true, cx);
        });
    });
    draw(cx, 180.);
    cx.update(|_, cx| {
        scroller.update(cx, |state, cx| {
            state.measure_startup_tail(cx);
            assert!(
                !state.accepting_tail_fill(),
                "full viewport needs no speculative load"
            );
        });
    });
}

#[test]
fn first_height_read_is_immediate_and_resize_loads_only_the_final_width_and_revision() {
    let app = ::gpui::TestAppContext::single();
    let key = super::HeightCacheKey {
        identity: [1; 32],
        revision: [2; 32],
        layout: [0; 32],
        prefix: 12,
        base: None,
    };
    let metrics = [3; 32];
    let scroller = app.update(|cx| {
        cx.new(|cx| {
            let mut state = ChatScroller::new(false);
            state.height_requests = Some(Vec::new());
            state.height_metrics = Some(metrics);
            state.bind_height_cache(Some(key.clone()), cx);
            state.update_viewport(size(px(640.), px(480.)), 0, cx);
            assert_eq!(state.height_requests.as_ref().unwrap().len(), 1);
            state
        })
    });
    for width in 641..=650 {
        app.executor().advance_clock(Duration::from_millis(20));
        app.update(|cx| {
            scroller.update(cx, |state, cx| {
                state.update_viewport(size(px(width as f32), px(480.)), 0, cx)
            })
        });
        app.run_until_parked();
    }
    let latest = super::HeightCacheKey {
        revision: [4; 32],
        ..key
    };
    app.update(|cx| scroller.update(cx, |state, cx| state.bind_height_cache(Some(latest), cx)));
    app.executor().advance_clock(Duration::from_millis(100));
    app.run_until_parked();
    app.update(|cx| assert_eq!(scroller.read(cx).height_requests.as_ref().unwrap().len(), 1));

    app.executor().advance_clock(Duration::from_millis(21));
    app.run_until_parked();
    app.update(|cx| {
        let state = scroller.read(cx);
        assert!(state.height_resize.is_none());
        let requests = state.height_requests.as_ref().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].revision, [4; 32]);
        let expected_layout =
            super::height_hash([&metrics[..], &650f32.to_bits().to_le_bytes()].concat());
        assert_eq!(requests[1].layout, expected_layout);
    });
}

#[test]
fn a_cancelled_context_request_drops_its_unresolved_fraction_without_moving_the_reader() {
    let app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        cx.new(|cx| {
            let mut state = ChatScroller::new(false);
            state.list.splice(0..0, 50);
            state.scrollbar.set_range(
                Some(HistoryRange {
                    start: 50,
                    rows: 50,
                    total: 200,
                }),
                false,
            );
            assert!(state.scrollbar.scroll_to(super::ScrollTarget {
                row: 75,
                fraction: 0.5
            }));
            assert!(
                !state.scrollbar.settle(),
                "an unresolved fraction must not drive another frame"
            );
            let anchor = state.list.logical_scroll_top();
            state.history_cancelled(cx);
            assert!(
                !state.scrollbar.settle(),
                "cancelled loader must not drive frames forever"
            );
            assert_eq!(state.list.logical_scroll_top(), anchor);
            state
        })
    });
}

#[test]
fn repeated_known_row_remeasurement_does_not_starve_queued_wheel() {
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let cx = app.add_empty_window();
    let scroller = cx.update(|_, cx| {
        cx.new(|_| {
            let mut state = ChatScroller::new(false);
            state.list.splice(0..0, 20);
            state.following = false;
            state.scroll_direction = Some(Direction::Older);
            state.list.scroll_to(ListOffset {
                item_ix: 3,
                offset_in_item: px(0.),
            });
            state
        })
    });
    let view = cx.update(|_, cx| {
        cx.new(|_| DisclosureRows {
            scroller: scroller.clone(),
            height: std::rc::Rc::new(std::cell::Cell::new(px(100.))),
        })
    });
    let draw = |cx: &mut ::gpui::VisualTestContext| {
        cx.draw(point(px(0.), px(0.)), size(px(300.), px(400.)), |_, _| {
            view.clone().into_any_element()
        });
    };
    draw(cx);
    cx.update(|_, cx| {
        scroller.update(cx, |state, _| {
            state.user_scroll(point(px(0.), px(-600.)));
        });
    });
    for _ in 0..3 {
        // A content reply arrives before every frame, including for a row
        // the queued movement will cross. It must retain one measured step.
        cx.update(|_, cx| {
            scroller.update(cx, |state, cx| state.remeasure_items(6..7, cx));
        });
        draw(cx);
    }
    cx.update(|_, cx| {
        let top = scroller.read(cx).list.logical_scroll_top();
        assert_eq!(top.item_ix, 9);
        assert_eq!(top.offset_in_item, px(0.));
    });
    cx.update(|_, cx| {
        scroller.update(cx, |state, _| {
            state.user_scroll(point(px(0.), px(600.)));
        });
    });
    for expected in [7, 5, 3] {
        cx.update(|_, cx| {
            scroller.update(cx, |state, cx| state.remeasure_items(0..1, cx));
        });
        draw(cx);
        cx.update(|_, cx| {
            let top = scroller.read(cx).list.logical_scroll_top();
            assert_eq!(top.item_ix, expected);
            assert_eq!(top.offset_in_item, px(0.));
        });
    }
}

#[test]
fn wheel_up_into_a_just_resized_row_uses_its_current_height() {
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let cx = app.add_empty_window();
    let scroller = cx.update(|_, cx| {
        cx.new(|_| {
            let mut state = ChatScroller::new(false);
            state.list.splice(0..0, 20);
            state.following = false;
            state.list.scroll_to(ListOffset {
                item_ix: 4,
                offset_in_item: px(40.),
            });
            state
        })
    });
    let height = std::rc::Rc::new(std::cell::Cell::new(px(800.)));
    let view = cx.update(|_, cx| {
        cx.new(|_| DisclosureRows {
            scroller: scroller.clone(),
            height: height.clone(),
        })
    });
    let draw = |cx: &mut ::gpui::VisualTestContext| {
        cx.draw(point(px(0.), px(0.)), size(px(300.), px(400.)), |_, _| {
            view.clone().into_any_element()
        });
    };
    draw(cx);
    height.set(px(100.));
    cx.update(|_, cx| {
        scroller.update(cx, |state, cx| {
            state.remeasure_items(3..4, cx);
            state.user_scroll(point(px(0.), px(140.)));
        });
    });
    for _ in 0..2 {
        draw(cx);
        cx.update(|_, cx| {
            let top = scroller.read(cx).list.logical_scroll_top();
            assert!(top.offset_in_item < px(100.), "stale anchor {top:?}");
        });
    }
    cx.update(|_, cx| {
        let top = scroller.read(cx).list.logical_scroll_top();
        assert_eq!(top.item_ix, 3);
        assert_eq!(top.offset_in_item, px(0.));
    });
}

#[test]
fn wheel_waits_at_a_delayed_page_then_travels_the_full_distance_in_both_directions() {
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let cx = app.add_empty_window();
    for older in [true, false] {
        let scroller = cx.update(|_, cx| {
            cx.new(|_| {
                let mut state = ChatScroller::new(false);
                state.list.splice(0..0, 50);
                state.archived = true;
                state.following = false;
                state.scrollbar.set_range(
                    Some(HistoryRange {
                        start: 100,
                        rows: 50,
                        total: 300,
                    }),
                    false,
                );
                if older {
                    state.list.scroll_to(ListOffset {
                        item_ix: 1,
                        offset_in_item: px(45.),
                    });
                } else {
                    state.list.scroll_to_end();
                }
                state
            })
        });
        let view = cx.update(|_, cx| {
            cx.new(|_| DisclosureRows {
                scroller: scroller.clone(),
                height: std::rc::Rc::new(std::cell::Cell::new(px(100.))),
            })
        });
        let draw = |cx: &mut ::gpui::VisualTestContext| {
            cx.draw(point(px(0.), px(0.)), size(px(300.), px(400.)), |_, _| {
                view.clone().into_any_element()
            });
        };
        draw(cx);
        draw(cx);
        let position = |state: &ChatScroller| {
            let top = state.list.logical_scroll_top();
            px((state.scrollbar.document_start() + top.item_ix) as f32 * 100.) + top.offset_in_item
        };
        let distance = if older { px(-605.) } else { px(605.) };
        let start = cx.update(|_, cx| {
            scroller.update(cx, |state, _| {
                // A smaller counter-event in the same frame still leaves
                // a net gesture toward the unloaded page.
                state.user_scroll(point(px(0.), -distance * 2.));
                state.user_scroll(point(px(0.), distance));
                position(state)
            })
        });
        for _ in 0..4 {
            draw(cx);
        }
        cx.update(|_, cx| {
            scroller.update(cx, |state, cx| {
                assert_eq!(state.page_edges(), (older, !older));
                assert_eq!(state.wheel.pending(), start + distance - position(state));
                assert!(state.wheel.pending().abs() >= px(460.));
                assert_eq!(state.step(Instant::now(), false), super::FrameStep::Idle);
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
            });
        });
        for _ in 0..6 {
            draw(cx);
        }
        cx.update(|_, cx| {
            let state = scroller.read(cx);
            assert_eq!(position(state) - start, distance);
            assert_eq!(state.wheel.pending(), px(0.));
        });
    }
}

#[test]
fn fast_steps_prefetch_one_page_and_keep_moving_when_it_arrives() {
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let cx = app.add_empty_window();
    for older in [true, false] {
        let scroller = cx.update(|_, cx| {
            cx.new(|_| {
                let mut state = folded_tail(false);
                state.archived = true;
                state.following = false;
                state.scrollbar.set_range(
                    Some(HistoryRange {
                        start: 100,
                        rows: 50,
                        total: 300,
                    }),
                    false,
                );
                state.list.scroll_to(ListOffset {
                    item_ix: if older { 40 } else { 6 },
                    offset_in_item: px(50.),
                });
                state
            })
        });
        let view = cx.update(|_, cx| {
            cx.new(|_| DisclosureRows {
                scroller: scroller.clone(),
                height: std::rc::Rc::new(std::cell::Cell::new(px(100.))),
            })
        });
        let draw = |cx: &mut ::gpui::VisualTestContext| {
            cx.draw(point(px(0.), px(0.)), size(px(300.), px(400.)), |_, _| {
                view.clone().into_any_element()
            });
        };
        let direction = if older { 1. } else { -1. };
        draw(cx);
        cx.update(|_, cx| {
            scroller.update(cx, |state, _| {
                assert_eq!(state.page_edges(), (false, false));
                state.user_scroll(point(px(0.), px(direction * 200.)));
            });
        });
        draw(cx);
        let next = cx.update(|_, cx| {
            scroller.update(cx, |state, cx| {
                assert_eq!(state.wheel.pending(), px(0.));
                assert_eq!(state.page_edges(), (older, !older));
                state.user_scroll(point(px(0.), px(direction * 800.)));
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
                let top = state.list.logical_scroll_top();
                ListOffset {
                    item_ix: if older {
                        top.item_ix - 2
                    } else {
                        top.item_ix + 2
                    },
                    ..top
                }
            })
        });
        draw(cx);
        cx.update(|_, cx| {
            let state = scroller.read(cx);
            assert_eq!(state.list.logical_scroll_top(), next);
            assert_eq!(state.wheel.pending(), px(-direction * 600.));
            assert_eq!(state.page_edges(), (false, false));
        });
    }
}

impl Render for DisclosureRows {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let height = self.height.get();
        super::ChatList::new(
            "disclosure-tail-regression",
            self.scroller.clone(),
            move |ix, _, _| {
                div()
                    .w_full()
                    .min_w_0()
                    .h(if ix == 3 { height } else { px(100.) })
                    .into_any_element()
            },
        )
    }
}

#[test]
fn a_middle_disclosure_keeps_its_anchor_without_a_temporary_scrollbar_extent() {
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let cx = app.add_empty_window();
    let scroller = cx.update(|_, cx| {
        cx.new(|_| {
            let mut state = ChatScroller::new(false);
            state.list.splice(0..0, 20);
            state.scrollbar.set_range(
                Some(HistoryRange {
                    start: 0,
                    rows: 20,
                    total: 20,
                }),
                false,
            );
            state.following = false;
            state.scroll_direction = Some(Direction::Older);
            state.list.scroll_to(ListOffset {
                item_ix: 3,
                offset_in_item: px(0.),
            });
            state
        })
    });
    let height = std::rc::Rc::new(std::cell::Cell::new(px(100.)));
    let view = cx.update(|_, cx| {
        cx.new(|_| DisclosureRows {
            scroller: scroller.clone(),
            height: height.clone(),
        })
    });
    let draw = |cx: &mut ::gpui::VisualTestContext| {
        cx.draw(point(px(0.), px(0.)), size(px(300.), px(600.)), |_, _| {
            view.clone().into_any_element()
        });
    };
    draw(cx);
    draw(cx);
    let (extent, anchor) = cx.update(|_, cx| {
        let state = scroller.read(cx);
        (
            state.scrollbar.content_size().height,
            state.list.logical_scroll_top(),
        )
    });
    cx.update(|_, cx| scroller.update(cx, |state, cx| state.toggled(3..4, true, cx)));
    draw(cx);
    cx.update(|_, cx| {
        let state = scroller.read(cx);
        assert_eq!(state.tail.height(), px(0.));
        assert_eq!(
            state.scrollbar.content_size().height,
            extent,
            "unused reserve is not document content"
        );
        assert_eq!(state.list.logical_scroll_top(), anchor);
    });
    height.set(px(300.));
    cx.update(|_, cx| scroller.update(cx, |state, cx| state.remeasure_items(3..4, cx)));
    draw(cx);
    cx.update(|_, cx| {
        let state = scroller.read(cx);
        assert_eq!(state.scrollbar.content_size().height, extent + px(200.));
        assert_eq!(state.list.logical_scroll_top(), anchor);
    });
    cx.update(|_, cx| {
        scroller.update(cx, |state, _| {
            let Some(Hold::Rows {
                until: Some(deadline),
                ..
            }) = state.hold
            else {
                panic!("expected a disclosure in motion");
            };
            let after = deadline + Duration::from_millis(1);
            state.step(after, true);
        })
    });
    draw(cx);
    cx.update(|_, cx| {
        scroller.update(cx, |state, _| state.step(Instant::now(), true));
    });
    draw(cx);
    cx.update(|_, cx| {
        let state = scroller.read(cx);
        assert_eq!(state.tail.height(), px(0.));
        assert_eq!(
            state.scrollbar.content_size().height,
            extent + px(200.),
            "hold expiry must not move the thumb back"
        );
        assert_eq!(state.list.logical_scroll_top(), anchor);
    });
}

#[test]
fn closing_a_disclosure_backfills_before_the_next_wheel_event() {
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let cx = app.add_empty_window();
    let anchor = ListOffset {
        item_ix: 2,
        offset_in_item: px(44.),
    };
    let scroller = cx.update(|_, cx| {
        cx.new(|_| {
            let mut state = ChatScroller::new(false);
            state.list.splice(0..0, 6);
            state.scrollbar.set_range(
                Some(HistoryRange {
                    start: 0,
                    rows: 6,
                    total: 6,
                }),
                false,
            );
            state.following = false;
            state.scroll_direction = Some(Direction::Older);
            state
        })
    });
    let height = std::rc::Rc::new(std::cell::Cell::new(px(400.)));
    let view = cx.update(|_, cx| {
        cx.new(|_| DisclosureRows {
            scroller: scroller.clone(),
            height: height.clone(),
        })
    });
    let draw = |cx: &mut ::gpui::VisualTestContext| {
        cx.draw(point(px(0.), px(0.)), size(px(300.), px(600.)), |_, _| {
            view.clone().into_any_element()
        });
    };
    draw(cx);
    cx.update(|_, cx| scroller.update(cx, |state, _| state.list.scroll_to(anchor)));
    draw(cx);
    cx.update(|_, cx| {
        assert_eq!(scroller.read(cx).list.logical_scroll_top(), anchor);
    });
    cx.update(|_, cx| scroller.update(cx, |state, cx| state.toggled(3..4, true, cx)));
    draw(cx);
    height.set(px(100.));
    cx.update(|_, cx| {
        scroller.update(cx, |state, _| {
            // The render performs the frame step just before laying out the
            // new height. Advance the deadline without adding a second step.
            let Some(Hold::Rows { until, .. }) = &mut state.hold else {
                panic!("expected a disclosure in motion");
            };
            *until = Some(Instant::now());
        });
    });
    draw(cx);
    draw(cx);
    let end = cx.update(|_, cx| {
        scroller.update(cx, |state, _| {
            assert!(state.list.logical_scroll_top().item_ix < anchor.item_ix);
            assert!(state.hold.is_none());
            assert_eq!(state.tail.height(), px(0.));
            assert!(state.gap(None) <= super::SETTLED);
            let end = state.scroll_offset();
            state.user_scroll(point(px(0.), px(3.)));
            end
        })
    });
    draw(cx);
    cx.update(|_, cx| {
        let state = scroller.read(cx);
        assert_eq!(state.scroll_offset(), end - px(3.));
    });
}

#[test]
fn bottom_collapse_keeps_the_next_message_still_even_away_from_the_end() {
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let cx = app.add_empty_window();
    let height = std::rc::Rc::new(std::cell::Cell::new(px(4200.)));
    let scroller = cx.update(|_, cx| {
        cx.new(|_| {
            let mut state = ChatScroller::new(false);
            state.list.splice(0..0, 15);
            state.following = false;
            state.list.scroll_to(ListOffset {
                item_ix: 3,
                offset_in_item: px(3810.),
            });
            state
        })
    });
    let view = cx.update(|_, cx| {
        cx.new(|_| DisclosureRows {
            scroller: scroller.clone(),
            height: height.clone(),
        })
    });
    let draw = |cx: &mut ::gpui::VisualTestContext| {
        cx.draw(point(px(0.), px(0.)), size(px(300.), px(600.)), |_, _| {
            view.clone().into_any_element()
        });
        cx.update(|_, cx| scroller.read(cx).list.bounds_for_item(4).unwrap().top())
    };
    let y = draw(cx);
    assert_eq!(y, px(390.));
    cx.update(|_, cx| scroller.update(cx, |state, cx| state.collapse_result(3, true, cx)));
    for shrinking in [2600., 800., 320., 180.] {
        height.set(px(shrinking));
        assert_eq!(draw(cx), y);
    }
    cx.update(|_, cx| {
        scroller.update(cx, |state, _| {
            state.user_scroll(point(px(0.), px(4.)));
            assert!(state.hold.is_none());
        })
    });
    assert_eq!(draw(cx), y + px(4.));
}

#[test]
fn a_large_tool_chain_animates_a_bounded_prefix_and_holds_the_anchor() {
    use crate::ui::chat::tool_chain::reveal_rows;
    assert_eq!(reveal_rows(5..8, 800.), 5..8);
    assert_eq!(reveal_rows(5..305, 800.), 5..57);
    assert_eq!(reveal_rows(5..305, 2400.), 5..101);

    let app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        cx.new(|cx| {
            let mut state = ChatScroller::new(true);
            state.list.splice(0..0, 300);
            let turns = state.turn_revision;
            state.toggled(0..300, true, cx);
            assert_eq!(
                state.turn_revision, turns,
                "a disclosure only changes layout"
            );
            assert!(!state.following);
            let now = Instant::now();
            assert!(state.hold(now, px(0.)));
            assert!(state.hold(now, px(0.)));
            assert!(state.hold(now + std::time::Duration::from_secs(1), px(0.)));
            assert!(!state.hold(now + std::time::Duration::from_secs(1), px(0.)));
            state
        })
    });
}

fn folded_tail(autoscroll: bool) -> ChatScroller {
    let state = ChatScroller::new(autoscroll);
    state.list.splice(0..0, 50);
    state.list.scroll_to(ListOffset {
        item_ix: 0,
        offset_in_item: px(0.),
    });
    state.scrollbar.set_range(
        Some(HistoryRange {
            start: 166,
            rows: 50,
            total: 216,
        }),
        false,
    );
    state
}

#[test]
fn page_edges_match_measured_rows_before_and_after_the_archive_boundary() {
    let mut state = folded_tail(false);
    for row in [0, 7, 8, 41, 42, 49] {
        state.list.scroll_to(ListOffset {
            item_ix: row,
            offset_in_item: px(0.),
        });
        let visible = state.visible_rows();
        for archived in [false, true] {
            for following in [false, true] {
                for direction in [None, Some(Direction::Older), Some(Direction::Newer)] {
                    state.archived = archived;
                    state.following = following;
                    state.scroll_direction = direction;
                    assert_eq!(
                        state.page_edges(),
                        (
                            !following && direction == Some(Direction::Older) && visible.start < 8,
                            archived
                                && direction == Some(Direction::Newer)
                                && visible.end.saturating_add(8) >= state.row_count()
                        )
                    );
                }
            }
        }
    }
}

#[::core::prelude::v1::test]
fn a_short_codex_archive_requests_only_the_explicit_scroll_direction() {
    // Codex has opaque cursor pages, not Core's absolute document range.
    // A short/folded page can expose both edges in one viewport.
    let mut state = ChatScroller::new(false);
    state.list.splice(0..0, 5);
    state.list.scroll_to(ListOffset {
        item_ix: 0,
        offset_in_item: px(0.),
    });
    state.archived = true;
    state.following = false;

    state.scroll_direction = Some(Direction::Newer);
    assert_eq!(state.page_edges(), (false, true));

    state.scroll_direction = Some(Direction::Older);
    assert_eq!(state.page_edges(), (true, false));

    state.scroll_direction = None;
    assert_eq!(
        state.page_edges(),
        (true, true),
        "idle fallback is unchanged"
    );
}

#[test]
fn newer_page_edge_uses_one_probe_when_the_required_row_is_offscreen() {
    let mut looked_up = Vec::new();
    assert!(!super::newer_edge(2, 192, |row| {
        looked_up.push(row);
        row < 185
    }));
    assert_eq!(looked_up, [191]);
    assert!(super::newer_edge(191, 192, |_| panic!(
        "the first row is enough"
    )));
    looked_up.clear();
    assert!(super::newer_edge(187, 192, |row| {
        looked_up.push(row);
        true
    }));
    assert_eq!(looked_up, [191, 187, 188, 189, 190]);
}

#[test]
fn newer_page_edge_matches_normal_visibility_for_folded_and_unmeasured_rows() {
    struct Rows(gpui_kit::ListState);

    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            gpui_kit::list(self.0.clone(), |row, _, _| {
                let height = if (1..=30).contains(&row) { 0. } else { 20. };
                div().h(px(height)).into_any_element()
            })
            .size_full()
        }
    }

    let mut app = ::gpui::TestAppContext::single();
    let cx = app.add_empty_window();
    let mut state = folded_tail(false);
    state.archived = true;
    state.scroll_direction = Some(Direction::Newer);
    state.list = state.list.measure_all();
    let view = cx.update(|_, cx| cx.new(|_| Rows(state.list.clone())));
    let draw = |cx: &mut ::gpui::VisualTestContext, height| {
        cx.draw(
            point(px(19.), px(13.)),
            size(px(300.), px(height)),
            |_, _| view.clone().into_any_element(),
        );
    };
    let check = |state: &ChatScroller, expected| {
        assert_eq!(state.page_edges().1, expected);
        assert_eq!(state.visible_rows().end + 8 >= state.row_count(), expected);
    };
    draw(cx, 220.);
    let boundary = state.list.bounds_for_item(41).unwrap();
    assert_eq!(boundary.top(), state.list.viewport_bounds().bottom());
    assert_eq!(state.list.bounds_for_item(15).unwrap().size.height, px(0.));
    check(&state, false);

    draw(cx, 221.);
    check(&state, true);
    state.list.remeasure_items(15..16);
    assert!(state.list.bounds_for_item(15).is_none());
    assert!(state.list.bounds_for_item(41).is_some());
    assert_eq!(state.visible_rows(), 0..15);
    check(&state, false);
    state.list.remeasure_items(41..42);
    check(&state, false);

    state.list.scroll_to(ListOffset {
        item_ix: 41,
        offset_in_item: px(0.),
    });
    check(&state, true);
}

#[test]
fn wheel_up_releases_a_short_resident_tail_without_any_pixel_movement() {
    let mut state = folded_tail(true);
    // Unmeasured/folded rows provide no local scroll room. Older history must
    // still become reachable, even on the first event after a page splice.
    assert_eq!(state.gap(None), px(0.));
    assert!(state.last_offset.is_none());
    state.user_scroll(point(px(0.), px(3.)));
    for _ in 0..3 {
        state.step(Instant::now(), true);
    }
    assert!(!state.following);
    assert!(state.visible_rows().start < 8);
}

#[test]
fn downward_wheel_at_the_end_resumes_following_after_manual_browsing() {
    let mut state = folded_tail(true);
    state.user_scroll(point(px(0.), px(3.)));
    state.step(Instant::now(), true);
    assert!(!state.following);
    state.user_scroll(point(px(0.), px(-3.)));
    state.step(Instant::now(), true);
    assert!(state.following);
}

fn following_from_measured_anchor() -> ChatScroller {
    struct Rows(gpui_kit::ListState);
    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            gpui_kit::list(self.0.clone(), |_, _, _| {
                div().h(px(100.)).into_any_element()
            })
            .size_full()
        }
    }

    let mut state = ChatScroller::new(true);
    state.list.reset(20);
    let list = state.list.clone().measure_all();
    let mut app = ::gpui::TestAppContext::single();
    app.add_empty_window()
        .draw(point(px(0.), px(0.)), size(px(300.), px(300.)), |_, cx| {
            cx.new(|_| Rows(list)).into_any_element()
        });
    state.list.scroll_to(ListOffset {
        item_ix: 10,
        offset_in_item: px(20.),
    });
    state.last_offset = Some(state.scroll_offset());
    state.last_logical_offset = Some(state.list.logical_scroll_top());
    state
}

#[test]
fn waiting_for_a_formatted_tail_keeps_the_native_measurement_and_reading_anchor() {
    let mut state = following_from_measured_anchor();
    let last = state.row_count() - 1;
    assert!(!state.following_visible_tail(last), "below the viewport");
    state.list.scroll_to(ListOffset {
        item_ix: last - 1,
        offset_in_item: px(0.),
    });
    assert!(state.following_visible_tail(last));
    assert!(!state.following_visible_tail(last - 1));
    let anchor = state.list.logical_scroll_top();
    let before = state.list.bounds_for_item(last).unwrap();
    state.pending_reply(last);
    assert_eq!(state.list.bounds_for_item(last), Some(before));
    assert_eq!(state.list.logical_scroll_top(), anchor);
    assert!(!state.dirty);

    state.autoscroll = false;
    assert!(!state.following_visible_tail(last));
    state.autoscroll = true;
    state.user_scroll(point(px(0.), px(12.)));
    assert!(!state.following_visible_tail(last), "the wheel took over");
}

#[test]
fn a_smaller_prefix_with_the_same_anchor_keeps_following() {
    let mut state = following_from_measured_anchor();
    let anchor = state.list.logical_scroll_top();
    let previous = state.scroll_offset();
    // Replace one measured row with an unmeasured item. This models
    // the prefix summary decreasing; production ChatScroller splices reset
    // their history separately. The native remeasurement path is tested below.
    state.list.splice(3..4, 1);
    assert_eq!(state.list.logical_scroll_top(), anchor);
    assert_eq!(state.scroll_offset(), previous - px(100.));
    assert!(state.gap(None) > super::SETTLED);

    state.step(Instant::now(), false);
    assert!(state.following);
    assert_eq!(state.list.logical_scroll_top().item_ix, 20);
}

#[test]
fn native_movement_to_an_earlier_item_still_pauses_following() {
    let mut state = following_from_measured_anchor();
    state.list.scroll_by(px(-25.));
    let anchor = state.list.logical_scroll_top();
    assert_eq!(anchor.item_ix, 9);
    state.step(Instant::now(), false);
    assert!(!state.following);
    assert_eq!(state.list.logical_scroll_top(), anchor);
}

#[test]
fn internal_layout_reflow_at_the_live_tail_does_not_offer_to_jump() {
    let mut state = following_from_measured_anchor();
    state.dirty = true;
    // A former activity row shrank and the native anchor moved during layout.
    state.list.scroll_by(px(-25.));
    assert_eq!(state.list.logical_scroll_top().item_ix, 9);
    state.step(Instant::now(), false);
    assert!(state.following);
    assert!(!state.scrolled_up());
    assert_eq!(state.list.logical_scroll_top().item_ix, 20);
}

#[test]
fn fractional_native_movement_within_an_item_still_pauses_following() {
    for (smaller_prefix, distance) in [(false, px(1.25)), (true, px(0.25))] {
        let mut state = following_from_measured_anchor();
        if smaller_prefix {
            state.list.splice(3..4, 1);
        }
        state.list.scroll_by(-distance);
        let anchor = state.list.logical_scroll_top();
        assert_eq!(anchor.item_ix, 10);
        assert_eq!(anchor.offset_in_item, px(20.) - distance);
        // Keep the existing >1px absolute threshold. The logical guard must
        // not add another 1px threshold that hides movement plus remeasurement.
        assert!(state.scroll_offset() < state.last_offset.unwrap() - px(1.));
        state.step(Instant::now(), false);
        assert!(!state.following);
        assert_eq!(state.list.logical_scroll_top(), anchor);
    }
}

#[test]
fn prefix_remeasurement_between_follow_frames_does_not_pause_the_glide() {
    struct Rows {
        list: gpui_kit::ListState,
        height: std::rc::Rc<std::cell::Cell<gpui_kit::Pixels>>,
    }
    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let height = self.height.clone();
            gpui_kit::list(self.list.clone(), move |ix, _, _| {
                div()
                    .w_full()
                    .h(if ix == 3 { height.get() } else { px(100.) })
                    .into_any_element()
            })
            .size_full()
        }
    }

    let mut app = ::gpui::TestAppContext::single();
    let cx = app.add_empty_window();
    let scroller = cx.update(|_, cx| {
        cx.new(|_| {
            let state = ChatScroller::new(true);
            state.list.reset_with_uniform_height(20, px(100.));
            state.list.scroll_to(ListOffset {
                item_ix: 4,
                offset_in_item: px(20.),
            });
            state
        })
    });
    let height = std::rc::Rc::new(std::cell::Cell::new(px(100.)));
    let view = cx.update(|_, cx| {
        cx.new(|cx| Rows {
            list: scroller.read(cx).list.clone(),
            height: height.clone(),
        })
    });
    // Lay out real ListState geometry without letting ChatList choose frame
    // times. The test drives the production step at explicit 240Hz intervals.
    let draw = |cx: &mut ::gpui::VisualTestContext| {
        cx.draw(point(px(0.), px(0.)), size(px(300.), px(600.)), |_, _| {
            view.clone().into_any_element()
        });
    };
    draw(cx);
    let start = Instant::now();
    cx.update(|_, cx| {
        scroller.update(cx, |state, _| {
            state.last_offset = Some(state.scroll_offset());
            state.last_logical_offset = Some(state.list.logical_scroll_top());
            state.last_frame = Some(start);
        });
    });

    for (frame, next_height) in [50., 25.].into_iter().enumerate() {
        let (before, anchor) = cx.update(|_, cx| {
            let state = scroller.read(cx);
            (state.scroll_offset(), state.list.logical_scroll_top())
        });
        let shrink = height.replace(px(next_height)) - px(next_height);
        cx.update(|_, cx| {
            scroller.update(cx, |state, cx| state.remeasure_items(3..4, cx));
            view.update(cx, |_, cx| cx.notify());
        });
        draw(cx);
        cx.update(|_, cx| {
            scroller.update(cx, |state, _| {
                assert_eq!(state.list.logical_scroll_top(), anchor);
                assert_eq!(state.scroll_offset(), before - shrink);
                let after_measurement = state.scroll_offset();
                let gap = state.gap(None);
                assert!(gap > super::SETTLED);
                assert!(gap < state.list.viewport_bounds().size.height * super::JUMP_VIEWPORTS);
                state.step(
                    start + Duration::from_secs_f64((frame + 1) as f64 / 240.),
                    true,
                );
                assert!(state.following, "geometry must not cancel follow");
                assert!(state.scroll_offset() > after_measurement);
                assert_eq!(
                    state.last_logical_offset,
                    Some(state.list.logical_scroll_top()),
                    "record the anchor after the automatic step"
                );
            });
        });
        draw(cx);
    }

    cx.update(|_, cx| {
        scroller.update(cx, |state, _| {
            let target = state.scroll_offset() - px(1.25);
            state.list.scrollbar_drag_started();
            state.list.set_offset_from_scrollbar(point(px(0.), -target));
            let anchor = state.list.logical_scroll_top();
            state.step(start + Duration::from_secs_f64(3. / 240.), true);
            assert!(!state.following, "native drag must still take over");
            assert_eq!(state.list.logical_scroll_top(), anchor);
        });
    });
}

#[test]
fn archived_wheel_movement_stays_paused_and_an_explicit_jump_still_works() {
    let app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        cx.new(|cx| {
            let mut state = folded_tail(true);
            state.list.reset_with_uniform_height(51, px(20.));
            state.set_archived(true, cx);
            let anchor = ListOffset {
                item_ix: 7,
                offset_in_item: px(4.),
            };
            state.list.scroll_to(anchor);
            state.wheel.layout.set(super::wheel::Layout::Ready);
            state.user_scroll(point(px(0.), px(-6.)));
            let now = Instant::now();
            assert_eq!(state.step(now, false), super::FrameStep::Scroll);
            assert!(!state.following);
            assert_eq!(
                state.list.logical_scroll_top(),
                ListOffset {
                    offset_in_item: px(10.),
                    ..anchor
                }
            );
            assert_eq!(state.last_offset, Some(px(150.)));

            state.scroll_to_end(cx);
            assert_eq!(state.step(now, false), super::FrameStep::Layout);
            assert!(state.following);
            assert_eq!(state.list.logical_scroll_top().item_ix, 51);
            assert_eq!(state.last_offset, None);
            state
        })
    });
}

#[test]
fn a_visible_tail_in_history_hides_the_jump_until_new_content_arrives() {
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let cx = app.add_empty_window();
    let range = HistoryRange {
        start: 166,
        rows: 3,
        total: 169,
    };
    let scroller = cx.update(|_, cx| {
        cx.new(|cx| {
            let mut state = ChatScroller::new(true);
            state.list.splice(0..0, 3);
            state.set_archived(true, cx);
            state.set_history_range(Some(range), false, false, cx);
            state
        })
    });
    let view = cx.update(|_, cx| {
        cx.new(|_| DisclosureRows {
            scroller: scroller.clone(),
            height: Default::default(),
        })
    });
    cx.draw(point(px(0.), px(0.)), size(px(300.), px(600.)), |_, _| {
        view.clone().into_any_element()
    });
    cx.update(|_, cx| {
        scroller.update(cx, |state, cx| {
            assert!(state.list.bounds_for_item(2).is_some());
            assert!(!state.scrolled_up());
            assert!(!state.following);

            state.set_history_range(
                Some(HistoryRange {
                    total: 170,
                    ..range
                }),
                false,
                false,
                cx,
            );
            assert!(state.scrolled_up());

            state.set_history_range(Some(range), false, true, cx);
            assert!(state.scrolled_up());

            state.set_history_range(None, false, false, cx);
            assert!(
                state.scrolled_up(),
                "an archive without a known range can hide newer rows"
            );
        });
    });
}

#[test]
fn wheel_after_a_seek_cancels_positioning_but_horizontal_child_input_does_not() {
    let mut state = folded_tail(true);
    state.scrollbar.set_offset(point(px(0.), px(-30.)));
    let target = state.scrollbar.take_target().unwrap();
    assert!(!state.scrollbar.scroll_to(target));
    assert_eq!(state.user_scroll(point(px(20.), px(1.))), None);
    assert_eq!(state.user_scroll(point(px(0.), px(3.))), Some(true));
    assert_eq!(state.user_scroll(point(px(0.), px(3.))), Some(false));
    state.step(Instant::now(), true);
    assert!(!state.following);
}

#[test]
fn submitting_anchors_at_the_end_before_the_next_animation_frame() {
    let app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        cx.new(|cx| {
            let mut state = folded_tail(true);
            state.list.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
            state.scroll_to_end_immediately(cx);
            assert_eq!(
                state.list.logical_scroll_top().item_ix,
                state.list.item_count()
            );
            state
        });
    });
}

#[test]
fn explicit_latest_cancels_pending_seek_and_releases_its_held_extent() {
    let mut app = ::gpui::TestAppContext::single();
    let cx = app.add_empty_window();
    let scroller = cx.update(|_, cx| cx.new(|_| folded_tail(true)));
    cx.update(|_, cx| {
        scroller.update(cx, |state, cx| {
            state.scrollbar.set_offset(point(px(0.), px(-30.)));
            let target = state.scrollbar.take_target().unwrap();
            assert!(!state.scrollbar.scroll_to(target));
            let extent = state.scrollbar.content_size().height;
            state.scroll_to_end(cx);
            assert!(state.following);
            assert!(
                !state.scrollbar.cancel_target(),
                "Latest already cancelled the pending target"
            );
            state.scrollbar.set_range(
                Some(HistoryRange {
                    start: 166,
                    rows: 51,
                    total: 217,
                }),
                false,
            );
            assert_eq!(state.scrollbar.content_size().height, extent + px(100.));
        })
    });
}

#[test]
fn wheel_can_retry_a_failed_page_at_the_same_edge() {
    let mut state = folded_tail(true);
    state.history_edges = (true, false);
    state.user_scroll(point(px(0.), px(3.)));
    assert!(!state.history_edges.0);
    assert!(!state.following);
    state.history_edges = (false, true);
    state.user_scroll(point(px(0.), px(-3.)));
    assert!(!state.history_edges.1);
}

#[test]
fn an_absolute_seek_leaves_neighbor_paging_idle_until_the_next_wheel_gesture() {
    let app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        cx.new(|cx| {
            let mut state = folded_tail(false);
            state.archived = true;
            state.user_scroll(point(px(0.), px(3.)));
            assert!(state.page_edges().0);
            state.scroll_to_history(
                ScrollTarget {
                    row: 166,
                    fraction: 0.,
                },
                cx,
            );
            state.splice(50..50, 1, cx);
            assert_eq!(state.page_edges(), (false, false));
            state.user_scroll(point(px(0.), px(3.)));
            assert!(state.page_edges().0);
            state
        });
    });
}

#[test]
fn wheel_down_respects_disabled_automatic_following() {
    let mut state = folded_tail(false);
    state.user_scroll(point(px(0.), px(3.)));
    state.user_scroll(point(px(0.), px(-3.)));
    state.step(Instant::now(), true);
    assert!(!state.following);
}

#[test]
fn wheel_down_releases_disclosure_room_at_the_natural_content_end() {
    let mut state = folded_tail(true);
    state.tail.hold(px(600.));
    state.hold = Some(Hold::Rows {
        rows: 0..1,
        below: None,
        until: Some(Instant::now() + Duration::from_secs(1)),
    });
    state.user_scroll(point(px(0.), px(30.)));
    assert!(state.hold.is_none());
    assert_eq!(state.tail.height(), px(600.));
    assert!(!state.following);
    state.user_scroll(point(px(0.), px(-30.)));
    assert_eq!(state.tail.height(), px(0.));
}

#[test]
fn feedback_updates_only_the_final_row_and_preserves_browsing_and_disclosure_state() {
    let mut state = folded_tail(true);
    state.user_scroll(point(px(0.), px(30.)));
    state.tail.hold(px(600.));
    let rows = state.row_count();
    let thinking = FooterState {
        queue: None,
        thinking: true,
        reserve_stamp: false,
        turn_note: None,
        receipt: None,
    };
    assert!(state.update_footer(thinking.clone()));
    assert_eq!(state.row_count(), rows);
    assert_eq!(state.list.item_count(), rows + 1);
    assert_eq!(state.tail.height(), px(600.));
    assert!(!state.following);
    assert_eq!(state.scroll_direction, Some(Direction::Older));
    // Animation redraws do not dirty list measurements again.
    state.dirty = false;
    assert!(!state.update_footer(thinking));
    assert!(!state.dirty);
    state.last_offset = Some(px(180.));
    assert!(state.measure_footer(px(32.)));
    assert!(state.last_offset.is_none());
    state.dirty = false;
    assert!(!state.measure_footer(px(32.)));
    assert!(!state.dirty);
    assert!(state.update_footer(FooterState::default()));
    assert!(state.measure_footer(px(0.)));
    assert_eq!(state.footer_height, px(0.));
    assert_eq!(state.tail.height(), px(600.));
    assert_eq!(state.row_count(), rows);
}

#[test]
fn receipt_identity_invalidates_the_local_tail_without_transcript_splices() {
    let mut state = folded_tail(true);
    let receipt = |id: &str| FooterState {
        queue: None,
        thinking: false,
        reserve_stamp: false,
        turn_note: None,
        receipt: Some(id.into()),
    };
    assert!(state.update_footer(receipt("send-1")));
    assert!(!state.update_footer(receipt("send-1")));
    assert!(state.update_footer(receipt("send-2")));
    assert_eq!(state.row_count(), 50);
    assert!(state.following);
    assert_eq!(state.tail.height(), px(0.));
}

#[test]
fn queue_changes_remeasure_the_footer_but_not_the_transcript() {
    let mut state = folded_tail(true);
    let rows = state.row_count();
    let queued = |seq| FooterState {
        queue: Some(("s".into(), seq, 1, true, false)),
        ..Default::default()
    };
    assert!(state.update_footer(queued(1)));
    assert!(state.footer.visible());
    assert!(!state.update_footer(queued(1)));
    assert!(state.update_footer(queued(2)));
    assert_eq!(state.row_count(), rows);
    assert!(state.update_footer(FooterState::default()));
    assert!(!state.footer.visible());
}

#[test]
fn queue_handoff_keeps_only_geometry_until_splice_or_timeout() {
    let app = ::gpui::TestAppContext::single();
    let scroller = app.update(|cx| cx.new(|_| folded_tail(true)));
    let remove = |state: &mut ChatScroller, cx: &mut Context<ChatScroller>| {
        state.update_footer(FooterState {
            queue: Some(("s".into(), 1, 1, true, false)),
            ..Default::default()
        });
        state.set_reading_gap(px(12.));
        state.measure_footer(px(80.));
        state.begin_queue_handoff(cx);
        state.update_footer(FooterState::default());
        state.measure_footer(px(0.));
        assert!(!state.footer.visible());
        assert_eq!(state.footer_min_height(), px(92.));
        assert_eq!(state.trailing_blank(), px(92.));
    };
    app.update(|cx| {
        scroller.update(cx, |state, cx| {
            remove(state, cx);
            state.append(1, cx);
            assert_eq!(state.footer_min_height(), px(0.));
            remove(state, cx);
        })
    });
    app.run_until_parked();
    app.executor()
        .advance_clock(super::motion::BASE + Duration::from_millis(1));
    app.run_until_parked();
    app.update(|cx| {
        scroller.update(cx, |state, cx| {
            assert_eq!(state.footer_min_height(), px(0.));
            assert_eq!(state.trailing_blank(), px(12.));
            state.following = false;
            state.update_footer(FooterState {
                queue: Some(("s".into(), 2, 1, true, false)),
                ..Default::default()
            });
            state.measure_footer(px(80.));
            state.begin_queue_handoff(cx);
            assert!(state.queue_handoff.is_none());
        })
    });
}

#[test]
fn natural_footer_consumes_disclosure_floor() {
    let mut state = folded_tail(true);
    assert!(state.update_footer(FooterState {
        queue: None,
        thinking: true,
        reserve_stamp: false,
        turn_note: None,
        receipt: None,
    }));
    assert!(state.measure_footer(px(32.)));
    state.tail.hold(px(32.));
    state.following = false;
    state.scroll_direction = None;
    let rows = state.row_count();
    // A layout with the same 32px footer fully covers the retained minimum.
    // No content disappears and no extra empty room remains at the bottom.
    assert!(state.measure_footer(px(32.)));
    assert_eq!(state.tail.height(), px(0.));
    assert!(!state.following);
    state.step(Instant::now(), true);
    assert!(state.following);
    assert_eq!(state.row_count(), rows);
    assert_eq!(state.footer_height, px(32.));
}

#[test]
fn footer_state_changes_cannot_consume_the_floor_using_a_stale_measurement() {
    let mut state = folded_tail(true);
    assert!(state.measure_footer(px(64.)));
    state.tail.hold(px(32.));
    assert!(state.update_footer(FooterState {
        queue: None,
        thinking: true,
        reserve_stamp: false,
        turn_note: None,
        receipt: None,
    }));
    assert_eq!(state.tail.height(), px(32.));
    // Only a fresh measurement is authoritative. The replacement caption
    // is shorter than the retained minimum and still needs the reservation.
    assert!(state.measure_footer(px(16.)));
    assert_eq!(state.tail.height(), px(32.));
}

#[test]
fn jump_status_starts_active_on_first_scroll_during_an_existing_run() {
    let at_tail = JumpStatus::new(true, false, false);
    let first_scroll = JumpStatus::new(true, false, true);
    assert!(!at_tail.wave());
    assert!(first_scroll.wave());
    assert_ne!(at_tail, first_scroll);
}

#[test]
fn returning_to_tail_and_back_renews_the_jump_animation_without_new_text() {
    let before = JumpStatus::new(true, false, true);
    let hidden = JumpStatus::new(true, false, false);
    let remounted = JumpStatus::new(true, false, true);
    // Both changes must invalidate the retained control even though neither
    // execution status nor transcript content changed in the meantime.
    assert_ne!(before, hidden);
    assert_ne!(hidden, remounted);
    assert!(before.wave());
    assert!(!hidden.wave());
    assert!(remounted.wave());
    assert_eq!(before, remounted);
}

#[test]
fn thinking_footer_drives_jump_status_without_execution_or_assistant_deltas() {
    let mut state = folded_tail(true);
    let rows = state.row_count();
    state.update_footer(FooterState {
        queue: None,
        thinking: true,
        reserve_stamp: false,
        turn_note: None,
        receipt: None,
    });
    assert!(JumpStatus::new(false, state.footer.thinking, true).wave());
    assert_eq!(state.row_count(), rows);
    state.dirty = false;
    // Sampling the animated control does not invalidate list measurements.
    assert!(JumpStatus::new(false, state.footer.thinking, true).wave());
    assert!(!state.dirty);
}

#[test]
fn finishing_while_jump_is_hidden_does_not_revive_old_activity_on_remount() {
    let running = JumpStatus::new(true, false, true);
    let finished_hidden = JumpStatus::new(false, false, false);
    assert_eq!(JumpStatus::new(true, false, false), finished_hidden);
    let finished_visible = JumpStatus::new(false, false, true);
    assert_ne!(running, finished_hidden);
    assert_ne!(finished_hidden, finished_visible);
    assert!(!finished_visible.wave());
    // An ordinary receipt is not a running/thinking signal.
    let mut state = folded_tail(true);
    state.update_footer(FooterState {
        queue: None,
        thinking: false,
        reserve_stamp: false,
        turn_note: None,
        receipt: Some("send-1".into()),
    });
    assert!(!JumpStatus::new(false, state.footer.thinking, true).wave());
}

#[test]
fn reading_space_shares_the_tail_floor_and_does_not_count_as_status() {
    let mut state = folded_tail(true);
    let count = state.list.item_count();
    assert!(state.set_reading_gap(px(24.)));
    assert!(!state.set_reading_gap(px(24.)));
    assert_eq!(state.footer_height, px(0.));
    assert_eq!(state.trailing_blank(), px(24.));
    state.tail.hold(px(24.));
    state.following = false;
    state.scroll_direction = None;
    // Natural reading space consumes this whole reservation: it must not
    // create a second 24px empty tail or keep following paused.
    assert!(state.measure_footer(px(0.)));
    assert_eq!(state.tail.height(), px(0.));
    state.step(Instant::now(), true);
    assert!(state.following);
    assert_eq!(state.list.item_count(), count);
}

#[test]
fn visible_footer_and_reading_space_consume_one_minimum_without_hiding_status() {
    let mut state = folded_tail(true);
    state.set_reading_gap(px(24.));
    state.update_footer(FooterState {
        queue: None,
        thinking: true,
        reserve_stamp: false,
        turn_note: None,
        receipt: None,
    });
    state.measure_footer(px(32.));
    state.tail.hold(px(80.));
    // The fallback sees 32px of real status, not an 80px blank reservation.
    assert_eq!(state.trailing_blank(), px(48.));
    assert!(!state.measure_footer(px(32.)));
    assert_eq!(state.tail.height(), px(80.));
    state.tail.clear();
    state.tail.hold(px(56.));
    assert!(state.measure_footer(px(32.)));
    assert_eq!(state.tail.height(), px(0.));
    assert_eq!(state.footer_height, px(32.));
    assert_eq!(state.trailing_blank(), px(24.));
}

#[test]
fn a_growing_viewport_reserves_room_before_layout_without_moving_a_paused_reader() {
    let mut state = folded_tail(true);
    state.following = false;
    state.scroll_direction = Some(Direction::Older);
    state.list.scroll_to(ListOffset {
        item_ix: 20,
        offset_in_item: px(7.),
    });
    let top = state.list.logical_scroll_top();
    assert!(!state.keep_end(size(px(800.), px(400.))));
    // Completing a plan grows the viewport before the next list prepaint.
    assert!(state.keep_end(size(px(800.), px(480.))));
    assert_eq!(state.tail.height(), px(480.));
    assert_eq!(state.list.logical_scroll_top(), top);
    assert!(!state.following);
    assert_eq!(state.scroll_direction, Some(Direction::Older));
    assert!(state.dirty);
    // Layout cannot grow the floor again; explicit downward input releases it.
    assert!(!state.keep_end(size(px(800.), px(480.))));
    state.user_scroll(point(px(0.), px(-3.)));
    assert_eq!(state.tail.height(), px(0.));
}

#[test]
fn viewport_growth_while_following_and_viewport_shrink_do_not_reserve_a_tail() {
    let mut state = folded_tail(true);
    state.keep_end(size(px(800.), px(400.)));
    assert!(!state.keep_end(size(px(800.), px(480.))));
    assert_eq!(state.tail.height(), px(0.));
    state.following = false;
    assert!(!state.keep_end(size(px(800.), px(320.))));
    assert_eq!(state.tail.height(), px(0.));
}

#[test]
fn disappearing_status_preserves_its_measured_space_only_for_a_paused_reader() {
    let mut state = folded_tail(true);
    state.set_reading_gap(px(24.));
    let thinking = FooterState {
        queue: None,
        thinking: true,
        reserve_stamp: false,
        turn_note: None,
        receipt: None,
    };
    state.update_footer(thinking.clone());
    state.measure_footer(px(32.));
    state.following = false;
    state.update_footer(FooterState::default());
    assert_eq!(state.tail.height(), px(56.));
    state.measure_footer(px(0.));
    assert_eq!(state.tail.height(), px(56.));
    assert!(!state.following);
    state.user_scroll(point(px(0.), px(-3.)));
    assert_eq!(state.tail.height(), px(0.));
    state.following = true;
    state.update_footer(thinking);
    state.measure_footer(px(32.));
    state.update_footer(FooterState::default());
    assert_eq!(state.tail.height(), px(0.));
}

#[::core::prelude::v1::test]
fn holding_the_same_scroll_direction_does_not_rearm_a_failed_history_edge() {
    let mut state = folded_tail(true);
    let older = point(px(0.), px(3.));
    state.user_scroll(older);
    // The page edge emitted once and its request failed without a splice.
    state.history_edges = (true, false);
    for _ in 0..30 {
        state.wheel.discard_pending();
        state.held_scroll(older);
        assert_eq!(state.history_edges, (true, false));
    }
    state.wheel.discard_pending();
    state.held_scroll(point(px(0.), px(-3.)));
    assert_eq!(state.history_edges, (false, false));
    // Wheel notches remain an explicit retry at the same edge.
    state.history_edges = (false, true);
    state.user_scroll(point(px(0.), px(-3.)));
    assert_eq!(state.history_edges, (false, false));
}
