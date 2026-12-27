//! Readable reasoning uses its own append-only stream, never answer splice rules.
use super::{Change, MessageId, Role, Transcript};

impl Transcript {
    pub(super) fn reasoning_text(
        &mut self,
        message_id: MessageId,
        offset: Option<usize>,
        text: &str,
    ) -> Change {
        // Empty deltas never create, extend or settle a reasoning row.
        // Unlike an empty authoritative completion, they don't need to
        // find a resident ID, even if their offset targets older history.
        if offset.is_some() && text.is_empty() {
            return Change::None;
        }
        let blank_completion = offset.is_none() && text.trim_start().is_empty();
        let mut answer = None;
        // Repeated deltas target the same first row, not necessarily the
        // newest duplicate. The hint comes only from that exact match or
        // a new row; prepends, removals and replaced windows discard it.
        let existing = if let Some(index) = self.reasoning_row_hint.filter(|&index| {
            self.entries.get(index).is_some_and(|row| {
                row.role == Role::Reasoning && row.message_id == Some(message_id)
            })
        }) {
            Some(index)
        } else {
            let found = self.entries.iter().enumerate().find_map(|(index, entry)| {
                if entry.message_id != Some(message_id) {
                    return None;
                }
                match entry.role {
                    Role::Reasoning => Some(index),
                    Role::Assistant => {
                        answer.get_or_insert(index);
                        None
                    }
                    _ => None,
                }
            });
            self.reasoning_row_hint = found;
            found
        };
        if let Some(index) = existing {
            if blank_completion {
                return self.remove(index..index + 1);
            }
            let entry = &mut self.entries[index];
            let updated = if let Some(offset) = offset {
                if offset > entry.text.len() || !entry.text.is_char_boundary(offset) {
                    return Change::None;
                }
                let overlap = (entry.text.len() - offset).min(text.len());
                if !text.is_char_boundary(overlap)
                    || !entry.text.is_char_boundary(offset + overlap)
                    || entry.text[offset..offset + overlap] != text[..overlap]
                {
                    return Change::None;
                }
                let missing = &text[overlap..];
                // Core ignores exact retransmissions. They carry no new
                // text and cannot make a settled reasoning row live again.
                if missing.is_empty() {
                    return Change::None;
                }
                entry.text = super::join_text(&entry.text, missing);
                true
            } else if *entry.text == *text {
                false
            } else {
                entry.text = text.into();
                true
            };
            let streaming = offset.is_some();
            if !updated && entry.streaming == streaming {
                return Change::None;
            }
            self.set_streaming(index, streaming);
            return Change::Updated(index);
        }
        if blank_completion || offset.is_some_and(|offset| offset != 0) {
            return Change::None;
        }
        // A provider may disclose reasoning only in the authoritative response.
        // Its display order still precedes the answer sharing this item id.
        let index = answer.unwrap_or(self.entries.len());
        let tail = index == self.entries.len();
        let mut row = self.begin_live_row(Role::Reasoning, Some(message_id), text);
        self.reasoning_row_hint = Some(index);
        row.streaming = offset.is_some();
        // begin_live_row has just cleared every previous streaming flag.
        self.streaming.update(index, row.streaming);
        self.entries.insert(index, row);
        if tail {
            Change::Pushed
        } else {
            self.invalidate_running_tool();
            Change::Spliced {
                start: index,
                removed: 0,
                inserted: 1,
            }
        }
    }
}
