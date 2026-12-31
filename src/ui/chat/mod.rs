//! One open session as a self-contained view: the thread, pending requests,
//! notices and the composer. Interactive chat tabs stream their session's
//! events; saved child documents reuse the renderer without a writer/pump.
//! Each [`Chat`] tells the workspace what matters
//! outside through [`ChatEvent`].

mod actions;
mod activity_dock;
mod attachment_io;
mod attachments;
mod codex;
mod composer;
mod context_requests;
mod draft;
mod feedback;
mod generation_metrics;
mod history;
mod history_probe;
mod images;
mod links;
pub(in crate::ui) mod mobile;
mod notice;
mod patch;
mod projection;
mod pump;
mod question_card;
pub(in crate::ui) mod readonly;
mod reasoning;
mod replies;
mod requests;
mod row_layout;
mod scroller;
mod session;
use super::shared;
#[cfg(test)]
mod snapshot_tests;
use crate::primitives::spacing;
mod stamp;
mod stream_batch;
pub(in crate::ui) use stream_batch::yield_after_batch;
mod thread;
mod timeline;
mod tool_chain;
mod tool_hint;
pub(super) mod tool_row;
mod turn_copy;
mod turn_footer;
mod user_input;
mod view;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::component::{
    Theme,
    input::{InputEvent, TextareaState},
};
use gpui_kit::*;
use proteus_contracts::app_protocol::{AppSessionActivity, AppTranscriptPage};

pub(super) use session::{ChatState, Session};

use super::motion::Recent;
use super::prefs::{self, ClientPreferences};
use crate::api::Api;
use crate::preferences::{SendMode, ViewPreferences};
use crate::transcript::Transcript;
use attachments::Attachments;
use draft::SavedDraft;
use images::SentImages;
use notice::Notice;
use replies::Replies;
use scroller::ChatScroller;
use user_input::UserInputDrafts;

/// Content the host adds around the composer, e.g. extension icons. It gets
/// the chat's entity id, so the host can show it in one chat only.
pub(super) type ComposerExtras = Rc<dyn Fn(EntityId, ComposerSlot, &App) -> Option<AnyElement>>;

/// Where host content goes around the composer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ComposerSlot {
    /// The left extension section of the activity strip above the input.
    Start,
    /// The right extension section of the activity strip above the input.
    End,
    /// The bottom controls, after Attach.
    ControlsStart,
    /// The bottom controls, before Stop and Send.
    ControlsEnd,
}

pub(super) enum ChatEvent {
    /// The effective configuration path for this chat changed.
    ProfileChanged,
    SessionStateChanged(u64),
    SessionEntriesChanged {
        change: crate::transcript::Change,
        event_id: u64,
        refresh_saved_children: bool,
    },
    /// A run of this session finished.
    RunSettled,
    /// Background read projections changed the saved session list.
    CatalogUpdated,
    DraftSubmitted,
    /// A confirmed first input can precede the catalog by an entire turn.
    FirstInput {
        session_id: Option<uuid::Uuid>,
        title: String,
    },
    /// Open this exact saved subagent conversation beside its parent.
    OpenSubagent {
        child_thread_id: String,
        session: proteus_contracts::app_protocol::AppSubagentSession,
    },
    /// May arrive after the parent run ended and its progress row was folded
    /// into canonical history. Saved child documents still need the final tail.
    SubagentLifecycle {
        child_thread_id: String,
        status: String,
    },
    /// Activity of some session; every session stream carries all of them.
    Activity {
        connection: u64,
        session_dir: PathBuf,
        activity: AppSessionActivity,
    },
    /// The user sent a message, so the chat is worth keeping open.
    Sent,
}

fn row_id(name: &'static str, key: u64) -> ElementId {
    ElementId::NamedInteger(name.into(), key)
}

/// Motion key of a row's expandable details; row keys repeat across chats.
fn reveal_key(chat: EntityId, key: u64) -> SharedString {
    format!("thread-row-{chat}-{key}").into()
}

fn chain_reveal_key(chat: EntityId, head: u64) -> SharedString {
    format!("tool-chain-{chat}-{head}").into()
}

