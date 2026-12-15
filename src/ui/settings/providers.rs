//! Connections are model exports, not the named model presets that use them.
// Layout follows Zed: crates/settings_ui/src/pages/llm_providers_page.rs.

use super::{
    SettingsView,
    editors::module_key,
    spot,
    widgets::{
        Tone, card, card_cell, chip, disclosure, hashed_id, mono_line, nested, nested_group, note,
    },
};
use crate::settings::{
    FieldPath,
    catalog::{MODEL_SLOT, PageId, editable_field, editable_fields},
    choice_title, field_sections, form_scope,
};
use crate::ui::{
    fade::faded,
    kit::{self, ButtonLabel as _, Hint as _},
};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use proteus_contracts::domain::{ConfigField, ConfigValueSchema};
use serde_json::Value;

pub(super) fn advanced_key(module: &str) -> String {
    format!("provider-advanced:{}", form_scope(MODEL_SLOT, module, &[]))
}

/// A provider can identify itself with a leading, required, single choice
/// whose only option is also its default. The title comes from the package,
/// never from profile values or the user-chosen connection name. Other
/// modules and choices without a default keep their normal editor.
pub(super) fn declaration(fields: &[ConfigField]) -> (Option<&str>, &[ConfigField]) {
    if let Some((field, rest)) = fields.split_first()
        && field.required
        && field.advanced
        && let ConfigValueSchema::Enum { options } = &field.value
        && let [choice] = options.as_slice()
        && field.default.as_ref() == Some(&choice.value)
    {
        return (Some(&choice.title), rest);
    }
    (None, fields)
}

// Only schema titles and counts may reach a collapsed card. Never summarize
// values from the profile, including unknown fields and unrecognized enums.
#[derive(Default)]
struct ProviderForm<'a> {
    kind: Option<&'a str>,
    compact: bool,
    controls: &'a [ConfigField],
    editable: bool,
    configured: usize,
    changed: bool,
    invalid: bool,
    missing: bool,
    extra: usize,
}

impl<'a> ProviderForm<'a> {
    fn primary(&self) -> impl Iterator<Item = &'a ConfigField> {
        self.controls
            .iter()
            .filter(|f| !f.advanced && editable_field(f))
    }
}

fn provider_form<'a>(
    fields: &'a [ConfigField],
    current: Option<&Value>,
    saved: Option<&Value>,
    invalid: impl Fn(&str) -> bool,
) -> ProviderForm<'a> {
    let (kind, controls) = declaration(fields);
    let mut form = ProviderForm {
        kind,
        controls,
        editable: editable_fields(fields),
        compact: kind.is_some(),
        ..Default::default()
    };
    for field in controls.iter().filter(|f| f.advanced && editable_field(f)) {
        form.compact = false;
        let key = field.key.as_str();
        let value = current.and_then(|object| object.get(key));
        form.changed |= value != saved.and_then(|object| object.get(key));
        form.invalid |= invalid(key);
        form.missing |= field.required && value.is_none() && field.default.is_none();
        // A required choice identifies the selected connection type. It is
        // already represented by its label, not an extra configured option.
        if field.required
            && form.kind.is_none()
            && let ConfigValueSchema::Enum { options } = &field.value
            && let Some(title) = value.and_then(|value| choice_title(options, value))
        {
            form.kind = Some(title);
        } else if value.is_some() {
            form.configured += 1;
        }
    }
    // Opaque preset settings are preserved in the draft, not advertised as
    // extra controls or counted as user-configurable options.
    if !form.compact {
        form.extra = super::group::extra_keys(fields, current).count();
    }
    form
}

