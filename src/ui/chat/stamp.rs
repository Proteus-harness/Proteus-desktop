//! One footer boundary and local timestamp per completed response turn.
// Local-day comparison follows Zed: crates/time_format/src/time_format.rs.

use chrono::{
    DateTime, Datelike as _, Local, TimeZone as _,
    format::{Item, Numeric, Pad},
};
use proteus_contracts::app_protocol::AppTurnMetrics;
use std::sync::Arc;

use crate::transcript::{Entry, Role};

#[cfg(test)]
pub(super) fn hidden(entries: &[Entry], entry: &Entry) -> bool {
    entry.subagent.is_none()
        && entry
            .tool
            .as_ref()
            .is_some_and(|tool| crate::transcript::subagent::progress_row(entries, tool).is_some())
}

/// A manual checkpoint has a system row plus a deterministic CLI receipt.
/// Keep raw ordinals and metrics, but don't present the receipt as an answer.
pub(super) fn compact_receipt(entries: &[Entry], row: usize) -> bool {
    let entry = &entries[row];
    entry.role == Role::Assistant
        && !entry.streaming
        && entry.images.is_empty()
        && entry.text.as_ref() == "Контекст сжат и сохранён."
        && row > 0
        && entries[row - 1]
            .compaction()
            .is_some_and(|notice| notice.title == "Контекст сжат")
}

/// The final visible row, ignoring tool rows represented by child progress.
pub(super) fn last_visible(entries: &[Entry]) -> Option<usize> {
    last_visible_except(entries, |_| false)
}

pub(super) fn last_visible_except(
    entries: &[Entry],
    mut folded: impl FnMut(usize) -> bool,
) -> Option<usize> {
    // Start the same lazy lookup at the tail. Ordinary prose and non-task
    // tools need no progress index; a saved alias must not rediscover the
    // entire resident history again on the next row.
    let mut progress = crate::transcript::subagent::ProgressRows::default();
    (0..entries.len()).rev().find(|&row| {
        !progress.hides(entries, &entries[row]) && !compact_receipt(entries, row) && !folded(row)
    })
}

/// A footer can exist without a recorded wall-clock timestamp.
pub(super) struct TurnEnd {
    pub time: Option<i64>,
    pub copyable: bool,
    pub metrics: Option<Arc<AppTurnMetrics>>,
}

impl TurnEnd {
    pub(super) fn tps(&self) -> Option<f64> {
        let metrics = self.metrics.as_deref()?;
        let ms = metrics.elapsed_ms?;
        let tokens = metrics.output_tokens?;
        (ms != 0).then(|| tokens as f64 * 1000. / ms as f64)
    }
}

/// `end` includes the whole represented tool chain. Hidden duplicate progress
/// rows do not become separate turns; an unloaded page edge is not an ending.
/// The visibility predicate receives the row index in this exact slice.
pub(super) fn turn_end(
    entries: &[Entry],
    end: usize,
    complete_tail: bool,
    mut is_hidden: impl FnMut(usize, &Entry) -> bool,
) -> Option<TurnEnd> {
    let entry = entries.get(end.checked_sub(1)?)?;
    if entry.role == Role::User || entry.streaming {
        return None;
    }
    // A hidden progress alias can be the last physical row and carry
    // persisted metrics. Keep the latest one while finding the boundary,
    // without walking that raw suffix again or reading the next visible turn.
    let mut metrics = entry.turn_metrics.as_ref();
    let mut ended = complete_tail;
    for (offset, row) in entries[end..].iter().enumerate() {
        if !is_hidden(end + offset, row) {
            ended = row.role == Role::User;
            break;
        }
        if let Some(summary) = row.turn_metrics.as_ref() {
            metrics = Some(summary);
        }
    }
    if !ended {
        return None;
    }
    let metrics = metrics.cloned();
    // The nearest time and the last nonblank answer may belong to different rows.
    let mut footer = TurnEnd {
        metrics,
        time: None,
        copyable: false,
    };
    let mut progress_time = None;
    for row in entries[..end].iter().rev() {
        if row.role == Role::User {
            footer.time = footer
                .time
                .or(progress_time.filter(|&time| row.time.is_none_or(|prompt| time >= prompt)));
            return Some(footer);
        }
        // A trailing tool or system row can follow the recorded response.
        // Never borrow metrics across a user boundary.
        if footer.metrics.is_none() {
            footer.metrics = row.turn_metrics.clone();
        }
        // A detached background row records when its child started, not
        // when this turn ended. It may even predate the current prompt.
        if row.subagent.is_some() && row.tool.is_none() {
            progress_time = progress_time.or(row.time);
        } else {
            footer.time = footer.time.or(row.time);
        }
        if !footer.copyable && row.role == Role::Assistant {
            // The copy affordance only needs to find the first nonblank
            // scalar; avoid scanning the suffix of a large padded answer.
            footer.copyable = !row.text.trim_start().is_empty();
        }
        if footer.copyable && footer.time.is_some() && footer.metrics.is_some() {
            return Some(footer);
        }
    }
    // A lone progress card still has a meaningful timestamp of its own.
    footer.time = footer.time.or(progress_time);
    // A clipped window may not contain the answer; copying can load it.
    footer.copyable = true;
    Some(footer)
}

