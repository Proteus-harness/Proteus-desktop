//! Mobile views use the same Core as this group of desktop windows. Only
//! sessions advertised by that server and drafts created here can be addressed.
//! Connection strings, arbitrary paths, config and model credentials have no RPC.
mod children;
mod details;
mod files;
mod options;
mod projection;
mod projects;
mod quota;

use crate::api::Api;
use proteus_contracts::{
    app_protocol::{AppSessionActivity, http::SendRequest},
    contracts::{ApprovalCacheScope, UserInputAnswer, UserInputRequest, UserInputResponse},
};
use proteus_remote::{
    Ack, Action, ActionId, Backend, Chat, Error, Folders, Permit, QueueOp, Updates,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Mutex,
};
use uuid::Uuid;

pub(in crate::ui) struct Chats {
    api: Api,
    project: PathBuf,
    catalog: Mutex<Catalog>,
    refresh: async_channel::Sender<Option<PathBuf>>,
    local_files: bool,
    browser: Mutex<projects::Browser>,
    tools: details::Registry,
    quotas: quota::Cache,
}

#[derive(Default)]
struct Catalog {
    profile: [u8; 32],
    sessions: HashMap<PathBuf, Address>,
    projects: HashMap<PathBuf, Uuid>,
}

impl Catalog {
    fn identify(&mut self, workspace: &Path, preferred: Option<Uuid>) -> Uuid {
        *self
            .projects
            .entry(workspace.to_owned())
            .or_insert_with(|| preferred.unwrap_or_else(Uuid::new_v4))
    }

    fn address(
        &mut self,
        dir: PathBuf,
        workspace: impl Into<PathBuf>,
        project: Uuid,
        draft: bool,
    ) -> &mut Address {
        self.sessions.entry(dir).or_insert_with_key(|dir| Address {
            workspace: workspace.into(),
            project,
            id: chat_id(&self.profile, dir),
            title: "Новый чат".into(),
            draft,
        })
    }

    fn workspace(&self, project: Uuid) -> Result<PathBuf, Error> {
        self.projects
            .iter()
            .find_map(|(dir, id)| (*id == project).then(|| dir.clone()))
            .ok_or(Error::NotFound)
    }
}

#[derive(Clone)]
struct Address {
    workspace: PathBuf,
    project: Uuid,
    id: String,
    title: String,
    draft: bool,
}

impl Address {
    fn card(
        &self,
        workspace: &Path,
        activity: Option<&AppSessionActivity>,
        updated: Option<u64>,
    ) -> Chat {
        Chat {
            id: self.id.clone(),
            title: self.title.clone(),
            workspace: folder(workspace),
            project: self.project,
            running: activity.is_some_and(|a| a.running_runs > 0),
            pending: activity.map_or(0, |a| a.pending_approvals + a.pending_user_inputs),
            updated_at_ms: updated.unwrap_or_default(),
        }
    }
}

// A reconnect can match a persisted selection after a Desktop restart. The
// digest is never used to grant access: resolve() still requires a live entry.
fn chat_id(profile: &[u8; 32], session_dir: &Path) -> String {
    let hash = Sha256::new()
        .chain_update(b"proteus-phone-chat-v1\0")
        .chain_update(profile)
        .chain_update(session_dir.as_os_str().as_encoded_bytes())
        .finalize();
    uuid::Builder::from_custom_bytes(hash[..16].try_into().unwrap())
        .into_uuid()
        .to_string()
}

impl Chats {
    pub(in crate::ui) fn new(
        api: Api,
        project: PathBuf,
        refresh: async_channel::Sender<Option<PathBuf>>,
        local_files: bool,
        profile: [u8; 32],
    ) -> Self {
        Self {
            api,
            project,
            catalog: Mutex::new(Catalog {
                profile,
                ..Catalog::default()
            }),
            refresh,
            local_files,
            browser: Mutex::default(),
            tools: Default::default(),
            quotas: Default::default(),
        }
    }

    fn resolve(&self, id: &str) -> Result<(PathBuf, Address), Error> {
        self.catalog
            .lock()
            .unwrap()
            .sessions
            .iter()
            .find(|(_, item)| item.id == id)
            .map(|(dir, item)| (dir.clone(), item.clone()))
            .ok_or(Error::NotFound)
    }

    fn notify(&self) {
        // One pending refresh is enough. This never changes the desktop's focus.
        let _ = self.refresh.try_send(None);
    }

    fn new_chat(
        &self,
        permit: &Permit,
        workspace: PathBuf,
        project: Option<Uuid>,
    ) -> Result<Ack, Error> {
        permit.check()?;
        let opened = self
            .api
            .new_session(None, Some(&workspace))
            .map_err(|_| Error::Unavailable)?;
        let mut catalog = self.catalog.lock().unwrap();
        let project = catalog.identify(&workspace, project);
        let entry = catalog.address(opened.session_dir, workspace, project, true);
        Ok(Ack::Created {
            chat: entry.id.clone(),
        })
    }
}

fn title(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(128).collect())
}

