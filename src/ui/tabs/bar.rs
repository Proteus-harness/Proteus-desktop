//! The tab strip of a pane: its tabs, pinned ones first, and the pane
//! controls. While a tab is dragged the strip makes room for it where it
//! would land.

use std::{rc::Rc, time::Instant};

use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::arrange::{self, Frame};
use super::catalog::CatalogLabels;
use super::menu::TabMenu;
use super::strip_tab::{BAR_HEIGHT, MAX_WIDTH, TabState};
use super::tab::{DraggedTab, min_width};
use crate::tabs::{Pane, TabLayout};
use crate::ui::motion::Collapse;
use crate::ui::reorder::{GapLayout, InsertionGap};
use crate::ui::workspace::Workspace;
use crate::ui::{drag, prefs};

impl Workspace {
    pub(super) fn render_tab_bar(
        &self,
        pane: &Pane,
        layout: &TabLayout,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let id = pane.id;
        let strip = self
            .space_views
            .strips
            .get(&id)
            .map(|(strip, _)| strip.clone())
            .unwrap_or_default();
        let dragging = dragged_origin(layout, cx);
        let frame = arrange::frame(
            &self.tab_arrangement,
            pane,
            dragging.as_ref().map(|origin| origin.id.as_str()),
            cx,
        );
        let can_split = pane.tabs.len() > 1 && !layout.is_locked(pane.id);
        let labels = CatalogLabels::for_strip(&pane.tabs, &self.sessions);
        let tabs = match &dragging {
            Some(dragging) => {
                self.render_dragged_strip(pane, layout, &frame, dragging, can_split, &labels, cx)
            }
            None => self.render_strip_tabs(pane, layout, can_split, &labels, cx),
        };
        h_flex()
            .relative()
            .h(prefs::scaled(BAR_HEIGHT))
            .flex_none()
            .bg(theme.sidebar)
            .child(
                h_flex()
                    .id(("tab-strip", id.0 as usize))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_x_scroll()
                    .track_scroll(&strip)
                    .children(tabs)
                    // The free end of the strip takes drops too.
                    .child(div().flex_1().min_w(prefs::scaled(24.)).h_full())
                    .when_some(dragging, |strip, origin| {
                        // Share the already filtered pane tree for the two
                        // callbacks; copying this pane also copied every tab id
                        // and its visit history on each drag frame.
                        let hovered = Rc::new(layout.display_snapshot());
                        let dropped = hovered.clone();
                        let arrangement = self.tab_arrangement.clone();
                        let hover = arrange::Hover::default();
                        strip
                            .on_drag_move::<DraggedTab>(move |event, window, _| {
                                let Some(pane) = hovered.pane(id) else {
                                    return;
                                };
                                hover.update(
                                    &arrangement,
                                    pane,
                                    (&origin.id, origin.state.pinned),
                                    event.bounds,
                                    event.event.position,
                                    window,
                                )
                            })
                            .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
                                this.tab_drag = false;
                                if let Some(before) = dropped.pane(id).and_then(|pane| {
                                    arrange::drop_before(&this.tab_arrangement, pane, &dragged.id)
                                }) {
                                    let before = before.as_deref();
                                    this.move_tab(&dragged.id, id, before, window, cx);
                                }
                            }))
                    }),
            )
            .child(self.render_pane_controls(pane, layout, cx))
    }

    /// The tabs of a strip, each in a reveal that lets it grow in when it
    /// opens; closed tabs linger where they were while they shrink away.
    fn render_strip_tabs(
        &self,
        pane: &Pane,
        layout: &TabLayout,
        can_split: bool,
        labels: &CatalogLabels<'_>,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let now = Instant::now();
        let mut tabs = pane
            .tabs
            .iter()
            .enumerate()
            .map(|(ix, tab)| {
                let shown = self.tab_motion.entering(tab, now).unwrap_or(1.);
                self.strip_tab(pane, ix, shown, layout, can_split, labels, cx)
            })
            .collect::<Vec<_>>();
        for (leaving, shown) in self.tab_motion.leaving(pane.id, now) {
            let state = TabState {
                active: false,
                focused: false,
                preview: false,
                pinned: leaving.pinned,
            };
            let menu = TabMenu::new(pane.id, &leaving.id, state.pinned, layout);
            let element = self.render_tab(state, menu, labels, cx);
            let ix = leaving.index.min(tabs.len());
            let min = min_width(leaving.pinned);
            tabs.insert(
                ix,
                reveal(&leaving.id, shown, min, element.into_any_element()),
            );
        }
        tabs
    }

    /// The other tabs of a strip with a gap before, between and after them;
    /// the open gap holds the dragged tab itself, the others are shut.
    fn render_dragged_strip(
        &self,
        pane: &Pane,
        layout: &TabLayout,
        frame: &Frame,
        origin: &DraggedOrigin,
        can_split: bool,
        labels: &CatalogLabels<'_>,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let dragging = origin.id.as_str();
        let mut dragged = frame.open_gap.map(|_| {
            let menu = TabMenu::new(pane.id, dragging, origin.state.pinned, layout);
            self.render_tab(origin.state, menu, labels, cx)
                .into_any_element()
        });
        let mut gap = |index: usize| {
            let open = frame.open_gap == Some(index);
            InsertionGap {
                id: SharedString::from(format!(
                    "tab-gap-{}-{index}-{}",
                    pane.id.0, frame.generation
                ))
                .into(),
                open,
                length: frame.gap_width,
                layout: GapLayout::TabRow,
                child: if open { dragged.take() } else { None },
            }
            .into_any_element()
        };
        let mut row = Vec::new();
        let mut index = 0;
        for (ix, tab) in pane.tabs.iter().enumerate() {
            if tab == dragging {
                continue;
            }
            row.push(gap(index));
            row.push(self.strip_tab(pane, ix, 1., layout, can_split, labels, cx));
            index += 1;
        }
        row.push(gap(index));
        row
    }

    /// A tab of the strip that reports where it is drawn.
    fn strip_tab(
        &self,
        pane: &Pane,
        ix: usize,
        shown: f32,
        layout: &TabLayout,
        can_split: bool,
        labels: &CatalogLabels<'_>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let tab = &pane.tabs[ix];
        let state = tab_state(pane, ix, layout);
        let menu = TabMenu::for_position(pane, ix, can_split);
        let id = menu.id.clone();
        let element = self.render_tab(state, menu, labels, cx);
        let arrangement = self.tab_arrangement.clone();
        let measured = div()
            .w_full()
            .h_full()
            .on_prepaint(move |bounds, _, _| arrange::record(&arrangement, &id, bounds))
            .child(element);
        let min = min_width(state.pinned);
        reveal(tab, shown, min, measured.into_any_element())
    }
}

