use proteus_contracts::app_protocol::{
    AppExecutionState, AppQueuedUserMessage, AppRun, AppRunStatus,
};
use proteus_contracts::domain::{Event, ModelRef, RunOptions, new_message_id};

use super::Feedback;

fn running(id: &str) -> AppExecutionState {
    AppExecutionState {
        active: Some(AppRun {
            run_id: id.into(),
            options: RunOptions::default(),
            status: AppRunStatus::Running,
            error: None,
        }),
        last: None,
    }
}

#[test]
fn http_acceptance_keeps_receipt_until_the_server_echo() {
    let mut feedback = Feedback::default();
    feedback.begin("one".into(), "hello".into(), &[], &[]);
    assert_eq!(feedback.complete("one", true, None), None);
    assert_eq!(feedback.visible_sends().count(), 1);
    feedback.submitted("hello", &[]);
    assert_eq!(feedback.visible_sends().count(), 0);
    assert!(feedback.sends.is_empty());
}

#[test]
fn echo_before_http_failure_does_not_restore_a_delivered_draft() {
    let mut feedback = Feedback::default();
    feedback.begin("one".into(), "hello".into(), &[], &[]);
    feedback.submitted("hello", &[]);
    assert_eq!(feedback.visible_sends().count(), 0);
    assert_eq!(feedback.complete("one", false, None), None);
    assert!(feedback.sends.is_empty());
    feedback.begin("two".into(), "next".into(), &[], &[]);
    assert_eq!(
        feedback.complete("two", false, None).as_deref(),
        Some("next")
    );
}

#[test]
fn identical_concurrent_sends_need_independent_echoes() {
    let mut feedback = Feedback::default();
    for id in ["one", "two"] {
        feedback.begin(id.into(), "same".into(), &[], &[]);
        feedback.complete(id, true, None);
    }
    feedback.submitted("same", &[]);
    assert_eq!(feedback.visible_sends().count(), 1);
    assert_eq!(feedback.visible_sends().next().unwrap().id, "two");
    feedback.submitted("same", &[]);
    assert_eq!(feedback.visible_sends().count(), 0);
}

#[test]
fn old_and_repeated_queue_snapshots_do_not_acknowledge_another_send() {
    let mut feedback = Feedback::default();
    let old = AppQueuedUserMessage::new(new_message_id(), "same");
    for id in ["one", "two"] {
        feedback.begin(id.into(), "same".into(), &[], std::slice::from_ref(&old));
        feedback.complete(id, true, None);
    }
    feedback.queued(std::slice::from_ref(&old));
    assert_eq!(feedback.visible_sends().count(), 2);
    let new = AppQueuedUserMessage::new(new_message_id(), "same");
    feedback.queued(std::slice::from_ref(&new));
    feedback.queued(std::slice::from_ref(&new));
    assert_eq!(feedback.visible_sends().count(), 1);
}

#[test]
fn steering_hides_only_the_delivered_id_until_the_queue_catches_up() {
    let mut feedback = Feedback::default();
    let one = AppQueuedUserMessage::new(new_message_id(), "same");
    let two = AppQueuedUserMessage::new(new_message_id(), "same");
    let old = [one.clone(), two.clone()];
    feedback.queued(&old);
    feedback.delivered(one.message_id, &old);
    feedback.queued(&old);
    assert!(!feedback.queue_visible(&one));
    assert!(feedback.queue_visible(&two));
    feedback.queued(std::slice::from_ref(&two));
    assert!(feedback.delivered.is_empty());

    // Delivery without an intermediate queue snapshot also retires a
    // matching HTTP receipt. Do not accumulate IDs for the whole chat.
    feedback.begin("send".into(), "same".into(), &[], &[]);
    feedback.complete("send", true, Some(two.message_id));
    feedback.delivered(two.message_id, &[]);
    assert!(feedback.latest_receipt().is_none());
    assert!(feedback.delivered.is_empty());
}

#[test]
fn reconnect_uses_run_or_queued_message_identity() {
    let mut feedback = Feedback::default();
    feedback.begin("one".into(), "same".into(), &[], &[]);
    feedback.complete("one", true, None);
    feedback.snapshot(&running("other"), || false, |_| false);
    assert_eq!(feedback.visible_sends().count(), 1);
    feedback.snapshot(&running("one"), || false, |_| false);
    assert_eq!(feedback.visible_sends().count(), 0);

    let message_id = new_message_id();
    feedback.begin("queued".into(), "same".into(), &[], &[]);
    feedback.complete("queued", true, Some(message_id));
    feedback.snapshot(
        &AppExecutionState::default(),
        || false,
        |id| id == message_id,
    );
    assert_eq!(feedback.visible_sends().count(), 0);
}

