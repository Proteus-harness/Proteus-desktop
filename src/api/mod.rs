use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use proteus_contracts::app_protocol::addons::AppAddonsSnapshot;
use proteus_contracts::app_protocol::config::ConfigSummary;
use proteus_contracts::app_protocol::config_builder::ConfigBuilderSnapshot;
use proteus_contracts::app_protocol::http::{
    ApprovalRequest, CancelRequest, DeleteQueuedMessageRequest, DeleteSessionRequest,
    NewSessionRequest, ResendRetainedMessageRequest, ResumeSessionRequest, ResumeUpdate,
    SendRequest, SessionOpened, SetConfigBuilderRequest, SetSessionSettingRequest,
    UserInputRequest,
};
use proteus_contracts::app_protocol::settings::SessionSettingUpdate;
use proteus_contracts::app_protocol::{
    AppBootstrap, AppContextUsageSnapshot, AppServerEvent, AppSessionSnapshot, AppSessionSummary,
    AppTranscriptTurns, StdioOutput,
};
use proteus_contracts::contracts::{ApprovalCacheScope, UserInputResponse};
use proteus_contracts::domain::{EventEnvelope, MessageId};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod operations;
mod proxy;
mod transport;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SwitchScope {
    Component,
    Provider,
}

impl SwitchScope {
    fn path(self) -> &'static str {
        match self {
            Self::Component => "/config/components",
            Self::Provider => "/config/model-connections",
        }
    }
}

/// A missing transport acknowledgement is not a rejection from Core. Never
/// infer that from a server error string which happens to mention a timeout.
pub(crate) fn is_timeout(error: &anyhow::Error) -> bool {
    fn timed_out(io: &io::Error) -> bool {
        // Buffered /resume/stream reads pass through ureq::Error::into_io.
        io.kind() == io::ErrorKind::TimedOut
            || matches!(
                io.get_ref()
                    .and_then(|inner| inner.downcast_ref::<ureq::Error>()),
                Some(ureq::Error::Timeout(_))
            )
    }
    error
        .chain()
        .any(|cause| match cause.downcast_ref::<ureq::Error>() {
            Some(ureq::Error::Timeout(_)) => true,
            Some(ureq::Error::Io(io)) => timed_out(io),
            _ => cause.downcast_ref::<io::Error>().is_some_and(timed_out),
        })
}

/// Blocking HTTP client for the app server; call it off the UI thread.
#[derive(Clone)]
pub struct Api {
    connection_id: u64,
    agent: ureq::Agent,
    origin: Arc<str>,
    token: Arc<str>,
    drafts: Arc<SessionDrafts>,
    model_watchers: Arc<Mutex<Vec<(PathBuf, async_channel::Sender<()>)>>>,
}

#[derive(Default, Deserialize)]
pub(crate) struct ContextProjection {
    pub revision: uuid::Uuid,
    pub messages: HashSet<MessageId>,
    pub tools: HashSet<String>,
}

#[derive(Deserialize)]
pub(crate) struct ContextSnapshot {
    pub latest_usage: Option<AppContextUsageSnapshot>,
    pub projection_revision: Option<uuid::Uuid>,
}

#[derive(Default)]
struct SessionDrafts {
    /// Orders catalog filtering after an admitted creation publishes its ID.
    creating: Mutex<()>,
    /// Fresh live addresses shared by every window attached to this client.
    hidden: Mutex<HashSet<PathBuf>>,
}

impl Api {
    pub fn connection_id(&self) -> u64 {
        self.connection_id
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn new(origin: &str, token: &str) -> Self {
        let agent = proxy::server_agent(origin, ureq::Proxy::try_from_env());
        static NEXT_CONNECTION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            connection_id: NEXT_CONNECTION.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            agent,
            origin: origin.into(),
            token: token.into(),
            drafts: Arc::default(),
            model_watchers: Arc::default(),
        }
    }

    pub fn bootstrap(&self) -> Result<AppBootstrap> {
        self.get("/bootstrap", None)
    }

    pub fn sessions(&self) -> Result<Vec<AppSessionSummary>> {
        // Older servers ignore this optional sort and still return their
        // ordinary catalog. Never issue a second read on a storage failure.
        let mut sessions = self.get_with("/sessions", None, &[("order", "created")])?;
        let _creation = self.drafts.creating.lock().unwrap();
        self.filter_session_drafts(&mut sessions);
        Ok(sessions)
    }

    pub(crate) fn mark_session_draft(&self, dir: PathBuf) {
        self.drafts.hidden.lock().unwrap().insert(dir);
    }

    pub(crate) fn session_drafts(&self) -> HashSet<PathBuf> {
        self.drafts.hidden.lock().unwrap().clone()
    }

    /// Acknowledged or echoed input is enough to show the row during a run.
    pub(crate) fn finish_session_draft(&self, dir: &Path) -> bool {
        self.drafts.hidden.lock().unwrap().remove(dir)
    }

    fn filter_session_drafts(&self, sessions: &mut Vec<AppSessionSummary>) {
        let drafts = self.drafts.hidden.lock().unwrap();
        if !drafts.is_empty() {
            sessions.retain(|session| {
                session.message_count > 0 || !drafts.contains(&session.session_dir)
            });
        }
    }

