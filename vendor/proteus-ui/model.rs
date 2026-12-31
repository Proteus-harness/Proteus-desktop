//! Model catalog search shared by Desktop and the phone's headless projection.
//! Adapted from Zed: crates/picker/src/picker.rs (query matching).

/// Every folded word must occur in either the label or its group. Reuse the
/// ASCII scratch and the last group across one pass, never across catalogs.
pub(crate) fn matches_terms<'a>(
    terms: &[impl AsRef<str>],
    label: &str,
    group: Option<&'a str>,
    ascii: &mut String,
    folded_group: &mut Option<(&'a str, String)>,
) -> bool {
    if terms.is_empty() {
        return true;
    }
    let unicode;
    let folded: &str = if label.is_ascii() {
        ascii.clear();
        ascii.push_str(label);
        ascii.make_ascii_lowercase();
        ascii
    } else {
        // Whole-string folding matters for contextual characters (final sigma).
        unicode = label.to_lowercase();
        &unicode
    };
    terms.iter().all(|term| {
        let term = term.as_ref();
        if folded.contains(term) {
            return true;
        }
        let Some(group) = group else { return false };
        if folded_group.as_ref().is_none_or(|(name, _)| *name != group) {
            *folded_group = Some((group, group.to_lowercase()));
        }
        folded_group
            .as_ref()
            .is_some_and(|(_, heading)| heading.contains(term))
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn words_can_cross_group_and_label_but_not_rows() {
        let mut ascii = String::new();
        let mut group = None;
        let mut matches = |name: &str, heading| {
            super::matches_terms(
                &["cloud", "οσa", "gpt"],
                name,
                heading,
                &mut ascii,
                &mut group,
            )
        };
        assert!(matches("GPT ΟΣA", Some("Cloud")));
        assert!(!matches("GPT", Some("Cloud")));
        assert!(matches("GPT", Some("Cloud ΟΣA")));
        assert!(!matches("GPT", None));
    }
}
