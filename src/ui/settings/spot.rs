//! Following a search hit: its page opens with the way to the row
//! unfolded, the row scrolls into view and is briefly marked.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::InputState;
use gpui_kit::component::*;
use gpui_kit::*;

use super::SettingsView;
use crate::settings::FieldPath;
use crate::settings::catalog::PageId;
use crate::settings::models::ModelTarget;
use crate::ui::motion;

/// The mark stays full for a moment, then fades.
const HOLD: Duration = Duration::from_millis(700);
const FADE: Duration = Duration::from_millis(900);
const PEAK: f32 = 0.16;
/// Frames in which the page may still move to the row while its layout
/// settles.
const SETTLE_FRAMES: u8 = 4;
/// Room kept above a row scrolled into view.
const MARGIN: f32 = 48.;

/// One internal settings destination shared by search and text links.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Destination {
    pub(super) page: PageId,
    pub(super) provider: Option<String>,
    /// Disclosures that must be open before layout and scrolling.
    pub(super) open: Vec<String>,
    pub(super) spot: Option<String>,
    mcp_row: Option<super::mcp_rows::Id>,
}

impl Destination {
    pub(super) fn new(page: PageId) -> Self {
        Self {
            page,
            provider: None,
            open: Vec::new(),
            spot: None,
            mcp_row: None,
        }
    }

    pub(super) fn open(mut self, keys: Vec<String>) -> Self {
        self.open = keys;
        self
    }

    pub(super) fn spot(mut self, key: String) -> Self {
        self.spot = Some(key);
        self
    }
}

pub(super) struct Spot {
    key: String,
    since: Instant,
    settle: Rc<Cell<u8>>,
}

pub(super) fn field(path: &FieldPath) -> String {
    format!(
        "field:{}",
        crate::settings::form_scope(&path.slot, &path.module, &path.keys)
    )
}

/// Collapsible card shared by search, links from Modules and the owning page.
pub(super) fn params(slot: &str, module: &str) -> String {
    format!("params:{slot}:{module}")
}

pub(super) fn params_json(slot: &str, module: &str) -> String {
    format!("params-json:{slot:?}:{module:?}")
}

pub(super) fn row(title: &str) -> String {
    format!("row:{title}")
}

fn model_parts(target: &ModelTarget) -> [&str; 2] {
    match target {
        ModelTarget::Root => ["model:", "root"],
        ModelTarget::Role(name) => ["model-role:", name],
    }
}

pub(super) fn model_target(target: &ModelTarget) -> String {
    model_parts(target).concat()
}

pub(super) fn model_advanced(target: &ModelTarget) -> String {
    let [prefix, name] = model_parts(target);
    ["advanced:", prefix, name].concat()
}

pub(super) fn model_row(target: &ModelTarget, field: &str) -> String {
    let [prefix, name] = model_parts(target);
    ["model-setting:", field, ":", prefix, name].concat()
}

pub(super) fn module(slot: &str, id: &str) -> String {
    format!("module:{slot}:{id}")
}

pub(super) fn export(slot: &str, id: &str) -> String {
    format!("export:{slot}:{id}")
}

pub(super) fn tool(name: &str) -> String {
    format!("tool:{name}")
}

pub(super) fn hook(id: &str) -> String {
    format!("hook:{id}")
}

pub(super) fn component(id: &str) -> String {
    format!("component:{id}")
}

pub(super) fn skill(id: &str) -> String {
    format!("skill:{id}")
}

/// The package row keeps a namespace distinct from editable profile rows.
pub(super) fn package_mcp(server: &str) -> String {
    format!("mcp:{server}")
}

impl Destination {
    pub(super) fn package_mcp(server: &str) -> Self {
        let key = package_mcp(server);
        Self::new(PageId::Mcp).open(vec![key.clone()]).spot(key)
    }

    pub(super) fn profile_mcp(row: super::mcp_rows::Id) -> Self {
        let key = row.key();
        let mut target = Self::new(PageId::Mcp).open(vec![key.clone()]).spot(key);
        target.mcp_row = Some(row);
        target
    }
}

