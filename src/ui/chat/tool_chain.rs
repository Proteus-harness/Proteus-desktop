//! A folded run of tool calls: one line with the count, the distinct actions
//! and the most urgent status; a click shows every call again.

use std::ops::Range;

use gpui_kit::component::*;
use gpui_kit::*;

use super::Chat;
use super::tool_row::status_icon;
use crate::transcript::{Entry, tool_chain};
use crate::ui::fade::faded;
use crate::ui::kit::Pressable as _;
use crate::ui::motion::{self, chevron};

mod summary;

impl Chat {
    pub(super) fn chain_open(&self, head: u64) -> bool {
        self.open_chains.contains(&head)
    }

    fn toggle_chain(&mut self, head: u64, cx: &mut Context<Self>) {
        let open = !self.open_chains.remove(&head);
        if open {
            self.open_chains.insert(head);
        }
        let rows = self
            .row_of(head)
            .and_then(|row| tool_chain(self.display_transcript().entries(), row));
        if let Some(rows) = rows {
            // Keep descendants intact while the group animates closed.
            if open && (!self.expanded.is_empty() || !self.full_blocks.is_empty()) {
                let keys: Vec<_> = self.display_transcript().entries()[rows.clone()]
                    .iter()
                    .map(|entry| entry.key)
                    .filter(|key| self.expanded.contains(key) || self.full_blocks.contains_key(key))
                    .collect();
                for key in keys {
                    self.expanded.remove(&key);
                    self.full_blocks.remove(&key);
                }
            }
            let reveal = chain_reveal_key(cx.entity_id(), head);
            let animated = motion::moves(cx) && !cx.reduce_motion();
            motion::toggled_in(self.thread_view.entity_id(), reveal, open, cx);
            self.scroller.update(cx, |scroller, cx| {
                scroller.tool_chain_toggled(rows, open, animated, cx)
            });
        }
        cx.notify();
    }

    /// Folded run around `ix`, when compact chains are on.
    pub(super) fn chain_at(&self, ix: usize, compact: bool) -> Option<Range<usize>> {
        compact
            .then(|| tool_chain(self.display_transcript().entries(), ix))
            .flatten()
    }
}

pub(super) fn chain_reveal_key(chat: EntityId, head: u64) -> SharedString {
    format!("tool-chain-{chat}-{head}").into()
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

pub(super) fn render_chain_header(
    head: u64,
    entries: &[Entry],
    open: bool,
    connected: bool,
    cx: &mut Context<Chat>,
) -> AnyElement {
    let theme = cx.theme();
    let muted = theme.chat_secondary_foreground;
    let summary::Summary {
        count,
        status,
        labels,
        elapsed,
    } = summary::summarize(entries, !open && connected);
    let weak = cx.entity().downgrade();
    h_flex()
        .id(ElementId::NamedInteger("tool-chain".into(), head))
        .font_family(cx.theme().font_family.clone())
        .gap_2()
        .text_sm()
        .min_w_0()
        .chat_disclosure(cx)
        .child(status_icon(status, connected))
        .child(
            h_flex()
                .min_w_0()
                .child(div().flex_none().child(format!("Инструменты · {}", count)))
                .children(elapsed),
        )
        .child(
            h_flex()
                .min_w_0()
                .gap_2()
                .overflow_hidden()
                .children(labels.into_iter().map(|(name, count)| {
                    let display_name = crate::tool_display::display_name(name);
                    let label = if count == 1 {
                        display_name.to_owned()
                    } else {
                        format!("{display_name} ×{count}")
                    };
                    super::tool_hint::group(
                        div()
                            .id(SharedString::from(format!("tool-chain-name-{head}-{name}")))
                            .flex_initial()
                            .min_w_0()
                            .child(faded(label)),
                        weak.clone(),
                        head,
                        name.to_owned(),
                    )
                })),
        )
        .child(chevron(
            ElementId::NamedInteger("tool-chain-chevron".into(), head),
            open,
            muted,
            cx,
        ))
        .on_click(cx.listener(move |this, _, _, cx| this.toggle_chain(head, cx)))
        .into_any_element()
}
