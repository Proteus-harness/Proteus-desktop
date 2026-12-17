//! Run the real installer in a headless settings window. The only origin is a
//! synthetic local Git repository. The HTTP agent and its storage are supplied
//! explicitly so this can check a particular unpacked release.
use super::super::items::Status;
use crate::{
    api::Api,
    catalog::{Locations, Source, Target, git, schema},
    tabs::ChatKey,
    ui::{
        prefs,
        settings::{SettingsContext, SettingsView},
    },
};
use gpui_kit::{AppContext as _, Entity, WeakEntity};
use proteus_contracts::app_protocol::http::SendRequest;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(20);
const BIN: &str = "PROTEUS_TEST_CATALOG_BIN_DIR";
const CHILD: &str = "PROTEUS_LIVE_CATALOG_TEST_HOME";
const TOKEN: &str = "synthetic-catalog-test";
const PACKAGE: &str = "gated-package";

#[::core::prelude::v1::test]
#[ignore = "requires PROTEUS_TEST_CATALOG_BIN_DIR with the packaged Core and SessionStorage"]
fn live_catalog_update_keeps_active_workers() {
    let bin = PathBuf::from(env::var_os(BIN).expect(BIN))
        .canonicalize()
        .unwrap();
    for name in ["proteus", "proteus-session-storage-module"] {
        assert!(bin.join(name).is_file(), "missing {name}");
    }
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("build/verification");
    fs::create_dir_all(&scratch).unwrap();
    let scratch = scratch.canonicalize().unwrap();
    // Locations, inventory and Git all consult the process environment. Isolate
    // the entire test process instead of changing HOME in a parallel test suite.
    if let Some(child) = env::var_os(CHILD) {
        let root = PathBuf::from(child).canonicalize().unwrap();
        assert_eq!(root.parent(), Some(scratch.as_path()));
        assert_eq!(env::current_dir().unwrap(), root);
        assert_eq!(env::var_os("HOME").as_deref(), Some(root.as_os_str()));
        run(&root, &bin);
        fs::write(root.join("passed"), b"ok").unwrap();
        return;
    }
    let root = scratch.join(format!("live-catalog-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    let status = Command::new(env::current_exe().unwrap())
        .args([
            "live_catalog_update_keeps_active_workers",
            "--ignored",
            "--test-threads=1",
            "--nocapture",
        ])
        .env_clear()
        .env(BIN, &bin)
        .env(CHILD, &root)
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &root)
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("PROTEUS_HOME", root.join("runtime"))
        .env("PROTEUS_BIN", bin.join("proteus"))
        .env("PROTEUS_CONFIG_HOME", root.join("agent-config"))
        .env("PROTEUS_EXTENSIONS_DIR", root.join("extensions"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .current_dir(&root)
        .status();
    let completed = root.join("passed").is_file();
    fs::remove_dir_all(&root).unwrap();
    assert!(status.unwrap().success() && completed);
}

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(bin: &Path, profile: &Path) -> (Server, Api, PathBuf) {
    let mut server = Server(
        Command::new(bin.join("proteus"))
            .arg("--config")
            .arg(profile)
            .arg("--cwd")
            .arg(env::current_dir().unwrap())
            .args([
                "--new-session",
                "server",
                "http",
                "--port",
                "0",
                "--token",
                TOKEN,
                "--ready-stdout",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = server.0.stdout.take().unwrap();
    let (ready, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(value) = serde_json::from_str::<Value>(&line)
                && value["type"] == "http_ready"
            {
                let _ = ready.try_send(value["origin"].as_str().unwrap().to_owned());
            }
        }
    });
    let origin = receive.recv_timeout(TIMEOUT).unwrap();
    let port = origin
        .strip_prefix("http://127.0.0.1:")
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let api = Api::new(&format!("http://127.0.0.1:{port}"), TOKEN);
    let session = api.bootstrap().unwrap().session_dir.unwrap();
    assert!(session.starts_with(env::current_dir().unwrap()));
    (server, api, session)
}

fn git_command(repo: &Path, args: &[&str]) {
    assert!(
        Command::new("git")
            .current_dir(repo)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false"
            ])
            .args(args)
            .status()
            .unwrap()
            .success()
    );
}

fn install(
    window: &mut ::gpui::VisualTestContext,
    view: &Entity<SettingsView>,
    repo: &Path,
    version: &str,
    expected: Status,
) -> PathBuf {
    let mut index = json!({
        "format": 1, "title": "Synthetic",
        "categories": [{"id":"tools","title":"Tools"}],
        "entries": [{"id":PACKAGE,"kind":"process_module","title":"Gated workflow",
            "category":"tools","version":version,"path":"package",
            "source":{"path":".","build":["python3","build.py"],"artifact":"worker.zip"}}]
    });
    if version == "2" {
        // Updating a worker with a ready script requires no build on the user's machine.
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::PermissionsExt;
        index["entries"][0]
            .as_object_mut()
            .unwrap()
            .remove("source");
        let root = repo.join("package");
        let manifest = root.join("share/modules").join(PACKAGE);
        fs::create_dir_all(&manifest).unwrap();
        fs::create_dir_all(root.join("bin")).unwrap();
        let worker = include_str!("gated_workflow.py").replace("@VERSION@", version);
        fs::write(root.join("bin/gate"), &worker).unwrap();
        fs::set_permissions(root.join("bin/gate"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(manifest.join("module.json"), json!({
            "id":PACKAGE, "version":version, "command":["bin/gate"],
            "exports":{"workflow":["gate"]}, "sha256":format!("{:x}",Sha256::digest(worker.as_bytes()))
        }).to_string()).unwrap();
    }
    fs::write(repo.join(schema::INDEX), index.to_string()).unwrap();
    git_command(repo, &["add", "."]);
    git_command(repo, &["commit", "-qm", version]);
    let source = Source {
        url: repo.to_string_lossy().into_owned(),
        branch: None,
    };
    let catalog = git::refresh(&Locations::local().unwrap().cache, &source).unwrap();
    assert!(catalog.problems.is_empty(), "{:?}", catalog.problems);
    let entry = catalog.entries[0].clone();
    assert_eq!(entry.version, version);
    window.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.catalogs.loaded = vec![(source.clone(), catalog.into())];
            let receipts = &prefs::current(cx).catalogs.installed;
            assert_eq!(view.catalog_items(receipts)[0].status, expected);
            view.install_catalog_entry(source, entry, cx);
            assert!(view.catalogs.operation.is_some());
        })
    });
    window.run_until_parked();
    view.read_with(&*window, |view, cx| {
        assert!(view.catalogs.operation.is_none());
        let (error, message) = view.catalogs.message.as_ref().unwrap();
        assert_eq!(*error, version == "3", "{message}");
        if *error {
            assert!(
                message.contains("package does not declare component export"),
                "{message}"
            );
        }
        let receipts = &prefs::current(cx).catalogs.installed;
        assert_eq!(receipts.len(), 1);
        let active = &receipts[0];
        assert_eq!(active.entry, PACKAGE);
        assert_eq!(active.version, if *error { "2" } else { version });
        let Target::Component { command, .. } = &active.target else {
            panic!("missing component receipt")
        };
        let owner = view
            .snapshot()
            .unwrap()
            .plugins
            .iter()
            .find(|p| p.id == PACKAGE)
            .unwrap();
        assert_eq!(owner.command, command[0]);
        PathBuf::from(&command[0])
    })
}

