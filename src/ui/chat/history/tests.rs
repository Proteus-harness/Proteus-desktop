use super::{
    CACHE_ROWS, Direction, History, HistoryRange, HistoryRead, HistoryWindow, PAGE_ROWS,
    ScrollTarget, seek_context,
};
use crate::transcript::{Change, Transcript};
use proteus_contracts::app_protocol::AppTranscriptBase;
use proteus_contracts::app_protocol::{
    AppTranscriptCursor, AppTranscriptMessage, AppTranscriptPage, AppTurnMetrics,
};
use proteus_contracts::domain::ModelRef;

fn rows(start: usize, end: usize) -> Vec<AppTranscriptMessage> {
    (start..end)
        .map(|i| AppTranscriptMessage {
            timestamp_ms: None,
            message_id: Some(uuid::Uuid::from_u128(i as u128 + 1)),
            phase: None,
            role: "user".into(),
            text: format!("row {i}"),
            images: vec![],
            tool: None,
            subagent: None,
            turn_metrics: None,
            streaming: false,
        })
        .collect()
}
fn cursor(revision: &str, before: usize) -> AppTranscriptCursor {
    AppTranscriptCursor {
        revision: revision.into(),
        before,
        base: None,
    }
}
fn page(start: usize, end: usize) -> AppTranscriptPage {
    AppTranscriptPage {
        revision: "first".into(),
        start,
        total: 1000,
        messages: rows(start, end),
        base: None,
    }
}
fn fixture() -> (History, Transcript) {
    let mut history = History::default();
    let mut live = Transcript::default();
    history.apply(&mut live, rows(950, 1000), Some(cursor("first", 950)));
    (history, live)
}

#[test]
fn page_arriving_before_render_uses_the_last_drag_position_or_keeps_the_current_window() {
    use crate::ui::chat::{Chat, Session};
    use gpui_kit::{AppContext as _, WeakEntity, component::scroll::ScrollbarHandle, point, px};
    use std::rc::Rc;

    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = app.add_empty_window();
    window.update(|window, cx| {
        let (history, live) = fixture();
        let chat = cx.new(|cx| {
            let mut session = Session::new("/synthetic/pointer-race".into());
            session.transcript = live;
            let mut chat = Chat::base(
                None,
                WeakEntity::new_invalid(),
                session,
                Rc::new(|_, _, _| None),
                window,
                cx,
            );
            chat.history = history;
            chat.scroller
                .update(cx, |state, cx| state.splice(0..0, 50, cx));
            chat.sync_history_range(cx);
            chat
        });
        chat.update(cx, |chat, cx| {
            let bar = chat.scroller.read(cx).scrollbar_handle();
            let response = page(475, 525);
            for (offset, matches_page) in [(10075., false), (51540., true)] {
                bar.start_drag();
                bar.set_offset(point(px(0.), px(-50025.)));
                let original = bar.take_target().unwrap();
                assert!(!bar.scroll_to(original));
                chat.history.seek = Some(original);
                let request = chat.begin_history_request(false).unwrap();
                bar.set_offset(point(px(0.), px(-offset)));
                bar.end_drag();
                let latest = bar.pending_target().unwrap();
                assert_ne!(latest, original);
                assert_eq!(
                    chat.finish_history_page(request, Some(&response), cx),
                    matches_page
                );
                assert!(!chat.history.loading());
                assert_eq!(chat.history.seek, matches_page.then_some(latest));
                assert_eq!(bar.pending_target(), (!matches_page).then_some(latest));
                assert_eq!(bar.offset().y, px(-offset));
                assert!(chat.history.archive.is_none());
            }
        });
    });
}

#[test]
fn active_terminal_disclosure_keeps_earlier_reasoning_out_of_disk_heights() {
    let mut messages = rows(0, 9);
    for message in &mut messages[1..7] {
        message.role = "reasoning".into();
    }
    messages[7].role = "system".into();
    messages[7].tool = Some(proteus_contracts::app_protocol::AppTranscriptTool {
        parent_call_id: None,
        terminal: Some(proteus_contracts::contracts::ToolTerminalRef {
            id: uuid::Uuid::from_u128(99),
            title: "terminal".into(),
            tty: true,
        }),
        call_id: "terminal".into(),
        name: "terminal".into(),
        args: serde_json::Value::Null,
        effective_args: None,
        status: "running".into(),
        result: None,
        metadata: serde_json::Value::Null,
    });
    let mut live = Transcript::default();
    live.reset(messages);
    let entries = live.entries();
    let opened = [entries[2].key, entries[5].key, entries[7].key];
    assert_eq!(
        super::disclosed_ranges(entries, |key| opened.contains(&key)),
        vec![1..8],
    );
}

#[test]
fn confirming_an_interrupted_reply_keeps_it_at_the_end_without_inventing_older_rows() {
    let mut history = History::default();
    let mut live = Transcript::default();
    let mut reply = rows(1, 2);
    reply[0].role = "assistant".into();
    history.apply(&mut live, reply.clone(), None);
    assert!(history.align_short_tail(&live));
    assert!(history.older_cursor().is_none());
    history.apply(&mut live, reply, Some(cursor("verified", 0)));
    assert!(history.align_short_tail(&live));
    assert!(!history.can_fill_startup_tail(&live));

    history.apply(&mut live, rows(0, 2), Some(cursor("complete", 0)));
    assert!(!history.align_short_tail(&live));
    history.apply(&mut live, rows(1, 2), Some(cursor("clipped", 1)));
    assert!(history.align_short_tail(&live));
    let request = history.older_cursor().unwrap();
    let mut older = page(0, 1);
    older.revision = request.revision.clone();
    history
        .accept_page(&live, Direction::Older, &request, older, 0..1)
        .unwrap();
    assert!(history.archived());
    assert!(!history.align_short_tail(&live));
}

#[test]
fn large_live_tail_defers_older_rows_until_browsing() {
    let (mut history, mut live) = fixture();
    let mut messages = rows(999, 1000);
    messages[0].text = "t".repeat(512 * 1024);
    history.apply(&mut live, messages, Some(cursor("first", 999)));
    assert!(!history.can_fill_startup_tail(&live));
    let request = history.request(Direction::Older, &live).unwrap();
    assert_eq!(request.before, 999);
    assert!(
        history
            .accept_page(&live, Direction::Older, &request, page(997, 999), 0..1)
            .is_some()
    );
    assert_eq!(history.window_start(), 997);
}

#[test]
fn a_heavy_folded_tail_still_fills_the_measured_viewport() {
    let (mut history, mut live) = fixture();
    let mut messages = rows(950, 1000);
    for (i, row) in messages[..49].iter_mut().enumerate() {
        row.role = "system".into();
        row.tool = Some(proteus_contracts::app_protocol::AppTranscriptTool {
            call_id: i.to_string(),
            name: "shell".into(),
            parent_call_id: None,
            terminal: None,
            args: serde_json::Value::Null,
            effective_args: None,
            status: "done".into(),
            result: Some("x".repeat(4096)),
            metadata: serde_json::Value::Null,
        });
    }
    messages[49].role = "assistant".into();
    history.apply(&mut live, messages, Some(cursor("first", 950)));
    assert_eq!(live.remaining_bytes(128 * 1024), 0);
    assert!(history.can_fill_startup_tail(&live));
    let request = history.older_cursor().unwrap();
    let mut earlier = page(900, 950);
    earlier.messages[46].text = "x".repeat(super::CACHE_BYTES);
    assert_eq!(
        history.prepend_startup_page(&mut live, &request, earlier),
        Some((
            Change::Spliced {
                start: 0,
                removed: 0,
                inserted: 3
            },
            false
        ))
    );
    assert_eq!(history.older_cursor().unwrap().before, 947);
    assert_eq!(live.entries()[0].text.as_ref(), "row 947");
    assert_eq!(live.entries()[3].text.as_ref(), "row 950");
    assert_eq!(live.entries().last().unwrap().text.as_ref(), "row 999");
}

#[test]
fn startup_does_not_skip_rows_if_the_live_tail_grew_while_loading() {
    let (mut history, mut live) = fixture();
    history.apply(&mut live, rows(804, 1000), Some(cursor("first", 804)));
    let request = history.older_cursor().unwrap();
    live.push_user(None, "just sent", vec![]);
    history
        .prepend_startup_page(&mut live, &request, page(754, 804))
        .unwrap();
    assert_eq!(live.entries().len(), CACHE_ROWS);
    assert_eq!(history.older_cursor().unwrap().before, 801);
    assert_eq!(live.entries()[0].text.as_ref(), "row 801");
    assert_eq!(live.entries().last().unwrap().text.as_ref(), "just sent");
    assert!(!history.can_fill_startup_tail(&live));
}

