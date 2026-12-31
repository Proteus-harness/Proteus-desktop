//! Cross the GPUI boundary only to read a window snapshot or apply a single
//! validated picker edit. No worker waits while holding the chat registry.
use crate::ui::{prefs, settings::ProviderPicker};
use gpui_kit::{AnyWindowHandle, App, WindowId};
use proteus_remote::{Error, Permit};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Policy {
    pub(super) revision: u64,
    window: Option<WindowId>,
    providers: BTreeMap<String, ProviderPicker>,
    default: ProviderPicker,
}

impl Policy {
    pub(super) fn get(&self, provider: &str) -> &ProviderPicker {
        self.providers.get(provider).unwrap_or(&self.default)
    }
    pub(super) fn has_hidden(&self) -> bool {
        self.providers.values().any(|p| !p.hidden.is_empty())
    }
    pub(super) fn blocks(&self, active: Option<(&str, &str)>) -> bool {
        active.is_some_and(|(id, name)| self.get(id).hidden.contains(name))
    }
    fn from_snapshot(snapshot: Snapshot) -> Result<Self, Error> {
        let providers = snapshot
            .value
            .package_visual_settings
            .get("model")
            .and_then(|m| m.get("picker"))
            .map(serde::Deserialize::deserialize)
            .transpose()
            .map_err(|_| Error::Unavailable)?
            .unwrap_or_default();
        Ok(Self {
            providers,
            revision: snapshot.revision,
            window: Some(snapshot.window),
            ..Self::default()
        })
    }
    #[cfg(test)]
    pub(super) fn fixture(id: &str, value: serde_json::Value) -> Self {
        let mut policy = Self::default();
        policy
            .providers
            .insert(id.to_owned(), serde_json::from_value(value).unwrap());
        policy
    }
}
struct Snapshot {
    window: WindowId,
    revision: u64,
    value: Arc<crate::visual_config::VisualConfig>,
}
struct Change {
    window: WindowId,
    revision: u64,
    permit: Permit,
    provider: String,
    prefs: ProviderPicker,
}
pub(in crate::ui) struct Request {
    pub(in crate::ui) dir: PathBuf,
    change: Option<Change>,
    deadline: Instant,
    reply: mpsc::SyncSender<Result<Snapshot, Error>>,
}
impl Request {
    pub(in crate::ui) fn handle(self, handle: Option<AnyWindowHandle>, cx: &mut App) {
        let answer = handle.ok_or(Error::Unavailable).and_then(|handle| {
            let window = handle.window_id();
            if let Some(edit) = self.change {
                if window != edit.window || Instant::now() >= self.deadline {
                    return Err(Error::Stale);
                }
                handle
                    .update(cx, |_, _, cx| {
                        edit.permit.check()?;
                        if prefs::visual_revision(cx) != edit.revision {
                            return Err(Error::Stale);
                        }
                        edit.prefs
                            .save(&edit.provider, edit.revision, cx)
                            .map_err(|_| Error::Persistence)
                    })
                    .map_err(|_| Error::Unavailable)??;
            }
            let visual = cx
                .window_global::<prefs::WindowVisualPreferences>(window)
                .ok_or(Error::Unavailable)?;
            Ok(Snapshot {
                window,
                revision: visual.revision,
                value: visual.value.clone(),
            })
        });
        let _ = self.reply.send(answer);
    }
}
#[derive(Default)]
pub(super) struct Bridge(Option<async_channel::Sender<Request>>);
impl Bridge {
    pub(super) fn connect(&mut self) -> async_channel::Receiver<Request> {
        let (tx, rx) = async_channel::bounded(8);
        self.0 = Some(tx);
        rx
    }
    fn request(&self, dir: &Path, change: Option<Change>) -> Result<Snapshot, Error> {
        let (reply, answer) = mpsc::sync_channel(1);
        let timeout = Duration::from_secs(4);
        self.0
            .as_ref()
            .ok_or(Error::Unavailable)?
            .try_send(Request {
                dir: dir.to_owned(),
                change,
                deadline: Instant::now() + timeout,
                reply,
            })
            .map_err(|_| Error::Busy)?;
        answer
            .recv_timeout(timeout)
            .map_err(|_| Error::Unavailable)?
    }
    pub(super) fn read(&self, dir: &Path) -> Result<Policy, Error> {
        Policy::from_snapshot(self.request(dir, None)?)
    }
    pub(super) fn save(
        &self,
        dir: &Path,
        permit: &Permit,
        policy: &Policy,
        provider: String,
        prefs: ProviderPicker,
    ) -> Result<(), Error> {
        permit.check()?;
        let change = Change {
            window: policy.window.ok_or(Error::Stale)?,
            revision: policy.revision,
            permit: permit.clone(),
            provider,
            prefs,
        };
        self.request(dir, Some(change)).map(|_| ())
    }
}

#[cfg(test)]
#[test]
fn phone_reads_live_desktop_policy_only_from_the_addressed_window() {
    use gpui_kit::*;
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::init(cx);
        prefs::init_in_memory(cx);
    });
    let mut open = || {
        let handle = app.add_empty_window().window_handle();
        app.update(|cx| {
            handle
                .update(cx, |_, window, cx| {
                    prefs::initialize_visual_window(window, cx);
                })
                .unwrap()
        });
        handle
    };
    let first = open();
    let second = open();
    let read = |handle, cx: &mut App| {
        let (reply, answer) = mpsc::sync_channel(1);
        let request = Request {
            dir: "test-session".into(),
            change: None,
            deadline: Instant::now() + Duration::from_secs(1),
            reply,
        };
        request.handle(Some(handle), cx);
        Policy::from_snapshot(answer.recv().unwrap().unwrap()).unwrap()
    };
    app.update(|cx| {
        let before = read(first, cx);
        first
            .update(cx, |_, _, cx| {
                let mut picker = ProviderPicker::default();
                picker.hidden.insert("selected".into());
                picker.set_effort("other", "low", false);
                picker.save("local", before.revision, cx).unwrap();
                assert!(
                    ProviderPicker::default()
                        .save("local", before.revision, cx)
                        .is_err()
                );
            })
            .unwrap();
        let fresh = read(first, cx);
        assert_ne!(before.revision, fresh.revision);
        assert!(fresh.blocks(Some(("local", "selected"))));
        assert!(fresh.get("local").hidden_efforts["other"].contains("low"));
        assert!(!read(second, cx).has_hidden());
        first
            .update(cx, |_, _, cx| {
                ProviderPicker::default()
                    .save("local", fresh.revision, cx)
                    .unwrap()
            })
            .unwrap();
        assert!(!read(first, cx).has_hidden());
    });
}