    pub fn history_page(
        &self,
        session_dir: &Path,
        cursor: &proteus_contracts::app_protocol::AppTranscriptCursor,
    ) -> Result<proteus_contracts::app_protocol::AppTranscriptPage> {
        self.history_page_with_limit(
            session_dir,
            cursor,
            proteus_contracts::app_protocol::HISTORY_PAGE_ROWS,
        )
    }

    pub(crate) fn history_page_with_limit(
        &self,
        session_dir: &Path,
        cursor: &proteus_contracts::app_protocol::AppTranscriptCursor,
        limit: usize,
    ) -> Result<proteus_contracts::app_protocol::AppTranscriptPage> {
        self.named_history_page(session_dir, cursor, limit, None)
    }

    pub(crate) fn mobile_archive_page(
        &self,
        session_dir: &Path,
        cursor: &proteus_contracts::app_protocol::AppTranscriptCursor,
    ) -> Result<proteus_contracts::app_protocol::AppTranscriptPage> {
        self.named_history_page(
            session_dir,
            cursor,
            proteus_contracts::app_protocol::MAX_HISTORY_PAGE_ROWS,
            Some("mobile_archive"),
        )
    }

    /// A phone text continuation reads its last row and its immediate
    /// predecessor (needed to recognize a hidden compaction receipt).
    pub(crate) fn mobile_archive_prefix(
        &self,
        session_dir: &Path,
        cursor: &proteus_contracts::app_protocol::AppTranscriptCursor,
    ) -> Result<proteus_contracts::app_protocol::AppTranscriptPage> {
        self.named_history_page(session_dir, cursor, 2, Some("mobile_archive"))
    }

    /// Browsing backwards accepts a shorter contiguous page. A seek or a
    /// forward read still needs its exact starting position.
    pub(crate) fn older_history_page(
        &self,
        session_dir: &Path,
        cursor: &proteus_contracts::app_protocol::AppTranscriptCursor,
        limit: usize,
    ) -> Result<proteus_contracts::app_protocol::AppTranscriptPage> {
        self.named_history_page(session_dir, cursor, limit, Some("bounded_older"))
    }

    fn named_history_page(
        &self,
        session_dir: &Path,
        cursor: &proteus_contracts::app_protocol::AppTranscriptCursor,
        limit: usize,
        view: Option<&str>,
    ) -> Result<proteus_contracts::app_protocol::AppTranscriptPage> {
        self.get_with_header(
            "/history/page",
            Some(session_dir),
            &[
                ("before", &cursor.before.to_string()),
                ("revision", cursor.revision.as_str()),
                ("limit", &limit.to_string()),
            ],
            view.map(|view| ("x-proteus-history-view", view)),
        )
    }

    /// Read-only previews use the existing archive projection. Core omits
    /// large tool results, which are never observed by the turn preview.
    pub(crate) fn history_preview_page(
        &self,
        session_dir: &Path,
        cursor: &proteus_contracts::app_protocol::AppTranscriptCursor,
        limit: usize,
    ) -> Result<proteus_contracts::app_protocol::AppTranscriptPage> {
        self.named_history_page(session_dir, cursor, limit, Some("mobile_archive"))
    }

    pub(crate) fn history_turns(
        &self,
        session_dir: &Path,
        revision: &str,
    ) -> Result<AppTranscriptTurns> {
        self.get_with(
            "/history/turns",
            Some(session_dir),
            &[("revision", revision)],
        )
    }

    /// Read the saved tail without resuming the session or acquiring its writer.
    pub fn initial_history_page(
        &self,
        session_dir: &Path,
    ) -> Result<proteus_contracts::app_protocol::AppTranscriptPage> {
        self.get("/history/page", Some(session_dir))
    }

    pub fn cached_history_tail(
        &self,
        session_dir: &Path,
    ) -> Result<Option<proteus_contracts::app_protocol::AppTranscriptPage>> {
        self.get("/history/cached-tail", Some(session_dir))
    }

    pub fn resume(&self, session_dir: &Path) -> Result<SessionOpened> {
        let body = ResumeSessionRequest {
            id: Some(request_id("resume")),
            session_dir: session_dir.to_path_buf(),
        };
        self.command_with_timeout("/resume", None, &body, Some(crate::backend::READY_TIMEOUT))
    }

    pub(crate) fn resume_with_preview(
        &self,
        session_dir: &Path,
        preview: impl FnOnce(PathBuf, proteus_contracts::app_protocol::AppTranscriptPage),
    ) -> Result<SessionOpened> {
        let path = "/resume/stream";
        let body = ResumeSessionRequest {
            id: Some(request_id("resume")),
            session_dir: session_dir.to_path_buf(),
        };
        let response = self
            .agent
            .post(format!("{}{path}", self.origin))
            .header("Authorization", format!("Bearer {}", self.token))
            .config()
            .timeout_global(Some(crate::backend::READY_TIMEOUT))
            .build()
            .send_json(&body)?;
        let status = response.status();
        if matches!(status.as_u16(), 404 | 405) {
            if let Ok(Some(page)) = self.cached_history_tail(session_dir) {
                preview(session_dir.to_path_buf(), page);
            }
            return self.resume(session_dir);
        }
        if !status.is_success() {
            let text = response.into_body().into_with_config().read_to_string()?;
            bail!("POST {path} failed with {status}: {text}");
        }
        let mut receive_preview = Some(preview);
        let reader = BufReader::new(response.into_body().into_reader());
        for line in reader.lines().take(2) {
            match serde_json::from_str::<ResumeUpdate>(&line?)? {
                ResumeUpdate::History { session_dir, page } => {
                    let Some(preview) = receive_preview.take() else {
                        bail!("{path}: duplicate history");
                    };
                    preview(session_dir, page);
                }
                ResumeUpdate::Finished { response } => {
                    return proteus_client_common::response::command_output(response)
                        .map_err(|error| anyhow!("/resume: {error}"));
                }
            }
        }
        bail!("{path}: missing final acknowledgement")
    }

