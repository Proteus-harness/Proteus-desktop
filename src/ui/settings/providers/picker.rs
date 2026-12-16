//! Presentation in the chat picker, independent of the agent's model presets.
//! The extension reads the same window-scoped values under picker[provider].
use super::*;
use crate::ui::{prefs, reorder};
use gpui_kit::base::Popover;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
struct Picker {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    order: Vec<String>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    hidden: BTreeSet<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    hidden_efforts: BTreeMap<String, BTreeSet<String>>,
}

impl Picker {
    fn read(provider: &str, cx: &App) -> Self {
        prefs::visual(cx)
            .package_visual_settings
            .get("model")
            .and_then(|package| package.get("picker"))
            .and_then(|picker| picker.get(provider))
            .and_then(|value| Self::deserialize(value).ok())
            .unwrap_or_default()
    }

    fn update(provider: &str, cx: &mut App, change: impl FnOnce(&mut Self)) {
        let mut next = Self::read(provider, cx);
        change(&mut next);
        let mut values = prefs::visual(cx)
            .package_visual_settings
            .get("model")
            .cloned()
            .unwrap_or_default();
        let mut connections = values
            .remove("picker")
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        if next == Self::default() {
            connections.remove(provider);
        } else {
            connections.insert(provider.to_owned(), serde_json::json!(next));
        }
        if !connections.is_empty() {
            values.insert("picker".into(), Value::Object(connections));
        }
        if let Err(error) =
            prefs::update_package_visual("model", prefs::visual_revision(cx), values, cx)
        {
            prefs::visual_error(error, cx);
        }
    }

    fn sort(&self, models: &mut [(&str, Vec<&str>)]) {
        if self.order.is_empty() {
            return;
        }
        let rank: HashMap<_, _> = self
            .order
            .iter()
            .enumerate()
            .map(|(i, id)| (id.as_str(), i))
            .collect();
        models.sort_by_key(|(id, _)| rank.get(id).copied().unwrap_or(usize::MAX));
    }

    fn set_effort(&mut self, model: &str, level: &str, visible: bool) {
        let hidden = self.hidden_efforts.entry(model.to_owned()).or_default();
        if visible {
            hidden.remove(level);
        } else {
            hidden.insert(level.to_owned());
        }
        if hidden.is_empty() {
            self.hidden_efforts.remove(model);
        }
    }
}

impl SettingsView {
    pub(super) fn provider_model_list(&self, provider: &str, cx: &Context<Self>) -> AnyElement {
        let picker = Picker::read(provider, cx);
        let mut models = self.provider_picker_models(provider);
        picker.sort(&mut models);
        let ids: Vec<_> = models
            .iter()
            .map(|(id, _)| SharedString::from(*id))
            .collect();
        let rows = models
            .into_iter()
            .map(|(id, levels)| {
                let visible = !picker.hidden.contains(id);
                let hidden = picker.hidden_efforts.get(id);
                let key = (provider, id);
                let copy = id.to_owned();
                let provider = provider.to_owned();
                let name = id.to_owned();
                let controls = h_flex()
                    .gap_2()
                    .items_center()
                    .child(kit::copy_button(
                        hashed_id("copy-provider-model", &key),
                        "Скопировать ID модели",
                        move |_| Some(copy.clone()),
                    ))
                    .when(!levels.is_empty(), |row| {
                        row.child(effort_menu(&provider, id, levels, hidden, cx))
                    })
                    .child(
                        kit::switch(hashed_id("model-visible", &key))
                            .checked(visible)
                            .hint("Показывать в списке моделей чата", cx)
                            .on_click(move |checked, _, cx| {
                                Picker::update(&provider, cx, |prefs| {
                                    if *checked {
                                        prefs.hidden.remove(&name);
                                    } else {
                                        prefs.hidden.insert(name.clone());
                                    }
                                })
                            }),
                    );
                let row = h_flex()
                    .w_full()
                    .min_w_0()
                    .px_4()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .child(
                        mono_line(id.to_owned(), cx)
                            .flex_1()
                            .text_sm()
                            .when(!visible, |label| {
                                label.text_color(cx.theme().muted_foreground)
                            }),
                    )
                    .child(reorder::controls(controls));
                reorder::Row::new(id.to_owned(), id.to_owned(), row)
            })
            .collect();
        let (hint, body) = if ids.is_empty() {
            (
                None,
                note("Для этого подключения пока нет известных моделей.", cx).into_any_element(),
            )
        } else {
            let owner = provider.to_owned();
            let list = reorder::List::new(
                hashed_id("provider-models-order", &provider),
                rows,
                move |id, before, _, cx| {
                    let mut order = ids.clone();
                    if crate::order::move_before(&mut order, &id, before.as_ref()) {
                        Picker::update(&owner, cx, |prefs| {
                            prefs.order = order.iter().map(ToString::to_string).collect()
                        });
                    }
                },
            )
            .drag_on_move()
            .revision(prefs::visual_revision(cx));
            (Some("Перетащите строку, чтобы изменить порядок. Переключатели меняют только список в чате.".into()),list.into_any_element())
        };
        crate::ui::settings::widgets::section("Модели провайдера", hint, None, card([body], cx), cx)
            .into_any_element()
    }
}

