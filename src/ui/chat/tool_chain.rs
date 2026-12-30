//! A tool chain shows its count and most urgent status in the header. A
//! collapsed live tail uses the same line for the current activity caption.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Chat, chain_reveal_key};
use crate::transcript::{Entry, tool_chain, tool_chain_key, tool_run};
use crate::ui::kit::Pressable as _;
use crate::ui::motion::{self, chevron};

mod memory;
pub(super) use memory::ChainMemory;
pub(super) mod nesting;
mod summary;

impl Chat {
    pub(super) fn chain_open(&self, head: u64) -> bool {
        self.open_chains.contains(&head)
    }

    pub(super) fn toggle_chain(&mut self, head: u64, cx: &mut Context<Self>) {
        let entries = super::displayed(self.codex.as_ref(), &self.history, &self.session).entries();
        let Some(rows) = self
            .row_of(head)
            .and_then(|row| chain_from_header(entries, row, head))
        else {
            return;
        };
        let open = !self.chain_open(head);
        self.set_chain_open(rows.clone(), open);
        let reveal = chain_reveal_key(cx.entity_id(), head);
        let animated = motion::moves(cx) && !cx.reduce_motion();
        motion::toggled_in(self.thread_view.entity_id(), reveal, open, cx);
        self.scroller
            .update(cx, |scroller, cx| scroller.toggled(rows, animated, cx));
        cx.notify();
    }

    /// Folded run around `ix`, when compact chains are on.
    pub(super) fn chain_at(&self, ix: usize, compact: bool) -> Option<Range<usize>> {
        compact
            .then(|| tool_chain(self.display_transcript().entries(), ix))
            .flatten()
    }
}

// The first call owns the button, not the disclosure. The next page can
// evict any number of leading calls while the reader is inside the group.
fn set_open(anchors: &mut HashSet<u64>, rows: &[Entry], open: bool) {
    for entry in rows {
        if open {
            if entry.is_call() {
                anchors.insert(entry.key);
            }
        } else {
            anchors.remove(&entry.key);
        }
    }
}

/// Rebind each overlapping group once, including newly loaded members. No
/// discarded row, result body or off-screen history index is retained.
pub(super) fn reconcile_open(
    anchors: &mut HashSet<u64>,
    entries: &[Entry],
    positions: &HashMap<u64, usize>,
) {
    if anchors.is_empty() {
        return;
    }
    // The splice already indexed these exact rows. A few open calls need
    // not examine the rest of the transcript or rebuild an unchanged set.
    // With duplicate keys the index only retained the last occurrence.
    const SPARSE: usize = 32;
    if anchors.len() <= SPARSE.min(entries.len() / 4) && positions.len() == entries.len() {
        let mut rows = [0; SPARSE];
        let mut len = 0;
        for key in anchors.iter() {
            if let Some(&row) = positions.get(key) {
                rows[len] = row;
                len += 1;
            }
        }
        rows[..len].sort_unstable();
        let mut groups: [Range<usize>; SPARSE] = std::array::from_fn(|_| 0..0);
        let mut count = 0;
        let mut skip_until = 0;
        let mut members = 0;
        let mut unchanged = true;
        for &row in &rows[..len] {
            if row < skip_until || !entries[row].is_call() {
                continue;
            }
            // Direct calls also own an anchor so opening the first tool
            // survives the transition to a group when the next one arrives.
            if let Some(group) = tool_run(entries, row) {
                skip_until = group.end;
                for entry in &entries[group.clone()] {
                    if entry.is_call() {
                        members += 1;
                        unchanged = unchanged && anchors.contains(&entry.key);
                    }
                }
                groups[count] = group;
                count += 1;
            }
        }
        if members == 0 || (anchors.capacity() > 128 && members < anchors.capacity() / 4) {
            // Nearby groups may have disappeared; do not keep their old table.
            *anchors = HashSet::new();
        } else if unchanged && members == anchors.len() {
            return;
        } else {
            anchors.clear();
        }
        anchors.reserve(members);
        for group in &groups[..count] {
            set_open(anchors, &entries[group.clone()], true);
        }
        return;
    }
    let previous = std::mem::take(anchors);
    let mut row = 0;
    while row < entries.len() {
        if entries[row].is_call()
            && previous.contains(&entries[row].key)
            && let Some(rows) = tool_run(entries, row)
        {
            row = rows.end;
            set_open(anchors, &entries[rows], true);
        } else {
            row += 1;
        }
    }
}

