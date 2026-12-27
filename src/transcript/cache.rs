//! Payload accounting and list edits for moving between overlapping windows.
use super::{Change, Entry, Transcript};
use proteus_contracts::app_protocol::{
    AppTranscriptMessage, AppTranscriptSubagent, AppTranscriptTool, AppTurnMetrics,
};
use proteus_contracts::domain::ImageRef;
use serde_json::Value;

// Keep the historical inline charge even when windows share frozen payloads.
const ENTRY_BYTES: usize = std::mem::size_of::<Entry<AppTranscriptTool, AppTranscriptSubagent>>();

impl Entry {
    /// Reject a resident row whose mandatory bytes already exhaust the
    /// budget, without walking its recursive tool arguments or metadata.
    pub(crate) fn remaining_after(&self, budget: usize) -> Option<usize> {
        if minimum_row_bytes(self.text.len(), self.tool.as_deref()) >= budget {
            return None;
        }
        self.budget_after(budget).filter(|&left| left != 0)
    }

    /// Accept an exact fit too, for page trimming and admission.
    pub(crate) fn budget_after(&self, budget: usize) -> Option<usize> {
        remaining_row_bytes(
            budget,
            self.text.len(),
            &self.images,
            self.tool.as_deref(),
            self.subagent.as_deref(),
            self.turn_metrics.as_deref(),
        )
    }

    pub fn retained_bytes(&self) -> usize {
        retained_bytes(
            self.text.len(),
            &self.images,
            self.tool.as_deref(),
            self.subagent.as_deref(),
            self.turn_metrics.as_deref(),
        )
    }
}

pub(crate) fn incoming_budget_after(row: &AppTranscriptMessage, budget: usize) -> Option<usize> {
    remaining_row_bytes(
        budget,
        row.text.len(),
        &row.images,
        row.tool.as_ref(),
        row.subagent.as_ref(),
        row.turn_metrics.as_deref(),
    )
}

pub(crate) fn incoming_bytes(row: &AppTranscriptMessage) -> usize {
    retained_bytes(
        row.text.len(),
        &row.images,
        row.tool.as_ref(),
        row.subagent.as_ref(),
        row.turn_metrics.as_deref(),
    )
}

impl Transcript {
    pub(crate) fn remaining_bytes(&self, budget: usize) -> usize {
        self.entries
            .iter()
            .try_fold(budget, |left, row| row.remaining_after(left))
            .unwrap_or(0)
    }

    /// Keep the newest adjacent rows. An oversized older result must not
    /// evict a usable suffix or force us to allocate the rejected entries.
    pub(crate) fn prepend_within_budget(
        &mut self,
        mut messages: Vec<AppTranscriptMessage>,
        room: usize,
        budget: usize,
    ) -> Option<(Change, usize)> {
        let mut left = self.remaining_bytes(budget);
        let mut start = messages.len();
        for row in messages.iter().rev().take(room) {
            if near_budget_and_too_large(left, row.text.len(), row.tool.as_ref()) {
                break;
            }
            let Some(rest) = incoming_budget_after(row, left) else {
                break;
            };
            left = rest;
            start -= 1;
        }
        if start != 0 {
            self.reserve_keys(start);
            messages.drain(..start);
        }
        let inserted = messages.len();
        (inserted > 0).then(|| (self.prepend(messages), inserted))
    }
}

#[inline]
fn near_budget_and_too_large(
    budget: usize,
    text_len: usize,
    tool: Option<&AppTranscriptTool>,
) -> bool {
    // Limit the extra admission work to the nearly full window. This is
    // only a fast rejection hint, not an additional storage limit.
    budget <= 64 * 1024 && minimum_row_bytes(text_len, tool) > budget
}

fn minimum_row_bytes(text_len: usize, tool: Option<&AppTranscriptTool>) -> usize {
    let tool = tool.map_or(0, |tool| {
        // The exact charge includes a Value for each immediate child.
        // Count their inline storage but do not inspect their content.
        let shallow = match &tool.args {
            Value::Array(items) => std::mem::size_of_val(items.as_slice()),
            Value::Object(items) => items.len() * std::mem::size_of::<Value>(),
            Value::String(text) => text.len(),
            _ => 0,
        };
        tool.result.as_ref().map_or(0, String::len) + shallow
    });
    ENTRY_BYTES + text_len + tool
}

