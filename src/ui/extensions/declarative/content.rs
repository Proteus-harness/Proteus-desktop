//! Generic retained chat and document content. Registration belongs to
//! packages; the native shell only owns source, copy, fallback and lifetime.

use std::{
    borrow::Cow,
    cell::{Cell, OnceCell},
    collections::HashSet,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{code_block, view::DeclarativeView};
use crate::declarative::protocol::{Content, SurfaceKind};
use crate::ui::extensions::Host;
use crate::ui::kit;
use crate::ui::kit::ButtonLabel as _;
use crate::ui::kit::Hint as _;

use crate::declarative::manifest::{ContentSurface, Installed};

fn contributors<'a>(
    ordered: impl IntoIterator<Item = &'a Installed>,
    mut enabled: impl FnMut(&str) -> bool,
) -> impl Iterator<Item = (&'a Arc<str>, &'a ContentSurface)> {
    ordered.into_iter().filter_map(move |extension| {
        let id = &extension.manifest.id;
        enabled(id).then_some((id, extension.manifest.surfaces.content.as_ref()?))
    })
}

/// Enabled contributors in the user's extension order; the first claimant
/// wins a duplicate language registration deterministically.
fn language_entries<'a>(
    contributors: impl Iterator<Item = (&'a Arc<str>, &'a ContentSurface)>,
) -> impl Iterator<Item = (&'a str, &'a str)> {
    contributors.flat_map(|(id, content)| {
        content.languages.iter().map(move |language| (language.as_ref(), id.as_ref()))
    })
}

fn owned_language_entries<'a>(
    contributors: impl Iterator<Item = (&'a Arc<str>, &'a ContentSurface)>,
) -> impl Iterator<Item = LanguageBinding> {
    contributors.flat_map(|(id, content)| {
        content.languages.iter().map(move |language| (SharedString::from(language), SharedString::from(id)))
    })
}

fn active_contributors(cx: &App) -> Vec<Arc<Installed>> {
    let mut ordered = crate::ui::extensions::ordered(cx);
    ordered.retain(|entry| {
        crate::ui::extensions::is_enabled(entry.id(), cx)
            && entry.manifest.surfaces.content.is_some()
    });
    ordered
}

fn content_entries(
    entries: &[Arc<Installed>],
) -> impl Iterator<Item = (&Arc<str>, &ContentSurface)> {
    entries.iter().filter_map(|entry| {
        Some((&entry.manifest.id, entry.manifest.surfaces.content.as_ref()?))
    })
}

pub(in crate::ui) type LanguageBinding = (SharedString, SharedString);

pub(in crate::ui) fn languages(cx: &App) -> Vec<LanguageBinding> {
    owned_language_entries(content_entries(&active_contributors(cx))).collect()
}

fn first_document_renderer<'a>(
    kind: &str,
    contributors: impl Iterator<Item = (&'a Arc<str>, &'a ContentSurface)>,
) -> Option<SharedString> {
    let mut fallback = None;
    for (id, content) in contributors {
        if content.formats.iter().any(|format| format == kind) {
            return Some(SharedString::from(id));
        }
        if fallback.is_none() && content.languages.iter().any(|language| language.as_ref() == kind) {
            fallback = Some(id);
        }
    }
    fallback.map(SharedString::from)
}

/// One accepted tree selects every nested renderer and its language context
/// from the same enabled, ordered packages. Plain text never opens the catalog.
#[derive(Default)]
pub(super) struct Routes {
    contributors: OnceCell<Vec<Arc<Installed>>>,
    languages: OnceCell<Vec<LanguageBinding>>,
    blocks: OnceCell<Arc<serde_json::Value>>,
    inlines: OnceCell<Arc<serde_json::Value>>,
}

#[derive(Clone, Copy)]
pub(super) enum Placement {
    Inline,
    Block,
    Document,
}

