use std::{
    cell::RefCell,
    ops::Range,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use gpui::{HighlightStyle, SharedString, Task};
use gpui_base::input::{
    EditorState, FoldRange, HighlightStyleResolver, InputEdit as BaseInputEdit, InputHighlighter,
    InputHighlighterFactory,
};
use ropey::Rope;
use tree_sitter::{InputEdit, ParseOptions, Point};

use super::{LanguageRegistry, SyntaxHighlighter, highlighter::parse_input_bytes};

pub(crate) fn input_highlighter_factory() -> InputHighlighterFactory {
    Rc::new(|language| {
        LanguageRegistry::singleton().has_parser(language).then(|| {
            Box::new(TreeSitterInputHighlighter::new(language)) as Box<dyn InputHighlighter>
        })
    })
}

const SYNC_PARSE_TIMEOUT: Duration = Duration::from_millis(2);
const SYNC_PARSE_MAX_BYTES: usize = 256 * 1024;
const PARSE_DEBOUNCE: Duration = Duration::from_millis(150);

struct TreeSitterInputHighlighter {
    inner: Rc<RefCell<SyntaxHighlighter>>,
    parse_task: Rc<RefCell<Option<Task<()>>>>,
}

impl TreeSitterInputHighlighter {
    fn new(language: &str) -> Self {
        Self {
            inner: Rc::new(RefCell::new(SyntaxHighlighter::new(language))),
            parse_task: Rc::new(RefCell::new(None)),
        }
    }

    /// Settle after the edits reached the tree: drop a pending background
    /// parse when the synchronous one `completed`, or schedule one for `text`.
    fn finish_update(
        &mut self,
        completed: bool,
        text: &Rope,
        folding: bool,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<EditorState>,
    ) {
        if completed {
            self.parse_task.borrow_mut().take();
            return;
        }

        let highlighter = self.inner.clone();
        let parse_task = self.parse_task.clone();
        let language = highlighter.borrow().language().clone();
        let old_tree = highlighter.borrow().tree().cloned();
        let injection_data = highlighter.borrow().injection_parse_data();
        let text = text.clone();
        let text_for_apply = text.clone();
        let cancel = Arc::new(AtomicBool::new(false));

        let task = cx.spawn_in(window, async move |entity, cx| {
            struct CancelOnDrop(Arc<AtomicBool>);
            impl Drop for CancelOnDrop {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Relaxed);
                }
            }
            let _cancel_guard = CancelOnDrop(cancel.clone());
            cx.background_executor().timer(PARSE_DEBOUNCE).await;

            let parse_cancel = cancel.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let (mut parser, grammar) =
                        LanguageRegistry::singleton().parser(&language).ok()?;
                    parser.set_language(&grammar).ok()?;
                    let mut progress = |_: &tree_sitter::ParseState| {
                        if parse_cancel.load(Ordering::Relaxed) {
                            std::ops::ControlFlow::Break(())
                        } else {
                            std::ops::ControlFlow::Continue(())
                        }
                    };
                    let options = ParseOptions::new().progress_callback(&mut progress);
                    let tree = parser.parse_with_options(
                        &mut |offset, _| parse_input_bytes(&text, offset),
                        old_tree.as_ref(),
                        Some(options),
                    )?;
                    if parse_cancel.load(Ordering::Relaxed) {
                        return None;
                    }
                    let is_cancelled = || parse_cancel.load(Ordering::Relaxed);
                    let injections = match injection_data {
                        Some(data) => SyntaxHighlighter::compute_injection_layers_cancellable(
                            data,
                            &tree,
                            &text,
                            &is_cancelled,
                        )?,
                        None => Vec::new(),
                    };
                    let folds = if folding {
                        extract_fold_ranges_in_range_cancellable(
                            &tree,
                            0..usize::MAX,
                            Some(&is_cancelled),
                        )?
                    } else {
                        Vec::new()
                    };
                    if is_cancelled() {
                        return None;
                    }
                    Some((tree, injections, folds))
                })
                .await;

            if let Some((tree, injections, folds)) = result {
                highlighter
                    .borrow_mut()
                    .apply_background_tree(tree, &text_for_apply, injections);
                let _ = entity.update(cx, |state, cx| {
                    state.apply_highlighter_fold_candidates(folds, cx);
                });
            }
        });
        parse_task.borrow_mut().replace(task);
    }
}

