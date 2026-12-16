//! Immutable module packages. Core owns their registration and activation.

use std::path::Path;

use anyhow::{Context, Result, ensure};

use super::super::{
    Locations, Target,
    schema::{self, Entry},
};
use crate::packages::Contents;

use crate::catalog::connections::{
    ModuleManifest as Manifest, matches_sha256, model_templates_only,
};

pub(super) fn prepare(locations: &Locations, entry: &Entry, files: &Contents) -> Result<Target> {
    let manifest: Manifest =
        serde_json::from_str(files.text(&format!("share/modules/{}/module.json", entry.id))?)
            .context("Неверный module.json")?;
    manifest.validate_connections()?;
    ensure!(
        !model_templates_only(&manifest.exports) || !manifest.model_connections.is_empty(),
        "Пакет model/* должен содержать хотя бы один шаблон подключения"
    );
    ensure!(
        manifest.id == entry.id && manifest.version == entry.version,
        "Несовпадение с каталогом: ожидалось {}@{}, в module.json указано {}@{}",
        entry.id,
        entry.version,
        manifest.id,
        manifest.version
    );
    let executable = manifest.command.first().context("У модуля нет команды")?;
    schema::relative(Path::new(executable))?;
    ensure!(
        manifest.command.iter().all(|arg| !arg.contains('\0')),
        "Неверные аргументы модуля"
    );
    ensure!(
        !manifest.exports.is_empty() && manifest.exports.values().all(|ids| !ids.is_empty()),
        "У модуля нет экспортов"
    );
    ensure!(
        manifest.sha256.len() == 64 && manifest.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
        "Неверная контрольная сумма модуля"
    );
    let id = format!("{}-{}", entry.id, uuid::Uuid::new_v4());
    // Validate the advertised command before publishing an immutable package.
    let executable_path = locations.modules.join(&id).join(executable);
    let installed_executable = executable_path.to_str().context("Путь модуля не в UTF-8")?;
    let path = files.install_checked(&locations.modules, &id, false, |dir| {
        let executable = dir.join(executable);
        let metadata = std::fs::metadata(&executable)?;
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            metadata.is_file() && metadata.permissions().mode() & 0o111 != 0,
            "Команда модуля должна быть исполняемым файлом"
        );
        let mut file = std::fs::File::open(executable)?;
        ensure!(
            matches_sha256(&mut file, &manifest.sha256)?,
            "Контрольная сумма исполняемого файла не совпала с module.json"
        );
        Ok(())
    })?;
    let mut command = manifest.command;
    command[0] = installed_executable.to_owned();
    Ok(Target::Component {
        icon: crate::catalog::connections::module_icon(
            manifest.icon.as_deref(),
            &path.join("share/modules").join(&manifest.id),
        ),
        path,
        command,
        exports: manifest.exports,
    })
}

#[cfg(test)]
mod tests {
    use super::super::remove_files;
    use super::*;
    use crate::catalog::{Installed, Preferences, Source, schema::Kind};
    use sha2::{Digest, Sha256};

