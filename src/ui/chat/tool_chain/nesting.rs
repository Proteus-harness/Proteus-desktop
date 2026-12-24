use gpui_kit::*;
use std::ops::ControlFlow;

use super::super::Chat;
use crate::tool_display::CODE_MODE;
use crate::transcript::{Entry, Role};
use crate::ui::prefs;

const MAX_DEPTH: usize = 4;
const MAX_LOOKBACK: usize = 512;

fn walk_parents(
    entries: &[Entry],
    index: usize,
    mut visit: impl FnMut(&Entry) -> ControlFlow<()>,
) -> ControlFlow<(), usize> {
    let floor = index.saturating_sub(MAX_LOOKBACK);
    let mut current = index;
    let mut depth = 0;
    while depth < MAX_DEPTH {
        let Some(parent) = entries[current]
            .tool
            .as_ref()
            .and_then(|tool| tool.parent_call_id.as_deref())
        else {
            break;
        };
        depth += 1;
        let Some((row, _)) = (floor..current)
            .rev()
            .take_while(|&row| entries[row].role != Role::User)
            .filter_map(|row| entries[row].tool.as_deref().map(|tool| (row, tool)))
            .find(|(_, tool)| tool.call_id == parent)
        else {
            break;
        };
        visit(&entries[row])?;
        current = row;
    }
    ControlFlow::Continue(depth)
}

impl Chat {
    pub(in crate::ui::chat) fn nested_tool_hidden(&self, entries: &[Entry], row: usize) -> bool {
        self.nested_tool_depth(entries, row).is_none()
    }

    /// The visible row's indentation comes from the same parent walk as disclosure.
    pub(in crate::ui::chat) fn nested_tool_depth(
        &self,
        entries: &[Entry],
        row: usize,
    ) -> Option<usize> {
        let depth = walk_parents(entries, row, |parent| {
            if parent
                .tool
                .as_ref()
                .is_some_and(|tool| tool.name == CODE_MODE)
                && !self.expanded.contains(&parent.key)
            {
                // A hidden row has no indentation to compute. In particular
                // don't walk distant grandparents for every collapsed member.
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
            let depth = walk_parents(rows, index, |parent| {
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
}
