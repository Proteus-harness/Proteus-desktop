//! Codex lifecycle uses native opaque thread IDs; the Chat view is shared.
use std::sync::Arc;

use super::*;
use crate::agents::codex::{Model, Opened};

mod catalog;
pub(in crate::ui) use catalog::CodexCatalog;

fn unknown_delete(reason: impl std::fmt::Display) -> String {
    format!("Результат удаления чата неизвестен. Проверьте список чатов. {reason}")
}

impl Workspace {
    pub(in crate::ui) fn insert_codex_chat(
        &mut self,
        opened: Opened,
        models: Arc<[Model]>,
        is_new: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        let summary = crate::conversations::from_codex(&opened.metadata);
        let id = summary.key.tab_id();
        crate::conversations::upsert_summary(&mut self.sessions, summary);
        if self.chats.contains_key(&id) {
            return id;
        }
        let extras = self.composer_extras(cx);
        let workspace = cx.weak_entity();
        let view =
            cx.new(|cx| Chat::new_codex(opened, models, is_new, workspace, extras, window, cx));
        self.bind_chat(&id, view, cx);
        id
    }

    pub(in crate::ui) fn new_codex(
        &mut self,
        project: PathBuf,
        pane: Option<PaneId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.begin_navigation(cx) {
            return;
        }
        let creation = self.begin_chat_creation();
        self.call_codex_in(
            window,
            cx,
            move |service| {
                let models = service.models()?;
                Ok((service.new_thread(&project)?, models))
            },
            move |this, (opened, models), window, cx| {
                let project = opened.metadata.cwd.clone();
                if this.finish_chat_creation(&creation) {
                    let key = ChatKey::Codex(opened.handle.thread_id().to_owned());
                    this.select_chat_space(&key, cx);
                    let id = this.insert_codex_chat(opened, models, true, window, cx);
                    this.show_tab_in(&id, pane, window, cx);
                } else {
                    // Creation still succeeds, but a newer destination wins.
                    let summary = crate::conversations::from_codex(&opened.metadata);
                    crate::conversations::upsert_summary(&mut this.sessions, summary);
                }
                this.refresh_codex_project(project, cx);
            },
        );
    }

    pub(super) fn resume_codex(
        &mut self,
        thread: String,
        open: Option<OpenDocument>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = tabs::codex(&thread);
        let Some(pending) = pending::claim(&mut self.opening, &id, open) else {
            return;
        };
        self.call_codex_result_in(
            window,
            cx,
            move |service| Ok((service.resume(&thread)?, service.models()?)),
            move |this, result, window, cx| {
                let Some(open) = pending::take(&mut this.opening, &id, &pending, &this.spaces)
                else {
                    return;
                };
                let (opened, models) = match result {
                    Ok((opened, models)) if opened.handle.is_connected() => (opened, models),
                    Ok(_) => {
                        return this.fail_chat_resume(&id, "Нет связи с Codex".into(), cx);
                    }
                    Err(error) => {
                        return this.fail_chat_resume(&id, format!("Codex: {error:#}"), cx);
                    }
                };
                let id = this.insert_codex_chat(opened, models, false, window, cx);
                this.finish_chat_resume(&id, open, window, cx);
            },
        );
    }

    pub(in crate::ui) fn delete_session(
        &mut self,
        key: ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(token) = self.deleting_sessions.insert(key.clone()) else {
            return;
        };
        self.session_catalog_epoch = self.session_catalog_epoch.wrapping_add(1);
        match key.clone() {
            ChatKey::Proteus(dir) => {
                let task = self.core_job(move |api| api.delete_session(&dir).map(|_| ()), cx);
                cx.spawn_in(window, async move |this, cx| {
                    let result = task.await;
                    this.update_in(cx, |this, window, cx| {
                        this.finish_core_delete(key, &token, result, window, cx);
                    })
                    .ok();
                })
                .detach();
            }
            ChatKey::Codex(id) => {
                let project = self.known_project(Some(&key)).map(Path::to_path_buf);
                self.call_codex_result_in(
                    window,
                    cx,
                    move |service| Ok(service.delete_thread(&id)),
                    move |this, result, window, cx| {
                        if !this.deleting_sessions.take(&key, &token) {
                            return;
                        }
                        let outcome = match result {
                            Ok(Ok(())) => Ok(()),
                            Ok(Err(error @ crate::agents::codex::Error::Remote(_))) => {
                                Err(format!("Не удалось удалить чат: {error}"))
                            }
                            Ok(Err(error)) => Err(unknown_delete(error)),
                            Err(error) => {
                                Err(format!("Не удалось подключиться к Codex: {error:#}"))
                            }
                        };
                        this.finish_delete(key, outcome, window, cx);
                        if let Some(project) = project {
                            this.refresh_codex_project(project, cx);
                        }
                    },
                );
            }
        }
        cx.notify();
    }

