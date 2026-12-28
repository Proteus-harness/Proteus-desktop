use serde_json::json;

use super::*;

fn subject_key<'a>(name: &str, args: &'a Value) -> Option<&'a str> {
    subject(name, args).map(|(key, value)| {
        assert!(std::ptr::eq(value, &args[key]));
        key
    })
}

#[test]
fn known_tools_name_the_action_and_its_subject() {
    let args = json!({"cmd": "ls -la", "max_output_tokens": 400});
    let key = subject_key("exec_command", &args);
    assert_eq!(display_name("exec_command"), "exec_command");
    assert_eq!(display_name("shell"), "shell");
    assert_eq!(display_name("write_stdin"), "write_stdin");
    assert_eq!(subject_key("shell", &args), Some("cmd"));
    assert_eq!(key, Some("cmd"));
    assert_eq!(args[key.unwrap()], "ls -la");
    assert_eq!(
        other_args(
            &json!({"workdir": "/w", "cmd": "ls", "max_output_tokens": 400, "skip": null, "justification": "j"}),
            key
        )
        .collect::<Vec<_>>(),
        vec![
            ("justification", ArgumentValue::Inline("j".into())),
            ("workdir", ArgumentValue::Inline("/w".into()))
        ]
    );
    let files = json!({"paths": ["a.rs", "b.rs", "c.rs"]});
    assert_eq!(subject_key("read_many_files", &files), Some("paths"));
    assert_eq!(
        path_list_preview("read_many_files", &files).as_deref(),
        Some("\"a.rs\"\n\"b.rs\"\n\"c.rs\"")
    );
    assert_eq!(subject_key("git_status", &json!({"path": "unused"})), None);
}

#[test]
fn subjects_retain_multiline_unicode_and_reject_blank_values() {
    let prefix = "я🦀".repeat(149);
    let tail = "\r\n\n\u{2002}  \r\n  🦀 done  \r\nignored";
    let cmd = format!(" \t{prefix}{tail}");
    let args = json!({"cmd": cmd});
    for name in ["exec_command", "external"] {
        let key = subject_key(name, &args).unwrap();
        assert_eq!(key, "cmd");
        assert_eq!(args[key].as_str(), Some(cmd.as_str()));
    }
    assert_eq!(
        other_args(&args, None).next(),
        Some(("cmd", ArgumentValue::Block(&cmd)))
    );
    let singleton = json!({"paths":[false, cmd, null]});
    assert_eq!(subject_key("read_many_files", &singleton), Some("paths"));
    assert_eq!(path_list_preview("read_many_files", &singleton), None);
    assert_eq!(
        subject_key("exec_command", &json!({"cmd":"\r\n\u{2002}\t "})),
        None
    );
}

#[test]
fn expanded_string_arguments_keep_long_text_and_line_breaks() {
    let multiline = "let value = 1;\r\n\tconsole.log(value);\n";
    let boundary = "🦀".repeat(ARG_LIMIT);
    let long = format!("{boundary}я");
    let args = json!({
        "cmd": "echo",
        "content": multiline,
        "boundary": boundary,
        "long": long,
        "flag": true,
        "timeout_ms": 1000,
    });
    assert_eq!(
        other_args(&args, Some("cmd")).collect::<Vec<_>>(),
        [
            ("boundary", ArgumentValue::Inline(boundary.into())),
            ("content", ArgumentValue::Block(multiline)),
            ("flag", ArgumentValue::Inline("true".into())),
            ("long", ArgumentValue::Block(&long)),
            ("timeout_ms", ArgumentValue::Inline("1000".into())),
        ],
    );
}

#[test]
fn compact_text_arguments_borrow_the_trimmed_source_until_display() {
    let args = json!({
        "source": " \tданные🙂 \u{3000}",
        "trim_only": " \t",
        "enabled": true,
        "disabled": false,
        "count": 1.25,
        "rows": ["x", "y"],
    });
    for (name, argument) in other_args(&args, None) {
        match name {
            "source" => {
                let source = args[name].as_str().unwrap();
                let ArgumentValue::Inline(Cow::Borrowed(text)) = argument else {
                    panic!("a compact source string should borrow its tool argument");
                };
                assert_eq!(text, "данные🙂");
                assert_eq!(text.as_ptr(), source[2..].as_ptr());
            }
            "trim_only" => assert!(matches!(argument, ArgumentValue::Inline(Cow::Borrowed("")))),
            "enabled" => assert!(matches!(
                argument,
                ArgumentValue::Inline(Cow::Borrowed("true"))
            )),
            "disabled" => assert!(matches!(
                argument,
                ArgumentValue::Inline(Cow::Borrowed("false"))
            )),
            "count" => assert!(
                matches!(argument, ArgumentValue::Inline(Cow::Owned(ref value)) if value == "1.25")
            ),
            "rows" => assert!(
                matches!(argument, ArgumentValue::Inline(Cow::Owned(ref value)) if value == "[2]")
            ),
            _ => panic!("unexpected argument {name}"),
        }
    }
}

