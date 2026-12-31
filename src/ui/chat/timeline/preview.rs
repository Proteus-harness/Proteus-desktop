//! Fetch only an open card's off-screen turn. Its state belongs to the
//! hover card, not to the transcript: hovering cannot cancel a scroll seek.
use super::*;
use std::sync::{Arc, Weak};
use proteus_contracts::app_protocol::{AppTranscriptCursor, AppTranscriptPage, HISTORY_PAGE_ROWS};

#[derive(Default, Clone)]
pub(super) struct Preview {
    pub id: Option<uuid::Uuid>,
    pub prompt: String,
    pub reply: Option<String>,
}

impl Preview {
    fn new(id: Option<uuid::Uuid>, text: &str, images: bool) -> Self {
        let prompt = if images && text.trim().is_empty() {
            "Изображение".to_owned()
        } else {
            format::peek_block(text.trim_start(), 2, 112)
        };
        Self {
            id,
            prompt,
            reply: None,
        }
    }
    fn answer(&mut self, text: &str) {
        let text = format::peek_block(text.trim_start(), 3, 224);
        if !text.is_empty() {
            self.reply = Some(text);
        }
    }
}

struct ResidentPreview {
    content: Preview,
    complete: bool,
}

fn resident(entries: &[Entry], row: usize, range: Option<HistoryRange>) -> Option<ResidentPreview> {
    let (local, user) = loaded_user_row(entries, row, range)?;
    let mut content = Preview::new(user.message_id, &user.text, !user.images.is_empty());
    for entry in &entries[local + 1..] {
        if entry.role == Role::User {
            // A tool-only turn is complete too. Do not reload the same
            // history just because its preview has no assistant text.
            return Some(ResidentPreview {
                content,
                complete: true,
            });
        }
        if entry.role == Role::Assistant {
            content.answer(&entry.text);
            if content.reply.is_some() {
                return Some(ResidentPreview {
                    content,
                    complete: true,
                });
            }
        }
    }
    Some(ResidentPreview {
        content,
        complete: false,
    })
}

// History pages are addressed by their exclusive end. Always ask for the
// prompt first. For long tool runs also check the final page for the reply.
fn archived(
    row: usize,
    end: usize,
    revision: &str,
    mut read: impl FnMut(&AppTranscriptCursor, usize) -> Option<AppTranscriptPage>,
) -> Option<Preview> {
    let mut page = |first: usize, before: usize| {
        let cursor = AppTranscriptCursor {
            before,
            revision: revision.to_owned(),
            base: None,
        };
        let mut page = read(&cursor, before - first)?;
        if !super::super::history::page_matches(&cursor, &page) {
            return None;
        }
        // A legacy Core can ignore the shorter limit. Its page ending at
        // the same cursor still contains the requested suffix.
        let skip = first.checked_sub(page.start)?;
        page.messages.drain(..skip);
        Some(page.messages)
    };
    if row >= end {
        return None;
    }
    let before = row.saturating_add(HISTORY_PAGE_ROWS).min(end);
    let first = page(row, before).or_else(|| {
        if before == row + 1 {
            None
        } else {
            page(row, row + 1)
        }
    })?;
    let user = first.first().filter(|m| m.role == "user")?;
    let mut result = Preview::new(user.message_id, &user.text, !user.images.is_empty());
    let next = row + first.len();
    let mut scan = |messages: &[proteus_contracts::app_protocol::AppTranscriptMessage]| {
        for entry in messages {
            if entry.role == "user" {
                return true;
            }
            if entry.role == "assistant" {
                result.answer(&entry.text);
                if result.reply.is_some() {
                    return true;
                }
            }
        }
        false
    };
    if !scan(&first[1..]) && next < end {
        drop(first);
        if let Some(last) = page(next.max(end.saturating_sub(HISTORY_PAGE_ROWS)), end) {
            scan(&last);
        }
    }
    Some(result)
}

// A disappeared hover does not need a fallback or another history page.
// Check at request boundaries without keeping the keyed state alive.
fn archived_while_owned(
    owner: &Weak<()>,
    row: usize,
    end: usize,
    revision: &str,
    mut read: impl FnMut(&AppTranscriptCursor, usize) -> Option<AppTranscriptPage>,
) -> Option<Preview> {
    archived(row, end, revision, |at, limit| {
        if owner.strong_count() == 0 {
            return None;
        }
        let page = read(at, limit);
        (owner.strong_count() != 0).then_some(page).flatten()
    })
}

#[derive(Default)]
struct PreviewLoad {
    owner: Arc<()>,
    value: Option<Option<Preview>>,
}

