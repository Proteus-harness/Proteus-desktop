//! One anchored picker for long option lists, font previews and async catalogs.
use super::widgets::MenuOption;
use crate::ui::kit::ButtonLabel as _;
use crate::ui::picker::{Choice, Picker};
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
    pub(super) fn show_list<T: Clone + PartialEq + 'static, V: 'static>(
        &mut self,
        picker: Entity<Picker<T>>,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        picker.update(cx, |picker, _| {
            picker.set_height_limit(|window| {
                (motion::popup_inner_height(window)
                    - prefs::scaled(12.).to_pixels(window.rem_size()))
                .max(px(0.))
            })
        });
        let focus = picker.read(cx).focus(cx);
        let search = picker.read(cx).search_focus(cx);
        search.focus(window, cx);
        self.show(picker.into(), focus, search, cx);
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
                .align_end()
                .border_color(kit::settings_selector_border(cx)),
            cx,
        ))
    }
}

/// The visible choices and handler are captured together on open, just like
/// short menus. Values never need to be comparable or serialized for search.
#[derive(IntoElement, Clone)]
pub(super) struct Searchable<T: Clone + 'static> {
    pub id: ElementId,
    pub label: SharedString,
    pub options: Rc<dyn Fn(&App) -> Rc<Vec<MenuOption<T>>>>,
    pub select: Rc<dyn Fn(T, &mut Window, &mut App)>,
}

struct ChoiceControl<T: Clone + 'static> {
    menu: PickerMenu,
    selector: Searchable<T>,
}

impl<T: Clone + 'static> RenderOnce for Searchable<T> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = ElementId::Name(format!("settings-menu-{:?}", self.id).into());
        let control = window.use_keyed_state(id.clone(), cx, |_, cx| ChoiceControl {
            menu: PickerMenu::new(cx),
            selector: self.clone(),
        });
        control.update(cx, |this, cx| {
            let root = div().id(id).relative().min_w_0().max_w_full();
            let button = kit::button(self.id.clone())
                .settings_selector(cx)
                .small()
                .px_1p5()
                .faded_label(self.label.clone())
                .min_w_0()
                .max_w_full();
            this.selector = self;
            this.render_menu(root, button, 300., window, cx)
        })
    }
}

impl<T: Clone + 'static> PickerOwner for ChoiceControl<T> {
    fn menu(&mut self) -> &mut PickerMenu {
        &mut self.menu
    }
    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let options = (self.selector.options)(cx);
        if options.is_empty() {
            return;
        }
        let select = self.selector.select.clone();
        let choices = options
            .iter()
            .enumerate()
            .map(|(value, row)| Choice {
                label: row.label.clone(),
                value,
                selected: row.checked,
                group: None,
            })
            .collect();
        let picker = cx.new(|cx| {
            Picker::new(
                choices,
                "Поиск".into(),
                "Ничего не найдено".into(),
                window,
                cx,
                move |index: usize, window, cx| {
                    if owner.update(cx, |this, cx| this.close(window, cx)).is_ok() {
                        select(options[index].value.clone(), window, cx);
                    }
                },
            )
            .marked_selection()
        });
        self.menu.show_list(picker, window, cx);
    }
}
