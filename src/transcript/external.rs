//! Opaque agent items fold directly into display rows, without Core events or ids.
use super::{Change, Entry, Role, Transcript};
use crate::agents::codex::{Item, ItemKind};
use proteus_contracts::app_protocol::AppTranscriptTool;
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    sync::Arc,
};

const MAX_DELTA_TEXT: usize = 128 * 1024;

struct OlderPage<'a> {
    start: usize,
    remaining: usize,
    key_cutoff: Option<u64>,
    resident: &'a mut Option<HashSet<u64>>,
}

impl Transcript {
    pub(crate) fn external_upsert(&mut self, item: Item) -> Change {
        self.reasoning_row_hint = None;
        self.upsert_item(item, None)
    }

    fn upsert_item(&mut self, item: Item, mut older: Option<OlderPage<'_>>) -> Change {
        let identity = (item.turn_id, item.id);
        let existing = if let Some(key) = self.external_key(&identity.0, &identity.1) {
            if let Some(index) = self.guess_external_index(key) {
                Some(index)
            } else if let Some(page) = older.as_mut()
                && page.key_cutoff.is_some_and(|cutoff| key <= cutoff)
            {
                // A large archive can have newer keys at the front. A
                // replay only needs membership in the already-resident rows.
                let resident = page.resident.get_or_insert_with(|| {
                    self.entries[..page.start]
                        .iter()
                        .map(|row| row.key)
                        .collect()
                });
                if resident.contains(&key) {
                    return Change::None;
                }
                self.entries[page.start..]
                    .iter()
                    .rposition(|row| row.key == key)
                    .map(|row| page.start + row)
            } else {
                self.entries.iter().rposition(|row| row.key == key)
            }
        } else {
            None
        };
        if let Some(page) = older {
            if existing.is_some_and(|index| index < page.start) {
                return Change::None;
            }
            // Only reserve on the first new row. Full overlap stays a no-op.
            if self.entries.len() == page.start {
                self.entries.reserve_exact(page.remaining);
            }
        }
        let streaming = matches!(item.status.as_str(), "inProgress" | "running");
        let (role, text, tool) = match item.kind {
            ItemKind::User { text } => (Role::User, text, None),
            ItemKind::Assistant { text } | ItemKind::Plan { text } => (Role::Assistant, text, None),
            ItemKind::Reasoning { text } => (Role::Reasoning, text, None),
            ItemKind::Other { text, .. } => (Role::System, text, None),
            ItemKind::Tool {
                name,
                input,
                output,
            } => (
                Role::System,
                String::new(),
                Some(AppTranscriptTool {
                    parent_call_id: None,
                    terminal: None,
                    call_id: identity.1.clone(),
                    name,
                    args: input,
                    effective_args: None,
                    status: if streaming {
                        "running"
                    } else if matches!(item.status.as_str(), "failed" | "declined") {
                        "failed"
                    } else {
                        "done"
                    }
                    .into(),
                    result: (!output.is_empty()).then_some(output),
                    metadata: Value::Null,
                }),
            ),
        };
        if let Some(index) = existing {
            let row = &mut self.entries[index];
            if !row.streaming && streaming {
                return Change::None;
            }
            let unchanged = row.role == role
                && row.text.as_ref() == text
                && row.streaming == streaming
                && match (&row.tool, &tool) {
                    (None, None) => true,
                    (Some(a), Some(b)) => {
                        a.name == b.name
                            && a.args == b.args
                            && a.result == b.result
                            && a.status == b.status
                    }
                    _ => false,
                }
                && (item.timestamp_ms.is_none() || row.time == item.timestamp_ms);
            if unchanged {
                return Change::None;
            }
            if row.text.as_ref() != text {
                row.text = text.into();
            }
            row.role = role;
            row.tool = tool.map(Arc::new);
            row.time = item.timestamp_ms.or(row.time);
            self.set_streaming(index, streaming);
            self.changed_tool_row(index);
            return Change::Updated(index);
        }
        let key = self.allocate_key();
        self.external_ids
            .insert((identity.0.into(), identity.1.into()), key);
        self.push_entry(Entry {
            key,
            message_id: None,
            role,
            text: text.into(),
            images: vec![],
            tool: tool.map(Arc::new),
            subagent: None,
            turn_metrics: None,
            streaming,
            time: item.timestamp_ms,
        });
        self.changed_tool_row(self.entries.len() - 1);
        Change::Pushed
    }

