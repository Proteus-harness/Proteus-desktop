use super::*;
use ::gpui::TestAppContext;
use std::sync::Mutex;

fn app() -> TestAppContext {
    let app = TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    app
}

fn page(id: &str, next: Option<&str>) -> Result<Option<Page<Summary>>, Error> {
    Ok(Some(Page {
        data: vec![Summary {
            id: id.into(),
            cwd: "/project".into(),
            ..Default::default()
        }],
        next_cursor: next.map(str::to_owned),
    }))
}

#[::core::prelude::v1::test]
fn a_cursor_loop_stops_automatic_paging_and_manual_retry_restarts_the_catalog() {
    let mut app = app();
    app.add_empty_window().update(|window, cx| {
        let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
        workspace.update(cx, |ws, cx| {
            let project = PathBuf::from("/project");
            let catalog = ws.codex_catalogs.entry(project.clone()).or_default();
            catalog.cursor.accept(None, Some("a".into())).unwrap();
            ws.session_list.search = "missing".into();
            ws.codex_catalog_loading = true;
            ws.finish_codex_catalog_page(
                project.clone(),
                Some("a"),
                0,
                page("kept", Some("a")),
                cx,
            );
            assert!(!ws.codex_catalog_loading);
            assert_eq!(ws.sessions.len(), 1);
            let catalog = &ws.codex_catalogs[&project];
            assert!(catalog.has_more());
            assert_eq!(catalog.request(Read::More), None);
            assert_eq!(catalog.request(Read::Retry), Some(None));
            assert!(ws.render_codex_catalog_notice(cx).is_some());
            ws.codex_catalog_loading = true;
            ws.finish_codex_catalog_page(project.clone(), None, 0, page("kept", None), cx);
            assert_eq!(ws.sessions.len(), 1);
            assert!(!ws.codex_catalogs[&project].has_more());
            assert!(ws.render_codex_catalog_notice(cx).is_none());
        });
    });
}

#[::core::prelude::v1::test]
fn a_failed_refresh_does_not_resume_the_previous_traversal_or_block_other_projects() {
    let mut app = app();
    let cx = app.add_empty_window();
    let ws = cx.update(|window, cx| cx.new(|cx| Workspace::test_empty(window, cx)));
    let project = PathBuf::from("/project");
    ws.update(cx, |ws, cx| {
        let catalog = ws.codex_catalogs.entry(project.clone()).or_default();
        catalog.cursor.accept(None, Some("old".into())).unwrap();
        ws.codex_catalogs.entry("/other".into()).or_default();
        ws.session_list.search = "missing".into();
        ws.codex_catalog_loading = true;
        ws.finish_codex_catalog_page(project.clone(), None, 0, Err(Error::TimedOut), cx);
        assert!(
            ws.codex_catalog_loading,
            "the other project should still be tried"
        );
    });
    cx.run_until_parked();
    ws.read_with(cx, |ws, _| {
        // A passive read in a window without Codex does not launch a service.
        assert!(ws.windows.codex_slot().lock().unwrap().is_none());
        assert!(!ws.codex_catalog_loading);
        assert_eq!(ws.codex_catalogs.len(), 1);
        let catalog = &ws.codex_catalogs[&project];
        assert_eq!(catalog.request(Read::More), None);
        assert_eq!(catalog.request(Read::Retry), Some(None));
    });
}

#[::core::prelude::v1::test]
fn a_delete_or_newer_refresh_rejects_both_rows_and_failures_from_the_old_request() {
    for delete in [true, false] {
        for stale in [page("deleted", None), Err(Error::TimedOut)] {
            let mut app = app();
            app.add_empty_window().update(|window, cx| {
                let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
                workspace.update(cx, |ws, cx| {
                    let project = ws.active_project_path().to_owned();
                    ws.codex_catalogs.entry(project.clone()).or_default();
                    ws.codex_catalog_loading = true;
                    if delete {
                        ws.session_catalog_epoch += 1;
                    } else {
                        ws.refresh_codex_sessions(cx);
                    }
                    ws.finish_codex_catalog_page(project.clone(), None, 0, stale, cx);
                    assert!(
                        ws.codex_catalog_loading,
                        "a fresh read replaces the stale one"
                    );
                    assert!(ws.sessions.is_empty());
                    assert!(ws.codex_catalogs[&project].failure.is_none());
                    assert!(ws.space_views.notice.is_none());
                });
            });
        }
    }
}

#[::core::prelude::v1::test]
fn explicit_reconnect_replaces_a_dead_server_once_and_reuses_its_catalog_subscription() {
    const PEER: &str = r#"
import json,sys
for line in sys.stdin:
    msg=json.loads(line)
    if 'id' not in msg: continue
    if msg['method']=='initialize': result={}
    elif msg['method']=='thread/list':
        if sys.argv[1]=='disconnect': sys.exit(0)
        result={'data':[],'nextCursor':None}
    else: raise AssertionError(msg['method'])
    print(json.dumps({'id':msg['id'],'result':result}),flush=True)
"#;
    let peer = |mode: &str| {
        let mut launch =
            proteus_codex_client::Launch::codex("python3".into(), std::env::current_dir().unwrap());
        launch.args = vec!["-u".into(), "-c".into(), PEER.into(), mode.into()];
        launch.limits.request_timeout = std::time::Duration::from_secs(3);
        CodexService::launch(launch)
    };
    let project = Path::new("/project");
    let disconnected = peer("disconnect").unwrap();
    assert!(disconnected.list(project, None).is_err());
    assert!(!disconnected.is_connected());
    let slot = Mutex::new(Some(disconnected));
    let service = Workspace::connect_codex(&slot, || peer("ready")).unwrap();
    let shared = Workspace::connect_codex(&slot, || panic!("second launch")).unwrap();
    assert!(service.take_catalog_events().is_some());
    assert!(shared.take_catalog_events().is_none());
    assert!(shared.list(project, None).unwrap().data.is_empty());
}