    /// Opens a session with the settings of `source` in `workspace`; each
    /// falls back to the source's, then to the server's own.
    pub fn new_session(
        &self,
        source: Option<&Path>,
        workspace: Option<&Path>,
    ) -> Result<SessionOpened> {
        let body = NewSessionRequest {
            id: Some(request_id("new-session")),
            source_session_dir: source.map(Path::to_path_buf),
            workspace: workspace.map(Path::to_path_buf),
        };
        let _creation = self.drafts.creating.lock().unwrap();
        let opened: SessionOpened = self.command("/new-session", None, &body)?;
        self.mark_session_draft(opened.session_dir.clone());
        Ok(opened)
    }

    /// Deletes a saved session from disk; `false` when it was already gone.
    pub fn delete_session(&self, session_dir: &Path) -> Result<bool> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Deleted {
            deleted: bool,
        }
        let body = DeleteSessionRequest {
            id: Some(request_id("delete-session")),
            session_dir: session_dir.to_path_buf(),
        };
        let deleted: Deleted = self.command("/delete-session", None, &body)?;
        self.finish_session_draft(session_dir);
        Ok(deleted.deleted)
    }

    pub fn send(&self, request: &SendRequest) -> Result<Value> {
        let path = "/send-async";
        let response = self.command_response(path, None, request, None)?;
        proteus_client_common::response::required_command_value(response)
            .map_err(|error| anyhow!("{path}: {error}"))
    }

    /// Release a large temporary base64 copy only after building the exact
    /// HTTP body. Keep the ordinary small-send path; the caller still has its
    /// original draft for recovery if applicable.
    pub(crate) fn send_releasing_large_images(&self, request: &mut SendRequest) -> Result<Value> {
        if request
            .images
            .iter()
            .map(|image| image.data.len())
            .sum::<usize>()
            < 256 * 1024
        {
            return self.send(request);
        }
        let path = "/send-async";
        let response = self.command_response_with(path, None, None, |builder| {
            let body = ureq::SendBody::from_json(request)?;
            request.images = Vec::new();
            builder.send(body)
        })?;
        proteus_client_common::response::required_command_value(response)
            .map_err(|error| anyhow!("{path}: {error}"))
    }

    pub fn cancel(&self, session_dir: &Path, run_id: &str) -> Result<()> {
        let body = CancelRequest {
            id: Some(request_id("cancel")),
            target_id: run_id.to_owned(),
        };
        self.command_ack("/cancel", Some(session_dir), &body)
    }

    pub(crate) fn pending(
        &self,
        session_dir: &Path,
    ) -> Result<proteus_contracts::app_protocol::AppPendingRequests> {
        self.get("/pending", Some(session_dir))
    }

    pub fn approve(
        &self,
        session_dir: &Path,
        approval_id: &str,
        approved: bool,
        cache: ApprovalCacheScope,
    ) -> Result<()> {
        let body = ApprovalRequest {
            id: Some(request_id("approval")),
            approval_id: approval_id.to_owned(),
            approved,
            note: None,
            cache,
        };
        self.command_ack("/approval", Some(session_dir), &body)
    }

    pub fn answer_user_input(
        &self,
        session_dir: &Path,
        request_id_value: &str,
        response: UserInputResponse,
    ) -> Result<()> {
        let body = UserInputRequest {
            id: Some(request_id("user-input")),
            request_id: request_id_value.to_owned(),
            response,
        };
        self.command_ack("/user-input", Some(session_dir), &body)
    }

    pub fn delete_queued(&self, session_dir: &Path, message_id: MessageId) -> Result<()> {
        let body = DeleteQueuedMessageRequest {
            id: Some(request_id("queue-delete")),
            session_dir: session_dir.to_path_buf(),
            message_id,
        };
        self.command_ack("/queue/delete", None, &body)
    }

    pub fn resend_queued(&self, session_dir: &Path, message_id: MessageId) -> Result<()> {
        let body = ResendRetainedMessageRequest {
            id: Some(request_id("queue-resend")),
            session_dir: session_dir.to_path_buf(),
            message_id,
        };
        self.command_ack("/queue/resend", None, &body)
    }

    pub fn config(&self, session_dir: &Path) -> Result<ConfigSummary> {
        self.get("/config", Some(session_dir))
    }

    pub fn active_config(&self, session_dir: &Path) -> Result<ConfigSummary> {
        self.get_with("/config", Some(session_dir), &[("catalog", "active")])
    }

    pub fn local_config(&self, session_dir: &Path) -> Result<ConfigSummary> {
        self.get("/config/local", Some(session_dir))
    }

    pub(crate) fn model_quota(
        &self,
        session_dir: &Path,
    ) -> Result<Option<proteus_contracts::contracts::ModelQuotaSnapshot>> {
        self.get("/model/quota", Some(session_dir))
    }

    // Switching models within a provider need not emit ModulesReloaded. Observe
    // successful selections made through this connection, from any window.
    pub(crate) fn watch_model(&self, session_dir: &Path) -> async_channel::Receiver<()> {
        let (tx, rx) = async_channel::bounded(1);
        let mut watchers = self.model_watchers.lock().unwrap();
        watchers.retain(|(_, tx)| !tx.is_closed());
        watchers.push((session_dir.to_owned(), tx));
        rx
    }

    pub fn context_projection(
        &self,
        session_dir: &Path,
        since: uuid::Uuid,
    ) -> Result<Option<ContextProjection>> {
        self.get_with(
            "/context",
            Some(session_dir),
            &[("view", "projection"), ("since", &since.to_string())],
        )
    }

    pub(crate) fn usage_summary<T: DeserializeOwned>(&self, dir: &Path) -> Result<T> {
        self.get("/usage/summary", Some(dir))
    }

    pub fn context_usage(&self, session_dir: &Path) -> Result<ContextSnapshot> {
        // Older servers ignore the view query. Both response shapes have the
        // same latest_usage field, so a retry or capability probe is unnecessary.
        self.get_with("/context", Some(session_dir), &[("view", "usage")])
    }

    pub fn set_session_setting(
        &self,
        session_dir: &Path,
        setting: SessionSettingUpdate,
    ) -> Result<(ConfigSummary, bool)> {
        let body = SetSessionSettingRequest {
            id: Some(request_id("setting")),
            session_dir: session_dir.to_path_buf(),
            setting,
        };
        #[derive(Deserialize)]
        struct Output {
            config: ConfigSummary,
            #[serde(default)]
            catalog_pending: bool,
        }
        let output: Output = self.command("/session/setting?catalog=local", None, &body)?;
        if body.setting.id == "model" {
            self.model_watchers.lock().unwrap().retain(|(dir, tx)| {
                if dir == session_dir {
                    let _ = tx.try_send(());
                }
                !tx.is_closed()
            });
        }
        Ok((output.config, output.catalog_pending))
    }

    pub fn config_builder(&self, session_dir: &Path) -> Result<ConfigBuilderSnapshot> {
        self.get("/config/builder", Some(session_dir))
    }

    pub fn addons(&self, session_dir: &Path) -> Result<AppAddonsSnapshot> {
        self.get("/addons", Some(session_dir))
    }

    /// Bytes of an image the session stored, by its `ImageRef::id`.
    pub fn image(&self, session_dir: &Path, id: &str) -> Result<Vec<u8>> {
        self.image_with_timeout(session_dir, id, Duration::from_secs(30))
    }

    pub(crate) fn image_while_owned(
        &self,
        session_dir: &Path,
        id: &str,
        owner: &Weak<()>,
    ) -> Result<Vec<u8>> {
        self.image_with_owner(session_dir, id, Duration::from_secs(30), Some(owner))
    }

    fn image_with_timeout(
        &self,
        session_dir: &Path,
        id: &str,
        timeout: Duration,
    ) -> Result<Vec<u8>> {
        self.image_with_owner(session_dir, id, timeout, None)
    }

    fn image_with_owner(
        &self,
        session_dir: &Path,
        id: &str,
        timeout: Duration,
        owner: Option<&Weak<()>>,
    ) -> Result<Vec<u8>> {
        // The shared thumbnail queue must also recover from a stalled body.
        // Scope this deadline to images: the SSE stream remains long-lived.
        let response = self
            .agent
            .get(format!("{}/image", self.origin))
            .header("Authorization", format!("Bearer {}", self.token))
            .query("session_dir", session_dir.to_string_lossy())
            .query("path", id)
            .config()
            .timeout_global(Some(timeout))
            .build()
            .call()?;
        let status = response.status();
        if !status.is_success() {
            let body = response
                .into_body()
                .into_with_config()
                .read_to_string()
                .unwrap_or_default();
            bail!("GET /image failed with {status}: {body}");
        }
        Ok(read_image_body(response.into_body(), owner)?)
    }

    /// Persists profile changes; the server answers with the fresh snapshot
    /// or with a plain-text validation error.
    pub fn save_config_builder(
        &self,
        session_dir: &Path,
        request: &SetConfigBuilderRequest,
    ) -> Result<ConfigBuilderSnapshot> {
        self.profile_update(session_dir, "/config/builder", request)
    }

    pub fn profile_switches(
        &self,
        scope: SwitchScope,
        session_dir: &Path,
    ) -> Result<std::collections::HashMap<String, bool>> {
        self.get(scope.path(), Some(session_dir))
    }

    pub fn set_profile_enabled(
        &self,
        scope: SwitchScope,
        session_dir: &Path,
        id: &str,
        enabled: bool,
    ) -> Result<ConfigBuilderSnapshot> {
        self.profile_update(
            session_dir,
            scope.path(),
            &serde_json::json!({"id":id,"enabled":enabled}),
        )
    }

    fn profile_update(
        &self,
        session_dir: &Path,
        path: &str,
        request: &impl Serialize,
    ) -> Result<ConfigBuilderSnapshot> {
        let response = self
            .agent
            .post(format!("{}{path}", self.origin))
            .header("Authorization", format!("Bearer {}", self.token))
            .query("session_dir", session_dir.to_string_lossy())
            .send_json(request)?;
        let status = response.status();
        let text = response.into_body().into_with_config().read_to_string()?;
        if !status.is_success() {
            bail!("{}", text.trim());
        }
        Ok(serde_json::from_str(&text)?)
    }

    /// Opens the session event stream; blocks until the server answers.
    pub fn events(&self, session_dir: &Path) -> Result<EventStream> {
        let _trace = crate::startup_trace::span("GET /events");
        let response = self
            .agent
            .get(format!("{}/events", self.origin))
            .config()
            .timeout_global(None)
            .timeout_recv_response(Some(Duration::from_secs(10)))
            .timeout_recv_body(None)
            .build()
            .header("Authorization", format!("Bearer {}", self.token))
            .header("Accept", "text/event-stream")
            .query("session_dir", session_dir.to_string_lossy())
            .call()?;
        if !response.status().is_success() {
            let status = response.status();
            let body = response
                .into_body()
                .into_with_config()
                .read_to_string()
                .unwrap_or_default();
            bail!("event stream failed with {status}: {body}");
        }
        Ok(EventStream {
            reader: BufReader::new(Box::new(response.into_body().into_reader())),
        })
    }

    fn get<T: DeserializeOwned>(&self, path: &str, session_dir: Option<&Path>) -> Result<T> {
        self.get_with(path, session_dir, &[])
    }

    fn get_with<T: DeserializeOwned>(
        &self,
        path: &str,
        session_dir: Option<&Path>,
        query: &[(&str, &str)],
    ) -> Result<T> {
        self.get_with_header(path, session_dir, query, None)
    }

    fn get_with_header<T: DeserializeOwned>(
        &self,
        path: &str,
        session_dir: Option<&Path>,
        query: &[(&str, &str)],
        header: Option<(&str, &str)>,
    ) -> Result<T> {
        let _trace = crate::startup_trace::span(path);
        let mut request = self
            .agent
            .get(format!("{}{path}", self.origin))
            .header("Authorization", format!("Bearer {}", self.token));
        if let Some((name, value)) = header {
            request = request.header(name, value);
        }
        if let Some(dir) = session_dir {
            request = request.query("session_dir", dir.to_string_lossy());
        }
        for (key, value) in query {
            request = request.query(*key, *value);
        }
        let response = request.call()?;
        let status = response.status();
        let body = response.into_body();
        let body =
            if matches!(path, "/history/page" | "/history/cached-tail") && status.is_success() {
                read_history_body(body)?
            } else if path == "/model/quota" {
                body.into_with_config().limit(64 * 1024).read_to_string()?
            } else {
                body.into_with_config().read_to_string()?
            };
        if !status.is_success() {
            bail!("GET {path} failed with {status}: {body}");
        }
        Ok(serde_json::from_str(&body)?)
    }

    fn command<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        session_dir: Option<&Path>,
        body: &B,
    ) -> Result<T> {
        self.command_with_timeout(path, session_dir, body, None)
    }

    fn command_with_timeout<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        session_dir: Option<&Path>,
        body: &B,
        timeout: Option<Duration>,
    ) -> Result<T> {
        let response = self.command_response(path, session_dir, body, timeout)?;
        proteus_client_common::response::command_output(response)
            .map_err(|error| anyhow!("{path}: {error}"))
    }

    fn command_ack<B: Serialize>(
        &self,
        path: &str,
        session_dir: Option<&Path>,
        body: &B,
    ) -> Result<()> {
        let response = self.command_response(path, session_dir, body, None)?;
        proteus_client_common::response::command_value(response)
            .map(|_| ())
            .map_err(|error| anyhow!("{path}: {error}"))
    }

    fn command_response<B: Serialize>(
        &self,
        path: &str,
        session_dir: Option<&Path>,
        body: &B,
        timeout: Option<Duration>,
    ) -> Result<StdioOutput> {
        self.command_response_with(path, session_dir, timeout, |request| request.send_json(body))
    }

    fn command_response_with(
        &self,
        path: &str,
        session_dir: Option<&Path>,
        timeout: Option<Duration>,
        send: impl FnOnce(
            ureq::RequestBuilder<ureq::typestate::WithBody>,
        ) -> std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Result<StdioOutput> {
        let _trace = crate::startup_trace::span(path);
        let mut request = self
            .agent
            .post(format!("{}{path}", self.origin))
            .header("Authorization", format!("Bearer {}", self.token));
        if let Some(dir) = session_dir {
            request = request.query("session_dir", dir.to_string_lossy());
        }
        if let Some(timeout) = timeout {
            request = request.config().timeout_global(Some(timeout)).build();
        }
        let response = send(request)?;
        let status = response.status();
        let text = response.into_body().into_with_config().read_to_string()?;
        serde_json::from_str(&text).map_err(|_| anyhow!("POST {path} failed with {status}: {text}"))
    }
}

