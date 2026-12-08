use std::cell::RefCell;
use std::sync::{Arc, Weak};

use proteus_contracts::app_protocol::AppTranscriptTool;

use crate::tool_display::{APPLY_PATCH, patch_line_stats, patch_text};

use super::tool_args;

const MIN_CACHED_BYTES: usize = 4 * 1024;
const CACHE_SLOTS: usize = 64;

/// Cache the counts for recently laid-out long patches. Row keys select a
/// bounded slot; the exact tool version, not the key, validates the counts.
#[derive(Default)]
pub(in crate::ui::chat) struct PatchStats(RefCell<Vec<Option<CachedStats>>>);

struct CachedStats {
    source: Weak<AppTranscriptTool>,
    counts: Option<(usize, usize)>,
}

impl PatchStats {
    pub(super) fn get(&self, key: u64, tool: &Arc<AppTranscriptTool>) -> Option<(usize, usize)> {
        if tool.name != APPLY_PATCH {
            return None;
        }
        let patch = patch_text(tool_args(tool))?;
        if patch.len() < MIN_CACHED_BYTES {
            return patch_line_stats(patch);
        }

        let mut slots = self.0.borrow_mut();
        if slots.is_empty() {
            slots.resize_with(CACHE_SLOTS, || None);
        }
        let slot = &mut slots[key as usize % CACHE_SLOTS];
        if let Some(cached) = slot
            && cached.source.as_ptr() == Arc::as_ptr(tool)
        {
            return cached.counts;
        }
        let counts = patch_line_stats(patch);
        // Tool updates use Arc::make_mut. Weak references invalidate the slot
        // on an update without retaining large argument or result strings.
        *slot = Some(CachedStats {
            source: Arc::downgrade(tool),
            counts,
        });
        counts
    }
}

#[cfg(test)]
mod tests {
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
            body.repeat(MIN_CACHED_BYTES / body.len() + 1),
        )
    }

    #[test]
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

    #[test]
    fn capacity_is_fixed_and_collisions_only_replace_counts() {
        let cache = PatchStats::default();
        let additions = tool(patch("+one\n"));
        let removals = tool(patch("-two\n"));
        let small = tool("*** Add File: test\n+one".to_owned());
        assert_eq!(cache.get(0, &small), Some((1, 0)));
        assert!(cache.0.borrow().is_empty());

        let count = MIN_CACHED_BYTES / "+one\n".len() + 1;
        for key in 0..2 * CACHE_SLOTS as u64 {
            assert_eq!(cache.get(key, &additions), Some((count, 0)));
        }
        assert_eq!(cache.get(CACHE_SLOTS as u64, &removals), Some((0, count)));
        assert_eq!(cache.get(0, &additions), Some((count, 0)));
        assert_eq!(cache.0.borrow().len(), CACHE_SLOTS);
    }
}
