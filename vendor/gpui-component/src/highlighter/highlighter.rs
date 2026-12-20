#[cfg(test)]
use crate::highlighter::HighlightTheme;
use crate::highlighter::LanguageRegistry;

use anyhow::{Context, Result, anyhow};
use gpui::{HighlightStyle, SharedString};
use gpui_base::input::RopeExt as _;
use ropey::{ChunkCursor, Rope};
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{
    collections::HashMap,
    ops::{ControlFlow, Range},
};
use sum_tree::Bias;
use tree_sitter::{
    InputEdit, ParseOptions, Parser, Point, Query, QueryCursor, QueryCursorOptions,
    StreamingIterator, Tree,
};

const MAX_INJECTION_RANGES: usize = 4096;
const MAX_INJECTION_BYTES: usize = 512 * 1024;
const MAX_INJECTION_LANGUAGE_BYTES: usize = 64;
/// Parse attempts, not resulting layers: a failed parse still spends budget.
/// Matches past it keep host highlighting but get no injected tokens.
const MAX_NON_COMBINED_INJECTION_PARSES: usize = 512;
const INJECTION_PARSE_TIMEOUT: Duration = Duration::from_millis(20);

/// Only immutable queries are shared. Each editor still creates its own
/// parser, tree, captures, injection layers, text and incremental edit state.
#[derive(Clone)]
struct PreparedQueries {
    query: Arc<Query>,
    injections_query: Option<Arc<Query>>,
    locals_pattern_index: usize,
    highlights_pattern_index: usize,
}

thread_local! {
    static RECENT: std::cell::RefCell<Vec<(super::GrammarConfig, PreparedQueries)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

impl PreparedQueries {
    fn for_config(
        config: &super::GrammarConfig,
        grammar: &tree_sitter::Language,
    ) -> Result<Self> {
        // A parser factory can supply a different grammar on every call.
        // Compare the full config (including query sources) and actual grammar.
        if config.language.as_ref() != Some(grammar) {
            return Self::compile(config, grammar);
        }
        if let Some(hit) = Self::cached(config) {
            return Ok(hit);
        }
        let prepared = Self::compile(config, grammar)?;
        prepared.remember(config);
        Ok(prepared)
    }

    fn cached(config: &super::GrammarConfig) -> Option<Self> {
        RECENT.with(|cache| {
            let mut entries = cache.borrow_mut();
            let index = entries.iter().position(|(key, _)| key == config)?;
            entries[index..].rotate_left(1);
            entries.last().map(|(_, value)| value.clone())
        })
    }

    fn remember(&self, config: &super::GrammarConfig) {
        RECENT.with(|cache| {
            let mut entries = cache.borrow_mut();
            entries.retain(|(key, _)| key != config);
            if entries.len() == 4 {
                entries.remove(0);
            }
            entries.push((config.clone(), self.clone()));
        });
    }

    fn compile(config: &super::GrammarConfig, grammar: &tree_sitter::Language) -> Result<Self> {
        // Concatenate the query strings, keeping track of the start offset of each section.
        let mut query_source = String::new();
        query_source.push_str(&config.injections);
        let locals_query_offset = query_source.len();
        query_source.push_str(&config.locals);
        let highlights_query_offset = query_source.len();
        query_source.push_str(&config.highlights);

        // Construct a single query by concatenating the three query strings, but record the
        // range of pattern indices that belong to each individual string.
        let mut query = Query::new(grammar, &query_source).context("new query")?;

        let mut locals_pattern_index = 0;
        let mut highlights_pattern_index = 0;
        for i in 0..(query.pattern_count()) {
            let pattern_offset = query.start_byte_for_pattern(i);
            if pattern_offset < highlights_query_offset {
                highlights_pattern_index += 1;
            }
            if pattern_offset < locals_query_offset {
                locals_pattern_index += 1;
            }
        }

        let injections_query = if !config.injections.is_empty() {
            Query::new(grammar, &config.injections).ok().map(Arc::new)
        } else {
            None
        };

        // Injection layers are computed separately during parsing, so do not
        // emit injection captures from the main highlight query.
        for pattern_index in 0..locals_pattern_index {
            query.disable_pattern(pattern_index);
        }

        Ok(Self {
            query: Arc::new(query),
            injections_query,
            locals_pattern_index,
            highlights_pattern_index,
        })
    }
}

// The editor owns its temporary factory. Neither a disappearing row nor
// one which has switched languages should be held alive by a pending compile.
type PreviewFactory = gpui_base::input::InputHighlighterFactory;
struct PreviewWaiter {
    editor: gpui::WeakEntity<gpui_base::input::EditorState>,
    owner: std::rc::Weak<()>,
}

#[derive(Default)]
struct PreviewJobs(Vec<(super::GrammarConfig, Vec<PreviewWaiter>)>);
impl gpui::Global for PreviewJobs {}

/// For read-only previews only. Show the full source while the first query
/// compiles. Edits, selection and geometry remain native to the same editor.
/// Reinstall this factory if the declared language or its registration changes.
pub fn preview_highlighter_factory(
    language: &str,
    cx: &mut gpui::Context<gpui_base::input::EditorState>,
) -> gpui_base::input::InputHighlighterFactory {
    use std::rc::Rc;

    let Some(config) = LanguageRegistry::singleton().static_config(language) else {
        return super::input_highlighter_factory();
    };
    if RECENT.with(|recent| recent.borrow().iter().any(|(key, _)| key == &config)) {
        return super::input_adapter::preview_input_highlighter_factory();
    }

    let owner = Rc::new(());
    let waiter = PreviewWaiter {
        editor: cx.weak_entity(),
        owner: Rc::downgrade(&owner),
    };
    let pending: PreviewFactory = Rc::new(move |_| {
        let _ = &owner;
        None
    });
    let jobs = &mut cx.default_global::<PreviewJobs>().0;
    if let Some((_, waiters)) = jobs.iter_mut().find(|(key, _)| key == &config) {
        waiters.push(waiter);
        return pending;
    }
    jobs.push((config.clone(), vec![waiter]));

    let compile = cx.background_executor().spawn(async move {
        let grammar = config.language.as_ref().expect("static grammar");
        let queries = PreparedQueries::compile(&config, grammar);
        (config, queries)
    });
    cx.spawn(async move |_, cx| {
        let (config, result) = compile.await;
        cx.update(|cx| {
            let jobs = &mut cx.global_mut::<PreviewJobs>().0;
            let Some(index) = jobs.iter().position(|(key, _)| key == &config) else {
                return;
            };
            let (_, waiters) = jobs.swap_remove(index);
            let mut installed = false;
            let preview = super::input_adapter::preview_input_highlighter_factory();
            for waiter in waiters {
                if waiter.owner.upgrade().is_none() {
                    continue;
                }
                let _ = waiter.editor.update(cx, |editor, cx| {
                    let name = editor.language_name();
                    let current = LanguageRegistry::singleton().static_config(&name);
                    if current.as_ref() != Some(&config) {
                        // The registry changed before completion. A new job
                        // can be queued now that the old job is unregistered.
                        let factory = preview_highlighter_factory(&name, cx);
                        editor.set_highlighter_factory(factory, cx);
                    } else if let Ok(queries) = &result {
                        if !installed {
                            queries.remember(&config);
                            installed = true;
                        }
                        // Keep only the preview factory. Render reads the latest
                        // source and selection, with no per-row cache of queries.
                        editor.set_highlighter_factory(preview.clone(), cx);
                    }
                });
            }
            if let Err(error) = result {
                tracing::warn!("Preview query failed for {}: {error:#}", config.name);
            }
        });
    })
    .detach();
    pending
}

#[cfg(all(test, feature = "tree-sitter-rust"))]
#[test]
fn shared_rust_queries_keep_independent_buffers_and_respect_configuration() {
    let mut first = SyntaxHighlighter::new("rust");
    let mut second = SyntaxHighlighter::new("rust");
    assert!(Arc::ptr_eq(first.query.as_ref().unwrap(), second.query.as_ref().unwrap()));
    let a = Rope::from_str("fn a() {}");
    let b = Rope::from_str("fn other() { let x = 1; }");
    assert!(first.update(None, &a, None));
    assert!(second.update(None, &b, None));
    assert_eq!(first.text, a);
    assert_eq!(second.text, b);
    assert_ne!(first.tree().unwrap().root_node().end_byte(), second.tree().unwrap().root_node().end_byte());
    let mut config = LanguageRegistry::singleton().language("rust").unwrap();
    let grammar = config.language.clone().unwrap();
    config.highlights = "(identifier) @variable".into();
    let changed = PreparedQueries::for_config(&config, &grammar).unwrap();
    assert!(!Arc::ptr_eq(first.query.as_ref().unwrap(), &changed.query));
    config.language = None;
    let dynamic = PreparedQueries::for_config(&config, &grammar).unwrap();
    let another = PreparedQueries::for_config(&config, &grammar).unwrap();
    assert!(!Arc::ptr_eq(&dynamic.query, &another.query));
}

/// A syntax highlighter that supports incremental parsing, multiline text,
/// and caching of highlight results.
#[allow(unused)]
pub struct SyntaxHighlighter {
    language: SharedString,
    query: Option<Arc<Query>>,
    /// The full injections query. This is used to build injection layers during parsing.
    injections_query: Option<Arc<Query>>,

    locals_pattern_index: usize,
    highlights_pattern_index: usize,
    // highlight_indices: Vec<Option<Highlight>>,
    non_local_variable_patterns: Vec<bool>,
    injection_content_capture_index: Option<u32>,
    injection_language_capture_index: Option<u32>,
    local_scope_capture_index: Option<u32>,
    local_def_capture_index: Option<u32>,
    local_def_value_capture_index: Option<u32>,
    local_ref_capture_index: Option<u32>,

    /// The last parsed source text.
    text: Rope,
    background_pending: bool,
    parser: Parser,
    /// The last parsed tree.
    tree: Option<Tree>,
    preview: Option<PreviewSpans>,

    /// Parsed injection trees.
    /// These are built once in update() and queried multiple times in match_styles().
    injection_layers: Vec<InjectionLayer>,
}

// A dense tree can cost several MiB even for a short code fence. Only
// background parses of read-only, non-folding previews may discard it.
const MIN_PREVIEW_NODES: usize = 32 * 1024;

struct PreviewSpan {
    start: u32,
    end: u32,
    capture: u32,
}

pub(super) struct PreviewSpans {
    spans: Box<[PreviewSpan]>,
    names: Box<[SharedString]>,
}

impl PreviewSpans {
    fn collect(
        tree: &Tree,
        text: &Rope,
        query: &Query,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<Self> {
        if tree.root_node().descendant_count() < MIN_PREVIEW_NODES || text.len() > u32::MAX as usize
        {
            return None;
        }
        let mut spans: Vec<PreviewSpan> = Vec::new();
        let mut cursor = QueryCursor::new();
        let mut progress = |_: &tree_sitter::QueryCursorState| {
            if cancelled() {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        };
        let mut matches = cursor.matches_with_options(
            query,
            tree.root_node(),
            TextProvider(text),
            QueryCursorOptions::new().progress_callback(&mut progress),
        );
        while let Some(m) = matches.next() {
            if cancelled() {
                return None;
            }
            for cap in m.captures {
                let start = cap.node.start_byte() as u32;
                let end = cap.node.end_byte() as u32;
                if let Some(prev) = spans.last() {
                    // match_styles gives consecutive identical ranges the
                    // first capture's name. Keep the tree for nested styles
                    // or queries whose matches arrive out of source order.
                    if (start, end) == (prev.start, prev.end) {
                        continue;
                    }
                    if start < prev.end {
                        return None;
                    }
                }
                spans.push(PreviewSpan {
                    start,
                    end,
                    capture: cap.index,
                });
            }
        }
        if cancelled() || cursor.did_exceed_match_limit() {
            return None;
        }
        let names = query
            .capture_names()
            .iter()
            .map(|s| SharedString::from(s.to_string()))
            .collect();
        Some(Self {
            spans: spans.into_boxed_slice(),
            names,
        })
    }

    fn highlights(&self, range: Range<usize>) -> Vec<HighlightItem> {
        let first = self
            .spans
            .partition_point(|s| s.end as usize <= range.start);
        self.spans[first..]
            .iter()
            .take_while(|s| (s.start as usize) < range.end)
            .map(|s| {
                HighlightItem::new(
                    s.start as usize..s.end as usize,
                    self.names[s.capture as usize].clone(),
                )
            })
            .collect()
    }
}

pub(super) enum BackgroundParse {
    Full(Tree, Vec<InjectionLayer>),
    Preview(PreviewSpans),
}

impl BackgroundParse {
    pub(super) fn new(
        tree: Tree,
        injections: Vec<InjectionLayer>,
        text: &Rope,
        preview_query: Option<&Query>,
        cancelled: &dyn Fn() -> bool,
    ) -> Self {
        if injections.is_empty()
            && let Some(query) = preview_query
            && let Some(spans) = PreviewSpans::collect(&tree, text, query, cancelled)
        {
            return Self::Preview(spans);
        }
        Self::Full(tree, injections)
    }
}

/// A parsed injection layer.
/// Stores the parsed tree and the ranges it covers.
pub(crate) struct InjectionLayer {
    pub(crate) language_name: SharedString,
    highlight_query: Arc<Query>,
    pub(crate) ranges: Vec<tree_sitter::Range>,
    pub(crate) byte_range: Range<usize>,
    pub(crate) tree: Tree,
    /// Whether this layer parses the ranges of every match combined.
    pub(crate) combined: bool,
}

/// Data needed to compute injection layers on a background thread.
pub(crate) struct InjectionParseData {
    pub(crate) query: Arc<Query>,
    pub(crate) content_capture_index: Option<u32>,
    pub(crate) language_capture_index: Option<u32>,
    /// Old injection layers, edited to match the text being parsed, whose
    /// trees are reused as the old trees of the new layers.
    pub(crate) old_layers: Vec<ReusableInjectionLayer>,
}

pub(crate) struct ReusableInjectionLayer {
    pub(crate) language_name: SharedString,
    highlight_query: Arc<Query>,
    pub(crate) ranges: Vec<tree_sitter::Range>,
    pub(crate) tree: Tree,
    pub(crate) combined: bool,
}

impl From<InjectionLayer> for ReusableInjectionLayer {
    fn from(layer: InjectionLayer) -> Self {
        Self {
            language_name: layer.language_name,
            highlight_query: layer.highlight_query,
            ranges: layer.ranges,
            tree: layer.tree,
            combined: layer.combined,
        }
    }
}

struct TextProvider<'a>(&'a Rope);
struct ByteChunks<'a> {
    cursor: ChunkCursor<'a>,
    node_start: usize,
    node_end: usize,
    at_first: bool,
}
impl<'a> tree_sitter::TextProvider<&'a [u8]> for TextProvider<'a> {
    type I = ByteChunks<'a>;

    fn text(&mut self, node: tree_sitter::Node) -> Self::I {
        let range = node.byte_range();
        let cursor = self.0.chunk_cursor_at(range.start);

        ByteChunks {
            cursor,
            node_start: range.start,
            node_end: range.end,
            at_first: true,
        }
    }
}

