//! Compact icon of an installed extension: its icon or the short text the
//! process puts at the top of the badge tree.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::badge::{BadgeAppearance, Details, Press, pressable_badge, resting_badge};
use super::view::{DeclarativeView, Snapshot};
use super::{Host, SurfaceKind, installed, runtime};
use crate::declarative::presentation::Face;
use crate::declarative::widget::Tone;
use crate::preferences::BadgePlace;
use crate::ui::kit::MetricText as _;
use crate::ui::prefs;
use std::cell::Cell;

mod metric;

pub(super) struct DeclarativeBadge {
    pub(super) host: Host,
    pub(super) view: Entity<DeclarativeView>,
    pub(super) popup: crate::ui::motion::Popup<super::popup::BadgePopup>,
    pub(super) last_popup: Option<Snapshot>,
    pub(super) popup_epoch: u64,
    pub(super) hover: crate::ui::kit::hover_card::HoverPreview,
    pub(super) bounds: Rc<Cell<Bounds<Pixels>>>,
    _view: Subscription,
}

/// Both badge surfaces stay in their owner's window; unlike detachable panels
/// and documents, neither needs a type-erased view with a rehost callback.
pub(super) fn local_view(
    host: Host,
    kind: SurfaceKind,
    window: &mut Window,
    cx: &mut App,
) -> Entity<DeclarativeView> {
    let runtime = runtime(&host, window, cx).expect("catalog lists installed extensions only");
    cx.new(|cx| DeclarativeView::new(runtime, host, kind, None, window, cx))
}

pub(in crate::ui) fn build(host: Host, window: &mut Window, cx: &mut App) -> AnyView {
    let view = local_view(host.clone(), SurfaceKind::Badge, window, cx);
    cx.new(|cx| DeclarativeBadge {
        _view: cx.observe(&view, |_, _, cx| cx.notify()),
        host,
        view,
        popup: crate::ui::motion::Popup::default(),
        last_popup: None,
        popup_epoch: 0,
        hover: Default::default(),
        bounds: Rc::default(),
    })
    .into()
}

