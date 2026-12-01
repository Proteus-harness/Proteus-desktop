use super::*;

struct MeasuringRows(ListState);

impl Render for MeasuringRows {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui_kit::list(self.0.clone(), |_, _, _| {
            div().h(px(80.)).into_any_element()
        })
        .size_full()
    }
}

/// Exercise the real ListState measurement cache without the diff renderer's
/// font/width probe introducing another, unrelated geometry invalidation.
fn measure(list: &ListState, rows: &Entity<MeasuringRows>, cx: &mut ::gpui::VisualTestContext) {
    cx.draw(point(px(0.), px(0.)), size(px(400.), px(300.)), |_, _| {
        rows.clone().into_any_element()
    });
    assert!(list.bounds_for_item(0).is_some());
    assert!(list.bounds_for_item(1).is_some());
}

fn update<T>(
    view: &Entity<DiffView>,
    cx: &mut ::gpui::VisualTestContext,
    f: impl FnOnce(&mut DiffView, &mut Context<DiffView>) -> T,
) -> T {
    // Disclosure clocks and motion preferences are window globals. Updating an
    // entity directly through TestAppContext would read the application defaults.
    cx.update(|_, cx| view.update(cx, f))
}

#[::core::prelude::v1::test]
fn stable_diff_geometry_survives_until_a_disclosure_and_after_its_final_frame() {
    use crate::preferences::MotionPreference;
    use std::time::Duration;

    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::init(cx);
        prefs::init_in_memory(cx);
    });
    let cx = app.add_empty_window();
    cx.update(|window, cx| {
        prefs::initialize_visual_window(window, cx);
        prefs::update_visual(cx, |value| value.motion = MotionPreference::Full);
    });
    let patch = Arc::new(
        "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-old\n+new\n\
         diff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n@@ -1 +1 @@\n-old\n+new\n"
            .to_string(),
    );
    let view = cx.update(|_, cx| cx.new(|cx| DiffView::new(patch, Vec::new(), cx)));
    let list = view.read_with(cx, |view, _| view.list.clone().unwrap());
    let rows = cx.update(|_, cx| cx.new(|_| MeasuringRows(list.clone())));
    assert_eq!(list.item_count(), 2);

    measure(&list, &rows, cx);
    update(&view, cx, |view, cx| {
        view.remeasure_disclosures(Instant::now(), cx)
    });
    assert!(list.bounds_for_item(0).is_some());
    assert!(list.bounds_for_item(1).is_some());

    // Sampling at a time just before toggling is intentional: Tween uses
    // saturating elapsed time, so a busy test runner cannot expire the motion.
    let before_toggle = Instant::now();
    update(&view, cx, |view, cx| view.toggle(0, false, cx));
    assert!(list.bounds_for_item(0).is_none());
    assert!(list.bounds_for_item(1).is_some());
    measure(&list, &rows, cx);
    update(&view, cx, |view, cx| {
        view.remeasure_disclosures(before_toggle, cx)
    });
    assert!(list.bounds_for_item(0).is_none());
    assert!(list.bounds_for_item(1).is_none());

    measure(&list, &rows, cx);
    let settled = Instant::now() + Duration::from_secs(60);
    update(&view, cx, |view, cx| {
        view.remeasure_disclosures(settled, cx)
    });
    assert!(
        list.bounds_for_item(0).is_none(),
        "measure the final endpoint"
    );
    measure(&list, &rows, cx);
    update(&view, cx, |view, cx| {
        view.remeasure_disclosures(settled, cx)
    });
    assert!(list.bounds_for_item(0).is_some());
    assert!(list.bounds_for_item(1).is_some());

    // Changing the preference while a file is opening must settle and perform
    // the same final measurement, then stop invalidating stable geometry.
    update(&view, cx, |view, cx| view.toggle(0, true, cx));
    measure(&list, &rows, cx);
    cx.update(|_, cx| prefs::update_visual(cx, |value| value.motion = MotionPreference::Off));
    update(&view, cx, |view, cx| {
        view.remeasure_disclosures(Instant::now(), cx)
    });
    assert!(list.bounds_for_item(0).is_none());
    measure(&list, &rows, cx);
    update(&view, cx, |view, cx| {
        view.remeasure_disclosures(Instant::now(), cx)
    });
    assert!(list.bounds_for_item(0).is_some());
}
