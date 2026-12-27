use super::*;
use proteus_contracts::app_protocol::AppTranscriptMessage;

fn message(role: &str, text: &str) -> AppTranscriptMessage {
    AppTranscriptMessage {
        message_id: None,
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

fn cursor(before: usize) -> AppTranscriptCursor {
    AppTranscriptCursor {
        revision: "frozen".into(),
        before,
        base: None,
    }
}

fn page(start: usize, messages: Vec<AppTranscriptMessage>) -> AppTranscriptPage {
    AppTranscriptPage {
        revision: "frozen".into(),
        start,
        total: 8,
        messages,
        base: None,
    }
}

#[test]
fn core_copy_pages_only_to_user_preserving_reply_order_and_original_whitespace() {
    let mut parts = Parts::default();
    parts.push(" final\n".into()).unwrap();
    let mut requested = vec![];
    read_core(&mut parts, cursor(6), |cursor, _| {
        requested.push(cursor.before);
        Ok(match cursor.before {
            6 => page(
                4,
                vec![
                    message("assistant", "middle"),
                    message("system", "tool output"),
                ],
            ),
            4 => page(
                0,
                vec![
                    message("assistant", "previous turn"),
                    message("user", "question"),
                    message("assistant", " first\n"),
                    message("reasoning", "reasoning"),
                ],
            ),
            _ => panic!("copy must stop at the preceding user"),
        })
    })
    .unwrap();
    assert_eq!(requested, vec![6, 4]);
    assert_eq!(parts.finish().unwrap(), " first\n\n\nmiddle\n\n final\n");
}

#[::core::prelude::v1::test]
fn copying_a_long_open_turn_batches_older_pages_without_losing_short_suffixes() {
    for (server_limit, reads) in [(100, 3), (50, 5), (37, 7)] {
        let mut parts = Parts::default();
        parts.push("latest".into()).unwrap();
        let mut requested = Vec::new();
        read_core(&mut parts, cursor(251), |cursor, limit| {
            requested.push((cursor.before, limit));
            let start = cursor.before.saturating_sub(limit.min(server_limit));
            let mut page = page(
                start,
                (start..cursor.before)
                    .map(|row| {
                        message(
                            if row == 20 { "user" } else { "assistant" },
                            &format!("row {row}"),
                        )
                    })
                    .collect(),
            );
            page.total = 252;
            Ok(page)
        })
        .unwrap();
        let expected = (21..251)
            .map(|row| format!("row {row}"))
            .chain(std::iter::once("latest".into()))
            .collect::<Vec<_>>()
            .join("\n\n");
        assert_eq!(parts.finish().unwrap(), expected);
        assert_eq!(requested.len(), reads);
        assert!(requested.iter().all(|(_, limit)| *limit == 100));
    }
}

#[test]
fn core_beginning_without_user_and_unknown_dates_is_still_complete() {
    let mut parts = Parts::default();
    read_core(&mut parts, cursor(1), |_, _| {
        Ok(page(0, vec![message("assistant", "initial response")]))
    })
    .unwrap();
    assert_eq!(parts.finish().unwrap(), "initial response");
}

#[test]
fn core_rejects_changed_revision_gaps_and_nonprogress_instead_of_partial_copy() {
    for failure in ["revision", "gap", "empty", "total"] {
        let mut parts = Parts::default();
        parts.push("tail".into()).unwrap();
        let result = read_core(&mut parts, cursor(2), |_, _| {
            let mut page = page(1, vec![message("assistant", "older")]);
            match failure {
                "revision" => page.revision = "different".into(),
                "gap" => page.start = 0,
                "empty" => page.messages.clear(),
                "total" => page.total = 1,
                _ => unreachable!(),
            }
            Ok(page)
        });
        assert!(result.is_err(), "accepted {failure}");
    }
}

fn item(turn: &str, id: &str, kind: ItemKind) -> Item {
    Item {
        turn_id: turn.into(),
        id: id.into(),
        kind,
        status: "completed".into(),
        timestamp_ms: None,
    }
}

fn assistant(turn: &str, id: &str, text: &str) -> Item {
    item(turn, id, ItemKind::Assistant { text: text.into() })
}

fn anchor() -> Anchor {
    Anchor {
        turn: "turn/opaque".into(),
        item: "anchor:opaque".into(),
        answer: Some("tail".into()),
    }
}

fn seen() -> HashSet<String> {
    HashSet::from(["anchor:opaque".into()])
}

#[test]
fn codex_resolves_opaque_anchor_then_reads_only_the_same_turn() {
    let mut parts = Parts::default();
    parts.push("tail".into()).unwrap();
    let mut requested = vec![];
    read_codex(&mut parts, anchor(), None, seen(), |cursor, boundary| {
        assert_eq!(
            boundary,
            (cursor != Some("older:opaque")).then_some(("turn/opaque", "anchor:opaque"))
        );
        requested.push(cursor.map(str::to_owned));
        Ok(match cursor {
            None => Page {
                data: vec![assistant("new turn", "new", "not copied")],
                next_cursor: Some("seek:opaque".into()),
            },
            Some("seek:opaque") => Page {
                data: vec![
                    assistant("turn/opaque", "middle", "middle"),
                    assistant("turn/opaque", "anchor:opaque", "tail"),
                    assistant("new turn", "newer", "not copied"),
                ],
                next_cursor: Some("older:opaque".into()),
            },
            Some("older:opaque") => Page {
                data: vec![
                    assistant("previous turn", "previous", "not copied"),
                    assistant("turn/opaque", "first", " first\n"),
                    item(
                        "turn/opaque",
                        "reason",
                        ItemKind::Reasoning {
                            text: "not copied".into(),
                        },
                    ),
                ],
                next_cursor: Some("must-not-read".into()),
            },
            _ => panic!("read beyond the copied turn"),
        })
    })
    .unwrap();
    assert_eq!(
        requested,
        vec![
            None,
            Some("seek:opaque".into()),
            Some("older:opaque".into())
        ]
    );
    assert_eq!(parts.finish().unwrap(), " first\n\n\nmiddle\n\ntail");
}

#[test]
fn codex_rejects_missing_changed_anchor_and_cursor_cycles() {
    for failure in ["missing", "changed", "cycle"] {
        let result = read_codex(&mut Parts::default(), anchor(), None, seen(), |_, _| {
            Ok(match failure {
                "missing" => Page {
                    data: vec![],
                    next_cursor: None,
                },
                "changed" => Page {
                    data: vec![assistant("turn/opaque", "anchor:opaque", "changed")],
                    next_cursor: None,
                },
                "cycle" => Page {
                    data: vec![],
                    next_cursor: Some("same".into()),
                },
                _ => unreachable!(),
            })
        });
        assert!(result.is_err(), "accepted {failure}");
    }
}

#[test]
fn codex_non_answer_anchor_does_not_contribute_text() {
    let mut parts = Parts::default();
    parts.push("tail".into()).unwrap();
    let mut anchor = anchor();
    anchor.answer = None;
    read_codex(&mut parts, anchor, None, seen(), |_, _| {
        Ok(Page {
            data: vec![
                assistant("turn/opaque", "prior", "part"),
                item(
                    "turn/opaque",
                    "anchor:opaque",
                    ItemKind::Reasoning {
                        text: "note".into(),
                    },
                ),
            ],
            next_cursor: None,
        })
    })
    .unwrap();
    assert_eq!(parts.finish().unwrap(), "part\n\ntail");
}

#[test]
fn codex_rejects_overlap_with_already_copied_rows() {
    let mut calls = 0;
    let result = read_codex(&mut Parts::default(), anchor(), None, seen(), |_, _| {
        calls += 1;
        Ok(Page {
            data: vec![assistant("turn/opaque", "anchor:opaque", "tail")],
            next_cursor: Some(format!("page:{calls}")),
        })
    });
    assert!(result.is_err());
    assert_eq!(calls, 2);
}

#[test]
fn copied_text_budget_counts_separators_and_never_truncates() {
    let text: Arc<str> = "x".repeat(MAX_BYTES - 3).into();
    let mut parts = Parts::default();
    parts.push(text.clone()).unwrap();
    assert!(parts.push("é".into()).is_err());
    assert_eq!(parts.finish().unwrap().as_str(), text.as_ref());
    assert!(Parts::default().finish().is_err());
}

#[test]
fn large_owned_prefix_and_newer_resident_text_have_one_separator_each() {
    let older = "Я".repeat(64 * 1024);
    let mut parts = Parts::default();
    parts.push(" last 🦀 ".into()).unwrap();
    parts.push("".into()).unwrap();
    parts.push("middle".into()).unwrap();
    parts.push_owned(older.clone()).unwrap();
    assert_eq!(
        parts.finish().unwrap(),
        format!("{older}\n\nmiddle\n\n last 🦀 ")
    );
}

#[test]
fn copied_parts_preserve_each_wire_fragment_and_skip_blank_gaps() {
    let mut parts = Parts::default();
    parts.push("tail".into()).unwrap();
    parts.push_owned(" last ".into()).unwrap();
    parts.push_owned("  \n".into()).unwrap();
    parts.push_owned("🦀".into()).unwrap();
    parts.push_owned("first".into()).unwrap();
    assert_eq!(parts.finish().unwrap(), "first\n\n🦀\n\n last \n\ntail");
}

#[test]
fn large_fetched_prefix_copies_same_bytes_across_the_history_and_visible_boundary() {
    let mut parts = Parts::default();
    let first = " Я".repeat(128 * 1024);
    let second = "🦀".repeat(256 * 1024);
    let third = "\n x".repeat(512 * 1024);
    parts.push("  visible tail\n".into()).unwrap();
    read_core(&mut parts, cursor(6), |cursor, _| {
        Ok(match cursor.before {
            6 => page(
                3,
                vec![
                    message("assistant", "  \n"),
                    message("assistant", &third),
                    message("reasoning", "not copied"),
                ],
            ),
            3 => page(
                0,
                vec![
                    message("user", "prompt"),
                    message("assistant", &first),
                    message("assistant", &second),
                ],
            ),
            _ => panic!("read beyond the copied turn"),
        })
    })
    .unwrap();
    let expected = format!("{first}\n\n{second}\n\n{third}\n\n  visible tail\n");
    assert_eq!(parts.finish().unwrap(), expected);
}
