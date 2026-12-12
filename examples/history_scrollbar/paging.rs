//! Delay each simulated page read across real layouts. The input boundary is
//! the production scrollbar handle, as in the resident drag probe.
use super::*;

pub(super) async fn run(
    this: &WeakEntity<Fixture>,
    cx: &mut AsyncApp,
    failures: &mut Vec<&'static str>,
) -> Vec<serde_json::Value> {
    let (extent, max) = this
        .update(cx, |view, _| {
            view.scrollbar.cancel_target();
            view.scrollbar.start_drag();
            let extent = view.scrollbar.content_size().height;
            (extent, extent - view.list.viewport_bounds().size.height)
        })
        .unwrap();
    let mut samples = Vec::new();
    // Cross multiple disjoint pages and reverse direction without releasing.
    for (stale, destination, release) in [
        (0.44, 0.3317, false),
        (0.25, 0.1273, false),
        (0.41, 0.6249, false),
        (0.72, 0.8543, true),
    ] {
        let requested = max * destination;
        let before = this.read_with(cx, |view, _| view.verify()).unwrap();
        let superseded = this
            .update(cx, |view, cx| {
                view.scrollbar.set_offset(point(px(0.), -max * stale));
                let older = view.scrollbar.take_target().unwrap();
                assert!(!view.scrollbar.scroll_to(older));
                cx.notify();
                older
            })
            .unwrap();
        let loading = settled(this, cx).await;
        let target = this
            .update(cx, |view, cx| {
                // The first read is still pending when the pointer advances.
                // Its completion races the final event before render takes it.
                // A burst of pointer events reaches the handle before the
                // next render. Only the last offset should be consumed.
                for step in 1..12 {
                    let share = stale + (destination - stale) * (step as f32 / 12.);
                    view.scrollbar.set_offset(point(px(0.), -max * share));
                }
                view.scrollbar.set_offset(point(px(0.), -requested));
                if release {
                    view.scrollbar.end_drag();
                }
                view.sync();
                let latest = view.scrollbar.take_target().unwrap();
                assert!(!view.scrollbar.scroll_to(latest));
                cx.notify();
                latest
            })
            .unwrap();
        let waiting = settled(this, cx).await;
        let first = Rc::new(Cell::new(None));
        let (expected, start) = this
            .update(cx, |view, cx| {
                view.first_layout = Some(first.clone());
                view.seek(target);
                cx.notify();
                let height = row_height(target.row, view.mixed_heights) * view.height_scale;
                (height * target.fraction, view.start)
            })
            .unwrap();
        let after = settled(this, cx).await;
        let first = first
            .get()
            .expect("missing first native layout of accepted page");
        let close = |v: &serde_json::Value, field: &str, expected: Pixels| {
            (v[field].as_f64().unwrap() - f64::from(f32::from(expected))).abs() < 0.5
        };
        for (frame, offset) in [
            (&loading, max * stale),
            (&waiting, requested),
            (&after, requested),
        ] {
            if !close(frame, "offset", offset) || !close(frame, "content_height", extent) {
                failures.push(
                    "a pending page or mouse-up changed the requested thumb position or extent",
                );
            }
        }
        for frame in [&loading, &waiting] {
            if frame["global_anchor"] != before["global_anchor"]
                || frame["row_offset"] != before["row_offset"]
            {
                failures.push("content moved before the requested page arrived");
            }
        }
        if start + first.item_ix != target.row
            || (f32::from(first.offset_in_item) - expected).abs() > 0.5
            || after["global_anchor"].as_u64() != Some(target.row as u64)
            || !close(&after, "row_offset", px(expected))
            || after["resident_rows"] != PAGE
        {
            failures.push("a delayed drag did not show the final fractional target on the first and settled frames");
        }
        samples.push(serde_json::json!({
            "released_before_load":release, "superseded_row":superseded.row,
            "requested":f32::from(requested), "target_row":target.row, "fraction":target.fraction,
            "expected_row_offset":expected, "before":before, "loading":loading, "waiting":waiting,
            "first_layout":{"global_anchor":start+first.item_ix, "row_offset":f32::from(first.offset_in_item)},
            "settled":after,
        }));
    }
    samples
}
