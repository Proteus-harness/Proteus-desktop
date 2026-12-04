//! One clock for looping animations — spinners, status dots and shimmer. Each
//! of them asking for frames on its own cadence would add up to a redraw on
//! nearly every display frame; on a shared tick they all advance in the same
//! frame, at a rate that still reads as motion.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui_kit::*;

/// Ticks per second while the window is active, and while it is not.
const ACTIVE_FPS: f32 = 30.;
const IDLE_FPS: f32 = 8.;

thread_local! {
    // A window owns its timer and waiting views. An inactive window must not
    // choose the cadence of an active one or drain its pending notifications.
    static WAITING: RefCell<HashMap<WindowId, Vec<EntityId>>> = RefCell::default();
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
    let start = WAITING.with_borrow_mut(|windows| {
        let waiting = windows.entry(window_id).or_default();
        let start = waiting.is_empty();
        if !waiting.contains(&view) {
            waiting.push(view);
        }
        start
    });
    if !start {
        return;
    }
    let fps = if window.is_window_active() {
        ACTIVE_FPS
    } else {
        IDLE_FPS
    };
    window
        .spawn(cx, async move |cx| {
            cx.background_executor()
                .timer(Duration::from_secs_f32(1. / fps))
                .await;
            let views = WAITING
                .with_borrow_mut(|waiting| waiting.remove(&window_id))
                .unwrap_or_default();
            cx.update(|_, cx| {
                for view in views {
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
