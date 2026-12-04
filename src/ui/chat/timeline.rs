//! A gutter for jumping between turns in a paged or live chat.

use std::{ops::Range, path::PathBuf};

use gpui_kit::base::{Button, Placement};
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::*;
use proteus_contracts::app_protocol::AppTranscriptTurns;

use super::{
    Chat,
    scroller::{ChatScroller, HistoryRange, ScrollTarget},
};
use crate::api::Api;
use crate::transcript::{Entry, Role};
use crate::ui::{
    format, prefs,
    tip::{Tip as _, TooltipAnchor},
};

const MARK_HEIGHT: f32 = 12.;
const TOP_INSET: f32 = 16.;
const MAX_MARKS: usize = 64;

pub(super) struct Timeline {
    chat: WeakEntity<Chat>,
    scroller: Entity<ChatScroller>,
    attempt: Option<IndexAttempt>,
    index: Option<SavedTurns>,
    built_for: Option<(u64, Option<HistoryRange>)>,
    height: Option<Pixels>,
    active: Range<usize>,
    indexed: usize,
    resident: Vec<usize>,
}

#[derive(Clone, PartialEq, Eq)]
struct IndexRequest {
    connection: u64,
    session: PathBuf,
    revision: String,
}

enum IndexAttempt {
    Loading {
        request: IndexRequest,
        retry_if_failed: bool,
    },
    Failed(IndexRequest),
}

impl IndexAttempt {
    fn request(&self) -> &IndexRequest {
        match self {
            Self::Loading { request, .. } | Self::Failed(request) => request,
        }
    }
}

struct SavedTurns {
    session: PathBuf,
    turns: AppTranscriptTurns,
}

impl IndexRequest {
    fn matches(&self, chat: &Chat, api: &Api, revision: &str) -> bool {
        self.connection == api.connection_id()
            && self.session == chat.session.dir
            && self.revision == revision
    }
}

impl Timeline {
    pub(super) fn new(chat: WeakEntity<Chat>, scroller: Entity<ChatScroller>) -> Self {
        Self {
            chat,
            scroller,
            attempt: None,
            index: None,
            built_for: None,
            height: None,
            active: 0..0,
            indexed: 0,
            resident: Vec::new(),
        }
    }

    pub(super) fn viewport_changed(&self, cx: &App) -> bool {
        let Some(chat) = self.chat.upgrade() else {
            return false;
        };
        let chat = chat.read(cx);
        let scroller = self.scroller.read(cx);
        let (height, revision) = scroller.timeline_position();
        let range = document_range(chat);
        self.built_for != Some((revision, range))
            || self.height != height
            || self.index_source(chat).is_some()
            || self.marks().len() >= 2
                && self.active
                    != visible_marks(self.marks(), offset_rows(scroller.timeline_rows(), range))
    }

    pub(super) fn sync_viewport(&mut self, cx: &mut Context<Self>) {
        let Some(chat) = self.chat.upgrade() else {
            return;
        };
        self.request_index(&chat, cx);
        self.refresh_viewport(chat.read(cx), cx);
        cx.notify();
    }

    fn refresh_viewport(&mut self, chat: &Chat, cx: &App) {
        let scroller = self.scroller.read(cx);
        let (height, revision) = scroller.timeline_position();
        let range = document_range(chat);
        self.update(revision, range, chat);
        self.height = height;
        self.active = if self.marks().len() >= 2 {
            visible_marks(self.marks(), offset_rows(scroller.timeline_rows(), range))
        } else {
            0..0
        };
    }

