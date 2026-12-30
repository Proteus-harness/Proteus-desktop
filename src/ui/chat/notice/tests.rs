use ::gpui::TestAppContext;
use proteus_contracts::app_protocol::{
    AppExecutionState, AppRun, AppServerEvent, AppSessionSnapshot,
};
use proteus_contracts::domain::{Event, EventContext, EventEnvelope};
use std::rc::Rc;
use uuid::Uuid;

use super::*;
use crate::connection::PumpItem;
use crate::ui::chat::Session;

#[::core::prelude::v1::test]
fn info_deadline_counts_scalars_and_saturates_for_long_text() {
    assert_eq!(notice_duration(""), SHOWN);
    for symbol in ["a", "я", "文", "🌿"] {
        for count in [1, 199, 200, 201, 800] {
            assert_eq!(
                notice_duration(&symbol.repeat(count)),
                Duration::from_millis(4000 + 40 * count.min(200) as u64)
            );
        }
    }
}

fn test_chat() -> (TestAppContext, Entity<Chat>) {
    let mut cx = TestAppContext::single();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = cx.add_empty_window();
    let chat = window.update(|window, cx| {
        cx.new(|cx| {
            Chat::base(
                None,
                WeakEntity::new_invalid(),
                Session::new("synthetic".into()),
                Rc::new(|_, _, _| None),
                window,
                cx,
            )
        })
    });
    chat.update(&mut cx, |chat, cx| {
        apply(
            chat,
            AppServerEvent::SessionSnapshot {
                snapshot: Box::new(AppSessionSnapshot {
                    session_id: Uuid::from_u128(3),
                    stream_id: "synthetic-stream".into(),
                    seq: 0,
                    root_thread_id: Some(Uuid::from_u128(1)),
                    history: None,
                    execution: Default::default(),
                    transcript: Vec::new(),
                }),
            },
            cx,
        );
    });
    (cx, chat)
}

fn apply(chat: &mut Chat, event: AppServerEvent, cx: &mut Context<Chat>) {
    chat.apply(PumpItem::Event(Box::new(event)), cx);
}

fn run(id: &str, status: AppRunStatus) -> AppRun {
    AppRun {
        run_id: id.into(),
        options: Default::default(),
        status,
        error: None,
    }
}

fn execution(active: Option<AppRun>, last: Option<AppRun>) -> AppServerEvent {
    AppServerEvent::ExecutionUpdated {
        execution: AppExecutionState { active, last },
    }
}

#[::core::prelude::v1::test]
fn inline_turn_note_survives_child_error_and_action_toast_timeout() {
    let (mut app, chat) = test_chat();
    let root = Uuid::from_u128(1);
    let child = Uuid::from_u128(2);
    let failure = |thread, seq, message: &str| AppServerEvent::Runtime {
        envelope: Box::new(EventEnvelope::new(
            EventContext::new(Uuid::from_u128(3), thread, None),
            seq,
            Event::Error {
                message: message.into(),
            },
        )),
    };
    chat.update(&mut app, |chat, cx| {
        apply(chat, failure(root, 1, "root failure"), cx);
        apply(chat, failure(child, 2, "child failure"), cx);
        chat.show_notice("background update", cx);
        assert_eq!(
            chat.notice.turn.as_ref().unwrap().text.as_ref(),
            "root failure"
        );
        assert!(chat.notice.info.is_some());
    });
    app.run_until_parked();
    app.executor().advance_clock(LONGEST);
    app.run_until_parked();
    chat.update(&mut app, |chat, cx| {
        assert!(chat.notice.info.is_none());
        assert_eq!(
            chat.notice.turn.as_ref().unwrap().text.as_ref(),
            "root failure"
        );
        assert_eq!(chat.notice.inline().unwrap().text.as_str(), "root failure");
        assert!(chat.session.transcript.entries().is_empty());
        apply(
            chat,
            execution(Some(run("new", AppRunStatus::Running)), None),
            cx,
        );
        assert!(chat.notice.turn.is_none());
    });
}

