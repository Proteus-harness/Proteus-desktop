//! Text controls of the settings screen. Inputs keep their own text, so they
//! are created for the parameters visible on the current page and rebuilt
//! whenever the draft changes from outside them.

use std::{
    collections::{HashMap, hash_map::Entry},
    rc::Rc,
};

use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::*;
use gpui_kit::*;
use proteus_contracts::domain::{ConfigField, ModuleConfigSchema};
use serde_json::Value;

use super::mcp_editors::McpForm;
use super::widgets::{SHORT_INPUT_WIDTH, disclosure, hashed_id};
use super::{LoadState, SettingsView};
use crate::settings::catalog::{
    self, CONTEXT_PROVIDER_SLOT, CONTEXT_SLOT, HOOK_SLOT, MODEL_SLOT, POLICY_SLOT, PageId,
    TOOL_SLOT, editable_field, editable_fields, editable_params, module_info,
};
use crate::settings::{
    Draft, FieldKind, FieldPath, TextFormat, field_kind, format_value, parse_text,
};
use crate::ui::kit::Frame as _;
use crate::ui::{
    format::{editor_needs_preview, editor_preview},
    kit, motion, prefs,
};

/// Auto-grow still measures actual wrapped display rows. This is only an
/// upper bound, derived once from the edited value rather than usize::MAX.
pub(super) fn editor_max_rows(text: &str) -> usize {
    text.chars().count().saturating_add(1).max(2)
}

fn editor_key(input: &Entity<TextareaState>) -> String {
    format!("text-editor:{:?}", input.entity_id())
}

#[derive(Clone)]
pub(super) enum TextInput {
    Line(Entity<InputState>),
    Area(Entity<TextareaState>),
}

impl TextInput {
    /// Only ordinary value editors share the change handler. Tag inputs
    /// commit on Enter and keep their own pending text.
    pub(super) fn bind(
        text: String,
        placeholder: String,
        multiline: bool,
        masked: bool,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
        changed: impl Fn(&mut SettingsView, &str, &mut Context<SettingsView>) + 'static,
    ) -> (Self, Subscription) {
        if multiline {
            let (state, subscription) = Self::area(text, placeholder, window, cx, changed);
            (Self::Area(state), subscription)
        } else {
            let (state, subscription) = Self::line(text, placeholder, masked, window, cx, changed);
            (Self::Line(state), subscription)
        }
    }

    pub(super) fn line(
        text: String,
        placeholder: impl Into<SharedString>,
        masked: bool,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
        changed: impl Fn(&mut SettingsView, &str, &mut Context<SettingsView>) + 'static,
    ) -> (Entity<InputState>, Subscription) {
        let state = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .masked(masked)
                .default_value(text)
        });
        let subscription = cx.subscribe_in(&state, window, move |this, state, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                let text = state.read(cx).value();
                changed(this, &text, cx);
            }
        });
        (state, subscription)
    }

    pub(super) fn area(
        text: String,
        placeholder: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
        changed: impl Fn(&mut SettingsView, &str, &mut Context<SettingsView>) + 'static,
    ) -> (Entity<TextareaState>, Subscription) {
        let state = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, editor_max_rows(&text))
                .placeholder(placeholder)
                .default_value(text)
        });
        let subscription = cx.subscribe_in(&state, window, move |this, state, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                let text = state.read(cx).value();
                this.grow_editor(state, cx);
                changed(this, &text, cx);
            }
        });
        (state, subscription)
    }
}

/// An acknowledgement updates mounted backing. Refresh only untouched buffers in
/// prepare; an intervening edit cancels the pending refresh.
#[derive(Default)]
pub(super) struct EditorRevision {
    last_edit: u64,
    refresh: bool,
}

impl EditorRevision {
    pub(super) fn edited(&mut self, revision: u64) {
        self.last_edit = revision;
        self.refresh = false;
    }

    pub(super) fn registered(&mut self, submitted: u64, changed: bool) {
        self.refresh |= changed && self.last_edit <= submitted;
    }

    pub(super) fn edited_after(&self, revision: u64) -> bool {
        self.last_edit > revision
    }

