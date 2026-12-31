//! Widget tree an extension process sends; the client renders it natively.
//!
//! The schema is closed for fields: a misspelled field is an error, so a
//! process learns about a mistake instead of seeing a silently empty view.
//! A node type from a newer protocol becomes [`Node::Unknown`] and is drawn
//! as a notice; processes check `features` from `hello` before relying on
//! newer nodes.

use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::HashSet, hash::Hash, sync::Arc};

pub use super::tone::{Tone, hex_color};

const MAX_DEPTH: usize = 32;
const MAX_NODES: usize = 5_000;

/// Owned wire text shared with the native image keys. Constructing the handle
/// moves the decoded String, so preparing an SVG need not copy its contents.
#[derive(Clone, Deserialize)]
#[serde(from = "String")]
pub struct SvgSource(Arc<SvgData>);

struct SvgData {
    text: String,
    intrinsic_aspect: std::sync::OnceLock<Option<f64>>,
    raster_hash: std::sync::OnceLock<u64>,
}

impl PartialEq for SvgSource {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.as_str() == other.as_str()
    }
}

impl Eq for SvgSource {}

impl Hash for SvgSource {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl From<String> for SvgSource {
    fn from(source: String) -> Self {
        Self(Arc::new(SvgData {
            text: source,
            intrinsic_aspect: Default::default(),
            raster_hash: Default::default(),
        }))
    }
}

#[cfg(test)]
impl From<&str> for SvgSource {
    fn from(source: &str) -> Self {
        source.to_owned().into()
    }
}

/// A content-identity witness without retaining encoded SVG bytes.
pub(crate) struct WeakSvgSource(std::sync::Weak<SvgData>);

impl WeakSvgSource {
    pub(crate) fn upgrade(&self) -> Option<SvgSource> {
        self.0.upgrade().map(SvgSource)
    }
}

impl SvgSource {
    pub(crate) fn downgrade(&self) -> WeakSvgSource {
        WeakSvgSource(Arc::downgrade(&self.0))
    }

    pub fn as_str(&self) -> &str {
        self.0.text.as_str()
    }

    /// Process-local content hash for retained renderer keys. Equality still
    /// compares source bytes; the ordinary Hash/Borrow<str> contract is unchanged.
    pub(crate) fn raster_cache_hash(&self) -> u64 {
        use std::{collections::hash_map::RandomState, hash::BuildHasher, sync::OnceLock};
        static HASHER: OnceLock<RandomState> = OnceLock::new();
        *self.0.raster_hash.get_or_init(|| {
            HASHER.get_or_init(RandomState::new).hash_one(self.as_str())
        })
    }

    pub(super) fn remember_intrinsic_aspect(&self, aspect: impl FnOnce() -> Option<f64>) {
        self.0.intrinsic_aspect.get_or_init(aspect);
    }

    pub(crate) fn intrinsic_aspect(&self) -> Option<f64> {
        self.0.intrinsic_aspect.get().copied().unwrap_or_else(|| super::svg::intrinsic_aspect(self.as_str()))
    }
}

impl std::borrow::Borrow<str> for SvgSource {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl std::ops::Deref for SvgSource {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl std::fmt::Debug for SvgSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self.as_str(), formatter)
    }
}

/// A large borrowed wire label can share its allocation with the painted
/// text. An already decoded String moves unchanged, including escaped
/// text: preparing an unmounted widget never duplicates its source.
#[derive(Clone)]
pub enum TextSource {
    Owned(String),
    Shared(Arc<str>),
}

impl TextSource {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Owned(text) => text,
            Self::Shared(text) => text,
        }
    }
    fn from_borrowed(text: &str) -> Self {
        if text.len() >= 16 * 1024 {
            Self::Shared(Arc::from(text))
        } else {
            Self::Owned(text.to_owned())
        }
    }
}

