use std::{env, path::PathBuf};

pub(super) fn installed() -> PathBuf {
    let explicit = env::var_os("PROTEUS_CODEX_EXECUTABLE").filter(|value| !value.is_empty());
    if let Some(explicit) = explicit {
        return explicit.into();
    }

    #[cfg(unix)]
    if let Some(program) = unix::find(
        env::var_os("PATH").as_deref(),
        env::var_os("npm_config_prefix")
            .filter(|value| !value.is_empty())
            .or_else(|| env::var_os("NPM_CONFIG_PREFIX"))
            .as_deref(),
        env::var_os("HOME").as_deref(),
        env::current_dir().ok().as_deref(),
        cfg!(target_os = "linux").then(|| std::path::Path::new("/usr/lib/chatgpt/resources/codex")),
    ) {
        return program;
    }

    // Preserve the child launch's normal missing-executable diagnostic.
    PathBuf::from("codex")
}

#[cfg(unix)]
mod unix {
    use std::{
        env,
        ffi::{CString, OsStr},
        os::unix::ffi::OsStrExt,
        path::{Path, PathBuf},
    };

    pub(super) fn find(
        path: Option<&OsStr>,
        prefix: Option<&OsStr>,
        home: Option<&OsStr>,
        launch_dir: Option<&Path>,
        app_bundle: Option<&Path>,
    ) -> Option<PathBuf> {
        let path = path.unwrap_or_else(|| OsStr::new("/bin:/usr/bin"));
        let npm = prefix.filter(|p| !p.is_empty()).map(Path::new);
        let home = home.filter(|p| !p.is_empty()).map(Path::new);
        (!path.is_empty())
            .then(|| env::split_paths(path))
            .into_iter()
            .flatten()
            .map(|dir| dir.join("codex"))
            .chain(npm.map(|dir| dir.join("bin/codex")))
            .chain(home.into_iter().flat_map(|dir| {
                [
                    ".local/bin/codex",
                    ".npm-global/bin/codex",
                    ".cargo/bin/codex",
                ]
                .map(|relative| dir.join(relative))
            }))
            .chain(app_bundle.map(Path::to_path_buf))
            .find_map(|candidate| {
                // Resolve PATH before the child changes into the Codex workspace.
                let absolute = if candidate.is_absolute() {
                    candidate
                } else {
                    launch_dir?.join(candidate)
                };
                let c_path = CString::new(absolute.as_os_str().as_bytes()).ok()?;
                // SAFETY: CString owns a valid NUL-terminated path for the duration of access.
                (absolute.is_file() && unsafe { libc::access(c_path.as_ptr(), libc::X_OK) } == 0)
                    .then_some(absolute)
            })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::unix::find;
    use std::{
        ffi::{OsStr, OsString},
        fs,
        os::unix::{ffi::OsStringExt, fs::PermissionsExt},
        path::{Path, PathBuf},
        process::Command,
    };

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let id = std::sync::atomic::AtomicUsize::fetch_add(
                &NEXT,
                1,
                std::sync::atomic::Ordering::Relaxed,
            );
            let path = std::env::temp_dir().join(format!(
                "proteus codex resolver {} {id}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn executable(&self, name: impl AsRef<Path>) -> PathBuf {
            let file = self.0.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, "#!/bin/sh\nprintf '%s' discovered\n").unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
            file
        }
    }

    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn relative_search_uses_client_cwd_and_launches_from_other_workspace() {
        let root = Fixture::new();
        let path = root.0.join("relative bin");
        fs::create_dir(&path).unwrap();
        let symlink = path.join("codex");
        std::os::unix::fs::symlink("/bin/sh", &symlink).unwrap();
        let workspace = root.0.join("workspace");
        fs::create_dir(&workspace).unwrap();
        let chosen = find(
            Some(OsStr::new("missing:relative bin")),
            None,
            None,
            Some(&root.0),
            None,
        )
        .unwrap();
        assert_eq!(chosen, symlink);
        let output = Command::new(chosen)
            .args(["-c", "printf %s discovered"])
            .current_dir(workspace)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"discovered");
    }

    #[test]
    fn empty_path_is_not_an_empty_path_entry() {
        let root = Fixture::new();
        let local = root.executable("codex");
        let lookup = |path| find(Some(OsStr::new(path)), None, None, Some(&root.0), None);
        assert_eq!(lookup(""), None);
        assert_eq!(lookup(":missing"), Some(local));
    }

    #[test]
    fn executable_search_keeps_install_precedence_and_filters_candidates() {
        let root = Fixture::new();
        let path = root.executable("somewhere/codex");
        let npm = root.executable("prefix/bin/codex");
        let local = root.executable("home/.local/bin/codex");
        let cargo = root.executable("home/.cargo/bin/codex");
        let bundle = root.executable("app/resources/codex");
        fs::create_dir_all(root.0.join("home/.npm-global/bin/codex")).unwrap();
        let lookup = || {
            find(
                Some(OsStr::new("somewhere")),
                Some(OsStr::new("prefix")),
                Some(OsStr::new("home")),
                Some(&root.0),
                Some(&bundle),
            )
        };
        assert_eq!(lookup(), Some(path.clone()));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(lookup(), Some(npm.clone()));
        fs::remove_file(npm).unwrap();
        assert_eq!(lookup(), Some(local.clone()));
        fs::remove_file(local).unwrap();
        assert_eq!(lookup(), Some(cargo.clone()));
        fs::remove_file(cargo).unwrap();
        assert_eq!(lookup(), Some(bundle.clone()));
        fs::remove_file(&bundle).unwrap();
        assert_eq!(lookup(), None);
    }

    #[test]
    fn paths_do_not_require_utf8() {
        let root = Fixture::new();
        let dir = OsString::from_vec(b"bin-\xff".to_vec());
        let expected = root.executable(Path::new(&dir).join("codex"));
        assert_eq!(
            find(Some(&dir), None, None, Some(&root.0), None),
            Some(expected)
        );
    }

    #[test]
    fn installed_override_and_npm_environment() {
        // Isolate environment inputs rather than mutating the parallel test runner.
        const EXPECT: &str = "PROTEUS_TEST_EXPECT_CODEX";
        if let Some(expected) = std::env::var_os(EXPECT) {
            assert_eq!(super::installed(), PathBuf::from(expected));
            return;
        }
        let root = Fixture::new();
        let preferred = root.executable("lower/bin/codex");
        let fallback = root.executable("upper/bin/codex");
        for (explicit, lower, expected) in [
            ("missing codex", "lower", Path::new("missing codex")),
            ("", "lower", preferred.as_path()),
            ("", "", fallback.as_path()),
        ] {
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "agents::codex::executable::tests::installed_override_and_npm_environment",
                    "--quiet",
                ])
                .current_dir(&root.0)
                .env(EXPECT, expected)
                .env("PROTEUS_CODEX_EXECUTABLE", explicit)
                .env("PATH", "")
                .env("npm_config_prefix", lower)
                .env("NPM_CONFIG_PREFIX", "upper")
                .status()
                .unwrap();
            assert!(status.success());
        }
    }
}