fn wait_for(mut check: impl FnMut() -> bool) {
    let started = Instant::now();
    while !check() {
        assert!(
            started.elapsed() < TIMEOUT,
            "expected workflow event did not arrive"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn send(api: &Api, session: &Path, text: &str) {
    api.send(&SendRequest {
        id: None,
        session_dir: session.into(),
        text: text.into(),
        images: vec![],
        options: Default::default(),
    })
    .unwrap();
    // /send-async admits the turn before the first durable write. Querying
    // history immediately can race the creation of the Conversation owner.
    api.finish_session_draft(session);
    wait_for(|| {
        api.sessions()
            .unwrap()
            .iter()
            .any(|row| row.session_dir == session && row.message_count > 0)
    });
}

#[track_caller]
fn replies(api: &Api, session: &Path) -> Vec<String> {
    api.initial_history_page(session)
        .unwrap()
        .messages
        .into_iter()
        .filter(|m| m.role == "assistant" && !m.streaming)
        .map(|m| m.text)
        .collect()
}

/// Do not race /history/page against the final append. A pinned page can
/// correctly reject a source that changed while its recovery was running.
#[track_caller]
fn expect_reply(api: &Api, session: &Path, expected: &str) {
    wait_for(|| {
        api.sessions().unwrap().iter().any(|row| {
            row.session_dir == session
                && row.message_count >= 2
                && row.activity.as_ref().is_none_or(|a| a.running_runs == 0)
        })
    });
    assert_eq!(replies(api, session), [expected]);
}

fn run(root: &Path, bin: &Path) {
    let repo = root.join("fixture");
    fs::create_dir_all(repo.join("package")).unwrap();
    fs::write(repo.join("package/README.md"), "Synthetic workflow").unwrap();
    fs::write(repo.join("build.py"), include_str!("fixture_build.py")).unwrap();
    fs::write(
        repo.join("gated_workflow.py"),
        include_str!("gated_workflow.py"),
    )
    .unwrap();
    git_command(&repo, &["init", "-q", "-b", "main"]);
    let path = root.join("profile.json");
    fs::write(
        &path,
        json!({
            "profile":{"name":"synthetic-catalog"},
            "active_provider":null,"providers":{},
            "agent_control":{"surface":"none","roles":[]},
            "components":{"storage":{"command":bin.join("proteus-session-storage-module"),
                "exports":{"session_storage":{"conversation":{}}}}},
            "modules":{"session_storage":"conversation"}
        })
        .to_string(),
    )
    .unwrap();

    let (server, api, a) = start(bin, &path);
    let mut cx = ::gpui::TestAppContext::single();
    cx.update(|cx| {
        gpui_kit::init(cx);
        prefs::init_in_memory(cx);
    });
    let window = cx.add_empty_window();
    let view = window.update(|window, cx| {
        cx.new(|cx| {
            SettingsView::new(
                WeakEntity::new_invalid(),
                SettingsContext::for_chat(Some(ChatKey::Proteus(a.clone())), || Some(api.clone())),
                window,
                cx,
            )
        })
    });
    window.run_until_parked();
    let first = install(window, &view, &repo, "1", Status::Available);
    window.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.update_draft(cx, |draft| {
                draft.modules.insert("workflow".into(), "gate".into());
            });
            assert!(view.can_save());
            view.save(cx);
        })
    });
    window.run_until_parked();
    assert!(
        api.config_builder(&a)
            .unwrap()
            .active_modules
            .iter()
            .any(|m| m.slot == "workflow" && m.id == "gate")
    );
    send(&api, &a, "hold");
    wait_for(|| root.join("entered-1").exists());
    let second = install(window, &view, &repo, "2", Status::Update);
    let b = api.new_session(None, None).unwrap().session_dir;
    send(&api, &b, "hold");
    wait_for(|| root.join("entered-2").exists());

    // A failed publication leaves both the receipt and Core profile on B.
    let before = fs::read(&path).unwrap();
    assert_eq!(install(window, &view, &repo, "3", Status::Update), second);
    assert_eq!(fs::read(&path).unwrap(), before);

    // The same catalog republishes version 1 while both older calls are held.
    let rollback = install(window, &view, &repo, "1", Status::Update);
    assert_ne!(first, second);
    assert_ne!(first, rollback);
    for (path, version) in [(&first, "1"), (&second, "2"), (&rollback, "1")] {
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            include_str!("gated_workflow.py").replace("@VERSION@", version)
        );
    }
    let restored = api.new_session(None, None).unwrap().session_dir;
    send(&api, &restored, "now");
    expect_reply(&api, &restored, "completed-1");
    for dir in [&a, &b] {
        assert!(replies(&api, dir).is_empty());
    }
    for (dir, version) in [(&b, "2"), (&a, "1")] {
        fs::write(root.join(format!("release-{version}")), b"").unwrap();
        expect_reply(&api, dir, &format!("completed-{version}"));
        assert!(dir.join(".conversation").is_dir());
        assert!(!dir.join("journal.jsonl").exists());
    }
    drop(server);
    let (_restart, api, new) = start(bin, &path);
    assert_eq!(replies(&api, &a), ["completed-1"]);
    assert_eq!(replies(&api, &b), ["completed-2"]);
    assert!(
        api.config_builder(&new)
            .unwrap()
            .plugins
            .iter()
            .any(|p| p.id == PACKAGE && Path::new(&p.command) == rollback)
    );
    send(&api, &new, "after restart");
    expect_reply(&api, &new, "completed-1");
}
