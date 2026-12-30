//! Retarget opaque arguments only within the addressed connection and session.
use super::*;

impl Runtime {
    pub(super) fn retarget_document(
        &self,
        context: &str,
        from: String,
        to: String,
        cx: &mut Context<Self>,
    ) {
        if from == to
            || !self.lifetime.session()
            || self.extension().manifest.surfaces.document.is_none()
        {
            return;
        }
        let Some(host) = self.scopes.get(context).map(|scope| &scope.host) else {
            return;
        };
        let Some((session, api)) = host.session_api(cx, None) else {
            return;
        };
        let connection = api.connection_id();
        let extension = self.extension_id.clone();
        // The sender is among the targets; release its entity borrow first.
        cx.defer(move |cx| {
            for runtime in invalidation::runtimes(extension.as_ref(), cx) {
                runtime.update(cx, |runtime, cx| {
                    runtime.retarget_arguments(connection, &session, &from, &to, cx);
                });
            }
            retarget_workspaces(connection, &session, extension.as_ref(), &from, &to, cx);
        });
    }

    fn retarget_arguments(
        &mut self,
        connection: u64,
        session: &std::path::Path,
        from: &str,
        to: &str,
        cx: &mut Context<Self>,
    ) {
        let views: Vec<_> = self
            .views
            .iter()
            .filter_map(|(id, attached)| {
                if attached.surface != SurfaceKind::Document
                    || attached.argument.as_deref() != Some(from)
                {
                    return None;
                }
                let host = attached.host_in(&self.scopes)?;
                host.session_api(cx, Some(session))
                    .filter(|(_, api)| api.connection_id() == connection)
                    .map(|_| id.clone())
            })
            .collect();
        for id in views {
            self.views.get_mut(&id).unwrap().argument = Some(to.to_owned());
            self.render(&id, cx);
        }
    }
}

