//! Join only already-ready, adjacent deltas whose whole bytes fit the existing
//! row and live-tail budgets. Every other event remains an ordered barrier.
use crate::agents::codex::Event;
use crate::transcript::Transcript;
use std::iter::Peekable;
use std::vec::IntoIter;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Reasoning,
    Tool,
}

fn delta(event: &Event) -> Option<(Kind, &str, &str, &str)> {
    match event {
        Event::TextDelta { id, turn_id, delta } => Some((Kind::Text, turn_id, id, delta)),
        Event::ReasoningDelta { id, turn_id, delta } => Some((Kind::Reasoning, turn_id, id, delta)),
        Event::ToolOutputDelta { id, turn_id, delta } => Some((Kind::Tool, turn_id, id, delta)),
        _ => None,
    }
}

pub(super) fn coalesce(
    mut first: Event,
    ready: &mut Peekable<IntoIter<Event>>,
    transcript: &Transcript,
    live_headroom: usize,
) -> Event {
    let Some((kind, turn, id, text)) = delta(&first) else {
        return first;
    };
    if !ready
        .peek()
        .and_then(delta)
        .is_some_and(|(next_kind, next_turn, next_id, _)| {
            (kind, turn, id) == (next_kind, next_turn, next_id)
        })
    {
        return first;
    }
    // Without this proof, an intermediate event could trim/recreate a row,
    // or discard a multibyte character that a later ASCII delta still fits.
    let Some(row_room) = transcript.external_delta_capacity(turn, id, kind == Kind::Tool) else {
        return first;
    };
    let budget = row_room.min(live_headroom);
    if transcript.entries().len() > 50 || text.len() > budget {
        return first;
    }
    let mut bytes = text.len();
    while let Some(next) = ready.peek() {
        let Some((kind, turn, id, _)) = delta(&first) else {
            unreachable!("first remains a delta");
        };
        let Some((next_kind, next_turn, next_id, next_text)) = delta(next) else {
            break;
        };
        if (kind, turn, id) != (next_kind, next_turn, next_id) || next_text.len() > budget - bytes {
            break;
        }
        bytes += next_text.len();
        let next = ready.next().expect("peeked delta");
        match (&mut first, next) {
            (Event::TextDelta { delta, .. }, Event::TextDelta { delta: tail, .. })
            | (Event::ReasoningDelta { delta, .. }, Event::ReasoningDelta { delta: tail, .. })
            | (Event::ToolOutputDelta { delta, .. }, Event::ToolOutputDelta { delta: tail, .. }) => {
                delta.push_str(&tail);
            }
            _ => unreachable!("matching delta kinds"),
        }
    }
    first
}

#[cfg(test)]
mod tests;
