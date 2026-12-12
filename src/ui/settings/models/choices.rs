//! Suggestions come only from the same chat and its profile. Selecting a
//! model never needs another discovery request or a list of built-in IDs.
use std::collections::HashSet;
use std::sync::Arc;

use super::*;
use crate::settings::Draft;
use crate::ui::chat::{Chat, ChatEvent};
use crate::ui::kit::ButtonLabel as _;
use proteus_contracts::app_protocol::config::{ConfigSummary, ModelOption};

#[derive(Default)]
pub(in crate::ui::settings) struct ChatModels {
    pub(super) config: Option<Arc<ConfigSummary>>,
    changes: Option<Subscription>,
}

impl ChatModels {
    fn options(&self) -> &[ModelOption] {
        self.config.as_ref().map_or(&[], |c| &c.model_options)
    }

    pub(super) fn active(&self) -> Option<String> {
        let config = self.config.as_ref()?;
        let model = config.model.as_ref()?;
        let mut label = format!("{} · {}", model.name, model.provider);
        if let Some(level) = config.reasoning.effort.as_deref().filter(|v| !v.is_empty()) {
            label.push_str(" · ");
            label.push_str(level);
        }
        Some(label)
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Choice {
    Value(String),
    Default,
    Manual,
}

fn ids(catalog: &[ModelOption], draft: &Draft, saved: &Draft, provider: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut choices = Vec::new();
    // Hidden rows also suppress a stale suggestion from a saved preset.
    for entry in catalog.iter().filter(|entry| entry.provider == provider) {
        if !entry.name.trim().is_empty() && seen.insert(&entry.name) && !entry.hidden {
            choices.push(entry.name.clone());
        }
    }
    for preset in draft.models.values().chain(saved.models.values()) {
        if preset.provider == provider
            && !preset.model.trim().is_empty()
            && seen.insert(&preset.model)
        {
            choices.push(preset.model.clone());
        }
    }
    choices
}

fn levels(catalog: &[ModelOption], model: &ConfigBuilderModelPreset) -> Vec<String> {
    let entry = catalog.iter().find(|option| {
        option.provider == model.provider && option.name == model.model && !option.hidden
    });
    let options = if model.reasoning_efforts.is_empty() {
        entry.map_or(&[][..], |item| &item.reasoning_efforts)
    } else {
        &model.reasoning_efforts
    };
    let mut seen = HashSet::new();
    options
        .iter()
        .filter(|id| !id.trim().is_empty() && seen.insert(*id))
        .cloned()
        .collect()
}

impl SettingsView {
    pub(in crate::ui) fn follow_chat_models(
        &mut self,
        chat: &Entity<Chat>,
        cx: &mut Context<Self>,
    ) {
        let session = &chat.read(cx).session;
        if self.context.profile.is_none()
            || self.context.chat.as_deref() != Some(&session.key.tab_id())
        {
            return;
        }
        self.chat_models.config = session.config.clone();
        self.chat_models.changes = Some(cx.subscribe(chat, |this, chat, event: &ChatEvent, cx| {
            if !matches!(event, ChatEvent::SessionStateChanged(_)) {
                return;
            }
            let config = &chat.read(cx).session.config;
            if config.as_ref().map(Arc::as_ptr) != this.chat_models.config.as_ref().map(Arc::as_ptr)
            {
                this.chat_models.config.clone_from(config);
                if this.page == PageId::Models {
                    cx.notify();
                }
            }
        }));
    }

    fn choose_value(
        &mut self,
        target: &ModelTarget,
        field: ModelText,
        choice: Choice,
        cx: &mut Context<Self>,
    ) {
        let Some(before) = target.configured(&self.draft).cloned() else {
            return;
        };
        if !self
            .snapshot()
            .is_some_and(|s| s.models_writable && target.choice_writable(s))
        {
            return;
        }
        let mut next = before.clone();
        match (field, choice) {
            (_, Choice::Manual) => {
                self.editors.models.manual.insert((target.clone(), field));
                cx.notify();
                return;
            }
            (ModelText::Model, Choice::Value(id)) if id != before.model => {
                let matches =
                    |m: &&ConfigBuilderModelPreset| m.provider == before.provider && m.model == id;
                if let Some(preset) = target
                    .configured(&self.baseline)
                    .filter(matches)
                    .or_else(|| ModelTarget::Root.configured(&self.draft).filter(matches))
                    .or_else(|| self.draft.models.values().find(matches))
                {
                    next = preset.clone();
                } else {
                    // Discovery may offer an ID with no profile of its own.
                    // Do not carry over a limit or level from the old model.
                    next.model = id;
                    next.reasoning_efforts.clear();
                    next.reasoning.effort = None;
                    next.reasoning.budget_tokens = None;
                }
                self.select_target_model(target, Some(next), cx);
                return;
            }
            (ModelText::Effort, Choice::Value(level)) => next.reasoning.effort = Some(level),
            (ModelText::Effort, Choice::Default) => next.reasoning.effort = None,
            _ => return,
        }
        if next != before {
            self.set_target_model(target, Some(next), cx);
            self.editors.models.fields.remove(&(target.clone(), field));
        }
    }

    pub(super) fn picker(
        &self,
        target: &ModelTarget,
        model: &ConfigBuilderModelPreset,
        field: ModelText,
        cx: &Context<Self>,
    ) -> AnyElement {
        let key = (target.clone(), field);
        let selected = model_text(model, field);
        let effort = field == ModelText::Effort;
        let choices = if effort {
            levels(self.chat_models.options(), model)
        } else {
            ids(
                self.chat_models.options(),
                &self.draft,
                &self.baseline,
                &model.provider,
            )
        };
        let manual = self.editors.models.manual.contains(&key);
        if manual {
            let input = self.model_input(target, field, cx);
            let content = h_flex()
                .gap_2()
                .min_w_0()
                .w_full()
                .child(div().flex_1().min_w_0().child(input));
            let back = kit::button(hashed_id("model-list", &key))
                .faded_label("Из списка")
                .quiet(cx)
                .small()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.editors.models.manual.remove(&key);
                    cx.notify();
                }));
            return field_row(
                field.title(),
                content.children((!choices.is_empty() || effort).then_some(back)),
                Fit::Fill,
            )
            .into_any_element();
        }
        let mut options = Vec::new();
        if effort {
            options.push(MenuOption {
                label: "По умолчанию".into(),
                value: Choice::Default,
                checked: selected.is_empty(),
            });
        }
        options.extend(choices.into_iter().map(|id| MenuOption {
            checked: id == selected,
            label: id.clone().into(),
            value: Choice::Value(id),
        }));
        options.push(MenuOption {
            label: if effort {
                "Указать вручную…"
            } else {
                "Ввести ID вручную…"
            }
            .into(),
            value: Choice::Manual,
            checked: false,
        });
        let view = cx.weak_entity();
        let target = target.clone();
        let menu = select_menu(
            hashed_id("model-picker", &key),
            if selected.is_empty() {
                if effort {
                    "По умолчанию"
                } else {
                    "Выберите модель"
                }
                .to_owned()
            } else {
                selected
            },
            options,
            move |choice, cx| {
                let _ = view.update(cx, |this, cx| this.choose_value(&target, field, choice, cx));
            },
        );
        let hint = effort.then(|| {
            "Более глубокое рассуждение может занять больше времени. Длина сводки задаётся отдельно провайдером.".into()
        });
        row(field.title(), hint, menu, false, cx).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::settings::SettingsContext;

