//! Installing extensions from ZIP archives and removing them.
//!
//! The archive holds the extension folder contents with `extension.json` at
//! its root. It is unpacked into its own version directory. The catalogue
//! path `<root>/<id>` selects it only after the on-disk checks pass.
//! An incomplete update never replaces the previous installation.

use std::{
    ffi::CString,
    fs,
    os::unix::ffi::OsStrExt as _,
    path::{Component, Path},
};

use anyhow::{Result, ensure};

use crate::packages::Contents;

use super::{
    generation,
    manifest::{MANIFEST, Manifest, ensure_user_install_id, parse},
};

/// Unpacks a user extension into `<root>/<id>`, reserving IDs from the bundle.
pub fn install(root: &Path, bundled: &Path, archive: &Path) -> Result<Manifest> {
    install_contents(root, bundled, Contents::zip(archive)?)
}

#[cfg(test)]
fn install_bytes(root: &Path, bytes: &[u8]) -> Result<Manifest> {
    install_contents(root, &root.join("bundled"), Contents::zip_bytes(bytes)?)
}

fn install_contents(root: &Path, bundled: &Path, files: Contents) -> Result<Manifest> {
    let manifest = parse(files.text(MANIFEST)?)?;
    ensure_user_install_id(bundled, &manifest.id)?;
    fs::create_dir_all(root)?;
    let _lock = generation::lock_root(root)?;
    let existing = root.join(manifest.id.as_ref());
    if existing.try_exists()? {
        let previous = parse(&fs::read_to_string(existing.join(MANIFEST))?)?;
        ensure!(
            previous.id == manifest.id,
            "Существующая папка не принадлежит этому расширению"
        );
    }
    generation::publish(root, &manifest.id, &files, true, validate_staged)?;
    Ok(manifest)
}

pub(crate) fn install_catalog(
    root: &Path,
    id: &str,
    files: &Contents,
    replace: bool,
) -> Result<()> {
    fs::create_dir_all(root)?;
    let _lock = generation::lock_root(root)?;
    generation::publish(root, id, files, replace, validate_staged)
}

/// Check a package-owned command without launching it. Other commands keep
/// their existing PATH or final-directory resolution, which staging cannot check.
fn validate_staged(dir: &Path) -> Result<()> {
    let manifest = super::manifest::load(dir)?;
    let program = &manifest.command[0];
    let relative = Path::new(program);
    if !program.contains('/')
        || relative.is_absolute()
        || relative
            .components()
            .any(|part| part == Component::ParentDir)
    {
        return Ok(());
    }
    let executable = dir.join(relative);
    ensure!(
        executable.is_file(),
        "В пакете отсутствует обычный файл команды `{program}`"
    );
    let executable = CString::new(executable.as_os_str().as_bytes())?;
    // SAFETY: the pathname is NUL-terminated and lives for the access check.
    let has_execute_access = unsafe {
        libc::faccessat(
            libc::AT_FDCWD,
            executable.as_ptr(),
            libc::X_OK,
            libc::AT_EACCESS,
        ) == 0
    };
    ensure!(
        has_execute_access,
        "Файл команды `{program}` в пакете не исполняемый"
    );
    Ok(())
}

/// Deletes the folder of an installed extension.
pub fn remove(root: &Path, id: &str) -> Result<()> {
    remove_with(root, id, || ())
}

