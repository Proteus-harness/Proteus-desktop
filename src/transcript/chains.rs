//! Tool calls and their adjacent reasoning that the chat may fold into one row.

use std::ops::Range;

use super::{Entry, Role, subagent::ProgressRows};

impl Entry {
    /// A live child card and a task with a saved session occupy the same
    /// position in the chronology as an ordinary tool, not a turn boundary.
    pub(crate) fn is_call(&self) -> bool {
        self.role == Role::System && (self.tool.is_some() || self.subagent.is_some())
    }
}

fn can_join_run(entry: &Entry) -> bool {
    entry.is_call() || entry.role == Role::Reasoning
}

/// The fold belongs to the run, not to the transport state of its last
/// message. A new summary is a member from its very first delta.
pub fn tool_chain(entries: &[Entry], ix: usize) -> Option<Range<usize>> {
    match tool_group(entries, ix)? {
        ToolGroup::Folded(rows) => Some(rows),
        ToolGroup::Unfolded(_) => None,
    }
}

pub(crate) enum ToolGroup {
    Folded(Range<usize>),
    /// No call, or just one visible member: no extra disclosure.
    Unfolded(Range<usize>),
}

pub(crate) fn tool_group(entries: &[Entry], ix: usize) -> Option<ToolGroup> {
    tool_group_with(entries, ix, &mut ProgressRows::default())
}

pub(crate) fn tool_group_with(
    entries: &[Entry],
    ix: usize,
    progress: &mut ProgressRows,
) -> Option<ToolGroup> {
    let rows = tool_run(entries, ix)?;
    if rows.len() == 1 {
        return Some(ToolGroup::Unfolded(rows));
    }
    // Count logical members, not wire rows. A task and its overlay alone
    // need one direct link; a summary next to a call is a second member.
    let mut seen = false;
    let mut call = false;
    for entry in &entries[rows.clone()] {
        if progress.hides(entries, entry) {
            continue;
        }
        call |= entry.is_call();
        if seen && call {
            return Some(ToolGroup::Folded(rows));
        }
        seen = true;
    }
    Some(ToolGroup::Unfolded(rows))
}

/// Opening a chain is tied to its first call, even if an older page adds
/// reasoning before the call and the header moves to that earlier row.
pub(crate) fn tool_chain_key(entries: &[Entry], rows: &Range<usize>) -> u64 {
    entries[rows.clone()]
        .iter()
        .find(|entry| entry.is_call())
        .expect("a tool chain contains a call")
        .key
}

/// Rows whose look may change when row `ix` changes: the whole run of tool
/// rows around it, since a growing run can start folding.
pub fn affected_rows(entries: &[Entry], ix: usize) -> Range<usize> {
    // Binding a child can turn two apparent calls into a single row, or
    // expose a previously hidden alias. Invalidate the candidate span even
    // when there is no longer a header.
    let mut rows = tool_run(entries, ix).unwrap_or(ix..(ix + 1).min(entries.len()));
    if let Some(entry) = entries.get(ix) {
        if let Some(tool) = &entry.tool {
            if let Some(peer) = super::subagent::progress_row(entries, tool) {
                if peer < rows.start {
                    rows.start = tool_run(entries, peer).map_or(peer, |run| run.start);
                } else if peer >= rows.end {
                    rows.end = tool_run(entries, peer).map_or(peer + 1, |run| run.end);
                }
            }
        } else if let Some(agent) = &entry.subagent {
            // Several saved tool rows may refer to the same child. A new
            // binding can also expose a row which no longer matches this
            // overlay; its previously measured height was zero.
            let refers_to_child = |entry: &Entry| {
                entry.tool.as_deref().and_then(super::subagent::task_child)
                    == Some(agent.child_thread_id.as_str())
            };
            if let Some(first) = entries[..rows.start].iter().position(refers_to_child) {
                rows.start = tool_run(entries, first).map_or(first, |run| run.start);
            }
            if let Some(last) = entries[rows.end..].iter().rposition(refers_to_child) {
                let last = rows.end + last;
                rows.end = tool_run(entries, last).map_or(last + 1, |run| run.end);
            }
        }
    }
    rows
}

