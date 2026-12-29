//! Project navigation used by the sessions sidebar and folder launcher.
//! A new chat inherits the latest session settings for its chosen project.

use super::{chats::PendingDeletes, prefs, workspace::Workspace};
use crate::conversations::{AgentKind, ConversationSummary};
use crate::tabs::ChatKey;
use gpui_kit::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

impl Workspace {
    /// A lifecycle acknowledgement may arrive before the catalog catches up.
    pub(super) fn known_project(&self, key: Option<&ChatKey>) -> Option<&Path> {
        key.and_then(ChatKey::proteus_dir)
            .and_then(|dir| self.session_projects.get(dir))
            .map(PathBuf::as_path)
            .or_else(|| session_project(&self.sessions, key))
    }

    /// Dynamic views can use the immutable launch folder until metadata arrives.
    pub(super) fn project_for_key(&self, key: Option<&ChatKey>) -> &Path {
        self.known_project(key).unwrap_or(&self.workspace_path)
    }

    pub(super) fn active_project_path(&self) -> &Path {
        self.project_for_key(self.space_root_key().as_ref())
    }

    /// Recheck the folder even after a catalog read: its target may have
    /// changed while the chooser was waiting.
    fn visit_project(&mut self, project: &Path, cx: &mut Context<Self>) -> Option<PathBuf> {
        match project.canonicalize() {
            Ok(path) if path.is_dir() => {
                prefs::touch_recent(&path, cx);
                Some(path)
            }
            _ => {
                prefs::update(cx, |prefs| prefs.recent.forget(project));
                self.report(format!("Папка недоступна: {}", project.display()), cx);
                None
            }
        }
    }