#[test]
fn startup_pages_extend_the_live_tail_without_resetting_existing_rows() {
    let (mut history, mut live) = fixture();
    let first_live = live.entries()[0].key;
    for end in [950, 900, 850] {
        assert!(history.can_fill_startup_tail(&live));
        let requested = history.request(Direction::Older, &live).unwrap();
        assert_eq!(requested.before, end);
        let adjacent = page(end - 50, end);
        assert_eq!(
            history.prepend_startup_page(&mut live, &requested, adjacent),
            Some((
                Change::Spliced {
                    start: 0,
                    removed: 0,
                    inserted: 50
                },
                true
            ))
        );
    }
    assert!(!history.can_fill_startup_tail(&live));
    live.push_user(None, "a new live reply", Vec::new());
    assert_eq!(live.entries()[150].key, first_live);
    assert_eq!(
        live.entries().last().unwrap().text.as_ref(),
        "a new live reply"
    );
    assert!(history.at_live_tail(&live));
    assert!(!history.archived());
    assert_eq!(
        history.range(&live).unwrap(),
        HistoryRange {
            start: 800,
            rows: 201,
            total: 1001
        }
    );
}

#[test]
fn startup_pages_reject_stale_nonadjacent_and_over_budget_responses() {
    let (mut history, mut live) = fixture();
    let requested = history.request(Direction::Older, &live).unwrap();
    assert!(
        history
            .prepend_startup_page(&mut live, &requested, page(899, 949))
            .is_none()
    );
    let existing = live.entries().as_ptr();
    let mut oversized = page(900, 950);
    oversized.messages.last_mut().unwrap().text = "x".repeat(super::CACHE_BYTES);
    assert!(
        history
            .prepend_startup_page(&mut live, &requested, oversized)
            .is_none()
    );
    assert_eq!(
        history.request(Direction::Older, &live).unwrap().before,
        950
    );
    assert_eq!(live.entries().len(), 50);
    assert_eq!(live.entries().as_ptr(), existing);
    let mut sibling = live.empty_window();
    sibling.push_user(None, "another view", vec![]);
    assert_eq!(sibling.entries()[0].key, 101);

    history.apply(&mut live, rows(950, 1000), Some(cursor("second", 950)));
    assert!(
        history
            .prepend_startup_page(&mut live, &requested, page(900, 950))
            .is_none()
    );

    history.apply(&mut live, rows(800, 1000), Some(cursor("first", 800)));
    let requested = history.request(Direction::Older, &live).unwrap();
    assert!(
        history
            .prepend_startup_page(&mut live, &requested, page(750, 800))
            .is_none()
    );
    assert_eq!(live.entries().len(), CACHE_ROWS);
}

#[test]
fn height_document_rebases_are_separate_from_paging_and_distant_seeks() {
    let (mut history, mut live) = fixture();
    assert_eq!(history.take_height_rebase(), Some(None));
    history.apply(&mut live, rows(950, 1000), Some(cursor("first", 950)));
    assert_eq!(history.take_height_rebase(), None);

    let requested = history.request(Direction::Older, &live).unwrap();
    history
        .accept_page(&live, Direction::Older, &requested, page(900, 950), 0..2)
        .unwrap();
    assert_eq!(history.take_height_rebase(), None);
    history.seek = Some(super::ScrollTarget {
        row: 500,
        fraction: 0.25,
    });
    let requested = history.seek_cursor().unwrap();
    history
        .accept_seek(&live, &requested, page(475, 525))
        .unwrap();
    assert_eq!(history.take_height_rebase(), None);
    history.latest(&live);
    assert_eq!(history.take_height_rebase(), None);
}

#[test]
fn snapshot_live_updates_invalidate_visited_tail_even_with_the_same_archive_revision() {
    let (mut history, mut live) = fixture();
    history.take_height_rebase();
    history.take_live_height_rows();
    history.apply(&mut live, rows(950, 1000), Some(cursor("first", 950)));
    assert_eq!(history.take_live_height_rows(), None);

    let mut updated = rows(950, 1000);
    updated.last_mut().unwrap().text = "a live row grew without rewriting the archive".into();
    history.apply(&mut live, updated, Some(cursor("first", 950)));
    assert_eq!(history.take_height_rebase(), None);
    assert_eq!(history.take_live_height_rows(), Some(949..usize::MAX));
    assert_eq!(history.take_live_height_rows(), None);
}

#[test]
fn verified_snapshot_rebases_merge_to_the_oldest_proven_prefix_and_unknown_wins() {
    let (mut history, mut live) = fixture();
    history.take_height_rebase();
    let mut next = cursor("second", 952);
    next.base = Some(AppTranscriptBase {
        revision: "first".into(),
        common_prefix: 1000,
    });
    history.apply(&mut live, rows(952, 1002), Some(next));
    let mut next = cursor("third", 952);
    next.base = Some(AppTranscriptBase {
        revision: "second".into(),
        common_prefix: 975,
    });
    history.apply(&mut live, rows(952, 1002), Some(next));
    // The previous row's timestamp/footer depends on its new successor.
    assert_eq!(history.take_height_rebase(), Some(Some(974)));

    history.apply(&mut live, rows(952, 1002), Some(cursor("unrelated", 952)));
    let mut next = cursor("related-again", 952);
    next.base = Some(AppTranscriptBase {
        revision: "unrelated".into(),
        common_prefix: 1002,
    });
    history.apply(&mut live, rows(952, 1002), Some(next));
    assert_eq!(history.take_height_rebase(), Some(None));
    assert_eq!(history.take_height_rebase(), None);
}

#[test]
fn hidden_live_height_invalidation_uses_global_tail_coordinates_after_paging() {
    let (mut history, live) = fixture();
    assert_eq!(history.mutable_tail(), 949..usize::MAX);
    for end in [950, 900, 850] {
        let requested = history.request(Direction::Older, &live).unwrap();
        assert_eq!(requested.before, end);
        history
            .accept_page(
                &live,
                Direction::Older,
                &requested,
                page(end - 50, end),
                0..2,
            )
            .unwrap();
        assert_eq!(history.mutable_tail(), 949..usize::MAX);
    }
    assert!(history.archived());
    assert_ne!(history.archive.as_ref().unwrap().start, 949);
    assert_eq!(History::default().mutable_tail(), 0..usize::MAX);
}

#[test]
fn unchanged_snapshot_cancels_request_and_same_edge_can_retry_without_duplicate_completion() {
    let (mut history, mut live) = fixture();
    let keys: Vec<_> = live.entries().iter().map(|entry| entry.key).collect();
    let old = history.begin_request(HistoryRead::Live).unwrap();
    assert!(history.request_pending());
    assert!(history.begin_request(HistoryRead::Live).is_none());
    let (change, display) = history.apply(&mut live, rows(950, 1000), Some(cursor("first", 950)));
    assert_eq!(change, Change::None);
    assert_eq!(display, vec![Change::None]);
    assert!(!history.request_pending());
    assert_eq!(
        live.entries()
            .iter()
            .map(|entry| entry.key)
            .collect::<Vec<_>>(),
        keys
    );
    let next = history.begin_request(HistoryRead::Live).unwrap();
    assert_ne!(old, next);
    assert!(history.finish_request(old).is_none());
    assert!(
        history.request_pending(),
        "stale completion must not unlock the replacement"
    );
    assert_eq!(
        history.finish_request(next),
        Some((HistoryRead::Live, true))
    );
    assert!(history.finish_request(next).is_none());
    // A network error finishes the request too, so the next explicit gesture can retry.
    assert!(history.begin_request(HistoryRead::Live).is_some());
}

#[test]
fn page_admission_reopens_after_a_failed_read_but_waits_for_a_queued_seek() {
    let (mut history, _) = fixture();
    let request = history.begin_request(HistoryRead::Live).unwrap();
    assert!(history.page_blocked());
    // A failed page releases the slot without advancing the cursor.
    history.finish_request(request).unwrap();
    assert!(!history.page_blocked());

    let retry = history.begin_request(HistoryRead::Live).unwrap();
    history.seek = Some(ScrollTarget {
        row: 500,
        fraction: 0.,
    });
    history.finish_request(retry).unwrap();
    assert!(history.page_blocked());
    assert!(history.cancel_seek());
    assert!(!history.page_blocked());
}