fn folder(dir: &Path) -> String {
    dir.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .take(128)
        .collect()
}

impl Backend for Chats {
    fn history(
        &self,
        chat: &str,
        cursor: proteus_remote::HistoryCursor,
    ) -> Result<proteus_remote::HistoryPage, Error> {
        let (dir, _) = self.resolve(chat)?;
        let (mut page, offers) = match self.tools.history(chat, cursor)? {
            projection::Source::Loaded(page, offers) => (page, offers),
            projection::Source::Archive(at, context, summaries) => {
                let page = self
                    .api
                    .mobile_archive_page(&dir, &at)
                    .map_err(|_| Error::Unavailable)?;
                projection::archived(page, &at, cursor, &context, summaries)?
            }
        };
        self.tools.with_children(chat, cursor.watch, |links| {
            links.expose(cursor.watch, offers, &mut page.messages);
            Ok(page)
        })
    }

    fn child(
        &self,
        chat: &str,
        watch: Uuid,
        id: Uuid,
        before: Option<usize>,
    ) -> Result<proteus_remote::ChildPage, Error> {
        self.read_child(chat, watch, id, before)
    }

    fn tool_detail(
        &self,
        chat: &str,
        watch: Uuid,
        row: &str,
    ) -> Result<proteus_remote::ToolDetail, Error> {
        self.resolve(chat)?;
        self.tools.read(chat, watch, row)
    }

    fn supports_folders(&self) -> bool {
        self.local_files
    }

    fn supports_create_project(&self) -> bool {
        self.local_files
    }

    fn folders(&self, parent: Option<Uuid>) -> Result<Folders, Error> {
        self.browse(parent)
    }

    fn options(&self, chat: &str) -> Result<Vec<proteus_remote::Setting>, Error> {
        self.read_options(chat)
    }

    fn list(&self) -> Result<Vec<Chat>, Error> {
        let rows = self.api.sessions().map_err(|_| Error::Unavailable)?;
        let mut items = self.catalog.lock().unwrap();
        let mut seen = HashSet::new();
        let mut chats = Vec::new();
        for session in rows {
            if session.parent_session_id.is_some() {
                continue;
            }
            let workspace = &session.workspace_path;
            let project = items.identify(workspace, None);
            let item = items.address(session.session_dir, workspace, project, false);
            if !seen.insert(item.id.clone()) {
                continue;
            }
            if item.project != project {
                // A reassigned session belongs to its newly reported workspace.
                item.project = project;
                item.workspace.clone_from(workspace);
            }
            item.draft = false;
            if let Some(first) = session.preview.as_deref().and_then(title) {
                item.title = first;
            }
            chats.push(item.card(workspace, session.activity.as_ref(), session.updated_at_ms));
        }
        items
            .sessions
            .retain(|_, entry| entry.draft || seen.contains(&entry.id));
        let mut live_projects = HashSet::new();
        for item in items.sessions.values() {
            live_projects.insert(item.project);
            if item.draft {
                chats.push(item.card(&item.workspace, None, None));
            }
        }
        items.projects.retain(|_, id| live_projects.contains(id));
        chats.sort_by_key(|item| std::cmp::Reverse(item.updated_at_ms));
        Ok(chats)
    }

    fn watch(&self, chat: String, updates: Updates) -> Result<(), Error> {
        let (dir, item) = self.resolve(&chat)?;
        if !updates.active() {
            return Ok(());
        }
        // A cold chat has no live stream until Core admits the resume.
        if !item.draft {
            let opened = self.api.resume(&dir).map_err(|_| Error::Unavailable)?;
            if opened.session_dir != dir {
                return Err(Error::Stale);
            }
        }
        if !updates.active() {
            return Ok(());
        }
        let tools = self.tools.watch_with_summaries(&chat, updates.summaries());
        projection::follow(&self.api, dir, item, updates, &tools, &self.quotas)
    }