// A readiness fixture can declare its inert renderer in its own App without
// modifying the process-wide installation catalog used by other tests.
#[cfg(test)]
struct TestContributors(Vec<Arc<Installed>>);

#[cfg(test)]
impl Global for TestContributors {}

impl Routes {
    fn entries<'a>(&'a self, cx: &App) -> impl Iterator<Item = (&'a Arc<str>, &'a ContentSurface)> {
        content_entries(self.contributors.get_or_init(|| {
            #[cfg(test)]
            if let Some(fixture) = cx.try_global::<TestContributors>() {
                return fixture.0.clone();
            }
            active_contributors(cx)
        }))
    }

    fn bindings(&self, cx: &App) -> &[LanguageBinding] {
        self.languages
            .get_or_init(|| owned_language_entries(self.entries(cx)).collect())
    }

    pub(super) fn renderer(
        &self,
        language: &str,
        placement: Placement,
        cx: &App,
    ) -> Option<SharedString> {
        if matches!(placement, Placement::Document) {
            // Even a late format outranks every language in a document.
            return first_document_renderer(language, self.entries(cx));
        }
        self.bindings(cx)
            .iter()
            .find(|(name, _)| name.as_ref() == language)
            .map(|(_, id)| id.clone())
    }

    pub(super) fn context(
        &self,
        placement: Placement,
        current: Option<&ContentView>,
        cx: &App,
    ) -> &Arc<serde_json::Value> {
        let slot = match placement {
            Placement::Inline => &self.inlines,
            Placement::Block | Placement::Document => &self.blocks,
        };
        slot.get_or_init(|| {
            let bindings = self.bindings(cx);
            if let Some(view) = current {
                return view.child_routes(bindings);
            }
            match placement {
                Placement::Inline => inline_context(bindings),
                Placement::Block | Placement::Document => {
                    context_with_languages(&serde_json::Value::Null, bindings)
                        .into_owned()
                        .into()
                }
            }
        })
    }
}

/// Select multiple body formats and their nested languages from one catalog order.
pub(in crate::ui) fn body_routes<const N: usize>(
    formats: [&str; N],
    cx: &App,
) -> ([Option<SharedString>; N], Vec<LanguageBinding>) {
    select_body_routes(formats, content_entries(&active_contributors(cx)))
}

fn select_body_routes<'a, const N: usize>(
    formats: [&str; N],
    contributors: impl Iterator<Item = (&'a Arc<str>, &'a ContentSurface)>,
) -> ([Option<SharedString>; N], Vec<LanguageBinding>) {
    let mut renderers = std::array::from_fn(|_| None);
    let mut languages = Vec::new();
    for (id, content) in contributors {
        for (format, renderer) in formats.iter().zip(&mut renderers) {
            if renderer.is_none() && content.formats.iter().any(|claimed| claimed == *format) {
                *renderer = Some(SharedString::from(id));
            }
        }
        languages.extend(
            content
                .languages
                .iter()
                .map(|language| (SharedString::from(language), SharedString::from(id))),
        );
    }
    (renderers, languages)
}

/// Only body routes are shared, never a producer's custom data or a window's
/// theme. The chat keeps no table alive once its last consumer disappears.
#[derive(Default)]
pub(in crate::ui) struct BodyContext(std::sync::Weak<serde_json::Value>);

impl BodyContext {
    pub(in crate::ui) fn for_routes(
        &mut self,
        languages: &[LanguageBinding],
    ) -> Arc<serde_json::Value> {
        let value = match self.0.upgrade() {
            Some(current) => match context_with_languages(&current, languages) {
                Cow::Borrowed(_) => return current,
                Cow::Owned(next) => next,
            },
            None => context_with_languages(&serde_json::Value::Null, languages).into_owned(),
        };
        let next = Arc::new(value);
        self.0 = Arc::downgrade(&next);
        next
    }
}

