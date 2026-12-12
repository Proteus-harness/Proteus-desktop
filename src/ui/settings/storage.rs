//! This action owns only the next-launch preference. It never submits the
//! profile draft, replaces an editor, or notifies the workspace of a reload.
use gpui_kit::component::*;
use gpui_kit::*;
use proteus_contracts::app_protocol::config_builder::ConfigBuilderSnapshot;
use proteus_contracts::app_protocol::http::{SetStorageLaunchRequest, StorageLaunchSnapshot};
use proteus_contracts::domain::ConfigValueSchema;

use super::slots::storage_title;
use super::widgets::{Tone, card, chip, note, row, section};
use super::{SettingsView, context};
use crate::settings::catalog::{PageId, SESSION_STORAGE_SLOT, module_info, selected_module};
use crate::ui::kit::{self, ButtonLabel as _};

pub(super) const SPOT: &str = "storage-new-conversations";

pub(super) fn supported(snapshot: &ConfigBuilderSnapshot, id: &str) -> bool {
    module_info(snapshot, SESSION_STORAGE_SLOT, id)
        .and_then(|info| info.schema)
        .is_some_and(|schema| {
            schema.fields.iter().any(|field| {
                field.key == "new_conversations"
                    && matches!(field.value, ConfigValueSchema::Boolean {})
                    && field.default.as_ref().and_then(|v| v.as_bool()) == Some(false)
            })
        })
}

#[derive(Default)]
pub(super) struct State {
    snapshot: Option<StorageLaunchSnapshot>,
    pending: Option<Operation>,
    warning: Option<&'static str>,
    kept_current: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Operation {
    Read,
    Save,
}

impl State {
    pub(super) fn saving(&self) -> bool {
        self.pending == Some(Operation::Save)
    }

    fn begin(&mut self, request: Option<&SetStorageLaunchRequest>) -> bool {
        if self.pending.is_some() {
            return false;
        }
        // A refresh may already have replaced the snapshot used to render
        // this button. Never reinterpret the old click as an inverse action.
        if let Some(request) = request
            && self
                .snapshot
                .as_ref()
                .is_none_or(|s| s.revision != request.expected_revision)
        {
            return false;
        }
        self.pending = Some(if request.is_some() {
            Operation::Save
        } else {
            Operation::Read
        });
        self.warning = None;
        self.kept_current = false;
        true
    }

    fn fetch(profile: context::Profile, request: Option<SetStorageLaunchRequest>) -> Self {
        let context::Profile { api, dir } = profile;
        let mut result = Self::default();
        if let Some(request) = request {
            match api.save_storage_launch(&dir, &request) {
                Ok(Some(saved)) => {
                    result.kept_current =
                        saved.current_new_conversations == saved.next_new_conversations;
                    result.snapshot = Some(saved);
                    return result;
                }
                // The previous reply can be stale or lost after the durable
                // write. Fetch once, never blindly retry a POST.
                Ok(None) => {
                    result.warning =
                        Some("Выбор изменился в другом окне. Проверьте сохранённый формат.")
                }
                Err(_) => {
                    result.warning = Some(
                        "Не удалось подтвердить сохранение. Проверьте формат следующего запуска.",
                    )
                }
            }
        }
        match api.storage_launch(&dir) {
            Ok(latest) => result.snapshot = Some(latest),
            Err(_) => {
                result.warning = Some(if result.warning.is_some() {
                    "Результат сохранения неизвестен. Нажмите «Проверить» перед новой попыткой."
                } else {
                    "Не удалось проверить формат новых чатов. Проверьте подключение к агенту и файл профиля."
                })
            }
        }
        result
    }
}

fn choice(snapshot: &StorageLaunchSnapshot) -> (String, SetStorageLaunchRequest) {
    let current = snapshot.current_new_conversations;
    let pending = current != snapshot.next_new_conversations;
    let (label, desired) = if snapshot.stale {
        ("Убрать прежний выбор".to_owned(), current)
    } else if pending {
        ("Отменить изменение".to_owned(), current)
    } else {
        (
            format!("Выбрать {}", format_title(!current, &snapshot.module_id)),
            !current,
        )
    };
    (
        label,
        SetStorageLaunchRequest {
            expected_revision: snapshot.revision.clone(),
            new_conversations: desired,
        },
    )
}

fn format_title(enabled: bool, id: &str) -> &str {
    if enabled {
        "Conversation"
    } else {
        storage_title(id)
    }
}

impl SettingsView {
    pub(super) fn refresh_storage(&mut self, cx: &mut Context<Self>) {
        self.storage_request(None, cx);
    }

