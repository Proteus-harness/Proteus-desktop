use super::*;
use proteus_contracts::app_protocol::config_builder::ConfigBuilderModule;
use serde_json::json;

#[test]
fn wildcard_model_package_is_discovered_from_receipt_and_registrations_stay_concrete() {
    use crate::catalog::{
        Locations, Preferences, Source, install,
        schema::{Catalog, Entry, Kind},
    };
    use std::os::unix::fs::PermissionsExt;

    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("build/verification")
        .join(format!("model-template-install-{}", uuid::Uuid::new_v4()));
    let source_dir = root.join("source");
    let manifest_dir = source_dir.join("share/modules/model-pack");
    std::fs::create_dir_all(&manifest_dir).unwrap();
    std::fs::create_dir_all(source_dir.join("bin")).unwrap();
    let binary = source_dir.join("bin/provider");
    let bytes = b"test-only template package";
    std::fs::write(&binary, bytes).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        manifest_dir.join("module.json"),
        json!({
            "id": "model-pack", "version": "1", "command": ["bin/provider"],
            "exports": {"model": ["*"]},
            "sha256": format!("{:x}", Sha256::digest(bytes)),
            "model_connections": [{
                "id": "sample", "title": "Sample", "description": "",
                "module_id": "work", "module_config": {}, "env_allowlist": []
            }]
        })
        .to_string(),
    )
    .unwrap();
    let locations = Locations {
        cache: root.join("cache"),
        extensions: root.join("extensions"),
        bundled_extensions: root.join("bundled-extensions"),
        plugins: root.join("plugins"),
        skills: root.join("skills"),
        modules: root.join("modules"),
    };
    let source = Source {
        url: "https://example.invalid/catalog".into(),
        branch: None,
    };
    let entry = Entry {
        id: "model-pack".into(),
        kind: Kind::ProcessModule,
        title: "Model pack".into(),
        description: String::new(),
        category: "model".into(),
        version: "1".into(),
        path: ".".into(),
        source: None,
    };
    let catalog = Catalog {
        root: source_dir,
        revision: None,
        title: "Fixture".into(),
        categories: Vec::new(),
        entries: vec![entry.clone()],
        problems: Vec::new(),
    };
    let profile = root.join("config.toml");
    let source_profile = br#"[components.active-provider]
command = "old-provider"
[components.active-provider.exports.model.existing]
"#;
    std::fs::write(&profile, source_profile).unwrap();
    let installed = install::prepare(
        &locations,
        &source,
        &catalog,
        &entry,
        None,
        &profile,
        Default::default(),
    )
    .unwrap();
    let Target::Component {
        command, exports, ..
    } = &installed.target
    else {
        panic!("expected installed process package");
    };
    assert!(model_templates_only(exports));
    let mut concrete = exports.clone();
    concrete.insert("model".into(), vec!["work".into()]);
    assert!(!model_templates_only(&concrete));
    let mut mixed = exports.clone();
    mixed.insert("tool".into(), vec!["search".into()]);
    assert!(!model_templates_only(&mixed));
    let prepared_command = command.clone();

    let mut preferences = Preferences::default();
    assert!(!preferences.would_replace(&installed));
    preferences.remember(installed.clone());
    // If a second window was staging a fresh template concurrently, saving
    // that receipt would now replace this one even without a captured old receipt.
    let mut racing = installed;
    racing.version = "2".into();
    assert!(preferences.would_replace(&racing));
    racing.source.branch = Some("next".into());
    assert!(!preferences.would_replace(&racing));
    racing.source.branch = None;
    racing.profile = Some(root.join("another-profile.toml"));
    assert!(!preferences.would_replace(&racing));
    let preferences: Preferences =
        serde_json::from_slice(&serde_json::to_vec(&preferences).unwrap()).unwrap();
    assert!(install::receipt(&preferences.installed, &source, &entry, &profile).is_some());
    let discovery = discover_with_root(&preferences.installed, None);
    assert!(discovery.problems.is_empty(), "{:?}", discovery.problems);
    assert_eq!(discovery.choices.len(), 1);
    let request = discovery.choices[0]
        .request("new-connection", &ConfigBuilderSnapshot::default())
        .unwrap();
    let package = &request.component_packages[0];
    assert_eq!(package.command, prepared_command);
    assert_eq!(package.exports["model"], ["new-connection"]);
    assert!(package.replace.is_empty());
    assert!(request.model.is_none());
    assert_eq!(std::fs::read(&profile).unwrap(), source_profile);
    std::fs::remove_dir_all(root).unwrap();
}