    pub(super) fn needs_refresh(&self) -> bool {
        self.refresh
    }
}

pub(super) struct TextField {
    pub input: TextInput,
    pub error: Option<SharedString>,
    pub revision: EditorRevision,
    /// Tag search is raw pending input, not the array's rendered value.
    pending_only: bool,
    default: Option<Rc<Value>>,
    _subscription: Subscription,
}

impl TextField {
    fn needs_refresh(&self, inherits_default: bool, default: Option<&Value>) -> bool {
        self.revision.needs_refresh()
            || (inherits_default
                && self.revision.last_edit == 0
                && self.default.as_deref() != default)
    }
}

fn text_default(field: &ConfigField) -> Option<&Value> {
    field.default.as_ref().filter(|default| !default.is_null())
}

pub(super) struct JsonField {
    pub input: Entity<TextareaState>,
    pub error: Option<SharedString>,
    pub revision: EditorRevision,
    _subscription: Subscription,
}

pub(super) type ModuleKey = (String, String);

#[derive(Default)]
pub(super) struct Editors {
    pub modes: super::mode_editors::ModeEditors,
    pub models: super::model_editors::ModelEditors,
    pub fields: HashMap<FieldPath, TextField>,
    pub json: HashMap<ModuleKey, JsonField>,
    /// Forms keyed by their local MCP row identity, not a mutable position.
    pub mcp: HashMap<super::mcp_rows::Id, McpForm>,
}

impl Editors {
    pub(super) fn registered(
        &mut self,
        previous: &crate::settings::Draft,
        current: &crate::settings::Draft,
        submitted: u64,
        keep_invalid_model: bool,
    ) -> bool {
        for (path, field) in &mut self.fields {
            if !field.pending_only {
                field
                    .revision
                    .registered(submitted, previous.value(path) != current.value(path));
            }
        }
        for ((slot, module), field) in &mut self.json {
            field.revision.registered(
                submitted,
                previous.module_config(slot, module) != current.module_config(slot, module),
            );
        }
        self.modes.registered(previous, current, submitted);
        self.models
            .registered(previous, current, submitted, keep_invalid_model)
    }

    pub fn has_errors(&self) -> bool {
        self.models.has_errors()
            || self.invalid_parameter_slots().next().is_some()
            || self.mcp.values().any(McpForm::has_errors)
    }

    pub(super) fn form_error(&self, slot: &str, module: &str) -> bool {
        self.invalid_text_paths()
            .any(|path| path.slot == slot && path.module == module)
    }

    pub(super) fn group_error(&self, prefix: &FieldPath) -> bool {
        self.invalid_text_paths()
            .any(|path| path.starts_with(prefix))
    }

    /// Raw invalid input has an owner even when no value reached the draft.
    pub(super) fn invalid_parameter_slots(&self) -> impl Iterator<Item = &str> {
        self.invalid_text_paths()
            .map(|path| path.slot.as_str())
            .chain(
                self.json.iter().filter_map(|((slot, _), field)| {
                    field.error.is_some().then_some(slot.as_str())
                }),
            )
    }

    fn invalid_text_paths(&self) -> impl Iterator<Item = &FieldPath> {
        self.fields
            .iter()
            .filter_map(|(path, field)| field.error.is_some().then_some(path))
    }

    fn forget_form(&mut self, slot: &str, module: &str) {
        self.fields
            .retain(|path, _| path.slot != slot || path.module != module);
    }
}

#[derive(Clone, Copy)]
pub(super) enum ParameterMode {
    Form,
    Json,
    DiscardInvalidFormAndOpenJson,
}

pub(super) fn module_key(slot: &str, module: &str) -> ModuleKey {
    (slot.to_string(), module.to_string())
}

impl SettingsView {
    pub(super) fn text_control(
        &self,
        input: Option<&TextInput>,
        short: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        match input {
            Some(TextInput::Line(state)) => {
                let input = kit::input(state).small();
                if short {
                    input.w(prefs::scaled(SHORT_INPUT_WIDTH))
                } else {
                    input.w_full()
                }
                .into_any_element()
            }
            Some(TextInput::Area(state)) => self.text_area(state, cx),
            None => div().into_any_element(),
        }
    }

