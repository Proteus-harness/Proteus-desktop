//! Disclosures: chevrons that turn and content that grows or shrinks.

use std::collections::HashMap;
use std::f32::consts::FRAC_PI_2;
use std::time::Instant;

use gpui_kit::component::*;
use gpui_kit::*;

use super::reveal::{Reveal, preview_with_progress};
use super::{SLOW, Tween, moves};
use gpui_kit::base::animation::ease_in_out_cubic;

use crate::ui::surfaces::CARET_SPRING as SPRING;

/// Disclosure chevron that turns towards the open state.
pub(in crate::ui) fn chevron(
    id: impl Into<ElementId>,
    open: bool,
    color: Hsla,
    cx: &App,
) -> AnyElement {
    let icon = Icon::new(IconName::ChevronRight)
        .xsmall()
        .tone(gpui_kit::component::IconTone::Custom(color));
    if !moves(cx) {
        let angle = if open { FRAC_PI_2 } else { 0. };
        return icon.rotate(radians(angle)).into_any_element();
    }
    icon.with_spring(id, SpringAnimation::new(SPRING).to(open), |icon, phase| {
        icon.rotate(radians(phase.interpolate(0., FRAC_PI_2)))
    })
    .into_any_element()
}

/// Dropdown chevron, using the same spring and reduced-motion policy.
pub(in crate::ui) fn menu_chevron(
    id: impl Into<ElementId>,
    open: bool,
    color: Hsla,
    animate: bool,
) -> AnyElement {
    let icon = Icon::new(IconName::ChevronDown)
        .xsmall()
        .tone(gpui_kit::component::IconTone::Custom(color));
    let target = std::f32::consts::PI;
    if !animate {
        return icon
            .rotate(radians(if open { target } else { 0. }))
            .into_any_element();
    }
    icon.with_spring(
        id,
        SpringAnimation::new(SPRING).to(open),
        move |icon, phase| icon.rotate(radians(phase.interpolate(0., target))),
    )
    .into_any_element()
}

/// Disclosures toggled a moment ago, keyed by caller-chosen names.
#[derive(Default, Clone)]
struct Toggles {
    entries: HashMap<SharedString, Toggle>,
    animate: Option<bool>,
}

impl Global for Toggles {}

impl Toggles {
    fn running_in(&self, owner: Option<EntityId>, now: Instant) -> bool {
        self.entries
            .values()
            .any(|toggle| toggle.owner == owner && toggle.tween.running(now))
    }
}

pub(super) fn register_window_globals(cx: &mut App) {
    cx.set_global(Toggles::default());
    cx.register_window_global::<Toggles>();
}

/// Motion preferences belong to a window. Drop its old disclosure clocks
/// when that preference changes, so returning to Full cannot resume a tween
/// that the reduced/disabled frame already settled.
pub(in crate::ui) fn settle_disclosures(cx: &mut App) {
    if cx.has_global::<Toggles>() {
        let animate = moves(cx) && !cx.reduce_motion();
        let toggles = cx.global_mut::<Toggles>();
        if toggles.animate != Some(animate) {
            toggles.entries.clear();
            toggles.animate = Some(animate);
        }
    }
}

#[derive(Clone, Copy)]
struct Toggle {
    tween: Tween,
    from: f32,
    open: bool,
    owner: Option<EntityId>,
}

impl Toggle {
    fn sample(&self, open: bool, now: Instant) -> Option<f32> {
        (self.open == open && self.tween.running(now)).then(|| self.progress(now))
    }

    fn progress(&self, now: Instant) -> f32 {
        let target = if self.open { 1. } else { 0. };
        self.from + (target - self.from) * ease_in_out_cubic(self.tween.linear(now))
    }
}

/// Records that the disclosure `key` was just opened or closed, so its
/// content grows or shrinks instead of jumping. A toggle during a running
/// animation continues from the current height.
pub(in crate::ui) fn toggled(key: impl Into<SharedString>, open: bool, cx: &mut App) {
    record_toggle(key.into(), open, None, cx);
}