#[test]
fn reconnect_looks_up_only_known_send_ids_not_already_matched_by_run() {
    let already_matched = new_message_id();
    let in_transcript = new_message_id();
    let missing = new_message_id();
    let mut feedback = Feedback::default();
    for (id, message_id) in [
        ("run", Some(already_matched)),
        ("other", Some(in_transcript)),
        ("absent", Some(missing)),
        ("not-yet-accepted", None),
    ] {
        feedback.begin(id.into(), "same".into(), &[], &[]);
        if let Some(message_id) = message_id {
            feedback.complete(id, true, Some(message_id));
        }
    }
    let mut looked_up = Vec::new();
    feedback.snapshot(
        &running("run"),
        || false,
        |id| {
            looked_up.push(id);
            id == in_transcript
        },
    );
    assert_eq!(looked_up, [in_transcript, missing]);
    let visible: Vec<_> = feedback
        .visible_sends()
        .map(|send| send.id.as_str())
        .collect();
    assert_eq!(visible, ["absent", "not-yet-accepted"]);
}

#[test]
fn snapshot_only_queries_running_tools_for_an_active_turn() {
    let mut feedback = Feedback::default();
    let idle = AppExecutionState::default();
    let mut execution = running("one");
    let queries = std::cell::Cell::new(0);
    let has_tool = || {
        queries.set(queries.get() + 1);
        true
    };

    feedback.snapshot(&idle, has_tool, |_| false);
    assert_eq!(queries.get(), 0);
    assert!(!feedback.preparing_tools());

    feedback.snapshot(&execution, has_tool, |_| false);
    assert_eq!(queries.get(), 1);
    assert!(feedback.preparing_tools());

    execution.active.as_mut().unwrap().status = AppRunStatus::CancelRequested;
    feedback.snapshot(&execution, has_tool, |_| false);
    assert_eq!(queries.get(), 1);
    assert!(!feedback.preparing_tools());
}

#[test]
fn activity_survives_text_and_yields_to_tools_questions_cancel_and_settlement() {
    let mut feedback = Feedback::default();
    let mut execution = running("one");
    feedback.execution(&execution);
    assert!(feedback.thinking(&execution, false));
    assert!(!feedback.thinking(&execution, true));
    feedback.runtime(&Event::AssistantToolArgsDelta {
        call_id: "tool".into(),
        args_delta: "{".into(),
    });
    assert!(!feedback.thinking(&execution, false));
    feedback.runtime(&Event::ModelRequestPrepared {
        model: ModelRef::new("fake", "fake"),
    });
    feedback.runtime(&Event::AssistantReasoningDelta {
        text: "summary".into(),
    });
    feedback.runtime(&Event::AssistantReasoningTextDelta {
        message_id: new_message_id(),
        offset: 0,
        text: "provider reasoning".into(),
    });
    feedback.runtime(&Event::AssistantReasoningMessageCompleted {
        message_id: new_message_id(),
        text: "provider reasoning".into(),
    });
    assert!(feedback.thinking(&execution, false));
    feedback.runtime(&Event::AssistantTextDelta {
        offset: 0,
        message_id: new_message_id(),
        phase: None,
        text: "answer".into(),
    });
    assert!(feedback.thinking(&execution, false));
    feedback.runtime(&Event::ModelRequestPrepared {
        model: ModelRef::new("fake", "fake"),
    });
    execution.active.as_mut().unwrap().status = AppRunStatus::CancelRequested;
    feedback.execution(&execution);
    assert!(!feedback.thinking(&execution, false));
    feedback.execution(&AppExecutionState::default());
    assert!(!feedback.thinking(&AppExecutionState::default(), false));
}

#[test]
fn clock_belongs_to_the_run_not_to_a_request_or_activity_caption() {
    let mut feedback = Feedback::default();
    let first = running("one");
    feedback.execution(&first);
    let start = std::time::Instant::now() - std::time::Duration::from_secs(8);
    feedback.run.as_mut().unwrap().1 = start;
    feedback.runtime(&Event::ModelRequestPrepared {
        model: ModelRef::new("test", "one"),
    });
    feedback.runtime(&Event::AssistantReasoningDelta {
        text: "pause".into(),
    });
    feedback.snapshot(&first, || true, |_| false);
    assert_eq!(feedback.started_at(), Some(start));
    feedback.execution(&running("two"));
    assert!(feedback.started_at().unwrap() > start);
    feedback.execution(&AppExecutionState::default());
    assert_eq!(feedback.started_at(), None);
}