impl Render for DeclarativeBadge {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let id = self.host.extension();
        let Some(extension) = installed(id) else {
            self.close_popup(window, cx);
            self.popup.clear();
            return div().into_any_element();
        };
        let manifest = &extension.manifest;
        let icon = super::icon(manifest.icon.as_deref());
        let view = self.view.read(cx);
        let error = view.error(cx);
        let initially_hidden = manifest
            .surfaces
            .badge
            .as_ref()
            .is_some_and(|badge| badge.initially_hidden);
        if should_hide(
            initially_hidden,
            view.presentation
                .as_ref()
                .map(|presentation| presentation.hidden),
            error.is_some(),
        ) {
            self.close_popup(window, cx);
            self.popup.clear();
            return div().into_any_element();
        }
        let epoch = view.popup_closed(cx);
        if epoch != self.popup_epoch {
            self.popup_epoch = epoch;
            self.close_popup(window, cx);
        }
        let view = self.view.read(cx);
        let presentation = view.presentation.as_ref();
        let place = super::super::badge_place(&extension, cx);
        let composer_selector = presentation.is_some_and(|presentation| {
            is_composer_selector(manifest.surfaces.popup.is_some(), place, &presentation.face)
        });
        let rail = place.is_rail();
        let open = self.popup.is_open();
        let title = presentation.map_or(manifest.title.as_str(), |p| p.title.as_str());
        let previews = error.is_none()
            && manifest
                .surfaces
                .popup
                .as_ref()
                .is_some_and(|spec| spec.preview_on_hover);
        let hover = badge_hover(
            manifest.surfaces.popup.is_some(),
            open || previews,
            rail || presentation.is_none_or(|p| matches!(&p.face, Face::Icon { .. })),
            error.is_some(),
        );
        let details = match hover {
            Hover::None => None,
            Hover::Title => Some(Details::new(title, std::iter::empty::<&str>())),
            Hover::Details => {
                let mut details = if let Some(p) = presentation {
                    Details::new(title, &p.lines)
                } else {
                    Details::new(
                        title,
                        (!manifest.description.is_empty()).then_some(&manifest.description),
                    )
                };
                if let Some(error) = error {
                    details.lines.push(format!("Ошибка: {error}").into());
                }
                Some(details)
            }
        };
        let face: Rc<dyn Fn() -> AnyElement> = if let Some(presentation) = presentation {
            render_face(
                &presentation.face,
                FaceStyle {
                    id: ("badge-face", cx.entity_id()).into(),
                    icon,
                    title: title.into(),
                    place,
                    ring_number_inside: manifest
                        .surfaces
                        .badge
                        .as_ref()
                        .is_some_and(|badge| badge.ring_number_inside),
                    caret_open: (!composer_selector).then_some(open),
                },
                cx,
            )
        } else {
            match view.face(cx) {
                Some((text, color)) => Rc::new(move || {
                    h_flex()
                        .gap_1()
                        .child(Icon::new(icon).small())
                        .child(div().text_color(color).child(text.clone()))
                        .into_any_element()
                }),
                None => Rc::new(move || {
                    Icon::new(icon)
                        .with_size(icon_size(rail))
                        .into_any_element()
                }),
            }
        };
        let press = manifest.surfaces.popup.as_ref().map(|_| {
            let this = cx.entity().downgrade();
            Rc::new(move |window: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |this, cx| this.toggle_popup(window, cx));
            }) as Press
        });
        let bounds = self.bounds.clone();
        let this = cx.entity().downgrade();
        let drag_start = Rc::new(move |window: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |this, cx| {
                this.close_popup(window, cx);
                // The anchor is moving: discard its inert exit too, so no
                // detached menu can follow the badge or return after Escape.
                this.popup.clear();
                cx.notify();
            });
        }) as Press;
        let popup = manifest
            .surfaces
            .popup
            .as_ref()
            .and_then(|spec| self.render_popup(spec.width, spec.height, place, window, cx));
        div()
            .relative()
            .on_prepaint(move |rect, _, _| bounds.set(rect))
            .id("extension-badge-anchor")
            .when(previews, |badge| {
                badge
                    .on_hover(cx.listener(|this, entered: &bool, window, cx| {
                        this.hover_trigger(*entered, window, cx);
                    }))
                    .capture_any_mouse_down(cx.listener(
                        |this, event: &MouseDownEvent, window, cx| {
                            this.hover.cancel();
                            if event.button == MouseButton::Right {
                                this.close_popup(window, cx);
                            }
                        },
                    ))
            })
            .child(pressable_badge(
                face,
                details,
                &self.host,
                BadgeAppearance {
                    place,
                    highlighted: open,
                    has_panel: manifest.surfaces.panel.is_some(),
                },
                press,
                Some(drag_start),
                cx,
            ))
            .children(popup)
            .into_any_element()
    }
}

pub(super) fn preview_face(extension_id: &str, id: ElementId, face: &Face, cx: &App) -> AnyElement {
    let Some(entry) = super::super::find(extension_id) else {
        return div().into_any_element();
    };
    let Some(badge) = &entry.manifest.surfaces.badge else {
        return div().into_any_element();
    };
    if badge.narrow && !face.narrow() {
        return div().into_any_element();
    }
    let place = match super::super::badge_place(&entry, cx) {
        BadgePlace::Hidden => badge.place,
        place => place,
    };
    let has_popup = entry.manifest.surfaces.popup.is_some();
    let face = render_face(
        face,
        FaceStyle {
            id,
            icon: super::super::icon(&entry),
            title: entry.manifest.title.as_str().into(),
            place,
            ring_number_inside: badge.ring_number_inside,
            caret_open: (!is_composer_selector(has_popup, place, face)).then_some(false),
        },
        cx,
    );
    resting_badge(place, cx)
        .flex_none()
        .child(face())
        .into_any_element()
}

#[derive(Debug, PartialEq, Eq)]
enum Hover {
    None,
    Title,
    Details,
}

// Do not put a second, unformatted version of the popup over the chat.
// An unlabeled button still needs a name; runtime errors remain diagnosable.
fn badge_hover(popup: bool, open: bool, icon: bool, error: bool) -> Hover {
    if open {
        Hover::None
    } else if error || !popup {
        Hover::Details
    } else if icon {
        Hover::Title
    } else {
        Hover::None
    }
}

fn is_composer_selector(has_popup: bool, place: BadgePlace, face: &Face) -> bool {
    has_popup && place.is_composer() && matches!(face, Face::Text { caret: true, .. })
}

fn icon_size(rail: bool) -> gpui_kit::component::Size {
    if rail {
        gpui_kit::component::Size::Medium
    } else {
        gpui_kit::component::Size::Small
    }
}

struct FaceStyle {
    id: ElementId,
    icon: IconName,
    title: SharedString,
    place: BadgePlace,
    ring_number_inside: bool,
    caret_open: Option<bool>,
}

