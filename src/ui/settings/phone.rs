//! Remote access is a lease on the current core, never a profile draft.
//! A saved grant can reconnect without issuing a fresh invitation.
use super::{
    PageId, SettingsView,
    widgets::{Tone, card, chip, hashed_id},
};
use crate::ui::{
    kit::{self, ButtonLabel as _},
    prefs,
    workspace::PhoneChange,
};
use gpui_kit::{component::*, *};
use proteus_remote::{Device, Invitation, Phase, Route, Service};
use std::{rc::Rc, sync::Arc, time::Duration};

fn short_id(id: &str) -> String {
    if id.len() == 64 && id.is_ascii() {
        format!("{}…{}", &id[..12], &id[52..])
    } else {
        id.to_owned()
    }
}

fn qr(invite: Arc<Invitation>) -> impl IntoElement {
    // Four blank cells on all sides. Paint at integer physical pixel boundaries
    // so scaling and fractional window positions do not blur adjacent modules.
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let scale = window.scale_factor();
            let width = invite.qr_width;
            let size_px = f32::from(bounds.size.width) * scale;
            let pitch = (size_px / (width + 8) as f32).floor().max(1.);
            let gap = ((size_px - pitch * width as f32) / 2.).floor();
            let x = (f32::from(bounds.origin.x) * scale).round() + gap;
            let y = (f32::from(bounds.origin.y) * scale).round() + gap;
            window.paint_quad(fill(bounds, rgb(0xffffff)));
            for (row, cells) in invite.dark.chunks_exact(width).enumerate() {
                let mut at = 0;
                while at < width {
                    if !cells[at] {
                        at += 1;
                        continue;
                    }
                    let left = at;
                    while at < width && cells[at] {
                        at += 1;
                    }
                    let origin = point(
                        px((x + pitch * left as f32) / scale),
                        px((y + pitch * row as f32) / scale),
                    );
                    window.paint_quad(fill(
                        Bounds::new(
                            origin,
                            size(px(pitch * (at - left) as f32 / scale), px(pitch / scale)),
                        ),
                        rgb(0x000000),
                    ));
                }
            }
        },
    )
    .size(prefs::scaled(248.))
    .flex_none()
}

impl SettingsView {
    fn phone_service(&self, cx: &App) -> Option<Rc<Service>> {
        self.workspace
            .read_with(cx, |workspace, _| workspace.windows.phone())
            .ok()
            .flatten()
    }

    fn phone_state(&self, cx: &App) -> (bool, Option<&'static str>) {
        self.workspace
            .read_with(cx, |workspace, _| workspace.windows.phone_state())
            .unwrap_or_default()
    }

    fn change_phone(&mut self, change: PhoneChange, cx: &mut Context<Self>) {
        let _ = self
            .workspace
            .read_with(cx, |workspace, _| workspace.windows.clone())
            .map(|windows| windows.change_phone(change, cx));
        self.feedback = None;
        cx.notify();
    }

