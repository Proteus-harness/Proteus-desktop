use super::*;

#[test]
fn shared_document_reuses_only_the_complete_same_file_bytes() {
    let patch = Arc::new(
        "diff --git a/example.rs b/example.rs\r\n@@ -1 +1 @@\r\n-старое\r\n+новое".to_owned(),
    );
    let supplemental = FileInfo {
        path: "supplemental".into(),
        status: "modified".into(),
        message: None,
    };
    let files = parse_shared(&patch, &[supplemental.clone()]);
    assert_eq!(files, parse(&patch, &[supplemental]));
    assert!(Arc::ptr_eq(files[0].patch.0.as_ref().unwrap(), &patch));
    assert!(files[1].patch.is_empty());
    assert_eq!(Arc::strong_count(&patch), 2);
    let raw = patch.clone();
    drop(patch);
    assert_eq!(files[0].patch.as_str(), raw.as_str());
}

#[test]
fn partial_file_does_not_keep_an_unrelated_document_alive() {
    for patch in [
        "diff --git a/a b/a\n@@ -1 +1 @@\n-old\n+one\ndiff --git a/b b/b\n@@ -0,0 +1 @@\n+two\n",
        "*** Begin Patch\n*** Update File: a\n+one\n*** End Patch\n",
        "*** Update File: a\n+one\n*** End of File\n+two\n",
        "\n\n*** Update File: a\n+one\n",
        "",
    ] {
        let document = Arc::new(patch.to_owned());
        let weak = Arc::downgrade(&document);
        let files = parse_shared(&document, &[]);
        assert_eq!(files, parse(patch, &[]), "{patch:?}");
        assert_eq!(Arc::strong_count(&document), 1, "{patch:?}");
        drop(document);
        assert!(weak.upgrade().is_none(), "{patch:?}");
        assert_eq!(files, parse(patch, &[]));
    }
}

#[test]
fn aligns_replacements_without_losing_unified_order() {
    let input = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -8,3 +8,4 @@ fn main()\n same\n-old\n+new\n+extra\n tail\n";
    let files = parse(input, &[]);
    let file = &files[0];
    assert_eq!(
        (file.path.as_str(), file.added, file.removed),
        ("src/a.rs", 2, 1)
    );
    assert_eq!(file.patch.as_str(), input);
    assert_eq!((file.lines[1].old, file.lines[1].new), (Some(9), None));
    assert_eq!((file.lines[4].old, file.lines[4].new), (Some(10), Some(11)));
    assert_eq!(parsed_indices(file), [1, 2, 3, 4, 5]);
}

#[test]
fn apply_patch_coordinates_are_unknown_and_moves_keep_both_paths() {
    let files = parse(
        "*** Begin Patch\n*** Update File: old.rs\n*** Move to: src/new.rs\n@@ fn main\n-a\n+b\n*** Add File: fresh.rs\n+first\n*** Delete File: gone.rs\n*** End Patch",
        &[],
    );
    assert_eq!(files.len(), 3);
    assert_eq!(files[0].path, "src/new.rs");
    assert_eq!(files[0].old_path.as_deref(), Some("old.rs"));
    assert_eq!((files[0].lines[0].old, files[0].lines[1].new), (None, None));
    assert_eq!(files[1].lines[0].new, Some(1));
    assert_eq!(files[2].status, "deleted");
}

#[test]
fn new_deleted_and_multiple_hunks_number_source_lines() {
    let files = parse(
        "diff --git a/a b/a\nnew file mode 100644\n--- /dev/null\n+++ b/a\n@@ -0,0 +1 @@\n+first\n\\ No newline at end of file\ndiff --git a/b b/b\ndeleted file mode 100644\n--- a/b\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\ndiff --git a/c b/c\n--- a/c\n+++ b/c\n@@ -10 +12 @@\n-x\n+y\n@@ -90 +92 @@\n-z\n+w\n",
        &[],
    );
    assert_eq!(files.len(), 3);
    assert_eq!(files[0].status, "added");
    assert_eq!(files[0].lines[0].new, Some(1));
    assert_eq!((files[0].added, files[0].removed), (1, 0));
    assert_eq!(files[1].path, "b");
    assert_eq!(files[1].status, "deleted");
    assert_eq!(files[2].lines[2].old, Some(90));
    assert_eq!(files[2].lines[3].new, Some(92));
}