fn retained_bytes(
    text_len: usize,
    images: &[ImageRef],
    tool: Option<&AppTranscriptTool>,
    subagent: Option<&AppTranscriptSubagent>,
    turn_metrics: Option<&AppTurnMetrics>,
) -> usize {
    ENTRY_BYTES
        + text_len
        + images
            .iter()
            .map(|image| {
                image.id.len()
                    + image.name.len()
                    + image.mime_type.len()
                    + image.path.as_os_str().len()
            })
            .sum::<usize>()
        + tool.map_or(0, tool_bytes)
        + subagent.map_or(0, |agent| {
            subagent_scalar_bytes(agent) + agent.tools.iter().map(tool_bytes).sum::<usize>()
        })
        + turn_metrics.map_or(0, |metrics| {
            std::mem::size_of_val(metrics)
                + std::mem::size_of_val(metrics.models.as_slice())
                + metrics
                    .models
                    .iter()
                    .map(|model| model.provider.len() + model.model.len())
                    .sum::<usize>()
        })
}

fn subagent_scalar_bytes(agent: &AppTranscriptSubagent) -> usize {
    agent.child_thread_id.len()
        + agent
            .session
            .as_ref()
            .map_or(0, |session| session.session_dir.as_os_str().len())
        + agent.role.len()
        + agent.description.as_ref().map_or(0, String::len)
        + agent.status.len()
}

fn remaining_row_bytes(
    budget: usize,
    text_len: usize,
    images: &[ImageRef],
    tool: Option<&AppTranscriptTool>,
    subagent: Option<&AppTranscriptSubagent>,
    turn_metrics: Option<&AppTurnMetrics>,
) -> Option<usize> {
    let mut left =
        budget.checked_sub(retained_bytes(text_len, images, None, None, turn_metrics))?;
    if let Some(tool) = tool {
        left = remaining_tool_bytes(left, tool)?;
    }
    if let Some(agent) = subagent {
        left = left.checked_sub(subagent_scalar_bytes(agent))?;
        // Child progress can carry many settled tools. Do not measure a
        // later tool's arguments after the row has already exceeded the budget.
        left = agent.tools.iter().try_fold(left, remaining_tool_bytes)?;
    }
    Some(left)
}

fn remaining_tool_bytes(mut left: usize, tool: &AppTranscriptTool) -> Option<usize> {
    left = left.checked_sub(tool_scalar_bytes(tool))?;
    for value in tool_values(tool) {
        charge_value(value, &mut |bytes| {
            left = left.checked_sub(bytes)?;
            Some(())
        })?;
    }
    Some(left)
}

fn tool_scalar_bytes(tool: &AppTranscriptTool) -> usize {
    std::mem::size_of_val(tool)
        + tool.call_id.len()
        + tool.name.len()
        + tool.status.len()
        + tool.result.as_ref().map_or(0, String::len)
}

fn tool_values(tool: &AppTranscriptTool) -> impl Iterator<Item = &Value> {
    std::iter::once(&tool.args)
        .chain(tool.effective_args.as_ref())
        .chain(std::iter::once(&tool.metadata))
}

fn tool_bytes(tool: &AppTranscriptTool) -> usize {
    let mut bytes = tool_scalar_bytes(tool);
    for value in tool_values(tool) {
        let _ = charge_value(value, &mut |part| {
            bytes += part;
            Some(())
        });
    }
    bytes
}

/// Exact accounting and bounded admission use the same byte charges.
fn charge_value(value: &Value, charge: &mut impl FnMut(usize) -> Option<()>) -> Option<()> {
    charge(std::mem::size_of_val(value))?;
    match value {
        Value::String(text) => charge(text.len())?,
        Value::Array(items) => {
            for item in items {
                charge_value(item, charge)?;
            }
        }
        Value::Object(items) => {
            for (key, value) in items {
                charge(key.len())?;
                charge_value(value, charge)?;
            }
        }
        _ => {}
    }
    Some(())
}

