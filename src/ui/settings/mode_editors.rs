// Адаптировано из Zed: crates/settings_ui/src/components/input_field.rs.
//! Create behavior-mode inputs only for expanded records. Closing settings or
//! replacing the draft drops subscriptions; no provider/model work occurs.

use std::collections::HashMap;

use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::*;
use proteus_contracts::domain::BehaviorModeDefinition;

use super::editors::EditorRevision;
use super::{SettingsView, modes::mode_key};
use crate::settings::modes::{self, ModeList, ModeText};

pub(super) struct ModeFields {
    pub id: Entity<InputState>,
    pub title: Entity<InputState>,
    pub instructions: Entity<TextareaState>,
    pub queries: HashMap<ModeList, Entity<InputState>>,
    title_revision: EditorRevision,
    instructions_revision: EditorRevision,
    _title_subscription: Subscription,
    _instructions_subscription: Subscription,
    _subscriptions: Vec<Subscription>,
}
#[derive(Default)]
pub(super) struct ModeEditors {
    pub name: Option<Entity<InputState>>,
    pub fields: HashMap<String, ModeFields>,
    _name_subscription: Option<Subscription>,
}

impl ModeEditors {
    pub(super) fn registered(
        &mut self,
        previous: &crate::settings::Draft,
        current: &crate::settings::Draft,
        submitted: u64,
    ) {
        for (name, fields) in &mut self.fields {
            let old = previous.modes.get(name);
            let new = current.modes.get(name);
            fields.title_revision.registered(
                submitted,
                old.and_then(|mode| mode.title.as_ref())
                    != new.and_then(|mode| mode.title.as_ref()),
            );
            fields.instructions_revision.registered(
                submitted,
                old.and_then(|mode| mode.instructions.as_ref())
                    != new.and_then(|mode| mode.instructions.as_ref()),
            );
        }
    }
}

impl SettingsView {
    pub(super) fn prepare_mode_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.modes_writable() {
            return;
        }
        if self.editors.modes.name.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx));
            let subscription =
                cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                    InputEvent::Change => this.draft_changed(cx),
                    InputEvent::PressEnter { .. } => this.add_behavior_mode(window, cx),
                    _ => {}
                });
            self.editors.modes.name = Some(input);
            self.editors.modes._name_subscription = Some(subscription);
        }
        // Refresh mounted inputs even when their card is currently collapsed.
        for (name, fields) in &mut self.editors.modes.fields {
            let Some(mode) = self.draft.modes.get(name) else {
                continue;
            };
            if fields.title_revision.needs_refresh() {
                (fields.title, fields._title_subscription) =
                    Self::mode_title_input(name, mode, window, cx);
                fields.title_revision = EditorRevision::default();
            }
            if fields.instructions_revision.needs_refresh() {
                (fields.instructions, fields._instructions_subscription) =
                    Self::mode_instructions_input(name, mode, window, cx);
                fields.instructions_revision = EditorRevision::default();
            }
        }

        for (name, mode) in &self.draft.modes {
            if !self.is_open(&mode_key(name)) || self.editors.modes.fields.contains_key(name) {
                continue;
            }
            let id = cx.new(|cx| InputState::new(window, cx).default_value(name.clone()));
            let target = name.clone();
            let id_change =
                cx.subscribe_in(&id, window, move |this, _, event, window, cx| match event {
                    InputEvent::Change => this.draft_changed(cx),
                    InputEvent::PressEnter { .. } => this.rename_behavior_mode(&target, window, cx),
                    _ => {}
                });
            let (title, title_change) = Self::mode_title_input(name, mode, window, cx);
            let (instructions, instructions_change) =
                Self::mode_instructions_input(name, mode, window, cx);
            let mut subscriptions = vec![id_change];
            let mut queries = HashMap::new();
            for kind in [ModeList::Tools, ModeList::Hooks] {
                let input = cx.new(|cx| InputState::new(window, cx));
                let target = name.clone();
                subscriptions.push(cx.subscribe_in(
                    &input,
                    window,
                    move |this, _, event, window, cx| match event {
                        InputEvent::Change => this.draft_changed(cx),
                        InputEvent::PressEnter { .. } => {
                            this.add_behavior_tag(&target, kind, window, cx)
                        }
                        _ => {}
                    },
                ));
                queries.insert(kind, input);
            }
            self.editors.modes.fields.insert(
                name.clone(),
                ModeFields {
                    id,
                    title,
                    instructions,
                    queries,
                    title_revision: EditorRevision::default(),
                    instructions_revision: EditorRevision::default(),
                    _title_subscription: title_change,
                    _instructions_subscription: instructions_change,
                    _subscriptions: subscriptions,
                },
            );
        }
    }

    fn mode_title_input(
        name: &str,
        mode: &BehaviorModeDefinition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<InputState>, Subscription) {
        let text = modes::text(mode, ModeText::Title).to_owned();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
        let target = name.to_owned();
        let subscription = cx.subscribe_in(&input, window, move |this, state, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.behavior_text_changed(&target, ModeText::Title, &state.read(cx).value(), cx);
            }
        });
        (input, subscription)
    }

    fn mode_instructions_input(
        name: &str,
        mode: &BehaviorModeDefinition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<TextareaState>, Subscription) {
        let text = modes::text(mode, ModeText::Instructions).to_owned();
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, super::editors::editor_max_rows(&text))
                .default_value(text)
        });
        let target = name.to_owned();
        let subscription = cx.subscribe_in(&input, window, move |this, state, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                let text = state.read(cx).value();
                this.grow_editor(&state, cx);
                this.behavior_text_changed(&target, ModeText::Instructions, &text, cx);
            }
        });
        (input, subscription)
    }

    pub(super) fn behavior_text_changed(
        &mut self,
        id: &str,
        field: ModeText,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.modes_writable() {
            return;
        }
        let Some(mode) = self.draft.modes.get_mut(id) else {
            return;
        };
        modes::set_text(mode, self.baseline.modes.get(id), field, text);
        if let Some(fields) = self.editors.modes.fields.get_mut(id) {
            let revision = match field {
                ModeText::Title => &mut fields.title_revision,
                ModeText::Instructions => &mut fields.instructions_revision,
            };
            revision.edited(self.edit_revision.wrapping_add(1));
        }
        self.draft_changed(cx);
    }
}