/// Apply the same exact document rename to retained layouts of native windows.
fn retarget_workspaces(
    connection: u64,
    session: &std::path::Path,
    extension: &str,
    from: &str,
    to: &str,
    cx: &mut App,
) {
    let workspaces: Vec<_> = cx
        .windows()
        .into_iter()
        .filter_map(|window| {
            // gpui_kit wraps application content in Base Root in every native
            // window; its application view is the Launcher, not the window root.
            let window = window.downcast::<gpui_kit::base::Root>()?;
            let launcher = window
                .read(cx)
                .ok()?
                .view()
                .clone()
                .downcast::<crate::ui::launcher::Launcher>()
                .ok()?;
            launcher.read(cx).ready_workspace()
        })
        .collect();
    let destination = crate::tabs::document(extension, to);
    let existing = workspaces
        .iter()
        .filter(|workspace| {
            workspace
                .read(cx)
                .has_session_document(connection, session, &destination)
        })
        .map(|workspace| workspace.entity_id())
        .min_by_key(|id| id.to_string());
    for workspace in workspaces {
        let destination_elsewhere = existing.is_some_and(|owner| owner != workspace.entity_id());
        let window = workspace.read(cx).window_handle;
        let _ = window.update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.retarget_document(
                    connection,
                    session,
                    extension,
                    from,
                    to,
                    destination_elsewhere,
                    window,
                    cx,
                );
            })
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Api;
    use crate::tabs::ChatKey;
    use crate::ui::workspace::Workspace;

    #[::core::prelude::v1::test]
    fn production_root_retargets_the_native_tab_caption_and_retains_document_entity() {
        use crate::ui::extensions::SurfaceView;
        use crate::ui::launcher::Launcher;
        struct Document;
        impl Render for Document {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
            }
        }
        let cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let api = Api::new("http://127.0.0.1:1", "synthetic");
        let opening = cx.update(|cx| {
            let api = api.clone();
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
                workspace.update(cx, |workspace, cx| {
                    workspace.test_set_api(api.clone());
                    let mut layout = crate::tabs::TabLayout::default();
                    layout.open("files:rename-me.txt", |_| false);
                    layout.preview = Some("files:rename-me.txt".into());
                    workspace
                        .spaces
                        .set_active(Some("chat:/one"), layout.clone());
                    workspace.layout = layout;
                    workspace.space_views.documents.insert(
                        "files:rename-me.txt".into(),
                        SurfaceView {
                            view: cx.new(|_| Document).into(),
                            focus: cx.focus_handle(),
                            rehost: std::rc::Rc::new(|_, _, _| {}),
                        },
                    );
                });
                cx.new(|cx| {
                    Launcher::from_workspace(
                        workspace,
                        crate::launch::Target::Spawn { profile: None },
                        window,
                        cx,
                    )
                })
            })
        });
        let (window, launcher) = cx.foreground_executor.block_test(opening).unwrap();
        let workspace = launcher.read_with(&cx, |launcher, _| launcher.ready_workspace().unwrap());
        let identity = workspace.read_with(&cx, |workspace, cx| {
            assert_eq!(
                workspace.test_tab_title("files:rename-me.txt", cx).as_ref(),
                "rename-me.txt"
            );
            workspace.space_views.documents["files:rename-me.txt"]
                .view
                .entity_id()
        });
        assert!(window.downcast::<gpui_kit::base::Root>().is_some());
        assert!(window.downcast::<Launcher>().is_none());
        cx.update(|cx| {
            retarget_workspaces(
                api.connection_id(),
                std::path::Path::new("/one"),
                "files",
                "rename-me.txt",
                "renamed.txt",
                cx,
            )
        });
        workspace.read_with(&cx, |workspace, cx| {
            assert_eq!(
                workspace.layout.active(workspace.layout.focused),
                Some("files:renamed.txt")
            );
            assert_eq!(
                workspace.test_tab_title("files:renamed.txt", cx).as_ref(),
                "renamed.txt"
            );
            assert_eq!(
                workspace.layout.preview.as_deref(),
                Some("files:renamed.txt")
            );
            assert_eq!(
                workspace.space_views.documents["files:renamed.txt"]
                    .view
                    .entity_id(),
                identity
            );
            assert!(!workspace.layout.contains("files:rename-me.txt"));
        });
    }

    #[::core::prelude::v1::test]
    fn attached_document_arguments_follow_exact_session_connection_without_changing_view_ids() {
        let mut cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let handle = cx
            .add_empty_window()
            .update(|window, _| window.window_handle());
        let sibling_handle = cx
            .add_empty_window()
            .update(|window, _| window.window_handle());
        let api = Api::new("http://127.0.0.1:1", "synthetic");
        let foreign = Api::new("http://127.0.0.1:1", "synthetic");
        let mut create = |api: Api, handle: AnyWindowHandle| {
            handle
                .update(&mut cx, |_, window, cx| {
                    cx.new(|cx| {
                        let mut workspace = Workspace::test_empty(window, cx);
                        workspace.test_set_api(api);
                        workspace
                    })
                })
                .unwrap()
        };
        let workspace = create(api.clone(), handle);
        let unrelated = create(foreign, handle);
        let sibling = create(api.clone(), sibling_handle);
        let installed = Arc::new(Installed {
            dir: PathBuf::from("/synthetic-extension"),
            revision: 0,
            manifest: serde_json::from_value(serde_json::json!({
                "protocol":1, "id":"retarget-fixture", "title":"Fixture", "command":["never-start"],
                "surfaces":{"document":{}}
            }))
            .unwrap(),
        });
        let host = Host::new(workspace.downgrade(), "retarget-fixture")
            .for_space(ChatKey::Proteus("/one".into()));
        let runtime = handle
            .update(&mut cx, |_, window, cx| {
                cx.new(|cx| Runtime::new(&installed, host.clone(), window, cx))
            })
            .unwrap();
        runtime.update(&mut cx, |runtime, cx| {
            for (id, host, surface) in [
                ("same", host.clone(), SurfaceKind::Document),
                (
                    "sibling",
                    Host::new(sibling.downgrade(), "retarget-fixture")
                        .for_space(ChatKey::Proteus("/one".into())),
                    SurfaceKind::Document,
                ),
                (
                    "other-session",
                    host.clone().for_space(ChatKey::Proteus("/two".into())),
                    SurfaceKind::Document,
                ),
                (
                    "other-connection",
                    Host::new(unrelated.downgrade(), "retarget-fixture")
                        .for_space(ChatKey::Proteus("/one".into())),
                    SurfaceKind::Document,
                ),
                ("panel", host.clone(), SurfaceKind::Panel),
            ] {
                runtime.views.insert(
                    id.into(),
                    Attached {
                        view: WeakEntity::new_invalid(),
                        surface,
                        hidden: false,
                        argument: Some("old".into()),
                        content: None,
                        context: host.scope(),
                        pending_host: Some(host),
                        window: if id == "sibling" {
                            sibling_handle
                        } else {
                            handle
                        },
                        route_generation: 7,
                        queue: ContentQueue::default(),
                        retry_render: false,
                        sent_to_process: false,
                    },
                );
            }
            runtime.retarget_arguments(
                api.connection_id(),
                std::path::Path::new("/one"),
                "old",
                "new",
                cx,
            );
            for id in ["same", "sibling"] {
                assert_eq!(runtime.views[id].argument.as_deref(), Some("new"));
                assert_eq!(runtime.views[id].route_generation, 7);
            }
            for id in ["other-session", "other-connection", "panel"] {
                assert_eq!(runtime.views[id].argument.as_deref(), Some("old"));
            }
            assert_eq!(runtime.views.len(), 5);
        });
    }
}
