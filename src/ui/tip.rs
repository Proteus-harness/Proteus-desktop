// Адаптировано из Zed: crates/ui/src/components/tooltip.rs (bounded title and compact surface).
//! Hover and keyboard-focus help share one anchored overlay and dwell delay.
//! GPUI's own `.tooltip()` opens beside the pointer; this module anchors help
//! to the control. Pointer motion cannot dismiss keyboard-owned help; clicks,
//! activation and Escape hide it until focus changes or Tab advances.

use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::HashMap,
    rc::Rc,
    time::Duration,
};

use gpui_kit::base::{
    Align, ElementExt as _, Placement, TooltipOverlay, TooltipRequest, TooltipTransition,
};
use gpui_kit::component::button::Button;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::{
    AnyElement, AnyView, App, AppContext as _, Bounds, Entity, FocusHandle, Global,
    InteractiveElement, IntoElement, ParentElement as _, Pixels, Point, SharedString, Styled as _,
    WeakEntity, WeakFocusHandle, Window, WindowId, div,
};

use super::{motion, prefs};
use crate::preferences::{Hints, TitleHint};

/// A full caption wraps like Zed's tooltip title rather than widening to
/// its unconstrained single-line width.
const MAX_WIDTH: f32 = 420.;

pub(crate) fn show_delay(cx: &App) -> Duration {
    Duration::from_millis(u64::from(prefs::visual(cx).hints.show_delay_ms))
}

/// Semantic tooltip parts stay distinct through preference filtering and
/// rendering. Plain rich-document tooltips keep their own element trees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TooltipContent {
    title: Option<SharedString>,
    description: Option<SharedString>,
    context: Option<SharedString>,
    shortcut: Option<SharedString>,
}

impl TooltipContent {
    /// Resolve once, without flattening the roles. Context is a secondary
    /// description, not a keyboard shortcut. Empty tips have no builder.
    pub(super) fn filtered(
        hints: Hints,
        title: Option<(&str, bool)>,
        description: Option<&str>,
        keys: Option<&str>,
        context: Option<&str>,
    ) -> Option<Self> {
        // Compare before Clipped hides a fitting caption. With titles explicitly
        // disabled, an icon's description can still be its only explanation.
        let description = description.filter(|text| {
            hints.description
                && !text.is_empty()
                && (hints.title == TitleHint::Never || title.is_none_or(|(name, _)| name != *text))
        });
        let title = title
            .filter(|(text, clipped)| !text.is_empty() && hints.title.shows(*clipped))
            .map(|(text, _)| text);
        let shortcut = keys.filter(|text| hints.shortcut && !text.is_empty());
        let context = context.filter(|text| hints.description && !text.is_empty());
        if title.is_none() && description.is_none() && shortcut.is_none() && context.is_none() {
            return None;
        }
        Some(Self {
            title: title.map(Into::into),
            description: description.map(Into::into),
            shortcut: shortcut.map(Into::into),
            context: context.map(Into::into),
        })
    }

    fn into_builder(self) -> TooltipBuilder {
        Rc::new(move |window, cx| content_view(self.clone(), window, cx))
    }

    #[cfg(test)]
    pub(super) fn expected(
        title: Option<&str>,
        description: Option<&str>,
        shortcut: Option<&str>,
        context: Option<&str>,
    ) -> Self {
        Self {
            title: title.map(Into::into),
            description: description.map(Into::into),
            shortcut: shortcut.map(Into::into),
            context: context.map(Into::into),
        }
    }
}

pub(super) fn button_title<'a>(
    visible: Option<&'a str>,
    clipped: bool,
    accessible: Option<&'a str>,
) -> Option<(&'a str, bool)> {
    visible
        .map(|label| (label, clipped))
        // An icon-only name is absent from the visible caption, so the
        // default clipped-title policy must still make it discoverable.
        .or_else(|| accessible.map(|name| (name, true)))
}

pub(super) fn button_hints(
    button: Button,
    description: Option<SharedString>,
    keys: Option<SharedString>,
) -> Button {
    button.render_with(move |button, context, _, _| {
        let description = description.clone();
        let keys = keys.clone();
        button.tip_content_observing_focus(
            context.on_hover,
            Some(context.focus_handle),
            move |cx| {
                TooltipContent::filtered(
                    prefs::visual(cx).hints,
                    button_title(
                        context.label.as_deref(),
                        context.label_clipped.get(),
                        context.accessibility_label.as_deref(),
                    ),
                    description.as_deref(),
                    keys.as_deref(),
                    None,
                )
            },
        )
    })
}

