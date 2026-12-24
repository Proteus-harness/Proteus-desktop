//! One clock for looping animations — spinners, status dots and shimmer. Each
//! of them asking for frames on its own cadence would add up to a redraw on
//! nearly every display frame; on a shared tick they all advance in the same
//! frame, at a rate that still reads as motion.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui_kit::*;

/// Ticks per second while the window is active, and while it is not.
const ACTIVE_FPS: f32 = 30.;
const IDLE_FPS: f32 = 8.;

struct Pending {
    views: Vec<EntityId>,
    token: u64,
    active_armed: bool,
}

impl Pending {
    fn new() -> Self {
        thread_local! {
            static NEXT_TOKEN: Cell<u64> = const { Cell::new(0) };
        }
        Self {
            views: Vec::new(),
            token: NEXT_TOKEN.with(|next| next.replace(next.get().wrapping_add(1))),
            active_armed: false,
        }
    }
}

thread_local! {
    // A window owns its timer and waiting views. An inactive window must not
    // choose the cadence of an active one or drain its pending notifications.
    static WAITING: RefCell<HashMap<WindowId, Pending>> = RefCell::default();
}

/// Where a loop of `period` is now, from 0 to 1; loops started at different
/// times stay in step.
pub(in crate::ui) fn phase(period: Duration) -> f32 {
    static STARTED: OnceLock<Instant> = OnceLock::new();
    phase_at(STARTED.get_or_init(Instant::now).elapsed(), period)
}

fn phase_at(elapsed: Duration, period: Duration) -> f32 {
    // Keep whole turns out of f32: at long uptimes they swallow frame-sized steps.
    let fraction = (elapsed.as_secs_f64() / period.as_secs_f64()).fract() as f32;
    // Rounding the last fraction to 1.0 is the start of the next turn.
    if fraction == 1. { 0. } else { fraction }
}

/// Redraws the view being drawn on the next tick.
pub(in crate::ui) fn next_tick(window: &mut Window, cx: &mut App) {
    let view = window.current_view();
    let window_id = window.window_handle().window_id();
    let active = window.is_window_active();
    let Some(token) = WAITING.with_borrow_mut(|windows| {
        let waiting = windows.entry(window_id).or_insert_with(Pending::new);
        let start = waiting.views.is_empty() || active && !waiting.active_armed;
        if !waiting.views.contains(&view) {
            waiting.views.push(view);
        }
        start.then(|| {
            waiting.active_armed = active;
            waiting.token
        })
    }) else {
        return;
    };
    let fps = if active { ACTIVE_FPS } else { IDLE_FPS };
    window
        .spawn(cx, async move |cx| {
            cx.background_executor()
                .timer(Duration::from_secs_f32(1. / fps))
                .await;
            // A newly active window may arm a faster timer for the same
            // batch. Either deadline can win; the other cannot drain views
            // that subscribed to a later batch.
            let Some(batch) = WAITING.with_borrow_mut(|waiting| {
                if waiting
                    .get(&window_id)
                    .is_some_and(|batch| batch.token == token)
                {
                    waiting.remove(&window_id)
                } else {
                    None
                }
            }) else {
                return;
            };
            cx.update(|_, cx| {
                for view in batch.views {
                    cx.notify(view);
                }
            })
            .ok();
        })
        .detach();
}

#[cfg(test)]
#[path = "ticker/tests.rs"]
mod tests;
