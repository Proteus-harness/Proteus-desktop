//! Placement and focus of any process extension's badge popup.

use super::SurfaceKind;
use super::badge::{DeclarativeBadge, local_view};
use crate::preferences::BadgePlace;
use crate::ui::{motion, prefs};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

mod width;

/// State of one opening, including its inert exit. Only the saved home
/// snapshot survives on the badge for the next opening.
pub(super) struct BadgePopup {
    view: Entity<super::view::DeclarativeView>,
    width: width::Width,
    anchor_width: Pixels,
    preview: bool,
    restore: Option<FocusHandle>,
}

/// The trigger and its deferred popup have independent GPUI hitboxes. A
/// single cancellable delay bridges the gap in either direction. A click
/// cancels any outstanding timer, including one waiting to show a preview.
#[derive(Default)]
pub(super) struct HoverPreview {
    trigger: bool,
    panel: bool,
    timer: Option<Task<()>>,
}

impl HoverPreview {
    pub(super) fn cancel(&mut self) {
        self.timer = None;
    }
}

impl DeclarativeBadge {
    pub(super) fn hover_trigger(
        &mut self,
        entered: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.hover.trigger = entered;
        self.schedule_preview(window, cx);
    }

    fn schedule_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hover.cancel();
        let delay = match self.popup.current() {
            None if self.hover.trigger => crate::ui::tip::show_delay(cx),
            Some(panel) if panel.preview && !self.hover.trigger && !self.hover.panel => {
                std::time::Duration::from_millis(130)
            }
            _ => return,
        };
        self.hover.timer = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update_in(cx, |this, window, cx| {
                if this.hover.trigger
                    && !this.popup.is_open()
                    && !cx.has_active_drag()
                    && this.bounds.get().contains(&window.mouse_position())
                {
                    this.open_popup(true, window, cx);
                } else if !this.hover.trigger
                    && !this.hover.panel
                    && this.popup.current().is_some_and(|panel| panel.preview)
                {
                    this.close_popup(window, cx);
                }
            })
            .ok();
        }));
    }

    fn open_popup(&mut self, preview: bool, window: &mut Window, cx: &mut Context<Self>) {
        let anchor_width = self.bounds.get().size.width;
        let popup = local_view(self.host.clone(), SurfaceKind::Popup, window, cx);
        if let Some(frame) = self.last_popup.clone() {
            popup.update(cx, |view, cx| view.seed_popup(frame, cx));
        }
        let restore = window.focused(cx);
        if !preview {
            popup.read(cx).focus().focus(window, cx);
        }
        self.popup.show(BadgePopup {
            view: popup,
            width: width::Width::default(),
            anchor_width,
            preview,
            restore,
        });
        cx.notify();
    }

    pub(super) fn toggle_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hover.cancel();
        // Opening (including promotion of a hover preview) is an explicit
        // request for the choices. Hovering and closing must never do I/O.
        if (!self.popup.is_open() || self.popup.current().is_some_and(|p| p.preview))
            && super::installed(self.host.extension()).is_some_and(|extension| {
                extension
                    .manifest
                    .required_features
                    .iter()
                    .any(|feature| feature == "session.settings.v1")
            })
            && let Some(chat) = self.host.chat(cx)
        {
            crate::ui::chat::Chat::retry_model_catalog(&chat, cx);
        }
        if !self.popup.is_open() {
            self.open_popup(false, window, cx);
        } else if let Some(panel) = self.popup.value_mut()
            && panel.preview
        {
            // Promote the existing view. Do not replay the opening, reset the
            // scroll position or issue another read to the extension process.
            panel.preview = false;
            panel.restore = window.focused(cx);
            panel.view.read(cx).focus().focus(window, cx);
            cx.notify();
        } else {
            self.close_popup(window, cx);
        }
    }

    pub(super) fn close_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hover = HoverPreview::default();
        if self.popup.close()
            && let Some(popup) = self.popup.value_mut()
        {
            let view = popup.view.read(cx);
            self.last_popup = view.snapshot().or(self.last_popup.take());
            motion::restore_focus(&view.focus(), popup.restore.take(), window, cx);
            cx.notify();
        }
    }

    pub(super) fn render_popup(
        &mut self,
        width: f32,
        height: f32,
        place: BadgePlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let placement = super::super::badge::popup_side(place);
        // A changed badge label may resize its anchor while the popup is open.
        // Keep the opening center relative to the same left edge.
        let mut anchor = self.bounds.get();
        if place.is_composer()
            && let Some(popup) = self.popup.value()
            && popup.anchor_width > px(0.)
        {
            anchor.size.width = popup.anchor_width;
        }
        let frame = self
            .popup
            .frame(anchor, window, cx)?
            .widget_panel(placement);
        let max_width = prefs::scaled(width)
            .to_pixels(window.rem_size())
            .min(motion::popup_inner_width(window));
        let height = prefs::scaled(height)
            .to_pixels(window.rem_size())
            .min(motion::popup_inner_height(window));
        let mounted = self.popup.value_mut()?;
        let preview = mounted.preview;
        let view = mounted.view.read(cx);
        let width = mounted.width.fit(view, max_width, window, cx);
        let focus = view.focus();
        let popup = mounted.view.clone();
        let generation = self.popup.generation();
        let this = cx.entity().downgrade();
        let trigger = self.bounds.clone();
        let surface = v_flex()
            .relative()
            .id("extension-popup")
            .track_focus(&focus)
            .w(width)
            .max_h(height)
            .text_sm()
            .child(AnyView::from(popup))
            .when(frame.open && preview, |surface| {
                surface.on_hover(cx.listener(move |this, entered: &bool, window, cx| {
                    if this.popup.is_current(generation) {
                        this.hover.panel = *entered;
                        this.schedule_preview(window, cx);
                    }
                }))
            })
            .when(frame.open, |surface| {
                surface
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "tab" {
                            if let Some(popup) = this.popup.current() {
                                crate::ui::kit::cycle_focus(
                                    &popup.view.read(cx).focus(),
                                    !event.keystroke.modifiers.shift,
                                    window,
                                    cx,
                                );
                            }
                            cx.stop_propagation();
                        } else if event.keystroke.key == "escape" {
                            let action = super::installed(this.host.extension())
                                .and_then(|extension| extension.manifest.surfaces.popup.as_ref())
                                .and_then(|popup| popup.escape_action.clone());
                            if let Some(action) = action
                                && let Some(popup) = this.popup.current()
                            {
                                popup.view.update(cx, |view, cx| view.act(action, None, cx));
                            } else {
                                this.close_popup(window, cx);
                            }
                            cx.stop_propagation();
                        }
                    }))
                    .on_mouse_down_out(move |event, window, cx| {
                        if !trigger.get().contains(&event.position) {
                            let this = this.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    if this.popup.is_current(generation) {
                                        this.close_popup(window, cx);
                                    }
                                });
                            });
                        }
                    })
            });
        let surface = if frame.open && !preview {
            surface
                .focus_trap("extension-popup-trap", &focus)
                .into_any_element()
        } else {
            surface.into_any_element()
        };
        Some(motion::popup(
            surface,
            SharedString::from(format!("badge-popup-{}", cx.entity_id())),
            frame,
            cx,
        ))
    }
}