    /// Explicitly opening a saved tab restores its driver. Every implicit
    /// project candidate uses the requested driver and the current archive.
    fn available_project_chats<'a>(
        &'a self,
        project: &'a Path,
        agent: AgentKind,
        cx: &'a App,
    ) -> impl Iterator<Item = &'a ConversationSummary> {
        project_chats(
            &self.sessions,
            project,
            agent,
            &prefs::current(cx).sessions,
            &self.deleting_sessions,
        )
    }

    fn last_project_chat_for(&self, project: &Path, agent: AgentKind, cx: &App) -> Option<ChatKey> {
        last_project_candidate(self.available_project_chats(project, agent, cx))
    }

    pub(super) fn last_project_chat(&self, project: &Path, cx: &App) -> Option<ChatKey> {
        self.last_project_chat_for(project, self.windows.new_chat_agent(), cx)
    }

    fn codex_project_exclusions(&self, cx: &App) -> HashSet<String> {
        prefs::current(cx)
            .sessions
            .archived_keys()
            .chain(self.deleting_sessions.iter().cloned())
            .filter_map(|key| match key {
                ChatKey::Codex(id) => Some(id),
                ChatKey::Proteus(_) => None,
            })
            .collect()
    }

    /// A retained menu may outlive a catalog update or an archive action.
    /// Only open the chat named in the menu, never a replacement or a new one.
    pub(super) fn open_project_chat(
        &mut self,
        project: &Path,
        key: &ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.begin_navigation(cx) {
            return;
        }
        if !self
            .available_project_chats(project, self.windows.new_chat_agent(), cx)
            .any(|row| &row.key == key)
        {
            self.report(
                "Чат больше недоступен. Откройте меню проекта ещё раз.".into(),
                cx,
            );
            return;
        }
        if self.visit_project(project, cx).is_none() {
            return;
        }
        self.session_list.collapsed.remove(project);
        self.open_chat(key.clone(), project_open(), window, cx);
    }

    /// The folder chooser can also enter a project for the first time,
    /// creating its first conversation for the selected driver.
    pub(super) fn open_project(
        &mut self,
        project: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.begin_navigation(cx) {
            return;
        }
        let navigation = self.navigation_generation;
        let Some(project) = self.visit_project(&project, cx) else {
            return;
        };
        self.session_list.collapsed.remove(&project);
        let agent = self.windows.new_chat_agent();
        if agent == AgentKind::Codex {
            if let Some(key) = self.last_project_chat_for(&project, agent, cx) {
                return self.open_chat(key, project_open(), window, cx);
            }
        }
        self.request_project_catalog(project, agent, navigation, window, cx);
    }

    /// Retry only the catalog read, preserving the user's original destination
    /// and driver. Starting navigation again would supersede a newer intention.
    fn request_project_catalog(
        &mut self,
        project: PathBuf,
        agent: AgentKind,
        navigation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let epoch = self.session_catalog_epoch;
        if agent == AgentKind::Codex {
            // The reader may only stop once it finds an eligible root.
            let excluded = Arc::new(self.codex_project_exclusions(cx));
            let read_excluded = Arc::clone(&excluded);
            return self.call_codex_in(
                window,
                cx,
                move |service| {
                    let summaries =
                        service.list_until_main(&project, |id| !read_excluded.contains(id))?;
                    Ok((summaries, project))
                },
                move |this, (summaries, project), window, cx| {
                    let current = navigation == this.navigation_generation;
                    if epoch != this.session_catalog_epoch
                        || (current && *excluded != this.codex_project_exclusions(cx))
                    {
                        // A local archive change can invalidate the stopping
                        // point without changing the server catalog epoch.
                        if current {
                            this.request_project_catalog(project, agent, navigation, window, cx);
                        }
                        return;
                    }
                    if !summaries.is_empty() {
                        merge_project_codex_rows(this.sessions.make_mut(), summaries);
                    }
                    this.finish_project_navigation(
                        project,
                        AgentKind::Codex,
                        navigation,
                        window,
                        cx,
                    );
                },
            );
        }
        self.call_in(
            window,
            cx,
            |api| api.sessions(),
            move |this, sessions, window, cx| {
                if epoch != this.session_catalog_epoch {
                    if navigation == this.navigation_generation {
                        this.request_project_catalog(project, agent, navigation, window, cx);
                    }
                    return;
                }
                this.set_sessions(sessions, cx);
                this.finish_project_navigation(project, AgentKind::Proteus, navigation, window, cx);
            },
        );
    }

    /// Admitted catalog data may arrive after any later destination. It is still
    /// useful metadata, but only the surviving intention can select a workspace.
    pub(super) fn finish_project_navigation(
        &mut self,
        project: PathBuf,
        agent: AgentKind,
        navigation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.navigation_generation != navigation {
            return;
        }
        if let Some(key) = self.last_project_chat_for(&project, agent, cx) {
            self.open_chat(key, project_open(), window, cx);
        } else if agent == AgentKind::Codex {
            self.new_codex(project, None, window, cx);
        } else {
            self.new_chat_in_for_agent(project, agent, window, cx);
        }
    }

    /// Reuse a blank chat in the same project. Another project gets its own
    /// area: even a message-empty chat may own files and a live terminal.
    pub(super) fn new_chat_in(
        &mut self,
        project: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let agent = self.windows.new_chat_agent();
        self.new_chat_in_for_agent(project, agent, window, cx);
    }

    /// Keep the driver selected by the chooser or shown in the project menu.
    pub(super) fn new_chat_in_for_agent(
        &mut self,
        project: PathBuf,
        agent: AgentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.begin_navigation(cx) {
            return;
        }
        let Some(project) = self.visit_project(&project, cx) else {
            return;
        };
        if let Some(chat) = self.active_chat_view()
            && let Some(key) = self.active_chat_key()
            && AgentKind::for_key(&key) == agent
            && project_chat_available(&key, &prefs::current(cx).sessions, &self.deleting_sessions)
            && chat.read(cx).is_blank(cx)
            && self.project_for_key(Some(&key)) == project
        {
            return self.focus_active_chat(window, cx);
        }
        if agent == AgentKind::Codex {
            return self.new_codex(project, None, window, cx);
        }
        if project == self.workspace_path {
            return self.start_chat(None, None, window, cx);
        }
        // Inherit from the same main chat folder navigation picks, including ties.
        let source = match self.last_project_chat_for(&project, AgentKind::Proteus, cx) {
            Some(ChatKey::Proteus(path)) => Some(path),
            _ => None,
        };
        self.start_chat(source, Some(project), window, cx)
    }

    /// Opens a new session with the settings of `source`, or of the server
    /// when there is none, in `workspace` or the source's folder. Existing
    /// areas are retained regardless of how many messages they contain.
    fn start_chat(
        &mut self,
        source: Option<PathBuf>,
        workspace: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.begin_navigation(cx) {
            return;
        }
        let creation = self.begin_chat_creation();
        self.call_in(
            window,
            cx,
            move |api| {
                if let Some(source) = &source {
                    api.resume(source)?;
                }
                api.new_session(source.as_deref(), workspace.as_deref())
            },
            move |this, opened, window, cx| {
                this.accept_created_chat(&creation, opened, None, window, cx);
            },
        );
    }
}

fn project_open() -> super::extensions::OpenDocument {
    super::extensions::OpenDocument {
        preview: false,
        focus: true,
    }
}