    /// Short values remain directly editable. Long values have a bounded
    /// preview and the common animated disclosure; the same editor entity
    /// retains selection, invalid edits and focus across toggles.
    pub(super) fn text_area(
        &self,
        input: &Entity<TextareaState>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(preview) = editor_preview(input.read(cx).text()) else {
            return Self::text_keys(kit::textarea(input, cx).small().w_full());
        };
        let key = editor_key(input);
        let open = self.is_open(&key);
        let motion_key = super::reveal_key(&key);
        let preview = div()
            .px_2()
            .py_1()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(preview);
        // Closed fields never mount or lay out a second hidden full editor.
        let body = if open || motion::moving(&motion_key, open, cx) {
            motion::preview_reveal(
                motion_key,
                open,
                cx,
                || preview,
                || {
                    div()
                        .p(cx.theme().radius)
                        .child(Self::text_keys(kit::textarea(input, cx).small().w_full()))
                        .into_any_element()
                },
            )
        } else {
            preview.into_any_element()
        };
        kit::surface(
            v_flex()
                .min_w_0()
                .disclosure_frame(cx)
                .m_2()
                .child(disclosure(
                    hashed_id("text-editor-toggle", &key),
                    open,
                    if open {
                        "Свернуть"
                    } else {
                        "Развернуть для редактирования"
                    },
                    false,
                    Self::toggler(key, cx),
                    cx,
                ))
                .child(body),
            cx,
        )
    }

    /// A growing edit stays mounted when it first crosses the preview limit.
    pub(super) fn grow_editor(&mut self, input: &Entity<TextareaState>, cx: &mut Context<Self>) {
        let long = input.update(cx, |state, cx| {
            let text = state.text();
            let long = editor_needs_preview(text);
            let max_rows = text.len_chars().saturating_add(1).max(2);
            state.set_auto_grow(2, max_rows, cx);
            long
        });
        if long {
            self.open.insert(editor_key(input));
        }
    }

    /// Modules whose parameter editors the current page can show.
    fn visible_modules(&self) -> Vec<ModuleKey> {
        let Some(snapshot) = self.snapshot() else {
            return Vec::new();
        };
        match &self.page {
            PageId::Providers => self
                .selected_provider()
                .into_iter()
                .map(|id| module_key(MODEL_SLOT, id))
                .collect(),
            PageId::Modes if self.is_open(super::slots::POLICY_RULES) => {
                catalog::selected_module(snapshot, &self.draft, POLICY_SLOT)
                    .map(|module| module_key(POLICY_SLOT, module))
                    .into_iter()
                    .collect()
            }
            PageId::Slot(slot) => catalog::selected_module(snapshot, &self.draft, slot)
                .map(|module| module_key(slot, module))
                .into_iter()
                .chain(
                    catalog::exports(snapshot, CONTEXT_PROVIDER_SLOT)
                        .filter(|_| slot == CONTEXT_SLOT)
                        .map(|(_, export)| module_key(&export.slot, &export.id)),
                )
                .collect(),
            PageId::Hooks => snapshot
                .hook_modules
                .iter()
                .map(|module| module_key(HOOK_SLOT, &module.id))
                .chain(
                    catalog::exports(snapshot, HOOK_SLOT)
                        .map(|(_, export)| module_key(HOOK_SLOT, &export.id)),
                )
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect(),
            PageId::Tools => snapshot
                .plugins
                .iter()
                .flat_map(|plugin| &plugin.exports)
                .filter(|export| export.slot == TOOL_SLOT)
                .map(|export| module_key(&export.slot, &export.id))
                .collect(),
            _ => Vec::new(),
        }
    }

    pub(super) fn is_json(&self, slot: &str, module: &str) -> bool {
        self.json.contains(&module_key(slot, module))
            || self
                .parameter_schema(slot, module)
                .and_then(form_fields)
                .is_none()
    }

