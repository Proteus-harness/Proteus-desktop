//! Rows of extension icons in the composer and top bar, and columns at
//! both ends of the rail.

use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::rc::Rc;

use super::extensions::{self, DraggedBadge, Host};
use super::motion::{BASE, Slide, glide};
use super::prefs;
use super::workspace::Workspace;
use crate::preferences::BadgePlace;

mod arrange;
pub(super) use arrange::BadgeArrangement;

/// The last reconciled placement for this window, shared by all strips
/// (including the composer, whose view can render separately).
#[derive(Default, PartialEq, Eq)]
pub(super) struct BadgeStrips([Vec<&'static str>; BadgePlace::SHOWN.len()]);

impl BadgeStrips {
    fn add(&mut self, place: BadgePlace, id: &'static str) {
        if let Some(index) = BadgePlace::SHOWN.iter().position(|&slot| slot == place) {
            self.0[index].push(id);
        }
    }

    fn ids(&self, place: BadgePlace) -> &[&'static str] {
        BadgePlace::SHOWN
            .iter()
            .position(|&slot| slot == place)
            .map_or(&[], |index| self.0[index].as_slice())
    }

    fn siblings(
        &self,
        place: BadgePlace,
        source: Option<&'static str>,
    ) -> impl Iterator<Item = &'static str> + '_ {
        self.ids(place)
            .iter()
            .copied()
            .filter(move |id| Some(*id) != source)
    }

    fn composer_changed(&self, next: &Self) -> bool {
        BadgePlace::SHOWN
            .into_iter()
            .filter(|place| place.is_composer())
            .any(|place| self.ids(place) != next.ids(place))
    }
}

impl Workspace {
    /// Builds icons that became visible and drops the hidden ones, so an
    /// icon keeps its state while it moves between the strips.
    pub(super) fn sync_badges(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let visible = if self.core_context() {
            extensions::visible_badges(cx)
        } else {
            Vec::new()
        };
        self.sync_visible_badges(visible, cx, |id, cx| {
            extensions::build_badge(
                Host::new(cx.weak_entity(), id).for_command_chat(),
                window,
                cx,
            )
        });
    }

    fn sync_visible_badges(
        &mut self,
        visible: Vec<(BadgePlace, &'static str)>,
        cx: &mut Context<Self>,
        mut build: impl FnMut(&'static str, &mut Context<Self>) -> AnyView,
    ) {
        self.badges
            .retain(|id, _| visible.iter().any(|(_, visible_id)| visible_id == id));
        let mut strips = BadgeStrips::default();
        for (place, id) in visible {
            self.badges.entry(id).or_insert_with(|| build(id, cx));
            strips.add(place, id);
        }
        if self.badge_strips.as_ref() == &strips {
            return;
        }
        let composer_changed = self.badge_strips.composer_changed(&strips);
        self.badge_strips = Rc::new(strips);
        // The composer's cached view must also notice order and placement
        // changes that leave every retained badge entity intact.
        if composer_changed && let Some(chat) = self.active_chat_view() {
            chat.update(cx, |_, cx| cx.notify());
        }
    }

    /// Row of extension icons. While an icon is dragged the row parts
    /// where it would land, and a drop puts it there.
    pub(super) fn render_badge_strip(&self, place: BadgePlace, cx: &App) -> Option<AnyElement> {
        if !self.core_context() {
            return None;
        }
        let ids = self.badge_strips.ids(place);
        let frame = arrange::frame(&self.badge_arrangement, place, ids, cx);
        // Keep an empty destination while dragging, but do not reserve a row
        // when this place has neither a widget nor an active drop target.
        if ids.is_empty() && frame.dragging.is_none() {
            return None;
        }
        let tag = slot_name(place);
        let generation = frame.generation;
        let vertical = place.is_rail();
        let composer = place.is_composer();
        // While an icon is dragged every gap among the others is there; the
        // open one eases to the icon's length and holds the icon itself, so
        // the icons around it slide apart and its old place closes up.
        let dragged = frame.dragging.and_then(|id| self.badges.get(id).cloned());
        let gap = |index: usize| {
            let open = frame.open_gap == Some(index);
            Gap {
                id: SharedString::from(format!("badge-gap-{tag}-{index}-{generation}")).into(),
                open,
                length: frame.gap_length,
                vertical,
                icon: dragged
                    .clone()
                    .filter(|_| open)
                    .map(|view| item_box(place).child(view).into_any_element()),
            }
        };
        let mut row = Vec::new();
        let mut index = 0;
        for id in ids.iter().copied() {
            let source = Some(id) == frame.dragging;
            if !source && frame.dragging.is_some() {
                row.push(gap(index).into_any_element());
            }
            // The dragged icon is drawn in its gap; its own place is empty.
            let item = if source {
                div()
            } else {
                let arrangement = self.badge_arrangement.clone();
                item_box(place)
                    .on_prepaint(move |bounds, _, _| arrange::record(&arrangement, id, bounds))
                    .child(self.badges[id].clone())
            };
            row.push(
                Slide::new(
                    SharedString::from(format!("badge-item-{id}-{generation}")),
                    !source,
                    item,
                )
                .vertical(vertical)
                .into_any_element(),
            );
            if !source {
                index += 1;
            }
        }
        if frame.dragging.is_some() {
            row.push(gap(index).into_any_element());
        }
        // Hit-test the strip that was painted. The drop itself uses the resulting badge ID.
        let hover_strips = self.badge_strips.clone();
        let source = frame.dragging;
        let hover_arrangement = self.badge_arrangement.clone();
        let dragging = frame.dragging.is_some();
        let zone = dragging.then(|| drop_zone(place, frame.hovered, cx));
        let strip = if vertical {
            v_flex().min_w_8()
        } else {
            h_flex().h_7()
        };
        let strip = strip
            .id(SharedString::from(format!("badge-strip-{tag}")))
            .relative()
            .when(!composer, |strip| strip.flex_none())
            // Each group wraps as a unit alongside the pending actions. Only
            // a group wider than its own line needs a scrollable viewport.
            .when(place == BadgePlace::ComposerEnd, |strip| strip.ml_auto())
            .when(composer, |strip| {
                strip.flex_shrink_1().min_w_0().max_w_full()
            })
            .items_center()
            // An empty row offers room for exactly one icon.
            .when(
                dragging && self.badge_strips.siblings(place, source).next().is_none(),
                |strip| {
                    if vertical {
                        strip.min_h(frame.gap_length)
                    } else {
                        strip.min_w(frame.gap_length)
                    }
                },
            )
            .children(zone);
        // Scroll only the widget items. The shared drop surface and its reach
        // extend beyond the row and must stay outside the viewport's mask.
        let strip = if composer {
            strip.child(
                h_flex()
                    .id("widget-strip-scroll")
                    .h_full()
                    .min_w_0()
                    .items_center()
                    .overflow_x_scroll()
                    // The dock can itself scroll vertically to more requests.
                    // Reserve this axis for horizontal gestures / Shift+wheel.
                    .when(!place.is_composer_controls(), |row| {
                        row.restrict_scroll_to_axis()
                    })
                    .children(row),
            )
        } else {
            strip.children(row)
        };
        Some(
            strip
                .on_drag_move::<DraggedBadge>(move |event, window, cx| {
                    arrange::hover(
                        &hover_arrangement,
                        place,
                        hover_strips.ids(place),
                        generation,
                        event.drag(cx).id,
                        event.bounds,
                        event.event.position,
                        window,
                    )
                })
                .when(dragging, |strip| {
                    strip.child(drop_catcher(
                        self.badge_arrangement.clone(),
                        place,
                        generation,
                    ))
                })
                .into_any_element(),
        )
    }
}

/// Give each background the same breathing room on both sides, including
/// at the ends of the composer scroll viewport.
fn item_box(place: BadgePlace) -> Div {
    let item = div().flex_none();
    if place.is_rail() {
        item.py(px(2.))
    } else if place.is_composer() {
        item.px(crate::ui::prefs::scaled(2.))
    } else {
        item.px(px(1.))
    }
}

/// Room among the icons where the dragged one would land. The icon keeps
/// its size, clipped around its middle, and fades in while the gap opens;
/// a gap that shuts is empty.
#[derive(IntoElement)]
struct Gap {
    id: ElementId,
    open: bool,
    length: Pixels,
    vertical: bool,
    icon: Option<AnyElement>,
}

impl RenderOnce for Gap {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let share = glide(self.id, self.open, BASE, window, cx);
        let gap = if self.vertical {
            v_flex().min_w_8().h(self.length * share)
        } else {
            h_flex().h_7().w(self.length * share)
        };
        gap.flex_none()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .opacity(share * share)
            .children(self.icon)
    }
}

/// Outline of a row that takes the dragged icon, drawn under the icons
/// while any icon is dragged; brighter on the row it would land in.
fn drop_zone(place: BadgePlace, hovered: bool, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let (fill, border) = if hovered {
        (theme.drop_target.opacity(0.35), theme.drag_border)
    } else {
        (
            theme.drop_target.opacity(0.12),
            theme.drag_border.opacity(0.45),
        )
    };
    let (x, y) = arrange::zone(place);
    div()
        .absolute()
        .top(-y)
        .bottom(-y)
        .left(-x)
        .right(-x)
        .rounded(theme.radius)
        .border_1()
        .border_color(border)
        .bg(fill)
}

/// Drop target reaching a little past the row on every side, laid over it
/// while an icon is dragged.
fn drop_catcher(
    arrangement: BadgeArrangement,
    place: BadgePlace,
    generation: u64,
) -> impl IntoElement {
    let (x, y) = arrange::reach(place);
    div()
        .absolute()
        .top(-y)
        .bottom(-y)
        .left(-x)
        .right(-x)
        .on_drop(move |dragged: &DraggedBadge, _, cx| {
            let Some(before) = arrange::drop_before(&arrangement, place, generation, dragged.id)
            else {
                return;
            };
            let known = extensions::badge_ids();
            prefs::update_visual(cx, |preferences| {
                preferences
                    .extensions
                    .move_badge(&known, dragged.id, place, before)
            });
        })
}

fn slot_name(place: BadgePlace) -> &'static str {
    match place {
        BadgePlace::ComposerStart => "composer-start",
        BadgePlace::ComposerEnd => "composer-end",
        BadgePlace::ComposerControlsStart => "composer-controls-start",
        BadgePlace::ComposerControlsEnd => "composer-controls-end",
        BadgePlace::HeaderStart => "header_start",
        BadgePlace::HeaderEnd => "header-end",
        BadgePlace::RailStart => "rail-start",
        BadgePlace::RailEnd => "rail-end",
        BadgePlace::Hidden => "hidden",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn painted_strip_keeps_its_order_and_excludes_only_its_drag_source() {
        let place = BadgePlace::ComposerControlsEnd;
        let make = |ids: &[&'static str]| {
            let mut strips = BadgeStrips::default();
            for id in ids {
                strips.add(place, id);
            }
            Rc::new(strips)
        };
        let old = make(&["a", "b", "c"]);
        let painted = old.clone();
        let current = make(&["c", "b", "a"]);
        assert_ne!(painted.ids(place), current.ids(place));
        assert!(painted.siblings(place, None).eq(["a", "b", "c"]));
        assert!(painted.siblings(place, Some("b")).eq(["a", "c"]));
        assert!(painted.siblings(place, Some("other")).eq(["a", "b", "c"]));
        assert!(make(&["a"]).siblings(place, Some("a")).next().is_none());
    }

    struct WideBadge(Rc<std::cell::Cell<Bounds<Pixels>>>);

    impl Render for WideBadge {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let bounds = self.0.clone();
            div()
                .w(px(120.))
                .h(px(24.))
                .on_prepaint(move |rect, _, _| bounds.set(rect))
        }
    }

    struct NarrowDock {
        workspace: Entity<Workspace>,
        place: BadgePlace,
        vertical: ScrollHandle,
    }

    impl Render for NarrowDock {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            h_flex()
                .id("test-activity-strip")
                .w(px(180.))
                .h(px(44.))
                .flex_wrap()
                .overflow_y_scroll()
                .restrict_scroll_to_axis()
                .track_scroll(&self.vertical)
                .children(self.workspace.read(cx).render_badge_strip(self.place, cx))
                // A pending action must wrap independently of the badges.
                .child(div().flex_none().w(px(160.)).h(px(28.)))
        }
    }

    #[::core::prelude::v1::test]
    fn narrow_composer_groups_scroll_independently_of_vertical_requests() {
        for place in [BadgePlace::ComposerStart, BadgePlace::ComposerEnd] {
            let mut app = ::gpui::TestAppContext::single();
            app.update(|cx| {
                gpui_kit::init(cx);
                crate::ui::theme::init(cx);
                prefs::init_in_memory(cx);
            });
            let cx = app.add_empty_window();
            let vertical = ScrollHandle::new();
            let last = Rc::new(std::cell::Cell::new(Bounds::default()));
            let fixture = cx.update(|window, cx| {
                let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
                workspace.update(cx, |workspace, cx| {
                    workspace.sync_visible_badges(
                        vec![(place, "a"), (place, "b"), (place, "c")],
                        cx,
                        |id, cx| {
                            let bounds = if id == "c" {
                                last.clone()
                            } else {
                                Rc::default()
                            };
                            cx.new(|_| WideBadge(bounds)).into()
                        },
                    );
                });
                cx.new(|_| NarrowDock {
                    workspace,
                    place,
                    vertical: vertical.clone(),
                })
            });
            let draw = |cx: &mut ::gpui::VisualTestContext| {
                cx.draw(point(px(0.), px(0.)), size(px(300.), px(120.)), |_, _| {
                    fixture.clone().into_any_element()
                });
            };
            draw(cx);
            let before = last.get();
            assert!(before.left() >= px(180.), "{place:?} needs an overflow");
            assert!(
                vertical.max_offset().y > px(0.),
                "pending action should wrap"
            );
            let wheel = |cx: &mut ::gpui::VisualTestContext, x, y| {
                cx.simulate_event(ScrollEvent {
                    position: point(px(40.), px(10.)),
                    delta: ScrollDelta::Lines(point(x, y)),
                    ..Default::default()
                });
                draw(cx);
            };
            wheel(cx, -40., 0.);
            let revealed = last.get();
            assert!(
                revealed.left() >= px(0.) && revealed.right() <= px(180.),
                "{place:?}: {revealed:?}"
            );
            assert_eq!(vertical.offset().y, px(0.));
            wheel(cx, 0., -2.);
            assert!(vertical.offset().y < px(0.));
            wheel(cx, 0., 2.);
            assert_eq!(
                last.get().left(),
                revealed.left(),
                "wheel must not become horizontal motion"
            );
            assert_eq!(vertical.offset().y, px(0.));
        }
    }

    struct FixtureBadge;

    impl Render for FixtureBadge {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    #[::core::prelude::v1::test]
    fn first_reconcile_makes_header_badge_available_and_moves_keep_view_identity() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::theme::init(cx);
            prefs::init_in_memory(cx);
        });
        app.add_empty_window().update(|window, cx| {
            let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
            workspace.update(cx, |workspace, cx| {
                let a = "fixture-a";
                let b = "fixture-b";
                let mut created = 0;
                let mut build = |_, cx: &mut Context<Workspace>| {
                    created += 1;
                    cx.new(|_| FixtureBadge).into()
                };
                assert!(
                    workspace
                        .render_badge_strip(BadgePlace::HeaderStart, cx)
                        .is_none()
                );

                workspace.sync_visible_badges(
                    vec![(BadgePlace::HeaderStart, a), (BadgePlace::ComposerStart, b)],
                    cx,
                    &mut build,
                );
                assert!(
                    workspace
                        .render_badge_strip(BadgePlace::HeaderStart, cx)
                        .is_some()
                );
                let before = [
                    workspace.badges[a].entity_id(),
                    workspace.badges[b].entity_id(),
                ];

                workspace.sync_visible_badges(
                    vec![
                        (BadgePlace::ComposerStart, b),
                        (BadgePlace::ComposerStart, a),
                    ],
                    cx,
                    &mut build,
                );
                let mut reordered = BadgeStrips::default();
                reordered.add(BadgePlace::ComposerStart, a);
                reordered.add(BadgePlace::ComposerStart, b);
                assert!(workspace.badge_strips.composer_changed(&reordered));
                workspace.sync_visible_badges(
                    vec![
                        (BadgePlace::ComposerStart, a),
                        (BadgePlace::ComposerStart, b),
                    ],
                    cx,
                    &mut build,
                );
                assert!(!workspace.badge_strips.composer_changed(&reordered));
                assert_eq!(
                    workspace.badge_strips.ids(BadgePlace::ComposerStart),
                    &[a, b]
                );
                assert_eq!(
                    [
                        workspace.badges[a].entity_id(),
                        workspace.badges[b].entity_id()
                    ],
                    before
                );
                assert!(
                    workspace
                        .render_badge_strip(BadgePlace::HeaderStart, cx)
                        .is_none()
                );

                let start = BadgePlace::ComposerControlsStart;
                let end = BadgePlace::ComposerControlsEnd;
                assert!(workspace.render_badge_strip(start, cx).is_none());
                assert!(workspace.render_badge_strip(end, cx).is_none());
                workspace.sync_visible_badges(vec![(start, a), (end, b)], cx, &mut build);
                assert_eq!(created, 2);
                assert!(workspace.badge_strips.composer_changed(&reordered));
                assert!(workspace.render_badge_strip(start, cx).is_some());
                assert!(workspace.render_badge_strip(end, cx).is_some());
                assert_eq!(
                    [
                        workspace.badges[a].entity_id(),
                        workspace.badges[b].entity_id(),
                    ],
                    before
                );
            });
        });
    }
}