/// All resolved font metrics used by prose, native code and tool controls.
/// Theme color changes alone do not discard measurements.
#[derive(Clone, PartialEq)]
struct RowFonts {
    chat: SharedString,
    user_chat: SharedString,
    interface: SharedString,
    mono: SharedString,
    interface_size: Pixels,
    mono_size: Pixels,
}

impl RowFonts {
    fn current(cx: &App) -> Self {
        let theme = Theme::global(cx);
        Self {
            chat: prefs::chat_font(cx),
            user_chat: prefs::user_chat_font(cx),
            interface: theme.font_family.clone(),
            mono: theme.mono_font_family.clone(),
            interface_size: theme.font_size,
            mono_size: theme.mono_font_size,
        }
    }
}

fn row_sizes_changed(before: ViewPreferences, after: ViewPreferences) -> bool {
    before.scale != after.scale
        || before.chat_text != after.chat_text
        || before.chat_width != after.chat_width
        || before.compact_tools != after.compact_tools
}

impl ChatEvent {
    fn first_input(text: &str, session_id: Option<uuid::Uuid>, cx: &mut Context<Chat>) {
        let title = crate::ui::format::title_excerpt(text);
        if !title.is_empty() {
            cx.emit(Self::FirstInput {
                session_id,
                title: title.to_owned(),
            });
        }
    }

    // Context::emit queues effects FIFO. Keep the same originating event ID
    // when several Workspaces project this shared Chat into an extension.
    fn projection_id() -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }
    fn state_changed() -> Self {
        Self::SessionStateChanged(Self::projection_id())
    }
    fn entries_changed(change: crate::transcript::Change) -> Self {
        Self::entries_changed_with_child_refresh(change, true)
    }
    fn entries_changed_with_child_refresh(
        change: crate::transcript::Change,
        refresh_saved_children: bool,
    ) -> Self {
        Self::SessionEntriesChanged {
            change,
            event_id: Self::projection_id(),
            refresh_saved_children,
        }
    }
}

/// The interactive workspace supplies both the extension slots and the
/// window-bound input listener. A saved child document has neither.
struct ComposerHost {
    view: Entity<composer::ComposerPanel>,
    extras: ComposerExtras,
    _events: Subscription,
}

pub(super) struct Chat {
    api: Option<Api>,
    restarting_backend: bool,
    backend_stopped: bool,
    codex: Option<codex::Binding>,
    readonly: Option<readonly::Binding>,
    workspace: WeakEntity<crate::ui::workspace::Workspace>,
    pub session: Session,
    /// Invalidates a delayed catalog when another config snapshot was applied.
    config_generation: u64,
    catalog_read: Option<u64>,
    context_requests: context_requests::ContextRequests,
    projection_requests: context_requests::ContextRequests,
    projection_supported: bool,
    projection: crate::api::ContextProjection,
    history: history::History,
    scroller: Entity<ChatScroller>,
    thread_view: Entity<view::ChatListView>,
    scrollbar: Entity<view::ChatScrollbar>,
    composer: Entity<TextareaState>,
    composer_input: Entity<composer::ComposerInput>,
    composer_blank: bool,
    send_button: Entity<composer::SendButton>,
    transcript_entered_at: Option<std::time::Instant>,
    /// A separate view owns animation ticks so they never repaint the thread.
    thinking_caption: Entity<super::motion::Shimmer>,
    run_elapsed: Option<(std::time::Instant, Entity<tool_row::ElapsedView>)>,
    model_elapsed: Option<(std::time::Instant, Entity<tool_row::ElapsedView>)>,
    attachments: Attachments,
    image_picker_open: bool,
    attachments_loading: bool,
    /// A delayed picker/read must not land in a newer composer draft.
    attachment_generation: u64,
    /// Failed sends stay available even if a newer draft occupies the input.
    saved_drafts: Vec<SavedDraft>,
    queue_busy: bool,
    sent_images: SentImages,
    replies: Replies,
    stream_paint: pump::StreamPaint,
    row_positions: HashMap<u64, usize>,
    expanded: HashSet<u64>,
    /// Individual result/argument blocks the user asked to see in full.
    full_blocks: HashMap<u64, HashMap<tool_row::BlockPart, tool_row::Pages>>,
    /// Row-mounted presentation state survives folding and virtualization.
    /// Preparing a visible member needs no mutable transcript borrow.
    tool_diffs: RefCell<HashMap<u64, patch::PreparedDiff>>,
    patch_stats: patch::PatchStats,
    tool_command_syntax: tool_row::CommandSyntax,
    /// Resident calls in open runs; a page can evict the current header.
    open_chains: HashSet<u64>,
    chain_memory: tool_chain::ChainMemory,
    /// Rows pushed by live events, for enter motion.
    fresh_rows: Recent,
    /// Last represented row and settlement state whose timestamp was measured.
    stamp_tail: Option<(u64, bool)>,
    turn_copy: turn_footer::CopyState,
    /// Approval and question cards that just arrived, for enter motion.
    fresh_requests: Recent,
    approvals_in_flight: HashSet<String>,
    answers_in_flight: HashSet<String>,
    user_input: UserInputDrafts,
    /// Retained selection of the common strip above the input.
    activity_dock: activity_dock::DockState,
    /// Chat-bound fixed contributions; inactive tabs release their processes.
    extension_activities: HashMap<SharedString, crate::ui::extensions::ActivityContribution>,
    notice: Notice,
    composer_host: Option<ComposerHost>,
    /// Current owner; asynchronous replies follow a transferred tab.
    window_handle: AnyWindowHandle,
    /// Sizes the row heights were measured with.
    view: ViewPreferences,
    row_fonts: RowFonts,
    enter_sends: bool,
    _pump: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
    _visual_subscriptions: Vec<Subscription>,
}

