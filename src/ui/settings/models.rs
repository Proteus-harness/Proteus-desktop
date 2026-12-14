// Адаптировано из Zed: crates/settings_ui/src/pages/llm_providers_page.rs
// and crates/settings_ui/src/components/input_field.rs (compact editable rows).
//! Model configuration is edited where it is used: the main agent or a role.

mod choices;
pub(super) use choices::ChatModels;

use super::widgets::{
    Fit, MenuOption, card, disclosure, field_row, hashed_id, mono_line, nested_group, note, row,
    section, select_menu,
};
use super::{SettingsView, spot};
use crate::settings::catalog::{MODEL_SLOT, PageId};
use crate::settings::models::{ModelTarget, ModelText, model_problems, model_text};
use crate::ui::kit;
use gpui_kit::component::*;
use gpui_kit::*;
use proteus_contracts::app_protocol::config_builder::{
    ConfigBuilderModelPreset, ConfigBuilderModelRole, ConfigBuilderSnapshot,
};
use std::collections::HashSet;

#[derive(Clone, Copy)]
pub(super) enum ModelSelector<'a> {
    Provider,
    Profile,
    Locked(&'a str),
}

impl ModelSelector<'_> {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Profile => "Модель профиля",
            _ => "Провайдер",
        }
    }
}

pub(super) const ADVANCED_FIELDS: [ModelText; 2] = [ModelText::Budget, ModelText::Efforts];

// Search and the page must agree on which controls exist. A writable alias
// into a read-only catalog replaces the ID field, not the effort label.
pub(super) fn model_fields<'a>(
    target: &ModelTarget,
    model: Option<&'a ConfigBuilderModelPreset>,
    snapshot: &ConfigBuilderSnapshot,
) -> (Option<ModelSelector<'a>>, &'static [ModelText]) {
    let basic = &[ModelText::Model, ModelText::Effort];
    if !target.choice_writable(snapshot) {
        (model.map(|m| ModelSelector::Locked(&m.provider)), basic)
    } else if snapshot.models_writable {
        (Some(ModelSelector::Provider), basic)
    } else {
        (Some(ModelSelector::Profile), &[ModelText::Effort])
    }
}

impl SettingsView {
    pub(super) fn models_page(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let Some(snapshot) = self.snapshot() else {
            return Vec::new();
        };
        let target = ModelTarget::Root;
        let configured = target.configured(&self.draft);
        let changed = configured != target.configured(&self.baseline);
        let mut providers = spot::Destination::new(PageId::Providers);
        if let Some(model) = configured {
            providers = providers.spot(spot::module(MODEL_SLOT, &model.provider));
        }
        let hint = if changed {
            "После сохранения настройки профиля применятся и к этому чату."
        } else {
            "Для одного чата модель можно сменить над полем сообщения."
        };
        let root = section(
            "Модель профиля",
            Some(hint.into()),
            Some(self.settings_link("models-providers".into(), "Провайдеры", providers, cx)),
            self.model_settings(&target, configured, snapshot, cx),
            cx,
        );
        let mut parts = vec![self.spotted(&spot::model_target(&target), root, cx)];
        if !snapshot.model_roles.is_empty() {
            let roles = snapshot
                .model_roles
                .iter()
                .map(|role| self.model_role_group(role, snapshot, cx));
            parts.push(
                section(
                    "Субагенты",
                    Some(
                        "По умолчанию при запуске берут модель и глубину рассуждений родителя."
                            .into(),
                    ),
                    None,
                    v_flex().children(roles),
                    cx,
                )
                .into_any_element(),
            );
        }
        parts.extend(
            model_problems(&self.draft, snapshot)
                .into_iter()
                .map(|problem| {
                    div()
                        .text_sm()
                        .text_color(crate::ui::theme::danger_text(cx.theme()))
                        .child(problem)
                        .into_any_element()
                }),
        );
        parts
    }

