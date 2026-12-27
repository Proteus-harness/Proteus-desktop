//! Motion of the tab area: tabs that open grow in and closed ones shrink
//! away, panes glide to their new places when the tree changes.
//!
//! The layout itself changes at once; this module only remembers where
//! things were and for how long they may still be animated.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use crate::tabs::{Pane, PaneId, Rect, TabLayout};
use crate::ui::motion::{self, BASE, FAST, Tween};

/// A closed tab still drawn while it shrinks away.
pub(super) struct Leaving {
    pub pane: PaneId,
    pub index: usize,
    pub id: String,
    pub pinned: bool,
    tween: Tween,
}

#[derive(Default)]
pub(in crate::ui) struct TabMotion {
    entering: HashMap<String, Tween>,
    leaving: Vec<Leaving>,
    panes: PaneMotion,
}

/// Tabs outside this range already occur in both versions of the same pane.
/// Keep absolute indices for close animations and in-place preview swaps.
fn changed_strip(tabs: &[String], other: &[String]) -> std::ops::Range<usize> {
    let common = |(a, b): &(&String, &String)| a == b;
    let start = tabs.iter().zip(other).take_while(common).count();
    let unchanged_end = tabs[start..]
        .iter()
        .rev()
        .zip(other[start..].iter().rev())
        .take_while(common)
        .count();
    start..tabs.len() - unchanged_end
}

/// An ordinary tab edit asks only a few questions. A large reordered strip
/// can ask once for every tab on both sides; index that side only on demand.
struct Membership<'a> {
    panes: &'a [&'a Pane],
    probes: usize,
    ids: Option<HashSet<&'a str>>,
}

impl<'a> Membership<'a> {
    fn new(panes: &'a [&'a Pane]) -> Self {
        Self {
            panes,
            probes: 0,
            ids: None,
        }
    }

    fn contains(&mut self, id: &str) -> bool {
        const INDEX_AFTER: usize = 16;
        if let Some(ids) = &self.ids {
            return ids.contains(id);
        }
        if self.probes < INDEX_AFTER {
            self.probes += 1;
            if self.probes == INDEX_AFTER {
                let count = self.panes.iter().map(|pane| pane.tabs.len()).sum();
                if count >= 64 {
                    let mut ids = HashSet::with_capacity(count);
                    ids.extend(
                        self.panes
                            .iter()
                            .flat_map(|pane| pane.tabs.iter().map(String::as_str)),
                    );
                    let found = ids.contains(id);
                    self.ids = Some(ids);
                    return found;
                }
            }
        }
        self.panes.iter().any(|pane| pane.has(id))
    }
}

impl TabMotion {
    /// Notes the tabs that `new` opened or closed compared with `old`. A
    /// tab that took the place of a closed one, as the next preview does,
    /// is swapped in place without either moving.
    pub(super) fn record(&mut self, old: &TabLayout, new: &TabLayout) {
        let before = old.panes();
        let after = new.panes();
        // Selection, focus and resize do not open or close tabs. Do not
        // search the whole layout for each tab if the strips are unchanged.
        if before.len() == after.len()
            && before
                .iter()
                .zip(&after)
                .all(|(a, b)| a.id == b.id && a.tabs == b.tabs)
        {
            return;
        }
        let mut old_ids = Membership::new(&before);
        let mut new_ids = Membership::new(&after);
        for pane in &after {
            let old_tabs = old.pane(pane.id).map_or(&[][..], |p| p.tabs.as_slice());
            for index in changed_strip(&pane.tabs, old_tabs) {
                let tab = &pane.tabs[index];
                if !old_ids.contains(tab) {
                    self.leaving.retain(|leaving| leaving.id != *tab);
                    // A new tab replacing a now-closed one in the same
                    // slot is an in-place swap; it does not grow in.
                    if old_tabs.get(index).is_none_or(|was| new_ids.contains(was)) {
                        self.entering.insert(tab.clone(), Tween::start(FAST));
                    }
                }
            }
        }
        for pane in &before {
            let Some(new_pane) = new.pane(pane.id) else {
                continue;
            };
            for index in changed_strip(&pane.tabs, &new_pane.tabs) {
                let tab = &pane.tabs[index];
                if !new_ids.contains(tab)
                    && new_pane
                        .tabs
                        .get(index)
                        .is_none_or(|is| old_ids.contains(is))
                {
                    self.entering.remove(tab);
                    self.leaving.push(Leaving {
                        pane: pane.id,
                        index,
                        id: tab.clone(),
                        pinned: index < pane.pinned,
                        tween: Tween::start(FAST),
                    });
                }
            }
        }
    }