fn populate_context<'a>(value: &'a serde_json::Value, cx: &App) -> Cow<'a, serde_json::Value> {
    // Order and enablement are still read for this update. Replay the
    // immutable ordered catalog on a mismatch instead of allocating a
    // temporary language table for each streamed chunk.
    let ordered = crate::ui::extensions::ordered(cx);
    project_context(value, || {
        language_entries(contributors(ordered.iter().map(Arc::as_ref), |id| {
            crate::ui::extensions::is_enabled(id, cx)
        }))
    })
}

pub(super) fn inline_context(languages: &[LanguageBinding]) -> Arc<serde_json::Value> {
    context_with_languages(&serde_json::json!({"presentation": "inline"}), languages)
        .into_owned()
        .into()
}

/// Keep arbitrary producer context borrowed while the current routing is the
/// same. Source equality is checked before a new payload needs to own it.
fn context_with_languages<'a>(
    value: &'a serde_json::Value,
    languages: &[(impl AsRef<str>, impl AsRef<str>)],
) -> Cow<'a, serde_json::Value> {
    project_context(value, || languages.iter().map(|(language, id)| (language.as_ref(), id.as_ref())))
}

fn matching_names<'route>(
    names: &[serde_json::Value],
    mut routes: impl Iterator<Item = (&'route str, &'route str)>,
    mut check: impl FnMut(&'route str, &'route str) -> bool,
) -> bool {
    let mut names = names.iter();
    routes.all(|(language, id)| {
        names.next().and_then(serde_json::Value::as_str) == Some(language) && check(language, id)
    }) && names.next().is_none()
}

fn same_routes<'route, I>(
    names: &[serde_json::Value],
    contributors: &serde_json::Map<String, serde_json::Value>,
    routes: &impl Fn() -> I,
) -> bool
where
    I: Iterator<Item = (&'route str, &'route str)>,
{
    if contributors.len() > names.len() {
        return false;
    }
    // The common producer layout has one map entry in language order for
    // every name. Match it in one pass, without allocating or hashing names.
    if contributors.len() == names.len() {
        let mut ordered = contributors.iter();
        if matching_names(names, routes(), |language, id| {
            ordered
                .next()
                .is_some_and(|(name, owner)| name == language && owner.as_str() == Some(id))
        }) {
            return true;
        }
    }
    // Externally supplied contexts need not preserve contributor key order.
    // Duplicate names stay in the array, but the first claimant alone wins.
    let owns = |language, id| {
        contributors
            .get(language)
            .and_then(serde_json::Value::as_str)
            == Some(id)
    };
    const INLINE: usize = 16;
    if contributors.len() <= INLINE {
        let mut seen = [""; INLINE];
        let mut count = 0;
        let matches = matching_names(names, routes(), |language, id| {
            if seen[..count].contains(&language) {
                return true;
            }
            if count == contributors.len() || !owns(language, id) {
                return false;
            }
            seen[count] = language;
            count += 1;
            true
        });
        return matches && count == contributors.len();
    }
    let mut seen = HashSet::with_capacity(contributors.len());
    matching_names(names, routes(), |language, id| {
        !seen.insert(language) || owns(language, id)
    }) && seen.len() == contributors.len()
}