    pub(crate) fn external_delta(
        &mut self,
        turn: impl Into<String>,
        id: impl Into<String>,
        mut delta: String,
        reasoning: bool,
        tool: bool,
    ) -> Change {
        let identity = (turn.into(), id.into());
        let Some(index) = self.external_index(&identity.0, &identity.1) else {
            // A delta can be the first event after opening or resuming.
            // Its provisional row has the same limit as an existing row;
            // a later canonical item can still supply the complete text.
            delta.truncate(delta.floor_char_boundary(MAX_DELTA_TEXT));
            let (turn_id, id) = identity;
            return self.external_upsert(Item {
                id,
                turn_id,
                status: "inProgress".into(),
                timestamp_ms: None,
                kind: if tool {
                    ItemKind::Tool {
                        name: "Инструмент".into(),
                        input: Value::Null,
                        // The row budget counts bytes, not spare event capacity.
                        output: delta.into_boxed_str().into_string(),
                    }
                } else if reasoning {
                    ItemKind::Reasoning { text: delta }
                } else {
                    ItemKind::Assistant { text: delta }
                },
            });
        };
        let entry = &mut self.entries[index];
        // A delayed queued delta cannot reopen an already completed canonical item.
        if !entry.streaming || delta.is_empty() {
            return Change::None;
        }
        let current = if tool {
            entry
                .tool
                .as_ref()
                .and_then(|tool| tool.result.as_ref())
                .map_or(0, String::len)
        } else {
            entry.text.len()
        };
        let end = delta.floor_char_boundary(MAX_DELTA_TEXT.saturating_sub(current));
        if end == 0 {
            return Change::None;
        }
        if tool {
            if let Some(tool) = &mut entry.tool {
                let result = &mut Arc::make_mut(tool).result;
                // Only a whole, tightly sized first fragment can stay as-is.
                if result.is_none() && delta.capacity() == end {
                    *result = Some(delta);
                } else {
                    result.get_or_insert_default().push_str(&delta[..end]);
                }
            }
        } else {
            entry.text = super::join_text(&entry.text, &delta[..end]);
        }
        Change::Updated(index)
    }

    /// A bound for joining adjacent deltas without changing per-event UTF-8
    /// truncation. Missing, completed and incompatible tool rows use the normal
    /// event path, including its creation and no-op behavior.
    pub(crate) fn external_delta_capacity(
        &self,
        turn: &str,
        id: &str,
        tool: bool,
    ) -> Option<usize> {
        let index = self.external_index(turn, id)?;
        let entry = &self.entries[index];
        if !entry.streaming {
            return None;
        }
        let current = if tool {
            entry.tool.as_ref()?.result.as_ref().map_or(0, String::len)
        } else {
            entry.text.len()
        };
        Some(MAX_DELTA_TEXT.saturating_sub(current))
    }

    pub(crate) fn external_reidentify(
        &mut self,
        old_turn: &str,
        old_id: &str,
        turn: &str,
        id: &str,
    ) {
        let old = (
            Cow::Owned(old_turn.to_owned()),
            Cow::Owned(old_id.to_owned()),
        );
        if let Some(key) = self.external_ids.remove(&old) {
            self.external_ids
                .insert((turn.to_owned().into(), id.to_owned().into()), key);
        }
    }

    pub(crate) fn external_remove(&mut self, turn: &str, id: &str) -> Change {
        let Some(index) = self.external_index(turn, id) else {
            return Change::None;
        };
        let identity = (Cow::Owned(turn.to_owned()), Cow::Owned(id.to_owned()));
        self.external_ids.remove(&identity);
        self.remove(index..index + 1)
    }

    pub(crate) fn external_contains(&self, turn: &str, id: &str) -> bool {
        self.external_index(turn, id).is_some()
    }

    pub(crate) fn external_first_identity(&self) -> Option<(String, String)> {
        self.external_identity(self.entries.first()?.key)
            .map(|(turn, item)| (turn.to_owned(), item.to_owned()))
    }

    pub(crate) fn external_identity(&self, key: u64) -> Option<(&str, &str)> {
        self.external_ids
            .iter()
            .find(|(_, entry)| **entry == key)
            .map(|((turn, item), _)| (turn.as_ref(), item.as_ref()))
    }