#[test]
fn return_to_tail_invalidates_an_in_flight_page_without_poisoning_next_request() {
    let (mut history, live) = fixture();
    let requested = history.request(Direction::Older, &live).unwrap();
    history
        .accept_page(&live, Direction::Older, &requested, page(900, 950), 0..2)
        .unwrap();
    let old = history.begin_request(HistoryRead::Live).unwrap();
    history.latest(&live);
    let next = history.begin_request(HistoryRead::Live).unwrap();
    assert!(history.finish_request(old).is_none());
    assert_eq!(
        history.finish_request(next),
        Some((HistoryRead::Live, true))
    );
}

#[test]
fn wrapped_page_end_cannot_replace_the_live_view() {
    let (mut history, mut live) = fixture();
    let requested = cursor("first", 1);
    history.apply(&mut live, rows(1, 3), Some(requested.clone()));
    let mut reply = page(0, 2);
    reply.start = usize::MAX;
    assert!(
        history
            .accept_page(&live, Direction::Older, &requested, reply, 0..1)
            .is_none()
    );
    assert!(!history.archived());
}

#[test]
fn stray_pages_cannot_detach_the_live_view() {
    for (direction, start, end) in [(Direction::Older, 800, 850), (Direction::Newer, 1000, 1050)] {
        let (mut history, mut live) = fixture();
        let requested = cursor("first", end);
        let mut stray = page(start, end);
        stray.total = stray.total.max(end);
        assert!(
            history
                .accept_page(&live, direction, &requested, stray, 0..2)
                .is_none(),
            "{direction:?} page has no adjacent archive"
        );
        assert!(!history.archived());

        live.push_user(None, "still in the live view", vec![]);
        let displayed = history.displayed(&live).entries();
        assert_eq!(
            displayed.last().unwrap().text.as_ref(),
            "still in the live view"
        );

        let requested = history.request(Direction::Older, &live).unwrap();
        let mut adjacent = page(900, 950);
        adjacent.total = 1001;
        assert!(
            history
                .accept_page(&live, Direction::Older, &requested, adjacent, 0..2)
                .is_some()
        );
        assert_eq!(history.range(&live).unwrap().start, 900);
        assert_eq!(history.displayed(&live).entries().len(), 101);
    }
}

#[test]
fn pages_move_both_ways_without_retaining_the_entire_visited_history() {
    let (mut history, live) = fixture();
    // Visit the whole fixture upward; all fetched data remains recoverable on disk.
    for end in (50..=950).rev().step_by(50) {
        let requested = history.request(Direction::Older, &live).unwrap();
        assert_eq!(requested.before, end);
        let displayed = history.displayed(&live);
        let anchor = displayed.entries()[3].key;
        history
            .accept_page(
                &live,
                Direction::Older,
                &requested,
                page(end - 50, end),
                3..6,
            )
            .unwrap();
        let displayed = history.displayed(&live);
        assert_eq!(displayed.entries()[53].key, anchor);
        assert!(displayed.entries().len() <= CACHE_ROWS);
        assert_eq!(live.entries().len(), 50);
    }
    assert!(history.request(Direction::Older, &live).is_none());
    assert_eq!(history.archive.as_ref().unwrap().start, 0);
    // The newer direction reloads evicted pages in their original order.
    while history.archive.as_ref().unwrap().end() < 950 {
        let requested = history.request(Direction::Newer, &live).unwrap();
        let start = history.archive.as_ref().unwrap().end();
        let len = history.displayed(&live).entries().len();
        let anchor = history.displayed(&live).entries()[len - 5].key;
        history
            .accept_page(
                &live,
                Direction::Newer,
                &requested,
                page(start, requested.before),
                len - 5..len - 2,
            )
            .unwrap();
        let displayed = history.displayed(&live);
        assert!(displayed.entries().iter().any(|row| row.key == anchor));
        assert!(displayed.entries().len() <= CACHE_ROWS);
        let start = history.archive.as_ref().unwrap().start;
        for (offset, row) in displayed.entries().iter().enumerate() {
            assert_eq!(&*row.text, format!("row {}", start + offset));
        }
    }
    let len = history.displayed(&live).entries().len();
    history.merge_tail(&live, len - 5..len);
    let archived = history.displayed(&live).entries();
    assert_eq!(&*archived.last().unwrap().text, "row 999");
    let anchor = archived.last().unwrap().key;
    let changes = history.latest(&live);
    assert!(!history.archived());
    assert_eq!(live.entries().last().unwrap().key, anchor);
    assert!(
        changes
            .iter()
            .all(|change| !matches!(change, Change::Spliced { removed: 200, .. }))
    );
}

#[::core::prelude::v1::test]
fn trimming_head_before_live_append_remeasures_the_retained_tool_seam() {
    use crate::ui::chat::row_layout::spliced_tool_runs;

    let (mut history, mut live) = fixture();
    let mut upcoming = rows(950, 1000);
    upcoming[0].role = "reasoning".into();
    live.reset(upcoming);
    let mut old = rows(750, 950);
    old[198].role = "reasoning".into();
    old[199].role = "reasoning".into();
    let mut archive = live.clone();
    archive.remove(0..archive.entries().len());
    archive.prepend_archive_page(old);
    let anchor = archive.entries()[175].key;
    history.archive = Some(super::HistoryWindow {
        start: 750,
        transcript: archive,
        unseen_edit: false,
    });

    let changes = history.merge_tail(&live, 175..195);
    let final_rows = history.displayed(&live).entries();
    assert_eq!(history.window_start(), 800);
    assert_eq!(final_rows.len(), 200);
    assert_eq!(final_rows[125].key, anchor);
    let mut count = 200;
    let mut anchor_row = 175;
    let mut seam_remeasured = false;
    for change in changes {
        let Change::Spliced {
            start,
            removed,
            inserted,
        } = change
        else {
            panic!("unexpected edit");
        };
        assert!(start + removed <= count);
        if start <= anchor_row {
            assert!(start + removed <= anchor_row);
            anchor_row = anchor_row - removed + inserted;
        }
        count = count - removed + inserted;
        seam_remeasured |= spliced_tool_runs(final_rows, start, inserted)
            .into_iter()
            .flatten()
            .any(|rows| rows == (148..151) && rows.end <= count);
    }
    assert_eq!(count, final_rows.len());
    assert_eq!(final_rows[anchor_row].key, anchor);
    assert!(
        seam_remeasured,
        "retained tool seam must be refreshed in final coordinates"
    );
}

#[test]
fn open_child_chain_survives_scrolling_through_the_live_seam_and_refresh() {
    use crate::ui::chat::Chat;
    use crate::ui::chat::readonly::Target;
    use gpui_kit::{AppContext as _, WeakEntity};
    use proteus_contracts::app_protocol::AppSubagentSession;

    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = app.add_empty_window();
    window.update(|window, cx| {
        let parent = crate::tabs::chat(std::path::Path::new("/saved/parent"));
        let target = Target {
            owner: parent.clone(),
            parent,
            child_thread_id: Some("child".into()),
            session: AppSubagentSession {
                session_id: uuid::Uuid::from_u128(1),
                session_dir: "/saved/child".into(),
            },
        };
        let chat = cx.new(|cx| {
            Chat::saved_subagent(
                crate::api::Api::new("http://127.0.0.1:1", "synthetic-never-used"),
                WeakEntity::new_invalid(),
                &target.id(),
                target,
                Some("running".into()),
                window,
                cx,
            )
        });
        let calls = |start, end| {
            let mut page = page(start, end);
            for (id, row) in (start..end).zip(&mut page.messages) {
                if (945..971).contains(&id) || id == 990 {
                    row.role = "system".into();
                    row.tool = Some(proteus_contracts::app_protocol::AppTranscriptTool {
                        call_id: id.to_string(),
                        name: "shell".into(),
                        parent_call_id: None,
                        terminal: None,
                        args: serde_json::Value::Null,
                        effective_args: None,
                        status: "done".into(),
                        result: Some("ok".into()),
                        metadata: serde_json::Value::Null,
                    });
                }
            }
            page
        };
        chat.update(cx, |chat, cx| {
            chat.apply_saved_tail(calls(950, 1000), cx);
            let live = &chat.session.transcript;
            let requested = chat.history.older_cursor().unwrap();
            let changes = chat
                .history
                .accept_page(live, Direction::Older, &requested, calls(900, 950), 0..2)
                .unwrap();
            chat.apply_history_changes(changes, cx);
            let first = chat.display_transcript().entries()[45].key;
            let retained = chat.display_transcript().entries()[50].key;
            let detail = chat.display_transcript().entries()[56].key;
            chat.toggle_chain(first, cx);
            assert!(chat.chain_open(first));
            let changes = chat.history.merge_tail(&chat.session.transcript, 52..66);
            chat.apply_history_changes(changes, cx);
            assert!(!chat.chain_open(first));
            assert!(
                chat.chain_open(retained),
                "scroll evicted the original header"
            );
            assert!(!chat.chain_open(chat.display_transcript().entries()[40].key));
            chat.toggle_expanded(detail, cx);
            chat.apply_saved_tail(calls(953, 1000), cx);
            let head = chat.display_transcript().entries()[0].key;
            assert!(chat.chain_open(head));
            assert!(chat.expanded.contains(&detail));
            chat.toggle_chain(head, cx);
            assert!(chat.open_chains.is_empty());
            chat.apply_saved_tail(calls(954, 1000), cx);
            assert!(chat.open_chains.is_empty(), "manual collapse must stick");
        });
    });
}