/// Capture publication state under the same lock as deletion.
pub(crate) fn remove_with<T>(root: &Path, id: &str, after: impl FnOnce() -> T) -> Result<T> {
    let dir = root.join(id);
    ensure!(
        dir.parent() == Some(root) && !id.is_empty() && !id.starts_with('.'),
        "Неверное имя расширения `{id}`"
    );
    if !root.try_exists()? {
        return Ok(after());
    }
    let _lock = generation::lock_root(root)?;
    let _guard = crate::packages::change_guard()?;
    match dir.symlink_metadata() {
        Ok(metadata) if metadata.is_symlink() => fs::remove_file(&dir)?,
        Ok(_) => fs::remove_dir_all(&dir)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    generation::collect(root);
    Ok(after())
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Cursor, Write as _},
        path::PathBuf,
    };

    use zip::write::SimpleFileOptions;

    use super::*;

    const MANIFEST_TEXT: &str = r#"{"protocol": 1, "id": "todo", "title": "Задачи", "command": ["./run"],
        "surfaces": {"panel": {"title": "Задачи"}}}"#;

    fn archive(files: &[(&str, &str, u32)]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, text, mode) in files {
            let options = SimpleFileOptions::default().unix_permissions(*mode);
            writer.start_file(*name, options).unwrap();
            writer.write_all(text.as_bytes()).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn temp_root() -> PathBuf {
        std::env::temp_dir().join(format!("proteus-zip-{}", uuid::Uuid::new_v4()))
    }

    fn skill_manifest(title: &str) -> String {
        let mut manifest: serde_json::Value = serde_json::from_str(MANIFEST_TEXT).unwrap();
        manifest["title"] = serde_json::json!(title);
        // A preflight must not try to spawn or resolve the extension's command.
        manifest["command"] = serde_json::json!(["proteus-preflight-must-not-run"]);
        manifest["required_features"] = serde_json::json!(["manifest.agent_instructions.v1"]);
        manifest["agent_instructions"] =
            serde_json::json!([{"skill": "guide", "path": "skills/guide"}]);
        manifest.to_string()
    }

    #[test]
    fn incomplete_skill_links_leave_no_new_installation() {
        let root = temp_root();
        let text = skill_manifest("New");
        assert!(parse(&text).is_ok());
        for extra in [
            vec![],
            vec![("skills/guide/README.md", "No skill file", 0o644)],
            vec![("skills/guide", "Not a directory", 0o644)],
            vec![(
                "skills/guide/SKILL.md/child",
                "Not a regular skill file",
                0o644,
            )],
        ] {
            let mut files = vec![("extension.json", text.as_str(), 0o644)];
            files.extend(extra);
            assert!(install_bytes(&root, &archive(&files)).is_err());
            assert!(!root.join("todo").exists());
            assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn incomplete_skill_update_keeps_the_previous_package_and_cleans_staging() {
        let root = temp_root();
        let original = skill_manifest("Original");
        let good = archive(&[
            ("extension.json", original.as_str(), 0o644),
            ("skills/guide/SKILL.md", "# Original instructions", 0o644),
            ("old-asset.txt", "Keep this until a valid update", 0o644),
        ]);
        install_bytes(&root, &good).unwrap();
        let changed = skill_manifest("Incomplete");
        for extra in [
            vec![],
            vec![("skills/guide/README.md", "No skill file", 0o644)],
            vec![("skills/guide", "Not a directory", 0o644)],
            vec![(
                "skills/guide/SKILL.md/child",
                "Not a regular skill file",
                0o644,
            )],
        ] {
            let mut files = vec![("extension.json", changed.as_str(), 0o644)];
            files.extend(extra);
            assert!(install_bytes(&root, &archive(&files)).is_err());
            assert_eq!(
                std::fs::read_to_string(root.join("todo/extension.json")).unwrap(),
                original
            );
            assert_eq!(
                std::fs::read_to_string(root.join("todo/skills/guide/SKILL.md")).unwrap(),
                "# Original instructions"
            );
            assert_eq!(
                std::fs::read_to_string(root.join("todo/old-asset.txt")).unwrap(),
                "Keep this until a valid update"
            );
            assert_eq!(
                super::super::manifest::load(&root.join("todo"))
                    .unwrap()
                    .title,
                "Original"
            );
            assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn complete_skill_update_passes_discovery_without_running_the_command() {
        let root = temp_root();
        let original = skill_manifest("Original");
        install_bytes(
            &root,
            &archive(&[
                ("extension.json", original.as_str(), 0o644),
                ("skills/guide/SKILL.md", "# Original", 0o644),
                ("old-asset.txt", "Obsolete", 0o644),
            ]),
        )
        .unwrap();
        let changed = skill_manifest("Updated");
        let installed = install_bytes(
            &root,
            &archive(&[
                ("extension.json", changed.as_str(), 0o644),
                ("skills/guide/SKILL.md", "# Updated", 0o644),
            ]),
        )
        .unwrap();
        let (found, problems) = super::super::manifest::discover(&root);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].manifest, installed);
        assert_eq!(installed.title, "Updated");
        assert_eq!(
            std::fs::read_to_string(root.join("todo/skills/guide/SKILL.md")).unwrap(),
            "# Updated"
        );
        assert!(!root.join("todo/old-asset.txt").exists());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn installs_and_updates_keeping_executables_and_removes() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root();
        let bytes = archive(&[
            ("extension.json", MANIFEST_TEXT, 0o644),
            ("run", "#!/bin/sh\n", 0o755),
            ("lib/data.txt", "x", 0o644),
        ]);

        let manifest = install_bytes(&root, &bytes).unwrap();
        assert_eq!(manifest.id.as_ref(), "todo");
        let mode = std::fs::metadata(root.join("todo/run"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111);
        assert!(root.join("todo/lib/data.txt").is_file());
        let changed = archive(&[
            (
                "extension.json",
                &MANIFEST_TEXT.replace("Задачи", "Новые задачи"),
                0o644,
            ),
            ("run", "#!/bin/sh\necho updated\n", 0o755),
        ]);
        assert_eq!(
            install_bytes(&root, &changed).unwrap().title,
            "Новые задачи"
        );
        assert!(!root.join("todo/lib/data.txt").exists());
        assert!(
            std::fs::read_to_string(root.join("todo/run"))
                .unwrap()
                .contains("updated")
        );
        let bad = archive(&[("extension.json", "{}", 0o644)]);
        assert!(install_bytes(&root, &bad).is_err());
        assert!(
            std::fs::read_to_string(root.join("todo/run"))
                .unwrap()
                .contains("updated")
        );

        remove(&root, "todo").unwrap();
        let left: Vec<_> = std::fs::read_dir(&root).unwrap().collect();
        std::fs::remove_dir_all(&root).unwrap();
        assert!(left.is_empty());
    }

    #[test]
    fn rejects_bundled_zip_before_replacing_a_user_copy() {
        let root = temp_root();
        let bytes = archive(&[
            ("extension.json", MANIFEST_TEXT, 0o644),
            ("run", "#!/bin/sh\nexit 0\n", 0o755),
        ]);
        install_bytes(&root, &bytes).unwrap();
        let bundled = root.join("bundled");
        std::fs::create_dir_all(bundled.join("todo")).unwrap();
        let update = archive(&[(
            "extension.json",
            &MANIFEST_TEXT.replace("Задачи", "Замена"),
            0o644,
        )]);
        let contents = Contents::zip_bytes(&update).unwrap();
        let error = install_contents(&root, &bundled, contents).unwrap_err();
        assert!(error.to_string().contains("входит в сборку Proteus"));
        assert_eq!(
            std::fs::read_to_string(root.join("todo/extension.json")).unwrap(),
            MANIFEST_TEXT
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn missing_or_nonexecutable_bundled_update_preserves_installed_package() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root();
        let original = "#!/bin/sh\nexit 0\n";
        install_bytes(
            &root,
            &archive(&[
                ("extension.json", MANIFEST_TEXT, 0o644),
                ("run", original, 0o755),
                ("asset.txt", "keep the original", 0o644),
            ]),
        )
        .unwrap();
        let changed = MANIFEST_TEXT.replace("Задачи", "Новые задачи");
        for (replacement, expected) in [
            (None, "отсутствует обычный файл"),
            (
                Some(("run", "#!/bin/sh\nexit 1\n", 0o644)),
                "не исполняемый",
            ),
        ] {
            let mut files = vec![("extension.json", changed.as_str(), 0o644)];
            files.extend(replacement);
            let failure = install_bytes(&root, &archive(&files)).unwrap_err();
            assert!(format!("{failure:#}").contains(expected), "{failure:#}");
            let installed = root.join("todo");
            assert_eq!(
                std::fs::read_to_string(installed.join("extension.json")).unwrap(),
                MANIFEST_TEXT
            );
            assert_eq!(
                std::fs::read_to_string(installed.join("run")).unwrap(),
                original
            );
            assert_ne!(
                std::fs::metadata(installed.join("run"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o111,
                0
            );
            assert_eq!(
                std::fs::read_to_string(installed.join("asset.txt")).unwrap(),
                "keep the original"
            );
            assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn staging_does_not_resolve_external_commands_or_their_arguments() {
        let root = temp_root();
        for command in [
            serde_json::json!(["external-interpreter", "helper.py"]),
            serde_json::json!(["/not-a-staged-program", "./helper.py"]),
            serde_json::json!(["../external-worker"]),
        ] {
            let mut manifest: serde_json::Value = serde_json::from_str(MANIFEST_TEXT).unwrap();
            manifest["command"] = command;
            let text = manifest.to_string();
            install_bytes(&root, &archive(&[("extension.json", &text, 0o644)])).unwrap();
            assert_eq!(
                std::fs::read_to_string(root.join("todo/extension.json")).unwrap(),
                text
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_escaping_paths_and_missing_manifest() {
        let root = temp_root();
        let escaping = archive(&[
            ("extension.json", MANIFEST_TEXT, 0o644),
            ("../evil", "x", 0o644),
        ]);
        assert!(install_bytes(&root, &escaping).is_err());
        let nested = archive(&[("todo/extension.json", MANIFEST_TEXT, 0o644)]);
        assert!(install_bytes(&root, &nested).is_err());
        assert!(!root.exists() || std::fs::read_dir(&root).unwrap().next().is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}