fn render_face(face: &Face, style: FaceStyle, cx: &App) -> Rc<dyn Fn() -> AnyElement> {
    let FaceStyle {
        id,
        icon,
        title,
        place,
        ring_number_inside,
        caret_open,
    } = style;
    let icon_size = icon_size(place.is_rail());
    match face {
        Face::Icon { tone, count } => {
            let tone = super::tone::icon_tone(*tone);
            let count = *count;
            Rc::new(move || {
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(prefs::scaled(22.))
                    .child(Icon::new(icon).with_size(icon_size).tone(tone))
                    .children(count.filter(|count| *count > 0).map(|count| {
                        div()
                            .absolute()
                            .right_0()
                            .bottom_0()
                            .compact_metric()
                            .child(if count > 99 {
                                "99+".to_string()
                            } else {
                                count.to_string()
                            })
                    }))
                    .into_any_element()
            })
        }
        Face::Text {
            text,
            tone,
            icon: show_icon,
            caret,
        } => {
            let show_icon = *show_icon;
            let caret_open = caret_open.filter(|_| *caret);
            // Muted labels use the tint of their strip. Status tones still
            // come from the extension, including warnings on the composer.
            let color = (!matches!(tone, Tone::Muted)).then(|| super::tone::tone_color(*tone, cx));
            let text = SharedString::from(text.as_str());
            let composer = place.is_composer();
            let chevron_color = cx.theme().muted_foreground;
            let animate_chevron = crate::ui::motion::moves(cx);
            Rc::new(move || {
                h_flex()
                    .gap_1()
                    .when_some(color, |face, color| face.text_color(color))
                    .children(show_icon.then(|| Icon::new(icon).small()))
                    .map(|face| {
                        if composer {
                            face.max_w(prefs::scaled(240.))
                                .child(crate::ui::fade::faded(text.clone()))
                        } else {
                            face.child(text.clone())
                        }
                    })
                    .children(caret_open.map(|open| {
                        crate::ui::motion::menu_chevron(
                            (id.clone(), "chevron"),
                            open,
                            chevron_color,
                            animate_chevron,
                        )
                    }))
                    .into_any_element()
            })
        }
        Face::Count { value } => {
            let text: SharedString = metric::count(*value).into();
            Rc::new(move || {
                div()
                    .when(place.is_rail(), |label| label.compact_metric())
                    .when(!place.is_rail(), |label| label.font_medium())
                    .whitespace_nowrap()
                    .child(text.clone())
                    .into_any_element()
            })
        }
        Face::Ring {
            percent,
            tone,
            display,
        } => {
            let (percent, display) = (*percent, *display);
            let text_color = if place.is_composer() && *tone == Tone::Muted {
                cx.theme().foreground
            } else {
                super::tone::tone_color(*tone, cx)
            };
            let ring_color =
                crate::ui::theme::glyph_color(super::tone::icon_tone(*tone), cx.theme());
            let layout = metric::Layout::new(display, place.is_rail(), ring_number_inside);
            Rc::new(move || layout.face(id.clone(), title.clone(), percent, ring_color, text_color))
        }
    }
}

/// Absence is hidden only by explicit manifest policy. Errors always remain
/// reachable, including a failure after the package previously hid its badge.
fn should_hide(initially_hidden: bool, presentation_hidden: Option<bool>, error: bool) -> bool {
    !error && presentation_hidden.unwrap_or(initially_hidden)
}

#[cfg(test)]
mod tests {
    use super::{Hover, badge_hover, should_hide};

    #[test]
    fn a_popup_owns_details_but_an_icon_keeps_its_name_and_errors_stay_visible() {
        assert_eq!(badge_hover(true, false, false, false), Hover::None);
        assert_eq!(badge_hover(true, false, true, false), Hover::Title);
        assert_eq!(badge_hover(true, true, true, false), Hover::None);
        assert_eq!(badge_hover(true, false, false, true), Hover::Details);
        assert_eq!(badge_hover(false, false, false, false), Hover::Details);
    }

    #[test]
    fn empty_context_badges_wait_for_content_but_errors_remain_visible() {
        assert!(!should_hide(false, None, false));
        assert!(should_hide(true, None, false));
        assert!(!should_hide(true, Some(false), false));
        assert!(should_hide(false, Some(true), false));
        assert!(!should_hide(true, None, true));
        assert!(!should_hide(true, Some(true), true));
    }
}
