// Адаптировано из Zed: crates/git_ui/src/commit_view.rs, crates/editor/src/split.rs, crates/editor/src/element.rs
//! Shared read-only diff for documents and tool calls. File cards share the
//! disclosure motion of trees and settings; `lines` paints only the visible
//! source rows, even while the entire file is opening or closing. `new`
//! owns a vertical document viewport; `embedded` grows in the outer chat and
//! emits `DiffHeightChanged` so its virtual row can follow disclosures.

mod file;
mod lines;
mod prefix;
mod row;
mod syntax;
mod widths;

#[cfg(test)]
mod width_tests;

#[cfg(test)]
mod measurement_tests;

use gpui_kit::component::highlighter::SyntaxHighlighter;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::diff::{self, File, FileInfo};
use crate::ui::fade::faded;
use crate::ui::kit::{self, Hint as _};
use crate::ui::kit::{ButtonLabel as _, SelectionCopyMenu as _};
use crate::ui::{motion, prefs};
use gpui_kit::component::scroll::ScrollableElement as _;

const LINE: f32 = 20.;
const HEADER: f32 = 32.;
/// Preserve the complete original input for Copy All.
enum PatchSource {
    Document(Arc<String>),
    Embedded(String),
    WholeFile(diff::FilePatch),
    Wrapped(diff::FilePatch, bool),
    Blocks {
        blocks: Vec<diff::FilePatch>,
        bytes: usize,
        wrapper: Option<bool>,
    },
}

impl PatchSource {
    fn embedded(patch: &str, files: &[Arc<File>]) -> Self {
        if let [file] = files {
            let block = file.patch.as_str();
            if block == patch {
                return Self::WholeFile(file.patch.clone());
            }
            for newline in [false, true] {
                if Self::unwrap(patch, newline) == Some(block) {
                    return Self::Wrapped(file.patch.clone(), newline);
                }
            }
        }
        // Wide previews normally own an exact copy of each parsed file's
        // text already. Share only when the blocks cover every input byte.
        if patch.len() >= 512 * 1024
            && files.len() >= 2
            && files.len() <= patch.len() / (4 * std::mem::size_of::<diff::FilePatch>())
            && let Some(wrapper) = [None, Some(false), Some(true)]
                .into_iter()
                .find(|&wrapper| {
                    Self::body(patch, wrapper).is_some_and(|body| {
                        Self::blocks_match(body, files.iter().map(|file| file.patch.as_str()))
                    })
                })
        {
            let blocks = files
                .iter()
                .filter(|file| !file.patch.is_empty())
                .map(|file| file.patch.clone())
                .collect();
            return Self::Blocks {
                blocks,
                bytes: patch.len(),
                wrapper,
            };
        }
        Self::Embedded(patch.into())
    }

    const BEGIN: &str = "*** Begin Patch\n";

    fn end(newline: bool) -> &'static str {
        if newline {
            "*** End Patch\n"
        } else {
            "*** End Patch"
        }
    }

    fn unwrap(patch: &str, newline: bool) -> Option<&str> {
        patch
            .strip_prefix(Self::BEGIN)?
            .strip_suffix(Self::end(newline))
    }

    fn body(patch: &str, wrapper: Option<bool>) -> Option<&str> {
        match wrapper {
            Some(newline) => Self::unwrap(patch, newline),
            None => Some(patch),
        }
    }

    fn blocks_match<'a>(mut text: &str, blocks: impl IntoIterator<Item = &'a str>) -> bool {
        for block in blocks {
            let Some(rest) = text.strip_prefix(block) else {
                return false;
            };
            text = rest;
        }
        text.is_empty()
    }

    fn matches(&self, text: &str) -> bool {
        match self {
            Self::Wrapped(file, newline) => Self::unwrap(text, *newline) == Some(file.as_str()),
            Self::Blocks {
                blocks,
                bytes,
                wrapper,
            } => {
                *bytes == text.len()
                    && Self::body(text, *wrapper).is_some_and(|body| {
                        Self::blocks_match(body, blocks.iter().map(diff::FilePatch::as_str))
                    })
            }
            _ => self.as_str() == text,
        }
    }

    fn as_str(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Document(patch) => patch.as_str().into(),
            Self::Embedded(patch) => patch.as_str().into(),
            Self::WholeFile(patch) => patch.as_str().into(),
            Self::Wrapped(file, newline) => [Self::BEGIN, file.as_str(), Self::end(*newline)]
                .concat()
                .into(),
            Self::Blocks {
                blocks,
                bytes,
                wrapper,
            } => {
                let mut text = String::with_capacity(*bytes);
                if wrapper.is_some() {
                    text.push_str(Self::BEGIN);
                }
                for block in blocks {
                    text.push_str(block.as_str());
                }
                if let Some(newline) = wrapper {
                    text.push_str(Self::end(*newline));
                }
                text.into()
            }
        }
    }
}