#[test]
fn overlapping_live_tail_keeps_older_visible_rows_until_the_anchor_reaches_live() {
    let (mut history, live) = fixture();
    let requested = history.request(Direction::Older, &live).unwrap();
    history
        .accept_page(&live, Direction::Older, &requested, page(900, 950), 0..2)
        .unwrap();
    assert!(history.request(Direction::Newer, &live).is_none());
    let list = gpui_kit::ListState::new(100, gpui_kit::ListAlignment::Top, gpui_kit::px(400.));
    // The live rows already overlap, but row 949 is still on screen above a
    // short folded tail. A near-bottom prefetch must not evict that row.
    list.scroll_to(gpui_kit::ListOffset {
        item_ix: 49,
        offset_in_item: gpui_kit::px(19.),
    });
    let anchor = history.displayed(&live).entries()[49].key;
    assert!(history.merge_tail(&live, 49..100).is_empty());
    assert!(history.archived());
    assert_eq!(history.displayed(&live).entries()[49].key, anchor);
    assert_eq!(history.displayed(&live).entries().len(), 100);

    // Once the first visible row belongs to live, only the off-screen prefix
    // is removed. The native logical offset must keep its key and pixels.
    list.scroll_to(gpui_kit::ListOffset {
        item_ix: 50,
        offset_in_item: gpui_kit::px(7.),
    });
    let anchor = history.displayed(&live).entries()[50].key;
    for change in history.merge_tail(&live, 50..100) {
        if let Change::Spliced {
            start,
            removed,
            inserted,
        } = change
        {
            list.splice(start..start + removed, inserted);
        }
    }
    assert!(!history.archived());
    let offset = list.logical_scroll_top();
    assert_eq!(offset.item_ix, 0);
    assert_eq!(offset.offset_in_item, gpui_kit::px(7.));
    assert_eq!(live.entries()[offset.item_ix].key, anchor);
    assert_eq!(list.item_count(), live.entries().len());
}

#[test]
fn overlapping_history_can_hide_a_live_edit_without_gaining_a_row() {
    let (mut history, mut live) = fixture();
    let requested = history.request(Direction::Older, &live).unwrap();
    history
        .accept_page(&live, Direction::Older, &requested, page(900, 950), 0..2)
        .unwrap();
    assert!(history.at_live_tail(&live));
    assert!(!history.archive.as_ref().unwrap().unseen_edit);
    assert!(!history.note_live_change(Change::Pushed));

    let mut revised = rows(950, 1000);
    revised.last_mut().unwrap().text = "updated live reply".into();
    history.apply(&mut live, revised, Some(cursor("first", 950)));
    assert!(history.at_live_tail(&live));
    assert!(history.archive.as_ref().unwrap().unseen_edit);
    assert_eq!(
        &*history.displayed(&live).entries().last().unwrap().text,
        "row 999"
    );

    history.latest(&live);
    assert!(history.archive.is_none());
    assert_eq!(
        &*history.displayed(&live).entries().last().unwrap().text,
        "updated live reply"
    );
}

#[test]
fn turn_metrics_survive_paging_and_remeasure_the_anchor_when_returning_to_live() {
    use gpui_kit::{ListAlignment, ListOffset, ListState, px};

    let mut history = History::default();
    let mut live = Transcript::default();
    let mut messages = rows(950, 1000);
    messages[0].role = "assistant".into();
    let metrics = AppTurnMetrics {
        input_tokens: None,
        cached_input_tokens: None,
        models: vec![ModelRef::new("provider", "model")],
        output_tokens: Some(123),
        elapsed_ms: Some(7_500),
    };
    messages[0].turn_metrics = Some(Box::new(metrics.clone()));
    history.apply(&mut live, messages.clone(), Some(cursor("first", 950)));

    let mut older = page(900, 950);
    older.messages[49].role = "assistant".into();
    older.messages[49].turn_metrics = Some(Box::new(metrics.clone()));
    let encoded = serde_json::to_vec(&older).unwrap();
    let decoded = serde_json::from_slice(&encoded).unwrap();
    let request = history.request(Direction::Older, &live).unwrap();
    history
        .accept_page(&live, Direction::Older, &request, decoded, 0..2)
        .unwrap();
    let displayed = history.displayed(&live).entries();
    assert_eq!(displayed[49].turn_metrics.as_deref(), Some(&metrics));
    let frozen = displayed[50].turn_metrics.as_ref().unwrap();
    assert!(std::sync::Arc::ptr_eq(
        frozen,
        live.entries()[0].turn_metrics.as_ref().unwrap(),
    ));
    let anchor = displayed[50].key;

    let mut revised = metrics.clone();
    revised.output_tokens = Some(456);
    messages[0].turn_metrics = Some(Box::new(revised.clone()));
    let (change, display) = history.apply(&mut live, messages, Some(cursor("first", 950)));
    assert_eq!(change, Change::Updated(0));
    assert!(display.is_empty());
    assert!(!history.archive.as_ref().unwrap().unseen_edit);
    assert_eq!(
        history.displayed(&live).entries()[50]
            .turn_metrics
            .as_deref(),
        Some(&metrics),
    );

    let list = ListState::new(100, ListAlignment::Top, px(400.));
    list.scroll_to(ListOffset {
        item_ix: 50,
        offset_in_item: px(7.),
    });
    let changes = history.merge_tail(&live, 50..100);
    assert_eq!(
        changes,
        [
            Change::Spliced {
                start: 0,
                removed: 50,
                inserted: 0,
            },
            Change::Updated(0),
        ],
    );
    list.splice(0..50, 0);
    list.remeasure_items(0..1);
    let offset = list.logical_scroll_top();
    let row = &history.displayed(&live).entries()[offset.item_ix];
    assert_eq!(offset.offset_in_item, px(7.));
    assert_eq!(row.key, anchor);
    assert_eq!(row.turn_metrics.as_deref(), Some(&revised));
}

#[test]
fn byte_budget_counts_tool_payloads_and_preserves_visible_rows() {
    let (mut history, live) = fixture();
    let requested = history.request(Direction::Older, &live).unwrap();
    let mut huge = page(900, 950);
    for row in &mut huge.messages {
        row.text = "a".repeat(256 * 1024);
    }
    history
        .accept_page(&live, Direction::Older, &requested, huge, 0..2)
        .unwrap();
    let window = history.archive.as_ref().unwrap();
    // This prefetched page itself exceeds the budget, so retain it plus the viewport.
    assert_eq!(window.transcript.entries().len(), 52);
    assert_eq!(&*window.transcript.entries()[50].text, "row 950");
}