/// Only the original thumbnail owner can finish this read. A disappeared
/// Weak owner cannot return; a new waiter has its own ticket and read. Check
/// between reads, not during a blocked socket operation.
struct OwnedImageReader<'a, R> {
    inner: R,
    owner: &'a Weak<()>,
}

impl<R: Read> Read for OwnedImageReader<'_, R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if self.owner.strong_count() == 0 {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "image owner retired",
            ));
        }
        self.inner.read(bytes)
    }
}

fn read_image_body(
    body: ureq::Body,
    owner: Option<&Weak<()>>,
) -> std::result::Result<Vec<u8>, ureq::Error> {
    let body = body
        .into_with_config()
        .limit(proteus_contracts::domain::MAX_IMAGE_BYTES as u64);
    let Some(owner) = owner else {
        return body.read_to_vec();
    };
    let mut reader = OwnedImageReader {
        inner: body.reader(),
        owner,
    };
    let mut bytes = Vec::new();
    // Preserve ureq's own size/framing/timeout errors on a surviving owner.
    reader.read_to_end(&mut bytes).map_err(ureq::Error::from)?;
    Ok(bytes)
}

/// For a fixed-length Core history page, avoid rounding the final raw JSON
/// allocation up to the usual doubling boundary. The body size is still
/// unbounded by this hint; ureq continues to own all HTTP framing and errors.
fn read_history_body(body: ureq::Body) -> std::result::Result<String, ureq::Error> {
    let planned = body
        .content_length()
        .and_then(|size| usize::try_from(size).ok())
        .filter(|size| (256 * 1024..=16 * 1024 * 1024).contains(size))
        .and_then(|size| {
            let rounded = size.next_power_of_two();
            (rounded - size >= 64 * 1024).then_some((rounded / 2, size))
        });
    let Some((prefix, size)) = planned.filter(|_| body.mime_type() == Some("application/json"))
    else {
        return body.into_with_config().read_to_string();
    };

    let mut reader = body.into_with_config().reader();
    let mut bytes = Vec::new();
    // Leave room for the capped read's EOF check without growing the buffer.
    reader
        .by_ref()
        .take((prefix - 1) as u64)
        .read_to_end(&mut bytes)?;
    let mut next = [0; 2];
    let mut received = 0;
    while received < next.len() {
        match reader.read(&mut next[received..]) {
            Ok(0) => break,
            Ok(count) => received += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        }
    }
    let crossed = received == next.len() && bytes.len() == prefix - 1 && bytes.capacity() == prefix;
    if crossed {
        // Only a received byte beyond the old boundary justifies a reserve.
        // Leave one byte free for read_to_end's final EOF check.
        bytes.reserve_exact(size + 1 - bytes.len());
    }
    bytes.extend_from_slice(&next[..received]);
    if received == next.len() {
        reader.read_to_end(&mut bytes)?;
    }
    String::from_utf8(bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "stream did not contain valid UTF-8",
        )
        .into()
    })
}

