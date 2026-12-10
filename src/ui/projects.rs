//! Project navigation used by the sessions sidebar and folder launcher.
//! A new chat inherits the latest session settings for its chosen project.

use super::{prefs, workspace::Workspace};
use crate::conversations::{AgentKind, ConversationSummary};
use crate::tabs::{self, ChatKey};
use gpui_kit::*;
use std::collections::HashMap;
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

    /// Open a project's latest main conversation without replacing the
    /// shared backend or disturbing running chats in other projects.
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
        let project = match project.canonicalize() {
            Ok(path) if path.is_dir() => path,
            _ => {
                prefs::update(cx, |prefs| prefs.recent.forget(&project));
                return self.report(format!("Папка недоступна: {}", project.display()), cx);
            }
        };
        prefs::update(cx, |prefs| prefs.recent.touch(&project));
        self.session_list.collapsed.remove(&project);
        let agent = prefs::current(cx).preferred_agent;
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
            let listed_project = project.clone();
            return self.call_codex_in(
                window,
                cx,
                move |service| Ok(service.list_until_main(&listed_project)?),
                move |this, summaries, window, cx| {
                    if epoch != this.session_catalog_epoch {
                        if navigation == this.navigation_generation {
                            this.request_project_catalog(project, agent, navigation, window, cx);
                        }
                        return;
                    }
                    merge_project_codex_rows(&mut this.sessions, &summaries);
                    drop(summaries);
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

    /// Project of the chat shown by `chat`; the server's folder until the
    /// session list knows it.
    fn chat_project(&self, chat: EntityId) -> PathBuf {
        let key = self
            .chats
            .iter()
            .find(|(_, open)| open.view.entity_id() == chat)
            .and_then(|(tab, _)| tabs::chat_key(tab));
        self.project_for_key(key.as_ref()).to_path_buf()
    }

    /// Reuse a blank chat in the same project. Another project gets its own
    /// area: even a message-empty chat may own files and a live terminal.
    pub(super) fn new_chat_in(
        &mut self,
        project: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let agent = prefs::current(cx).preferred_agent;
        self.new_chat_in_for_agent(project, agent, window, cx);
    }

    /// A chooser already selected its agent before waiting for the catalog.
    fn new_chat_in_for_agent(
        &mut self,
        project: PathBuf,
        agent: AgentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.begin_navigation(cx) {
            return;
        }
        let project = match project.canonicalize() {
            Ok(path) if path.is_dir() => path,
            _ => {
                prefs::update(cx, |prefs| prefs.recent.forget(&project));
                let message = format!("Папка недоступна: {}", project.display());
                return self.report(message, cx);
            }
        };
        prefs::update(cx, |prefs| prefs.recent.touch(&project));
        let blank = self.active_chat_view().and_then(|chat| {
            let key = self.active_chat_key()?;
            (AgentKind::for_key(&key) == agent && chat.read(cx).is_blank(cx))
                .then(|| (chat.entity_id(), key))
        });
        if let Some((chat, _)) = &blank
            && self.chat_project(*chat) == project
        {
            return self.focus_active_chat(window, cx);
        }
        if agent == AgentKind::Codex {
            return self.new_codex(project, None, window, cx);
        }
        if project == self.workspace_path {
            return self.start_chat(None, None, window, cx);
        }
        let source = self
            .sessions
            .iter()
            .filter(|summary| {
                summary.workspace_path == project
                    && summary.parent.is_none()
                    && matches!(summary.key, ChatKey::Proteus(_))
            })
            .max_by_key(|summary| summary.updated_at_ms)
            .and_then(|summary| summary.key.proteus_dir().map(Path::to_path_buf));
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
        let requested = self.layout.clone();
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
                this.session_projects
                    .insert(opened.session_dir.clone(), opened.workspace_path);
                if this.finish_chat_creation(&creation, &requested) {
                    this.add_chat(opened.session_dir, None, window, cx);
                }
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
    incoming: &[crate::agents::codex::Summary],
) {
    // For a handful of rows, direct ID comparisons are cheaper than a map.
    if incoming.len() <= 4 {
        for row in incoming {
            sessions.retain(|old| !matches!(&old.key, ChatKey::Codex(id) if *id == row.id));
            sessions.push(crate::conversations::from_codex(row));
        }
        return;
    }
    let positions: HashMap<_, _> = incoming
        .iter()
        .enumerate()
        .map(|(index, row)| (row.id.as_str(), index))
        .collect();
    sessions.retain(
        |row| !matches!(&row.key, ChatKey::Codex(id) if positions.contains_key(id.as_str())),
    );
    sessions.extend(incoming.iter().enumerate().filter_map(|(index, row)| {
        (positions[row.id.as_str()] == index).then(|| crate::conversations::from_codex(row))
    }));
}

/// Folder navigation chooses a main conversation belonging to the requested
/// driver, never a newer implementation subagent or another driver's chat.
fn latest_main_session(
    sessions: &[ConversationSummary],
    project: &Path,
    agent: AgentKind,
) -> Option<ChatKey> {
    sessions
        .iter()
        .filter(|summary| {
            summary.workspace_path == project
                && summary.parent.is_none()
                && AgentKind::for_key(&summary.key) == agent
        })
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
        merge_project_codex_rows(&mut sessions, &[]);
        assert_eq!(sessions, initial);

        merge_project_codex_rows(
            &mut sessions,
            &[make("a", "stale"), make("b", "other"), make("a", "final")],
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
