//! Core appends the bounded background progress table *after* the transcript.
//! Its order is the order of task creation, not the order of the current turn.
use super::{find_progress, status, task_child, task_link};
use proteus_contracts::app_protocol::AppTranscriptMessage as Message;
use std::collections::{HashMap, HashSet};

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
    let mut bound = 0;
    let mut unmatched = rows
        .iter()
        .rev()
        .take_while(|row| {
            if !overlay(row) {
                return false;
            }
            bound += usize::from(
                row.subagent
                    .as_ref()
                    .is_some_and(|agent| agent.session.is_some()),
            );
            true
        })
        .count();
    let start = rows.len() - unmatched;
    if unmatched == 0 || start == 0 {
        return;
    }
    let (history, suffix) = rows.split_at_mut(start);
    let mut scans = 0;
    let mut attempted_index = false;
    let mut by_child = None;
    // A followup can reuse a thread. Resolve exact typed sessions first,
    // before an unbound progress row can steal a later call's binding.
    for exact in [true, false] {
        for row in history.iter_mut().rev() {
            if unmatched == 0 || (exact && bound == 0) {
                break;
            }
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
            // Remain allocation-free for short scans and small suffixes.
            // The index keeps only candidate positions; find_progress still
            // resolves the full binding in the original reverse order.
            if !attempted_index && unmatched >= 24 && scans >= 16 {
                attempted_index = true;
                by_child = progress_by_child(suffix);
            }
            let candidate = |i: usize| {
                let agent = suffix[i].subagent.as_ref()?;
                (!exact || agent.session.is_some()).then_some((i, agent))
            };
            let matched = match &by_child {
                Some(index) => index.get(child).and_then(|positions| {
                    find_progress(tool, child, positions.iter().rev().copied().filter_map(candidate))
                }),
                None => {
                    scans += 1;
                    find_progress(tool, child, (0..suffix.len()).rev().filter_map(candidate))
                }
            };
            if let Some(index) = matched {
                let mut agent = suffix[index].subagent.take().expect("matched child");
                unmatched -= 1;
                bound -= usize::from(agent.session.is_some());
                if agent.session.is_none() {
                    agent.session = task_link(tool).map(|(_, session)| session);
                }
                row.subagent = Some(agent);
            }
        }
    }
    if unmatched == 0 {
        rows.truncate(start);
        return;
    }
    // An older call may already be outside the resident history page. Its
    // saved card is still accessible by paging up. Don't replay an orphaned
    // terminal update under a newer prompt. Keep live children, ambiguous
    // clocks and conflicting bindings visible rather than guessing a link.
    let last_prompt = history
        .iter()
        .rev()
        .find(|row| row.role == "user")
        .and_then(|row| row.timestamp_ms);
    let stale = suffix
        .iter()
        .filter_map(|row| old_terminal(row, last_prompt));
    // A few orphan checks are cheaper than building any index.
    let bulk = history.len() >= 16 && stale.clone().nth(3).is_some();
    let discard: Vec<_> = if bulk {
        // Only IDs that could be discarded enter this temporary index.
        // Include saved owners with conflicting or already-folded status.
        let mut absent: HashSet<_> = stale.collect();
        for child in history.iter().rev().filter_map(recorded) {
            absent.remove(child);
            if absent.is_empty() {
                break;
            }
        }
        suffix
            .iter()
            .map(|row| {
                !absent.is_empty()
                    && old_terminal(row, last_prompt).is_some_and(|id| absent.contains(id))
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut write = 0;
    for index in 0..suffix.len() {
        let row = &suffix[index];
        if row.subagent.is_none() {
            continue;
        }
        let orphan = if bulk {
            discard[index]
        } else {
            old_terminal(row, last_prompt)
                .is_some_and(|child| !history.iter().any(|owner| recorded(owner) == Some(child)))
        };
        if orphan {
            continue;
        }
        if write != index {
            suffix.swap(write, index);
        }
        write += 1;
    }
    rows.truncate(start + write);
}

fn progress_by_child(suffix: &[Message]) -> Option<HashMap<String, Vec<usize>>> {
    // An index doesn't shorten a scan for repeated generations of one child.
    let mut seen = [""; 4];
    let mut distinct = 0;
    for agent in suffix.iter().filter_map(|row| row.subagent.as_ref()) {
        let child = agent.child_thread_id.as_str();
        if !seen[..distinct].contains(&child) {
            seen[distinct] = child;
            distinct += 1;
            if distinct == seen.len() {
                break;
            }
        }
    }
    if distinct != seen.len() {
        return None;
    }

    let mut index: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, row) in suffix.iter().enumerate() {
        let Some(agent) = &row.subagent else {
            continue;
        };
        match index.get_mut(agent.child_thread_id.as_str()) {
            Some(positions) => positions.push(i),
            None => {
                index.insert(agent.child_thread_id.clone(), vec![i]);
            }
        }
    }
    Some(index)
}

fn recorded(row: &Message) -> Option<&str> {
    row.tool.as_ref().and_then(task_child)
}

fn old_terminal(row: &Message, last_prompt: Option<i64>) -> Option<&str> {
    let (started, prompt) = row.timestamp_ms.zip(last_prompt)?;
    let agent = row.subagent.as_ref()?;
    (started < prompt
        && (agent.iterations.is_some()
            || matches!(
                status(&agent.status),
                "completed" | "cancelled" | "failed" | "idle"
            )))
    .then_some(agent.child_thread_id.as_str())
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
    fn indexed_fold_keeps_reverse_order_and_full_session_bindings() {
        let mut rows: Vec<_> = (1..=64)
            .map(|n| {
                let mut row = task(n);
                row.tool.as_mut().unwrap().metadata["child_thread_id"] = json!(format!("child-{n}"));
                row
            })
            .collect();
        rows.extend((1..=64).rev().map(|n| {
            let mut row = progress(Some(n));
            row.subagent.as_mut().unwrap().child_thread_id = format!("child-{n}");
            row
        }));
        let mut repeated = progress(Some(30));
        let latest = repeated.subagent.as_mut().unwrap();
        latest.child_thread_id = "child-30".into();
        latest.status = "running".into();
        rows.push(repeated);
        let mut conflicting = progress(Some(999));
        conflicting.subagent.as_mut().unwrap().child_thread_id = "child-30".into();
        rows.push(conflicting);
        let mut untyped = progress(None);
        untyped.subagent.as_mut().unwrap().child_thread_id = "child-30".into();
        rows.push(untyped);

        fold_background(&mut rows);
        assert_eq!(rows.len(), 67);
        for (i, row) in rows[..64].iter().enumerate() {
            let n = i + 1;
            let agent = row.subagent.as_ref().unwrap();
            assert_eq!(agent.child_thread_id, format!("child-{n}"));
            assert_eq!(agent.session.as_ref().unwrap().session_id.as_u128(), n as u128);
            assert_eq!(row.timestamp_ms, Some(n as i64));
        }
        assert_eq!(rows[29].subagent.as_ref().unwrap().status, "running");
        assert_eq!(rows[64].subagent.as_ref().unwrap().status, "completed");
        assert_eq!(
            rows[65].subagent.as_ref().unwrap().session.as_ref().unwrap().session_id.as_u128(),
            999
        );
        assert!(rows[66].subagent.as_ref().unwrap().session.is_none());
    }

    #[test]
    fn many_orphans_preserve_live_ambiguous_and_conflicting_cards_in_order() {
        let overlay = |child: &str, clock, state: &str, iterations| {
            let mut row = progress(Some(2));
            row.timestamp_ms = clock;
            let agent = row.subagent.as_mut().unwrap();
            agent.child_thread_id = child.into();
            agent.status = state.into();
            agent.iterations = iterations;
            row
        };
        let mut other_role = task(3);
        other_role.role = "assistant".into();
        other_role.tool.as_mut().unwrap().metadata["child_thread_id"] = json!("other-role");
        let prompt = serde_json::from_value(json!({
            "role":"user", "text":"latest", "images":[], "streaming":false, "timestamp_ms":10
        }))
        .unwrap();
        let mut rows = vec![
            task(1),
            other_role,
            prompt,
            overlay("evicted", Some(1), "done", None),
            overlay("child", Some(2), "completed", Some(2)),
            overlay("still-running", Some(2), "running", None),
            overlay("old-with-iterations", Some(2), "unknown", Some(1)),
            overlay("evicted", Some(2), "failed", None),
            overlay("no-clock", None, "idle", None),
            overlay("same-clock", Some(10), "canceled", None),
            overlay("other-role", Some(1), "idle", None),
        ];
        let mut direct = rows.clone();
        fold_background(&mut direct);
        // The same historical owners and prompt, now on a longer page.
        let filler = std::iter::repeat_n(rows[1].clone(), 47).map(|mut row| {
            row.tool = None;
            row
        });
        rows.splice(3..3, filler);
        fold_background(&mut rows);
        rows.drain(3..50);
        assert_eq!(
            serde_json::to_vec(&rows).unwrap(),
            serde_json::to_vec(&direct).unwrap()
        );
        assert!(
            rows[0].subagent.is_none(),
            "never link a conflicting durable session"
        );
        assert!(rows[1].subagent.is_none(), "manual row role cannot bind");
        assert_eq!(rows[2].text, "latest");
        assert_eq!(
            rows[3..]
                .iter()
                .map(|r| r.subagent.as_ref().unwrap().child_thread_id.as_str())
                .collect::<Vec<_>>(),
            [
                "child",
                "still-running",
                "no-clock",
                "same-clock",
                "other-role"
            ],
        );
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
