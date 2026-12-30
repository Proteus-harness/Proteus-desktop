//! Retained atomic content slots in selectable HTML. Routing stays with the
//! package's language declarations; native text owns wrapping and selection.

use super::{
    content::{ContentView, Placement, Routes},
    view::DeclarativeView,
};
use crate::declarative::widget::InlineContent;
use crate::ui::extensions::Host;
use gpui_kit::base::text::{MarkdownExtensions, MarkdownNode};
use gpui_kit::*;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

struct Slot {
    view: Entity<ContentView>,
    _changed: Subscription,
}

#[derive(Default)]
pub(super) struct Slots {
    slots: HashMap<String, Slot>,
    pub(super) extensions: Option<Arc<MarkdownExtensions>>,
}

impl Slots {
    fn remove_missing(&mut self, specifications: &[InlineContent]) -> bool {
        let before = self.slots.len();
        if before >= 64 && specifications.len() > before.saturating_mul(2) {
            // A large replacement can miss every resident ID. Probe its
            // specifications only once and retain at most the mounted set.
            let mut retained = HashSet::new();
            for specification in specifications {
                let id = specification.id.as_str();
                if self.slots.contains_key(id) {
                    retained.insert(id);
                    if retained.len() == before {
                        return false;
                    }
                }
            }
            self.slots.retain(|id, _| retained.contains(id.as_str()));
        } else if before >= 64 && specifications.len() >= 32 {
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
        for specification in specifications {
            let renderer = routes.renderer(&specification.language, Placement::Inline, cx);
            if let Some(slot) = self.slots.get(&specification.id)
                && slot
                    .view
                    .read_observed(cx)
                    .matches_renderer(&specification.language, renderer.as_deref())
            {
                slot.view.update(cx, |view, cx| {
                    view.set_layout_parent(parent);
                    let context = routes.context(Placement::Inline, Some(view), cx);
                    view.set_child_source(
                        &specification.language,
                        &specification.source,
                        context,
                        cx,
                    );
                });
                continue;
            }
            let view = host.as_ref().zip(renderer).and_then(|(host, renderer)| {
                ContentView::child(
                    host.with_extension(renderer),
                    format!("{id}:{}", specification.id),
                    &specification.language,
                    &specification.source,
                    routes,
                    Placement::Inline,
                    window,
                    cx,
                )
            });
            let Some(view) = view else {
                // Fallback needs no retained child. On the next tree, a host or
                // renderer that was unavailable at mount time may be ready.
                changed |= self.slots.remove(&specification.id).is_some();
                continue;
            };
            view.read(cx).set_layout_parent(parent);
            let text = text.clone();
            let changed_subscription = cx.observe(&view, move |_, _, cx| {
                // Async SVG completion changes line height and the parent chat row.
                text.update(cx, |_, cx| cx.notify());
                cx.notify();
            });
            self.slots.insert(
                specification.id.clone(),
                Slot {
                    view,
                    _changed: changed_subscription,
                },
            );
            changed = true;
        }
        // Even a fallback-only document needs the HTML-to-Markdown mapper once.
        if changed || self.extensions.is_none() {
            // A retained Markdown snapshot can draw a mounted child, but must not own it.
            let views: HashMap<_, _> = self
                .slots
                .iter()
                .map(|(id, slot)| (id.clone(), slot.view.downgrade()))
                .collect();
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
                        let view = views.get(node.data::<String>()?)?.upgrade()?;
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
        for slot in self.slots.values() {
            slot.view
                .update(cx, |view, cx| view.rehost(workspace.clone(), window, cx));
        }
    }
}
