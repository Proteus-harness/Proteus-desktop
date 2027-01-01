use proteus_contracts::{
    app_protocol::{AppApprovalRequest, AppServerEvent, AppTranscriptTool},
    contracts::UserInputRequest,
    domain::Event,
};
use proteus_remote::{Choice, Error, Message, Prompt, Question, Role, State, Updates};
use std::{borrow::Cow, path::PathBuf, sync::Arc, time::Duration};

use super::super::{
    patch::{MEASURE_CACHE_MIN_BYTES, ToolScalarCache, displayed_patch},
    session::Session,
    stamp::{TurnEnd, compact_receipt, turn_end},
    stream_batch::{self, BatchItem},
};
use super::{Address, children, quota};
use crate::{
    api::{Api, ContextProjection},
    connection::{self, PumpItem},
    context_usage::ContextUsage,
    transcript::{Change, Entry, Role as LocalRole},
};
use proteus_contracts::app_protocol::{AppTranscriptCursor, AppTranscriptPage};
use proteus_remote::{ChildPage, HistoryCursor, HistoryPage};
use uuid::Uuid;

// Full replacement states allow a phone to recover after missing any number of
// intermediate frames. Bound the visible tail and the update cadence on mobile.
const ROWS: usize = 100;
const TEXT_BUDGET: usize = 96 * 1024;
const INTERVAL: Duration = Duration::from_millis(75);
const PROMPT_LIMIT: usize = 48 * 1024;

pub(super) fn queue_control(
    row: &proteus_contracts::app_protocol::AppQueuedUserMessage,
    bytes: usize,
) -> proteus_remote::QueueControl {
    proteus_remote::QueueControl {
        editable: row.image_count == 0
            && bytes == row.text.len()
            && (1..=proteus_remote::MAX_TEXT).contains(&bytes),
        retained: row.retained,
    }
}

