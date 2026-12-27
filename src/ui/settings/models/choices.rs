//! Suggestions come only from the same chat and its profile. Selecting a
//! model never needs another discovery request or a list of built-in IDs.
use std::collections::HashSet;
use std::sync::Arc;

use super::*;
use crate::settings::{Draft, models::ModelAccess};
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
    Value(SharedString),
    Default,
    Manual,
}

// Hidden IDs must claim their place before a saved preset can suggest them.
fn suggestions<'a>(
    items: impl Iterator<Item = (&'a String, bool)>,
) -> impl Iterator<Item = &'a str> {
    let mut seen = HashSet::new();
    items.filter_map(move |(id, hidden)| {
        (!id.trim().is_empty() && seen.insert(id) && !hidden).then_some(id.as_str())
    })
}

fn ids<'a>(
    catalog: &'a [ModelOption],
    draft: &'a Draft,
    saved: &'a Draft,
    provider: &'a str,
) -> impl Iterator<Item = &'a str> {
    let live = catalog
        .iter()
        .filter(move |entry| entry.provider == provider)
        .map(|entry| (&entry.name, entry.hidden));
    let presets = draft
        .models
        .values()
        .chain(saved.models.values())
        .filter(move |preset| preset.provider == provider)
        .map(|preset| (&preset.model, false));
    suggestions(live.chain(presets))
}

fn levels<'a>(
    catalog: &'a [ModelOption],
    model: &'a ConfigBuilderModelPreset,
) -> impl Iterator<Item = &'a str> {
    let options = if model.reasoning_efforts.is_empty() {
        catalog
            .iter()
            .find(|option| {
                option.provider == model.provider && option.name == model.model && !option.hidden
            })
            .map_or(&[][..], |item| &item.reasoning_efforts)
    } else {
        &model.reasoning_efforts
    };
    suggestions(options.iter().map(|id| (id, false)))
}

fn menu_options(
    catalog: &[ModelOption],
    draft: &Draft,
    saved: &Draft,
    model: &ConfigBuilderModelPreset,
    field: ModelText,
) -> Vec<MenuOption<Choice>> {
    let effort = field == ModelText::Effort;
    let selected = model_text(model, field);
    let option = |id: &str| {
        let label = SharedString::from(id);
        MenuOption {
            checked: id == selected,
            value: Choice::Value(label.clone()),
            label,
        }
    };
    let mut options = Vec::new();
    if effort {
        options.push(MenuOption {
            label: "По умолчанию".into(),
            value: Choice::Default,
            checked: selected.is_empty(),
        });
        options.extend(levels(catalog, model).map(option));
    } else {
        options.extend(ids(catalog, draft, saved, &model.provider).map(option));
    }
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
    options
}

