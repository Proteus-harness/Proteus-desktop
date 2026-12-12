// Адаптировано из Zed: crates/ui/src/components/chip.rs (compact labels).
//! Ordered string arrays. The schema owns suggestions; they do not normalize
//! existing values. Reordering uses the shared native drag list.

use std::{collections::HashMap, rc::Rc};

use gpui_kit::component::*;
use gpui_kit::*;
use proteus_contracts::domain::{ConfigField, ConfigValueSchema};
use serde_json::Value;

use super::{SettingsView, editors::TextInput};
use crate::settings::{FieldPath, choice_title};

pub(super) mod editor;
mod suggest;

#[cfg(test)]
mod tests;

pub(super) fn is_tag_field(field: &ConfigField) -> bool {
    match &field.value {
        ConfigValueSchema::Array { items } => match items.as_ref() {
            ConfigValueSchema::String {
                multiline: false,
                secret: false,
            } => true,
            ConfigValueSchema::Enum { options } => {
                options.iter().all(|option| option.value.is_string())
            }
            _ => false,
        },
        _ => false,
    }
}

fn array(value: Option<&Value>) -> Option<&[Value]> {
    match value {
        None => Some(&[]),
        Some(Value::Array(values)) => Some(values),
        _ => None,
    }
}

fn tag_label(field: &ConfigField, value: &Value) -> String {
    if value.is_string()
        && let ConfigValueSchema::Array { items } = &field.value
        && let ConfigValueSchema::Enum { options } = items.as_ref()
        && let Some(title) = choice_title(options, value)
    {
        return title.to_owned();
    }
    match value {
        Value::String(text) if !text.is_empty() => text.clone(),
        Value::String(_) => "\"\"".into(),
        _ => format!("JSON: {value}"),
    }
}

/// Occurrence identities keep duplicates independently removable, and retain
/// focus when a different value moves. Identical occurrences are equivalent.
fn item_ids(values: &[Value]) -> Vec<SharedString> {
    use std::fmt::Write as _;

    // Count strings by borrowed text. Other saved JSON must stay distinct
    // from strings containing the same spelling (e.g. 7 and "7").
    let mut strings = HashMap::<&str, usize>::new();
    let mut others = HashMap::<Box<str>, usize>::new();
    values
        .iter()
        .map(|value| {
            let mut id = value.to_string();
            let occurrence = match value.as_str() {
                Some(text) => strings.entry(text).or_default(),
                None => others.entry(id.as_str().into()).or_default(),
            };
            write!(&mut id, ":{}", *occurrence).expect("writing to String cannot fail");
            *occurrence += 1;
            id.into()
        })
        .collect()
}

#[derive(Clone, Debug)]
pub(super) enum Edit {
    Add(Value),
    AddSuggestion(String),
    Remove(usize),
    MoveBefore { from: usize, before: Option<usize> },
}

pub(super) fn edited(values: &[Value], edit: Edit) -> Option<Vec<Value>> {
    let append = |value| {
        values
            .iter()
            .cloned()
            .chain(std::iter::once(value))
            .collect()
    };
    match edit {
        Edit::Add(value) if value.is_string() => Some(append(value)),
        Edit::AddSuggestion(value)
            if !values
                .iter()
                .any(|item| item.as_str() == Some(value.as_str())) =>
        {
            Some(append(Value::String(value)))
        }
        Edit::Remove(index) if index < values.len() => {
            Some([&values[..index], &values[index + 1..]].concat())
        }
        Edit::MoveBefore { from, before }
            if from < values.len() && before.is_none_or(|index| index < values.len()) =>
        {
            let before = before.unwrap_or(values.len());
            let to = if from < before { before - 1 } else { before };
            let span = from.min(to)..=from.max(to);
            // Rotating equal occurrences changes no persisted value.
            if values[span.clone()]
                .windows(2)
                .all(|pair| pair[0] == pair[1])
            {
                return None;
            }
            let mut next = values.to_vec();
            if from < to {
                next[span].rotate_left(1);
            } else {
                next[span].rotate_right(1);
            }
            Some(next)
        }
        _ => None,
    }
}

fn added_value(field: &ConfigField, text: &str) -> Option<Value> {
    if text.is_empty() {
        return None;
    }
    if let ConfigValueSchema::Array { items } = &field.value
        && let ConfigValueSchema::Enum { options } = items.as_ref()
    {
        if let Some(value) = options
            .iter()
            .find(|option| option.value.as_str() == Some(text))
            .or_else(|| options.iter().find(|option| option.title == text))
            .map(|option| option.value.clone())
        {
            return Some(value);
        }
    }
    Some(Value::String(text.into()))
}

impl SettingsView {
    pub(super) fn tag_revision(&self) -> (u64, u64) {
        (self.profile_revision, self.edit_revision)
    }

    fn apply_tag_edit(
        &mut self,
        path: &FieldPath,
        field: &ConfigField,
        expected: &[Value],
        edit: Edit,
        cx: &mut Context<Self>,
    ) -> bool {
        if !is_tag_field(field) || !self.snapshot().is_some_and(|snapshot| snapshot.writable) {
            return false;
        }
        let current = self.draft.value(path).or(field.default.as_ref());
        let Some(current) = array(current).filter(|current| *current == expected) else {
            return false;
        };
        let Some(next) = edited(current, edit) else {
            return false;
        };
        self.edit_field(path, Some(Value::Array(next)), field.default.as_ref(), cx);
        true
    }

    pub(super) fn add_string_tag(
        &mut self,
        path: &FieldPath,
        field: &ConfigField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(TextInput::Line(input)) = self
            .editors
            .fields
            .get(path)
            .map(|field| field.input.clone())
        else {
            return;
        };
        let text = input.read(cx).value();
        let Some(value) = added_value(field, &text) else {
            return;
        };
        let expected =
            array(self.draft.value(path).or(field.default.as_ref())).map(<[Value]>::to_vec);
        if let Some(expected) = expected
            && self.apply_tag_edit(path, field, &expected, Edit::Add(value), cx)
        {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    pub(super) fn string_tags(
        &self,
        path: &FieldPath,
        field: &ConfigField,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(values) = array(self.draft.value(path).or(field.default.as_ref())) else {
            return div()
                .text_sm()
                .text_color(crate::ui::theme::warning_text(cx.theme()))
                .child("Здесь сохранён не список. Проверьте значение в JSON.")
                .into_any_element();
        };
        let Some(TextInput::Line(input)) = self
            .editors
            .fields
            .get(path)
            .filter(|_| self.snapshot().is_some_and(|snapshot| snapshot.writable))
            .map(|editor| &editor.input)
        else {
            return editor::read_only(field, values, cx);
        };
        let path = path.clone();
        let view = cx.weak_entity();
        let revision = self.tag_revision();
        editor::render(
            Rc::new(editor::TagEditor {
                key: format!("schema:{path:?}"),
                values: values.to_vec(),
                field: field.clone(),
                input: Some(input.clone()),
                revision,
                apply: Rc::new(move |field, expected, edit, cx| {
                    view.update(cx, |this, cx| {
                        this.tag_revision() == revision
                            && this.apply_tag_edit(&path, field, expected, edit, cx)
                    })
                    .unwrap_or(false)
                }),
            }),
            self.snapshot(),
            cx,
        )
    }
}