#[test]
fn streaming_tail_stays_separate_and_verified_snapshots_preserve_archive() {
    let (mut history, mut live) = fixture();
    let requested = history.request(Direction::Older, &live).unwrap();
    history
        .accept_page(&live, Direction::Older, &requested, page(900, 950), 0..2)
        .unwrap();
    let anchor = history.displayed(&live).entries()[0].key;
    live.push_user(None, "new live message", vec![]);
    assert_eq!(history.displayed(&live).entries().len(), 100);
    assert_eq!(
        live.entries().last().unwrap().text.as_ref(),
        "new live message"
    );
    let mut next = cursor("second", 952);
    next.base = Some(AppTranscriptBase {
        revision: "first".into(),
        common_prefix: 1000,
    });
    let (_, changes) = history.apply(&mut live, rows(952, 1002), Some(next));
    assert!(changes.is_empty());
    assert_eq!(history.displayed(&live).entries()[0].key, anchor);
    assert_eq!(live.entries().len(), 50);
    assert!(
        history
            .accept_page(&live, Direction::Older, &requested, page(850, 900), 0..2)
            .is_none()
    );
    let mut rewrite = cursor("rewrite", 950);
    rewrite.base = Some(AppTranscriptBase {
        revision: "second".into(),
        common_prefix: 2,
    });
    let (_, changes) = history.apply(&mut live, rows(950, 1000), Some(rewrite));
    assert!(!changes.is_empty());
    assert!(!history.archived());
}

#[test]
fn settling_manual_compaction_keeps_the_open_summary_on_a_sliding_page() {
    let (mut history, mut live) = fixture();
    let mut streaming = rows(950, 1002);
    streaming[50].text = "/compact".into();
    streaming[50].message_id = None;
    streaming[51].role = "system".into();
    streaming[51].text = "Контекст сжат\nHand-off".into();
    streaming[51].message_id = None;
    let mut settled = streaming[3..].to_vec();
    settled[47].message_id = Some(uuid::Uuid::from_u128(1001));
    let mut receipt = rows(1002, 1003).pop().unwrap();
    receipt.role = "assistant".into();
    receipt.text = "Контекст сжат и сохранён.".into();
    settled.push(receipt);
    history.apply(&mut live, streaming, Some(cursor("first", 950)));
    let notice = live.entries()[51].key;
    let (_, changes) = history.apply(&mut live, settled, Some(cursor("second", 953)));
    assert_eq!(live.entries()[48].key, notice);
    assert_eq!(
        crate::ui::chat::stamp::last_visible(live.entries()),
        Some(48)
    );
    assert!(!changes.iter().any(|change| matches!(change,
        Change::Spliced { start, removed, .. } if *start + *removed > 47 && *removed != 0)));
}

#[test]
fn settled_snapshot_keeps_the_reading_row_and_pixel_offset_in_a_sliding_tail() {
    use gpui_kit::{ListAlignment, ListOffset, ListState, px};

    let (mut history, mut live) = fixture();
    let mut streaming = rows(950, 1002);
    streaming[50].message_id = None;
    streaming[51].role = "assistant".into();
    streaming[51].streaming = true;
    history.apply(&mut live, streaming, Some(cursor("first", 950)));
    let before: Vec<_> = live.entries().iter().map(|entry| entry.key).collect();
    let mut settled = rows(952, 1002);
    settled[49].role = "assistant".into();
    settled[49].text.push_str(" completed");
    let mut next = cursor("second", 952);
    next.base = Some(AppTranscriptBase {
        revision: "first".into(),
        common_prefix: 1000,
    });
    let (change, edits) = history.apply(&mut live, settled, Some(next));
    assert_eq!(
        change,
        Change::Spliced {
            start: 0,
            removed: 52,
            inserted: 50
        }
    );
    for item_ix in [2, 38, 50, 51] {
        let list = ListState::new(52, ListAlignment::Top, px(400.));
        list.scroll_to(ListOffset {
            item_ix,
            offset_in_item: px(19.),
        });
        for &edit in &edits {
            if let Change::Spliced {
                start,
                removed,
                inserted,
            } = edit
            {
                list.splice(start..start + removed, inserted);
            }
        }
        let top = list.logical_scroll_top();
        assert_eq!(top.offset_in_item, px(19.));
        assert_eq!(live.entries()[top.item_ix].key, before[item_ix]);
        assert_eq!(list.item_count(), 50);
    }
    assert!(edits.contains(&Change::Updated(49)));
    assert!(!live.entries()[49].streaming);
}

#[test]
fn turn_end_can_evict_the_reading_row_before_older_page_arrives() {
    let (mut history, mut live) = fixture();
    let key = live.entries()[1].key;
    let pending = history.begin_request(HistoryRead::Live).unwrap();
    live.push_user(None, "pending", vec![]);
    let mut next = cursor("second", 952);
    for revision in ["unrelated", "first"] {
        next.base = Some(AppTranscriptBase {
            revision: revision.into(),
            common_prefix: if revision == "first" { 951 } else { 1000 },
        });
        history.retain_evicted_reader(&live, Some(&next), 1..6);
        assert!(!history.archived());
    }
    next.base = Some(AppTranscriptBase {
        revision: "first".into(),
        common_prefix: 1000,
    });
    history.retain_evicted_reader(&live, Some(&next), 2..7);
    assert!(!history.archived(), "still in the live page");
    assert_eq!(
        history.retain_evicted_reader(&live, Some(&next), 1..6),
        Some(Change::Spliced {
            start: 50,
            removed: 1,
            inserted: 0
        })
    );
    let (_, edits) = history.apply(&mut live, rows(952, 1002), Some(next));
    assert!(edits.is_empty());
    assert!(history.finish_request(pending).is_none());
    assert_eq!(history.displayed(&live).entries()[1].key, key);
    assert_eq!(history.window_start(), 950);
    assert_eq!(live.entries().len(), 50);
    assert_eq!(
        history.request(Direction::Older, &live).unwrap().revision,
        "second"
    );
    history.latest(&live);
    assert_eq!(history.window_start(), 952);
    assert_eq!(&*history.displayed(&live).entries()[49].text, "row 1001");
}

#[test]
fn returning_to_live_tail_keeps_gpui_logical_anchor_and_unique_row_keys() {
    let (mut history, mut live) = fixture();
    let requested = history.request(Direction::Older, &live).unwrap();
    history
        .accept_page(&live, Direction::Older, &requested, page(900, 950), 0..2)
        .unwrap();
    live.push_user(None, "new during browsing", vec![]);
    let old = history.displayed(&live).entries();
    assert!(
        !old.iter()
            .any(|row| row.key == live.entries().last().unwrap().key)
    );
    let list =
        gpui_kit::ListState::new(old.len(), gpui_kit::ListAlignment::Top, gpui_kit::px(400.));
    list.scroll_to(gpui_kit::ListOffset {
        item_ix: 75,
        offset_in_item: gpui_kit::px(19.),
    });
    let anchor = old[75].key;
    for change in history.latest(&live) {
        if let Change::Spliced {
            start,
            removed,
            inserted,
        } = change
        {
            list.splice(start..start + removed, inserted);
        }
    }
    let offset = list.logical_scroll_top();
    assert_eq!(offset.item_ix, 25);
    assert_eq!(offset.offset_in_item, gpui_kit::px(19.));
    assert_eq!(live.entries()[offset.item_ix].key, anchor);
    assert_eq!(list.item_count(), live.entries().len());
}

#[test]
fn snapshot_keeps_archived_prefix_when_live_progress_is_replaced() {
    let (mut history, mut live) = fixture();
    live.push_user(None, "pending progress", vec![]);
    let requested = history.request(Direction::Older, &live).unwrap();
    history
        .accept_page(&live, Direction::Older, &requested, page(900, 950), 0..2)
        .unwrap();
    let key = history.displayed(&live).entries()[0].key;
    let mut next = cursor("second", 952);
    next.base = Some(AppTranscriptBase {
        revision: "first".into(),
        common_prefix: 1000,
    });
    let (_, changes) = history.apply(&mut live, rows(952, 1002), Some(next));
    assert_eq!(
        changes,
        vec![Change::Spliced {
            start: 100,
            removed: 1,
            inserted: 0
        }]
    );
    assert_eq!(history.displayed(&live).entries()[0].key, key);
    assert_eq!(history.archive.as_ref().unwrap().end(), 1000);
}

#[test]
fn scrollbar_range_counts_unloaded_rows_and_live_progress() {
    let (mut history, mut live) = fixture();
    let initial = history.range(&live).unwrap();
    assert_eq!(
        (initial.start, initial.rows, initial.total),
        (950, 50, 1000)
    );
    let requested = history.request(Direction::Older, &live).unwrap();
    history
        .accept_page(&live, Direction::Older, &requested, page(900, 950), 0..2)
        .unwrap();
    let loaded = history.range(&live).unwrap();
    assert_eq!((loaded.start, loaded.rows, loaded.total), (900, 100, 1000));
    live.push_user(None, "new while browsing", vec![]);
    assert_eq!(history.range(&live).unwrap().total, 1001);
    assert_eq!(history.displayed(&live).entries().len(), 100);
}

