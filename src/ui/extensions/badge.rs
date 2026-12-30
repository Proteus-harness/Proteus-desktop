//! Compact extension widgets, shown under the composer or in the window bars.
//! A popup owns its details. Other widgets can show details on hover.
//! Unpinned widgets are dragged between places, and the
//! context menu only hides or pins a widget.

use std::rc::Rc;

use crate::ui::context::RightClickMenu as _;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::host::Host;
use crate::preferences::BadgePlace;
use crate::ui::kit::Pressable as _;
use crate::ui::tip::Tip as _;
use crate::ui::{drag, prefs};

pub(super) fn popup_side(place: BadgePlace) -> gpui_kit::base::Placement {
    use gpui_kit::base::Placement;
    if place.is_composer() {
        Placement::Top
    } else if place.is_rail() {
        Placement::Right
    } else {
        Placement::Bottom
    }
}

/// What a widget shows; drawn again for its drag preview.
pub(super) type Face = Rc<dyn Fn() -> AnyElement>;

/// Payload of a widget being dragged; renders as a lifted copy of the widget.
#[derive(Clone)]
pub(in crate::ui) struct DraggedBadge {
    pub id: SharedString,
    face: Face,
    place: BadgePlace,
}

impl Render for DraggedBadge {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let foreground = cx.theme().foreground;
        drag::lifted(
            badge_box(self.place)
                .text_color(foreground)
                .child((self.face)()),
            cx,
        )
    }
}

/// Tooltip lines of a widget: a title and optional details.
pub(super) struct Details {
    pub title: SharedString,
    pub lines: Vec<SharedString>,
}

impl Details {
    pub(super) fn new(title: &str, lines: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        Self {
            title: title.into(),
            lines: lines.into_iter().map(SharedString::new).collect(),
        }
    }
}

fn badge_box(place: BadgePlace) -> Div {
    div()
        .h_7()
        .px_1()
        .flex()
        .items_center()
        .justify_center()
        .gap_1()
        .text_xs()
        .when(place.is_composer(), |badge| badge.text_sm())
        .when(!place.is_composer(), |badge| badge.min_w_7())
}

pub(super) fn resting_badge(place: BadgePlace, cx: &App) -> Div {
    let theme = cx.theme();
    badge_box(place)
        .when(place.is_rail(), |badge| badge.size_8().px_0())
        .rounded(theme.radius)
        .text_color(if place.is_composer() {
            theme.foreground
        } else {
            theme.muted_foreground
        })
}

/// What a click on a widget does instead of bringing its panel forward.
pub(super) type Press = Rc<dyn Fn(&mut Window, &mut App)>;

/// Wrapper appearance resolved from the same catalog entry as the badge face.
pub(super) struct BadgeAppearance {
    pub place: BadgePlace,
    pub highlighted: bool,
    pub has_panel: bool,
}

/// A widget whose click runs `press`; a drag still moves it, since a press
/// only counts once the pointer is released without dragging.
pub(super) fn pressable_badge(
    face: Face,
    details: Option<Details>,
    host: &Host,
    appearance: BadgeAppearance,
    press: Option<Press>,
    drag_start: Option<Press>,
    cx: &App,
) -> impl IntoElement + use<> {
    let id = host.extension_key();
    let hover = cx.theme().tokens.list_hover;
    let BadgeAppearance {
        place,
        highlighted,
        has_panel,
    } = appearance;
    let pinned = prefs::visual(cx).extensions.is_pinned(id.as_ref());
    let lifted = drag::is_source(&drag_key(id.as_ref()), cx);
    let (click_host, menu_host) = (host.clone(), host.clone());
    let dragged = DraggedBadge {
        id: id.clone(),
        face: face.clone(),
        place,
    };
    let press = press.or_else(|| {
        has_panel.then(|| {
            let id = id.clone();
            Rc::new(move |window: &mut Window, cx: &mut App| {
                click_host.activate(id.as_ref(), window, cx)
            }) as Press
        })
    });
    resting_badge(place, cx)
        .id(ElementId::Name(format!("badge-{id}").into()))
        .when(highlighted, |badge| {
            badge.bg(crate::ui::shared::choice_fill(cx.theme().list_active_border))
        })
        .when_some(press, |badge, press| {
            badge
                .cursor_pointer()
                .pressable(cx)
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    press(window, cx);
                })
        })
        .when(!highlighted, |badge| {
            badge.hover(move |style| style.bg(hover))
        })
        // The title bar must not turn widget clicks into window move/zoom.
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .when(lifted, |badge| badge.opacity(drag::SOURCE_OPACITY))
        .child(face())
        .when_some(details, |badge, details| {
            badge.tip_element(move |_, cx| tooltip_body(&details, cx))
        })
        .when(!pinned, |badge| {
            badge.on_drag(dragged, move |dragged, _, window, cx| {
                if let Some(drag_start) = &drag_start {
                    drag_start(window, cx);
                }
                drag::start(drag_key(dragged.id.as_ref()), cx);
                cx.new(|_| dragged.clone())
            })
        })
        .right_click_menu(move |menu, _, cx| badge_menu(menu, &id, &menu_host, cx))
        .widget_panel(popup_side(place))
        .trigger_style(StyleRefinement::default().flex_none())
}

fn drag_key(id: &str) -> String {
    format!("badge:{id}")
}

fn tooltip_body(details: &Details, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    v_flex()
        .max_w(prefs::scaled(320.))
        .gap_0p5()
        .child(div().text_sm().font_semibold().child(details.title.clone()))
        .children(
            details
                .lines
                .iter()
                .map(|line| div().text_xs().text_color(muted).child(line.clone())),
        )
}

fn badge_menu(menu: PopupMenu, id: &SharedString, host: &Host, cx: &App) -> PopupMenu {
    let Some(entry) = super::find(id.as_ref()) else {
        return menu;
    };
    let mut menu = menu;
    if let Some(panel) = &entry.manifest.surfaces.panel {
        let host = host.clone();
        let id = id.clone();
        menu = menu
            .item(
                PopupMenuItem::new(format!("Открыть панель «{}»", panel.title))
                    .on_click(move |_, window, cx| host.activate(id.as_ref(), window, cx)),
            )
            .separator();
    }
    let extensions = &prefs::visual(cx).extensions;
    let pinned = extensions.is_pinned(id.as_ref());
    // Places change by dragging; pinning only prevents movement. It does not
    // override the producer-owned visibility of a contextual widget.
    if !pinned {
        let id = id.clone();
        menu = menu.item(
            PopupMenuItem::new("Скрыть виджет").on_click(move |_, _, cx| {
                prefs::update_visual(cx, |prefs| {
                    prefs.extensions.set_badge_place(id.as_ref(), BadgePlace::Hidden)
                })
            }),
        );
    }
    let id = id.clone();
    menu.item(
        PopupMenuItem::new("Закрепить виджет на месте")
            .checked(pinned)
            .on_click(move |_, _, cx| {
                prefs::update_visual(cx, |prefs| prefs.extensions.set_pinned(id.as_ref(), !pinned))
            }),
    )
}
