//! File widths are independent of syntax colors and disclosure/list geometry.
//! A patch update can retain an exact file's width while its neighbors change.

use crate::diff::File;
use gpui_kit::component::ActiveTheme;
use gpui_kit::{Context, Font, Pixels, ScrollHandle, Task, TextRun, Window, WindowTextSystem, px};
use std::sync::Arc;

/// Keep exact files, allow metadata-only replacements to reuse finished
/// syntax, and return a separate remap for already measured widths. Width shaping does not see Git metadata
/// or line numbers, only the rendered text and the missing-newline suffix.
pub(super) fn retain_unchanged_files(
    previous: &[Arc<File>],
    files: &mut [Arc<File>],
    indices: &mut [Option<usize>],
    width_known: impl Fn(usize) -> bool,
    syntax_ready: impl Fn(usize) -> bool,
) -> Vec<Option<usize>> {
    debug_assert_eq!(files.len(), indices.len());
    files
        .iter_mut()
        .zip(indices)
        .map(|(file, index)| {
            let i = (*index)?;
            let old = &previous[i];
            if Arc::ptr_eq(old, file)
                || (old.patch.as_str().len() == file.patch.as_str().len() && old == file)
            {
                // A retained row or Copy button may still own this parsed file.
                *file = Arc::clone(old);
                return Some(i);
            }
            // An in-flight syntax task holds a weak reference to the old
            // file, so only a completed result can outlive a replacement.
            // Equal raw blocks preserve line kinds and hunk separators;
            // the syntax sides also depend on the old and new paths.
            if !(syntax_ready(i)
                && old.path == file.path
                && old.old_path == file.old_path
                && old.lines.len() == file.lines.len()
                && !old.patch.is_empty()
                && old.patch == file.patch)
            {
                *index = None;
            }
            (width_known(i)
                && old.lines.len() == file.lines.len()
                && old.lines.iter().zip(&file.lines).all(|(before, after)| {
                    before.no_newline == after.no_newline && before.text == after.text
                }))
            .then_some(i)
        })
        .collect()
}

/// One winning row certifies the known maximum; no per-line widths are kept.
#[derive(Clone)]
struct SingleWidth {
    maximum: Pixels,
    witness: usize,
    changed: Option<std::ops::Range<usize>>,
}

fn same_width_source(before: &crate::diff::Line, after: &crate::diff::Line) -> bool {
    before.no_newline == after.no_newline && before.text == after.text
}

fn partial_width(before: &File, after: &File, old: &SingleWidth) -> Option<SingleWidth> {
    if before.lines.len().min(after.lines.len()) < 512 || old.changed.is_some() {
        return None;
    }
    let shared = before.lines.len().min(after.lines.len());
    let prefix = before
        .lines
        .iter()
        .zip(&after.lines)
        .take_while(|(a, b)| same_width_source(a, b))
        .count();
    let suffix = before.lines[prefix..]
        .iter()
        .rev()
        .zip(after.lines[prefix..].iter().rev())
        .take_while(|(a, b)| same_width_source(a, b))
        .count();
    if prefix + suffix < shared / 2 {
        return None;
    }
    // Equal rendered source implies equal width with the same font/size.
    // The surviving witness certifies that deleting other rows cannot
    // reduce the old maximum; only the changed middle can increase it.
    let witness = if old.witness < prefix {
        old.witness
    } else if old.witness >= before.lines.len() - suffix {
        after.lines.len() - (before.lines.len() - old.witness)
    } else {
        return None;
    };
    Some(SingleWidth {
        maximum: old.maximum,
        witness,
        changed: Some(prefix..after.lines.len() - suffix),
    })
}

#[derive(Default)]
pub(super) struct Measurements {
    style: Option<(Font, Pixels)>,
    widths: Vec<Option<Pixels>>,
    // Only large, single-file document patches track a witness.
    single: Option<SingleWidth>,
    /// Preserve the constant-time warm render path instead of scanning every
    /// file's optional slot on each animation frame.
    pending: bool,
    font_generation: usize,
    // Replacing the input or font cancels any incomplete batch.
    task: Option<Task<()>>,
}