#[test]
fn runtime_error_does_not_reappear_on_an_unchanged_execution_update() {
    let mut feedback = Feedback::default();
    let execution = running("one");
    feedback.execution(&execution);
    feedback.runtime(&Event::Error {
        message: "offline".into(),
    });
    feedback.execution(&execution);
    assert!(!feedback.thinking(&execution, false));
    feedback.execution(&running("two"));
    assert!(feedback.thinking(&running("two"), false));
    feedback.fail_activity();
    feedback.execution(&running("two"));
    assert!(!feedback.thinking(&running("two"), false));
}

#[test]
fn an_image_only_send_requires_the_image_echo_and_preserves_the_receipt() {
    use proteus_contracts::domain::{ImageAttachment, ImageRef};
    let image = ImageAttachment {
        name: "picture.png".into(),
        mime_type: "image/png".into(),
        data: "synthetic".into(),
    };
    let mut feedback = Feedback::default();
    feedback.begin(
        "failed".into(),
        String::new(),
        std::slice::from_ref(&image),
        &[],
    );
    assert_eq!(
        feedback.complete("failed", false, None).as_deref(),
        Some("")
    );
    feedback.begin("one".into(), String::new(), &[image], &[]);
    feedback.complete("one", true, None);
    feedback.submitted("", &[]);
    assert_eq!(feedback.visible_sends().count(), 1);
    let echoed = ImageRef {
        id: "picture".into(),
        name: "picture.png".into(),
        mime_type: "image/png".into(),
        path: "/synthetic/picture.png".into(),
    };
    feedback.submitted("", &[echoed]);
    assert_eq!(feedback.visible_sends().count(), 0);
}

#[test]
fn pending_bubble_keeps_the_full_draft_and_local_image_until_echo() {
    use image::{ImageFormat, RgbImage};
    use proteus_contracts::domain::ImageRef;
    use std::io::Cursor;

    let mut png = Cursor::new(Vec::new());
    RgbImage::new(2, 2)
        .write_to(&mut png, ImageFormat::Png)
        .unwrap();
    let mut draft = super::Attachments::default();
    draft.add("picture.png".into(), png.into_inner()).unwrap();
    let text = format!("Первая строка\n{}\nПоследняя строка", "я".repeat(140));
    let mut feedback = Feedback::default();
    feedback.begin_send("one".into(), text.clone(), draft, &[]);

    for accepted in [false, true] {
        if accepted {
            assert!(feedback.complete("one", true, None).is_none());
        }
        let pending = feedback.latest_receipt().unwrap();
        assert_eq!(pending.text.as_str(), text);
        assert_eq!(pending.attachments.image_names(), ["picture.png"]);
    }

    feedback.submitted(
        &text,
        &[ImageRef {
            id: "picture".into(),
            name: "picture.png".into(),
            mime_type: "image/png".into(),
            path: "/synthetic/picture.png".into(),
        }],
    );
    assert!(feedback.latest_receipt().is_none());
}

#[test]
fn many_pending_sends_have_one_latest_receipt_without_losing_earlier_drafts() {
    let mut feedback = Feedback::default();
    for id in 0..100 {
        feedback.begin(id.to_string(), format!("message {id}"), &[], &[]);
    }
    let latest = feedback.latest_receipt().unwrap();
    assert_eq!(latest.id, "99");
    assert_eq!(feedback.visible_sends().count(), 100);
    assert_eq!(
        feedback.complete("99", false, None).as_deref(),
        Some("message 99")
    );
    assert_eq!(feedback.latest_receipt().unwrap().id, "98");
}

#[test]
fn delivered_receipt_releases_its_payload_before_the_http_reply() {
    let mut feedback = Feedback::default();
    for (id, text) in [
        ("submitted", "a"),
        ("queued", "b"),
        ("running", "c"),
        ("waiting", "d"),
    ] {
        feedback.begin(id.into(), text.into(), &[], &[]);
    }
    feedback.submitted("a", &[]);
    feedback.queued(&[AppQueuedUserMessage::new(new_message_id(), "b")]);
    feedback.snapshot(&running("running"), || false, |_| false);
    assert_eq!(feedback.sends.len(), 1);
    assert_eq!(feedback.sends[0].id, "waiting");
    for id in ["submitted", "queued", "running"] {
        assert_eq!(feedback.complete(id, false, None), None);
    }
    assert_eq!(
        feedback.complete("waiting", false, None).as_deref(),
        Some("d")
    );
}