#[test]
fn a_complete_unpaged_chat_uses_stable_scrollbar_geometry_too() {
    let mut history = History::default();
    let mut live = Transcript::default();
    assert_eq!(history.range(&live), None);
    history.apply(&mut live, rows(0, 26), None);
    let range = history
        .range(&live)
        .expect("no cursor still needs stable geometry");
    assert_eq!((range.start, range.rows, range.total), (0, 26, 26));
    assert!(history.request(Direction::Older, &live).is_none());
    live.push_user(None, "new live row", vec![]);
    let range = history.range(&live).unwrap();
    assert_eq!((range.start, range.rows, range.total), (0, 27, 27));
}

#[test]
fn scrollbar_seek_loads_only_one_page_around_the_requested_message() {
    let (mut history, live) = fixture();
    history.seek = Some(super::ScrollTarget {
        row: 500,
        fraction: 0.25,
    });
    let requested = history.seek_cursor().unwrap();
    assert_eq!(requested.before, 525);
    let (_, target) = history
        .accept_seek(&live, &requested, page(475, 525))
        .unwrap();
    assert_eq!(target.row, 500);
    assert_eq!(target.fraction, 0.25);
    let range = history.range(&live).unwrap();
    assert_eq!((range.start, range.rows, range.total), (475, 50, 1000));
    assert_eq!(&*history.displayed(&live).entries()[25].text, "row 500");
    assert_eq!(live.entries().len(), 50);
    assert!(history.seek.is_none());
}

#[test]
fn distant_seek_windows_never_alias_other_rows() {
    let (mut history, mut live) = fixture();
    let replacement = |removed, inserted| {
        vec![Change::Spliced {
            start: 0,
            removed,
            inserted,
        }]
    };
    let mut edits = Vec::new();
    for row in [500, 100] {
        history.seek = Some(ScrollTarget { row, fraction: 0.5 });
        let requested = history.seek_cursor().unwrap();
        let (changes, target) = history
            .accept_seek(&live, &requested, page(row - 25, row + 25))
            .unwrap();
        assert_eq!(target.row, row);
        edits.push(changes);
    }
    live.push_user(None, "live during seek", vec![]);
    edits.push(history.latest(&live));
    assert_eq!(
        edits,
        [
            replacement(50, 50),
            replacement(50, 50),
            replacement(50, 51)
        ]
    );
}

#[test]
fn repeated_seek_keeps_old_window_until_a_valid_replacement() {
    let (mut history, live) = fixture();
    let target = ScrollTarget {
        row: 500,
        fraction: 0.25,
    };
    history.seek = Some(target);
    let cursor = history.seek_cursor().unwrap();
    history.accept_seek(&live, &cursor, page(475, 525)).unwrap();
    let first = history.displayed(&live).entries()[0].key;

    history.seek = Some(target);
    let mut stale = page(475, 525);
    stale.revision = "old".into();
    assert!(history.accept_seek(&live, &cursor, stale).is_none());
    assert_eq!(history.displayed(&live).entries()[0].key, first);
    let (edit, accepted) = history.accept_seek(&live, &cursor, page(475, 525)).unwrap();
    assert_eq!(accepted, target);
    assert_eq!(
        edit,
        [Change::Spliced {
            start: 0,
            removed: 50,
            inserted: 50
        }]
    );
    assert_ne!(history.displayed(&live).entries()[0].key, first);
}

#[test]
fn paging_forward_from_seek_preserves_only_real_live_overlap() {
    let (mut history, live) = fixture();
    history.seek = Some(ScrollTarget {
        row: 920,
        fraction: 0.,
    });
    let requested = history.seek_cursor().unwrap();
    history
        .accept_seek(&live, &requested, page(895, 945))
        .unwrap();

    let requested = history.request(Direction::Newer, &live).unwrap();
    history
        .accept_page(&live, Direction::Newer, &requested, page(945, 995), 0..1)
        .unwrap();
    let archive = history.displayed(&live).entries();
    let keys: std::collections::HashSet<_> = archive.iter().map(|row| row.key).collect();
    assert_eq!(keys.len(), archive.len());
    for (row, known) in archive[55..].iter().zip(live.entries()) {
        assert_eq!(row.message_id, known.message_id);
        assert_eq!(row.key, known.key);
    }
    assert_eq!(
        history.latest(&live),
        [
            Change::Spliced {
                start: 0,
                removed: 55,
                inserted: 0
            },
            Change::Spliced {
                start: 45,
                removed: 0,
                inserted: 5
            }
        ]
    );
}

#[test]
fn missed_seek_retargets_only_when_the_next_request_would_differ() {
    let (mut history, live) = fixture();
    let target = |row| Some(ScrollTarget { row, fraction: 0.5 });
    history.seek = target(500);
    let cursor = history.seek_cursor().unwrap();
    // A short or empty reply that omits this row must reach the existing
    // rejection path, not start another read for the identical cursor.
    for short in [page(525, 525), page(510, 525)] {
        assert!(!history.needs_new_seek_page(cursor.before, &short));
        assert!(history.accept_seek(&live, &cursor, short).is_none());
    }
    history.seek = target(100);
    assert!(history.needs_new_seek_page(cursor.before, &page(475, 525)));
    history.seek = target(510);
    assert!(!history.needs_new_seek_page(cursor.before, &page(475, 525)));
    // Distinct pointer rows near the live boundary can request the same page.
    history.seek = target(945);
    let clamped = history.seek_cursor().unwrap();
    history.seek = target(948);
    assert!(!history.needs_new_seek_page(clamped.before, &page(950, 950)));
}

#[test]
fn in_flight_seek_can_satisfy_a_newer_pointer_position_only_inside_its_page() {
    let (mut history, live) = fixture();
    history.seek = Some(super::ScrollTarget {
        row: 500,
        fraction: 0.,
    });
    let requested = history.seek_cursor().unwrap();
    history.seek = Some(super::ScrollTarget {
        row: 100,
        fraction: 0.,
    });
    assert!(
        history
            .accept_seek(&live, &requested, page(475, 525))
            .is_none()
    );
    assert!(!history.archived());
    assert_eq!(history.seek.unwrap().row, 100);
    history.seek = Some(super::ScrollTarget {
        row: 510,
        fraction: 0.5,
    });
    let (_, target) = history
        .accept_seek(&live, &requested, page(475, 525))
        .unwrap();
    assert_eq!(target.row, 510);
    assert_eq!(target.fraction, 0.5);
}

#[test]
fn snapshot_invalidates_an_in_flight_scrollbar_seek() {
    let (mut history, mut live) = fixture();
    history.seek = Some(super::ScrollTarget {
        row: 500,
        fraction: 0.,
    });
    let requested = history.seek_cursor().unwrap();
    history.apply(&mut live, rows(951, 1001), Some(cursor("second", 951)));
    assert!(
        history
            .accept_seek(&live, &requested, page(475, 525))
            .is_none()
    );
    assert!(!history.archived());
    assert!(history.seek.is_none());
}

#[test]
fn returning_to_resident_data_invalidates_an_older_in_flight_seek() {
    let (mut history, live) = fixture();
    history.seek = Some(super::ScrollTarget {
        row: 500,
        fraction: 0.,
    });
    history.begin_request(HistoryRead::Live).unwrap();
    let epoch = history.epoch;
    let requested = history.seek_cursor().unwrap();
    assert!(history.cancel_seek());
    assert_ne!(history.epoch, epoch);
    assert!(!history.loading());
    assert!(
        history
            .accept_seek(&live, &requested, page(475, 525))
            .is_none()
    );
    assert!(!history.archived());
}

#[test]
fn fractional_edge_seeks_request_missing_context_instead_of_waiting_forever_in_place() {
    let range = HistoryRange {
        start: 195,
        rows: 50,
        total: 245,
    };
    assert_eq!(
        seek_context(
            range,
            ScrollTarget {
                row: 195,
                fraction: 0.5
            }
        ),
        Some(Direction::Older)
    );
    assert_eq!(
        seek_context(
            range,
            ScrollTarget {
                row: 195,
                fraction: 0.
            }
        ),
        None
    );
    assert_eq!(
        seek_context(
            range,
            ScrollTarget {
                row: 244,
                fraction: 0.5
            }
        ),
        None
    );
    let archive = HistoryRange {
        start: 0,
        rows: 200,
        total: 245,
    };
    assert_eq!(
        seek_context(
            archive,
            ScrollTarget {
                row: 199,
                fraction: 0.5
            }
        ),
        Some(Direction::Newer)
    );
    assert_eq!(
        seek_context(
            archive,
            ScrollTarget {
                row: 0,
                fraction: 0.5
            }
        ),
        None
    );
    assert_eq!(
        seek_context(
            archive,
            ScrollTarget {
                row: 100,
                fraction: 0.5
            }
        ),
        None
    );
}