fn effort_menu(
    provider: &str,
    model: &str,
    levels: Vec<&str>,
    hidden: Option<&BTreeSet<String>>,
    cx: &App,
) -> Popover {
    let key = (provider, model);
    let choices: Vec<_> = levels
        .into_iter()
        .map(|level| {
            (
                level.to_owned(),
                !hidden.is_some_and(|set| set.contains(level)),
            )
        })
        .collect();
    let count = choices.iter().filter(|(_, visible)| *visible).count();
    let label = format!("Effort · {count}/{}", choices.len());
    let trigger = kit::button(hashed_id("model-effort", &key))
        .settings_selector(cx)
        .small()
        .icon(Lucide::ChevronDown)
        .faded_label(label);
    let popup = Popover::new(hashed_id("model-efforts", &key))
        .anchor(Anchor::TopRight)
        .offset(px(4.))
        .trigger(trigger);
    let (provider, model) = (provider.to_owned(), model.to_owned());
    popup.content(move |_, _, cx| {
        let rows = choices.into_iter().map(|(level, on)| {
            let provider = provider.clone();
            let model = model.clone();
            h_flex()
                .px_2()
                .py_1()
                .items_center()
                .gap_3()
                .child(mono_line(level.clone(), cx).flex_1().text_sm())
                .child(
                    kit::switch(hashed_id("effort-visible", &level))
                        .checked(on)
                        .on_click(move |checked, _, cx| {
                            Picker::update(&provider, cx, |picker| {
                                picker.set_effort(&model, &level, *checked)
                            })
                        }),
                )
        });
        kit::popup_surface(cx).p_1().w(prefs::scaled(228.)).child(
            v_flex()
                .id("visible-efforts")
                .max_h(prefs::scaled(320.))
                .overflow_y_scroll()
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Уровни рассуждения в чате"),
                )
                .children(rows),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn picker_round_trip_scopes_repeated_names_and_appends_new_models() {
        let app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
            Picker::update("work", cx, |p| {
                p.hidden.insert("nova".into());
                p.set_effort("nova", "medium", false);
            });
            Picker::update("home", cx, |p| {
                p.order = vec!["nova".into(), "old".into()];
            });
            let home = Picker::read("home", cx);
            let mut models = vec![("a", vec![]), ("nova", vec![]), ("c", vec![])];
            home.sort(&mut models);
            assert_eq!(
                models.iter().map(|r| r.0).collect::<Vec<_>>(),
                ["nova", "a", "c"]
            );
            assert!(home.hidden.is_empty() && home.hidden_efforts.is_empty());
            let work = Picker::read("work", cx);
            assert!(work.hidden.contains("nova") && work.hidden_efforts["nova"].contains("medium"));
            Picker::update("work", cx, |p| {
                p.set_effort("nova", "medium", true);
                p.hidden.remove("nova");
            });
            assert_eq!(
                prefs::visual(cx).package_visual_settings["model"]["picker"],
                serde_json::json!({"home":{"order":["nova","old"]}})
            );
        });
    }
}