/// A page merge can leave the old header's call in the transcript after
/// it stops owning the chain. Such a click must not affect the new chain.
fn chain_from_header(entries: &[Entry], row: usize, head: u64) -> Option<Range<usize>> {
    let rows = tool_chain(entries, row)?;
    (tool_chain_key(entries, &rows) == head).then_some(rows)
}

/// Only the part of the group that can enter the viewport needs combined
/// layout. The rest stays virtual even for very long groups.
pub(super) fn reveal_rows(rows: Range<usize>, viewport_height: f32) -> Range<usize> {
    let budget = ((viewport_height / 16.).ceil() as usize + 2).clamp(24, 96);
    rows.start..rows.end.min(rows.start + budget)
}

/// Geometry only, bounded like the chat's scroll diagnostics. Comparing the
/// last combined row with the settled virtual rows catches endpoint jumps.
#[cfg(debug_assertions)]
pub(super) fn trace_bounds(
    head: u64,
    row: u64,
    moving: bool,
    frame: std::time::Instant,
    bounds: Bounds<Pixels>,
) {
    trace_geometry("row", head, row, moving, frame, bounds);
}

#[cfg(debug_assertions)]
pub(super) fn trace_run(head: u64, frame: std::time::Instant, bounds: Bounds<Pixels>) {
    trace_geometry("natural-run", head, head, true, frame, bounds);
}

#[cfg(debug_assertions)]
fn trace_geometry(
    kind: &'static str,
    head: u64,
    row: u64,
    moving: bool,
    frame: std::time::Instant,
    bounds: Bounds<Pixels>,
) {
    use std::sync::{
        LazyLock,
        atomic::{AtomicUsize, Ordering},
    };
    static ENABLED: LazyLock<bool> =
        LazyLock::new(|| std::env::var("PROTEUS_SCROLL_TRACE").as_deref() == Ok("1"));
    static START: LazyLock<std::time::Instant> = LazyLock::new(std::time::Instant::now);
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    if !*ENABLED || COUNT.fetch_add(1, Ordering::Relaxed) >= 6000 {
        return;
    }
    eprintln!(
        "PROTEUS_TOOL_CHAIN {}",
        serde_json::json!({
            "kind":kind, "head":head, "row":row, "moving":moving,
            "frame_ms":frame.saturating_duration_since(*START).as_secs_f64()*1000.,
            "top":f32::from(bounds.top()), "bottom":f32::from(bounds.bottom()),
            "height":f32::from(bounds.size.height),
        })
    );
}

