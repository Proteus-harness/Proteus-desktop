//! Retained atomic content slots in selectable HTML. Routing stays with the
//! package's language declarations; native text owns wrapping and selection.

use super::{
    content::{self, ContentView},
    view::DeclarativeView,
};
use crate::declarative::widget::InlineContent;
use crate::ui::extensions::Host;
use gpui_kit::base::text::{MarkdownExtensions, MarkdownNode};
use gpui_kit::*;
use std::{
    cell::OnceCell,
    collections::{HashMap, HashSet},
    sync::Arc,
};

struct Slot {
    language: String,
    renderer: Option<&'static str>,
    view: Option<Entity<ContentView>>,
    _changed: Option<Subscription>,
}

/// One accepted tree uses one routing order for its native inline slots.
#[derive(Default)]
pub(super) struct Routes {
    languages: OnceCell<Vec<content::LanguageBinding>>,
    context: OnceCell<serde_json::Value>,
}

#[derive(Default)]
pub(super) struct Slots {
    slots: HashMap<String, Slot>,
    pub(super) extensions: Option<Arc<MarkdownExtensions>>,
}

impl Slots {
    fn remove_missing(&mut self, specifications: &[InlineContent]) -> bool {
        let before = self.slots.len();
        // A small resident set can find every key early in a growing
        // document; only index larger, reasonably balanced passes.
        if before >= 64 && (32..=before.saturating_mul(2)).contains(&specifications.len()) {
            let retained: HashSet<&str> =
                specifications.iter().map(|slot| slot.id.as_str()).collect();
            self.slots.retain(|id, _| retained.contains(id.as_str()));
        } else {
            self.slots
                .retain(|id, _| specifications.iter().any(|slot| slot.id == *id));
        }
        before != self.slots.len()
    }

    pub(super) fn sync(
        &mut self,
        id: &str,
        specifications: &[InlineContent],
        routes: &Routes,
        host: Option<Host>,
        parent: Option<&crate::ui::layout_readiness::Token>,
        text: &Entity<gpui_kit::component::text::TextViewState>,
        window: &mut Window,
        cx: &mut Context<DeclarativeView>,
    ) {
        if specifications.is_empty() && self.slots.is_empty() {
            return;
        }
        let mut changed = self.remove_missing(specifications);
        // Only materialize the shared context if a child can consume it.
        let languages = routes.languages.get_or_init(|| content::languages(cx));
        let context = || {
            routes
                .context
                .get_or_init(|| content::inline_context(languages))
        };
        for specification in specifications {
            let renderer = languages
                .iter()
                .find(|(language, _)| *language == specification.language.as_str())
                .map(|(_, renderer)| *renderer);
            if let Some(slot) = self.slots.get(&specification.id)
                && slot.language == specification.language
                && slot.renderer == renderer
            {
                if let Some(view) = &slot.view {
                    view.update(cx, |view, cx| {
                        view.set_layout_parent(parent);
                        view.set_inline_source(
                            &specification.language,
                            &specification.source,
                            context(),
                            cx,
                        );
                    });
                }
                continue;
            }
            let view = host.as_ref().zip(renderer).and_then(|(host, renderer)| {
                ContentView::inline(
                    host.with_extension(renderer),
                    format!("{id}:{}", specification.id),
                    &specification.language,
                    &specification.source,
                    context(),
                    window,
                    cx,
                )
            });
            if let Some(view) = &view {
                view.read(cx).set_layout_parent(parent);
            }
            let text = text.clone();
            let changed_subscription = view.as_ref().map(|view| {
                cx.observe(view, move |_, _, cx| {
                    // Async SVG completion changes line height and the parent chat row.
                    text.update(cx, |_, cx| cx.notify());
                    cx.notify();
                })
            });
            self.slots.insert(
                specification.id.clone(),
                Slot {
                    language: specification.language.clone(),
                    renderer,
                    view,
                    _changed: changed_subscription,
                },
            );
            changed = true;
        }
        if changed {
            let views: HashMap<_, _> = self
                .slots
                .iter()
                .filter_map(|(id, slot)| slot.view.as_ref().map(|view| (id.clone(), view.clone())))
                .collect();
            let views = Arc::new(views);
            self.extensions = Some(Arc::new(
                MarkdownExtensions::default()
                    .html_inline("data-content", |id, fallback| {
                        Some(
                            MarkdownNode::new("content", id.to_owned())
                                .text(fallback.to_owned())
                                .markdown(fallback.to_owned()),
                        )
                    })
                    .inline_renderer("content", move |node, context, window, cx| {
                        let view = views.get(node.data::<String>()?)?;
                        view.update(cx, |view, cx| view.inline_element(context, window, cx))
                    }),
            ));
        }
    }

    pub(super) fn rehost(
        &self,
        workspace: WeakEntity<crate::ui::workspace::Workspace>,
        window: &mut Window,
        cx: &mut Context<DeclarativeView>,
    ) {
        for view in self.slots.values().filter_map(|slot| slot.view.as_ref()) {
            view.update(cx, |view, cx| view.rehost(workspace.clone(), window, cx));
        }
    }
}
