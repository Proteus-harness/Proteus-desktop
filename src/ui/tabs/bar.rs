//! The tab strip of a pane: its tabs, pinned ones first, and the pane
//! controls. While a tab is dragged the strip makes room for it where it
//! would land.

use std::{rc::Rc, time::Instant};

use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::arrange::{self, Frame};
use super::menu::TabMenu;
use super::tab::{BAR_HEIGHT, DraggedTab, MAX_WIDTH, TabState, min_width};
use crate::tabs::{Pane, TabLayout};
use crate::ui::motion::{BASE, Collapse, glide};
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
            .tab_strips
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
        let tabs = match &dragging {
            Some(dragging) => {
                self.render_dragged_strip(pane, layout, &frame, dragging, can_split, cx)
            }
            None => self.render_strip_tabs(pane, layout, can_split, cx),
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
                        let hovered = Rc::new(pane.clone());
                        let dropped = hovered.clone();
                        let arrangement = self.tab_arrangement.clone();
                        strip
                            .on_drag_move::<DraggedTab>(move |event, window, _| {
                                arrange::hover(
                                    &arrangement,
                                    &hovered,
                                    &origin.id,
                                    origin.state.pinned,
                                    event.bounds,
                                    event.event.position,
                                    window,
                                )
                            })
                            .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
                                this.tab_drag = false;
                                if let Some(before) = arrange::drop_before(
                                    &this.tab_arrangement,
                                    &dropped,
                                    &dragged.id,
                                ) {
                                    let before = before.as_deref();
                                    this.move_tab(&dragged.id, dropped.id, before, window, cx);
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
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let now = Instant::now();
        let mut tabs = pane
            .tabs
            .iter()
            .enumerate()
            .map(|(ix, tab)| {
                let shown = self.tab_motion.entering(tab, now).unwrap_or(1.);
                self.strip_tab(pane, ix, shown, layout, can_split, cx)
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
            let element = self.render_tab(pane.id, &leaving.id, state, menu, cx);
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
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let dragging = origin.id.as_str();
        let mut dragged = frame.open_gap.map(|_| {
            let menu = TabMenu::new(pane.id, dragging, origin.state.pinned, layout);
            self.render_tab(pane.id, dragging, origin.state, menu, cx)
                .into_any_element()
        });
        let mut gap = |index: usize| {
            let open = frame.open_gap == Some(index);
            TabGap {
                id: SharedString::from(format!(
                    "tab-gap-{}-{index}-{}",
                    pane.id.0, frame.generation
                ))
                .into(),
                open,
                width: frame.gap_width,
                tab: if open { dragged.take() } else { None },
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
            row.push(self.strip_tab(pane, ix, 1., layout, can_split, cx));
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
        cx: &Context<Self>,
    ) -> AnyElement {
        let tab = &pane.tabs[ix];
        let state = tab_state(pane, ix, layout);
        let menu = TabMenu::for_position(pane, ix, can_split);
        let element = self.render_tab(pane.id, tab, state, menu, cx);
        let id = tab.to_string();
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
    let home = layout.pane(layout.pane_of(id)?)?;
    let ix = home.tabs.iter().position(|tab| tab == id)?;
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

/// Room among the tabs where the dragged one would land. The tab keeps its
/// width, clipped from the right, and fades in while the gap opens; a gap
/// that shuts is empty.
#[derive(IntoElement)]
struct TabGap {
    id: ElementId,
    open: bool,
    width: Pixels,
    tab: Option<AnyElement>,
}

impl RenderOnce for TabGap {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let share = glide(self.id, self.open, BASE, window, cx);
        h_flex()
            .flex_none()
            .h_full()
            .w(self.width * share)
            .overflow_hidden()
            .opacity(share * share)
            .children(self.tab)
    }
}