    struct Fixture(std::path::PathBuf);
    impl Fixture {
        fn new() -> Self {
            let root = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("build/verification")
                .join(format!("component-install-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }
        fn locations(&self) -> Locations {
            Locations {
                cache: self.0.join("cache"),
                extensions: self.0.join("extensions"),
                bundled_extensions: self.0.join("bundled-extensions"),
                plugins: self.0.join("plugins"),
                skills: self.0.join("skills"),
                modules: self.0.join("modules"),
            }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn package(fixture: &Fixture, version: &str, bytes: &[u8], digest: &str) -> (Entry, Contents) {
        let root = fixture.0.join("package").join(version);
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::create_dir_all(root.join("share/modules/demo")).unwrap();
        std::fs::write(root.join("bin/demo"), bytes).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            root.join("bin/demo"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::fs::write(
            root.join("share/modules/demo/module.json"),
            serde_json::json!({
                "id":"demo", "version":version, "command":["bin/demo"],
                "exports":{"tool":["demo_tool"]}, "sha256":digest,
            })
            .to_string(),
        )
        .unwrap();
        let entry = Entry {
            id: "demo".into(),
            kind: Kind::ProcessModule,
            title: "Demo".into(),
            description: String::new(),
            category: "tools".into(),
            version: version.into(),
            path: ".".into(),
            source: None,
        };
        (entry, Contents::folder(&root).unwrap())
    }

    #[test]
    fn validated_packages_are_immutable_and_leave_old_binary_intact() {
        let fixture = Fixture::new();
        let (entry, files) = package(
            &fixture,
            "1",
            b"synthetic module",
            &format!("{:x}", Sha256::digest(b"synthetic module")),
        );
        let first = prepare(&fixture.locations(), &entry, &files).unwrap();
        let second = prepare(&fixture.locations(), &entry, &files).unwrap();
        let Target::Component {
            path: old, command, ..
        } = first
        else {
            panic!()
        };
        let Target::Component { path: new, .. } = second else {
            panic!()
        };
        assert_ne!(old, new);
        assert!(Path::new(&command[0]).is_absolute());
        assert_eq!(Path::new(&command[0]), old.join("bin/demo"));
        assert_eq!(
            std::fs::read(old.join("bin/demo")).unwrap(),
            b"synthetic module"
        );
    }

    #[test]
    fn replacing_installation_receipt_retains_both_process_packages() {
        let fixture = Fixture::new();
        let locations = fixture.locations();
        let profile = fixture.0.join("profile.toml");
        let install = |version: &str, bytes: &[u8]| {
            let digest = format!("{:x}", Sha256::digest(bytes));
            let (entry, files) = package(&fixture, version, bytes, &digest);
            let target = prepare(&locations, &entry, &files).unwrap();
            Installed {
                source: Source {
                    url: "https://example.invalid/catalog".into(),
                    branch: None,
                },
                entry: entry.id,
                version: entry.version,
                kind: entry.kind,
                profile: Some(profile.clone()),
                target,
            }
        };
        let old_bytes = b"first process package";
        let new_bytes = b"next process package";
        let mut preferences = Preferences::default();
        let old = install("1", old_bytes);
        preferences.remember(old.clone());
        let new = install("2", new_bytes);
        let verify = |receipt: &Installed, bytes: &[u8]| {
            let Target::Component { path, command, .. } = &receipt.target else {
                panic!("expected process package");
            };
            let program = path.join("bin/demo");
            assert!(program.is_absolute());
            assert_eq!(Path::new(&command[0]), program.as_path());
            assert_eq!(std::fs::read(&program).unwrap(), bytes);
            let manifest: Manifest = serde_json::from_slice(
                &std::fs::read(path.join("share/modules/demo/module.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(manifest.id, receipt.entry);
            assert_eq!(manifest.version, receipt.version);
            assert_eq!(manifest.sha256, format!("{:x}", Sha256::digest(bytes)));
            program
        };
        // Preparing B does not update the active receipt. Core can still reject
        // the candidate or fail to persist the profile before publication.
        assert_eq!(preferences.installed, std::slice::from_ref(&old));
        let old_program = verify(&preferences.installed[0], old_bytes);
        let new_program = verify(&new, new_bytes);
        assert_ne!(old_program, new_program);

        preferences.remember(new.clone());
        assert_eq!(preferences.installed, std::slice::from_ref(&new));
        remove_files(&locations, &old).unwrap();
        assert_eq!(verify(&old, old_bytes), old_program);
        assert_eq!(verify(&new, new_bytes), new_program);
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_destination_keeps_existing_artifacts_without_publishing_a_new_package() {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt as _};

        let fixture = Fixture::new();
        let (entry, files) = package(
            &fixture,
            "1",
            b"synthetic module",
            &format!("{:x}", Sha256::digest(b"synthetic module")),
        );
        let mut locations = fixture.locations();
        locations.modules = fixture.0.join(OsString::from_vec(b"modules-\xff".to_vec()));
        let retained = locations.modules.join("retained-package");
        std::fs::create_dir_all(&retained).unwrap();
        std::fs::write(retained.join("sentinel"), b"keep previous artifact").unwrap();

        let error = prepare(&locations, &entry, &files).unwrap_err();
        assert!(error.to_string().contains("Путь модуля не в UTF-8"));
        let entries: Vec<_> = std::fs::read_dir(&locations.modules)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(entries, [retained.clone()]);
        assert_eq!(
            std::fs::read(retained.join("sentinel")).unwrap(),
            b"keep previous artifact"
        );
    }

    #[test]
    fn package_version_mismatch_names_both_versions_before_publication() {
        let fixture = Fixture::new();
        let (mut entry, files) = package(&fixture, "0.2.0", b"worker", &"0".repeat(64));
        entry.version = "0.3.1".into();
        let error = prepare(&fixture.locations(), &entry, &files)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("demo@0.3.1") && error.contains("demo@0.2.0"));
        assert!(!fixture.locations().modules.exists());
    }

    #[test]
    fn invalid_checksum_never_publishes_module_package() {
        let fixture = Fixture::new();
        let (entry, files) = package(&fixture, "1", b"invalid digest fixture", &"0".repeat(64));
        assert!(prepare(&fixture.locations(), &entry, &files).is_err());
        assert_eq!(
            std::fs::read_dir(fixture.locations().modules)
                .unwrap()
                .count(),
            0
        );
    }
}
