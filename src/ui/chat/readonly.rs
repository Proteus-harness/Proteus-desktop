//! A saved child conversation is a document, never another session writer.
//! Zed conversation_view::load_subagent_session supplies the lazy/deduplicated
//! navigation pattern; Proteus reads its existing journal page API instead.
//! Composer suppression follows Zed conversation_view/thread_view.rs::render_message_editor.
use std::rc::Rc;

#[cfg(test)]
use gpui_kit::base::ElementExt as _;
use gpui_kit::component::*;
use gpui_kit::*;
use proteus_contracts::app_protocol::AppSubagentSession;
use serde::{Deserialize, Serialize};

use super::{Chat, Session, history::HistoryRead};
use crate::api::Api;
use crate::ui::kit::{self, ButtonLabel as _, Hint as _};
use crate::ui::workspace::Workspace;

const PREFIX: &str = "subagent:";

/// Persist the exact binding with the document, including its workspace owner.
/// No catalog scan, thread UUID/path inference or role lookup is involved.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::ui) struct Target {
    pub owner: String,
    pub parent: String,
    /// A catalog supplies the durable session directly without a logical task id.
    pub child_thread_id: Option<String>,
    pub session: AppSubagentSession,
}

impl Target {
    pub fn id(&self) -> String {
        format!(
            "{PREFIX}{}",
            serde_json::to_string(self).expect("child document target")
        )
    }

    /// A task link and catalog row may encode different hints for the same
    /// saved session. Return the retained tab's exact address, never rekey it.
    pub fn retained_id<'a>(&self, layout: &'a crate::tabs::TabLayout) -> Option<&'a str> {
        layout
            .panes()
            .into_iter()
            .flat_map(|pane| pane.tabs.iter())
            .find(|id| {
                Self::parse(id)
                    .is_some_and(|shown| shown.owner == self.owner && shown.session == self.session)
            })
            .map(String::as_str)
    }

    pub fn parse(id: &str) -> Option<Self> {
        let target: Self = serde_json::from_str(id.strip_prefix(PREFIX)?).ok()?;
        (crate::tabs::chat_key(&target.owner).is_some()
            && crate::tabs::chat_key(&target.parent).is_some()
            && target
                .child_thread_id
                .as_ref()
                .is_none_or(|id| !id.is_empty())
            && target.session.session_dir.is_absolute())
        .then_some(target)
    }
}

pub(super) struct Binding {
    target: Target,
    // The document's identity is independent of later learned task metadata.
    document: Rc<str>,
    pub focus: FocusHandle,
    loaded: bool,
    dirty: bool,
    source: Option<String>,
    // Only a learned identity different from the immutable document target.
    child_override: Option<String>,
    error: Option<SharedString>,
    refresh_pending: bool,
}

impl Chat {
    pub(in crate::ui) fn saved_subagent(
        api: Api,
        workspace: WeakEntity<Workspace>,
        document: &str,
        target: Target,
        source: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut chat = Self::transcript_view(
            Some(api),
            workspace,
            Session::new(target.session.session_dir.clone()),
            window,
            cx,
        );
        chat.readonly = Some(Binding {
            // Workspace, completion and timer must use the very same layout key.
            document: document.into(),
            target,
            focus: cx.focus_handle(),
            loaded: false,
            dirty: true,
            source,
            child_override: None,
            error: None,
            refresh_pending: false,
        });
        chat._subscriptions.push(cx.subscribe(
            &cx.entity(),
            |this, _, event: &super::ChatEvent, cx| {
                let super::ChatEvent::OpenSubagent {
                    child_thread_id,
                    session,
                } = event
                else {
                    return;
                };
                let Some(binding) = &this.readonly else {
                    return;
                };
                let owner = binding.target.owner.clone();
                let parent = crate::tabs::chat(&binding.target.session.session_dir);
                this.workspace
                    .update(cx, |workspace, cx| {
                        workspace.defer_open_subagent(
                            owner,
                            parent,
                            child_thread_id.clone(),
                            session.clone(),
                            cx,
                        )
                    })
                    .ok();
            },
        ));
        // The first actual paint loads the saved tail. No pump, resume,
        // config/model request, runtime or composer contribution is started.
        chat
    }