impl Measurements {
    pub(super) fn reuse(&mut self, unchanged: &[Option<usize>]) {
        if self.style.is_none() {
            return;
        }
        self.task = None;
        self.single = None;
        self.widths = unchanged
            .iter()
            .map(|index| index.and_then(|index| self.widths[index]))
            .collect();
        self.pending = self.widths.iter().any(Option::is_none);
    }

    pub(super) fn reuse_changes(
        &mut self,
        unchanged: &[Option<usize>],
        previous: &[Arc<File>],
        files: &[Arc<File>],
        document: bool,
    ) {
        let single = if document
            && let ([before], [after]) = (previous, files)
            && before.path == after.path
            && self.has_width(0)
            && let Some(old) = self.single.as_ref().filter(|old| old.changed.is_none())
        {
            if unchanged == [Some(0)] {
                Some(old.clone())
            } else {
                partial_width(before, after, old)
            }
        } else {
            None
        };
        self.reuse(unchanged);
        self.single = single;
    }

    #[cfg(test)]
    pub(super) fn partial_rows(&self) -> Option<std::ops::Range<usize>> {
        self.single.as_ref()?.changed.clone()
    }

    fn prepare(&mut self, font: &Font, size: Pixels, count: usize) -> bool {
        if self
            .style
            .as_ref()
            .is_none_or(|(cached_font, cached_size)| cached_font != font || *cached_size != size)
        {
            self.task = None;
            self.single = None;
            self.style = Some((font.clone(), size));
            self.widths.clear();
            self.widths.resize(count, None);
            self.pending = true;
        }
        debug_assert_eq!(self.widths.len(), count);
        self.pending && self.task.is_none()
    }

    /// Return whether measurement ran, so the owning list still invalidates
    /// geometry after the initial pass, a font change or a missing file width.
    pub(super) fn measure(
        &mut self,
        font: &Font,
        size: Pixels,
        files: &[Arc<File>],
        mut measure: impl FnMut(&File) -> Pixels,
    ) -> bool {
        if !self.prepare(font, size, files.len()) {
            return false;
        }
        for (width, file) in self.widths.iter_mut().zip(files) {
            if width.is_none() {
                *width = Some(measure(file));
            }
        }
        self.pending = false;
        true
    }

    pub(super) fn has_width(&self, index: usize) -> bool {
        self.widths.get(index).is_some_and(Option::is_some)
    }

    pub(super) fn get(&self, index: usize) -> Pixels {
        self.widths.get(index).copied().flatten().unwrap_or(px(0.))
    }

    pub(super) fn for_display(
        &self,
        index: usize,
        horizontal: &ScrollHandle,
        window: &Window,
    ) -> Pixels {
        // The handle follows the same path across edits. A zero-width frame
        // would clamp its offset to the left before the new extent arrives.
        if self.pending && self.widths[index].is_none() && horizontal.max_offset().x > px(0.) {
            let previous = horizontal.bounds().size.width + horizontal.max_offset().x;
            return (previous - super::lines::gutter_width(window)).max(px(0.));
        }
        self.get(index)
    }
}

fn max_width<'a>(
    lines: &'a [crate::diff::Line],
    system: &WindowTextSystem,
    run: &mut TextRun,
    size: Pixels,
    previous: &mut Option<(&'a str, bool)>,
) -> Pixels {
    lines
        .iter()
        .filter(|line| {
            // Repeated generated or blank rows contribute the same width.
            // Skip tab expansion and shaping, not just a second max().
            let source = (line.text.as_str(), line.no_newline);
            previous.replace(source) != Some(source)
        })
        .map(|line| line_width(line, system, run, size))
        .fold(px(0.), |a, b| a.max(b))
}

fn line_width(
    line: &crate::diff::Line,
    system: &WindowTextSystem,
    run: &mut TextRun,
    size: Pixels,
) -> Pixels {
    let mut text = super::syntax::expand_tabs(&line.text);
    if line.no_newline {
        text.to_mut().push_str("  Нет перевода строки");
    }
    run.len = text.len();
    let text: gpui_kit::SharedString = text.into();
    system
        .layout_line(text, size, std::slice::from_ref(run), None)
        .width
}