fn tab_state(pane: &Pane, ix: usize, layout: &TabLayout) -> TabState {
    let tab = pane.tabs[ix].as_str();
    TabState {
        active: pane.active.as_deref() == Some(tab),
        focused: layout.focused == pane.id,
        preview: layout.preview.as_deref() == Some(tab),
        pinned: ix < pane.pinned,
    }
}

/// Resolve the drag against this layout once for both its visual and drop target.
struct DraggedOrigin {
    id: String,
    state: TabState,
}

fn dragged_origin(layout: &TabLayout, cx: &App) -> Option<DraggedOrigin> {
    let id = drag::current(cx)?.strip_prefix("tab:")?;
    let (home, ix) = layout.tab_position(id)?;
    Some(DraggedOrigin {
        id: id.to_owned(),
        state: tab_state(home, ix, layout),
    })
}

/// A tab clipped to `shown` of its width and as transparent; the same id
/// before and after it closes keeps its measured width. A crowded strip
/// narrows its widest tabs first, down to `min`, before it scrolls.
fn reveal(id: &str, shown: f32, min: Rems, tab: AnyElement) -> AnyElement {
    let id = ElementId::Name(format!("tab-reveal-{id}").into());
    let collapse = if shown >= 1. {
        Collapse::new(id, 1., tab)
    } else {
        let faded = div().w_full().h_full().opacity(shown).child(tab);
        Collapse::new(id, shown, faded.into_any_element())
    };
    collapse
        .squeeze(min, prefs::scaled(MAX_WIDTH))
        .into_any_element()
}
