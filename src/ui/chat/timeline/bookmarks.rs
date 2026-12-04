//! Per-session bookmark persistence and position validation.

use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::*;
use proteus_contracts::app_protocol::AppTranscriptCursor;

use crate::sessions::TurnBookmark;
use crate::transcript::{Entry, Role};
use crate::ui::{context::menu_button, format, kit, kit::ButtonLabel as _, prefs, tip::Tip as _};

use super::{Chat, document_range, jump, loaded_user_row};

pub(super) fn next_bookmark_request(chat: &Chat, cx: &mut App) -> u64 {
    let timeline = chat.thread_view.read(cx).timeline.clone();
    timeline.update(cx, |timeline, _| {
        timeline.bookmark_request = timeline.bookmark_request.wrapping_add(1);
        timeline.bookmark_request
    })
}

pub(super) fn bookmark_revision_matches(
    cursor: &AppTranscriptCursor,
    revision: Option<&str>,
    row: usize,
) -> bool {
    revision.is_some_and(|revision| {
        cursor.revision == revision
            || cursor
                .base
                .as_ref()
                .is_some_and(|base| base.revision == revision && row < base.common_prefix)
    })
}

const MISSING_BOOKMARK: &str = "Сообщение из закладки не найдено";

fn message_row(entries: &[Entry], offset: usize, id: uuid::Uuid) -> Option<usize> {
    entries
        .iter()
        .position(|entry| entry.role == Role::User && entry.message_id == Some(id))
        .map(|local| offset + local)
}

fn jump_to_bookmark(chat: &mut Chat, row: usize, bookmark: &TurnBookmark, cx: &mut Context<Chat>) {
    let request = next_bookmark_request(chat, cx);
    let range = document_range(chat);
    let cursor = chat.history.turn_cursor();
    let same_position = cursor
        .is_some_and(|cursor| bookmark_revision_matches(cursor, bookmark.revision.as_deref(), row));
    let entries = chat.display_transcript().entries();
    let offset = range.map_or(0, |range| range.start);
    // The live tail remains resident even when the viewport shows an archive.
    let live = chat.session.transcript.entries();
    let live_start = cursor.map_or(0, |cursor| cursor.before);
    let loaded = row
        .checked_sub(offset)
        .and_then(|local| entries.get(local))
        .or_else(|| {
            row.checked_sub(live_start)
                .and_then(|local| live.get(local))
        });
    if let Some(id) = bookmark.message_id {
        if let Some(target) = message_row(entries, offset, id).or_else(|| {
            chat.history
                .archived()
                .then(|| message_row(live, live_start, id))
                .flatten()
        }) {
            jump(chat, target, cx);
            return;
        }
    } else if loaded.is_some_and(|entry| {
        entry.role == Role::User
            && (same_position
                || cursor.is_none()
                    && bookmark.revision.is_none()
                    && !bookmark.title.is_empty()
                    && format::peek_block(&entry.text, 1, 104) == bookmark.title)
    }) {
        jump(chat, row, cx);
        return;
    }

    let Some(cursor) = cursor.filter(|cursor| {
        loaded.is_none() && row < cursor.before && range.is_some_and(|range| row < range.total)
    }) else {
        chat.show_notice(MISSING_BOOKMARK, cx);
        return;
    };
    if same_position {
        jump(chat, row, cx);
        return;
    }
    let (Some(message), Some(api)) = (bookmark.message_id, chat.api.clone()) else {
        chat.show_notice(MISSING_BOOKMARK, cx);
        return;
    };

    // Off-page positions belong to a revision. Confirm the saved identity
    // before moving the viewport if the server can no longer certify that
    // position from its known prefix.
    let key = chat.session.key.clone();
    let dir = chat.session.dir.clone();
    let revision = cursor.revision.clone();
    let connection = api.connection_id();
    let requested = AppTranscriptCursor {
        revision: revision.clone(),
        before: row + 1,
        base: None,
    };
    let timeline = chat.thread_view.read(cx).timeline.downgrade();
    let visible = chat.scroller.read(cx).timeline_rows();
    cx.spawn(async move |chat, cx| {
        let result = cx
            .background_executor()
            .spawn(async move { api.history_page(&dir, &requested) })
            .await;
        chat.update(cx, |chat, cx| {
            if chat.session.key != key
                || chat
                    .api
                    .as_ref()
                    .is_none_or(|api| api.connection_id() != connection)
                || chat
                    .history
                    .turn_cursor()
                    .is_none_or(|cursor| cursor.revision != revision)
                || chat.scroller.read(cx).timeline_rows() != visible
                || !timeline
                    .read_with(cx, |timeline, _| timeline.bookmark_request == request)
                    .unwrap_or(false)
            {
                return;
            }
            let matched = result.is_ok_and(|page| {
                page.revision == revision
                    && row
                        .checked_sub(page.start)
                        .and_then(|index| page.messages.get(index))
                        .is_some_and(|entry| {
                            entry.role == "user" && entry.message_id == Some(message)
                        })
            });
            if matched {
                jump(chat, row, cx);
            } else {
                chat.show_notice(MISSING_BOOKMARK, cx);
            }
        })
        .ok();
    })
    .detach();
}

pub(super) fn toggle_bookmark(chat: &mut Chat, row: usize, ordinal: usize, cx: &mut Context<Chat>) {
    let key = chat.session.key.clone();
    let removing = prefs::current(cx)
        .sessions
        .bookmarks(&key)
        .is_some_and(|saved| saved.contains_key(&row));
    let bookmark = (!removing).then(|| {
        let entry = loaded_user_row(chat, row, document_range(chat))
            .and_then(|local| chat.display_transcript().entries().get(local));
        TurnBookmark {
            message_id: entry.and_then(|entry| entry.message_id),
            revision: chat
                .history
                .turn_cursor()
                .map(|cursor| cursor.revision.clone()),
            title: entry.map_or_else(
                || format!("Сообщение пользователя {}", ordinal + 1),
                |entry| format::peek_block(&entry.text, 1, 104),
            ),
        }
    });
    prefs::update(cx, |preferences| {
        preferences.sessions.set_bookmark(&key, row, bookmark)
    });
    let timeline = chat.thread_view.read(cx).timeline.clone();
    timeline.update(cx, |_, cx| cx.notify());
}

pub(super) fn bookmark_menu(chat: &WeakEntity<Chat>, cx: &App) -> crate::ui::context::ContextMenu {
    let chat = chat.clone();
    menu_button(
        "chat-turn-bookmarks",
        kit::button("chat-bookmarks")
            .icon(IconName::Bookmark)
            .quiet(cx)
            .xsmall()
            .tip_text("Закладки"),
        false,
        move |menu, _, cx| {
            let Some(chat) = chat.upgrade() else {
                return menu;
            };
            let key = &chat.read(cx).session.key;
            let Some(bookmarks) = prefs::current(cx).sessions.bookmarks(key) else {
                return menu;
            };
            bookmarks.iter().fold(menu, |menu, (&row, bookmark)| {
                let chat = chat.downgrade();
                let bookmark = bookmark.clone();
                let title = if bookmark.title.is_empty() {
                    "Сообщение пользователя".into()
                } else {
                    bookmark.title.clone()
                };
                menu.item(PopupMenuItem::new(title).on_click(move |_, _, cx| {
                    let _ = chat.update(cx, |chat, cx| jump_to_bookmark(chat, row, &bookmark, cx));
                }))
            })
        },
    )
}
