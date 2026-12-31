//! Keep production visibility boundaries while replacing unrelated chrome.
//! The root wheel/fling, list queue, middle gesture, scrollbar and tail floor
//! are real. Tooltip and input-modality chrome remain inert.
#[path = "../../src/ui/floor.rs"]
mod floor;

#[path = "../../src/ui/layout_readiness.rs"]
mod layout_readiness;

#[path = "../../src/ui/wheel.rs"]
mod wheel;

pub(super) mod chat;

#[path = "../../vendor/proteus-ui/gpui/controls.rs"]
mod controls;

mod surfaces {
    use super::controls;

    pub(super) mod fades {
        include!("../../vendor/proteus-ui/gpui/fades.rs");
    }
}

mod extensions {
    // This fixture has static native rows and no replaceable renderer packages.
    pub fn render_generation(_: &gpui_kit::App) -> u64 {
        0
    }
}

mod prefs {
    pub fn chat_width(_: &gpui_kit::App) -> gpui_kit::Pixels {
        gpui_kit::px(820.)
    }

    pub fn scaled(value: f32) -> gpui_kit::Rems {
        gpui_kit::rems(value / 16.)
    }
}

mod tip {
    pub(super) fn dismiss(_: &mut gpui_kit::Window, _: &mut gpui_kit::App) {}
    pub(super) fn moved(
        _: gpui_kit::Point<gpui_kit::Pixels>,
        _: &mut gpui_kit::Window,
        _: &mut gpui_kit::App,
    ) {
    }
}

mod motion {
    use std::sync::atomic::{AtomicBool, Ordering};
    static PLAYS: AtomicBool = AtomicBool::new(false);

    pub(super) fn set_plays(plays: bool) {
        PLAYS.store(plays, Ordering::Relaxed);
    }

    // This probe exercises the production scroller, while unrelated motion
    // chrome remains static (as with rise_in below).
    pub fn wave_dots(
        _: &mut gpui_kit::Window,
        _: &mut gpui_kit::App,
    ) -> impl gpui_kit::IntoElement {
        gpui_kit::component::Icon::new(gpui_kit::component::IconName::Ellipsis)
    }
    pub const FAST: std::time::Duration = std::time::Duration::from_millis(120);
    pub const BASE: std::time::Duration = std::time::Duration::from_millis(180);
    pub const SLOW: std::time::Duration = std::time::Duration::from_millis(260);
    pub fn plays(_: &gpui_kit::App) -> bool {
        PLAYS.load(Ordering::Relaxed)
    }
    pub fn rise_in<E>(element: E, _: impl Into<gpui_kit::ElementId>, _: &gpui_kit::App) -> E {
        element
    }
}

mod kit {
    mod icon_button {
        include!("../../src/ui/kit/icon_button.rs");
    }
    pub(crate) use icon_button::icon_button;

    // Modality only changes focus/tooltip chrome in the real application.
    pub(super) fn keyboard_input(_: bool) -> bool {
        false
    }

    use gpui_kit::{App, ElementId, Pixels, Point, Window, component::button::Button};
    pub fn button(id: impl Into<ElementId>) -> Button {
        Button::new(id)
    }
    pub trait Hint: Sized {
        fn hint(self, _: &'static str, _: &App) -> Self {
            self
        }
    }
    impl Hint for Button {}

    // The scrolling probe leaves popup chrome inert.
    pub trait SelectionCopyMenu: Sized {
        fn selection_copy_menu(self) -> Self {
            self
        }

        fn only_on_right_click(self, _: fn(Point<Pixels>, &Window, &App) -> bool) -> Self {
            self
        }

        fn at_pointer(self) -> Self {
            self
        }
    }

    impl<E: gpui_kit::InteractiveElement> SelectionCopyMenu for E {}
}