#[derive(Clone, Copy)]
enum PatchInput<'a> {
    Document(&'a Arc<String>),
    Embedded(&'a str),
}

impl<'a> PatchInput<'a> {
    fn text(self) -> &'a str {
        match self {
            Self::Document(patch) => patch,
            Self::Embedded(patch) => patch,
        }
    }

    fn files(self, info: &[FileInfo]) -> Vec<Arc<File>> {
        let files = match self {
            Self::Document(patch) => diff::parse_shared(patch, info),
            Self::Embedded(patch) => diff::parse(patch, info),
        };
        files.into_iter().map(Arc::new).collect()
    }

    fn into_source(self, files: &[Arc<File>]) -> PatchSource {
        match self {
            Self::Document(patch) => PatchSource::Document(Arc::clone(patch)),
            Self::Embedded(patch) => PatchSource::embedded(patch, files),
        }
    }
}

/// Remember which file paths are changing height, not just that some file moved.
#[derive(Default)]
struct DisclosureMeasurements {
    paths: HashMap<String, bool>,
    rows: Option<Vec<usize>>,
}

impl DisclosureMeasurements {
    fn start(&mut self, path: &str) {
        if !self.paths.contains_key(path) {
            self.paths.insert(path.to_owned(), false);
            self.rows = None;
        }
    }

    fn files_replaced(&mut self) {
        self.rows = None;
    }

    fn frame<T>(
        &mut self,
        files: &[T],
        path: impl Fn(&T) -> &str,
        mut remeasure: impl FnMut(std::ops::Range<usize>),
        mut moving: impl FnMut(usize, &str) -> bool,
    ) {
        if self.paths.is_empty() {
            return;
        }
        let rows = self.rows.get_or_insert_with(|| {
            self.paths.values_mut().for_each(|present| *present = false);
            let rows = files
                .iter()
                .enumerate()
                .filter_map(|(index, file)| {
                    let present = self.paths.get_mut(path(file))?;
                    *present = true;
                    Some(index)
                })
                .collect();
            self.paths.retain(|_, present| *present);
            rows
        });
        // Measure the settled endpoint too. Contiguous files share one list
        // invalidation, including when a user folds the entire diff.
        for block in rows.chunk_by(|a, b| a + 1 == *b) {
            remeasure(block[0]..block[block.len() - 1] + 1);
        }
        rows.retain(|&index| {
            let path = path(&files[index]);
            if moving(index, path) {
                true
            } else {
                self.paths.remove(path);
                false
            }
        });
        if rows.is_empty() {
            *self = Self::default();
        }
    }
}

/// Re-measure each contiguous run of changed rows once. Stable rows between
/// runs keep their geometry and do not participate in the disclosure.
fn disclosure_ranges(
    count: usize,
    mut change: impl FnMut(usize) -> bool,
    mut remeasure: impl FnMut(std::ops::Range<usize>),
) -> bool {
    let mut start = None;
    let mut changed = false;
    for index in 0..count {
        if change(index) {
            start.get_or_insert(index);
            changed = true;
        } else if let Some(start) = start.take() {
            remeasure(start..index);
        }
    }
    if let Some(start) = start {
        remeasure(start..count);
    }
    changed
}

#[cfg(test)]
mod disclosure_range_tests {
    use super::disclosure_ranges;

    #[::core::prelude::v1::test]
    fn fold_all_batches_contiguous_rows_without_invalidating_stable_gaps() {
        let mut ranges = Vec::new();
        assert!(disclosure_ranges(2048, |_| true, |rows| ranges.push(rows)));
        assert_eq!(ranges, [0..2048]);

        ranges.clear();
        assert!(disclosure_ranges(
            2049,
            |index| (100..300).contains(&index) || index >= 400,
            |rows| ranges.push(rows),
        ));
        assert_eq!(ranges, [100..300, 400..2049]);

        ranges.clear();
        assert!(!disclosure_ranges(
            2049,
            |_| false,
            |rows| ranges.push(rows)
        ));
        assert!(ranges.is_empty());
    }
}