    fn index_source<'a>(&self, chat: &'a Chat) -> Option<(&'a Api, &'a str)> {
        let api = chat.api.as_ref()?;
        let revision = &chat.history.turn_cursor()?.revision;
        if chat.codex.is_some()
            || self.index.as_ref().is_some_and(|index| {
                index.session == chat.session.dir && index.turns.revision == *revision
            })
            || self
                .attempt
                .as_ref()
                .is_some_and(|attempt| attempt.request().matches(chat, api, revision))
        {
            return None;
        }
        Some((api, revision))
    }

    fn begin_index(&mut self, chat: &Chat) -> Option<(Api, IndexRequest)> {
        let (api, revision) = self.index_source(chat)?;
        let request = IndexRequest {
            connection: api.connection_id(),
            session: chat.session.dir.clone(),
            revision: revision.to_owned(),
        };
        self.attempt = Some(IndexAttempt::Loading {
            request: request.clone(),
            retry_if_failed: false,
        });
        self.built_for = None;
        Some((api.clone(), request))
    }

    pub(super) fn rearm_after_reconnect(&mut self, cx: &mut Context<Self>) {
        // Keep the in-flight request useful; a successful result needs no retry.
        match &mut self.attempt {
            Some(IndexAttempt::Loading {
                retry_if_failed, ..
            }) => *retry_if_failed = true,
            Some(IndexAttempt::Failed(_)) => {
                self.attempt = None;
                self.sync_after_layout(cx);
            }
            None => {}
        }
    }

    fn request_index(&mut self, chat: &Entity<Chat>, cx: &mut Context<Self>) {
        let Some((api, request)) = self.begin_index(chat.read(cx)) else {
            return;
        };
        let dir = request.session.clone();
        let revision = request.revision.clone();
        cx.spawn(async move |timeline, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { api.history_turns(&dir, &revision) })
                .await;
            timeline
                .update(cx, |this, cx| this.finish_index(request, result, cx))
                .ok();
        })
        .detach();
    }

    fn finish_index(
        &mut self,
        request: IndexRequest,
        result: anyhow::Result<AppTranscriptTurns>,
        cx: &mut Context<Self>,
    ) {
        let Some(IndexAttempt::Loading {
            request: current,
            retry_if_failed,
        }) = &self.attempt
        else {
            return;
        };
        if current != &request {
            return;
        }
        let retry_if_failed = *retry_if_failed;
        let chat = self.chat.upgrade();
        let turns = chat.as_ref().and_then(|chat| {
            let chat = chat.read(cx);
            let api = chat.api.as_ref()?;
            let cursor = chat.history.turn_cursor()?;
            let turns = result.ok()?;
            (request.matches(chat, api, &cursor.revision)
                && valid_index(&turns, &request.revision, cursor.before))
            .then_some(turns)
        });
        self.built_for = None;
        self.attempt = None;
        if let Some(turns) = turns {
            self.index = Some(SavedTurns {
                session: request.session,
                turns,
            });
        } else if retry_if_failed {
            self.sync_after_layout(cx);
            return;
        } else {
            // An unavailable old endpoint (or a failed retry) falls back to
            // resident turns without making another request on each frame.
            self.attempt = Some(IndexAttempt::Failed(request));
        }
        if let Some(chat) = chat {
            self.refresh_viewport(chat.read(cx), cx);
        }
        cx.notify();
    }

    fn sync_after_layout(&self, cx: &mut App) {
        // Retry through the list's layout callback even if the timeline's
        // retained subtree could be refreshed on its own.
        cx.notify(self.scroller.entity_id());
    }

    fn update(&mut self, revision: u64, range: Option<HistoryRange>, chat: &Chat) {
        if self.built_for == Some((revision, range)) {
            return;
        }
        self.built_for = Some((revision, range));
        self.indexed = 0;
        self.resident.clear();

        let saved = self.index.as_ref().and_then(|index| {
            let range = range?;
            let cursor = chat.history.turn_cursor()?;
            if index.session != chat.session.dir {
                return None;
            }
            let end = if index.turns.revision == cursor.revision {
                index.turns.total
            } else {
                cursor
                    .base
                    .as_ref()
                    .filter(|base| base.revision == index.turns.revision)?
                    .common_prefix
            };
            Some((range, index, end.min(index.turns.total).min(range.total)))
        });
        let entries = chat.display_transcript().entries();
        let start = range.map_or(0, |range| range.start);
        if let Some((range, index, end)) = saved {
            self.indexed = index.turns.user_rows.partition_point(|&row| row < end);
            let live = chat.session.transcript.entries();
            let live_start = range.total - live.len();
            // An append can add live rows while the persisted index is fetched.
            // A still-open archive window may overlap the live tail.
            self.resident
                .extend(user_rows_in(entries, start, end..live_start));
            self.resident
                .extend(user_rows_in(live, live_start, end..range.total));
        } else if !matches!(self.attempt, Some(IndexAttempt::Loading { .. }))
            || chat.history.turn_cursor().is_none()
        {
            // Older Core versions have no turn index. Preserve navigation
            // through the rows they did provide.
            self.resident.extend(user_rows(entries, start));
        }
    }

    fn marks(&self) -> TurnRows<'_> {
        TurnRows {
            saved: self
                .index
                .as_ref()
                .map_or(&[], |index| &index.turns.user_rows[..self.indexed]),
            resident: &self.resident,
        }
    }
}

