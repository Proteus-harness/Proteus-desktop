//! The same patch is eligible for its summary and its preview. Long rows
//! cache scalar counts; only expanded, visible rows prepare a diff view.
use std::cell::RefCell;
use std::sync::{Arc, Weak};

use gpui_kit::*;
use proteus_contracts::app_protocol::AppTranscriptTool;

use super::{Chat, chain_reveal_key};
use crate::tool_display::{self, patch_line_stats};
use crate::transcript::{Entry, tool_args, tool_chain_key};
use crate::ui::diff::{DiffHeightChanged, DiffView};
use crate::ui::{motion, prefs};

/// The single eligibility rule for rendering and retaining embedded diffs.
pub(super) fn displayed_patch(tool: &AppTranscriptTool) -> Option<&str> {
    (tool.name == tool_display::APPLY_PATCH)
        .then(|| tool_display::patch_text(tool_args(tool)))
        .flatten()
}

pub(super) struct PreparedDiff {
    view: Entity<DiffView>,
    // Transcript updates go through Arc::make_mut. A weak reference detects a
    // changed payload without keeping its arguments and result alive.
    source: Weak<AppTranscriptTool>,
}

impl PreparedDiff {
    pub(super) fn release_syntax(&self, cx: &mut App) {
        self.view.update(cx, |view, _| view.release_syntax());
    }

    fn matches_source(&self, tool: &AppTranscriptTool) -> bool {
        std::ptr::eq(self.source.as_ptr(), tool)
    }

    /// A stable row key can survive an authoritative replacement of its tool.
    /// Preserve fold/scroll state for valid patch views, not their dead documents.
    pub(super) fn relevant_to(&self, entry: &Entry) -> bool {
        entry
            .tool
            .as_deref()
            .is_some_and(|tool| self.matches_source(tool) || displayed_patch(tool).is_some())
    }

    pub(super) fn view_for_patch(
        &self,
        tool: &AppTranscriptTool,
        patch: &str,
        cx: &App,
    ) -> Option<Entity<DiffView>> {
        // A closing disclosure still renders, but is no longer prepared.
        // Keep its old view only when it represents the current patch.
        (self.matches_source(tool) || self.view.read(cx).matches_patch_source(patch))
            .then(|| self.view.clone())
    }
}

impl Chat {
    pub(super) fn prepare_tool_diffs(&mut self, cx: &mut Context<Self>) {
        // Folding retains diff entities, but needs no source preparation.
        if self.expanded.is_empty() {
            return;
        }
        let compact = prefs::visual(cx).view.compact_tools;
        let entries = super::displayed(self.codex.as_ref(), &self.history, &self.session).entries();
        let mut patches: Vec<_> = self
            .expanded
            .iter()
            .filter_map(|&key| {
                let row = self.row_of(key)?;
                let tool = entries[row].tool.as_ref()?;
                let prepared = self.tool_diffs.get(&key);
                if prepared.is_some_and(|diff| diff.matches_source(tool)) {
                    return None;
                }
                let patch = displayed_patch(tool)?;
                Some((row, key, patch, tool))
            })
            .collect();
        patches.sort_unstable_by_key(|&(row, ..)| row);
        let mut group_end = 0;
        let mut group_visible = true;
        for (row, key, patch, tool) in patches {
            // Inspect each relevant run once. Closing motion still draws
            // the bodies through render_run.
            if row >= group_end {
                let chain = self.chain_at(row, compact);
                group_end = chain.as_ref().map_or(row + 1, |chain| chain.end);
                group_visible = chain.is_none_or(|chain| {
                    let head = tool_chain_key(entries, &chain);
                    let open = self.chain_open(head);
                    open || motion::moving(&chain_reveal_key(cx.entity_id(), head), open, cx)
                });
            }
            if !group_visible {
                continue;
            }
            if let Some(diff) = self.tool_diffs.get_mut(&key) {
                diff.view
                    .update(cx, |view, cx| view.set_patch(patch, &[], cx));
                diff.source = Arc::downgrade(tool);
            } else {
                let view = cx.new(|cx| DiffView::embedded(patch, Vec::new(), cx));
                cx.subscribe(
                    &view,
                    move |this, _, event: &DiffHeightChanged, cx| match event {
                        DiffHeightChanged::Layout => this.remeasure_row(key, cx),
                        DiffHeightChanged::UserChange { animated } => {
                            this.toggled_row(key, *animated, cx)
                        }
                    },
                )
                .detach();
                let source = Arc::downgrade(tool);
                self.tool_diffs.insert(key, PreparedDiff { view, source });
            }
        }
    }
}