/// Bounds of the complete control that owns a nested caption's tooltip.
/// The parent measures itself once; children may use that same stable anchor.
#[derive(Clone, Default)]
pub(crate) struct TooltipAnchor {
    bounds: Rc<Cell<Bounds<Pixels>>>,
    placement: Option<Placement>,
    control: Option<Rc<CaptionOwner>>,
}

/// A control with one caption can own the trigger as well as the position.
/// The caption supplies its resolver during render, before focus or hover.
struct CaptionOwner {
    focus: FocusHandle,
    resolve: OnceCell<CaptionResolver>,
}

type CaptionResolver = Box<dyn Fn(&App) -> Option<TooltipContent>>;

impl TooltipAnchor {
    pub(crate) fn with_placement(mut self, placement: Placement) -> Self {
        self.placement = Some(placement);
        self
    }

    pub(super) fn for_control(focus: FocusHandle) -> Self {
        Self {
            control: Some(Rc::new(CaptionOwner {
                focus,
                resolve: OnceCell::new(),
            })),
            ..Self::default()
        }
    }

    fn bounds(&self) -> Bounds<Pixels> {
        self.bounds.get()
    }
}

type HoverObserver = Rc<dyn Fn(&bool, &mut Window, &mut App)>;

type TooltipBuilder = Rc<dyn Fn(&mut Window, &mut App) -> AnyView>;

#[derive(Default)]
struct Overlay(HashMap<WindowId, WeakEntity<TooltipOverlay>>);

#[derive(Clone)]
enum Owner {
    Hover(Bounds<Pixels>),
    Focus {
        handle: WeakFocusHandle,
        bounds: Bounds<Pixels>,
    },
}

#[derive(Default)]
struct TipState {
    pressed: Option<Bounds<Pixels>>,
    owner: Option<Owner>,
    suppressed: Option<WeakFocusHandle>,
}
thread_local! {
    static STATES: RefCell<HashMap<WindowId, TipState>> = RefCell::default();
}
fn with_state<R>(window: &Window, f: impl FnOnce(&mut TipState) -> R) -> R {
    STATES.with_borrow_mut(|states| {
        f(states
            .entry(window.window_handle().window_id())
            .or_default())
    })
}
fn with_owner<R>(window: &Window, f: impl FnOnce(&Option<Owner>) -> R) -> R {
    with_state(window, |state| f(&state.owner))
}
fn replace_owner(window: &Window, owner: Option<Owner>) {
    with_state(window, |state| state.owner = owner);
}
// A press keeps the pointer owner until leave. Other input dismisses it.
// Resolve focus outside the state borrow, before any overlay callbacks.
fn suppress(window: &Window, cx: &App, pressed: Option<Bounds<Pixels>>) {
    let suppressed = window.focused(cx).map(|focus| focus.downgrade());
    with_state(window, |state| {
        state.owner = pressed.map(Owner::Hover);
        state.pressed = pressed;
        state.suppressed = suppressed;
    });
}

impl Global for Overlay {}

pub(super) fn init(cx: &mut App) {
    cx.intercept_keystrokes(|event, window, cx| {
        if super::keys::keyboard_input(true) {
            cx.refresh_windows();
        }
        dismiss(window, cx);
        if event.keystroke.key == "tab" {
            with_state(window, |state| state.suppressed = None);
        }
    })
    .detach();
}

/// Captured window input invalidates both visible and delayed requests before
/// scrolling, virtualisation or a click can remove the old hover target.
pub(super) fn dismiss(window: &mut Window, cx: &mut App) {
    suppress(window, cx, None);
    // A mutable entity lease marks a change even when hide has no work.
    // Idle tooltips should not prevent scroll-only layer reuse.
    if let Some(overlay) = overlay_for(cx, window)
        && overlay.read(cx).needs_hide()
    {
        overlay.update(cx, |overlay, cx| overlay.hide(cx));
    }
}