/// Whether this disclosure started a transition. The list must hold its
/// anchor for the animation only when there is a tween to drive.
pub(in crate::ui) fn toggled_in(
    owner: EntityId,
    key: impl Into<SharedString>,
    open: bool,
    cx: &mut App,
) -> bool {
    record_toggle(key.into(), open, Some(owner), cx)
}

fn record_toggle(key: SharedString, open: bool, owner: Option<EntityId>, cx: &mut App) -> bool {
    let animate = moves(cx) && !cx.reduce_motion();
    let now = Instant::now();
    let toggles = cx.default_global::<Toggles>();
    if toggles.animate != Some(animate) {
        toggles.entries.clear();
    }
    toggles.animate = Some(animate);
    toggles
        .entries
        .retain(|_, toggle| toggle.tween.running(now));
    if !animate {
        toggles.entries.remove(&key);
        return false;
    }
    let from = toggles
        .entries
        .get(&key)
        .map(|toggle| toggle.progress(now))
        .unwrap_or(if open { 0. } else { 1. });
    toggles.entries.insert(
        key,
        Toggle {
            tween: Tween::start(SLOW),
            from,
            open,
            owner,
        },
    );
    true
}

/// One synchronous bulk producer. Holding the App borrow for its lifetime
/// prevents any unrelated disclosure or window change between recorded keys.
/// The certificate is discarded at the end of this fold, never kept globally.
pub(in crate::ui) struct DisclosureBatch<'a> {
    cx: &'a mut App,
    started: bool,
    earliest_start: Option<Instant>,
}

impl<'a> DisclosureBatch<'a> {
    pub(in crate::ui) fn new(cx: &'a mut App) -> Self {
        Self { cx, started: false, earliest_start: None }
    }

    pub(in crate::ui) fn toggled_in(&mut self, owner: EntityId, key: impl Into<SharedString>, open: bool) -> bool {
        let key = key.into();
        // A one-branch change uses the same original recording operation.
        // The next key first proves a lower bound on the current clocks.
        if !self.started {
            self.started = true;
            return record_toggle(key, open, Some(owner), self.cx);
        }
        let animate = moves(self.cx) && !self.cx.reduce_motion();
        let now = Instant::now();
        let toggles = self.cx.default_global::<Toggles>();
        record_batched(toggles, &mut self.earliest_start, key, open, Some(owner), animate, now, Instant::now)
    }
}

fn record_batched(
    toggles: &mut Toggles,
    earliest_start: &mut Option<Instant>,
    key: SharedString,
    open: bool,
    owner: Option<EntityId>,
    animate: bool,
    now: Instant,
    start: impl FnOnce() -> Instant,
) -> bool {
    if toggles.animate != Some(animate) {
        toggles.entries.clear();
        *earliest_start = None;
    }
    toggles.animate = Some(animate);
    // All disclosure tweens use SLOW. A retained earlier clock is a lower
    // bound, even after replacing its key; it may only cause an extra sweep.
    if earliest_start.is_none_or(|at| now.saturating_duration_since(at) >= SLOW) {
        let mut oldest = None::<std::time::Duration>;
        toggles.entries.retain(|_, toggle| {
            let age = toggle.tween.age(now);
            if age >= SLOW {
                return false;
            }
            oldest = Some(oldest.map_or(age, |oldest| oldest.max(age)));
            true
        });
        // A future start saturates to zero and leaves an earlier bound;
        // a failed reconstruction is unknown and forces the next sweep.
        *earliest_start = oldest.and_then(|age| now.checked_sub(age));
    }
    if !animate {
        toggles.entries.remove(&key);
        return false;
    }
    let from = toggles.entries.get(&key)
        .map(|toggle| toggle.progress(now))
        .unwrap_or(if open { 0. } else { 1. });
    // The old height and the new tween are sampled at their original,
    // separate clock points. No bulk timestamp is shared between keys.
    let at = start();
    *earliest_start = match *earliest_start {
        Some(earliest) => Some(earliest.min(at)),
        None if toggles.entries.is_empty() => Some(at),
        None => None,
    };
    toggles.entries.insert(key, Toggle { tween: Tween::start_at(SLOW, at), from, open, owner });
    true
}

