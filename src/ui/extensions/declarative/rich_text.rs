//! Retained native text and nested content. Producers choose formatting and
//! language; this adapter only mounts public widgets and keeps selection.

use super::{code_block, content, content::ContentView, view::DeclarativeView};
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::sync::Arc;

pub(super) struct RichText {
    state: Entity<TextViewState>,
    html: Arc<String>,
    scroll_identity: Option<SharedString>,
    slots: super::inline_content::Slots,
    _changed: Subscription,
}

impl RichText {
    pub(super) fn ready(&self, cx: &App) -> bool {
        self.state.read(cx).is_ready()
    }

    fn new(
        html: &Arc<String>,
        select_across_table_cells: bool,
        scroll_identity: Option<SharedString>,
        cx: &mut Context<DeclarativeView>,
    ) -> Self {
        let state = cx.new(|cx| {
            TextViewState::html(html.as_str(), cx)
                .scrollable(false)
                .select_across_table_cells(select_across_table_cells)
        });
        let changed = cx.observe(&state, |_, _, cx| cx.notify());
        Self {
            state,
            html: Arc::clone(html),
            scroll_identity,
            slots: super::inline_content::Slots::default(),
            _changed: changed,
        }
    }

    fn set_html(&mut self, html: &Arc<String>, cx: &mut Context<DeclarativeView>) {
        if adopt_html(&mut self.html, html) {
            self.state
                .update(cx, |state, cx| state.set_text(html.as_str(), cx));
        }
    }

    pub(super) fn rehost(
        &self,
        workspace: WeakEntity<crate::ui::workspace::Workspace>,
        window: &mut Window,
        cx: &mut Context<DeclarativeView>,
    ) {
        self.slots.rehost(workspace, window, cx);
    }

    pub(super) fn element(&self) -> AnyElement {
        let view = match &self.slots.extensions {
            Some(extensions) => {
                TextView::new_with_markdown_extensions(&self.state, extensions.clone())
            }
            None => TextView::new(&self.state),
        };
        view.selectable(true)
            .with_scroll_identity(self.scroll_identity.clone())
            .inline_code_style(StyleRefinement::default().bg(transparent_black()).px_0())
            .into_any_element()
    }
}

/// Share the newest node's buffer even when its rendered bytes did not
/// change. Reusing the same node needs neither a text scan nor a reparse.
fn adopt_html(current: &mut Arc<String>, html: &Arc<String>) -> bool {
    if Arc::ptr_eq(current, html) {
        return false;
    }
    let changed = current.as_str() != html.as_str();
    *current = Arc::clone(html);
    changed
}

pub(super) struct Content {
    pub(super) view: Option<Entity<ContentView>>,
    language: String,
    renderer: Option<&'static str>,
    fallback: Option<Entity<code_block::SourceBlock>>,
    _changed: Option<Subscription>,
    _resize: Option<Subscription>,
}

impl Content {
    pub(super) fn element(&self) -> AnyElement {
        match &self.view {
            Some(view) => view.clone().into_any_element(),
            None => self
                .fallback
                .as_ref()
                .map(|view| view.clone().into_any_element())
                .unwrap_or_else(|| div().into_any_element()),
        }
    }
}

impl DeclarativeView {
    pub(super) fn prepare_rich_text(
        &mut self,
        id: &str,
        html: &Arc<String>,
        inlines: &[crate::declarative::widget::InlineContent],
        layout_parent: Option<&crate::ui::layout_readiness::Token>,
        routes: &super::inline_content::Routes,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host = self.host(cx);
        let mut text = self.fields.rich_text.remove(id).unwrap_or_else(|| {
            RichText::new(
                html,
                self.is_embedded_content(),
                self.chat_scroll_identity(id, cx),
                cx,
            )
        });
        text.set_html(html, cx);
        text.slots.sync(
            id,
            inlines,
            routes,
            host,
            layout_parent,
            &text.state,
            window,
            cx,
        );
        self.fields.rich_text.insert(id.into(), text);
    }

