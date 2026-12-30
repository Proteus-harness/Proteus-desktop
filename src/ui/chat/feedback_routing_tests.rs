use super::*;
use proteus_contracts::app_protocol::{
    AppRun, AppRunStatus, AppServerEvent, AppTranscriptMessage, AppTranscriptTool,
};
use proteus_contracts::domain::{EventContext, ModelRef, ToolResult};
use uuid::Uuid;

#[test]
fn first_turn_child_errors_and_tool_results_cannot_change_parent_thinking() {
    let root = Uuid::from_u128(10);
    let child = Uuid::from_u128(20);
    let mut session = Session::new("synthetic".into());
    session.connected = true;
    session.execution.active = Some(AppRun {
        run_id: "first".into(),
        options: Default::default(),
        status: AppRunStatus::Running,
        error: None,
    });
    session.feedback.execution(&session.execution);
    let envelope = |thread, event| {
        EventEnvelope::new(
            EventContext::new(Uuid::from_u128(1), thread, None),
            1,
            event,
        )
    };
    let started = |thread| Event::TurnStarted {
        session_id: Uuid::from_u128(1),
        thread_id: thread,
        turn_id: Uuid::from_u128(2),
    };
    session.runtime_feedback(&envelope(root, started(root)));
    assert_eq!(session.root_thread, Some(root));
    assert_eq!(session.activity().unwrap().text, "Готовлю контекст…");
    assert!(session.thinking());
    session.runtime_feedback(&envelope(
        child,
        Event::Error {
            message: "child failure".into(),
        },
    ));
    assert!(
        session.thinking(),
        "child errors must not clear parent activity"
    );
    session.runtime_feedback(&envelope(
        root,
        Event::AssistantTextDelta {
            offset: 0,
            message_id: Uuid::from_u128(3),
            phase: None,
            text: "answer".into(),
        },
    ));
    assert!(session.thinking(), "streamed text is not a terminal event");
    session.runtime_feedback(&envelope(
        child,
        Event::ToolFinished {
            result: ToolResult::ok("child-tool".into(), ""),
        },
    ));
    assert!(
        session.thinking(),
        "child results must not interrupt parent activity"
    );
    session.runtime_feedback(&envelope(child, started(child)));
    assert_eq!(session.root_thread, Some(root));
    let request = || Event::ModelRequestPrepared {
        model: ModelRef::new("synthetic", "synthetic"),
    };
    assert!(!session.runtime_feedback(&envelope(child, request())));
    assert!(session.runtime_feedback(&envelope(root, request())));
    assert!(session.thinking());
    assert_eq!(session.activity().unwrap().text, "Ожидаю модель…");
    let start = session.feedback.model_wait_started().unwrap();
    // A retry must not change or restart the caption.
    assert!(!session.runtime_feedback(&envelope(root, request())));
    assert_eq!(session.feedback.model_wait_started(), Some(start));
    assert_eq!(session.activity().unwrap().text, "Ожидаю модель…");
    assert!(session.runtime_feedback(&envelope(
        root,
        Event::ModelResponseReceived {
            finish_reason: proteus_contracts::model_standard::FinishReason::Stop,
        },
    )));
    assert_eq!(session.activity().unwrap().text, "Работаю…");
    assert_eq!(session.feedback.model_wait_started(), None);
    session.runtime_feedback(&envelope(
        root,
        Event::HistoryCompactionStarted {
            reason: None,
            input_messages: 100,
            token_estimate: None,
            trigger_tokens: None,
        },
    ));
    assert_eq!(session.activity().unwrap().text, "Сжимаю историю…");
    session.stream_disconnected("synthetic offline".into());
    assert!(!session.thinking());
}

#[test]
fn reconnect_and_parallel_completion_yield_to_an_approved_running_tool() {
    let root = Uuid::from_u128(10);
    let mut session = Session::new("synthetic".into());
    session.connected = true;
    let execution = AppExecutionState {
        active: Some(AppRun {
            run_id: "active".into(),
            options: Default::default(),
            status: AppRunStatus::Running,
            error: None,
        }),
        last: None,
    };
    let event = AppServerEvent::SessionSnapshot {
        snapshot: Box::new(AppSessionSnapshot {
            session_id: Uuid::from_u128(1),
            stream_id: "synthetic".into(),
            seq: 1,
            root_thread_id: Some(root),
            history: None,
            execution,
            transcript: vec![AppTranscriptMessage {
                timestamp_ms: None,
                message_id: None,
                phase: None,
                role: "tool".into(),
                text: String::new(),
                images: vec![],
                subagent: None,
                turn_metrics: None,
                streaming: false,
                tool: Some(AppTranscriptTool {
                    parent_call_id: None,
                    terminal: None,
                    call_id: "still-executing".into(),
                    name: "shell".into(),
                    args: serde_json::json!({}),
                    effective_args: None,
                    status: "approved".into(),
                    result: None,
                    metadata: serde_json::Value::Null,
                }),
            }],
        }),
    };
    let previous = session
        .cursor
        .accept_with_previous(&event)
        .expect("accepted baseline");
    let AppServerEvent::SessionSnapshot { snapshot } = event else {
        unreachable!()
    };
    session.apply_snapshot(*snapshot, previous, &mut History::default());
    assert!(
        !session.thinking(),
        "approved tool is executing after reconnect"
    );
    session.runtime_feedback(&EventEnvelope::new(
        EventContext::new(Uuid::from_u128(1), root, None),
        2,
        Event::ToolFinished {
            result: ToolResult::ok("other-tool".into(), "done"),
        },
    ));
    assert!(
        !session.thinking(),
        "another parallel tool is still executing"
    );
    session.transcript.reset(vec![]);
    assert!(
        session.thinking(),
        "model waiting resumes after the remaining tool finishes"
    );
}