impl SyntaxHighlighter {
    pub(crate) fn update_input(
        &mut self,
        edit: Option<BaseInputEdit>,
        text: &Rope,
        timeout: Option<Duration>,
    ) -> bool {
        self.update(edit.map(to_tree_sitter_edit), text, timeout)
    }
}

impl InputHighlighter for TreeSitterInputHighlighter {
    fn language(&self) -> SharedString {
        self.inner.borrow().language().clone()
    }

    fn update(
        &mut self,
        edit: Option<BaseInputEdit>,
        text: &Rope,
        folding: bool,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<EditorState>,
    ) {
        let edit = edit.map(to_tree_sitter_edit);
        let completed = {
            let mut highlighter = self.inner.borrow_mut();
            if text.len() > SYNC_PARSE_MAX_BYTES {
                highlighter.edit_tree(edit, text);
                false
            } else {
                highlighter.update(edit, text, Some(SYNC_PARSE_TIMEOUT))
            }
        };
        self.finish_update(completed, text, folding, window, cx);
    }

    fn update_batch(
        &mut self,
        edits: &[(BaseInputEdit, Rope)],
        folding: bool,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<EditorState>,
    ) {
        let Some((_, text)) = edits.last() else {
            return;
        };
        let edits: Vec<InputEdit> = edits
            .iter()
            .map(|(edit, _)| to_tree_sitter_edit(*edit))
            .collect();
        let completed = {
            let mut highlighter = self.inner.borrow_mut();
            if text.len() > SYNC_PARSE_MAX_BYTES {
                for edit in edits {
                    highlighter.edit_tree(Some(edit), text);
                }
                false
            } else {
                highlighter.update_edits(&edits, text, Some(SYNC_PARSE_TIMEOUT))
            }
        };
        self.finish_update(completed, text, folding, window, cx);
    }

    fn styles(
        &self,
        range: &Range<usize>,
        resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        self.inner.borrow().styles(range, resolver)
    }
    fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
        self.inner
            .borrow()
            .tree()
            .map(extract_fold_ranges)
            .unwrap_or_default()
    }

    fn fold_ranges_for_edit(&self, range: Range<usize>, _: &Rope) -> Vec<FoldRange> {
        self.inner
            .borrow()
            .tree()
            .map(|tree| extract_fold_ranges_in_range(tree, range))
            .unwrap_or_default()
    }
}

fn to_tree_sitter_edit(edit: BaseInputEdit) -> InputEdit {
    InputEdit {
        start_byte: edit.start_byte,
        old_end_byte: edit.old_end_byte,
        new_end_byte: edit.new_end_byte,
        start_position: Point::new(edit.start_position.row, edit.start_position.column),
        old_end_position: Point::new(edit.old_end_position.row, edit.old_end_position.column),
        new_end_position: Point::new(edit.new_end_position.row, edit.new_end_position.column),
    }
}

fn extract_fold_ranges(tree: &tree_sitter::Tree) -> Vec<FoldRange> {
    extract_fold_ranges_in_range(tree, 0..usize::MAX)
}

fn extract_fold_ranges_in_range(
    tree: &tree_sitter::Tree,
    byte_range: Range<usize>,
) -> Vec<FoldRange> {
    extract_fold_ranges_in_range_cancellable(tree, byte_range, None).unwrap_or_default()
}