fn project_context<'a, 'route, I>(
    value: &'a serde_json::Value,
    routes: impl Fn() -> I,
) -> Cow<'a, serde_json::Value>
where
    I: Iterator<Item = (&'route str, &'route str)>,
{
    if let (Some(names), Some(contributors)) = (
        value.get("languages").and_then(serde_json::Value::as_array),
        value
            .get("contributors")
            .and_then(serde_json::Value::as_object),
    ) && same_routes(names, contributors, &routes)
    {
        return Cow::Borrowed(value);
    }

    let routes = routes();
    let mut names = Vec::with_capacity(routes.size_hint().0);
    let mut contributors = serde_json::Map::new();
    for (language, id) in routes {
        names.push(serde_json::Value::String(language.to_owned()));
        contributors
            .entry(language.to_owned())
            .or_insert_with(|| serde_json::json!(id));
    }
    let languages = serde_json::Value::Array(names);
    let contributors = serde_json::Value::Object(contributors);
    let (mut languages, mut contributors) = (Some(languages), Some(contributors));
    let mut context: serde_json::Map<_, _> = match value.as_object() {
        Some(current)
            if current.contains_key("languages") || current.contains_key("contributors") =>
        {
            // Keep each key in its original position, but never copy a value
            // that this projection will replace.
            current
                .iter()
                .map(|(key, field)| {
                    let next = match key.as_str() {
                        "languages" => languages.take(),
                        "contributors" => contributors.take(),
                        _ => None,
                    }
                    .unwrap_or_else(|| field.clone());
                    (key.clone(), next)
                })
                .collect()
        }
        Some(current) => current.clone(),
        None => serde_json::Map::new(),
    };
    for (key, replacement) in [("languages", languages), ("contributors", contributors)] {
        if let Some(replacement) = replacement {
            context.insert(key.into(), replacement);
        }
    }
    Cow::Owned(context.into())
}

/// Compare a body context or shared inline routes before choosing the
/// immutable owner for the accepted payload.
fn updated_content<C: AsRef<serde_json::Value>>(
    current: &Content,
    language: &str,
    source: impl AsRef<str> + Into<Arc<str>>,
    context: C,
    own: impl FnOnce(C) -> Arc<serde_json::Value>,
) -> Option<Arc<Content>> {
    let retained = std::ptr::eq(current.context.as_ref(), context.as_ref());
    let same_source = current.language == language && {
        let previous = current.source.as_ref();
        let next = source.as_ref();
        std::ptr::eq(previous, next) || previous == next
    };
    if same_source && (retained || current.context.as_ref() == context.as_ref()) {
        return None;
    }
    Some(Arc::new(Content {
        language: language.into(),
        // Nested renderers supply a borrowed source. A route-only update
        // must advance its revision without copying that unchanged body.
        source: if same_source {
            Arc::clone(&current.source)
        } else {
            source.into()
        },
        context: if retained {
            Arc::clone(&current.context)
        } else {
            own(context)
        },
        source_revision: Some(current.source_revision.unwrap_or_default().wrapping_add(1)),
    }))
}

// A raw frame already has its displayed text. A rendered one only needs
// the immutable source, not the language or routing context of this frame.
enum SourceCopy {
    Presented(SharedString),
    Deferred(Arc<str>),
}

impl SourceCopy {
    fn new(presented: Option<SharedString>, source: &Arc<str>) -> Self {
        match presented {
            Some(source) => Self::Presented(source),
            None => Self::Deferred(Arc::clone(source)),
        }
    }

    fn text(&self) -> SharedString {
        match self {
            Self::Presented(source) => source.clone(),
            Self::Deferred(source) => SharedString::from(source),
        }
    }
}

pub(in crate::ui) struct WillResize;

impl EventEmitter<WillResize> for ContentView {}

/// A body changed its measured height or finished an asynchronous layout.
pub(in crate::ui) struct LayoutChanged;

impl EventEmitter<LayoutChanged> for ContentView {}

#[derive(Clone, Copy)]
struct BodyLayout {
    height: Pixels,
    ready: bool,
}

const BODY_SOURCE_WAIT: Duration = Duration::from_millis(750);
const PROVISIONAL_BODY_BYTES: usize = 4 * 1024;

#[derive(Default)]
struct PendingBodySource {
    timeout: Option<Task<()>>,
    expired: bool,
}

pub(in crate::ui) struct ContentView {
    rendered: Entity<DeclarativeView>,
    content: Arc<Content>,
    extension: SharedString,
    lifetime: crate::ui::extensions::host::Lifetime,
    show_source: bool,
    body: bool,
    body_layout: Option<Rc<Cell<Option<BodyLayout>>>>,
    pending_body_source: Option<PendingBodySource>,
    layout_ready: crate::ui::layout_readiness::Token,
    _rendered: Subscription,
    _resize: Subscription,
}