#[test]
fn unknown_tools_keep_their_name_and_find_a_conventional_subject() {
    let hover = json!({"line": 3, "file_path": "src/lib.rs"});
    assert_eq!(display_name("lsp_hover"), "lsp_hover");
    assert_eq!(subject_key("lsp_hover", &hover), Some("file_path"));
    let note = json!({"note": "Use nextest", "ttl": 3});
    assert_eq!(subject_key("memory_store", &note), Some("note"));
    assert_eq!(subject_key("probe", &json!({"body": "a\nb"})), None);
    let multi = json!({"cmd": "cat <<EOF\nhi\nEOF"});
    assert_eq!(subject_key("exec_command", &multi), Some("cmd"));
    assert_eq!(multi["cmd"], "cat <<EOF\nhi\nEOF");
}

#[test]
fn code_mode_uses_the_complete_script_as_its_disclosed_subject() {
    let code = format!("const text = {:?};\nconsole.log(text);", "a".repeat(200));
    let args = json!({"code": code, "timeout_ms": 1000});
    let key = subject_key(CODE_MODE, &args);
    assert_eq!(display_name(CODE_MODE), "Code Mode");
    assert_eq!(key, Some("code"));
    assert_eq!(args["code"].as_str(), Some(code.as_str()));
    assert_eq!(
        other_args(&args, key).collect::<Vec<_>>(),
        [("timeout_ms", ArgumentValue::Inline("1000".into()))]
    );
}

#[test]
fn patches_list_files_with_line_stats() {
    let patch = "\
*** Begin Patch
*** Add File: a.txt
+one
+two
*** Update File: src/lib.rs
*** Move to: src/main.rs
@@
-old
+new
 context
*** End Patch";
    let args = json!({"input": patch});
    assert_eq!(patch_text(&args), Some(patch));
    assert_eq!(patch_line_stats(patch), Some((3, 1)));
    let files = crate::diff::parse(patch, &[]);
    assert_eq!(files.len(), 2);
    assert_eq!(
        (files[0].status.as_str(), files[0].added, files[0].removed),
        ("added", 2, 0)
    );
    assert_eq!(files[0].patch.as_str(), "*** Add File: a.txt\n+one\n+two\n");
    assert_eq!(files[1].old_path.as_deref(), Some("src/lib.rs"));
    assert_eq!(files[1].path, "src/main.rs");
    assert_eq!(files[1].status, "renamed");
    assert_eq!(
        files[1].patch.as_str(),
        "*** Update File: src/lib.rs\n*** Move to: src/main.rs\n@@\n-old\n+new\n context\n"
    );
}

#[test]
fn compact_patch_stats_preserve_permissive_envelopes() {
    let cases = [
        ("", None),
        (" \r\n", None),
        ("+orphan\n-orphan\n*** Move to: ignored", None),
        ("*** Begin Patch\n*** End Patch", None),
        ("*** Add File:\n+missing header space", None),
        (" *** Add File: indented\n+not a file", None),
        ("*** Add File: ", Some((0, 0))),
        ("*** Delete File: gone\n-removed", Some((0, 1))),
        (
            "*** Update File: x\n+one\n*** End Patch\n-two\n*** Begin Patch\n+three",
            Some((2, 1)),
        ),
        (
            "*** Add File: x\n+++ header\n--- header\n@@ +hunk -hunk\n context",
            Some((1, 1)),
        ),
        (
            "*** Update File: файл.rs\r\n*** Move to: +новый.rs\r\n+🦀\r\n-старый\r\n",
            Some((1, 1)),
        ),
        (
            "*** Add File: a\n*** Move to: b\n*** Move to: c\n+one\n*** Delete File: a\n-two",
            Some((1, 1)),
        ),
    ];
    for (patch, expected) in cases {
        assert_eq!(patch_line_stats(patch), expected, "{patch:?}");
    }
}

