//! Parameter rows of one object level, and an object field shown as a
//! foldable group of such rows.

use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use proteus_contracts::domain::{ConfigField, ConfigSection};
use serde_json::Value;

use super::SettingsView;
use super::fields::label as field_label;
use super::widgets::{
    changed_dot, described, disclosure, hashed_id, nested, nested_group, note, reset_mark,
};
use crate::settings::{FieldPath, field_sections, section_scope};
use crate::ui::kit::{self, RowRule as _};

/// Compare against the full schema, including declarations and hidden fields.
pub(super) fn extra_keys<'a>(
    fields: &'a [ConfigField],
    object: Option<&'a Value>,
) -> impl Iterator<Item = &'a str> {
    object
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|object| object.keys())
        .filter(move |key| !fields.iter().any(|field| &field.key == *key))
        .map(String::as_str)
}

// A directly visible singleton needs a section caption only for extra context.
fn adds_context(section: &str, field: &str) -> bool {
    let section = section.trim();
    !section.is_empty() && section != field.trim()
}

pub(super) fn section_heading(metadata: &ConfigSection, cx: &App) -> AnyElement {
    v_flex()
        .px_4()
        .pt_4()
        .pb_2()
        .gap_1()
        .child(
            div()
                .text_sm()
                .font_semibold()
                .child(metadata.title.clone()),
        )
        .children((!metadata.description.is_empty()).then(|| {
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(metadata.description.clone())
        }))
        .into_any_element()
}

impl SettingsView {
    /// Rows of `fields` living in `object`: ordinary fields, advanced ones
    /// folded, then a note on keys the schema does not describe.
    pub(super) fn field_rows(
        &self,
        fields: &[ConfigField],
        path_of: impl Fn(&str) -> FieldPath,
        object: Option<&Value>,
        scope: &str,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let render = |field: &ConfigField| self.render_field(&path_of(&field.key), field, cx);
        let mut rows = Vec::new();
        for mut section in field_sections(fields) {
            if let Some(metadata) = section.metadata
                && (section.fields.iter().any(|field| !field.advanced)
                    || matches!(section.fields.as_slice(), [field]
                        if adds_context(&metadata.title, &field.title)
                            || adds_context(&metadata.description, &field.description)))
            {
                rows.push(section_heading(metadata, cx));
                // The visible heading owns the caption, not the disclosure below it.
                section.metadata = None;
            }
            // Emit ordinary fields directly and keep the rest in declaration order.
            let fields = &mut section.fields;
            rows.extend(fields.extract_if(.., |field| !field.advanced).map(render));
            match fields.as_slice() {
                [] => {}
                [field] => rows.push(render(field)),
                [first, ..] => rows.push(self.advanced_group(
                    format!("advanced:{}", section_scope(scope, first)),
                    fields,
                    section.metadata,
                    &path_of,
                    cx,
                )),
            }
        }
        let extra: Vec<_> = extra_keys(fields, object).collect();
        if !extra.is_empty() {
            rows.push(note(format!(
                "Дополнительные параметры: {}. Они сохраняются вместе с профилем; изменить их можно в JSON.",
                extra.join(", ")
            ), cx).into_any_element());
        }
        rows
    }

    fn advanced_group(
        &self,
        key: String,
        fields: &[&ConfigField],
        metadata: Option<&ConfigSection>,
        path_of: &impl Fn(&str) -> FieldPath,
        cx: &Context<Self>,
    ) -> AnyElement {
        let open = self.is_open(&key);
        let changed = fields.iter().any(|field| {
            let path = path_of(&field.key);
            self.draft.value(&path) != self.baseline.value(&path)
        });
        // The divider belongs to the revealed rows, not the closed header.
        let content = self.reveal(&key, cx, || {
            nested(
                v_flex()
                    .children(
                        metadata
                            .filter(|section| !section.description.is_empty())
                            .map(|section| note(section.description.clone(), cx)),
                    )
                    .children(fields.iter().map(|field| {
                        div()
                            .row_rule(cx)
                            .child(self.render_field(&path_of(&field.key), field, cx))
                    })),
            )
            .into_any_element()
        });
        let title = metadata
            .map(|section| section.title.clone())
            .unwrap_or_else(|| format!("Дополнительно · {}", fields.len()));
        let label = described(
            hashed_id("params-advanced-title", &key),
            title.into(),
            metadata.map(|section| section.description.clone().into()),
            None,
            cx,
        );
        let header = disclosure(
            hashed_id("params-advanced", &key),
            open,
            label,
            changed,
            Self::toggler(key, cx),
            cx,
        );
        nested_group(header, content, cx)
    }

    /// Object field: a header that folds its nested fields and resets them
    /// all at once.
    pub(super) fn render_group(
        &self,
        path: &FieldPath,
        field: &ConfigField,
        fields: &[ConfigField],
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let scope = crate::settings::form_scope(&path.slot, &path.module, &path.keys);
        let key = format!("group:{scope}");
        let open = self.is_open(&key);
        let value = self.draft.value(path);
        let changed = value != self.baseline.value(path);
        // Invalid input leaves the parsed draft unchanged, but reset_field
        // already clears the editors of this whole group.
        let invalid = self.editors.group_error(path);
        let reset = (changed || invalid).then(|| {
            let (view, path) = (cx.weak_entity(), path.clone());
            reset_mark(
                hashed_id("group-reset", &path),
                "Вернуть сохранённые параметры",
                move |_, cx| {
                    let _ = view.update(cx, |this, cx| this.reset_field(&path, cx));
                },
                cx,
            )
        });
        let toggle = Self::toggler(key.clone(), cx);
        let header = kit::disclosure_header(
            hashed_id("group", path),
            kit::DisclosureDensity::Settings,
            cx,
        )
        .child(crate::ui::motion::chevron(
            ElementId::Name(format!("{key}-chevron").into()),
            open,
            theme.muted_foreground,
            cx,
        ))
        .child(field_label(hashed_id("group-title", path), path, field, cx))
        .children(reset)
        .when(invalid && !open, |header| {
            header.child(super::widgets::chip(
                "Ошибка",
                super::widgets::Tone::Danger,
                cx,
            ))
        })
        .children(self.required_field_hint(path, field, value, cx))
        .when(changed, |title| title.child(changed_dot(cx)))
        .on_click(move |_, _, cx| toggle(cx));
        let content = self.reveal(&key, cx, || {
            let rows = self.field_rows(fields, |key| path.child(key), value, &scope, cx);
            v_flex().children(rows).into_any_element()
        });
        nested_group(
            self.spotted(&super::spot::field(path), header, cx),
            content,
            cx,
        )
    }
}
