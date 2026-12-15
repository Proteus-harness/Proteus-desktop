//! Generic retained chat and document content. Registration belongs to
//! packages; the native shell only owns source, copy, fallback and lifetime.

use std::{borrow::Cow, cell::Cell, collections::HashSet, rc::Rc, sync::Arc, time::Duration};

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

fn contributors(
    ordered: Vec<&'static Installed>,
    mut enabled: impl FnMut(&str) -> bool,
) -> impl Iterator<Item = (&'static str, &'static ContentSurface)> {
    ordered.into_iter().filter_map(move |extension| {
        let id = extension.id();
        enabled(id).then_some((id, extension.manifest.surfaces.content.as_ref()?))
    })
}

/// Enabled contributors in the user's extension order; the first claimant
/// wins a duplicate language registration deterministically.
fn language_entries(
    contributors: impl Iterator<Item = (&'static str, &'static ContentSurface)>,
) -> impl Iterator<Item = (&'static str, &'static str)> {
    contributors.flat_map(|(id, content)| {
        content
            .languages
            .iter()
            .map(move |language| (language.as_str(), id))
    })
}

fn active_contributors(
    cx: &App,
) -> impl Iterator<Item = (&'static str, &'static ContentSurface)> + '_ {
    contributors(crate::ui::extensions::ordered(cx), |id| {
        crate::ui::extensions::is_enabled(id, cx)
    })
}

pub(in crate::ui) type LanguageBinding = (&'static str, &'static str);

pub(in crate::ui) fn languages(cx: &App) -> Vec<LanguageBinding> {
    language_entries(active_contributors(cx)).collect()
}

pub(in crate::ui) fn language_renderer(language: &str, cx: &App) -> Option<&'static str> {
    language_entries(active_contributors(cx))
        .find(|(name, _)| *name == language)
        .map(|(_, id)| id)
}

fn first_format(
    media_type: &str,
    mut contributors: impl Iterator<Item = (&'static str, &'static ContentSurface)>,
) -> Option<&'static str> {
    contributors.find_map(|(id, content)| {
        content
            .formats
            .iter()
            .any(|format| format == media_type)
            .then_some(id)
    })
}

fn first_document_renderer<'a>(
    kind: &str,
    contributors: impl Iterator<Item = (&'static str, &'a ContentSurface)>,
) -> Option<&'static str> {
    let mut fallback = None;
    for (id, content) in contributors {
        if content.formats.iter().any(|format| format == kind) {
            return Some(id);
        }
        if fallback.is_none() && content.languages.iter().any(|language| language == kind) {
            fallback = Some(id);
        }
    }
    fallback
}

/// Document media types take precedence over language registrations, even
/// when a fallback language contributor occurs earlier in extension order.
pub(super) fn document_renderer(kind: &str, cx: &App) -> Option<&'static str> {
    first_document_renderer(kind, active_contributors(cx))
}

