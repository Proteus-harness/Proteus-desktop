//! Ordered session commands with correlated success/failure replies.

use super::Runtime;
use crate::declarative::protocol::{Outgoing, SessionSetting};
use crate::ui::extensions::host::Host;
use gpui_kit::*;
use proteus_contracts::app_protocol::config::ConfigSummary;
use std::{path::PathBuf, sync::Arc};

pub(super) struct Setting {
    bytes: usize,
    receipt: Receipt,
    setting: SessionSetting,
}

// The worker consumes the value. Only correlation data may come back to
// the UI; a view can move or disappear while the HTTP request is in flight.
struct Receipt {
    generation: u64,
    context: String,
    view: Option<String>,
    id: String,
    session: PathBuf,
}

impl Receipt {
    fn route<'a>(&self, runtime: &'a Runtime) -> Option<(&'a str, &'a Host)> {
        let (context, host) = if let Some(view) = self.view.as_deref() {
            let attached = runtime.views.get(view)?;
            attached.view.upgrade()?;
            // The attachment already has its destination Host during rehost,
            // even before the destination window's Scope is installed.
            (
                attached.context.as_str(),
                attached.host_in(&runtime.scopes)?,
            )
        } else {
            let (context, scope) = runtime.scopes.get_key_value(&self.context)?;
            (context.as_str(), &scope.host)
        };
        Some((context, host))
    }

    fn result(
        self,
        route: Option<(&str, &Host)>,
        config: Option<Arc<ConfigSummary>>,
        error: Option<String>,
    ) -> Outgoing<'static> {
        Outgoing::CommandResult {
            context: match route {
                Some((current, _)) if current != self.context => current.to_owned(),
                _ => self.context,
            },
            id: self.id,
            session_dir: self.session,
            config,
            error,
        }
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
        let bytes = crate::json_size::compact(&setting)
            .unwrap_or(usize::MAX)
            .saturating_add(context.len())
            .saturating_add(id.len())
            .saturating_add(view.as_ref().map_or(0, String::len))
            .saturating_add(session.as_os_str().len());
        let receipt = Receipt {
            generation: self.generation,
            context,
            view,
            id,
            session,
        };
        if self.settings.len() >= 32 || self.settings_bytes.saturating_add(bytes) > 8 * 1024 * 1024
        {
            self.send(&receipt.result(
                None,
                None,
                Some("session command queue is full; wait for pending commands".into()),
            ));
            return;
        }
        self.settings_bytes += bytes;
        self.settings.push_back(Setting {
            bytes,
            receipt,
            setting,
        });
        self.next_setting(cx);
    }

    fn next_setting(&mut self, cx: &mut Context<Self>) {
        if self.setting_running {
            return;
        }
        let (request, setting, api) = loop {
            let Some(Setting {
                bytes,
                receipt: request,
                setting,
            }) = self.settings.pop_front()
            else {
                return;
            };
            self.settings_bytes = self.settings_bytes.saturating_sub(bytes);
            if request.generation != self.generation {
                continue;
            }
            let route = request.route(self);
            let api = route
                .as_ref()
                .and_then(|(_, host)| host.session_api(cx, Some(&request.session)))
                .map(|(_, api)| api);
            if let Some(api) = api {
                break (request, setting, api);
            }
            self.send(&request.result(
                route,
                None,
                Some("session command targets an inactive session".into()),
            ));
        };
        self.setting_running = true;
        cx.spawn(async move |this, cx| {
            let (request, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = api.set_session_setting(&request.session, setting);
                    (request, result)
                })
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
                this.send(&request.result(route, config, error));
                this.next_setting(cx);
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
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
            let installed = Arc::new(manifest::Installed {
                dir: "/synthetic".into(),
                manifest: manifest::parse(&serde_json::json!({
                    "protocol":1,"id":"fixture","title":"Fixture","command":["unused"],"surfaces":{"page":{}}
                }).to_string()).unwrap(),
                revision: 1,
            });
            let runtime = cx.new(|cx| Runtime::new(&installed, host.clone(), window, cx));
            runtime.update(cx, |runtime, _| runtime.retire_package()); // No worker process.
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
                assert!(runtime.views[&id].pending_host.is_none());
                let inflight = runtime.settings.pop_front().unwrap();
                let queued = runtime.settings.pop_front().unwrap();
                let fixed = runtime.settings.pop_front().unwrap();
                let [inflight, queued, fixed] =
                    [inflight, queued, fixed].map(|entry| entry.receipt);
                assert_eq!(inflight.route(runtime).unwrap().0, old);
                runtime.rehost(&id, destination.downgrade(), window.window_handle(), cx);
                assert!(!runtime.scopes.contains_key(&new));
                assert_eq!(
                    runtime.views[&id].pending_host.as_ref().unwrap().scope(),
                    new
                );
                for setting in [&inflight, &queued] {
                    let (context, host) = setting.route(runtime).unwrap();
                    assert_eq!(context, new);
                    assert_eq!(host.scope(), new);
                }
                (id, inflight, queued, fixed)
            })
        });
        runtime.update(&mut cx, |runtime, cx| {
            assert!(runtime.views[&id].pending_host.is_none());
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
            let installed = Arc::new(crate::declarative::manifest::Installed { dir:"/synthetic".into(), manifest, revision:1 });
            let host = crate::ui::extensions::host::Host::new(gpui_kit::WeakEntity::new_invalid(), "fixture");
            let runtime = cx.new(|cx| super::Runtime::new(&installed, host, window, cx));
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
