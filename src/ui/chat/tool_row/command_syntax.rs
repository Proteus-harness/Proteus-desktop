//! Retain only bounded resolved spans, never a command, its parser, or a theme.
use std::{
    collections::VecDeque,
    sync::{Arc, Weak},
};

const ENTRIES: usize = 8;
const SAMPLE_BYTES: usize = 32 * 1024;
const TOTAL_BYTES: usize = 64 * 1024;

/// The same immutable shell argument can draw different strings during a
/// disclosure: shortened, expanded, or the unclipped short argument.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Display {
    Short,
    Peek,
    Full,
    Page(usize),
}

struct Sample<S, H> {
    source: Weak<S>,
    display: Display,
    spans: Box<[H]>,
}

pub(super) struct Cache<S, T, H> {
    theme: Weak<T>,
    grammar: Option<u64>,
    slots: VecDeque<Sample<S, H>>,
}

impl<S, T, H> Default for Cache<S, T, H> {
    fn default() -> Self {
        Self {
            theme: Weak::new(),
            grammar: None,
            slots: VecDeque::new(),
        }
    }
}

pub(super) enum Styles<'a, H> {
    Owned(Vec<H>),
    Cached(&'a [H]),
}

impl<S, T, H> Cache<S, T, H> {
    pub(super) fn styles(
        &mut self,
        source: (&Arc<S>, Display),
        theme: &Arc<T>,
        grammar: Option<u64>,
        compute: impl FnOnce() -> (Vec<H>, bool),
    ) -> Styles<'_, H> {
        if self.grammar != grammar || self.theme.as_ptr() != Arc::as_ptr(theme) {
            self.slots.clear();
            self.grammar = grammar;
            self.theme = Arc::downgrade(theme);
        }
        let (source, display) = source;
        if let Some(index) = self.slots.iter().position(|sample| {
            sample.source.as_ptr() == Arc::as_ptr(source) && sample.display == display
        }) {
            let sample = self.slots.remove(index).expect("located syntax sample");
            self.slots.push_back(sample);
            return Styles::Cached(&self.slots.back().expect("restored sample").spans);
        }
        let (spans, complete) = compute();
        let bytes = size_of_val(spans.as_slice());
        if grammar.is_none() || !complete || bytes > SAMPLE_BYTES {
            return Styles::Owned(spans);
        }
        self.slots
            .retain(|sample| sample.source.strong_count() != 0);
        let mut used = self
            .slots
            .iter()
            .map(|sample| size_of_val(sample.spans.as_ref()))
            .sum::<usize>();
        while self.slots.len() == ENTRIES || used + bytes > TOTAL_BYTES {
            let removed = self.slots.pop_front().expect("over-budget syntax cache");
            used -= size_of_val(removed.spans.as_ref());
        }
        self.slots.push_back(Sample {
            source: Arc::downgrade(source),
            display,
            spans: spans.into_boxed_slice(),
        });
        Styles::Cached(&self.slots.back().expect("inserted syntax sample").spans)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    impl<H> Styles<'_, H> {
        fn as_slice(&self) -> &[H] {
            match self {
                Self::Owned(spans) => spans,
                Self::Cached(spans) => spans,
            }
        }
    }

    #[test]
    fn disclosure_tool_revision_theme_and_grammar_have_separate_styles() {
        let mut supplied = 0usize;
        let mut cache = Cache::default();
        let requests = |cache: &mut Cache<usize, usize, usize>,
                        source: &Arc<usize>,
                        variant,
                        theme: &Arc<usize>,
                        grammar| {
            cache
                .styles((source, variant), theme, grammar, || {
                    supplied += 1;
                    (vec![supplied], true)
                })
                .as_slice()[0]
        };
        let mut draw = requests;
        let mut tool = Arc::new(1);
        let mut theme = Arc::new(7);
        assert_eq!(draw(&mut cache, &tool, Display::Peek, &theme, Some(1)), 1);
        assert_eq!(draw(&mut cache, &tool, Display::Full, &theme, Some(1)), 2);
        assert_eq!(draw(&mut cache, &tool, Display::Peek, &theme, Some(1)), 1);
        *Arc::make_mut(&mut tool) = 2;
        assert_eq!(draw(&mut cache, &tool, Display::Peek, &theme, Some(1)), 3);
        *Arc::make_mut(&mut theme) = 9;
        assert_eq!(draw(&mut cache, &tool, Display::Peek, &theme, Some(1)), 4);
        assert_eq!(draw(&mut cache, &tool, Display::Peek, &theme, Some(2)), 5);
        assert_eq!(Arc::strong_count(&tool), 1);
        assert_eq!(Arc::strong_count(&theme), 1);
        drop(tool);
        assert!(
            cache
                .slots
                .iter()
                .all(|sample| sample.source.upgrade().is_none())
        );
    }

    #[test]
    fn bounded_lru_releases_oversized_incomplete_and_unversioned_styles() {
        let mut cache = Cache::default();
        let cases = (0..=ENTRIES).map(Arc::new).collect::<Vec<_>>();
        let theme = Arc::new(());
        for (index, source) in cases.iter().enumerate() {
            assert_eq!(
                cache
                    .styles((source, Display::Short), &theme, Some(9), || {
                        (vec![index], true)
                    })
                    .as_slice()[0],
                index,
            );
        }
        assert_eq!(cache.slots.len(), ENTRIES);
        let calls = Cell::new(0);
        for (generation, complete, size) in [
            (Some(9), false, 1),
            (Some(9), true, SAMPLE_BYTES / size_of::<usize>() + 1),
            (None, true, 1),
        ] {
            for _ in 0..2 {
                let result = cache.styles((&cases[0], Display::Short), &theme, generation, || {
                    calls.set(calls.get() + 1);
                    (vec![99; size], complete)
                });
                assert!(matches!(&result, Styles::Owned(_)));
                assert_eq!(result.as_slice().len(), size);
            }
        }
        assert_eq!(calls.get(), 6);
        assert!(cache.slots.is_empty());
    }
    #[test]
    fn large_styles_obey_one_combined_budget_and_hits_update_recency() {
        let mut cache = Cache::default();
        let theme = Arc::new(());
        let tools = (0..5).map(Arc::new).collect::<Vec<_>>();
        for source in &tools[..4] {
            cache.styles((source, Display::Full), &theme, Some(1), || {
                (vec![[0u8; 1024]; 16], true)
            });
        }
        cache.styles((&tools[0], Display::Full), &theme, Some(1), || {
            panic!("cached first source")
        });
        cache.styles((&tools[4], Display::Full), &theme, Some(1), || {
            (vec![[0u8; 1024]; 16], true)
        });
        assert_eq!(cache.slots.len(), 4);
        assert_eq!(
            cache
                .slots
                .iter()
                .map(|sample| size_of_val(sample.spans.as_ref()))
                .sum::<usize>(),
            TOTAL_BYTES,
        );
        assert!(
            cache
                .slots
                .iter()
                .any(|sample| sample.source.as_ptr() == Arc::as_ptr(&tools[0]))
        );
        assert!(
            !cache
                .slots
                .iter()
                .any(|sample| sample.source.as_ptr() == Arc::as_ptr(&tools[1]))
        );
    }
}