impl std::ops::Deref for TextSource {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq for TextSource {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl<'de> Deserialize<'de> for TextSource {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TextVisitor;
        impl<'de> serde::de::Visitor<'de> for TextVisitor {
            type Value = TextSource;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a string")
            }
            fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<Self::Value, E> {
                Ok(TextSource::from_borrowed(text))
            }
            fn visit_string<E: serde::de::Error>(self, text: String) -> Result<Self::Value, E> {
                Ok(TextSource::Owned(text))
            }
            fn visit_bytes<E: serde::de::Error>(self, bytes: &[u8]) -> Result<Self::Value, E> {
                match std::str::from_utf8(bytes) {
                    Ok(text) => self.visit_str(text),
                    Err(_) => Err(E::invalid_value(serde::de::Unexpected::Bytes(bytes), &self)),
                }
            }
            fn visit_byte_buf<E: serde::de::Error>(self, bytes: Vec<u8>) -> Result<Self::Value, E> {
                match String::from_utf8(bytes) {
                    Ok(text) => self.visit_string(text),
                    Err(error) => Err(E::invalid_value(
                        serde::de::Unexpected::Bytes(&error.into_bytes()),
                        &self,
                    )),
                }
            }
        }
        deserializer.deserialize_string(TextVisitor)
    }
}

impl From<String> for TextSource {
    fn from(text: String) -> Self {
        Self::Owned(text)
    }
}

impl From<&str> for TextSource {
    fn from(text: &str) -> Self {
        Self::Owned(text.to_owned())
    }
}

impl std::fmt::Debug for TextSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self.as_str(), f)
    }
}