    /// How far tab `id` has grown in, when it opened a moment ago.
    pub(super) fn entering(&self, id: &str, now: Instant) -> Option<f32> {
        let tween = self.entering.get(id)?;
        tween
            .running(now)
            .then(|| motion::ease_enter(tween.linear(now)))
    }

    /// Closed tabs still occupying slots of this pane, in insertion order.
    pub(super) fn leaving_tabs(
        &self,
        pane: PaneId,
        now: Instant,
    ) -> impl Iterator<Item = &Leaving> {
        self.leaving
            .iter()
            .filter(move |leaving| leaving.pane == pane && leaving.tween.running(now))
    }

    /// Closed tabs of `pane` still shrinking, with what is left of them.
    pub(super) fn leaving(
        &self,
        pane: PaneId,
        now: Instant,
    ) -> impl Iterator<Item = (&Leaving, f32)> {
        self.leaving_tabs(pane, now)
            .map(move |leaving| (leaving, 1. - motion::ease_exit(leaving.tween.linear(now))))
    }

    /// Whether a document tab opened a moment ago, so its content rises in.
    pub(super) fn opened(&self, id: &str, now: Instant) -> bool {
        self.entering
            .get(id)
            .is_some_and(|tween| tween.age(now) < BASE)
    }

    /// Drops finished transitions; true while any still runs.
    pub(super) fn tick(&mut self, now: Instant) -> bool {
        self.entering.retain(|_, tween| tween.age(now) < BASE);
        self.leaving.retain(|leaving| leaving.tween.running(now));
        !self.entering.is_empty() || !self.leaving.is_empty() || self.panes.running(now)
    }

    pub(super) fn panes(&mut self) -> &mut PaneMotion {
        &mut self.panes
    }
}

/// Places of the panes on screen while the tree changes.
#[derive(Default)]
pub(super) struct PaneMotion {
    /// Size of the tab area the places were computed for.
    size: Option<(f32, f32)>,
    target: Vec<(PaneId, Rect)>,
    /// Entry-for-entry with `target` during a glide; ignored when settled.
    from: Vec<Start>,
    tween: Option<Tween>,
}

/// The displayed entrance state, retained even when a glide is interrupted.
#[derive(Clone, Copy)]
struct Start {
    rect: Rect,
    opacity: f32,
}

/// A pane drawn during a transition.
pub(super) struct Frame {
    pub id: PaneId,
    pub rect: Rect,
    pub target: Rect,
    pub opacity: f32,
}

impl PaneMotion {
    fn running(&self, now: Instant) -> bool {
        self.tween.is_some_and(|tween| tween.running(now))
    }

    /// Takes the places the panes should end at. A different arrangement of
    /// the same area starts a glide from where the panes are now; a resized
    /// window or a dragged divider only moves them.
    pub(super) fn retarget(
        &mut self,
        size: (f32, f32),
        target: Vec<(PaneId, Rect)>,
        follow: bool,
        now: Instant,
        animate: bool,
    ) {
        let same_size = self.size == Some(size);
        if follow || !animate || !same_size || self.target.is_empty() {
            // An unchanged rectangle is not a reason to keep gliding after
            // movement is disabled or the divider starts following the pointer.
            self.tween = None;
        } else if same_places(&self.target, &target) {
            return;
        } else {
            let shown = self.frames(now);
            self.from = target
                .iter()
                .map(|(id, rect)| start(*id, *rect, &shown))
                .collect();
            self.tween = Some(Tween::start(BASE));
        }
        self.size = Some(size);
        self.target = target;
    }