fn request_id(kind: &str) -> String {
    format!("{kind}-{}", uuid::Uuid::new_v4().simple())
}

/// Server-sent `output` events of one `/events` connection.
pub struct EventStream {
    reader: BufReader<Box<dyn std::io::Read + Send>>,
}

pub enum StreamItem {
    Event(Box<AppServerEvent>),
    /// Comment line such as the keep-alive heartbeat.
    Heartbeat,
}

impl EventStream {
    /// Returns the next item, or `None` when the server closed the stream.
    pub fn next(&mut self) -> Option<Result<StreamItem>> {
        let mut data = String::new();
        let mut data_start = 0;
        let mut line = String::new();
        loop {
            if data.is_empty() {
                // Try the first record of every socket read as well as subsequent
                // ones. A fragmented record stays untouched for read_line.
                let buffered = match self.reader.fill_buf() {
                    Ok([]) => return None,
                    Ok(bytes) => bytes,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Some(Err(error.into())),
                };
                if let Some((consumed, output)) = Self::buffered_output(buffered) {
                    self.reader.consume(consumed);
                    return Some(output);
                }
            }
            line.clear();
            match self.reader.read_line(&mut line) {
                Ok(0) => return None,
                Ok(_) => {}
                Err(error) => return Some(Err(error.into())),
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                if data.is_empty() {
                    continue;
                }
                return Some(parse_output(&data[data_start..]).map(StreamItem::Event));
            }
            if trimmed.starts_with(':') {
                if data.is_empty() {
                    return Some(Ok(StreamItem::Heartbeat));
                }
                continue;
            }
            if let Some(value) = trimmed.strip_prefix("data:") {
                let value = value.strip_prefix(' ').unwrap_or(value);
                if data.is_empty() {
                    if value.is_empty() {
                        continue;
                    }
                    // Leave an oversized scratch buffer available when this
                    // line reused capacity from a preceding ignored line.
                    if line.capacity() > line.len().saturating_mul(2) {
                        data.push_str(value);
                        continue;
                    }
                    // Parse the first payload from the line's allocation.
                    let end = trimmed.len();
                    data_start = end - value.len();
                    line.truncate(end);
                    std::mem::swap(&mut data, &mut line);
                } else {
                    data.push('\n');
                    data.push_str(value);
                }
            }
        }
    }