    fn model_role_group(
        &self,
        role: &ConfigBuilderModelRole,
        snapshot: &ConfigBuilderSnapshot,
        cx: &Context<Self>,
    ) -> AnyElement {
        let target = ModelTarget::Role(role.name.clone());
        let model = self.draft.model_for_role(role);
        let key = spot::model_target(&target);
        let detail = |model: &ConfigBuilderModelPreset| {
            if model.model.is_empty() {
                model.provider.clone()
            } else {
                model_label(model)
            }
        };
        let selected = target.alias(&self.draft);
        let summary = match DisplayedModelChoice::new(selected, model) {
            DisplayedModelChoice::Resolved(model) => detail(model),
            _ if !role.editable => "Собственная конфигурация".into(),
            DisplayedModelChoice::Missing => MISSING_MODEL_LABEL.into(),
            DisplayedModelChoice::Unset => "Как у родителя".into(),
        };
        let changed = selected != target.alias(&self.baseline)
            || target.configured(&self.draft) != target.configured(&self.baseline)
            || self
                .editors
                .models
                .fields
                .iter()
                .any(|((key, _), input)| *key == target && input.error.is_some());
        let header = disclosure(
            hashed_id("model-role", &role.name),
            self.is_open(&key),
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .child(mono_line(role.name.clone(), cx))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .min_w_0()
                        .child(crate::ui::fade::faded(summary)),
                ),
            changed,
            Self::toggler(key.clone(), cx),
            cx,
        );
        let content = self.reveal(&key, cx, || {
            v_flex()
                .children(
                    (!role.editable && !role.description.is_empty())
                        .then(|| note(role.description.clone(), cx)),
                )
                .child(self.model_settings(&target, model, snapshot, cx))
                .into_any_element()
        });
        self.spotted(&key, nested_group(header, content, cx), cx)
    }

    fn model_settings(
        &self,
        target: &ModelTarget,
        model: Option<&ConfigBuilderModelPreset>,
        snapshot: &ConfigBuilderSnapshot,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (selector, basic) = model_fields(target, model, snapshot);
        let editable = matches!(selector, Some(ModelSelector::Provider));
        let mut rows = Vec::new();
        if *target == ModelTarget::Root
            && let Some(active) = self.chat_models.active()
        {
            rows.push(
                row(
                    "Сейчас в чате",
                    None,
                    div()
                        .min_w_0()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(crate::ui::fade::faded(active)),
                    false,
                    cx,
                )
                .into_any_element(),
            );
        }
        if let Some(selector) = selector {
            let control = match selector {
                ModelSelector::Provider => self.model_connection(target, model, snapshot, cx),
                ModelSelector::Profile => self.readonly_model_choice(target, model, cx),
                ModelSelector::Locked(id) => mono_line(id.to_owned(), cx).into_any_element(),
            };
            rows.push(row(selector.title(), None, control, false, cx).into_any_element());
        }
        if let Some(model) = model {
            for &field in basic {
                let control = if editable {
                    self.picker(target, model, field, cx)
                } else {
                    readonly_field(model, field, cx)
                };
                rows.push(self.spotted(&spot::model_row(target, field.title()), control, cx));
            }
            rows.push(self.model_switch(target, model, editable, true, cx));
            rows.push(self.model_advanced(target, model, editable, cx));
        }
        if editable && snapshot.model_modules.is_empty() {
            rows.push(
                div()
                    .px_4()
                    .py_2()
                    .child(self.settings_link(
                        format!("models-open-providers-{}", spot::model_target(target)).into(),
                        "Добавить подключение",
                        spot::Destination::new(PageId::Providers),
                        cx,
                    ))
                    .into_any_element(),
            );
        }
        if matches!(selector, None | Some(ModelSelector::Locked(_))) {
            rows.push(
                div()
                    .px_4()
                    .py_2()
                    .child(note("Модель задаётся в исходном конфиге.", cx))
                    .into_any_element(),
            );
        }
        card(rows, cx)
    }

    fn model_input(&self, target: &ModelTarget, field: ModelText, cx: &App) -> AnyElement {
        let Some(input) = self.editors.models.fields.get(&(target.clone(), field)) else {
            return div().into_any_element();
        };
        v_flex()
            .gap_1()
            .w_full()
            .child(kit::input(&input.state).small().w_full())
            .children(input.error.clone().map(|error| {
                div()
                    .text_xs()
                    .text_color(crate::ui::theme::danger_text(cx.theme()))
                    .child(error)
            }))
            .into_any_element()
    }

    fn model_switch(
        &self,
        target: &ModelTarget,
        model: &ConfigBuilderModelPreset,
        editable: bool,
        summary: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (title, description, checked) = if summary {
            (
                "Сводка рассуждений",
                "Запрашивать краткое описание хода работы. Объём сводки определяет провайдер.",
                model.reasoning.summary,
            )
        } else {
            (
                "Потоковый ответ",
                "Показывать ответ по мере генерации.",
                model.stream,
            )
        };
        let control = if editable {
            let view = cx.weak_entity();
            let target = target.clone();
            kit::switch(hashed_id("model-switch", &(&target, summary)))
                .checked(checked)
                .on_click(move |checked, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if let Some(mut model) = target.configured(&this.draft).cloned() {
                            if summary {
                                model.reasoning.summary = *checked;
                            } else {
                                model.stream = *checked;
                            }
                            this.set_target_model(&target, Some(model), cx);
                        }
                    });
                })
                .into_any_element()
        } else {
            mono_line(if checked { "Да" } else { "Нет" }, cx).into_any_element()
        };
        self.spotted(
            &spot::model_row(target, title),
            row(title, Some(description.into()), control, false, cx),
            cx,
        )
    }

    fn model_advanced(
        &self,
        target: &ModelTarget,
        model: &ConfigBuilderModelPreset,
        editable: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let key = spot::model_advanced(target);
        let saved = target.configured(&self.baseline);
        let invalid = self
            .editors
            .models
            .fields
            .get(&(target.clone(), ModelText::Budget))
            .is_some_and(|field| field.error.is_some());
        let changed = saved.is_some_and(|old| {
            old.stream != model.stream
                || old.reasoning.budget_tokens != model.reasoning.budget_tokens
                || old.reasoning_efforts != model.reasoning_efforts
        });
        let label = h_flex().min_w_0().gap_2().child("Дополнительно").child(
            div()
                .min_w_0()
                .text_xs()
                .text_color(if invalid {
                    crate::ui::theme::danger_text(cx.theme())
                } else {
                    cx.theme().muted_foreground
                })
                .child(crate::ui::fade::faded(if invalid {
                    "Проверьте лимит токенов"
                } else {
                    "Лимит токенов, уровни и потоковый ответ"
                })),
        );
        let header = disclosure(
            hashed_id("model-advanced", target),
            self.is_open(&key),
            label,
            changed || invalid,
            Self::toggler(key.clone(), cx),
            cx,
        );
        let content = self.reveal(&key, cx, || {
            let fields = ADVANCED_FIELDS.into_iter().map(|field| {
                let control = if editable {
                    let description = match field {
                        ModelText::Budget => {
                            "Пустое поле оставляет лимит на усмотрение провайдера."
                        }
                        _ => "Уровни через запятую. Пустое поле использует каталог модели.",
                    };
                    let label = super::widgets::described(
                        hashed_id("model-advanced-label", &(target, field)),
                        field.title().into(),
                        Some(description.into()),
                        None,
                        cx,
                    );
                    field_row(label, self.model_input(target, field, cx), Fit::Fill)
                        .into_any_element()
                } else {
                    readonly_field(model, field, cx)
                };
                self.spotted(&spot::model_row(target, field.title()), control, cx)
            });
            v_flex()
                .children(fields)
                .child(self.model_switch(target, model, editable, false, cx))
                .into_any_element()
        });
        nested_group(header, content, cx)
    }

    fn model_connection(
        &self,
        target: &ModelTarget,
        model: Option<&ConfigBuilderModelPreset>,
        snapshot: &ConfigBuilderSnapshot,
        cx: &Context<Self>,
    ) -> AnyElement {
        let default = default_label(target);
        let choice = DisplayedModelChoice::new(target.alias(&self.draft), model);
        let options = std::iter::once(MenuOption {
            label: default.into(),
            value: None,
            checked: matches!(choice, DisplayedModelChoice::Unset),
        })
        .chain(snapshot.model_modules.iter().map(|module| MenuOption {
            label: module.id.clone().into(),
            value: Some(module.id.clone()),
            checked: model.is_some_and(|model| model.provider == module.id),
        }))
        .collect();
        let view = cx.weak_entity();
        let target = target.clone();
        select_menu(
            hashed_id("model-connection", &target),
            choice.button_label(default, |model| model.provider.clone()),
            options,
            move |provider, cx| {
                let _ = view.update(cx, |this, cx| {
                    let next = provider.map(|id| target.preset_for_provider(&this.draft, id));
                    this.select_target_model(&target, next, cx);
                });
            },
        )
    }

    fn readonly_model_choice(
        &self,
        target: &ModelTarget,
        model: Option<&ConfigBuilderModelPreset>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let default = default_label(target);
        let selected = target.alias(&self.draft);
        let choice = DisplayedModelChoice::new(selected, model);
        fn route(model: &ConfigBuilderModelPreset) -> (&str, &str, Option<&str>) {
            (
                model.provider.as_str(),
                model.model.as_str(),
                model.reasoning.effort.as_deref(),
            )
        }
        let mut seen: HashSet<_> = model.map(route).into_iter().collect();
        let options = std::iter::once(MenuOption {
            label: default.into(),
            value: None,
            checked: selected.is_none(),
        })
        .chain(self.draft.models.iter().filter_map(|(alias, candidate)| {
            let checked = Some(alias.as_str()) == selected;
            if !checked && !seen.insert(route(candidate)) {
                return None;
            }
            Some(MenuOption {
                label: model_label(candidate).into(),
                value: Some(alias.clone()),
                checked,
            })
        }))
        .collect();
        let view = cx.weak_entity();
        let target = target.clone();
        select_menu(
            hashed_id("model-choice", &target),
            choice.button_label(default, model_label),
            options,
            move |value, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.update_draft(cx, |draft| target.set_choice(draft, value))
                });
            },
        )
    }
}