#[test]
fn identified_receipt_drops_unrelated_ids_and_accepts_its_own_echo() {
    let mut feedback = Feedback::default();
    let initial: Vec<_> = (0..4096)
        .map(|_| AppQueuedUserMessage::new(new_message_id(), "old queue item"))
        .collect();
    feedback.begin("waiting".into(), "same".into(), &[], &initial);
    assert_eq!(
        feedback.sends[0].queue_baseline.as_ref().unwrap().len(),
        4096
    );
    let mine = new_message_id();
    feedback.complete("waiting", true, Some(mine));
    assert_eq!(
        feedback.sends[0]
            .queue_baseline
            .as_ref()
            .unwrap()
            .capacity(),
        0
    );
    let other: Vec<_> = (0..4096)
        .map(|_| AppQueuedUserMessage::new(new_message_id(), "same"))
        .collect();
    feedback.queued(&other);
    assert_eq!(feedback.sends[0].queue_baseline.as_ref().unwrap().len(), 0);
    feedback.queued(&[AppQueuedUserMessage::new(mine, "same")]);
    assert_eq!(feedback.visible_sends().count(), 0);
}

#[test]
fn identified_receipt_remembers_its_id_if_it_was_seen_before_the_http_reply() {
    let mut feedback = Feedback::default();
    feedback.begin("first".into(), "same".into(), &[], &[]);
    feedback.begin("waiting".into(), "same".into(), &[], &[]);
    let mine = new_message_id();
    let repeated = AppQueuedUserMessage::new(mine, "same");
    feedback.queued(std::slice::from_ref(&repeated));
    assert_eq!(feedback.visible_sends().count(), 1);
    let other = AppQueuedUserMessage::new(new_message_id(), "different");
    feedback.queued(&[other]);
    feedback.complete("waiting", true, Some(mine));
    let baseline = feedback.sends[0].queue_baseline.as_ref().unwrap();
    assert_eq!(baseline.len(), 1);
    assert!(baseline.contains(&mine));
    feedback.queued(&[repeated]);
    // TCP or SSE timing must not make one echo acknowledge both sends.
    assert_eq!(feedback.visible_sends().count(), 1);
}

#[test]
fn timeout_preserves_a_recoverable_draft_until_an_echo_or_manual_restore() {
    let mut feedback = Feedback::default();
    feedback.begin("old".into(), "same".into(), &[], &[]);
    feedback.timeout("old", Some("  same ".into()), &running("other"));
    assert!(feedback.latest_receipt().is_none());
    let stale = feedback.unconfirmed().next().unwrap().id.clone();
    feedback.begin("new".into(), "newer".into(), &[], &[]);
    feedback.submitted("same", &[]);
    assert!(feedback.take_unconfirmed(&stale).is_none());
    assert_eq!(feedback.latest_receipt().unwrap().id, "new");
    feedback.timeout("new", Some("  newer ".into()), &Default::default());
    let recover = feedback.unconfirmed().next().unwrap().id.clone();
    assert_eq!(
        feedback.take_unconfirmed(&recover).unwrap().text().as_str(),
        "  newer "
    );
    assert!(feedback.take_unconfirmed(&recover).is_none());
    assert!(feedback.visible_sends().next().is_none());
}

#[test]
fn timeout_uses_run_identity_and_fresh_queue_entries_without_resending() {
    let mut feedback = Feedback::default();
    let existing = AppQueuedUserMessage::new(new_message_id(), "same");
    feedback.begin(
        "old".into(),
        "same".into(),
        &[],
        std::slice::from_ref(&existing),
    );
    feedback.timeout("old", None, &Default::default());
    feedback.queued(&[existing]);
    assert_eq!(feedback.unconfirmed().count(), 1);
    feedback.queued(&[AppQueuedUserMessage::new(new_message_id(), "same")]);
    assert_eq!(feedback.unconfirmed().count(), 0);
    feedback.begin("now".into(), "now".into(), &[], &[]);
    feedback.timeout("now", None, &running("now"));
    assert!(feedback.visible_sends().next().is_none());
    feedback.begin("later".into(), "later".into(), &[], &[]);
    feedback.timeout("later", None, &Default::default());
    feedback.execution(&running("later"));
    assert!(feedback.visible_sends().next().is_none());
    feedback.begin("snapshot".into(), "hello".into(), &[], &[]);
    feedback.timeout("snapshot", None, &Default::default());
    feedback.snapshot(&running("snapshot"), || false, |_| false);
    assert!(feedback.visible_sends().next().is_none());
}
