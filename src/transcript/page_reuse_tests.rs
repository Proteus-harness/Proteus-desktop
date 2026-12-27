use super::*;
use proteus_contracts::domain::ImageRef;
use serde_json::json;
use uuid::Uuid;

fn row(role: &str, id: Option<u128>, text: &str) -> AppTranscriptMessage {
    AppTranscriptMessage {
        message_id: id.map(Uuid::from_u128),
        timestamp_ms: None,
        phase: None,
        role: role.into(),
        text: text.into(),
        images: vec![],
        tool: None,
        subagent: None,
        turn_metrics: None,
        streaming: false,
    }
}

#[test]
fn page_reuses_first_live_text_without_changing_identity_fields_or_next_key() {
    let mut live = Transcript::default();
    let first = row("assistant", Some(7), "overlap 🦀");
    let later = row("assistant", Some(7), "different duplicate");
    let reasoning = row("reasoning", Some(7), "overlap 🦀");
    let mut tool = row("system", None, "");
    tool.tool = Some(AppTranscriptTool {
        parent_call_id: None,
        terminal: None,
        call_id: "same-id".into(),
        name: "fixture".into(),
        args: json!({"data": "original"}),
        effective_args: None,
        status: "done".into(),
        result: None,
        metadata: Value::Null,
    });
    let mut child = row("system", None, "");
    child.subagent = Some(AppTranscriptSubagent {
        child_thread_id: "same-id".into(),
        session: None,
        role: "runner".into(),
        description: None,
        status: "running".into(),
        iterations: None,
        tools: vec![],
    });
    let anonymous = row("system", None, "anonymous");
    let mut originals = vec![
        first.clone(),
        later.clone(),
        reasoning.clone(),
        tool.clone(),
        child.clone(),
        anonymous.clone(),
    ];
    for (index, original) in originals.iter_mut().enumerate() {
        original.timestamp_ms = Some((index as i64 + 1) * 11);
    }
    live.prepend(originals);

    // Both trees share the sequence counter when cloning a transcript.
    let mut window = live.clone();
    window.remove(0..window.entries().len());
    window.prepend(vec![row("user", None, "anchor")]);
    let mut first = first;
    first.timestamp_ms = Some(101);
    first.streaming = true;
    first.images.push(ImageRef {
        id: "fixture".into(),
        name: "synthetic.png".into(),
        mime_type: "image/png".into(),
        path: "synthetic.png".into(),
    });
    tool.tool.as_mut().unwrap().args = json!({"data": ["new", 2]});
    child.subagent.as_mut().unwrap().status = "done".into();
    let missing = row("assistant", Some(8), "overlap 🦀");
    assert_eq!(
        window.append_page(
            vec![first, later, reasoning, tool, child, anonymous, missing],
            &live
        ),
        Change::Spliced {
            start: 1,
            removed: 0,
            inserted: 7
        }
    );
    let rows = window.entries();
    assert_eq!(
        rows.iter().map(|row| row.key).collect::<Vec<_>>(),
        [7, 1, 1, 3, 4, 5, 13, 14]
    );
    assert_eq!(
        rows.iter().map(|row| row.time).collect::<Vec<_>>(),
        [
            None,
            Some(101),
            Some(11),
            Some(33),
            Some(44),
            Some(55),
            None,
            None
        ]
    );
    for (inserted, original) in [(1, 0), (3, 2), (4, 3), (5, 4)] {
        assert!(Arc::ptr_eq(
            &rows[inserted].text,
            &live.entries()[original].text
        ));
    }
    assert_eq!(&*rows[2].text, "different duplicate");
    assert!(!Arc::ptr_eq(&rows[2].text, &live.entries()[1].text));
    assert!(!Arc::ptr_eq(&rows[6].text, &live.entries()[5].text));
    assert!(!Arc::ptr_eq(&rows[7].text, &live.entries()[0].text));
    assert_eq!(rows[1].images[0].name, "synthetic.png");
    assert!(rows[1].streaming);
    assert_eq!(
        rows[4].tool.as_ref().unwrap().args,
        json!({"data": ["new", 2]})
    );
    assert_eq!(rows[5].subagent.as_ref().unwrap().status, "done");
    window.prepend(vec![row("user", None, "next")]);
    assert_eq!(window.entries()[0].key, 15);
}