#[test]
fn decodes_git_octal_utf8_and_space_paths() {
    let files = parse(
        "diff --git \"a/\\320\\260.txt\" \"b/\\320\\260.txt\"\n--- \"a/\\320\\260.txt\"\n+++ \"b/\\320\\260.txt\"\n@@ -1 +1 @@\n-a\n+b\ndiff --git a/a b.txt b/a b.txt\nBinary files a/a b.txt and b/a b.txt differ\n",
        &[],
    );
    assert_eq!(files[0].path, "а.txt");
    assert_eq!(files[1].path, "a b.txt");
    assert_eq!(files[1].lines[0].text, "Двоичный файл");
}

#[test]
fn git_header_keeps_spaces_in_same_file_binary_and_mode_paths() {
    // Exact form emitted by Git for a directory named "vendor b".
    let mode = concat!(
        "diff --git a/vendor b/assets/build.sh b/vendor b/assets/build.sh\n",
        "old mode 100644\nnew mode 100755\n",
    );
    let binary = concat!(
        "diff --git a/vendor b/assets/picture.bin b/vendor b/assets/picture.bin\n",
        "index 1c179c3..0e04664 100644\n",
        "Binary files a/vendor b/assets/picture.bin and b/vendor b/assets/picture.bin differ\n",
    );
    let expected = ["vendor b/assets/build.sh", "vendor b/assets/picture.bin"];
    let metadata = expected.map(|path| FileInfo {
        path: path.into(),
        status: "modified".into(),
        ..FileInfo::default()
    });
    let files = parse(&[mode, binary].concat(), &metadata);
    assert_eq!(
        files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
        expected,
    );
    assert_eq!(files[0].patch.as_str(), mode);
    assert_eq!(files[1].patch.as_str(), binary);
    assert_eq!(files[1].lines[0].text, "Двоичный файл");
}

#[test]
fn edited_git_rename_keeps_literal_source_and_destination_from_metadata() {
    // The same Git rename with regular and --no-prefix hunk headers.
    for (old_header, new_header) in [
        ("a/a/old.rs", "b/b/renamed.rs"),
        ("a/old.rs", "b/renamed.rs"),
    ] {
        let patch = format!(
            "diff --git {old_header} {new_header}\n\
             similarity index 63%\n\
             rename from a/old.rs\n\
             rename to b/renamed.rs\n\
             index 1111111..2222222 100644\n\
             --- {old_header}\n\
             +++ {new_header}\n\
             @@ -2,3 +2,3 @@\n line 2\n-line 3\n+updated middle line\n line 4\n"
        );
        let info = FileInfo {
            path: "b/renamed.rs".into(),
            status: "renamed".into(),
            ..FileInfo::default()
        };
        let files = parse(&patch, &[info]);
        let [file] = files.as_slice() else {
            panic!("expected one rename card: {files:?}");
        };
        assert_eq!(file.old_path.as_deref(), Some("a/old.rs"));
        assert_eq!(file.path, "b/renamed.rs");
        assert_eq!((file.added, file.removed), (1, 1));
        assert_eq!((file.lines[1].old, file.lines[2].new), (Some(3), Some(3)));
        assert_eq!(file.patch.as_str(), patch);
    }
}

#[test]
fn copy_metadata_supplies_the_exact_destination_in_the_git_header() {
    let patch = concat!(
        "diff --git a/vendor b/original.txt b/vendor b/copy.txt\n",
        "similarity index 100%\n",
        "copy from vendor b/original.txt\n",
        "copy to vendor b/copy.txt\n",
    );
    let files = parse(
        patch,
        &[FileInfo {
            path: "vendor b/copy.txt".into(),
            status: "copied".into(),
            ..FileInfo::default()
        }],
    );
    let [file] = files.as_slice() else {
        panic!("expected one copy card, got {} cards", files.len());
    };
    assert_eq!(file.path, "vendor b/copy.txt");
    assert_eq!(file.status, "copied");
    assert_eq!(file.patch.as_str(), patch);
    assert_eq!(file.lines[1].text, "copy to vendor b/copy.txt");
}