pub(super) fn moved(position: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let outside_hover = with_owner(window, |owner| {
        matches!(owner,
        Some(Owner::Hover(bounds)) if !bounds.contains(&position))
    });
    if outside_hover {
        dismiss(window, cx);
    }
}

fn focus_owns(window: &Window) -> bool {
    with_owner(window, |owner| match owner {
        Some(Owner::Focus { handle, .. }) => {
            window.is_window_active()
                && super::keys::keyboard()
                && handle
                    .upgrade()
                    .is_some_and(|handle| handle.is_focused(window))
        }
        _ => false,
    })
}

fn show(
    trigger: Bounds<Pixels>,
    placement: Option<Placement>,
    build: TooltipBuilder,
    window: &mut Window,
    cx: &mut App,
) {
    let delay = show_delay(cx);
    update(cx, window, move |overlay, window, cx| {
        let request = TooltipRequest::new(trigger, move |window, cx| build(window, cx))
            .with_show_delay(delay);
        let request = match placement {
            Some(side) => request.with_placement(side).with_alignment(Align::Start),
            None => request,
        };
        // Both focus and hover use the existing dwell and animation.
        overlay.hide(cx);
        overlay.request_show(request, window, cx);
    });
}

/// Text runs have native hit testing rather than a separate control per link.
/// Route their transitions through the same ownership and delay as controls.
pub(super) fn hover_description(
    hovered: bool,
    trigger: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
    description: impl FnOnce(&App) -> Option<String>,
) {
    hover(hovered, trigger, None, window, cx, |_, cx| {
        let hints = prefs::visual(cx).hints;
        if !hints.description {
            return None;
        }
        TooltipContent::filtered(hints, None, description(cx).as_deref(), None, None)
            .map(TooltipContent::into_builder)
    });
}

fn hover(
    hovered: bool,
    trigger: Bounds<Pixels>,
    placement: Option<Placement>,
    window: &mut Window,
    cx: &mut App,
    resolve: impl FnOnce(&mut Window, &mut App) -> Option<TooltipBuilder>,
) {
    // A moving pointer neither dismisses nor replaces keyboard help.
    if focus_owns(window) {
        return;
    }
    let accepted = with_state(window, |state| {
        if hovered {
            state.owner = Some(Owner::Hover(trigger));
            return state.pressed != Some(trigger);
        }
        if !matches!(state.owner, Some(Owner::Hover(bounds)) if bounds == trigger) {
            return false;
        }
        state.owner = None;
        state.pressed = None;
        true
    });
    if !accepted {
        return;
    }
    let build = hovered.then(|| resolve(window, cx)).flatten();
    match build {
        Some(build) => show(trigger, placement, build, window, cx),
        None if hovered => update(cx, window, |overlay, _, cx| overlay.hide(cx)),
        None => update(cx, window, |overlay, window, cx| {
            overlay.request_hide(window, cx)
        }),
    }
}

fn focused(
    handle: &FocusHandle,
    anchor: &TooltipAnchor,
    resolve: &dyn Fn(&mut Window, &mut App) -> Option<TooltipBuilder>,
    window: &mut Window,
    cx: &mut App,
) {
    if !window.is_window_active() || !super::keys::keyboard() || !handle.is_focused(window) {
        return;
    }
    let trigger = anchor.bounds();
    let skip = with_state(window, |state| {
        if state.suppressed.as_ref().is_some_and(|old| old == handle) {
            return true;
        }
        state.suppressed = None;
        matches!(&state.owner,
            Some(Owner::Focus { handle: old, bounds }) if old == handle && *bounds == trigger)
    });
    if skip {
        return;
    }
    let build = resolve(window, cx);
    replace_owner(
        window,
        Some(Owner::Focus {
            handle: handle.downgrade(),
            bounds: trigger,
        }),
    );
    match build {
        Some(build) => show(trigger, anchor.placement, build, window, cx),
        None => update(cx, window, |overlay, _, cx| overlay.hide(cx)),
    }
}

/// The overlay that draws the open tooltip; render it once at the window root.
pub(super) fn layer(window: &mut Window, cx: &mut App) -> Entity<TooltipOverlay> {
    let id = window.window_handle().window_id();
    if let Some(overlay) = cx
        .default_global::<Overlay>()
        .0
        .get(&id)
        .and_then(WeakEntity::upgrade)
    {
        return overlay;
    }
    let overlay = cx.new(|_| TooltipOverlay::new().render_with(present));
    cx.default_global::<Overlay>()
        .0
        .insert(id, overlay.downgrade());
    cx.observe_release(&overlay, move |_, cx| {
        cx.default_global::<Overlay>().0.remove(&id);
        STATES.with_borrow_mut(|states| states.remove(&id));
    })
    .detach();
    overlay
}

