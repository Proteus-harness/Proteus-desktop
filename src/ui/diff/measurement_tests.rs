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
    assert!(
        list.bounds_for_item(1).is_some(),
        "unrelated row stays measured"
    );

    measure(&list, &rows, cx);
    let settled = Instant::now() + Duration::from_secs(60);
    update(&view, cx, |view, cx| {
        view.remeasure_disclosures(settled, cx)
    });
    assert!(
        list.bounds_for_item(0).is_none(),
        "measure the final endpoint"
    );
    assert!(list.bounds_for_item(1).is_some());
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

/// A viewport mask inside a retained list row is not the full file. Scroll
/// using consecutive real window frames to exercise layer promotion and reuse.
#[::core::prelude::v1::test]
fn a_long_document_paints_lines_beyond_its_first_viewport_in_both_directions() {
    use ::gpui::AppContext as _;
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::init(cx);
        prefs::init_in_memory(cx);
    });
    let mut patch =
        "diff --git a/test.txt b/test.txt\n--- a/test.txt\n+++ b/test.txt\n@@ -0,0 +1,2000 @@\n"
            .to_owned();
    for index in 0..2000 {
        patch.push_str(&format!("+sample line {index:05}\n"));
    }
    let window = app.open_window(size(px(660.), px(420.)), |window, cx| {
        prefs::initialize_visual_window(window, cx);
        window.set_view_retention(true);
        window.set_scroll_layers(true);
        DiffView::new(Arc::new(patch), Vec::new(), cx)
    });
    let list = window
        .update(&mut app, |root, window, _| {
            window.activate_window();
            root.list.clone().unwrap()
        })
        .unwrap();
    app.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
        .unwrap();
    let mut samples = Vec::new();
    for delta in [
        5., 5., 5., 5., 5., 5., 25., 125., 155., 150., 234., 563., 1234., 120., -320., -550.,
        -600., -790.,
    ] {
        list.scroll_by(px(delta));
        app.update_window(window.into(), |root, window, cx| {
            list.notify_scrolled(root.entity_id(), window, cx);
        })
        .unwrap();
        let sample = app
            .update_window(window.into(), |_, window, cx| {
                let count = window
                    .painted_quads()
                    .iter()
                    .filter(|quad| {
                        quad.border_color == cx.theme().success
                            && quad
                                .bounds
                                .intersect(&quad.content_mask.bounds)
                                .size
                                .height
                                .0
                                > 0.
                    })
                    .count();
                let stats = window.layout_stats();
                (
                    list.logical_scroll_top().offset_in_item,
                    count,
                    stats.layer_frames_composited,
                    stats.layer_frames_repainted,
                )
            })
            .unwrap();
        samples.push(sample);
    }
    assert!(
        samples[12].0 > px(2200.),
        "scroll did not reach sample rows: {samples:?}"
    );
    assert!(
        samples.iter().all(|sample| sample.1 >= 15),
        "missing visible source rows: {samples:?}"
    );
}

#[::core::prelude::v1::test]
fn syntax_is_lazy_for_unseen_files_and_rebuilds_after_parking() {
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::init(cx);
        prefs::init_in_memory(cx);
    });
    let cx = app.add_empty_window();
    cx.update(|window, cx| prefs::initialize_visual_window(window, cx));
    let patch = (0..40).map(|i| format!(
        "diff --git a/{i}.rs b/{i}.rs\n--- a/{i}.rs\n+++ b/{i}.rs\n@@ -1 +1 @@\n-old\n+new\n"
    )).collect::<String>();
    for embedded in [false, true] {
        let view = cx.update(|_, cx| {
            cx.new(|cx| {
                if embedded {
                    DiffView::embedded(&patch, Vec::new(), cx)
                } else {
                    DiffView::new(Arc::new(patch.clone()), Vec::new(), cx)
                }
            })
        });
        let ready = |view: &DiffView, _: &App| {
            view.syntax
                .iter()
                .filter(|slot| slot.ready.get().is_some())
                .count()
        };
        assert_eq!(view.read_with(cx, ready), 0);
        for _ in 0..2 {
            cx.draw(point(px(0.), px(0.)), size(px(600.), px(350.)), |_, _| {
                div()
                    .size_full()
                    .overflow_hidden()
                    .child(view.clone())
                    .into_any_element()
            });
            let count = view.read_with(cx, ready);
            assert!(
                (1..40).contains(&count),
                "initialized {count} files, embedded={embedded}"
            );
            let old = view.read_with(cx, |view, _| Rc::downgrade(&view.syntax[0]));
            cx.draw(point(px(0.), px(0.)), size(px(600.), px(350.)), |_, _| {
                div().size_full().into_any_element()
            });
            update(&view, cx, |view, _| view.release_syntax());
            assert_eq!(view.read_with(cx, ready), 0);
            assert!(old.upgrade().is_none());
        }
    }
}