impl<'a> Iterator for ByteChunks<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        if !self.at_first {
            if !self.cursor.next() {
                return None;
            }
        }
        self.at_first = false;

        let chunk_byte_start = self.cursor.byte_offset();
        if chunk_byte_start >= self.node_end {
            return None;
        }

        let chunk = self.cursor.chunk().as_bytes();

        // Slice the chunk to only include bytes within the node's range.
        let start_in_chunk = self.node_start.saturating_sub(chunk_byte_start);
        let end_in_chunk = (self.node_end - chunk_byte_start).min(chunk.len());

        if start_in_chunk >= end_in_chunk {
            return None;
        }

        Some(&chunk[start_in_chunk..end_in_chunk])
    }
}

/// Answer a tree-sitter read request at byte `offset`.
///
/// Tree-sitter reads bytes, not chars: a stale tree or stale included ranges
/// can ask for an offset inside a multi-byte character. Slicing `&str` there
/// panics, and a panic inside tree-sitter's `extern "C"` read callback aborts
/// the process, so the chunk is sliced as bytes.
pub(crate) fn parse_input_bytes(text: &Rope, offset: usize) -> &[u8] {
    if offset >= text.len() {
        return &[];
    }

    let (chunk, chunk_byte_ix) = text.chunk(offset);
    &chunk.as_bytes()[offset - chunk_byte_ix..]
}

fn injection_range_len(range: &tree_sitter::Range) -> usize {
    range.end_byte.saturating_sub(range.start_byte)
}

fn injection_ranges_byte_count(ranges: &[tree_sitter::Range]) -> usize {
    ranges.iter().map(injection_range_len).sum()
}

fn bounding_byte_range(ranges: &[tree_sitter::Range]) -> Option<Range<usize>> {
    let start = ranges.iter().map(|r| r.start_byte).min()?;
    let end = ranges.iter().map(|r| r.end_byte).max()?;
    Some(start..end)
}

fn injection_ranges_within_limits(ranges: &[tree_sitter::Range]) -> bool {
    ranges.len() <= MAX_INJECTION_RANGES
        && injection_ranges_byte_count(ranges) <= MAX_INJECTION_BYTES
}

/// Read a captured injection language without ever allocating an unbounded
/// amount of source text. Language identifiers in fenced code blocks are tiny;
/// longer captures cannot name a registered language and are ignored.
///
/// The range comes from a tree that can be stale relative to `text`; one that
/// no longer lands on char boundaries cannot name a language either.
fn captured_injection_language(text: &Rope, range: Range<usize>) -> Option<SharedString> {
    if range.end > text.len()
        || range.start >= range.end
        || range.end.saturating_sub(range.start) > MAX_INJECTION_LANGUAGE_BYTES
        || !text.is_char_boundary(range.start)
        || !text.is_char_boundary(range.end)
    {
        return None;
    }

    let language = text.slice(range).to_string();
    let language = language.trim();
    (!language.is_empty()).then(|| SharedString::from(language.to_string()))
}

/// Combined markdown inline injections are parsed as one tree with
/// `set_included_ranges`. If we include only the inline nodes that contain
/// trigger bytes, the parser sees those ranges as adjacent and can merge a
/// closing backtick from one list item with an opening backtick from the next.
/// Re-inserting the separator bytes between retained inline ranges preserves
/// the original boundaries.
///
/// The separator bytes count against the same `MAX_INJECTION_RANGES` /
/// `MAX_INJECTION_BYTES` budget as the content ranges, so on a very large
/// document the tail ranges may be dropped here even though `push_limited`
/// already admitted them.
fn normalize_combined_injection_ranges(
    language_name: &SharedString,
    ranges: Vec<tree_sitter::Range>,
) -> Vec<tree_sitter::Range> {
    if language_name.as_ref() != "markdown_inline" || ranges.len() <= 1 {
        return ranges;
    }

    let mut normalized = Vec::with_capacity(ranges.len().min(MAX_INJECTION_RANGES));
    let mut byte_count = 0usize;
    let mut previous_range: Option<tree_sitter::Range> = None;

    for range in ranges {
        let mut pending_ranges = Vec::with_capacity(2);
        if let Some(previous) = previous_range {
            if previous.end_byte < range.start_byte {
                pending_ranges.push(tree_sitter::Range {
                    start_byte: previous.end_byte,
                    end_byte: range.start_byte,
                    start_point: previous.end_point,
                    end_point: range.start_point,
                });
            }
        }
        pending_ranges.push(range);

        let pending_len = pending_ranges
            .iter()
            .map(injection_range_len)
            .sum::<usize>();
        if normalized.len().saturating_add(pending_ranges.len()) > MAX_INJECTION_RANGES
            || byte_count.saturating_add(pending_len) > MAX_INJECTION_BYTES
        {
            break;
        }

        byte_count += pending_len;
        normalized.extend(pending_ranges);
        previous_range = Some(range);
    }

    normalized
}

fn should_include_injection_range(
    language_name: &SharedString,
    range: &tree_sitter::Range,
    text: &Rope,
) -> bool {
    if language_name.as_ref() != "markdown_inline" {
        return true;
    }

    markdown_inline_range_has_trigger(text, range.start_byte..range.end_byte)
}

/// Returns whether an inline range contains any byte that could start a
/// Markdown inline construct, so plain prose ranges skip the injected parse.
///
/// The byte set must stay a superset of the trigger characters for every node
/// captured by `languages/markdown_inline/highlights.scm` (emphasis, code
/// spans, links, images, autolinks). If that query gains a construct with a new
/// trigger character (e.g. GFM bare autolinks), add it here or the construct
/// will silently lose highlighting.
///
/// The range comes from a tree that can be stale relative to `text`, so it is
/// clipped to the text's char boundaries before slicing.
fn markdown_inline_range_has_trigger(text: &Rope, range: Range<usize>) -> bool {
    let start = text.clip_offset(range.start, Bias::Left);
    let end = text.clip_offset(range.end, Bias::Right).max(start);
    text.slice(start..end).bytes().any(|byte| {
        matches!(
            byte,
            b'*' | b'_' | b'`' | b'[' | b']' | b'(' | b')' | b'<' | b'>' | b'!' | b'~' | b'$'
        )
    })
}

#[derive(Debug, Default, Clone)]
struct HighlightSummary {
    count: usize,
    start: usize,
    end: usize,
    min_start: usize,
    max_end: usize,
}

/// The highlight item, the range is offset of the token in the tree.
#[derive(Debug, Default, Clone)]
struct HighlightItem {
    /// The byte range of the highlight in the text.
    range: Range<usize>,
    /// The highlight name, like `function`, `string`, `comment`, etc.
    name: SharedString,
}

impl HighlightItem {
    pub fn new(range: Range<usize>, name: impl Into<SharedString>) -> Self {
        Self {
            range,
            name: name.into(),
        }
    }
}

impl sum_tree::Item for HighlightItem {
    type Summary = HighlightSummary;
    fn summary(&self, _cx: &()) -> Self::Summary {
        HighlightSummary {
            count: 1,
            start: self.range.start,
            end: self.range.end,
            min_start: self.range.start,
            max_end: self.range.end,
        }
    }
}

impl sum_tree::Summary for HighlightSummary {
    type Context<'a> = &'a ();
    fn zero(_: Self::Context<'_>) -> Self {
        HighlightSummary {
            count: 0,
            start: usize::MIN,
            end: usize::MAX,
            min_start: usize::MAX,
            max_end: usize::MIN,
        }
    }

    fn add_summary(&mut self, other: &Self, _: Self::Context<'_>) {
        self.min_start = self.min_start.min(other.min_start);
        self.max_end = self.max_end.max(other.max_end);
        self.start = other.start;
        self.end = other.end;
        self.count += other.count;
    }
}

impl<'a> sum_tree::Dimension<'a, HighlightSummary> for usize {
    fn zero(_: &()) -> Self {
        0
    }

    fn add_summary(&mut self, _: &'a HighlightSummary, _: &()) {}
}

impl<'a> sum_tree::Dimension<'a, HighlightSummary> for Range<usize> {
    fn zero(_: &()) -> Self {
        Default::default()
    }

