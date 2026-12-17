//! Adding a provider uses module-authored templates and the same authoritative
//! package registrar as the catalog. No provider ids or credentials live here.

use std::rc::Rc;

use super::{
    SettingsView,
    catalog::Operation,
    save::ProfileChange,
    spot,
    widgets::{card, hashed_id, note, row, section},
};
use crate::ui::kit::{ButtonLabel as _, Hint as _};
use crate::{
    catalog::connections::{self, Discovery},
    settings::catalog::PageId,
    ui::{kit, prefs},
};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::*;
use gpui_kit::*;
use proteus_contracts::app_protocol::config_builder::ConfigBuilderSnapshot;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Templates {
    installed: Option<Vec<crate::catalog::Installed>>,
    pub(super) discovery: Option<Arc<Discovery>>,
    generation: u64,
}

pub(super) struct Creation {
    generation: uuid::Uuid,
    name: Entity<InputState>,
    selected: usize,
    discovery: Arc<Discovery>,
    error: Option<String>,
    _changes: Subscription,
}

impl SettingsView {
    // A single background scan supplies the + menu and the sign-in command.
    pub(super) fn prepare_provider_templates(&mut self, cx: &mut Context<Self>) {
        if self.page != PageId::Providers || self.snapshot().is_none() {
            return;
        }
        let installed = &prefs::current(cx).catalogs.installed;
        if self.provider_templates.installed.as_ref() == Some(installed) {
            return;
        }
        let installed = installed.clone();
        self.provider_auth.invalidate_discovery();
        let generation = self.provider_templates.generation.wrapping_add(1);
        self.provider_templates = Templates {
            generation,
            installed: Some(installed.clone()),
            discovery: None,
        };
        cx.spawn(async move |this, cx| {
            let discovery = cx
                .background_executor()
                .spawn(async move { connections::discover(&installed) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.provider_templates.generation == generation {
                    this.provider_templates.discovery = Some(Arc::new(discovery));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn provider_add_button(&self, cx: &Context<Self>) -> AnyElement {
        let button = kit::button("provider-add")
            .icon(Lucide::Plus)
            .quiet(cx)
            .small();
        if self.provider_creation.is_some() {
            return button
                .hint("Вернуться к новому подключению", cx)
                .on_click(cx.listener(|this, _, window, cx| this.show_creation_tab(window, cx)))
                .into_any_element();
        }
        let Some(templates) = self.provider_templates.discovery.clone() else {
            return button
                .disabled(true)
                .hint("Читаю установленные модули…", cx)
                .into_any_element();
        };
        let view = cx.weak_entity();
        let blocked = self.profile_blocked();
        crate::ui::context::menu_button(
            "provider-add-menu",
            button
                .hint(blocked.unwrap_or("Добавить провайдера"), cx)
                .disabled(!self.catalog_idle() || blocked.is_some()),
            false,
            move |mut menu, _, _| {
                for (index, choice) in templates.choices.iter().enumerate() {
                    let view = view.clone();
                    let templates = templates.clone();
                    menu = menu.item(PopupMenuItem::new(choice.template.title.clone()).on_click(
                        move |_, window, cx| {
                            let _ = view.update(cx, |this, cx| {
                                if this
                                    .provider_templates
                                    .discovery
                                    .as_ref()
                                    .is_some_and(|d| Arc::ptr_eq(d, &templates))
                                {
                                    this.begin_provider_creation(
                                        templates.clone(),
                                        index,
                                        window,
                                        cx,
                                    );
                                }
                            });
                        },
                    ));
                }
                if templates.choices.is_empty() {
                    menu = menu.label(if templates.problems.is_empty() {
                        "Нет установленных провайдеров"
                    } else {
                        "Не удалось загрузить провайдеров"
                    });
                }
                if !templates.problems.is_empty() {
                    let details = view.clone();
                    let problems = templates.problems.join(" · ");
                    menu = menu.item(PopupMenuItem::new("Ошибки проверки модулей…").on_click(
                        move |_, _, cx| {
                            let _ = details.update(cx, |this, cx| {
                                this.show_feedback(problems.clone(), true, cx);
                                cx.notify();
                            });
                        },
                    ));
                }
                if templates.choices.is_empty() || !templates.problems.is_empty() {
                    let retry = view.clone();
                    menu = menu.item(PopupMenuItem::new("Проверить снова").on_click(
                        move |_, _, cx| {
                            let _ = retry.update(cx, |this, cx| {
                                // Repairs to a bundle don't change the catalog receipts.
                                this.provider_templates.installed = None;
                                this.clear_feedback();
                                this.prepare_provider_templates(cx);
                                cx.notify();
                            });
                        },
                    ));
                }
                let view = view.clone();
                menu.separator()
                    .item(
                        PopupMenuItem::new("Каталог модулей").on_click(move |_, window, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.go_to(&spot::Destination::new(PageId::Catalog), window, cx)
                            });
                        }),
                    )
            },
        )
        .align_end()
        .into_any_element()
    }

    fn begin_provider_creation(
        &mut self,
        discovery: Arc<Discovery>,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(reason) = self.profile_blocked() {
            self.show_feedback(reason, true, cx);
            return;
        }
        if !self.catalog_idle() {
            return;
        }
        self.open_provider_draft(discovery, index, window, cx);
    }

    fn open_provider_draft(
        &mut self,
        discovery: Arc<Discovery>,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.provider_creation.is_some() || index >= discovery.choices.len() {
            return;
        }
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Например, work-api"));
        let generation = uuid::Uuid::new_v4();
        let changes = cx.subscribe(&name, move |this, _, event, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(state) = this
                    .provider_creation
                    .as_mut()
                    .filter(|state| state.generation == generation)
            {
                state.error = None;
                cx.notify();
            }
        });
        self.provider_creation = Some(Creation {
            generation,
            name,
            selected: index,
            discovery,
            error: None,
            _changes: changes,
        });
        self.choose_provider_template(index, window, cx);
        self.show_creation_tab(window, cx);
    }

    fn choose_provider_template(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(snapshot) = self.snapshot() else {
            return;
        };
        let Some(choice) = self
            .provider_creation
            .as_ref()
            .and_then(|state| state.discovery.choices.get(index))
        else {
            return;
        };
        let id = choice.available_id(snapshot);
        let Some(state) = self.provider_creation.as_mut() else {
            return;
        };
        state.selected = index;
        state.error = None;
        state
            .name
            .update(cx, |name, cx| name.set_value(id, window, cx));
        cx.notify();
    }

    pub(super) fn provider_creation_form(
        &self,
        state: &Creation,
        cx: &Context<Self>,
    ) -> AnyElement {
        let discovery = &state.discovery;
        let choices: Vec<_> = discovery
            .choices
            .iter()
            .enumerate()
            .map(|(index, choice)| (index, choice.template.title.clone()))
            .collect();
        let selected = state.selected;
        let choice = &discovery.choices[selected];
        let label = choice.template.title.clone();
        let view = cx.weak_entity();
        let selector = crate::ui::context::menu_button(
            "provider-template-menu",
            kit::button("provider-template")
                .faded_label(label)
                .small()
                .disabled(self.catalogs.busy() || choices.is_empty()),
            true,
            move |menu, _, _| {
                choices.iter().fold(menu, |menu, (index, title)| {
                    let (view, index) = (view.clone(), *index);
                    menu.item(
                        crate::ui::selection::menu_option(title.clone(), selected == index)
                            .on_click(move |_, window, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    this.choose_provider_template(index, window, cx);
                                });
                            }),
                    )
                })
            },
        )
        .settings_selector()
        .into_any_element();
        let description = Some(choice.template.description.clone().into());
        let mut rows = vec![row("Провайдер", description, selector, false, cx).into_any_element()];
        rows.push(
            row(
                "Имя подключения",
                Some("Уникальное имя в этом конфиге. На него ссылаются настройки моделей.".into()),
                kit::input(&state.name)
                    .small()
                    .w(prefs::scaled(260.))
                    .disabled(!choice.named || self.catalogs.busy()),
                false,
                cx,
            )
            .into_any_element(),
        );
        let id = state.name.read(cx).value().to_string();
        let problem = self
            .snapshot()
            .and_then(|snapshot| choice.check_id(&id, snapshot).err())
            .map(|error| error.to_string());
        rows.extend(problem.as_ref().map(|error| {
            note(error.clone(), cx)
                .text_color(crate::ui::theme::danger_text(cx.theme()))
                .into_any_element()
        }));
        rows.push(
            h_flex()
                .px_4()
                .pb_3()
                .justify_end()
                .child(
                    kit::button(hashed_id("provider-create-submit", &selected))
                        .label("Добавить в профиль")
                        .small()
                        .disabled(
                            problem.is_some()
                                || !self.catalog_idle()
                                || self.profile_blocked().is_some(),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.create_provider(cx))),
                )
                .into_any_element(),
        );
        rows.extend(state.error.as_ref().map(|error| {
            note(error.clone(), cx)
                .text_color(crate::ui::theme::danger_text(cx.theme()))
                .into_any_element()
        }));
        section("Новое подключение", None, None, card(rows, cx), cx).into_any_element()
    }

    fn create_provider(&mut self, cx: &mut Context<Self>) {
        if !self.catalog_idle() {
            return;
        }
        if let Some(reason) = self.profile_blocked() {
            self.show_feedback(reason, true, cx);
            return;
        }
        let Some(state) = self.provider_creation.as_ref() else {
            return;
        };
        let choice = &state.discovery.choices[state.selected];
        let id = state.name.read(cx).value().to_string();
        let Some(snapshot) = self.snapshot() else {
            return;
        };
        let request = match choice.request(&id, snapshot) {
            Ok(request) => request,
            Err(error) => {
                if let Some(state) = self.provider_creation.as_mut() {
                    state.error = Some(error.to_string());
                }
                cx.notify();
                return;
            }
        };
        let Some(profile) = self.context.profile.clone() else {
            return;
        };
        let submitted_revision = self.edit_revision;
        let previous = Rc::clone(&self.baseline);
        self.catalogs.operation = Some(Operation::Global);
        profile.submit(request, cx, move |this, result, cx| {
            let activate =
                result.is_ok() && this.page == PageId::Providers && this.creating_provider();
            this.finish_provider_write(None, result, submitted_revision, &previous, cx);
            if activate {
                this.select_provider(&id);
            }
        });
        cx.notify();
    }

    pub(super) fn provider_models<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a str> {
        self.draft
            .models
            .iter()
            .filter_map(move |(name, model)| (model.provider == id).then_some(name.as_str()))
    }

    pub(super) fn provider_usage(&self, id: &str, prefix: &str, suffix: &str) -> Option<String> {
        let mut users = self.provider_models(id);
        let first = users.next()?;
        let mut text = String::with_capacity(prefix.len() + first.len() + suffix.len());
        text.push_str(prefix);
        text.push_str(first);
        for name in users {
            text.push_str(", ");
            text.push_str(name);
        }
        text.push_str(suffix);
        Some(text)
    }

    pub(super) fn confirm_provider_removal(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.catalog_idle() || self.profile_blocked().is_some() {
            return;
        }
        if let Some(text) = self.provider_usage(id, "Подключение используется в моделях ", "")
        {
            self.show_feedback(text, true, cx);
            return;
        }
        let (view, id) = (cx.weak_entity(), id.to_owned());
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (view, id) = (view.clone(), id.clone());
            alert
                .title("Удалить подключение?")
                .description(format!("«{id}» будет удалено из профиля."))
                .ok_text("Удалить")
                .ok_variant(ButtonVariant::Danger)
                .show_cancel(true)
                .cancel_text("Отмена")
                .on_ok(move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| this.remove_provider(&id, cx));
                    true
                })
        });
    }

    fn remove_provider(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.catalog_idle()
            || self.profile_blocked().is_some()
            || self.provider_models(id).next().is_some()
        {
            return;
        }
        let Some(profile) = self.context.profile.clone() else {
            return;
        };
        let request = proteus_contracts::app_protocol::http::SetConfigBuilderRequest {
            remove_model_connections: vec![id.to_owned()],
            ..Default::default()
        };
        let previous = Rc::clone(&self.baseline);
        let submitted_revision = self.edit_revision;
        let id = id.to_owned();
        self.catalogs.operation = Some(Operation::Global);
        profile.submit(request, cx, move |this, result, cx| {
            this.finish_provider_write(Some(&id), result, submitted_revision, &previous, cx);
        });
        cx.notify();
    }

    fn finish_provider_write(
        &mut self,
        removed: Option<&str>,
        result: anyhow::Result<ConfigBuilderSnapshot>,
        submitted_revision: u64,
        previous: &crate::settings::Draft,
        cx: &mut Context<Self>,
    ) {
        let accepted = result.is_ok();
        let message = if let Some(id) = removed {
            if accepted && self.edit_revision != submitted_revision {
                if let Some(config) = self.draft.config.get_mut("model") {
                    config.remove(id);
                }
                self.editors
                    .fields
                    .retain(|path, _| path.slot != "model" || path.module != id);
                self.editors.json.remove(&("model".into(), id.to_owned()));
            }
            "Подключение удалено"
        } else {
            if let Err(error) = &result
                && let Some(state) = self.provider_creation.as_mut()
            {
                state.error = Some(format!("Не удалось добавить подключение. {error:#}"));
            }
            "Подключение добавлено"
        };
        self.finish_catalog_profile_write(
            result,
            submitted_revision,
            ProfileChange::Connection(previous),
            |_| {},
            message,
            cx,
        );
        cx.notify();
        if accepted && removed.is_none() {
            self.close_creation_tab(cx);
        }
    }
}

#[cfg(test)]
mod tests;