fn session_project<'a>(
    sessions: &'a [ConversationSummary],
    key: Option<&ChatKey>,
) -> Option<&'a Path> {
    let key = key?;
    let summary = sessions.iter().find(|summary| &summary.key == key)?;
    Some(&summary.workspace_path)
}

/// Project navigation refreshes existing rows in place. A newly discovered
/// or relocated session uses the position of its last record in the page.
fn merge_project_codex_rows(
    sessions: &mut Vec<ConversationSummary>,
    incoming: Vec<crate::agents::codex::Summary>,
) {
    if incoming.is_empty() {
        return;
    }
    let winners = crate::agents::codex::last_catalog_rows(&incoming);
    #[derive(Clone, Copy)]
    enum Target {
        Superseded,
        Append,
        Replace(usize),
    }
    let mut targets = vec![Target::Superseded; incoming.len()];
    for &index in winners.values() {
        targets[index] = Target::Append;
    }
    let mut retained = 0;
    sessions.retain(|old| {
        if let ChatKey::Codex(id) = &old.key
            && let Some(&i) = winners.get(id.as_str())
        {
            if !matches!(targets[i], Target::Append) || old.workspace_path != incoming[i].cwd {
                return false;
            }
            targets[i] = Target::Replace(retained);
        }
        retained += 1;
        true
    });
    drop(winners);
    for (row, slot) in incoming.into_iter().zip(targets) {
        match slot {
            Target::Superseded => (),
            Target::Append => sessions.push(crate::conversations::from_codex_owned(row)),
            Target::Replace(i) => sessions[i] = crate::conversations::from_codex_owned(row),
        }
    }
}

fn project_chats<'a>(
    sessions: &'a [ConversationSummary],
    project: &'a Path,
    agent: AgentKind,
    marks: &'a crate::sessions::SessionMarks,
    deleting: &'a PendingDeletes,
) -> impl Iterator<Item = &'a ConversationSummary> {
    sessions.iter().filter(move |row| {
        row.workspace_path == project
            && row.parent.is_none()
            && AgentKind::for_key(&row.key) == agent
            && project_chat_available(&row.key, marks, deleting)
    })
}

fn project_chat_available(
    key: &ChatKey,
    marks: &crate::sessions::SessionMarks,
    deleting: &PendingDeletes,
) -> bool {
    !deleting.contains(key) && !marks.get_ref(key).is_some_and(|mark| mark.archived)
}