fn present(
    view: AnyView,
    transition: TooltipTransition,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let stale_focus = with_owner(window, |owner| matches!(owner, Some(Owner::Focus { .. })))
        && !focus_owns(window);
    if stale_focus {
        replace_owner(window, None);
        window.defer(cx, |window, cx| {
            // A newer focused/hovered control may have claimed the overlay
            // after this stale view was painted.
            if with_owner(window, Option::is_none) {
                update(cx, window, |overlay, _, cx| overlay.hide(cx));
            }
        });
        return div().into_any_element();
    }
    let element = div()
        .p(prefs::scaled(4.))
        .max_w(prefs::scaled(MAX_WIDTH + 8.))
        .child(view);
    motion::tooltip(element, transition, cx)
}

fn overlay_for(cx: &App, window: &Window) -> Option<Entity<TooltipOverlay>> {
    cx.try_global::<Overlay>()
        .and_then(|overlays| overlays.0.get(&window.window_handle().window_id()))
        .and_then(WeakEntity::upgrade)
}

fn update(
    cx: &mut App,
    window: &mut Window,
    f: impl FnOnce(&mut TooltipOverlay, &mut Window, &mut gpui_kit::Context<TooltipOverlay>),
) {
    if let Some(overlay) = overlay_for(cx, window) {
        overlay.update(cx, |overlay, cx| f(overlay, window, cx));
    }
}

/// Tooltips of plain elements and of gpui-kit buttons alike: every tooltip of
/// the client goes through the one overlay, so they look and behave the same.
pub(crate) trait Tip: InteractiveElement + gpui_kit::ParentElement + Sized {
    /// Measures this control for tooltips requested by a caption inside it.
    fn tip_anchor(self, mut anchor: TooltipAnchor) -> Self {
        let Some(owner) = anchor.control.take() else {
            return self.on_prepaint(move |rect, _, _| anchor.bounds.set(rect));
        };
        let bounds = anchor.bounds.clone();
        let control = self.on_prepaint(move |rect, _, _| bounds.set(rect));
        let focus = owner.focus.clone();
        control.tip_resolved_observing_focus(anchor, None, Some(focus), move |_, cx| {
            let resolve = owner.resolve.get()?;
            resolve(cx).map(TooltipContent::into_builder)
        })
    }