/// The exact same scalar measurement as max_width, with a winning row.
fn max_width_witness<'a>(
    lines: &'a [crate::diff::Line],
    system: &WindowTextSystem,
    run: &mut TextRun,
    size: Pixels,
    previous: &mut Option<(&'a str, bool)>,
    first: usize,
    maximum: &mut Pixels,
    witness: &mut Option<usize>,
) {
    for (index, line) in lines.iter().enumerate() {
        let source = (line.text.as_str(), line.no_newline);
        if previous.replace(source) == Some(source) {
            continue;
        }
        let width = line_width(line, system, run, size);
        if width > *maximum {
            *witness = Some(first + index);
        }
        *maximum = (*maximum).max(width);
    }
}

impl super::DiffView {
    pub(super) fn measure_widths(
        &mut self,
        font: Font,
        size: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let generation = cx.text_system().font_database_generation();
        if self.measured.font_generation != generation {
            self.measured.font_generation = generation;
            self.measured.style = None;
        }
        if !self.measured.prepare(&font, size, self.files.len()) {
            return false;
        }
        let mut run = TextRun {
            len: 0,
            font: font.clone(),
            color: cx.theme().foreground.into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let mut rows = 0usize;
        let mut bytes = 0usize;
        let large = self
            .files
            .iter()
            .zip(&self.measured.widths)
            .any(|(file, width)| {
                if width.is_none() {
                    rows += file.lines.len();
                    bytes += file.patch.as_str().len();
                }
                rows >= 512 || bytes >= 32 * 1024
            });
        if !large {
            return self.measured.measure(&font, size, &self.files, |file| {
                max_width(&file.lines, window.text_system(), &mut run, size, &mut None)
            });
        }

        // The list already knows every row's height. Show it immediately and
        // publish the exact horizontal extents once. A short-lived layout cache
        // per chunk prevents a large patch from filling the window's cache.
        let pending: Vec<_> = self
            .files
            .iter()
            .enumerate()
            .filter(|(i, _)| self.measured.widths[*i].is_none())
            .map(|(i, file)| (i, Arc::clone(file)))
            .collect();
        let system = Arc::clone(cx.text_system());
        let single_document = self.list.is_some() && self.files.len() == 1;
        let partial = self
            .measured
            .single
            .clone()
            .filter(|single| single.changed.is_some());
        let work = cx.background_executor().spawn(async move {
            let mut result = Vec::with_capacity(pending.len());
            let mut single = None;
            for (i, file) in pending {
                if single_document && file.lines.len() >= 512 {
                    let (mut maximum, mut witness, changed) = match &partial {
                        Some(partial) => (
                            partial.maximum,
                            Some(partial.witness),
                            partial.changed.clone().unwrap(),
                        ),
                        None => (px(0.), None, 0..file.lines.len()),
                    };
                    let mut previous = None;
                    for (chunk_index, chunk) in file.lines[changed.clone()].chunks(128).enumerate()
                    {
                        max_width_witness(
                            chunk,
                            &WindowTextSystem::new(system.clone()),
                            &mut run,
                            size,
                            &mut previous,
                            changed.start + chunk_index * 128,
                            &mut maximum,
                            &mut witness,
                        );
                        futures_lite::future::yield_now().await;
                    }
                    single = witness
                        .filter(|_| maximum.as_f32().is_finite())
                        .map(|witness| SingleWidth {
                            maximum,
                            witness,
                            changed: None,
                        });
                    result.push((i, maximum));
                    continue;
                }
                let mut width = px(0.);
                let mut previous = None;
                for chunk in file.lines.chunks(128) {
                    let measured = max_width(
                        chunk,
                        &WindowTextSystem::new(system.clone()),
                        &mut run,
                        size,
                        &mut previous,
                    );
                    width = width.max(measured);
                    futures_lite::future::yield_now().await;
                }
                result.push((i, width));
            }
            (result, single)
        });
        self.measured.task = Some(cx.spawn(async move |view, cx| {
            let (result, single) = work.await;
            let _ = view.update(cx, |view, cx| {
                for (index, width) in result {
                    view.measured.widths[index] = Some(width);
                }
                view.measured.single = single;
                view.measured.pending = false;
                view.resized(cx);
                cx.notify();
            });
        }));
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::{self, FileInfo};

    fn parsed(path: &str, added: &str, no_newline: bool) -> Arc<File> {
        let note = if no_newline {
            "\\ No newline at end of file\n"
        } else {
            ""
        };
        let patch = format!(
            "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-before\n+{added}\n{note}"
        );
        Arc::new(diff::parse(&patch, &[]).remove(0))
    }

    fn matches(previous: &[Arc<File>], files: &[Arc<File>]) -> Vec<Option<usize>> {
        // Reference the established first-path rule independently of the
        // indexed production lookup. File equality is checked by production.
        let mut paths: Vec<_> = files
            .iter()
            .map(|file| previous.iter().position(|old| old.path == file.path))
            .collect();
        let mut files = files.to_vec();
        let remap = retain_unchanged_files(previous, &mut files, &mut paths, |_| true, |_| false);
        for (file, i) in files.iter().zip(&paths) {
            if let Some(i) = i {
                assert!(Arc::ptr_eq(file, &previous[*i]));
            }
        }
        remap
    }

    /// A deterministic metric, not a native font benchmark. The production
    /// File parser supplies tabs, UTF-8, hunk visibility and newline notices.
    fn width(file: &File, font: &Font, size: Pixels) -> Pixels {
        let unit = f32::from(size) + font.family.len() as f32 + font.weight.0;
        let columns = file
            .lines
            .iter()
            .map(|line| {
                let mut text = line.text.replace('\t', "    ");
                if line.no_newline {
                    text.push_str("  Нет перевода строки");
                }
                text.chars().count()
            })
            .max()
            .unwrap_or(0);
        px(columns as f32 * unit)
    }

    #[test]
    fn diff_width_cache_matches_full_measurement_across_file_and_font_changes() {
        let a = parsed("a.txt", "short", false);
        let changed_a = parsed("a.txt", "длинная\tстрока", true);
        let b = parsed("b.txt", "another file", false);
        let changed_b = parsed("b.txt", "changed", false);
        let note = Arc::new(
            diff::parse(
                "",
                &[FileInfo {
                    path: "binary.dat".into(),
                    message: Some("Двоичный файл".into()),
                    ..Default::default()
                }],
            )
            .remove(0),
        );
        let states = vec![
            vec![],
            vec![a.clone()],
            vec![b.clone()],
            vec![a.clone(), b.clone()],
            vec![b.clone(), a.clone()],
            vec![changed_a.clone(), b.clone()],
            vec![a.clone(), changed_b],
            vec![a.clone(), changed_a.clone()],
            vec![changed_a, a.clone()],
            vec![a.clone(), a.clone()],
            vec![note.clone()],
            vec![a, note, b],
        ];
        let font = Font {
            family: "fixture-a".into(),
            ..Font::default()
        };
        let size = px(12.);
        let styles = [
            (font.clone(), size),
            (
                Font {
                    family: "fixture-b".into(),
                    ..font.clone()
                },
                size,
            ),
            (font.clone().bold(), size),
            (font.clone(), px(14.)),
        ];
        let mut cases = 0;
        for previous in &states {
            for next in &states {
                // Do not rely on Rc identity: parsed updates own fresh Files.
                let next: Vec<_> = next.iter().map(|file| Arc::new((**file).clone())).collect();
                for (new_font, new_size) in &styles {
                    let mut cache = Measurements::default();
                    let mut cold_calls = 0;
                    assert!(cache.measure(&font, size, previous, |file| {
                        cold_calls += 1;
                        width(file, &font, size)
                    }));
                    assert_eq!(cold_calls, previous.len());
                    let unchanged = matches(previous, &next);
                    let changed_style = &font != new_font || size != *new_size;
                    let expected_calls = if changed_style {
                        next.len()
                    } else {
                        unchanged.iter().filter(|index| index.is_none()).count()
                    };
                    cache.reuse(&unchanged);
                    let mut calls = 0;
                    let measured = cache.measure(new_font, *new_size, &next, |file| {
                        calls += 1;
                        width(file, new_font, *new_size)
                    });
                    assert_eq!(calls, expected_calls);
                    assert_eq!(measured, changed_style || expected_calls != 0);
                    for (index, file) in next.iter().enumerate() {
                        assert_eq!(cache.get(index), width(file, new_font, *new_size));
                    }
                    assert!(!cache.measure(new_font, *new_size, &next, |_| {
                        panic!("warm renders must not reshape files")
                    }));
                    cases += 1;
                }
            }
        }
        assert_eq!(cases, 576);
    }

    #[test]
    fn different_raw_index_header_lengths_only_reuse_rendered_widths() {
        let file = |left: &str, right: &str| {
            let patch = format!(
                "diff --git a/a.txt b/a.txt\nindex {left}..{right} 100644\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-before\n+after\n"
            );
            Arc::new(diff::parse(&patch, &[]).remove(0))
        };
        let before = file("0123456", "89abcde");
        let after = file(
            "0123456789abcdef0123456789abcdef01234567",
            "89abcdef0123456789abcdef0123456789abcdef",
        );
        assert_eq!(before.lines, after.lines);
        assert_ne!(before.patch.as_str().len(), after.patch.as_str().len());
        let mut current = [after.clone()];
        let mut syntax = [Some(0)];
        let widths =
            retain_unchanged_files(&[before], &mut current, &mut syntax, |_| true, |_| true);
        assert_eq!(widths, [Some(0)]);
        assert_eq!(syntax, [None]);
        assert!(Arc::ptr_eq(&current[0], &after));
    }

    #[::core::prelude::v1::test]
    fn metadata_refresh_keeps_widths_but_newline_notices_do_not() {
        let before = parsed("a.txt", "same text", false);
        let mut refreshed = (*before).clone();
        refreshed.status = "conflict".into();
        refreshed.lines[1].new = Some(200);
        let refreshed = Arc::new(refreshed);
        let next = [Arc::clone(&refreshed)];
        let previous = [before];
        let font = Font::default();
        let size = px(12.);
        let mut cache = Measurements::default();
        cache.measure(&font, size, &previous, |file| width(file, &font, size));

        cache.reuse(&matches(&previous, &next));
        assert!(!cache.measure(&font, size, &next, |_| {
            panic!("metadata-only update reshaped otherwise identical lines")
        }));
        assert_eq!(cache.get(0), width(&refreshed, &font, size));

        let modified = [parsed("a.txt", "same text", true)];
        cache.reuse(&matches(&next, &modified));
        assert!(cache.measure(&font, size, &modified, |file| width(file, &font, size)));
        assert_eq!(cache.get(0), width(&modified[0], &font, size));
    }

    #[test]
    fn diff_width_cache_preserves_missing_slots_through_unmeasured_updates() {
        let a = parsed("a.txt", "one", false);
        let b = parsed("b.txt", "second", false);
        let changed_a = parsed("a.txt", "changed before rendering", false);
        let new_file = parsed("new.txt", "new", false);
        let font = Font::default();
        let size = px(12.);
        let previous = vec![a, b.clone()];
        let mut cache = Measurements::default();
        cache.measure(&font, size, &previous, |file| width(file, &font, size));

        let intermediate = vec![changed_a.clone(), b.clone()];
        cache.reuse(&matches(&previous, &intermediate));
        assert_eq!(cache.get(0), px(0.));
        let next = vec![b, changed_a, new_file];
        cache.reuse(&matches(&intermediate, &next));
        let mut calls = Vec::new();
        cache.measure(&font, size, &next, |file| {
            calls.push(file.path.clone());
            width(file, &font, size)
        });
        assert_eq!(calls, ["a.txt", "new.txt"]);
        for (index, file) in next.iter().enumerate() {
            assert_eq!(cache.get(index), width(file, &font, size));
        }
    }
}
