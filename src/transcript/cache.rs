//! Payload accounting and list edits for moving between overlapping windows.
use super::{Change, Entry, Transcript};
use proteus_contracts::app_protocol::{
    AppTranscriptMessage, AppTranscriptSubagent, AppTranscriptTool, AppTurnMetrics,
};
use proteus_contracts::domain::ImageRef;
use serde_json::Value;

impl Entry {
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
            .try_fold(budget, |left, row| {
                left.checked_sub(row.retained_bytes()).filter(|&n| n > 0)
            })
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
            let Some(rest) = left.checked_sub(incoming_bytes(row)) else {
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

fn retained_bytes(
    text_len: usize,
    images: &[ImageRef],
    tool: Option<&AppTranscriptTool>,
    subagent: Option<&AppTranscriptSubagent>,
    turn_metrics: Option<&AppTurnMetrics>,
) -> usize {
    // Keep the historical inline charge even when display windows share frozen payloads.
    std::mem::size_of::<Entry<AppTranscriptTool, AppTranscriptSubagent>>()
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
            agent.child_thread_id.len()
                + agent
                    .session
                    .as_ref()
                    .map_or(0, |session| session.session_dir.as_os_str().len())
                + agent.role.len()
                + agent.description.as_ref().map_or(0, String::len)
                + agent.status.len()
                + agent.tools.iter().map(tool_bytes).sum::<usize>()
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

fn tool_bytes(tool: &proteus_contracts::app_protocol::AppTranscriptTool) -> usize {
    std::mem::size_of_val(tool)
        + tool.call_id.len()
        + tool.name.len()
        + tool.status.len()
        + tool.result.as_ref().map_or(0, String::len)
        + value_bytes(&tool.args)
        + tool.effective_args.as_ref().map_or(0, value_bytes)
        + value_bytes(&tool.metadata)
}

fn value_bytes(value: &Value) -> usize {
    std::mem::size_of_val(value)
        + match value {
            Value::String(s) => s.len(),
            Value::Array(items) => items.iter().map(value_bytes).sum(),
            Value::Object(items) => items
                .iter()
                .map(|(key, value)| key.len() + value_bytes(value))
                .sum(),
            _ => 0,
        }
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
        (DIRECT_CHECKS / new.len()).max(4).min(rest.len())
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