    /// Parse one complete, already buffered Core SSE record in place.
    /// Fragmentation and all other SSE forms still use the line reader.
    fn buffered_output(buffered: &[u8]) -> Option<(usize, Result<StreamItem>)> {
        let data = buffered
            .strip_prefix(b"event: output\n")
            .unwrap_or(buffered)
            .strip_prefix(b"data: ")?;
        // The rest of the buffer can end midway through a later record.
        let mut rest = data;
        let line_len = rest.skip_until(b'\n').ok()?;
        if !rest.starts_with(b"\n") {
            return None;
        }
        let json = std::str::from_utf8(&data[..line_len - 1])
            .ok()?
            .trim_end_matches('\r');
        if json.is_empty() {
            return None;
        }
        let consumed = buffered.len() - rest.len() + 1;
        Some((consumed, parse_output(json).map(StreamItem::Event)))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventOutput<'a, T> {
    #[serde(rename = "type")]
    _kind: &'a str,
    event: T,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotEvent<'a> {
    #[serde(rename = "type")]
    _kind: &'a str,
    snapshot: Box<AppSessionSnapshot>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeEvent<'a> {
    #[serde(rename = "type")]
    _kind: &'a str,
    envelope: Box<EventEnvelope>,
}

fn parse_output(data: &str) -> Result<Box<AppServerEvent>> {
    // Core emits both tags first. Decode the typed payload directly: passing
    // through two internally tagged enums stages every nested field twice,
    // even for one text delta. Keep the canonical decoder for other layouts,
    // extra fields and all diagnostics. Never strip bytes from Serde's input.
    if let Some(body) = data
        .trim_ascii_start()
        .strip_prefix(r#"{"type":"event","event":{"type":"#)
    {
        if body.starts_with(r#""runtime","#)
            && let Ok(output) = serde_json::from_str::<EventOutput<'_, RuntimeEvent<'_>>>(data)
        {
            return Ok(Box::new(AppServerEvent::Runtime {
                envelope: output.event.envelope,
            }));
        }
        if body.starts_with(r#""session_snapshot","#)
            && let Ok(output) = serde_json::from_str::<EventOutput<'_, SnapshotEvent<'_>>>(data)
        {
            return Ok(Box::new(AppServerEvent::SessionSnapshot {
                snapshot: output.event.snapshot,
            }));
        }
    }
    match serde_json::from_str::<StdioOutput>(data)? {
        StdioOutput::Event { event } => Ok(event),
        StdioOutput::Response {
            error: Some(error), ..
        } => Err(anyhow!("event stream failed: {error}")),
        StdioOutput::Response { .. } => Err(anyhow!("unexpected response on the event stream")),
    }
}

#[cfg(test)]
mod connection_identity_tests {
    use super::*;

    #[test]
    fn clones_keep_identity_and_replacement_at_same_origin_has_new_identity() {
        let first = Api::new("http://localhost:1", "synthetic");
        let second = Api::new("http://localhost:1", "synthetic");
        assert_eq!(first.connection_id(), first.clone().connection_id());
        assert_ne!(first.connection_id(), second.connection_id());
    }

    #[test]
    fn fresh_drafts_stay_out_of_history_until_the_first_accepted_input() {
        let api = Api::new("http://localhost:1", "synthetic");
        let other_window = api.clone();
        let summary = |name: &str, count| {
            AppSessionSummary::new(
                Path::new("/sessions").join(name),
                uuid::Uuid::new_v4(),
                "/workspace".into(),
                count,
                None,
                None,
            )
        };
        let saved = summary("previously-saved-empty", 0);
        let draft = summary("fresh", 0);
        let from_another_client = summary("other", 0);
        api.mark_session_draft(draft.session_dir.clone());
        api.mark_session_draft(from_another_client.session_dir.clone());

        let mut catalog = vec![draft.clone(), saved.clone(), from_another_client.clone()];
        other_window.filter_session_drafts(&mut catalog);
        assert_eq!(catalog, [saved.clone()]);

        assert!(other_window.finish_session_draft(&draft.session_dir));
        assert!(!api.finish_session_draft(&draft.session_dir));
        let mut active = from_another_client;
        active.message_count = 1;
        let mut catalog = vec![draft.clone(), saved, active.clone()];
        api.filter_session_drafts(&mut catalog);
        assert_eq!(catalog.len(), 3);
        assert_eq!(catalog[0], draft);
        assert!(other_window.finish_session_draft(&active.session_dir));
    }
}

#[cfg(test)]
mod saved_history_tests {
    use super::*;
    use std::io::Write as _;
    use std::net::TcpListener;

    fn page_request(
        fetch: impl FnOnce(&Api) -> anyhow::Result<proteus_contracts::app_protocol::AppTranscriptPage>,
    ) -> (String, bool) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = BufReader::new(socket.try_clone().unwrap());
            let mut first = String::new();
            request.read_line(&mut first).unwrap();
            let mut mobile_archive = false;
            loop {
                let mut line = String::new();
                request.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    mobile_archive |= name.eq_ignore_ascii_case("x-proteus-history-view")
                        && value.trim() == "mobile_archive";
                }
            }
            let body = r#"{"revision":"saved","start":0,"total":0,"messages":[],"base":null}"#;
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            (first, mobile_archive)
        });
        let mut api = Api::new(&origin, "synthetic");
        api.agent = ureq::Agent::config_builder().proxy(None).build().into();
        let page = fetch(&api).unwrap();
        assert_eq!(page.revision, "saved");
        server.join().unwrap()
    }