#[test]
fn a_small_page_matches_only_its_identities_in_a_large_live_tail() {
    let mut live = Transcript::default();
    let mut first = row("assistant", Some(7), "first original 🦀");
    first.timestamp_ms = Some(11);
    let mut duplicate = row("assistant", Some(7), "later duplicate");
    duplicate.timestamp_ms = Some(22);
    let same_id_other_role = row("reasoning", Some(7), "other role");
    live.prepend(
        [first.clone(), duplicate, same_id_other_role.clone()]
            .into_iter()
            .chain((10..100).map(|id| row("assistant", Some(id), "unrelated")))
            .collect(),
    );
    let mut window = live.empty_window();
    let page = vec![
        first.clone(),
        same_id_other_role,
        row("assistant", Some(999), "not live"),
        first,
    ];

    assert_eq!(
        matching_rows(&page, live.entries().iter(), |entry| entry).len(),
        2
    );
    assert_eq!(
        window.append_page(page, &live),
        Change::Spliced {
            start: 0,
            removed: 0,
            inserted: 4,
        }
    );
    let rows = window.entries();
    assert_eq!(rows[0].key, live.entries()[0].key);
    assert_eq!(rows[1].key, live.entries()[2].key);
    assert_eq!(rows[3].key, rows[0].key);
    assert_eq!(rows[3].time, Some(11));
    assert!(Arc::ptr_eq(&rows[0].text, &live.entries()[0].text));
    assert_eq!(&*rows[2].text, "not live");
}

#[test]
fn small_snapshot_consumes_only_the_last_matching_old_duplicate() {
    let mut live = Transcript::default();
    let mut first = row("assistant", Some(7), "old");
    first.timestamp_ms = Some(11);
    let incoming = row("assistant", Some(7), "latest");
    let mut last = incoming.clone();
    last.timestamp_ms = Some(22);
    live.prepend(
        [first]
            .into_iter()
            .chain((10..100).map(|id| row("assistant", Some(id), "other")))
            .chain([last])
            .collect(),
    );
    let winner = live.entries().last().unwrap().clone();
    live.reset(vec![incoming.clone(), incoming]);
    assert_eq!(live.entries()[0].key, winner.key);
    assert_eq!(live.entries()[0].time, Some(22));
    assert!(Arc::ptr_eq(&live.entries()[0].text, &winner.text));
    assert_ne!(live.entries()[1].key, winner.key);
}

fn large_tool() -> AppTranscriptMessage {
    let mut result = row("system", None, "");
    result.tool = Some(AppTranscriptTool {
        parent_call_id: None,
        terminal: None,
        call_id: "large-result".into(),
        name: "read_file".into(),
        args: json!({"path": "fixture.txt", "cursor": -0.0}),
        effective_args: Some(json!({"path": "effective.txt"})),
        status: "done".into(),
        result: Some("text 🦀 ".repeat(8000)),
        metadata: json!({"source": ["archived", {"line": 12}], "duration": 42}),
    });
    result
}

#[test]
fn identical_settled_result_reuses_the_buffer_held_by_the_history_reader() {
    let mut live = Transcript::default();
    let wire = large_tool();
    live.reset(vec![wire.clone()]);
    let mut archive = live.empty_window();
    archive.complete_history_window(&live, 1);

    let changes = live.reset_window(vec![wire.clone()], false, Some((100, 100)));
    assert_eq!(changes, (Change::None, vec![], None));
    let old = archive.entries()[0].tool.as_ref().unwrap();
    let new = live.entries()[0].tool.as_ref().unwrap();
    assert!(Arc::ptr_eq(old, new));
    assert_eq!(
        serde_json::to_vec(new).unwrap(),
        serde_json::to_vec(wire.tool.as_ref().unwrap()).unwrap()
    );

    let mut changed = wire;
    changed
        .tool
        .as_mut()
        .unwrap()
        .result
        .as_mut()
        .unwrap()
        .push('!');
    live.reset(vec![changed]);
    let new = live.entries()[0].tool.as_ref().unwrap();
    assert!(!Arc::ptr_eq(old, new));
    assert!(new.result.as_ref().unwrap().ends_with('!'));
    assert!(!old.result.as_ref().unwrap().ends_with('!'));
}

#[test]
fn exact_tool_copy_keeps_wire_only_changes_and_bypasses_large_comparisons() {
    for variant in 0..6 {
        let mut wire = large_tool();
        if variant == 4 {
            wire.tool.as_mut().unwrap().metadata = json!({"opaque": "x".repeat(64 * 1024)});
        }
        let mut live = Transcript::default();
        live.reset(vec![wire.clone()]);
        let mut archive = live.empty_window();
        archive.complete_history_window(&live, 1);
        let tool = wire.tool.as_mut().unwrap();
        match variant {
            0 => tool.args = json!({"cursor": -0.0, "path": "fixture.txt"}),
            1 => tool.args["cursor"] = json!(0.0),
            2 => tool.metadata["duration"] = json!(999),
            3 => tool.effective_args = None,
            4 => {} // Same but deliberately outside the comparison budget.
            _ => {
                tool.status = "running".into();
                wire.streaming = true;
            }
        };
        let expected = serde_json::to_vec(wire.tool.as_ref().unwrap()).unwrap();
        live.reset(vec![wire]);
        let old = archive.entries()[0].tool.as_ref().unwrap();
        let new = live.entries()[0].tool.as_ref().unwrap();
        assert!(!Arc::ptr_eq(old, new), "variant {variant}");
        assert_eq!(serde_json::to_vec(new).unwrap(), expected);
    }
}