pub(in crate::ui) struct DiffView {
    patch: PatchSource,
    info: Vec<FileInfo>,
    files: Vec<Arc<File>>,
    syntax: Vec<syntax::Cached>,
    syntax_theme: std::sync::Arc<gpui_kit::component::highlighter::HighlightTheme>,
    syntax_revision: Option<u64>,
    folded: HashSet<String>,
    file_in_tab: bool,
    /// Documents own a vertical viewport; chat diffs participate in the
    /// surrounding message's natural height instead.
    list: Option<ListState>,
    focus: FocusHandle,
    /// Both handles follow the first matching path, even if its contents change.
    handles: Vec<(ScrollHandle, FocusHandle)>,
    /// Keep widths of unchanged files across patches and ordinary frames.
    measured: widths::Measurements,
    height: Option<Pixels>,
    remeasure_disclosures: DisclosureMeasurements,
}

/// Embedded content changed size. Its owning virtual chat row must be
/// remeasured, including intermediate disclosure animation frames.
pub(in crate::ui) enum DiffHeightChanged {
    Layout,
    UserChange { animated: bool },
}
impl EventEmitter<DiffHeightChanged> for DiffView {}

impl DiffView {
    pub fn new(patch: Arc<String>, info: Vec<FileInfo>, cx: &mut Context<Self>) -> Self {
        let files = PatchInput::Document(&patch).files(&info);
        Self::with_viewport(PatchSource::Document(patch), info, files, true, cx)
    }

    pub fn embedded(patch: &str, info: Vec<FileInfo>, cx: &mut Context<Self>) -> Self {
        let input = PatchInput::Embedded(patch);
        let files = input.files(&info);
        Self::with_viewport(input.into_source(&files), info, files, false, cx)
    }

    fn with_viewport(
        patch: PatchSource,
        info: Vec<FileInfo>,
        files: Vec<Arc<File>>,
        scrollable: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let list = scrollable.then(|| ListState::new(files.len(), ListAlignment::Top, px(160.)));
        let handles = files
            .iter()
            .map(|_| (ScrollHandle::default(), cx.focus_handle()))
            .collect();
        let syntax_theme = cx.theme().highlight_theme.clone();
        let syntax_revision = SyntaxHighlighter::language_revision();
        let syntax = files.iter().map(|_| syntax::Cached::default()).collect();
        Self {
            patch,
            info,
            files,
            syntax,
            syntax_theme,
            syntax_revision,
            folded: HashSet::new(),
            file_in_tab: false,
            list,
            focus: cx.focus_handle(),
            handles,
            measured: widths::Measurements::default(),
            height: None,
            remeasure_disclosures: DisclosureMeasurements::default(),
        }
    }

    pub fn set_file_in_tab(&mut self, titled: bool, cx: &mut Context<Self>) {
        if self.file_in_tab != titled {
            self.file_in_tab = titled;
            self.resized(cx);
            cx.notify();
        }
    }

    fn compact(&self) -> bool {
        self.file_in_tab && self.files.len() == 1 && self.list.is_some()
    }

    /// A parked diff can discard colors without changing the document,
    /// disclosure state, widths, selection handles or scroll offsets.
    pub(in crate::ui) fn release_syntax(&mut self) {
        for slot in &mut self.syntax {
            if slot.started() || Rc::strong_count(slot) > 1 {
                *slot = syntax::Cached::default();
            }
        }
    }

    pub fn has_files(&self) -> bool {
        !self.files.is_empty()
    }

    pub(in crate::ui) fn matches_patch_source(&self, patch: &str) -> bool {
        self.patch.matches(patch)
    }

    pub fn set_patch(&mut self, patch: &str, info: &[FileInfo], cx: &mut Context<Self>) {
        self.update_patch(PatchInput::Embedded(patch), info, cx);
    }

    pub fn set_document_patch(
        &mut self,
        patch: &Arc<String>,
        info: &[FileInfo],
        cx: &mut Context<Self>,
    ) {
        self.update_patch(PatchInput::Document(patch), info, cx);
    }

