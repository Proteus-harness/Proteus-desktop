//! Per-session bookmark persistence and position validation.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::*;
use proteus_contracts::app_protocol::AppTranscriptCursor;
use proteus_tabs::ChatKey;

use crate::sessions::TurnBookmark;
use crate::transcript::{Entry, Role};
use crate::ui::{format, prefs};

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
    let dir = chat.session.dir().to_path_buf();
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
        // Only this row's identity is needed. Older servers may still return a page.
        let matched = cx
            .background_executor()
            .spawn(async move {
                let page = api.history_page_with_limit(&dir, &requested, 1);
                page.is_ok_and(|page| {
                    page.revision == requested.revision
                        && row
                            .checked_sub(page.start)
                            .and_then(|index| page.messages.get(index))
                            .is_some_and(|entry| {
                                entry.role == "user" && entry.message_id == Some(message)
                            })
                })
            })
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

fn has_bookmark(key: &ChatKey, row: usize, cx: &App) -> bool {
    prefs::current(cx)
        .sessions
        .bookmarks(key)
        .is_some_and(|saved| saved.contains_key(&row))
}

fn bookmark_revision(chat: &Chat) -> Option<&str> {
    chat.history
        .turn_cursor()
        .map(|cursor| cursor.revision.as_str())
}

struct BookmarkIntent {
    key: ChatKey,
    revision: Option<String>,
    row: usize,
    ordinal: usize,
    add: bool,
}

impl BookmarkIntent {
    fn new(chat: &Chat, row: usize, ordinal: usize, cx: &App) -> Self {
        let key = chat.session.key.clone();
        let add = !has_bookmark(&key, row, cx);
        Self {
            key,
            revision: bookmark_revision(chat).map(str::to_owned),
            row,
            ordinal,
            add,
        }
    }
}

pub(super) fn bookmark_button(
    chat: &WeakEntity<Chat>,
    row: usize,
    ordinal: usize,
    preview: Option<&super::preview::Preview>,
    cx: &App,
) -> Option<AnyElement> {
    use crate::ui::kit::{self, ButtonLabel as _, Hint as _};
    use gpui_kit::component::*;
    let intent = BookmarkIntent::new(chat.upgrade()?.read(cx), row, ordinal, cx);
    let target = chat.clone();
    let preview = preview.cloned();
    Some(
        kit::button(ElementId::NamedInteger("turn-bookmark".into(), row as u64))
            .quiet(cx)
            .small()
            .icon(if intent.add {
                gpui_kit::assets::IconName::Bookmark
            } else {
                gpui_kit::assets::IconName::BookmarkCheck
            })
            .hint(
                if intent.add {
                    "Добавить закладку"
                } else {
                    "Убрать закладку"
                },
                cx,
            )
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                let _ = target.update(cx, |chat, cx| {
                    intent.apply(chat, preview.as_ref(), cx);
                });
            })
            .into_any_element(),
    )
}

pub(super) fn marker_bookmark_item(
    chat: &WeakEntity<Chat>,
    row: usize,
    ordinal: usize,
    cx: &App,
) -> Option<PopupMenuItem> {
    let intent = BookmarkIntent::new(chat.upgrade()?.read(cx), row, ordinal, cx);
    let (label, icon) = if intent.add {
        ("Добавить закладку", IconName::BookmarkPlus)
    } else {
        ("Убрать закладку", IconName::BookmarkMinus)
    };
    let chat = chat.clone();
    Some(
        PopupMenuItem::new(label)
            .icon(Icon::new(icon))
            .on_click(move |_, _, cx| {
                let _ = chat.update(cx, |chat, cx| {
                    intent.apply(chat, None, cx);
                });
            }),
    )
}

impl BookmarkIntent {
    fn apply(
        &self,
        chat: &mut Chat,
        preview: Option<&super::preview::Preview>,
        cx: &mut Context<Chat>,
    ) {
        // A retained control describes an action on one history position,
        // not a toggle on later preferences or on a different revision.
        let Self {
            key,
            revision,
            row,
            ordinal,
            add,
        } = self;
        if &chat.session.key != key
            || bookmark_revision(chat) != revision.as_deref()
            || has_bookmark(key, *row, cx) == *add
        {
            return;
        }
        let bookmark = add.then(|| {
            let entry = loaded_user_row(
                chat.display_transcript().entries(),
                *row,
                document_range(chat),
            )
            .map(|(_, entry)| entry);
            TurnBookmark {
                message_id: entry
                    .and_then(|entry| entry.message_id)
                    .or_else(|| preview.and_then(|p| p.id)),
                revision: revision.clone(),
                title: entry.map_or_else(
                    || {
                        preview.filter(|p| !p.prompt.is_empty()).map_or_else(
                            || format!("Сообщение пользователя {}", ordinal + 1),
                            |p| format::peek_block(&p.prompt, 1, 104),
                        )
                    },
                    |entry| format::peek_block(&entry.text, 1, 104),
                ),
            }
        });
        prefs::update(cx, |preferences| {
            preferences.sessions.set_bookmark(key, *row, bookmark)
        });
        let timeline = chat.thread_view.read(cx).timeline.clone();
        timeline.update(cx, |_, cx| cx.notify());
    }
}