    pub(super) fn poll_phone(&self, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let mut previous = None;
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if !this
                    .update(cx, |view, cx| {
                        if view.page != PageId::Phone {
                            return false;
                        }
                        let current = view.phone_service(cx).map(|service| {
                            let state = service.status();
                            (
                                state.phase,
                                state.devices,
                                state.invitation.map(|invite| invite.remaining().as_secs()),
                            )
                        });
                        let current = Some((current, view.phone_state(cx)));
                        if current != previous {
                            previous = current;
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
    }

    fn enable_phone(&mut self, cx: &mut Context<Self>) {
        let result = self
            .workspace
            .update(cx, |workspace, cx| {
                let api = workspace.api().ok_or("Сначала откройте чат Proteus.")?;
                workspace
                    .windows
                    .enable_phone(api, workspace.workspace_path.clone(), cx)
            })
            .unwrap_or(Err("Окно закрыто."));
        if let Err(message) = result {
            self.show_feedback(message, true, cx);
        } else {
            self.feedback = None;
        }
        cx.notify();
    }

    pub(super) fn phone_page(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let muted = cx.theme().muted_foreground;
        let status = self.phone_service(cx).map(|service| service.status());
        let (busy, problem) = self.phone_state(cx);
        let phase = status
            .as_ref()
            .map(|status| status.phase)
            .or(busy.then_some(Phase::Starting));
        let (label, tone) = match phase {
            None | Some(Phase::Stopped) => ("Выключено", Tone::Muted),
            Some(Phase::Starting) => ("Запуск…", Tone::Accent),
            Some(Phase::Online) => ("Включено", Tone::Success),
            Some(Phase::Reconnecting) => ("Ждём сеть…", Tone::Warning),
            Some(Phase::Failed) => ("Ошибка запуска", Tone::Danger),
        };
        let action = if status.is_some() {
            kit::button("phone-disable")
                .faded_label("Отключить доступ")
                .small()
                .disabled(busy)
                .on_click(cx.listener(|this, _, _, cx| this.change_phone(PhoneChange::Disable, cx)))
        } else {
            kit::button("phone-enable")
                .faded_label("Включить доступ")
                .disabled(busy)
                .small()
                .on_click(cx.listener(|this, _, _, cx| this.enable_phone(cx)))
        };
        let heading = h_flex()
            .items_center()
            .flex_wrap()
            .gap_2()
            .child(div().font_semibold().child("Удалённый доступ"))
            .child(chip(label, tone, cx))
            .child(div().ml_auto().child(action));
        let lead = v_flex().w_full().p_4().gap_2().child(heading)
            .child(div().text_sm().text_color(muted).child("На телефоне можно читать чаты Proteus, отправлять задачи, останавливать ответы и подтверждать действия."))
            .child(div().text_xs().text_color(muted).child("Пока вы в отъезде, оставьте компьютер включённым и Proteus открытым. По умолчанию телефон привязан до перезапуска. Отключение доступа удаляет все привязки."));
        let mut page = vec![card([lead.into_any_element()], cx)];
        if let Some(problem) = problem {
            page.push(
                div()
                    .text_sm()
                    .text_color(crate::ui::theme::danger_text(cx.theme()))
                    .child(problem)
                    .into_any_element(),
            );
        }
        if let Some(status) = status {
            if status.phase == Phase::Online {
                if let Some(invite) = status.invitation {
                    let secs = invite.remaining().as_secs().max(1);
                    let details = v_flex().flex_1().min_w_0().flex_basis(prefs::scaled(208.)).gap_3()
                        .child(div().font_semibold().child("Подключить Android"))
                        .child(div().text_sm().child("Откройте Proteus на телефоне, отсканируйте QR-код и сверьте код компьютера."))
                        .child(div().text_sm().font_semibold().child(short_id(status.host.as_deref().unwrap_or_default())))
                        .child(div().text_xs().text_color(muted).child(format!("Одноразовый код · осталось {}:{:02}",secs/60,secs%60)))
                        .child(h_flex().flex_wrap().gap_2()
                            .child(kit::button("phone-copy").faded_label("Скопировать код").small()
                                .on_click(cx.listener(|this,_,_,cx| {
                                    if let Some(ticket) = this.phone_service(cx).and_then(|s|s.status().invitation) {
                                        cx.write_to_clipboard(ClipboardItem::new_string(ticket.link.clone()));
                                        this.show_feedback("Код скопирован. Не пересылайте его другим людям.",false,cx);
                                        cx.notify();
                                    }
                                })))
                            .child(kit::button("phone-hide").faded_label("Отменить").small()
                                .on_click(cx.listener(|this,_,_,cx| {
                                    if let Some(service) = this.phone_service(cx) { service.cancel_invitation(); }
                                    this.feedback = None;
                                    cx.notify();
                                }))));
                    page.push(card(
                        [h_flex()
                            .w_full()
                            .p_4()
                            .flex_wrap()
                            .items_center()
                            .gap_5()
                            .child(qr(invite))
                            .child(details)
                            .into_any_element()],
                        cx,
                    ));
                } else {
                    page.push(h_flex().child(kit::button("phone-issue").faded_label("Подключить устройство").small()
                        .on_click(cx.listener(|this,_,_,cx| {
                            if let Some(service) = this.phone_service(cx) && service.issue_invitation().is_err() {
                                this.show_feedback("Не удалось создать код. Проверьте сеть и число устройств.",true,cx);
                            }
                            cx.notify();
                        }))).into_any_element());
                }
            }
            if !status.devices.is_empty() {
                let can_remember = status.can_remember;
                page.push(
                    v_flex()
                        .gap_2()
                        .child(div().font_semibold().child("Устройства"))
                        .child(card(
                            status
                                .devices
                                .into_iter()
                                .map(|device| self.phone_device(device, busy, can_remember,cx)),
                            cx,
                        ))
                        .child(div().text_xs().text_color(muted).child(if can_remember {
                            "Запомненные телефоны получают доступ при запуске Proteus с теми же проектом и профилем. Ключ компьютера и список устройств хранятся в личной папке на этом ПК."
                        } else {
                            "Для этого подключения доступны только временные привязки."
                        }))
                        .into_any_element(),
                );
            }
        }
        if let Some(feedback) = &self.feedback {
            page.push(
                div()
                    .text_sm()
                    .text_color(if feedback.error {
                        crate::ui::theme::danger_text(cx.theme())
                    } else {
                        muted
                    })
                    .child(feedback.text.clone())
                    .into_any_element(),
            );
        }
        page.push(div().text_xs().text_color(muted).child("Соединение шифруется между устройствами. Proteus ищет прямой маршрут через iroh. Если он недоступен, трафик идёт через ретранслятор n0. Сервису доступны сетевые адреса.").into_any_element());
        page
    }

    fn phone_device(
        &self,
        device: Device,
        busy: bool,
        can_remember: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (label, tone) = match device.route {
            Route::Direct => ("Напрямую", Tone::Success),
            Route::Relay => ("Через ретранслятор", Tone::Accent),
            Route::Offline => ("Не в сети", Tone::Muted),
        };
        let id = device.id;
        let remember_id = id.clone();
        h_flex()
            .px_4()
            .py_3()
            .gap_3()
            .flex_wrap()
            .w_full()
            .items_center()
            .child(
                v_flex()
                    .gap_1()
                    .flex_1()
                    .min_w_0()
                    .child(div().font_semibold().child(device.name))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(short_id(&id)),
                    ),
            )
            .child(chip(label, tone, cx))
            .children(can_remember.then(|| {
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().text_sm().child("Запомнить телефон"))
                    .child(
                        kit::Switch::new(hashed_id("phone-remember", &remember_id))
                            .disabled(busy)
                            .checked(device.remembered)
                            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                this.change_phone(
                                    PhoneChange::Remember(remember_id.clone(), *checked),
                                    cx,
                                );
                            })),
                    )
            }))
            .child(
                kit::button(hashed_id("phone-revoke", &id))
                    .disabled(busy)
                    .faded_label("Отозвать")
                    .small()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.change_phone(PhoneChange::Revoke(id.clone()), cx);
                    })),
            )
            .into_any_element()
    }
}