    fn update_patch(&mut self, input: PatchInput<'_>, info: &[FileInfo], cx: &mut Context<Self>) {
        let same_text = self.matches_patch_source(input.text());
        if same_text && self.info == info {
            return;
        }
        // A metadata-only refresh may keep the old file entity. Use its
        // document buffer too, even if the producer sent equal fresh bytes.
        let shared = match (&self.patch, input) {
            (PatchSource::Document(previous), PatchInput::Document(_)) if same_text => {
                Some(Arc::clone(previous))
            }
            _ => None,
        };
        let input = shared.as_ref().map_or(input, PatchInput::Document);
        let prefix = match (&self.patch, input) {
            (PatchSource::Document(previous), PatchInput::Document(next)) => {
                prefix::reuse(previous, next, &self.files, &self.info, info)
            }
            _ => None,
        };
        // Drop any unrelated Copy All buffer before building the new rows.
        self.patch = PatchSource::Embedded(String::new());
        self.info = info.to_vec();
        let mut files = if let Some(mut prefix) = prefix {
            prefix.files.extend(
                diff::parse(&input.text()[prefix.bytes..], &prefix.info)
                    .into_iter()
                    .map(Arc::new),
            );
            prefix.files
        } else {
            input.files(info)
        };
        // Unchanged file order needs only the final resize. Only a splice
        // can move the anchor to a different index.
        if let Some(list) = &self.list
            && (self.files.len() != files.len()
                || self.files.iter().zip(&files).any(|(a, b)| a.path != b.path))
        {
            let anchor = list.logical_scroll_top();
            list.splice(0..list.item_count(), files.len());
            if let Some(old) = self.files.get(anchor.item_ix)
                && let Some(index) = files.iter().position(|file| file.path == old.path)
            {
                list.scroll_to(ListOffset {
                    item_ix: index,
                    offset_in_item: anchor.offset_in_item,
                });
            }
        }
        // Match the same first old path as the scrolling and focus handles
        // did before. Keep one index instead of scanning twice per new file.
        let mut previous = HashMap::with_capacity(self.files.len());
        for (index, file) in self.files.iter().enumerate() {
            previous.entry(file.path.as_str()).or_insert(index);
        }
        let (mut indices, handles): (Vec<_>, Vec<_>) = files
            .iter()
            .map(|file| {
                let index = previous.get(file.path.as_str()).copied();
                let pair = index
                    .map(|i| self.handles[i].clone())
                    .unwrap_or_else(|| (ScrollHandle::default(), cx.focus_handle()));
                (index, pair)
            })
            .unzip();
        self.handles = handles;
        let theme = cx.theme().highlight_theme.clone();
        let revision = SyntaxHighlighter::language_revision();
        let same_style = revision.is_some()
            && self.syntax_revision == revision
            && std::sync::Arc::ptr_eq(&self.syntax_theme, &theme);
        let width_remap = widths::retain_unchanged_files(
            &self.files,
            &mut files,
            &mut indices,
            |index| self.measured.has_width(index),
            |index| same_style && self.syntax[index].ready.get().is_some(),
        );
        self.measured
            .reuse_changes(&width_remap, &self.files, &files, self.list.is_some());
        self.patch = input.into_source(&files);
        self.files = files;
        self.remeasure_disclosures.files_replaced();
        self.syntax = indices
            .into_iter()
            .map(|index| match index {
                Some(i) if same_style => self.syntax[i].clone(),
                _ => syntax::Cached::default(),
            })
            .collect();
        self.syntax_theme = theme;
        self.syntax_revision = revision;
        if self.folded.len() > 1 {
            let present: HashSet<_> = self.files.iter().map(|file| file.path.as_str()).collect();
            self.folded.retain(|path| present.contains(path.as_str()));
        } else {
            self.folded
                .retain(|path| self.files.iter().any(|file| &file.path == path));
        }
        self.resized(cx);
        cx.notify();
    }

    fn resized(&self, cx: &mut Context<Self>) {
        if let Some(list) = &self.list {
            list.remeasure_items(0..self.files.len());
        } else {
            cx.emit(DiffHeightChanged::Layout);
        }
    }

    pub fn focus(&self) -> FocusHandle {
        self.focus.clone()
    }

    fn disclosure_key(owner: EntityId, path: &str) -> SharedString {
        format!("diff-{owner}-{path}").into()
    }

