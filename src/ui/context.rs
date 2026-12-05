// Адаптировано из Zed: crates/ui/src/components/context_menu.rs, crates/git_ui/src/git_ui.rs (shared menu and split-button trigger)
//! Right-click menus anchored to the element they belong to. gpui-kit's
//! `context_menu` opens at the pointer, and its popover clamps a menu into
//! the window without flipping, so near the bottom edge the menu covered
//! its own element. This one is placed like the dropdowns: below the
//! element, flipped above it when there is no room, sliding in the same way.

use super::{kit::ButtonLabel as _, motion, prefs};
use gpui_kit::base::Placement;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AvailableSpace, Bounds, Context, DismissEvent, ElementId, Entity,
    Focusable as _, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement as _, Pixels,
    Point, Refineable as _, Rems, RenderOnce, SharedString, StyleRefinement, Styled, Window, canvas,
    div, px, size,
};

#[derive(Default)]
struct MenuState {
    bounds: Bounds<Pixels>,
    /// Pointer-anchored menus keep this separate: the trigger's next layout
    /// must not replace the position captured by the right-click event.
    pointer_anchor: Option<Bounds<Pixels>>,
    popup: motion::Popup<Entity<PopupMenu>>,
    measure_height: Option<Pixels>,
    /// Whether this pointer press began while the menu was still open.
    pressed_open: bool,
}

type Build = std::rc::Rc<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;
type RightClickFilter = fn(Point<Pixels>, &Window, &App) -> bool;

/// An element with a menu that opens below it on a right click.
#[derive(IntoElement)]
pub(crate) struct ContextMenu {
    id: ElementId,
    trigger: Trigger,
    build: Build,
    style: StyleRefinement,
    right_click_filter: Option<RightClickFilter>,
    at_pointer: bool,
    settings_selector: bool,
    floating: bool,
    align_end: bool,
    widget_placement: Option<Placement>,
}

enum Trigger {
    Element(AnyElement),
    Button(Button, bool),
    Split(Button, Button, Hsla, bool),
}

/// A dropdown anchored to the entire button, sharing context-menu motion.
pub(crate) fn menu_button(
    id: impl Into<ElementId>,
    button: Button,
    caret: bool,
    build: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) -> ContextMenu {
    ContextMenu {
        id: id.into(),
        trigger: Trigger::Button(button, caret),
        build: std::rc::Rc::new(build),
        style: StyleRefinement::default(),
        right_click_filter: None,
        at_pointer: false,
        settings_selector: false,
        floating: false,
        align_end: false,
        widget_placement: None,
    }
}

/// Joined action and dropdown halves. Either the chevron or a right click
/// opens the same menu at the bounds of the entire control.
pub(crate) fn split_button(
    id: impl Into<ElementId>,
    main: Button,
    arrow: Button,
    chevron_color: Hsla,
    disabled: bool,
    build: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) -> ContextMenu {
    ContextMenu {
        id: id.into(),
        trigger: Trigger::Split(main, arrow, chevron_color, disabled),
        build: std::rc::Rc::new(build),
        style: StyleRefinement::default(),
        right_click_filter: None,
        at_pointer: false,
        settings_selector: false,
        floating: false,
        align_end: false,
        widget_placement: None,
    }
}

impl ContextMenu {
    /// Style the trigger as a settings field and align its menu to the right.
    pub(crate) fn settings_selector(mut self) -> Self {
        self.settings_selector = true;
        self.align_end = true;
        self
    }

    pub(crate) fn floating(mut self) -> Self {
        self.floating = true;
        self
    }

    pub(crate) fn widget_panel(mut self, placement: Placement) -> Self {
        self.widget_placement = Some(placement);
        self
    }

    /// Text selection menus belong beside the selected text. They still use
    /// the shared popup, sizing, focus restoration and reversible motion.
    pub(crate) fn align_end(mut self) -> Self {
        self.align_end = true;
        self
    }

    pub(crate) fn at_pointer(mut self) -> Self {
        self.at_pointer = true;
        self
    }

    pub(crate) fn only_on_right_click(mut self, filter: RightClickFilter) -> Self {
        self.right_click_filter = Some(filter);
        self
    }

