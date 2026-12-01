// Адаптировано из Zed: crates/git_ui/src/commit_view.rs, crates/editor/src/split.rs, crates/editor/src/element.rs
//! Shared read-only diff for documents and tool calls. File cards share the
//! disclosure motion of trees and settings; `lines` paints only the visible
//! source rows, even while the entire file is opening or closing. `new`
//! owns a vertical document viewport; `embedded` grows in the outer chat and
//! emits `DiffHeightChanged` so its virtual row can follow disclosures.

use crate::ui::kit::ButtonLabel as _;
mod file;
mod lines;
mod row;
mod syntax;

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
use crate::ui::kit::SelectionCopyMenu as _;
use crate::ui::kit::{self, Hint as _};
use crate::ui::{motion, prefs};
use gpui_kit::component::scroll::ScrollableElement as _;

const LINE: f32 = 20.;
const HEADER: f32 = 32.;
/// Zed's minimum_split_diff_width, measured in monospace advances.
const SPLIT_EMS: f32 = 100.;

/// The complete original input for Copy All, separate from the parsed file patches.
enum PatchSource {
    Document(Arc<String>),
    Embedded(String),
}

impl PatchSource {
    fn as_str(&self) -> &str {
        match self {
            Self::Document(patch) => patch.as_str(),
            Self::Embedded(patch) => patch.as_str(),
        }
    }
}

