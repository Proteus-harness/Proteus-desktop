//! Popup presence shared by native menus, project pickers and process views.
//! Logical dismissal restores focus immediately. Only the inert drawing is
//! retained until its reversible transition reaches zero; no removal timer
//! can race a freshly reopened popup.

use std::{cell::Cell, rc::Rc, time::Instant};

use gpui_kit::base::{Align, POPUP_PRIORITY, Placement, Positioner, ResolvedPosition};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    SLOW,
    appearance::Appearance,
    ease_enter,
    reveal::{PopupOrigin, Reveal},
};

const POPUP_MARGIN: Pixels = px(12.);

/// Space available inside the two 1 px frame edges of an unattached popup.
pub(in crate::ui) fn popup_inner_height(window: &Window) -> Pixels {
    (Positioner::available_height(window, POPUP_MARGIN) - px(2.)).max(px(0.))
}

/// Horizontal space inside an unattached popup's frame and viewport margins.
pub(in crate::ui) fn popup_inner_width(window: &Window) -> Pixels {
    (window.viewport_size().width - (POPUP_MARGIN + px(1.)) * 2.).max(px(0.))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Effect {
    Reveal,
    Float,
    Fade,
    None,
}

fn effect(moves: bool, plays: bool, reduced: bool) -> Effect {
    if !plays || reduced {
        Effect::None
    } else if moves {
        Effect::Reveal
    } else {
        Effect::Fade
    }
}

#[derive(Clone)]
pub(in crate::ui) struct PopupFrame {
    pub open: bool,
    placement: Placement,
    align: Align,
    gap: Pixels,
    border_color: Option<Hsla>,
    progress: f32,
    effect: Effect,
    anchor: Bounds<Pixels>,
    position: Rc<Cell<Option<ResolvedPosition>>>,
}

impl PopupFrame {
    /// Widget and selector surfaces enter at their full size.
    pub fn floating(mut self) -> Self {
        if self.effect == Effect::Reveal {
            self.effect = Effect::Float;
        }
        self
    }

    /// Change visibility without moving the surface or clipping its content.
    pub fn fade(mut self) -> Self {
        if self.effect != Effect::None {
            self.effect = Effect::Fade;
        }
        self
    }

    /// Keep a settings list inside its content column by aligning its right
    /// edge with the trigger rather than extending outward from the left edge.
    pub fn align_end(mut self) -> Self {
        self.align = Align::End;
        self
    }

    /// Tint the existing frame without changing its layout.
    pub fn border_color(mut self, color: Hsla) -> Self {
        self.border_color = Some(color);
        self
    }

    /// Put a widget panel next to its trigger with a stationary fade.
    pub fn widget_panel(mut self, placement: Placement) -> Self {
        self.placement = placement;
        self.align = Align::Center;
        self.fade()
    }
}

fn destination(open: bool) -> f32 {
    if open { 1. } else { 0. }
}

struct Presence {
    open: bool,
    from: f32,
    at: Instant,
}

impl Default for Presence {
    fn default() -> Self {
        Self {
            open: false,
            from: 0.,
            at: Instant::now(),
        }
    }
}

impl Presence {
    fn sample(&self, now: Instant) -> f32 {
        let target = destination(self.open);
        let distance = (target - self.from).abs();
        if distance == 0. {
            return target;
        }
        let duration = SLOW.mul_f32(distance);
        let progress =
            now.saturating_duration_since(self.at).as_secs_f32() / duration.as_secs_f32();
        self.from + (target - self.from) * ease_enter(progress.min(1.))
    }

    fn target(&mut self, open: bool, now: Instant) -> bool {
        if self.open == open {
            return false;
        }
        self.from = self.sample(now);
        self.at = now;
        self.open = open;
        true
    }
}

pub(in crate::ui) struct Popup<T> {
    mounted: Option<Mounted<T>>,
    generation: u64,
}

/// Drawing state lives exactly as long as the visible or closing popup.
struct Mounted<T> {
    value: T,
    presence: Presence,
    anchor: Option<Bounds<Pixels>>,
    position: Rc<Cell<Option<ResolvedPosition>>>,
}

impl<T> Default for Popup<T> {
    fn default() -> Self {
        Self {
            mounted: None,
            generation: 0,
        }
    }
}

impl<T> Popup<T> {
    pub fn is_open(&self) -> bool {
        self.current().is_some()
    }
    pub fn value(&self) -> Option<&T> {
        self.mounted.as_ref().map(|m| &m.value)
    }
    /// Includes the inert exit, like `value`. Route input via `current` only.
    pub fn value_mut(&mut self) -> Option<&mut T> {
        self.mounted.as_mut().map(|m| &mut m.value)
    }
    pub fn current(&self) -> Option<&T> {
        self.mounted
            .as_ref()
            .filter(|m| m.presence.open)
            .map(|m| &m.value)
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn is_current(&self, generation: u64) -> bool {
        self.is_open() && self.generation == generation
    }

    pub fn show(&mut self, value: T) -> u64 {
        self.show_at(value, Instant::now())
    }
    fn show_at(&mut self, value: T, now: Instant) -> u64 {
        // A reopen reverses the current transition, but gets fresh geometry so
        // an outstanding position callback cannot move the replacement popup.
        let mut presence = self.mounted.take().map(|m| m.presence).unwrap_or_default();
        presence.target(true, now);
        self.mounted = Some(Mounted {
            value,
            presence,
            anchor: None,
            position: Rc::default(),
        });
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    pub fn close(&mut self) -> bool {
        self.close_at(Instant::now())
    }
    fn close_at(&mut self, now: Instant) -> bool {
        self.mounted
            .as_mut()
            .is_some_and(|m| m.presence.target(false, now))
    }

    pub fn close_if(&mut self, generation: u64) -> bool {
        self.is_current(generation) && self.close()
    }

    /// The owner/anchor disappeared, rather than a normal dismissal.
    pub fn clear(&mut self) {
        self.mounted = None;
        self.generation = self.generation.wrapping_add(1);
    }

    fn update_anchor(&mut self, bounds: Bounds<Pixels>) {
        if let Some(mounted) = &mut self.mounted
            && (mounted.presence.open || mounted.anchor.is_none())
        {
            mounted.anchor = Some(bounds);
        }
    }

    pub fn frame(
        &mut self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &App,
    ) -> Option<PopupFrame> {
        self.update_anchor(bounds);
        let frame = self.frame_at(
            Instant::now(),
            effect(super::moves(cx), super::plays(cx), cx.reduce_motion()),
        )?;
        // A first position pass resolves possible flipping. Schedule one more
        // frame so attached styling uses that actual side, including when
        // motion is disabled.
        if frame.progress != destination(frame.open) || frame.position.get().is_none() {
            window.request_animation_frame();
        }
        Some(frame)
    }

    fn frame_at(&mut self, now: Instant, effect: Effect) -> Option<PopupFrame> {
        let mounted = self.mounted.as_mut()?;
        if effect == Effect::None {
            mounted.presence.from = destination(mounted.presence.open);
            mounted.presence.at = now;
        }
        let progress = mounted.presence.sample(now);
        if !mounted.presence.open && progress == 0. {
            self.mounted = None;
            return None;
        }
        Some(PopupFrame {
            open: mounted.presence.open,
            placement: Placement::Bottom,
            align: Align::Start,
            gap: px(8.),
            border_color: None,
            progress,
            effect,
            anchor: mounted.anchor.unwrap_or_default(),
            position: mounted.position.clone(),
        })
    }
}

/// The same anchor, flipping, appearance and inert exit for all popup owners.
pub(in crate::ui) fn popup(
    element: impl IntoElement + 'static,
    id: impl Into<ElementId>,
    frame: PopupFrame,
    cx: &App,
) -> AnyElement {
    let id = id.into();
    let fixed = (!frame.open).then(|| frame.position.get()).flatten();
    let position = frame.position.get();
    let resolved_placement = position
        .and_then(|position| position.placement)
        .unwrap_or(frame.placement);
    let surface = crate::ui::kit::popup_surface(cx)
        .when_some(frame.border_color, |surface, color| {
            surface.border_color(color)
        })
        .relative()
        .child(element)
        .when_some(fixed, |surface, position| {
            surface
                .w(position.bounds.size.width)
                .h(position.bounds.size.height)
                .overflow_hidden()
        })
        .when(frame.open, |surface| surface.occlude())
        .when(!frame.open, |surface| {
            surface.child(
                div()
                    .absolute()
                    .inset_0()
                    .occlude()
                    .capture_any_mouse_down(|_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .capture_any_mouse_up(|_, _, cx| cx.stop_propagation())
                    .on_scroll(|_, _, cx| cx.stop_propagation()),
            )
        });
    let surface = match frame.effect {
        Effect::Reveal => Reveal::popup(
            id,
            if fixed.is_some_and(|position| position.placement == Some(Placement::Top)) {
                PopupOrigin::Bottom
            } else {
                PopupOrigin::Anchor(frame.anchor)
            },
            surface.into_any_element(),
        )
        .with_progress(frame.progress)
        .into_any_element(),
        Effect::Float => Appearance::popup(
            id,
            frame.progress,
            surface,
            frame.position.clone(),
            resolved_placement,
        )
        .into_any_element(),
        Effect::Fade => surface.opacity(frame.progress).into_any_element(),
        Effect::None => surface.into_any_element(),
    };
    let positioner = if let Some(position) = fixed {
        match position.placement.unwrap_or(frame.placement) {
            Placement::Top => Positioner::corner(Anchor::BottomLeft, position.bounds.bottom_left()),
            Placement::Bottom | Placement::Right => {
                Positioner::corner(Anchor::TopLeft, position.bounds.origin)
            }
            Placement::Left => Positioner::corner(Anchor::TopRight, position.bounds.top_right()),
        }
    } else {
        let position = frame.position.clone();
        Positioner::side(frame.anchor)
            .placement(frame.placement)
            .align(frame.align)
            .offset(frame.gap)
            .on_position(move |resolved| position.set(Some(resolved)))
    };
    deferred(positioner.margin(POPUP_MARGIN).child(surface))
        .with_priority(POPUP_PRIORITY)
        .into_any_element()
}

pub(in crate::ui) fn restore_focus(
    from: &FocusHandle,
    to: Option<FocusHandle>,
    window: &mut Window,
    cx: &mut App,
) {
    if from.contains_focused(window, cx) {
        if let Some(to) = to {
            to.focus(window, cx);
        } else {
            window.blur(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[::core::prelude::v1::test]
    fn floating_popup_keeps_the_motion_preference() {
        let now = Instant::now();
        for (effect, floating) in [
            (Effect::Reveal, Effect::Float),
            (Effect::Fade, Effect::Fade),
            (Effect::None, Effect::None),
        ] {
            let mut popup = Popup::default();
            popup.show_at((), now);
            let frame = popup.frame_at(now, effect).unwrap();
            assert_eq!(frame.effect, effect);
            assert_eq!(frame.floating().effect, floating);
        }
    }

    #[::core::prelude::v1::test]
    fn close_retains_only_until_the_reverse_transition_finishes() {
        let now = Instant::now();
        let mut popup = Popup::default();
        popup.show_at("menu", now);
        assert_eq!(popup.frame_at(now, Effect::Float).unwrap().progress, 0.);
        let middle = now + SLOW / 2;
        let progress = popup.frame_at(middle, Effect::Float).unwrap().progress;
        assert!(progress > 0. && progress < 1.);
        assert!(popup.close_at(middle));
        assert!(!popup.is_open());
        assert_eq!(popup.current(), None);
        assert_eq!(popup.value(), Some(&"menu"));
        assert_eq!(
            popup.frame_at(middle, Effect::Float).unwrap().progress,
            progress
        );
        assert!(!popup.close_at(middle + Duration::from_millis(10)));
        assert!(popup.frame_at(middle + SLOW, Effect::Float).is_none());
        assert_eq!(popup.value(), None);
    }

    #[::core::prelude::v1::test]
    fn reopening_reverses_from_the_current_frame_and_rejects_old_dismissal() {
        let now = Instant::now();
        let mut popup = Popup::default();
        let old = popup.show_at("old", now);
        popup.close_at(now + SLOW);
        let again = now + SLOW + SLOW / 2;
        let progress = popup.frame_at(again, Effect::Float).unwrap().progress;
        let new = popup.show_at("new", again);
        assert_ne!(new, old);
        assert!(!popup.close_if(old));
        assert_eq!(
            popup.frame_at(again, Effect::Float).unwrap().progress,
            progress
        );
        let complete = popup.frame_at(again + SLOW * 2, Effect::Float).unwrap();
        assert_eq!(complete.progress, 1.);
        assert!(complete.open);
        assert_eq!(popup.current(), Some(&"new"));
    }

    #[::core::prelude::v1::test]
    fn reduced_fades_and_off_snaps_without_replaying_when_motion_returns() {
        assert_eq!(effect(true, true, false), Effect::Reveal);
        assert_eq!(effect(false, true, false), Effect::Fade);
        assert_eq!(effect(false, false, true), Effect::None);
        let now = Instant::now();
        let mut popup = Popup::default();
        popup.show_at(1, now);
        assert!(
            popup
                .frame_at(now + SLOW / 2, Effect::Fade)
                .unwrap()
                .progress
                < 1.
        );
        assert_eq!(
            popup
                .frame_at(now + SLOW / 2, Effect::None)
                .unwrap()
                .progress,
            1.
        );
        assert_eq!(
            popup
                .frame_at(now + SLOW / 2, Effect::Float)
                .unwrap()
                .progress,
            1.
        );
        popup.close_at(now + SLOW);
        assert!(popup.frame_at(now + SLOW, Effect::None).is_none());
    }

    #[::core::prelude::v1::test]
    fn closing_freezes_anchor_and_resolved_side_until_a_new_open() {
        let now = Instant::now();
        let a = Bounds::new(point(px(100.), px(200.)), size(px(50.), px(24.)));
        let b = Bounds::new(point(px(40.), px(200.)), size(px(110.), px(24.)));
        let mut popup = Popup::default();
        popup.show_at(1, now);
        popup.update_anchor(a);
        let open = popup.frame_at(now + SLOW, Effect::Float).unwrap();
        let resolved = ResolvedPosition {
            bounds: a,
            placement: Some(Placement::Top),
        };
        open.position.set(Some(resolved));
        popup.close_at(now + SLOW);
        popup.update_anchor(b);
        let closing = popup.frame_at(now + SLOW, Effect::Float).unwrap();
        assert_eq!(closing.anchor, a);
        assert_eq!(closing.position.get(), Some(resolved));
        popup.show_at(2, now + SLOW);
        popup.update_anchor(b);
        let reopened = popup.frame_at(now + SLOW, Effect::Float).unwrap();
        assert_eq!(reopened.anchor, b);
        assert!(reopened.position.get().is_none());
        open.position.set(Some(resolved));
        assert!(reopened.position.get().is_none());
    }

    #[::core::prelude::v1::test]
    fn widget_panel_keeps_the_button_anchor_and_fades_at_full_size() {
        let now = Instant::now();
        let trigger = Bounds::new(point(px(160.), px(220.)), size(px(80.), px(32.)));
        let mut popup = Popup::default();
        popup.show_at((), now);
        popup.update_anchor(trigger);
        let frame = popup.frame_at(now + SLOW / 2, Effect::Reveal).unwrap();
        for placement in [Placement::Top, Placement::Bottom, Placement::Right] {
            let panel = frame.clone().widget_panel(placement);
            assert_eq!(panel.anchor, trigger);
            assert_eq!(panel.placement, placement);
            assert_eq!(panel.align, Align::Center);
            assert_eq!(panel.gap, px(8.));
            assert_eq!(panel.effect, Effect::Fade);
        }
        let panel = popup
            .frame_at(now + SLOW, Effect::None)
            .unwrap()
            .widget_panel(Placement::Top);
        assert_eq!(panel.effect, Effect::None);
    }

    #[::core::prelude::v1::test]
    fn owner_removal_or_close_before_first_paint_cannot_leave_a_ghost() {
        let now = Instant::now();
        let mut popup = Popup::default();
        popup.show_at(1, now);
        popup.close_at(now);
        assert!(popup.frame_at(now, Effect::Float).is_none());
        let old = popup.show_at(2, now);
        popup.clear();
        assert!(!popup.close_if(old));
        assert!(popup.value().is_none());
        assert!(popup.frame_at(now, Effect::Float).is_none());
    }
}