    /// Styles the wrapper that takes part in the parent layout, where
    /// `w_full` or `flex_none` of the element must be repeated.
    pub(crate) fn trigger_style(mut self, style: StyleRefinement) -> Self {
        self.style.refine(&style);
        self
    }
}

impl Styled for ContextMenu {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for ContextMenu {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let settings_selector = self.settings_selector;
        let inset = menu_inset(cx);
        let state = window.use_keyed_state(self.id.clone(), cx, |_, _| MenuState::default());
        let mut root = div().id(self.id.clone()).relative();
        root.style().refine(&self.style);
        let measured = state.clone();
        let opened = state.clone();
        let pressed = state.clone();
        let build = self.build;
        let measure_build = build.clone();
        let menu_open = state.read(cx).popup.is_open();
        let disabled = matches!(&self.trigger, Trigger::Split(_, _, _, true));
        let align_end = self.align_end || matches!(&self.trigger, Trigger::Split(..));
        let at_pointer = self.at_pointer;
        let right_click_filter = self.right_click_filter;
        let (click_state, click_build) = (state.clone(), build.clone());
        let trigger = match self.trigger {
            Trigger::Element(element) => element,
            Trigger::Button(button, caret) => button
                .when(settings_selector, |button| {
                    button.settings_selector(cx).open(menu_open)
                })
                .when(caret, |b| {
                    b.child(motion::menu_chevron(
                        ElementId::Name(format!("{:?}:chevron", self.id).into()),
                        menu_open,
                        cx.theme().muted_foreground,
                        motion::moves(cx),
                    ))
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    click(&click_state, &click_build, inset, window, cx);
                })
                .into_any_element(),
            Trigger::Split(main, arrow, chevron_color, disabled) => {
                let chevron = motion::menu_chevron(
                    ElementId::Name(format!("{:?}:chevron", self.id).into()),
                    menu_open,
                    chevron_color,
                    motion::moves(cx),
                );
                h_flex()
                    .min_w_0()
                    .group("split-control")
                    .child(main.rounded_r_none().border_r_0().pr_1().shadow_none())
                    .child(
                        arrow
                            .rounded_l_none()
                            .shadow_none()
                            .min_h(prefs::scaled(26.))
                            .h(prefs::scaled(26.))
                            .w(prefs::scaled(26.))
                            .px_0()
                            .disabled(disabled)
                            .selected(menu_open)
                            .child(chevron)
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                click(&click_state, &click_build, inset, window, cx);
                            }),
                    )
                    .into_any_element()
            }
        };
        let root = root
            .capture_any_mouse_down(move |event, _, cx| {
                if event.button == MouseButton::Left {
                    // PopupMenu dismisses on mouse-down outside its surface,
                    // before the trigger receives click on mouse-up. Preserve
                    // the press state so that same click cannot reopen it.
                    pressed.update(cx, |state, _| state.pressed_open = menu_open);
                }
            })
            .child(trigger)
            .child(
                canvas(
                    move |bounds, _, cx| measured.update(cx, |state, _| state.bounds = bounds),
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                if right_click_filter.is_some_and(|filter| !filter(event.position, window, cx)) {
                    return;
                }
                cx.stop_propagation();
                if !disabled {
                    opened.update(cx, |state, _| {
                        state.pointer_anchor =
                            at_pointer.then(|| Bounds::new(event.position, size(px(0.), px(0.))));
                    });
                    open(&opened, &build, inset, window, cx);
                }
            });
        let measuring = state.update(cx, |state, _| {
            state
                .measure_height
                .take()
                .zip(state.popup.current().cloned())
        });
        if let Some((max_height, menu)) = measuring {
            // Measure during layout, through the native view so stateful
            // captions keep their entity scope. Fitting menus need no scroll
            // area (including its padding overflow).
            let natural = super::kit::popup_text(cx)
                .child(menu.clone())
                .into_any_element()
                .layout_as_root(
                    size(AvailableSpace::MaxContent, AvailableSpace::MaxContent),
                    window,
                    cx,
                );
            if natural.height > max_height {
                menu.update(cx, |menu, cx| {
                    menu.rebuild(window, cx, |menu, window, cx| {
                        measure_build(menu, window, cx).scrollable(true)
                    });
                });
            }
        }
        let shown = state.update(cx, |state, cx| {
            let frame =
                state
                    .popup
                    .frame(state.pointer_anchor.unwrap_or(state.bounds), window, cx)?;
            Some((state.popup.value()?.clone(), frame))
        });
        let Some((menu, frame)) = shown else {
            return root;
        };
        let frame = if settings_selector {
            frame
                .fade()
                .border_color(super::kit::settings_selector_border(cx))
        } else {
            frame
        };
        let frame = if let Some(placement) = self.widget_placement {
            frame
                .widget_panel(placement)
                .border_color(super::kit::settings_selector_border(cx))
        } else if self.floating {
            frame.floating()
        } else {
            frame
        };
        root.child(motion::popup(
            div().relative().p(inset).child(menu),
            ElementId::Name(format!("{:?}:popup", self.id).into()),
            if align_end { frame.align_end() } else { frame },
            cx,
        ))
    }
}