impl EventEmitter<ChatEvent> for Chat {}

// Borrow only the sources: row updates and painting mutate other chat fields.
fn displayed<'a>(
    codex: Option<&'a codex::Binding>,
    history: &'a history::History,
    session: &'a Session,
) -> &'a Transcript {
    codex
        .and_then(|binding| binding.archive.as_ref())
        .unwrap_or_else(|| history.displayed(&session.transcript))
}

pub(in crate::ui) fn invalidate_height_cache() {
    scroller::invalidate_height_cache();
}

/// The chat owns renderer/font policy; its scroller only adds physical width.
fn height_layout_fingerprint(cx: &App) -> [u8; 32] {
    let fonts = RowFonts::current(cx);
    let view = prefs::visual(cx).view;
    // Source stamps were collected by extension discovery already.
    scroller::height_hash(format!(
        "scalar-v4:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{:?}:{:?}",
        env!("PROTEUS_BUILD_COMMIT"),
        fonts.chat,
        fonts.user_chat,
        fonts.interface,
        fonts.mono,
        f32::from(fonts.interface_size).to_bits(),
        f32::from(fonts.mono_size).to_bits(),
        view.scale,
        view.chat_text,
        view.chat_width,
        view.compact_tools,
        crate::version::LABEL,
        crate::ui::extensions::scalar_layout_fingerprint(cx),
        prefs::visual(cx).package_visual_settings,
    ))
}

impl Chat {
    pub fn new(
        api: Api,
        workspace: WeakEntity<crate::ui::workspace::Workspace>,
        session_dir: PathBuf,
        prepared_stream: Option<async_channel::Receiver<crate::connection::PumpItem>>,
        extras: ComposerExtras,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut chat = Self::base(
            None,
            workspace,
            Session::new(session_dir),
            extras,
            window,
            cx,
        );
        chat.attach_core(api, prepared_stream, cx);
        chat
    }

    pub(super) fn from_saved_tail(
        workspace: WeakEntity<crate::ui::workspace::Workspace>,
        session_dir: PathBuf,
        page: AppTranscriptPage,
        extras: ComposerExtras,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut chat = Self::base(
            None,
            workspace,
            Session::new(session_dir),
            extras,
            window,
            cx,
        );
        chat.apply_saved_tail(page, cx);
        chat
    }