    /// Shows `build` beside this element while the pointer rests on it. A
    /// press of any button hides it until the pointer leaves, so it never
    /// covers the menu or drag the press starts.
    fn tip(self, build: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self {
        let anchor = TooltipAnchor::default();
        self.tip_anchor(anchor.clone()).tip_at(anchor, build)
    }

    /// A nested trigger whose tooltip belongs to a larger control. Unlike
    /// `tip`, this does not overwrite the parent's measured anchor.
    fn tip_at(
        self,
        anchor: TooltipAnchor,
        build: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
    ) -> Self {
        let build: TooltipBuilder = Rc::new(build);
        self.tip_resolved_observing(anchor, None, move |_, _| Some(build.clone()))
    }

    /// Resolve an optional tooltip on hover, then build it only after the
    /// normal dwell delay. An absent result never creates an empty overlay.
    fn tip_resolved_observing(
        self,
        anchor: TooltipAnchor,
        observer: Option<HoverObserver>,
        resolve: impl Fn(&mut Window, &mut App) -> Option<TooltipBuilder> + 'static,
    ) -> Self {
        self.tip_resolved_observing_focus(anchor, observer, None, resolve)
    }

    fn tip_resolved_observing_focus(
        mut self,
        anchor: TooltipAnchor,
        observer: Option<HoverObserver>,
        focus: Option<FocusHandle>,
        resolve: impl Fn(&mut Window, &mut App) -> Option<TooltipBuilder> + 'static,
    ) -> Self {
        let resolve = Rc::new(resolve);
        let pressed = anchor.clone();
        if let Some(focus) = focus {
            let anchor = anchor.clone();
            let resolve = resolve.clone();
            self = self.on_prepaint(move |_, window, cx| {
                focused(&focus, &anchor, resolve.as_ref(), window, cx)
            });
        }
        // Through interactivity so a disabled control can explain itself.
        self.interactivity().on_hover(move |hovered, window, cx| {
            if let Some(observer) = &observer {
                observer(hovered, window, cx);
            }
            hover(
                *hovered,
                anchor.bounds(),
                anchor.placement,
                window,
                cx,
                |window, cx| resolve(window, cx),
            );
        });
        self.capture_any_mouse_down(move |_, window, cx| {
            suppress(window, cx, Some(pressed.bounds()));
            update(cx, window, |overlay, _, cx| overlay.hide(cx));
        })
    }

    /// Resolve structured parts when the control is entered or focused;
    /// only the normal tooltip dwell builds their styled element tree.
    fn tip_content_when(self, resolve: impl Fn(&App) -> Option<TooltipContent> + 'static) -> Self {
        self.tip_content_observing_focus(None, None, resolve)
    }

    fn tip_content_observing_focus(
        self,
        observer: Option<HoverObserver>,
        focus: Option<FocusHandle>,
        resolve: impl Fn(&App) -> Option<TooltipContent> + 'static,
    ) -> Self {
        let anchor = TooltipAnchor::default();
        self.tip_anchor(anchor.clone())
            .tip_resolved_observing_focus(anchor, observer, focus, move |_, cx| {
                resolve(cx).map(TooltipContent::into_builder)
            })
    }

    fn tip_content_when_at(
        self,
        anchor: TooltipAnchor,
        resolve: impl Fn(&App) -> Option<TooltipContent> + 'static,
    ) -> Self {
        if let Some(owner) = anchor.control {
            // Only the parent listens: crossing the icon or the tab's padding
            // must not replace the caption's hint or restart its dwell delay.
            let _ = owner.resolve.set(Box::new(resolve));
            return self;
        }
        self.tip_resolved_observing(anchor, None, move |_, cx| {
            resolve(cx).map(TooltipContent::into_builder)
        })
    }

    /// A plain text tooltip.
    fn tip_text(self, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        self.tip(move |window, cx| text_view(text.clone(), window, cx))
    }

    /// Prepare expensive plain text only when the hover delay has elapsed.
    fn tip_text_with(self, text: impl Fn() -> SharedString + 'static) -> Self {
        let prepared = OnceCell::new();
        self.tip(move |window, cx| text_view(prepared.get_or_init(&text).clone(), window, cx))
    }

    /// A tooltip built from an element on every show.
    fn tip_element<E: IntoElement>(
        self,
        body: impl Fn(&mut Window, &mut App) -> E + 'static,
    ) -> Self {
        let anchor = TooltipAnchor::default();
        self.tip_anchor(anchor.clone())
            .tip_element_observing_at(anchor, None, body)
    }

    fn tip_element_observing_at<E: IntoElement>(
        self,
        anchor: TooltipAnchor,
        observer: Option<HoverObserver>,
        body: impl Fn(&mut Window, &mut App) -> E + 'static,
    ) -> Self {
        let body = Rc::new(body);
        self.tip_resolved_observing(anchor, observer, move |_, _| {
            let body = body.clone();
            Some(Rc::new(move |window, cx| {
                let body = body.clone();
                Tooltip::element(move |window, cx| {
                    div()
                        .min_w_0()
                        .max_w(prefs::scaled(MAX_WIDTH - 20.))
                        .whitespace_normal()
                        .child(body(window, cx))
                })
                .font_family(cx.theme().font_family.clone())
                .m_0()
                .max_w(prefs::scaled(MAX_WIDTH))
                .whitespace_normal()
                .build(window, cx)
            }))
        })
    }
}

impl Tip for gpui_kit::Div {}
impl Tip for gpui_kit::Stateful<gpui_kit::Div> {}
impl Tip for gpui_kit::base::Button {}

// The native component already has a default application decorator. A direct
// rich tooltip replaces that same owner rather than attaching a second hover
// listener before native render. This also preserves `.hint`/`.tip` call order.
impl Tip for Button {
    fn tip_text(self, text: impl Into<SharedString>) -> Self {
        // Plain native-control hints share the same title/description/keys
        // policy as `.hint`; rich document/tool tips keep their own content.
        button_hints(self, Some(text.into()), None)
    }

