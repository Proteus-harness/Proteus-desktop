//! Rows for module `config_schema` fields.

use std::{cell::LazyCell, collections::HashSet, rc::Rc};

use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use proteus_contracts::domain::{ConfigChoice, ConfigField, ConfigValueSchema};
use serde_json::Value;

use super::SettingsView;
use super::widgets::{
    MenuOption, Tone, changed_dot, chip, described, hashed_id, reset_mark, select_menu,
};
use crate::settings::catalog::module_info;
use crate::settings::{FieldKind, FieldPath, TextFormat, choice_title, field_kind};
use crate::ui::kit::{self, RowFit};

#[cfg(test)]
#[path = "audit_tests/field_edits.rs"]
mod audit_tests;

pub(super) fn label(id: ElementId, path: &FieldPath, field: &ConfigField, cx: &App) -> AnyElement {
    described(
        id,
        field.title.clone().into(),
        Some(field.description.clone().into()),
        Some(path.dotted().into()),
        cx,
    )
}

/// Retained handlers share the address, not a copy of the draft or schema.
struct FieldSpec {
    path: FieldPath,
    view: WeakEntity<SettingsView>,
}

impl FieldSpec {
    /// Stores an effective value while preserving the saved representation
    /// when the control returns to its original value.
    fn set(&self, value: Option<Value>, default: Option<&Value>, cx: &mut App) {
        let _ = self.view.update(cx, |this, cx| {
            this.edit_field(&self.path, value, default, cx)
        });
    }

    fn set_choice(
        &self,
        options: &[Value],
        default: Option<&Value>,
        index: usize,
        checked: bool,
        cx: &mut App,
    ) {
        let _ = self.view.update(cx, |this, cx| {
            // Several retained checkboxes can report changes before a redraw.
            // Keep the other selections from the live draft, not this frame.
            let selected = this
                .draft
                .value(&self.path)
                .or(default)
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let next = options
                .iter()
                .filter(|option| {
                    if **option == options[index] {
                        checked
                    } else {
                        selected.contains(option)
                    }
                })
                .cloned()
                .collect();
            let saved = this.baseline.value(&self.path).or(default);
            this.edit_field(&self.path, Some(checkbox_value(next, saved)), default, cx);
        });
    }

    fn reset(&self, cx: &mut App) {
        let _ = self
            .view
            .update(cx, |this, cx| this.reset_field(&self.path, cx));
    }

    fn id(&self, name: &'static str) -> ElementId {
        hashed_id(name, &self.path)
    }
}

impl SettingsView {
    pub(super) fn required_field_hint(
        &self,
        path: &FieldPath,
        field: &ConfigField,
        value: Option<&Value>,
        cx: &App,
    ) -> Option<Div> {
        if value.is_some() || !field.required || field.default.is_some() {
            return None;
        }
        let mut parent = path.clone();
        parent.keys.pop();
        (parent.keys.is_empty() || self.draft.value(&parent).is_some())
            .then(|| chip("Нужно задать", Tone::Warning, cx))
    }

    pub(super) fn edit_field(
        &mut self,
        path: &FieldPath,
        value: Option<Value>,
        default: Option<&Value>,
        cx: &mut Context<Self>,
    ) {
        self.draft.edit_value(path, value, default, &self.baseline);
        self.draft_changed(cx);
    }

    pub(super) fn render_field(
        &self,
        path: &FieldPath,
        field: &ConfigField,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let kind = field_kind(field);
        let text = self.editors.fields.get(path);
        let raw = LazyCell::new(|| self.draft.value(path));
        let effective = || raw.or(field.default.as_ref());
        let spec = LazyCell::new(|| {
            Rc::new(FieldSpec {
                path: path.clone(),
                view: cx.weak_entity(),
            })
        });
        let short = matches!(
            kind,
            FieldKind::Text(TextFormat::Integer { .. } | TextFormat::Number | TextFormat::Value)
        );
        let fit = match kind {
            FieldKind::MultiChoice(_) => RowFit::Below,
            FieldKind::Text(format) if format.is_multiline() => RowFit::Below,
            FieldKind::Text(_) if !short => RowFit::Fill,
            _ => RowFit::Fixed,
        };
        let vertical = matches!(fit, RowFit::Below);
        let stretch = !matches!(fit, RowFit::Fixed);
        let control = if kind.is_tag_list() {
            self.string_tags(path, field, cx)
        } else {
            match kind {
                FieldKind::Switch => {
                    let default = field.default.clone();
                    let checked = effective().and_then(Value::as_bool).unwrap_or(false);
                    let handler = spec.clone();
                    kit::switch(spec.id("switch"))
                        .checked(checked)
                        .on_click(move |checked, _, cx| {
                            handler.set(Some(Value::Bool(*checked)), default.as_ref(), cx)
                        })
                        .into_any_element()
                }
                FieldKind::Choice(options) => choice_menu(
                    &spec,
                    options,
                    effective(),
                    !field.required && field.default.is_none(),
                ),
                FieldKind::MultiChoice(options) => {
                    multi_choice(&spec, options, effective(), field.default.as_ref())
                }
                FieldKind::Group(fields) => return self.render_group(path, field, fields, cx),
                FieldKind::Text(_) => self.text_control(text.map(|text| &text.input), short, cx),
            }
        };
        let unit = field
            .unit
            .clone()
            .filter(|unit| !unit.is_empty() && !vertical)
            .map(|unit| {
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(unit)
            });
        let error = text.and_then(|text| text.error.clone()).map(|error| {
            div()
                .text_xs()
                .text_color(crate::ui::theme::danger_text(&theme))
                .child(error)
        });
        let control = v_flex()
            .gap_1()
            .when(stretch, |column| column.w_full())
            .when(!stretch, |column| column.items_end())
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .when(vertical, |line| line.items_start())
                    .when(stretch, |line| line.w_full())
                    .child(
                        div()
                            .when(stretch, |cell| cell.flex_1().min_w_0())
                            .child(control),
                    )
                    .children(unit),
            )
            .children(error);

