use super::*;

#[::core::prelude::v1::test]
fn restart_hint_is_the_requested_retained_absolute_session_only() {
    let retained = std::collections::HashSet::from([
        PathBuf::from("/fixture/project-a/selected"),
        PathBuf::from("/fixture/project-b/other"),
        PathBuf::from("relative"),
    ]);
    let selected = Path::new("/fixture/project-a/selected");
    assert_eq!(restart_preference(selected, &retained), Some(selected));
    assert!(restart_preference(Path::new("/fixture/missing"), &retained).is_none());
    assert!(restart_preference(Path::new("relative"), &retained).is_none());
    assert!(restart_preference(selected, &Default::default()).is_none());
}

#[::core::prelude::v1::test]
fn actual_backend_exit_only_releases_the_matching_shared_connection() {
    let cx = ::gpui::TestAppContext::single();
    let windows = WindowGroup::default();
    let old = Api::new("http://127.0.0.1:1", "synthetic-old");
    let current = Api::new("http://127.0.0.1:1", "synthetic-current");
    windows.set_core(current.clone(), None);

    cx.update(|cx| windows.server_stopped(old.connection_id(), "late old process exit", cx));
    assert!(windows.has_core_connection(current.connection_id()));
    cx.update(|cx| windows.server_stopped(current.connection_id(), "actual process exited", cx));
    assert!(!windows.has_core_connection(current.connection_id()));
}

#[::core::prelude::v1::test]
fn actual_project_http_callback_checks_catalog_epoch_before_sidebar_mutation() {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::net::TcpListener;
    use std::time::Duration;

    // Navigation and catalog ownership are independent. In both cases a newer
    // destination owns focus; only the non-invalidated read may refresh metadata.
    for invalidate_catalog in [false, true] {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let api = Api::new(
            &format!("http://{}", server.local_addr().unwrap()),
            "synthetic-project-catalog",
        );
        let project = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let summary = proteus_contracts::app_protocol::AppSessionSummary::new(
            "/synthetic/deleted-session".into(),
            uuid::Uuid::from_u128(903),
            project.clone(),
            1,
            None,
            Some("old catalog row".into()),
        );
        let body = serde_json::to_string(&vec![summary]).unwrap();
        let worker = std::thread::spawn(move || {
            let (mut socket, _) = server.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            assert_eq!(first, "GET /sessions?order=created HTTP/1.1\r\n");
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
            }
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });
        let mut cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
            prefs::update(cx, |prefs| {
                prefs.preferred_agent = crate::conversations::AgentKind::Proteus
            });
        });
        let window = cx.add_empty_window();
        let workspace = window.update(|window, cx| cx.new(|cx| Workspace::test_empty(window, cx)));
        window.update(|window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.windows.set_core(api.clone(), None);
                workspace.open_project(project, window, cx);
                if invalidate_catalog {
                    workspace.session_catalog_epoch =
                        workspace.session_catalog_epoch.wrapping_add(1);
                }
                assert!(workspace.begin_navigation(cx));
            });
        });
        cx.run_until_parked();
        worker.join().unwrap();
        workspace.read_with(&cx, |workspace, _| {
            assert_eq!(
                workspace.api.as_ref().unwrap().connection_id(),
                api.connection_id()
            );
            assert_eq!(workspace.sessions.len(), usize::from(!invalidate_catalog));
            assert!(workspace.active_chat.is_none());
            assert!(workspace.opening.is_empty());
        });
    }
}

