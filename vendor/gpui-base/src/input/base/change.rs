use std::{ops::Deref, sync::Arc};

use crate::input::Selection;

// Keep ordinary keystrokes and even a full 1,000-key ASCII run free of
// reference counting. For larger edits, replay can share the bytes.
const MIN_SHARED_BYTES: usize = 1024;

#[derive(Debug, Clone)]
pub(super) enum ChangeText {
    Owned(String),
    // Arc<String>, not Arc<str>: move the String header without copying the
    // removed text that the caller already extracted from the rope.
    Shared(Arc<String>),
}

impl ChangeText {
    fn new(text: String) -> Self {
        if text.len() < MIN_SHARED_BYTES {
            Self::Owned(text)
        } else {
            Self::Shared(Arc::new(text))
        }
    }

    /// Coalescing may rewrite the last character rather than just append.
    pub(super) fn replace_suffix(&mut self, start: usize, suffix: &str) {
        let text = match self {
            Self::Owned(text) => text,
            Self::Shared(text) => Arc::make_mut(text),
        };
        text.truncate(start);
        text.push_str(suffix);

        // A run of small edits can itself become large enough to share.
        if let Self::Owned(text) = self
            && text.len() >= MIN_SHARED_BYTES
        {
            *self = Self::Shared(Arc::new(std::mem::take(text)));
        }
    }
}

impl Deref for ChangeText {
    type Target = str;

    fn deref(&self) -> &str {
        match self {
            Self::Owned(text) => text,
            Self::Shared(text) => text,
        }
    }
}

// A suffix rewrite can shorten shared text. No-op detection must compare
// contents, not storage variants.
impl<T: Deref<Target = str>> PartialEq<T> for ChangeText {
    fn eq(&self, other: &T) -> bool {
        self.deref() == other.deref()
    }
}

/// One text replacement, in the coordinates of the document as it stood
/// immediately before the replacement was applied.
#[derive(Debug, PartialEq, Clone)]
pub(super) struct Change {
    pub(super) token_delta: Option<Box<super::inline_tokens::TokenDelta>>,
    pub(crate) old_range: Selection,
    pub(super) old_text: ChangeText,
    pub(crate) new_range: Selection,
    pub(super) new_text: ChangeText,
}

impl Change {
    pub(super) fn new(
        old_range: impl Into<Selection>,
        old_text: impl Into<String>,
        new_range: impl Into<Selection>,
        new_text: &str,
    ) -> Self {
        Self {
            token_delta: None,
            old_range: old_range.into(),
            old_text: ChangeText::new(old_text.into()),
            new_range: new_range.into(),
            new_text: ChangeText::new(new_text.to_owned()),
        }
    }

    pub(super) fn is_large_deletion(&self) -> bool {
        matches!(self.old_text, ChangeText::Shared(_)) && self.new_text.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_existing_removed_text_allocation() {
        let removed = "Строка с данными 🦀\r\n".repeat(4096);
        let bytes = removed.as_ptr();
        let end = removed.len();
        let change = Change::new(0..end, removed, 0..0, "");
        assert_eq!(change.old_text.as_ptr(), bytes);
        assert_eq!(change.old_range.end, end);
        assert!(change.new_text.is_empty());
    }

    #[test]
    fn a_growing_run_becomes_shared_and_rewrites_leave_clones_intact() {
        let mut run = ChangeText::new("a".repeat(MIN_SHARED_BYTES - 1));
        assert!(matches!(run, ChangeText::Owned(_)));
        run.replace_suffix(MIN_SHARED_BYTES - 1, "é");
        let snapshot = run.clone();
        assert_eq!(run.as_ptr(), snapshot.as_ptr());

        run.replace_suffix(MIN_SHARED_BYTES - 1, "");
        assert!(snapshot.ends_with('é'));
        assert_eq!(run, ChangeText::new("a".repeat(MIN_SHARED_BYTES - 1)));
    }
}