#[test]
fn compact_patch_stats_match_tagged_line_orderings() {
    // Tags are assigned by the fixture, never inferred by a parser.
    #[derive(Clone, Copy, PartialEq)]
    enum Tag {
        File,
        Plus,
        Minus,
        Other,
    }
    use Tag::*;
    let lines = [
        ("*** Begin Patch", Other),
        ("*** End Patch", Other),
        ("*** Add File: ", File),
        ("*** Update File: файл.rs", File),
        ("*** Delete File: gone", File),
        ("*** Move to: next", Other),
        ("*** Move to: ", Other),
        ("*** Add File:", Other),
        ("+added", Plus),
        ("-removed", Minus),
        ("@@ -1 +1 @@", Other),
        (" context", Other),
        ("", Other),
    ];
    for (first, a) in lines {
        for (second, b) in lines {
            for (third, c) in lines {
                let patch = format!("{first}\n{second}\n{third}");
                let tags = [a, b, c];
                let expected = tags.iter().position(|&tag| tag == File).map(|at| {
                    let count = |kind| tags[at..].iter().filter(|&&tag| tag == kind).count();
                    (count(Plus), count(Minus))
                });
                assert_eq!(patch_line_stats(&patch), expected, "{patch:?}");
            }
        }
    }
}

#[test]
fn compact_patch_stats_keep_argument_precedence() {
    let patch = "*** Add File: a\n+one";
    let deletion = "*** Delete File: b\n-two";
    for (args, text, counts) in [
        (json!({"patch": patch}), Some(patch), Some((1, 0))),
        (json!({"input": patch}), Some(patch), Some((1, 0))),
        (
            json!({"patch": deletion, "input": patch}),
            Some(deletion),
            Some((0, 1)),
        ),
        (json!({"patch": null, "input": patch}), None, None),
        (json!({"patch": 7, "input": patch}), None, None),
        (json!({"patch": " \n", "input": patch}), None, None),
        (json!({"patch": "+orphan"}), Some("+orphan"), None),
        (json!({}), None, None),
        (json!(null), None, None),
    ] {
        assert_eq!(patch_text(&args), text, "{args}");
        assert_eq!(
            patch_text(&args).and_then(patch_line_stats),
            counts,
            "{args}"
        );
    }
}

#[test]
fn compact_counts_and_expanded_diff_preserve_repeated_moves() {
    let patch = concat!(
        "*** Move to: ignored\n*** Update File: \n\n",
        "*** Move to: новый.rs\n*** Move to: final.rs\n",
        "@@\n+🦀\n*** End Patch\n-old\n\n context\n",
        "*** End Patch \n*** Delete File: gone"
    );
    let args = json!({"patch": patch});
    assert_eq!(patch_text(&args), Some(patch));
    assert_eq!(patch_line_stats(patch), Some((1, 1)));
    // The real diff also retains the leading orphan as a separate block.
    let files = crate::diff::parse(patch, &[]);
    assert_eq!(files.len(), 3);
    assert_eq!(files[0].path, "ignored");
    assert_eq!(files[1].old_path.as_deref(), Some("новый.rs"));
    assert_eq!(files[1].path, "final.rs");
    assert_eq!(files[1].status, "renamed");
    assert_eq!(
        files[1].patch.as_str(),
        concat!(
            "*** Update File: \n\n*** Move to: новый.rs\n*** Move to: final.rs\n",
            "@@\n+🦀\n-old\n\n context\n*** End Patch \n"
        )
    );
    assert_eq!(files[2].status, "deleted");
    assert_eq!(files[2].patch.as_str(), "*** Delete File: gone");
}

#[test]
fn compact_patch_stats_count_long_lines_and_fresh_inputs() {
    let body = "🦀".repeat(65_536);
    let patch = format!("*** Add File: wide\n+{body}\n-{body}");
    assert_eq!(patch_line_stats(&patch), Some((1, 1)));
    assert_eq!(patch_line_stats("*** Add File: wide\n+new"), Some((1, 0)));
    assert_eq!(patch_line_stats("*** Delete File: wide"), Some((0, 0)));
}

#[test]
fn plans_preserve_order_and_progress() {
    let args = json!({"plan": [
        {"step": "Read", "status": "completed"},
        {"step": "Write", "status": "in_progress"},
        {"step": "Test", "status": "pending"}
    ]});
    assert_eq!(
        plan_steps(&args)
            .map(|item| (item.step, item.status))
            .collect::<Vec<_>>(),
        [
            ("Read", StepStatus::Completed),
            ("Write", StepStatus::InProgress),
            ("Test", StepStatus::Pending)
        ]
    );
    assert_eq!(subject_key(UPDATE_PLAN, &args), None);
}