    /// The panes as drawn right now, or `None` when they are settled and
    /// lay out by themselves.
    pub(super) fn sample(&self, now: Instant) -> Option<Vec<Frame>> {
        self.running(now).then(|| self.frames(now))
    }

    fn frames(&self, now: Instant) -> Vec<Frame> {
        let progress = self
            .tween
            .filter(|tween| tween.running(now))
            .map(|tween| motion::ease_enter(tween.linear(now)));
        self.target
            .iter()
            .enumerate()
            .map(|(index, (id, target))| {
                let (rect, opacity) = match progress {
                    None => (*target, 1.),
                    Some(t) => {
                        let from = self.from[index];
                        (
                            lerp(from.rect, *target, t),
                            from.opacity + (1. - from.opacity) * t,
                        )
                    }
                };
                Frame {
                    id: *id,
                    rect,
                    target: *target,
                    opacity,
                }
            })
            .collect()
    }
}

fn same_places(a: &[(PaneId, Rect)], b: &[(PaneId, Rect)]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|((a_id, a), (b_id, b))| {
            a_id == b_id
                && (a.x - b.x).abs() < 0.5
                && (a.y - b.y).abs() < 0.5
                && (a.w - b.w).abs() < 0.5
                && (a.h - b.h).abs() < 0.5
        })
}

/// Where pane `id`, ending at `target`, starts when `shown` is on screen.
fn start(id: PaneId, target: Rect, shown: &[Frame]) -> Start {
    if let Some(frame) = shown.iter().find(|frame| frame.id == id) {
        return Start {
            rect: frame.rect,
            opacity: frame.opacity,
        };
    }
    // A new pane fades in. If it was split from a visible pane, start
    // collapsed at that pane's edge; otherwise keep the target rectangle.
    let (cx, cy) = (target.x + target.w / 2., target.y + target.h / 2.);
    let mut from = target;
    if let Some(parent) = shown
        .iter()
        .map(|frame| frame.rect)
        .find(|rect| cx >= rect.x && cx <= rect.x + rect.w && cy >= rect.y && cy <= rect.y + rect.h)
    {
        let near = |a: f32, b: f32| (a - b).abs() < 2.;
        let right = target.x + target.w;
        let bottom = target.y + target.h;
        if near(right, parent.x + parent.w) && target.x > parent.x + 1. {
            from.x = right;
            from.w = 0.;
        } else if near(target.x, parent.x) && right < parent.x + parent.w - 1. {
            from.w = 0.;
        } else if near(bottom, parent.y + parent.h) && target.y > parent.y + 1. {
            from.y = bottom;
            from.h = 0.;
        } else if near(target.y, parent.y) && bottom < parent.y + parent.h - 1. {
            from.h = 0.;
        }
    }
    Start {
        rect: from,
        opacity: 0.,
    }
}