fn prefer_resident(
    displayed: &[Entry],
    live_entries: Option<&[Entry]>,
    row: usize,
    range: Option<HistoryRange>,
) -> Option<ResidentPreview> {
    let local = resident(displayed, row, range);
    if local.as_ref().is_some_and(|preview| preview.complete) {
        return local;
    }
    let fallback = live_entries.zip(range).and_then(|(entries, mut live)| {
        live.start = live.total.checked_sub(entries.len())?;
        live.rows = entries.len();
        resident(entries, row, Some(live))
    });
    match (local, fallback) {
        (Some(old), Some(new))
            if new.complete && old.content.id.is_some() && old.content.id == new.content.id =>
        {
            Some(new)
        }
        (local, fallback) => local.or(fallback),
    }
}

pub(super) fn card(
    chat: &WeakEntity<Chat>,
    row: usize,
    ordinal: usize,
    next: Option<usize>,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let value = chat
        .read_with(cx, |chat, cx| {
            let range = document_range(chat);
            let local = prefer_resident(
                chat.display_transcript().entries(),
                chat.history
                    .archived()
                    .then(|| chat.session.transcript.entries()),
                row,
                range,
            );
            let source = if local.as_ref().is_some_and(|preview| preview.complete) {
                None
            } else {
                chat.api
                    .as_ref()
                    .zip(chat.history.turn_cursor())
                    .map(|(api, cursor)| {
                        (
                            cursor.revision.clone(),
                            api.clone(),
                            chat.session.dir().to_owned(),
                            chat.thread_view.read(cx).timeline.clone(),
                        )
                    })
            };
            (local.map(|preview| preview.content), source)
        })
        .ok();
    let mut loading = false;
    let mut content = None;
    if let Some((local, source)) = value {
        content = local;
        if let Some((revision, api, session, timeline)) = source
            && let Some(index) = timeline.read(cx).index.as_ref().filter(|i| {
                i.session == session
                    && i.turns.revision == revision
                    && i.turns.user_rows.binary_search(&row).is_ok()
            })
        {
            let end = next.unwrap_or(index.turns.total).min(index.turns.total);
            use std::hash::{DefaultHasher, Hash, Hasher};
            let mut hash = DefaultHasher::new();
            (api.connection_id(), &session, &revision, row, end).hash(&mut hash);
            let key = ElementId::NamedInteger("turn-preview-load".into(), hash.finish());
            let state = window.use_keyed_state(key, cx, |_, cx: &mut Context<PreviewLoad>| {
                let load = PreviewLoad::default();
                let owner = Arc::downgrade(&load.owner);
                cx.spawn(async move |this, cx| {
                    let preview = cx
                        .background_executor()
                        .spawn(async move {
                            archived_while_owned(&owner, row, end, &revision, |at, limit| {
                                api.history_preview_page(&session, at, limit).ok()
                            })
                        })
                        .await;
                    this.update(cx, |slot, cx| {
                        slot.value = Some(preview);
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
                load
            });
            match &state.read(cx).value {
                Some(Some(preview)) => content = Some(preview.clone()),
                None => loading = true,
                _ => {}
            }
        }
    }
    let action = bookmarks::bookmark_button(chat, row, ordinal, content.as_ref(), cx);
    let Preview { prompt, reply, .. } = content.unwrap_or_default();
    let title = if !prompt.is_empty() {
        prompt
    } else if loading {
        "Загрузка…".into()
    } else {
        format!("Сообщение пользователя {}", ordinal + 1)
    };
    hover_card::surface(title, action, reply, window, cx)
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn long_archived_turn_checks_both_ends_and_does_not_cross_a_user_boundary() {
    let fetch = |at: &AppTranscriptCursor, n: usize| {
        let start = at.before - n;
        Some(AppTranscriptPage {
            revision: at.revision.clone(),
            start,
            total: 302,
            base: None,
            messages: (start..at.before)
                .map(|i| proteus_contracts::app_protocol::AppTranscriptMessage {
                    message_id: None,
                    role: match i {
                        3 | 300 => "user",
                        299 | 301 => "assistant",
                        _ => "system",
                    }
                    .into(),
                    text: format!("row {i}"),
                    timestamp_ms: None,
                    phase: None,
                    images: vec![],
                    subagent: None,
                    tool: None,
                    turn_metrics: None,
                    streaming: false,
                })
                .collect(),
        })
    };
    // A live owner sees identical page requests and previews, including
    // the single-row fallback if the initial request fails.
    for fallback in [false, true] {
        let mut original_calls = Vec::new();
        let original = archived(3, 300, "source", |at, n| {
            original_calls.push((at.before, n));
            if fallback && original_calls.len() == 1 {
                None
            } else {
                fetch(at, n)
            }
        })
        .unwrap();
        let load = PreviewLoad::default();
        let owner = Arc::downgrade(&load.owner);
        let mut owned_calls = Vec::new();
        let owned = archived_while_owned(&owner, 3, 300, "source", |at, n| {
            owned_calls.push((at.before, n));
            if fallback && owned_calls.len() == 1 {
                None
            } else {
                fetch(at, n)
            }
        })
        .unwrap();
        assert_eq!(owned_calls, original_calls);
        assert_eq!(
            (owned.id, owned.prompt, owned.reply),
            (original.id, original.prompt, original.reply)
        );
        assert_eq!(owned_calls.len(), if fallback { 3 } else { 2 });
        drop(load);
    }

    // Closing the card during the first response suppresses both the
    // long-turn final page and the retry after a failed first response.
    for failed in [false, true] {
        let mut load = Some(PreviewLoad::default());
        let owner = Arc::downgrade(&load.as_ref().unwrap().owner);
        let mut reads = 0;
        let preview = archived_while_owned(&owner, 3, 300, "source", |at, n| {
            reads += 1;
            drop(load.take());
            if failed { None } else { fetch(at, n) }
        });
        assert!(preview.is_none());
        assert_eq!(reads, 1);
        assert!(
            archived_while_owned(&owner, 3, 300, "source", |_, _| panic!("closed hover read"))
                .is_none()
        );
    }

    let p = archived(3, 300, "source", fetch).unwrap();
    assert_eq!(p.prompt, "row 3");
    assert_eq!(p.reply.as_deref(), Some("row 299"));
    assert!(archived(4, 300, "source", fetch).is_none());
    assert!(archived(3, 299, "source", fetch).unwrap().reply.is_none());
    assert!(
        archived(3, 300, "source", |at, n| {
            let mut p = fetch(at, n)?;
            p.revision = "stale".into();
            Some(p)
        })
        .is_none()
    );
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn resident_tool_only_preview_needs_no_archive_after_its_next_user() {
    use proteus_contracts::app_protocol::AppTranscriptMessage;

    let mut transcript = crate::transcript::Transcript::default();
    transcript.reset(
        [
            ("user", "request"),
            ("system", "tool complete"),
            ("assistant", "  "),
            ("user", "following prompt"),
            ("assistant", "following answer"),
        ]
        .map(|(role, text)| AppTranscriptMessage {
            message_id: None,
            role: role.into(),
            text: text.into(),
            timestamp_ms: None,
            phase: None,
            images: vec![],
            tool: None,
            subagent: None,
            turn_metrics: None,
            streaming: false,
        })
        .to_vec(),
    );
    let entries = transcript.entries();
    let range = HistoryRange {
        start: 100,
        rows: entries.len(),
        total: 200,
    };
    let settled = resident(entries, 100, Some(range)).unwrap();
    assert!(settled.complete);
    assert_eq!(settled.content.prompt, "request");
    assert!(settled.content.reply.is_none());

    let cutoff = HistoryRange { rows: 3, ..range };
    let partial = resident(&entries[..3], 100, Some(cutoff)).unwrap();
    assert!(!partial.complete);
    assert!(partial.content.reply.is_none());

    let answered = resident(entries, 103, Some(range)).unwrap();
    assert!(answered.complete);
    assert_eq!(answered.content.reply.as_deref(), Some("following answer"));
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn a_partial_archive_preview_uses_the_complete_already_loaded_live_turn() {
    use proteus_contracts::app_protocol::AppTranscriptMessage;

    let rows = |items: &[(&str, &str)]| {
        items
            .iter()
            .map(|&(role, text)| AppTranscriptMessage {
                message_id: Some(uuid::Uuid::from_u128(match text {
                    "question" => 1,
                    "live answer" => 2,
                    _ => 3,
                })),
                role: role.into(),
                text: text.into(),
                timestamp_ms: None,
                phase: None,
                images: vec![],
                subagent: None,
                tool: None,
                turn_metrics: None,
                streaming: false,
            })
            .collect()
    };
    let mut archive = crate::transcript::Transcript::default();
    archive.reset(rows(&[("assistant", "previous"), ("user", "question")]));
    let mut live = crate::transcript::Transcript::default();
    live.reset(rows(&[("user", "question"), ("assistant", "live answer")]));
    let range = Some(HistoryRange {
        start: 98,
        rows: 2,
        total: 101,
    });

    let preview = prefer_resident(archive.entries(), Some(live.entries()), 99, range).unwrap();
    assert!(
        preview.complete,
        "already-loaded answer should suppress the history RPC"
    );
    assert_eq!(preview.content.prompt, "question");
    assert_eq!(preview.content.reply.as_deref(), Some("live answer"));

    live.reset(rows(&[
        ("user", "rewritten question"),
        ("assistant", "live answer"),
    ]));
    let rewritten = prefer_resident(archive.entries(), Some(live.entries()), 99, range).unwrap();
    assert!(
        !rewritten.complete,
        "a prompt at the same ordinal can be a different turn"
    );
    assert_eq!(rewritten.content.prompt, "question");

    let archive_only = prefer_resident(archive.entries(), None, 99, range).unwrap();
    assert!(!archive_only.complete);
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn short_archived_preview_accepts_the_requested_suffix_of_a_legacy_page() {
    let mut reads = Vec::new();
    let load = PreviewLoad::default();
    let owner = Arc::downgrade(&load.owner);
    let preview = archived_while_owned(&owner, 90, 91, "saved", |cursor, limit| {
        reads.push((cursor.before, limit));
        let start = cursor.before - HISTORY_PAGE_ROWS;
        Some(AppTranscriptPage {
            revision: cursor.revision.clone(),
            start,
            total: 125,
            base: None,
            messages: (start..cursor.before)
                .map(|row| proteus_contracts::app_protocol::AppTranscriptMessage {
                    message_id: None,
                    role: if row == 90 { "user" } else { "assistant" }.into(),
                    text: format!("row {row}"),
                    timestamp_ms: None,
                    phase: None,
                    images: vec![],
                    subagent: None,
                    tool: None,
                    turn_metrics: None,
                    streaming: false,
                })
                .collect(),
        })
    });
    let preview = preview.expect("the legacy page contains the requested prompt");
    assert_eq!(preview.prompt, "row 90");
    assert_eq!(preview.reply, None);
    assert_eq!(reads, [(91, 1)]);

    reads.clear();
    assert!(
        archived(90, 91, "saved", |cursor, limit| {
            reads.push((cursor.before, limit));
            None
        })
        .is_none()
    );
    assert_eq!(reads, [(91, 1)], "no identical one-row fallback");
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn archived_turn_preview_is_independent_of_large_tool_results() {
    use proteus_contracts::app_protocol::{AppTranscriptMessage, AppTranscriptTool};

    // Same named projection as Core provides. The two endpoint pages differ
    // only by large tools' optional result field, never by display rows.
    let fixture = |at: &AppTranscriptCursor, n: usize, omit: bool| {
        let start = at.before - n;
        Some(AppTranscriptPage {
            revision: at.revision.clone(),
            start,
            total: 150,
            base: None,
            messages: (start..at.before)
                .map(|i| {
                    let role = match i {
                        0 | 149 => "user",
                        148 => "assistant",
                        _ => "system",
                    };
                    let text = match i {
                        0 => "Prompt",
                        148 => "Final answer",
                        149 => "Next turn",
                        _ => "Tool row",
                    };
                    let large = i % 2 == 0;
                    let tool = (role == "system").then(|| AppTranscriptTool {
                        parent_call_id: None,
                        terminal: None,
                        call_id: format!("tool-{i}"),
                        name: "read_file".into(),
                        args: serde_json::Value::Null,
                        effective_args: None,
                        status: "done".into(),
                        result: (!omit || !large)
                            .then(|| "x".repeat(if large { 65537 } else { 65536 })),
                        metadata: serde_json::Value::Null,
                    });
                    AppTranscriptMessage {
                        message_id: Some(uuid::Uuid::from_u128((i + 1) as u128)),
                        role: role.into(),
                        text: text.into(),
                        images: vec![],
                        streaming: false,
                        timestamp_ms: None,
                        phase: None,
                        tool,
                        subagent: None,
                        turn_metrics: None,
                    }
                })
                .collect(),
        })
    };
    let read = |omit| {
        let mut requests = Vec::new();
        let preview = archived(0, 149, "saved", |at, n| {
            requests.push((at.before, n));
            fixture(at, n, omit)
        })
        .unwrap();
        ((preview.id, preview.prompt, preview.reply), requests)
    };
    let old = read(false);
    assert_eq!(read(true), old);
    assert_eq!(old.0.1, "Prompt");
    assert_eq!(old.0.2.as_deref(), Some("Final answer"));
    assert_eq!(old.1, [(50, 50), (149, 50)]);
}