#[test]
fn activity_caption_stays_visible_through_text_parallel_tools_and_cancel() {
    let mut session = Session::new("synthetic".into());
    session.connected = true;
    session.execution.active = Some(AppRun {
        run_id: "active".into(),
        options: Default::default(),
        status: AppRunStatus::Running,
        error: None,
    });
    session.feedback.execution(&session.execution);
    assert_eq!(session.activity().unwrap().text, "Работаю…");
    session.feedback.runtime(&Event::ModelRequestPrepared {
        model: ModelRef::new("test", "test"),
    });
    assert_eq!(session.activity().unwrap().text, "Ожидаю модель…");
    session.feedback.runtime(&Event::AssistantReasoningDelta {
        text: "summary".into(),
    });
    assert_eq!(session.activity().unwrap().text, "Думаю");
    session.feedback.runtime(&Event::AssistantMessageCompleted {
        message_id: Uuid::from_u128(30),
        text: "Intermediate reply".into(),
        phase: None,
    });
    assert_eq!(session.activity().unwrap().text, "Думаю");
    let tool = |name: &str, status: &str| AppTranscriptMessage {
        timestamp_ms: None,
        message_id: None,
        role: "tool".into(),
        text: String::new(),
        phase: None,
        images: vec![],
        subagent: None,
        turn_metrics: None,
        streaming: false,
        tool: Some(AppTranscriptTool {
            parent_call_id: None,
            call_id: name.into(),
            name: name.into(),
            args: serde_json::Value::Null,
            effective_args: None,
            status: status.into(),
            result: None,
            metadata: serde_json::Value::Null,
            terminal: None,
        }),
    };
    for name in ["exec_command", "shell"] {
        session
            .transcript
            .reset(vec![tool("read_file", "approved"), tool(name, "running")]);
        assert_eq!(session.activity().unwrap().text, name);
    }
    session
        .transcript
        .reset(vec![tool("read_file", "approved"), tool("shell", "done")]);
    session.feedback.runtime(&Event::ToolFinished {
        result: ToolResult::ok("shell".into(), "done"),
    });
    assert_eq!(session.activity().unwrap().text, "read_file");
    session
        .transcript
        .reset(vec![tool("read_file", "done"), tool("shell", "done")]);
    assert_eq!(session.activity().unwrap().text, "Готовлю контекст…");
    assert!(session.can_submit(), "a running Core accepts queued drafts");
    session.execution.active.as_mut().unwrap().status = AppRunStatus::CancelRequested;
    session.feedback.execution(&session.execution);
    let stopping = session.activity().unwrap();
    assert_eq!(stopping.text, "Остановка…");
    assert!(!stopping.animated);
    assert!(session.running());
    assert!(!session.can_submit());
    assert_eq!(session.state(), ChatState::Busy("Остановка…"));
    session.execution.last = session.execution.active.take();
    session.execution.last.as_mut().unwrap().status = AppRunStatus::Canceled;
    session.feedback.execution(&session.execution);
    assert!(session.activity().is_none());
    assert!(session.can_submit());
    session.stream_disconnected("offline".into());
    assert!(!session.can_submit());
}

#[test]
fn codex_request_pauses_activity_and_streamed_text_hides_only_the_caption() {
    let mut session = Session::new("synthetic".into());
    session.connected = true;
    let run = session.external.insert(Default::default());
    assert!(run.begin());
    assert!(run.thinking());
    run.waiting = true;
    assert!(!run.thinking());
    run.waiting = false;
    run.started("t".into());
    for (text, caption) in [("", Some("Думаю")), ("я", None)] {
        session
            .transcript
            .external_delta("t", "a", text.into(), false, false);
        assert_eq!(session.activity().map(|a| a.text), caption);
        assert!(session.thinking());
        assert!(!session.can_submit());
    }
}
