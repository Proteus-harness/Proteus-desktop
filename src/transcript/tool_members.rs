//! Logical members of a tool run. Clients decide its boundaries and omit
//! hidden aliases before counting. A streaming summary already counts.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ToolMembers {
    pub(crate) visible: usize,
    pub(crate) summaries: usize,
}

/// A projected chain already has an owner, even if a clipped window
/// only shows its summaries. A singleton needs no extra disclosure.
pub(crate) fn show_chain_header(visible: usize) -> bool {
    visible > 1
}

impl ToolMembers {
    /// Returns whether this candidate run can fold. Once true, a caller
    /// interested only in the fold can stop before counting the whole run.
    pub(crate) fn push(&mut self, is_summary: bool) -> bool {
        self.visible += 1;
        self.summaries += usize::from(is_summary);
        self.folded()
    }

    /// Child cards count as calls; summaries participate but are not calls.
    pub(crate) fn calls(self) -> usize {
        self.visible - self.summaries
    }

    fn folded(self) -> bool {
        show_chain_header(self.visible) && self.calls() != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projected_chain_needs_two_visible_members() {
        assert!(!show_chain_header(0));
        assert!(!show_chain_header(1));
        assert!(show_chain_header(2));
    }

    #[test]
    fn a_fold_needs_a_call_and_another_visible_member_in_either_order() {
        let mut members = ToolMembers::default();
        assert!(!members.folded());
        for _ in 0..3 {
            assert!(!members.push(true));
        }
        assert!(members.push(false));
        assert_eq!((members.calls(), members.summaries), (1, 3));

        for summary in [false, true] {
            let mut members = ToolMembers::default();
            assert!(!members.push(false));
            assert!(members.push(summary));
            assert_eq!(members.calls(), if summary { 1 } else { 2 });
        }
    }
}
