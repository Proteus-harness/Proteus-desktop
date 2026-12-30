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
        self.sessions.upsert(summary);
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
                    this.sessions.upsert(summary);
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
                // A concurrent catalog read can already omit the parent by the
                // time Core acknowledges deletion. Keep the exact original edges.
                let before = self.sessions.clone();
                let task = self.core_job(move |api| api.delete_session(&dir), cx);
                cx.spawn_in(window, async move |this, cx| {
                    let result = task.await;
                    this.update_in(cx, |this, window, cx| {
                        this.finish_core_delete(key, &token, &before, result, window, cx);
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
                            Ok(Ok(())) => Ok(true),
                            Ok(Err(error @ crate::agents::codex::Error::Remote(_))) => {
                                Err(format!("Не удалось удалить чат: {error}"))
                            }
                            Ok(Err(error)) => Err(unknown_delete(error)),
                            Err(error) => {
                                Err(format!("Не удалось подключиться к Codex: {error:#}"))
                            }
                        };
                        this.finish_delete(key, &[], outcome, window, cx);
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
        before: &[ConversationSummary],
        result: anyhow::Result<(Api, anyhow::Result<bool>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.deleting_sessions.take(&key, token) {
            return;
        }
        let outcome = match result {
            Err(error) => Err(format!("Не удалось подключиться к Core: {error:#}")),
            Ok(receipt) => match self.core_job_result(Ok(receipt), cx) {
                Some(Ok(deleted)) => Ok(deleted),
                Some(Err(error)) if crate::api::is_timeout(&error) => {
                    Err(unknown_delete("Core не ответил вовремя."))
                }
                Some(Err(error)) => Err(unknown_delete(format!("{error:#}"))),
                None => Err(unknown_delete("Соединение с Core изменилось")),
            },
        };
        self.finish_delete(key, before, outcome, window, cx);
        self.refresh_sessions(cx);
    }

    fn finish_delete(
        &mut self,
        key: ChatKey,
        before: &[ConversationSummary],
        result: Result<bool, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session_catalog_epoch = self.session_catalog_epoch.wrapping_add(1);
        let core = matches!(key, ChatKey::Proteus(_));
        let archive = match result {
            Ok(true) if core => self.finished_descendants(&key, before, cx),
            // Already absent: retire the stale row, but this request did
            // not delete a parent and cannot change anyone else's marks.
            Ok(_) => Vec::new(),
            Err(message) => return self.report(message, cx),
        };
        super::super::prefs::update(cx, |prefs| {
            prefs.forget_deleted_session(&key);
            for child in archive {
                // set_archived normally unpins. An explicit shortcut wins,
                // including one added while the request was in flight.
                if !prefs
                    .sessions
                    .get_ref(&child)
                    .is_some_and(|mark| mark.pinned || mark.archived)
                {
                    prefs.sessions.set_archived(&child, true);
                }
            }
        });
        // Only the explicitly deleted key loses its storage, tabs and marks.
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
        self.sessions.forget(keys);
        // A surviving child can be opened from search or the archive even
        // before the next catalog. Never try to resume its deleted parent.
        if keys.iter().any(|key| matches!(key, ChatKey::Proteus(_))) {
            for row in self.sessions.make_mut() {
                if let Some(parent @ ChatKey::Proteus(_)) = &row.parent
                    && keys.contains(parent)
                {
                    row.parent = None;
                }
            }
        }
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

            this.finish_core_delete(key.clone(), &deleting, &[], Ok((api, Ok(true))), window, cx);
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
            this.finish_core_delete(key.clone(), &deleting, &[], failed, window, cx);
            assert_eq!(this.session_catalog_epoch, epoch);
            assert!(this.deleting_sessions.contains(&key));
            let failed = Err(anyhow::anyhow!("connect failed"));
            this.finish_core_delete(key.clone(), &next, &[], failed, window, cx);
            assert!(!this.deleting_sessions.contains(&key));
            assert!(this.deleting_sessions.contains(&sibling));
            assert!(this.deleting_sessions.contains(&other));
            assert!(Rc::ptr_eq(&this.opening[&other.tab_id()], &codex));
        });
    });
}