/// Keep the first matching old row and its first occurrence in the new view.
fn first_overlap(old: &[Entry], new: &[Entry]) -> Option<(usize, usize)> {
    let first = old.first()?;
    if new.is_empty() {
        return None;
    }
    let position = |row: &Entry| new.iter().position(|next| next.key == row.key);
    if let Some(b) = position(first) {
        return Some((0, b));
    }

    // Nearby overlap is usually cheaper to probe directly. Only switch to
    // binary lookup once there is more work and key order has been verified.
    const DIRECT_CHECKS: usize = 1024;
    const MIN_ORDERED_ROWS: usize = 16;
    let rest = &old[1..];
    let direct = if new.len() >= MIN_ORDERED_ROWS {
        // The failed first probe already scanned the whole new window.
        // Do not force several more full scans when one exhausted the budget.
        (DIRECT_CHECKS.saturating_sub(new.len()) / new.len()).min(rest.len())
    } else {
        rest.len()
    };
    let (prefix, tail) = rest.split_at(direct);
    if let Some(hit) = prefix
        .iter()
        .enumerate()
        .find_map(|(a, row)| position(row).map(|b| (a + 1, b)))
    {
        return Some(hit);
    }
    if tail.is_empty() {
        return None;
    }

    let offset = direct + 1;
    let ordered = new.is_sorted_by_key(|row| row.key);
    // Row keys are usually nearby even when their display order is not.
    // A fixed bitset excludes absent keys cheaply; collisions still go
    // through the exact first-occurrence scan.
    const WORDS: usize = 8;
    let mut possible = [0_u64; WORDS];
    let bucket = |key: u64| ((key / 64) as usize % WORDS, 1_u64 << (key % 64));
    let (lowest, highest) = if ordered {
        (new[0].key, new[new.len() - 1].key)
    } else {
        // Prepended history and late reasoning can leave keys out of order.
        // Ignore old rows that cannot occur in this window, even then.
        new.iter().fold((u64::MAX, 0), |(low, high), row| {
            let (word, bit) = bucket(row.key);
            possible[word] |= bit;
            (low.min(row.key), high.max(row.key))
        })
    };
    // A full bitset or colliding distant keys can otherwise fall back to a
    // full linear scan for every old row. Keep the nearby path allocation-free.
    const MAX_BUCKET_PROBES: usize = 8;
    let mut unordered_probes = 0;
    let mut first_positions = None;
    tail.iter().enumerate().find_map(|(a, row)| {
        if !(lowest..=highest).contains(&row.key) {
            return None;
        }
        let b = if ordered {
            // A binary-search hit alone need not be the first duplicate.
            let b = new.partition_point(|next| next.key < row.key);
            (new[b].key == row.key).then_some(b)
        } else {
            let (word, bit) = bucket(row.key);
            if possible[word] & bit == 0 {
                return None;
            }
            if first_positions.is_some()
                || (unordered_probes >= MAX_BUCKET_PROBES && tail.len() - a > MAX_BUCKET_PROBES)
            {
                first_positions
                    .get_or_insert_with(|| {
                        let mut positions = std::collections::HashMap::with_capacity(new.len());
                        for (index, next) in new.iter().enumerate() {
                            positions.entry(next.key).or_insert(index);
                        }
                        positions
                    })
                    .get(&row.key)
                    .copied()
            } else {
                unordered_probes += 1;
                position(row)
            }
        }?;
        Some((a + offset, b))
    })
}

/// Keep the common rows measured, so GPUI's logical anchor survives eviction.
pub fn window_changes(old: &[Entry], new: &[Entry]) -> Vec<Change> {
    window_changes_after_prefix(old, new, 0, Vec::new())
}

