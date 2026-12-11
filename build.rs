use std::path::{Path, PathBuf};
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn tracked_revision() -> Option<String> {
    // A source archive outside Git has no ref store to watch. In a checkout,
    // HEAD and any worktree-local reftable belong to this same Git directory.
    let head = PathBuf::from(git(&["rev-parse", "--git-path", "HEAD"])?);
    let local = head.parent()?;
    if head.exists() {
        println!("cargo:rerun-if-changed={}", head.display());
    }
    if let Some(path) = git(&["symbolic-ref", "-q", "HEAD"])
        .and_then(|name| git(&["rev-parse", "--git-path", &name]))
    {
        let path = Path::new(&path);
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        } else {
            // Packed branches have no loose ref: watching the missing file
            // makes every build dirty. Watch its nearest existing directory
            // within refs to detect a later commit creating the loose ref.
            if let Some(refs) = git(&["rev-parse", "--git-path", "refs"]) {
                if let Some(parent) = path
                    .ancestors()
                    .skip(1)
                    .take_while(|parent| parent.starts_with(Path::new(&refs)))
                    .find(|parent| parent.is_dir())
                {
                    println!("cargo:rerun-if-changed={}", parent.display());
                }
            }
            if let Some(packed) = git(&["rev-parse", "--git-path", "packed-refs"]) {
                if Path::new(&packed).is_file() {
                    println!("cargo:rerun-if-changed={packed}");
                }
            }
        }
    }
    // Linked worktrees can also use a distinct shared reftable.
    let common = git(&["rev-parse", "--git-common-dir"]).map(PathBuf::from);
    for directory in std::iter::once(local).chain(common.as_deref().filter(|p| *p != local)) {
        let store = directory.join("reftable");
        if store.is_dir() {
            println!("cargo:rerun-if-changed={}", store.display());
        }
    }
    let revision = git(&["rev-parse", "--short=12", "HEAD"])?;
    // Git also walks into the parent of an unpacked source archive. Only
    // attribute a nested build to that commit if it actually contains this crate.
    if !Path::new(".git").exists() {
        let files = git(&[
            "ls-tree",
            "--name-only",
            &revision,
            "--",
            "Cargo.toml",
            "build.rs",
        ])?;
        if !files.lines().eq(["Cargo.toml", "build.rs"]) {
            return None;
        }
    }
    Some(revision)
}

fn main() {
    let revision = tracked_revision().unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=PROTEUS_BUILD_COMMIT={revision}");
}