    fn execute(&self, permit: &Permit, id: ActionId, action: Action) -> Result<Ack, Error> {
        permit.check()?;
        match action {
            Action::New { project } => {
                let workspace = match project {
                    Some(id) => self.select_project(id)?,
                    None => self.project.clone(),
                };
                return self.new_chat(permit, workspace, project);
            }
            Action::CreateProject { parent, name } => {
                let workspace = self.create_folder(parent, &name, || permit.check())?;
                return self
                    .new_chat(permit, workspace, None)
                    .map_err(|err| match err {
                        Error::Unavailable => Error::FolderCreated,
                        other => other,
                    });
            }
            Action::SetOption {
                chat,
                setting,
                value,
            } => {
                self.set_option(permit, chat, setting, value)?;
            }
            Action::Send { chat, text, files } => {
                let (dir, item) = self.resolve(&chat)?;
                permit.check()?;
                let (text, images) =
                    files::prepare(&item.workspace, self.local_files, text, files)?;
                permit.check()?;
                let request = SendRequest {
                    id: Some(format!("phone-{id}")),
                    text,
                    session_dir: dir.clone(),
                    images,
                    options: Default::default(),
                };
                self.api.send(&request).map_err(|_| Error::Unavailable)?;
                self.api.finish_session_draft(&dir);
                if let Some(address) = self.catalog.lock().unwrap().sessions.get_mut(&dir)
                    && address.draft
                    && let Some(first) = title(&request.text)
                {
                    address.title = first;
                }
            }
            Action::Queue {
                chat,
                message_id,
                command,
            } => {
                let (dir, _) = self.resolve(&chat)?;
                let pending = self.api.pending(&dir).map_err(|_| Error::Unavailable)?;
                let item = pending
                    .queued_user_messages
                    .iter()
                    .find(|row| row.message_id == message_id)
                    .ok_or(Error::Stale)?;
                match command {
                    QueueOp::Resend if !item.retained => return Err(Error::Stale),
                    QueueOp::Edit { bytes } if !projection::queue_control(item, bytes).editable => {
                        return Err(Error::Unsupported);
                    }
                    _ => {}
                }
                permit.check()?;
                // Core arbitrates consumption. A missing HTTP acknowledgement is
                // not proof that the message is still queued: allow recovery.
                match command {
                    QueueOp::Resend => self.api.resend_queued(&dir, message_id),
                    QueueOp::Edit { .. } | QueueOp::Discard => {
                        self.api.delete_queued(&dir, message_id)
                    }
                }
                .map_err(|_| Error::Unavailable)?;
            }
            Action::Cancel { chat, run_id } => {
                let (dir, _) = self.resolve(&chat)?;
                permit.check()?;
                self.api.cancel(&dir, &run_id).map_err(|_| Error::Stale)?;
            }
            Action::Approve {
                chat,
                request_id,
                approved,
            } => {
                let (dir, _) = self.resolve(&chat)?;
                let pending = self.api.pending(&dir).map_err(|_| Error::Unavailable)?;
                let request = pending
                    .approvals
                    .iter()
                    .find(|a| a.approval_id == request_id)
                    .ok_or(Error::Stale)?;
                // Approval must always refer to a complete request the user can inspect.
                if projection::approval(request).is_none() {
                    return Err(Error::Unsupported);
                }
                permit.check()?;
                self.api
                    .approve(&dir, &request_id, approved, ApprovalCacheScope::None)
                    .map_err(|_| Error::Stale)?;
            }
            Action::Answer {
                chat,
                request_id,
                answers,
            } => {
                let (dir, _) = self.resolve(&chat)?;
                let pending = self.api.pending(&dir).map_err(|_| Error::Unavailable)?;
                let request = pending
                    .user_inputs
                    .iter()
                    .find(|q| q.request_id == request_id)
                    .ok_or(Error::Stale)?;
                let response = validate_answers(request, answers)?;
                permit.check()?;
                self.api
                    .answer_user_input(&dir, &request_id, response)
                    .map_err(|_| Error::Stale)?;
            }
        }
        self.notify();
        Ok(Ack::Ok)
    }
}

fn validate_answers(
    request: &UserInputRequest,
    mut values: BTreeMap<String, Vec<String>>,
) -> Result<UserInputResponse, Error> {
    if projection::input(request).is_none() {
        return Err(Error::Unsupported);
    }
    if values.len() != request.questions.len() {
        return Err(Error::Invalid);
    }
    let mut answers = HashMap::new();
    for question in &request.questions {
        let answer = values.remove(&question.id).ok_or(Error::Invalid)?;
        if answer.is_empty()
            || (!question.multi_select && answer.len() != 1)
            || answer.iter().any(|item| {
                item.trim().is_empty()
                    || (!question.is_other
                        && !question.options.is_empty()
                        && !question.options.iter().any(|option| option.label == *item))
            })
            || answer.iter().collect::<HashSet<_>>().len() != answer.len()
        {
            return Err(Error::Invalid);
        }
        answers.insert(question.id.clone(), UserInputAnswer::new(answer));
    }
    Ok(UserInputResponse::new(answers))
}

#[cfg(test)]
mod project_tests {
    use super::*;

    #[test]
    fn same_session_retains_its_opaque_id_only_within_the_profile() {
        let session = Path::new("/private/draft/session");
        let id = chat_id(&[1; 32], session);
        assert!(Uuid::parse_str(&id).is_ok());
        assert_eq!(id, chat_id(&[1; 32], session));
        assert_ne!(id, chat_id(&[2; 32], session));
        assert_ne!(id, chat_id(&[1; 32], Path::new("/other/session")));
    }

    #[test]
    fn same_name_projects_have_distinct_ids_bound_to_one_service() {
        let mut catalog = Catalog::default();
        let one = Path::new("/mock/one/demo");
        let two = Path::new("/mock/two/demo");
        let left = catalog.identify(one, None);
        let right = catalog.identify(two, None);
        assert_ne!(left, right);
        assert_eq!(left, catalog.identify(one, None));
        assert_eq!(catalog.workspace(left).unwrap(), one);
        assert_eq!(catalog.workspace(right).unwrap(), two);
        assert!(matches!(
            Catalog::default().workspace(left),
            Err(Error::NotFound)
        ));
    }
}