#[::core::prelude::v1::test]
fn retained_readonly_detach_is_atomic_when_the_window_opens_or_fails() {
    use crate::ui::extensions::SurfaceView;
    use proteus_contracts::app_protocol::AppSubagentSession;

    struct Inert(Option<Entity<Workspace>>);
    impl Render for Inert {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    fn fail(
        _: DetachedWorkspace,
        cx: &mut App,
    ) -> Task<anyhow::Result<(AnyWindowHandle, Entity<Workspace>)>> {
        cx.spawn(async |_| anyhow::bail!("synthetic window failure"))
    }

    fn open(
        seed: DetachedWorkspace,
        cx: &mut App,
    ) -> Task<anyhow::Result<(AnyWindowHandle, Entity<Workspace>)>> {
        let opening = gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
            let (workspace, _) = seed.mount(window, cx);
            // Keep the new workspace alive without rendering a production
            // chat, probing the extension catalog, or starting a backend.
            cx.new(|_| Inert(Some(workspace)))
        });
        cx.spawn(async move |cx| {
            let (handle, root) = opening.await?;
            let workspace = root.read_with(cx, |root, _| root.0.as_ref().unwrap().clone());
            Ok((handle, workspace))
        })
    }

    let owner = tabs::codex("synthetic-readonly-owner");
    let document_id = |number: u128| {
        crate::ui::chat::readonly::Target {
            owner: owner.clone(),
            parent: owner.clone(),
            child_thread_id: None,
            session: AppSubagentSession {
                session_id: uuid::Uuid::from_u128(number),
                session_dir: std::env::temp_dir().join(format!("synthetic-detached-{number}")),
            },
        }
        .id()
    };
    let closed = document_id(1);
    let sibling = document_id(2);
    let id = document_id(3);
    let caption = SharedString::from("Saved child caption");
    let mut original_layout = TabLayout::default();
    for tab in [&closed, &sibling, &id] {
        original_layout.open(tab, |_| false);
    }
    original_layout.close(&closed);
    original_layout.set_pinned(&id, true);
    assert_eq!(
        original_layout.closed_ids().collect::<Vec<_>>(),
        [closed.as_str()]
    );

    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::init(cx);
        prefs::init_in_memory(cx);
    });
    let window = app
        .add_empty_window()
        .update(|window, _| window.window_handle());
    let (source, group, rehosts, identity, sibling_identity, source_window, windows_before) =
        window
            .update(&mut app, |_, window, cx| {
                let source_window = window.window_handle().window_id();
                let windows_before = cx.windows().len();
                let rehosts = Rc::new(RefCell::new(Vec::new()));
                let log = rehosts.clone();
                let source = cx.new(|cx| Workspace::test_empty(window, cx));
                let subject = cx.new(|_| Inert(None));
                let sibling_view = cx.new(|_| Inert(None));
                let identity = subject.entity_id();
                let sibling_identity = sibling_view.entity_id();
                let group = source.update(cx, |workspace, cx| {
                    workspace.sessions = vec![crate::conversations::from_codex(
                        &crate::agents::codex::Summary {
                            id: "synthetic-detached-catalog-row".into(),
                            title: "Catalog title at detach".into(),
                            ..Default::default()
                        },
                    )]
                    .into();
                    workspace.layout = original_layout.clone();
                    workspace
                        .spaces
                        .set_active(Some(&owner), original_layout.clone());
                    workspace.space_views.documents.insert(
                        id.clone(),
                        SurfaceView {
                            view: subject.into(),
                            focus: cx.focus_handle(),
                            rehost: Rc::new(move |workspace, window, cx| {
                                let window_id = window.window_handle().window_id();
                                assert_eq!(cx.current_execution_window_id(), Some(window_id));
                                log.borrow_mut().push((workspace.entity_id(), window_id));
                            }),
                        },
                    );
                    workspace.space_views.documents.insert(
                        sibling.clone(),
                        SurfaceView {
                            view: sibling_view.into(),
                            focus: cx.focus_handle(),
                            rehost: Rc::new(|_, _, _| panic!("the sibling tab must not move")),
                        },
                    );
                    workspace
                        .space_views
                        .titles
                        .insert(id.clone(), caption.clone());
                    workspace
                        .windows
                        .persist(cx.entity_id(), &workspace.spaces, cx);
                    workspace.windows.clone()
                });
                (
                    source,
                    group,
                    rehosts,
                    identity,
                    sibling_identity,
                    source_window,
                    windows_before,
                )
            })
            .unwrap();
    let saved = group.0.borrow().saved_layout();
    window
        .update(&mut app, |_, window, cx| {
            group.0.borrow_mut().open_detached_window = Some(fail);
            source.update(cx, |workspace, cx| workspace.detach_tab(&id, window, cx));
        })
        .unwrap();
    app.run_until_parked();
    app.update(|cx| {
        {
            let source = source.read(cx);
            assert_eq!(source.layout, original_layout);
            assert_eq!(source.space_views.documents[&id].view.entity_id(), identity);
            assert_eq!(
                source.space_views.documents[&sibling].view.entity_id(),
                sibling_identity
            );
            assert_eq!(source.space_views.titles[&id], caption);
            assert!(Rc::ptr_eq(&source.windows.0, &group.0));
        }
        assert_eq!(cx.windows().len(), windows_before);
        assert_eq!(group.0.borrow().windows.len(), 1);
        assert_eq!(group.0.borrow().saved_layout(), saved);
        assert!(rehosts.borrow().is_empty());
    });
    let (original, replacement_id) = window
        .update(&mut app, |_, window, cx| {
            group.0.borrow_mut().open_detached_window = Some(open);
            source.update(cx, |workspace, cx| {
                workspace.detach_tab(&id, window, cx);

                // Recreate the mounted surface at its original address before
                // the async opener can publish its destination.
                let view = cx.new(|_| Inert(None));
                let replacement_id = view.entity_id();
                let original = workspace
                    .space_views
                    .documents
                    .insert(
                        id.clone(),
                        SurfaceView {
                            view: view.into(),
                            focus: cx.focus_handle(),
                            rehost: Rc::new(|_, _, _| {
                                panic!("the replacement did not request detachment")
                            }),
                        },
                    )
                    .unwrap();
                (original, replacement_id)
            })
        })
        .unwrap();
    app.run_until_parked();
    app.update(|cx| {
        assert_eq!(cx.windows().len(), windows_before);
        assert_eq!(group.0.borrow().windows.len(), 1);
        assert!(rehosts.borrow().is_empty());
        source.update(cx, |workspace, _| {
            assert_eq!(workspace.layout, original_layout);
            assert_eq!(
                workspace.space_views.documents[&id].view.entity_id(),
                replacement_id
            );
            workspace.space_views.documents.insert(id.clone(), original);
        });
    });
    window
        .update(&mut app, |_, window, cx| {
            group.0.borrow_mut().open_detached_window = Some(open);
            source.update(cx, |workspace, cx| {
                workspace.detach_tab(&id, window, cx);
                workspace.detach_tab(&id, window, cx);
                assert_eq!(
                    workspace.space_views.documents[&id].view.entity_id(),
                    identity
                );
            });
        })
        .unwrap();
    app.run_until_parked();
    app.update(|cx| {
        assert_eq!(cx.windows().len(), windows_before + 1);
        let destination = {
            let group = group.0.borrow();
            assert_eq!(group.windows.len(), 2);
            group.windows[1].0.upgrade().unwrap()
        };
        let source = source.read(cx);
        let destination_id = destination.entity_id();
        let destination = destination.read(cx);
        assert!(!source.layout.contains(&id));
        assert!(!source.space_views.documents.contains_key(&id));
        assert!(!source.space_views.titles.contains_key(&id));
        assert_eq!(
            source.space_views.documents[&sibling].view.entity_id(),
            sibling_identity
        );
        assert!(source.layout.contains(&sibling));
        assert_eq!(
            source.layout.closed_ids().collect::<Vec<_>>(),
            [closed.as_str()]
        );

        assert_eq!(source.sessions.len(), 1);
        assert_eq!(source.sessions.as_ptr(), destination.sessions.as_ptr());
        assert_eq!(
            destination.sessions[0].preview.as_deref(),
            Some("Catalog title at detach")
        );
        assert!(Rc::ptr_eq(&destination.windows.0, &group.0));
        assert_eq!(destination.spaces.active_root(), Some(owner.as_str()));
        assert_eq!(
            destination.space_views.documents[&id].view.entity_id(),
            identity
        );
        assert_eq!(destination.space_views.titles[&id], caption);
        assert_eq!(
            destination.test_tab_title(&id, cx).as_ref(),
            "Чат субагента"
        );
        assert!(destination.layout.is_pinned(&id));
        assert_eq!(
            destination.layout.active(destination.layout.focused),
            Some(id.as_str())
        );
        assert!(!destination.layout.contains(&sibling));
        assert!(destination.layout.closed_ids().next().is_none());
        assert!(destination.api.is_none());
        assert!(destination._startup.is_none());
        let destination_window = destination.window_handle.window_id();
        assert_ne!(destination_window, source_window);
        assert_eq!(&*rehosts.borrow(), &[(destination_id, destination_window)]);
    });
    app.update(|cx| {
        let destination = group.0.borrow().windows[1].0.upgrade().unwrap();
        destination.update(cx, |workspace, _| {
            workspace.sessions.make_mut()[0].preview = Some("Destination title".into());
        });
        assert_eq!(
            source.read(cx).sessions[0].preview.as_deref(),
            Some("Catalog title at detach")
        );
        assert_eq!(
            destination.read(cx).sessions[0].preview.as_deref(),
            Some("Destination title")
        );
    });
}