impl ContentView {
    /// Only built-in prose without nested views or table scroll state can
    /// be recreated from its source without dropping local controls.
    pub(in crate::ui) fn can_rebuild_body(&self, cx: &App) -> bool {
        let view = self.rendered.read(cx);
        self.extension == "markdown-render"
            && self.body
            && view.popup_tree().is_some_and(rebuildable_prose)
            && self
                .body_layout
                .as_ref()
                .is_some_and(|layout| layout.get().is_some_and(|measured| measured.ready))
            && !view.layout_pending(cx)
    }

    fn new(
        host: Host,
        id: String,
        content: Content,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let runtime = super::runtime(&host, window, cx).expect("registered content extension");
        Self::with_runtime(runtime, host, id, content, window, cx)
    }

    fn with_runtime(
        runtime: Entity<super::Runtime>,
        host: Host,
        id: String,
        content: Content,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let content = Arc::new(content);
        let extension = host.extension_key();
        let lifetime = host.runtime_scope().lifetime;
        let layout_ready = crate::ui::layout_readiness::Token::default();
        let rendered = cx.new(|cx| {
            let mut view = DeclarativeView::with_content(
                runtime,
                host,
                SurfaceKind::Content,
                Some(id),
                Some(content.clone()),
                window,
                cx,
            );
            view.layout_owner = Some(layout_ready.clone());
            view
        });
        Self {
            _rendered: cx.observe(&rendered, |_, _, cx| cx.notify()),
            _resize: cx.subscribe(&rendered, |_, _, _: &super::view::WillResize, cx| {
                cx.emit(WillResize);
            }),
            rendered,
            content,
            extension,
            lifetime,
            show_source: false,
            body: false,
            body_layout: None,
            pending_body_source: None,
            layout_ready,
        }
    }

    pub(super) fn matches_renderer(&self, language: &str, renderer: Option<&str>) -> bool {
        renderer == Some(self.extension.as_ref()) && self.content.language == language
    }

    pub(super) fn set_layout_parent(&self, parent: Option<&crate::ui::layout_readiness::Token>) {
        if let Some(parent) = parent {
            let linked = self.layout_ready.set_parent(parent);
            debug_assert!(linked, "content layout dependencies must be acyclic");
        }
    }

    /// Full-body content uses the surrounding view's layout and actions.
    pub(in crate::ui) fn body(
        host: Host,
        id: String,
        content: Content,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::new(host, id, content, window, cx);
        view.body = true;
        view
    }

    pub(in crate::ui) fn observe_body_layout(mut self) -> Self {
        self.body_layout = Some(Rc::default());
        self
    }

    /// Give a completed chat reply a bounded chance to format before showing source.
    pub(in crate::ui) fn defer_body_source(mut self, defer: bool) -> Self {
        self.pending_body_source = defer.then(PendingBodySource::default);
        self
    }