#[test]
fn plan_steps_skip_invalid_rows_and_borrow_complete_text() {
    let long = "🦀я".repeat(300);
    let args = json!({"plan": [
        null,
        {"step": null, "status": "completed"},
        {"step": 42},
        {"step": "no status"},
        {"step": "null status", "status": null},
        {"step": "numeric status", "status": 3},
        {"step": "done", "status": "completed"},
        {"step": long, "status": "in_progress"},
        {"step": "later", "status": "in_progress"},
        {"step": "unknown", "status": "wrong"}
    ]});
    let expanded = plan_steps(&args).collect::<Vec<_>>();
    assert_eq!(expanded.len(), 4);
    assert_eq!(expanded[0].status, StepStatus::Completed);
    assert_eq!(expanded[1].status, StepStatus::InProgress);
    assert_eq!(expanded[2].step, "later");
    assert_eq!(expanded[2].status, StepStatus::InProgress);
    assert_eq!(expanded[1].step, long);
    assert_eq!(
        expanded[1].step.as_ptr(),
        args["plan"][7]["step"].as_str().unwrap().as_ptr()
    );
    assert_eq!(expanded[3].status, StepStatus::Pending);
    for args in [json!({}), json!(null), json!({"plan": [null, {"step": 0}]})] {
        assert!(plan_steps(&args).next().is_none());
    }

    let args = json!({"plan": [
        {"step": "", "status": "in_progress"},
        {"step": "not first", "status": "in_progress"},
    ]});
    assert_eq!(
        plan_steps(&args)
            .map(|entry| entry.step)
            .collect::<Vec<_>>(),
        ["", "not first"]
    );

    for n in [0, 293, 294, 295, 296, 300] {
        let step = format!(" \n{} ", "я".repeat(n));
        let args = json!({"plan": [{"step": step, "status": "in_progress"}]});
        let item = plan_steps(&args).next().unwrap();
        assert_eq!(item.status, StepStatus::InProgress);
        assert_eq!(item.step, step);
    }
}

#[test]
fn expanded_known_path_list_is_bounded_and_keeps_filename_boundaries() {
    let args = json!({"paths": ["src/lib.rs", "part\n2.rs", "α".repeat(161)]});
    assert_eq!(subject_key("read_many_files", &args), Some("paths"));
    assert_eq!(
        path_list_preview("read_many_files", &args),
        Some(format!(
            "\"src/lib.rs\"\n\"part\\n2.rs\"\n\"{}\"…",
            "α".repeat(160)
        ))
    );
    let escaped = json!({"paths": vec!["\u{e0001}".repeat(160); 20]});
    let compact = path_list_preview("read_many_files", &escaped).unwrap();
    assert!(compact.len() <= 2000);
    assert_eq!(compact.lines().count(), 20);
    assert!(compact.lines().all(|line| line.ends_with("\"…")));
    assert!(path_list_preview("custom", &args).is_none());
    assert_eq!(
        path_list_preview("read_many_files", &json!({"paths": ["one\nfile"]})).as_deref(),
        Some("\"one\\nfile\"")
    );
    for paths in [json!([]), json!(["a", 2]), json!(vec!["a"; 21])] {
        let args = json!({"paths": paths});
        assert!(path_list_preview("read_many_files", &args).is_none());
    }
}

#[test]
fn ascii_path_limits_and_first_escaped_byte_keep_the_same_quoting() {
    let prefix = "x".repeat(160);
    let need_escape = format!("{}\n tail", "a".repeat(159));
    let args = json!({"paths": [
        format!("{prefix}文字"),
        need_escape,
        "folder with spaces/a'b.rs",
    ]});
    assert_eq!(
        path_list_preview("read_many_files", &args),
        Some(format!(
            "\"{prefix}\"…\n\"{}\\n\"…\n\"folder with spaces/a'b.rs\"",
            "a".repeat(159)
        ))
    );

    let prefix = "y".repeat(94);
    let args = json!({"paths": vec![format!("{prefix}語"); 20]});
    let preview = path_list_preview("read_many_files", &args).unwrap();
    assert_eq!(preview.lines().count(), 20);
    assert!(preview.lines().all(|line| line == format!("\"{prefix}\"…")));
}

#[test]
fn array_subjects_keep_blank_and_delayed_unicode_semantics() {
    use serde_json::json;
    let long_prefix = "\u{2002}".repeat(65);
    for (items, expected) in [
        (json!(["shown", 42, null, false]), true),
        (json!([" ", 42, null, "\t"]), true),
        (json!([format!("{long_prefix}файл"), 42, null]), true),
        (json!([long_prefix, 42, null]), false),
        (json!([42, null, false]), false),
    ] {
        let args = json!({"paths": items});
        assert_eq!(subject("read_many_files", &args).is_some(), expected);
    }
}