impl Render for Timeline {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.chat.upgrade().is_none() {
            return Empty.into_any_element();
        }
        // Layout synchronizes the discrete turn range so a pixel scroll
        // within those turns can retain the marker subtree.
        let room = prefs::unscaled(self.height.unwrap_or(window.viewport_size().height), window)
            - TOP_INSET * 2.;
        let capacity = ((room / MARK_HEIGHT) as usize).min(MAX_MARKS);
        let marks = self.marks();
        if capacity.min(marks.len()) < 2 {
            return Empty.into_any_element();
        }

        v_flex()
            .absolute()
            .left_1()
            .top(prefs::scaled(TOP_INSET))
            .bottom(prefs::scaled(TOP_INSET))
            .w_4()
            .justify_center()
            .overflow_hidden()
            .children(
                display_marks(marks.len(), capacity, self.active.clone()).map(|turn| {
                    marker(
                        &self.chat,
                        marks.at(turn),
                        turn,
                        self.active.contains(&turn),
                        cx,
                    )
                }),
            )
            .into_any_element()
    }
}

fn valid_index(index: &AppTranscriptTurns, revision: &str, oldest_known_row: usize) -> bool {
    index.revision == revision
        && index.total >= oldest_known_row
        && index.user_rows.last().is_none_or(|&row| row < index.total)
        && index.user_rows.windows(2).all(|rows| rows[0] < rows[1])
}

fn document_range(chat: &Chat) -> Option<HistoryRange> {
    if chat.codex.is_some() {
        return None;
    }
    chat.history.range(&chat.session.transcript)
}

fn offset_rows(rows: Range<usize>, range: Option<HistoryRange>) -> Range<usize> {
    let offset = range.map_or(0, |range| range.start);
    rows.start + offset..rows.end + offset
}

fn user_rows(entries: &[Entry], start: usize) -> impl Iterator<Item = usize> + '_ {
    entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.role == Role::User)
        .map(move |(row, _)| start + row)
}

/// Limit the scan to the intersection of the logical range and this window.
fn user_rows_in(
    entries: &[Entry],
    start: usize,
    wanted: Range<usize>,
) -> impl Iterator<Item = usize> + '_ {
    let first = wanted.start.saturating_sub(start).min(entries.len());
    let last = wanted.end.saturating_sub(start).min(entries.len());
    user_rows(entries.get(first..last).unwrap_or_default(), start + first)
}

#[derive(Clone, Copy)]
struct TurnRows<'a> {
    saved: &'a [usize],
    resident: &'a [usize],
}

impl TurnRows<'_> {
    fn len(self) -> usize {
        self.saved.len() + self.resident.len()
    }

    fn at(self, index: usize) -> usize {
        self.saved
            .get(index)
            .copied()
            .unwrap_or_else(|| self.resident[index - self.saved.len()])
    }

    fn partition_point(self, before: impl Fn(&usize) -> bool) -> usize {
        let saved = self.saved.partition_point(&before);
        if saved == self.saved.len() {
            saved + self.resident.partition_point(before)
        } else {
            saved
        }
    }
}

