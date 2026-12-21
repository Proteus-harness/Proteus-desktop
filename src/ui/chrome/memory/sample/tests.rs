use super::{Group, Tree};
use std::{fs, os::unix::fs::symlink, path::Path};

// A private synthetic proc tree. exe targets deliberately need not exist.
fn process(root: &Path, pid: u32, parent: u32, exe: &str, children: &str) {
    let dir = root.join(pid.to_string());
    let task = dir.join(format!("task/{pid}"));
    fs::create_dir_all(&task).unwrap();
    fs::write(task.join("children"), children).unwrap();
    fs::write(dir.join("stat"), format!("{pid} (a ) b) S {parent} 0 0")).unwrap();
    fs::write(dir.join("smaps_rollup"), "Pss: 12 kB\nSwapPss: 3 kB\n").unwrap();
    symlink(exe, dir.join("exe")).unwrap();
    if pid == 10 {
        symlink("10", root.join("self")).unwrap();
    }
}

#[test]
fn follows_all_threads_and_keeps_core_ancestry_local() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    process(root, 1, 0, "proteus", "10 11");
    process(root, 11, 1, "proteus", "");
    process(root, 10, 1, "proteus-native", "20 30");
    fs::create_dir(root.join("10/task/12")).unwrap();
    fs::write(root.join("10/task/12/children"), "40 ").unwrap();
    process(root, 20, 10, "/bin/proteus", "21 22 24");
    process(root, 21, 20, "proteus", "");
    process(root, 22, 20, "sh", "23");
    process(root, 23, 22, "proteus (deleted)", "");
    process(root, 24, 20, "proteus-test-module", "");
    process(root, 30, 10, "proteus", "");
    process(root, 40, 10, "/app/share/extensions/x/bin/helper", "");

    let sample = Tree::sample(root, 10).unwrap();
    assert!(!sample.partial);
    assert_eq!((sample.total_kib, sample.swap_kib), (96, 24));
    let mut groups: Vec<_> = sample.rows.iter().map(|r| (r.pid, r.group)).collect();
    groups.sort_by_key(|r| r.0);
    assert_eq!(
        groups,
        [
            (10, Group::Desktop),
            (20, Group::Core),
            (21, Group::Subagent),
            (22, Group::Tool),
            (23, Group::Subagent),
            (24, Group::Module),
            (30, Group::Core),
            (40, Group::Extension),
        ]
    );
}

#[test]
fn excludes_duplicates_missing_reparented_and_dead_processes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    process(root, 10, 1, "desktop", "20 20 21 22 23 24");
    process(root, 20, 10, "tool", "");
    process(root, 22, 1, "proteus", "");
    process(root, 23, 10, "tool", "");
    fs::write(root.join("23/stat"), "23 (zombie) Z 10").unwrap();
    process(root, 24, 10, "tool", "");
    fs::remove_file(root.join("24/smaps_rollup")).unwrap();
    let sample = Tree::sample(root, 10).unwrap();
    assert!(sample.partial);
    assert_eq!((sample.total_kib, sample.swap_kib), (24, 6));
    assert_eq!(sample.rows[1].pid, 20);
    fs::write(root.join("10/smaps_rollup"), "Rss: 500 kB").unwrap();
    assert!(Tree::sample(root, 10).is_none());
}

#[test]
fn only_exact_proportional_counters_in_kib() {
    let data = b"Rss: 300 kB\nPss:  17 kB\nPss_Anon: 12 kB\nSwap: 80 kB\nSwapPss: 0 kB\n";
    assert_eq!(Tree::rollup(data), Some((17, 0)));
    assert_eq!(Tree::rollup(b"Pss: 2 kB\nSwap: 4 kB"), None);
    assert_eq!(Tree::rollup(b"Pss: 2 MB\nSwapPss: 4 kB"), None);
}

#[test]
fn only_a_bounded_safe_basename_is_retained() {
    let path = format!("/secret/share/extensions-old/a\n\u{202e}{}", "b".repeat(80));
    let (name, group) = Tree::label(path.as_bytes(), false, false).unwrap();
    assert_eq!(name, format!("a__{}", "b".repeat(45)));
    assert_eq!(group, Group::Tool);
}

#[test]
fn commands_follow_the_launcher_and_do_not_inflate_proteus() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    process(root, 10, 1, "proteus-native", "20 30");
    process(root, 20, 10, "proteus", "21 22");
    process(root, 21, 20, "proteus-shell-tool-module", "23");
    process(root, 22, 20, "python3", ""); // persistent service, not a command
    process(root, 23, 21, "bwrap", "24");
    process(root, 24, 23, "cargo", "25 26");
    process(root, 25, 24, "rustc", "");
    process(root, 26, 24, "proteus-test-module", ""); // test executable
    process(root, 30, 10, "/bin/bash", "31");
    process(root, 31, 30, "make", "");
    let active = Tree::sample(root, 10).unwrap();
    assert_eq!(active.proteus_kib(), 48);
    assert_eq!(active.commands_kib, 72);
    assert_eq!(active.total_kib, 120);
    assert_eq!(active.swap_kib, 30);
    for row in &active.rows {
        assert_eq!(row.group == Group::Command, row.pid >= 23);
    }
    fs::write(root.join("21/task/21/children"), "").unwrap();
    fs::write(root.join("10/task/10/children"), "20").unwrap();
    let idle = Tree::sample(root, 10).unwrap();
    assert_eq!(idle.total_kib, active.proteus_kib());
    assert_eq!(idle.commands_kib, 0);
}