    fn tip_resolved_observing(
        self,
        anchor: TooltipAnchor,
        observer: Option<HoverObserver>,
        resolve: impl Fn(&mut Window, &mut App) -> Option<TooltipBuilder> + 'static,
    ) -> Self {
        let resolve = Rc::new(resolve);
        self.render_with(move |button, context, _, _| {
            let resolve = resolve.clone();
            let combined: Option<HoverObserver> = match (context.on_hover, observer.clone()) {
                (Some(native), Some(extra)) => Some(Rc::new(move |hovered, window, cx| {
                    native(hovered, window, cx);
                    extra(hovered, window, cx);
                })),
                (native, extra) => native.or(extra),
            };
            button.tip_resolved_observing_focus(
                anchor.clone(),
                combined,
                Some(context.focus_handle),
                move |window, cx| resolve(window, cx),
            )
        })
    }
}

/// Title has the surface foreground; explanatory parts use the same muted
/// foreground as extension descriptions. No content is split or reclassified.
fn content_view(content: TooltipContent, window: &mut Window, cx: &mut App) -> AnyView {
    Tooltip::element(move |_, cx| {
        let theme = cx.theme();
        let detail: Option<SharedString> = match (&content.description, &content.shortcut) {
            (Some(description), Some(shortcut)) => {
                Some(format!("{description} · {shortcut}").into())
            }
            (Some(description), None) => Some(description.clone()),
            (None, shortcut) => shortcut.clone(),
        };
        v_flex()
            .min_w_0()
            .max_w(prefs::scaled(MAX_WIDTH - 20.))
            .gap_1()
            .children(
                content
                    .title
                    .clone()
                    .map(|title| div().text_color(theme.popover_foreground).child(title)),
            )
            .children(
                detail.map(|detail: SharedString| {
                    div().text_color(theme.muted_foreground).child(detail)
                }),
            )
            .children(content.context.clone().map(|context| {
                div()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.muted_foreground)
                    .child(context)
            }))
    })
    .font_family(cx.theme().font_family.clone())
    .m_0()
    .max_w(prefs::scaled(MAX_WIDTH))
    .whitespace_normal()
    .build(window, cx)
}

fn text_view(text: SharedString, window: &mut Window, cx: &mut App) -> AnyView {
    Tooltip::element(move |_, _| {
        div()
            .min_w_0()
            .max_w(prefs::scaled(MAX_WIDTH - 20.))
            .whitespace_normal()
            .child(text.clone())
    })
    .font_family(cx.theme().font_family.clone())
    .m_0()
    .max_w(prefs::scaled(MAX_WIDTH))
    .whitespace_normal()
    .build(window, cx)
}

#[cfg(test)]
mod window_tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn tooltip_overlay_and_suppression_belong_to_one_window_and_release_with_it() {
        let mut cx = ::gpui::TestAppContext::single();
        let (a, overlay_a) = cx
            .add_empty_window()
            .update(|window, cx| (window.window_handle(), layer(window, cx)));
        let (b, overlay_b) = cx
            .add_empty_window()
            .update(|window, cx| (window.window_handle(), layer(window, cx)));
        assert_ne!(overlay_a.entity_id(), overlay_b.entity_id());
        cx.update_window(a, |_, window, _| {
            replace_owner(window, Some(Owner::Hover(Bounds::default())));
        })
        .unwrap();
        cx.update_window(b, |_, window, cx| dismiss(window, cx))
            .unwrap();
        cx.update_window(a, |_, window, _| {
            assert!(with_owner(window, Option::is_some))
        })
        .unwrap();
        let weak = overlay_a.downgrade();
        let id = a.window_id();
        drop(overlay_a);
        // Entity release observers run while App flushes effects. Draining the
        // test dispatcher alone does not perform that application update.
        cx.update(|_| {});
        cx.run_until_parked();
        assert!(weak.upgrade().is_none());
        assert!(!STATES.with_borrow(|states| states.contains_key(&id)));
        cx.read(|cx| assert!(!cx.global::<Overlay>().0.contains_key(&id)));
        assert!(overlay_b.downgrade().upgrade().is_some());
    }
}