#[::core::prelude::v1::test]
fn older_page_with_a_shrunken_total_does_not_replace_the_open_window() {
    let (mut history, live) = fixture();
    let edge = cursor("first", 950);
    let anchor = live.entries()[0].key;
    let mut stale = page(900, 950);
    stale.total = 949; // Old range attached to refreshed document metadata.
    assert!(
        history
            .accept_page(&live, Direction::Older, &edge, stale, 0..2)
            .is_none()
    );
    assert!(history.archive.is_none());
    assert_eq!(live.entries()[0].key, anchor);

    let changes = history.accept_page(&live, Direction::Older, &edge, page(900, 950), 0..2);
    assert!(
        changes.is_some(),
        "a consistent reply at the same edge still works"
    );
    let archive = history.archive.unwrap();
    assert_eq!(archive.start, 900);
    assert_eq!(archive.transcript.entries()[50].key, anchor);
}

#[test]
fn ordinary_page_is_reusable_only_at_the_queued_seek_endpoint() {
    let (mut history, live) = fixture();
    let edge = history.request(Direction::Older, &live).unwrap();
    assert!(!history.requests_seek_endpoint(&edge));
    history.seek = Some(ScrollTarget {
        row: 930,
        fraction: 0.5,
    });
    assert!(history.requests_seek_endpoint(&edge));
    assert!(!history.requests_seek_endpoint(&cursor("changed", edge.before)));
    history.seek = Some(ScrollTarget {
        row: 905,
        fraction: 0.5,
    });
    assert!(!history.requests_seek_endpoint(&edge));
    assert!(history.requests_seek_endpoint(&history.seek_cursor().unwrap()));
}

#[test]
fn ordinary_browsing_reads_one_hundred_adjacent_rows_in_both_directions() {
    let (mut history, live) = fixture();
    let mut requests = vec![];
    for (direction, expected) in [
        (Direction::Older, 850..950),
        (Direction::Older, 750..850),
        (Direction::Older, 650..750),
        (Direction::Newer, 850..950),
    ] {
        let legacy = history.request(direction, &live).unwrap();
        let start =
            (direction == Direction::Newer).then(|| history.archive.as_ref().unwrap().end());
        let (cursor, result) = super::folded::browse(legacy, start, 950, None, |c, n| {
            requests.push((c.before, n));
            Ok(page(c.before.saturating_sub(n), c.before))
        });
        let result = result.unwrap();
        assert_eq!(result.start..cursor.before, expected);
        let visible = if direction == Direction::Older {
            0..1
        } else {
            199..200
        };
        history
            .accept_page(&live, direction, &cursor, result, visible)
            .unwrap();
        let window = history.archive.as_ref().unwrap();
        assert!(window.transcript.entries().len() <= 200);
        for (i, entry) in window.transcript.entries().iter().enumerate() {
            assert_eq!(&*entry.text, format!("row {}", window.start + i));
        }
        assert_eq!(live.entries().len(), 50);
    }
    assert_eq!(requests, [(950, 100), (850, 100), (750, 100), (950, 100)]);
}

#[test]
fn short_gap_next_to_the_live_tail_and_legacy_servers_cannot_skip_rows() {
    for (start, legacy_before) in [(800, 850), (891, 941), (900, 950), (945, 995)] {
        for old in [false, true] {
            let mut requests = Vec::new();
            let (end, result) = super::folded::browse(
                cursor("first", legacy_before),
                Some(start),
                950,
                None,
                |c, limit| {
                    requests.push((c.before, limit));
                    Ok(page(
                        c.before.saturating_sub(if old { 50 } else { limit }),
                        c.before,
                    ))
                },
            );
            let p = result.unwrap();
            assert_eq!(p.start, start);
            assert_eq!(p.start + p.messages.len(), end.before);
            for (row, message) in (p.start..end.before).zip(&p.messages) {
                assert_eq!(message.text, format!("row {row}"));
            }
            let probe_end = (start + 100).min(950);
            let needs_fallback = old && probe_end - start > 50;
            if needs_fallback {
                assert_eq!(
                    requests,
                    [(probe_end, probe_end - start), (legacy_before, 50)]
                );
                assert_eq!(end.before, legacy_before);
            } else {
                assert_eq!(requests, [(probe_end, probe_end - start)]);
                assert_eq!(end.before, probe_end);
            }
        }
    }
}

#[::core::prelude::v1::test]
fn newer_legacy_page_clamped_at_document_start_can_extend_the_archive() {
    for live_start in [17, 40, 50, 90] {
        for end in [1, live_start / 2, live_start - 1] {
            // Old tools can be large enough for even a short transcript to
            // have a separate live tail and a small resident archive.
            let total = live_start + 50;
            let mut live = Transcript::default();
            live.reset(rows(live_start, total));
            let mut archived = live.empty_window();
            archived.reset(rows(0, end));
            let mut history = History {
                cursor: Some(cursor("first", live_start)),
                archive: Some(HistoryWindow {
                    start: 0,
                    transcript: archived,
                    unseen_edit: false,
                }),
                ..Default::default()
            };
            let requested = history.request(Direction::Newer, &live).unwrap();
            let mut requests = Vec::new();
            let (cursor, result) =
                super::folded::browse(requested, Some(end), live_start, None, |at, rows| {
                    requests.push((at.before, rows));
                    let mut result = page(at.before.saturating_sub(PAGE_ROWS), at.before);
                    result.total = total;
                    Ok(result)
                });
            let returned = result.unwrap();
            assert_eq!(returned.start, end, "must not append a gap or a duplicate");
            let before = cursor.before;
            assert!(
                history
                    .accept_page(&live, Direction::Newer, &cursor, returned, end - 1..end)
                    .is_some()
            );
            assert_eq!(
                requests.len(),
                if live_start - end > PAGE_ROWS { 2 } else { 1 }
            );
            let visible = history.displayed(&live).entries();
            assert_eq!(visible.len(), before);
            for (row, entry) in visible.iter().enumerate() {
                assert_eq!(&*entry.text, format!("row {row}"));
            }
        }
    }
}

#[test]
fn folded_history_stitches_only_adjacent_pages_and_preserves_the_cursor() {
    use super::folded::{Limit, browse};
    for newer in [None, Some(500)] {
        let mut requests = Vec::new();
        let (end, result) = browse(
            cursor("first", if newer.is_some() { 550 } else { 600 }),
            newer,
            950,
            Some(Limit::new(&[], false)),
            |c, n| {
                requests.push((c.before, n));
                let mut p = page(c.before - n, c.before);
                for r in &mut p.messages {
                    r.role = "reasoning".into();
                }
                Ok(p)
            },
        );
        let window = result.unwrap();
        let before = if newer.is_none() { 600 } else { 700 };
        assert_eq!(end.before, before);
        assert_eq!(window.start, before - 200);
        assert_eq!(window.messages.len(), 200);
        assert_eq!(requests.len(), 2);
        assert!(requests.iter().all(|item| item.1 == 100));
        for (offset, row) in window.messages.iter().enumerate() {
            assert_eq!(row.text, format!("row {}", window.start + offset));
        }
    }
}

#[test]
fn folded_history_keeps_the_first_page_if_lookahead_is_unavailable_or_stale() {
    use super::folded::{Limit, browse};
    for invalid in ["offline", "revision", "total", "offset", "size", "bytes"] {
        let mut p = page(350, 450);
        for r in &mut p.messages {
            r.role = "reasoning".into();
        }
        let mut calls = 0;
        let (_, result) = browse(
            cursor("first", 450),
            None,
            950,
            Some(Limit::new(&[], false)),
            |c, n| {
                calls += 1;
                if c.before == 450 {
                    return Ok(p.clone());
                }
                let mut next = page(c.before - n, c.before);
                match invalid {
                    "offline" => anyhow::bail!("offline"),
                    "revision" => next.revision = "different".into(),
                    "total" => next.total += 1,
                    "offset" => next.start += 1,
                    "size" => {
                        next.messages.pop();
                    }
                    "bytes" => next.messages[0].text = "x".repeat(super::CACHE_BYTES),
                    _ => unreachable!(),
                }
                Ok(next)
            },
        );
        let retained = result.unwrap();
        assert_eq!(retained.start, p.start);
        assert_eq!(retained.revision, p.revision);
        assert_eq!(
            serde_json::to_value(&retained.messages).unwrap(),
            serde_json::to_value(&p.messages).unwrap()
        );
        assert_eq!(calls, 2);
    }
}