    fn hide_pending_body_source(&mut self, pending: bool, cx: &mut Context<Self>) -> bool {
        let Some(wait) = self.pending_body_source.as_mut() else {
            return false;
        };
        if !pending {
            *wait = PendingBodySource::default();
            return false;
        }
        if wait.expired {
            return false;
        }
        if wait.timeout.is_none() {
            wait.timeout = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(BODY_SOURCE_WAIT).await;
                let _ = this.update(cx, |view, cx| {
                    if let Some(wait) = view.pending_body_source.as_mut() {
                        wait.expired = true;
                        wait.timeout = None;
                        cx.notify();
                    }
                });
            }));
        }
        true
    }

    /// Resolve the live package even when the tree has a routing snapshot.
    /// A concurrent uninstall must leave a source fallback, not panic.
    pub(super) fn child(
        host: Host,
        id: String,
        language: &str,
        source: &str,
        routes: &Routes,
        placement: Placement,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<Self>> {
        let runtime = super::runtime(&host, window, cx)?;
        let context = routes.context(placement, None, cx);
        let content = Self::child_payload(language, source, Arc::clone(context));
        Some(cx.new(|cx| {
            let mut view = Self::with_runtime(runtime, host, id, content, window, cx);
            view.body = matches!(placement, Placement::Document);
            view
        }))
    }

    fn child_payload(
        language: &str,
        source: &str,
        context: impl Into<Arc<serde_json::Value>>,
    ) -> Content {
        Content {
            language: language.into(),
            source: source.into(),
            context: context.into(),
            source_revision: Some(0),
        }
    }

    /// Inline content consumes the accepted atomic SVG directly, without the
    /// block shell. Missing/disabled providers preserve the text's fallback.
    pub(super) fn inline_element(
        &self,
        context: &gpui_kit::base::text::InlineRenderContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<gpui_kit::base::text::InlineElement> {
        let enabled = self
            .lifetime
            .allowed(crate::ui::extensions::is_enabled(self.extension.as_ref(), cx));
        self.layout_ready
            .set_ready(!enabled || !self.rendered.read(cx).layout_pending(cx));
        crate::ui::layout_readiness::track(&self.layout_ready);
        if !enabled {
            self.layout_ready.set_descendants_active(false);
            return None;
        }
        let element = self
            .rendered
            .update(cx, |view, cx| view.inline_element(context, window, cx));
        self.layout_ready.set_descendants_active(element.is_some());
        element
    }

    /// Return true only when the old formatted prefix remains on screen.
    /// The new revision has already been sent to the renderer in that case.
    pub(in crate::ui) fn set_source(
        &mut self,
        language: &str,
        source: impl AsRef<str> + Into<Arc<str>>,
        cx: &mut Context<Self>,
    ) -> bool {
        let context = populate_context(&self.content.context, cx);
        let next = updated_content(&self.content, language, source, context, |context| {
            Arc::new(context.into_owned())
        });
        self.update_payload(next, cx)
    }

    /// Only nested views seed these contexts; producer-specific body data
    /// and inline presentation never pass to an ordinary block.
    pub(super) fn child_routes(&self, languages: &[LanguageBinding]) -> Arc<serde_json::Value> {
        let current = &self.content.context;
        match context_with_languages(current, languages) {
            Cow::Borrowed(_) => Arc::clone(current),
            Cow::Owned(value) => Arc::new(value),
        }
    }

    /// A matching child observes the same routing snapshot without a write
    /// lease when its accepted source is unchanged. Even a no-op entity
    /// update can invalidate a retained presentation during parent layout.
    pub(super) fn reuse_child(
        entity: &Entity<Self>,
        language: &str,
        source: &str,
        renderer: Option<&str>,
        parent: Option<&crate::ui::layout_readiness::Token>,
        routes: &Routes,
        placement: Placement,
        cx: &mut App,
    ) -> bool {
        let view = entity.read_observed(cx);
        if !view.matches_renderer(language, renderer) {
            return false;
        }
        view.set_layout_parent(parent);
        let context = routes.context(placement, Some(view), cx);
        if let Some(next) = updated_content(&view.content, language, source, context, Arc::clone) {
            entity.update(cx, |view, cx| view.update_payload(Some(next), cx));
        }
        true
    }

    fn update_payload(&mut self, content: Option<Arc<Content>>, cx: &mut Context<Self>) -> bool {
        let Some(content) = content else {
            return false;
        };
        self.layout_ready.set_ready(false);
        let markdown_body = self.body && content.language == "text/markdown";
        self.content = content.clone();
        let keep_prefix = self.rendered.update(cx, |view, cx| {
            // Check the old presentation before replacing its revision and
            // clearing errors. A raw or disabled body needs the source now.
            let formatted = markdown_body
                && self
                    .body_layout
                    .as_ref()
                    .is_some_and(|layout| layout.get().is_some())
                && !self.show_source
                && self
                    .lifetime
                    .allowed(crate::ui::extensions::is_enabled(self.extension.as_ref(), cx))
                && view.ready(cx);
            let append = view.set_content(content, markdown_body, cx);
            if formatted && append {
                // Accepted trees and errors notify this shell via _rendered.
                return true;
            }
            cx.notify();
            false
        });
        if !keep_prefix {
            cx.notify();
        }
        keep_prefix
    }

    pub(in crate::ui) fn refresh_source_context(&mut self, cx: &mut Context<Self>) {
        self.refresh_routes(&languages(cx), cx);
    }

    fn refresh_routes(&mut self, routes: &[LanguageBinding], cx: &mut Context<Self>) {
        let content = &self.content;
        let next = updated_content(
            content,
            &content.language,
            Arc::clone(&content.source),
            context_with_languages(&content.context, routes),
            |context| Arc::new(context.into_owned()),
        );
        self.update_payload(next, cx);
    }

    pub(in crate::ui) fn rehost(
        &mut self,
        workspace: WeakEntity<crate::ui::workspace::Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.layout_ready.set_ready(false);
        self.rendered
            .update(cx, |view, cx| view.rehost(workspace, window, cx));
        cx.notify();
    }
}

fn rebuildable_prose(root: &crate::declarative::widget::Node) -> bool {
    use crate::declarative::widget::Node;
    match root {
        Node::Stack { children, .. } => children.iter().all(rebuildable_prose),
        Node::RichText { html, inlines, .. } => inlines.is_empty() && !html.contains("<table"),
        _ => false,
    }
}

#[cfg(test)]
mod tests;

impl Render for ContentView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = self
            .lifetime
            .allowed(crate::ui::extensions::is_enabled(self.extension.as_ref(), cx));
        if enabled && !self.show_source {
            self.rendered
                .update(cx, |view, cx| view.prepare(window, cx));
        }
        let view = self.rendered.read(cx);
        let (ready, pending, error) = view.content_status(enabled, cx);
        let layout_ready = !enabled || self.show_source || !pending;
        self.layout_ready.set_ready(layout_ready);
        self.layout_ready
            .set_descendants_active(enabled && !self.show_source && ready);
        crate::ui::layout_readiness::track(&self.layout_ready);
        let raw = self.show_source || !ready;
        let mut copy_snapshot = None;
        let mut width = (!raw)
            .then(|| view.preferred_width())
            .flatten()
            .map(super::code_geometry::Width::Preview);
        let waiting = self.hide_pending_body_source(raw && !layout_ready, cx);
        let body = v_flex()
            .w_full()
            .min_w_0()
            .gap_1()
            .when_some(error, |view, error| {
                view.child(
                    div()
                        .px_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(crate::ui::fade::faded(format!(
                            "Визуализация недоступна: {error}"
                        ))),
                )
            })
            .child(if waiting {
                // The provisional layout must not shape the full source of a
                // long reply on the UI thread while the renderer is working.
                let source = self.content.source.as_ref();
                let prefix = &source[..source.floor_char_boundary(PROVISIONAL_BODY_BYTES)];
                div()
                    .relative()
                    .child(
                        div()
                            .invisible()
                            .child(StyledText::new(SharedString::from(prefix))),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("Форматирование…"),
                    )
                    .into_any_element()
            } else if raw {
                let source = SharedString::from(&self.content.source);
                width = Some(super::code_geometry::Width::Source(source.clone()));
                if self.body {
                    code_block::body_source(source).into_any_element()
                } else {
                    copy_snapshot = Some(source.clone());
                    code_block::source("content-source-scroll", source, cx)
                }
            } else {
                self.rendered.clone().into_any_element()
            });
        if self.body {
            return body
                .when_some(self.body_layout.clone(), |body, measured| {
                    let content = cx.weak_entity();
                    body.on_prepaint(move |bounds, window, cx| {
                        let current = BodyLayout {
                            height: bounds.size.height,
                            ready: layout_ready,
                        };
                        if measured.replace(Some(current)).is_some_and(|previous| {
                            previous.height != current.height || !previous.ready && current.ready
                        }) {
                            // The enclosing list is prepainting now. Invalidate
                            // its settled measurement after that pass ends.
                            window.defer(cx, move |_, cx| {
                                let _ = content.update(cx, |_, cx| cx.emit(LayoutChanged));
                            });
                        }
                    })
                })
                .into_any_element();
        }
        let toggle = kit::button("content-source")
            .icon(IconName::Code)
            .xsmall()
            .quiet(cx)
            .selected(self.show_source)
            // Leaving source is always possible: the next frame can start
            // preparing a newly accepted tree while keeping source mounted.
            .disabled(!ready && !self.show_source)
            .hint(
                if self.show_source {
                    "Показать визуализацию"
                } else {
                    "Показать исходник"
                },
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                cx.emit(WillResize);
                this.show_source = !this.show_source;
                cx.notify();
            }));
        // Keep this frame's immutable revision; a later streaming update must
        // not change the source owned by an already rendered copy button.
        let copy_source = SourceCopy::new(copy_snapshot, &self.content.source);
        code_block::shell(
            "copy-content-source",
            &self.content.language,
            move |_, _| copy_source.text(),
            Some(toggle.into_any_element()),
            body.into_any_element(),
            cx,
        )
        .when_some(width, |shell, width| shell.fit(width))
        .into_any_element()
    }
}