    fn model(id: &str, provider: &str, effort: &str) -> ConfigBuilderModelPreset {
        let mut m = ConfigBuilderModelPreset {
            model: id.into(),
            provider: provider.into(),
            stream: true,
            ..Default::default()
        };
        m.reasoning.effort = Some(effort.into());
        m
    }

    #[::core::prelude::v1::test]
    fn suggestions_are_local_to_the_connection_and_do_not_revive_hidden_presets() {
        let option = |id: &str, provider: &str, level: &str, hidden| ModelOption {
            name: id.into(),
            provider: provider.into(),
            reasoning_efforts: vec![level.into(), "".into(), level.into()],
            hidden,
            ..Default::default()
        };
        let catalog = [
            option("same", "different", "ultra", false),
            option("same", "local", "medium", false),
            option("internal", "local", "low", true),
            option("more", "local", "high", false),
        ];
        let mut saved = Draft::default();
        saved
            .models
            .insert("hidden-alias".into(), model("internal", "local", "low"));
        saved
            .models
            .insert("visible-alias".into(), model("saved", "local", "low"));
        let mut selected = model("same", "local", "medium");
        assert_eq!(
            ids(&catalog, &saved, &saved, "local"),
            ["same", "more", "saved"]
        );
        assert_eq!(levels(&catalog, &selected), ["medium"]);
        selected.reasoning_efforts = vec!["opaque,custom".into(), "opaque,custom".into()];
        assert_eq!(levels(&catalog, &selected), ["opaque,custom"]);
    }