#[::core::prelude::v1::test]
fn delayed_cancel_notice_tracks_the_same_authoritative_run_until_settlement() {
    let (mut app, chat) = test_chat();
    chat.update(&mut app, |chat, cx| {
        apply(
            chat,
            execution(Some(run("first", AppRunStatus::CancelRequested)), None),
            cx,
        );
        assert!(chat.notice.cancel.as_ref().unwrap().message.is_none());
    });
    app.run_until_parked();
    app.executor()
        .advance_clock(CANCEL_WAIT - Duration::from_secs(1));
    app.run_until_parked();
    chat.update(&mut app, |chat, cx| {
        apply(
            chat,
            execution(Some(run("first", AppRunStatus::CancelRequested)), None),
            cx,
        );
        assert!(chat.notice.cancel.as_ref().unwrap().message.is_none());
    });
    app.executor().advance_clock(Duration::from_secs(1));
    app.run_until_parked();
    chat.update(&mut app, |chat, cx| {
        assert_eq!(
            chat.notice
                .cancel
                .as_ref()
                .unwrap()
                .message
                .as_ref()
                .unwrap()
                .text
                .as_ref(),
            CANCEL_PENDING
        );
        assert!(chat.render_notice(cx).is_none());
        assert!(chat.render_turn_note(cx).is_some());
        assert!(chat.session.running());
        assert!(chat.session.execution.last.is_none());

        apply(
            chat,
            execution(None, Some(run("first", AppRunStatus::Canceled))),
            cx,
        );
        assert!(chat.notice.cancel.is_none());
        assert!(chat.notice.turn.is_none());

        apply(
            chat,
            execution(Some(run("second", AppRunStatus::Running)), None),
            cx,
        );
        let mut failed = run("second", AppRunStatus::Error);
        failed.error = Some("provider failed".into());
        apply(chat, execution(None, Some(failed)), cx);
        assert_eq!(
            chat.notice.turn.as_ref().unwrap().text.as_ref(),
            "provider failed"
        );
    });
}

#[::core::prelude::v1::test]
fn action_notice_expires_without_overwriting_a_turn_failure() {
    let (mut app, chat) = test_chat();
    chat.update(&mut app, |chat, cx| {
        chat.show_notice("first action", cx);
        let previous = chat.notice.info.as_ref().unwrap().sequence;
        chat.show_notice("second action", cx);
        chat.show_stream_error("provider failed".into(), cx);
        chat.dismiss_notice(previous, cx);
        assert_eq!(
            chat.notice.info.as_ref().unwrap().text.as_str(),
            "second action"
        );
        assert!(chat.notice.inline_revision().is_none());
    });
    app.run_until_parked();
    app.executor().advance_clock(Duration::from_secs(1));
    app.run_until_parked();
    chat.update(&mut app, |chat, cx| {
        assert_eq!(
            chat.notice.inline().unwrap().text.as_str(),
            "provider failed"
        );
        assert!(chat.render_turn_note(cx).is_some());
        assert!(chat.render_notice(cx).is_some());
    });
    app.executor().advance_clock(LONGEST);
    app.run_until_parked();
    chat.update(&mut app, |chat, cx| {
        assert!(chat.render_notice(cx).is_none());
        assert!(chat.render_turn_note(cx).is_some());
    });
}

#[::core::prelude::v1::test]
fn remote_stop_settles_its_error_without_clearing_a_different_failure() {
    let (mut app, chat) = test_chat();
    chat.update(&mut app, |chat, cx| {
        for (id, notice, remains) in [
            ("one", "run canceled", false),
            ("two", "history failed", true),
        ] {
            apply(
                chat,
                execution(Some(run(id, AppRunStatus::CancelRequested)), None),
                cx,
            );
            apply(
                chat,
                AppServerEvent::Error {
                    message: notice.to_owned(),
                },
                cx,
            );
            let mut last = run(id, AppRunStatus::Canceled);
            last.error = Some("run canceled".to_owned());
            apply(chat, execution(None, Some(last)), cx);
            assert_eq!(chat.notice.turn.is_some(), remains);
        }
    });
}

fn failed_snapshot(seq: u64, status: AppRunStatus, role: &str, text: &str) -> AppServerEvent {
    let mut last = run("vpn", status);
    last.error = Some("connection refused".into());
    AppServerEvent::SessionSnapshot {
        snapshot: Box::new(AppSessionSnapshot {
            session_id: Uuid::from_u128(3),
            stream_id: "synthetic-stream".into(),
            seq,
            root_thread_id: Some(Uuid::from_u128(1)),
            history: None,
            execution: AppExecutionState {
                active: None,
                last: Some(last),
            },
            transcript: vec![proteus_contracts::app_protocol::AppTranscriptMessage {
                timestamp_ms: None,
                message_id: None,
                role: role.into(),
                text: text.into(),
                phase: None,
                images: vec![],
                subagent: None,
                turn_metrics: None,
                streaming: false,
                tool: None,
            }],
        }),
    }
}

