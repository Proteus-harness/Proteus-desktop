//! Mobile views use the same Core as this group of desktop windows. Only
//! sessions advertised by that server and drafts created here can be addressed.
//! Connection strings, arbitrary paths, config and model credentials have no RPC.
mod children;
mod details;
mod files;
mod options;
mod picker;
pub(in crate::ui) use picker::Request as PickerRequest;
mod projection;
mod projects;
mod quota;
mod volume;

use crate::{
    api::Api,
    conversations::{CatalogRows, ConversationSummary},
    preferences::Preferences,
    sessions::{self, UNTITLED_SESSION},
    tabs::ChatKey,
    ui::{format, prefs::ClientPreferences},
};
use proteus_contracts::{
    app_protocol::{AppSessionSummary, http::SendRequest},
    contracts::{ApprovalCacheScope, UserInputAnswer, UserInputRequest, UserInputResponse},
};
use proteus_remote::{
    Ack, Action, ActionId, Backend, Chat, Error, Folders, Permit, QueueOp, Updates,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use uuid::Uuid;

pub(in crate::ui) struct Chats {
    api: Api,
    project: PathBuf,
    catalog: Mutex<Catalog>,
    titles: Arc<Mutex<DesktopTitles>>,
    refresh: async_channel::Sender<Option<PathBuf>>,
    local_files: bool,
    browser: Mutex<projects::Browser>,
    tools: details::Registry,
    quotas: quota::Cache,
    picker: picker::Bridge,
}

// A single observer per app. Clone the immutable snapshot, never the whole
// catalog on the UI thread. Only the display name of an admitted root is sent.
#[derive(Default)]
struct DesktopTitles {
    prefs: Arc<Preferences>,
    watchers: Vec<async_channel::Sender<()>>,
}

struct TitleBinding {
    titles: Arc<Mutex<DesktopTitles>>,
    _observer: gpui_kit::Subscription,
}

impl gpui_kit::Global for TitleBinding {}

impl DesktopTitles {
    fn watch(&mut self) -> async_channel::Receiver<()> {
        let (tx, rx) = async_channel::bounded(1);
        self.watchers.retain(|tx| !tx.is_closed());
        self.watchers.push(tx);
        rx
    }

    fn changed(&mut self) {
        self.watchers.retain(|tx| {
            let _ = tx.try_send(());
            !tx.is_closed()
        });
    }
}

#[derive(Default)]
struct Catalog {
    profile: [u8; 32],
    sessions: HashMap<PathBuf, Address>,
    projects: HashMap<PathBuf, Uuid>,
    rows: CatalogRows,
    drafts: Vec<PathBuf>,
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
        if draft && !self.sessions.contains_key(&dir) {
            self.drafts.push(dir.clone());
        }
        self.sessions.entry(dir).or_insert_with_key(|dir| Address {
            workspace: workspace.into(),
            project,
            id: chat_id(&self.profile, dir),
            session_id: None,
            preview: None,
            initial: None,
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
    session_id: Option<Uuid>,
    preview: Option<String>,
    initial: Option<String>,
    draft: bool,
}

impl Address {
    fn name(&self, manual: Option<&str>) -> String {
        // SessionMarks::rename already normalizes and caps at 120. Bound
        // legacy/imported values too, without applying the shorter preview cap.
        manual
            .map(|name| format::clip_slice(name, sessions::TITLE_LIMIT))
            .filter(|name| !name.is_empty())
            .or(self.preview.as_deref())
            .or(self.initial.as_deref())
            .unwrap_or(UNTITLED_SESSION)
            .to_owned()
    }

    fn bind(&mut self, session_id: Uuid) -> Result<(), Error> {
        if self.session_id.is_some_and(|id| id != session_id) {
            return Err(Error::Stale);
        }
        self.session_id = Some(session_id);
        Ok(())
    }

    fn confirm(&mut self, first: Option<String>) -> bool {
        if self.preview.is_some() || self.initial.is_some() || first.is_none() {
            return false;
        }
        self.initial = first;
        true
    }

    fn card(&self, row: &sessions::Row<'_>) -> Chat {
        let activity = row.summary.activity.as_ref();
        Chat {
            id: self.id.clone(),
            title: self.name(row.mark.title.as_deref()),
            workspace: folder(&self.workspace),
            project: self.project,
            archived: row.mark.archived,
            running: activity.is_some_and(|a| a.running_runs > 0),
            pending: activity.map_or(0, |a| a.pending_approvals + a.pending_user_inputs),
            updated_at_ms: row.summary.updated_at_ms.unwrap_or_default(),
        }
    }
}

impl Catalog {
    fn refresh_addresses<const REUSE: bool>(&mut self, rows: &mut CatalogRows) {
        let mut last_project: Option<(&std::ffi::OsStr, Uuid)> = None;
        for row in rows.make_mut() {
            let ChatKey::Proteus(dir) = &row.key else {
                continue;
            };
            let workspace = &row.workspace_path;
            let project = match last_project {
                Some((previous, id)) if previous == workspace.as_os_str() => id,
                _ => {
                    let id = self.identify(workspace, None);
                    last_project = Some((workspace.as_os_str(), id));
                    id
                }
            };
            let mut refresh = |item: &mut Address| {
                if item.project != project {
                    item.project = project;
                    item.workspace.clone_from(workspace);
                }
                item.draft = false;
                item.preview = row.preview.take().as_deref().and_then(title);
                if item.preview.is_some()
                    || item.session_id.is_some() && item.session_id != row.proteus_session_id
                {
                    item.initial = None;
                }
                item.session_id = row.proteus_session_id;
            };
            if REUSE && let Some(item) = self.sessions.get_mut(dir) {
                refresh(item);
            } else {
                refresh(self.address(dir.clone(), workspace, project, false));
            }
        }
    }

    fn list(&mut self, mut incoming: Vec<AppSessionSummary>, prefs: &Preferences) -> Vec<Chat> {
        // Keep Core's creation order and Desktop's legacy-server stability.
        // Filter before resolving ancestry: even an orphaned child is private.
        let mut seen = HashSet::new();
        incoming
            .retain(|row| row.parent_session_id.is_none() && seen.insert(row.session_dir.clone()));
        self.sessions
            .retain(|dir, item| item.draft || seen.contains(dir));
        self.drafts.retain(|dir| !seen.contains(dir));
        drop(seen);
        let mut rows = std::mem::take(&mut self.rows);
        rows.refresh_core(incoming);
        // Stale addresses and published drafts have already been pruned.
        // Borrow keys only for a mostly warm catalog: otherwise a miss
        // would add a hash lookup before the normal insertion.
        let retained = self.sessions.len().saturating_sub(self.drafts.len());
        let reuse_addresses = retained >= rows.len() - rows.len() / 10;
        if reuse_addresses {
            self.refresh_addresses::<true>(&mut rows);
        } else {
            self.refresh_addresses::<false>(&mut rows);
        }
        // Newest phone drafts precede durable roots, never in HashMap order.
        rows.make_mut().splice(
            0..0,
            self.drafts.iter().rev().map(|dir| {
                let item = &self.sessions[dir];
                ConversationSummary {
                    key: ChatKey::Proteus(dir.clone()),
                    proteus_session_id: item.session_id,
                    workspace_path: item.workspace.clone(),
                    parent: None,
                    message_count: 0,
                    updated_at_ms: None,
                    preview: None,
                    activity: None,
                }
            }),
        );
        self.rows = rows;
        let live_projects: HashSet<_> = self.sessions.values().map(|item| item.project).collect();
        self.projects.retain(|_, id| live_projects.contains(id));

        // List is a complete catalog, not a viewport. Keep a single row per
        // root (no duplicate pinned shortcuts) and no local folding limit.
        let mut listing = prefs.sessions.arrange(
            &self.rows,
            &sessions::View {
                archived: true,
                search: "",
                active: None,
            },
        );
        sessions::sort_projects(&mut listing.projects, prefs);
        listing
            .projects
            .iter()
            .flat_map(|project| &project.rows)
            .chain(&listing.archived)
            .filter_map(|row| {
                let dir = row.summary.key.proteus_dir()?;
                Some(self.sessions[dir].card(row))
            })
            .collect()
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
            titles: Arc::default(),
            refresh,
            local_files,
            browser: Mutex::default(),
            tools: Default::default(),
            quotas: Default::default(),
            picker: Default::default(),
        }
    }

    pub(in crate::ui) fn bind_picker(&mut self) -> async_channel::Receiver<PickerRequest> {
        self.picker.connect()
    }

    pub(in crate::ui) fn bind_titles(mut self, cx: &mut gpui_kit::App) -> Self {
        if !cx.has_global::<TitleBinding>() {
            let titles = Arc::new(Mutex::new(DesktopTitles {
                prefs: cx.global::<ClientPreferences>().value.clone(),
                watchers: Vec::new(),
            }));
            let live = titles.clone();
            let observer = cx.observe_global::<ClientPreferences>(move |cx| {
                let mut live = live.lock().unwrap();
                live.prefs = cx.global::<ClientPreferences>().value.clone();
                live.changed();
            });
            cx.set_global(TitleBinding {
                titles,
                _observer: observer,
            });
        }
        self.titles = cx.global::<TitleBinding>().titles.clone();
        self
    }

    fn live_title(
        &self,
        dir: &Path,
        chat: &str,
        session: Uuid,
        first: Option<String>,
    ) -> Result<String, Error> {
        let mut catalog = self.catalog.lock().unwrap();
        let item = catalog
            .sessions
            .get_mut(dir)
            .filter(|item| item.id == chat)
            .ok_or(Error::Stale)?;
        item.bind(session)?;
        let mut titles = self.titles.lock().unwrap();
        if item.confirm(first) {
            titles.changed();
        }
        Ok(item.name(
            titles
                .prefs
                .sessions
                .title(&ChatKey::Proteus(dir.to_owned())),
        ))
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
    let excerpt = format::title_excerpt(text);
    (!excerpt.is_empty()).then(|| excerpt.to_owned())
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
                let page = if cursor.text_end.is_some() {
                    self.api.mobile_archive_prefix(&dir, &at)
                } else {
                    self.api.mobile_archive_page(&dir, &at)
                }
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
        self.read_options(chat).map(|(settings, _, _)| settings)
    }

    fn phone_options(
        &self,
        chat: &str,
    ) -> Result<(Vec<proteus_remote::Setting>, bool, bool), Error> {
        self.read_options(chat)
    }

    fn providers(
        &self,
        chat: &str,
    ) -> Result<
        (
            proteus_remote::PickerCatalog,
            Vec<proteus_remote::Setting>,
            bool,
        ),
        Error,
    > {
        self.provider_catalog(chat)
    }

    fn list(&self) -> Result<Vec<Chat>, Error> {
        let rows = self.api.sessions().map_err(|_| Error::Unavailable)?;
        let prefs = self.titles.lock().unwrap().prefs.clone();
        let chats = self.catalog.lock().unwrap().list(rows, &prefs);
        self.titles.lock().unwrap().changed();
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
        projection::follow(self, dir, item, updates, &tools)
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
            Action::SetPicker { chat, edit } => {
                self.set_picker(permit, &chat, edit)?;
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
                // Check before materializing any uploaded files in the workspace.
                self.check_model(&dir)?;
                permit.check()?;
                let (text, images) =
                    files::prepare(&item.workspace, self.local_files, text, files)?;
                permit.check()?;
                let mut request = SendRequest {
                    id: Some(format!("phone-{id}")),
                    text,
                    session_dir: dir.clone(),
                    images,
                    options: Default::default(),
                };
                let receipt = self
                    .api
                    .send_releasing_large_images(&mut request)
                    .map_err(|_| Error::Unavailable)?;
                if receipt.get("accepted").and_then(serde_json::Value::as_bool) == Some(true)
                    && self.api.finish_session_draft(&dir)
                    && let Some(address) = self.catalog.lock().unwrap().sessions.get_mut(&dir)
                    && address.draft
                    && address.id == item.id
                    && address.confirm(title(&request.text))
                {
                    self.titles.lock().unwrap().changed();
                }
            }
            Action::Queue {
                chat,
                message_id,
                command,
            } => {
                let (dir, _) = self.resolve(&chat)?;
                if matches!(command, QueueOp::Resend) {
                    self.check_model(&dir)?;
                }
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

    fn row(n: u128, project: &str, preview: &str) -> AppSessionSummary {
        AppSessionSummary::new(
            format!("/fixtures/secret/{n}").into(),
            Uuid::from_u128(n),
            format!("/fixtures/private/{project}").into(),
            1,
            Some(n as u64),
            Some(preview.to_owned()),
        )
    }

    #[test]
    fn live_manual_names_survive_catalog_and_first_input_until_cleared() {
        use crate::ui::prefs;
        let mut app = ::gpui::TestAppContext::single();
        let mut root = row(1, "demo", "");
        let dir = root.session_dir.clone();
        let key = ChatKey::Proteus(dir.clone());
        let name = "🚀".repeat(120);
        let backend = app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
            prefs::update(cx, |prefs| {
                prefs.sessions.rename(&key, &format!("{name}extra"))
            });
            Chats::new(
                Api::new("http://127.0.0.1:1", "synthetic-unused"),
                "/fixtures".into(),
                async_channel::bounded(1).0,
                false,
                [1; 32],
            )
            .bind_titles(cx)
        });
        let list = |row| {
            let prefs = backend.titles.lock().unwrap().prefs.clone();
            backend
                .catalog
                .lock()
                .unwrap()
                .list(vec![row], &prefs)
                .remove(0)
        };
        let card = list(root.clone());
        assert_eq!(card.title, name);
        let live = |first| backend.live_title(&dir, &card.id, Uuid::from_u128(1), first);
        assert_eq!(live(title("Первая строка\nprivate")).unwrap(), name);
        let wake = backend.titles.lock().unwrap().watch();
        let rename = |app: &mut ::gpui::TestAppContext, text| {
            app.update(|cx| prefs::update(cx, |p| p.sessions.rename(&key, text)));
        };
        rename(&mut app, "Мой   чат");
        assert!(wake.try_recv().is_ok());
        assert_eq!(live(None).unwrap(), "Мой чат");
        assert_eq!(list(root.clone()).title, "Мой чат");
        rename(&mut app, "");
        assert!(wake.try_recv().is_ok());
        assert_eq!(live(title("Второй запрос")).unwrap(), "Первая строка");
        assert_eq!(list(root.clone()).title, "Первая строка");
        root.preview = Some("Каталог\nprivate".into());
        assert_eq!(list(root.clone()).title, "Каталог");
        assert_eq!(live(None).unwrap(), "Каталог");
        root.session_id = Uuid::from_u128(2);
        root.preview = None;
        assert_eq!(list(root).title, UNTITLED_SESSION);
        assert_eq!(live(title("late")), Err(Error::Stale));
    }

    #[test]
    fn desktop_order_keeps_activity_with_its_root_even_on_legacy_reordering() {
        use proteus_contracts::app_protocol::AppSessionActivity;
        let mut catalog = Catalog::default();
        let mut prefs = Preferences::default();
        let a = row(1, "beta", "old");
        let b = row(2, "beta", "new");
        let c = row(3, "alpha", "first");
        let mut child = row(4, "child", "private child");
        child.parent_session_id = Some(Uuid::from_u128(99));
        let titles = |cards: &[Chat]| cards.iter().map(|c| c.title.clone()).collect::<Vec<_>>();
        let rows = vec![b.clone(), a.clone(), c.clone(), child, a.clone()];
        let cards = catalog.list(rows, &prefs);
        assert_eq!(titles(&cards), ["first", "new", "old"]);
        let encoded = serde_json::to_string(&cards).unwrap();
        assert!(!encoded.contains("private") && !encoded.contains("secret"));
        let mut busy = a
            .clone()
            .with_activity(AppSessionActivity::from_counts(1, 2, 1));
        busy.updated_at_ms = Some(999);
        let rows = vec![busy, c.clone(), b.clone()];
        let again = catalog.list(rows.clone(), &prefs);
        assert_eq!(titles(&again), titles(&cards));
        assert_eq!(again[2].id, cards[2].id);
        assert_eq!(again[2].project, cards[1].project);
        assert!(again[2].running && !again[1].running);
        assert_eq!((again[2].pending, again[2].updated_at_ms), (3, 999));
        prefs.pinned_projects.insert(a.workspace_path.clone());
        prefs.sessions.reorder(
            &catalog.rows,
            &ChatKey::Proteus(a.session_dir),
            &ChatKey::Proteus(b.session_dir),
            sessions::SessionPlace::Tree,
            false,
        );
        let ordered = catalog.list(rows, &prefs);
        assert_eq!(titles(&ordered), ["old", "new", "first"]);
        assert!(ordered[0].running);
    }

    #[test]
    fn full_catalog_keeps_drafts_in_creation_order_and_does_not_clip_to_the_sidebar() {
        let prefs = Preferences::default();
        let mut catalog = Catalog::default();
        let input: Vec<_> = (1..=513).map(|i| row(i, "demo", &i.to_string())).collect();
        let dir = &input[0].workspace_path;
        let project = catalog.identify(dir, None);
        for n in ["first", "second"] {
            let draft = catalog.address(format!("/draft/{n}").into(), dir, project, true);
            assert!(draft.confirm(title(n)));
            assert!(!draft.confirm(title("later")));
        }
        for _ in 0..2 {
            let cards = catalog.list(input.clone(), &prefs);
            assert_eq!(cards.len(), 515);
            assert_eq!(cards[0].title, "second");
            assert_eq!(cards[1].title, "first");
            assert_eq!(cards[514].title, "513");
        }
    }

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
    fn adjacent_workspace_reuse_preserves_distinct_project_ids() {
        let mut catalog = Catalog::default();
        let prefs = Preferences::default();
        let mut alias = row(3, "a", "third");
        alias.workspace_path = "/fixtures/private//a".into();
        let input = vec![
            row(1, "a", "first"),
            row(2, "a", "second"),
            alias,
            row(4, "b", "fourth"),
            row(5, "a", "fifth"),
        ];
        let ids = |cards: &[Chat]| {
            cards.iter().map(|card| (card.title.clone(), card.project)).collect::<HashMap<_, _>>()
        };
        let first = ids(&catalog.list(input.clone(), &prefs));
        assert_eq!(first.len(), 5);
        for name in ["second", "third", "fifth"] {
            assert_eq!(first["first"], first[name]);
        }
        assert_ne!(first["first"], first["fourth"]);
        assert_eq!(ids(&catalog.list(input, &prefs)), first);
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
