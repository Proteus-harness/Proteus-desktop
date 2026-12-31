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
    let git_path = |name: &str| git(&["rev-parse", "--git-path", name]).map(PathBuf::from);
    let watch = |path: &Path| println!("cargo:rerun-if-changed={}", path.display());

    // A source archive outside Git has no ref store to watch. In a checkout,
    // HEAD and any worktree-local reftable belong to this same Git directory.
    let head = git_path("HEAD")?;
    let local = head.parent()?;
    if head.exists() {
        watch(&head);
    }
    if let Some(name) = git(&["symbolic-ref", "-q", "HEAD"])
        && let Some(path) = git_path(&name)
    {
        if path.exists() {
            watch(&path);
        } else {
            // Packed branches have no loose ref: watching the missing file
            // makes every build dirty. Watch its nearest existing directory
            // within refs to detect a later commit creating the loose ref.
            if let Some(refs) = git_path("refs")
                && let Some(parent) = path
                    .ancestors()
                    .skip(1)
                    .take_while(|parent| parent.starts_with(&refs))
                    .find(|parent| parent.is_dir())
            {
                watch(parent);
            }
            if let Some(packed) = git_path("packed-refs").filter(|path| path.is_file()) {
                watch(&packed);
            }
        }
    }
    // Linked worktrees can also use a distinct shared reftable.
    let common = git(&["rev-parse", "--git-common-dir"]).map(PathBuf::from);
    for directory in std::iter::once(local).chain(common.as_deref().filter(|p| *p != local)) {
        let store = directory.join("reftable");
        if store.is_dir() {
            watch(&store);
        }
    }
    let revision = git(&["rev-parse", "--short=12", "HEAD"])?;
    // Git also walks into the parent of an unpacked source archive. Only
    // attribute a nested build to that commit if it actually contains this crate.
    if !Path::new(".git").exists() {
        let (manifest, script) = ("Cargo.toml", "build.rs");
        let files = git(&["ls-tree", "--name-only", &revision, "--", manifest, script])?;
        if !files.lines().eq([manifest, script]) {
            return None;
        }
    }
    Some(revision)
}

fn main() {
    // The distributed Linux client requires glibc >= 2.39. DT_RELR has been
    // supported since 2.36. Limit these lld flags to the native executable.
    if env!("CARGO_PKG_NAME") == "proteus-native"
        && std::env::var("TARGET").as_deref() == Ok("x86_64-unknown-linux-gnu")
        && std::env::var("PROFILE").as_deref() == Ok("release")
    {
        println!("cargo:rustc-link-arg-bin=proteus-native=-Wl,-z,pack-relative-relocs,--icf=safe");
        // Pass the script directly to the driver: -Wl, would split paths containing commas.
        // A cached build script may have been compiled in a different checkout.
        // Read the active manifest directory when the script actually runs.
        let root = std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo manifest directory");
        let layout = Path::new(&root).join("scripts/text-layout.ld");
        println!("cargo:rerun-if-changed={}", layout.display());
        println!(
            "cargo:rustc-link-arg-bin=proteus-native=-T{}",
            layout.display()
        );
    }
    let revision = tracked_revision().unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=PROTEUS_BUILD_COMMIT={revision}");
}