pub(in crate::ui) struct DiffView {
    patch: PatchSource,
    info: Vec<FileInfo>,
    files: Vec<Rc<File>>,
    syntax: Vec<Rc<syntax::Syntax>>,
    syntax_theme: std::sync::Arc<gpui_kit::component::highlighter::HighlightTheme>,
    syntax_revision: Option<u64>,
    folded: HashSet<String>,
    /// Documents own a vertical viewport; chat diffs participate in the
    /// surrounding message's natural height instead.
    list: Option<ListState>,
    horizontal: Vec<[ScrollHandle; 3]>,
    /// The user's choice survives an automatic narrow-width fallback.
    split: bool,
    narrow: bool,
    compact: bool,
    focus: FocusHandle,
    file_focus: Vec<FocusHandle>,
    /// Widths are shaped once per font/size, never on every animation frame.
    measured: Option<(Font, Pixels, Vec<Pixels>)>,
    height: Option<Pixels>,
    /// The last disclosure frame also needs its settled height measured.
    /// Stable renders must not discard every file's cached list geometry.
    remeasure_disclosures: bool,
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
        Self::with_viewport(PatchSource::Document(patch), info, true, cx)
    }

    pub fn embedded(patch: String, info: Vec<FileInfo>, cx: &mut Context<Self>) -> Self {
        Self::with_viewport(PatchSource::Embedded(patch), info, false, cx)
    }

    fn with_viewport(
        patch: PatchSource,
        info: Vec<FileInfo>,
        scrollable: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let files: Vec<_> = diff::parse(patch.as_str(), &info)
            .into_iter()
            .map(Rc::new)
            .collect();
        let list = scrollable.then(|| ListState::new(files.len(), ListAlignment::Top, px(160.)));
        let horizontal = files.iter().map(|_| Default::default()).collect();
        let file_focus = files.iter().map(|_| cx.focus_handle()).collect();
        let syntax_theme = cx.theme().highlight_theme.clone();
        let syntax_revision = SyntaxHighlighter::language_revision();
        let syntax = files
            .iter()
            .map(|file| Rc::new(syntax::Syntax::new(file, &syntax_theme)))
            .collect();
        Self {
            patch,
            info,
            files,
            syntax,
            syntax_theme,
            syntax_revision,
            folded: HashSet::new(),
            list,
            horizontal,
            split: true,
            narrow: true,
            compact: false,
            focus: cx.focus_handle(),
            file_focus,
            measured: None,
            height: None,
            remeasure_disclosures: false,
        }
    }

    pub fn has_files(&self) -> bool {
        !self.files.is_empty()
    }

    pub fn set_patch(&mut self, patch: &str, info: &[FileInfo], cx: &mut Context<Self>) {
        self.update_patch(patch, info, || PatchSource::Embedded(patch.into()), cx);
    }

    pub fn set_document_patch(
        &mut self,
        patch: &Arc<String>,
        info: &[FileInfo],
        cx: &mut Context<Self>,
    ) {
        self.update_patch(
            patch.as_str(),
            info,
            || PatchSource::Document(Arc::clone(patch)),
            cx,
        );
    }

    fn update_patch(
        &mut self,
        patch: &str,
        info: &[FileInfo],
        keep_source: impl FnOnce() -> PatchSource,
        cx: &mut Context<Self>,
    ) {
        if self.patch.as_str() == patch && self.info == info {
            return;
        }
        self.patch = keep_source();
        self.info = info.to_vec();
        let anchor = self
            .list
            .as_ref()
            .map(ListState::logical_scroll_top)
            .unwrap_or_default();
        let anchor_path = self.files.get(anchor.item_ix).map(|file| file.path.clone());
        let files: Vec<_> = diff::parse(patch, info).into_iter().map(Rc::new).collect();
        let same_order = self.files.len() == files.len()
            && self.files.iter().zip(&files).all(|(a, b)| a.path == b.path);
        if let Some(list) = &self.list {
            if same_order {
                list.remeasure_items(0..files.len());
            } else {
                list.splice(0..list.item_count(), files.len());
                if let Some(index) = files
                    .iter()
                    .position(|file| Some(&file.path) == anchor_path.as_ref())
                {
                    list.scroll_to(ListOffset {
                        item_ix: index,
                        offset_in_item: anchor.offset_in_item,
                    });
                }
            }
        }
        // Match the same first old path as the scrolling and focus handles
        // did before. Keep one index instead of scanning twice per new file.
        let mut previous = HashMap::with_capacity(self.files.len());
        for (index, file) in self.files.iter().enumerate() {
            previous.entry(file.path.as_str()).or_insert(index);
        }
        let indices: Vec<_> = files
            .iter()
            .map(|file| previous.get(file.path.as_str()).copied())
            .collect();
        self.horizontal = indices
            .iter()
            .map(|i| i.map(|i| self.horizontal[i].clone()).unwrap_or_default())
            .collect();
        self.file_focus = indices
            .iter()
            .map(|i| {
                i.map(|i| self.file_focus[i].clone())
                    .unwrap_or_else(|| cx.focus_handle())
            })
            .collect();
        let theme = cx.theme().highlight_theme.clone();
        let revision = SyntaxHighlighter::language_revision();
        let same_style = revision.is_some()
            && self.syntax_revision == revision
            && std::sync::Arc::ptr_eq(&self.syntax_theme, &theme);
        self.syntax = files
            .iter()
            .zip(indices)
            .map(|(file, i)| {
                if let Some(i) = i
                    && same_style
                    && &self.files[i] == file
                {
                    self.syntax[i].clone()
                } else {
                    Rc::new(syntax::Syntax::new(file, &theme))
                }
            })
            .collect();
        self.syntax_theme = theme;
        self.syntax_revision = revision;
        self.files = files;
        self.folded
            .retain(|path| self.files.iter().any(|file| &file.path == path));
        self.measured = None;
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

    fn split(&self) -> bool {
        self.split && !self.narrow
    }

    fn select_mode(&mut self, split: bool, cx: &mut Context<Self>) {
        if self.split == split {
            return;
        }
        self.split = split;
        if self.list.is_some() {
            self.resized(cx);
        } else {
            cx.emit(DiffHeightChanged::UserChange { animated: false });
        }
        cx.notify();
    }

    pub fn focus(&self) -> FocusHandle {
        self.focus.clone()
    }

    fn key(&self, index: usize, cx: &Context<Self>) -> SharedString {
        format!("diff-{}-{}", cx.entity_id(), self.files[index].path).into()
    }

    fn toggle(&mut self, index: usize, open: bool, cx: &mut Context<Self>) {
        let Some(file) = self.files.get(index) else {
            return;
        };
        if open {
            self.folded.remove(&file.path);
        } else {
            self.folded.insert(file.path.clone());
        }
        motion::toggled_in(cx.entity_id(), self.key(index, cx), open, cx);
        // Do not reveal/scroll the whole file: the clicked header stays put.
        if let Some(list) = &self.list {
            list.remeasure_items(index..index + 1);
            self.remeasure_disclosures = true;
        } else {
            cx.emit(DiffHeightChanged::UserChange { animated: true });
        }
        cx.notify();
    }

    fn fold_all(&mut self, cx: &mut Context<Self>) {
        let open = !self.folded.is_empty();
        for index in 0..self.files.len() {
            if self.folded.contains(&self.files[index].path) == open {
                self.toggle(index, open, cx);
            }
        }
    }

    fn remeasure_disclosures(&mut self, at: Instant, cx: &Context<Self>) {
        // The flag survives the last moving frame so the settled endpoint is
        // measured too, including when the motion preference was turned off.
        if self.remeasure_disclosures
            && let Some(list) = &self.list
        {
            list.remeasure_items(0..self.files.len());
            self.remeasure_disclosures = self.files.iter().enumerate().any(|(index, file)| {
                motion::moving_at(
                    &self.key(index, cx),
                    !self.folded.contains(&file.path),
                    at,
                    cx,
                )
            });
        }
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> Div {
        let (added, removed) = self
            .files
            .iter()
            .fold((0, 0), |(a, r), f| (a + f.added, r + f.removed));
        let muted = cx.theme().muted_foreground;
        h_flex()
            .flex_none()
            .w_full()
            .h(prefs::scaled(HEADER))
            .px_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_xs()
            .child(
                div()
                    .min_w_0()
                    .flex_shrink(1.)
                    .text_color(muted)
                    .child(faded(format!("Файлов: {}", self.files.len()))),
            )
            .child(stat(added, removed, cx))
            .child(div().flex_1())
            .children(
                [
                    (false, Lucide::Rows2, "Unified", "Изменения в одной колонке"),
                    (
                        true,
                        Lucide::Columns2,
                        "Split",
                        "Было и стало рядом; на узкой ширине — одна колонка",
                    ),
                ]
                .into_iter()
                .map(|(split, icon, label, hint)| {
                    kit::button(if split { "split-diff" } else { "unified-diff" })
                        .quiet(cx)
                        .xsmall()
                        .icon(icon)
                        .when(!self.compact, |button| button.faded_label(label))
                        // Highlight what is actually on screen, rather than
                        // the saved Split preference during narrow fallback.
                        .selected(self.split() == split)
                        .disabled(split && self.narrow)
                        .hint(
                            if split && self.narrow {
                                "Split недоступен: расширьте diff минимум до 100 знакомест"
                            } else {
                                hint
                            },
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_mode(split, cx);
                        }))
                }),
            )
            .child(div().h(prefs::scaled(16.)).w(px(1.)).bg(cx.theme().border))
            .child(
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
            .child(
                kit::copy_button("copy-diffs", "Копировать весь diff", {
                    let view = cx.weak_entity();
                    move |cx| {
                        view.read_with(cx, |view, _| {
                            let patch = view.patch.as_str();
                            (!patch.is_empty()).then(|| patch.to_owned())
                        })
                        .ok()
                        .flatten()
                    }
                })
                .disabled(self.patch.as_str().is_empty()),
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
            self.syntax = self
                .files
                .iter()
                .map(|file| Rc::new(syntax::Syntax::new(file, &self.syntax_theme)))
                .collect();
        }
        let font = Font {
            family: cx.theme().mono_font_family.clone(),
            ..Font::default()
        };
        let font_size = prefs::scaled(12.).to_pixels(window.rem_size());
        if self
            .measured
            .as_ref()
            .is_none_or(|(f, s, _)| f != &font || *s != font_size)
        {
            let run = |len| TextRun {
                len,
                font: font.clone(),
                color: cx.theme().foreground.into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let widths = self
                .files
                .iter()
                .map(|file| {
                    // Hunk headers are metadata in both display modes.
                    file.unified
                        .iter()
                        .map(|&index| {
                            let line = &file.lines[index];
                            let mut text = line.text.replace('\t', "    ");
                            if line.no_newline {
                                text.push_str("  Нет перевода строки");
                            }
                            let text: SharedString = text.into();
                            window
                                .text_system()
                                .shape_line(text.clone(), font_size, &[run(text.len())], None)
                                .width()
                        })
                        .fold(px(0.), |a, b| a.max(b))
                })
                .collect();
            self.measured = Some((font.clone(), font_size, widths));
            self.resized(cx);
        }
        // Like Zed, use actual monospace glyph advances, not a window-size guess.
        let font_id = window.text_system().resolve_font(&font);
        let minimum = window
            .text_system()
            .em_advance(font_id, font_size)
            .unwrap_or(font_size)
            * SPLIT_EMS;
        let view = cx.weak_entity();
        let compact_width = prefs::scaled(480.).to_pixels(window.rem_size());
        let embedded = self.list.is_none();
        let probe = canvas(
            move |bounds, _, cx| {
                let narrow = bounds.size.width < minimum;
                let compact = bounds.size.width < compact_width;
                let height = bounds.size.height;
                cx.defer(move |cx| {
                    let _ = view.update(cx, |this, cx| {
                        if this.narrow != narrow || this.compact != compact {
                            this.narrow = narrow;
                            this.compact = compact;
                            this.resized(cx);
                            cx.notify();
                        }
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
                v_flex()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(content)
                    .vertical_scrollbar(list)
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