#[test]
fn edited_copies_keep_both_literal_paths_and_one_file_card() {
    let source = "a/old file.rs";
    let destination = "b/copied file.rs";
    // From git diff --cached -C --find-copies-harder, with/without --no-prefix.
    for (old_header, new_header) in [
        (source, destination),
        ("a/a/old file.rs", "b/b/copied file.rs"),
    ] {
        let patch = format!(
            concat!(
                "diff --git {old_header} {new_header}\n",
                "similarity index 96%\n",
                "copy from {source}\n",
                "copy to {destination}\n",
                "index e152aac..d17aaa4 100644\n",
                "--- {old_header}\t\n",
                "+++ {new_header}\t\n",
                "@@ -14,3 +14,3 @@ ordinary older line 13\n",
                " ordinary older line 14\n",
                "-ordinary older line 15\n",
                "+updated middle line\n",
                " ordinary older line 16\n"
            ),
            old_header = old_header,
            new_header = new_header,
            source = source,
            destination = destination,
        );
        for info in [
            vec![],
            vec![FileInfo {
                path: destination.into(),
                status: "copied".into(),
                ..FileInfo::default()
            }],
        ] {
            let files = parse(&patch, &info);
            let [file] = files.as_slice() else {
                panic!("expected one copy card, got {}", files.len());
            };
            assert_eq!(file.path, destination);
            assert_eq!(file.old_path.as_deref(), Some(source));
            assert_eq!(file.status, "copied");
            assert_eq!((file.added, file.removed), (1, 1));
            assert!(
                file.lines
                    .iter()
                    .any(|row| row.kind == Kind::Removed && row.old == Some(15))
            );
            assert!(
                file.lines
                    .iter()
                    .any(|row| row.kind == Kind::Added && row.new == Some(15))
            );
            assert_eq!(file.patch.as_str(), patch);
        }
    }
}

#[test]
fn header_only_diffs_keep_the_destination_without_inventing_a_rename() {
    for (header, expected) in [
        (r#"diff --git "a/old\"name" "b/\320\260.txt""#, "а.txt"),
        ("diff --git a/old name b/./new name", "./new name"),
        ("diff --git a/lone", "lone"),
    ] {
        let files = parse(header, &[]);
        assert_eq!(files[0].path, expected);
        assert_eq!(files[0].old_path, None);
    }
}

#[test]
fn plain_headers_keep_distinct_paths_without_an_envelope() {
    let files = parse("--- a/old name\n+++ b/new name\n", &[]);
    assert_eq!(files[0].path, "new name");
    assert_eq!(files[0].old_path.as_deref(), Some("old name"));
}

#[test]
fn timestamped_unified_headers_preserve_literal_directories_and_file_cards() {
    // GNU diff -u emits an actual path followed by a tab and timestamp.
    // These a/ and b/ directories are not Git's synthetic side prefixes.
    let patch = concat!(
        "--- a/main file.rs\t2026-12-23 09:30:00.000000000 +0300\n",
        "+++ b/main file.rs\t2026-12-23 09:31:00.000000000 +0300\n",
        "@@ -1 +1 @@\n-old\n+new\n",
    );
    let files = parse(
        patch,
        &[FileInfo {
            path: "b/main file.rs".into(),
            status: "modified".into(),
            ..FileInfo::default()
        }],
    );
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "b/main file.rs");
    assert_eq!(files[0].old_path.as_deref(), Some("a/main file.rs"));
    assert_eq!((files[0].added, files[0].removed), (1, 1));
    assert_eq!(files[0].patch.as_str(), patch);
}

#[test]
fn binary_oversized_and_empty_files_remain_visible() {
    let info = [
        FileInfo {
            path: "picture.png".into(),
            status: "added".into(),
            message: Some("Двоичный файл".into()),
        },
        FileInfo {
            path: "huge.txt".into(),
            message: Some("Diff превышает предел 512 КБ".into()),
            ..FileInfo::default()
        },
    ];
    let files = parse("", &info);
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].lines[0].text, "Двоичный файл");
    assert_eq!(files[1].lines[0].text, "Diff превышает предел 512 КБ");
    assert!(parse("", &[]).is_empty());
}

