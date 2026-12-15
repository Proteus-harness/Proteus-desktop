//! Ordered session commands with correlated success/failure replies.

use super::Runtime;
use crate::declarative::protocol::{Outgoing, SessionSetting};
use crate::ui::extensions::host::Host;
use gpui_kit::*;
use std::{path::PathBuf, sync::Arc};

pub(super) struct Setting {
    bytes: usize,
    generation: u64,
    context: String,
    view: Option<String>,
    id: String,
    session: PathBuf,
    setting: SessionSetting,
}

impl Setting {
    fn route(&self, runtime: &Runtime) -> Option<(String, Host)> {
        let (context, host) = if let Some(view) = self.view.as_deref() {
            let attached = runtime.views.get(view)?;
            attached.view.upgrade()?;
            // The attachment already has its destination Host during rehost,
            // even before the destination window's Scope is installed.
            (attached.context.as_str(), attached.host_in(&runtime.scopes))
        } else {
            (
                self.context.as_str(),
                &runtime.scopes.get(&self.context)?.host,
            )
        };
        Some((context.to_owned(), host.clone()))
    }
}

impl Runtime {
    pub(super) fn set_session(
        &mut self,
        context: String,
        view: Option<String>,
        id: String,
        session: PathBuf,
        setting: SessionSetting,
        cx: &mut Context<Self>,
    ) {
        // The wire lease ends after dispatch. Bound the separate HTTP queue
        // independently, including values retained behind a stalled request.
        let bytes = serde_json::to_vec(&setting)
            .map_or(usize::MAX, |json| json.len())
            .saturating_add(context.len())
            .saturating_add(id.len())
            .saturating_add(view.as_ref().map_or(0, String::len))
            .saturating_add(session.as_os_str().len());
        if self.settings.len() >= 32 || self.settings_bytes.saturating_add(bytes) > 8 * 1024 * 1024
        {
            self.send(&Outgoing::CommandResult {
                context,
                id,
                session_dir: session,
                config: None,
                error: Some("session command queue is full; wait for pending commands".into()),
            });
            return;
        }
        self.settings_bytes += bytes;
        self.settings.push_back(Setting {
            bytes,
            generation: self.generation,
            context,
            view,
            id,
            session,
            setting,
        });
        self.next_setting(cx);
    }