    /// Keep the same saved document and viewport across a managed Core restart.
    /// Its next visible paint can refresh; parked documents remain passive.
    pub(in crate::ui) fn rebind_readonly_core(
        &mut self,
        previous: u64,
        api: &Api,
        cx: &mut Context<Self>,
    ) {
        if self.core_connection() != Some(previous) || api.connection_id() == previous {
            return;
        }
        let Some(binding) = &mut self.readonly else {
            return;
        };
        self.api = Some(api.clone());
        self.history.retire_read_connection();
        binding.error = None;
        binding.dirty = true;
        cx.notify();
    }

    pub(in crate::ui) fn readonly_target(&self) -> Option<&Target> {
        self.readonly.as_ref().map(|binding| &binding.target)
    }

    pub(in crate::ui) fn readonly_child_thread_id(&self) -> Option<&str> {
        let binding = self.readonly.as_ref()?;
        binding
            .child_override
            .as_deref()
            .or(binding.target.child_thread_id.as_deref())
    }

    pub(in crate::ui) fn readonly_thread_bound(&mut self, child: Option<String>) {
        if let Some(child) = child
            && let Some(binding) = &mut self.readonly
        {
            binding.child_override =
                (binding.target.child_thread_id.as_ref() != Some(&child)).then_some(child);
        }
    }

    pub(in crate::ui) fn retry_failed_readonly_history(&mut self, cx: &mut Context<Self>) {
        if let Some(binding) = &mut self.readonly
            && self.history.saved_tail_read().is_none()
            && binding.error.take().is_some()
        {
            binding.dirty = true;
            cx.notify();
        }
    }

    /// Parent lifecycle notifications coalesce and never poll a hidden document.
    pub(in crate::ui) fn readonly_source_changed(
        &mut self,
        source: Option<String>,
        force: bool,
        visible: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(binding) = &mut self.readonly else {
            return;
        };
        // A parent tail may evict the task row. Absence from that bounded
        // window is not a new lifecycle state or a reason to reread a final chat.
        let source = source
            .filter(|source| source != "unknown")
            .or_else(|| binding.source.clone());
        let terminal = source
            .as_deref()
            .is_some_and(|status| matches!(status, "completed" | "failed" | "cancelled" | "idle"));
        if binding.source == source && (!force || terminal) {
            return;
        }
        binding.source = source;
        binding.dirty = true;
        if visible {
            self.ensure_readonly_history(cx);
        }
    }

    pub(super) fn refresh_readonly(&mut self, cx: &mut Context<Self>) {
        if let Some(binding) = &mut self.readonly {
            binding.dirty = true;
        }
        // Explicit recovery of a rejected history cursor already lacked a
        // confirmed prefix. Ordinary background refresh never takes this path.
        self.show_latest(cx);
        self.ensure_readonly_history(cx);
    }

