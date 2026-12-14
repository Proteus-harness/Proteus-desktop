//! Parameters of one module: a form generated from its `config_schema`
//! or the raw JSON object.

use crate::ui::kit::ButtonLabel as _;
use std::path::Path;

use gpui_kit::component::*;
use gpui_kit::*;

use super::SettingsView;
use super::editors::{ParameterMode, form_fields, module_key};
use super::widgets::{MenuOption, card, card_cell, hashed_id, section, select_menu};
use crate::settings::FieldPath;
use crate::settings::catalog::{editable_params, module_info};
use crate::ui::kit;
use crate::ui::kit::Hint as _;
use proteus_contracts::domain::ModuleConfigSchema;

impl SettingsView {
    pub(super) fn parameter_schema(&self, slot: &str, module: &str) -> Option<&ModuleConfigSchema> {
        module_info(self.snapshot()?, slot, module)?.schema
    }

    /// Parameters as a titled section of a page.
    pub(super) fn params_section(
        &self,
        slot: &str,
        module: &str,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        self.params_section_named(slot, module, "Параметры", cx)
    }

    pub(super) fn params_section_named(
        &self,
        slot: &str,
        module: &str,
        title: &str,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let schema = self.parameter_schema(slot, module);
        if !editable_params(schema, self.draft.module_config(slot, module)) {
            return None;
        }
        Some(
            section(
                title.to_owned(),
                None,
                self.mode_switch(slot, module, cx),
                self.params_body(slot, module, false, cx),
                cx,
            )
            .into_any_element(),
        )
    }

    /// Parameters nested in a card row (hooks, plugin exports): a mode
    /// switch on top and the editor below.
    pub(super) fn params_nested(&self, slot: &str, module: &str, cx: &Context<Self>) -> AnyElement {
        v_flex()
            .pb_3()
            .gap_2()
            .child(
                h_flex()
                    .px_4()
                    .justify_end()
                    .children(self.mode_switch(slot, module, cx)),
            )
            .child(self.params_body(slot, module, true, cx))
            .into_any_element()
    }

    /// Opening the profile file and switching between the form and JSON.
    pub(super) fn mode_switch(
        &self,
        slot: &str,
        module: &str,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let snapshot = self.snapshot()?;
        let file = snapshot.target_path.clone().map(|path| {
            kit::button(hashed_id("params-file", &(slot, module)))
                .faded_label("Файл профиля")
                .settings_control(cx)
                .xsmall()
                .hint(
                    &format!("Открыть [module_config.{slot}.{module}] в {path}"),
                    cx,
                )
                .on_click(move |_, _, cx| cx.open_with_system(Path::new(&path)))
        });
        let mode = self
            .parameter_schema(slot, module)
            .and_then(form_fields)
            .map(|_| {
                let json = self.json.contains(&module_key(slot, module));
                let (slot, module) = (slot.to_string(), module.to_string());
                let id = hashed_id("params-mode", &(&slot, &module));
                if !json && self.editors.form_error(&slot, &module) {
                    let view = cx.weak_entity();
                    let page = self.page.clone();
                    let profile_revision = self.profile_revision;
                    let edit_revision = self.edit_revision;
                    return select_menu(
                        id,
                        "JSON…",
                        vec![MenuOption {
                            label: "Отбросить ввод с ошибками и открыть JSON".into(),
                            value: (),
                            checked: false,
                        }],
                        move |(), cx| {
                            let _ = view.update(cx, |this, cx| {
                                // A retained menu can still report a click after navigation
                                // or after an edit the user has not agreed to discard.
                                if this.page != page
                                    || this.profile_revision != profile_revision
                                    || this.edit_revision != edit_revision
                                    || !this.editors.form_error(&slot, &module)
                                {
                                    return;
                                }
                                this.switch_mode(
                                    &slot,
                                    &module,
                                    ParameterMode::DiscardInvalidFormAndOpenJson,
                                    cx,
                                )
                            });
                        },
                    );
                }
                let target = if json {
                    ParameterMode::Form
                } else {
                    ParameterMode::Json
                };
                kit::button(id)
                    .faded_label(if json { "Форма" } else { "JSON" })
                    .settings_control(cx)
                    .xsmall()
                    .disabled(json && self.json_error(&slot, &module))
                    .hint(
                        if json {
                            "Вернуться к форме"
                        } else {
                            "Править как JSON"
                        },
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.switch_mode(&slot, &module, target, cx)
                    }))
                    .into_any_element()
            });
        (file.is_some() || mode.is_some()).then(|| {
            h_flex()
                .gap_1()
                .children(file)
                .children(mode)
                .into_any_element()
        })
    }

    pub(super) fn params_body(
        &self,
        slot: &str,
        module: &str,
        embedded: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let Some(snapshot) = self.snapshot() else {
            return div().into_any_element();
        };
        let schema = module_info(snapshot, slot, module).and_then(|info| info.schema);
        let key = module_key(slot, module);
        let Some(fields) = schema
            .filter(|_| !self.json.contains(&key))
            .and_then(form_fields)
        else {
            let field = self.editors.json.get(&key);
            let hint = schema
                .is_none()
                .then_some("Описание параметров недоступно. Настройки можно изменить в JSON.");
            let editor = v_flex()
                .gap_1p5()
                .px(if embedded { rems(1.) } else { rems(0.) })
                .children(field.map(|field| self.text_area(&field.input, cx)))
                .children(field.and_then(|field| field.error.clone()).map(|error| {
                    div()
                        .text_xs()
                        .text_color(crate::ui::theme::danger_text(&theme))
                        .child(error)
                }))
                .children(hint.map(|hint| {
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(hint)
                }));
            return self.spotted(&super::spot::params_json(slot, module), editor, cx);
        };
        let rows = self.field_rows(
            fields,
            |key| FieldPath::new(slot, module, key),
            self.draft.module_config(slot, module),
            &crate::settings::form_scope(slot, module, &[]),
            cx,
        );
        if embedded {
            v_flex()
                .children(rows.into_iter().map(|row| card_cell(row, false, cx)))
                .into_any_element()
        } else {
            card(rows, cx)
        }
    }
}
