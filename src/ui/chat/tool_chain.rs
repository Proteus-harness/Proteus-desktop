//! A tool chain shows its count and most urgent status in the header. A
//! collapsed live tail uses the same line for the current activity caption.

use std::collections::HashSet;
use std::ops::Range;

use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Chat, chain_reveal_key};
use crate::transcript::{Entry, tool_chain, tool_chain_key};
use crate::ui::kit::Pressable as _;
use crate::ui::motion::{self, chevron};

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
        set_open(&mut self.open_chains, &entries[rows.clone()], open);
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
pub(super) fn set_open(anchors: &mut HashSet<u64>, rows: &[Entry], open: bool) {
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
pub(super) fn reconcile_open(anchors: &mut HashSet<u64>, entries: &[Entry]) {
    if anchors.is_empty() {
        return;
    }
    let previous = std::mem::take(anchors);
    let mut row = 0;
    while row < entries.len() {
        if previous.contains(&entries[row].key)
            && let Some(rows) = crate::transcript::tool_run(entries, row)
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
    let mut excluded = 0;
    let mut total = 0;
    let summary = summary::summarize(
        entries.inspect(|entry| {
            total += 1;
            excluded += usize::from(!open && projection.excludes(entry));
        }),
        connected,
    );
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
    use super::chain_from_header;
    use crate::transcript::Transcript;
    use proteus_contracts::domain::{Event, ToolCall};

    #[test]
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
