//! Project navigation used by the sessions sidebar and folder launcher.
//! A new chat inherits the latest session settings for its chosen project.

use super::{prefs, workspace::Workspace};
use crate::conversations::{AgentKind, ConversationSummary};
use crate::tabs::ChatKey;
use gpui_kit::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

impl Workspace {
    /// Document and panel extensions follow the selected conversation's
    /// folder; the backend/profile launch folder remains immutable.
    pub(super) fn project_for_key(&self, key: Option<&ChatKey>) -> &Path {
        key.and_then(ChatKey::proteus_dir)
            .and_then(|dir| self.session_projects.get(dir))
            .map(PathBuf::as_path)
            .unwrap_or_else(|| session_project(&self.sessions, key, &self.workspace_path))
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

    /// Directly opening a saved tab restores its original driver. A folder
    /// action, however, must not implicitly opt in to the external agent.
    fn available_project_chats<'a>(
        &'a self,
        project: &'a Path,
        cx: &'a App,
    ) -> impl Iterator<Item = &'a ConversationSummary> {
        let marks = &prefs::current(cx).sessions;
        let agent = self.windows.new_chat_agent();
        project_roots(&self.sessions, project).filter(move |row| {
            AgentKind::for_key(&row.key) == agent
                && !self.deleting_sessions.contains(&row.key)
                && !marks.get_ref(&row.key).is_some_and(|mark| mark.archived)
        })
    }

    pub(super) fn last_project_chat(&self, project: &Path, cx: &App) -> Option<ChatKey> {
        // Catalog refreshes can reorder equal timestamps. Keep the menu's
        // destination stable across refreshes and manual sidebar sorting.
        self.available_project_chats(project, cx)
            .max_by_key(|row| (row.updated_at_ms, &row.key))
            .map(|row| row.key.clone())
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
            .available_project_chats(project, cx)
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
            if let Some(key) = latest_main_session(&self.sessions, &project, agent) {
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
            return self.call_codex_in(
                window,
                cx,
                move |service| Ok((service.list_until_main(&project)?, project)),
                move |this, (summaries, project), window, cx| {
                    if epoch != this.session_catalog_epoch {
                        if navigation == this.navigation_generation {
                            this.request_project_catalog(project, agent, navigation, window, cx);
                        }
                        return;
                    }
                    merge_project_codex_rows(&mut this.sessions, summaries);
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
        if let Some(key) = latest_main_session(&self.sessions, &project, agent) {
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
        let source = match latest_main_session(&self.sessions, &project, AgentKind::Proteus) {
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
    fallback: &'a Path,
) -> &'a Path {
    key.and_then(|key| sessions.iter().find(|summary| &summary.key == key))
        .map(|summary| summary.workspace_path.as_path())
        .unwrap_or(fallback)
}

/// Project navigation moves received rows to the end. Repeated IDs use the
/// last record and its position, unlike regular sidebar metadata refresh.
fn merge_project_codex_rows(
    sessions: &mut Vec<ConversationSummary>,
    incoming: Vec<crate::agents::codex::Summary>,
) {
    // For a handful of rows, direct ID comparisons are cheaper than an index.
    if incoming.len() <= 4 {
        for row in incoming {
            sessions.retain(|old| !matches!(&old.key, ChatKey::Codex(id) if *id == row.id));
            sessions.push(crate::conversations::from_codex_owned(row));
        }
        return;
    }
    // Mark the last occurrence, then release the borrowed IDs before moving
    // the surviving summaries. The last occurrence also owns the row's order.
    let mut seen = HashSet::with_capacity(incoming.len());
    let mut keep = vec![false; incoming.len()];
    for (i, row) in incoming.iter().enumerate().rev() {
        keep[i] = seen.insert(row.id.as_str());
    }
    sessions.retain(|row| !matches!(&row.key, ChatKey::Codex(id) if seen.contains(id.as_str())));
    drop(seen);
    sessions.extend(
        incoming
            .into_iter()
            .zip(keep)
            .filter_map(|(row, keep)| keep.then(|| crate::conversations::from_codex_owned(row))),
    );
}

fn project_roots<'a>(
    sessions: &'a [ConversationSummary],
    project: &'a Path,
) -> impl Iterator<Item = &'a ConversationSummary> {
    sessions
        .iter()
        .filter(move |summary| summary.workspace_path == project && summary.parent.is_none())
}

/// Folder navigation chooses a main conversation belonging to the requested
/// driver, never a newer implementation subagent or another driver's chat.
fn latest_main_session(
    sessions: &[ConversationSummary],
    project: &Path,
    agent: AgentKind,
) -> Option<ChatKey> {
    project_roots(sessions, project)
        .filter(|summary| AgentKind::for_key(&summary.key) == agent)
        .max_by_key(|summary| summary.updated_at_ms)
        .map(|summary| summary.key.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn project_context_uses_each_drivers_child_folder_and_safe_fallback() {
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
        let fallback = Path::new("/launch");
        assert_eq!(
            session_project(&sessions, Some(&core), fallback),
            Path::new("/core-worktree")
        );
        assert_eq!(
            session_project(&sessions, Some(&codex), fallback),
            Path::new("/codex-worktree")
        );
        assert_eq!(
            session_project(&sessions, Some(&ChatKey::Codex("unknown".into())), fallback),
            fallback
        );
        assert_eq!(session_project(&sessions, None, fallback), fallback);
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
            latest_main_session(&sessions, Path::new("/project"), AgentKind::Proteus),
            Some(core)
        );
        assert_eq!(
            latest_main_session(&sessions, Path::new("/project"), AgentKind::Codex),
            Some(codex)
        );
        assert_eq!(
            latest_main_session(&sessions, Path::new("/missing"), AgentKind::Codex),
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
                ];
                this.deleting_sessions.insert(deleting);
                assert_eq!(this.last_project_chat(project, cx), Some(other.clone()));
                this.sessions.reverse();
                assert_eq!(this.last_project_chat(project, cx), Some(other));
                this.sessions.retain(|row| row.updated_at_ms != Some(2));
                assert_eq!(this.last_project_chat(project, cx), Some(core.clone()));
                this.deleting_sessions.insert(core);
                assert_eq!(this.last_project_chat(project, cx), None);
            });
        });
    }

    #[::core::prelude::v1::test]
    fn project_catalog_uses_last_occurrence_to_resolve_equal_timestamps() {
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
        assert_eq!(
            latest_main_session(&sessions, Path::new("/project"), AgentKind::Codex),
            Some(a)
        );
    }
}