    fn storage_request(
        &mut self,
        request: Option<SetStorageLaunchRequest>,
        cx: &mut Context<Self>,
    ) {
        if !matches!(&self.page, PageId::Slot(slot) if slot == SESSION_STORAGE_SLOT) {
            return;
        }
        let Some(profile) = self.context.profile.clone() else {
            return;
        };
        let Some(snapshot) = self.snapshot() else {
            return;
        };
        let Some(id) = selected_module(snapshot, &self.draft, SESSION_STORAGE_SLOT)
            .filter(|id| supported(snapshot, id))
        else {
            return;
        };
        if request.is_some()
            && (!snapshot.writable
                || self
                    .storage
                    .snapshot
                    .as_ref()
                    .is_none_or(|s| s.module_id != id))
        {
            return;
        }
        if !self.storage.begin(request.as_ref()) {
            return;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { State::fetch(profile, request) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.storage = result;
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn storage_format(&self, id: &str, cx: &Context<Self>) -> AnyElement {
        let state = &self.storage;
        let busy = state.pending.is_some();
        let refresh = kit::button("storage-refresh")
            .faded_label("Проверить")
            .quiet(cx)
            .xsmall()
            .disabled(busy)
            .loading(state.pending == Some(Operation::Read))
            .on_click(cx.listener(|this, _, _, cx| this.refresh_storage(cx)));
        let mut rows = Vec::new();
        if let Some(snapshot) = state.snapshot.as_ref().filter(|s| s.module_id == id) {
            let current = snapshot.current_new_conversations;
            let next = snapshot.next_new_conversations;
            rows.push(
                row(
                    "Сейчас",
                    None,
                    chip(format_title(current, id), Tone::Muted, cx),
                    false,
                    cx,
                )
                .into_any_element(),
            );
            if snapshot.stale {
                rows.push(
                    note(
                        "Хранилище в профиле изменилось. Прежний выбор больше не применяется.",
                        cx,
                    )
                    .into_any_element(),
                );
            } else if current != next {
                rows.push(
                    row(
                        "После запуска агента",
                        None,
                        chip(format_title(next, id), Tone::Accent, cx),
                        false,
                        cx,
                    )
                    .into_any_element(),
                );
            }
            let (label, command) = choice(snapshot);
            let action = kit::button("storage-launch")
                .faded_label(label)
                .settings_control(cx)
                .small()
                .disabled(busy || !self.snapshot().is_some_and(|s| s.writable))
                .loading(state.saving())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.storage_request(Some(command.clone()), cx);
                }));
            let label = if snapshot.stale {
                "Неактуальная настройка"
            } else if current != next {
                "Выбор сохранён"
            } else {
                "Со следующего запуска"
            };
            rows.push(row(label, None, action, false, cx).into_any_element());
            if state.kept_current {
                rows.push(
                    note("При следующем запуске останется текущий формат.", cx).into_any_element(),
                );
            }
        } else if busy {
            rows.push(note("Проверяю режим хранилища…", cx).into_any_element());
        } else if state.warning.is_none() {
            rows.push(
                note(
                    "Хранилище изменилось. Обновите профиль перед выбором формата.",
                    cx,
                )
                .into_any_element(),
            );
        }
        if let Some(message) = state.warning {
            rows.push(
                note(message, cx)
                    .text_color(crate::ui::theme::danger_text(cx.theme()))
                    .into_any_element(),
            );
        }
        let hint = "Выбор сохраняется отдельно от профиля. Агент продолжит работу, а созданные чаты сохранят свой формат.";
        self.spotted(
            SPOT,
            section(
                "Формат новых чатов",
                Some(hint.into()),
                Some(refresh.into_any_element()),
                card(rows, cx),
                cx,
            ),
            cx,
        )
    }
}

#[cfg(test)]
mod tests;