pub(super) fn approval(request: &AppApprovalRequest) -> Option<Prompt> {
    // A question can require approval before its typed input request exists.
    // Apply the same desktop-only rule at both points in its lifecycle.
    let args = &request.call.args;
    if request.call.name == "request_user_input" {
        let private = |item: &serde_json::Value| {
            ["is_secret", "secret"]
                .iter()
                .any(|key| item.get(*key).is_some_and(|v| v.as_bool() != Some(false)))
        };
        let questions = args.get("questions")?.as_array()?;
        if private(args) || questions.iter().any(private) {
            return None;
        }
    }
    // The detail must arrive complete or not at all. Keep the same
    // byte limit and pretty JSON, but refuse as soon as the writer crosses
    // it instead of allocating a full pretty-printed response first.
    use std::io::{self, Write};
    #[derive(Default)]
    struct Detail(Vec<u8>);
    impl Write for Detail {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > PROMPT_LIMIT - self.0.len() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut detail = Detail::default();
    write!(
        &mut detail,
        "{}\n{}\n\n",
        request.reason,
        request.cwd.display()
    )
    .ok()?;
    serde_json::to_writer_pretty(&mut detail, args).ok()?;
    Some(Prompt::Approval {
        id: request.approval_id.clone(),
        title: request.call.name.clone(),
        detail: String::from_utf8(detail.0).ok()?,
    })
}

pub(super) fn input(request: &UserInputRequest) -> Option<Prompt> {
    if !(1..=32).contains(&request.questions.len()) || !input_raw_fits(request)
    {
        return None;
    }
    let prompt = Prompt::Input {
        id: request.request_id.clone(),
        title: request.title.clone().unwrap_or_else(|| "Вопрос".into()),
        questions: request
            .questions
            .iter()
            .map(|q| Question {
                id: q.id.clone(),
                header: q.header.clone(),
                question: q.question.clone(),
                multi_select: q.multi_select,
                is_other: q.is_other,
                options: q
                    .options
                    .iter()
                    .map(|item| Choice {
                        label: item.label.clone(),
                        description: item.description.clone(),
                    })
                    .collect(),
            })
            .collect(),
    };
    crate::json_size::bounded(&prompt, PROMPT_LIMIT, "mobile input exceeds prompt limit").ok()?;
    Some(prompt)
}

// The serialized mobile strings cannot occupy fewer bytes than their UTF-8
// input, and each option has at least one structural byte. Check that lower
// bound with the privacy gate before allocating the owned projection.
#[inline]
fn input_raw_fits(request: &UserInputRequest) -> bool {
    let mut size = request.request_id.len()
        .saturating_add(request.title.as_deref().unwrap_or("Вопрос").len());
    for q in &request.questions {
        if q.is_secret {
            return false;
        }
        size = size.saturating_add(q.id.len())
            .saturating_add(q.header.len())
            .saturating_add(q.question.len())
            .saturating_add(q.options.len());
        if size > PROMPT_LIMIT {
            return false;
        }
        for item in &q.options {
            size = size.saturating_add(item.label.len()).saturating_add(item.description.len());
            if size > PROMPT_LIMIT {
                return false;
            }
        }
    }
    size <= PROMPT_LIMIT
}

struct View {
    address: Address,
    title: String,
    first: Option<String>,
    session: Session,
    history: Option<AppTranscriptCursor>,
    epoch: Uuid,
    baseline: bool,
    summaries: bool,
    tool_stats: Option<ToolCountsCache>,
    context: Arc<ContextProjection>,
    refresh_context: bool,
    refresh_quota: bool,
    quota: Option<proteus_remote::Quota>,
    live_usage: Option<proteus_remote::TurnInfo>,
    volume: Option<super::volume::Volume>,
}

impl View {
    fn apply(&mut self, item: BatchItem) -> Result<bool, Error> {
        let event = match item {
            BatchItem::Text(run) => return Ok(self.session.apply_text_run(run).shown()),
            BatchItem::Barrier(PumpItem::Connected) => {
                self.session.stream_connected();
                return Ok(false);
            }
            BatchItem::Barrier(PumpItem::Disconnected(_)) => return Err(Error::Unavailable),
            BatchItem::Barrier(PumpItem::Event(event)) => *event,
        };
        let session = &mut self.session;
        let Some(previous) = session.cursor.accept_with_previous(&event) else {
            return Ok(false);
        };
        match event {
            AppServerEvent::SessionSnapshot { snapshot } => {
                self.address.bind(snapshot.session_id)?;
                // A paged suffix can start on any turn. Never promote one
                // of those prompts (or a queued/assistant row) to a name.
                if snapshot.history.as_ref().is_none_or(|h| h.before == 0)
                    && let Some(first) = snapshot.transcript.iter().find(|m| m.role == "user")
                {
                    self.first = super::title(&first.text);
                }
                if self.history != snapshot.history || !previous.same_stream {
                    self.epoch = Uuid::new_v4();
                }
                if !previous.same_stream
                    || session.root_thread != snapshot.root_thread_id
                    || session.execution.active.as_ref().map(|run| &run.run_id)
                        != snapshot.execution.active.as_ref().map(|run| &run.run_id)
                {
                    self.live_usage = None;
                }
                self.refresh_quota |= !self.baseline || !previous.same_stream;
                self.history = snapshot.history.clone();
                session.apply_tail_snapshot(*snapshot, previous);
                self.baseline = true;
                self.refresh_context = true;
            }
            AppServerEvent::EventStreamLagged { .. } => {
                // Pending requests have their own complete snapshots and
                // clock. A dropped transcript event does not clear them.
                self.baseline = false;
                return Ok(false);
            }
            AppServerEvent::ModulesReloaded { .. } => {
                self.refresh_quota = true;
                return Ok(false);
            }
            AppServerEvent::ExecutionUpdated { execution } => {
                self.refresh_context |= session.running() && execution.active.is_none();
                if session.execution.active.as_ref().map(|run| &run.run_id)
                    != execution.active.as_ref().map(|run| &run.run_id)
                {
                    self.live_usage = None;
                }
                session.feedback.execution(&execution);
                session.execution = execution;
            }
            AppServerEvent::Runtime { envelope } => {
                let before = session.feedback.model_wait_started();
                session.runtime_feedback(&envelope);
                if let Event::TokenUsageUpdated { usage } = &envelope.event
                    && session
                        .root_thread
                        .is_none_or(|root| root == envelope.thread_id)
                {
                    self.refresh_context = true;
                    session.context = Some(ContextUsage::from_event(usage));
                    // The execution lifecycle brackets the run. Turn IDs are
                    // not run IDs, and estimates aren't provider counts.
                    if session.execution.active.is_some()
                        && let Some(actual) = &usage.actual
                    {
                        let model = usage.model.model.trim();
                        self.live_usage = Some(proteus_remote::TurnInfo {
                            input_tokens: Some(actual.input_tokens.into()),
                            cached_input_tokens: actual.cached_input_tokens.map(u64::from),
                            output_tokens: Some(actual.output_tokens.into()),
                            tps: None,
                            model: model[..model.floor_char_boundary(256.min(model.len()))]
                                .to_owned(),
                        });
                    }
                    return Ok(true);
                }
                let change = session
                    .transcript
                    .apply_runtime_owned(envelope.thread_id, envelope.event);
                if change == Change::None {
                    // Phase-only edges need a snapshot too. The phone ticks
                    // locally, so a retry must not publish another start.
                    return Ok(before != session.feedback.model_wait_started());
                }
            }
            AppServerEvent::UserMessageSubmitted { text, images } => {
                if session.transcript.entries().is_empty()
                    && self.history.as_ref().is_none_or(|h| h.before == 0)
                {
                    self.first = super::title(&text);
                }
                session.transcript.push_user(None, &text, images);
            }
            AppServerEvent::PendingRequestsUpdated { snapshot } => {
                if !session.pending_cursor.accept_stream(
                    &snapshot.session_id,
                    &snapshot.stream_id,
                    snapshot.seq,
                ) {
                    return Ok(false);
                }
                session.pending = Some(snapshot.into());
            }
            // Shutdown also stops or restarts Core; it does not identify a deletion.
            AppServerEvent::Shutdown => return Err(Error::Unavailable),
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn start(&self) -> usize {
        self.history.as_ref().map_or(0, |h| h.before)
    }

    fn previous(&self, cursor: HistoryCursor) -> Result<Source, Error> {
        if !self.baseline || cursor.epoch != self.epoch || cursor.before == 0 {
            return Err(Error::Stale);
        }
        if cursor.before <= self.start() {
            let mut at = self.history.clone().ok_or(Error::Stale)?;
            at.before = cursor.before;
            return Ok(Source::Archive(at, self.context.clone(), self.summaries));
        }
        let entries = self.session.transcript.entries();
        let end = cursor.before - self.start();
        if end > entries.len() {
            return Err(Error::Stale);
        }
        let (page, offers) =
            older_page(entries, end, cursor, false, &self.context, self.summaries)?;
        Ok(Source::Loaded(page, offers))
    }

    #[cfg(test)]
    fn state(&mut self) -> State {
        self.snapshot(None)
    }

    fn live_sample(&self) -> Option<proteus_remote::TurnInfo> {
        let mut sample = self.live_usage.clone();
        if self.session.running()
            && let Some(metrics) = self.session.generation_metrics()
            && let Some(tps) = metrics.live_tps
        {
            let name = metrics.model.model.trim();
            let name = &name[..name.floor_char_boundary(256.min(name.len()))];
            if sample.as_ref().is_none_or(|s| s.model != name) {
                sample = Some(proteus_remote::TurnInfo {
                    input_tokens: None, cached_input_tokens: None, output_tokens: None,
                    tps: Some(tps), model: name.to_owned(),
                });
            } else if let Some(sample) = &mut sample {
                sample.tps = Some(tps);
            }
        }
        sample
    }

    fn snapshot(&mut self, tools: Option<&super::details::Watch>) -> State {
        let session = &self.session;
        let mut state = State {
            chat: self.address.id.clone(),
            title: self.title.clone(),
            context: session
                .context
                .as_ref()
                .map(|c| proteus_remote::ContextUsage {
                    used: c.used,
                    max: c.max,
                    trigger: c.trigger,
                    breakdown: c.breakdown.as_deref().cloned(),
                }),
            session_usage: self.volume.as_ref().map(|(counts, _)| counts.clone()),
            cache: self.volume.as_ref().map(|(_, cache)| cache.clone()),
            live_usage: self.live_sample(),
            model_wait_ms: session
                .feedback
                .model_wait_started()
                .filter(|_| session.feedback.active(&session.execution))
                .map(|start| start.elapsed().as_millis() as u64),
            quota: self.quota.clone(),
            run_id: session
                .execution
                .active
                .as_ref()
                .map(|run| run.run_id.clone()),
            truncated: self.history.as_ref().is_some_and(|h| h.before > 0),
            ..Default::default()
        };
        let mut remaining = TEXT_BUDGET;
        if let Some(pending) = session.pending.as_deref() {
            for item in &pending.approvals {
                state
                    .requests
                    .push(approval(item).unwrap_or_else(|| Prompt::Desktop {
                        id: item.approval_id.clone(),
                        title: "Проверьте полное действие на компьютере".into(),
                    }));
            }
            for item in &pending.user_inputs {
                state
                    .requests
                    .push(input(item).unwrap_or_else(|| Prompt::Desktop {
                        id: item.request_id.clone(),
                        title: "Ответьте на компьютере".into(),
                    }));
            }
            // Queue entries share the 100-row envelope with history. The Android
            // decoder rejects an entire frame if even one extra row is appended.
            for item in pending.queued_user_messages.iter().rev() {
                if state.messages.len() >= ROWS {
                    state.truncated = true;
                    break;
                }
                let prefix = if item.retained {
                    "Черновик · "
                } else {
                    "В очереди · "
                };
                if remaining <= prefix.len() {
                    remaining = 0;
                    state.truncated = true;
                    break;
                }
                let text = tail(&item.text, remaining - prefix.len(), &mut state.truncated);
                remaining = remaining.saturating_sub(prefix.len() + item.text.len());
                state
                    .queue_controls
                    .insert(item.message_id, queue_control(item, text.len()));
                state.messages.push(Message {
                    id: format!("queued-{}", item.message_id),
                    role: Role::User,
                    text: format!("{prefix}{text}"),
                    streaming: false,
                    outside_context: false,
                    prefix: None,
                    child: None,
                    timestamp_ms: None,
                    tool_name: None,
                    tool_status: None,
                    tool_span: None,
                    tool_layout: None,
                    turn: None,
                });
            }
        }
        let entries = session.transcript.entries();
        let mut progress = crate::transcript::subagent::ProgressRows::default();
        let mut first = entries.len();
        let mut indices = Vec::new();
        for (index, row) in entries.iter().enumerate().rev() {
            if state.messages.len() >= ROWS || remaining == 0 {
                state.truncated = true;
                break;
            }
            // Match the desktop transcript: only the typed child card is visible
            // when it represents a task receipt. Advance raw history as usual.
            if progress.hides(entries, row) {
                first = index;
                continue;
            }
            if !state.messages.is_empty() && oversized_plain_row(row, remaining) {
                // The cursor will revisit this row. Do not allocate a suffix
                // which cannot be sent in this already populated frame.
                state.truncated = true;
                break;
            }
            let mut bytes = remaining;
            let mut short = false;
            let Some(mut msg) = message(
                entries,
                index,
                &self.context,
                self.summaries,
                &mut bytes,
                &mut short,
            ) else {
                first = index;
                continue;
            };
            // Do not split an ordinary row simply because other rows (including
            // queued drafts) spent this frame's budget. Fetch it on the next page.
            if short && !state.messages.is_empty() {
                state.truncated = true;
                break;
            }
            first = index;
            remaining = bytes;
            if short {
                state.truncated = true;
                if let Some(watch) = tools {
                    mark_prefix(
                        row,
                        &mut msg,
                        HistoryCursor {
                            watch: watch.id,
                            epoch: self.epoch,
                            before: self.start() + index + 1,
                            text_end: None,
                        },
                    );
                }
            }
            indices.push(index);
            state.messages.push(msg);
        }
        state.messages.reverse();
        indices.reverse();
        project_details(
            entries,
            &indices,
            &mut state.messages,
            PageWindow {
                first,
                end: entries.len(),
                base: self.start(),
            },
            Some(!session.running()),
            self.tool_stats.as_mut(),
            self.summaries,
        );
        // A one-shot viewport has nothing to reuse. Only a subsequent
        // snapshot may admit measured tools; the slot array is still lazy.
        self.tool_stats.get_or_insert_with(ToolCountsCache::default);
        if let Some(tools) = tools {
            tools.update(entries, &indices, &mut state.messages);
            let before = self.start() + first;
            state.older = (before > 0).then_some(HistoryCursor {
                watch: tools.id,
                epoch: self.epoch,
                before,
                text_end: None,
            });
        }
        state
    }
}

pub(super) struct Read {
    pub cursor: HistoryCursor,
    pub reply: std::sync::mpsc::SyncSender<Result<Source, Error>>,
}
pub(super) enum Source {
    Loaded(HistoryPage, Vec<children::Offer>),
    Archive(AppTranscriptCursor, Arc<ContextProjection>, bool),
}

pub(super) fn archived(
    page: AppTranscriptPage,
    at: &AppTranscriptCursor,
    cursor: HistoryCursor,
    context: &ContextProjection,
    summaries: bool,
) -> Result<(HistoryPage, Vec<children::Offer>), Error> {
    if !super::super::history::page_matches(at, &page)
        || at.before != cursor.before
        || page.total < at.before
    {
        return Err(Error::Stale);
    }
    let mut messages = page.messages;
    // The continuation projects a single final row. Only its immediate
    // predecessor can affect visibility (the manual compaction receipt).
    // An older server may still return a full page; do not create shared
    // transcript entries or copy large unrelated texts for that reply.
    if cursor.text_end.is_some() && messages.len() > 2 {
        messages.drain(..messages.len() - 2);
    }
    let mut transcript = crate::transcript::Transcript::default();
    transcript.replace_snapshot(messages);
    let entries = transcript.entries();
    older_page(entries, entries.len(), cursor, true, context, summaries)
}

// A continuation must never turn a projected tool name or hidden reasoning
// into a means of reading raw transcript fields. Only use the exact same
// display text as message(), and only on a verified watch/revision.
fn readable_text(row: &Entry) -> Option<&str> {
    (row.tool.is_none() && row.subagent.is_none() && row.role != LocalRole::Reasoning)
        .then(|| row.display_text())
}

fn oversized_plain_row(row: &Entry, remaining: usize) -> bool {
    // The displayed system message can be smaller than the raw diagnostic.
    // Tool labels and image placeholders still use normal admission below.
    row.text.len() > remaining && readable_text(row).is_some_and(|text| text.len() > remaining)
}

fn mark_prefix(row: &Entry, msg: &mut Message, mut cursor: HistoryCursor) {
    if let Some(text) = readable_text(row)
        && text.len() > msg.text.len()
    {
        cursor.text_end = Some(text.len() - msg.text.len());
        msg.prefix = Some(cursor);
    }
}

fn older_page(
    entries: &[Entry],
    end: usize,
    cursor: HistoryCursor,
    archive: bool,
    context: &ContextProjection,
    summaries: bool,
) -> Result<(HistoryPage, Vec<children::Offer>), Error> {
    if end == 0 || end > entries.len() || cursor.before < end {
        return Err(Error::Stale);
    }
    if let Some(stop) = cursor.text_end {
        let row = &entries[end - 1];
        let text = readable_text(row)
            .and_then(|text| text.get(..stop))
            .filter(|s| !s.is_empty())
            .ok_or(Error::Stale)?;
        let mut partial = false;
        let chunk = tail(text, TEXT_BUDGET, &mut partial);
        let mut empty = 0;
        let mut omitted = false;
        let mut msg = message(
            entries,
            end - 1,
            context,
            summaries,
            &mut empty,
            &mut omitted,
        )
        .ok_or(Error::Stale)?;
        if archive {
            msg.id = format!("saved-{}", cursor.before - 1);
        }
        msg.text = chunk.to_owned();
        msg.prefix = partial.then_some(HistoryCursor {
            text_end: Some(stop - chunk.len()),
            ..cursor
        });
        return Ok((
            HistoryPage {
                messages: vec![msg],
                older: None,
                clipped: partial,
            },
            vec![],
        ));
    }
    let (page, offers) = row_page(
        entries,
        end,
        cursor.before,
        archive,
        Some(cursor),
        context,
        summaries,
    );
    Ok((
        HistoryPage {
            messages: page.messages,
            older: page.older.map(|before| HistoryCursor { before, ..cursor }),
            clipped: page.clipped,
        },
        offers,
    ))
}

pub(super) fn child_page(
    page: AppTranscriptPage,
    at: Option<&AppTranscriptCursor>,
    summaries: bool,
) -> Result<(ChildPage, Vec<children::Offer>), Error> {
    let before = at.map_or(page.total, |at| at.before);
    if page.start.checked_add(page.messages.len()) != Some(before)
        || (before > 0 && page.messages.is_empty())
        || at.is_some_and(|at| !super::super::history::page_matches(at, &page))
    {
        return Err(Error::Stale);
    }
    let mut transcript = crate::transcript::Transcript::default();
    transcript.replace_snapshot(page.messages);
    let entries = transcript.entries();
    // No parent context marks, detail handles or parent text cursors on children.
    Ok(row_page(
        entries,
        entries.len(),
        before,
        true,
        None,
        &ContextProjection::default(),
        summaries,
    ))
}

fn row_page(
    entries: &[Entry],
    end: usize,
    before: usize,
    archive: bool,
    cursor: Option<HistoryCursor>,
    context: &ContextProjection,
    summaries: bool,
) -> (ChildPage, Vec<children::Offer>) {
    let mut remaining = TEXT_BUDGET;
    let mut clipped = false;
    let mut messages = Vec::new();
    let mut indices = Vec::new();
    let mut first = end;
    let mut progress = crate::transcript::subagent::ProgressRows::default();
    for index in (end.saturating_sub(ROWS)..end).rev() {
        let row = &entries[index];
        if progress.hides(entries, row) {
            first = index;
            continue;
        }
        if !messages.is_empty() && oversized_plain_row(row, remaining) {
            break;
        }
        let mut bytes = remaining;
        let mut short = false;
        let Some(mut msg) = message(entries, index, context, summaries, &mut bytes, &mut short)
        else {
            first = index;
            continue;
        };
        if short && !messages.is_empty() {
            break;
        }
        first = index;
        remaining = bytes;
        if short && let Some(cursor) = cursor {
            // Only the newest visible row can consume a full page by itself.
            mark_prefix(
                row,
                &mut msg,
                HistoryCursor {
                    before: cursor.before - (end - index - 1),
                    ..cursor
                },
            );
        }
        clipped |= short;
        messages.push(msg);
        indices.push(index);
        if remaining == 0 {
            break;
        }
    }
    messages.reverse();
    indices.reverse();
    project_details(
        entries,
        &indices,
        &mut messages,
        PageWindow {
            first,
            end,
            base: before - end,
        },
        None,
        None,
        summaries,
    );
    if archive {
        let base = before - end;
        for (&index, msg) in indices.iter().zip(&mut messages) {
            msg.id = format!("saved-{}", base + index);
            if let Some(layout) = &mut msg.tool_layout {
                // The scratch transcript starts at key 1 on each page.
                for id in [&mut layout.chain, &mut layout.parent]
                    .into_iter()
                    .flatten()
                {
                    if let Some(i) = id
                        .strip_prefix("row-")
                        .and_then(|n| n.parse::<usize>().ok())
                        .and_then(|n| n.checked_sub(1))
                    {
                        *id = format!("saved-{}", base + i);
                    }
                }
            }
        }
    }
    let before = before - (end - first);
    let offers = children::offers(entries, &indices, &messages);
    (
        ChildPage {
            messages,
            older: (before > 0).then_some(before),
            active: false,
            clipped,
        },
        offers,
    )
}

fn turn_info(end: &TurnEnd) -> proteus_remote::TurnInfo {
    // Bound the display label even for pathological multi-provider turns.
    const LIMIT: usize = 256;
    let mut model = String::new();
    if let Some(metrics) = end.metrics.as_deref() {
        'labels: for item in &metrics.models {
            let name = item.model.trim();
            if name.is_empty() {
                continue;
            }
            let provider = if metrics.models.len() > 1 {
                item.provider.as_str()
            } else {
                ""
            };
            let separator = if model.is_empty() { "" } else { " · " };
            for part in [
                separator,
                provider,
                if provider.is_empty() { "" } else { "/" },
                name,
            ] {
                if model.len() + part.len() > LIMIT {
                    model.truncate(model.floor_char_boundary(LIMIT - '…'.len_utf8()));
                    let left = LIMIT - '…'.len_utf8() - model.len();
                    model.push_str(&part[..part.floor_char_boundary(left)]);
                    model.push('…');
                    break 'labels;
                }
                model.push_str(part);
            }
        }
    }
    proteus_remote::TurnInfo {
        input_tokens: end.metrics.as_ref().and_then(|m| m.input_tokens),
        cached_input_tokens: end.metrics.as_ref().and_then(|m| m.cached_input_tokens),
        output_tokens: end.metrics.as_ref().and_then(|m| m.output_tokens),
        tps: end.tps(),
        model,
    }
}

#[derive(Clone, Copy)]
struct ToolCounts {
    patch: Option<(usize, usize)>,
    lines: Option<usize>,
}

type ToolCountsCache = ToolScalarCache<ToolCounts, { ROWS.next_power_of_two() }>;

// These fields need a count, not the individual UTF-8/CRLF line slices.
fn count_output_lines(text: &str) -> usize {
    text.bytes().filter(|&byte| byte == b'\n').count()
        + usize::from(text.as_bytes().last().is_some_and(|&byte| byte != b'\n'))
}

fn measure_tool(
    stats: Option<&mut ToolCountsCache>,
    key: u64,
    tool: &Arc<AppTranscriptTool>,
) -> ToolCounts {
    use crate::tool_display::{APPLY_PATCH, patch_line_stats};

    let output = tool
        .result
        .as_deref()
        .filter(|s| !s.is_empty() && s.len() <= 64 * 1024);
    let compute = || ToolCounts {
        patch: displayed_patch(tool)
            .filter(|s| s.len() <= 128 * 1024)
            .and_then(patch_line_stats),
        lines: output.map(count_output_lines),
    };
    // Short results and omitted oversized results need no cache. Patch
    // eligibility itself can scan text, so lookup before reading the patch.
    if let Some(stats) = stats.filter(|_| {
        tool.name == APPLY_PATCH || output.is_some_and(|s| s.len() >= MEASURE_CACHE_MIN_BYTES)
    }) {
        stats.measure(key, tool, compute)
    } else {
        compute()
    }
}

// Project the same fold decisions as Desktop. Only link visible parents so
// that a child remains accessible if its parent has left the mobile window.
/// Local bounds of the projected page and global ordinal of entries[0].
/// Neither the scratch transcript's IDs nor its page-local chain keys are
/// stable across a history request.
struct PageWindow {
    first: usize,
    end: usize,
    base: usize,
}

fn project_details(
    entries: &[Entry],
    indices: &[usize],
    messages: &mut [Message],
    page: PageWindow,
    complete: Option<bool>,
    mut stats: Option<&mut ToolCountsCache>,
    summaries: bool,
) {
    use crate::tool_display::CODE_MODE;
    use crate::transcript::{ToolGroup, subagent::ProgressRows, tool_chain_key, tool_group_with};
    use std::collections::HashMap;
    let mut calls = HashMap::new();
    let mut run = 0..0;
    let mut first = page.first;
    let mut chain = None;
    let mut progress = ProgressRows::default();
    for (position, (&ix, message)) in indices.iter().zip(messages).enumerate() {
        // Queue rows have no index. At an archive edge, only recorded metrics
        // (possibly on a hidden receipt) can confirm the end of the turn.
        let entry = &entries[ix];
        let complete = complete.unwrap_or_else(|| {
            entry.turn_metrics.is_some()
                || entries.get(ix + 1).is_some_and(|row| {
                    row.turn_metrics.is_some() && compact_receipt(entries, ix + 1)
                })
        });
        if let Some(end) = turn_end(entries, ix + 1, complete, |index, row| {
            (row.role == LocalRole::Reasoning && !shows_summary(row, summaries))
                || compact_receipt(entries, index)
                || progress.hides(entries, row)
        }) {
            message.timestamp_ms = end.time;
            message.turn = Some(turn_info(&end));
        }
        if entry.role == LocalRole::User {
            calls.clear();
        }
        if !entry.is_call() && entry.role != LocalRole::Reasoning {
            continue;
        }
        if ix >= run.end {
            let (rows, folded) = match tool_group_with(entries, ix, &mut progress) {
                Some(ToolGroup::Folded(rows)) => (rows, true),
                Some(ToolGroup::Unfolded(rows)) => (rows, false),
                None => continue,
            };
            chain = folded.then(|| format!("row-{}", tool_chain_key(entries, &rows)));
            first = rows.start.max(page.first);
            run = rows;
        }
        // Include skipped aliases/summaries only inside the same raw run.
        // Never claim hidden ordinals outside this page, a text fragment,
        // a queue item or a separator. Unfolded members can gain a call
        // when another page arrives; no detail handle is created for them.
        let end = if indices
            .get(position + 1)
            .is_some_and(|&next| next < run.end)
        {
            ix + 1
        } else {
            run.end.min(page.end)
        };
        if message.prefix.is_none() {
            message.tool_span = Some(page.base + first..page.base + end);
        }
        first = end;
        let Some(tool) = entry.tool.as_ref().filter(|_| message.tool_name.is_some()) else {
            // Standalone lifecycle cards have no tool payload. They still
            // belong to the run, but must never acquire a detail capability.
            if entry.subagent.is_some() || entry.role == LocalRole::Reasoning {
                message.tool_layout = chain.as_ref().map(|id| proteus_remote::ToolLayout {
                    chain: Some(id.clone()),
                    ..Default::default()
                });
            }
            continue;
        };
        let parent = tool
            .parent_call_id
            .as_deref()
            .and_then(|id| calls.get(id))
            .cloned();
        calls.insert(tool.call_id.as_str(), message.id.clone());
        let ToolCounts { patch, lines } = measure_tool(stats.as_deref_mut(), entry.key, tool);
        message.tool_layout = Some(proteus_remote::ToolLayout {
            watch: None,
            chain: chain.clone(),
            parent,
            patch,
            lines,
            calls: (tool.name == CODE_MODE)
                .then(|| tool.metadata["tool_calls"].as_u64())
                .flatten(),
        });
    }
}

// Avoid cloning an entire long, streaming reply just to retain its suffix.
fn tail<'a>(value: &'a str, remaining: usize, truncated: &mut bool) -> &'a str {
    let start = value.len().saturating_sub(remaining);
    *truncated |= start > 0;
    &value[value.ceil_char_boundary(start)..]
}