fn last_project_candidate<'a>(
    rows: impl Iterator<Item = &'a ConversationSummary>,
) -> Option<ChatKey> {
    // Refreshes may reorder equal timestamps; choose the same chat on every
    // implicit project entry point regardless of list order.
    rows.max_by_key(|row| (row.updated_at_ms, &row.key))
        .map(|row| row.key.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::SessionMarks;

    fn latest(
        sessions: &[ConversationSummary],
        project: &Path,
        agent: AgentKind,
    ) -> Option<ChatKey> {
        last_project_candidate(project_chats(
            sessions,
            project,
            agent,
            &SessionMarks::default(),
            &PendingDeletes::default(),
        ))
    }

    fn summary(
        key: ChatKey,
        project: &str,
        updated: u64,
        parent: Option<ChatKey>,
    ) -> ConversationSummary {
        ConversationSummary {
            key,
            proteus_session_id: None,
            parent,
            workspace_path: project.into(),
            updated_at_ms: Some(updated),
            message_count: 1,
            preview: None,
            activity: None,
        }
    }

    #[::core::prelude::v1::test]
    fn catalog_project_uses_each_drivers_child_folder_or_none() {
        let core = ChatKey::Proteus("/child".into());
        let codex = ChatKey::Codex("opaque:child".into());
        let sessions = [
            summary(
                core.clone(),
                "/core-worktree",
                1,
                Some(ChatKey::Proteus("/main".into())),
            ),
            summary(
                codex.clone(),
                "/codex-worktree",
                1,
                Some(ChatKey::Codex("opaque:main".into())),
            ),
        ];
        assert_eq!(
            session_project(&sessions, Some(&core)),
            Some(Path::new("/core-worktree"))
        );
        assert_eq!(
            session_project(&sessions, Some(&codex)),
            Some(Path::new("/codex-worktree"))
        );
        assert_eq!(
            session_project(&sessions, Some(&ChatKey::Codex("unknown".into()))),
            None
        );
        assert_eq!(session_project(&sessions, None), None);
    }

    #[::core::prelude::v1::test]
    fn folder_lands_in_latest_main_chat_of_selected_driver_instead_of_newer_child() {
        let core = ChatKey::Proteus("/core".into());
        let codex = ChatKey::Codex("opaque:main".into());
        let sessions = [
            summary(core.clone(), "/project", 10, None),
            summary(ChatKey::Codex("opaque:old".into()), "/project", 5, None),
            summary(codex.clone(), "/project", 20, None),
            summary(
                ChatKey::Codex("opaque:child".into()),
                "/project",
                30,
                Some(codex.clone()),
            ),
            summary(
                ChatKey::Codex("opaque:other".into()),
                "/elsewhere",
                40,
                None,
            ),
        ];
        assert_eq!(
            latest(&sessions, Path::new("/project"), AgentKind::Proteus),
            Some(core)
        );
        assert_eq!(
            latest(&sessions, Path::new("/project"), AgentKind::Codex),
            Some(codex)
        );
        assert_eq!(
            latest(&sessions, Path::new("/missing"), AgentKind::Codex),
            None
        );
    }

    #[::core::prelude::v1::test]
    fn project_menu_ignores_experimental_chats_and_breaks_ties_stably() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        let window = app.add_empty_window();
        window.update(|window, cx| {
            let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
            let project = Path::new("/project");
            let core = ChatKey::Proteus("/core".into());
            let codex = ChatKey::Codex("opaque:main".into());
            let archived = ChatKey::Proteus("/archived".into());
            let other = ChatKey::Proteus("/other-root".into());
            let deleting = ChatKey::Proteus("/deleting".into());
            prefs::update(cx, |prefs| {
                prefs.preferred_agent = AgentKind::Codex;
                prefs.sessions.set_pinned(&codex, true);
                prefs.sessions.set_archived(&archived, true);
            });
            workspace.update(cx, |this, cx| {
                this.sessions = vec![
                    summary(core.clone(), "/project", 1, None),
                    summary(codex.clone(), "/project", 12, None),
                    summary(other.clone(), "/project", 2, None),
                    summary(ChatKey::Proteus("/also".into()), "/project", 2, None),
                    summary(archived.clone(), "/project", 3, None),
                    summary(deleting.clone(), "/project", 4, None),
                    summary(
                        ChatKey::Proteus("/child".into()),
                        "/project",
                        5,
                        Some(archived),
                    ),
                    summary(ChatKey::Proteus("/other".into()), "/other", 6, None),
                ]
                .into();
                this.deleting_sessions.insert(deleting).unwrap();
                assert_eq!(this.last_project_chat(project, cx), Some(other.clone()));
                this.sessions.make_mut().reverse();
                assert_eq!(this.last_project_chat(project, cx), Some(other));
                this.sessions
                    .make_mut()
                    .retain(|row| row.updated_at_ms != Some(2));
                assert_eq!(this.last_project_chat(project, cx), Some(core.clone()));
                this.deleting_sessions.insert(core).unwrap();
                assert_eq!(this.last_project_chat(project, cx), None);
            });
        });
    }

    #[::core::prelude::v1::test]
    fn project_catalog_uses_last_occurrence_but_selection_breaks_timestamp_ties_by_id() {
        use crate::agents::codex::Summary;

        let make = |id: &str, title: &str| Summary {
            id: id.into(),
            title: title.into(),
            cwd: "/project".into(),
            updated_at: 7,
            ..Summary::default()
        };
        let a = ChatKey::Codex("a".into());
        let b = ChatKey::Codex("b".into());
        let untouched = [
            summary(ChatKey::Proteus("a".into()), "/project", 9, None),
            summary(ChatKey::Codex("c".into()), "/other", 8, None),
        ];
        let old_a = summary(a.clone(), "/old", 10, None);
        let mut sessions = vec![
            old_a.clone(),
            untouched[0].clone(),
            untouched[1].clone(),
            old_a,
        ];
        let initial = sessions.clone();
        merge_project_codex_rows(&mut sessions, vec![]);
        assert_eq!(sessions, initial);

        merge_project_codex_rows(
            &mut sessions,
            vec![make("a", "stale"), make("b", "other"), make("a", "final")],
        );
        assert_eq!(sessions[..2], untouched);
        assert_eq!(sessions[2].key, b);
        assert_eq!(sessions[3].key, a);
        assert_eq!(sessions[3].preview.as_deref(), Some("final"));
        merge_project_codex_rows(&mut sessions, vec![make("a", "next"), make("b", "earlier")]);
        assert_eq!(sessions[..2], untouched);
        assert_eq!(sessions[2].key, b);
        assert_eq!(sessions[3].key, a);
        assert_eq!(sessions[3].preview.as_deref(), Some("next"));
        assert_eq!(
            latest(&sessions, Path::new("/project"), AgentKind::Codex),
            Some(b)
        );
    }
}