fn visible_marks(marks: TurnRows<'_>, rows: Range<usize>) -> Range<usize> {
    if rows.is_empty() {
        return 0..0;
    }
    // The first visible row may be the reply to a prompt above the viewport.
    let first = marks
        .partition_point(|&row| row <= rows.start)
        .saturating_sub(1);
    let end = marks.partition_point(|&row| row < rows.end);
    first..end
}

fn display_marks(
    count: usize,
    capacity: usize,
    active: Range<usize>,
) -> impl Iterator<Item = usize> {
    let slots = count.min(capacity);
    let visible = active.len().min(slots);
    let free = slots - visible;
    let before = active.start;
    let after = count - active.end;

    // Show visible turns individually and distribute the leftover marks
    // between turns above and below the viewport.
    let above = if before == 0 || free == 0 {
        0
    } else if after == 0 {
        free
    } else {
        let proportional = (free * before + (before + after) / 2) / (before + after);
        if free > 1 {
            proportional.clamp(1, free - 1)
        } else {
            proportional
        }
    };
    let below = free - above;
    (0..above)
        .map(move |i| sample(i, above, before))
        .chain((0..visible).map(move |i| active.start + sample(i, visible, active.len())))
        .chain((0..below).map(move |i| count - 1 - sample(below - 1 - i, below, after)))
}

fn sample(index: usize, slots: usize, count: usize) -> usize {
    index * (count - 1) / (slots - 1).max(1)
}

fn marker(chat: &WeakEntity<Chat>, row: usize, ordinal: usize, active: bool, cx: &App) -> Button {
    let anchor = TooltipAnchor::default().with_placement(Placement::Right);
    let theme = cx.theme();
    let mark_color = if active {
        if theme.mode.is_dark() {
            white()
        } else {
            theme.foreground
        }
    } else {
        theme.muted_foreground.opacity(0.6)
    };
    let hover_color = if active {
        mark_color
    } else {
        theme.muted_foreground
    };
    let preview_chat = chat.clone();
    let click_chat = chat.clone();
    Button::new(ElementId::NamedInteger("chat-turn".into(), row as u64))
        .accessibility_label(format!("К сообщению пользователя {}", ordinal + 1))
        .w_full()
        .h(prefs::scaled(MARK_HEIGHT))
        .flex_none()
        .group("chat-timeline-mark")
        .cursor_pointer()
        .child(
            div()
                .relative()
                .w(prefs::scaled(6.))
                .h(prefs::scaled(2.))
                .bg(mark_color)
                .group_hover("chat-timeline-mark", move |style| style.bg(hover_color))
                .child(
                    // Extend the painted line without changing hover layout.
                    div()
                        .absolute()
                        .left(prefs::scaled(6.))
                        .top_0()
                        .w(prefs::scaled(4.))
                        .h_full()
                        .group_hover("chat-timeline-mark", move |style| style.bg(hover_color)),
                ),
        )
        .tip_anchor(anchor.clone())
        .tip_element_at(anchor, move |_, cx| {
            preview(&preview_chat, row, ordinal, cx)
        })
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            let _ = click_chat.update(cx, |chat, cx| {
                let range = document_range(chat);
                let loaded = loaded_user_row(chat, row, range);
                let can_seek = range.is_some_and(|range| {
                    row < range.total && !(range.start..range.start + range.rows).contains(&row)
                }) && chat.history.turn_cursor().is_some()
                    && chat.api.is_some();
                chat.scroller.update(cx, |scroll, cx| {
                    if let Some(local) = loaded {
                        scroll.jump_to_loaded_row(local, range.map(|_| row), cx);
                    } else if can_seek {
                        scroll.scroll_to_history(ScrollTarget { row, fraction: 0. }, cx);
                    }
                });
            });
        })
}

fn loaded_user_row(chat: &Chat, row: usize, range: Option<HistoryRange>) -> Option<usize> {
    let local = row.checked_sub(range.map_or(0, |range| range.start))?;
    let entry = chat.display_transcript().entries().get(local)?;
    (entry.role == Role::User).then_some(local)
}

