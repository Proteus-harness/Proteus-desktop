//! Fetch only an open card's off-screen turn. Its state belongs to the
//! hover card, not to the transcript: hovering cannot cancel a scroll seek.
use super::*;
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

fn resident(
    entries: &[Entry],
    row: usize,
    range: Option<HistoryRange>,
) -> Option<ResidentPreview> {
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
        let page = read(&cursor, before - first)?;
        (super::super::history::page_matches(&cursor, &page)
            && page.start == first
            && before <= page.total)
            .then_some(page.messages)
    };
    if row >= end {
        return None;
    }
    let before = row.saturating_add(HISTORY_PAGE_ROWS).min(end);
    let first = page(row, before).or_else(|| page(row, row + 1))?;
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
            let local = resident(chat.display_transcript().entries(), row, range).or_else(|| {
                let mut live = range.filter(|_| chat.history.archived())?;
                let entries = chat.session.transcript.entries();
                live.start = live.total.checked_sub(entries.len())?;
                resident(entries, row, Some(live))
            });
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
            let state =
                window.use_keyed_state(key, cx, |_, cx: &mut Context<Option<Option<Preview>>>| {
                    cx.spawn(async move |this, cx| {
                        let preview = cx
                            .background_executor()
                            .spawn(async move {
                                archived(row, end, &revision, |at, limit| {
                                    api.history_page_with_limit(&session, at, limit).ok()
                                })
                            })
                            .await;
                        this.update(cx, |slot, cx| {
                            *slot = Some(preview);
                            cx.notify();
                        })
                        .ok();
                    })
                    .detach();
                    None
                });
            match state.read(cx) {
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