    pub(super) fn attach_core(
        &mut self,
        api: Api,
        prepared_stream: Option<async_channel::Receiver<crate::connection::PumpItem>>,
        cx: &mut Context<Self>,
    ) {
        self.notice.clear_turn();
        let events = prepared_stream.unwrap_or_else(|| {
            crate::connection::spawn_pump(api.clone(), self.session.dir().to_path_buf())
        });
        let initial = stream_batch::initial_batch(&events);
        self.api = Some(api);
        self._pump = Some(pump::start(events, cx));
        self.apply_batch(initial, cx);
        self.load_config(cx);
    }

    pub(in crate::ui) fn resume_failed(&mut self, error: String, cx: &mut Context<Self>) {
        self.session.stream_disconnected(error);
        cx.emit(ChatEvent::state_changed());
        cx.notify();
    }

    pub(super) fn core_stopped(&mut self, connection: u64, report: &str, cx: &mut Context<Self>) {
        if self.core_connection() != Some(connection) {
            return;
        }
        self._pump = None;
        self.config_generation = self.config_generation.wrapping_add(1);
        self.context_requests.retire_connection();
        self.reset_projection(cx);
        self.session.stream_disconnected(report.to_owned());
        self.backend_stopped = true;
        self.session.pending = None;
        self.approvals_in_flight.clear();
        self.answers_in_flight.clear();
        cx.emit(ChatEvent::state_changed());
        cx.notify();
    }

    pub(super) fn core_connection(&self) -> Option<u64> {
        self.api.as_ref().map(Api::connection_id)
    }

    pub(super) fn set_restarting_backend(&mut self, restarting: bool, cx: &mut Context<Self>) {
        self.restarting_backend = restarting;
        cx.notify();
    }

    pub(super) fn finish_backend_restart(
        &mut self,
        api: Api,
        result: anyhow::Result<()>,
        cx: &mut Context<Self>,
    ) {
        self.set_restarting_backend(false, cx);
        match result {
            Ok(()) => {
                self.backend_stopped = false;
                self.attach_core(api, None, cx);
            }
            Err(error) => {
                self.backend_restart_failed(&format!("Не удалось восстановить чат. {error:#}"), cx)
            }
        }
    }

    pub(super) fn backend_restart_failed(&mut self, detail: &str, cx: &mut Context<Self>) {
        self.set_restarting_backend(false, cx);
        self.session.stream_disconnected(detail.to_owned());
        cx.emit(ChatEvent::state_changed());
    }

    fn base(
        api: Option<Api>,
        workspace: WeakEntity<crate::ui::workspace::Workspace>,
        session: Session,
        extras: ComposerExtras,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut chat = Self::transcript_view(api, workspace, session, window, cx);
        chat.bind_composer(extras, window, cx);
        chat
    }