    pub(super) fn prepare_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prepare_provider_auth(cx);
        if self.page == PageId::Modes {
            self.prepare_mode_editors(window, cx);
        }
        if self.page == PageId::Models {
            self.prepare_model_editors(window, cx);
        }
        if self.page == PageId::Mcp {
            self.prepare_mcp_forms(window, cx);
        }
        for key in self.visible_modules() {
            let (slot, module) = &key;
            let LoadState::Ready(snapshot) = &self.state else {
                continue;
            };
            let form = module_info(snapshot, slot, module)
                .and_then(|info| info.schema)
                .and_then(form_fields);
            let Some(fields) = form.filter(|_| !self.json.contains(&key)) else {
                if form.is_some() || editable_params(None, self.draft.module_config(slot, module)) {
                    self.ensure_json(slot, module, window, cx);
                }
                continue;
            };
            let mut prepare = |path, format, field, tags: bool| {
                let inherits_default = !tags && self.draft.value(&path).is_none();
                let entry = self.editors.fields.entry(path);
                if matches!(&entry, Entry::Occupied(entry)
                    if !entry.get().needs_refresh(inherits_default, text_default(field)))
                {
                    return;
                }
                let field =
                    Self::create_field(&self.draft, entry.key(), field, format, tags, window, cx);
                entry.insert_entry(field);
            };
            for field in fields {
                text_leaves(
                    FieldPath::new(slot, module, &field.key),
                    field,
                    &mut prepare,
                );
            }
        }
    }

    fn create_field(
        draft: &Draft,
        path: &FieldPath,
        field: &ConfigField,
        format: TextFormat,
        tags: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> TextField {
        let key = path.clone();
        let default = if tags {
            None
        } else {
            text_default(field).cloned().map(Rc::new)
        };
        let (input, subscription) = if tags {
            let field = field.clone();
            let state = cx
                .new(|cx| InputState::new(window, cx).placeholder("Добавить или найти значение…"));
            let subscription = cx.subscribe_in(
                &state,
                window,
                move |this, _state, event, window, cx| match event {
                    InputEvent::Change => {
                        if let Some(field) = this.editors.fields.get_mut(&key) {
                            field.error = None;
                            field.revision.edited(this.edit_revision.wrapping_add(1));
                        }
                        this.draft_changed(cx);
                    }
                    InputEvent::PressEnter { .. } => {
                        this.add_string_tag(&key, &field, window, cx);
                    }
                    _ => {}
                },
            );
            (TextInput::Line(state), subscription)
        } else {
            let default_text = default
                .as_deref()
                .map(|value| format_value(format, value))
                .unwrap_or_default();
            let text = draft
                .value(path)
                .map_or_else(|| default_text.clone(), |value| format_value(format, value));
            let placeholder = if default_text.is_empty() {
                "Не задано".to_string()
            } else {
                default_text
            };
            let edit_default = default.clone();
            TextInput::bind(
                text,
                placeholder,
                format.is_multiline(),
                format == TextFormat::Secret,
                window,
                cx,
                move |this, text, cx| {
                    this.text_changed(&key, format, edit_default.as_deref(), text, cx)
                },
            )
        };
        TextField {
            input,
            error: None,
            revision: EditorRevision::default(),
            pending_only: tags,
            default,
            _subscription: subscription,
        }
    }

    /// Parsed text follows the same baseline-aware rules as schema controls.
    pub(super) fn text_changed(
        &mut self,
        path: &FieldPath,
        format: TextFormat,
        default: Option<&Value>,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let parsed = parse_text(format, text);
        if let Some(field) = self.editors.fields.get_mut(path) {
            field.error = parsed.as_ref().err().map(|error| error.clone().into());
            field.revision.edited(self.edit_revision.wrapping_add(1));
        }
        match parsed {
            Ok(value) => self.edit_field(path, value, default, cx),
            Err(_) => {
                self.edit_revision = self.edit_revision.wrapping_add(1);
                cx.notify();
            }
        }
    }

    pub(super) fn ensure_json(
        &mut self,
        slot: &str,
        module: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = module_key(slot, module);
        if self
            .editors
            .json
            .get(&key)
            .is_some_and(|field| !field.revision.needs_refresh())
        {
            return;
        }
        let value = self
            .draft
            .module_config(slot, module)
            .cloned()
            .unwrap_or_else(|| Value::Object(Default::default()));
        let text = serde_json::to_string_pretty(&value).unwrap_or_default();
        let target = key.clone();
        let (input, subscription) =
            TextInput::area(text, "{}", window, cx, move |this, text, cx| {
                this.json_changed(&target, text, cx)
            });
        self.editors.json.insert(
            key,
            JsonField {
                input,
                error: None,
                revision: EditorRevision::default(),
                _subscription: subscription,
            },
        );
    }

    pub(super) fn json_changed(&mut self, key: &ModuleKey, text: &str, cx: &mut Context<Self>) {
        let parsed =
            match serde_json::from_str::<Value>(if text.trim().is_empty() { "{}" } else { text }) {
                Ok(Value::Object(object)) => Ok(object),
                Ok(_) => Err("Параметры должны быть JSON-объектом".to_string()),
                Err(error) => Err(format!("Неверный JSON: {error}")),
            };
        if let Some(field) = self.editors.json.get_mut(key) {
            field.error = parsed.as_ref().err().map(|error| error.clone().into());
            field.revision.edited(self.edit_revision.wrapping_add(1));
        }
        match parsed {
            Ok(object) => {
                let (slot, module) = key;
                self.update_draft(cx, |draft| draft.set_module_config(slot, module, object));
            }
            Err(_) => {
                self.edit_revision = self.edit_revision.wrapping_add(1);
                cx.notify();
            }
        }
    }

    /// Rebuilds the destination from the draft. Invalid form text is discarded
    /// only after the user chooses the explicit discard action.
    pub(super) fn switch_mode(
        &mut self,
        slot: &str,
        module: &str,
        target: ParameterMode,
        cx: &mut Context<Self>,
    ) {
        let key = module_key(slot, module);
        match target {
            ParameterMode::Form => {
                if self.json_error(slot, module) || !self.json.remove(&key) {
                    return;
                }
                self.editors.json.remove(&key);
            }
            ParameterMode::Json | ParameterMode::DiscardInvalidFormAndOpenJson => {
                if (matches!(target, ParameterMode::Json) && self.editors.form_error(slot, module))
                    || !self.json.insert(key)
                {
                    return;
                }
                self.editors.forget_form(slot, module);
            }
        }
        cx.notify();
    }

    pub(super) fn json_error(&self, slot: &str, module: &str) -> bool {
        self.editors
            .json
            .get(&module_key(slot, module))
            .is_some_and(|field| field.error.is_some())
    }

    /// Restores the saved value and rebuilds the editors for this field.
    pub(super) fn reset_field(&mut self, path: &FieldPath, cx: &mut Context<Self>) {
        self.editors
            .fields
            .retain(|editor, _| !editor.starts_with(path));
        self.draft.reset_value(path, &self.baseline);
        self.draft_changed(cx);
    }
}

pub(super) fn form_fields(schema: &ModuleConfigSchema) -> Option<&[ConfigField]> {
    editable_fields(&schema.fields).then_some(&schema.fields)
}

/// Visit the text controls in display order without preparing their values.
fn text_leaves<'a>(
    path: FieldPath,
    field: &'a ConfigField,
    visit: &mut impl FnMut(FieldPath, TextFormat, &'a ConfigField, bool),
) {
    if !editable_field(field) {
        return;
    }
    match field_kind(field) {
        kind if kind.is_tag_list() => visit(path, TextFormat::Lines, field, true),
        FieldKind::Text(format) => visit(path, format, field, false),
        FieldKind::Group(fields) => {
            for child in fields {
                text_leaves(path.child(&child.key), child, visit);
            }
        }
        FieldKind::Switch | FieldKind::Choice(_) | FieldKind::MultiChoice(_) => {}
    }
}

#[cfg(test)]
#[path = "audit_tests/parameter_modes.rs"]
mod tests;