fn preview(chat: &WeakEntity<Chat>, row: usize, ordinal: usize, cx: &App) -> Div {
    let content = chat
        .read_with(cx, |chat, _| {
            let row = loaded_user_row(chat, row, document_range(chat))?;
            let entries = chat.display_transcript().entries();
            let prompt = format::peek_block(&entries[row].text, 2, 112);
            let reply = entries[row + 1..]
                .iter()
                .take_while(|entry| entry.role != Role::User)
                .filter(|entry| entry.role == Role::Assistant)
                .find_map(|entry| {
                    let text = format::peek_block(&entry.text, 3, 224);
                    (!text.is_empty()).then_some(text)
                });
            Some((prompt, reply))
        })
        .ok()
        .flatten();
    let (prompt, reply) = content.unwrap_or_default();
    div().max_w(rems(20.)).text_xs().child(
        v_flex()
            .gap_1()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(if prompt.is_empty() {
                        format!("Сообщение пользователя {}", ordinal + 1)
                    } else {
                        prompt
                    }),
            )
            .children(
                reply.map(|reply| div().text_color(cx.theme().muted_foreground).child(reply)),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::{AppTranscriptTurns, TurnRows, display_marks, sample, valid_index, visible_marks};

    #[::core::prelude::v1::test]
    fn turn_index_only_retries_on_stream_recovery() {
        use ::gpui::TestAppContext;
        use gpui_kit::*;
        use proteus_contracts::app_protocol::{AppTranscriptMessage, AppTranscriptPage};

        use super::{Api, Chat};
        use crate::connection::PumpItem;
        use crate::ui::chat::Session;

        let mut app = TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let window = app.add_empty_window();
        let chat = window.update(|window, cx| {
            cx.new(|cx| {
                Chat::base(
                    Some(Api::new("http://127.0.0.1:1", "unused")),
                    WeakEntity::new_invalid(),
                    Session::new("/synthetic/turn-index-retry".into()),
                    std::rc::Rc::new(|_, _, _| None),
                    window,
                    cx,
                )
            })
        });
        let timeline = chat.update(&mut app, |chat, cx| {
            chat.apply_saved_tail(
                AppTranscriptPage {
                    revision: "saved".into(),
                    start: 1,
                    total: 2,
                    base: None,
                    messages: vec![AppTranscriptMessage {
                        message_id: None,
                        role: "assistant".into(),
                        text: "saved reply".into(),
                        timestamp_ms: None,
                        phase: None,
                        images: vec![],
                        tool: None,
                        subagent: None,
                        streaming: false,
                    }],
                },
                cx,
            );
            chat.thread_view.read(cx).timeline.clone()
        });
        let stream = |app: &mut TestAppContext, item| {
            chat.update(app, |chat, cx| {
                // Keep stream events real but don't launch config HTTP.
                let api = chat.api.take();
                chat.apply(item, cx);
                chat.api = api;
            });
        };
        let begin = |app: &mut TestAppContext| {
            // Enter the same attempt state as a viewport sync, without HTTP or timers.
            timeline.update(app, |this, cx| {
                this.begin_index(chat.read(cx)).map(|(_, key)| key)
            })
        };
        let fail = |app: &mut TestAppContext, key| {
            timeline.update(app, |this, cx| {
                this.finish_index(key, Err(anyhow::anyhow!("endpoint unavailable")), cx);
            });
        };
        let disconnect = |app: &mut TestAppContext| {
            stream(app, PumpItem::Disconnected("fixture disconnect".into()));
        };

        let first = begin(&mut app).unwrap();
        fail(&mut app, first);
        stream(&mut app, PumpItem::Connected); // initial connection
        assert!(begin(&mut app).is_none());
        disconnect(&mut app);
        assert!(begin(&mut app).is_none());
        stream(&mut app, PumpItem::Connected);
        let second = begin(&mut app).unwrap();

        disconnect(&mut app);
        stream(&mut app, PumpItem::Connected); // request still in flight
        assert!(begin(&mut app).is_none(), "must not issue a duplicate");
        fail(&mut app, second);
        let third = begin(&mut app).unwrap();
        stream(&mut app, PumpItem::Connected); // duplicate, not a recovery
        fail(&mut app, third);
        for _ in 0..3 {
            assert!(
                begin(&mut app).is_none(),
                "do not retry at rendering cadence"
            );
        }

        disconnect(&mut app);
        stream(&mut app, PumpItem::Connected);
        let fourth = begin(&mut app).unwrap();
        disconnect(&mut app);
        stream(&mut app, PumpItem::Connected);
        timeline.update(&mut app, |this, cx| {
            this.finish_index(
                fourth,
                Ok(AppTranscriptTurns {
                    revision: "saved".into(),
                    total: 2,
                    user_rows: vec![0],
                }),
                cx,
            );
            assert_eq!(this.index.as_ref().unwrap().turns.user_rows, [0]);
            assert_eq!(this.marks().saved, [0]);
        });
        assert!(
            begin(&mut app).is_none(),
            "successful in-flight result needs no retry"
        );
    }

    #[test]
    fn all_visible_turns_light_even_when_the_first_prompt_is_above_the_view() {
        let marks = TurnRows {
            saved: &[2, 7],
            resident: &[11, 17],
        };
        assert_eq!(visible_marks(marks, 6..15), 0..3);
        assert_eq!(visible_marks(marks, 7..11), 1..2);
        assert_eq!(visible_marks(marks, 1..2), 0..0);
        assert_eq!(visible_marks(marks, 20..21), 3..4);
    }

    #[test]
    fn named_index_stays_complete_when_the_resident_turns_change_pages() {
        let index = AppTranscriptTurns {
            revision: "current".into(),
            total: 121,
            user_rows: vec![2, 12, 20, 33, 52, 61, 76, 90, 119],
        };
        assert!(valid_index(&index, "current", 71));
        assert!(!valid_index(&index, "other", 71));
        assert!(!valid_index(&index, "current", 122));
        let marks = TurnRows {
            saved: &index.user_rows,
            resident: &[],
        };
        for (rows, expected) in [(71..83, 5..7), (19..30, 1..3), (91..105, 7..8)] {
            let active = visible_marks(marks, rows);
            assert_eq!(active, expected);
            let displayed: Vec<_> = display_marks(marks.len(), 12, active)
                .map(|turn| marks.at(turn))
                .collect();
            assert_eq!(displayed, index.user_rows);
        }
    }

    #[test]
    fn invalid_indices_cannot_supply_history_jump_targets() {
        for rows in [vec![1, 1], vec![2, 0], vec![4]] {
            let index = AppTranscriptTurns {
                revision: "current".into(),
                total: 4,
                user_rows: rows,
            };
            assert!(!valid_index(&index, "current", 0));
        }
    }
    #[test]
    fn crowded_timeline_keeps_both_ends_and_never_duplicates_a_turn() {
        for marks in 2..=64 {
            for count in marks..=marks + 100 {
                let selected: Vec<_> = (0..marks)
                    .map(|index| sample(index, marks, count))
                    .collect();
                assert_eq!(selected[0], 0);
                assert_eq!(selected[marks - 1], count - 1);
                assert!(selected.windows(2).all(|pair| pair[0] < pair[1]));
            }
        }
    }

    #[test]
    fn crowded_timeline_reserves_one_mark_per_visible_turn() {
        for active in [0..3, 17..20, 83..86, 97..100] {
            let shown: Vec<_> = display_marks(100, 16, active.clone()).collect();
            assert_eq!(shown.len(), 16);
            assert_eq!(shown.first(), Some(&0));
            assert_eq!(shown.last(), Some(&99));
            assert!(shown.windows(2).all(|pair| pair[0] < pair[1]));
            assert_eq!(shown.into_iter().filter(|i| active.contains(i)).count(), 3);
        }
    }
}