fn lerp(from: Rect, to: Rect, t: f32) -> Rect {
    let mix = |a: f32, b: f32| a + (b - a) * t;
    Rect {
        x: mix(from.x, to.x),
        y: mix(from.y, to.y),
        w: mix(from.w, to.w),
        h: mix(from.h, to.h),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    fn frame(id: u32, rect: Rect) -> Frame {
        Frame {
            id: PaneId(id),
            rect,
            target: rect,
            opacity: 1.,
        }
    }

    #[test]
    fn a_replaced_preview_swaps_in_place() {
        let mut old = TabLayout::default();
        old.open_preview("files:a.rs", |_| false);
        let mut new = old.clone();
        new.open_preview("files:b.rs", |_| false);
        let mut motion = TabMotion::default();
        motion.record(&old, &new);
        let now = Instant::now();
        assert_eq!(motion.entering("files:b.rs", now), None);
        assert!(motion.leaving(PaneId(0), now).next().is_none());

        // A tab opened beside the kept one still grows in.
        let mut next = new.clone();
        next.keep("files:b.rs");
        next.open_preview("files:c.rs", |_| false);
        motion.record(&new, &next);
        assert!(motion.entering("files:c.rs", Instant::now()).is_some());
    }

    #[test]
    fn mass_reordering_keeps_the_pending_entrance_and_never_marks_moves_closed() {
        let mut old = TabLayout::default();
        for index in 0..80 {
            old.open(&format!("files:ordinary-{index}"), |_| false);
        }
        let mut motion = TabMotion::default();
        let mut pending = old.clone();
        pending.open("files:pending", |_| false);
        motion.record(&old, &pending);
        let now = Instant::now();
        let age = motion.entering["files:pending"].age(now);
        let mut reordered = pending.clone();
        for index in 1..80 {
            reordered.move_tab(
                &format!("files:ordinary-{index}"),
                PaneId(0),
                Some("files:ordinary-0"),
            );
        }
        motion.record(&pending, &reordered);
        assert!(motion.leaving.is_empty());
        assert_eq!(motion.entering.len(), 1);
        assert_eq!(motion.entering["files:pending"].age(now), age);
    }

    #[test]
    fn changing_selection_keeps_pending_tab_motion() {
        let mut old = TabLayout::default();
        old.open("files:kept.rs", |_| false);
        old.open("files:closed.rs", |_| false);
        let mut next = old.clone();
        next.close("files:closed.rs");
        next.open("files:opened.rs", |_| false);
        // Two different slots prevent the preview-replacement rule.
        next.move_tab("files:opened.rs", PaneId(0), Some("files:kept.rs"));
        let mut motion = TabMotion::default();
        motion.record(&old, &next);
        let now = Instant::now();
        let age = motion.entering["files:opened.rs"].age(now);
        let leaving_age = motion.leaving[0].tween.age(now);
        assert_eq!(motion.leaving[0].id, "files:closed.rs");

        let previous = next.clone();
        next.activate(PaneId(0), "files:kept.rs");
        assert_ne!(next.active(PaneId(0)), previous.active(PaneId(0)));
        motion.record(&previous, &next);
        assert_eq!(motion.leaving.len(), 1);
        assert_eq!(motion.leaving[0].id, "files:closed.rs");
        assert_eq!(motion.entering.len(), 1);
        assert_eq!(motion.entering["files:opened.rs"].age(now), age);
        assert_eq!(motion.leaving[0].tween.age(now), leaving_age);
    }

    #[test]
    fn settled_reordered_panes_keep_exact_targets_for_the_next_glide() {
        let now = Instant::now();
        let size = (2000., 600.);
        let mut panes = PaneMotion::default();
        panes.retarget(
            size,
            vec![
                (PaneId(1), rect(1024., 0., 150., 120.)),
                (PaneId(2), rect(0., 0., 150., 120.)),
            ],
            false,
            now,
            true,
        );
        let reordered = vec![
            (PaneId(2), rect(321.25, 0., 150., 120.)),
            (PaneId(1), rect(0.1, 0., 150., 120.)),
        ];
        panes.retarget(size, reordered.clone(), false, now, true);
        let finished = Instant::now() + BASE;
        let settled = panes.frames(finished);
        for (frame, (id, target)) in settled.iter().zip(reordered) {
            assert_eq!((frame.id, frame.rect, frame.opacity), (id, target, 1.));
        }
    }

    #[test]
    fn split_off_pane_grows_out_of_its_parent_edge() {
        let shown = [frame(1, rect(0., 0., 1000., 600.))];
        let right = start(PaneId(2), rect(500., 0., 500., 600.), &shown);
        assert_eq!((right.rect, right.opacity), (rect(1000., 0., 0., 600.), 0.));
        let below = start(PaneId(2), rect(0., 300., 1000., 300.), &shown);
        assert_eq!((below.rect, below.opacity), (rect(0., 600., 1000., 0.), 0.));
        let left = start(PaneId(2), rect(0., 0., 400., 600.), &shown);
        assert_eq!((left.rect, left.opacity), (rect(0., 0., 0., 600.), 0.));
        let moved = start(PaneId(1), rect(0., 0., 500., 600.), &shown);
        assert_eq!((moved.rect, moved.opacity), (rect(0., 0., 1000., 600.), 1.));
    }

    #[test]
    fn retargeting_during_a_split_keeps_the_displayed_geometry_and_opacity() {
        let now = Instant::now();
        let size = (1000., 600.);
        let mut panes = PaneMotion::default();
        let one = [(PaneId(1), rect(0., 0., 1000., 600.))];
        let two = [
            (PaneId(1), rect(0., 0., 500., 600.)),
            (PaneId(2), rect(500., 0., 500., 600.)),
        ];
        let three = [
            (PaneId(1), rect(0., 0., 500., 600.)),
            (PaneId(2), rect(500., 0., 500., 300.)),
            (PaneId(3), rect(500., 300., 500., 300.)),
        ];
        panes.retarget(size, one.to_vec(), false, now, true);
        panes.retarget(size, two.to_vec(), false, now, true);
        panes.tween = Some(Tween::start_at(BASE, now - BASE / 3));
        let before = panes.sample(now).unwrap();
        assert!(before[1].opacity > 0. && before[1].opacity < 1.);

        panes.retarget(size, three.to_vec(), false, now, true);
        let after = panes.sample(now).unwrap();
        for (before, after) in before.iter().zip(&after) {
            assert_eq!(before.id, after.id);
            assert_eq!(before.rect, after.rect);
            assert_eq!(before.opacity, after.opacity);
        }
        assert_eq!(after[2].opacity, 0.);
        let settled = panes.frames(Instant::now() + BASE);
        for (frame, (id, target)) in settled.iter().zip(three) {
            assert_eq!((frame.id, frame.rect, frame.opacity), (id, target, 1.));
        }
    }

    #[test]
    fn unchanged_targets_still_stop_gliding_when_motion_or_follow_changes() {
        let size = (1000., 600.);
        let one = vec![(PaneId(1), rect(0., 0., 1000., 600.))];
        let two = vec![
            (PaneId(1), rect(0., 0., 497.5, 600.)),
            (PaneId(2), rect(502.5, 0., 497.5, 600.)),
        ];
        for (follow, animate) in [(true, true), (false, false)] {
            let now = Instant::now();
            let mut panes = PaneMotion::default();
            panes.retarget(size, one.clone(), false, now, true);
            panes.retarget(size, two.clone(), false, now, true);
            assert!(panes.sample(now).is_some());
            panes.retarget(size, two.clone(), follow, now, animate);
            assert!(panes.sample(now).is_none());
            // Re-enabling motion alone must not replay the canceled transition.
            panes.retarget(size, two.clone(), false, now, true);
            assert!(panes.sample(now).is_none());
        }
    }

    #[test]
    fn rearranging_glides_but_resizing_the_area_does_not() {
        let now = Instant::now();
        let mut panes = PaneMotion::default();
        let one = vec![(PaneId(1), rect(0., 0., 1000., 600.))];
        panes.retarget((1000., 600.), one.clone(), false, now, true);
        assert!(panes.sample(now).is_none());
        let two = vec![
            (PaneId(1), rect(0., 0., 497.5, 600.)),
            (PaneId(2), rect(502.5, 0., 497.5, 600.)),
        ];
        panes.retarget((1000., 600.), two.clone(), false, now, true);
        let frames = panes.sample(now).expect("a split glides");
        assert_eq!(frames[0].rect, rect(0., 0., 1000., 600.));
        assert_eq!(frames[1].opacity, 0.);
        panes.retarget((1200., 600.), two, false, now, true);
        assert!(panes.sample(now).is_none());
        panes.retarget((1200., 600.), one, true, now, true);
        assert!(panes.sample(now).is_none());
    }
}