    fn next_setting(&mut self, cx: &mut Context<Self>) {
        if self.setting_running {
            return;
        }
        let (request, api) = loop {
            let Some(request) = self.settings.pop_front() else {
                return;
            };
            self.settings_bytes = self.settings_bytes.saturating_sub(request.bytes);
            if request.generation != self.generation {
                continue;
            }
            let route = request.route(self);
            let api = route.as_ref().and_then(|(_, host)| {
                (host.session_dir(cx).as_ref() == Some(&request.session))
                    .then(|| host.api(cx))
                    .flatten()
            });
            if let Some(api) = api {
                break (request, api);
            }
            self.send(&Outgoing::CommandResult {
                context: route.map_or(request.context, |(context, _)| context),
                id: request.id,
                session_dir: request.session,
                config: None,
                error: Some("session command targets an inactive session".into()),
            });
        };
        self.setting_running = true;
        cx.spawn(async move |this, cx| {
            let session = request.session.clone();
            let setting = request.setting.clone();
            let result = cx
                .background_executor()
                .spawn(async move { api.set_session_setting(&session, setting) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.setting_running = false;
                // A stopped process cannot apply its old completion to a
                // newly mounted view, even when the session path is identical.
                if this.generation != request.generation {
                    this.next_setting(cx);
                    return;
                }
                let route = request.route(this);
                let (config, catalog_pending, error) = match result {
                    Ok((config, pending)) => (Some(config), pending, None),
                    Err(error) => (None, false, Some(format!("{error:#}"))),
                };
                let config = if let Some((_, host)) = &route
                    && host.session_dir(cx).as_ref() == Some(&request.session)
                    && let Some(chat) = host.chat(cx)
                {
                    chat.update(cx, |chat, cx| match config {
                        Some(config) if catalog_pending => {
                            Some(chat.apply_local_config(config, cx))
                        }
                        Some(config) => Some(chat.apply_config(config, cx)),
                        None => {
                            if let Some(error) = &error {
                                chat.show_notice(error.clone(), cx);
                            }
                            None
                        }
                    })
                } else {
                    config.map(Arc::new)
                };
                this.send(&Outgoing::CommandResult {
                    context: route.map_or(request.context, |(context, _)| context),
                    id: request.id,
                    session_dir: request.session,
                    config,
                    error,
                });
                this.next_setting(cx);
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    #[::core::prelude::v1::test]
    fn queued_and_inflight_settings_follow_the_attached_view_during_rehost() {
        use super::{Host, Runtime, SessionSetting};
        use crate::declarative::{manifest, protocol::SurfaceKind};
        use crate::ui::{extensions::declarative::view::DeclarativeView, workspace::Workspace};
        use gpui_kit::AppContext as _;

        let mut cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let window = cx.add_empty_window();
        let (runtime, source, destination, views) = window.update(|window, cx| {
            let source = cx.new(|cx| Workspace::test_empty(window, cx));
            let destination = cx.new(|cx| Workspace::test_empty(window, cx));
            let host = Host::new(source.downgrade(), "fixture");
            let installed = Box::leak(Box::new(manifest::Installed {
                dir: "/synthetic".into(),
                manifest: manifest::parse(&serde_json::json!({
                    "protocol":1,"id":"fixture","title":"Fixture","command":["unused"],"surfaces":{"page":{}}
                }).to_string()).unwrap(),
                revision: 1,
            }));
            let runtime = cx.new(|cx| Runtime::new(installed, host.clone(), window, cx));
            runtime.update(cx, |runtime, _| runtime.retired = true); // No worker process.
            let views = [0, 1].map(|_| cx.new(|cx| {
                DeclarativeView::new(runtime.clone(), host.clone(), SurfaceKind::Page, None, window, cx)
            }));
            (runtime, source, destination, views)
        });
        let old = Host::new(source.downgrade(), "fixture").scope();
        let new = Host::new(destination.downgrade(), "fixture").scope();
        assert_ne!(old, new);
        let (id, inflight, queued, fixed) = window.update(|window, cx| {
            runtime.update(cx, |runtime, cx| {
                assert_eq!(runtime.views.len(), 2);
                let id = runtime
                    .views
                    .iter()
                    .find(|(_, item)| item.view.entity_id() == views[0].entity_id())
                    .unwrap()
                    .0
                    .clone();
                runtime.setting_running = true;
                for (index, view) in [Some(id.clone()), Some(id.clone()), None]
                    .into_iter()
                    .enumerate()
                {
                    runtime.set_session(
                        old.clone(),
                        view,
                        index.to_string(),
                        "/fixture".into(),
                        SessionSetting {
                            id: "model".into(),
                            value: serde_json::json!("model"),
                        },
                        cx,
                    );
                }
                let inflight = runtime.settings.pop_front().unwrap();
                let queued = runtime.settings.pop_front().unwrap();
                let fixed = runtime.settings.pop_front().unwrap();
                assert_eq!(inflight.route(runtime).unwrap().0, old);
                runtime.rehost(&id, destination.downgrade(), window.window_handle(), cx);
                assert!(!runtime.scopes.contains_key(&new));
                for setting in [&inflight, &queued] {
                    let (context, host) = setting.route(runtime).unwrap();
                    assert_eq!(context, new);
                    assert_eq!(host.scope(), new);
                }
                (id, inflight, queued, fixed)
            })
        });
        runtime.update(&mut cx, |runtime, cx| {
            assert_eq!(inflight.route(runtime).unwrap().0, new);
            assert_eq!(queued.route(runtime).unwrap().0, new);
            runtime.detach(&id, cx);
            assert!(inflight.route(runtime).is_none());
            assert!(queued.route(runtime).is_none());
            assert_eq!(fixed.route(runtime).unwrap().0, old);
        });
    }

    #[::core::prelude::v1::test]
    fn a_blocked_session_writer_bounds_secondary_commands_and_reset_frees_them() {
        use gpui_kit::AppContext as _;
        let mut cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            let manifest = crate::declarative::manifest::parse(&serde_json::json!({
                "protocol":1,"id":"fixture","title":"Fixture","command":["unused"],"surfaces":{"page":{}}
            }).to_string()).unwrap();
            let installed = Box::leak(Box::new(crate::declarative::manifest::Installed { dir:"/synthetic".into(), manifest, revision:1 }));
            let host = crate::ui::extensions::host::Host::new(gpui_kit::WeakEntity::new_invalid(), "fixture");
            let runtime = cx.new(|cx| super::Runtime::new(installed, host, window, cx));
            runtime.update(cx, |runtime, cx| {
                runtime.setting_running = true; // An HTTP completion is deliberately withheld.
                for index in 0..1000 {
                    runtime.set_session("context".into(), None, index.to_string(), "/session".into(), crate::declarative::protocol::SessionSetting {id:"setting".into(),value:serde_json::json!("value")}, cx);
                }
                assert_eq!(runtime.settings.len(), 32);
                assert!(runtime.settings_bytes <= 8 * 1024 * 1024);
                runtime.stop(crate::ui::extensions::declarative::view::Reset::Restart, cx);
                assert!(runtime.settings.is_empty());
                assert_eq!(runtime.settings_bytes, 0);
                runtime.set_session("context".into(), None, "oversize".into(), "/session".into(), crate::declarative::protocol::SessionSetting {id:"setting".into(),value:serde_json::json!("x".repeat(9 * 1024 * 1024))}, cx);
                assert!(runtime.settings.is_empty());
                assert_eq!(runtime.settings_bytes, 0);
            });
        });
    }
}