    fn transcript_view(
        api: Option<Api>,
        workspace: WeakEntity<crate::ui::workspace::Workspace>,
        session: Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let autoscroll = prefs::visual(cx).view.autoscroll;
        let scroller = cx.new(|_| ChatScroller::new(autoscroll));
        let enter_sends = prefs::current(cx).send == SendMode::Enter;
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 12)
                .placeholder("Сообщение для Proteus")
                .placeholder_opacity(0.65)
                .submit_on_enter(enter_sends)
                .submit_on_secondary_enter()
        });
        let owner = cx.weak_entity();
        let subscriptions = vec![
            App::subscribe(
                cx,
                &scroller,
                move |_, event: &scroller::HistoryEdge, cx| {
                    let Some(chat) = owner.upgrade() else { return };
                    // Even a no-op Chat update invalidates retained rows. Codex must
                    // still see direction changes while its own read is in flight.
                    if matches!(event, scroller::HistoryEdge::Page(_)) {
                        let state = chat.read(cx);
                        if state.codex.is_none() && state.history.page_blocked() {
                            return;
                        }
                    }
                    chat.update(cx, |this, cx| match *event {
                        scroller::HistoryEdge::Page(direction) => this.load_history(direction, cx),
                        scroller::HistoryEdge::StartupFill => this.fill_startup_tail(cx),
                    });
                },
            ),
            cx.subscribe(&scroller, |this, _, _: &scroller::LatestRequested, cx| {
                this.show_latest(cx)
            }),
            cx.subscribe(&scroller, |this, _, event: &scroller::HistorySeek, cx| {
                this.seek_history(event.0, cx)
            }),
            cx.subscribe(
                &scroller,
                |this, _, _: &scroller::HistorySeekCanceled, cx| this.cancel_history_seek(cx),
            ),
        ];
        let visual_subscriptions = Self::observe_visual_preferences(window, cx);
        let chat = cx.weak_entity();
        let send_button = cx.new(|_| composer::SendButton::new(chat.clone()));
        let composer_input =
            cx.new(|_| composer::ComposerInput::new(chat.clone(), composer.clone()));
        let thread_view = cx.new(|cx| view::ChatListView::new(chat, scroller.clone(), cx));
        let scrollbar = cx.new(|cx| view::ChatScrollbar::new(&scroller, &thread_view, cx));
        let row_positions = session
            .transcript
            .entries()
            .iter()
            .enumerate()
            .map(|(row, entry)| (entry.key, row))
            .collect();
        Self {
            api,
            restarting_backend: false,
            backend_stopped: false,
            workspace,
            codex: None,
            readonly: None,
            session,
            config_generation: 0,
            catalog_read: None,
            context_requests: context_requests::ContextRequests::default(),
            projection_requests: Default::default(),
            projection_supported: false,
            projection: Default::default(),
            history: history::History::default(),
            scroller,
            thread_view,
            scrollbar,
            composer,
            composer_input,
            composer_blank: true,
            send_button,
            transcript_entered_at: None,
            thinking_caption: cx.new(|_| super::motion::Shimmer::new("Думаю")),
            run_elapsed: None,
            model_elapsed: None,
            attachments: Attachments::default(),
            image_picker_open: false,
            attachments_loading: false,
            attachment_generation: 0,
            saved_drafts: Vec::new(),
            queue_busy: false,
            sent_images: SentImages::default(),
            replies: Replies::default(),
            stream_paint: pump::StreamPaint::Visible,
            row_positions,
            expanded: HashSet::new(),
            full_blocks: HashMap::new(),
            tool_diffs: RefCell::default(),
            patch_stats: patch::PatchStats::default(),
            tool_command_syntax: tool_row::CommandSyntax::default(),
            open_chains: HashSet::new(),
            chain_memory: Default::default(),
            fresh_rows: Recent::default(),
            stamp_tail: None,
            turn_copy: Default::default(),
            fresh_requests: Recent::with_window(std::time::Duration::from_millis(500)),
            approvals_in_flight: HashSet::new(),
            answers_in_flight: HashSet::new(),
            user_input: UserInputDrafts::default(),
            activity_dock: activity_dock::DockState::default(),
            extension_activities: HashMap::new(),
            notice: Notice::default(),
            composer_host: None,
            window_handle: window.window_handle(),
            view: prefs::visual(cx).view,
            row_fonts: RowFonts::current(cx),
            enter_sends,
            _pump: None,
            _subscriptions: subscriptions,
            _visual_subscriptions: visual_subscriptions,
        }
    }

    fn observe_visual_preferences(window: &Window, cx: &mut Context<Self>) -> Vec<Subscription> {
        vec![
            cx.observe_global_in::<ClientPreferences>(window, |this, _, cx| {
                this.preferences_changed(cx)
            }),
            cx.observe_global_in::<prefs::WindowVisualPreferences>(window, |this, _, cx| {
                this.preferences_changed(cx)
            }),
            cx.observe_global_in::<Theme>(window, |this, _, cx| this.refresh_row_metrics(cx)),
        ]
    }

    fn preferences_changed(&mut self, cx: &mut Context<Self>) {
        let before = self.extension_activities.len();
        self.extension_activities.retain(|id, _| {
            crate::ui::extensions::is_enabled(id.as_ref(), cx)
                && crate::ui::extensions::find(id.as_ref())
                    .is_some_and(|entry| entry.manifest.surfaces.activity.is_some())
        });
        if before != self.extension_activities.len() {
            cx.notify();
        }
        let enter_sends = prefs::current(cx).send == SendMode::Enter;
        if self.enter_sends != enter_sends {
            self.enter_sends = enter_sends;
            self.composer
                .update(cx, |state, cx| state.set_submit_on_enter(enter_sends, cx));
        }
        self.refresh_row_metrics(cx);
    }

    fn refresh_row_metrics(&mut self, cx: &mut Context<Self>) {
        let view = prefs::visual(cx).view;
        let fonts = RowFonts::current(cx);
        let remeasure = row_sizes_changed(self.view, view) || self.row_fonts != fonts;
        let autoscroll_changed = self.view.autoscroll != view.autoscroll;
        let markers_changed = self.view.turn_markers != view.turn_markers;
        if markers_changed && !view.turn_markers {
            let timeline = self.thread_view.read(cx).timeline.clone();
            timeline.update(cx, |timeline, _| timeline.hide());
        }
        let appearance_changed = self.view.surface_radius != view.surface_radius;
        let footer_changed = self.view.turn_time != view.turn_time
            || self.view.turn_model != view.turn_model
            || self.view.turn_tps != view.turn_tps
            || self.view.turn_input != view.turn_input
            || self.view.turn_output != view.turn_output
            || self.view.turn_cache != view.turn_cache
            || self.view.turn_order != view.turn_order
            || self.view.turn_info_always != view.turn_info_always;
        self.view = view;
        self.row_fonts = fonts;
        if (footer_changed || markers_changed) && !remeasure {
            // The fixed footer slot keeps its height, including on hover.
            self.thread_view.update(cx, |_, cx| cx.notify());
        }
        if remeasure || autoscroll_changed {
            self.scroller.update(cx, |scroller, cx| {
                if autoscroll_changed {
                    scroller.set_autoscroll(view.autoscroll, cx);
                }
                if remeasure {
                    scroller.remeasure(cx);
                }
            });
        }
        if appearance_changed || remeasure {
            // Rebuild row typography and retained child roots, including labels
            // and marked spans; measuring only the scroller is insufficient.
            cx.notify();
        }
    }

    /// Retain the session stream, transcript, input and native content while
    /// moving their window ownership. No second chat or backend is created.
    pub(in crate::ui) fn rehost(
        &mut self,
        workspace: WeakEntity<crate::ui::workspace::Workspace>,
        extras: ComposerExtras,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rehost_window(workspace, window, cx);
        self.bind_composer(extras, window, cx);
    }

    pub(in crate::ui) fn rehost_window(
        &mut self,
        workspace: WeakEntity<crate::ui::workspace::Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.window_handle = window.window_handle();
        self._visual_subscriptions = Self::observe_visual_preferences(window, cx);
        self.preferences_changed(cx);
        self.extension_activities.clear();
        self.workspace = workspace.clone();
        self.composer
            .update(cx, |composer, cx| composer.rehost(window, cx));
        self.replies.rehost(workspace, window, cx);
        if let Some(binding) = &mut self.codex {
            for input in binding.answers.values() {
                input.update(cx, |state, cx| state.rehost(window, cx));
            }
        }
        self.scroller
            .update(cx, |scroller, cx| scroller.remeasure(cx));
        cx.notify();
    }

    fn composer_extra(&self, slot: ComposerSlot, cx: &Context<Self>) -> Option<AnyElement> {
        (self.composer_host.as_ref()?.extras)(cx.entity_id(), slot, cx)
    }

    fn bind_composer(&mut self, extras: ComposerExtras, window: &Window, cx: &mut Context<Self>) {
        let events = cx.subscribe_in(
            &self.composer,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if this.readonly.is_some() {
                    return;
                }
                if matches!(event, InputEvent::Change) {
                    let blank = this.composer.read(cx).is_blank();
                    if this.composer_blank != blank {
                        this.composer_blank = blank;
                        this.update_send_button(cx);
                        // Only a pending approval also displays the composer's shortcut.
                        if this
                            .session
                            .pending
                            .as_ref()
                            .is_some_and(|p| !p.approvals.is_empty())
                        {
                            cx.notify();
                        }
                    }
                    return;
                }
                let InputEvent::PressEnter { secondary, shift } = *event else {
                    return;
                };
                let sends = match prefs::current(cx).send {
                    SendMode::Enter => !shift,
                    SendMode::CtrlEnter => secondary,
                };
                if !sends {
                    return;
                }
                let empty = this.composer.read(cx).is_blank() && this.attachments.is_empty();
                if empty {
                    this.advance_pending_question(window, cx);
                } else {
                    this.send(window, cx);
                }
            },
        );
        let chat = cx.weak_entity();
        self.composer_host = Some(ComposerHost {
            view: cx.new(|_| composer::ComposerPanel(chat)),
            extras,
            _events: events,
        });
    }

    pub(in crate::ui) fn supports_core(&self) -> bool {
        self.api.is_some() && self.readonly.is_none()
    }

    fn archived(&self) -> bool {
        self.codex.as_ref().map_or_else(
            || self.history.archived(),
            |binding| binding.archive.is_some(),
        )
    }

    /// Nothing was said or typed here yet, so the chat can go unnoticed.
    pub fn is_blank(&self, cx: &App) -> bool {
        self.session.transcript.entries().is_empty() && !self.has_unfinished_work(cx)
    }

    pub(super) fn has_unfinished_work(&self, cx: &App) -> bool {
        self.has_draft(cx)
            || self.queue_busy
            || !self.saved_drafts.is_empty()
            || self.session.feedback.visible_sends().next().is_some()
            || self.session.running()
            || self
                .session
                .pending
                .as_ref()
                .is_some_and(|pending| !pending.user_inputs.is_empty())
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        if let Some(binding) = &self.readonly {
            binding.focus.focus(window, cx);
            return;
        }
        self.composer
            .update(cx, |state, cx| state.focus(window, cx));
    }

    /// Runs a blocking server call off the UI thread; failures become the
    /// chat's notice.
    fn call<R: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        job: impl FnOnce(&Api) -> anyhow::Result<R> + Send + 'static,
        done: impl FnOnce(&mut Self, R, &mut Context<Self>) + 'static,
    ) {
        self.call_result(cx, job, move |this, result, cx| match result {
            Ok(value) => done(this, value, cx),
            Err(error) => this.show_notice(format!("{error:#}"), cx),
        });
    }

    fn call_result<R: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        job: impl FnOnce(&Api) -> anyhow::Result<R> + Send + 'static,
        done: impl FnOnce(&mut Self, anyhow::Result<R>, &mut Context<Self>) + 'static,
    ) {
        self.call_in_window(cx, job, move |this, result, _, cx| done(this, result, cx));
    }

    fn call_in_window<R: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        job: impl FnOnce(&Api) -> anyhow::Result<R> + Send + 'static,
        done: impl FnOnce(&mut Self, anyhow::Result<R>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        // Read-only documents deliberately cannot run session commands. Their
        // history/images use explicit read APIs outside this command helper.
        if self.readonly.is_some() {
            return;
        }
        let Some(api) = self.api.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { job(&api) })
                .await;
            let Ok(handle) = this.read_with(cx, |this, _| this.window_handle) else {
                return;
            };
            handle
                .update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| {
                        done(this, result, window, cx);
                        cx.notify();
                    })
                    .ok();
                })
                .ok();
        })
        .detach();
    }
}

impl Focusable for Chat {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.readonly.as_ref().map_or_else(
            || self.composer.focus_handle(cx),
            |binding| binding.focus.clone(),
        )
    }
}

#[cfg(test)]
mod metric_tests {
    use super::{ViewPreferences, row_sizes_changed};

    #[test]
    fn scrolling_policy_and_corner_style_preserve_visited_row_sizes() {
        let before = ViewPreferences::default();
        let mut after = before;
        after.autoscroll = !before.autoscroll;
        after.surface_radius = 0;
        assert!(!row_sizes_changed(before, after));

        // Independent geometry changes must still invalidate sizes even
        // when the non-geometric settings changed in the same update.
        after.chat_text += 1;
        assert!(row_sizes_changed(before, after));
        after.chat_text = before.chat_text;
        after.compact_tools = !before.compact_tools;
        assert!(row_sizes_changed(before, after));
    }
}