    #[::core::prelude::v1::test]
    fn changing_id_within_one_connection_updates_fields_and_preserves_the_role_after_saving() {
        let mut cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            let view = cx.new(|cx| {
                SettingsView::new(
                    WeakEntity::new_invalid(),
                    SettingsContext::for_chat(None, || None),
                    window,
                    cx,
                )
            });
            view.update(cx, |view, cx| {
                let a = model("first", "same", "medium");
                let b = model("second", "same", "low");
                let mut snapshot = ConfigBuilderSnapshot {
                    writable: true,
                    model_writable: true,
                    models_writable: true,
                    model: Some("one".into()),
                    models: [("one".into(), a.clone()), ("two".into(), b.clone())]
                        .into_iter()
                        .collect(),
                    model_roles: vec![ConfigBuilderModelRole {
                        name: "review".into(),
                        model: Some("two".into()),
                        editable: true,
                        ..Default::default()
                    }],
                    ..Default::default()
                };
                view.accept(snapshot.clone());
                view.page = PageId::Models;
                let root = ModelTarget::Root;
                let role = ModelTarget::Role("review".into());
                view.open.insert(spot::model_target(&role));
                view.prepare_model_editors(window, cx);
                let role_key = (role.clone(), ModelText::Model);
                let role_editor = view.editors.models.fields[&role_key].state.entity_id();
                view.choose_value(&root, ModelText::Model, Choice::Value("second".into()), cx);
                assert_eq!(root.alias(&view.draft), Some("two"));
                view.prepare_model_editors(window, cx);
                for (field, text) in [(ModelText::Model, "second"), (ModelText::Effort, "low")] {
                    assert_eq!(
                        view.editors.models.fields[&(root.clone(), field)]
                            .state
                            .read(cx)
                            .value()
                            .as_ref(),
                        text
                    );
                }
                view.choose_value(&root, ModelText::Effort, Choice::Value("high".into()), cx);
                assert_eq!(role.configured(&view.draft), Some(&b));
                assert_eq!(
                    view.editors.models.fields[&role_key].state.entity_id(),
                    role_editor
                );
                assert_eq!(view.draft.models["one"], a);
                assert_eq!(
                    root.configured(&view.draft)
                        .unwrap()
                        .reasoning
                        .effort
                        .as_deref(),
                    Some("high")
                );
                snapshot.model = view.draft.model.clone();
                snapshot.models = view.draft.models.clone();
                view.accept(snapshot);
                view.choose_value(&root, ModelText::Model, Choice::Value("first".into()), cx);
                assert_eq!(root.configured(&view.draft), Some(&a));
                assert_eq!(role.configured(&view.draft), Some(&b));
                view.choose_value(&root, ModelText::Effort, Choice::Default, cx);
                assert_eq!(root.configured(&view.draft).unwrap().reasoning.effort, None);
                view.prepare_model_editors(window, cx);
                view.choose_value(&root, ModelText::Model, Choice::Manual, cx);
                view.model_text_changed(&root, ModelText::Model, "custom", cx);
                view.model_text_changed(&root, ModelText::Model, "custom-2", cx);
                assert_eq!(view.draft.models["one"].model, "first");
                assert_eq!(root.configured(&view.draft).unwrap().model, "custom-2");
                assert_eq!(view.draft.models.len(), 4);
                for (text, label, extra) in [
                    ("reasoning.effort", "Глубина рассуждений", false),
                    ("бюджет рассуждения", "Лимит токенов на рассуждения", true),
                    ("stream", "Потоковый ответ", true),
                    ("reasoning.summary", "Сводка рассуждений", false),
                ] {
                    let hits = view.search(text, cx);
                    for t in [&root, &role] {
                        let h = hits
                            .iter()
                            .find(|hit| hit.target.spot == Some(spot::model_row(t, label)))
                            .unwrap_or_else(|| panic!("{text:?} for {t:?}"));
                        assert_eq!(h.target.open.contains(&spot::model_target(t)), t != &root);
                        assert_eq!(h.target.open.contains(&spot::model_advanced(t)), extra);
                    }
                }
            })
        })
    }
}