// Only Core's public display channel. No provider payloads, tool details,
// image fallback or continuation capability for this role.
fn shows_summary(row: &Entry, negotiated: bool) -> bool {
    negotiated
        && row.tool.is_none()
        && row.subagent.is_none()
        && !row.display_text().trim_start().is_empty()
}

fn message(
    entries: &[Entry],
    index: usize,
    context: &ContextProjection,
    summaries: bool,
    remaining: &mut usize,
    truncated: &mut bool,
) -> Option<Message> {
    if (entries[index].role == LocalRole::Reasoning && !shows_summary(&entries[index], summaries))
        || compact_receipt(entries, index)
    {
        return None;
    }
    let entry = &entries[index];
    let lifecycle = entry.subagent.as_ref().map(|agent| agent.status.as_str());
    let (role, text) = if let Some(tool) = &entry.tool {
        // Tool outputs can contain files, environment values or large structured
        // data. Only display the step's name and lifecycle on this surface.
        (
            Role::Tool,
            Cow::Owned(format!(
                "{} · {}",
                tool.name,
                lifecycle.unwrap_or(&tool.status)
            )),
        )
    } else if let Some(child) = &entry.subagent {
        (
            Role::Tool,
            Cow::Owned(format!("{} · {}", child.role, child.status)),
        )
    } else {
        let role = match entry.role {
            LocalRole::User => Role::User,
            LocalRole::Assistant => Role::Assistant,
            LocalRole::System => Role::System,
            LocalRole::Reasoning => Role::Reasoning,
        };
        let text = if entry.text.is_empty() && !entry.images.is_empty() {
            Cow::Owned(format!("Изображения · {}", entry.images.len()))
        } else {
            Cow::Borrowed(entry.display_text())
        };
        (role, text)
    };
    let visible = tail(&text, *remaining, truncated);
    *remaining = remaining.saturating_sub(text.len());
    // Only an intact label can be split into its name and lifecycle.
    let tool = entry
        .tool
        .as_ref()
        .filter(|_| visible.len() == text.len() && text.len() <= 256);
    Some(Message {
        id: format!("row-{}", entry.key),
        role,
        text: visible.to_owned(),
        streaming: entry.streaming,
        outside_context: context.excludes(entry),
        prefix: None,
        child: None,
        timestamp_ms: entry.time,
        tool_name: tool.map(|t| t.name.clone()),
        tool_status: tool
            .map(|t| lifecycle.unwrap_or(&t.status).to_owned())
            .or_else(|| {
                lifecycle
                    .filter(|s| visible.len() == text.len() && s.len() <= 256)
                    .map(str::to_owned)
            }),
        tool_span: None,
        tool_layout: None,
        turn: None,
    })
}

enum ContextUpdate {
    Usage(ContextUsage),
    Projection(ContextProjection),
}

// A watch ends on disconnect. Keep blocking context reads off its event/history
// loop and coalesce bursts into at most one in-flight and one pending refresh.
fn watch_context(
    api: Api,
    dir: PathBuf,
) -> (
    async_channel::Sender<()>,
    async_channel::Receiver<ContextUpdate>,
) {
    let (refresh, requests) = async_channel::bounded(1);
    let (changes, projections) = async_channel::bounded(1);
    let _ = std::thread::Builder::new()
        .name("proteus-mobile-context".into())
        .spawn(move || {
            let mut supported = false;
            let mut since = Uuid::nil();
            let mut due = std::time::Instant::now();
            while requests.recv_blocking().is_ok() {
                // Rate-limit even a fast server emitting a burst of usage samples.
                if let Some(delay) = due.checked_duration_since(std::time::Instant::now()) {
                    std::thread::sleep(delay);
                    let _ = requests.try_recv();
                }
                if requests.is_closed() {
                    break;
                }
                due = std::time::Instant::now() + Duration::from_millis(500);
                if !supported {
                    // Old Core ignores the view query and returns the whole map.
                    // Never ask it for projection data, even on later samples.
                    let Ok(usage) = api.context_usage(&dir) else {
                        continue;
                    };
                    // Reuse the existing capability read, even for an older
                    // Core that has no row projection endpoint.
                    if let Some(sample) = usage.latest_usage.as_ref()
                        && changes
                            .send_blocking(ContextUpdate::Usage(ContextUsage::from_snapshot(
                                sample,
                            )))
                            .is_err()
                    {
                        break;
                    }
                    let Some(revision) = usage.projection_revision else {
                        break;
                    };
                    supported = true;
                    if revision == since || requests.is_closed() {
                        continue;
                    }
                }
                let next = match api.context_projection(&dir, since) {
                    Ok(Some(next)) => next,
                    Ok(None) => continue, // Same revision, keep the cached sets.
                    Err(_) => ContextProjection::default(), // Don't leave stale marks.
                };
                if next.revision != since {
                    since = next.revision;
                    if changes
                        .send_blocking(ContextUpdate::Projection(next))
                        .is_err()
                    {
                        break;
                    }
                }
            }
        });
    (refresh, projections)
}