fn choice() -> Choice {
    Choice {
        package: "fixture".into(),
        command: vec!["/synthetic/module".into()],
        icon: Some("lucide:plug".into()),
        named: true,
        template: Template {
            id: "api".into(),
            title: "Synthetic API".into(),
            description: String::new(),
            module_id: "work".into(),
            module_config: json!({"implementation":"synthetic"}),
            env_allowlist: vec!["PATH".into(), "SYNTHETIC_KEY".into()],
            auth: None,
        },
    }
}

#[test]
fn creation_instantiates_concrete_export_and_preserves_existing_connections_and_selection() {
    let mut snapshot = ConfigBuilderSnapshot::default();
    snapshot.model = Some("cheap".into());
    snapshot.module_config.insert(
        "model".into(),
        BTreeMap::from([(
            "existing".into(),
            json!({"provider":"unchanged","api_key":"synthetic-existing"}),
        )]),
    );
    let request = choice().request("personal", &snapshot).unwrap();
    assert_eq!(request.component_packages.len(), 1);
    let package = &request.component_packages[0];
    assert_eq!(package.exports["model"], vec!["personal"]);
    assert_eq!(package.icon.as_deref(), Some("lucide:plug"));
    assert_eq!(package.env_allowlist, vec!["PATH", "SYNTHETIC_KEY"]);
    assert!(
        request.module_config.is_empty(),
        "never send a stale whole-slot replacement"
    );
    assert_eq!(
        package.initial_config["model"]["personal"],
        json!({"implementation":"synthetic"})
    );
    assert!(!package.initial_config["model"].contains_key("existing"));
    assert!(request.model.is_none());
    assert!(request.models.is_none());
    assert!(request.role_models.is_none());
}

#[test]
fn instance_names_avoid_registered_and_unbound_config_keys_and_never_submit_wildcards() {
    let mut snapshot = ConfigBuilderSnapshot::default();
    snapshot.model_modules.push(ConfigBuilderModule {
        id: "work".into(),
        ..Default::default()
    });
    snapshot.module_config.insert(
        "model".into(),
        BTreeMap::from([("work-2".into(), json!({}))]),
    );
    let choice = choice();
    snapshot.plugins = serde_json::from_value(json!([{
        "id": "model-work-3", "command": "fixture", "exports": [], "tool_packs": []
    }]))
    .unwrap();
    assert_eq!(choice.available_id(&snapshot), "work-3");
    let request = choice.request("work-3", &snapshot).unwrap();
    assert_eq!(request.component_packages[0].id, "model-work-3-2");
    assert_eq!(request.component_packages[0].exports["model"], ["work-3"]);
    for name in ["work", "work-2", "*", "", " bad", "x\ny"] {
        assert!(choice.request(name, &snapshot).is_err(), "{name:?}");
    }
    let mut fixed = choice.clone();
    fixed.named = false;
    assert!(fixed.request("other", &snapshot).is_err());
}