    fn key(&self, index: usize, cx: &Context<Self>) -> SharedString {
        Self::disclosure_key(cx.entity_id(), &self.files[index].path)
    }

    fn toggle_drawn_file(
        &mut self,
        drawn_index: usize,
        path: &str,
        open: bool,
        cx: &mut Context<Self>,
    ) {
        // A retained header can be clicked after a Git refresh has put a
        // different file at its old index. Preserve the labelled action.
        if self.folded.contains(path) != open {
            return;
        }
        let index = if self
            .files
            .get(drawn_index)
            .is_some_and(|file| file.path == path)
        {
            Some(drawn_index)
        } else {
            self.files.iter().position(|file| file.path == path)
        };
        if let Some(index) = index {
            self.toggle(index, open, cx);
        }
    }

    fn change_disclosure(&mut self, index: usize, open: bool, cx: &mut Context<Self>) -> bool {
        self.change_disclosure_with(index, open, |path| {
            let owner = cx.entity_id();
            motion::toggled_in(owner, Self::disclosure_key(owner, path), open, cx);
        })
    }

    fn change_disclosure_with(&mut self, index: usize, open: bool, record: impl FnOnce(&str)) -> bool {
        let Some(file) = self.files.get(index) else {
            return false;
        };
        let changed = if open {
            self.folded.remove(&file.path)
        } else {
            self.folded.insert(file.path.clone())
        };
        if changed {
            record(&file.path);
            if self.list.is_some() {
                self.remeasure_disclosures.start(&file.path);
            }
        }
        changed
    }

    fn toggle(&mut self, index: usize, open: bool, cx: &mut Context<Self>) {
        if !self.change_disclosure(index, open, cx) {
            return;
        }
        // Do not reveal/scroll the whole file: the clicked header stays put.
        if let Some(list) = &self.list {
            list.remeasure_items(index..index + 1);
        } else {
            cx.emit(DiffHeightChanged::UserChange { animated: true });
        }
        cx.notify();
    }

    fn fold_all(&mut self, cx: &mut Context<Self>) {
        let open = !self.folded.is_empty();
        let list = self.list.clone();
        let owner = cx.entity_id();
        let mut batch = motion::DisclosureBatch::new(cx);
        let changed = disclosure_ranges(
            self.files.len(),
            |index| self.change_disclosure_with(index, open, |path| {
                batch.toggled_in(owner, Self::disclosure_key(owner, path), open);
            }),
            |rows| {
                if let Some(list) = &list {
                    list.remeasure_items(rows);
                }
            },
        );
        drop(batch);
        if changed {
            if list.is_none() {
                cx.emit(DiffHeightChanged::UserChange { animated: true });
            }
            cx.notify();
        }
    }

    fn remeasure_disclosures(&mut self, at: Instant, cx: &Context<Self>) {
        if self.remeasure_disclosures.paths.is_empty() {
            return;
        }
        let Some(list) = &self.list else {
            return;
        };
        let mut disclosures = std::mem::take(&mut self.remeasure_disclosures);
        disclosures.frame(
            &self.files,
            |file| file.path.as_str(),
            |rows| {
                list.remeasure_items(rows);
            },
            |index, path| {
                motion::moving_at(&self.key(index, cx), !self.folded.contains(path), at, cx)
            },
        );
        self.remeasure_disclosures = disclosures;
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> Div {
        let (added, removed) = self
            .files
            .iter()
            .fold((0, 0), |(a, r), f| (a + f.added, r + f.removed));
        let muted = cx.theme().muted_foreground;
        let compact = self.compact();
        h_flex()
            .flex_none()
            .w_full()
            .h(prefs::scaled(HEADER))
            .px_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_xs()
            .when(!compact, |bar| {
                bar.child(
                    div()
                        .min_w_0()
                        .flex_shrink(1.)
                        .text_color(muted)
                        .child(faded(format!("Файлов: {}", self.files.len()))),
                )
            })
            .child(stat(added, removed, cx))
            .child(div().flex_1())
            .when(!compact, |bar| {
                bar.child(
                    kit::button("fold-diffs")
                        .quiet(cx)
                        .xsmall()
                        .icon(if self.folded.is_empty() {
                            Lucide::FoldVertical
                        } else {
                            Lucide::UnfoldVertical
                        })
                        .hint(
                            if self.folded.is_empty() {
                                "Свернуть все файлы"
                            } else {
                                "Развернуть все файлы"
                            },
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.fold_all(cx))),
                )
            })
            .child(
                kit::copy_button("copy-diffs", "Копировать весь diff", {
                    let view = cx.weak_entity();
                    move |cx| {
                        view.read_with(cx, |view, _| {
                            let patch = view.patch.as_str();
                            (!patch.is_empty()).then(|| patch.into_owned())
                        })
                        .ok()
                        .flatten()
                    }
                })
                .disabled(self.patch.matches("")),
            )
    }
}