pub(super) fn follow(
    chats: &super::Chats,
    dir: PathBuf,
    address: Address,
    updates: Updates,
    tools: &super::details::Watch,
) -> Result<(), Error> {
    use futures_lite::StreamExt;
    enum Input {
        Title,
        Model,
        Quota(quota::Reply),
        Context(ContextUpdate),
        Volume(super::volume::Volume),
        History(Read),
        Event(PumpItem),
    }
    let api = &chats.api;
    // Subscribe before reading the first name, including fast reconnects
    // that reuse a Desktop-issued chat ID without a preceding List.
    let titles = chats.titles.lock().unwrap().watch();
    let models = api.watch_model(&dir);
    let (mut limits, replies) =
        quota::Watch::new(&chats.quotas, &address.id, api.clone(), dir.clone());
    let (refresh, projections) = watch_context(api.clone(), dir.clone());
    let (read_volume, volumes) = super::volume::watch(api.clone(), dir.clone());
    let events = connection::spawn_pump(api.clone(), dir.clone());
    let mut view = View {
        address,
        title: String::new(),
        first: None,
        session: Session::new(dir),
        history: None,
        epoch: Uuid::new_v4(),
        baseline: false,
        summaries: updates.summaries(),
        tool_stats: None,
        context: Arc::default(),
        refresh_context: false,
        refresh_quota: false,
        quota: None,
        live_usage: None,
        volume: None,
    };
    // A history query borrows the exact live projection, not a second copy of
    // the transcript. The RPC worker, not this event loop, reads disk pages.
    let mut inputs = std::pin::pin!(
        models
            .map(|()| Input::Model)
            .or(titles.map(|()| Input::Title))
            .or(projections.map(Input::Context))
            .or(volumes.map(Input::Volume))
            .or(tools.requests.clone().map(Input::History))
            .or(events.clone().map(Input::Event))
            .or(replies.map(Input::Quota))
    );
    while let Some(next) = updates.wait(inputs.next()) {
        let mut changed = false;
        let mut refresh_title = false;
        match next.ok_or(Error::Unavailable)? {
            Input::Title => refresh_title = true,
            Input::Model => view.refresh_quota = true,
            Input::Volume(volume) => {
                changed = view.volume.as_ref() != Some(&volume);
                view.volume = Some(volume);
            }
            Input::Quota(reply) => changed = limits.apply(reply, &mut view.quota),
            Input::History(read) => {
                let _ = read.reply.send(view.previous(read.cursor));
                continue;
            }
            Input::Context(ContextUpdate::Usage(usage)) => {
                // A root runtime sample can arrive while the initial GET is in flight.
                if view.session.context.is_none() {
                    view.session.context = Some(usage);
                    changed = true;
                }
            }
            Input::Context(ContextUpdate::Projection(context)) => {
                view.context = Arc::new(context);
                changed = true;
            }
            Input::Event(first) => {
                let mut result = Ok(());
                stream_batch::ready_batch(first, &events).for_each(|item| {
                    if result.is_ok() {
                        match view.apply(item) {
                            Ok(visible) => changed |= visible,
                            Err(err) => result = Err(err),
                        }
                    }
                });
                result?;
                if view.baseline && std::mem::take(&mut view.refresh_context) {
                    refresh_title = true;
                    let _ = refresh.try_send(());
                    let _ = read_volume.try_send(());
                }
            }
        }
        if view.baseline && (refresh_title || view.first.is_some()) {
            let name = chats.live_title(
                view.session.dir(),
                &view.address.id,
                view.session.durable_id().ok_or(Error::Stale)?,
                view.first.take(),
            )?;
            if name != view.title {
                view.title = name;
                changed = true;
            }
        }
        if view.baseline && std::mem::take(&mut view.refresh_quota) {
            changed |= view.quota.take().is_some();
            limits.reset();
        }
        if changed && view.baseline {
            if !updates.publish(view.snapshot(Some(tools))) {
                break;
            }
            if view.session.running() && !updates.pause(INTERVAL) {
                break;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_contracts::{
        app_protocol::{AppPendingRequests, AppSessionSnapshot, AppTranscriptMessage},
        contracts::{UserInputQuestion, UserInputQuestionOption},
    };
    use std::collections::BTreeMap;
    use uuid::Uuid;

    #[test]
    fn transcript_lag_does_not_invent_an_empty_pending_snapshot() {
        use proteus_contracts::app_protocol::AppQueuedUserMessage;

        let event = |event| BatchItem::Barrier(PumpItem::Event(Box::new(event)));
        let session_id = Uuid::from_u128(1);
        let pending = |seq, queued| {
            let mut pending = AppPendingRequests::new(session_id, "stream".into());
            pending.seq = seq;
            if queued {
                pending
                    .queued_user_messages
                    .push(AppQueuedUserMessage::new(Uuid::from_u128(2), "pending"));
            }
            event(AppServerEvent::PendingRequestsUpdated {
                snapshot: Box::new(pending),
            })
        };
        let snapshot = || {
            event(AppServerEvent::SessionSnapshot {
                snapshot: Box::new(AppSessionSnapshot {
                    session_id,
                    stream_id: "stream".into(),
                    seq: 5,
                    root_thread_id: None,
                    transcript: Vec::new(),
                    history: None,
                    execution: Default::default(),
                }),
            })
        };
        for update_before_resnapshot in [false, true] {
            let mut v = view();
            assert_eq!(v.apply(pending(7, true)), Ok(true));
            assert_eq!(v.apply(snapshot()), Ok(true));
            let epoch = v.epoch;
            assert_eq!(v.state().messages[0].text, "В очереди · pending");
            assert_eq!(
                v.apply(event(AppServerEvent::EventStreamLagged { count: 1 })),
                Ok(false)
            );
            assert!(!v.baseline);
            assert_eq!(v.apply(pending(6, false)), Ok(false));

            if update_before_resnapshot {
                assert_eq!(v.apply(pending(8, false)), Ok(true));
                assert!(!v.baseline);
            }
            // Activity-channel lag can request a snapshot with the exact
            // previous transcript sequence. It must reopen publication.
            assert_eq!(v.apply(snapshot()), Ok(true));
            assert!(v.baseline);
            assert_eq!(v.epoch, epoch);
            if !update_before_resnapshot {
                assert_eq!(v.state().messages[0].text, "В очереди · pending");
                assert_eq!(v.apply(pending(8, false)), Ok(true));
            }
            assert!(v.state().messages.is_empty());
            assert_eq!(v.apply(pending(7, true)), Ok(false));
            assert!(v.state().messages.is_empty());
        }
    }

    fn question(secret: bool) -> UserInputRequest {
        UserInputRequest::new(
            "q",
            "/private/fixture".into(),
            vec![
                UserInputQuestion::new(
                    "choice",
                    "Заголовок",
                    "Вопрос",
                    vec![UserInputQuestionOption::new("Синий", "Описание")],
                )
                .with_secret(secret)
                .with_other(false),
            ],
        )
    }

    #[test]
    fn shutdown_is_unavailable_before_or_after_a_snapshot() {
        let make = |event| BatchItem::Barrier(PumpItem::Event(Box::new(event)));
        let mut v = view();
        assert_eq!(
            v.apply(make(AppServerEvent::Shutdown)),
            Err(Error::Unavailable)
        );
        assert!(!v.baseline);

        assert_eq!(
            v.apply(make(AppServerEvent::SessionSnapshot {
                snapshot: Box::new(AppSessionSnapshot {
                    session_id: Uuid::from_u128(42),
                    stream_id: "first".into(),
                    seq: 1,
                    root_thread_id: None,
                    transcript: Vec::new(),
                    history: None,
                    execution: Default::default(),
                }),
            })),
            Ok(true)
        );
        assert!(v.baseline);
        assert_eq!(
            v.apply(make(AppServerEvent::Shutdown)),
            Err(Error::Unavailable)
        );
        assert_eq!(
            v.apply(BatchItem::Barrier(PumpItem::Disconnected("EOF".into()))),
            Err(Error::Unavailable)
        );
        assert_eq!(v.address.id, "test");
    }

    fn view() -> View {
        let mut session = Session::new("/private/fixture".into());
        session.stream_connected();
        View {
            address: Address {
                workspace: "/mock".into(),
                project: Uuid::from_u128(42),
                id: "test".into(),
                session_id: None,
                preview: None,
                initial: None,
                draft: false,
            },
            title: crate::sessions::UNTITLED_SESSION.into(),
            first: None,
            session,
            history: None,
            epoch: Uuid::new_v4(),
            baseline: false,
            summaries: false,
            tool_stats: None,
            context: Arc::default(),
            refresh_context: false,
            refresh_quota: false,
            quota: None,
            live_usage: None,
            volume: None,
        }
    }

    #[test]
    fn only_confirmed_inputs_at_the_beginning_can_supply_a_name() {
        let event = |e| BatchItem::Barrier(PumpItem::Event(Box::new(e)));
        let echo = |text: &str| {
            event(AppServerEvent::UserMessageSubmitted {
                text: text.into(),
                images: vec![],
            })
        };
        let snapshot = |before, transcript| {
            event(AppServerEvent::SessionSnapshot {
                snapshot: Box::new(AppSessionSnapshot {
                    session_id: Uuid::from_u128(41),
                    stream_id: "s".into(),
                    seq: 1,
                    root_thread_id: None,
                    transcript,
                    execution: Default::default(),
                    history: (before != 0).then(|| AppTranscriptCursor {
                        revision: "history".into(),
                        before,
                        base: None,
                    }),
                }),
            })
        };
        let mut v = view();
        assert!(!v.apply(echo("not admitted")).unwrap());
        assert!(v.first.is_none());
        v.apply(snapshot(0, vec![])).unwrap();
        let long = "ё".repeat(80);
        v.apply(echo(&format!("  {long}extra\nprivate"))).unwrap();
        v.apply(echo("second")).unwrap();
        assert_eq!(v.first.as_deref(), Some(long.as_str()));
        let rows = || {
            serde_json::from_value(serde_json::json!([
                {"role":"reasoning","text":"private", "images":[], "streaming":false},
                {"role":"user","text":"first\nprivate", "images":[], "streaming":false}
            ]))
            .unwrap()
        };
        let mut paged = view();
        paged.apply(snapshot(25, rows())).unwrap();
        paged.apply(echo("later")).unwrap();
        assert!(paged.first.is_none());
        let mut full = view();
        full.apply(snapshot(0, rows())).unwrap();
        assert_eq!(full.first.as_deref(), Some("first"));
        let mut reused = view();
        reused.address.session_id = Some(Uuid::from_u128(42));
        assert_eq!(reused.apply(snapshot(0, rows())), Err(Error::Stale));
    }

    #[test]
    fn context_reads_require_support_coalesce_and_reuse_the_last_revision() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::time::Instant;

        fn wait<T>(mut read: impl FnMut() -> Option<T>) -> T {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(value) = read() {
                    return value;
                }
                assert!(Instant::now() < deadline, "missing context update");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let api = Api::new(
            &format!("http://{}", listener.local_addr().unwrap()),
            "synthetic",
        );
        let reply = |query: &str, body: &str| {
            let (mut socket, _) = wait(|| listener.accept().ok());
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut lines = BufReader::new(&socket).lines().map(Result::unwrap);
            let request = lines.next().unwrap();
            assert!(
                request.starts_with("GET /context?") && request.contains(query),
                "{request}"
            );
            assert!(lines.any(|line| line.is_empty()));
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        };

        let (legacy, initial) = watch_context(api.clone(), "/mock".into());
        legacy.try_send(()).unwrap();
        let usage = proteus_contracts::app_protocol::AppContextUsageSnapshot::new(
            "private", "model", 2400, "estimate",
        );
        reply(
            "view=usage",
            &serde_json::json!({"latest_usage":usage}).to_string(),
        );
        let ContextUpdate::Usage(sample) = wait(|| initial.try_recv().ok()) else {
            panic!()
        };
        assert_eq!(sample, ContextUsage::from_snapshot(&usage));
        wait(|| legacy.is_closed().then_some(()));

        let (refresh, changes) = watch_context(api, "/mock".into());
        let revision = Uuid::new_v4();
        refresh.try_send(()).unwrap();
        reply(
            "view=usage",
            &format!(r#"{{"projection_revision":"{revision}"}}"#),
        );
        refresh.try_send(()).unwrap();
        assert!(refresh.try_send(()).unwrap_err().is_full());
        reply(
            &format!("view=projection&since={}", Uuid::nil()),
            &format!(r#"{{"revision":"{revision}","messages":[],"tools":["hidden"]}}"#),
        );
        let ContextUpdate::Projection(first) = wait(|| changes.try_recv().ok()) else {
            panic!()
        };
        assert!(first.tools.contains("hidden"));
        let cached = format!("view=projection&since={revision}");
        reply(&cached, "null");
        refresh.try_send(()).unwrap();
        reply(&cached, "invalid");
        let ContextUpdate::Projection(reset) = wait(|| changes.try_recv().ok()) else {
            panic!()
        };
        assert!(reset.revision.is_nil() && reset.tools.is_empty());
    }

    #[test]
    fn phone_observes_root_wait_edges_without_synthetic_transcript_rows() {
        use proteus_contracts::{
            app_protocol::{AppExecutionState, AppRun, AppRunStatus},
            domain::{EventContext, EventEnvelope, ModelRef},
        };
        let mut v = view();
        let root = Uuid::new_v4();
        let id = Uuid::new_v4();
        let send = |event| BatchItem::Barrier(PumpItem::Event(Box::new(event)));
        let running = |name: &str| AppExecutionState {
            active: Some(AppRun {
                run_id: name.into(),
                options: Default::default(),
                status: AppRunStatus::Running,
                error: None,
            }),
            last: None,
        };
        let snapshot = AppSessionSnapshot {
            session_id: id,
            stream_id: "s".into(),
            seq: 1,
            root_thread_id: Some(root),
            transcript: vec![],
            history: None,
            execution: running("one"),
        };
        v.apply(send(AppServerEvent::SessionSnapshot {
            snapshot: Box::new(snapshot),
        }))
        .unwrap();
        let runtime = |thread, event| {
            send(AppServerEvent::Runtime {
                envelope: Box::new(EventEnvelope::new(
                    EventContext::new(id, thread, Some(Uuid::new_v4())),
                    2,
                    event,
                )),
            })
        };
        let wait = || Event::ModelRequestPrepared {
            model: ModelRef::new("test", "test"),
        };
        assert_eq!(v.apply(runtime(Uuid::new_v4(), wait())), Ok(false));
        assert!(v.state().model_wait_ms.is_none());
        assert_eq!(v.apply(runtime(root, wait())), Ok(true));
        assert!(v.state().model_wait_ms.is_some());
        assert_eq!(v.apply(runtime(root, wait())), Ok(false));
        assert!(v.state().messages.is_empty());
        v.apply(send(AppServerEvent::ExecutionUpdated {
            execution: running("two"),
        }))
        .unwrap();
        assert!(v.state().model_wait_ms.is_none());
        assert_eq!(v.apply(runtime(root, wait())), Ok(true));
        v.apply(send(AppServerEvent::ExecutionUpdated {
            execution: Default::default(),
        }))
        .unwrap();
        assert!(v.state().model_wait_ms.is_none());
    }

    #[test]
    fn runtime_usage_is_live_for_the_active_root_run_only() {
        use proteus_contracts::{
            app_protocol::{AppExecutionState, AppRun, AppRunStatus},
            domain::{EventContext, EventEnvelope, ModelRef, TokenUsageSnapshot},
            model_standard::TokenUsage,
        };
        let mut v = view();
        let root = Uuid::new_v4();
        let session_id = Uuid::new_v4();
        let event = |event| BatchItem::Barrier(PumpItem::Event(Box::new(event)));
        let execution = |id: &str| AppExecutionState {
            active: Some(AppRun {
                run_id: id.into(),
                options: Default::default(),
                status: AppRunStatus::Running,
                error: None,
            }),
            last: None,
        };
        let snapshot = |seq, execution| {
            event(AppServerEvent::SessionSnapshot {
                snapshot: Box::new(AppSessionSnapshot {
                    session_id,
                    stream_id: "s".into(),
                    seq,
                    root_thread_id: Some(root),
                    transcript: vec![],
                    history: None,
                    execution,
                }),
            })
        };
        let sample = |thread, actual| {
            let mut usage = TokenUsageSnapshot::new(
                ModelRef::new("private", "test"),
                300,
                vec![proteus_contracts::domain::TokenUsageCategory::new(
                    "messages", 300,
                )],
            );
            usage.actual = actual;
            usage.max_input_tokens = Some(1000);
            usage.compaction_trigger_tokens = Some(800);
            event(AppServerEvent::Runtime {
                envelope: Box::new(EventEnvelope::new(
                    EventContext::new(session_id, thread, Some(Uuid::new_v4())),
                    2,
                    Event::TokenUsageUpdated { usage },
                )),
            })
        };
        let actual = || Some(TokenUsage::new(370, 20).with_cached_input_tokens(Some(200)));
        assert_eq!(v.apply(snapshot(1, execution("one"))), Ok(true));
        assert_eq!(v.apply(sample(Uuid::new_v4(), actual())), Ok(false));
        assert!(v.state().context.is_none());
        assert_eq!(v.apply(sample(root, None)), Ok(true));
        let estimate = v.state().context.unwrap();
        assert_eq!(estimate.used, 300);
        assert!(estimate.breakdown.unwrap().estimated);
        assert!(v.state().live_usage.is_none());
        assert_eq!(v.apply(sample(root, actual())), Ok(true));
        let state = v.state();
        assert_eq!(
            state.context,
            Some(proteus_remote::ContextUsage {
                used: 370,
                max: Some(1000),
                trigger: Some(800),
                breakdown: Some(proteus_remote::ContextBreakdown {
                    estimated: false,
                    categories: vec![proteus_remote::ContextCategory {
                        name: "messages".into(),
                        tokens: 300
                    }],
                }),
            })
        );
        let usage = state.live_usage.unwrap();
        assert_eq!(
            (
                usage.input_tokens,
                usage.cached_input_tokens,
                usage.output_tokens,
                usage.tps
            ),
            (Some(370), Some(200), Some(20), None)
        );
        assert_eq!(usage.model, "test");
        v.apply(snapshot(3, execution("one"))).unwrap();
        assert!(v.state().live_usage.is_some());
        v.apply(snapshot(4, execution("two"))).unwrap();
        assert!(v.state().live_usage.is_none());
        v.apply(sample(root, actual())).unwrap();
        v.apply(event(AppServerEvent::ExecutionUpdated {
            execution: Default::default(),
        }))
        .unwrap();
        assert!(v.state().live_usage.is_none());
        v.apply(sample(root, actual())).unwrap();
        assert!(v.state().live_usage.is_none());
        assert_eq!(v.state().context.unwrap().used, 370);
    }

    #[test]
    fn a_new_sample_changes_only_the_matching_assistant_without_exposing_ids() {
        let mut v = view();
        let id = Uuid::new_v4();
        v.session.transcript.replace_snapshot(serde_json::from_value(serde_json::json!([
            {"role":"user", "message_id":id, "text":"same", "images":[], "streaming":false},
            {"role":"assistant", "text":"same", "images":[], "streaming":false},
            {"role":"assistant", "message_id":id, "text":"same", "images":[], "streaming":false},
            {"role":"system", "text":"Контекст сжат", "images":[], "streaming":false}
        ])).unwrap());
        assert!(v.state().messages.iter().all(|m| !m.outside_context));
        let revision = Uuid::new_v4();
        v.context = Arc::new(ContextProjection {
            revision,
            messages: [id].into(),
            ..Default::default()
        });
        let state = v.state();
        assert_eq!(
            state
                .messages
                .iter()
                .map(|m| m.outside_context)
                .collect::<Vec<_>>(),
            [false, false, true, false]
        );
        let wire = serde_json::to_string(&state).unwrap();
        assert!(!wire.contains(&id.to_string()) && !wire.contains(&revision.to_string()));
        v.context = Arc::default();
        assert!(v.state().messages.iter().all(|m| !m.outside_context));
    }

    #[test]
    fn background_table_stays_with_its_call_and_never_dates_a_later_answer() {
        for running in [false, true] {
            let mut v = view();
            let transcript = serde_json::from_value(serde_json::json!([
                {"role":"user","text":"first","images":[],"streaming":false,"timestamp_ms":1},
                {"role":"system","text":"","images":[],"streaming":false,"timestamp_ms":2,
                 "tool":{"call_id":"abc","name":"spawn_agent","args":{},"status":"done",
                   "metadata":{"tool":"spawn_agent","child_thread_id":"bound"}}},
                {"role":"user","text":"ау","images":[],"streaming":false,"timestamp_ms":200},
                {"role":"assistant","text":"Я тут","images":[],"streaming":false,"timestamp_ms":300,
                 "turn_metrics":{"output_tokens":34,"models":[]}},
                {"role":"system","text":"","images":[],"streaming":false,"timestamp_ms":3,
                 "subagent":{"child_thread_id":"bound","session":{"session_id":Uuid::from_u128(99),"session_dir":std::env::temp_dir()},"role":"editor","status":"failed","tools":[]}},
                {"role":"system","text":"","images":[],"streaming":false,"timestamp_ms":100,
                 "subagent":{"child_thread_id":"off-page","role":"explore","status":if running {"running"}else{"completed"},"tools":[]}}
            ])).unwrap();
            let event = AppServerEvent::SessionSnapshot {
                snapshot: Box::new(AppSessionSnapshot {
                    session_id: Uuid::from_u128(42),
                    stream_id: "first".into(),
                    seq: 1,
                    root_thread_id: None,
                    transcript,
                    history: None,
                    execution: Default::default(),
                }),
            };
            assert_eq!(
                v.apply(BatchItem::Barrier(PumpItem::Event(Box::new(event)))),
                Ok(true)
            );
            let registry = super::super::details::Registry::default();
            let watch = registry.watch("test");
            let state = v.snapshot(Some(&watch));
            assert_eq!(state.messages.len(), if running { 5 } else { 4 });
            assert_eq!(state.messages[1].tool_status.as_deref(), Some("failed"));
            assert!(state.messages[1].child.is_some());
            assert_eq!(state.messages[3].text, "Я тут");
            let last = state.messages.last().unwrap();
            assert_eq!(last.timestamp_ms, Some(300));
            assert_eq!(last.turn.as_ref().unwrap().output_tokens, Some(34));
        }
    }

    #[test]
    fn only_paired_manual_receipts_are_hidden_in_live_and_older_rows() {
        let mut v = view();
        v.baseline = true;
        let receipt = "Контекст сжат и сохранён.";
        let rows = serde_json::from_value(serde_json::json!([
            {"role":"assistant", "text":receipt, "images":[], "streaming":false},
            {"role":"system", "text":"Контекст автоматически сжат", "images":[], "streaming":false},
            {"role":"assistant", "text":receipt, "images":[], "streaming":false},
            {"role":"system", "text":"Контекст сжат\nprivate summary", "images":[], "streaming":false},
            {"role":"assistant", "text":receipt, "images":[], "streaming":false,
             "turn_metrics":{"output_tokens":12,"models":[]}}
        ])).unwrap();
        v.session.transcript.replace_snapshot(rows);
        let cursor = HistoryCursor {
            watch: Uuid::new_v4(),
            epoch: v.epoch,
            before: 5,
            text_end: None,
        };
        let Source::Loaded(older, _) = v.previous(cursor).unwrap() else {
            panic!()
        };
        assert!(older.older.is_none());
        for messages in [v.state().messages, older.messages] {
            assert_eq!(
                messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
                [
                    receipt,
                    "Контекст автоматически сжат",
                    receipt,
                    "Контекст сжат"
                ]
            );
            assert_eq!(messages[3].turn.as_ref().unwrap().output_tokens, Some(12));
        }
        assert!(matches!(
            v.previous(HistoryCursor {
                text_end: Some(2),
                ..cursor
            }),
            Err(Error::Stale)
        ));
    }

    #[test]
    fn long_text_is_read_in_utf8_pages_without_losing_the_previous_row() {
        let mut v = view();
        v.baseline = true;
        let registry = super::super::details::Registry::default();
        let watch = registry.watch("test");
        let large = "🌍Я_".repeat(TEXT_BUDGET / 3);
        v.session.transcript.push_user(None, "first", vec![]);
        v.session.transcript.push_user(None, &large, vec![]);
        let tail = v.snapshot(Some(&watch));
        assert_eq!(tail.older.unwrap().before, 1);
        let last = tail.messages.last().unwrap();
        let mut text = last.text.clone();
        let mut next = last.prefix;
        let mut pages = 0;
        while let Some(c) = next {
            assert_eq!(c.text_end, Some(large.len() - text.len()));
            assert_eq!(c.before, 2);
            let Source::Loaded(page, _) = v.previous(c).unwrap() else {
                panic!()
            };
            assert!(page.older.is_none());
            let slice = &page.messages[0];
            assert_eq!(slice.id, last.id);
            assert!((1..=TEXT_BUDGET).contains(&slice.text.len()));
            text.insert_str(0, &slice.text);
            next = slice.prefix;
            pages += 1;
        }
        assert_eq!(pages, 2);
        assert_eq!(text, large);
        let Source::Loaded(page, _) = v.previous(tail.older.unwrap()).unwrap() else {
            panic!()
        };
        assert_eq!(page.messages[0].text, "first");
        for stop in [0, 1, usize::MAX] {
            assert!(
                v.previous(HistoryCursor {
                    text_end: Some(stop),
                    ..last.prefix.unwrap()
                })
                .is_err()
            );
        }
        v.session.transcript.push_user(None, "next", vec![]);
        let c = v.snapshot(Some(&watch)).older.unwrap();
        let Source::Loaded(page, _) = v.previous(c).unwrap() else {
            panic!()
        };
        assert_eq!(page.messages[0].prefix, last.prefix);
        assert_eq!(page.older, tail.older);
    }

    #[test]
    fn archived_prefix_keeps_global_id_and_never_includes_reasoning() {
        let text = "д".repeat(TEXT_BUDGET);
        let id = Uuid::new_v4();
        let context = ContextProjection {
            revision: Uuid::new_v4(),
            messages: [id].into(),
            ..Default::default()
        };
        let message = |role: &str| {
            serde_json::from_value(serde_json::json!({
                "role":role,"text":text,"message_id":id,"images":[],"streaming":false
            }))
            .unwrap()
        };
        let read = |role: &str, stop: Option<usize>| {
            let cursor = HistoryCursor {
                watch: Uuid::new_v4(),
                epoch: Uuid::new_v4(),
                before: 15,
                text_end: stop,
            };
            let at = AppTranscriptCursor {
                revision: "r".into(),
                before: 15,
                base: None,
            };
            let page = AppTranscriptPage {
                revision: "r".into(),
                start: 14,
                total: 200,
                base: None,
                messages: vec![message(role)],
            };
            archived(page, &at, cursor, &context, false)
        };
        let (page, _) = read("assistant", None).unwrap();
        let m = &page.messages[0];
        assert_eq!(m.id, "saved-14");
        let (before, _) = read("assistant", m.prefix.unwrap().text_end).unwrap();
        assert_eq!(before.messages[0].id, m.id);
        assert!(m.outside_context && before.messages[0].outside_context);
        assert_eq!(before.messages[0].text.clone() + &m.text, text);
        assert!(read("reasoning", Some(8)).is_err());
    }

    #[test]
    fn archived_text_continuations_do_not_depend_on_rows_before_the_predecessor() {
        let context = ContextProjection {
            revision: Uuid::new_v4(),
            messages: [Uuid::from_u128(1)].into(),
            ..Default::default()
        };
        let rows = |previous: &str, last_role: &str, last: &str| {
            let mut rows: Vec<AppTranscriptMessage> = (0..98)
                .map(|_| {
                    serde_json::from_value(serde_json::json!({
                        "role":"system", "text":"older unrelated", "images":[], "streaming":false
                    }))
                    .unwrap()
                })
                .collect();
            rows.push(
                serde_json::from_value(serde_json::json!({
                    "role":"system", "text":previous, "images":[], "streaming":false
                }))
                .unwrap(),
            );
            rows.push(
                serde_json::from_value(serde_json::json!({
                    "role":last_role, "text":last, "message_id":Uuid::from_u128(1),
                    "timestamp_ms":42, "images":[], "streaming":false
                }))
                .unwrap(),
            );
            rows
        };
        let large = "🌍Я_".repeat(TEXT_BUDGET / 3);
        for (previous, role, last) in [
            ("unrelated", "assistant", large.as_str()),
            ("unrelated", "user", large.as_str()),
            ("unrelated", "reasoning", large.as_str()),
            (
                "unrelated",
                "system",
                "AppServer canceled: hidden diagnostic",
            ),
            (
                "Контекст сжат\nsummary",
                "assistant",
                "Контекст сжат и сохранён.",
            ),
            ("unrelated", "assistant", "Контекст сжат и сохранён."),
        ] {
            for stop in [0, 1, 4, 8, TEXT_BUDGET, last.len(), usize::MAX] {
                let cursor = HistoryCursor {
                    watch: Uuid::new_v4(),
                    epoch: Uuid::new_v4(),
                    before: 200,
                    text_end: Some(stop),
                };
                let at = AppTranscriptCursor {
                    revision: "r".into(),
                    before: 200,
                    base: None,
                };
                let all = rows(previous, role, last);
                let mut reference = crate::transcript::Transcript::default();
                reference.replace_snapshot(all.clone());
                let expected = older_page(
                    reference.entries(),
                    all.len(),
                    cursor,
                    true,
                    &context,
                    false,
                );
                for count in [2, 100] {
                    let messages = all[all.len() - count..].to_vec();
                    let page = AppTranscriptPage {
                        revision: "r".into(),
                        start: 200 - count,
                        total: 240,
                        base: None,
                        messages,
                    };
                    let actual = archived(page, &at, cursor, &context, false);
                    match (&expected, actual) {
                        (Ok((expected, offers)), Ok((actual, next_offers))) => {
                            assert!(offers.is_empty() && next_offers.is_empty());
                            assert_eq!(
                                serde_json::to_value(expected).unwrap(),
                                serde_json::to_value(actual).unwrap()
                            );
                        }
                        (Err(Error::Stale), Err(Error::Stale)) => {}
                        _ => panic!("{previous:?}/{role}/{stop}, count={count}"),
                    }
                }
            }
        }
    }

    #[test]
    fn history_pages_bridge_the_live_tool_run_and_the_saved_revision() {
        use proteus_contracts::domain::{Event, ToolCall};
        let mut v = view();
        v.baseline = true;
        v.history = Some(AppTranscriptCursor {
            revision: "verified".into(),
            before: 3,
            base: None,
        });
        let tools = super::super::details::Registry::default();
        let watch = tools.watch("test");
        v.context = Arc::new(ContextProjection {
            revision: Uuid::new_v4(),
            tools: ["t1".into(), "t200".into()].into(),
            ..Default::default()
        });
        v.session.transcript.push_user(None, "Start", vec![]);
        for i in 0..225 {
            v.session.transcript.apply_runtime_owned(
                Uuid::nil(),
                Event::ToolCallRequested {
                    call: ToolCall::new(
                        format!("t{i}"),
                        "shell",
                        serde_json::json!({"cmd":"secret"}),
                    ),
                    parent_call_id: None,
                },
            );
        }
        let tail = v.snapshot(Some(&watch));
        assert_eq!(tail.messages.len(), 100);
        let mut cursor = tail.older.unwrap();
        let mut rows = tail.messages;
        for n in [100, 26] {
            let Source::Loaded(mut page, _) = v.previous(cursor).unwrap() else {
                panic!()
            };
            assert_eq!(page.messages.len(), n);
            cursor = page.older.unwrap();
            page.messages.append(&mut rows);
            rows = page.messages;
        }
        assert_eq!(rows[0].text, "Start");
        assert_eq!(rows[0].tool_span, None);
        assert_eq!(rows[1].tool_span, Some(4..5));
        assert_eq!(rows.last().unwrap().tool_span, Some(228..229));
        assert!(
            rows[1..]
                .windows(2)
                .all(|pair| pair[0].continues_tool_run(&pair[1]))
        );
        assert_eq!(rows.iter().filter(|row| row.outside_context).count(), 2);
        assert!(rows[2].outside_context && rows[201].outside_context);
        assert_eq!(
            rows.iter()
                .map(|m| &m.id)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            226
        );
        assert!(!serde_json::to_string(&rows).unwrap().contains("secret"));
        let Source::Archive(at, context, summaries) = v.previous(cursor).unwrap() else {
            panic!()
        };
        assert_eq!(at.before, 3);
        assert!(Arc::ptr_eq(&v.context, &context));
        let msg = |role: &str| {
            serde_json::from_value(
                serde_json::json!({"role":role,"text":"older","images":[],"streaming":false}),
            )
            .unwrap()
        };
        let page = AppTranscriptPage {
            revision: "verified".into(),
            start: 0,
            total: 3,
            base: None,
            messages: vec![msg("user"), msg("reasoning"), msg("assistant")],
        };
        let (older, _) = archived(page.clone(), &at, cursor, &context, summaries).unwrap();
        assert_eq!(older.messages.len(), 2);
        assert!(older.older.is_none());
        let (all, _) = archived(page.clone(), &at, cursor, &context, true).unwrap();
        assert_eq!(all.messages.len(), 3);
        assert!(matches!(all.messages[1].role, Role::Reasoning));
        assert_eq!(all.messages[1].id, "saved-1");
        let mut stale = page;
        stale.revision = "changed".into();
        assert!(archived(stale, &at, cursor, &context, summaries).is_err());
        v.epoch = Uuid::new_v4();
        assert!(v.previous(cursor).is_err());
    }

    #[test]
    fn child_links_require_visible_typed_bindings_and_never_enable_raw_task_details() {
        use serde_json::json;
        let registry = super::super::details::Registry::default();
        let live = registry.watch("test");
        let mut v = view();
        v.baseline = true;
        let session = json!({"session_id":Uuid::new_v4(),"session_dir":"/private/child"});
        let mut task = json!({"role":"system","text":"private","images":[],"streaming":false,
            "tool":{"name":"task","call_id":"private-call","status":"done","result":"private-output",
                "args":{"target":"private-thread","subagent_session":session},
                "metadata":{"tool":"task","child_thread_id":"private-thread","subagent_session":session}}});
        let mut rows = vec![task.clone()];
        for (field, value) in [
            ("tool", json!("other")),
            ("child_thread_id", json!("")),
            ("subagent_session", json!(null)),
            (
                "subagent_session",
                json!({"session_id":Uuid::new_v4(), "session_dir":"relative"}),
            ),
        ] {
            let mut invalid = task.clone();
            invalid["tool"]["metadata"][field] = value;
            rows.push(invalid);
        }
        task["tool"]["effective_args"] = json!({"secret":true});
        rows.push(task);
        v.session
            .transcript
            .replace_snapshot(serde_json::from_value(json!(rows)).unwrap());
        let state = v.snapshot(Some(&live));
        let link = state.messages[0].child.as_ref().unwrap();
        assert_eq!(link.watch, live.id);
        assert_ne!(link.id.to_string(), session["session_id"]);
        assert!(state.messages[1..].iter().all(|m| m.child.is_none()));
        assert!(!serde_json::to_string(&state).unwrap().contains("private"));
        assert!(
            registry
                .read("test", live.id, &state.messages[0].id)
                .is_err()
        );
        assert_eq!(
            v.snapshot(Some(&live)).messages[0].child.as_ref(),
            Some(link)
        );
        let other = registry.watch("test");
        assert_ne!(
            v.snapshot(Some(&other)).messages[0]
                .child
                .as_ref()
                .unwrap()
                .id,
            link.id
        );

        // The same task remains available through loaded and saved parent pages.
        let cursor = HistoryCursor {
            watch: live.id,
            epoch: v.epoch,
            before: rows.len(),
            text_end: None,
        };
        let Source::Loaded(mut page, offers) = v.previous(cursor).unwrap() else {
            panic!()
        };
        registry
            .with_children("test", live.id, |links| {
                links.expose(live.id, offers, &mut page.messages);
                Ok(())
            })
            .unwrap();
        assert_eq!(page.messages[0].child.as_ref(), Some(link));
        let at = AppTranscriptCursor {
            revision: "r".into(),
            before: rows.len(),
            base: None,
        };
        let saved = AppTranscriptPage {
            revision: "r".into(),
            start: 0,
            total: rows.len(),
            base: None,
            messages: serde_json::from_value(json!(rows)).unwrap(),
        };
        let (_, offers) = archived(saved, &at, cursor, &v.context, v.summaries).unwrap();
        assert_eq!(offers.len(), 1);
    }

    #[test]
    fn child_pages_are_explicit_watch_bound_gets_with_private_revisions_and_nested_links() {
        use super::super::Chats;
        use proteus_remote::Backend;
        use serde_json::json;
        use std::{
            io::{BufRead, BufReader, Write},
            net::TcpListener,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let api = Api::new(
            &format!("http://{}", listener.local_addr().unwrap()),
            "synthetic",
        );
        let chats = Chats::new(
            api,
            "/mock".into(),
            async_channel::bounded(1).0,
            false,
            [1; 32],
        );
        let address = |dir: &str| {
            chats
                .catalog
                .lock()
                .unwrap()
                .address(dir.into(), "/mock", Uuid::new_v4(), false)
                .id
                .clone()
        };
        let root = address("/root-chat");
        let sibling = address("/sibling");
        let mut v = view();
        v.address.id = root.clone();
        let live = chats.tools.watch(&root);
        let progress = |dir: &str| {
            json!({"role":"system","text":"private","images":[],"streaming":false,
            "subagent":{"child_thread_id":"private-thread","role":"Reviewer","status":"running","tools":[],
                "session":{"session_id":Uuid::new_v4(),"session_dir":dir}}})
        };
        let mut child = progress("/private-child");
        v.session.transcript.replace_snapshot(
            serde_json::from_value(json!([child, progress("relative")])).unwrap(),
        );
        let state = v.snapshot(Some(&live));
        let link = state.messages[0].child.as_ref().unwrap();
        assert_eq!(link.title, "Reviewer");
        assert!(state.messages[1].child.is_none());
        assert!(!serde_json::to_string(&state).unwrap().contains("private"));
        assert!(chats.resolve(&link.id.to_string()).is_err());
        let other = chats.tools.watch(&root);
        for (chat, watch, id, before) in [
            (&sibling, live.id, link.id, None),
            (&root, other.id, link.id, None),
            (&root, live.id, Uuid::new_v4(), None),
            (&root, live.id, link.id, Some(1)),
        ] {
            assert!(matches!(
                chats.child(chat, watch, id, before),
                Err(Error::Stale)
            ));
        }
        let server = std::thread::spawn(move || {
            let row = |role: &str, text: &str| json!({"role":role,"text":text,"images":[],"streaming":false});
            let reply = |dir: &str,
                         before: Option<usize>,
                         revision: &str,
                         start: usize,
                         total: usize,
                         messages: serde_json::Value| {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut lines = BufReader::new(&socket).lines().map(Result::unwrap);
                let request = lines.next().unwrap();
                assert!(
                    request.starts_with("GET /history/page?") && request.contains(dir),
                    "{request}"
                );
                if let Some(before) = before {
                    assert!(
                        request.contains(&format!("before={before}"))
                            && request.contains("revision=private-revision")
                    );
                } else {
                    assert!(!request.contains("before=") && !request.contains("revision="));
                }
                assert!(lines.any(|line| line.is_empty()));
                let body =
                    json!({"revision":revision,"start":start,"total":total,"messages":messages})
                        .to_string();
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            };
            reply(
                "private-child",
                None,
                "private-revision",
                1,
                4,
                json!([
                    row("reasoning", "private"),
                    progress("/private-nested"),
                    row("assistant", "latest")
                ]),
            );
            for rev in ["wrong", "private-revision"] {
                reply(
                    "private-child",
                    Some(1),
                    rev,
                    0,
                    4,
                    json!([row("user", "older")]),
                );
            }
            reply("private-nested", None, "nested", 0, 0, json!([]));
            reply(
                "private-child",
                None,
                "final",
                0,
                1,
                json!([row("assistant", "final")]),
            );
        });
        let read = |before| chats.child(&root, link.watch, link.id, before);
        let page = read(None).unwrap();
        assert!(page.active && !page.clipped);
        assert_eq!(page.older, Some(1));
        assert_eq!(page.messages.len(), 2);
        assert_eq!(page.messages[1].id, "saved-3");
        assert!(!serde_json::to_string(&page).unwrap().contains("private"));
        assert!(matches!(read(Some(2)), Err(Error::Stale)));
        assert!(matches!(read(page.older), Err(Error::Stale)));
        let older = read(page.older).unwrap();
        assert_eq!(older.messages[0].text, "older");
        assert!(older.older.is_none());
        let nested = page.messages[0].child.as_ref().unwrap();
        assert_eq!(nested.watch, link.watch);
        assert_ne!(nested.id, link.id);
        assert!(
            chats
                .child(&root, nested.watch, nested.id, None)
                .unwrap()
                .messages
                .is_empty()
        );
        child["subagent"]["status"] = json!("completed");
        v.session
            .transcript
            .replace_snapshot(serde_json::from_value(json!([child])).unwrap());
        assert_eq!(
            v.snapshot(Some(&live)).messages[0].child.as_ref(),
            Some(link)
        );
        let refreshed = read(None).unwrap();
        assert!(!refreshed.active);
        assert_eq!(refreshed.messages[0].text, "final");
        server.join().unwrap();
        drop(live);
        assert!(matches!(read(None), Err(Error::Stale)));
        assert!(matches!(
            chats.child(&root, nested.watch, nested.id, None),
            Err(Error::Stale)
        ));
    }

    #[test]
    fn detail_is_explicit_bounded_and_tied_to_the_live_chat() {
        use proteus_contracts::domain::{Event, ToolCall};
        let registry = super::super::details::Registry::default();
        let mut v = view();
        let live = registry.watch("one");
        for (id, name, args) in [
            (
                "a",
                "exec_command",
                serde_json::json!({"cmd":"echo demo","env":"private"}),
            ),
            (
                "b",
                "request_user_input",
                serde_json::json!({"cmd":"secret"}),
            ),
            (
                "c",
                "apply_patch",
                serde_json::json!({"patch":"界".repeat(15000)}),
            ),
        ] {
            v.session.transcript.apply_runtime_owned(
                Uuid::nil(),
                Event::ToolCallRequested {
                    call: ToolCall::new(id, name, args),
                    parent_call_id: None,
                },
            );
        }
        let state = v.snapshot(Some(&live));
        assert!(!serde_json::to_string(&state).unwrap().contains("echo demo"));
        let first = &state.messages[0];
        assert_eq!(first.tool_name.as_deref(), Some("exec_command"));
        let token = first.tool_layout.as_ref().unwrap().watch.unwrap();
        let detail = registry.read("one", token, &first.id).unwrap();
        assert_eq!(detail.subject, "echo demo");
        assert!(detail.output.is_empty());
        assert!(
            state.messages[1]
                .tool_layout
                .as_ref()
                .unwrap()
                .watch
                .is_none()
        );
        assert!(registry.read("one", token, &state.messages[1].id).is_err());
        let patch = registry.read("one", token, &state.messages[2].id).unwrap();
        assert!(patch.truncated && patch.subject.len() == 39_999);
        assert!(registry.read("other", token, &first.id).is_err());
        drop(live);
        assert!(registry.read("one", token, &first.id).is_err());
    }

    #[test]
    fn mobile_chain_keeps_one_child_card_and_never_exposes_its_duplicate_call() {
        use serde_json::json;
        let session = json!({"session_id":Uuid::new_v4(),"session_dir":"/private/child"});
        let card = json!({"role":"system","streaming":false,"text":"private","images":[],
            "subagent":{"child_thread_id":"private-thread","role":"explore","status":"failed",
             "session":session,"description":"private","tools":[]}});
        let call = |id: &str, metadata| {
            json!({"role":"system","streaming":false,"text":"private","images":[],
            "tool":{"name":"exec_command","call_id":id,"args":{},"status":"done","metadata":metadata}})
        };
        let mut alias = call(
            "private-alias",
            json!({"tool":"spawn_agent","child_thread_id":"private-thread","subagent_session":session}),
        );
        alias["tool"]["name"] = json!("spawn_agent");
        let mut v = view();
        let registry = super::super::details::Registry::default();
        let watch = registry.watch("test");
        v.session.transcript.replace_snapshot(
            serde_json::from_value(json!([
                call("one", json!({})),
                alias,
                card,
                call("two", json!({}))
            ]))
            .unwrap(),
        );
        let state = v.snapshot(Some(&watch));
        let rows = &state.messages;
        assert_eq!(rows.len(), 3);
        assert!(
            rows.iter()
                .all(|m| m.tool_layout.as_ref().unwrap().chain.as_ref() == Some(&rows[0].id))
        );
        assert_eq!(rows[1].tool_status.as_deref(), Some("failed"));
        assert!(rows[1].child.is_some());
        assert!(rows[1].tool_layout.as_ref().unwrap().watch.is_none());
        assert!(!serde_json::to_string(&state).unwrap().contains("private"));
        let (older, offers) = row_page(
            v.session.transcript.entries(),
            4,
            14,
            true,
            None,
            &v.context,
            v.summaries,
        );
        assert_eq!(older.messages.len(), 3);
        assert_eq!(offers.len(), 1);
        assert!(
            older
                .messages
                .iter()
                .all(|m| m.tool_layout.as_ref().unwrap().chain.as_deref() == Some("saved-10"))
        );
        v.session
            .transcript
            .replace_snapshot(serde_json::from_value(json!([card, alias])).unwrap());
        let single = v.snapshot(Some(&watch));
        assert_eq!(single.messages.len(), 1);
        assert!(single.messages[0].child.is_some());
        assert!(single.messages[0].tool_layout.is_none());
        // The hidden task receipt belongs to this card, not a new run.
        assert_eq!(single.messages[0].tool_span, Some(0..2));
        assert!(single.messages[0].turn.is_some());
    }

    #[test]
    fn summaries_are_opt_in_and_keep_editor_and_tools_in_one_run() {
        use serde_json::json;
        let rows = json!([
            {"role":"reasoning","text":"**Checking**","streaming":false,"images":[]},
            {"role":"system","text":"private","streaming":false,"images":[],
             "subagent":{"child_thread_id":"private","role":"editor","status":"running","tools":[]}},
            {"role":"reasoning","text":"Review","streaming":true,"images":[]},
            {"role":"system","text":"private","streaming":false,"images":[],
             "tool":{"name":"shell","call_id":"private","status":"done","args":{},"metadata":null}},
            {"role":"assistant","text":"OK","streaming":false,"images":[]}
        ]);
        let mut v = view();
        v.session
            .transcript
            .replace_snapshot(serde_json::from_value(rows.clone()).unwrap());
        assert_eq!(v.state().messages.len(), 3);
        v.summaries = true;
        let registry = super::super::details::Registry::default();
        let watch = registry.watch_with_summaries("test", true);
        let state = v.snapshot(Some(&watch));
        let messages = &state.messages;
        assert_eq!(messages.len(), 5);
        assert!(matches!(messages[0].role, Role::Reasoning));
        assert_eq!(messages[0].text, "**Checking**");
        assert!(messages[2].streaming);
        assert!(
            messages[..4]
                .iter()
                .all(|m| m.tool_layout.as_ref().unwrap().chain.as_ref() == Some(&messages[1].id))
        );
        assert!(
            messages[..3]
                .iter()
                .all(|m| m.tool_layout.as_ref().unwrap().watch.is_none()
                    && m.prefix.is_none()
                    && m.turn.is_none())
        );
        assert!(messages[4].tool_layout.is_none());
        assert!(!serde_json::to_string(&state).unwrap().contains("private"));
        let page = AppTranscriptPage {
            revision: "r".into(),
            start: 0,
            total: 5,
            base: None,
            messages: serde_json::from_value(rows).unwrap(),
        };
        let (child, _) = child_page(page.clone(), None, true).unwrap();
        assert_eq!(child.messages.len(), 5);
        assert_eq!(
            child.messages[0]
                .tool_layout
                .as_ref()
                .unwrap()
                .chain
                .as_deref(),
            Some("saved-1")
        );
        assert_eq!(child_page(page, None, false).unwrap().0.messages.len(), 3);
    }

    #[test]
    fn chain_uses_desktop_groups_and_links_only_visible_calls() {
        use proteus_contracts::domain::{Event, ToolCall};
        let mut v = view();
        for (id, name, parent) in [
            ("private-root", "code_mode", None),
            ("private-peer", "search", None),
            ("private-child", "read_file", Some("private-root")),
        ] {
            v.session.transcript.apply_runtime_owned(
                Uuid::nil(),
                Event::ToolCallRequested {
                    call: ToolCall::new(id, name, serde_json::json!({"path":"private-arg"})),
                    parent_call_id: parent.map(str::to_owned),
                },
            );
        }
        v.context = Arc::new(ContextProjection {
            revision: Uuid::new_v4(),
            tools: ["private-child".into()].into(),
            ..Default::default()
        });
        let state = v.state();
        let rows = &state.messages;
        assert_eq!(rows.len(), 3);
        assert!(!rows[0].outside_context && !rows[1].outside_context && rows[2].outside_context);
        let layout = |n: usize| rows[n].tool_layout.as_ref().unwrap();
        assert_eq!(layout(0).chain.as_ref(), Some(&rows[0].id));
        assert_eq!(layout(2).chain, layout(0).chain);
        assert_eq!(layout(2).parent.as_ref(), Some(&rows[0].id));
        assert!(layout(1).parent.is_none());
        assert!(!serde_json::to_string(&state).unwrap().contains("private-"));
        let mut clipped = v.state();
        project_details(
            v.session.transcript.entries(),
            &[2],
            &mut clipped.messages[2..],
            PageWindow {
                first: 2,
                end: 3,
                base: 0,
            },
            Some(!v.session.running()),
            v.tool_stats.as_mut(),
            v.summaries,
        );
        assert!(
            clipped.messages[2]
                .tool_layout
                .as_ref()
                .unwrap()
                .parent
                .is_none()
        );
    }

    #[test]
    fn tool_output_line_counts_match_rust_lines() {
        let parts = ["", "x", "\r", "\n", "\r\n", "界", "\u{0085}", "\u{2028}"];
        for a in parts {
            for b in parts {
                for c in parts {
                    for d in parts {
                        let text = [a, b, c, d].concat();
                        assert_eq!(count_output_lines(&text), text.lines().count(), "{text:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn tool_scalar_cache_tracks_payload_versions_not_row_keys() {
        let mut stats = ToolCountsCache::default();
        let patch =
            |prefix: &str| format!("*** Update File: expected.rs\n{}", prefix.repeat(2_048));
        let mut tool = Arc::new(AppTranscriptTool {
            call_id: "before".into(),
            name: "apply_patch".into(),
            parent_call_id: None,
            terminal: None,
            args: serde_json::json!({"patch": patch("+old\n")}),
            effective_args: None,
            status: "done".into(),
            result: Some("old\n".repeat(2_048)),
            metadata: serde_json::Value::Null,
        });
        let first = measure_tool(Some(&mut stats), 42, &tool);
        assert_eq!((first.patch, first.lines), (Some((2_048, 0)), Some(2_048)));
        assert_eq!(Arc::strong_count(&tool), 1);

        let old = Arc::downgrade(&tool);
        let current = Arc::make_mut(&mut tool);
        current.effective_args = Some(serde_json::json!({"input": patch("-new\n")}));
        current.result = Some("new\n".repeat(3_072));
        assert!(old.upgrade().is_none());
        let replaced = measure_tool(Some(&mut stats), 42, &tool);
        assert_eq!(
            (replaced.patch, replaced.lines),
            (Some((0, 2_048)), Some(3_072))
        );

        let current = Arc::make_mut(&mut tool);
        current.effective_args = Some(
            serde_json::json!({"patch": format!("*** Update File: expected.rs\n+{}", "x".repeat(128 * 1024))}),
        );
        current.result = Some("x".repeat(64 * 1024 + 1));
        let elided = measure_tool(Some(&mut stats), 42, &tool);
        assert_eq!((elided.patch, elided.lines), (None, None));
    }

    #[test]
    fn only_a_complete_response_carries_the_desktop_rate_and_bounded_model() {
        let mut v = view();
        let row = |role: &str| -> AppTranscriptMessage {
            serde_json::from_value(
                serde_json::json!({"role":role,"text":"row","images":[],"streaming":false}),
            )
            .unwrap()
        };
        let mut last = row("assistant");
        last.turn_metrics = Some(Box::new(proteus_contracts::app_protocol::AppTurnMetrics {
            input_tokens: Some(200),
            cached_input_tokens: Some(189),
            models: vec![proteus_contracts::domain::ModelRef::new("custom", "Orion")],
            output_tokens: Some(124),
            elapsed_ms: Some(5000),
        }));
        let mut tail = last.clone();
        let metrics = tail.turn_metrics.as_mut().unwrap();
        metrics.elapsed_ms = Some(0);
        metrics.models[0].model = "界".repeat(400);
        v.session.transcript.prepend(vec![
            row("user"),
            row("assistant"),
            row("reasoning"),
            last,
            row("user"),
            tail,
        ]);
        let state = v.state();
        assert_eq!(state.messages.len(), 5);
        assert!(state.messages[0].turn.is_none() && state.messages[1].turn.is_none());
        let info = state.messages[2].turn.as_ref().unwrap();
        assert_eq!(
            (
                info.input_tokens,
                info.cached_input_tokens,
                info.output_tokens
            ),
            (Some(200), Some(189), Some(124))
        );
        assert_eq!(info.tps, Some(24.8));
        assert_eq!(info.model, "Orion");
        let tail = state.messages[4].turn.as_ref().unwrap();
        assert!(tail.tps.is_none() && tail.model.len() <= 256 && tail.model.ends_with('…'));
    }

    #[test]
    fn queued_messages_and_history_share_one_ordered_phone_budget() {
        use proteus_contracts::{app_protocol::AppQueuedUserMessage, domain::new_message_id};
        let mut view = view();
        for _ in 0..ROWS {
            view.session.transcript.push_user(None, "history", vec![]);
        }
        let mut pending = AppPendingRequests::new(Uuid::from_u128(1), "s".into());
        let mut queue = vec![
            AppQueuedUserMessage::new(new_message_id(), "первое"),
            AppQueuedUserMessage::new(new_message_id(), "второе"),
        ];
        queue[1].retained = true;
        let (first, second) = (queue[0].message_id, queue[1].message_id);
        pending.queued_user_messages = queue;
        view.session.pending = Some(pending.clone().into());
        let state = view.state();
        assert_eq!(state.messages.len(), ROWS);
        assert!(state.truncated);
        assert_eq!(state.messages[ROWS - 2].text, "В очереди · первое");
        assert_eq!(state.messages[ROWS - 1].text, "Черновик · второе");
        assert!(state.queue_controls[&first].editable);
        assert!(state.queue_controls[&second].retained);
        assert!(!queue_control(&pending.queued_user_messages[0], 1).editable);
        pending.queued_user_messages[0].image_count = 1;
        view.session.pending = Some(pending.clone().into());
        assert!(!view.state().queue_controls[&first].editable);
        pending.queued_user_messages[1].text = "✦".repeat(TEXT_BUDGET);
        view.session.pending = Some(pending.into());
        let state = view.state();
        assert!(state.truncated);
        assert_eq!(state.messages.len(), 1);
        assert!(state.messages[0].text.starts_with("Черновик · ✦"));
        assert_eq!(state.queue_controls.len(), 1);
        assert!(!state.queue_controls[&second].editable);
        assert!(state.messages[0].text.len() <= TEXT_BUDGET);
    }

    #[test]
    fn mobile_approval_detail_keeps_exact_format_and_never_sends_a_partial_result() {
        let request = |pad| {
            AppApprovalRequest::new(
                "review".into(),
                proteus_contracts::domain::ToolCall::new(
                    "call",
                    "edit_file",
                    serde_json::json!({
                        "path": "заметки.txt",
                        "text": "line\n🦀\tquote\"",
                        "padding": "a".repeat(pad)
                    }),
                ),
                "/mock/проект".into(),
                "Проверьте изменения".into(),
                None,
            )
        };
        let formatted = |request: &AppApprovalRequest| {
            format!(
                "{}\n{}\n\n{}",
                request.reason,
                request.cwd.display(),
                serde_json::to_string_pretty(&request.call.args).unwrap()
            )
        };
        let left = PROMPT_LIMIT - formatted(&request(0)).len();
        let request_at_limit = request(left);
        let expected = formatted(&request_at_limit);
        assert_eq!(expected.len(), PROMPT_LIMIT);
        let Some(Prompt::Approval { detail, .. }) = approval(&request_at_limit) else {
            panic!("exact-size approval is still supported");
        };
        assert_eq!(detail, expected);
        assert!(approval(&request(left + 1)).is_none());
        let mut request_with_long_reason = request(0);
        request_with_long_reason.reason = "原因".repeat(PROMPT_LIMIT);
        assert!(approval(&request_with_long_reason).is_none());
    }

    #[::core::prelude::v1::test]
    fn private_questions_cannot_leak_through_the_earlier_approval() {
        let request = |flag| {
            AppApprovalRequest::new(
                "a".into(),
                proteus_contracts::domain::ToolCall::new(
                    "tool",
                    "request_user_input",
                    serde_json::json!({"questions":[{"question":"sensitive", "is_secret":flag}]}),
                ),
                "/mock/project".into(),
                "once".into(),
                None,
            )
        };
        assert!(approval(&request(true)).is_none());
        assert!(approval(&request(false)).is_some());
    }

    #[test]
    fn mobile_input_preserves_exact_wire_budget_without_counting_desktop_only_fields() {
        let mut input_request = question(false);
        input_request.questions[0].options[0].preview = Some("desktop-only".repeat(PROMPT_LIMIT));
        let initial = input(&input_request).unwrap();
        let base = crate::json_size::compact(&initial).unwrap();
        input_request.questions[0].options[0]
            .description
            .push_str(&"x".repeat(PROMPT_LIMIT - base));
        let admitted = input(&input_request).unwrap();
        assert_eq!(crate::json_size::compact(&admitted).unwrap(), PROMPT_LIMIT);
        input_request.questions[0].options[0].description.push('x');
        assert!(input(&input_request).is_none());

        input_request.questions[0].options[0].description = "\0".repeat(PROMPT_LIMIT / 2);
        assert!(input(&input_request).is_none());
        input_request.questions[0].options[0].description = "🦀".repeat(PROMPT_LIMIT);
        assert!(input(&input_request).is_none());
    }

    #[test]
    fn secret_requests_stay_on_desktop_and_only_current_choices_are_valid() {
        let mut view = view();
        let mut pending = AppPendingRequests::new(Uuid::from_u128(1), "s".into());
        pending.user_inputs.push(question(true));
        view.session.pending = Some(pending.into());
        let state = serde_json::to_string(&view.state()).unwrap();
        assert!(state.contains("desktop"));
        for field in ["Заголовок", "Синий", "Описание", "/private/fixture"] {
            assert!(!state.contains(field));
        }
        let answer = |value: &str| BTreeMap::from([("choice".into(), vec![value.to_owned()])]);
        assert!(matches!(
            super::super::validate_answers(&question(true), answer("Синий")),
            Err(Error::Unsupported)
        ));
        assert!(matches!(
            super::super::validate_answers(&question(false), answer("Красный")),
            Err(Error::Invalid)
        ));
        assert!(super::super::validate_answers(&question(false), answer("Синий")).is_ok());
    }

    #[test]
    fn bounded_mobile_state_uses_the_desktop_cursor_and_drops_reasoning() {
        use proteus_contracts::app_protocol::AppTranscriptCursor;

        let mut view = view();
        let message = |role: &str, text: &str| -> AppTranscriptMessage {
            serde_json::from_value(
                serde_json::json!({"role":role,"text":text,"images":[],"streaming":false,"timestamp_ms":1_793_295_600_000_i64}),
            )
            .unwrap()
        };
        let snapshot = |seq, text: &str, before: Option<usize>| {
            BatchItem::Barrier(PumpItem::Event(Box::new(AppServerEvent::SessionSnapshot {
                snapshot: Box::new(AppSessionSnapshot {
                    session_id: Uuid::from_u128(1),
                    stream_id: "a".to_owned(),
                    seq,
                    root_thread_id: None,
                    history: before.map(|before| AppTranscriptCursor {
                        revision: "r".into(),
                        before,
                        base: None,
                    }),
                    execution: Default::default(),
                    transcript: vec![
                        message("user", "Задача"),
                        message("reasoning", "hidden summary"),
                        message("assistant", text),
                    ],
                }),
            })))
        };
        assert!(view.apply(snapshot(2, "Ответ", Some(1))).unwrap());
        assert!(std::mem::take(&mut view.refresh_context));
        assert!(std::mem::take(&mut view.refresh_quota));
        assert!(!view.apply(snapshot(1, "Старый текст", None)).unwrap());
        assert!(!view.refresh_context);
        let state = view.state();
        assert!(state.truncated);
        assert_eq!(state.messages.len(), 2);
        assert_eq!(state.messages[1].text, "Ответ");
        assert_eq!(state.messages[1].timestamp_ms, Some(1_793_295_600_000));
        assert!(view.apply(snapshot(3, "Ответ", Some(0))).unwrap());
        assert!(!view.refresh_quota);
        view.apply(BatchItem::Barrier(PumpItem::Event(Box::new(
            AppServerEvent::ModulesReloaded {
                old_epoch: 1,
                new_epoch: 2,
                tool_names: Vec::new(),
            },
        ))))
        .unwrap();
        assert!(view.refresh_quota);
        assert!(!view.state().truncated);
        for _ in 0..120 {
            view.session.transcript.push_user(None, "Текст", vec![]);
        }
        assert_eq!(view.state().messages.len(), ROWS);
        view.session
            .transcript
            .push_user(None, &"★".repeat(TEXT_BUDGET + 1), vec![]);
        let state = view.state();
        assert!(state.truncated);
        assert!(state.messages.iter().map(|m| m.text.len()).sum::<usize>() <= TEXT_BUDGET);
    }
}