pub(super) fn bookmark_menu(
    menu: PopupMenu,
    chat: &WeakEntity<Chat>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(owner) = chat.upgrade() else {
        return menu;
    };
    let key = owner.read(cx).session.key.clone();
    if prefs::current(cx)
        .sessions
        .bookmarks(&key)
        .is_none_or(|saved| saved.is_empty())
    {
        return menu;
    }
    let chat = chat.clone();
    menu.submenu(
        "Закладки чата",
        window,
        cx,
        move |menu, _, cx| {
            let Some(bookmarks) = prefs::current(cx).sessions.bookmarks(&key) else {
                return menu;
            };
            bookmarks.iter().fold(menu, |menu, (&row, bookmark)| {
                let chat = chat.clone();
                let key = key.clone();
                let bookmark = bookmark.clone();
                let title = if bookmark.title.is_empty() {
                    "Сообщение пользователя".into()
                } else {
                    bookmark.title.clone()
                };
                menu.item(PopupMenuItem::new(title).on_click(move |_, _, cx| {
                    let _ = chat.update(cx, |chat, cx| {
                        if chat.session.key == key {
                            jump_to_bookmark(chat, row, &bookmark, cx);
                        }
                    });
                }))
            })
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::gpui::TestAppContext;

    #[::core::prelude::v1::test]
    fn retained_add_and_remove_items_keep_their_labelled_intent() {
        let mut app = TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        let window = app.add_empty_window();
        window.update(|window, cx| {
            let chat = cx.new(|cx| {
                Chat::base(
                    None,
                    WeakEntity::new_invalid(),
                    crate::ui::chat::Session::new("/synthetic/bookmarks".into()),
                    std::rc::Rc::new(|_, _, _| None),
                    window,
                    cx,
                )
            });
            let key = chat.read(cx).session.key.clone();
            let item = |cx: &App| {
                let PopupMenuItem::Item {
                    label,
                    handler: Some(click),
                    ..
                } = marker_bookmark_item(&chat.downgrade(), 0, 0, cx).unwrap()
                else {
                    panic!("expected a clickable bookmark action");
                };
                (label, click)
            };
            for (label, expected) in [("Добавить закладку", true), ("Убрать закладку", false)]
            {
                let (first_label, first) = item(cx);
                let (second_label, second) = item(cx);
                assert_eq!(first_label.as_ref(), label);
                assert_eq!(second_label.as_ref(), label);
                first(&ClickEvent::default(), window, cx);
                second(&ClickEvent::default(), window, cx);
                assert_eq!(has_bookmark(&key, 0, cx), expected);
            }
        });
    }

    #[::core::prelude::v1::test]
    fn retained_marker_items_do_not_change_bookmarks_after_history_replacement() {
        use proteus_contracts::app_protocol::AppTranscriptMessage;

        let mut app = TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        let window = app.add_empty_window();
        window.update(|window, cx| {
            let chat = cx.new(|cx| {
                Chat::base(
                    None,
                    WeakEntity::new_invalid(),
                    crate::ui::chat::Session::new("/synthetic/bookmark-revisions".into()),
                    std::rc::Rc::new(|_, _, _| None),
                    window,
                    cx,
                )
            });
            let set_history = |revision: &str, id: u128, cx: &mut App| {
                chat.update(cx, |chat, _| {
                    chat.history.apply(
                        &mut chat.session.transcript,
                        vec![AppTranscriptMessage {
                            message_id: Some(uuid::Uuid::from_u128(id)),
                            role: "user".into(),
                            text: format!("Turn {id}"),
                            timestamp_ms: None,
                            phase: None,
                            images: vec![],
                            subagent: None,
                            tool: None,
                            turn_metrics: None,
                            streaming: false,
                        }],
                        Some(AppTranscriptCursor {
                            revision: revision.into(),
                            before: 1,
                            base: None,
                        }),
                    );
                });
            };
            let key = chat.read(cx).session.key.clone();
            let item = |cx: &App| {
                let PopupMenuItem::Item {
                    handler: Some(click),
                    ..
                } = marker_bookmark_item(&chat.downgrade(), 1, 0, cx).unwrap()
                else {
                    panic!("expected a clickable bookmark action");
                };
                click
            };

            set_history("first", 1, cx);
            let stale_add = item(cx);
            set_history("replacement", 2, cx);
            stale_add(&ClickEvent::default(), window, cx);
            assert!(!has_bookmark(&key, 1, cx));

            item(cx)(&ClickEvent::default(), window, cx);
            let stale_remove = item(cx);
            set_history("next", 3, cx);
            stale_remove(&ClickEvent::default(), window, cx);
            let saved = &prefs::current(cx).sessions.bookmarks(&key).unwrap()[&1];
            assert_eq!(saved.message_id, Some(uuid::Uuid::from_u128(2)));
            assert_eq!(saved.revision.as_deref(), Some("replacement"));

            item(cx)(&ClickEvent::default(), window, cx);
            assert!(!has_bookmark(&key, 1, cx));
        });
    }
}