#[::core::prelude::v1::test]
fn large_diff_paints_plain_then_matches_synchronous_colors_and_drops_stale_work() {
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::init(cx);
        prefs::init_in_memory(cx);
    });
    let cx = app.add_empty_window();
    let patch = format!(
        "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -0,0 +1,600 @@\n{}",
        "+let x = 123;\n".repeat(600)
    );
    let view = cx.update(|_, cx| cx.new(|cx| DiffView::embedded(&patch, Vec::new(), cx)));
    let request = |cx: &mut ::gpui::VisualTestContext| {
        update(&view, cx, |view, cx| {
            let entry = &view.syntax[0];
            assert!(
                entry
                    .visible(&view.files[0], cx.entity_id(), cx)
                    .line(0, false)
                    .next()
                    .is_none()
            );
            assert!(entry.started());
            Rc::downgrade(entry)
        })
    };
    let stale = request(cx);
    update(&view, cx, |view, _| view.release_syntax());
    assert!(stale.upgrade().is_none());
    let current = request(cx);
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        let entry = current.upgrade().unwrap();
        let ready = entry.ready.get().unwrap();
        let expected = syntax::Syntax::new(&view.files[0], &view.syntax_theme);
        for i in [0, 258, 599] {
            assert!(ready.line(i, false).eq(expected.line(i, false)));
            assert!(ready.line(i, false).any(|(_, style)| style.color.is_some()));
        }
    });
}

#[::core::prelude::v1::test]
fn pending_width_keeps_horizontal_scroll_until_the_new_extent_is_known() {
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::init(cx);
        prefs::init_in_memory(cx);
    });
    let cx = app.add_empty_window();
    cx.update(|window, cx| prefs::initialize_visual_window(window, cx));
    let patch = |rows, width| {
        format!(
            "*** Begin Patch\n*** Add File: demo.txt\n{}+{}\n*** End Patch\n",
            "+x\n".repeat(rows),
            "w".repeat(width)
        )
    };
    let view = cx.update(|_, cx| cx.new(|cx| DiffView::embedded(&patch(1, 250), Vec::new(), cx)));
    let draw = |cx: &mut ::gpui::VisualTestContext| {
        cx.draw(point(px(0.), px(0.)), size(px(600.), px(350.)), |_, _| {
            div()
                .size_full()
                .overflow_hidden()
                .child(view.clone())
                .into_any_element()
        });
    };
    draw(cx);
    let handle = view.read_with(cx, |view, _| view.handles[0].0.clone());
    assert!(handle.max_offset().x > px(100.));
    handle.set_offset(point(px(-100.), px(0.)));
    for (width, expected) in [(300, -100.), (1, 0.)] {
        update(&view, cx, |view, cx| {
            view.set_patch(&patch(513, width), &[], cx)
        });
        draw(cx);
        assert_eq!(handle.offset().x, px(-100.));
        cx.run_until_parked();
        draw(cx);
        assert_eq!(handle.offset().x, px(expected));
    }
}

#[::core::prelude::v1::test]
fn wide_diff_measurement_handles_replacement_and_matches_the_window_shaper() {
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::init(cx);
        prefs::init_in_memory(cx);
    });
    let cx = app.add_empty_window();
    cx.update(|window, cx| prefs::initialize_visual_window(window, cx));
    let patch = |width| {
        format!(
            "*** Begin Patch\n*** Add File: demo.rs\n{}+\tкириллица{}\n*** End Patch\n",
            "+x\n".repeat(513),
            "字".repeat(width)
        )
    };
    let view = cx.update(|window, cx| {
        cx.new(|cx| {
            let mut view = DiffView::embedded(&patch(90), Vec::new(), cx);
            assert!(!view.measure_widths(Font::default(), px(12.), window, cx));
            view.set_patch(&patch(18), &[], cx);
            assert!(!view.measure_widths(Font::default(), px(14.), window, cx));
            view
        })
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            let font = Font::default();
            let size = px(14.);
            let expected = view.files[0]
                .lines
                .iter()
                .map(|line| {
                    let text: SharedString = syntax::expand_tabs(&line.text).into();
                    let run = TextRun {
                        len: text.len(),
                        font: font.clone(),
                        color: cx.theme().foreground.into(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    window
                        .text_system()
                        .shape_line(text, size, &[run], None)
                        .width()
                })
                .fold(px(0.), |a, b| a.max(b));
            assert_eq!(view.measured.get(0), expected);
            assert!(!view.measure_widths(font, size, window, cx));
        })
    });
}