fn click(state: &Entity<MenuState>, build: &Build, inset: Rems, window: &mut Window, cx: &mut App) {
    let pressed_open = state.update(cx, |state, _| std::mem::take(&mut state.pressed_open));
    if pressed_open && !window.last_input_was_keyboard() {
        if let Some(menu) = state.read(cx).popup.current().cloned() {
            menu.update(cx, |_, cx| cx.emit(DismissEvent));
        }
        return;
    }
    open(state, build, inset, window, cx);
}

fn menu_inset(cx: &App) -> Rems {
    // The native menu already has 4 px of padding. Add only the corner clearance.
    let radius = f32::from(prefs::visual(cx).view.surface_radius);
    prefs::scaled(((radius * 0.3).ceil() - 4.).max(0.))
}

/// Builds the menu afresh, so its items reflect the moment it opens, and
/// retains only its inert drawing while dismissal animates.
fn open(state: &Entity<MenuState>, build: &Build, inset: Rems, window: &mut Window, cx: &mut App) {
    if let Some(menu) = state.read(cx).popup.current().cloned() {
        menu.update(cx, |_, cx| cx.emit(DismissEvent));
        return;
    }
    let build = build.clone();
    let previous_focus = window.focused(cx);
    let inset = inset.to_pixels(window.rem_size()) * 2.;
    let max_height = prefs::scaled(360.)
        .to_pixels(window.rem_size())
        .min((motion::popup_inner_height(window) - inset).max(px(0.)));
    let max_width = prefs::scaled(560.)
        .to_pixels(window.rem_size())
        .min((motion::popup_inner_width(window) - inset).max(px(0.)));
    let menu = PopupMenu::build(window, cx, move |menu, window, cx| {
        let menu = menu
            .appearance(false)
            .min_w(px(0.))
            .max_w(max_width)
            .max_h(max_height);
        build(menu, window, cx).scrollable(false)
    });
    let menu_focus = menu.focus_handle(cx);
    menu_focus.focus(window, cx);
    let generation = state.update(cx, |state, _| {
        state.measure_height = Some(max_height);
        state.popup.show(menu.clone())
    });
    let held = state.downgrade();
    window
        .subscribe(&menu, cx, move |_, _: &DismissEvent, window, cx| {
            let closed = held
                .update(cx, |state, _| state.popup.close_if(generation))
                .unwrap_or(false);
            if closed {
                motion::restore_focus(&menu_focus, previous_focus.clone(), window, cx);
                window.refresh();
            }
        })
        .detach();
    window.refresh();
}

pub(crate) trait RightClickMenu: InteractiveElement + IntoElement + Sized + 'static {
    /// Opens the menu `build` fills below this element on a right click.
    #[track_caller]
    fn right_click_menu(
        mut self,
        build: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> ContextMenu {
        let caller = std::panic::Location::caller();
        let id: SharedString = match self.interactivity().element_id.clone() {
            Some(id) => format!("context-menu:{id:?}").into(),
            None => format!("context-menu:{caller}").into(),
        };
        ContextMenu {
            id: ElementId::Name(id),
            trigger: Trigger::Element(self.into_any_element()),
            build: std::rc::Rc::new(build),
            style: StyleRefinement::default(),
            right_click_filter: None,
            at_pointer: false,
            settings_selector: false,
            floating: false,
            align_end: false,
            widget_placement: None,
        }
    }
}

impl<E: InteractiveElement + IntoElement + Sized + 'static> RightClickMenu for E {}
