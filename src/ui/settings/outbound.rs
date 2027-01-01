//! A temporary outgoing connection, independent of this project's host switch.
//! Neither the invitation nor any remote text enters the settings draft.
use super::{
    PageId, SettingsView,
    phone::short_id,
    widgets::{card, hashed_id},
};
use crate::ui::{
    format::{clip, clip_block},
    kit::{self, ButtonLabel as _},
    prefs,
};
use gpui_kit::{
    component::{input::TextareaState, *},
    *,
};
use proteus_remote::{
    Chat, Error, MAX_TEXT, Role, State,
    outbound::{Client, Failure, Query, Reply, Ticket},
};
use std::collections::HashMap;

const PAGE: usize = 8;

#[derive(Default)]
pub(super) struct Panel {
    // The task is owned, not detached. Resetting the panel cancels the
    // pending update and drops the only sender to the transport worker.
    pending: Option<Task<()>>,
    client: Option<Client>,
    host: String,
    notice: Option<(&'static str, bool)>,
    chats: Vec<Chat>,
    offset: usize,
    current: Option<Box<State>>,
    drafts: HashMap<String, Entity<TextareaState>>,
    scroll: ScrollHandle,
    can_send: bool,
}

fn problem(error: Failure) -> &'static str {
    match error {
        Failure::Invitation => "Скопируйте код из настроек Proteus на другом ПК.",
        Failure::Link => "Нет связи с другим ПК. Проверьте сеть и удалённый доступ.",
        Failure::Protocol => "Некорректный ответ другого ПК.",
        Failure::Host(Error::Unauthorized | Error::Expired) => {
            "Нет доступа. Создайте новый код на другом ПК."
        }
        Failure::Host(Error::Busy) => "Другой ПК занят. Повторите позже.",
        Failure::Host(Error::Stale | Error::NotFound) => "Чат недоступен. Обновите список чатов.",
        Failure::Host(Error::Unavailable) => "На другом ПК нет связи с ядром Proteus.",
        Failure::Host(Error::TooLarge) => "Превышен размер сообщения или ответа.",
        Failure::Host(_) => "Другой ПК отклонил запрос.",
    }
}

fn target(chat: &Chat) -> String {
    format!(
        "{} · {} · {}",
        clip(&chat.workspace, 40),
        clip(&chat.title, 80),
        clip(&chat.id, 8)
    )
}