    /// Lazy reverse index for a click-time walk of the displayed Codex transcript.
    pub(crate) fn external_identity_reader<'a>(
        &'a self,
    ) -> impl FnMut(u64) -> Option<(&'a str, &'a str)> + 'a {
        let mut direct = 32;
        let mut indexed = None;
        move |key| {
            // Most turns end after a few resident entries; do not allocate
            // a map just to copy those. A long turn scans the borrowed IDs
            // once instead of reverse-searching the map for every row.
            if direct > 0 {
                direct -= 1;
                return self.external_identity(key);
            }
            indexed
                .get_or_insert_with(|| {
                    let mut by_key = HashMap::with_capacity(self.external_ids.len());
                    for ((turn, item), &key) in &self.external_ids {
                        by_key.entry(key).or_insert((turn.as_ref(), item.as_ref()));
                    }
                    by_key
                })
                .get(&key)
                .copied()
        }
    }

    /// Items already represented through this row, excluding newer resident rows.
    /// Walk the identity table once instead of reverse-searching it per row.
    pub(crate) fn external_item_ids_through(&self, end: usize) -> HashSet<String> {
        let rows = &self.entries[..=end];
        // A one-item clipped window needs no membership table.
        if let [row] = rows {
            return self
                .external_identity(row.key)
                .map(|(_, item)| item.to_owned())
                .into_iter()
                .collect();
        }
        let first = rows[0].key;
        if rows.len() >= 256
            && first.checked_add((rows.len() - 1) as u64) == rows.last().map(|row| row.key)
            && rows.iter().enumerate().all(|(index, row)| row.key.checked_sub(first) == Some(index as u64))
        {
            // Once proven dense, a bit per resident row replaces the
            // temporary key set. Remove on first hit, even with aliases.
            let mut wanted = vec![u64::MAX; rows.len().div_ceil(64)];
            let mut remaining = rows.len();
            return self.collect_external_item_ids(|key| {
                let index = usize::try_from(key.checked_sub(first)?).ok()?;
                if index >= rows.len() {
                    return None;
                }
                let word = &mut wanted[index / 64];
                let bit = 1 << (index % 64);
                if *word & bit == 0 {
                    return None;
                }
                *word &= !bit;
                remaining -= 1;
                Some(remaining == 0)
            });
        }

        let mut wanted: HashSet<_> = rows.iter().map(|row| row.key).collect();
        self.collect_external_item_ids(|key| wanted.remove(&key).then(|| wanted.is_empty()))
    }

    fn collect_external_item_ids(&self, mut take: impl FnMut(u64) -> Option<bool>) -> HashSet<String> {
        let mut ids = HashSet::new();
        for ((_, item), &key) in &self.external_ids {
            if let Some(last) = take(key) {
                ids.insert(item.as_ref().to_owned());
                if last {
                    break;
                }
            }
        }
        ids
    }

    /// Keep one scalar lower bound on unused bytes in the live Codex binding.
    /// Call after one fold; an out-of-band append must clear the bound.
    pub(crate) fn external_trim_after_change(
        &mut self,
        limit: usize,
        bytes: usize,
        headroom: &mut usize,
        change: Change,
        growth: Option<usize>,
    ) -> Change {
        let excess = self.entries.len().saturating_sub(limit);
        let mut newest_bytes = None;
        if change == Change::Pushed
            && *headroom > 0
            && limit > 0
            && excess <= 1
            && let Some(newest) = self.entries.last()
        {
            // Only the two edges changed. At the row limit the oldest row
            // must go anyway, so count its refund rather than recounting all
            // retained tool JSON. Zero may mean an unknown optimistic tail.
            let needed = newest.retained_bytes();
            newest_bytes = Some(needed);
            let available = if excess == 0 || needed > bytes {
                *headroom
            } else {
                headroom
                    .saturating_add(self.entries[0].retained_bytes())
                    .min(bytes)
            };
            if let Some(left) = available.checked_sub(needed) {
                *headroom = left;
                if excess == 0 {
                    return Change::None;
                }
                let removed = self.remove(0..1);
                self.external_prune();
                return removed;
            }
        }
        if matches!(change, Change::Updated(_))
            && let Some(growth) = growth
            && growth > 0
            && self.entries.len() <= limit
            && let Some(left) = headroom.checked_sub(growth)
        {
            *headroom = left;
            return Change::None;
        }
        let (change, left) = self.trim_live_tail(limit, bytes, newest_bytes);
        *headroom = left;
        change
    }

    pub(crate) fn external_trim_budget(&mut self, limit: usize, bytes: usize) -> (Change, usize) {
        self.trim_live_tail(limit, bytes, None)
    }

    fn trim_live_tail(
        &mut self,
        limit: usize,
        bytes: usize,
        newest_bytes: Option<usize>,
    ) -> (Change, usize) {
        let mut count = self.entries.len();
        let mut left = bytes;
        let mut rows = self.entries.iter().rev().take(limit);
        // Keep the newest row even when it exceeds the byte budget.
        if let Some(newest) = rows.next() {
            count -= 1;
            let cost = newest_bytes.unwrap_or_else(|| newest.retained_bytes());
            let remaining = left.checked_sub(cost);
            left = remaining.unwrap_or(0);
            if remaining.is_some() {
                for row in rows {
                    let Some(remaining) = left.checked_sub(row.retained_bytes()) else {
                        break;
                    };
                    left = remaining;
                    count -= 1;
                }
            }
        }
        if count == 0 {
            return (Change::None, left);
        }
        let change = self.remove(0..count);
        self.external_prune();
        (change, left)
    }

    pub(crate) fn external_prune(&mut self) {
        // The live tail normally has consecutive keys. Only archived pages
        // and gaps from removals need a membership table.
        if let Some(first) = self.entries.first()
            && self
                .entries
                .iter()
                .enumerate()
                .all(|(i, row)| row.key == first.key + i as u64)
        {
            let keys = first.key..=self.entries.last().unwrap().key;
            self.external_ids.retain(|_, key| keys.contains(key));
        } else {
            let keys: HashSet<_> = self.entries.iter().map(|row| row.key).collect();
            self.external_ids.retain(|_, key| keys.contains(key));
        }
    }

    fn external_key(&self, turn: &str, item: &str) -> Option<u64> {
        // The map owns its keys. Immutable lookup can borrow the event IDs.
        self.external_ids
            .get(&(Cow::Borrowed(turn), Cow::Borrowed(item)))
            .copied()
    }

    fn external_index(&self, turn: &str, item: &str) -> Option<usize> {
        let key = self.external_key(turn, item)?;
        self.guess_external_index(key)
            .or_else(|| self.entries.iter().rposition(|row| row.key == key))
    }

    fn guess_external_index(&self, key: u64) -> Option<usize> {
        // The live tail usually has consecutive keys. Verify the slot before
        // using the guess: archive prepends and removals change positions.
        let rows = self.entries.len();
        let newest = self.entries.last()?.key;
        let distance = usize::try_from(newest.checked_sub(key)?).ok()?;
        let index = (rows - 1).checked_sub(distance)?;
        (self.entries[index].key == key).then_some(index)
    }

    pub(crate) fn external_prepend(&mut self, items: Vec<Item>) -> Change {
        let old_count = self.entries.len();
        // Fold into a suffix in the existing window. A stale page cannot
        // update resident rows, but duplicates within the page still reconcile.
        let count = items.len();
        // Keys allocated during this prepend belong to the new suffix, not
        // to the resident set. The set is only built on a failed direct guess.
        let key_cutoff = (old_count >= 128 && count >= 8)
            .then(|| self.next_key.load(std::sync::atomic::Ordering::Relaxed));
        let mut resident = None;
        for (index, item) in items.into_iter().enumerate() {
            self.upsert_item(
                item,
                Some(OlderPage {
                    start: old_count,
                    remaining: count - index,
                    key_cutoff,
                    resident: &mut resident,
                }),
            );
        }
        let inserted = self.entries.len() - old_count;
        if inserted == 0 {
            return Change::None;
        }
        self.reasoning_row_hint = None;
        // Identities map to stable keys, not positions. Move the page once.
        // Keep up to one incoming page of spare room: the reader will trim
        // the far edge next, and a short page must not undo the reservation
        // that normally serves the next full page.
        self.entries.rotate_right(inserted);
        self.invalidate_running_tool();
        if let super::Streaming::One(index) = &mut self.streaming {
            *index = if *index < old_count {
                *index + inserted
            } else {
                *index - old_count
            };
        }
        self.entries
            .shrink_to(self.entries.len().saturating_add(count));
        Change::Spliced {
            start: 0,
            removed: 0,
            inserted,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn item(id: &str, turn: &str, text: &str, done: bool) -> Item {
        Item {
            id: id.into(),
            turn_id: turn.into(),
            kind: ItemKind::Assistant { text: text.into() },
            status: if done { "completed" } else { "inProgress" }.into(),
            timestamp_ms: None,
        }
    }
    #[::core::prelude::v1::test]
    fn opaque_identity_replay_and_final_delta_are_stable() {
        let mut transcript = Transcript::default();
        transcript.external_upsert(item("item:opaque", "turn/opaque", "a", false));
        let key = transcript.entries()[0].key;
        transcript.external_delta("turn/opaque", "item:opaque", "b".into(), false, false);
        transcript.external_upsert(item("item:opaque", "turn/opaque", "ab", true));
        assert_eq!(
            transcript.external_upsert(item("item:opaque", "turn/opaque", "ab", true)),
            Change::None
        );
        assert_eq!(
            transcript.external_delta("turn/opaque", "item:opaque", "stale".into(), false, false),
            Change::None
        );
        assert_eq!(
            transcript.external_upsert(item("item:opaque", "turn/opaque", "", false)),
            Change::None
        );
        assert_eq!(transcript.entries()[0].key, key);
        assert_eq!(transcript.entries()[0].text.as_ref(), "ab");
        transcript.external_upsert(item("item:opaque", "different-turn", "new", true));
        assert_eq!(transcript.entries().len(), 2);
    }
    #[::core::prelude::v1::test]
    fn external_index_preserves_ownership_after_prepends_and_removals() {
        let mut transcript = Transcript::default();
        for id in ["a", "b", "c", "d"] {
            transcript.external_upsert(item(id, "t", id, true));
        }
        transcript.external_prepend(vec![item("older", "t", "older", true)]);
        transcript.external_remove("t", "c");
        assert_eq!(transcript.external_index("t", "older"), Some(0));
        assert_eq!(transcript.external_index("t", "a"), Some(1));
        assert_eq!(transcript.external_index("t", "b"), Some(2));
        assert_eq!(transcript.external_index("t", "d"), Some(3));
        assert_eq!(transcript.external_index("t", "c"), None);
    }
    #[test]
    fn codex_short_older_pages_keep_room_for_the_next_full_page() {
        let mut transcript = Transcript::default();
        let add = |start: usize, count: usize| {
            (start..start + count)
                .map(|n| item(&n.to_string(), "long-session", &n.to_string(), true))
                .collect::<Vec<_>>()
        };
        transcript.external_prepend(add(48_000, 200));
        let mut start = 48_000;
        let mut warm_capacity = None;
        let mut capacity_changes = 0;
        for count in [100, 50].into_iter().cycle().take(120) {
            start -= count;
            assert_eq!(
                transcript.external_prepend(add(start, count)),
                Change::Spliced {
                    start: 0,
                    removed: 0,
                    inserted: count,
                }
            );
            transcript.remove(200..200 + count);
            transcript.external_prune();
            let capacity = transcript.entries.capacity();
            if warm_capacity
                .replace(capacity)
                .is_some_and(|previous| previous != capacity)
            {
                capacity_changes += 1;
            }
            assert!(capacity <= 300, "only one full page of spare rows");
            assert_eq!(transcript.entries().len(), 200);
            assert_eq!(transcript.entries()[0].text.as_ref(), start.to_string());
            assert_eq!(
                transcript.entries()[199].text.as_ref(),
                (start + 199).to_string()
            );
            assert_eq!(transcript.external_ids.len(), 200);
        }
        assert_eq!(capacity_changes, 0);
    }

    #[test]
    fn copied_long_codex_turn_resolves_borrowed_identities_in_display_order() {
        let mut transcript = Transcript::default();
        for n in 0..512 {
            transcript.external_upsert(item(&format!("item:{n}"), "opaque:turn", "answer", true));
        }
        transcript.external_prepend(vec![item("older", "earlier:turn", "older answer", true)]);
        transcript.external_remove("opaque:turn", "item:11");
        let mut lookup = transcript.external_identity_reader();
        let found: Vec<_> = transcript
            .entries()
            .iter()
            .rev()
            .map(|row| lookup(row.key))
            .collect();
        assert_eq!(found[0], Some(("opaque:turn", "item:511")));
        assert_eq!(found[found.len() - 1], Some(("earlier:turn", "older")));
        assert_eq!(found.iter().filter(|entry| entry.is_none()).count(), 0);
        assert!(!found.contains(&Some(("opaque:turn", "item:11"))));
        assert_eq!(lookup(u64::MAX), None);
    }

    #[::core::prelude::v1::test]
    fn external_item_set_follows_the_display_slice_not_key_or_map_order() {
        let mut transcript = Transcript::default();
        transcript.external_upsert(item("local", "turn", "current", true));
        transcript.external_upsert(item("later", "turn", "later", true));
        transcript.external_reidentify("turn", "local", "turn", "server");
        transcript.external_prepend(vec![item("older", "turn", "older", true)]);
        assert_eq!(
            transcript.external_item_ids_through(1),
            HashSet::from(["older".to_owned(), "server".to_owned()])
        );
    }

    #[::core::prelude::v1::test]
    fn external_item_set_dense_and_reordered_prefixes_keep_the_same_first_alias() {
        let mut transcript = Transcript::default();
        for n in 0..600 {
            transcript.external_upsert(item(&format!("item:{n}"), "turn", "text", true));
        }
        let alias_key = transcript.entries[256].key;
        transcript.external_ids.insert(("second-turn".into(), "alias".into()), alias_key);

        for reordered in [false, true] {
            if reordered {
                transcript.entries.swap(1, 520);
            }
            for end in [254, 255, 256, 510] {
                let mut wanted: HashSet<_> = transcript.entries[..=end].iter().map(|row| row.key).collect();
                let expected: HashSet<_> = transcript.external_ids.iter()
                    .filter_map(|((_, item), key)| wanted.remove(key).then(|| item.as_ref().to_owned()))
                    .collect();
                assert_eq!(transcript.external_item_ids_through(end), expected);
            }
        }
    }

    #[::core::prelude::v1::test]
    fn streaming_retention_is_utf8_bounded_and_unchanged_rows_share_text() {
        let mut transcript = Transcript::default();
        transcript.external_upsert(item("a", "t", "", false));
        transcript.external_delta("t", "a", "я".repeat(100_000), false, false);
        assert_eq!(transcript.entries()[0].text.len(), 128 * 1024);
        assert_eq!(
            transcript.external_delta("t", "a", "ещё".into(), false, false),
            Change::None
        );
        let allocation = transcript.entries()[0].text.clone();
        let text = allocation.to_string();
        transcript.external_upsert(item("a", "t", &text, true));
        assert!(std::sync::Arc::ptr_eq(
            &allocation,
            &transcript.entries()[0].text
        ));
    }
    #[::core::prelude::v1::test]
    fn oversized_first_delta_uses_same_utf8_budget_as_an_existing_row() {
        let mut source = "x".repeat(MAX_DELTA_TEXT - 1);
        source.push_str("я");
        source.push_str(&"more".repeat(MAX_DELTA_TEXT));
        for (reasoning, tool, role) in [
            (false, false, Role::Assistant),
            (true, false, Role::Reasoning),
            (false, true, Role::System),
        ] {
            let mut transcript = Transcript::default();
            assert_eq!(
                transcript.external_delta("turn", "item", source.clone(), reasoning, tool),
                Change::Pushed
            );
            let entry = &transcript.entries()[0];
            let key = entry.key;
            assert_eq!(entry.role, role);
            assert!(entry.streaming);
            let provisional = entry
                .tool
                .as_ref()
                .and_then(|tool| tool.result.as_deref())
                .unwrap_or(&entry.text);
            assert_eq!(provisional.len(), MAX_DELTA_TEXT - 1);
            assert_eq!(provisional, &source[..MAX_DELTA_TEXT - 1]);
            assert_eq!(
                transcript.external_delta("turn", "item", "я".into(), reasoning, tool),
                Change::None
            );
            let kind = if tool {
                ItemKind::Tool {
                    name: "Canonical".into(),
                    input: Value::Null,
                    output: source.clone(),
                }
            } else if reasoning {
                ItemKind::Reasoning {
                    text: source.clone(),
                }
            } else {
                ItemKind::Assistant {
                    text: source.clone(),
                }
            };
            assert_eq!(
                transcript.external_upsert(Item {
                    id: "item".into(),
                    turn_id: "turn".into(),
                    status: "completed".into(),
                    timestamp_ms: None,
                    kind,
                }),
                Change::Updated(0)
            );
            let entry = &transcript.entries()[0];
            assert_eq!(entry.key, key);
            assert!(!entry.streaming);
            let completed = entry
                .tool
                .as_ref()
                .and_then(|tool| tool.result.as_deref())
                .unwrap_or(&entry.text);
            assert_eq!(completed, source);
        }
    }

    #[::core::prelude::v1::test]
    fn first_tool_fragment_reuses_only_the_kept_bytes() {
        for placeholder in [false, true] {
            let mut transcript = Transcript::default();
            if placeholder {
                transcript.external_delta("t", "tool", String::new(), false, true);
            }
            let fragment = "я".repeat(128).into_boxed_str().into_string();
            let buffer = fragment.as_ptr();
            transcript.external_delta("t", "tool", fragment, false, true);
            let output = transcript.entries()[0]
                .tool
                .as_ref()
                .unwrap()
                .result
                .as_ref()
                .unwrap();
            assert_eq!(output.as_ptr(), buffer);
            assert_eq!(output, &"я".repeat(128));
        }

        let mut transcript = Transcript::default();
        transcript.external_delta("t", "tool", String::new(), false, true);
        let mut oversized = "x".repeat(MAX_DELTA_TEXT - 1);
        oversized.push('я');
        transcript.external_delta("t", "tool", oversized, false, true);
        let tool = transcript.entries()[0].tool.as_ref().unwrap();
        assert_eq!(tool.result.as_deref().unwrap().len(), MAX_DELTA_TEXT - 1);
    }

    #[::core::prelude::v1::test]
    fn paging_deduplicates_and_reconciles_optimistic_key() {
        let mut transcript = Transcript::default();
        transcript.external_upsert(item("local", "", "hello", true));
        let key = transcript.entries()[0].key;
        transcript.external_reidentify("", "local", "turn", "server");
        transcript.external_upsert(item("server", "turn", "hello", true));
        transcript.external_prepend(vec![
            item("older", "t", "old", true),
            item("server", "turn", "hello", true),
        ]);
        assert_eq!(transcript.entries().len(), 2);
        assert_eq!(transcript.entries()[1].key, key);
        transcript.external_trim_budget(1, usize::MAX);
        assert_eq!(transcript.external_ids.len(), 1);
    }
    #[::core::prelude::v1::test]
    fn fully_overlapping_older_page_keeps_the_current_window() {
        let mut transcript = Transcript::default();
        transcript.external_upsert(item("i", "newer-turn", "live", true));
        let start = transcript.entries().as_ptr();
        let key = transcript.entries()[0].key;
        for page in [vec![], vec![item("i", "newer-turn", "stale", true)]] {
            assert_eq!(transcript.external_prepend(page), Change::None);
            assert_eq!(transcript.entries().as_ptr(), start);
            assert_eq!(transcript.entries()[0].key, key);
            assert_eq!(transcript.entries()[0].text.as_ref(), "live");
        }

        // The same item id in a different turn is a real prepend.
        assert_eq!(
            transcript.external_prepend(vec![
                item("i", "older-turn", "older", true),
                item("i", "newer-turn", "stale", true),
            ]),
            Change::Spliced {
                start: 0,
                removed: 0,
                inserted: 1,
            }
        );
        assert_eq!(transcript.entries()[0].text.as_ref(), "older");
        assert_eq!(transcript.entries()[1].key, key);
    }
    #[::core::prelude::v1::test]
    fn older_page_reconciles_its_own_duplicates_but_never_rewrites_the_anchor() {
        let mut transcript = Transcript::default();
        transcript.external_upsert(item("live", "t", "anchor", false));
        let anchor = transcript.entries()[0].key;
        transcript.external_prepend(vec![
            item("a", "t", "draft", false),
            item("live", "t", "stale", true),
            item("b", "t", "second", true),
            item("a", "t", "final", true),
            item("a", "t", "late", false),
        ]);
        let rows = transcript.entries();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].text.as_ref(), "final");
        assert_eq!(rows[1].text.as_ref(), "second");
        assert_eq!(rows[2].key, anchor);
        assert_eq!(rows[2].text.as_ref(), "anchor");
        assert!(rows[2].streaming);
        assert_eq!(transcript.external_index("t", "a"), Some(0));
    }

    #[::core::prelude::v1::test]
    fn paused_reader_snapshot_survives_live_eviction_with_identical_row_keys() {
        let mut live = Transcript::default();
        for index in 0..50 {
            live.external_upsert(item(
                &index.to_string(),
                "turn",
                &format!("row {index}"),
                true,
            ));
        }
        let paused = live.clone();
        let keys: Vec<_> = paused.entries().iter().map(|row| row.key).collect();
        for index in 50..500 {
            live.external_upsert(item(&index.to_string(), "turn", "new", true));
            live.external_trim_budget(50, 8 * 1024 * 1024);
        }
        assert_eq!(
            paused
                .entries()
                .iter()
                .map(|row| row.key)
                .collect::<Vec<_>>(),
            keys
        );
        assert_eq!(paused.entries()[0].text.as_ref(), "row 0");
        assert_eq!(live.entries().len(), 50);
        assert_eq!(live.external_ids.len(), 50);
    }
    #[::core::prelude::v1::test]
    fn live_tail_obeys_byte_budget_as_well_as_row_limit() {
        let mut live = Transcript::default();
        for index in 0..4 {
            live.external_upsert(item(
                &index.to_string(),
                "turn",
                &"x".repeat(128 * 1024),
                true,
            ));
        }
        live.external_trim_budget(50, 200 * 1024);
        assert_eq!(live.entries().len(), 1);
        assert!(
            live.entries()
                .iter()
                .map(Entry::retained_bytes)
                .sum::<usize>()
                <= 200 * 1024
        );
    }
    #[test]
    fn live_append_refunds_only_mandatory_eviction_and_keeps_exact_budget_edges() {
        const LIMIT: usize = 50;
        const BUDGET: usize = 8 * 1024 * 1024;
        let mut live = Transcript::default();
        for n in 0..LIMIT - 1 {
            live.external_upsert(Item {
                id: format!("tool-{n}"),
                turn_id: "turn".into(),
                status: "completed".into(),
                timestamp_ms: Some(n as i64),
                kind: ItemKind::Tool {
                    name: "fixture".into(),
                    input: serde_json::json!({"args": vec![vec!["é"; 8]; 128]}),
                    output: "done".into(),
                },
            });
        }
        let (_, mut headroom) = live.external_trim_budget(LIMIT, BUDGET);
        assert!(headroom > 0);
        let paused = live.clone();
        for i in 0..LIMIT + 3 {
            let name = format!("new-{i}");
            let change = live.external_upsert(item(&name, "turn", "追加", true));
            assert_eq!(change, Change::Pushed);
            let mut exact = live.clone();
            let (expected, remaining) = exact.external_trim_budget(LIMIT, BUDGET);
            let actual =
                live.external_trim_after_change(LIMIT, BUDGET, &mut headroom, change, None);
            assert_eq!(actual, expected);
            assert_eq!(headroom, remaining);
            assert_eq!(live.external_ids, exact.external_ids);
            assert_eq!(
                live.entries().iter().map(|row| row.key).collect::<Vec<_>>(),
                exact
                    .entries()
                    .iter()
                    .map(|row| row.key)
                    .collect::<Vec<_>>()
            );
            assert!(live.external_contains("turn", &name));
        }
        assert_eq!(paused.entries().len(), LIMIT - 1);
        assert!(paused.external_contains("turn", "tool-0"));

        // An optimistic send resets the bound. Its unaccounted bytes cannot
        // be offset by crediting the front row without a full recount.
        live.external_upsert(item("optimistic", "", &"x".repeat(BUDGET), false));
        headroom = 0;
        let change = live.external_upsert(item("accepted", "turn", "reply", true));
        let mut exact = live.clone();
        let (expected, remaining) = exact.external_trim_budget(LIMIT, BUDGET);
        assert_eq!(
            live.external_trim_after_change(LIMIT, BUDGET, &mut headroom, change, None),
            expected
        );
        assert_eq!(headroom, remaining);
        assert_eq!(live.external_ids, exact.external_ids);
        assert!(!live.external_contains("", "optimistic"));
        assert_eq!(live.entries().len(), 1);

        let row_bytes = live.entries()[0].retained_bytes();
        let mut headroom = row_bytes;
        let change = live.external_upsert(item("equal", "turn", "reply", true));
        assert_eq!(
            live.external_trim_after_change(LIMIT, row_bytes * 2, &mut headroom, change, None),
            Change::None
        );
        assert_eq!(headroom, 0);
        let change = live.external_upsert(item("next", "turn", "reply", true));
        assert_eq!(
            live.external_trim_after_change(LIMIT, row_bytes * 2, &mut headroom, change, None),
            Change::Spliced {
                start: 0,
                removed: 1,
                inserted: 0
            }
        );
        assert!(!live.external_contains("turn", "accepted"));
    }

    #[::core::prelude::v1::test]
    fn bounded_appends_evict_the_same_rows_as_a_full_recount() {
        const LIMIT: usize = 5;
        for budget in [0, 1024, 4096, 7000, 512 * 1024] {
            let mut live = Transcript::default();
            let mut left = 0;
            for step in 0..160 {
                let n = step / 8;
                let id = n.to_string();
                let mut bound = None;
                let change = match step % 8 {
                    0 => live.external_upsert(item(&id, "t", "seed", false)),
                    1 | 2 | 4 | 6 => {
                        let text = match step % 3 {
                            0 => "Я".to_owned(),
                            1 => "text".to_owned(),
                            _ => "long ".repeat(55),
                        };
                        bound = Some(text.len());
                        live.external_delta("t", &id, text, false, false)
                    }
                    3 => live.external_upsert(Item {
                        id: format!("tool-{id}"),
                        turn_id: "t".into(),
                        status: "running".into(),
                        timestamp_ms: None,
                        kind: ItemKind::Tool {
                            name: "example".into(),
                            input: serde_json::json!({"args":[1, 2, {"name":"value"}]}),
                            output: String::new(),
                        },
                    }),
                    5 => {
                        let text = "out".repeat(31);
                        bound = Some(text.len());
                        live.external_delta("t", &format!("tool-{id}"), text, false, true)
                    }
                    _ => live.external_upsert(item(&id, "t", &"я".repeat(700), true)),
                };
                if change == Change::None {
                    continue;
                }
                // Clone after the fold. No later keys are allocated in either copy.
                let mut checked = live.clone();
                let (expected, exact_left) = checked.external_trim_budget(LIMIT, budget);
                let actual =
                    live.external_trim_after_change(LIMIT, budget, &mut left, change, bound);
                assert_eq!(actual, expected);
                assert_eq!(live.external_ids, checked.external_ids);
                assert_eq!(
                    live.entries.iter().map(|row| row.key).collect::<Vec<_>>(),
                    checked
                        .entries
                        .iter()
                        .map(|row| row.key)
                        .collect::<Vec<_>>(),
                );
                assert!(left <= exact_left);
            }
        }
    }
}