pub(super) fn time_text(time: Option<i64>) -> Option<String> {
    let time = Local.timestamp_millis_opt(time?).single()?;
    Some(short(time, Local::now()))
}

fn short(time: DateTime<Local>, now: DateTime<Local>) -> String {
    const STAMP: &[Item<'static>] = &[
        Item::Numeric(Numeric::Hour, Pad::Zero),
        Item::Literal(":"),
        Item::Numeric(Numeric::Minute, Pad::Zero),
        Item::Space(" "),
        Item::Numeric(Numeric::Day, Pad::Zero),
        Item::Literal("."),
        Item::Numeric(Numeric::Month, Pad::Zero),
        Item::Literal("."),
        Item::Numeric(Numeric::Year, Pad::Zero),
    ];

    let local = time.naive_local();
    let (items, bytes) = if local.date() == now.date_naive() {
        (&STAMP[..3], 5)
    } else if (0..=9999).contains(&local.year()) {
        (STAMP, 16)
    } else {
        // Extended years may include a sign and more digits.
        return local.format_with_items(STAMP.iter()).to_string();
    };
    // Local time is already resolved. This label never displays the zone;
    // write the fixed fields into the result without formatting the offset or a
    // temporary display string.
    let mut result = String::with_capacity(bytes);
    local
        .format_with_items(items.iter())
        .write_to(&mut result)
        .expect("write turn timestamp to string");
    result
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Local, TimeZone as _};

    use super::short;

    fn turn_end(
        entries: &[super::Entry],
        end: usize,
        complete_tail: bool,
    ) -> Option<super::TurnEnd> {
        super::turn_end(entries, end, complete_tail, |_, entry| {
            super::hidden(entries, entry)
        })
    }

    fn at(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(year, month, day, hour, minute, 5)
            .single()
            .expect("unambiguous local time")
    }

    #[test]
    fn today_has_only_time_and_other_days_have_time_before_full_date() {
        let now = at(2026, 10, 22, 23, 59);
        assert_eq!(short(at(2026, 10, 22, 14, 32), now), "14:32");
        assert_eq!(short(at(2026, 10, 21, 14, 32), now), "14:32 21.10.2026");
        assert_eq!(short(at(2025, 10, 22, 14, 32), now), "14:32 22.10.2025");
        assert_eq!(short(at(2026, 10, 23, 0, 0), now), "00:00 23.10.2026");
    }

    fn transcript(roles: &[&str]) -> crate::transcript::Transcript {
        let mut transcript = crate::transcript::Transcript::default();
        transcript.reset(
            roles
                .iter()
                .enumerate()
                .map(
                    |(ix, role)| proteus_contracts::app_protocol::AppTranscriptMessage {
                        timestamp_ms: Some(ix as i64 + 100),
                        message_id: Some(uuid::Uuid::from_u128(ix as u128 + 1)),
                        phase: None,
                        role: (*role).into(),
                        text: "fixture".into(),
                        images: vec![],
                        tool: (*role == "system").then(|| {
                            proteus_contracts::app_protocol::AppTranscriptTool {
                                parent_call_id: None,
                                call_id: format!("tool-{ix}"),
                                name: "read_file".into(),
                                args: serde_json::json!({"path": "fixture"}),
                                effective_args: None,
                                status: "done".into(),
                                result: Some("fixture".into()),
                                metadata: serde_json::Value::Null,
                                terminal: None,
                            }
                        }),
                        subagent: None,
                        turn_metrics: None,
                        streaming: false,
                    },
                )
                .collect(),
        );
        transcript
    }

    #[test]
    fn only_the_receipt_paired_with_a_manual_notice_is_hidden() {
        let transcript = transcript(&["user", "assistant", "assistant"]);
        let mut rows = transcript.entries().to_vec();
        rows[1].role = super::Role::System;
        rows[1].text = "Контекст сжат\ncheckpoint".into();
        rows[2].text = "Контекст сжат и сохранён.".into();
        assert_eq!(super::last_visible(&rows), Some(1));
        let footer =
            super::turn_end(&rows, 2, true, |row, _| super::compact_receipt(&rows, row)).unwrap();
        assert!(!footer.copyable);
        rows[1].text = "Контекст автоматически сжат".into();
        assert_eq!(super::last_visible(&rows), Some(2));
        rows[1].text = "Контекст сжат".into();
        rows[2].text = "Контекст остался без изменений.".into();
        assert_eq!(super::last_visible(&rows), Some(2));
    }

    fn time_after(
        rows: &[crate::transcript::Entry],
        end: usize,
        complete_tail: bool,
    ) -> Option<i64> {
        turn_end(rows, end, complete_tail).and_then(|footer| footer.time)
    }

    #[test]
    fn one_stamp_after_all_replies_and_tools_of_each_turn() {
        let transcript = transcript(&[
            "user",
            "assistant",
            "system",
            "assistant",
            "user",
            "assistant",
        ]);
        let rows = transcript.entries();
        let stamps: Vec<_> = (1..=rows.len())
            .filter_map(|end| time_after(rows, end, true).map(|time| (end, time)))
            .collect();
        assert_eq!(stamps, vec![(4, 103), (6, 105)]);
        assert_eq!(time_after(rows, 6, false), None, "running or unloaded tail");
        assert_eq!(
            time_after(rows, 4, false),
            Some(103),
            "earlier complete turn"
        );
    }

    #[test]
    fn footer_visibility_uses_indices_relative_to_the_displayed_window() {
        let transcript = transcript(&["user", "assistant", "system", "system", "user"]);
        let window = &transcript.entries()[1..];
        let mut visited = Vec::new();
        let footer = super::turn_end(window, 1, false, |row, entry| {
            assert!(std::ptr::eq(entry, &window[row]));
            visited.push(row);
            entry.role == crate::transcript::Role::System
        })
        .unwrap();
        assert_eq!(visited, [1, 2, 3]);
        assert_eq!(footer.time, Some(101));
        assert!(footer.copyable);
    }

    #[test]
    fn the_last_hidden_row_can_carry_the_metrics_but_a_page_edge_cannot() {
        use proteus_contracts::app_protocol::AppTurnMetrics;
        use std::sync::Arc;

        let mut rows = transcript(&["user", "assistant", "system", "user", "assistant"])
            .entries()
            .to_vec();
        rows[2].turn_metrics = Some(Arc::new(AppTurnMetrics {
            input_tokens: None,
            cached_input_tokens: None,
            models: vec![],
            output_tokens: Some(25),
            elapsed_ms: Some(500),
        }));
        let hidden = |ix: usize, _: &super::Entry| ix == 2;
        let end = super::turn_end(&rows, 2, false, hidden).unwrap();
        assert_eq!(end.metrics.unwrap().output_tokens, Some(25));
        assert!(super::turn_end(&rows[..3], 2, false, hidden).is_none());
        assert!(
            super::turn_end(&rows, 5, true, hidden)
                .unwrap()
                .metrics
                .is_none()
        );
    }

    #[test]
    fn a_late_status_does_not_strip_the_answer_metrics_or_transfer_them_to_the_next_turn() {
        let mut rows = transcript(&["user", "assistant", "system", "user", "assistant"])
            .entries()
            .to_vec();
        rows[1].turn_metrics = Some(std::sync::Arc::new(
            proteus_contracts::app_protocol::AppTurnMetrics {
                models: vec![],
                input_tokens: Some(50),
                cached_input_tokens: Some(20),
                output_tokens: Some(10),
                elapsed_ms: Some(1000),
            },
        ));
        assert_eq!(turn_end(&rows, 3, true).unwrap().tps(), Some(10.));
        assert!(turn_end(&rows, 5, true).unwrap().metrics.is_none());
    }
    #[test]
    fn tool_only_turn_and_folded_run_share_one_ending() {
        let transcript = transcript(&["user", "system", "system", "system"]);
        let rows = transcript.entries();
        assert_eq!(crate::transcript::tool_chain(rows, 1), Some(1..4));
        assert_eq!(time_after(rows, 2, true), None);
        assert_eq!(time_after(rows, 3, true), None);
        assert_eq!(time_after(rows, 4, true), Some(103));
        assert_eq!(time_after(rows, 4, false), None);
    }

    #[test]
    fn copy_affordance_distinguishes_a_known_empty_turn_from_a_clipped_turn() {
        let transcript = transcript(&["user", "assistant", "system"]);
        let mut rows = transcript.entries().to_vec();
        rows[1].text = " \u{202f}\n".into();
        let full = turn_end(&rows, rows.len(), true).unwrap();
        assert_eq!(full.time, Some(102));
        assert!(!full.copyable);

        let clipped = turn_end(&rows[1..], rows.len() - 1, true).unwrap();
        assert_eq!(clipped.time, full.time);
        assert!(clipped.copyable);

        rows[1].text = "An answer".into();
        rows[1].time = None;
        let full = turn_end(&rows, rows.len(), true).unwrap();
        assert_eq!(full.time, Some(102));
        assert!(full.copyable);
    }

    #[::core::prelude::v1::test]
    fn copy_affordance_recognizes_text_before_a_large_whitespace_suffix() {
        let mut rows = transcript(&["user", "assistant"]).entries().to_vec();
        let spaces = " \u{202f}\n".repeat(128 * 1024);
        rows[1].text = format!("\t\u{3000}ответ{spaces}").into();
        assert!(turn_end(&rows, 2, true).unwrap().copyable);
        rows[1].text = spaces.into();
        assert!(!turn_end(&rows, 2, true).unwrap().copyable);
    }

    #[test]
    fn duplicate_subagent_progress_does_not_hide_the_turn_ending() {
        let transcript = transcript(&["system", "system", "user"]);
        let mut rows = transcript.entries().to_vec();
        rows[0].tool = None;
        rows[0].subagent = Some(std::sync::Arc::new(
            proteus_contracts::app_protocol::AppTranscriptSubagent {
                child_thread_id: "child".into(),
                session: None,
                role: "worker".into(),
                description: None,
                status: "completed".into(),
                iterations: None,
                tools: vec![],
            },
        ));
        std::sync::Arc::make_mut(rows[1].tool.as_mut().unwrap()).metadata = serde_json::json!({
            "tool": "task", "child_thread_id": "child"
        });
        assert!(super::hidden(&rows, &rows[1]));
        let repeated = [
            rows[2].clone(),
            rows[0].clone(),
            rows[1].clone(),
            rows[1].clone(),
        ];
        assert_eq!(super::last_visible(&repeated), Some(1));
        let mut visited = Vec::new();
        assert_eq!(
            super::last_visible_except(&repeated, |row| {
                visited.push(row);
                row == 1
            }),
            Some(0)
        );
        assert_eq!(visited, [1, 0]);
        assert_eq!(time_after(&rows, 1, false), Some(100));
    }

    #[test]
    fn streaming_and_unanswered_user_have_no_end_stamp() {
        let mut transcript = transcript(&["user", "assistant"]);
        assert_eq!(time_after(transcript.entries(), 1, true), None);
        // Streaming state comes from the same public snapshot used by render.
        let mut message = proteus_contracts::app_protocol::AppTranscriptMessage {
            timestamp_ms: Some(100),
            message_id: None,
            phase: None,
            role: "assistant".into(),
            text: "stream".into(),
            images: vec![],
            tool: None,
            subagent: None,
            turn_metrics: None,
            streaming: true,
        };
        transcript.reset(vec![message.clone()]);
        assert_eq!(time_after(transcript.entries(), 1, true), None);
        message.streaming = false;
        message.timestamp_ms = None;
        message.text = "unknown time".into();
        transcript.reset(vec![message]);
        let rows = transcript.entries();
        assert_eq!(turn_end(rows, 1, true).unwrap().time, None);
        assert!(turn_end(rows, 1, false).is_none());
        assert!(turn_end(rows, 0, true).is_none());
        assert!(turn_end(rows, rows.len() + 1, true).is_none());
    }
}