        let value = *raw;
        let changed = value != self.baseline.value(path);
        let reset = (changed || text.is_some_and(|editor| editor.error.is_some())).then(|| {
            let handler = spec.clone();
            reset_mark(
                spec.id("reset"),
                "Вернуть сохранённое значение",
                move |_, cx| handler.reset(cx),
                cx,
            )
        });
        let missing = self.required_field_hint(path, field, value, cx);
        let title = h_flex()
            .min_w_0()
            .gap_1()
            .items_center()
            .child(label(hashed_id("title", path), path, field, cx))
            .children(reset)
            .children(missing)
            .when(changed, |title| title.child(changed_dot(cx)));
        self.spotted(
            &super::spot::field(path),
            super::reveal::cell(cx).child(kit::settings_row(title, control, fit)),
            cx,
        )
    }
}

impl FieldSpec {
    fn select_choice(&self, value: Option<Value>, cx: &mut App) {
        let _ = self.view.update(cx, |this, cx| {
            // An open menu retains its items while the module schema can change.
            let Some(default) = this
                .snapshot()
                .and_then(|snapshot| module_info(snapshot, &self.path.slot, &self.path.module))
                .and_then(|info| info.schema)
                .and_then(|schema| choice_owner(&schema.fields, &self.path.keys, value.as_ref()))
                .map(|field| field.default.clone())
            else {
                return;
            };
            this.edit_field(&self.path, value, default.as_ref(), cx);
        });
    }
}

fn choice_owner<'a>(
    fields: &'a [ConfigField],
    keys: &[String],
    value: Option<&Value>,
) -> Option<&'a ConfigField> {
    let (key, parents) = keys.split_last()?;
    let fields = parents.iter().try_fold(fields, |fields, parent| {
        let field = fields.iter().find(|field| &field.key == parent)?;
        match &field.value {
            ConfigValueSchema::Object { fields } => Some(fields.as_slice()),
            _ => None,
        }
    })?;
    let field = fields.iter().find(|field| &field.key == key)?;
    let ConfigValueSchema::Enum { options } = &field.value else {
        return None;
    };
    match value {
        Some(value) => options.iter().any(|choice| &choice.value == value),
        None => !field.required && field.default.is_none(),
    }
    .then_some(field)
}

/// Shows the value in effect; with a module default there is nothing like
/// "default" to pick: choosing the default option drops the key.
fn choice_menu(
    spec: &Rc<FieldSpec>,
    options: &[ConfigChoice],
    value: Option<&Value>,
    clearable: bool,
) -> AnyElement {
    let label = match value {
        Some(value) => choice_title(options, value)
            .map(str::to_string)
            .unwrap_or_else(|| format!("Неизвестное значение: {value}")),
        None => "Не задано".to_string(),
    };
    let mut items = Vec::with_capacity(options.len() + 1);
    if clearable {
        items.push(MenuOption {
            label: "Не задано".into(),
            value: None,
            checked: value.is_none(),
        });
    }
    for (index, choice) in options.iter().enumerate() {
        items.push(MenuOption {
            label: choice.title.clone().into(),
            value: Some(index),
            checked: value == Some(&choice.value),
        });
    }
    let values: Vec<_> = options.iter().map(|choice| choice.value.clone()).collect();
    let handler = spec.clone();
    select_menu(spec.id("choice"), label, items, move |index, cx| {
        // Resolve the index in this menu's snapshot, never the live schema.
        // select_choice still checks the value against the current options.
        handler.select_choice(index.map(|ix| values[ix].clone()), cx)
    })
}

/// A checkbox group edits membership. Restoring its original unique members
/// also restores their saved order instead of recording an incidental sort.
fn checkbox_value(next: Vec<Value>, saved: Option<&Value>) -> Value {
    if let Some(original) = saved.and_then(Value::as_array)
        && original.len() == next.len()
        && original != &next
    {
        let mut remaining: HashSet<_> = next.iter().collect();
        if original.iter().all(|value| remaining.remove(value)) {
            return Value::Array(original.clone());
        }
    }
    Value::Array(next)
}

fn multi_choice(
    spec: &Rc<FieldSpec>,
    options: &[ConfigChoice],
    value: Option<&Value>,
    default: Option<&Value>,
) -> AnyElement {
    let selected = value
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    // All checkboxes use the same immutable inputs. Titles belong to the labels,
    // not to each retained click handler.
    let values: Vec<_> = options.iter().map(|choice| choice.value.clone()).collect();
    let inputs = Rc::new((values, default.cloned()));
    let boxes = options.iter().enumerate().map(|(ix, choice)| {
        let checked = selected.contains(&choice.value);
        let (handler, inputs) = (spec.clone(), inputs.clone());
        div().min_w_0().max_w_full().child(
            kit::checkbox(hashed_id("multi", &(&spec.path, ix)))
                .checked(checked)
                .min_w_0()
                .max_w_full()
                .label(choice.title.clone())
                .on_click(move |checked, _, cx| {
                    handler.set_choice(&inputs.0, inputs.1.as_ref(), ix, *checked, cx);
                }),
        )
    });
    h_flex()
        .flex_wrap()
        .min_w_0()
        .w_full()
        .gap_x_3()
        .gap_y_1()
        .children(boxes)
        .into_any_element()
}