/// Prefix rows have equal keys at the same positions; only their recorded
/// footer updates need to be applied after any splices.
pub(super) fn window_changes_after_prefix(
    old: &[Entry],
    new: &[Entry],
    prefix: usize,
    mut changes: Vec<Change>,
) -> Vec<Change> {
    let overlap = (prefix != 0)
        .then_some((0, 0))
        .or_else(|| first_overlap(old, new));
    let Some((a, b)) = overlap else {
        return vec![Change::Spliced {
            start: 0,
            removed: old.len(),
            inserted: new.len(),
        }];
    };
    // A provisional user row can gain its server ID between the shared
    // history and the assistant reply. Keep the reply anchored as well.
    let (remaining, suffix) =
        crate::order::shared_ends_by(&old[a + prefix..], &new[b + prefix..], |a, b| {
            a.key == b.key
        });
    let common = prefix + remaining;
    let old_end = old.len() - suffix;
    let new_end = new.len() - suffix;
    let footer_updates = changes.len();
    if old_end > a + common {
        changes.push(Change::Spliced {
            start: a + common,
            removed: old_end - a - common,
            inserted: 0,
        });
    }
    if a > 0 || b > 0 {
        changes.push(Change::Spliced {
            start: 0,
            removed: a,
            inserted: b,
        });
    }
    if new_end > b + common {
        changes.push(Change::Spliced {
            start: b + common,
            removed: 0,
            inserted: new_end - b - common,
        });
    }
    // All splices precede row updates, in the replacement window's coordinates.
    changes.rotate_left(footer_updates);
    for (from, to, count) in [
        (a + prefix, b + prefix, remaining),
        (old_end, new_end, suffix),
    ] {
        for i in 0..count {
            if !super::same_row(&old[from + i], &new[to + i]) {
                changes.push(Change::Updated(to + i));
            }
        }
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::Role;

    fn rows(keys: impl IntoIterator<Item = u64>) -> Vec<Entry> {
        keys.into_iter()
            .map(|key| Entry {
                key,
                message_id: None,
                role: Role::Assistant,
                text: "".into(),
                images: Vec::new(),
                tool: None,
                subagent: None,
                turn_metrics: None,
                streaming: false,
                time: None,
            })
            .collect()
    }

    #[test]
    fn startup_page_budget_charges_metrics_and_their_model_names() {
        use proteus_contracts::domain::ModelRef;

        let mut row: AppTranscriptMessage = serde_json::from_value(serde_json::json!({
            "role": "assistant",
            "text": "answer",
            "images": [],
            "streaming": false,
        }))
        .unwrap();
        let mut history = Transcript::default();
        let mut plain = Transcript::default();
        plain.prepend(vec![row.clone()]);
        let plain_bytes = plain.entries()[0].retained_bytes();
        let metrics = AppTurnMetrics {
            input_tokens: None,
            cached_input_tokens: None,
            models: vec![ModelRef::new("provider", "m".repeat(2_048))],
            output_tokens: None,
            elapsed_ms: Some(20),
        };
        let payload = std::mem::size_of_val(&metrics)
            + std::mem::size_of::<ModelRef>()
            + "provider".len()
            + 2_048;
        row.turn_metrics = Some(Box::new(metrics));
        let total = plain_bytes + payload;
        assert_eq!(
            history.prepend_within_budget(vec![row.clone()], 1, total - 1),
            None
        );
        assert!(history.prepend_within_budget(vec![row], 1, total).is_some());
        assert_eq!(history.entries()[0].retained_bytes(), total);
    }

    #[test]
    fn unordered_overlap_prefers_old_order_then_first_new_duplicate() {
        let old = rows(0..200);
        let mut new = rows(1000..1200);
        new[2].key = 75;
        new[6] = old[65].clone();
        new[30].key = 65;
        new[31].key = 66;
        assert_eq!(first_overlap(&old, &new), Some((65, 6)));
        assert_eq!(
            window_changes(&old, &new),
            [
                Change::Spliced {
                    start: 66,
                    removed: 134,
                    inserted: 0,
                },
                Change::Spliced {
                    start: 0,
                    removed: 65,
                    inserted: 6,
                },
                Change::Spliced {
                    start: 7,
                    removed: 0,
                    inserted: 193,
                },
            ]
        );
    }
    #[test]
    fn unordered_key_filter_never_accepts_a_bucket_collision() {
        let old = rows((0..200).map(|i| i * 2));
        let mut new = rows((0..40).rev().map(|i| 500 + i * 2 + 1));
        new[0].key = 1;
        new[6].key = 642; // Same bucket as old key 130, which is absent.
        new[20].key = 136;
        new[21].key = 136;
        assert_eq!(first_overlap(&old, &new), Some((68, 20)));
    }

    #[test]
    fn ordered_overlap_chooses_the_first_duplicate() {
        let old = rows(0..200);
        let new = rows([65, 65, 66].into_iter().chain(1000..1197));
        assert_eq!(first_overlap(&old, &new), Some((65, 0)));
    }
}

#[cfg(test)]
mod archive_budget_tests {
    use super::*;

    fn recorded_tool(items: usize, body: usize) -> AppTranscriptMessage {
        let mut row: AppTranscriptMessage = serde_json::from_value(serde_json::json!({
            "role":"system", "text":"Search results", "images":[], "streaming":false,
        }))
        .unwrap();
        row.tool = Some(AppTranscriptTool {
            parent_call_id: None,
            terminal: None,
            call_id: "synthetic-search".into(),
            name: "search".into(),
            status: "done".into(),
            result: Some("x".repeat(body)),
            args: Value::Array(
                (0..items)
                    .map(|index| serde_json::json!({"row":index, "text":"found"}))
                    .collect(),
            ),
            effective_args: Some(serde_json::json!({"path":"synthetic", "depth":3})),
            metadata: serde_json::json!({"format":"example"}),
        });
        row
    }

    #[test]
    fn budgeted_archive_charge_agrees_at_the_child_tool_boundary() {
        let mut row = recorded_tool(20, 40);
        row.subagent = Some(AppTranscriptSubagent {
            child_thread_id: "child".into(),
            session: None,
            role: "reader".into(),
            description: Some("fragment".into()),
            status: "completed".into(),
            iterations: Some(1),
            tools: vec![
                recorded_tool(2, 8).tool.unwrap(),
                recorded_tool(300, 512).tool.unwrap(),
            ],
        });
        let exact = incoming_bytes(&row);
        let mut transcript = Transcript::default();
        transcript.reset(vec![row.clone()]);
        let entry = &transcript.entries()[0];
        assert_eq!(entry.retained_bytes(), exact);
        for budget in [0, 256, exact - 1, exact, exact + 1, exact * 2] {
            let expected = budget.checked_sub(exact);
            assert_eq!(incoming_budget_after(&row, budget), expected);
            assert_eq!(entry.budget_after(budget), expected);
        }
        let mut archive = Transcript::default();
        assert!(
            archive
                .prepend_within_budget(vec![row.clone()], 1, exact - 1)
                .is_none()
        );
        assert!(archive.prepend_within_budget(vec![row], 1, exact).is_some());
    }

    #[test]
    fn archived_tools_keep_the_exact_row_cutoff_and_the_adjacent_suffix() {
        for (items, body) in [(4, 0), (200, 0), (4, 16384)] {
            let row = recorded_tool(items, body);
            let newest = recorded_tool(1, 2);
            let cost = incoming_bytes(&row);
            let suffix_cost = incoming_bytes(&newest);
            let mut transcript = Transcript::default();
            let (_, inserted) = transcript
                .prepend_within_budget(vec![row.clone(), newest], 2, cost + suffix_cost - 1)
                .unwrap();
            assert_eq!(inserted, 1);
            let budget = cost + suffix_cost;
            assert!(
                transcript
                    .prepend_within_budget(vec![row], 1, budget)
                    .is_some()
            );
            assert_eq!(transcript.remaining_bytes(budget), 0);
            assert_eq!(transcript.remaining_bytes(budget + 1), 1);
        }
    }
}