#[test]
fn only_a_moving_folded_tool_run_can_fill_a_viewport_wider_than_the_row_budget() {
    use super::folded::{Limit, browse};
    let (_, live) = fixture();
    for (at_edge, tool, expected) in [(false, true, 100), (true, false, 100), (true, true, 200)] {
        let (_, result) = browse(
            cursor("first", 450),
            None,
            950,
            Some(Limit::new(live.entries(), at_edge)),
            |c, n| {
                let mut p = page(c.before - n, c.before);
                for r in &mut p.messages {
                    r.role = "reasoning".into();
                }
                if tool {
                    let r = &mut p.messages[0];
                    r.role = "system".into();
                    r.tool = Some(proteus_contracts::app_protocol::AppTranscriptTool {
                        parent_call_id: None,
                        terminal: None,
                        call_id: "fixture".into(),
                        name: "read_file".into(),
                        args: serde_json::Value::Null,
                        effective_args: None,
                        status: "done".into(),
                        result: None,
                        metadata: serde_json::Value::Null,
                    });
                }
                Ok(p)
            },
        );
        assert_eq!(result.unwrap().messages.len(), expected);
    }
}

#[::core::prelude::v1::test]
fn older_browsing_reuses_full_archive_storage_after_evicting_the_unseen_suffix() {
    let (mut history, live) = fixture();
    let mut transcript = live.empty_window();
    transcript.prepend_archive_page(rows(400, 600));
    let anchor_key = transcript.entries()[0].key;
    let buffer = transcript.entries().as_ptr();
    history.archive = Some(super::HistoryWindow {
        start: 400,
        transcript,
        unseen_edit: false,
    });

    let changes = history
        .accept_page(
            &live,
            Direction::Older,
            &cursor("first", 400),
            page(300, 400),
            0..20,
        )
        .unwrap();
    assert_eq!(
        changes,
        [
            Change::Spliced {
                start: 0,
                removed: 0,
                inserted: 100,
            },
            Change::Spliced {
                start: 200,
                removed: 100,
                inserted: 0,
            },
        ]
    );
    let archive = history.archive.unwrap();
    let entries = archive.transcript.entries();
    assert_eq!(archive.start, 300);
    assert_eq!(entries.len(), 200);
    assert_eq!(entries[100].key, anchor_key);
    for (entry, row) in entries.iter().zip(300..500) {
        assert_eq!(&*entry.text, format!("row {row}"));
    }
    assert_eq!(
        entries.as_ptr(),
        buffer,
        "rolling the archive should not allocate a second row buffer"
    );
}

#[::core::prelude::v1::test]
fn older_browsing_keeps_the_visible_prefix_when_a_short_tool_page_exceeds_the_byte_budget() {
    let (mut history, live) = fixture();
    let mut transcript = live.empty_window();
    transcript.prepend_archive_page(rows(400, 600));
    let anchor_key = transcript.entries()[0].key;
    history.archive = Some(super::HistoryWindow {
        start: 400,
        transcript,
        unseen_edit: false,
    });

    let mut older = page(360, 400);
    older.messages[0].role = "system".into();
    older.messages[0].tool = Some(proteus_contracts::app_protocol::AppTranscriptTool {
        parent_call_id: None,
        terminal: None,
        call_id: "synthetic".into(),
        name: "read_file".into(),
        args: serde_json::Value::Null,
        effective_args: None,
        status: "done".into(),
        result: None,
        metadata: serde_json::json!({"nested": {"preview": "x".repeat(super::CACHE_BYTES)}}),
    });
    let changes = history
        .accept_page(&live, Direction::Older, &cursor("first", 400), older, 0..13)
        .unwrap();
    assert_eq!(
        changes,
        [
            Change::Spliced {
                start: 0,
                removed: 0,
                inserted: 40,
            },
            Change::Spliced {
                start: 53,
                removed: 187,
                inserted: 0,
            },
        ]
    );
    let archive = history.archive.unwrap();
    let entries = archive.transcript.entries();
    assert_eq!(archive.start, 360);
    assert_eq!(entries.len(), 53);
    assert_eq!(entries[40].key, anchor_key);
    assert_eq!(&*entries.last().unwrap().text, "row 412");
}

fn folded_fixture_page(start: usize, end: usize) -> AppTranscriptPage {
    let mut folded = page(start, end);
    for row in &mut folded.messages {
        row.role = "system".into();
        row.tool = Some(proteus_contracts::app_protocol::AppTranscriptTool {
            parent_call_id: None,
            terminal: None,
            call_id: row.text.clone(),
            name: "read_file".into(),
            args: serde_json::Value::Null,
            effective_args: None,
            status: "done".into(),
            result: None,
            metadata: serde_json::Value::Null,
        });
    }
    folded
}

#[test]
fn older_page_with_its_own_folded_header_enters_the_window_without_lookahead() {
    use super::folded::{Limit, browse};
    let (mut history, live) = fixture();
    let anchor = live.entries()[0].key;
    let mut calls = vec![];
    let requested = history.request(Direction::Older, &live).unwrap();
    let request = history.begin_request(HistoryRead::Live).unwrap();
    let limit = Limit::new(&[], true).with_older_boundary(live.entries(), false);
    let (requested, first) = browse(requested, None, 950, Some(limit), |at, count| {
        calls.push((at.before, count));
        Ok(folded_fixture_page(at.before - count, at.before))
    });
    assert_eq!(calls, [(950, 100)]);
    let first = first.unwrap();
    assert_eq!(first.start, 850);
    assert_eq!(first.messages.len(), 100);
    assert_eq!(
        history.finish_request(request),
        Some((HistoryRead::Live, true))
    );
    history
        .accept_page(&live, Direction::Older, &requested, first, 0..2)
        .unwrap();
    let displayed = history.displayed(&live).entries();
    assert_eq!(crate::transcript::tool_chain(displayed, 0), Some(0..100));
    assert_eq!(crate::transcript::tool_chain(displayed, 100), None);
    assert_eq!(displayed[100].key, anchor);
    // Later navigation is a fresh page read from the accepted edge, not an
    // unowned result from the earlier request. Stale revisions still fail.
    let next = history.request(Direction::Older, &live).unwrap();
    assert_eq!(next.before, 850);
    let old_connection = history.begin_request(HistoryRead::Live).unwrap();
    history.retire_read_connection();
    assert_eq!(history.finish_request(old_connection), None);
    let mut stale = page(750, 850);
    stale.revision = "changed".into();
    assert!(
        history
            .accept_page(&live, Direction::Older, &next, stale, 0..1)
            .is_none()
    );
    assert_eq!(history.window_start(), 850);
    history
        .accept_page(&live, Direction::Older, &next, page(750, 850), 0..1)
        .unwrap();
    assert_eq!(history.window_start(), 750);
}

#[test]
fn live_reasoning_and_archive_run_seams_keep_folded_lookahead() {
    use super::folded::{Limit, browse};
    for (archived, role, nested_head, expected) in [
        (false, "assistant", false, 2),
        (true, "assistant", false, 1),
        (true, "reasoning", false, 2),
        (false, "user", false, 1),
        (false, "user", true, 2),
    ] {
        let mut wire = rows(950, 1000);
        wire[0].role = role.into();
        let mut live = Transcript::default();
        live.reset(wire);
        let mut calls = 0;
        let (_, got) = browse(
            cursor("first", 950),
            None,
            950,
            Some(Limit::new(&[], true).with_older_boundary(live.entries(), archived)),
            |at, count| {
                calls += 1;
                let mut page = folded_fixture_page(at.before - count, at.before);
                if nested_head {
                    page.messages[0].tool.as_mut().unwrap().parent_call_id = Some("parent".into());
                }
                Ok(page)
            },
        );
        assert_eq!(calls, expected, "seam {archived}/{role}/{nested_head}");
        assert_eq!(got.unwrap().messages.len(), expected * 100);
    }
}