#[::core::prelude::v1::test]
fn saved_tail_fills_background_tab_and_replaces_preview_on_retry() {
    use proteus_contracts::app_protocol::{AppTranscriptMessage, AppTranscriptPage};
    use std::cell::Cell;

    fn page(text: &str, revision: &str) -> AppTranscriptPage {
        AppTranscriptPage {
            revision: revision.into(),
            start: 0,
            total: 1,
            messages: vec![AppTranscriptMessage {
                timestamp_ms: None,
                message_id: None,
                phase: None,
                role: "user".into(),
                text: text.into(),
                images: Vec::new(),
                tool: None,
                subagent: None,
                turn_metrics: None,
                streaming: false,
            }],
            base: None,
        }
    }

    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        prefs::init_in_memory(cx);
    });
    let window = app.add_empty_window();
    let workspace = window.update(|window, cx| cx.new(|cx| Workspace::test_empty(window, cx)));
    let dir = PathBuf::from("/synthetic/history-a");
    let id = tabs::chat(&dir);
    let other = tabs::chat(std::path::Path::new("/synthetic/history-b"));
    let api = Api::new("http://127.0.0.1:1", "synthetic-preview");
    window.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.windows.set_core(api.clone(), None);
            this.spaces.select(&id);
            this.spaces.select(&other);
            this.layout = this.spaces.active_layout().clone();
            let first = Rc::new(Cell::new(None));
            this.opening.insert(id.clone(), first.clone());
            let preview = |text, revision| (api.connection_id(), dir.clone(), page(text, revision));
            this.apply_opening_tail(&id, &first, preview("first", "r1"), window, cx);
            this.opening.remove(&id);
            this.fail_chat_resume(&id, "first failure".into(), cx);
            let view = this.opening_views[&id].clone();
            assert_eq!(
                &*view.read(cx).session.transcript.entries()[0].text,
                "first"
            );
            assert!(this.spaces.contains(&id));

            let retry = Rc::new(Cell::new(None));
            this.opening.insert(id.clone(), retry.clone());
            this.apply_opening_tail(&id, &first, preview("stale", "r2"), window, cx);
            let wrong_connection = (u64::MAX, dir.clone(), page("wrong connection", "r2"));
            this.apply_opening_tail(&id, &retry, wrong_connection, window, cx);
            assert_eq!(
                &*view.read(cx).session.transcript.entries()[0].text,
                "first"
            );
            this.apply_opening_tail(&id, &retry, preview("second", "r3"), window, cx);
            this.opening.remove(&id);
            this.fail_chat_resume(&id, "second failure".into(), cx);
            assert_eq!(view.entity_id(), this.opening_views[&id].entity_id());
            assert_eq!(
                &*view.read(cx).session.transcript.entries()[0].text,
                "second"
            );
            assert_eq!(this.spaces.active_root(), Some(other.as_str()));
            assert_eq!(
                this.layout.active(this.layout.focused),
                Some(other.as_str())
            );

            let closing = Rc::new(Cell::new(None));
            this.opening.insert(id.clone(), closing.clone());
            this.spaces.extract_chat(&id);
            this.opening_views.remove(&id);
            this.apply_opening_tail(&id, &closing, preview("closed", "r4"), window, cx);
            assert!(!this.spaces.contains(&id));
            assert!(!this.opening_views.contains_key(&id));
        });
    });
}