    #[test]
    fn browsing_history_sends_one_bounded_request_for_a_hundred_rows() {
        let (request, mobile_archive) = page_request(|api| {
            api.history_page_with_limit(
                Path::new("/saved/child"),
                &proteus_contracts::app_protocol::AppTranscriptCursor {
                    before: 370,
                    revision: "saved".into(),
                    base: None,
                },
                proteus_contracts::app_protocol::MAX_HISTORY_PAGE_ROWS,
            )
        });
        assert!(request.starts_with("GET /history/page?"), "{request}");
        assert!(request.contains("before=370") && request.contains("revision=saved"));
        assert!(request.contains("limit=100"));
        assert!(!request.contains("view="));
        assert!(!mobile_archive);
    }

    #[test]
    fn phone_archived_history_opts_in_without_requiring_a_new_reply_type() {
        let (request, mobile_archive) = page_request(|api| {
            api.mobile_archive_page(
                Path::new("/saved/child"),
                &proteus_contracts::app_protocol::AppTranscriptCursor {
                    before: 370,
                    revision: "saved".into(),
                    base: None,
                },
            )
        });
        assert!(request.starts_with("GET /history/page?"), "{request}");
        assert!(request.contains("before=370") && request.contains("revision=saved"));
        assert!(request.contains("limit=100") && !request.contains("view="));
        assert!(mobile_archive);
    }