fn extract_fold_ranges_in_range_cancellable(
    tree: &tree_sitter::Tree,
    byte_range: Range<usize>,
    cancelled: Option<&dyn Fn() -> bool>,
) -> Option<Vec<FoldRange>> {
    fn collect(
        node: tree_sitter::Node,
        bytes: &Range<usize>,
        ranges: &mut Vec<FoldRange>,
        cancelled: Option<&dyn Fn() -> bool>,
    ) -> std::ops::ControlFlow<()> {
        if cancelled.is_some_and(|check| check()) {
            return std::ops::ControlFlow::Break(());
        }
        if node.end_byte() <= bytes.start || node.start_byte() >= bytes.end {
            return std::ops::ControlFlow::Continue(());
        }
        let start = node.start_position().row;
        let end = node.end_position().row;
        if end.saturating_sub(start) < 2 {
            return std::ops::ControlFlow::Continue(());
        }
        ranges.push(FoldRange::new(start, end));
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            collect(child, bytes, ranges, cancelled)?;
        }
        std::ops::ControlFlow::Continue(())
    }

    let is_cancelled = || cancelled.is_some_and(|check| check());
    if is_cancelled() {
        return None;
    }
    let root = tree.root_node();
    let mut ranges = Vec::new();
    let mut cursor = root.walk();
    for child in root.named_children(&mut cursor) {
        if collect(child, &byte_range, &mut ranges, cancelled).is_break() {
            return None;
        }
    }
    if is_cancelled() {
        return None;
    }
    ranges.sort_by_key(|range| range.start_line);
    ranges.dedup_by_key(|range| range.start_line);
    (!is_cancelled()).then_some(ranges)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::highlighter::HighlightTheme;
    use gpui_base::input::RopeExt as _;

    #[test]
    fn background_fold_cancellation_stops_during_tree_walk() {
        let source = format!("[\n{}[]\n]", "[\n0,\n1\n],\n".repeat(128));
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_json::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(&source, None).unwrap();
        let expected = extract_fold_ranges(&tree);
        assert!(expected.len() > 128);
        assert_eq!(
            extract_fold_ranges_in_range_cancellable(&tree, 0..usize::MAX, Some(&|| false)),
            Some(expected)
        );
        let checks = std::cell::Cell::new(0);
        let cancelled = || {
            checks.set(checks.get() + 1);
            checks.get() >= 8
        };
        assert!(
            extract_fold_ranges_in_range_cancellable(&tree, 0..usize::MAX, Some(&cancelled))
                .is_none()
        );
        assert_eq!(checks.get(), 8, "stop at a tree-walk checkpoint");
    }

    #[test]
    fn fresh_highlighter_full_replacements_match_a_clean_parse() {
        // Full replacement creates a provider before driving its edit. The
        // edit still describes the previous document's EOF, while this fresh
        // provider has no tree. This also happens after a language/factory reset.
        let sources = [
            "",
            "{}",
            "{\n  \"ключ\": \"я🦀\",\n  \"values\": [1, true, null]\n}\n",
            "{\"new\": {\"界\": false}, \"number\": 42}",
        ];
        let theme = HighlightTheme::default_dark();
        for previous in sources {
            let old = Rope::from(previous);
            for source in sources {
                let text = Rope::from(source);
                let edit = BaseInputEdit {
                    start_byte: 0,
                    old_end_byte: old.len(),
                    new_end_byte: text.len(),
                    start_position: old.offset_to_point(0),
                    old_end_position: old.offset_to_point(old.len()),
                    new_end_position: text.offset_to_point(text.len()),
                };
                let mut actual = SyntaxHighlighter::new("json");
                assert!(actual.update_input(Some(edit), &text, None));
                let mut expected = SyntaxHighlighter::new("json");
                assert!(expected.update(None, &text, None));

                let tree = |highlighter: &SyntaxHighlighter| {
                    highlighter.tree().map(|tree| {
                        let root = tree.root_node();
                        (root.to_sexp(), root.range(), root.has_error())
                    })
                };
                assert_eq!(tree(&actual), tree(&expected), "{previous:?} -> {source:?}");
                if !source.is_empty() {
                    let root = actual
                        .tree()
                        .expect("JSON grammar must be active")
                        .root_node();
                    assert!(!root.has_error(), "{source:?}");
                }
                assert_eq!(actual.text().to_string(), source);
                assert_eq!(
                    actual.styles(&(0..text.len()), theme.as_ref()),
                    expected.styles(&(0..text.len()), theme.as_ref()),
                    "{previous:?} -> {source:?}",
                );
            }
        }
    }
}