/// Retained full-body content outside the chat, e.g. an installed package's
/// README. Creation needs no window; the contributor starts on first render.
pub(in crate::ui) struct FormattedText {
    workspace: WeakEntity<crate::ui::workspace::Workspace>,
    format: String,
    source: SharedString,
    generation: Option<u64>,
    mounted: Option<(Entity<ContentView>, Subscription)>,
}

impl FormattedText {
    pub(in crate::ui) fn new(
        workspace: WeakEntity<crate::ui::workspace::Workspace>,
        format: &str,
        source: String,
    ) -> Self {
        Self {
            workspace,
            format: format.into(),
            source: source.into(),
            generation: None,
            mounted: None,
        }
    }

    /// A README can keep its Markdown renderer while its nested language
    /// contributors change. Observe the same catalog epoch as chat replies.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = crate::ui::extensions::render_generation(cx);
        if self.generation == Some(generation) {
            return;
        }
        self.generation = Some(generation);
        let ([renderer], languages) = body_routes([self.format.as_str()], cx);
        let Some(id) = renderer else {
            self.mounted = None;
            return;
        };
        if let Some((view, _)) = self
            .mounted
            .as_ref()
            .filter(|(view, _)| view.read(cx).extension == id)
        {
            view.update(cx, |view, cx| view.refresh_routes(&languages, cx));
            return;
        }
        let host = Host::new(self.workspace.clone(), id);
        let Some(runtime) = super::runtime(&host, window, cx) else {
            self.mounted = None;
            self.generation = None;
            return;
        };
        let content = Content {
            language: self.format.clone(),
            source: self.source.clone().into(),
            context: context_with_languages(&serde_json::Value::Null, &languages)
                .into_owned()
                .into(),
            source_revision: Some(0),
        };
        let view = cx.new(|cx| {
            let mut view =
                ContentView::with_runtime(runtime, host, "text".into(), content, window, cx);
            view.body = true;
            view
        });
        let changes = cx.observe(&view, |_, _, cx| cx.notify());
        self.mounted = Some((view, changes));
    }
}

impl Render for FormattedText {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::ui::kit::SelectionCopyMenu as _;
        self.sync(window, cx);
        div()
            .w_full()
            .min_w_0()
            .child(match &self.mounted {
                Some((view, _)) => view.clone().into_any_element(),
                None => gpui_kit::base::SelectableText::new("plain-source", self.source.clone())
                    .into_any_element(),
            })
            .selection_copy_menu()
            .at_pointer()
            .w_full()
    }
}