    #[test]
    fn phone_archived_text_continuation_only_requests_two_rows() {
        let (request, mobile_archive) = page_request(|api| {
            api.mobile_archive_prefix(
                Path::new("/saved/child"),
                &proteus_contracts::app_protocol::AppTranscriptCursor {
                    before: 370,
                    revision: "saved".into(),
                    base: None,
                },
            )
        });
        assert!(request.starts_with("GET /history/page?"), "{request}");
        assert!(request.contains("before=370") && request.contains("revision=saved"));
        assert!(request.contains("limit=2") && !request.contains("view="));
        assert!(mobile_archive);
    }

    #[test]
    fn initial_saved_history_is_a_readonly_get_without_resume_or_cursor() {
        let (request, mobile_archive) =
            page_request(|api| api.initial_history_page(Path::new("/saved/child")));
        assert!(!request.contains("limit="));
        assert!(request.starts_with("GET /history/page?"), "{request}");
        assert!(request.contains("session_dir="));
        assert!(!request.contains("before=") && !request.contains("revision="));
        assert!(!request.contains("resume") && !request.contains("events"));
        assert!(!mobile_archive);
    }
    #[test]
    fn archived_turn_preview_uses_the_existing_archive_view_with_exact_limit() {
        let (request, mobile_archive) = page_request(|api| {
            api.history_preview_page(
                Path::new("/saved/chat"),
                &proteus_contracts::app_protocol::AppTranscriptCursor {
                    before: 370,
                    revision: "saved".into(),
                    base: None,
                },
                13,
            )
        });
        assert!(request.starts_with("GET /history/page?"), "{request}");
        assert!(request.contains("before=370") && request.contains("revision=saved"));
        assert!(request.contains("limit=13") && !request.contains("view="));
        assert!(mobile_archive);
    }
}

#[cfg(test)]
mod image_tests {
    use super::Api;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::path::Path;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[test]
    fn retired_thumbnail_owner_releases_a_partial_http_body() {
        use std::sync::Arc;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let owner = Arc::new(());
        let weak = Arc::downgrade(&owner);
        let (release, wait) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            loop {
                line.clear();
                request.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
            }
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 4194304\r\n\r\n").unwrap();
            drop(owner);
            // Release a first body fragment after retiring the owner. If
            // the client already entered a blocked read, this lets it reach
            // the next cancellation boundary; otherwise it may have closed.
            let _ = stream.write_all(&[42; 4096]);
            let _ = wait.recv_timeout(Duration::from_secs(5));
        });
        let mut api = Api::new(&origin, "synthetic");
        api.agent = super::proxy::server_agent(&origin, None);
        let result =
            api.image_while_owned(Path::new("synthetic-session"), "synthetic-image", &weak);
        let _ = release.send(());
        server.join().unwrap();
        let error = result.unwrap_err();
        assert!(
            matches!(error.downcast_ref::<ureq::Error>(), Some(ureq::Error::Io(io)) if io.kind() == std::io::ErrorKind::ConnectionAborted && io.to_string() == "image owner retired"),
            "{error:#}"
        );
    }

    #[test]
    fn deadline_covers_stalled_image_body_without_changing_agent_defaults() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (release, wait) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            loop {
                line.clear();
                request.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nx")
                .unwrap();
            // Leave the body incomplete until the client finishes or the
            // bounded fallback exposes a missing body deadline.
            let _ = wait.recv_timeout(Duration::from_secs(5));
        });
        let mut api = Api::new(&origin, "synthetic");
        api.agent = super::proxy::server_agent(&origin, None);
        let start = Instant::now();
        let result = api.image_with_timeout(
            Path::new("synthetic-session"),
            "synthetic-image",
            Duration::from_millis(150),
        );
        let elapsed = start.elapsed();
        let _ = release.send(());
        server.join().unwrap();
        assert!(result.is_err(), "incomplete image body must fail");
        assert!(
            elapsed < Duration::from_secs(3),
            "deadline did not release the request: {elapsed:?}"
        );
        assert_eq!(
            api.agent.config().timeouts().global,
            Some(Duration::from_secs(30))
        );
    }
}