#[::core::prelude::v1::test]
fn transcript_failure_replaces_early_notice_and_suppresses_late_duplicate() {
    let (mut app, chat) = test_chat();
    let error = || AppServerEvent::Error {
        message: "connection refused".into(),
    };
    chat.update(&mut app, |chat, cx| {
        apply(
            chat,
            execution(Some(run("vpn", AppRunStatus::Running)), None),
            cx,
        );
        apply(chat, error(), cx);
        assert!(chat.notice.inline().is_none(), "no flash");
        assert!(chat.render_notice(cx).is_none());
        let mut failed = run("vpn", AppRunStatus::Error);
        failed.error = Some("connection refused".into());
        apply(chat, execution(None, Some(failed)), cx);
        apply(
            chat,
            failed_snapshot(
                1,
                AppRunStatus::Error,
                "system",
                "AppServer error: connection refused",
            ),
            cx,
        );
        assert!(chat.notice.turn.is_none());
        assert_eq!(
            chat.session
                .transcript
                .entries()
                .last()
                .unwrap()
                .display_text(),
            "AppServer error: connection refused"
        );
        apply(chat, error(), cx);
        assert!(chat.notice.turn.is_none());
        chat.show_notice("attachment failed", cx);
        apply(chat, error(), cx);
        assert_eq!(
            chat.notice.info.as_ref().unwrap().text.as_str(),
            "attachment failed"
        );
    });
}

#[::core::prelude::v1::test]
fn only_the_corresponding_system_row_can_hide_a_stream_error() {
    for (role, text, suppressed) in [
        ("system", "AppServer timeout: connection refused", true),
        ("system", "AppServer timeout: different failure", false),
        ("assistant", "AppServer timeout: connection refused", false),
        ("user", "AppServer timeout: connection refused", false),
    ] {
        let (mut app, chat) = test_chat();
        chat.update(&mut app, |chat, cx| {
            apply(
                chat,
                execution(Some(run("vpn", AppRunStatus::Running)), None),
                cx,
            );
            apply(
                chat,
                failed_snapshot(1, AppRunStatus::Timeout, role, text),
                cx,
            );
        });
        app.run_until_parked();
        app.background_executor
            .advance_clock(Duration::from_secs(1));
        app.run_until_parked();
        chat.update(&mut app, |chat, _| {
            assert_eq!(chat.notice.inline().is_none(), suppressed, "{role}: {text}");
        });
    }
}

#[::core::prelude::v1::test]
fn disconnect_and_background_reads_use_status_without_covering_the_chat() {
    let (mut app, chat) = test_chat();
    chat.update(&mut app, |chat, cx| {
        apply(
            chat,
            AppServerEvent::ProfileReloadStatus {
                error: Some("invalid profile".into()),
            },
            cx,
        );
        assert!(chat.render_status(cx).is_some());
        assert!(chat.render_notice(cx).is_none());
        assert!(chat.render_turn_note(cx).is_none());
        chat.notice.problem(Problem::History, "history failed");
        chat.notice
            .problem(Problem::History, "history failed twice");
        assert_eq!(chat.notice.problems.len(), 2);
        apply(
            chat,
            AppServerEvent::ProfileReloadStatus { error: None },
            cx,
        );
        assert_eq!(chat.notice.problems.len(), 1);
        chat.notice.clear_problem(Problem::History);
        assert!(chat.render_status(cx).is_none());
        chat.resume_failed("offline".into(), cx);
        assert_eq!(chat.session.link_error.as_deref(), Some("offline"));
        assert!(chat.render_status(cx).is_some());
        assert!(chat.render_notice(cx).is_none());
        chat.apply(PumpItem::Connected, cx);
        assert!(chat.render_status(cx).is_none());
        chat.apply(PumpItem::Disconnected("proxy disconnected".into()), cx);
        assert!(chat.render_status(cx).is_some());
        assert!(chat.render_notice(cx).is_none());
        chat.apply(PumpItem::Connected, cx);
        assert!(chat.render_status(cx).is_none());
    });
}