#[test]
fn repeated_metadata_keeps_first_card_and_note_but_last_nonempty_status() {
    let patch = "diff --git a/a b/a\ndiff --git a/a b/a\n";
    let meta = |path: &str, status: &str, message: Option<&str>| FileInfo {
        path: path.into(),
        status: status.into(),
        message: message.map(str::to_owned),
    };
    for extra in [0, 256] {
        let mut info = vec![meta("a", "added", Some("first")), meta("z", "", None)];
        info.extend((0..extra).map(|i| meta(&format!("other-{i}"), "", None)));
        info.extend([
            meta("z", "conflict", Some("second")),
            meta("a", "modified", Some("ignored")),
            meta("a", "", None),
        ]);
        let files = parse(patch, &info);
        assert_eq!(files.len(), 3 + extra);
        assert_eq!(files[0].status, "modified");
        assert_eq!(files[0].lines[0].text, "first");
        assert!(files[1].status.is_empty());
        assert_eq!(files[2].path, "z");
        assert_eq!(files[2].status, "conflict");
        assert_eq!(files[2].lines[0].text, "second");
    }
}

#[test]
fn metadata_merges_without_duplicating_files() {
    let files = parse(
        "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-x\n+y\n",
        &[FileInfo {
            path: "a".into(),
            status: "conflict".into(),
            message: None,
        }],
    );
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].status, "conflict");
}

#[test]
fn missing_newline_metadata_does_not_split_a_replacement() {
    let input = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-old\n\\ No newline at end of file\n+new\n\\ No newline at end of file\n";
    let files = parse(input, &[]);
    let file = &files[0];
    assert_eq!(file.patch.as_str(), input);
    assert_eq!(parsed_indices(file), [1, 2]);
    assert!(file.lines[0].no_newline);
    assert!(file.lines[1].no_newline);
    assert_eq!((file.lines[0].old, file.lines[1].new), (Some(1), Some(1)));
}

#[test]
fn plain_unified_files_are_separate_and_header_like_source_is_content() {
    let input = "--- a/first.txt\n+++ b/first.txt\n@@ -1,2 +1,2 @@\n--- source\n+++ source\n-old\n+new\n--- a/second.txt\n+++ b/second.txt\n@@ -8 +9 @@\n-before\n+after\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+created\n--- a/gone.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-deleted\n";
    let files = parse(input, &[]);
    assert_eq!(files.len(), 4);
    assert_eq!(
        files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
        ["first.txt", "second.txt", "new.txt", "gone.txt"]
    );
    assert_eq!(files[0].lines[0].text, "-- source");
    assert_eq!(files[0].lines[1].text, "++ source");
    assert_eq!((files[0].added, files[0].removed), (2, 2));
    assert_eq!(
        (files[1].lines[0].old, files[1].lines[1].new),
        (Some(8), Some(9))
    );
    assert_eq!(files[2].status, "added");
    assert_eq!(files[3].status, "deleted");
    assert_eq!(
        files.iter().map(|f| f.patch.as_str()).collect::<String>(),
        input
    );
}

#[test]
fn git_without_artificial_prefixes_keeps_real_a_and_b_directories() {
    let patch = concat!(
        "diff --git a/nested/source.txt a/nested/source.txt\n",
        "index 3367afd..3e75765 100644\n",
        "--- a/nested/source.txt\n+++ a/nested/source.txt\n",
        "@@ -1 +1 @@\n-old\n+new\n",
        "diff --git b/nested/logo.bin b/nested/logo.bin\n",
        "Binary files b/nested/logo.bin and b/nested/logo.bin differ\n",
    );
    let expected = ["a/nested/source.txt", "b/nested/logo.bin"];
    let meta = expected.map(|path| FileInfo {
        path: path.into(),
        ..FileInfo::default()
    });
    let files = parse(patch, &meta);
    assert_eq!(
        files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        expected
    );
    assert!(files.iter().all(|file| file.old_path.is_none()));
    assert_eq!(files[0].lines[0].old, Some(1));
    assert_eq!(files[1].lines[0].kind, Kind::Note);
}

#[test]
fn metadata_without_a_patch_does_not_claim_to_know_the_contents() {
    let raw = "diff --git a/empty.txt b/empty.txt\nnew file mode 100644\n";
    for status in ["added", "untracked", "modified", "renamed", "conflict", ""] {
        let info = FileInfo {
            path: "other.txt".into(),
            status: status.into(),
            message: None,
        };
        let files = parse(raw, &[info]);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].lines[0].text, "Пустой файл");
        assert_eq!(files[0].patch.as_str(), raw);
        let card = &files[1];
        assert_eq!(
            card.lines[0].text, "Текст изменений не предоставлен",
            "{status:?}"
        );
        assert_eq!(card.status, status);
        assert_eq!(parsed_indices(card), [0]);
        assert_eq!(parsed_indices(card), [0]);
        assert!(card.patch.is_empty());
    }
}