#[::core::prelude::v1::test]
fn retained_file_disclosure_follows_its_path_not_the_old_visible_index() {
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::init(cx);
        prefs::init_in_memory(cx);
    });
    let cx = app.add_empty_window();
    cx.update(|window, cx| prefs::initialize_visual_window(window, cx));
    let patch = |paths: &[&str]| {
        Arc::new(
            paths
                .iter()
                .map(|path| format!("diff --git a/{path} b/{path}\n@@ -1 +1 @@\n-old\n+new\n"))
                .collect::<String>(),
        )
    };
    let view =
        cx.update(|_, cx| cx.new(|cx| DiffView::new(patch(&["a.rs", "b.rs"]), Vec::new(), cx)));

    update(&view, cx, |view, cx| {
        let drawn_file = view.files[0].clone();
        view.set_document_patch(&patch(&["b.rs", "a.rs"]), &[], cx);
        view.toggle_drawn_file(0, &drawn_file.path, false, cx);
        assert!(view.folded.contains("a.rs"));
        assert!(!view.folded.contains("b.rs"));

        view.set_document_patch(&patch(&["b.rs"]), &[], cx);
        view.toggle_drawn_file(0, &drawn_file.path, false, cx);
        assert!(view.folded.is_empty());
    });
}

/// A changed middle cannot shrink a maximum still witnessed by an unchanged
/// prefix/suffix row. Compare the real background shaper against a fresh
/// full foreground measurement, including tab and newline marker handling.
#[::core::prelude::v1::test]
fn a_single_file_document_measures_only_changed_rows_with_a_surviving_width_witness() {
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::init(cx);
        prefs::init_in_memory(cx);
    });
    let cx = app.add_empty_window();
    cx.update(|window, cx| prefs::initialize_visual_window(window, cx));
    let patch = |rows: &[String], no_newline: bool| {
        let mut raw = format!(
            "diff --git a/demo.rs b/demo.rs\n--- /dev/null\n+++ b/demo.rs\n@@ -0,0 +1,{} @@\n",
            rows.len()
        );
        for row in rows {
            raw.push('+');
            raw.push_str(row);
            raw.push('\n');
        }
        if no_newline {
            raw.push_str("\\ No newline at end of file\n");
        }
        Arc::new(raw)
    };
    let mut rows: Vec<_> = (0..1024).map(|i| format!("sample line {i:04}")).collect();
    // Ensure the widest row has no comparable-width competitors.
    rows[900] = "w".repeat(300);
    let font = Font::default();
    let size = px(12.);
    let view = cx.update(|window, cx| {
        cx.new(|cx| {
            let mut view = DiffView::new(patch(&rows, false), Vec::new(), cx);
            assert!(!view.measure_widths(font.clone(), size, window, cx));
            view
        })
    });
    let settle = |cx: &mut ::gpui::VisualTestContext, size: Pixels| {
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                let expected = view.files[0]
                    .lines
                    .iter()
                    .map(|line| {
                        let mut text = syntax::expand_tabs(&line.text);
                        if line.no_newline {
                            text.to_mut().push_str("  Нет перевода строки");
                        }
                        let text: SharedString = text.into();
                        let run = TextRun {
                            len: text.len(),
                            font: font.clone(),
                            color: cx.theme().foreground.into(),
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        window
                            .text_system()
                            .shape_line(text, size, &[run], None)
                            .width()
                    })
                    .fold(px(0.), |a, b| a.max(b));
                assert_eq!(view.measured.get(0), expected);
                assert!(!view.measure_widths(font.clone(), size, window, cx));
            });
        });
    };
    settle(cx, size);
    rows[512] = "новая\tстрока".into();
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.set_document_patch(&patch(&rows, false), &[], cx);
            assert_eq!(view.measured.partial_rows(), Some(512..513));
            assert!(!view.measure_widths(font.clone(), size, window, cx));
        });
    });
    settle(cx, size);

    // An insertion shifts the winning suffix row. The inserted row may grow
    // the width and becomes the next witness.
    rows.insert(10, "w".repeat(600));
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.set_document_patch(&patch(&rows, false), &[], cx);
            assert_eq!(view.measured.partial_rows(), Some(10..11));
            assert!(!view.measure_widths(font.clone(), size, window, cx));
        });
    });
    settle(cx, size);

    // The winning row disappears: complete remeasurement is required.
    rows.remove(10);
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.set_document_patch(&patch(&rows, false), &[], cx);
            assert_eq!(view.measured.partial_rows(), None);
            assert!(!view.measure_widths(font.clone(), size, window, cx));
        });
    });
    settle(cx, size);

    // A changed no-newline marker belongs to the changed middle even when
    // the final displayed source text is otherwise byte-identical.
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.set_document_patch(&patch(&rows, true), &[], cx);
            assert_eq!(view.measured.partial_rows(), Some(1023..1024));
            assert!(!view.measure_widths(font.clone(), size, window, cx));
            // A second edit arrives before the partial task finishes.
            rows[100] = "changed during measurement".into();
            view.set_document_patch(&patch(&rows, true), &[], cx);
            assert_eq!(view.measured.partial_rows(), None);
            assert!(!view.measure_widths(font.clone(), size, window, cx));
        });
    });
    settle(cx, size);

    rows[20] = "changed during font update".into();
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.set_document_patch(&patch(&rows, true), &[], cx);
            assert_eq!(view.measured.partial_rows(), Some(20..21));
            assert!(!view.measure_widths(font.clone(), px(14.), window, cx));
            assert_eq!(view.measured.partial_rows(), None);
        });
    });
    settle(cx, px(14.));
}
