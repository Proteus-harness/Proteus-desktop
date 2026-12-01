//! Diagnose small-distance precision in the real GPUI ListState.
//!
//! Run: cargo run --no-default-features --example list_scroll_precision
//! Add --require-progress to turn a lost/backward step into a failing gate.
//! This uses real ListState height hints and scrolling code, without a window,
//! native layout, renderer or GPU. It measures neither display FPS nor latency.

use gpui_kit::{ListAlignment, ListOffset, ListState, px};
use serde_json::{Value, json};

const GAP: f32 = 0.75;
const SETTLED: f64 = 0.5;
const GLIDE_SECONDS: f32 = 0.08;

fn list_at(prefix: f32, offset: f32) -> ListState {
    let list = ListState::new(2, ListAlignment::Top, px(0.)).with_uniform_item_height(px(prefix));
    list.scroll_to(ListOffset {
        item_ix: 1,
        offset_in_item: px(offset),
    });
    list
}

fn distance_from_start(list: &ListState, prefix: f32, initial_offset: f32) -> f64 {
    let anchor = list.logical_scroll_top();
    // Compute the diagnostic difference in f64 so the observation itself does
    // not repeat the absolute-f32 rounding being investigated. Row heights are
    // exact powers of two; only production scroll_by determines the new anchor.
    (anchor.item_ix as f64 - 1.) * f64::from(prefix) + f64::from(f32::from(anchor.offset_in_item))
        - f64::from(initial_offset)
}

fn share(hz: u32) -> f32 {
    1. - (-(1. / hz as f32) / GLIDE_SECONDS).exp()
}

fn one_step(prefix: f32, initial_offset: f32, hz: u32) -> Value {
    let list = list_at(prefix, initial_offset);
    let requested = GAP * share(hz);
    list.scroll_by(px(requested));
    let applied = distance_from_start(&list, prefix, initial_offset);
    let anchor = list.logical_scroll_top();
    json!({
        "prefix_px": prefix,
        "prefix_ulp_px": f32::from_bits(prefix.to_bits() + 1) - prefix,
        "refresh_hz": hz,
        "initial_local_offset_px": initial_offset,
        "requested_px": requested,
        "applied_logical_px": applied,
        "after_item": anchor.item_ix,
        "after_local_offset_px": f32::from(anchor.offset_in_item),
        "progress": applied > 0.,
    })
}

fn follow_until_settled(prefix: f32, hz: u32, minimum_pixel_step: bool) -> Value {
    let list = list_at(prefix, 0.);
    let mut frames = 0;
    let mut moved_frames = 0;
    let mut previous = 0.;
    let mut remaining = f64::from(GAP);
    // A one-second diagnostic budget is much longer than the 0.75 -> 0.5px
    // exponential transition. The supplied gap is controlled test geometry,
    // not a claim that a native layout would expose exactly this tail gap.
    while remaining > SETTLED && frames < hz {
        let gap = remaining as f32;
        let distance = if minimum_pixel_step {
            (gap * share(hz)).max(1.).min(gap)
        } else {
            gap * share(hz)
        };
        list.scroll_by(px(distance));
        let applied = distance_from_start(&list, prefix, 0.0);
        if applied != previous {
            moved_frames += 1;
        }
        previous = applied;
        remaining = (f64::from(GAP) - applied).max(0.);
        frames += 1;
    }
    json!({
        "prefix_px": prefix,
        "refresh_hz": hz,
        "step_rule": if minimum_pixel_step { "current_minimum_1px" } else { "pure_exponential" },
        "initial_gap_px": GAP,
        "remaining_gap_px": remaining,
        "frames": frames,
        "frames_with_movement": moved_frames,
        "elapsed_seconds": f64::from(frames) / f64::from(hz),
        "settled": remaining <= SETTLED,
    })
}

fn main() -> anyhow::Result<()> {
    let mut samples = Vec::new();
    for exponent in [0, 8, 16, 17, 18, 19, 20, 22, 23, 24] {
        let prefix = 2f32.powi(exponent);
        for hz in [60, 144, 240] {
            for local_offset in [0., 0.3] {
                samples.push(one_step(prefix, local_offset, hz));
            }
        }
    }
    let mut follow = Vec::new();
    for prefix in [262_144., 524_288., 1_048_576., 16_777_216.] {
        for hz in [60, 144, 240] {
            for minimum_pixel_step in [false, true] {
                follow.push(follow_until_settled(prefix, hz, minimum_pixel_step));
            }
        }
    }
    let missing_progress = samples.iter().any(|sample| sample["progress"] == false);
    let stuck_follow = follow.iter().any(|sample| sample["settled"] == false);
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "scope": "real GPUI ListState, two rows with known uniform height hints; no native window/layout/GPU",
            "kind": "precision diagnostic; an observed limit is not a successful regression gate",
            "missing_or_backward_step": missing_progress,
            "follow_stalled_within_one_second": stuck_follow,
            "one_step": samples,
            "follow": follow,
        }))?
    );
    if std::env::args().any(|arg| arg == "--require-progress") {
        anyhow::ensure!(
            !missing_progress && !stuck_follow,
            "ListState lost or reversed a positive step, or failed to settle; see JSON diagnostics"
        );
    }
    Ok(())
}
