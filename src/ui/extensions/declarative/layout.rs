// Адаптировано из Zed: crates/git_ui/src/git_panel.rs (render_history_placeholder)
//! Layout containers: `fill`, which gives the remaining height to its list,
//! editor or terminal, `tabs` with a panel tab bar and the centered `empty`
//! message.

use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::view::DeclarativeView;
use crate::declarative::widget::{Node, Tab};
use crate::ui::kit::{self, ButtonLabel as _};

/// Nodes that take the rest of a `fill`; the others keep their height.
fn greedy(node: &Node) -> bool {
    matches!(
        node,
        Node::Tree { .. }
            | Node::Lanes { .. }
            | Node::List { .. }
            | Node::Empty { .. }
            | Node::Code {
                height: None,
                embedded: false,
                ..
            }
            | Node::Diff { height: None, .. }
            | Node::Terminal { .. }
            | Node::Split { .. }
            | Node::Graph { .. }
            | Node::Fill { .. }
            | Node::Tabs { .. }
    )
}

impl DeclarativeView {
    /// A column whose list, editor or terminal takes the rest of the
    /// height, so the controls above and below it stay in place.
    pub(super) fn fill(&self, children: &[Node], path: &str, cx: &mut Context<Self>) -> Div {
        let last = children.len().saturating_sub(1);
        v_flex().children(children.iter().enumerate().map(|(index, child)| {
            let path = format!("{path}.{index}");
            let element = match child {
                Node::Tabs { tabs, action } => self
                    .tabs(tabs, action.as_deref(), &path, true, cx)
                    .flex_1()
                    .min_h_0()
                    .into_any_element(),
                _ => self.node(child, &path, cx),
            };
            if greedy(child) || (self.is_document() && matches!(child, Node::Content { .. })) {
                return element;
            }
            // The fill root has no padding so lists and editors reach the
            // edges; controls around them keep the usual inset.
            let padded = matches!(
                child,
                Node::Stack { .. }
                    | Node::Text { .. }
                    | Node::Select { .. }
                    | Node::Card { .. }
                    | Node::Button { .. }
                    | Node::Menu { .. }
                    | Node::Checkbox { .. }
            );
            div()
                .flex_none()
                .min_w_0()
                .when(padded, |cell| cell.px_2().pt_2())
                .when(padded && index == last, |cell| cell.pb_2())
                .child(element)
                .into_any_element()
        }))
    }

    pub(super) fn selected_tab(&self, path: &str, count: usize) -> usize {
        self.tabs
            .get(path)
            .copied()
            .unwrap_or(0)
            .min(count.saturating_sub(1))
    }

    /// Equal tabs over the body of the selected one; inside a `fill` the
    /// body is laid out as a fill too.
    pub(super) fn tabs(
        &self,
        tabs: &[Tab],
        action: Option<&str>,
        path: &str,
        filling: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let tab_count = tabs.len();
        let selected = self.selected_tab(path, tab_count);
        let bar = h_flex()
            .flex_none()
            .w_full()
            .px_2()
            .py_1()
            .gap_1()
            .children(tabs.iter().enumerate().map(|(index, tab)| {
                let (key, action) = (path.to_string(), action.map(str::to_string));
                let active = index == selected;
                let count = tab
                    .count
                    .filter(|count| *count > 0)
                    .map(|count| div().flex_none().text_xs().child(format!("({count})")));
                kit::button(ElementId::Name(format!("decl-tab-{path}-{index}").into()))
                    .small()
                    .quiet(cx)
                    .map(|button| super::button::choice(button, active, cx))
                    .faded_label(tab.label.clone())
                    .flex_1()
                    .min_w_0()
                    .children(count)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        // Several clicks can reach buttons from the same paint. Only
                        // the current selection tells us whether this is a switch.
                        let changed = this.selected_tab(&key, tab_count) != index;
                        this.tabs.insert(key.clone(), index);
                        if changed {
                            cx.emit(super::view::WillResize);
                            // A control in the tab being hidden must not keep
                            // keyboard focus. The next render forwards this
                            // container focus to the new visible control.
                            this.focus.focus(window, cx);
                            if let Some(action) = &action {
                                this.act(action.clone(), Some(index.into()), cx);
                            }
                        }
                        cx.notify();
                    }))
            }));
        let body_path = format!("{path}.{selected}");
        let body = tabs.get(selected).map(|tab| {
            if filling {
                self.fill(&tab.children, &body_path, cx).flex_1().min_h_0()
            } else {
                v_flex()
                    .gap_1p5()
                    .children(self.children(&tab.children, &body_path, cx))
            }
        });
        v_flex()
            .when(!filling, |tabs| tabs.gap_2())
            .child(bar)
            .children(body)
    }
}

/// Zed's history placeholder: a muted line in the middle of the room left.
pub(super) fn empty(text: &str, cx: &App) -> Div {
    h_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .justify_center()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.to_owned())
}