    pub(super) fn prepare_content(
        &mut self,
        id: &str,
        language: &str,
        source: &str,
        layout_parent: Option<&crate::ui::layout_readiness::Token>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let document = self.is_document();
        let renderer = if document {
            content::document_renderer(language, cx)
        } else {
            content::language_renderer(language, cx)
        };
        if let Some(content) = self.fields.contents.get_mut(id)
            && content.language == language
            && content.renderer == renderer
        {
            if let Some(view) = &content.view {
                view.update(cx, |view, cx| {
                    view.set_layout_parent(layout_parent);
                    view.set_source(language, source, cx);
                });
            } else if let Some(fallback) = &content.fallback {
                fallback.update(cx, |view, cx| view.set_source(source, cx));
            }
            return;
        }
        let view = self.host(cx).zip(renderer).map(|(host, extension)| {
            ContentView::child(
                host.with_extension(extension),
                id.into(),
                language,
                source,
                document,
                window,
                cx,
            )
        });
        if let Some(view) = &view {
            view.read(cx).set_layout_parent(layout_parent);
        }
        let changed = view
            .as_ref()
            .map(|view| cx.observe(view, |_, _, cx| cx.notify()));
        let resize = view.as_ref().map(|view| {
            cx.subscribe(view, |_, _, _: &super::content::WillResize, cx| {
                cx.emit(super::view::WillResize);
            })
        });
        let fallback = view
            .is_none()
            .then(|| cx.new(|_| code_block::SourceBlock::new(language, source, document)));
        let content = Content {
            language: language.into(),
            renderer,
            view,
            fallback,
            _changed: changed,
            _resize: resize,
        };
        self.fields.contents.insert(id.into(), content);
    }
}

/// The native editor consumes no vertical wheel input when every preview row
/// fits. Keep the code unwrapped and disable its editor-only tail/overscroll.
pub(super) fn embedded_code(
    id: &str,
    text: &str,
    language: &str,
    wrap: bool,
    state: Option<&Entity<gpui_kit::component::input::EditorState>>,
    horizontal_overflow: bool,
    cx: &mut Context<DeclarativeView>,
) -> AnyElement {
    use gpui_kit::component::ActiveTheme as _;
    let rows = code_block::preview_rows(text);
    // The compact readonly editor has no vertical input insets. Its height
    // follows the preview rows, with the same mono font and leading. The
    // original source (including its final LF) remains in the editor/copy.
    // An actual horizontal overflow reserves its track below the text, so
    // the scrollbar never overlays the final source row. Short fences keep
    // precisely their text height, without a fake blank row or overscroll.
    let height = super::code_geometry::embedded_editor_height(
        rows,
        cx.theme().mono_font_size * 1.5,
        horizontal_overflow,
        super::code_geometry::horizontal_track_height(cx),
    );
    // Rope clones share the current revision; materialize only on activation.
    // The fallback similarly shares its one text allocation with the body.
    let source = state.map(|state| state.read(cx).text().clone());
    let fallback = source
        .is_none()
        .then(|| SharedString::from(text.to_owned()));
    let body = state
        .map(|state| {
            code_block::readonly_editor(state, cx)
                // Align the number column with unnumbered source text: the
                // shell and editor together leave 16 px before its digits.
                .when(code_block::line_numbers(language, wrap), |editor| {
                    editor.pl_1p5()
                })
                .h(height)
                .into_any_element()
        })
        .unwrap_or_else(|| {
            code_block::source(
                SharedString::from(format!("code-source-{id}")),
                fallback.as_ref().unwrap().clone(),
                cx,
            )
        });
    let width = match state {
        Some(state) => super::code_geometry::Width::Editor(
            state.clone(),
            code_block::line_numbers(language, wrap),
        ),
        None => super::code_geometry::Width::Source(fallback.as_ref().unwrap().clone()),
    };
    code_block::shell(
        SharedString::from(format!("code-copy-{id}")),
        language,
        move |_, _| match &source {
            Some(source) => source.to_string().into(),
            None => fallback.as_ref().unwrap().clone(),
        },
        None,
        body,
        cx,
    )
    .fit(width)
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{Arc, adopt_html};

    #[::core::prelude::v1::test]
    fn an_identical_new_html_node_releases_the_previous_buffer_without_reparse() {
        let mut html = Arc::new("<p>Текст 🦀</p>".repeat(1024));
        let old = Arc::downgrade(&html);
        let same_node = Arc::clone(&html);
        assert!(!adopt_html(&mut html, &same_node));
        drop(same_node);

        let new_node = Arc::new((*html).clone());
        assert!(!adopt_html(&mut html, &new_node));
        assert!(Arc::ptr_eq(&html, &new_node));
        assert!(old.upgrade().is_none());

        let edited = Arc::new("<p>Текст с изменением</p>".into());
        assert!(adopt_html(&mut html, &edited));
        assert!(Arc::ptr_eq(&html, &edited));
        assert!(!adopt_html(&mut html, &edited));
    }
}