    fn finish_core_delete(
        &mut self,
        key: ChatKey,
        token: &Rc<()>,
        result: anyhow::Result<(Api, anyhow::Result<()>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.deleting_sessions.take(&key, token) {
            return;
        }
        let outcome = match result {
            Err(error) => Err(format!("Не удалось подключиться к Core: {error:#}")),
            Ok(receipt) => match self.core_job_result(Ok(receipt), cx) {
                Some(Ok(())) => Ok(()),
                Some(Err(error)) if crate::api::is_timeout(&error) => {
                    Err(unknown_delete("Core не ответил вовремя."))
                }
                Some(Err(error)) => Err(unknown_delete(format!("{error:#}"))),
                None => Err(unknown_delete("Соединение с Core изменилось")),
            },
        };
        self.finish_delete(key, outcome, window, cx);
        self.refresh_sessions(cx);
    }

    fn finish_delete(
        &mut self,
        key: ChatKey,
        result: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session_catalog_epoch = self.session_catalog_epoch.wrapping_add(1);
        match result {
            Ok(()) => self.forget_chat(key, window, cx),
            Err(message) => self.report(message, cx),
        }
    }

    fn forget_chat(&mut self, key: ChatKey, window: &mut Window, cx: &mut Context<Self>) {
        super::super::prefs::update(cx, |prefs| prefs.forget_deleted_session(&key));
        let core = matches!(key, ChatKey::Proteus(_));
        let keys = [key].into_iter().collect();
        self.forget_chats(&keys, window, cx);
        if core {
            self.windows.forget_elsewhere(cx.entity_id(), &keys, cx);
        }
    }

    pub(in crate::ui) fn forget_chats(
        &mut self,
        keys: &std::collections::HashSet<ChatKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session_catalog_epoch = self.session_catalog_epoch.wrapping_add(1);
        for key in keys {
            self.deleting_sessions.forget(key);
        }
        let removed = |id: &str| tabs::chat_key(id).is_some_and(|key| keys.contains(&key));
        let was_active = self.spaces.active_root().is_some_and(removed)
            || self.focused_tab(cx).as_deref().is_some_and(removed);
        let rename_had_focus = self.forget_deleted_sidebar_rows(keys, window, cx);
        self.sessions.retain(|summary| !keys.contains(&summary.key));
        self.opening
            .retain(|id, _| tabs::chat_key(id).is_none_or(|key| !keys.contains(&key)));
        let ids = keys.iter().map(ChatKey::tab_id).collect();
        self.remove_space_chats(&ids, cx);
        if self.settings.is_none() {
            if was_active {
                self.focus_active(window, cx);
            } else if rename_had_focus {
                self.session_list.focus.focus(window, cx);
            }
        }
        cx.notify();
    }
}

#[::core::prelude::v1::test]
fn failed_jobs_only_release_their_own_attempt() {
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    app.add_empty_window().update(|window, cx| {
        let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
        workspace.update(cx, |this, cx| {
            let key = ChatKey::Proteus("/synthetic/delete".into());
            let other = ChatKey::Codex("other".into());
            let id = ChatKey::Proteus("/synthetic/open".into()).tab_id();
            this.spaces.select(&id);
            this.layout = this.spaces.active_layout().clone();
            let open = pending::claim(&mut this.opening, &id, None).unwrap();
            let codex = pending::claim(&mut this.opening, &other.tab_id(), None).unwrap();
            let deleting = this.deleting_sessions.insert(key.clone()).unwrap();
            let sibling = ChatKey::Proteus("/synthetic/sibling".into());
            this.deleting_sessions.insert(sibling.clone()).unwrap();
            this.deleting_sessions.insert(other.clone()).unwrap();
            let api = Api::new("http://127.0.0.1:1", "synthetic");
            this.test_set_core(api.clone());
            let catalog = Ok((api.clone(), Err(anyhow::anyhow!("catalog timeout"))));
            assert!(this.finish_core_job::<()>(catalog, cx).is_none());
            assert!(Rc::ptr_eq(&this.opening[&id], &open));
            assert!(this.deleting_sessions.insert(key.clone()).is_none());

            this.test_set_core(Api::new("http://127.0.0.1:1", "replacement"));
            let stale = Ok((api.clone(), Ok(())));
            assert!(this.finish_core_resume(&id, &open, stale, cx).is_none());
            assert!(!this.opening.contains_key(&id));
            assert!(!this.spaces.contains(&id));
            let retry = pending::claim(&mut this.opening, &id, None).unwrap();
            let failed = Err(anyhow::anyhow!("late failure"));
            assert!(
                this.finish_core_resume::<()>(&id, &open, failed, cx)
                    .is_none()
            );
            assert!(Rc::ptr_eq(&this.opening[&id], &retry));

            this.finish_core_delete(key.clone(), &deleting, Ok((api, Ok(()))), window, cx);
            assert!(!this.deleting_sessions.contains(&key));
            assert!(
                this.space_views
                    .notice
                    .as_ref()
                    .unwrap()
                    .contains("неизвестен")
            );
            let next = this.deleting_sessions.insert(key.clone()).unwrap();
            let epoch = this.session_catalog_epoch;
            let failed = Err(anyhow::anyhow!("connect failed"));
            this.finish_core_delete(key.clone(), &deleting, failed, window, cx);
            assert_eq!(this.session_catalog_epoch, epoch);
            assert!(this.deleting_sessions.contains(&key));
            let failed = Err(anyhow::anyhow!("connect failed"));
            this.finish_core_delete(key.clone(), &next, failed, window, cx);
            assert!(!this.deleting_sessions.contains(&key));
            assert!(this.deleting_sessions.contains(&sibling));
            assert!(this.deleting_sessions.contains(&other));
            assert!(Rc::ptr_eq(&this.opening[&other.tab_id()], &codex));
        });
    });
}