/// Content of a disclosure. While `toggled` animates it, the content is
/// clipped to a growing or shrinking height and stays mounted until it has
/// closed; otherwise it is simply present when open.
pub(in crate::ui) fn reveal(
    key: impl Into<SharedString>,
    open: bool,
    cx: &App,
    content: impl FnOnce() -> AnyElement,
) -> Option<AnyElement> {
    reveal_at(key, open, Instant::now(), cx, content)
}

/// Split virtual rows must share this timestamp for both their visibility
/// and the head's disclosure. Work done between rows cannot end the motion
/// halfway through a layout and render the run twice.
pub(in crate::ui) fn reveal_at(
    key: impl Into<SharedString>,
    open: bool,
    at: Instant,
    cx: &App,
    content: impl FnOnce() -> AnyElement,
) -> Option<AnyElement> {
    let key = key.into();
    let progress = progress_at(&key, open, at, cx);
    if !open && progress.is_none() {
        return None;
    }
    let child = div().w_full().min_w_0().child(content()).into_any_element();
    Some(Reveal::new(ElementId::Name(key), progress, child).into_any_element())
}

/// The moving edge of a disclosure spanning independently measured list rows.
/// Let GPUI measure the natural row (including padding) before clipping it.
pub(in crate::ui) fn clip_row(id: impl Into<ElementId>, part: f32, row: AnyElement) -> AnyElement {
    Reveal::new(id, Some(part), row).into_any_element()
}

/// A disclosure with a persistent preview instead of an empty closed state.
/// Both endpoints are measured at the same width; the shared transition
/// animates between their heights and reverses from its current position.
/// The branches have separate element paths, so selection state cannot leak
/// from the shortened preview into the complete content.
pub(in crate::ui) fn preview_reveal<P: IntoElement, E: IntoElement>(
    key: impl Into<SharedString>,
    open: bool,
    cx: &App,
    preview: impl FnOnce() -> P,
    content: impl FnOnce() -> E,
) -> AnyElement {
    preview_page(key, open, cx, preview, |_| content())
}

/// Give plain-text pages the same clock as the clipping grid. A cold open
/// can spread shaping over the transition. Closing/reversing must retain
/// the already mounted endpoint, as must reduced motion and settled frames.
pub(in crate::ui) fn preview_page<P: IntoElement, E: IntoElement>(
    key: impl Into<SharedString>,
    open: bool,
    cx: &App,
    preview: impl FnOnce() -> P,
    content: impl FnOnce(Option<f32>) -> E,
) -> AnyElement {
    let key = key.into();
    let now = Instant::now();
    let progress = progress_at(&key, open, now, cx);
    let opening = progress.and_then(|_| {
        let toggle = cx.global::<Toggles>().entries.get(&key)?;
        (open && toggle.from == 0.).then(|| toggle.tween.linear(now))
    });
    preview_with_progress(key, open, progress, preview, || content(opening))
}

/// Whether `toggled` is animating `key` towards `open` right now. A caller
/// that splits a disclosure into several rows at rest draws them as one
/// block meanwhile, so the whole block grows like any other disclosure.
pub(in crate::ui) fn moving(key: &str, open: bool, cx: &App) -> bool {
    moving_at(key, open, Instant::now(), cx)
}

pub(in crate::ui) fn moving_at(key: &str, open: bool, at: Instant, cx: &App) -> bool {
    progress_at(key, open, at, cx).is_some()
}

/// Eased share of the content shown while `toggled` animates `key`.
pub(in crate::ui) fn progress_at(key: &str, open: bool, at: Instant, cx: &App) -> Option<f32> {
    if !moves(cx) || cx.reduce_motion() {
        return None;
    }
    cx.try_global::<Toggles>()
        .and_then(|toggles| toggles.entries.get(key).copied())
        .and_then(|toggle| toggle.sample(open, at))
}