impl SettingsView {
    fn paste_invitation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.outbound.pending.is_some() || self.outbound.client.is_some() {
            return;
        }
        let text = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        let Ok(ticket) = Ticket::parse(text) else {
            self.outbound.notice = Some((problem(Failure::Invitation), true));
            cx.notify();
            return;
        };
        let host = ticket.host();
        if self
            .phone_service(cx)
            .and_then(|service| service.status().host)
            .as_ref()
            == Some(&host)
        {
            self.outbound.notice = Some(("Это местный код. Скопируйте код на другом ПК.", true));
            cx.notify();
            return;
        }
        self.outbound.host = short_id(&host);
        self.outbound.notice = Some(("Подключение…", false));
        self.outbound.pending = Some(cx.spawn_in(window, async move |this, cx| {
            let result = ticket.connect().await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.outbound.pending = None;
                match result {
                    Ok(client) => {
                        this.outbound.client = Some(client);
                        this.request_remote(Query::List, window, cx);
                    }
                    Err(error) => {
                        this.outbound.host.clear();
                        this.outbound.notice = Some((problem(error), true));
                        cx.notify();
                    }
                }
            });
        }));
        cx.notify();
    }

    fn request_remote(&mut self, query: Query, window: &mut Window, cx: &mut Context<Self>) {
        let panel = &mut self.outbound;
        let Some(client) = &panel.client else {
            return;
        };
        if panel.pending.is_some() {
            return;
        }
        let sending = matches!(query, Query::Send { .. });
        if !sending {
            panel.can_send = false;
        }
        panel.notice = Some((
            match &query {
                Query::List => "Загрузка чатов…",
                Query::Read(_) => "Загрузка сообщений…",
                Query::Send { .. } => "Отправка…",
            },
            false,
        ));
        let work = client.query(query);
        panel.pending = Some(cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let panel = &mut this.outbound;
                panel.pending = None;
                panel.notice = None;
                match result {
                    Ok(Reply::Chats(chats)) => {
                        panel.chats = chats;
                        panel.offset = 0;
                        panel.current = None;
                    }
                    Ok(Reply::Snapshot(state)) => {
                        panel.drafts.entry(state.chat.clone()).or_insert_with(|| {
                            cx.new(|cx| {
                                TextareaState::new(window, cx)
                                    .auto_grow(2, 6)
                                    .placeholder("Сообщение в этот чат")
                            })
                        });
                        panel.current = Some(state);
                        panel.can_send = true;
                        panel.scroll.scroll_to_bottom();
                        if let Some(page) = this.scrolls.get(&PageId::Phone) {
                            page.set_offset(Default::default());
                        }
                    }
                    Ok(Reply::Sent) => {
                        if let Some(state) = &panel.current {
                            panel.drafts[&state.chat]
                                .update(cx, |draft, cx| draft.set_value("", window, cx));
                        }
                        panel.notice =
                            Some(("Отправлено. Обновите чат, чтобы увидеть ответ.", false));
                    }
                    Err(Failure::Host(Error::Unauthorized | Error::Expired)) => {
                        *panel = Panel::default();
                        panel.notice = Some((problem(Failure::Host(Error::Unauthorized)), true));
                    }
                    Err(Failure::Link | Failure::Protocol | Failure::Host(Error::Unavailable))
                        if sending =>
                    {
                        panel.can_send = false;
                        panel.notice = Some((
                            "Доставка не подтверждена. Обновите чат перед повторной отправкой.",
                            true,
                        ));
                    }
                    Err(error) => {
                        if matches!(error, Failure::Host(Error::NotFound | Error::Stale)) {
                            panel.can_send = false;
                        }
                        panel.notice = Some((problem(error), true));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn send_remote(&mut self, chat: &str, window: &mut Window, cx: &mut Context<Self>) {
        let panel = &mut self.outbound;
        if !panel.can_send
            || panel.pending.is_some()
            || !panel.current.as_ref().is_some_and(|s| s.chat == chat)
        {
            return;
        }
        let draft = panel.drafts[chat].read(cx);
        if draft.text().len() > MAX_TEXT {
            panel.notice = Some(("Сообщение слишком длинное (до 32 000 байт).", true));
            cx.notify();
            return;
        }
        let text = draft.value().to_string();
        if text.trim().is_empty() {
            panel.notice = Some(("Введите сообщение.", true));
            cx.notify();
            return;
        }
        self.request_remote(
            Query::Send {
                chat: chat.to_owned(),
                text,
            },
            window,
            cx,
        );
    }

    pub(super) fn outbound_panel(&self, cx: &Context<Self>) -> AnyElement {
        let panel = &self.outbound;
        let busy = panel.pending.is_some();
        let muted = cx.theme().muted_foreground;
        let mut heading = h_flex()
            .items_center()
            .flex_wrap()
            .gap_2()
            .child(div().font_semibold().child("Чаты другого ПК"));
        if panel.client.is_some() {
            heading = heading.child(
                kit::button("pc-refresh")
                    .small()
                    .faded_label("Обновить")
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        let query = this
                            .outbound
                            .current
                            .as_ref()
                            .map_or(Query::List, |s| Query::Read(s.chat.clone()));
                        this.request_remote(query, window, cx);
                    })),
            );
        }
        let mut body = v_flex().w_full().min_w_0().gap_2().p_4();
        if panel.host.is_empty() {
            heading = heading.child(
                div().ml_auto().child(
                    kit::button("pc-paste")
                        .small()
                        .faded_label("Вставить код и подключиться")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.paste_invitation(window, cx)),
                        ),
                ),
            );
            body = body.child(heading).child(div().text_sm().text_color(muted).child(
                "На другом ПК включите доступ в этом разделе и скопируйте одноразовый код. Здесь включать доступ не нужно. Подключение действует до закрытия настроек."));
        } else {
            heading = heading.child(
                div().ml_auto().child(
                    kit::button("pc-disconnect")
                        .small()
                        .faded_label("Отключиться")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.outbound = Panel::default();
                            cx.notify();
                        })),
                ),
            );
            body = body
                .child(heading)
                .child(div().text_xs().text_color(muted).child(format!(
                    "Код компьютера: {} · Обновление вручную",
                    panel.host
                )));
        }
        if let Some((message, error)) = panel.notice {
            body = body.child(
                div()
                    .text_sm()
                    .text_color(if error {
                        crate::ui::theme::danger_text(cx.theme())
                    } else {
                        muted
                    })
                    .child(message),
            );
        }
        let mut rows = vec![body.into_any_element()];
        if let Some(state) = &panel.current {
            rows.push(self.remote_chat(state, cx));
        } else if panel.client.is_some() {
            self.remote_catalog(&mut rows, cx);
        }
        card(rows, cx)
    }

    fn remote_catalog(&self, rows: &mut Vec<AnyElement>, cx: &Context<Self>) {
        let panel = &self.outbound;
        let busy = panel.pending.is_some();
        if panel.chats.is_empty() && panel.notice.is_none() {
            rows.push(
                div()
                    .p_4()
                    .text_sm()
                    .child("На другом ПК пока нет чатов.")
                    .into_any_element(),
            );
        }
        for chat in panel.chats.iter().skip(panel.offset).take(PAGE) {
            let id = chat.id.clone();
            let mut label = target(chat);
            if chat.archived {
                label.push_str(" · Архив");
            }
            if chat.running {
                label.push_str(" · Выполняется");
            }
            rows.push(
                h_flex()
                    .px_4()
                    .py_2()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().text_sm().child(label))
                    .child(
                        kit::button(hashed_id("pc-open", &id))
                            .small()
                            .faded_label("Открыть")
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.request_remote(Query::Read(id.clone()), window, cx)
                            })),
                    )
                    .into_any_element(),
            );
        }
        let count = panel.chats.len();
        if count > PAGE {
            let next = panel.offset + PAGE;
            rows.push(
                h_flex()
                    .px_4()
                    .py_2()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child(
                        kit::button("pc-prev")
                            .small()
                            .faded_label("Назад")
                            .disabled(busy || panel.offset == 0)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.outbound.offset = this.outbound.offset.saturating_sub(PAGE);
                                cx.notify();
                            })),
                    )
                    .child(format!(
                        "{}–{} из {count}",
                        panel.offset + 1,
                        next.min(count)
                    ))
                    .child(
                        kit::button("pc-next")
                            .small()
                            .faded_label("Далее")
                            .disabled(busy || next >= count)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.outbound.offset = next;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
    }

    fn remote_chat(&self, state: &State, cx: &Context<Self>) -> AnyElement {
        let panel = &self.outbound;
        let busy = panel.pending.is_some();
        let muted = cx.theme().muted_foreground;
        let id = state.chat.clone();
        let title = panel
            .chats
            .iter()
            .find(|chat| chat.id == id)
            .map(target)
            .unwrap_or_else(|| clip(&state.title, 80));
        let mut messages = v_flex().w_full().min_w_0().gap_2().text_sm();
        if state.truncated || state.older.is_some() {
            messages = messages.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("Показаны последние сообщения"),
            );
        }
        if state.messages.is_empty() {
            messages = messages.child("Сообщений пока нет");
        }
        for message in &state.messages {
            let role = match message.role {
                Role::User => "Пользователь",
                Role::Assistant => "Ассистент",
                Role::Reasoning => "Рассуждение",
                Role::Tool => "Инструмент",
                Role::System => "Система",
            };
            let text = clip_block(&message.text, 200, MAX_TEXT);
            messages = messages.child(
                v_flex()
                    .flex_none()
                    .min_w_0()
                    .child(div().text_xs().text_color(muted).child(role))
                    .child(text),
            );
        }
        let mut body = v_flex()
            .w_full()
            .min_w_0()
            .p_4()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        kit::button("pc-back")
                            .small()
                            .faded_label("К чатам")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(state) = this.outbound.current.take()
                                    && this.outbound.drafts[&state.chat].read(cx).text().len() == 0
                                {
                                    this.outbound.drafts.remove(&state.chat);
                                }
                                this.outbound.notice = None;
                                this.outbound.can_send = false;
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1().min_w_0().font_semibold().child(title)),
            )
            .child(
                div()
                    .id("pc-messages")
                    .track_scroll(&panel.scroll)
                    .overflow_y_scroll()
                    .max_h(prefs::scaled(300.))
                    .w_full()
                    .child(messages),
            );
        if !state.requests.is_empty() {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("Чат ждёт подтверждения или ответа на другом ПК."),
            );
        }
        body.child(Self::text_keys(
            kit::textarea(&panel.drafts[&id], cx)
                .small()
                .w_full()
                .readonly(busy),
        ))
        .child(
            h_flex().child(
                kit::button("pc-send")
                    .small()
                    .faded_label("Отправить в этот чат")
                    .disabled(busy || !panel.can_send)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.send_remote(&id, window, cx)),
                    ),
            ),
        )
        .into_any_element()
    }
}
