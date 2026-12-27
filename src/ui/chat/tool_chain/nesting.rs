use crate::tool_display::CODE_MODE;
use crate::transcript::{Entry, Role};
use crate::ui::prefs;
use gpui_kit::*;
use std::{collections::HashSet, ops::ControlFlow};

const MAX_DEPTH: usize = 4;
const MAX_LOOKBACK: usize = 512;

/// Scoped to one immutable display slice. Several children of the same
/// code-mode command can otherwise repeat the same 512-row lookbehind.
#[derive(Default)]
pub(in crate::ui::chat) struct ParentRows {
    probes: [Option<Probe>; MAX_DEPTH],
    #[cfg(test)]
    rows_examined: usize,
}

#[derive(Clone, Copy)]
struct Probe {
    upper: usize,
    stop: Stop,
}

#[derive(Clone, Copy)]
enum Stop {
    Parent(usize),
    User(usize),
    Floor(usize),
}

impl Stop {
    fn reusable(self, floor: usize, upper: usize) -> bool {
        match self {
            Self::Parent(row) => floor <= row && row < upper,
            Self::User(row) => row < upper,
            Self::Floor(row) => floor >= row,
        }
    }

    fn parent(self) -> Option<usize> {
        match self {
            Self::Parent(row) => Some(row),
            _ => None,
        }
    }
}

fn parent_id(entry: &Entry) -> Option<&str> {
    entry.tool.as_deref()?.parent_call_id.as_deref()
}

impl ParentRows {
    fn scan_row(&mut self, row: usize, entry: &Entry, id: &str) -> Option<Stop> {
        #[cfg(test)]
        {
            self.rows_examined += 1;
        }
        if entry.role == Role::User {
            Some(Stop::User(row))
        } else if entry.tool.as_deref().is_some_and(|tool| tool.call_id == id) {
            Some(Stop::Parent(row))
        } else {
            None
        }
    }

    fn parent(
        &mut self,
        entries: &[Entry],
        current: usize,
        floor: usize,
        depth: usize,
        id: &str,
    ) -> Option<usize> {
        if current == floor {
            return None;
        }
        // The usual single inner call immediately follows its parent. Don't
        // pay the memo lookup (or fill it) when one ordinary comparison wins.
        let prior = current - 1;
        if let Some(stop) = self.scan_row(prior, &entries[prior], id) {
            return stop.parent();
        }
        let known = self.probes[depth].filter(|probe| {
            probe.stop.reusable(floor, current) && parent_id(&entries[probe.upper]) == Some(id)
        });
        // After the immediate neighbor, only newly visible intervening rows
        // can introduce a nearer duplicate id or a newer user boundary.
        let start = known.map_or(floor, |probe| floor.max(probe.upper));
        for row in (start..prior).rev() {
            if let Some(stop) = self.scan_row(row, &entries[row], id) {
                self.probes[depth] = Some(Probe {
                    upper: current,
                    stop,
                });
                return stop.parent();
            }
        }
        let stop = known.map_or(Stop::Floor(floor), |probe| probe.stop);
        // A reverse visit within the known interval does not invalidate the
        // rest of that interval; keep its upper witness for a later reversal.
        if known.is_none_or(|probe| current >= probe.upper) {
            self.probes[depth] = Some(Probe {
                upper: current,
                stop,
            });
        }
        stop.parent()
    }

    fn walk(
        &mut self,
        entries: &[Entry],
        index: usize,
        mut visit: impl FnMut(&Entry) -> ControlFlow<()>,
    ) -> ControlFlow<(), usize> {
        let floor = index.saturating_sub(MAX_LOOKBACK);
        let mut current = index;
        let mut depth = 0;
        while depth < MAX_DEPTH {
            let Some(id) = parent_id(&entries[current]) else {
                break;
            };
            let parent = self.parent(entries, current, floor, depth, id);
            depth += 1;
            let Some(row) = parent else {
                break;
            };
            visit(&entries[row])?;
            current = row;
        }
        ControlFlow::Continue(depth)
    }

