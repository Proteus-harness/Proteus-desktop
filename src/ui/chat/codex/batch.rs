//! Join only already-ready, adjacent deltas whose whole bytes fit the existing
//! row and live-tail budgets. Every other event remains an ordered barrier.
use crate::agents::codex::{Delta, DeltaKind, Event};
use crate::transcript::Transcript;
use std::iter::Peekable;
use std::vec::IntoIter;

pub(super) fn coalesce(
    mut first: Event,
    ready: &mut Peekable<IntoIter<Event>>,
    transcript: &Transcript,
    live_headroom: usize,
) -> Event {
    let Event::Delta(Delta {
        kind,
        turn_id,
        id,
        text,
    }) = &mut first
    else {
        return first;
    };
    let key = (*kind, turn_id.as_str(), id.as_str());
    let same_delta = |event: &Event| matches!(event, Event::Delta(delta) if delta.key() == key);
    if !ready.peek().is_some_and(same_delta) {
        return first;
    }
    // Without this proof, an intermediate event could trim/recreate a row,
    // or discard a multibyte character that a later ASCII delta still fits.
    let Some(row_room) =
        transcript.external_delta_capacity(turn_id, id, *kind == DeltaKind::ToolOutput)
    else {
        return first;
    };
    let budget = row_room.min(live_headroom);
    if transcript.entries().len() > 50 || text.len() > budget {
        return first;
    }
    while let Some(Event::Delta(next)) = ready.peek().filter(|event| same_delta(event)) {
        if next.text.len() > budget - text.len() {
            break;
        }
        let Some(Event::Delta(next)) = ready.next() else {
            unreachable!("peeked a compatible delta");
        };
        text.push_str(&next.text);
    }
    first
}

#[cfg(test)]
mod tests;
