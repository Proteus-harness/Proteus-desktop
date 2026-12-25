//! Core appends the bounded background progress table *after* the transcript.
//! Its order is the order of task creation, not the order of the current turn.
use super::{find_progress, status, task_child, task_link};
use proteus_contracts::app_protocol::AppTranscriptMessage as Message;

fn overlay(row: &Message) -> bool {
    row.role == "system"
        && row.subagent.is_some()
        && row.tool.is_none()
        && row.message_id.is_none()
        && row.turn_metrics.is_none()
        && row.images.is_empty()
        && row.text.is_empty()
        && !row.streaming
}

/// Resolve only the extra suffix, before either native or mobile pagination.
/// Keep the committed row, including its ordinal, call ID, time and turn metrics.
/// Inline progress and late events still use the ordinary live folding path.
pub(crate) fn fold_background(rows: &mut Vec<Message>) {
    let start = rows.len() - rows.iter().rev().take_while(|row| overlay(row)).count();
    if start == rows.len() || start == 0 {
        return;
    }
    let (history, suffix) = rows.split_at_mut(start);
    let last_prompt = history
        .iter()
        .rev()
        .find(|r| r.role == "user")
        .and_then(|r| r.timestamp_ms);
    // A followup can reuse a thread. Resolve exact typed sessions first,
    // before an unbound progress row can steal a later call's binding.
    for exact in [true, false] {
        for row in history.iter_mut().rev() {
            if row.subagent.is_some() || row.role != "system" {
                continue;
            }
            let Some(tool) = row.tool.as_ref() else {
                continue;
            };
            let Some(child) = task_child(tool) else {
                continue;
            };
            if exact && tool.metadata["subagent_session"].is_null() {
                continue;
            }
            let candidates = suffix.iter().enumerate().rev().filter_map(|(i, r)| {
                let agent = r.subagent.as_ref()?;
                (!exact || agent.session.is_some()).then_some((i, agent))
            });
            if let Some(index) = find_progress(tool, child, candidates) {
                let mut agent = suffix[index].subagent.take().expect("matched child");
                if agent.session.is_none() {
                    agent.session = task_link(tool).map(|(_, session)| session);
                }
                row.subagent = Some(agent);
            }
        }
    }
    // An older call may already be outside the resident history page. Its
    // saved card is still accessible by paging up. Don't replay an orphaned
    // terminal update under a newer prompt. Keep live children, ambiguous
    // clocks and conflicting bindings visible rather than guessing a link.
    let mut write = 0;
    for index in 0..suffix.len() {
        let row = &suffix[index];
        let Some(agent) = &row.subagent else { continue };
        if (agent.iterations.is_some()
            || matches!(
                status(&agent.status),
                "completed" | "cancelled" | "failed" | "idle"
            ))
            && row
                .timestamp_ms
                .zip(last_prompt)
                .is_some_and(|(started, prompt)| started < prompt)
            && !history.iter().any(|r| {
                r.tool.as_ref().and_then(task_child) == Some(agent.child_thread_id.as_str())
            })
        {
            continue;
        }
        suffix.swap(write, index);
        write += 1;
    }
    rows.truncate(start + write);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn session(n: u128) -> serde_json::Value {
        json!({"session_id":uuid::Uuid::from_u128(n),"session_dir":std::env::temp_dir().join(format!("test-{n}"))})
    }

    fn task(n: u128) -> Message {
        serde_json::from_value(json!({"role":"system", "text":"", "images":[], "streaming":false,
            "timestamp_ms":n as i64, "tool":{"call_id":format!("call-{n}"),"name":"spawn_agent","status":"done","args":{},
            "metadata":{"tool":"spawn_agent","child_thread_id":"child","subagent_session":session(n)}}})).unwrap()
    }

    fn progress(n: Option<u128>) -> Message {
        serde_json::from_value(
            json!({"role":"system", "text":"", "images":[], "streaming":false,
            "subagent":{"child_thread_id":"child","session": n.map(session), "role":"editor",
            "status":if n.is_some(){"completed"}else{"failed"},"tools":[]}}),
        )
        .unwrap()
    }

    #[test]
    fn exact_bindings_win_in_either_order_and_each_progress_is_used_once() {
        for swap in [false, true] {
            let mut rows = vec![task(1), task(2), progress(Some(2)), progress(None)];
            if swap {
                rows.swap(2, 3);
            }
            fold_background(&mut rows);
            assert_eq!(rows.len(), 2);
            for (i, expected) in ["failed", "completed"].iter().enumerate() {
                let row = &rows[i];
                let agent = row.subagent.as_ref().unwrap();
                assert_eq!(&agent.status, expected);
                assert_eq!(
                    agent.session.as_ref().unwrap().session_id.as_u128(),
                    i as u128 + 1
                );
                assert_eq!(row.timestamp_ms, Some(i as i64 + 1));
            }
        }
    }

    #[test]
    fn conflicting_session_and_non_overlay_rows_are_not_consumed() {
        let mut rows = vec![task(1), progress(Some(2))];
        fold_background(&mut rows);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].subagent.is_none());
        rows[1] = progress(Some(1));
        rows[1].text = "recorded text".into();
        fold_background(&mut rows);
        assert_eq!(rows.len(), 2);
    }
}
