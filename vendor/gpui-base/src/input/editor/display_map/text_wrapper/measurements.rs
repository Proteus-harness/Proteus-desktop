//! Bounded exact substring widths survive width-only reflows and appends to a long draft.

use gpui::Pixels;
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

/// Keep only scalar results; native shaped runs and their GPU resources remain frame-owned.
#[derive(Default)]
pub(super) struct WidthMeasurements {
    /// Content keys also share common prefixes and suffixes between logical source lines.
    widths: HashMap<Arc<str>, Pixels>,
    /// FIFO eviction bounds retained source fragments without rescanning the document.
    order: VecDeque<Arc<str>>,
    /// Payload budget is separate from the entry limit that bounds map/queue overhead.
    text_bytes: usize,
    #[cfg(feature = "gpui-fast")]
    font_generation: usize,
}

impl WidthMeasurements {
    /// Return the exact native width previously measured with the current font configuration.
    pub(super) fn measure(&mut self, text: &str, measure: impl FnOnce() -> Pixels) -> Pixels {
        const MAX_ENTRIES: usize = 32_768;
        const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;
        if let Some(width) = self.widths.get(text) {
            return *width;
        }
        let width = measure();
        if text.len() > MAX_TEXT_BYTES {
            return width;
        }
        while self.widths.len() >= MAX_ENTRIES || self.text_bytes + text.len() > MAX_TEXT_BYTES {
            let Some(expired) = self.order.pop_front() else {
                break;
            };
            self.text_bytes -= expired.len();
            self.widths.remove(&expired);
        }
        let key: Arc<str> = text.into();
        self.text_bytes += key.len();
        self.order.push_back(key.clone());
        self.widths.insert(key, width);
        width
    }

    /// A font family can resolve to different glyphs even when its name and size stay put.
    pub(super) fn begin_pass(&mut self, reuse: super::Reuse, _cx: &gpui::App) {
        let keep = reuse == super::Reuse::Measurements;
        #[cfg(feature = "gpui-fast")]
        let keep = {
            let generation = _cx.text_system().font_database_generation();
            let previous = std::mem::replace(&mut self.font_generation, generation);
            keep && previous == generation
        };
        if keep {
            return;
        }
        self.widths.clear();
        self.order.clear();
        self.text_bytes = 0;
    }
}

#[cfg(all(test, feature = "gpui-fast"))]
mod tests {
    use super::super::TextWrapper;
    use crate::input::RopeExt as _;
    use gpui::{TestAppContext, font, px};
    use ropey::Rope;
    use std::sync::Arc;

    #[gpui::test]
    fn appending_preserves_measured_prefixes_but_replacing_releases_them(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let mut text = Rope::from("    abcdef ghi 42 word ".repeat(256));
            let mut wrapper = TextWrapper::new(font("Arial"), px(13.5), Some(px(155.)));
            // Exercise the proportional-font path even on a monospace test platform.
            wrapper.monospace = Some(None);
            wrapper.prepare_if_need(&text, cx);
            let held = |wrapper: &TextWrapper| {
                let cache = wrapper.width_measurements.borrow();
                let key = cache.order.iter().find(|k| k.len() >= 4).unwrap();
                Arc::downgrade(key)
            };
            let check = |wrapper: &TextWrapper, cx: &mut gpui::App| {
                let mut fresh =
                    TextWrapper::new(wrapper.font.clone(), wrapper.font_size, wrapper.wrap_width);
                fresh.monospace = Some(None);
                fresh.prepare_if_need(&wrapper.text, cx);
                assert_eq!(wrapper.len(), fresh.len());
                assert_eq!(wrapper.lines_count(), fresh.lines_count());
                for (a, b) in wrapper.iter_lines().zip(fresh.iter_lines()) {
                    assert_eq!(a.wrapped_lines, b.wrapped_lines);
                    assert_eq!(a.indent, b.indent);
                }
            };
            let old = held(&wrapper);
            for (i, added) in ["fi", "\u{301}", " 🐦", "->file.rs"]
                .into_iter()
                .enumerate()
            {
                let before = text.clone();
                let end = text.len();
                text.replace(end..end, added);
                if i % 2 == 0 {
                    wrapper.update(&text, &(end..end), added.len(), cx);
                } else {
                    wrapper.update_batch(&before, &text, &[(end..end, added.len())], cx);
                }
                assert!(
                    old.upgrade().is_some(),
                    "a prefix was remeasured for {added:?}"
                );
                check(&wrapper, cx);
            }
            let before = text.clone();
            let end = text.len();
            cx.text_system().add_fonts(Vec::new()).unwrap();
            text.replace(end..end, "x");
            wrapper.update_batch(&before, &text, &[(end..end, 1)], cx);
            assert!(
                old.upgrade().is_none(),
                "font reload must invalidate widths"
            );
            check(&wrapper, cx);

            let old = held(&wrapper);
            let end = text.len();
            text.replace(end - 1..end, "");
            wrapper.update(&text, &(end - 1..end), 0, cx);
            assert!(
                old.upgrade().is_none(),
                "deletions must discard the old text"
            );
            check(&wrapper, cx);
            let old = held(&wrapper);
            let before = text.clone();
            let end = text.len();
            text.replace(end..end, "\n");
            wrapper.update_batch(&before, &text, &[(end..end, 1)], cx);
            assert!(old.upgrade().is_none(), "a hard break ends append reuse");
            check(&wrapper, cx);

            let old = held(&wrapper);
            wrapper.set_font(font("Arial"), px(19.75), cx);
            assert!(old.upgrade().is_none());
            check(&wrapper, cx);
            let old = held(&wrapper);
            let len = text.len();
            text.replace(0..len, "another draft");
            wrapper.update(&text, &(0..len), text.len(), cx);
            assert!(old.upgrade().is_none());
            check(&wrapper, cx);
        });
    }
}