const MISSING_MODEL_LABEL: &str = "Выбранная модель не найдена";

enum DisplayedModelChoice<'a> {
    Unset,
    Resolved(&'a ConfigBuilderModelPreset),
    Missing,
}

impl<'a> DisplayedModelChoice<'a> {
    fn new(selected: Option<&str>, model: Option<&'a ConfigBuilderModelPreset>) -> Self {
        match (selected, model) {
            (_, Some(model)) => Self::Resolved(model),
            (Some(_), None) => Self::Missing,
            (None, None) => Self::Unset,
        }
    }

    fn button_label(
        self,
        default: &str,
        format_model: impl FnOnce(&ConfigBuilderModelPreset) -> String,
    ) -> String {
        match self {
            Self::Unset => default.into(),
            Self::Resolved(model) => format_model(model),
            Self::Missing => MISSING_MODEL_LABEL.into(),
        }
    }
}

fn default_label(target: &ModelTarget) -> &'static str {
    match target {
        ModelTarget::Root => "Не выбрано",
        ModelTarget::Role(_) => "Как у родителя",
    }
}

fn model_label(model: &ConfigBuilderModelPreset) -> String {
    match &model.reasoning.effort {
        Some(effort) => format!("{} · {} · {effort}", model.model, model.provider),
        None => format!("{} · {}", model.model, model.provider),
    }
}

fn readonly_field(model: &ConfigBuilderModelPreset, field: ModelText, cx: &App) -> AnyElement {
    let value = model_text(model, field);
    let value = if value.is_empty() {
        "По умолчанию".to_owned()
    } else {
        value
    };
    row(field.title(), None, mono_line(value, cx), false, cx).into_any_element()
}
