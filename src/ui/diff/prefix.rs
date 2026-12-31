//! A progressive Git page publishes complete file blocks before the later
//! requests finish. Reuse a parsed prefix only when both source documents
//! certify those exact blocks and the supplemental metadata still agrees.

use crate::diff::{File, FileInfo};
use std::sync::Arc;

pub(super) struct Reused {
    pub files: Vec<Arc<File>>,
    pub bytes: usize,
    pub info: Vec<FileInfo>,
}

const MIN_BYTES: usize = 128 * 1024;

#[inline]
pub(super) fn reuse(
    old_source: &str,
    new_source: &str,
    previous: &[Arc<File>],
    old_info: &[FileInfo],
    info: &[FileInfo],
) -> Option<Reused> {
    // Git pages contain at most 40 files. Other producers can use arbitrary
    // formats or metadata lists: leave them on the ordinary parser.
    if old_source.len().min(new_source.len()) < MIN_BYTES
        || previous.len().max(old_info.len()).max(info.len()) > 128
    {
        return None;
    }
    reuse_large(old_source, new_source, previous, old_info, info)
}

#[inline(never)]
fn reuse_large(
    mut old_source: &str,
    mut new_source: &str,
    previous: &[Arc<File>],
    old_info: &[FileInfo],
    info: &[FileInfo],
) -> Option<Reused> {
    let mut count = 0;
    let mut bytes = 0;
    for file in previous {
        let block = file.patch.as_str();
        // Only Git headers unconditionally start a file and reset parser
        // state. Empty/supplemental cards have no such raw block. "Changes"
        // can be the parser's substitute for an originally empty path.
        if !block.starts_with("diff --git ") || file.path == "Changes" {
            break;
        }
        // Check the live bytes first: changed-first refreshes should not
        // walk the old source's otherwise identical block.
        let Some(new_rest) = new_source.strip_prefix(block) else {
            break;
        };
        let Some(old_rest) = old_source.strip_prefix(block) else {
            break;
        };
        // Both source inputs must contain the entire unmodified block.
        // This excludes clipboard blocks with omitted internal markers,
        // mid-line continuations and boundaries dependent on parser state.
        let boundary = |rest: &str| {
            rest.is_empty() || (block.ends_with('\n') && rest.starts_with("diff --git "))
        };
        if !boundary(old_rest) || !boundary(new_rest) {
            break;
        }
        let matching = |meta: &&FileInfo| meta.path == file.path;
        if !old_info
            .iter()
            .filter(matching)
            .eq(info.iter().filter(matching))
        {
            break;
        }
        count += 1;
        bytes += block.len();
        old_source = old_rest;
        new_source = new_rest;
    }
    if bytes < MIN_BYTES {
        return None;
    }
    let files = previous[..count].to_vec();
    // Metadata for a repeated path belongs to its FIRST parsed file. All
    // matching records were already applied in the unchanged prefix; don't
    // let the independent suffix parser apply them to a later duplicate.
    let info = info
        .iter()
        .filter(|meta| !files.iter().any(|file| file.path == meta.path))
        .cloned()
        .collect();
    Some(Reused { files, bytes, info })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(path: &str, contents: &str) -> String {
        format!("diff --git a/{path} b/{path}\n@@ -0,0 +1 @@\n+{contents}\n")
    }

    fn parse(text: &Arc<String>, info: &[FileInfo]) -> Vec<Arc<File>> {
        crate::diff::parse_shared(text, info)
            .into_iter()
            .map(Arc::new)
            .collect()
    }

    fn note(path: &str, status: &str, message: Option<&str>) -> FileInfo {
        FileInfo {
            path: path.into(),
            status: status.into(),
            message: message.map(str::to_owned),
        }
    }

    #[test]
    fn progressive_prefix_is_exact_and_keeps_duplicate_path_metadata_on_the_first_file() {
        let a = block("a.rs", &"a".repeat(128 * 1024));
        let b = block("a.rs", "later occurrence");
        let c = block("c.rs", "new file");
        let old = Arc::new(a.clone());
        let next = Arc::new(format!("{a}{b}{c}"));
        let old_info = [
            note("a.rs", "modified", None),
            note("c.rs", "added", Some("loading")),
        ];
        let next_info = [note("a.rs", "modified", None), note("c.rs", "added", None)];
        let previous = parse(&old, &old_info);
        let mut prefix = reuse(&old, &next, &previous, &old_info, &next_info).unwrap();
        assert_eq!(prefix.bytes, a.len());
        assert_eq!(prefix.files.len(), 1);
        assert!(Arc::ptr_eq(&prefix.files[0], &previous[0]));
        assert_eq!(prefix.info, [next_info[1].clone()]);
        prefix.files.extend(
            crate::diff::parse(&next[prefix.bytes..], &prefix.info)
                .into_iter()
                .map(Arc::new),
        );
        assert_eq!(prefix.files, parse(&next, &next_info));

        let changed = [note("a.rs", "deleted", None), next_info[1].clone()];
        assert!(reuse(&old, &next, &previous, &old_info, &changed).is_none());
    }

    #[test]
    fn noncontiguous_clipboard_blocks_and_nongit_boundaries_cannot_certify() {
        let block = block("a.rs", &"x".repeat(128 * 1024));
        let marked = Arc::new(block.replacen("\n+", "\n*** End of File\n+", 1));
        let previous = parse(&marked, &[]);
        assert_eq!(previous[0].patch.as_str(), block);
        assert!(reuse(&marked, &block, &previous, &[], &[]).is_none());

        let exact = Arc::new(block.clone());
        let previous = parse(&exact, &[]);
        for suffix in ["*** Update File: z\n+item\n", "--- a/x\n+++ b/x\n", "\n"] {
            assert!(reuse(&exact, &format!("{block}{suffix}"), &previous, &[], &[]).is_none());
        }
    }

    #[test]
    fn mounted_document_keeps_prefix_width_and_raw_copy_through_progressive_refresh() {
        use super::super::DiffView;
        use gpui_kit::*;

        let a = block("a.rs", &"a".repeat(128 * 1024));
        let b = block("b.rs", "completed");
        let initial = Arc::new(a.clone());
        let next = Arc::new(format!("{a}{b}"));
        let initial_info = vec![
            note("a.rs", "modified", None),
            note("b.rs", "modified", Some("loading")),
        ];
        let next_info = [
            note("a.rs", "modified", None),
            note("b.rs", "modified", None),
        ];

        let app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::theme::init(cx);
            crate::ui::prefs::init_in_memory(cx);
            let view = cx.new(|cx| DiffView::new(initial.clone(), initial_info, cx));
            view.update(cx, |view, cx| {
                let old = Arc::clone(&view.files[0]);
                let width = |file: &File| px(file.patch.as_str().len() as f32);
                let font = Font::default();
                assert!(view.measured.measure(&font, px(12.), &view.files, width));
                let old_width = view.measured.get(0);

                view.set_document_patch(&next, &next_info, cx);
                assert_eq!(view.files, parse(&next, &next_info));
                assert!(Arc::ptr_eq(&view.files[0], &old));
                assert_eq!(view.measured.get(0), old_width);
                assert_eq!(view.measured.get(1), px(0.));
                assert_eq!(view.patch.as_str(), next.as_str());
            });
        });
    }
}