/// Keep a view redrawing while an unscoped disclosure animates.
pub(in crate::ui) fn drive(window: &mut Window, cx: &App) {
    drive_in(None, window, cx);
}

/// Keep a retained view redrawing for its own disclosures.
pub(in crate::ui) fn drive_owned(window: &mut Window, cx: &App) {
    drive_in(Some(window.current_view()), window, cx);
}

fn drive_in(owner: Option<EntityId>, window: &mut Window, cx: &App) {
    if !moves(cx) || cx.reduce_motion() {
        return;
    }
    let now = Instant::now();
    let running = cx
        .try_global::<Toggles>()
        .is_some_and(|toggles| toggles.running_in(owner, now));
    if running {
        window.request_animation_frame();
    }
}

#[cfg(test)]
mod tests {
    use super::{SLOW, Toggle, Tween, preview_with_progress};
    use gpui_kit::{AppContext as _, ParentElement as _, VisualContext as _, div};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    #[test]
    fn settled_preview_drops_the_full_builder_without_calling_or_retaining_it() {
        struct Payload(Rc<Cell<bool>>);
        impl Drop for Payload {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }
        let calls = Cell::new(0);
        let dropped = Rc::new(Cell::new(false));
        let payload = Payload(dropped.clone());
        let element = preview_with_progress("closed".into(), false, None, div, || {
            calls.set(calls.get() + 1);
            drop(payload);
            div()
        });
        // This must happen before the returned element is dropped: otherwise
        // each closed row could still retain a full-content builder/payload.
        assert_eq!(calls.get(), 0);
        assert!(dropped.get());
        drop(element);
    }

    #[test]
    fn collapsed_source_updates_build_only_the_latest_content_when_opened() {
        let built = RefCell::new(Vec::new());
        let mut source = String::from("initial result");
        let closed = preview_with_progress("updated".into(), false, None, div, || {
            built.borrow_mut().push(source.clone());
            div()
        });
        // The returned element must not keep borrowing the old source.
        source.replace_range(.., "latest result");
        assert!(built.borrow().is_empty());
        let _open = preview_with_progress("updated".into(), true, None, div, || {
            built.borrow_mut().push(source.clone());
            div()
        });
        assert_eq!(*built.borrow(), ["latest result"]);
        drop(closed);
    }

    #[test]
    fn preview_builders_consume_only_the_needed_endpoints_once() {
        for (open, progress) in [
            (false, None),
            (true, None),
            (true, Some(0.)),
            (true, Some(0.5)),
            (true, Some(1.)),
            (false, Some(1.)),
            (false, Some(0.5)),
            (false, Some(0.)),
        ] {
            let previews = Cell::new(0);
            let contents = Cell::new(0);
            // Moving the value out makes this FnOnce, rather than a reusable
            // closure or a builder stored for a later layout/paint phase.
            let payload = String::from("full content");
            let element = preview_with_progress(
                "phase".into(),
                open,
                progress,
                || {
                    previews.set(previews.get() + 1);
                    div()
                },
                || {
                    contents.set(contents.get() + 1);
                    div().child(payload)
                },
            );
            let calls = || (previews.get(), contents.get());
            let expected = (
                usize::from(!open || progress.is_some()),
                usize::from(open || progress.is_some()),
            );
            assert_eq!(calls(), expected, "open={open}, progress={progress:?}");
            drop(element);
            assert_eq!(calls(), expected);
        }
    }

    #[test]
    fn reversing_preview_keeps_full_content_until_closing_settles() {
        let start = Instant::now();
        let opening = Toggle {
            tween: Tween::start_at(SLOW, start),
            from: 0.,
            open: true,
            owner: None,
        };
        let reversed_at = start + SLOW / 2;
        let closing = Toggle {
            tween: Tween::start_at(SLOW, reversed_at),
            from: opening.progress(reversed_at),
            open: false,
            owner: None,
        };
        assert_eq!(closing.progress(reversed_at), opening.progress(reversed_at));
        for elapsed in [
            Duration::ZERO,
            SLOW / 2,
            SLOW - Duration::from_nanos(1),
            SLOW,
        ] {
            let calls = Cell::new(0);
            let progress = closing.sample(false, reversed_at + elapsed);
            let _element = preview_with_progress("reversed".into(), false, progress, div, || {
                calls.set(calls.get() + 1);
                div()
            });
            assert_eq!(calls.get(), usize::from(elapsed < SLOW));
        }
    }