/// Select multiple body formats and their nested languages from one catalog order.
pub(in crate::ui) fn body_routes<const N: usize>(
    formats: [&str; N],
    cx: &App,
) -> ([Option<&'static str>; N], Vec<LanguageBinding>) {
    let mut renderers = [None; N];
    let mut languages = Vec::new();
    for (id, content) in active_contributors(cx) {
        for (format, renderer) in formats.iter().zip(&mut renderers) {
            if renderer.is_none() && content.formats.iter().any(|claimed| claimed == *format) {
                *renderer = Some(id);
            }
        }
        languages.extend(
            content
                .languages
                .iter()
                .map(|language| (language.as_str(), id)),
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
    context_with_languages(value, &languages(cx))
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
    languages: &[(&str, &str)],
) -> Cow<'a, serde_json::Value> {
    // Source updates are much more frequent than renderer changes. Compare
    // the retained fields before constructing their replacement JSON.
    if let (Some(names), Some(contributors)) = (
        value.get("languages").and_then(serde_json::Value::as_array),
        value
            .get("contributors")
            .and_then(serde_json::Value::as_object),
    ) && names.len() == languages.len()
        && contributors.len() <= languages.len()
        && names
            .iter()
            .zip(languages)
            .all(|(name, &(language, _))| name.as_str() == Some(language))
    {
        let mut seen = HashSet::with_capacity(contributors.len());
        if languages.iter().all(|&(language, id)| {
            !seen.insert(language)
                || contributors
                    .get(language)
                    .and_then(serde_json::Value::as_str)
                    == Some(id)
        }) && seen.len() == contributors.len()
        {
            return Cow::Borrowed(value);
        }
    }

    let mut contributors = serde_json::Map::new();
    for &(language, id) in languages {
        contributors
            .entry(language.to_owned())
            .or_insert_with(|| serde_json::json!(id));
    }
    let languages = serde_json::Value::Array(
        languages
            .iter()
            .map(|&(language, _)| serde_json::Value::String(language.to_owned()))
            .collect(),
    );
    let contributors = serde_json::Value::Object(contributors);
    let mut context = value.as_object().cloned().unwrap_or_default();
    context.insert("languages".into(), languages);
    context.insert("contributors".into(), contributors);
    Cow::Owned(context.into())
}

/// Keep one immutable latest payload shared by the shell and runtime. Compare
/// borrowed text before allocating; the wire copy belongs after queue admission.
fn updated_content(
    current: &Content,
    language: &str,
    source: impl AsRef<str> + Into<Arc<str>>,
    context: Cow<'_, serde_json::Value>,
) -> Option<Arc<Content>> {
    let context = if std::ptr::eq(current.context.as_ref(), context.as_ref()) {
        &current.context
    } else {
        &Arc::new(context.into_owned())
    };
    updated_with_context(current, language, source, context)
}

/// Every inline child of one accepted tree receives the same immutable
/// routing snapshot. Keep its owner only when the payload actually changes.
fn updated_with_context(
    current: &Content,
    language: &str,
    source: impl AsRef<str> + Into<Arc<str>>,
    context: &Arc<serde_json::Value>,
) -> Option<Arc<Content>> {
    if current.language == language
        && current.source.as_ref() == source.as_ref()
        && current.context == *context
    {
        return None;
    }
    Some(Arc::new(Content {
        language: language.into(),
        source: source.into(),
        context: Arc::clone(context),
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
    extension: &'static str,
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
        let extension = host.extension();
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

    /// Nested content routing is generic; a renderer never names a package.
    pub(super) fn child(
        host: Host,
        id: String,
        language: &str,
        source: &str,
        body: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let content = Self::child_payload(
            language,
            source,
            populate_context(&serde_json::Value::Null, cx).into_owned(),
        );
        cx.new(|cx| {
            let mut view = Self::new(host, id, content, window, cx);
            view.body = body;
            view
        })
    }

    pub(super) fn inline(
        host: Host,
        id: String,
        language: &str,
        source: &str,
        context: &Arc<serde_json::Value>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<Self>> {
        // A package removed after the routing snapshot leaves its text fallback.
        let runtime = super::runtime(&host, window, cx)?;
        let content = Self::child_payload(language, source, Arc::clone(context));
        Some(cx.new(|cx| Self::with_runtime(runtime, host, id, content, window, cx)))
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
            .allowed(crate::ui::extensions::is_enabled(self.extension, cx));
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

    pub(in crate::ui) fn set_source(
        &mut self,
        language: &str,
        source: impl AsRef<str> + Into<Arc<str>>,
        cx: &mut Context<Self>,
    ) {
        let context = populate_context(&self.content.context, cx);
        let next = updated_content(&self.content, language, source, context);
        self.update_payload(next, cx);
    }

    /// A retained inline slot already has the previous tree's inline-only
    /// context. Validate that routing once before sharing it with siblings.
    pub(super) fn inline_routes(&self, languages: &[LanguageBinding]) -> Arc<serde_json::Value> {
        let current = &self.content.context;
        match context_with_languages(current, languages) {
            Cow::Borrowed(_) => Arc::clone(current),
            Cow::Owned(value) => Arc::new(value),
        }
    }

    pub(super) fn set_inline_source(
        &mut self,
        language: &str,
        source: &str,
        context: &Arc<serde_json::Value>,
        cx: &mut Context<Self>,
    ) {
        let next = updated_with_context(&self.content, language, source, context);
        self.update_payload(next, cx);
    }

    fn update_payload(&mut self, content: Option<Arc<Content>>, cx: &mut Context<Self>) {
        let Some(content) = content else {
            return;
        };
        self.layout_ready.set_ready(false);
        let markdown_body = self.body && content.language == "text/markdown";
        self.content = content.clone();
        self.rendered
            .update(cx, |view, cx| view.set_content(content, markdown_body, cx));
        cx.notify();
    }

    pub(in crate::ui) fn refresh_source_context(&mut self, cx: &mut Context<Self>) {
        let content = self.content.clone();
        self.set_source(&content.language, Arc::clone(&content.source), cx);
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
            .allowed(crate::ui::extensions::is_enabled(self.extension, cx));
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
    contributor: Option<&'static str>,
    view: Option<Entity<ContentView>>,
    changes: Option<Subscription>,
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
            contributor: None,
            view: None,
            changes: None,
        }
    }
}

impl Render for FormattedText {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::ui::kit::SelectionCopyMenu as _;
        let contributor = first_format(&self.format, active_contributors(cx));
        if self.contributor != contributor {
            self.view = contributor.map(|id| {
                let content = Content {
                    language: self.format.clone(),
                    source: self.source.clone().into(),
                    context: populate_context(&serde_json::Value::Null, cx)
                        .into_owned()
                        .into(),
                    source_revision: Some(0),
                };
                cx.new(|cx| {
                    ContentView::body(
                        Host::new(self.workspace.clone(), id),
                        "text".into(),
                        content,
                        window,
                        cx,
                    )
                })
            });
            self.changes = self
                .view
                .as_ref()
                .map(|view| cx.observe(view, |_, _, cx| cx.notify()));
            self.contributor = contributor;
        }
        div()
            .w_full()
            .min_w_0()
            .child(match &self.view {
                Some(view) => view.clone().into_any_element(),
                None => gpui_kit::base::SelectableText::new("plain-source", self.source.clone())
                    .into_any_element(),
            })
            .selection_copy_menu()
            .at_pointer()
            .w_full()
    }
}
