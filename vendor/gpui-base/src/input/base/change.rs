use std::fmt::Debug;

use crate::input::Selection;

/// One text replacement, in the coordinates of the document as it stood
/// immediately before the replacement was applied.
#[derive(Debug, PartialEq, Clone)]
pub(super) struct Change {
    pub(super) token_delta: Option<Box<super::inline_tokens::TokenDelta>>,
    pub(crate) old_range: Selection,
    pub(crate) old_text: String,
    pub(crate) new_range: Selection,
    pub(crate) new_text: String,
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
            old_text: old_text.into(),
            new_range: new_range.into(),
            new_text: new_text.to_string(),
        }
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
}
