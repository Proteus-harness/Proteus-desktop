//! Codex lifecycle uses native opaque thread IDs; the Chat view is shared.
use std::sync::Arc;

use super::*;
use crate::agents::codex::{Model, Opened};

mod catalog;
pub(in crate::ui) use catalog::CodexCatalog;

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
        self.call_codex_in(
            window,
            cx,
            move |service| {
                Ok(service
                    .resume(&thread)
                    .and_then(|opened| Ok((opened, service.models()?))))
            },
            move |this, result, window, cx| {
                let Some(open) = pending::take(&mut this.opening, &id, &pending, &this.spaces)
                else {
                    return;
                };
                let (opened, models) = match result {
                    Ok(result) => result,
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
        if !self.deleting_sessions.insert(key.clone()) {
            return;
        }
        self.session_catalog_epoch = self.session_catalog_epoch.wrapping_add(1);
        match key.clone() {
            ChatKey::Proteus(dir) => self.call_in(
                window,
                cx,
                move |api| Ok(api.delete_session(&dir).map(|_| ())),
                move |this, result, window, cx| this.finish_delete(key, result, window, cx),
            ),
            ChatKey::Codex(id) => {
                // The deletion notification can remove this row before the
                // RPC acknowledges it. Keep the originating project now.
                let project = self.known_project(Some(&key)).map(Path::to_path_buf);
                self.call_codex_in(
                    window,
                    cx,
                    move |service| Ok(service.delete_thread(&id).map_err(Into::into)),
                    move |this, result, window, cx| {
                        this.finish_delete(key, result, window, cx);
                        if let Some(project) = project {
                            this.refresh_codex_project(project, cx);
                        }
                    },
                );
            }
        }
        cx.notify();
    }

    fn finish_delete(
        &mut self,
        key: ChatKey,
        result: anyhow::Result<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.deleting_sessions.remove(&key);
        self.session_catalog_epoch = self.session_catalog_epoch.wrapping_add(1);
        match result {
            Ok(()) => self.forget_chat(key.clone(), window, cx),
            Err(error) => self.report(format!("Не удалось удалить чат: {error:#}"), cx),
        }
        if matches!(key, ChatKey::Proteus(_)) {
            self.refresh_sessions(cx);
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
        self.deleting_sessions.retain(|key| !keys.contains(key));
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