pub(super) const MEASURE_CACHE_MIN_BYTES: usize = 4 * 1024;
const CACHE_SLOTS: usize = 64;

/// A bounded cache of display scalars, never of tool payload or authority.
/// Row keys select a slot; only the exact immutable tool revision validates it.
pub(super) struct ToolScalarCache<T, const SLOTS: usize>(Vec<Option<Sample<T>>>);

struct Sample<T> {
    source: Weak<AppTranscriptTool>,
    value: T,
}

impl<T, const SLOTS: usize> Default for ToolScalarCache<T, SLOTS> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: Copy, const SLOTS: usize> ToolScalarCache<T, SLOTS> {
    pub(super) fn measure(
        &mut self,
        key: u64,
        tool: &Arc<AppTranscriptTool>,
        compute: impl FnOnce() -> T,
    ) -> T {
        if self.0.is_empty() {
            self.0.resize_with(SLOTS, || None);
        }
        let slot = &mut self.0[key as usize % SLOTS];
        if let Some(cached) = slot
            && cached.source.as_ptr() == Arc::as_ptr(tool)
        {
            return cached.value;
        }
        let value = compute();
        // Arc::make_mut dissociates the weak handle on an edit. A retired
        // allocation cannot be recycled under a cached handle.
        *slot = Some(Sample {
            source: Arc::downgrade(tool),
            value,
        });
        value
    }
}

#[derive(Default)]
pub(super) struct PatchStats(RefCell<ToolScalarCache<Option<(usize, usize)>, CACHE_SLOTS>>);

impl PatchStats {
    pub(super) fn get(&self, key: u64, tool: &Arc<AppTranscriptTool>) -> Option<(usize, usize)> {
        let patch = displayed_patch(tool)?;
        if patch.len() < MEASURE_CACHE_MIN_BYTES {
            return patch_line_stats(patch);
        }

        self.0
            .borrow_mut()
            .measure(key, tool, || patch_line_stats(patch))
    }
}

#[cfg(test)]
mod tests {
    use crate::tool_display::APPLY_PATCH;
    use serde_json::{Value, json};

    use super::*;

    fn tool(patch: String) -> Arc<AppTranscriptTool> {
        Arc::new(AppTranscriptTool {
            parent_call_id: None,
            terminal: None,
            call_id: "one".to_owned(),
            name: APPLY_PATCH.to_owned(),
            args: json!({"patch": patch}),
            effective_args: None,
            status: "done".to_owned(),
            result: None,
            metadata: Value::Null,
        })
    }

    fn patch(body: &str) -> String {
        format!(
            "*** Begin Patch\n*** Update File: file\n@@\n{}\n*** End Patch",
            body.repeat(MEASURE_CACHE_MIN_BYTES / body.len() + 1),
        )
    }

    #[::core::prelude::v1::test]
    fn takes_new_effective_arguments_for_the_same_row() {
        let cache = PatchStats::default();
        let mut tool = tool(patch("+one\n"));
        let original = cache.get(12, &tool).unwrap();
        assert!(original.0 > 0);
        assert_eq!(original.1, 0);
        assert_eq!(cache.get(12, &tool), Some(original));
        assert_eq!(Arc::strong_count(&tool), 1);

        Arc::make_mut(&mut tool).effective_args = Some(json!({"input": patch("-two\n")}));
        assert_eq!(cache.get(12, &tool), Some((0, original.0)));
        Arc::make_mut(&mut tool).effective_args = Some(json!({"patch": ""}));
        assert_eq!(cache.get(12, &tool), None);
    }

    #[::core::prelude::v1::test]
    fn capacity_is_fixed_and_collisions_only_replace_counts() {
        let cache = PatchStats::default();
        let additions = tool(patch("+one\n"));
        let removals = tool(patch("-two\n"));
        let small = tool("*** Add File: test\n+one".to_owned());
        assert_eq!(cache.get(0, &small), Some((1, 0)));
        assert!(cache.0.borrow().0.is_empty());

        let count = MEASURE_CACHE_MIN_BYTES / "+one\n".len() + 1;
        for key in 0..2 * CACHE_SLOTS as u64 {
            assert_eq!(cache.get(key, &additions), Some((count, 0)));
        }
        assert_eq!(cache.get(CACHE_SLOTS as u64, &removals), Some((0, count)));
        assert_eq!(cache.get(0, &additions), Some((count, 0)));
        assert_eq!(cache.0.borrow().0.len(), CACHE_SLOTS);
    }
}