/// Candidate span, including reasoning that may join the run after an
/// adjacent history page is loaded.
pub(crate) fn tool_run(entries: &[Entry], ix: usize) -> Option<Range<usize>> {
    if !entries.get(ix).is_some_and(can_join_run) {
        return None;
    }
    let start = entries[..ix]
        .iter()
        .rposition(|entry| !can_join_run(entry))
        .map_or(0, |before| before + 1);
    let end = entries[ix..]
        .iter()
        .position(|entry| !can_join_run(entry))
        .map_or(entries.len(), |after| ix + after);
    Some(start..end)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use proteus_contracts::app_protocol::AppTranscriptTool;

    use super::*;

    fn entry(key: u64, tool: bool) -> Entry {
        let tool = tool.then(|| AppTranscriptTool {
            parent_call_id: None,
            terminal: None,
            call_id: format!("c{key}"),
            name: "read_file".into(),
            args: serde_json::Value::Null,
            effective_args: None,
            status: "done".into(),
            result: None,
            metadata: serde_json::Value::Null,
        });
        Entry {
            key,
            message_id: None,
            role: if tool.is_some() {
                Role::System
            } else {
                Role::Assistant
            },
            text: Arc::from(""),
            images: Vec::new(),
            tool: tool.map(Arc::new),
            subagent: None,
            turn_metrics: None,
            streaming: false,
            time: None,
        }
    }

    #[test]
    fn folds_pairs_and_keeps_answers_as_boundaries() {
        let rows = [
            entry(0, false),
            entry(1, true),
            entry(2, true),
            entry(3, false),
            entry(4, true),
            entry(5, true),
            entry(6, true),
        ];
        assert_eq!(tool_chain(&rows, 0), None);
        assert_eq!(tool_chain(&rows, 1), Some(1..3));
        assert_eq!(tool_chain(&rows, 5), Some(4..7));
        assert_eq!(affected_rows(&rows, 6), 4..7);
        assert_eq!(affected_rows(&rows, 3), 3..4);
    }

    #[test]
    fn tool_chain_keeps_the_same_members_before_and_after_summary_completion() {
        let mut rows: Vec<_> = (0..8).map(|key| entry(key, false)).collect();
        for ix in [0, 2, 3, 5, 7] {
            rows[ix].role = Role::Reasoning;
        }
        rows[1] = entry(1, true);
        rows[4] = entry(4, true);
        rows[5].streaming = true;
        assert_eq!(tool_chain(&rows, 0), Some(0..6));
        assert_eq!(tool_chain(&rows, 2), Some(0..6));
        assert_eq!(tool_chain(&rows, 5), Some(0..6));
        assert_eq!(affected_rows(&rows, 5), 0..6);
        assert_eq!(tool_run(&rows, 0), Some(0..6));
        rows[5].streaming = false;
        assert_eq!(tool_chain(&rows, 0), Some(0..6));
        assert_eq!(affected_rows(&rows, 5), 0..6);
        assert_eq!(tool_chain(&rows, 6), None);
        assert_eq!(tool_chain(&rows, 7), None);
        assert_eq!(tool_chain_key(&rows, &(0..6)), 1);
        let clipped = &rows[1..];
        let clipped_chain = tool_chain(clipped, 0).unwrap();
        assert_eq!(tool_chain_key(clipped, &clipped_chain), 1);
    }

    #[test]
    fn negative_scope_keeps_only_the_rows_without_a_folded_header() {
        let mut rows = [
            entry(0, false),
            entry(1, false),
            entry(2, false),
            entry(3, false),
        ];
        for row in &mut rows {
            row.role = Role::Reasoning;
        }
        assert!(matches!(tool_group(&rows, 2), Some(ToolGroup::Unfolded(rows)) if rows == (0..4)));

        rows[1] = entry(1, true);
        rows[2].streaming = true;
        assert!(matches!(tool_group(&rows, 0), Some(ToolGroup::Folded(rows)) if rows == (0..4)));
        assert!(matches!(tool_group(&rows, 3), Some(ToolGroup::Folded(rows)) if rows == (0..4)));
    }

    #[test]
    fn a_single_call_owns_the_streaming_tail_from_the_first_delta() {
        let mut rows = [entry(0, true), entry(1, false), entry(2, false)];
        rows[1].role = Role::Reasoning;
        rows[1].streaming = true;
        assert_eq!(tool_chain(&rows[..1], 0), None);
        assert_eq!(tool_chain(&rows, 0), Some(0..2));
        assert_eq!(tool_chain(&rows, 1), Some(0..2));
        rows[1].streaming = false;
        assert_eq!(tool_chain(&rows, 0), Some(0..2));
        assert_eq!(affected_rows(&rows, 1), 0..2);
        assert_eq!(tool_chain(&rows, 2), None);

        rows.swap(0, 1);
        assert_eq!(tool_chain(&rows, 0), Some(0..2));
        assert_eq!(tool_chain_key(&rows, &(0..2)), rows[1].key);
    }

    #[test]
    fn binding_and_finishing_a_terminal_keep_the_same_fold() {
        let mut rows: Vec<_> = (0..5).map(|key| entry(key, true)).collect();
        Arc::make_mut(rows[2].tool.as_mut().unwrap()).status = "running".into();
        assert_eq!(tool_chain(&rows, 2), Some(0..5));
        Arc::make_mut(rows[2].tool.as_mut().unwrap()).terminal =
            Some(proteus_contracts::contracts::ToolTerminalRef {
                id: uuid::Uuid::from_u128(19),
                title: "running command".into(),
                tty: true,
            });
        for status in ["running", "waiting_approval", "approved", "failed"] {
            Arc::make_mut(rows[2].tool.as_mut().unwrap()).status = status.into();
            for i in 0..5 {
                let span = tool_chain(&rows, i).unwrap();
                assert_eq!(span, 0..5);
                assert_eq!(tool_chain_key(&rows, &span), rows[0].key);
            }
        }
        Arc::make_mut(rows[2].tool.as_mut().unwrap()).status = "done".into();
        assert_eq!(tool_chain(&rows, 2), Some(0..5));
        assert_eq!(affected_rows(&rows, 2), 0..5);
    }

    #[test]
    fn binding_a_child_and_its_progress_keeps_one_chain() {
        let mut rows = vec![
            entry(0, true),
            entry(1, true),
            entry(2, true),
            entry(3, true),
            entry(4, true),
        ];
        assert_eq!(tool_chain(&rows, 2), Some(0..5));
        Arc::make_mut(rows[2].tool.as_mut().unwrap()).metadata =
            serde_json::json!({"tool":"task","child_thread_id":"exact-child"});
        assert_eq!(tool_chain(&rows, 2), Some(0..5));
        assert_eq!(tool_chain(&rows, 0), Some(0..5));
        assert_eq!(affected_rows(&rows, 2), 0..5);
        let bound = proteus_contracts::app_protocol::AppSubagentSession {
            session_id: uuid::Uuid::from_u128(5),
            session_dir: "/saved/child".into(),
        };
        Arc::make_mut(rows[2].tool.as_mut().unwrap()).metadata["subagent_session"] =
            serde_json::to_value(&bound).unwrap();
        let mut progress = entry(5, false);
        progress.role = Role::System;
        progress.subagent = Some(Arc::new(
            proteus_contracts::app_protocol::AppTranscriptSubagent {
                child_thread_id: "exact-child".into(),
                session: Some(bound),
                role: "explorer".into(),
                description: None,
                status: "running".into(),
                iterations: None,
                tools: Vec::new(),
            },
        ));
        rows.push(progress);
        assert_eq!(
            super::super::subagent::progress_row(&rows, rows[2].tool.as_ref().unwrap()),
            Some(5)
        );
        assert_eq!(affected_rows(&rows, 2), 0..6);
        assert_eq!(affected_rows(&rows, 5), 0..6);
        assert_eq!(tool_chain(&rows, 5), Some(0..6));
        let mut later = rows[2].clone();
        later.key = 6;
        Arc::make_mut(later.tool.as_mut().unwrap()).call_id = "later-call".into();
        rows.push(later);
        rows.push(entry(7, false));
        assert_eq!(affected_rows(&rows, 5), 0..7, "aliases on both sides");
        assert_eq!(tool_chain(&rows[5..], 0), None, "a single logical child");
        Arc::make_mut(rows[5].subagent.as_mut().unwrap())
            .session
            .as_mut()
            .unwrap()
            .session_dir = "/conflict".into();
        assert_eq!(
            super::super::subagent::progress_row(&rows, rows[2].tool.as_ref().unwrap()),
            None
        );
        assert_eq!(
            affected_rows(&rows, 5),
            0..7,
            "reveal both formerly hidden rows"
        );
        assert_eq!(
            tool_chain(&rows[5..], 0),
            Some(0..2),
            "conflicting sessions remain distinct"
        );
        assert_eq!(tool_chain_key(&rows, &(5..7)), 5);
        rows[5].subagent = None;
        assert_eq!(tool_chain(&rows, 6), None, "a system notice ends a chain");
    }
    /// The preparation walk asks once per group, not once per tool member.
    fn preparation_groups(rows: &[Entry], compact: bool) -> Vec<Range<usize>> {
        let mut groups = Vec::new();
        let mut row = 0;
        while row < rows.len() {
            let group = compact
                .then(|| tool_chain(rows, row))
                .flatten()
                .unwrap_or(row..row + 1);
            row = group.end;
            groups.push(group);
        }
        groups
    }

    #[test]
    fn forward_groups_keep_single_calls_and_separators_independent() {
        let rows: Vec<_> = [false, true, true, false, true, true, true, false, true]
            .into_iter()
            .enumerate()
            .map(|(key, tool)| entry(key as u64, tool))
            .collect();
        assert_eq!(
            preparation_groups(&rows, true),
            vec![0..1, 1..3, 3..4, 4..7, 7..8, 8..9]
        );
        assert_eq!(
            preparation_groups(&rows, false),
            (0..rows.len()).map(|row| row..row + 1).collect::<Vec<_>>()
        );
        assert!(preparation_groups(&[], true).is_empty());
    }

    #[test]
    fn forward_groups_visit_a_long_chain_once_and_recompute_after_growth() {
        let mut rows = vec![entry(0, true), entry(1, false)];
        rows[1].role = Role::Reasoning;
        rows[1].streaming = true;
        assert_eq!(preparation_groups(&rows, true), vec![0..2]);
        rows.push(entry(2, true));
        assert_eq!(preparation_groups(&rows, true), vec![0..3]);
        rows.extend((3..4096).map(|key| entry(key, true)));
        assert_eq!(preparation_groups(&rows, true), vec![0..4096]);
        rows[2048] = entry(2048, false);
        assert_eq!(
            preparation_groups(&rows, true),
            vec![0..2048, 2048..2049, 2049..4096]
        );
    }
}