#[::core::prelude::v1::test]
fn confirmed_core_delete_archives_only_settled_catalog_descendants() {
    use crate::ui::prefs;
    use uuid::Uuid;

    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        prefs::init_in_memory(cx);
    });
    app.add_empty_window().update(|window, cx| {
        let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
        workspace.update(cx, |ws, cx| {
            let key = |n| ChatKey::Proteus(format!("/synthetic/{n}").into());
            let mut rows: Vec<_> = [0, 1, 2, 1, 1, 1, 1, 99, 1, 1, 4, 1]
                .into_iter()
                .enumerate()
                .map(|(i, parent)| {
                    let id = i as u128 + 1;
                    let mut row = AppSessionSummary::new(
                        format!("/synthetic/{id}").into(),
                        Uuid::from_u128(id),
                        "/project".into(),
                        1,
                        None,
                        Some(format!("task {id}")),
                    );
                    row.parent_session_id = (parent != 0).then(|| Uuid::from_u128(parent));
                    row
                })
                .collect();
            ws.set_sessions(rows.clone(), cx);
            let before = ws.sessions.clone();
            let root = key(1);
            prefs::update(cx, |p| {
                p.sessions.rename(&root, "Parent");
                p.sessions.rename(&key(3), "Найти меня");
                p.sessions.set_pinned(&key(4), true);
                p.sessions.set_archived(&key(12), true);
            });
            ws.finish_delete(root.clone(), &before, Err("timeout".into()), window, cx);
            assert_eq!(prefs::current(cx).sessions.title(&root), Some("Parent"));
            ws.finish_delete(root.clone(), &before, Ok(false), window, cx);
            assert!(!prefs::current(cx).sessions.get(&key(2)).archived);

            // The read overtook the acknowledgement. Activity, identity and
            // parent changes are authoritative, not the stale sidebar state.
            rows[4].activity = Some(AppSessionActivity::from_counts(1, 0, 0));
            rows[5].activity = Some(AppSessionActivity::from_counts(0, 1, 0));
            rows[6].activity = Some(AppSessionActivity::from_counts(0, 0, 1));
            rows[8].session_id = Uuid::from_u128(90);
            rows[9].parent_session_id = Some(Uuid::from_u128(8));
            rows.remove(0);
            ws.set_sessions(rows.clone(), cx);
            ws.finish_delete(root, &before, Ok(true), window, cx);
            rows[0].preview = None;
            ws.set_sessions(rows, cx);
            assert_eq!(ws.session_title_text(&key(2), cx), "task 2");
            let marks = &prefs::current(cx).sessions;
            assert_eq!(ws.sessions.len(), 11);
            for id in 2..=12 {
                assert_eq!(
                    marks.get(&key(id)).archived,
                    matches!(id, 2 | 3 | 11 | 12),
                    "{id}"
                );
            }
            assert!(marks.get(&key(4)).pinned);
            assert_eq!(marks.title(&key(3)), Some("Найти меня"));
            let mut view = crate::sessions::View {
                archived: false,
                search: "",
                active: None,
            };
            let visible = marks.arrange(&ws.sessions, &view);
            assert!(visible.archived.is_empty());
            assert_eq!(visible.archived_count, 4);
            assert!(
                visible.projects[0]
                    .rows
                    .iter()
                    .any(|r| r.summary.key == key(8))
            );
            view.search = "найти";
            let found = marks.arrange(&ws.sessions, &view);
            assert_eq!(found.archived[0].children[0].summary.key, key(3));
            view.search = "";
            view.archived = true;
            assert!(
                marks
                    .arrange(&ws.sessions, &view)
                    .archived
                    .iter()
                    .any(|row| row.contains(&key(3)))
            );
        });
    });
}