    pub(super) fn ensure_readonly_history(&mut self, cx: &mut Context<Self>) {
        let Some(binding) = &self.readonly else {
            return;
        };
        if self.history.read_in_flight() {
            return;
        }
        // A seek queued after cancellation waits for the physical read to
        // return. Only its next visible paint resumes that pending gesture.
        if self.history.seeking() {
            self.load_history_seek(cx);
            return;
        }
        // A tail GET has no confirmed prefix for a newly changed revision.
        // Keep the page under the reader; refresh on their return to the tail.
        if self.history.archived() {
            return;
        }
        if !binding.dirty || self.history.request_pending() {
            self.schedule_readonly_refresh(cx);
            return;
        }
        let Some(api) = self.api.clone() else {
            return;
        };
        let Some(request) = self.begin_history_request(true) else {
            return;
        };
        let binding = self.readonly.as_mut().unwrap();
        binding.dirty = false;
        let document = Rc::clone(&binding.document);
        let dir = binding.target.session.session_dir.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { api.initial_history_page(&dir) })
                .await;
            this.update(cx, |this, cx| {
                if !this.finish_history_request(request, cx) {
                    return;
                }
                // A closed/replaced document cannot reappear. An in-flight
                // response can fill its retained hidden cache, but cannot
                // start a pending refresh until that document is visible.
                let Some(workspace) = this.workspace.upgrade() else {
                    return;
                };
                let workspace = workspace.read(cx);
                if !workspace.document_current(&document, cx.entity_id()) {
                    return;
                }
                let visible = workspace.document_visible(&document, cx.entity_id());
                match result {
                    Ok(page) if page.start.checked_add(page.messages.len()) == Some(page.total) => {
                        this.apply_saved_tail(page, cx);
                        let binding = this.readonly.as_mut().unwrap();
                        binding.loaded = true;
                        binding.error = None;
                    }
                    Ok(_) => {
                        this.readonly.as_mut().unwrap().error =
                            Some("Сервер вернул неполный конец истории".into())
                    }
                    Err(error) => {
                        this.readonly.as_mut().unwrap().error =
                            Some(format!("Не удалось прочитать историю: {error:#}").into())
                    }
                }
                if visible {
                    this.ensure_readonly_history(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn schedule_readonly_refresh(&mut self, cx: &mut Context<Self>) {
        let Some(binding) = &mut self.readonly else {
            return;
        };
        if binding.refresh_pending || self.history.read_in_flight() || !binding.refreshing() {
            return;
        }
        binding.refresh_pending = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(crate::ui::motion::SAVED_CHAT_REFRESH)
                .await;
            this.update(cx, |this, cx| {
                let Some(binding) = &mut this.readonly else {
                    return;
                };
                binding.refresh_pending = false;
                if binding.visible(&this.workspace, cx) && binding.refreshing() {
                    binding.dirty = true;
                    this.ensure_readonly_history(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn begin_history_request(&mut self, tail: bool) -> Option<u64> {
        self.history.begin_request(match self.readonly {
            Some(_) => HistoryRead::Saved { tail },
            None => HistoryRead::Live,
        })
    }

    pub(super) fn finish_history_request(&mut self, request: u64, cx: &mut Context<Self>) -> bool {
        let Some((read, accepted)) = self.history.finish_request(request) else {
            return false;
        };
        if let Some(binding) = &mut self.readonly {
            binding.dirty |= matches!(read, HistoryRead::Saved { tail: true }) && !accepted;
            // Only a visible renderer may start the next pending read.
            cx.notify();
        }
        accepted
    }

    pub(super) fn render_readonly_header(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let binding = self.readonly.as_ref()?;
        let reading = self.history.request_pending() || self.history.read_in_flight();
        // A fresh tail read supersedes the previous attempt's failure in the
        // header. Keep that error available if this read is canceled.
        let error = binding
            .error
            .as_ref()
            .filter(|_| self.history.saved_tail_read().is_none());
        // Once there is content, even a periodic tail refresh should not
        // insert a header or move the reader. The tab tooltip identifies the document.
        let status: SharedString = if let Some(error) = error {
            error.clone()
        } else if !self.display_transcript().entries().is_empty() {
            return None;
        } else if reading {
            "Чтение сохранённой истории…".into()
        } else if !binding.loaded {
            "История ещё не загружена".into()
        } else {
            "Пока нет сохранённых сообщений".into()
        };
        let retry = (error.is_some() && !reading).then(|| {
            let archived = self.history.archived();
            let button = kit::button(if archived {
                "readonly-history-retry-at-tail"
            } else {
                "readonly-history-retry"
            })
            .quiet(cx)
            .small();
            if archived {
                return button
                    .faded_label("Повтор доступен в конце чата")
                    .hint("Для повтора выберите «К последним сообщениям»", cx)
                    .disabled(true);
            }
            let button = button
                .faded_label("Повторить")
                .on_click(cx.listener(|chat, _, _, cx| chat.retry_failed_readonly_history(cx)));
            #[cfg(test)]
            let button = button.on_prepaint(retry_tests::capture_retry);
            button
        });
        let caption = div()
            .id("readonly-status-caption")
            .flex_initial()
            .max_w_full()
            .min_w_0()
            .text_color(if error.is_some() {
                cx.theme().muted_foreground
            } else {
                cx.theme().chat_secondary_foreground
            })
            .hover(|style| style.text_color(cx.theme().foreground))
            .child(status);
        Some(
            h_flex()
                .px_4()
                .py_2()
                .gap_2()
                .text_sm()
                .child(caption)
                .children(retry),
        )
    }
}

impl Binding {
    pub(super) fn visible(&self, owner: &WeakEntity<Workspace>, cx: &Context<Chat>) -> bool {
        owner.upgrade().is_some_and(|workspace| {
            workspace
                .read(cx)
                .document_visible(&self.document, cx.entity_id())
        })
    }

    fn refreshing(&self) -> bool {
        matches!(
            self.source.as_deref(),
            Some("running" | "waiting_approval" | "waiting_input")
        )
    }
}

#[cfg(test)]
mod retry_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn saved_target_retains_exact_owner_and_directory_without_thread_inference() {
        let target = Target {
            owner: crate::tabs::chat(std::path::Path::new("/saved/parent")),
            parent: crate::tabs::chat(std::path::Path::new("/saved/parent")),
            child_thread_id: Some("logical-task".into()),
            session: AppSubagentSession {
                session_id: uuid::Uuid::from_u128(19),
                session_dir: "/elsewhere/child with spaces".into(),
            },
        };
        assert_eq!(Target::parse(&target.id()), Some(target));
        assert!(Target::parse("subagent:00000000-0000-0000-0000-000000000019").is_none());
    }

    #[::core::prelude::v1::test]
    fn a_rebound_saved_document_keeps_its_identity_but_not_the_old_read_slot() {
        let mut cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let old = Api::new("http://127.0.0.1:1", "fixture-old");
        let new = Api::new("http://127.0.0.1:2", "fixture-new");
        let another = Api::new("http://127.0.0.1:3", "fixture-unrelated");
        cx.add_empty_window().update(|window, cx| {
            let parent = crate::tabs::chat(std::path::Path::new("/saved/parent"));
            let target = Target {
                owner: parent.clone(),
                parent,
                child_thread_id: None,
                session: AppSubagentSession {
                    session_id: uuid::Uuid::from_u128(2),
                    session_dir: "/saved/child".into(),
                },
            };
            let document = target.id();
            let chat = cx.new(|cx| {
                Chat::saved_subagent(
                    old.clone(),
                    WeakEntity::new_invalid(),
                    &document,
                    target,
                    Some("completed".into()),
                    window,
                    cx,
                )
            });
            chat.update(cx, |chat, cx| {
                let before = chat.begin_history_request(true).unwrap();
                chat.rebind_readonly_core(another.connection_id(), &new, cx);
                assert_eq!(chat.core_connection(), Some(old.connection_id()));
                assert!(chat.history.read_in_flight());

                chat.rebind_readonly_core(old.connection_id(), &new, cx);
                assert_eq!(chat.core_connection(), Some(new.connection_id()));
                assert_eq!(chat.readonly_target().unwrap().id(), document);
                assert!(!chat.history.read_in_flight());
                assert!(chat._pump.is_none() && chat.composer_host.is_none());
                let after = chat.begin_history_request(false).unwrap();
                assert_ne!(before, after);
                assert!(!chat.finish_history_request(before, cx));
                assert!(chat.finish_history_request(after, cx));
            });
        });
    }

    #[::core::prelude::v1::test]
    fn refresh_timer_does_not_read_hidden_or_finished_documents() {
        let mut cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let window = cx.add_empty_window();
        let chat = window.update(|window, cx| {
            cx.new(|cx| {
                let target = Target {
                    owner: crate::tabs::chat(std::path::Path::new("/saved/parent")),
                    parent: crate::tabs::chat(std::path::Path::new("/saved/parent")),
                    child_thread_id: None,
                    session: AppSubagentSession {
                        session_id: uuid::Uuid::from_u128(2),
                        session_dir: "/saved/child".into(),
                    },
                };
                Chat::saved_subagent(
                    Api::new("http://127.0.0.1:1", "synthetic-never-used"),
                    WeakEntity::new_invalid(),
                    &target.id(),
                    target,
                    Some("running".into()),
                    window,
                    cx,
                )
            })
        });
        let document = chat.update(&mut cx, |chat, cx| {
            chat.readonly.as_mut().unwrap().dirty = false;
            let document = chat.readonly.as_ref().unwrap().document.clone();
            chat.readonly_thread_bound(Some("actual-task".into()));
            chat.readonly_thread_bound(None);
            assert_eq!(chat.readonly_child_thread_id(), Some("actual-task"));
            assert!(
                chat.readonly_target().unwrap().child_thread_id.is_none(),
                "learning task identity must not change the persisted document id"
            );
            let binding = chat.readonly.as_ref().unwrap();
            assert_eq!(&*binding.document, binding.target.id());
            assert!(Rc::ptr_eq(&binding.document, &document));
            chat.schedule_readonly_refresh(cx);
            chat.schedule_readonly_refresh(cx);
            assert!(chat.readonly.as_ref().unwrap().refresh_pending);
            document
        });
        let destination = cx.add_empty_window();
        let replacement = destination.update(|window, cx| {
            let (api, target) = chat.update(cx, |chat, cx| {
                chat.rehost_window(WeakEntity::new_invalid(), window, cx);
                let binding = chat.readonly.as_ref().unwrap();
                assert!(Rc::ptr_eq(&binding.document, &document));
                assert!(chat.composer_host.is_none());
                (chat.api.clone().unwrap(), binding.target.clone())
            });
            cx.new(|cx| {
                Chat::saved_subagent(
                    api,
                    WeakEntity::new_invalid(),
                    &target.id(),
                    target,
                    None,
                    window,
                    cx,
                )
            })
        });
        replacement.update(&mut cx, |chat, _| {
            let replacement = &chat.readonly.as_ref().unwrap().document;
            assert_eq!(replacement, &document);
            assert!(!Rc::ptr_eq(replacement, &document));
        });
        cx.run_until_parked();
        cx.executor()
            .advance_clock(crate::ui::motion::SAVED_CHAT_REFRESH);
        cx.run_until_parked();
        chat.update(&mut cx, |chat, cx| {
            let binding = chat.readonly.as_ref().unwrap();
            assert!(!binding.refresh_pending);
            assert!(!binding.dirty, "hidden timer cannot initiate history work");
            assert!(!chat.history.read_in_flight());
            chat.readonly_source_changed(Some("completed".into()), false, false, cx);
            chat.schedule_readonly_refresh(cx);
            assert!(
                !chat.readonly.as_ref().unwrap().refresh_pending,
                "finished history has no polling timer"
            );
            assert!(!chat.history.request_pending());
        });
    }

    #[::core::prelude::v1::test]
    fn saved_chat_is_lazy_without_pump_or_session_commands_and_retains_final_state() {
        let mut cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let window = cx.add_empty_window();
        let parent = crate::tabs::chat(std::path::Path::new("/saved/parent"));
        let chat = window.update(|window, cx| {
            cx.new(|cx| {
                let target = Target {
                    owner: parent.clone(),
                    parent,
                    child_thread_id: Some("logical-task".into()),
                    session: AppSubagentSession {
                        session_id: uuid::Uuid::from_u128(1),
                        session_dir: "/saved/child".into(),
                    },
                };
                Chat::saved_subagent(
                    Api::new("http://127.0.0.1:1", "synthetic-never-used"),
                    WeakEntity::new_invalid(),
                    &target.id(),
                    target,
                    Some("running".into()),
                    window,
                    cx,
                )
            })
        });
        window.update(|_, cx| {
            chat.update(cx, |chat, cx| {
                assert!(
                    chat._pump.is_none(),
                    "saved document must not create child SSE"
                );
                let original = chat.readonly_target().unwrap().id();
                chat.readonly_thread_bound(Some("learned".into()));
                chat.readonly_thread_bound(None);
                assert_eq!(chat.readonly_child_thread_id(), Some("learned"));
                chat.readonly_thread_bound(Some("logical-task".into()));
                assert_eq!(chat.readonly_child_thread_id(), Some("logical-task"));
                assert_eq!(chat.readonly_target().unwrap().id(), original);
                assert!(chat.composer_host.is_none());
                assert!(!chat.supports_core());
                assert!(!chat.session.connected);
                assert!(
                    !chat.history.request_pending(),
                    "construction must not fetch child history"
                );
                chat.call(
                    cx,
                    |_| -> anyhow::Result<()> {
                        panic!("read-only command reached API");
                    },
                    |_, _, _| panic!("read-only command completed"),
                );
                chat.delete_queued(uuid::Uuid::from_u128(99), cx);
                // Revision cancellation releases the logical cursor but does not
                // start a second physical HTTP read while the first is returning.
                let request = chat.begin_history_request(true).unwrap();
                chat.show_latest(cx);
                assert!(chat.begin_history_request(false).is_none());
                assert!(!chat.finish_history_request(request, cx));
                assert!(chat.readonly.as_ref().unwrap().dirty);
                assert!(!chat.history.read_in_flight());
                // A hidden lifecycle update only marks the existing view dirty.
                chat.readonly.as_mut().unwrap().dirty = false;
                chat.readonly_source_changed(Some("completed".into()), false, false, cx);
                assert!(chat.readonly.as_ref().unwrap().dirty);
                assert!(!chat.history.request_pending());
                chat.readonly.as_mut().unwrap().dirty = false;
                chat.readonly_source_changed(Some("completed".into()), true, false, cx);
                assert!(
                    !chat.readonly.as_ref().unwrap().dirty,
                    "parent final signal must not reread already observed final status"
                );
                chat.readonly_source_changed(None, false, false, cx);
                assert_eq!(
                    chat.readonly.as_ref().unwrap().source.as_deref(),
                    Some("completed")
                );
                let binding = chat.readonly.as_mut().unwrap();
                binding.error = Some("synthetic read failure".into());
                binding.dirty = false;
                chat.retry_failed_readonly_history(cx);
                assert!(
                    chat.readonly.as_ref().unwrap().dirty,
                    "reopening a failed final history retries once without polling"
                );
                assert!(chat.readonly.as_ref().unwrap().error.is_none());
                assert!(!chat.history.request_pending());
            })
        });
        window.update(|window, cx| {
            chat.update(cx, |chat, cx| {
                // The mode guard remains decisive even if some future shared
                // renderer accidentally populates a connected execution state.
                chat.session.connected = true;
                chat.composer.update(cx, |composer, cx| {
                    composer.set_value("do not send", window, cx)
                });
                chat.send(window, cx);
                assert_eq!(chat.composer.read(cx).value().to_string(), "do not send");
                assert!(chat.session.feedback.visible_sends().next().is_none());
            })
        });
        cx.run_until_parked();
    }
}