pub(super) fn package(path: &std::path::Path) -> String {
    format!("package:{}", path.display())
}

/// Strength of the mark `elapsed` after the jump; without animations it
/// stays full and then disappears.
fn strength(elapsed: Duration, animate: bool) -> f32 {
    if elapsed < HOLD {
        return PEAK;
    }
    if elapsed >= HOLD + FADE {
        return 0.;
    }
    if !animate {
        return PEAK;
    }
    let t = (elapsed - HOLD).as_secs_f32() / FADE.as_secs_f32();
    PEAK * (1. - motion::ease_exit(t))
}

impl SettingsView {
    pub(super) fn go_to(&mut self, hit: &Destination, window: &mut Window, cx: &mut Context<Self>) {
        if hit
            .mcp_row
            .is_some_and(|row| self.mcp_rows.index(row).is_none())
        {
            return;
        }
        // Unfolded without animation, so the row has its place at once.
        self.open.extend(hit.open.iter().cloned());
        if hit.page == PageId::Modules
            && let (Some(snapshot), Some(key)) = (self.snapshot(), hit.spot.as_deref())
            && let Some(parent) = super::modules::disclosure_for_spot(snapshot, key)
        {
            self.open.insert(parent);
        }
        if hit.page == PageId::Tools && !self.tool_query.is_empty() {
            self.tool_query.clear();
            self.tool_search.update(cx, |state: &mut InputState, cx| {
                state.set_value("", window, cx)
            });
        }
        if let Some(id) = &hit.provider {
            self.select_provider(id);
        }
        self.select_page(hit.page.clone(), window, cx);
        self.spot = hit.spot.clone().map(|key| Spot {
            key,
            since: Instant::now(),
            settle: Rc::new(Cell::new(SETTLE_FRAMES)),
        });
    }

    /// The scroll position of the shown page.
    pub(super) fn page_scroll(&self) -> ScrollHandle {
        self.scrolls.get(&self.page).cloned().unwrap_or_default()
    }

    /// `element`, marked and kept in view while it is the found row.
    pub(super) fn spotted(&self, key: &str, element: impl IntoElement, cx: &App) -> AnyElement {
        let Some(spot) = self.spot.as_ref().filter(|spot| spot.key == key) else {
            return element.into_any_element();
        };
        let elapsed = spot.since.elapsed();
        let strength = strength(elapsed, motion::plays(cx));
        let running = elapsed < HOLD + FADE;
        let (scroll, settle) = (self.page_scroll(), spot.settle.clone());
        let follow = canvas(
            move |bounds, window, _| {
                bring_into_view(&scroll, bounds, &settle);
                if running || settle.get() > 0 {
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();
        let theme = cx.theme();
        v_flex()
            .relative()
            .child(element)
            .child(follow)
            .children((strength > 0.).then(|| {
                div()
                    .absolute()
                    .inset_0()
                    .rounded(theme.radius)
                    .bg(theme.primary.opacity(strength))
            }))
            .into_any_element()
    }
}

/// Moves the page so `target` is inside it with some room above, for the
/// few frames the layout may still change after the jump.
fn bring_into_view(scroll: &ScrollHandle, target: Bounds<Pixels>, settle: &Cell<u8>) {
    let left = settle.get();
    if left == 0 {
        return;
    }
    settle.set(left - 1);
    let view = scroll.bounds();
    if view.size.height <= px(0.) {
        return;
    }
    let margin = px(MARGIN).min(view.size.height / 4.);
    let shift = if target.top() < view.top() + margin {
        view.top() + margin - target.top()
    } else if target.bottom() > view.bottom() - margin {
        // A row taller than the page shows its top.
        (view.bottom() - margin - target.bottom()).max(view.top() + margin - target.top())
    } else {
        return;
    };
    let offset = scroll.offset();
    let lowest = -scroll.max_offset().y;
    let y = (offset.y + shift).clamp(lowest, px(0.));
    if y != offset.y {
        scroll.set_offset(point(offset.x, y));
    }
}