impl Render for DiffView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        motion::drive_owned(window, cx);
        let revision = SyntaxHighlighter::language_revision();
        if self.syntax_revision != revision
            || !std::sync::Arc::ptr_eq(&self.syntax_theme, &cx.theme().highlight_theme)
        {
            self.syntax_revision = revision;
            self.syntax_theme = cx.theme().highlight_theme.clone();
            self.release_syntax();
        }
        let font = Font {
            family: cx.theme().mono_font_family.clone(),
            ..Font::default()
        };
        let font_size = prefs::scaled(12.).to_pixels(window.rem_size());
        if self.measure_widths(font, font_size, window, cx) {
            self.resized(cx);
        }
        let view = cx.weak_entity();
        let embedded = self.list.is_none();
        let probe = canvas(
            move |bounds, _, cx| {
                let height = bounds.size.height;
                cx.defer(move |cx| {
                    let _ = view.update(cx, |this, cx| {
                        if embedded && this.height != Some(height) {
                            this.height = Some(height);
                            cx.emit(DiffHeightChanged::Layout);
                        }
                    });
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        // A disclosure changes height on every frame, including its final
        // settled frame. Other renders keep the list's measured geometry.
        self.remeasure_disclosures(Instant::now(), cx);
        let content = if self.files.is_empty() {
            div()
                .when(!embedded, |body| body.flex_1())
                .when(embedded, |body| body.h(prefs::scaled(HEADER)))
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("Изменений нет")
                .into_any_element()
        } else if let Some(state) = &self.list {
            list(
                state.clone(),
                cx.processor(|this, index, window, cx| this.file(index, window, cx)),
            )
            .flex_1()
            .min_h_0()
            .w_full()
            .into_any_element()
        } else {
            // The files and their Lines have natural heights. Lines still
            // paints only rows intersecting the outer chat's content mask.
            v_flex()
                .w_full()
                .flex_none()
                .children((0..self.files.len()).map(|index| self.file(index, window, cx)))
                .into_any_element()
        };
        v_flex()
            .relative()
            .w_full()
            .when(embedded, |view| {
                view.flex_none()
                    .bg(cx.theme().muted)
                    .rounded(cx.theme().radius_lg)
            })
            .when(!embedded, |view| view.h_full())
            .min_w_0()
            .overflow_hidden()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let Some(list) = &this.list else {
                    return;
                };
                if event.keystroke.modifiers.modified() {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "pageup" => list.scroll_by(-list.viewport_bounds().size.height),
                    "pagedown" => list.scroll_by(list.viewport_bounds().size.height),
                    "home" => list.scroll_to(ListOffset::default()),
                    "end" => list.scroll_to_end(),
                    _ => return,
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .child(probe)
            .child(self.toolbar(cx))
            .child(if let Some(list) = &self.list {
                let body = v_flex()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(content)
                    .vertical_scrollbar(list);
                crate::ui::wheel::middle::area(
                    "diff-body",
                    body,
                    crate::ui::wheel::middle::Target::List(list.clone()),
                )
                .into_any_element()
            } else {
                content
            })
            .selection_copy_menu()
            .at_pointer()
            .w_full()
            .when(!embedded, |view| view.h_full())
    }
}

/// The common +N −M label used by file cards, trees and tool headlines.
pub(in crate::ui) fn stat(added: usize, removed: usize, cx: &App) -> Div {
    h_flex()
        .flex_none()
        .gap_1()
        .text_xs()
        .child(
            div()
                .text_color(crate::ui::theme::success_text(cx.theme()))
                .child(format!("+{added}")),
        )
        .child(
            div()
                .text_color(crate::ui::theme::danger_text(cx.theme()))
                .child(format!("−{removed}")),
        )
}
