//! Shared searchable settings selectors. Only input and content differ between
//! the asynchronous configuration catalog and the installed-font inventory.
use crate::ui::{kit, motion, prefs};
use gpui_kit::component::button::Button;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::{cell::Cell, rc::Rc};

#[derive(Clone)]
struct Panel {
    content: AnyView,
    focus: FocusHandle,
    search: FocusHandle,
}

pub(super) struct PickerMenu {
    focus: FocusHandle,
    popup: motion::Popup<Panel>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    pressed_open: bool,
}

impl PickerMenu {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            focus: cx.focus_handle(),
            popup: motion::Popup::default(),
            bounds: Rc::default(),
            pressed_open: false,
        }
    }
    pub(super) fn show<V: 'static>(
        &mut self,
        content: AnyView,
        focus: FocusHandle,
        search: FocusHandle,
        cx: &mut Context<V>,
    ) {
        self.popup.show(Panel {
            content,
            focus,
            search,
        });
        cx.notify();
    }
}

pub(super) trait PickerOwner: Sized + 'static {
    fn menu(&mut self) -> &mut PickerMenu;
    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.menu();
        let Some(popup) = state.popup.current().cloned() else {
            return;
        };
        state.popup.close();
        motion::restore_focus(&popup.focus, Some(state.focus.clone()), window, cx);
        cx.notify();
    }

    fn render_menu(
        &mut self,
        root: Stateful<Div>,
        button: Button,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let state = self.menu();
        let open = state.popup.is_open();
        let measured = state.bounds.clone();
        let root = root
            .capture_any_mouse_down(cx.listener(move |this, event: &MouseDownEvent, _, _| {
                if event.button == MouseButton::Left {
                    this.menu().pressed_open = open;
                }
            }))
            .child(
                button
                    .open(open)
                    .track_focus(&state.focus)
                    .child(motion::menu_chevron(
                        "picker-caret",
                        open,
                        cx.theme().muted_foreground,
                        motion::moves(cx),
                    ))
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        let pressed = std::mem::take(&mut this.menu().pressed_open);
                        if this.menu().popup.is_open()
                            || (pressed && !window.last_input_was_keyboard())
                        {
                            this.close(window, cx);
                        } else {
                            this.open(window, cx);
                        }
                    })),
            )
            .child(
                canvas(move |bounds, _, _| measured.set(bounds), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            );
        let Some(frame) = state.popup.frame(state.bounds.get(), window, cx) else {
            return root;
        };
        let popup = state.popup.value().unwrap().clone();
        let focus = popup.focus.clone();
        let generation = state.popup.generation();
        let trigger = state.bounds.clone();
        let owner = cx.weak_entity();
        let width = prefs::scaled(width)
            .to_pixels(window.rem_size())
            .min(motion::popup_inner_width(window));
        let body = v_flex()
            .relative()
            .id("picker-popup")
            .key_context(crate::ui::SETTINGS_CONTEXT)
            .track_focus(&focus)
            .w(width)
            .p_1p5()
            .child(popup.content)
            .when(frame.open, |body| {
                body.on_action(cx.listener(
                    |this, _: &crate::ui::FocusSettingsSearch, window, cx| {
                        if let Some(popup) = this.menu().popup.current() {
                            popup.search.focus(window, cx);
                            window.refresh();
                        }
                        cx.stop_propagation();
                    },
                ))
                .on_action(
                    cx.listener(|this, _: &crate::ui::DismissSettings, window, cx| {
                        this.close(window, cx);
                        cx.stop_propagation();
                    }),
                )
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "tab" {
                        if let Some(popup) = this.menu().popup.current() {
                            kit::cycle_focus(
                                &popup.focus,
                                !event.keystroke.modifiers.shift,
                                window,
                                cx,
                            );
                        }
                        cx.stop_propagation();
                    }
                }))
                .on_mouse_down_out(move |event, window, cx| {
                    if !trigger.get().contains(&event.position) {
                        let owner = owner.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = owner.update(cx, |this, cx| {
                                if this.menu().popup.is_current(generation) {
                                    this.close(window, cx);
                                }
                            });
                        });
                    }
                })
            });
        let body = if frame.open {
            body.focus_trap("picker-popup-trap", &focus)
                .into_any_element()
        } else {
            body.into_any_element()
        };
        root.child(motion::popup(
            body,
            "picker-popup-motion",
            frame
                .fade()
                .align_end()
                .border_color(kit::settings_selector_border(cx)),
            cx,
        ))
    }
}
