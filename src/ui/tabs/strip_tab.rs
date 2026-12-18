// Адаптировано из Zed: crates/ui/src/components/tab.rs, crates/workspace/src/pane.rs.
//! One full-height target for a workspace or settings tab. Only the close
//! action is a separate button; the caption never paints a second surface.

use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::ui::fade::caption;
use crate::ui::kit::{self, ButtonLabel as _, Hint as _, Pressable as _};
use crate::ui::prefs;
use crate::ui::tip::{Tip as _, TooltipAnchor};

pub(in crate::ui) const BAR_HEIGHT: f32 = 38.;
const SURFACE_INSET_Y: f32 = 4.;
const SURFACE_INSET_X: f32 = 2.;
pub(super) const SURFACE_HEIGHT: f32 = BAR_HEIGHT - SURFACE_INSET_Y * 2.;
pub(super) const MAX_WIDTH: f32 = 240.;

#[derive(Clone, Copy)]
pub(super) struct TabState {
    pub active: bool,
    pub focused: bool,
    pub preview: bool,
    pub pinned: bool,
}

#[derive(IntoElement)]
pub(in crate::ui) struct StripTab {
    root: Stateful<Div>,
    id: ElementId,
    state: TabState,
    title: SharedString,
    description: Option<SharedString>,
    icon: Option<AnyElement>,
    marker: Option<AnyElement>,
    close: Option<AnyElement>,
}

impl StripTab {
    pub(super) fn new(id: impl Into<ElementId>, title: SharedString, state: TabState) -> Self {
        let id = id.into();
        Self {
            root: h_flex().id(id.clone()).aria_label(title.clone()),
            id,
            state,
            title,
            description: None,
            icon: None,
            marker: None,
            close: None,
        }
    }

    pub(in crate::ui) fn local(
        id: impl Into<ElementId>,
        title: impl Into<SharedString>,
        active: bool,
    ) -> Self {
        Self::new(
            id,
            title.into(),
            TabState {
                active,
                focused: true,
                preview: false,
                pinned: false,
            },
        )
    }

    pub(in crate::ui) fn icon(mut self, icon: impl IntoElement) -> Self {
        self.icon = Some(icon.into_any_element());
        self
    }

    pub(in crate::ui) fn marker(mut self, marker: impl IntoElement) -> Self {
        self.marker = Some(marker.into_any_element());
        self
    }

    pub(super) fn description(mut self, description: Option<SharedString>) -> Self {
        self.description = description;
        self
    }

    pub(in crate::ui) fn on_close<T: 'static>(
        mut self,
        id: impl Into<ElementId>,
        disabled: bool,
        keys: Option<&str>,
        cx: &Context<T>,
        close: impl Fn(&mut T, &mut Window, &mut Context<T>) + Clone + 'static,
    ) -> Self {
        let middle = close.clone();
        self.root = self.root.on_mouse_down(
            MouseButton::Middle,
            cx.listener(move |this, _, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                if !disabled {
                    middle(this, window, cx);
                }
            }),
        );
        self.close = Some(
            kit::button(id)
                .quiet(cx)
                .xsmall()
                .icon(IconName::Close)
                .disabled(disabled)
                .hint_keys("Закрыть", keys, cx)
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    close(this, window, cx);
                }))
                .into_any_element(),
        );
        self
    }
}

// Activation, drag and context-menu listeners belong to the same hit target.
impl InteractiveElement for StripTab {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.root.interactivity()
    }
}

impl StatefulInteractiveElement for StripTab {}

impl Styled for StripTab {
    fn style(&mut self) -> &mut StyleRefinement {
        self.root.style()
    }
}

impl RenderOnce for StripTab {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = self.state;
        let group = match &self.id {
            ElementId::Name(name) => name.clone(),
            id => SharedString::from(id.to_string()),
        };
        let focus = window
            .use_keyed_state((self.id, "tab-focus"), cx, |_, cx| {
                cx.focus_handle().tab_stop(true)
            })
            .read(cx)
            .clone();
        let show_close = state.active || (kit::keyboard() && focus.contains_focused(window, cx));
        let anchor = TooltipAnchor::for_control(focus.clone());
        let theme = cx.theme();
        let hover = theme.list_hover;
        self.root
            .group(group.clone())
            .relative()
            .track_focus(&focus)
            .pressable(cx)
            .on_mouse_down(MouseButton::Right, |_, window, _| window.prevent_default())
            .h_full()
            .flex_none()
            .max_w(prefs::scaled(if state.pinned { 140. } else { MAX_WIDTH }))
            .px_3()
            .when(self.close.is_some(), |tab| tab.pr(prefs::scaled(4.)))
            .gap_2()
            .text_sm()
            .cursor_pointer()
            .text_color(theme.tab_foreground)
            .child(
                div()
                    .absolute()
                    .top(prefs::scaled(SURFACE_INSET_Y))
                    .bottom(prefs::scaled(SURFACE_INSET_Y))
                    .left(prefs::scaled(SURFACE_INSET_X))
                    .right(prefs::scaled(SURFACE_INSET_X))
                    .rounded(theme.radius)
                    .when(state.active, |surface| surface.bg(theme.tab_active))
                    .when(!state.active, |surface| {
                        surface.group_hover(group.clone(), move |surface| surface.bg(hover))
                    }),
            )
            .children(self.icon)
            .child(
                div()
                    .min_w_0()
                    .when(state.active && state.focused, |title| title.font_medium())
                    .when(state.preview, |title| title.italic())
                    .child(
                        caption("tab-caption", self.title)
                            .description(self.description)
                            .anchor(anchor.clone()),
                    ),
            )
            .children(self.marker)
            .when_some(self.close, |tab, close| {
                tab.child(
                    div()
                        // Never activate or start dragging a background tab on close.
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .when(!show_close, |slot| {
                            slot.invisible().group_hover(group, |style| style.visible())
                        })
                        .child(close),
                )
            })
            // Prepaint the caption before resolving keyboard help on the tab.
            .tip_anchor(anchor)
    }
}