impl SettingsView {
    pub(in crate::ui::settings) fn provider_picker_models<'a>(
        &'a self,
        provider: &'a str,
    ) -> Vec<(&'a str, Vec<&'a str>)> {
        let catalog = self.chat_models.options();
        // Index only this connection. The current control may supply levels
        // even when the provider has no discovery endpoint.
        let mut offered = std::collections::HashMap::new();
        for entry in catalog
            .iter()
            .filter(|entry| entry.provider == provider && !entry.hidden)
        {
            offered
                .entry(entry.name.as_str())
                .or_insert(entry.reasoning_efforts.as_slice());
        }
        if let Some(config) = self.chat_models.config.as_ref()
            && let Some(current) = &config.model
            && current.provider == provider
            && !config.reasoning.effort_options.is_empty()
        {
            offered.insert(&current.name, &config.reasoning.effort_options);
        }
        let mut presets = std::collections::HashMap::<&str, Vec<&String>>::new();
        for preset in self
            .draft
            .models
            .values()
            .chain(self.baseline.models.values())
            .filter(|p| p.provider == provider)
        {
            // Provider and active-session capabilities take precedence.
            // Only index defaults which can actually reach the picker.
            if offered
                .get(preset.model.as_str())
                .is_some_and(|levels| !levels.is_empty())
                || (preset.reasoning_efforts.is_empty() && preset.reasoning.effort.is_none())
            {
                continue;
            }
            presets.entry(&preset.model).or_default().extend(
                preset
                    .reasoning_efforts
                    .iter()
                    .chain(&preset.reasoning.effort),
            );
        }
        ids(catalog, &self.draft, &self.baseline, provider)
            .map(|id| {
                let levels = match offered.get(id) {
                    Some(levels) if !levels.is_empty() => {
                        suggestions(levels.iter().map(|level| (level, false))).collect()
                    }
                    _ => suggestions(
                        presets
                            .remove(id)
                            .into_iter()
                            .flatten()
                            .map(|level| (level, false)),
                    )
                    .collect(),
                };
                (id, levels)
            })
            .collect()
    }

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
                if matches!(this.page, PageId::Models | PageId::Providers) {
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(before) = target.configured(&self.draft) else {
            return;
        };
        if !self
            .snapshot()
            .is_some_and(|s| target.access(s) == ModelAccess::Preset)
        {
            return;
        }
        let effort = match (field, choice) {
            (_, Choice::Manual) => {
                let key = (target.clone(), field);
                if let Some(input) = self.editors.models.fields.get(&key) {
                    input.state.update(cx, |input, cx| {
                        input.focus(window, cx);
                        input.select_all(window, cx);
                    });
                }
                self.editors.models.manual.insert(key);
                cx.notify();
                return;
            }
            (ModelText::Model, Choice::Value(id)) => {
                if self.bind_model_id(target, &id) {
                    self.editors.models.forget(target);
                    self.draft_changed(cx);
                }
                return;
            }
            (ModelText::Effort, Choice::Value(level)) => Some(level.to_string()),
            (ModelText::Effort, Choice::Default) => None,
            _ => return,
        };
        if before.reasoning.effort != effort {
            let mut next = before.clone();
            next.reasoning.effort = effort;
            self.set_target_model(target, Some(next), cx);
            self.editors.models.fields.remove(&(target.clone(), field));
        }
    }

    fn picker_options(
        &self,
        key: &(ModelTarget, ModelText),
        page: &PageId,
        revision: (u64, u64),
    ) -> Vec<MenuOption<Choice>> {
        if !self.is_current_draft(page, revision) || self.editors.models.manual.contains(key) {
            return Vec::new();
        }
        let (target, field) = key;
        let Some(model) = target.configured(&self.draft) else {
            return Vec::new();
        };
        if !self
            .snapshot()
            .is_some_and(|snapshot| target.access(snapshot) == ModelAccess::Preset)
        {
            return Vec::new();
        }
        menu_options(
            self.chat_models.options(),
            &self.draft,
            &self.baseline,
            model,
            *field,
        )
    }

    pub(super) fn picker(
        &self,
        target: &ModelTarget,
        model: &ConfigBuilderModelPreset,
        field: ModelText,
        cx: &Context<Self>,
    ) -> AnyElement {
        let key = (target.clone(), field);
        let effort = field == ModelText::Effort;
        let catalog = self.chat_models.options();
        let model_ids = || ids(catalog, &self.draft, &self.baseline, &model.provider);
        if self.editors.models.manual.contains(&key) {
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
            return kit::settings_row(
                field.title(),
                content.children((effort || model_ids().next().is_some()).then_some(back)),
                kit::RowFit::Fill,
            )
            .into_any_element();
        }
        let selected = model_text(model, field);
        let id = hashed_id("model-picker", &key);
        let view = cx.weak_entity();
        let page = self.page.clone();
        let revision = self.draft_revision();
        let options = move |cx: &App| {
            view.upgrade()
                .map(|view| view.read(cx).picker_options(&key, &page, revision))
                .unwrap_or_default()
        };
        let target = target.clone();
        let menu = super::super::widgets::select_menu_on_open(
            id,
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
            self.draft_choice(cx, move |this, choice, window, cx| {
                this.choose_value(&target, field, choice, window, cx)
            }),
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
            ids(&catalog, &saved, &saved, "local").collect::<Vec<_>>(),
            ["same", "more", "saved"]
        );
        assert_eq!(levels(&catalog, &selected).collect::<Vec<_>>(), ["medium"]);
        selected.reasoning_efforts = vec!["opaque,custom".into(), "opaque,custom".into()];
        assert_eq!(
            levels(&catalog, &selected).collect::<Vec<_>>(),
            ["opaque,custom"]
        );
    }

    #[::core::prelude::v1::test]
    fn typing_an_id_keeps_focus_and_binds_only_a_matching_preset() {
        let mut cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let window = cx.add_empty_window();
        let view = window.update(|window, cx| {
            cx.new(|cx| {
                SettingsView::new(
                    WeakEntity::new_invalid(),
                    SettingsContext::for_chat(None, || None),
                    window,
                    cx,
                )
            })
        });
        let mut first = model("first", "local", "high");
        first.reasoning.budget_tokens = Some(2048);
        first.reasoning_efforts = vec!["medium".into(), "high".into()];
        let mut second = model("second", "local", "low");
        second.reasoning.budget_tokens = Some(512);
        second.reasoning_efforts = vec!["minimal".into(), "low".into()];
        let root = ModelTarget::Root;
        let key = (root.clone(), ModelText::Model);
        let input = window.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.accept(ConfigBuilderSnapshot {
                    writable: true,
                    model_writable: true,
                    models_writable: true,
                    model: Some("one".into()),
                    models: [
                        ("one".into(), first.clone()),
                        ("two".into(), second.clone()),
                        (
                            "different-connection".into(),
                            model("sec", "elsewhere", "max"),
                        ),
                    ]
                    .into_iter()
                    .collect(),
                    model_roles: vec![ConfigBuilderModelRole {
                        name: "review".into(),
                        model: Some("two".into()),
                        editable: true,
                        ..Default::default()
                    }],
                    ..Default::default()
                });
                view.page = PageId::Models;
                view.prepare_model_editors(window, cx);
                view.choose_value(&root, ModelText::Model, Choice::Manual, window, cx);
                view.model_text_changed(&root, ModelText::Budget, "invalid", cx);
                assert!(view.has_errors());
                let input = view.editors.models.fields[&key].state.clone();
                assert!(input.read(cx).focus_handle(cx).is_focused(window));
                input
            })
        });
        for id in ["", "s", "se", "sec", "second", "first"] {
            window.update(|window, cx| {
                input.update(cx, |input, cx| input.replace_all(id, window, cx));
            });
            window.update(|window, cx| {
                view.update(cx, |view, cx| {
                    view.prepare_model_editors(window, cx);
                    assert!(view.editors.models.manual.contains(&key));
                    let edited = view.editors.models.fields[&key].state.read(cx);
                    assert_eq!(
                        view.editors.models.fields[&key].state.entity_id(),
                        input.entity_id()
                    );
                    assert!(edited.focus_handle(cx).is_focused(window));
                    assert_eq!(edited.value().as_ref(), id);
                    assert!(
                        view.editors.models.fields[&(root.clone(), ModelText::Budget)]
                            .error
                            .is_none()
                    );
                    let active = root.configured(&view.draft).unwrap();
                    assert_eq!(active.provider, "local");
                    assert_eq!(active.model, id);
                    assert_eq!(view.draft.models["one"], first);
                    assert_eq!(view.draft.models["two"], second);
                    let review = ModelTarget::Role("review".into());
                    assert_eq!(review.configured(&view.draft), Some(&second));
                    match id {
                        "first" | "second" => {
                            let (alias, preset) = if id == "first" {
                                ("one", &first)
                            } else {
                                ("two", &second)
                            };
                            assert_eq!(root.alias(&view.draft), Some(alias));
                            assert_eq!(active, preset);
                            assert!(view.draft.changes(&view.baseline).models.is_none());
                        }
                        _ => {
                            assert!(active.reasoning_efforts.is_empty());
                            assert_eq!(active.reasoning.effort, None);
                            assert_eq!(active.reasoning.budget_tokens, None);
                        }
                    }
                    for field in [ModelText::Effort, ModelText::Efforts, ModelText::Budget] {
                        assert_eq!(
                            view.editors.models.fields[&(root.clone(), field)]
                                .state
                                .read(cx)
                                .value()
                                .as_ref(),
                            model_text(active, field)
                        );
                    }
                    if id == "first" {
                        assert_eq!(&view.draft, view.baseline.as_ref());
                    }
                });
            });
        }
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
                view.choose_value(
                    &root,
                    ModelText::Model,
                    Choice::Value("second".into()),
                    window,
                    cx,
                );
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
                view.choose_value(
                    &root,
                    ModelText::Effort,
                    Choice::Value("high".into()),
                    window,
                    cx,
                );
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
                view.choose_value(
                    &root,
                    ModelText::Model,
                    Choice::Value("first".into()),
                    window,
                    cx,
                );
                assert_eq!(root.configured(&view.draft), Some(&a));
                assert_eq!(role.configured(&view.draft), Some(&b));
                view.choose_value(&root, ModelText::Effort, Choice::Default, window, cx);
                assert_eq!(root.configured(&view.draft).unwrap().reasoning.effort, None);
                view.prepare_model_editors(window, cx);
                view.choose_value(&root, ModelText::Model, Choice::Manual, window, cx);
                view.model_text_changed(&root, ModelText::Model, "custom", cx);
                view.model_text_changed(&root, ModelText::Model, "custom-2", cx);
                assert_eq!(view.draft.models["one"].model, "first");
                assert_eq!(root.configured(&view.draft).unwrap().model, "custom-2");
                assert_eq!(view.draft.models.len(), 4);
                for (text, label, extra) in [
                    ("reasoning.effort", "Глубина рассуждений", false),
                    ("бюджет рассуждения", "Лимит токенов на рассуждения", true),
                    ("stream", "Потоковый ответ", true),
                    ("стриминг", "Потоковый ответ", true),
                    ("reasoning.summary", "Сводка рассуждений", false),
                    ("краткие рассуждения", "Сводка рассуждений", false),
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