    #[test]
    fn split_rows_share_the_last_moving_frame_and_settle_together() {
        let start = Instant::now();
        for open in [true, false] {
            let toggle = Toggle {
                tween: Tween::start_at(SLOW, start),
                from: if open { 0. } else { 1. },
                open,
                owner: None,
            };
            let frame_at = start + SLOW - Duration::from_nanos(1);
            let head = toggle.sample(open, frame_at);
            assert!(head.is_some());
            // A fresh clock read after rendering a costly head would have
            // settled the tails already. The captured frame stays uniform.
            assert!(toggle.sample(open, start + SLOW).is_none());
            for _ in 0..3 {
                assert_eq!(toggle.sample(open, frame_at), head);
            }
            assert!(toggle.sample(!open, frame_at).is_none());
        }
    }

    #[test]
    fn owned_disclosures_only_request_frames_from_their_view() {
        let app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            let thread = cx.new(|_| ());
            let other = cx.new(|_| ());
            let start = Instant::now();
            let mut toggles = super::Toggles::default();
            toggles.entries.insert(
                "thread".into(),
                Toggle {
                    tween: Tween::start_at(SLOW, start),
                    from: 0.,
                    open: true,
                    owner: Some(thread.entity_id()),
                },
            );
            assert!(toggles.running_in(Some(thread.entity_id()), start));
            assert!(!toggles.running_in(Some(other.entity_id()), start));
            assert!(!toggles.running_in(None, start));
            assert!(!toggles.running_in(Some(thread.entity_id()), start + SLOW));
        });
    }

    #[test]
    fn batch_clock_matches_the_original_retention_at_every_boundary() {
        use super::{SharedString, Toggles, record_batched};
        let app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            let owner = cx.new(|_| ()).entity_id();
            let start = Instant::now();
            let mut ordinary = Toggles::default();
            let mut batch = Toggles::default();
            batch.entries = std::collections::HashMap::with_hasher(ordinary.entries.hasher().clone());
            let mut earlier = None;
            // An unrelated existing owner and a fresh batch must start from
            // the actual window map, never a stale previous certificate.
            let first = Toggle { tween: Tween::start_at(SLOW, start), from: 1., open: false, owner: None };
            ordinary.entries.insert("existing".into(), first);
            batch.entries.insert("existing".into(), first);
            ordinary.animate = Some(true);
            batch.animate = Some(true);
            let mut events = (0..1000).map(|index| (
                format!("file-{index}").into(), start + Duration::from_micros(index),
                index % 2 == 0, true, Some(owner),
            )).collect::<Vec<(SharedString, Instant, bool, bool, _)>>();
            events.extend([
                ("existing".into(), start + SLOW / 2, true, true, Some(owner)),
                ("file-0".into(), start + SLOW - Duration::from_nanos(1), false, true, None),
                ("file-2".into(), start + SLOW + Duration::from_micros(2), false, true, Some(owner)),
                ("file-3".into(), start, false, true, None), // saturating backward sample
                ("file-4".into(), start + SLOW, true, false, Some(owner)), // policy change
                ("file-5".into(), start + SLOW, true, true, Some(owner)),
                ("file-6".into(), start + SLOW + SLOW + Duration::from_nanos(1), true, true, None),
            ]);
            for (key, now, open, animate, owner) in events {
                if ordinary.animate != Some(animate) { ordinary.entries.clear(); }
                ordinary.animate = Some(animate);
                ordinary.entries.retain(|_, toggle| toggle.tween.running(now));
                let at = now + Duration::from_nanos(1);
                if animate {
                    let from = ordinary.entries.get(&key).map(|toggle| toggle.progress(now))
                        .unwrap_or(if open { 0. } else { 1. });
                    ordinary.entries.insert(key.clone(), Toggle { tween: Tween::start_at(SLOW, at), from, open, owner });
                } else {
                    ordinary.entries.remove(&key);
                }
                assert_eq!(record_batched(&mut batch, &mut earlier, key, open, owner, animate, now, || at), animate);
                assert_eq!(ordinary.entries.len(), batch.entries.len());
                assert_eq!(ordinary.entries.capacity(), batch.entries.capacity());
                for (key, before) in &ordinary.entries {
                    let after = &batch.entries[key];
                    assert_eq!((before.from.to_bits(), before.open, before.owner), (after.from.to_bits(), after.open, after.owner));
                    for time in [now, at, at + SLOW - Duration::from_nanos(1), at + SLOW] {
                        assert_eq!(before.sample(before.open, time), after.sample(after.open, time));
                    }
                }
            }
        });
    }

    #[test]
    fn owned_disclosure_only_requests_an_anchor_hold_for_a_real_transition() {
        use crate::{
            preferences::MotionPreference::{Full, Off, Reduced},
            ui::prefs,
        };
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::theme::init(cx);
            prefs::init_in_memory(cx);
        });
        app.add_empty_window().update(|window, cx| {
            prefs::initialize_visual_window(window, cx);
            let owner = cx.new(|_| ());
            for (policy, reduced, animated) in [
                (Full, false, true),
                (Full, true, false),
                (Reduced, false, false),
                (Off, true, false),
            ] {
                prefs::update_visual(cx, |config| config.motion = policy);
                cx.set_reduce_motion(reduced);
                for open in [true, false] {
                    assert_eq!(
                        super::toggled_in(owner.entity_id(), "body", open, cx),
                        animated
                    );
                }
            }
        });
    }

    #[test]
    fn changing_motion_settles_only_its_window_and_does_not_resurrect_old_tweens() {
        use super::{Toggles, progress_at, toggled};
        use crate::{
            preferences::MotionPreference::{Full, Off, Reduced},
            ui::prefs,
        };
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::theme::init(cx);
            prefs::init_in_memory(cx);
        });
        let first = app.add_empty_window().window_handle();
        let second = app.add_empty_window().window_handle();
        let mut first = ::gpui::VisualTestContext::from_window(first, &app);
        let mut second = ::gpui::VisualTestContext::from_window(second, &app);
        // Inject only the clock, so theme/font initialization cannot make a
        // wall-clock-driven regression sporadically expire during this test.
        let at = Instant::now() + Duration::from_secs(60);
        for window in [&mut first, &mut second] {
            window.update(|window, cx| {
                prefs::initialize_visual_window(window, cx);
                prefs::update_visual(cx, |config| config.motion = Full);
                toggled("same-key", true, cx);
                cx.global_mut::<Toggles>()
                    .entries
                    .get_mut("same-key")
                    .unwrap()
                    .tween = Tween::start_at(SLOW, at);
                assert_eq!(progress_at("same-key", true, at, cx), Some(0.));
            });
        }
        for mode in [Reduced, Off] {
            first.update(|_, cx| {
                prefs::update_visual(cx, |config| config.motion = mode);
                assert!(progress_at("same-key", true, at, cx).is_none());
                prefs::update_visual(cx, |config| config.motion = Full);
                assert!(progress_at("same-key", true, at, cx).is_none());
                toggled("same-key", true, cx);
                cx.global_mut::<Toggles>()
                    .entries
                    .get_mut("same-key")
                    .unwrap()
                    .tween = Tween::start_at(SLOW, at);
                // Re-projecting another visual field must not clear a Full
                // window's valid disclosure just because Effects is initial.
                prefs::update_visual(cx, |config| config.view.scale += 1);
                assert_eq!(progress_at("same-key", true, at, cx), Some(0.));
            });
            second.update(|_, cx| {
                assert_eq!(prefs::visual(cx).motion, Full);
                assert_eq!(progress_at("same-key", true, at, cx), Some(0.));
            });
        }
    }
}