    fn add_summary(&mut self, summary: &'a HighlightSummary, _: &()) {
        self.start = summary.start;
        self.end = summary.end;
    }
}

impl SyntaxHighlighter {
    /// Create a new SyntaxHighlighter for the given language.
    pub fn new(lang: &str) -> Self {
        match Self::build_for_language(&lang) {
            Ok(result) => result,
            Err(err) => {
                tracing::warn!(
                    "SyntaxHighlighter init failed, fallback to use `text`, {}",
                    err
                );
                Self::build_for_language("text").unwrap()
            }
        }
    }

    /// Build an inert highlighter that never parses and creates no styles,
    /// for languages without a grammar.
    fn build_inert(language: SharedString) -> Self {
        Self {
            language,
            query: None,
            injections_query: None,
            locals_pattern_index: 0,
            highlights_pattern_index: 0,
            non_local_variable_patterns: Vec::new(),
            injection_content_capture_index: None,
            injection_language_capture_index: None,
            local_scope_capture_index: None,
            local_def_capture_index: None,
            local_def_value_capture_index: None,
            local_ref_capture_index: None,
            text: Rope::new(),
            background_pending: false,
            parser: Parser::new(),
            tree: None,
            preview: None,
            injection_layers: Vec::new(),
        }
    }

    /// Build the highlighter for the given language.
    ///
    /// https://github.com/tree-sitter/tree-sitter/blob/v0.26.8/crates/highlight/src/highlight.rs#L339
    fn build_for_language(lang: &str) -> Result<Self> {
        let Some(config) = LanguageRegistry::singleton().language(&lang) else {
            return Err(anyhow!(
                "language {:?} is not registered in `LanguageRegistry`",
                lang
            ));
        };

        // Languages without a parser (neither a statically linked grammar nor a
        // registered parser factory) default to a highlighter that never parses
        // and creates no styles.
        if !LanguageRegistry::singleton().has_parser(lang) {
            return Ok(Self::build_inert(config.name.clone()));
        }

        let (mut parser, grammar) = LanguageRegistry::singleton().parser(lang)?;
        parser
            .set_language(&grammar)
            .context("parse set_language")?;

        let PreparedQueries {
            query,
            injections_query,
            locals_pattern_index,
            highlights_pattern_index,
        } = PreparedQueries::for_config(&config, &grammar)?;

        // Find all of the highlighting patterns that are disabled for nodes that
        // have been identified as local variables.
        let non_local_variable_patterns = (0..query.pattern_count())
            .map(|i| {
                query
                    .property_predicates(i)
                    .iter()
                    .any(|(prop, positive)| !*positive && prop.key.as_ref() == "local")
            })
            .collect();

        // Store the numeric ids for all of the special captures.
        let injection_content_capture_index = injections_query.as_ref().and_then(|q| {
            q.capture_names()
                .iter()
                .position(|name| *name == "injection.content")
                .map(|i| i as u32)
        });
        let injection_language_capture_index = injections_query.as_ref().and_then(|q| {
            q.capture_names()
                .iter()
                .position(|name| *name == "injection.language")
                .map(|i| i as u32)
        });
        let mut local_def_capture_index = None;
        let mut local_def_value_capture_index = None;
        let mut local_ref_capture_index = None;
        let mut local_scope_capture_index = None;
        for (i, name) in query.capture_names().iter().enumerate() {
            let i = Some(i as u32);
            match *name {
                "local.definition" => local_def_capture_index = i,
                "local.definition-value" => local_def_value_capture_index = i,
                "local.reference" => local_ref_capture_index = i,
                "local.scope" => local_scope_capture_index = i,
                _ => {}
            }
        }

        // let highlight_indices = vec![None; query.capture_names().len()];

        Ok(Self {
            language: config.name.clone(),
            query: Some(query),
            injections_query,

            locals_pattern_index,
            highlights_pattern_index,
            non_local_variable_patterns,
            injection_content_capture_index,
            injection_language_capture_index,
            local_scope_capture_index,
            local_def_capture_index,
            local_def_value_capture_index,
            local_ref_capture_index,
            text: Rope::new(),
            background_pending: false,
            parser,
            tree: None,
            preview: None,
            injection_layers: Vec::new(),
        })
    }

    pub fn is_empty(&self) -> bool {
        self.text.len() == 0
    }

    /// Get the parsed tree (if available)
    pub fn tree(&self) -> Option<&Tree> {
        self.tree.as_ref()
    }

    /// Apply only the structural `edit` to the existing tree and update the stored text,
    /// without re-parsing.
    pub fn edit_tree(&mut self, edit: Option<InputEdit>, text: &Rope) {
        if let (Some(edit), Some(tree)) = (edit, self.tree.as_mut()) {
            tree.edit(&edit);
        }
        self.preview = None;
        self.edit_injection_layers(edit.as_ref());
        self.text = text.clone();
        self.background_pending = true;
    }

    /// Keep the injection layers in step with `edit`, the way `Tree::edit`
    /// keeps a tree, so the next injection pass reuses their trees instead of
    /// parsing every layer after the edit from scratch. Without an edit the
    /// layers no longer describe the text and are dropped.
    fn edit_injection_layers(&mut self, edit: Option<&InputEdit>) {
        let Some(edit) = edit else {
            self.injection_layers.clear();
            return;
        };

        for layer in &mut self.injection_layers {
            layer.tree.edit(edit);
            for range in &mut layer.ranges {
                edit.edit_range(range);
            }
            if let Some(byte_range) = bounding_byte_range(&layer.ranges) {
                layer.byte_range = byte_range;
            }
        }
    }

    /// Returns the language name for this highlighter.
    pub fn language(&self) -> &SharedString {
        &self.language
    }

    /// Returns a reference to the current text.
    pub fn text(&self) -> &Rope {
        &self.text
    }

    /// Highlight the given text, returning a map from byte ranges to highlight captures.
    ///
    /// Uses incremental parsing by `edit` to efficiently update the highlighter's state.
    /// When `timeout` is `Some`, returns `false` if the host parse times out
    /// or injection parsing is deferred to the background. On host timeout the old tree is preserved so highlighting
    /// still works with stale data, but `self.text` is updated so that the
    /// caller can send the current text to a background parse. Injection work
    /// is deferred wholesale when a foreground budget is supplied.
    /// When `timeout` is `None`, parsing runs to completion and always returns `true`.
    pub fn update(
        &mut self,
        edit: Option<InputEdit>,
        text: &Rope,
        timeout: Option<Duration>,
    ) -> bool {
        self.update_edits(edit.as_slice(), text, timeout)
    }

    /// Like [`Self::update`] for several edits, in the order they were applied
    /// to reach `text`: the tree takes every edit, then reparses once. No
    /// edits means the change is unknown, as `None` does for `update`.
    pub(crate) fn update_edits(
        &mut self,
        edits: &[InputEdit],
        text: &Rope,
        timeout: Option<Duration>,
    ) -> bool {
        if self.text.eq(text) && (!self.background_pending || timeout.is_some()) {
            return !self.background_pending;
        }

        self.preview = None;
        // If there's no grammar for the language, just update the text.
        if self.parser.language().is_none() {
            self.text = text.clone();
            self.background_pending = false;
            return true;
        }

        let full_edit;
        let edits = if edits.is_empty() {
            self.edit_injection_layers(None);
            full_edit = [InputEdit {
                start_byte: 0,
                old_end_byte: 0,
                new_end_byte: text.len(),
                start_position: Point::new(0, 0),
                old_end_position: Point::new(0, 0),
                new_end_position: Point::new(0, 0),
            }];
            &full_edit[..]
        } else {
            for edit in edits {
                self.edit_injection_layers(Some(edit));
            }
            edits
        };

        let mut old_tree = self
            .tree
            .take()
            .unwrap_or_else(|| self.parser.parse("", None).unwrap());
        for edit in edits {
            old_tree.edit(edit);
        }

        let mut timed_out = false;
        let start = Instant::now();
        let mut progress = |_: &tree_sitter::ParseState| -> ControlFlow<()> {
            let Some(budget) = timeout else {
                return ControlFlow::Continue(());
            };

            if start.elapsed() > budget {
                timed_out = true;
                return ControlFlow::Break(()); // Cancel execution
            }

            ControlFlow::Continue(())
        };

        let options = ParseOptions::new().progress_callback(&mut progress);
        let new_tree = self.parser.parse_with_options(
            &mut move |offset, _| parse_input_bytes(text, offset),
            Some(&old_tree),
            Some(options),
        );

        if timed_out || new_tree.is_none() {
            // A progress callback leaves the parser suspended. We retain the
            // edited fallback tree, but never resume that parser state: the next
            // edit can supply different text, and background work uses its own
            // parser. Reset now so no later call resumes the old input, even
            // after a background tree is applied or the source becomes large.
            self.parser.reset();
            // Restore the old tree so highlighting continues with stale data.
            self.tree = Some(old_tree);
            self.text = text.clone();
            self.background_pending = true;
            return false;
        }

        let new_tree = new_tree.unwrap();
        self.tree = Some(new_tree.clone());
        self.text = text.clone();
        // Injections have their own query traversal and per-layer parsers.
        // None of that unbounded aggregate work belongs in a foreground pass:
        // retain the valid host tree and let the editor background task finish
        // injections. A synchronous host deadline must cover the whole pass.
        if timeout.is_some() && self.injections_query.is_some() {
            self.background_pending = true;
            return false;
        }
        self.parse_injection_layers(&new_tree);
        self.background_pending = false;
        true
    }

    /// Returns the data needed to compute injection layers on a background thread.
    /// Returns `None` if this language has no injections.
    pub(crate) fn injection_parse_data(&self) -> Option<InjectionParseData> {
        let query = self.injections_query.clone()?;
        Some(InjectionParseData {
            query,
            content_capture_index: self.injection_content_capture_index,
            language_capture_index: self.injection_language_capture_index,
            old_layers: self
                .injection_layers
                .iter()
                .map(|layer| ReusableInjectionLayer {
                    language_name: layer.language_name.clone(),
                    highlight_query: layer.highlight_query.clone(),
                    ranges: layer.ranges.clone(),
                    tree: layer.tree.clone(),
                    combined: layer.combined,
                })
                .collect(),
        })
    }

    /// Compute injection layers from a freshly-parsed main tree.
    /// This is pure computation with no side effects and is safe to run on a
    /// background thread.
    pub(crate) fn compute_injection_layers(
        data: InjectionParseData,
        tree: &Tree,
        text: &Rope,
    ) -> Vec<InjectionLayer> {
        Self::compute_injection_layers_inner(data, tree, text, None).unwrap_or_default()
    }