impl SettingsView {
    pub(super) fn provider_actions(&self, cx: &Context<Self>) -> AnyElement {
        let add = kit::button("provider-add")
            .label("Добавить провайдера")
            .icon(Lucide::Plus)
            .small()
            .disabled(!self.catalog_idle() || self.provider_creation.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.begin_provider_creation(window, cx)));
        let models = kit::button("provider-models")
            .faded_label("Модели")
            .quiet(cx)
            .small()
            .on_click(cx.listener(|this, _, window, cx| {
                this.go_to(&spot::Destination::new(PageId::Models), window, cx)
            }));
        h_flex()
            .flex_wrap()
            .max_w_full()
            .gap_2()
            .children(
                self.snapshot()
                    .is_some_and(|s| !s.model_modules.is_empty())
                    .then_some(models),
            )
            .child(add)
            .into_any_element()
    }

    pub(super) fn providers_page(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let Some(snapshot) = self.snapshot() else {
            return Vec::new();
        };
        let mut parts = Vec::new();
        if let Some(creation) = self.provider_creation.as_ref() {
            parts.push(self.provider_creation_form(creation, cx));
        } else if snapshot.model_modules.is_empty() {
            parts.push(card(
                [note(
                    "Подключений пока нет. Добавьте провайдера из установленных модулей.",
                    cx,
                )
                .into_any_element()],
                cx,
            ));
        }
        if let Some(module) = self
            .selected_provider()
            .and_then(|id| snapshot.model_modules.iter().find(|m| m.id == id))
        {
            let id = module.id.as_str();
            let fields = module
                .config_schema
                .as_ref()
                .map_or(&[][..], |s| s.fields.as_slice());
            let current = self.draft.module_config(MODEL_SLOT, id);
            let saved = self.baseline.module_config(MODEL_SLOT, id);
            let invalid = self.editors.form_error(MODEL_SLOT, id);
            let form = provider_form(fields, current, saved, |key| {
                invalid
                    && self
                        .editors
                        .group_error(&FieldPath::new(MODEL_SLOT, id, key))
            });
            let title = h_flex()
                .min_w_0()
                .flex_1()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .text_sm()
                        .font_semibold()
                        .child(faded(form.kind.unwrap_or(id).to_owned())),
                )
                .when(
                    form.kind.is_some_and(|kind| !kind.eq_ignore_ascii_case(id)),
                    |title| {
                        title.child(
                            mono_line(module.id.clone(), cx)
                                .min_w_0()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground),
                        )
                    },
                );
            let json = self.is_json(MODEL_SLOT, id) && form.editable;
            let header = h_flex()
                .px_4()
                .py_2()
                .flex_wrap()
                .gap_x_3()
                .gap_y_1()
                .child(title)
                .children(self.provider_auth_action(id, cx))
                .when(form.compact && !json, |line| {
                    line.child(self.preset_menu(id, cx))
                });
            let mut rows = vec![header.into_any_element()];
            if json {
                // Explicit JSON mode has its own search anchor and return button.
                rows.push(self.params_nested(MODEL_SLOT, id, cx));
            } else {
                rows.extend(form.primary().map(|field| {
                    self.render_field(&FieldPath::new(MODEL_SLOT, id, &field.key), field, cx)
                }));
                if !form.compact {
                    rows.push(self.provider_advanced(id, &form, cx));
                }
            }
            parts.push(self.spotted(&spot::module(MODEL_SLOT, id), card(rows, cx), cx));
            parts.push(self.provider_model_list(id, cx));
        }
        parts
    }

    fn provider_model_list(&self, id: &str, cx: &Context<Self>) -> AnyElement {
        let mut rows = self
            .provider_model_ids(id)
            .map(|model| {
                let name = model.to_owned();
                h_flex()
                    .px_4()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .child(mono_line(name.clone(), cx).flex_1().text_sm())
                    .child(kit::copy_button(
                        hashed_id("copy-provider-model", &(id, model)),
                        "Скопировать ID модели",
                        move |_| Some(name.clone()),
                    ))
                    .into_any_element()
            })
            .peekable();
        let body = if rows.peek().is_none() {
            note("Для этого подключения пока нет известных моделей.", cx).into_any_element()
        } else {
            card(rows, cx)
        };
        super::widgets::section("Модели провайдера", None, None, body, cx).into_any_element()
    }

    fn provider_advanced(
        &self,
        id: &str,
        form: &ProviderForm<'_>,
        cx: &Context<Self>,
    ) -> AnyElement {
        // A lost schema must not turn a previously open form into a raw
        // credential preview. Require a distinct, explicit JSON disclosure.
        let raw = !form.editable && self.editors.json.contains_key(&module_key(MODEL_SLOT, id));
        let key = if raw {
            format!("provider-json:{}", form_scope(MODEL_SLOT, id, &[]))
        } else {
            advanced_key(id)
        };
        let open = self.is_open(&key);
        let invalid = form.invalid || self.json_error(MODEL_SLOT, id);
        let count = form.configured + form.extra;
        let label = h_flex()
            .min_w_0()
            .flex_1()
            .gap_2()
            .child(div().min_w_0().child(faded(if raw {
                "Параметры JSON"
            } else {
                "Дополнительно"
            })))
            .when(invalid, |line| line.child(chip("Ошибка", Tone::Danger, cx)))
            .when(!invalid && form.missing, |line| {
                line.child(chip("Нужно задать", Tone::Warning, cx))
            })
            .when(!invalid && !form.missing && !raw && count > 0, |line| {
                line.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("Задано {count}")),
                )
            });
        let changed = if raw {
            self.draft.module_config(MODEL_SLOT, id) != self.baseline.module_config(MODEL_SLOT, id)
        } else {
            form.changed
        };
        let header = disclosure(
            hashed_id("provider-details", &key),
            open,
            label,
            changed,
            Self::toggler(key.clone(), cx),
            cx,
        );
        let content = self.reveal(&key, cx, || {
            let mut rows = vec![self.provider_tools(id, cx)];
            if raw {
                rows.push(self.params_body(MODEL_SLOT, id, true, cx));
            } else {
                for section in field_sections(form.controls) {
                    let mut advanced = section.fields.into_iter().filter(|field| field.advanced).peekable();
                    if advanced.peek().is_none() {
                        continue;
                    }
                    if let Some(metadata) = section.metadata {
                        rows.push(super::group::section_heading(metadata, cx));
                    }
                    rows.extend(advanced.map(|field| {
                        self.render_field(&FieldPath::new(MODEL_SLOT, id, &field.key), field, cx)
                    }));
                }
                if form.extra > 0 {
                    rows.push(note(
                        "Параметры вне схемы сохраняются вместе с профилем. Изменить их можно в JSON.",
                        cx,
                    ).into_any_element());
                }
            }
            nested(v_flex().children(rows.into_iter().map(|row| card_cell(row, true, cx))))
                .into_any_element()
        });
        nested_group(header, content, cx)
    }

    fn preset_menu(&self, id: &str, cx: &Context<Self>) -> AnyElement {
        let view = cx.weak_entity();
        let provider = id.to_owned();
        let revision = self.profile_revision;
        crate::ui::context::menu_button(
            hashed_id("provider-actions", &id),
            kit::button(hashed_id("provider-more", &id))
                .icon(Lucide::Ellipsis)
                .quiet(cx)
                .small()
                .hint("Действия с подключением", cx),
            false,
            move |mut menu, _, cx| {
                let Some(owner) = view.upgrade() else {
                    return menu;
                };
                let settings = owner.read(cx);
                if settings.profile_revision != revision {
                    return menu;
                }
                if let Some(path) = settings.snapshot().and_then(|s| s.target_path.clone()) {
                    menu = menu.item(PopupMenuItem::new("Открыть файл профиля").on_click(
                        move |_, _, cx| cx.open_with_system(std::path::Path::new(&path)),
                    ));
                }
                let mut users = settings.provider_models(&provider);
                let first = users.next();
                if let Some(name) = first {
                    let remaining = users.count();
                    let usage = if remaining == 0 {
                        format!(
                            "Использует модель «{}»",
                            crate::ui::format::clip_slice(name, 32)
                        )
                    } else {
                        format!("Подключено моделей · {}", remaining + 1)
                    };
                    menu = menu.label(usage);
                }
                let disabled = first.is_some()
                    || !settings.catalog_idle()
                    || settings.profile_blocked().is_some();
                let (view, provider) = (view.clone(), provider.clone());
                menu.item(
                    PopupMenuItem::new("Удалить подключение")
                        .disabled(disabled)
                        .on_click(move |_, window, cx| {
                            let _ = view.update(cx, |settings, cx| {
                                if settings.profile_revision == revision {
                                    settings.confirm_provider_removal(&provider, window, cx);
                                }
                            });
                        }),
                )
            },
        )
        .into_any_element()
    }

    fn provider_tools(&self, id: &str, cx: &Context<Self>) -> AnyElement {
        let usage = self.provider_usage(
            id,
            "Используется в моделях ",
            ". Выберите для них другое подключение.",
        );
        let blocked = self.profile_blocked();
        let used = usage.is_some();
        let hint = usage.unwrap_or_else(|| {
            blocked
                .unwrap_or("Удалить подключение из профиля")
                .to_owned()
        });
        let owned = id.to_owned();
        let remove = kit::button(hashed_id("provider-remove", &id))
            .faded_label("Удалить")
            .settings_control(cx)
            .xsmall()
            .disabled(used || !self.catalog_idle() || blocked.is_some())
            .hint(&hint, cx)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.confirm_provider_removal(&owned, window, cx);
            }));
        h_flex()
            .px_4()
            .py_2()
            .flex_wrap()
            .justify_between()
            .gap_2()
            .children(self.mode_switch(MODEL_SLOT, id, cx))
            .child(remove)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests;