    /// The visible row's indentation comes from the same parent walk as disclosure.
    pub(in crate::ui::chat) fn depth(
        &mut self,
        entries: &[Entry],
        row: usize,
        expanded: &HashSet<u64>,
    ) -> Option<usize> {
        let depth = self.walk(entries, row, |parent| {
            if parent
                .tool
                .as_ref()
                .is_some_and(|tool| tool.name == CODE_MODE)
                && !expanded.contains(&parent.key)
            {
                // No indentation to compute under a closed code-mode call.
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        match depth {
            ControlFlow::Continue(depth) => Some(depth),
            ControlFlow::Break(()) => None,
        }
    }
}

/// A page without the parent still shows the child. Only the bounded region
/// in which a child can find this parent needs remeasurement on a toggle.
pub(in crate::ui::chat) fn disclosure_rows(
    entries: &[Entry],
    row: usize,
) -> std::ops::Range<usize> {
    if !entries[row]
        .tool
        .as_ref()
        .is_some_and(|tool| tool.name == CODE_MODE)
    {
        return row..row + 1;
    }
    let end = entries.len().min(row + MAX_LOOKBACK + 1);
    let end = (row + 1..end)
        .find(|&ix| entries[ix].role == Role::User)
        .unwrap_or(end);
    row..end
}

/// Keep chronological order and use indentation alone for nesting.
pub(in crate::ui::chat) fn indent(depth: usize, body: AnyElement) -> AnyElement {
    if depth == 0 {
        return body;
    }
    div()
        .w_full()
        .min_w_0()
        .pl(prefs::scaled(12. * depth as f32))
        .child(body)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::Transcript;
    use proteus_contracts::domain::{Event, ToolCall};

    #[::core::prelude::v1::test]
    fn nesting_follows_explicit_ids_across_interleaved_calls_and_partial_pages() {
        let mut transcript = Transcript::default();
        let thread = uuid::Uuid::nil();
        for (id, parent) in [
            ("code_mode", None),
            ("parallel", None),
            ("child", Some("code_mode")),
            ("sibling", Some("parallel")),
            ("grandchild", Some("child")),
        ] {
            transcript.apply_runtime_owned(
                thread,
                Event::ToolCallRequested {
                    call: ToolCall::new(id, id, serde_json::json!({})),
                    parent_call_id: parent.map(str::to_owned),
                },
            );
        }
        let rows = transcript.entries();
        let parents = |rows: &[Entry], index| {
            let mut keys = Vec::new();
            let depth = ParentRows::default().walk(rows, index, |parent| {
                keys.push(parent.key);
                ControlFlow::Continue(())
            });
            let ControlFlow::Continue(depth) = depth else {
                unreachable!("the inspection never short-circuits");
            };
            (depth, keys)
        };
        assert_eq!(parents(rows, 1), (0, vec![]));
        assert_eq!(parents(rows, 2), (1, vec![rows[0].key]));
        assert_eq!(parents(rows, 3), (1, vec![rows[1].key]));
        assert_eq!(parents(rows, 4), (2, vec![rows[2].key, rows[0].key]));
        assert_eq!(parents(&rows[1..], 1), (1, vec![]));
        assert_eq!(disclosure_rows(rows, 0), 0..5);
    }

    fn tool_entry(key: u64, call: &str, parent: Option<&str>) -> Entry {
        Entry {
            key,
            message_id: None,
            role: Role::System,
            text: "".into(),
            images: Vec::new(),
            tool: Some(std::sync::Arc::new(
                proteus_contracts::app_protocol::AppTranscriptTool {
                    parent_call_id: parent.map(str::to_owned),
                    terminal: None,
                    call_id: call.to_owned(),
                    name: CODE_MODE.to_owned(),
                    args: serde_json::Value::Null,
                    effective_args: None,
                    status: "done".into(),
                    result: None,
                    metadata: serde_json::Value::Null,
                },
            )),
            subagent: None,
            turn_metrics: None,
            streaming: false,
            time: None,
        }
    }

    fn original_parents(entries: &[Entry], mut current: usize) -> (usize, Vec<u64>) {
        let floor = current.saturating_sub(MAX_LOOKBACK);
        let mut found = Vec::new();
        let mut depth = 0;
        while depth < MAX_DEPTH {
            let Some(id) = parent_id(&entries[current]) else {
                break;
            };
            depth += 1;
            let Some(parent) = (floor..current)
                .rev()
                .take_while(|&row| entries[row].role != Role::User)
                .find(|&row| {
                    entries[row]
                        .tool
                        .as_deref()
                        .is_some_and(|tool| tool.call_id == id)
                })
            else {
                break;
            };
            found.push(entries[parent].key);
            current = parent;
        }
        (depth, found)
    }

    #[::core::prelude::v1::test]
    fn a_pass_reuses_one_interval_across_hundreds_of_code_mode_siblings() {
        let mut rows = vec![tool_entry(0, "parent", None)];
        rows.extend((1..=514).map(|key| tool_entry(key, "child", Some("parent"))));
        let mut parents = ParentRows::default();
        let closed = HashSet::new();
        for ordinal in 1..=480 {
            assert_eq!(parents.depth(&rows, ordinal, &closed), None);
        }
        assert_eq!(parents.rows_examined, 481);
        let before = parents.rows_examined;
        for ordinal in (1..=480).rev() {
            assert_eq!(parents.depth(&rows, ordinal, &closed), None);
        }
        assert_eq!(parents.rows_examined - before, 480);
        assert_eq!(parents.depth(&rows, 512, &closed), None);
        assert_eq!(parents.depth(&rows, 513, &closed), Some(1));
        // Rebinding or paging is a new pass; the former parent is absent.
        assert_eq!(
            ParentRows::default().depth(&rows[1..], 40, &closed),
            Some(1)
        );
    }

    #[::core::prelude::v1::test]
    fn retained_parent_witnesses_match_original_walks_under_arbitrary_row_order() {
        let mut random = 0x4b17fd49cb21e321_u64;
        let mut next = |limit| {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            (random >> 33) as usize % limit
        };
        for case in 0..24 {
            let mut rows: Vec<_> = (0..620)
                .map(|i| {
                    let name = format!("call-{}", next(20));
                    let parent = format!("call-{}", (i / 30 + case) % 23);
                    let mut entry = tool_entry(i, &name, (next(4) != 0).then_some(&parent));
                    match next(30) {
                        0 => entry.role = Role::User,
                        1 | 2 => {
                            entry.role = Role::Reasoning;
                            entry.tool = None;
                        }
                        _ => {}
                    }
                    entry
                })
                .collect();
            // Same exact id with and without a user boundary among siblings.
            rows[210] = tool_entry(210, "same", None);
            rows[215] = tool_entry(215, "same", None);
            rows[216] = tool_entry(216, "one", Some("same"));
            rows[217] = tool_entry(217, "other", Some("same"));
            rows[217].role = Role::User;
            rows[218] = tool_entry(218, "after", Some("same"));
            let mut parents = ParentRows::default();
            let mut admission = ParentRows::default();
            let expanded: HashSet<_> = (0..620).filter(|row| row % 11 != 0).collect();
            let order = (0..rows.len())
                .chain((0..rows.len()).rev())
                .chain([213, 216, 218, 215, 212, 218])
                .chain((0..1330).map(|_| next(rows.len())));
            for row in order {
                let (depth, expected) = original_parents(&rows, row);
                let mut actual = Vec::new();
                let depth_result = parents.walk(&rows, row, |entry| {
                    actual.push(entry.key);
                    ControlFlow::Continue(())
                });
                assert_eq!(depth_result, ControlFlow::Continue(depth));
                assert_eq!(actual, expected);
                let shown = expected.iter().all(|key| expanded.contains(key));
                assert_eq!(
                    admission.depth(&rows, row, &expanded),
                    shown.then_some(depth)
                );
            }
        }
    }
}
