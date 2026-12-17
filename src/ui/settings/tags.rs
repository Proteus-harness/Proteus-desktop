// Адаптировано из Zed: crates/ui/src/components/chip.rs (compact labels).
//! Ordered string arrays. The schema owns suggestions; they do not normalize
//! existing values. Reordering uses the shared native drag list.

use std::{collections::HashMap, rc::Rc};

use gpui_kit::component::*;
use gpui_kit::*;
use proteus_contracts::domain::{ConfigChoice, ConfigField};
use serde_json::Value;

use super::{SettingsView, editors::TextInput};
use crate::settings::{FieldKind, FieldPath, choice_title, field_kind};

pub(super) mod editor;
mod suggest;

#[cfg(test)]
mod tests;

fn tag_options(field: &ConfigField) -> &[ConfigChoice] {
    match field_kind(field) {
        FieldKind::MultiChoice(options) => options,
        _ => &[],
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
        && let Some(title) = choice_title(tag_options(field), value)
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
    edited_items(values, edit, Value::as_str, Value::String)
}

pub(super) fn edited_strings(values: &[String], edit: Edit) -> Option<Vec<String>> {
    edited_items(values, edit, |value| Some(value.as_str()), |value| value)
}

fn edited_items<T: Clone + PartialEq>(
    values: &[T],
    edit: Edit,
    as_str: impl Fn(&T) -> Option<&str>,
    string: impl Fn(String) -> T,
) -> Option<Vec<T>> {
    let append = |value| {
        values
            .iter()
            .cloned()
            .chain(std::iter::once(value))
            .collect()
    };
    match edit {
        Edit::Add(Value::String(value)) => Some(append(string(value))),
        Edit::AddSuggestion(value)
            if !values
                .iter()
                .any(|item| as_str(item) == Some(value.as_str())) =>
        {
            Some(append(string(value)))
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
    let options = tag_options(field);
    Some(
        options
            .iter()
            .find(|option| option.value.as_str() == Some(text))
            .or_else(|| options.iter().find(|option| option.title == text))
            .map_or_else(|| Value::String(text.into()), |option| option.value.clone()),
    )
}

impl SettingsView {
    fn apply_tag_edit(
        &mut self,
        path: &FieldPath,
        field: &ConfigField,
        expected: Option<&[Value]>,
        edit: Edit,
        cx: &mut Context<Self>,
    ) -> bool {
        if !field_kind(field).is_tag_list()
            || !self.snapshot().is_some_and(|snapshot| snapshot.writable)
        {
            return false;
        }
        let current = self.draft.value(path).or(field.default.as_ref());
        let Some(current) = array(current) else {
            return false;
        };
        if expected.is_some_and(|old| old != current) {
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
        // Enter appends to the live draft; only retained controls have a snapshot to check.
        if self.apply_tag_edit(path, field, None, Edit::Add(value), cx) {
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
        let revision = self.draft_revision();
        editor::render(
            Rc::new(editor::TagEditor {
                key: format!("schema:{path:?}"),
                values: values.to_vec(),
                field: field.clone(),
                input: Some(input.clone()),
                revision,
                apply: Rc::new(move |field, expected, edit, cx| {
                    view.update(cx, |this, cx| {
                        this.draft_revision() == revision
                            && this.apply_tag_edit(&path, field, Some(expected), edit, cx)
                    })
                    .unwrap_or(false)
                }),
            }),
            self.snapshot(),
            cx,
        )
    }
}