pub(super) fn render_chain_header<'a>(
    head: u64,
    entries: impl Iterator<Item = &'a Entry>,
    open: bool,
    connected: bool,
    projection: &crate::api::ContextProjection,
    activity: Option<AnyElement>,
    elapsed: Option<Entity<super::tool_row::ElapsedView>>,
    cx: &mut Context<Chat>,
) -> AnyElement {
    let theme = cx.theme();
    let muted = theme.chat_secondary_foreground;
    // Open chains decorate each member. The collapsed header represents
    // the same logical members, not duplicate progress aliases.
    let summary = summary::summarize(entries, connected, (!open).then_some(projection));
    let excluded = summary.excluded;
    let total = summary.total();
    let status = summary.status;
    h_flex()
        .id(ElementId::NamedInteger("tool-chain".into(), head))
        .font_family(cx.theme().font_family.clone())
        .gap_2()
        .text_sm()
        .min_w_0()
        .chat_disclosure(cx)
        .debug_selector(|| "chat-tool-chain-header".into())
        .child(div().flex_none().child(status.icon(connected)))
        .children(activity)
        .child(
            div()
                .debug_selector(|| "chat-tool-chain-count".into())
                .min_w_0()
                .truncate()
                .child(summary.label()),
        )
        .when(excluded == total, super::projection::dim)
        .when(excluded > 0, |row| {
            row.child(super::projection::marker(format!("Вне контекста последнего запроса: {excluded}. Раскройте цепочку, чтобы увидеть отметки.")))
        })
        .when_some(elapsed, |row, clock| {
            row.child(
                div()
                    .flex_none()
                    .debug_selector(|| "chat-run-seconds".into())
                    .child(clock),
            )
        })
        .child(
            div()
                .flex_none()
                .debug_selector(|| "chat-tool-chain-chevron".into())
                .child(chevron(
                    ElementId::NamedInteger("tool-chain-chevron".into(), head),
                    open,
                    muted,
                    cx,
                )),
        )
        .on_click(cx.listener(move |this, _, _, cx| this.toggle_chain(head, cx)))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::{Role, Transcript};
    use proteus_contracts::domain::{Event, ToolCall};

    fn tool_rows() -> Vec<Entry> {
        let mut transcript = Transcript::default();
        let thread = uuid::Uuid::nil();
        for row in 0..196 {
            transcript.push_user(None, "earlier prompt", vec![]);
            if row != 188 {
                continue;
            }
            for id in ["new-head", "kept-call", "new-tail"] {
                transcript.apply_runtime_owned(
                    thread,
                    Event::ToolCallRequested {
                        call: ToolCall::new(id, "read_file", serde_json::json!({})),
                        parent_call_id: None,
                    },
                );
            }
        }
        transcript.entries().to_vec()
    }

    fn positions(entries: &[Entry]) -> HashMap<u64, usize> {
        entries
            .iter()
            .enumerate()
            .map(|(row, entry)| (entry.key, row))
            .collect()
    }

    #[::core::prelude::v1::test]
    fn splice_rebinds_a_sparse_disclosure_to_a_new_head_then_releases_retired_calls() {
        let mut entries = tool_rows();
        let mut anchors = HashSet::from([entries[190].key]);
        let whole_group = entries[189..192].iter().map(|entry| entry.key).collect();
        reconcile_open(&mut anchors, &entries, &positions(&entries));
        assert_eq!(anchors, whole_group);
        reconcile_open(&mut anchors, &entries[190..], &positions(&entries[190..]));
        assert!(!anchors.contains(&entries[189].key));
        assert_eq!(anchors.len(), 2);
        entries[190].role = Role::Reasoning;
        entries[190].streaming = true;
        entries[190].tool = None;
        entries[191].role = Role::Reasoning;
        entries[191].streaming = true;
        entries[191].tool = None;
        reconcile_open(&mut anchors, &entries, &positions(&entries));
        assert!(anchors.is_empty());
        assert_eq!(anchors.capacity(), 0);
    }

    #[::core::prelude::v1::test]
    fn sparse_disclosure_keeps_an_inspected_single_until_the_next_call_arrives() {
        let rows = tool_rows();
        let mut anchors = HashSet::from([rows[189].key]);
        let initial = &rows[..190];
        reconcile_open(&mut anchors, initial, &positions(initial));
        assert_eq!(anchors, HashSet::from([rows[189].key]));
        reconcile_open(&mut anchors, &rows, &positions(&rows));
        assert_eq!(
            anchors,
            rows[189..192].iter().map(|entry| entry.key).collect()
        );
    }

    #[::core::prelude::v1::test]
    fn duplicate_keys_can_keep_two_separate_groups_open() {
        let mut entries = tool_rows();
        let key = entries[190].key;
        let first_peer = entries[38].key;
        entries[38] = entries[191].clone();
        entries[38].key = first_peer;
        entries[39] = entries[190].clone();
        let mut anchors = HashSet::from([key]);
        reconcile_open(&mut anchors, &entries, &positions(&entries));
        assert_eq!(anchors.len(), 4);
        assert!(anchors.contains(&first_peer));
        assert!(anchors.contains(&entries[189].key));
    }

    #[::core::prelude::v1::test]
    fn a_header_that_loses_ownership_cannot_toggle_a_merged_chain() {
        let mut transcript = Transcript::default();
        let thread = uuid::Uuid::nil();
        for id in ["before-page", "former-head", "last"] {
            transcript.apply_runtime_owned(
                thread,
                Event::ToolCallRequested {
                    call: ToolCall::new(id, "read_file", serde_json::json!({})),
                    parent_call_id: None,
                },
            );
        }
        let entries = transcript.entries();
        let former_head = entries[1].key;

        assert_eq!(chain_from_header(&entries[1..], 0, former_head), Some(0..2));
        assert_eq!(chain_from_header(entries, 1, former_head), None);
        assert_eq!(chain_from_header(entries, 0, entries[0].key), Some(0..3));
    }
}