#[::core::prelude::v1::test]
fn external_chat_follows_parked_unbound_tree_from_saved_layout() {
    let id = "codex:child";
    let document = "document:loose";
    let mut loose = TabLayout::default();
    loose.open(id, |_| false);
    loose.open(document, |_| false);

    let mut spaces = ChatSpaces::default();
    assert!(spaces.set_active(None, loose.clone()));
    assert!(spaces.select("codex:current"));
    let mut spaces: ChatSpaces = serde_json::from_slice(&serde_json::to_vec(&spaces).unwrap())
        .expect("saved unbound layout");
    assert_eq!(external_tab_area(&spaces, id, None), Some(None));

    // Unbound documents are not globally activated from a parked tree.
    assert_eq!(external_tab_area(&spaces, document, None), None);
    let saved_loose = spaces.unbound_layout().clone();
    spaces.select_unbound();
    assert_eq!(spaces.active_root(), None);
    assert_eq!(spaces.active_layout(), &saved_loose);
    assert_eq!(external_tab_area(&spaces, document, None), Some(None));
}

#[::core::prelude::v1::test]
fn external_chat_requires_a_tab_not_just_its_root_identity() {
    let id = "codex:child";
    let root = "codex:owner";
    let mut layout = TabLayout::default();
    layout.open(id, |_| false);
    let mut spaces = ChatSpaces::default();
    assert!(spaces.set_active(Some(root), layout));
    assert!(spaces.select("codex:current"));
    assert_eq!(external_tab_area(&spaces, id, None), Some(Some(root)));
    assert_eq!(external_tab_area(&spaces, root, None), None);
    assert_eq!(external_tab_area(&spaces, "codex:missing", None), None);
}
