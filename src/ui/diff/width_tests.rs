use super::*;

fn patch(path: &str, added: &str) -> String {
    format!(
        "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-old\n+{added}\n"
    )
}

#[::core::prelude::v1::test]
fn copy_all_shares_only_an_exact_file_block() {
    let raw = patch("a.txt", "новая строка");
    let files = PatchInput::Embedded(&raw).files(&[]);
    let shared = PatchSource::embedded(&raw, &files);
    assert!(std::ptr::eq(
        shared.as_str().as_ref(),
        files[0].patch.as_str()
    ));
    for input in [format!("\n{raw}"), format!("{raw}{raw}")] {
        let files = PatchInput::Embedded(&input).files(&[]);
        assert_eq!(PatchSource::embedded(&input, &files).as_str(), input);
    }
    drop(files);
    assert_eq!(shared.as_str(), raw);
}

/// Test the production update_patch wiring separately from OS font metrics.
/// Distinct deterministic widths expose stale values after a move/change.
#[::core::prelude::v1::test]
fn diff_width_cache_patch_updates_measure_only_changed_files() {
    let app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::init(cx);
        prefs::init_in_memory(cx);
        let a = patch("a.txt", "one");
        let b = patch("b.txt", "longer second line");
        let changed_b = patch("b.txt", "a much longer changed second line");
        let c = patch("c.txt", "a third file");
        let original = Arc::new(format!("{a}{b}{c}"));
        let font = Font::default();
        let size = px(12.);
        let width = |file: &File| px(file.patch.as_str().len() as f32);

        for embedded in [false, true] {
            let view = cx.new(|cx| {
                if embedded {
                    DiffView::embedded(original.as_str(), Vec::new(), cx)
                } else {
                    DiffView::new(original.clone(), Vec::new(), cx)
                }
            });
            view.update(cx, |view, cx| {
                let mut measured = Vec::new();
                assert!(view.measured.measure(&font, size, &view.files, |file| {
                    measured.push(file.path.clone());
                    width(file)
                }));
                assert_eq!(measured, ["a.txt", "b.txt", "c.txt"]);
                let before: Vec<_> = (0..3).map(|index| view.measured.get(index)).collect();

                view.set_patch(&format!("{c}{a}{changed_b}"), &[], cx);
                assert_eq!(view.measured.get(0), before[2]);
                assert_eq!(view.measured.get(1), before[0]);
                assert_eq!(view.measured.get(2), px(0.));
                measured.clear();
                assert!(view.measured.measure(&font, size, &view.files, |file| {
                    measured.push(file.path.clone());
                    width(file)
                }));
                assert_eq!(measured, ["b.txt"]);
                for (index, file) in view.files.iter().enumerate() {
                    assert_eq!(view.measured.get(index), width(file));
                }

                // Document and embedded setters share the same update path.
                // A removal and reorder must not shape either retained file.
                view.set_document_patch(&Arc::new(format!("{a}{c}")), &[], cx);
                assert_eq!(view.measured.get(0), before[0]);
                assert_eq!(view.measured.get(1), before[2]);
                assert!(!view.measured.measure(&font, size, &view.files, |_| {
                    panic!("unchanged files should retain their widths")
                }));
            });
        }
    });
}