#[test]
fn git_control_escapes_merge_file_metadata() {
    for (escape, decoded) in [
        ("a", '\u{7}'),
        ("b", '\u{8}'),
        ("v", '\u{b}'),
        ("f", '\u{c}'),
    ] {
        let expected = format!("name{decoded}.txt");
        let patch = format!(
            "diff --git \"a/name\\{escape}.txt\" \"b/name\\{escape}.txt\"\n--- \"a/name\\{escape}.txt\"\n+++ \"b/name\\{escape}.txt\"\n@@ -1 +1 @@\n-old\n+new\n"
        );
        let files = parse(
            &patch,
            &[FileInfo {
                path: expected.clone(),
                status: "modified".into(),
                message: None,
            }],
        );
        assert_eq!(files.len(), 1, "escape {escape}: duplicate file card");
        assert_eq!(files[0].path, expected);
        assert_eq!(files[0].patch.as_str(), patch);
        assert_eq!((files[0].added, files[0].removed), (1, 1));
    }
}

#[test]
fn git_binary_body_is_copyable_without_becoming_display_rows() {
    // Git's literal patch for adding a two-by-two PNG.
    let image = r#"diff --git a/after/tile.png b/after/tile.png
new file mode 100644
index 0000000000000000000000000000000000000000..26abf04982d6d6afd6f8a8e34d2f2b3672ffbd08
GIT binary patch
literal 73
zcmeAS@N?(olHy`uVBq!ia0vp^Od!kwBL7~QRScvAJY5_^D&{2bxGBx=!Xv=NVBEwm
UnkiN?7bwTz>FVdQ&MBb@0RKb}>i_@%

literal 0
HcmV?d00001

"#;
    let text = "diff --git a/name b/name\n--- a/name\n+++ b/name\n@@ -1 +1 @@\n-old\n+new\n";
    let files = parse(&format!("{image}{text}"), &[]);
    assert_eq!(files.len(), 2);
    let file = &files[0];
    assert_eq!(file.path, "after/tile.png");
    assert_eq!(file.status, "added");
    assert_eq!(file.patch.as_str(), image);
    assert_eq!((file.added, file.removed), (0, 0));
    assert_eq!(parsed_indices(file), [0]);
    assert_eq!(parsed_indices(file), [0]);
    assert_eq!(file.lines[0].kind, Kind::Note);
    assert_eq!(file.lines[0].text, "Двоичный файл");
    assert_eq!(files[1].patch.as_str(), text);
    assert_eq!((files[1].added, files[1].removed), (1, 1));

    // A finished binary record must not hide unrelated annotations.
    let footer = "-- \n2.52.0\n";
    let with_footer = format!("{image}{footer}");
    let file = &parse(&with_footer, &[])[0];
    assert_eq!(file.patch.as_str(), with_footer);
    assert_eq!(
        file.lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>(),
        ["Двоичный файл", "-- ", "2.52.0"]
    );
}

#[test]
fn clipboard_omits_separate_and_contiguous_gaps_without_changing_rows() {
    let prefix = "*** Update File: a\r\n+α\r\n";
    let gap = "*** End of File\r\n*** End of File\n";
    let middle = "+β\r\n";
    let tail = "+γ";
    for second_gap in ["", "*** End of File\r\n"] {
        let source = [prefix, gap, middle, second_gap, tail].concat();
        let file = parse(&source, &[]).remove(0);
        assert_eq!(file.patch.as_str(), [prefix, middle, tail].concat());
        assert_eq!(
            file.lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            ["α", "β", "γ"]
        );
    }
}

#[test]
fn clipboard_retains_exact_file_bytes_but_omits_patch_markers() {
    let input = "\n*** Begin Patch\r\n*** Update File: a\n+α\r\n*** End of File\n+β\n*** Add File: b\n+γ\n*** End Patch";
    let files = parse(input, &[]);
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].patch.as_str(), "*** Update File: a\n+α\r\n+β\n");
    assert_eq!(files[1].patch.as_str(), "*** Add File: b\n+γ\n");
}

#[test]
fn interleaved_edits_preserve_source_order_across_anchors() {
    let patch =
        "*** Update File: a\n+a\n+b\n-x\n+c\n-y\n context\n-old\n@@ next\n+new\nnotice\n-other\n";
    let file = &parse(patch, &[])[0];
    assert_eq!(parsed_indices(file), [0, 1, 2, 3, 4, 5, 6, 8, 9, 10]);
    assert_eq!((file.added, file.removed), (4, 4));
    assert_eq!(file.lines[8].kind, Kind::Note);
}

fn parsed_indices(file: &File) -> Vec<usize> {
    (0..file.lines.len())
        .map(|row| file.parsed_index(row))
        .collect()
}

#[test]
fn invisible_hunks_keep_source_order_and_metadata_rules_without_display_rows() {
    let raw =
        "*** Update File: x.rs\n+a\n@@ one\n@@ two\n\\ No newline at end of file\n-b\n@@ last";
    let file = &parse(raw, &[])[0];
    assert_eq!(file.patch.as_str(), raw);
    assert_eq!(parsed_indices(file), [0, 3, 4]);
    assert_eq!(
        file.syntax_rows()
            .map(|row| row.map(|(at, _)| at))
            .collect::<Vec<_>>(),
        [Some(0), None, None, Some(1), Some(2), None],
    );
    assert!(!file.lines[0].no_newline);
    assert_eq!(file.lines[1].kind, Kind::Note);

    let info = FileInfo {
        path: "x.rs".into(),
        status: "modified".into(),
        message: Some("not a row".into()),
    };
    let raw = "diff --git a/x.rs b/x.rs\n@@ heading";
    let only_hunk = &parse(raw, &[info])[0];
    assert_eq!(only_hunk.patch.as_str(), raw);
    assert_eq!(only_hunk.status, "modified");
    assert!(only_hunk.lines.is_empty());
    assert_eq!(
        only_hunk
            .syntax_rows()
            .map(|row| row.map(|(at, _)| at))
            .collect::<Vec<_>>(),
        [None]
    );
}

#[test]
fn statistics_follow_only_visible_source_edits() {
    let patch = "\
diff --git a/a b/a\r\n\
--- a/a\r\n\
+++ b/a\r\n\
@@ -1,2 +1,3 @@\r\n\
--- original\r\n\
+++ changed\r\n\
+extra\r\n\
 same\r\n\
\\ No newline at end of file\r\n\
diff --git a/b b/b\r\n\
GIT binary patch\r\n\
literal 4\r\n\
+encoded\r\n\
-encoded\r\n\
\r\n\
*** Add File: c\r\n\
+new\r\n\
*** End Patch\r\n";
    let info = [FileInfo {
        path: "extra".into(),
        message: Some("+not a source edit".into()),
        ..FileInfo::default()
    }];
    let files = parse(patch, &info);
    assert_eq!(
        files
            .iter()
            .map(|file| (file.path.as_str(), file.added, file.removed))
            .collect::<Vec<_>>(),
        [("a", 2, 1), ("b", 0, 0), ("c", 1, 0), ("extra", 0, 0)]
    );
    for file in files {
        assert_eq!(
            file.added,
            file.lines
                .iter()
                .filter(|line| line.kind == Kind::Added)
                .count()
        );
        assert_eq!(
            file.removed,
            file.lines
                .iter()
                .filter(|line| line.kind == Kind::Removed)
                .count()
        );
    }
}

#[test]
fn completed_unified_counts_do_not_number_the_format_patch_signature() {
    let block = concat!(
        "diff --git a/sample.txt b/sample.txt\n",
        "--- a/sample.txt\n+++ b/sample.txt\n",
        "@@ -10 +10,2 @@\n",
        "-- \n",
        "+new\n+extra\n",
        "-- \nGit signature\n",
    );
    let files = parse(block, &[]);
    let file = &files[0];
    assert_eq!(file.patch.as_str(), block);
    assert_eq!((file.added, file.removed), (2, 1));
    assert_eq!(
        (
            file.lines[0].kind,
            file.lines[0].text.as_str(),
            file.lines[0].old
        ),
        (Kind::Removed, "- ", Some(10))
    );
    assert_eq!((file.lines[1].new, file.lines[2].new), (Some(10), Some(11)));
    let footer = &file.lines[3];
    assert_eq!(
        (footer.kind, footer.text.as_str(), footer.old, footer.new),
        (Kind::Note, "-- ", None, None)
    );
}

#[test]
fn apply_patch_with_unknown_counts_keeps_delimiter_like_source() {
    let files = parse("*** Update File: item.txt\n@@ heading\n-- \n+next\n", &[]);
    let file = &files[0];
    assert_eq!((file.added, file.removed), (1, 1));
    assert_eq!(
        (file.lines[0].kind, file.lines[0].old),
        (Kind::Removed, None)
    );
    assert_eq!(file.lines[0].text, "- ");
}

#[test]
fn recursive_gnu_diff_keeps_each_command_with_its_own_clipboard_block() {
    // GNU diff -ru emits a command line before *each* unified file block.
    let first = concat!(
        "diff -ru a/a.txt b/a.txt\n",
        "--- a/a.txt\t2026-12-23 08:20:00.000000000 +0000\n",
        "+++ b/a.txt\t2026-12-23 08:20:00.000000000 +0000\n",
        "@@ -1 +1 @@\n-first\n+second\n",
    );
    let second = concat!(
        "diff -ru a/b.txt b/b.txt\n",
        "--- a/b.txt\t2026-12-23 08:20:00.000000000 +0000\n",
        "+++ b/b.txt\t2026-12-23 08:20:00.000000000 +0000\n",
        "@@ -1 +1 @@\n-third\n+fourth\n",
    );
    let files = parse(&[first, second].concat(), &[]);
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].patch.as_str(), first);
    assert_eq!(files[1].patch.as_str(), second);
    for (file, name) in files.iter().zip(["a.txt", "b.txt"]) {
        assert_eq!(file.old_path.as_deref(), Some(format!("a/{name}").as_str()));
        assert_eq!(file.path, format!("b/{name}"));
        assert_eq!((file.added, file.removed, file.lines.len()), (1, 1, 2));
    }
}

#[test]
fn source_header_is_preserved_only_when_the_final_destination_differs() {
    let patch = concat!(
        "diff --git \"a/src/file with space.rs\" \"b/src/file with space.rs\"\r\n",
        "--- \"a/src/file with space.rs\"\r\n",
        "+++ \"b/src/file with space.rs\"\r\n",
        "@@ -1 +1 @@\r\n-before\r\n+after\r\n",
        "diff --git a/head.rs b/header.rs\r\n",
        "--- a/actual-old.rs\r\n",
        "+++ b/actual-new.rs\r\n",
        "@@ -1 +1 @@\r\n-a\r\n+b",
    );
    let files = parse(patch, &[]);
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].path, "src/file with space.rs");
    assert_eq!(files[0].old_path, None);
    assert_eq!(files[1].path, "actual-new.rs");
    assert_eq!(files[1].old_path.as_deref(), Some("actual-old.rs"));
    assert_eq!(
        files
            .iter()
            .map(|file| file.patch.as_str())
            .collect::<String>(),
        patch,
    );
}

#[test]
fn decoded_source_can_name_a_deletion_and_never_leaks_into_the_next_file() {
    let patch = concat!(
        "diff --git a/placeholder.txt b/placeholder.txt\n",
        "deleted file mode 100644\n",
        "--- \"a/\\320\\260.txt\"\n+++ /dev/null\n@@ -1 +0,0 @@\n-old\n",
        "diff --git a/untitled b/untitled\n+++ /dev/null\n",
        "diff --git a/live b/live\n--- a/live\n+++ b/live\n",
    );
    let files = parse(patch, &[]);
    assert_eq!(files.len(), 3);
    assert_eq!(files[0].path, "а.txt");
    assert_eq!(files[0].old_path, None);
    assert_eq!(files[0].status, "deleted");
    assert_eq!(files[1].path, "Changes");
    assert_eq!(files[1].old_path, None);
    assert_eq!(files[2].path, "live");
    assert_eq!(files[2].old_path, None);
}

#[test]
fn explicit_encoded_copy_replaces_an_earlier_plain_source_header() {
    let patch = concat!(
        "diff --git \"a/initial path\" \"b/initial path\"\n",
        "--- a/unused source\n",
        "copy from \"a/\\321\\224.txt\"\n",
        "copy to \"b/\\320\\260.txt\"\n",
        "--- a/still-unused\n",
        "+++ b/irrelevant\n",
        "@@ -1 +1 @@\n-original\n+changed\n",
    );
    let files = parse_shared(&Arc::new(patch.to_owned()), &[]);
    let file = &files[0];
    assert_eq!(file.old_path.as_deref(), Some("a/є.txt"));
    assert_eq!(file.path, "b/а.txt");
    assert_eq!(file.status, "copied");
    assert_eq!(file.patch.as_str(), patch);
}