#[test]
fn module_metadata_and_executable_are_validated_before_offering_creation() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("build/verification")
        .join(format!("connection-template-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("bin")).unwrap();
    std::fs::write(root.join("bin/demo"), b"synthetic executable").unwrap();
    let path = root.join("module.json");
    let mut manifest = json!({"id":"fixture","version":"1","icon":"./logo.svg","command":["bin/demo"],"exports":{"model":["*"]},"sha256":format!("{:x}",Sha256::digest(b"synthetic executable")),"model_connections":[{"id":"synthetic","title":"Synthetic","description":"test","module_id":"work","module_config":{"implementation":"synthetic"},"env_allowlist":["PATH"]}]});
    std::fs::write(&path, manifest.to_string()).unwrap();
    let choices = read_choices(&path, &root, &[]).unwrap();
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].icon.as_deref(), root.join("./logo.svg").to_str());
    assert!(choices[0].named);
    assert!(Path::new(&choices[0].command[0]).is_absolute());
    std::fs::write(root.join("bin/demo"), b"modified executable").unwrap();
    assert!(read_choices(&path, &root, &[]).is_err());
    manifest["model_connections"][0]["module_id"] = json!("*");
    std::fs::write(&path, manifest.to_string()).unwrap();
    assert!(read_choices(&path, &root, &[]).is_err());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn installed_provider_manifest_must_match_recorded_id_version_and_argv() {
    use crate::catalog::Source;

    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("build/verification")
        .join(format!("connection-association-{}", uuid::Uuid::new_v4()));
    let directory = root.join("share/modules/demo");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::create_dir_all(root.join("bin")).unwrap();
    let executable = root.join("bin/demo");
    let bytes = b"synthetic executable";
    std::fs::write(&executable, bytes).unwrap();
    std::fs::write(root.join("bin/other"), bytes).unwrap();
    let path = directory.join("module.json");
    let exports = BTreeMap::from([("model".into(), vec!["*".into()])]);
    let manifest = json!({
        "id": "demo", "version": "1", "command": ["bin/demo", "--stable"],
        "exports": exports, "sha256": format!("{:x}", Sha256::digest(bytes)),
        "model_connections": [{
            "id": "synthetic", "title": "Synthetic", "description": "",
            "module_id": "work", "module_config": {}, "env_allowlist": []
        }]
    });
    let receipt = Installed {
        source: Source {
            url: "https://example.invalid/catalog".into(),
            branch: None,
        },
        entry: "demo".into(),
        version: "1".into(),
        kind: Kind::ProcessModule,
        profile: Some(root.join("profile.toml")),
        target: Target::Component {
            path: root.clone(),
            command: vec![executable.to_str().unwrap().into(), "--stable".into()],
            exports,
            icon: None,
        },
    };
    let write = |manifest: &Value| std::fs::write(&path, manifest.to_string()).unwrap();
    let discover = |receipt: &Installed| discover_with_root(std::slice::from_ref(receipt), None);

    write(&manifest);
    let result = discover(&receipt);
    assert!(result.problems.is_empty(), "{:?}", result.problems);
    let request = result.choices[0]
        .request("work", &ConfigBuilderSnapshot::default())
        .unwrap();
    assert_eq!(
        request.component_packages[0].command,
        [executable.to_str().unwrap(), "--stable"]
    );

    for (field, replacement) in [
        ("id", json!("different")),
        ("version", json!("2")),
        ("command", json!(["bin/other", "--stable"])),
        ("command", json!(["bin/demo"])),
        ("command", json!(["bin/demo", "--different"])),
    ] {
        let mut changed = manifest.clone();
        changed[field] = replacement;
        write(&changed);

        let result = discover(&receipt);
        assert!(result.choices.is_empty(), "{field}");
        assert_eq!(result.problems.len(), 1, "{field}");
        assert!(result.problems[0].contains("не соответствуют сохранённой установке"));

        // With no recorded association the same manifest is still usable.
        let bundled = discover_with_root(&[], Some(&root));
        assert_eq!(bundled.choices.len(), 1, "{field}: {:?}", bundled.problems);
    }

    // Matching the version from one profile and the argv from another
    // would accept a launch that neither installer recorded.
    let mut mixed_manifest = manifest.clone();
    mixed_manifest["command"] = json!(["bin/demo", "--different"]);
    write(&mixed_manifest);
    let mut other = receipt.clone();
    other.profile = Some(root.join("other.toml"));
    other.version = "2".into();
    let Target::Component { command, .. } = &mut other.target else {
        unreachable!();
    };
    command[1] = "--different".into();
    let mut legacy = receipt.clone();
    legacy.version.clear();
    let result = discover_with_root(&[legacy.clone(), other.clone(), receipt.clone()], None);
    assert!(result.choices.is_empty());
    assert_eq!(result.problems.len(), 1);
    write(&manifest);
    for records in [[other.clone(), receipt.clone()], [receipt.clone(), other]] {
        let result = discover_with_root(&records, None);
        assert!(result.problems.is_empty(), "{:?}", result.problems);
        assert_eq!(result.choices.len(), 1);
        assert_eq!(result.choices[0].command[1], "--stable");
    }

    let mut newer_manifest = manifest;
    newer_manifest["version"] = json!("3");
    write(&newer_manifest);
    let mut relative = receipt;
    let Target::Component { command, .. } = &mut relative.target else {
        unreachable!();
    };
    command[0] = "bin/demo".into();
    for record in [legacy, relative] {
        let result = discover(&record);
        assert!(result.problems.is_empty(), "{:?}", result.problems);
        assert_eq!(result.choices.len(), 1);
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn discovery_skips_sdk_directories_and_nonproviders_but_reports_broken_provider_packages() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("build/verification")
        .join(format!("connection-discovery-{}", uuid::Uuid::new_v4()));
    let modules = root.join("share/modules");
    for id in ["claude-command-hooks", "hook-process", "nonprovider"] {
        std::fs::create_dir_all(modules.join(id)).unwrap();
    }
    std::fs::write(
        modules.join("nonprovider/module.json"),
        json!({
            "id": "nonprovider", "version": "1", "command": ["bin/not-installed"],
            "exports": {"hook": ["synthetic"]}, "sha256": "not-validated-for-nonproviders"
        })
        .to_string(),
    )
    .unwrap();
    let discover = || discover_with_root(&[], Some(&root));
    let discovery = discover();
    assert!(discovery.choices.is_empty());
    assert!(discovery.problems.is_empty(), "{:?}", discovery.problems);
    std::fs::write(root.join("not-directory"), b"synthetic file").unwrap();
    assert!(read_choices(&root.join("not-directory/module.json"), &root, &[]).is_err());

    for id in ["malformed-provider", "missing-executable"] {
        std::fs::create_dir_all(modules.join(id)).unwrap();
    }
    std::fs::write(modules.join("malformed-provider/module.json"), b"{").unwrap();
    std::fs::write(
        modules.join("missing-executable/module.json"),
        json!({
            "id": "missing-executable", "version": "1", "command": ["bin/not-installed"],
            "exports": {"model": ["*"]}, "sha256": "unavailable",
            "model_connections": [{
                "id": "synthetic", "title": "Synthetic", "description": "test",
                "module_id": "work", "module_config": {}, "env_allowlist": []
            }]
        })
        .to_string(),
    )
    .unwrap();
    let discovery = discover();
    assert!(discovery.choices.is_empty());
    assert_eq!(discovery.problems.len(), 2, "{:?}", discovery.problems);
    for id in ["malformed-provider", "missing-executable"] {
        assert!(
            discovery
                .problems
                .iter()
                .any(|problem| problem.starts_with(&format!("{id}:"))),
            "{id}: {:?}",
            discovery.problems
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn discovery_keeps_provider_validation_and_first_choice_for_duplicate_command() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("build/verification")
        .join(format!("connection-order-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("bin")).unwrap();
    std::fs::write(root.join("bin/demo"), b"synthetic executable").unwrap();
    let modules = root.join("share/modules");
    // Create z before a: the winner comes from sorted paths, not directory order.
    for (dir, package) in [("z-choice", "second"), ("a-choice", "first")] {
        std::fs::create_dir_all(modules.join(dir)).unwrap();
        let manifest = json!({
            "id": package, "version": "", "command": ["bin/demo"],
            "exports": {"model": ["*"]},
            "sha256": format!("{:x}", Sha256::digest(b"synthetic executable")),
            "model_connections": [{
                "id": "synthetic", "title": "Synthetic", "description": "",
                "module_id": "work", "module_config": {}, "env_allowlist": []
            }]
        });
        std::fs::write(modules.join(dir).join("module.json"), manifest.to_string()).unwrap();
    }
    std::fs::write(modules.join("not-a-directory"), b"synthetic file").unwrap();
    let result = discover_with_root(&[], Some(&root));
    assert_eq!(result.choices.len(), 1);
    assert_eq!(result.choices[0].package, "first");
    assert_eq!(
        result.choices[0].command,
        [root.join("bin/demo").to_str().unwrap()]
    );
    assert_eq!(result.problems.len(), 1);
    assert!(result.problems[0].starts_with("not-a-directory:"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn discovery_keeps_receipted_versions_separate_and_rejects_changed_bytes() {
    use crate::catalog::{Preferences, Source, schema::Kind};

    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("build/verification")
        .join(format!("connection-receipts-{}", uuid::Uuid::new_v4()));
    let install = |version: &str, bytes: &[u8]| {
        let path = root.join(version);
        let manifest_dir = path.join("share/modules/demo");
        std::fs::create_dir_all(&manifest_dir).unwrap();
        std::fs::create_dir_all(path.join("bin")).unwrap();
        let program = path.join("bin/demo");
        std::fs::write(&program, bytes).unwrap();
        let exports = BTreeMap::from([("model".into(), vec!["*".into()])]);
        std::fs::write(
            manifest_dir.join("module.json"),
            json!({
                "id": "demo", "version": version, "command": ["bin/demo"],
                "exports": exports, "sha256": format!("{:x}", Sha256::digest(bytes)),
                "model_connections": [{
                    "id": "synthetic", "title": "Synthetic", "description": "",
                    "module_id": "work", "module_config": {}, "env_allowlist": []
                }]
            })
            .to_string(),
        )
        .unwrap();
        let receipt = Installed {
            source: Source {
                url: "https://example.invalid/catalog".into(),
                branch: None,
            },
            entry: "demo".into(),
            version: version.into(),
            kind: Kind::ProcessModule,
            profile: Some(root.join(format!("profile-{version}.toml"))),
            target: Target::Component {
                path,
                command: vec![program.to_str().unwrap().into()],
                exports,
                icon: None,
            },
        };
        (receipt, program)
    };
    let (a, a_program) = install("1", b"version A");
    let (b, b_program) = install("2", b"version B");
    let mut prefs = Preferences::default();
    prefs.remember(a);

    let commands = |discovery: &Discovery| {
        discovery
            .choices
            .iter()
            .map(|choice| {
                let request = choice
                    .request("work", &ConfigBuilderSnapshot::default())
                    .unwrap();
                std::path::PathBuf::from(&request.component_packages[0].command[0])
            })
            .collect::<BTreeSet<_>>()
    };
    let discovery = discover_with_root(&prefs.installed, None);
    assert_eq!(commands(&discovery), BTreeSet::from([a_program.clone()]));
    assert!(discovery.problems.is_empty(), "{:?}", discovery.problems);

    prefs.remember(b);
    let discovery = discover_with_root(&prefs.installed, None);
    assert_eq!(
        commands(&discovery),
        BTreeSet::from([a_program.clone(), b_program.clone()]),
    );
    assert!(discovery.problems.is_empty(), "{:?}", discovery.problems);

    std::fs::write(&b_program, b"changed version B").unwrap();
    let discovery = discover_with_root(&prefs.installed, None);
    assert_eq!(commands(&discovery), BTreeSet::from([a_program.clone()]));
    assert_eq!(discovery.problems.len(), 1, "{:?}", discovery.problems);
    assert!(discovery.problems[0].contains("не соответствует module.json"));
    assert_eq!(std::fs::read(a_program).unwrap(), b"version A");
    std::fs::remove_dir_all(root).unwrap();
}