    /// Compute a background job's injection layers until its owner cancels it.
    /// Cancellation discards all partial layers. The check must remain true
    /// after it first returns true, as the editor's cancellation token does.
    pub(crate) fn compute_injection_layers_cancellable(
        data: InjectionParseData,
        tree: &Tree,
        text: &Rope,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<Vec<InjectionLayer>> {
        Self::compute_injection_layers_inner(data, tree, text, Some(cancelled))
    }

    fn compute_injection_layers_inner(
        data: InjectionParseData,
        tree: &Tree,
        text: &Rope,
        cancelled: Option<&dyn Fn() -> bool>,
    ) -> Option<Vec<InjectionLayer>> {
        let is_cancelled = || cancelled.is_some_and(|check| check());
        if is_cancelled() {
            return None;
        }

        struct CombinedRanges {
            ranges: Vec<tree_sitter::Range>,
            byte_count: usize,
        }

        impl CombinedRanges {
            /// Ranges are already filtered by `should_include_injection_range`
            /// before being pushed here; this only enforces the count/byte caps.
            fn push_limited(&mut self, ranges: Vec<tree_sitter::Range>) {
                for range in ranges {
                    if self.ranges.len() >= MAX_INJECTION_RANGES {
                        break;
                    }

                    let range_len = injection_range_len(&range);
                    if self.byte_count.saturating_add(range_len) > MAX_INJECTION_BYTES {
                        break;
                    }

                    self.byte_count += range_len;
                    self.ranges.push(range);
                }
            }
        }

        fn sort_ranges(ranges: &mut [tree_sitter::Range]) {
            ranges.sort_unstable_by(|a, b| {
                a.start_byte
                    .cmp(&b.start_byte)
                    .then_with(|| a.end_byte.cmp(&b.end_byte))
            });
        }

        fn ranges_cache_key(ranges: &[tree_sitter::Range]) -> Vec<(usize, usize)> {
            ranges.iter().map(|r| (r.start_byte, r.end_byte)).collect()
        }

        fn resolve_language(
            language_name: &str,
            query_cache: &mut HashMap<SharedString, Arc<Query>>,
        ) -> Option<(SharedString, Arc<Query>)> {
            let config = LanguageRegistry::singleton().language(language_name)?;
            if let Some(query) = query_cache.get(&config.name) {
                return Some((config.name, query.clone()));
            }

            let grammar = LanguageRegistry::singleton().grammar(language_name).ok()?;
            let query = match Query::new(&grammar, &config.highlights) {
                Ok(query) => Arc::new(query),
                Err(error) => {
                    tracing::error!(
                        "failed to build injection query for {:?}: {:?}",
                        config.name,
                        error
                    );
                    return None;
                }
            };
            query_cache.insert(config.name.clone(), query.clone());
            Some((config.name, query))
        }

        let root_node = tree.root_node();
        let mut cursor = QueryCursor::new();
        let mut query_progress = |_: &tree_sitter::QueryCursorState| {
            if is_cancelled() {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        };
        let mut matches = if cancelled.is_some() {
            // A query can traverse a large host tree without yielding a match,
            // so checking only inside the match loop cannot cancel that work.
            cursor.matches_with_options(
                &data.query,
                root_node,
                TextProvider(text),
                QueryCursorOptions::new().progress_callback(&mut query_progress),
            )
        } else {
            cursor.matches(&data.query, root_node, TextProvider(text))
        };

        let mut combined_ranges: HashMap<SharedString, CombinedRanges> = HashMap::new();
        // Old layers were edited along with the text, so a non-combined layer
        // whose content did not change keeps exactly the same ranges.
        let old_layer_trees: HashMap<_, _> = data
            .old_layers
            .iter()
            .take_while(|_| !is_cancelled())
            .filter(|layer| !layer.combined)
            .map(|layer| {
                (
                    (layer.language_name.clone(), ranges_cache_key(&layer.ranges)),
                    &layer.tree,
                )
            })
            .collect();
        // A combined layer spans many matches, so an edit anywhere in them
        // changes its ranges. Tree-sitter accepts an edited old tree whose
        // included ranges differ and reparses only where they changed.
        let old_combined_trees: HashMap<SharedString, &Tree> = data
            .old_layers
            .iter()
            .take_while(|_| !is_cancelled())
            .filter(|layer| layer.combined)
            .map(|layer| (layer.language_name.clone(), &layer.tree))
            .collect();
        // Query objects are relatively expensive. Reuse one Arc per language
        // from the previous parse and compile only languages present in this
        // document, rather than eagerly retaining every registered grammar.
        let mut highlight_queries: HashMap<SharedString, Arc<Query>> = data
            .old_layers
            .iter()
            .take_while(|_| !is_cancelled())
            .map(|layer| (layer.language_name.clone(), layer.highlight_query.clone()))
            .collect();
        if is_cancelled() {
            return None;
        }
        // Cache raw names as well as canonical queries. Otherwise every fence with the
        // same info string would lock the registry and clone its language configuration.
        let mut resolved_languages: HashMap<SharedString, Option<(SharedString, Arc<Query>)>> =
            HashMap::new();
        let mut new_layers = Vec::new();
        let mut non_combined_parses = 0usize;
        while let Some(query_match) = matches.next() {
            if is_cancelled() {
                return None;
            }
            let mut language_name: Option<SharedString> = None;
            let mut combined = false;
            for prop in data.query.property_settings(query_match.pattern_index) {
                match prop.key.as_ref() {
                    "injection.language" => {
                        language_name = prop
                            .value
                            .as_ref()
                            .map(|v| SharedString::from(v.to_string()));
                    }
                    "injection.combined" => combined = true,
                    _ => {}
                }
            }

            // Skip rather than break, so later combined ranges are still collected.
            if !combined && non_combined_parses >= MAX_NON_COMBINED_INJECTION_PARSES {
                continue;
            }

            if language_name.is_none() {
                language_name = query_match
                    .captures
                    .iter()
                    .find(|cap| Some(cap.index) == data.language_capture_index)
                    .and_then(|capture| {
                        captured_injection_language(text, capture.node.byte_range())
                    });
            }

            let Some(raw_language_name) = language_name else {
                continue;
            };
            let resolved_language =
                if let Some(resolved) = resolved_languages.get(&raw_language_name) {
                    resolved.clone()
                } else {
                    let resolved = resolve_language(&raw_language_name, &mut highlight_queries);
                    resolved_languages.insert(raw_language_name, resolved.clone());
                    resolved
                };
            let Some((language_name, highlight_query)) = resolved_language else {
                continue;
            };
            if is_cancelled() {
                return None;
            }

            let mut ranges = query_match
                .captures
                .iter()
                .filter(|cap| Some(cap.index) == data.content_capture_index)
                .map(|capture| capture.node.range())
                .collect::<Vec<_>>();

            if ranges.is_empty() {
                continue;
            }
            ranges.retain(|range| should_include_injection_range(&language_name, range, text));
            if ranges.is_empty() {
                continue;
            }
            sort_ranges(&mut ranges);

            if combined {
                combined_ranges
                    .entry(language_name.clone())
                    .or_insert_with(|| CombinedRanges {
                        ranges: Vec::new(),
                        byte_count: 0,
                    })
                    .push_limited(ranges);
            } else {
                if !injection_ranges_within_limits(&ranges) {
                    continue;
                }

                non_combined_parses += 1;
                let old_tree = old_layer_trees
                    .get(&(language_name.clone(), ranges_cache_key(&ranges)))
                    .copied();
                if let Some(layer) = Self::parse_injection_layer(
                    &language_name,
                    highlight_query,
                    ranges,
                    old_tree,
                    false,
                    text,
                    cancelled,
                ) {
                    new_layers.push(layer);
                }
                if is_cancelled() {
                    return None;
                }
            }
        }

        for (language_name, combined) in combined_ranges {
            if is_cancelled() {
                return None;
            }
            let mut ranges = combined.ranges;
            if ranges.is_empty() {
                continue;
            }
            sort_ranges(&mut ranges);
            ranges = normalize_combined_injection_ranges(&language_name, ranges);
            if ranges.is_empty() {
                continue;
            }
            let old_tree = old_combined_trees.get(&language_name).copied();
            let Some(highlight_query) = highlight_queries.get(&language_name).cloned() else {
                continue;
            };
            if let Some(layer) = Self::parse_injection_layer(
                &language_name,
                highlight_query,
                ranges,
                old_tree,
                true,
                text,
                cancelled,
            ) {
                new_layers.push(layer);
            }
        }
        if is_cancelled() {
            return None;
        }
        new_layers.sort_by_key(|layer| layer.byte_range.start);
        (!is_cancelled()).then_some(new_layers)
    }

    /// Parse one injection layer over the given included ranges.
    /// `old_tree`, when given, has been edited to match `text`.
    fn parse_injection_layer(
        language_name: &SharedString,
        highlight_query: Arc<Query>,
        ranges: Vec<tree_sitter::Range>,
        old_tree: Option<&Tree>,
        combined: bool,
        text: &Rope,
        cancelled: Option<&dyn Fn() -> bool>,
    ) -> Option<InjectionLayer> {
        let is_cancelled = || cancelled.is_some_and(|check| check());
        if is_cancelled() {
            return None;
        }
        let (mut parser, grammar) = LanguageRegistry::singleton().parser(language_name).ok()?;
        parser.set_language(&grammar).ok()?;
        parser.set_included_ranges(&ranges).ok()?;
        if is_cancelled() {
            return None;
        }
        let parse_start = Instant::now();
        let mut timed_out = false;
        let mut progress = |_: &tree_sitter::ParseState| -> ControlFlow<()> {
            if is_cancelled() {
                return ControlFlow::Break(());
            }
            if parse_start.elapsed() > INJECTION_PARSE_TIMEOUT {
                timed_out = true;
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        };
        let options = ParseOptions::new().progress_callback(&mut progress);

        let new_tree = parser.parse_with_options(
            &mut |offset, _| parse_input_bytes(text, offset),
            old_tree,
            Some(options),
        )?;
        if timed_out || is_cancelled() {
            return None;
        }

        let byte_range = bounding_byte_range(&ranges)?;
        Some(InjectionLayer {
            language_name: language_name.clone(),
            highlight_query,
            ranges,
            byte_range,
            tree: new_tree,
            combined,
        })
    }

    pub(super) fn preview_query(&self) -> Option<Arc<Query>> {
        if self.injections_query.is_some() {
            return None;
        }
        self.query.clone()
    }

    pub(super) fn apply_background_tree(&mut self, parsed: BackgroundParse, text: &Rope) {
        // A result from an earlier preview must never replace a newer edit.
        if !self.text.eq(text) {
            return;
        }
        match parsed {
            BackgroundParse::Full(tree, injections) => {
                self.tree = Some(tree);
                self.injection_layers = injections;
                self.preview = None;
            }
            BackgroundParse::Preview(spans) => {
                self.tree = None;
                self.injection_layers.clear();
                self.preview = Some(spans);
            }
        }
        self.background_pending = false;
    }

    /// Parse injection layers after the main tree is updated.
    /// pattern: parse once in update, query many times in render.
    fn parse_injection_layers(&mut self, tree: &Tree) {
        let Some(query) = self.injections_query.clone() else {
            self.injection_layers.clear();
            return;
        };
        // The old layers are replaced below, so move them instead of cloning.
        let data = InjectionParseData {
            query,
            content_capture_index: self.injection_content_capture_index,
            language_capture_index: self.injection_language_capture_index,
            old_layers: std::mem::take(&mut self.injection_layers)
                .into_iter()
                .map(ReusableInjectionLayer::from)
                .collect(),
        };
        self.injection_layers = Self::compute_injection_layers(data, tree, &self.text);
    }

    /// Match the visible ranges of nodes in the Tree for highlighting.
    fn match_styles(&self, range: Range<usize>) -> Vec<HighlightItem> {
        if let Some(preview) = &self.preview {
            return preview.highlights(range);
        }
        let mut highlights = vec![];
        let mut injection_highlights = vec![];
        let Some(tree) = &self.tree else {
            return highlights;
        };

        let Some(query) = &self.query else {
            return highlights;
        };

        let root_node = tree.root_node();
        let source = &self.text;

        // Query pre-parsed injection layers.
        let mut last_layer_start = 0;
        for layer in &self.injection_layers {
            debug_assert!(layer.byte_range.start >= last_layer_start);
            last_layer_start = layer.byte_range.start;

            if layer.byte_range.end <= range.start {
                continue;
            }

            // Layers are sorted by start byte in compute_injection_layers.
            if layer.byte_range.start >= range.end {
                break;
            }

            let query = &layer.highlight_query;

            let mut query_cursor = QueryCursor::new();
            query_cursor.set_byte_range(range.clone());

            let mut matches =
                query_cursor.matches(query, layer.tree.root_node(), TextProvider(&self.text));

            let mut last_end = 0usize;
            while let Some(m) = matches.next() {
                let allow_overlapping_captures = query
                    .property_settings(m.pattern_index)
                    .iter()
                    .any(|prop| prop.key.as_ref() == "highlight.allow-overlap");

                for cap in m.captures {
                    let node_range = cap.node.start_byte()..cap.node.end_byte();

                    if !allow_overlapping_captures && node_range.start < last_end {
                        continue;
                    }

                    if let Some(highlight_name) = query.capture_names().get(cap.index as usize) {
                        if !allow_overlapping_captures {
                            last_end = node_range.end;
                        }
                        injection_highlights.push(HighlightItem::new(
                            node_range,
                            SharedString::from(highlight_name.to_string()),
                        ));
                    }
                }
            }
        }

        let mut query_cursor = QueryCursor::new();
        query_cursor.set_byte_range(range.clone());

        let mut matches = query_cursor.matches(query, root_node, TextProvider(source));

        while let Some(query_match) = matches.next() {
            for cap in query_match.captures {
                let node = cap.node;

                let Some(highlight_name) = query.capture_names().get(cap.index as usize) else {
                    continue;
                };

                let node_range: Range<usize> = node.start_byte()..node.end_byte();
                let highlight_name = SharedString::from(highlight_name.to_string());

                // Merge near range and same highlight name
                let last_item = highlights.last();
                let last_range = last_item.map(|item| &item.range).unwrap_or(&(0..0));
                let last_highlight_name = last_item.map(|item| item.name.clone());

                if last_range == &node_range {
                    // case:
                    // last_range: 213..220, last_highlight_name: Some("property")
                    // last_range: 213..220, last_highlight_name: Some("string")
                    highlights.push(HighlightItem::new(
                        node_range,
                        last_highlight_name.unwrap_or(highlight_name),
                    ));
                } else {
                    highlights.push(HighlightItem::new(node_range, highlight_name.clone()));
                }
            }
        }

        // Injected languages are more specific than the host language. Keep
        // them last so their colors win over broad Markdown captures such as
        // `fenced_code_block @text.literal`.
        highlights.extend(injection_highlights);

        // DO NOT REMOVE THIS PRINT, it's useful for debugging
        // for item in highlights {
        //     println!("item: {:?}", item);
        // }

        highlights
    }

    pub(super) fn reset_document(&mut self) {
        self.tree = None;
        self.preview = None;
        self.text = Rope::new();
        self.injection_layers.clear();
        self.background_pending = false;
    }

    /// Parses `text` without reusing a tree from unrelated text and returns
    /// every capture in precedence order: later captures override earlier ones.
    ///
    /// Injected languages are skipped: building their layers compiles a query
    /// on every parse, which dominates the cost of many short fragments.
    pub(crate) fn capture_names(&mut self, text: &Rope) -> Vec<(Range<usize>, SharedString)> {
        self.reset_document();
        let injections_query = self.injections_query.take();
        self.update(None, text, None);
        self.injections_query = injections_query;
        self.match_styles(0..text.len())
            .into_iter()
            .map(|item| (item.range, item.name))
            .collect()
    }

    /// Returns the syntax highlight styles for a range of text.
    ///
    /// The argument `range` is the range of bytes in the text to highlight.
    ///
    /// Returns a vector of tuples where each tuple contains:
    /// - A byte range relative to the text
    /// - The corresponding highlight style for that range
    ///
    /// # Example
    ///
    /// ```no_run
    /// # mod gpui_kit { pub extern crate gpui_component as component; }
    /// use gpui_kit::component::highlighter::{HighlightTheme, SyntaxHighlighter};
    /// use ropey::Rope;
    ///
    /// let code = "fn main() {\n    println!(\"Hello\");\n}";
    /// let rope = Rope::from_str(code);
    /// let mut highlighter = SyntaxHighlighter::new("rust");
    /// highlighter.update(None, &rope, None);
    ///
    /// let theme = HighlightTheme::default_dark();
    /// let range = 0..code.len();
    /// let styles = highlighter.styles(&range, &*theme);
    /// ```
    pub fn styles(
        &self,
        range: &Range<usize>,
        theme: &dyn gpui_base::input::HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let mut styles = vec![];
        let start_offset = range.start;

        let highlights = self.match_styles(range.clone());

        // let mut iter_count = 0;
        for item in highlights {
            // iter_count += 1;
            let node_range = &item.range;
            let name = &item.name;

            // Avoid start larger than end
            let mut node_range = node_range.start.max(range.start)..node_range.end.min(range.end);
            if node_range.start > node_range.end {
                node_range.end = node_range.start;
            }
            // The tree can be stale while a background reparse is pending
            // (sync-parse timeout, or the large-text `edit_tree` path), so
            // node offsets may fall inside multi-byte characters of the
            // current text. Snap to char boundaries — text shaping panics on
            // a mid-char style boundary.
            node_range = self.text.clip_offset(node_range.start, Bias::Left)
                ..self.text.clip_offset(node_range.end, Bias::Right);
            if node_range.is_empty() {
                continue;
            }

            styles.push((node_range, theme.style(name.as_ref()).unwrap_or_default()));
        }

        // If the matched styles is empty, return a default range.
        if styles.len() == 0 {
            return vec![(start_offset..range.end, HighlightStyle::default())];
        }

        let styles = unique_styles(&range, styles);

        // NOTE: DO NOT remove this comment, it is used for debugging.
        // for style in &styles {
        //     println!("---- style: {:?} - {:?}", style.0, style.1.color);
        // }
        // println!("--------------------------------");

        styles
    }
}

/// To merge intersection ranges, let the subsequent range cover
/// the previous overlapping range and split the previous range.
///
/// From:
///
/// AA
///   BBB
///    CCCCC
///      DD
///         EEEE
///
/// To:
///
/// AABCCDDCEEEE
pub(crate) fn unique_styles(
    total_range: &Range<usize>,
    mut styles: Vec<(Range<usize>, HighlightStyle)>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    styles.retain(|(range, _)| !range.is_empty());
    if styles.is_empty() {
        return Vec::new();
    }

    // Ordered captures need only their gaps filled. Each real end is a
    // boundary, so a default style absorbs the gap before it, never after it.
    let plain = HighlightStyle::default();
    let mut end = total_range.start;
    let mut needs_fill = false;
    let mut extra = 0;
    let ordered = styles.iter().all(|(range, style)| {
        if range.start < end || range.end > total_range.end {
            return false;
        }
        if range.start > end {
            needs_fill = true;
            extra += usize::from(*style != plain);
        }
        end = range.end;
        true
    });
    if ordered {
        // Expand backwards in the input allocation, keeping the unread
        // prefix intact. No second buffer of full HighlightStyles is needed.
        let len = styles.len();
        let mut dst = len + extra;
        styles.reserve_exact(extra + usize::from(end < total_range.end));
        styles.resize(dst, (0..0, plain));
        if end < total_range.end {
            styles.push((end..total_range.end, plain));
        }
        if !needs_fill {
            return styles;
        }
        for src in (0..len).rev() {
            let prev = if src == 0 {
                total_range.start
            } else {
                styles[src - 1].0.end
            };
            dst -= 1;
            if dst != src {
                styles[dst] = styles[src].clone();
            }
            if styles[dst].1 == plain {
                styles[dst].0.start = prev;
            } else if prev < styles[dst].0.start {
                styles[dst - 1] = (prev..styles[dst].0.start, plain);
                dst -= 1;
            }
        }
        debug_assert_eq!(dst, 0);
        return styles;
    }

    // End events precede starts. The original index breaks ties so a later
    // capture at the same byte still overrides an earlier one.
    let mut events = Vec::with_capacity(styles.len() * 2 + 2);
    for (i, (range, _)) in styles.iter().enumerate() {
        events.push((range.start, true, i));
        events.push((range.end, false, i));
    }
    events.push((total_range.start, true, usize::MAX));
    events.push((total_range.end, false, usize::MAX));
    events.sort_unstable();

    let mut result: Vec<(Range<usize>, HighlightStyle)> = Vec::with_capacity(styles.len() + 1);
    let mut active: Vec<usize> = Vec::new();
    let mut last = total_range.start;
    let mut ended_here = false;
    for (pos, is_start, index) in events {
        if pos > last {
            let mut combined = plain;
            for &i in &active {
                merge_highlight_style(&mut combined, &styles[i].1);
            }
            if !ended_here
                && let Some((range, style)) = result.last_mut()
                && *style == combined
            {
                range.end = pos;
            } else {
                result.push((last..pos, combined));
            }
            ended_here = false;
        }
        if index != usize::MAX {
            if is_start {
                active.push(index);
            } else if !ended_here {
                // All ends precede all starts here. Retire ties together.
                active.retain(|&i| styles[i].0.end != pos);
                ended_here = true;
            }
        }
        last = pos;
    }
    result
}

/// Merge other style (Other on top)
fn merge_highlight_style(style: &mut HighlightStyle, other: &HighlightStyle) {
    if let Some(color) = other.color {
        style.color = Some(color);
    }
    if let Some(font_weight) = other.font_weight {
        style.font_weight = Some(font_weight);
    }
    if let Some(font_style) = other.font_style {
        style.font_style = Some(font_style);
    }
    if let Some(background_color) = other.background_color {
        style.background_color = Some(background_color);
    }
    if let Some(underline) = other.underline {
        style.underline = Some(underline);
    }
    if let Some(strikethrough) = other.strikethrough {
        style.strikethrough = Some(strikethrough);
    }
    if let Some(fade_out) = other.fade_out {
        style.fade_out = Some(fade_out);
    }
}

#[cfg(test)]
mod tests {
    use gpui::Hsla;

    use super::*;
    use crate::Colorize as _;

    fn color_style(color: Hsla) -> HighlightStyle {
        let mut style = HighlightStyle::default();
        style.color = Some(color);
        style
    }

    fn record_parser_starts(
        highlighter: &mut SyntaxHighlighter,
    ) -> std::rc::Rc<std::cell::RefCell<Vec<String>>> {
        let starts = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let recorded = starts.clone();
        highlighter
            .parser
            .set_logger(Some(Box::new(move |kind, message| {
                if kind == tree_sitter::LogType::Parse
                    && matches!(message, "new_parse" | "resume_parsing" | "parse_after_edit")
                {
                    recorded.borrow_mut().push(message.to_owned());
                }
            })));
        starts
    }

    fn full_replacement(old_len: usize, new_len: usize) -> InputEdit {
        InputEdit {
            start_byte: 0,
            old_end_byte: old_len,
            new_end_byte: new_len,
            start_position: Point::new(0, 0),
            old_end_position: Point::new(0, old_len),
            new_end_position: Point::new(0, new_len),
        }
    }

    #[test]
    fn compact_preview_keeps_json_styles_for_themes_ranges_and_replacements() {
        let row = r#"{"ok":true,"text":"Привет 🦀","n":-12.45,"nothing":null}"#;
        let text = Rope::from(format!("[{}{}]", format!("{row},\n").repeat(2_000), row));
        let mut full = SyntaxHighlighter::new("json");
        assert!(full.update(None, &text, None));
        let tree = full.tree().unwrap();
        let query = full.preview_query().unwrap();
        let parsed = BackgroundParse::new(tree.clone(), vec![], &text, Some(&query), &|| false);
        let mut preview = SyntaxHighlighter::new("json");
        preview.edit_tree(None, &text);
        preview.apply_background_tree(parsed, &text);
        assert!(preview.tree().is_none());
        let spans = preview.preview.as_ref().unwrap();
        assert!(!spans.spans.is_empty());
        assert!(std::mem::size_of_val(spans.spans.as_ref()) < 12 * text.len());

        for theme in [
            HighlightTheme::default_dark(),
            HighlightTheme::default_light(),
        ] {
            for range in [
                0..text.len(),
                3..35,
                1000..1400,
                text.len() - row.len()..text.len(),
                0..0,
            ] {
                assert_eq!(
                    preview.styles(&range, theme.as_ref()),
                    full.styles(&range, theme.as_ref())
                );
            }
            // A request starting inside a UTF-8 code point may split two
            // identical styles when a parent capture is clipped. Compare
            // the style at each byte, independent of redundant splits.
            let inside = text.len() - row.len() + row.find('🦀').unwrap();
            let per_byte = |highlighter: &SyntaxHighlighter| {
                highlighter
                    .styles(&(inside..text.len()), theme.as_ref())
                    .into_iter()
                    .flat_map(|(range, style)| range.map(move |byte| (byte, style)))
                    .collect::<Vec<_>>()
            };
            assert_eq!(per_byte(&preview), per_byte(&full));
        }

        let replacement = Rope::from(r#"{"fresh":"🦀"}"#);
        assert!(preview.update(None, &replacement, None));
        assert!(preview.preview.is_none());
        assert!(preview.tree().is_some());
        let stale = BackgroundParse::new(tree.clone(), vec![], &text, Some(&query), &|| false);
        preview.apply_background_tree(stale, &text);
        assert_eq!(preview.text, replacement);
        assert!(preview.tree().is_some());
    }

    #[test]
    fn compact_preview_preserves_full_trees_for_sparse_nested_and_regular_inputs() {
        let mut full = SyntaxHighlighter::new("json");
        let query = full.preview_query().unwrap();
        let sparse = Rope::from(format!(r#""{}""#, "a".repeat(MIN_PREVIEW_NODES * 2)));
        assert!(full.update(None, &sparse, None));
        assert!(PreviewSpans::collect(full.tree().unwrap(), &sparse, &query, &|| false).is_none());

        let nested = Rope::from(format!(
            r#"["a\nb",{}0]"#,
            "0,".repeat(MIN_PREVIEW_NODES / 2)
        ));
        assert!(full.update(None, &nested, None));
        let tree = full.tree().unwrap();
        assert!(tree.root_node().descendant_count() >= MIN_PREVIEW_NODES);
        assert!(PreviewSpans::collect(tree, &nested, &query, &|| false).is_none());
        let dense = Rope::from(format!("[{}0]", "0,".repeat(MIN_PREVIEW_NODES / 2)));
        assert!(full.update(None, &dense, None));
        let tree = full.tree().unwrap();
        assert!(PreviewSpans::collect(tree, &dense, &query, &|| true).is_none());
        let ordinary = BackgroundParse::new(tree.clone(), vec![], &dense, None, &|| false);
        assert!(matches!(ordinary, BackgroundParse::Full(..)));
    }

    #[test]
    fn an_existing_tree_is_reparsed_without_an_unused_empty_parse() {
        let mut highlighter = SyntaxHighlighter::new("json");
        let old = Rope::from(r#"{"old":1}"#);
        assert!(highlighter.update(None, &old, None));
        let starts = record_parser_starts(&mut highlighter);
        let latest = Rope::from(r#"{"fresh":"界🦀"}"#);
        assert!(highlighter.update(
            Some(full_replacement(old.len(), latest.len())),
            &latest,
            None,
        ));
        assert_eq!(*starts.borrow(), ["parse_after_edit"]);
        assert_eq!(
            highlighter.tree().unwrap().root_node().end_byte(),
            latest.len()
        );
        assert!(!highlighter.tree().unwrap().root_node().has_error());
    }

    #[test]
    fn canceled_foreground_parses_do_not_resume_on_a_replacement_source() {
        for apply_background in [false, true] {
            let mut highlighter = SyntaxHighlighter::new("json");
            let initial = Rope::from(r#"{"old":1}"#);
            assert!(highlighter.update(None, &initial, None));
            let unfinished = Rope::from(format!("[{}0]", "12345,".repeat(10_000)));
            assert!(
                unfinished.len() < 256 * 1024,
                "use the synchronous size path"
            );
            // Zero forces the existing progress callback to cancel at its
            // first checkpoint; no machine-dependent timing assertion is used.
            assert!(!highlighter.update(
                Some(full_replacement(initial.len(), unfinished.len())),
                &unfinished,
                Some(Duration::ZERO),
            ));
            assert!(highlighter.background_pending);

            if apply_background {
                // The adapter parses on a separate parser. Accepting its tree
                // clears background_pending without touching the foreground
                // parser, which must already have discarded its resume state.
                let (mut parser, grammar) = LanguageRegistry::singleton().parser("json").unwrap();
                parser.set_language(&grammar).unwrap();
                let tree = parser.parse(unfinished.to_string(), None).unwrap();
                highlighter
                    .apply_background_tree(BackgroundParse::Full(tree, Vec::new()), &unfinished);
                assert!(!highlighter.background_pending);
            }

            let starts = record_parser_starts(&mut highlighter);
            let latest = Rope::from(r#"{"fresh":"界🦀"}"#);
            assert!(highlighter.update(
                Some(full_replacement(unfinished.len(), latest.len())),
                &latest,
                None,
            ));
            let mut fresh = SyntaxHighlighter::new("json");
            assert!(fresh.update(None, &latest, None));
            let actual = highlighter.tree().unwrap().root_node();
            let expected = fresh.tree().unwrap().root_node();
            assert_eq!(actual.to_sexp(), expected.to_sexp());
            assert_eq!(actual.end_byte(), latest.len());
            assert!(!actual.has_error());
            assert_eq!(*starts.borrow(), ["parse_after_edit"]);
            assert!(!highlighter.background_pending);
        }
    }

    #[test]
    fn test_parse_input_bytes_inside_multibyte_char() {
        // Stale trees make tree-sitter read from offsets inside a character;
        // the read callback must return bytes instead of panicking.
        let rope = Rope::from("let s = \"你好\";");
        let start = "let s = \"".len();
        assert_eq!(
            parse_input_bytes(&rope, start + 1),
            &"你好\";".as_bytes()[1..]
        );
        assert_eq!(parse_input_bytes(&rope, rope.len()), b"");
        assert_eq!(parse_input_bytes(&rope, rope.len() + 4), b"");
    }

    #[test]
    fn test_injection_ranges_inside_multibyte_char() {
        // Injection ranges come from a tree that can be stale relative to the
        // text, so they may start or end inside a character (#3315).
        let rope = Rope::from("# 你\n*a*");
        let inside = "# ".len() + 1;

        assert!(!markdown_inline_range_has_trigger(
            &rope,
            inside..inside + 1
        ));
        assert!(markdown_inline_range_has_trigger(&rope, inside..rope.len()));
        assert!(markdown_inline_range_has_trigger(
            &rope,
            inside..rope.len() + 4
        ));
        assert!(!markdown_inline_range_has_trigger(
            &rope,
            rope.len() + 1..rope.len() + 4
        ));

        assert_eq!(captured_injection_language(&rope, inside..rope.len()), None);
        assert_eq!(
            captured_injection_language(&rope, "# ".len()..inside + 2),
            Some("你".into())
        );
    }

    #[test]
    fn test_plain_text_never_parses() {
        // "text" has no grammar, the highlighter shouldn't parse.
        let mut highlighter = SyntaxHighlighter::new("text");
        let rope = Rope::from("hello {\"a\": 1}\nworld");
        assert!(highlighter.update(None, &rope, None));
        assert!(highlighter.tree().is_none());
        assert_eq!(highlighter.text().to_string(), rope.to_string());

        let theme = HighlightTheme::default_dark();
        let styles = highlighter.styles(&(0..rope.len()), theme.as_ref());
        assert_eq!(styles, vec![(0..rope.len(), HighlightStyle::default())]);

        // Unregistered languages fall back to plain text.
        let mut highlighter = SyntaxHighlighter::new("no-such-language");
        assert!(highlighter.update(None, &rope, None));
        assert!(highlighter.tree().is_none());
    }

    /// While a background reparse is pending (sync-parse timeout, or the
    /// large-text `edit_tree` path), `styles()` serves ranges from a stale
    /// tree. Those must still land on char boundaries of the current text,
    /// or text shaping panics on multi-byte characters.
    #[cfg(feature = "tree-sitter-languages")]
    #[test]
    fn test_stale_tree_styles_snap_to_char_boundaries() {
        let mut highlighter = SyntaxHighlighter::new("markdown");
        let old = Rope::from("# hello world\n*emphasis* and `code` here\n");
        assert!(highlighter.update(None, &old, None));
        assert!(highlighter.tree().is_some());

        // Swap the text without reparsing: the tree is now stale and its node
        // offsets point into the middle of the new text's CJK characters.
        let new = Rope::from("# 你好，世界\n你好，*世界* 与 `代码`\n");
        highlighter.edit_tree(None, &new);

        let theme = HighlightTheme::default_dark();
        let styles = highlighter.styles(&(0..new.len()), theme.as_ref());
        assert!(!styles.is_empty());
        for (range, _) in &styles {
            assert!(
                new.is_char_boundary(range.start) && new.is_char_boundary(range.end),
                "style range {range:?} is not on char boundaries of the current text"
            );
        }
    }

    #[cfg(feature = "tree-sitter-languages")]
    fn has_highlight_covering(
        highlights: &[HighlightItem],
        source: &str,
        text: &str,
        highlight_name: &str,
    ) -> bool {
        let start = source.find(text).expect("text should exist in source");
        let end = start + text.len();
        highlights.iter().any(|item| {
            item.name.as_ref() == highlight_name
                && item.range.start <= start
                && item.range.end >= end
        })
    }

    #[track_caller]
    fn assert_unique_styles(
        range: Range<usize>,
        left: Vec<(Range<usize>, HighlightStyle)>,
        right: Vec<(Range<usize>, HighlightStyle)>,
    ) {
        fn color_name(c: Option<Hsla>) -> String {
            match c {
                Some(c) => {
                    if c == gpui::red() {
                        "red".to_string()
                    } else if c == gpui::green() {
                        "green".to_string()
                    } else if c == gpui::blue() {
                        "blue".to_string()
                    } else {
                        c.to_hex()
                    }
                }
                None => "clean".to_string(),
            }
        }

        let left = unique_styles(&range, left);
        if left.len() != right.len() {
            println!("\n---------------------------------------------");
            for (range, style) in left.iter() {
                println!("({:?}, {})", range, color_name(style.color));
            }
            println!("---------------------------------------------");
            panic!("left {} styles, right {} styles", left.len(), right.len());
        }
        for (left, right) in left.into_iter().zip(right) {
            if left.1.color != right.1.color || left.0 != right.0 {
                panic!(
                    "\n left: ({:?}, {})\nright: ({:?}, {})\n",
                    left.0,
                    color_name(left.1.color),
                    right.0,
                    color_name(right.1.color)
                );
            }
        }
    }

    #[test]
    #[cfg(feature = "tree-sitter-languages")]
    fn test_html_style_injects_css_highlights() {
        let html = r#"<style>
.card { color: #336699; }
</style>
"#;

        let rope = Rope::from_str(html);
        let mut highlighter = SyntaxHighlighter::new("html");
        highlighter.update(None, &rope, None);

        let highlights = highlighter.match_styles(0..html.len());

        assert!(
            has_highlight_covering(&highlights, html, "color", "property"),
            "CSS property names inside style elements should be highlighted"
        );
        assert!(
            has_highlight_covering(&highlights, html, "#336699", "string.special"),
            "CSS color values inside style elements should be highlighted"
        );
    }

    #[test]
    #[cfg(feature = "tree-sitter-languages")]
    fn test_html_script_injects_javascript_highlights() {
        let html = r#"<script>
const answer = 42;
console.log(answer);
</script>
"#;

        let rope = Rope::from_str(html);
        let mut highlighter = SyntaxHighlighter::new("html");
        highlighter.update(None, &rope, None);

        let highlights = highlighter.match_styles(0..html.len());

        assert!(
            has_highlight_covering(&highlights, html, "const", "keyword"),
            "JavaScript keywords inside script elements should be highlighted"
        );
        assert!(
            has_highlight_covering(&highlights, html, "answer", "variable"),
            "JavaScript identifiers inside script elements should be highlighted"
        );
    }

    #[test]
    #[cfg(feature = "tree-sitter-languages")]
    fn test_kotlin_highlights_string_templates() {
        let kotlin = "fun greet(name: String) = \"hi $name, ${name.length}\"\n";

        let rope = Rope::from_str(kotlin);
        let mut highlighter = SyntaxHighlighter::new("kotlin");
        highlighter.update(None, &rope, None);

        let highlights = highlighter.match_styles(0..kotlin.len());

        assert!(
            has_highlight_covering(&highlights, kotlin, "fun", "keyword"),
            "Kotlin keywords should be highlighted"
        );
        assert!(
            has_highlight_covering(&highlights, kotlin, "$", "punctuation.special"),
            "A string template's `$` should be highlighted"
        );
        assert!(
            has_highlight_covering(&highlights, kotlin, "${", "punctuation.special"),
            "A string template's `${{` should be highlighted"
        );
    }

    #[test]
    #[cfg(feature = "tree-sitter-languages")]
    fn test_markdown_fenced_code_injects_captured_language() {
        let markdown = "```rs\nfn first() {}\n```\n\n```rust\nfn second() {}\n```\n";
        let rope = Rope::from_str(markdown);
        let mut highlighter = SyntaxHighlighter::new("markdown");

        assert!(highlighter.update(None, &rope, None));

        let rust_layers = highlighter
            .injection_layers
            .iter()
            .filter(|layer| layer.language_name.as_ref() == "rust")
            .collect::<Vec<_>>();
        assert_eq!(rust_layers.len(), 2);
        assert!(
            Arc::ptr_eq(
                &rust_layers[0].highlight_query,
                &rust_layers[1].highlight_query
            ),
            "fences using the same canonical language should share one highlight query"
        );

        let highlights = highlighter.match_styles(0..markdown.len());
        for function in ["first", "second"] {
            assert!(
                has_highlight_covering(&highlights, markdown, function, "function"),
                "Rust function {function:?} should be highlighted inside its fence"
            );
        }

        let theme = HighlightTheme::default_dark();
        let styles = highlighter.styles(&(0..markdown.len()), theme.as_ref());
        let keyword_start = markdown.find("fn first").unwrap();
        let keyword_color = theme.style("keyword").and_then(|style| style.color);
        assert!(styles.iter().any(|(range, style)| {
            range.start <= keyword_start
                && range.end >= keyword_start + 2
                && style.color == keyword_color
        }));
    }

    /// Injection layers are edited along with the text and reused as old
    /// trees. Every edit must highlight exactly like a from-scratch parse.
    #[test]
    #[cfg(feature = "tree-sitter-languages")]
    fn test_incremental_injection_layers_match_fresh_parse() {
        fn point_at(text: &str, offset: usize) -> Point {
            let before = &text[..offset];
            let row = before.matches('\n').count();
            let column = offset - before.rfind('\n').map_or(0, |ix| ix + 1);
            Point::new(row, column)
        }

        let mut source = String::from(
            "# Title\n\nSome *emphasis* and `code`.\n\n```rust\nfn first() {}\n```\n\n\
             More **bold** text.\n\n```html\n<b>x</b>\n```\n",
        );
        let mut highlighter = SyntaxHighlighter::new("markdown");
        assert!(highlighter.update(None, &Rope::from_str(&source), None));

        let theme = HighlightTheme::default_dark();
        for (target, replacement) in [
            // Before every layer, shifting all of them.
            ("# Title", "# Longer title"),
            // Inside a fence.
            ("fn first", "fn renamed_first"),
            // Inside the combined inline text.
            ("*emphasis*", "*more emphasis*"),
            // Adds a new inline range to the combined layer.
            ("text.", "text with `span`."),
            // Inside the last fence, adding a line.
            ("<b>x</b>", "<i>y</i>\n<b>x</b>"),
            // A deletion before every layer.
            ("# Longer title\n\n", ""),
        ] {
            let start = source.find(target).expect("target should exist in source");
            let end = start + target.len();
            let new_source = format!("{}{}{}", &source[..start], replacement, &source[end..]);
            let new_end = start + replacement.len();
            let edit = InputEdit {
                start_byte: start,
                old_end_byte: end,
                new_end_byte: new_end,
                start_position: point_at(&source, start),
                old_end_position: point_at(&source, end),
                new_end_position: point_at(&new_source, new_end),
            };
            source = new_source;

            let rope = Rope::from_str(&source);
            assert!(highlighter.update(Some(edit), &rope, None));
            let mut fresh = SyntaxHighlighter::new("markdown");
            assert!(fresh.update(None, &rope, None));
            assert_eq!(
                highlighter.styles(&(0..rope.len()), theme.as_ref()),
                fresh.styles(&(0..rope.len()), theme.as_ref()),
                "styles differ after replacing {target:?} with {replacement:?}"
            );
        }
    }

    #[test]
    #[cfg(feature = "tree-sitter-languages")]
    fn test_markdown_unknown_fence_language_does_not_allocate_layer() {
        let markdown = "```not-a-registered-language\nplain content\n```\n";
        let rope = Rope::from_str(markdown);
        let mut highlighter = SyntaxHighlighter::new("markdown");

        assert!(highlighter.update(None, &rope, None));
        assert!(
            highlighter
                .injection_layers
                .iter()
                .all(|layer| { layer.language_name.as_ref() != "not-a-registered-language" })
        );
    }

    #[test]
    #[cfg(feature = "tree-sitter-languages")]
    fn test_markdown_fenced_code_highlights_blocks_beyond_previous_limit() {
        const FENCE_COUNT: usize = 384;
        const _: () = assert!(FENCE_COUNT <= MAX_NON_COMBINED_INJECTION_PARSES);
        let markdown = (0..FENCE_COUNT)
            .map(|i| format!("```rust\nfn function_{i}() {{}}\n```\n"))
            .collect::<String>();
        let rope = Rope::from_str(&markdown);
        let mut highlighter = SyntaxHighlighter::new("markdown");

        assert!(highlighter.update(None, &rope, None));
        assert_eq!(highlighter.injection_layers.len(), FENCE_COUNT);
        assert!(
            highlighter
                .injection_layers
                .iter()
                .all(|layer| layer.language_name.as_ref() == "rust")
        );

        let highlights = highlighter.match_styles(0..markdown.len());
        assert!(has_highlight_covering(
            &highlights,
            &markdown,
            "function_383",
            "function"
        ));
    }

    #[test]
    #[cfg(feature = "tree-sitter-languages")]
    fn test_markdown_fenced_code_injection_layers_are_bounded() {
        const FENCE_COUNT: usize = MAX_NON_COMBINED_INJECTION_PARSES + 128;
        // The paragraph trails the fences so the combined match is only reached
        // once the non-combined budget is already exhausted.
        let markdown = format!(
            "{}\nparagraph *inline*\n",
            (0..FENCE_COUNT)
                .map(|i| format!("```rust\nfn function_{i}() {{}}\n```\n"))
                .collect::<String>()
        );
        let rope = Rope::from_str(&markdown);
        let mut highlighter = SyntaxHighlighter::new("markdown");

        assert!(highlighter.update(None, &rope, None));
        assert_eq!(
            highlighter
                .injection_layers
                .iter()
                .filter(|layer| layer.language_name.as_ref() == "rust")
                .count(),
            MAX_NON_COMBINED_INJECTION_PARSES
        );
        assert!(
            highlighter
                .injection_layers
                .iter()
                .any(|layer| layer.language_name.as_ref() == "markdown_inline"),
            "the non-combined budget should not starve combined injection layers"
        );

        let highlights = highlighter.match_styles(0..markdown.len());
        assert!(has_highlight_covering(
            &highlights,
            &markdown,
            "function_0",
            "function"
        ));
        assert!(
            !has_highlight_covering(
                &highlights,
                &markdown,
                &format!("function_{}", FENCE_COUNT - 1),
                "function"
            ),
            "fences past the budget keep host highlighting but get no injected tokens"
        );
    }

    #[test]
    #[cfg(feature = "tree-sitter-languages")]
    fn test_php_combined_injection_closing_tags() {
        let php_code = r#"<?php
$x = 1;
?>
<html>
<body>
  <h1><?php echo "Hello"; ?></h1>
  <ul>
    <?php foreach ($items as $item): ?>
      <li><?php echo $item; ?></li>
    <?php endforeach; ?>
  </ul>
</body>
</html>
"#;

        let rope = Rope::from_str(php_code);
        let mut highlighter = SyntaxHighlighter::new("php");
        highlighter.update(None, &rope, None);

        let full_range = 0..php_code.len();
        let highlights = highlighter.match_styles(full_range);

        // Verify all closing HTML tags are highlighted
        let closing_tags = ["</h1>", "</li>", "</ul>", "</body>", "</html>"];
        for tag in closing_tags {
            let pos = php_code.find(tag).unwrap();
            let tag_name_start = pos + 2; // after "</"
            let tag_name_end = tag_name_start + tag.len() - 3; // before ">"

            let has_highlight = highlights
                .iter()
                .any(|item| item.range.start <= tag_name_start && item.range.end >= tag_name_end);

            assert!(
                has_highlight,
                "closing tag {} at byte {} should be highlighted",
                tag, pos
            );
        }
    }

    #[test]
    #[cfg(feature = "tree-sitter-languages")]
    fn test_markdown_inline_injection_layers_are_bounded() {
        let markdown = (0..(MAX_INJECTION_RANGES + 1024))
            .map(|i| format!("paragraph {i} *x*\n\n"))
            .collect::<String>();
        let rope = Rope::from_str(markdown.as_str());
        let mut highlighter = SyntaxHighlighter::new("markdown");

        assert!(highlighter.update(None, &rope, None));
        assert!(
            highlighter.injection_layers.len() <= 1,
            "markdown_inline should be combined instead of one layer per inline node"
        );

        if let Some(layer) = highlighter
            .injection_layers
            .iter()
            .find(|layer| layer.language_name.as_ref() == "markdown_inline")
        {
            assert!(layer.ranges.len() <= MAX_INJECTION_RANGES);
            assert!(injection_ranges_byte_count(&layer.ranges) <= MAX_INJECTION_BYTES);
        }

        let plain_markdown = (0..1024)
            .map(|i| format!("paragraph {i} plain\n\n"))
            .collect::<String>();
        let plain_rope = Rope::from_str(plain_markdown.as_str());
        let mut plain_highlighter = SyntaxHighlighter::new("markdown");

        assert!(plain_highlighter.update(None, &plain_rope, None));
        assert!(
            plain_highlighter
                .injection_layers
                .iter()
                .all(|layer| layer.language_name.as_ref() != "markdown_inline"),
            "plain inline ranges should not create markdown_inline injection layers"
        );
    }

    #[test]
    #[cfg(feature = "tree-sitter-languages")]
    fn test_markdown_inline_code_spans_in_list_items() {
        let markdown = "- `one`\n- `two`\n- `three`\n\nLater `four`\n";
        let rope = Rope::from_str(markdown);
        let mut highlighter = SyntaxHighlighter::new("markdown");
        highlighter.update(None, &rope, None);

        let highlights = highlighter.match_styles(0..markdown.len());
        for text in ["one", "two", "three", "four"] {
            assert!(
                has_highlight_covering(&highlights, markdown, text, "text.code.span"),
                "{text:?} should be highlighted as a code span"
            );
        }

        let prose_start = markdown.find("Later").unwrap();
        let prose_end = prose_start + "Later".len();
        assert!(
            !highlights.iter().any(|item| {
                item.name.as_ref() == "text.code.span"
                    && item.range.start <= prose_start
                    && item.range.end >= prose_end
            }),
            "plain prose after the list should not be highlighted as a code span"
        );
    }

    #[test]
    #[cfg(feature = "tree-sitter-languages")]
    fn test_highlight_allow_overlap_property_combines_nested_captures() {
        let markdown = "This has **_bold and italic_** and **bold _with_ italic** text.";
        let rope = Rope::from_str(markdown);
        let mut highlighter = SyntaxHighlighter::new("markdown");
        highlighter.update(None, &rope, None);

        let theme = HighlightTheme::default_dark();
        let styles = highlighter.styles(&(0..markdown.len()), theme.as_ref());
        for text in ["bold and italic", "with"] {
            let start = markdown.find(text).unwrap();
            let end = start + text.len();

            assert!(
                styles.iter().any(|(range, style)| {
                    range.start <= start
                        && range.end >= end
                        && style.font_weight == Some(gpui::FontWeight::BOLD)
                        && style.font_style == Some(gpui::FontStyle::Italic)
                }),
                "{text:?} should combine bold and italic styles"
            );
        }

        let highlights = highlighter.match_styles(0..markdown.len());
        let delimiter_start = markdown.find("_with_").unwrap();
        let delimiter_end = delimiter_start + "_".len();

        assert!(
            highlights.iter().any(|item| {
                item.name.as_ref() == "punctuation.delimiter"
                    && item.range.start <= delimiter_start
                    && item.range.end >= delimiter_end
            }),
            "overlap-enabled captures should not hide nested delimiter highlights"
        );
    }

    #[test]
    fn unique_styles_preserves_real_ends_gaps_and_tied_capture_order() {
        let red = color_style(gpui::red());
        let blue = color_style(gpui::blue());
        let plain = HighlightStyle::default();
        assert_eq!(
            unique_styles(&(1..12), vec![(2..3, plain), (5..7, red), (7..9, red)]),
            vec![
                (1..3, plain),
                (3..5, plain),
                (5..7, red),
                (7..9, red),
                (9..12, plain)
            ]
        );
        // Total-range markers alone do not split an active style.
        assert_eq!(
            unique_styles(&(2..6), vec![(1..4, red), (1..8, blue), (4..5, plain)]),
            vec![(1..4, blue), (4..5, blue), (5..8, blue)]
        );
    }

    #[test]
    fn test_unique_styles() {
        let red = color_style(gpui::red());
        let green = color_style(gpui::green());
        let blue = color_style(gpui::blue());
        let clean = HighlightStyle::default();

        assert_unique_styles(
            0..65,
            vec![
                (2..10, clean),
                (2..10, clean),
                (5..11, red),
                (2..6, clean),
                (10..15, green),
                (15..30, clean),
                (29..35, blue),
                (35..40, green),
                (45..60, blue),
            ],
            vec![
                (0..5, clean),
                (5..6, red),
                (6..10, red),
                (10..11, green),
                (11..15, green),
                (15..29, clean),
                (29..30, blue),
                (30..35, blue),
                (35..40, green),
                (40..45, clean),
                (45..60, blue),
                (60..65, clean),
            ],
        );

        assert_unique_styles(
            0..10,
            vec![(2..2, red), (4..6, green)],
            vec![(0..4, clean), (4..6, green), (6..10, clean)],
        );
    }
}

#[cfg(test)]
mod background_cancellation_tests {
    use super::*;
    use crate::highlighter::GrammarConfig;
    use std::cell::Cell;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    fn json_tree(source: &str) -> Tree {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_json::LANGUAGE.into())
            .unwrap();
        parser.parse(source, None).unwrap()
    }

    fn injection_data(query: &str) -> InjectionParseData {
        let query = Arc::new(Query::new(&tree_sitter_json::LANGUAGE.into(), query).unwrap());
        InjectionParseData {
            content_capture_index: query.capture_index_for_name("injection.content"),
            language_capture_index: None,
            query,
            old_layers: Vec::new(),
        }
    }

    #[test]
    fn background_injection_cancellation_preserves_complete_results() {
        let source = "[0, 1, 2, 3]";
        let tree = json_tree(source);
        let text = Rope::from(source);
        for query in [
            "((number) @injection.content (#set! injection.language \"json\"))",
            "((number) @injection.content (#set! injection.language \"json\") (#set! injection.combined))",
        ] {
            let expected =
                SyntaxHighlighter::compute_injection_layers(injection_data(query), &tree, &text);
            let actual = SyntaxHighlighter::compute_injection_layers_cancellable(
                injection_data(query),
                &tree,
                &text,
                &|| false,
            )
            .unwrap();
            let summarize = |layers: &[InjectionLayer]| {
                layers
                    .iter()
                    .map(|layer| {
                        (
                            layer.language_name.clone(),
                            layer.ranges.clone(),
                            layer.byte_range.clone(),
                            layer.tree.root_node().to_sexp(),
                        )
                    })
                    .collect::<Vec<_>>()
            };
            assert!(!expected.is_empty());
            assert_eq!(summarize(&actual), summarize(&expected));
            assert!(
                SyntaxHighlighter::compute_injection_layers_cancellable(
                    injection_data(query),
                    &tree,
                    &text,
                    &|| true,
                )
                .is_none()
            );
        }
    }

    #[test]
    fn background_injection_cancellation_interrupts_an_unmatched_query() {
        let source = format!("[{}0]", "0,".repeat(20_000));
        let tree = json_tree(&source);
        let text = Rope::from(source);
        let query = "((number) @injection.content (#eq? @injection.content \"never\") (#set! injection.language \"json\"))";
        let checks = Cell::new(0);
        let cancelled = || {
            checks.set(checks.get() + 1);
            checks.get() >= 32
        };
        // The predicate rejects every match, so per-match checks cannot make
        // progress. The query's own progress callback must observe cancellation.
        assert!(
            SyntaxHighlighter::compute_injection_layers_cancellable(
                injection_data(query),
                &tree,
                &text,
                &cancelled,
            )
            .is_none()
        );
        assert!(checks.get() >= 32);
    }

    #[test]
    fn background_injection_cancellation_interrupts_a_layer_parse() {
        let language = "__audit_cancel_layer_json__";
        let accepted = Arc::new(AtomicUsize::new(0));
        let registry = LanguageRegistry::singleton();
        registry.register(
            language,
            &GrammarConfig::new(
                language,
                tree_sitter_json::LANGUAGE.into(),
                vec![],
                "",
                "",
                "",
            ),
        );
        registry.register_parser_factory(language, {
            let accepted = accepted.clone();
            Arc::new(move || {
                let accepted = accepted.clone();
                let mut parser = Parser::new();
                parser.set_logger(Some(Box::new(move |kind, message| {
                    if kind == tree_sitter::LogType::Parse && message == "accept" {
                        accepted.fetch_add(1, Ordering::Relaxed);
                    }
                })));
                Ok((parser, tree_sitter_json::LANGUAGE.into()))
            })
        });
        let source = format!("[{}0]", "0,".repeat(10_000));
        let tree = json_tree(&source);
        let text = Rope::from(source);
        let query = Arc::new(Query::new(&tree_sitter_json::LANGUAGE.into(), "").unwrap());
        let checks = Cell::new(0);
        let cancelled = || {
            checks.set(checks.get() + 1);
            // Two checks guard parser construction; the first parse progress
            // callback then cancels before the parser can accept the document.
            checks.get() >= 3
        };
        assert!(
            SyntaxHighlighter::parse_injection_layer(
                &language.into(),
                query,
                vec![tree.root_node().range()],
                None,
                false,
                &text,
                Some(&cancelled),
            )
            .is_none()
        );
        assert!(checks.get() >= 3);
        assert_eq!(accepted.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn background_injection_cancellation_stops_before_more_layers() {
        let language = "__audit_cancel_layers_json__";
        let cancelled = Arc::new(AtomicBool::new(false));
        let factories = Arc::new(AtomicUsize::new(0));
        let accepted = Arc::new(AtomicUsize::new(0));
        let registry = LanguageRegistry::singleton();
        registry.register(
            language,
            &GrammarConfig::new(
                language,
                tree_sitter_json::LANGUAGE.into(),
                vec![],
                "",
                "",
                "",
            ),
        );
        registry.register_parser_factory(language, {
            let cancelled = cancelled.clone();
            let factories = factories.clone();
            let accepted = accepted.clone();
            Arc::new(move || {
                factories.fetch_add(1, Ordering::Relaxed);
                let cancelled = cancelled.clone();
                let accepted = accepted.clone();
                let mut parser = Parser::new();
                parser.set_logger(Some(Box::new(move |kind, message| {
                    if kind == tree_sitter::LogType::Parse && message == "accept" {
                        accepted.fetch_add(1, Ordering::Relaxed);
                        cancelled.store(true, Ordering::Relaxed);
                    }
                })));
                Ok((parser, tree_sitter_json::LANGUAGE.into()))
            })
        });
        let source = format!("[{}0]", "0,".repeat(64));
        let tree = json_tree(&source);
        let text = Rope::from(source);
        let query =
            format!("((number) @injection.content (#set! injection.language \"{language}\"))");
        assert!(
            SyntaxHighlighter::compute_injection_layers_cancellable(
                injection_data(&query),
                &tree,
                &text,
                &|| cancelled.load(Ordering::Relaxed),
            )
            .is_none()
        );
        assert_eq!(accepted.load(Ordering::Relaxed), 1);
        // One factory resolves the grammar for its query, one parses the
        // first layer. Cancellation prevents the remaining 64 layer parsers.
        assert_eq!(factories.load(Ordering::Relaxed), 2);
    }
}

#[cfg(test)]
mod audit_regressions {
    use super::*;

    #[cfg(all(feature = "tree-sitter-html", feature = "tree-sitter-javascript"))]
    #[test]
    fn audit_foreground_injections_defer_and_remain_pending_until_background_apply() {
        let mut highlighter = SyntaxHighlighter::new("html");
        let text = Rope::from("<script>const answer = 42;</script>");
        assert!(!highlighter.update(None, &text, Some(Duration::from_secs(1))));
        assert!(highlighter.tree().is_some());
        assert!(
            !highlighter.update(None, &text, Some(Duration::from_secs(1))),
            "unchanged foreground must not cancel pending injection work"
        );
        let tree = highlighter.tree().unwrap().clone();
        let layers = SyntaxHighlighter::compute_injection_layers(
            highlighter.injection_parse_data().unwrap(),
            &tree,
            &text,
        );
        assert!(!layers.is_empty());
        assert!(highlighter.preview_query().is_none());
        highlighter.apply_background_tree(BackgroundParse::Full(tree, layers), &text);
        assert!(highlighter.update(None, &text, Some(Duration::from_secs(1))));
    }
}