/// A settings action, not a second widget or an implicit host-side default.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SettingReset {
    pub action: String,
    #[serde(default)]
    pub hint: Option<String>,
    #[serde(default)]
    pub value: Option<Arc<Value>>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PopupWidth {
    #[default]
    FitContent,
    Fixed,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PopupPage {
    #[default]
    Home,
    Child,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct PopupLayout {
    pub width: PopupWidth,
    pub page: PopupPage,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Node {
    /// A square grid split into colored segments, with an optional legend.
    Cells {
        #[serde(default = "twenty")]
        columns: usize,
        #[serde(default = "yes")]
        legend: bool,
        segments: Vec<Segment>,
    },
    Select {
        id: String,
        label: String,
        options: Arc<Vec<super::graph::Choice>>,
        action: String,
    },
    Graph {
        id: String,
        nodes: Arc<Vec<super::graph::Node>>,
        edges: Arc<Vec<super::graph::Edge>>,
        action: String,
    },
    Tree {
        id: String,
        rows: Arc<Vec<super::tree::Row>>,
        action: String,
        /// Pixels per depth level.
        #[serde(default = "sixteen")]
        indent: f32,
        /// Without chevrons branches show only a folder icon.
        #[serde(default = "yes")]
        chevrons: bool,
        /// Thin lines that join the rows of an open branch.
        #[serde(default = "yes")]
        guides: bool,
    },
    /// A virtualized list with a lane column, such as a commit history.
    Lanes {
        id: String,
        columns: Vec<super::lanes::Column>,
        rows: Arc<Vec<Arc<super::lanes::Row>>>,
        action: String,
    },
    Fill {
        children: Vec<Node>,
    },
    /// One ordinary settings parameter: a native caption and one control.
    SettingRow {
        id: String,
        label: String,
        #[serde(default)]
        description: Option<String>,
        control: Box<Node>,
        /// Optional producer-owned reset, rendered with the client settings affordance.
        #[serde(default)]
        reset: Option<SettingReset>,
        /// Multiline controls are explicitly placed below their caption.
        #[serde(default)]
        below: bool,
    },
    /// Native animated disclosure; open is the initial state, remembered by id.
    Disclosure {
        id: String,
        label: String,
        #[serde(default = "yes")]
        open: bool,
        children: Vec<Node>,
    },
    Person {
        name: String,
        detail: String,
        #[serde(default)]
        github_user_id: Option<std::num::NonZeroU64>,
        #[serde(default)]
        inline: bool,
    },
    /// A compact strip at an edge of a panel, like the footers of Zed's git
    /// panel: what comes before a `spacer` sits at the start and may shrink,
    /// the rest at the end; buttons and menus in it are compact.
    Bar {
        children: Vec<Node>,
        /// A line above the strip; without it the strip sits right under a
        /// list and is inset like Zed's repository footer.
        #[serde(default = "yes")]
        border: bool,
    },
    /// The editor area at the bottom of a panel, like Zed's
    /// `panel_editor_container`: a line above and the editor background
    /// behind a `flush` input and the bar under it.
    PanelEditor {
        children: Vec<Node>,
    },
    /// A muted message centered in the rest of the room, for an empty list.
    Empty {
        text: String,
    },
    /// Shared delayed spinner; an empty response uses Empty instead.
    Loading {
        text: String,
    },
    /// A small icon, such as the branch icon before a branch menu.
    Icon {
        name: String,
        #[serde(default = "muted")]
        tone: Tone,
    },
    /// Row of full-height columns; `widths[i]` fixes a column width in pixels,
    /// a missing or null entry lets the column take the rest.
    Split {
        children: Vec<Node>,
        #[serde(default)]
        widths: Vec<Option<f32>>,
    },
    Input {
        id: String,
        value: String,
        placeholder: String,
        action: String,
        /// More than one line makes a multi-line field of that height that
        /// scrolls inside.
        #[serde(default = "one")]
        lines: usize,
        /// Sent with the text on Enter, or Ctrl+Enter in a multi-line field.
        #[serde(default)]
        submit: Option<String>,
        /// No frame and no background, across the whole strip, as the
        /// commit editor in a `panel_editor`.
        #[serde(default)]
        flush: bool,
        /// The monospace font of code, like Zed's commit message editor.
        #[serde(default)]
        mono: bool,
        /// Compact inline search: an icon until focused or queried; Ctrl+F
        /// opens it, Esc clears first and then returns focus to the view.
        #[serde(default)]
        search: bool,
    },
    /// Sends `{checked, value}` with the new state.
    Checkbox {
        label: String,
        checked: bool,
        action: String,
        #[serde(default)]
        value: Option<Arc<Value>>,
    },
    /// A button that opens a menu.
    Menu {
        #[serde(default)]
        label: String,
        #[serde(default)]
        icon: Option<String>,
        #[serde(default)]
        hint: Option<String>,
        // Each render captures a handle; the popup uses this exact menu snapshot.
        items: Arc<Vec<super::control::MenuItem>>,
    },
    /// Native selectable HTML text; parsing Markdown belongs to the producer.
    RichText {
        id: String,
        html: std::sync::Arc<String>,
        /// Atomic content slots referenced by HTML `data-content` attributes.
        #[serde(default)]
        inlines: Vec<InlineContent>,
    },
    /// A retained content surface selected by language from enabled packages.
    Content {
        id: String,
        language: String,
        source: String,
    },
    Code {
        id: String,
        text: Arc<String>,
        language: String,
        #[serde(default)]
        height: Option<f32>,
        /// Naturally tall readonly code in a parent scroll area.
        #[serde(default)]
        embedded: bool,
        /// Soft-wraps long lines and hides line numbers, for prose and logs.
        #[serde(default)]
        wrap: bool,
    },
    /// Self-contained color SVG, rendered as a native cached image.
    Svg {
        source: SvgSource,
        width: f32,
        height: f32,
        /// Alphabetic baseline measured from the SVG's top edge.
        #[serde(default)]
        baseline: Option<f32>,
        /// Font size used by the producer, for inherited inline typography.
        #[serde(default)]
        em_size: Option<f32>,
    },
    /// Read-only unified lines. Metadata keeps non-text files visible too.
    Diff {
        id: String,
        patch: std::sync::Arc<String>,
        #[serde(default)]
        files: Vec<crate::diff::FileInfo>,
        /// The document tab already shows the single file's name.
        #[serde(default)]
        file_in_tab: bool,
        #[serde(default)]
        height: Option<f32>,
    },
    Terminal {
        id: String,
        cwd: std::path::PathBuf,
    },
    /// Shared whole-row hold-and-drag order; sends {id,before} only on drop.
    Sortable {
        id: String,
        items: Vec<SortableItem>,
        action: String,
    },
    /// Native searchable, keyboard-navigable and virtualized single choice.
    Picker {
        id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        back_action: Option<String>,
        options: Vec<PickerChoice>,
        action: String,
        #[serde(default = "search_placeholder")]
        placeholder: String,
        #[serde(default = "no_matches")]
        empty: String,
        /// Short selectors share the picker rows without a search field.
        #[serde(default = "yes")]
        search: bool,
    },
    Steps {
        id: String,
        options: Vec<String>,
        selected: Option<usize>,
        #[serde(default)]
        empty_label: Option<String>,
        #[serde(default)]
        disabled: bool,
        action: String,
    },
    Stack {
        #[serde(default)]
        direction: Direction,
        #[serde(default)]
        gap: Gap,
        /// Stable page key; changing it uses the shared page transition.
        #[serde(default)]
        transition: Option<String>,
        /// On a popup root, controls sizing and the cached home page.
        #[serde(default)]
        popup_layout: Option<PopupLayout>,
        #[serde(default)]
        children: Vec<Node>,
    },
    Card {
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        children: Vec<Node>,
    },
    Text {
        text: TextSource,
        /// A label or preview fades at the available width; prose wraps.
        #[serde(default)]
        single_line: bool,
        #[serde(default)]
        tone: Tone,
        #[serde(default)]
        size: TextSize,
        #[serde(default)]
        mono: bool,
    },
    Metric {
        label: String,
        value: String,
        #[serde(default)]
        detail: Option<String>,
        #[serde(default)]
        tone: Tone,
    },
    Progress {
        value: f64,
        #[serde(default = "hundred")]
        max: f64,
        #[serde(default)]
        label: Option<String>,
    },
    Table {
        columns: Vec<String>,
        rows: Arc<Vec<Vec<String>>>,
        #[serde(default)]
        filterable: bool,
    },
    BarChart {
        bars: Vec<Bar>,
        #[serde(default)]
        unit: Option<String>,
    },
    Tabs {
        tabs: Vec<Tab>,
        /// Sent with the index of the tab the user switches to.
        #[serde(default)]
        action: Option<String>,
    },
    /// A virtualized list of two-line rows, such as the commit history of
    /// a panel.
    List {
        id: String,
        rows: Arc<Vec<Arc<super::list::Row>>>,
        action: String,
    },
    Button {
        label: String,
        action: String,
        #[serde(default)]
        value: Option<Value>,
        #[serde(default)]
        variant: Variant,
        /// Lucide icon file name, shown before the label.
        #[serde(default)]
        icon: Option<String>,
        /// Marks the active button of a group, such as the current tab.
        #[serde(default)]
        selected: bool,
        /// Hover hint, useful for an icon-only button.
        #[serde(default)]
        hint: Option<String>,
        #[serde(default)]
        confirm: Option<super::control::Confirm>,
        #[serde(default)]
        prompt: Option<super::control::Prompt>,
        /// Adds a chevron part that opens these entries: a split button.
        #[serde(default)]
        menu: Vec<super::control::MenuItem>,
        /// Grayed out; the hint still shows.
        #[serde(default)]
        disabled: bool,
    },
    Badge {
        label: String,
        #[serde(default)]
        tone: Tone,
    },
    /// A native compact widget sample on an isolated preview surface.
    BadgePreview {
        face: super::presentation::Face,
    },
    Divider {},
    /// Empty room that pushes the following items of a row to its end.
    Spacer {},
    /// A node type this client does not know, from a newer protocol; drawn
    /// as a notice instead of failing the whole view.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct InlineContent {
    pub id: String,
    pub language: String,
    pub source: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Segment {
    pub label: String,
    pub cells: usize,
    #[serde(default)]
    pub tone: Tone,
    /// `#rrggbb`; overrides `tone`.
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
}

const MAX_CELLS: usize = 2_000;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    #[default]
    Column,
    Row,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Gap {
    None,
    #[default]
    Small,
    Medium,
    Large,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TextSize {
    Small,
    #[default]
    Normal,
    Large,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Variant {
    Primary,
    #[default]
    Default,
    Ghost,
    Danger,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Bar {
    pub label: String,
    pub value: f64,
    #[serde(default)]
    pub tone: Tone,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Tab {
    pub label: String,
    /// A small «(N)» using the tab's active/inactive text role; zero is hidden.
    #[serde(default)]
    pub count: Option<usize>,
    #[serde(default)]
    pub children: Vec<Node>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SortableItem {
    pub id: String,
    /// Accessible drag preview; arbitrary native children render the row.
    pub label: String,
    #[serde(default, deserialize_with = "sortable_children")]
    pub children: Arc<[Node]>,
}

fn sortable_children<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Arc<[Node]>, D::Error> {
    let children = Vec::<Node>::deserialize(input)?;
    // Arc::from(Vec::new()) allocates; the shared empty slice does not.
    Ok(if children.is_empty() {
        Arc::default()
    } else {
        children.into()
    })
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PickerChoice {
    pub label: String,
    pub value: Value,
    pub selected: bool,
    #[serde(default)]
    pub group: Option<String>,
}

fn search_placeholder() -> String {
    "Поиск…".into()
}
fn no_matches() -> String {
    "Ничего не найдено".into()
}

fn hundred() -> f64 {
    100.
}

fn one() -> usize {
    1
}

fn twenty() -> usize {
    20
}

fn sixteen() -> f32 {
    16.
}

fn yes() -> bool {
    true
}

fn muted() -> Tone {
    Tone::Muted
}

/// Structural address of one edge. Layout and focus use the same stable
/// setting and sortable IDs; full-tree consumers need only the child.
pub(crate) enum ChildKey<'a> {
    Index(usize),
    Setting(&'a str),
    Item(&'a str, usize),
    Tab(usize, usize),
}

/// Admit only valid, distinct keys in declaration order. Callers that
/// reference the keys later (graph edges) reuse this same membership set.
fn unique_keys<K: Eq + Hash>(keys: impl Iterator<Item = Option<K>>) -> Option<HashSet<K>> {
    let mut seen = HashSet::with_capacity(keys.size_hint().0);
    for key in keys {
        if !seen.insert(key?) {
            return None;
        }
    }
    Some(seen)
}

// Both walks use this child order for ordinary vector-backed branches.
// Sortable items need separate handling because their children are shared.
macro_rules! find_widget_child {
    ($node:expr, $selected:expr, $visit:ident, $iter:ident, $tab:ty) => {{
        match $node {
            Node::Stack { children, .. }
            | Node::Card { children, .. }
            | Node::Fill { children }
            | Node::Bar { children, .. }
            | Node::Split { children, .. }
            | Node::Disclosure { children, .. }
            | Node::PanelEditor { children } => children
                .$iter()
                .enumerate()
                .find_map(|(i, child)| $visit(child, ChildKey::Index(i))),
            Node::SettingRow { id, control, .. } => $visit(control, ChildKey::Setting(id)),
            Node::Tabs { tabs, .. } => {
                let mut tabs = tabs.$iter().enumerate();
                let descend = |(index, tab): (usize, $tab)| {
                    tab.children
                        .$iter()
                        .enumerate()
                        .find_map(|(i, child)| $visit(child, ChildKey::Tab(index, i)))
                };
                match $selected {
                    Some(index) => tabs.nth(index).and_then(descend),
                    None => tabs.find_map(descend),
                }
            }
            _ => None,
        }
    }};
}

/// A fresh frame can replace immutable payload handles. A shared snapshot
/// or sortable drag subtree is still visited, without cloning or mutating it.
pub(crate) enum NodeAccess<'a> {
    Shared(&'a Node),
    Unique(&'a mut Node),
}

impl<'a> NodeAccess<'a> {
    pub(crate) fn visit(self, each: &mut impl for<'node> FnMut(NodeAccess<'node>)) {
        match self {
            Self::Shared(root) => root.visit(&mut |node| each(NodeAccess::Shared(node))),
            Self::Unique(root) => {
                each(NodeAccess::Unique(&mut *root));
                if let Node::Sortable { items, .. } = root {
                    for item in items {
                        if let Some(children) = Arc::get_mut(&mut item.children) {
                            for child in children {
                                NodeAccess::Unique(child).visit(each);
                            }
                        } else {
                            for child in item.children.iter() {
                                NodeAccess::Shared(child).visit(each);
                            }
                        }
                    }
                    return;
                }
                let mut visit = |child: &'a mut Node, _: ChildKey<'a>| {
                    NodeAccess::Unique(child).visit(each);
                    None::<()>
                };
                find_widget_child!(root, None::<usize>, visit, iter_mut, &'a mut Tab);
            }
        }
    }
}

impl Node {
    /// Enumerate direct children in declaration order. Validation and field
    /// preparation include hidden controls; navigation selects one tab.
    pub(crate) fn find_child<'a, T>(
        &'a self,
        selected_tab: Option<usize>,
        mut visit: impl FnMut(&'a Node, ChildKey<'a>) -> Option<T>,
    ) -> Option<T> {
        if let Node::Sortable { items, .. } = self {
            return items.iter().find_map(|item| {
                item.children
                    .iter()
                    .enumerate()
                    .find_map(|(i, child)| visit(child, ChildKey::Item(&item.id, i)))
            });
        }
        find_widget_child!(self, selected_tab, visit, iter, &'a Tab)
    }

    pub(crate) fn visit_children(&self, mut each: impl FnMut(&Node)) {
        self.find_child(None, |child, _| {
            each(child);
            None::<()>
        });
    }

    pub fn visit<'a>(&'a self, each: &mut impl FnMut(&'a Node)) {
        self.any(&mut |node| {
            each(node);
            false
        });
    }

    /// Test the root first, then children in stored order, stopping on the first match.
    pub(crate) fn any<'a>(&'a self, matches: &mut impl FnMut(&'a Node) -> bool) -> bool {
        self.find_map(0, &mut |node, _| matches(node).then_some(()))
            .is_some()
    }

    /// Recover the first matching node without a second traversal.
    pub(crate) fn first_matching<'a>(
        &'a self,
        matches: &mut impl FnMut(&'a Node) -> bool,
    ) -> Option<&'a Node> {
        self.find_map(0, &mut |node, _| matches(node).then_some(node))
    }

    /// Visitors and validation share the same pre-order walk.
    /// Stop at the first match or validation error, including inside a tab or item.
    fn find_map<'a, T>(
        &'a self,
        depth: usize,
        visit: &mut impl FnMut(&'a Node, usize) -> Option<T>,
    ) -> Option<T> {
        if let Some(found) = visit(self, depth) {
            return Some(found);
        }
        self.find_child(None, |child, _| child.find_map(depth + 1, visit))
    }

    /// Rejects trees the renderer must not try: too deep or too large, rows
    /// that do not match the columns, non-finite numbers.
    pub fn validate(&self) -> Result<()> {
        let mut count = 0;
        self.find_map(0, &mut |node, depth| {
            node.check_node(depth, &mut count).err()
        })
        .map_or(Ok(()), Err)
    }

    fn check_node(&self, depth: usize, count: &mut usize) -> Result<()> {
        *count += 1;
        if depth > MAX_DEPTH {
            bail!("widget tree is deeper than {MAX_DEPTH}");
        }
        if *count > MAX_NODES {
            bail!("widget tree has more than {MAX_NODES} nodes");
        }
        match self {
            Node::SettingRow { id, reset, .. } => {
                if id.is_empty() {
                    bail!("setting_row requires a non-empty id");
                }
                if reset.as_ref().is_some_and(|reset| {
                    reset.action.trim().is_empty()
                        || reset.action.len() > 256
                        || reset.hint.as_ref().is_some_and(|hint| hint.len() > 4096)
                }) {
                    bail!(
                        "setting_row reset requires a non-empty action up to 256 bytes and hint up to 4096 bytes"
                    );
                }
            }
            Node::RichText { inlines, .. } => {
                if inlines.len() > 256
                    || unique_keys(inlines.iter().map(|slot| {
                        (!slot.id.is_empty()
                            && slot.id.len() <= 256
                            && !slot.language.is_empty()
                            && slot.source.len() <= 32 * 1024)
                            .then_some(&slot.id)
                    }))
                    .is_none()
                {
                    bail!("rich_text requires at most 256 bounded, unique inline content slots");
                }
            }
            Node::BadgePreview { face } => {
                face.validate()?;
            }
            Node::Svg {
                source,
                width,
                height,
                baseline,
                em_size,
            } => {
                if baseline
                    .is_some_and(|value| !value.is_finite() || !(0. ..=*height).contains(&value))
                    || em_size
                        .is_some_and(|value| !value.is_finite() || value <= 0. || value > 4096.)
                {
                    bail!("svg baseline/em_size must be finite and within its typography bounds");
                }
                if !width.is_finite()
                    || !height.is_finite()
                    || !(1. ..=4096.).contains(width)
                    || !(1. ..=4096.).contains(height)
                {
                    bail!("svg dimensions must be finite and within 1..=4096");
                }
                super::svg::validate_and_record_aspect(source)?;
            }
            Node::Code {
                height: Some(height),
                ..
            }
            | Node::Diff {
                height: Some(height),
                ..
            } if !height.is_finite() || *height <= 0. => {
                bail!("code/diff height must be finite and positive")
            }
            Node::Graph { nodes, edges, .. } => {
                let Some(ids) =
                    unique_keys(nodes.iter().map(|node| {
                        (node.x.is_finite() && node.y.is_finite()).then_some(&node.id)
                    }))
                else {
                    bail!("graph requires unique ids and finite positions");
                };
                if edges
                    .iter()
                    .any(|edge| !ids.contains(&edge.from) || !ids.contains(&edge.to))
                {
                    bail!("graph edge references an unknown node");
                }
            }
            Node::Sortable { items, .. } => {
                if unique_keys(
                    items
                        .iter()
                        .map(|item| (!item.id.is_empty()).then_some(&item.id)),
                )
                .is_none()
                {
                    bail!("sortable requires non-empty unique item ids");
                }
                *count += items.len();
                if *count > MAX_NODES {
                    bail!("sortable has too many items");
                }
            }
            Node::Picker { options, .. } => {
                // JSON strings are a disjoint encoding from all other values.
                // Compare their decoded text without allocating quoted copies.
                #[derive(Hash, PartialEq, Eq)]
                enum Key<'a> {
                    Text(&'a str),
                    Json(String),
                }
                let mut selected = false;
                if options.len() > MAX_NODES
                    || unique_keys(options.iter().map(|option| {
                        if option.selected && std::mem::replace(&mut selected, true) {
                            return None;
                        }
                        Some(match &option.value {
                            Value::String(text) => Key::Text(text),
                            other => Key::Json(other.to_string()),
                        })
                    }))
                    .is_none()
                {
                    bail!(
                        "picker requires unique values, at most one selected option and at most {MAX_NODES} options"
                    );
                }
            }
            Node::Steps {
                options, selected, ..
            } => {
                if options.is_empty() || selected.is_some_and(|index| index >= options.len()) {
                    bail!("steps require options and a valid selection if present");
                }
            }
            Node::Icon { name, .. } => {
                super::icons::known_icon(Some(name))?;
            }
            Node::Split { children, widths } => {
                if widths.len() > children.len()
                    || widths
                        .iter()
                        .flatten()
                        .any(|width| !width.is_finite() || *width <= 0.)
                {
                    bail!("split widths must be positive and match the columns");
                }
            }
            Node::Progress { value, max, .. } => {
                if !value.is_finite() || !max.is_finite() || *max <= 0. {
                    bail!("progress needs a finite value and a positive max");
                }
            }
            Node::Table { columns, rows, .. } => {
                if let Some(row) = rows.iter().find(|row| row.len() != columns.len()) {
                    bail!(
                        "table row has {} cells, expected {}",
                        row.len(),
                        columns.len()
                    );
                }
            }
            Node::Cells {
                columns, segments, ..
            } => {
                if !(1..=100).contains(columns) {
                    bail!("cells need 1..=100 columns");
                }
                if segments.iter().map(|segment| segment.cells).sum::<usize>() > MAX_CELLS {
                    bail!("cells grid is larger than {MAX_CELLS}");
                }
                if let Some(color) = segments
                    .iter()
                    .filter_map(|segment| segment.color.as_deref())
                    .find(|color| hex_color(color).is_none())
                {
                    bail!("cell color {color:?} is not #rrggbb");
                }
            }
            Node::Button {
                icon,
                confirm,
                prompt,
                menu,
                ..
            } => {
                super::icons::known_icon(icon.as_deref())?;
                super::control::check_ask(confirm.as_ref(), prompt.as_ref())?;
                super::control::check_items(menu)?;
            }
            Node::Menu { icon, items, .. } => {
                super::icons::known_icon(icon.as_deref())?;
                if items.is_empty() {
                    bail!("menu needs at least one item");
                }
                super::control::check_items(items)?;
            }
            Node::Tree { rows, indent, .. } => {
                if !indent.is_finite() || !(0. ..=64.).contains(indent) {
                    bail!("tree indent must be within 0..=64");
                }
                for row in rows.iter() {
                    super::icons::known_icon(row.icon.as_deref())?;
                    if let Some(items) = row.menu() {
                        super::control::check_items(items)?;
                    }
                }
            }
            Node::Lanes { columns, rows, .. } => {
                super::lanes::check(columns, rows)?;
            }
            Node::List { rows, .. } => {
                super::list::check(rows)?;
            }
            Node::Input {
                search: true,
                lines,
                ..
            } if *lines != 1 => {
                bail!("compact search must be a single-line input")
            }
            Node::Input { lines, .. } if !(1..=40).contains(lines) => {
                bail!("input lines must be within 1..=40")
            }
            Node::BarChart { bars, .. } => {
                if bars
                    .iter()
                    .any(|bar| !bar.value.is_finite() || bar.value < 0.)
                {
                    bail!("bar values must be finite and non-negative");
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
