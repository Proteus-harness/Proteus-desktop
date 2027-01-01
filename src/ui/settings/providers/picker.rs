//! Presentation in the chat picker, independent of the agent's model presets.
//! The extension reads the same window-scoped values under picker[provider].
use super::*;
use crate::ui::settings::widgets::selector_menu;
use crate::ui::{prefs, reorder, surfaces::providers as shared};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub(in crate::ui) struct Picker {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(in crate::ui) label: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(in crate::ui) order: Vec<String>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub(in crate::ui) hidden: BTreeSet<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(in crate::ui) hidden_efforts: BTreeMap<String, BTreeSet<String>>,
}

// Reorder versions within each family, keeping the first-seen order of families and
// unrelated unversioned models. No integer parsing or overflow.
fn sort_versions<'a, T>(items: &mut [T], name: impl Fn(&T) -> &'a str) {
    fn parts(id: &str) -> (&str, &str) {
        let i = id.find(|c: char| c.is_ascii_digit()).unwrap_or(id.len());
        let (family, rest) = id.split_at(i);
        (
            family,
            rest.split(|c: char| c != '.' && !c.is_ascii_digit())
                .next()
                .unwrap(),
        )
    }
    fn numbers(version: &str) -> impl Iterator<Item = (usize, &str)> {
        version.split('.').filter(|n| !n.is_empty()).map(|n| {
            let n = n.trim_start_matches('0');
            (n.len(), n)
        })
    }
    if items.len() >= 128 {
        struct Newest<'a>(&'a str);

        impl Ord for Newest<'_> {
            fn cmp(&self, other: &Self) -> std::cmp::Ordering {
                numbers(other.0).cmp(numbers(self.0))
            }
        }

        impl PartialOrd for Newest<'_> {
            fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }

        impl PartialEq for Newest<'_> {
            fn eq(&self, other: &Self) -> bool {
                self.cmp(other).is_eq()
            }
        }

        impl Eq for Newest<'_> {}

        // The caller already owns the catalog. Borrow the family and cache the
        // parsed key once instead of splitting and hashing both IDs per comparison.
        let mut families = HashMap::new();
        for (i, item) in items.iter().enumerate() {
            families.entry(parts(name(item)).0).or_insert(i);
        }
        items.sort_by_cached_key(|item| {
            let (family, version) = parts(name(item));
            (families[family], Newest(version))
        });
        return;
    }
    let mut families = HashMap::new();
    for (i, item) in items.iter().enumerate() {
        let (family, _) = parts(name(item));
        if !families.contains_key(family) {
            families.insert(family.to_owned(), i);
        }
    }
    items.sort_by(|a, b| {
        let (a, av) = parts(name(a));
        let (b, bv) = parts(name(b));
        families[a]
            .cmp(&families[b])
            .then_with(|| numbers(bv).cmp(numbers(av)))
    });
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn cached_version_keys_keep_family_order_and_stable_numeric_ties() {
    let names = ["β-v01-rc", "plain", "β-v1", "β-v.2", "β-v2..0", "alpha-8", "β-v3", "alpha-12", "β-v3.0"];
    let mut items: Vec<_> = (0..20).flat_map(|trial| names.into_iter().map(move |name| (name, trial))).collect();
    sort_versions(&mut items, |(name, _)| *name);
    let expected = ["β-v3.0", "β-v3", "β-v2..0", "β-v01-rc", "β-v1", "plain", "β-v.2", "alpha-12", "alpha-8"];
    let mut all = Vec::new();
    for name in expected {
        if name == "β-v01-rc" {
            all.extend((0..20).flat_map(|trial| [("β-v01-rc", trial), ("β-v1", trial)]));
        } else if name != "β-v1" {
            all.extend((0..20).map(|trial| (name, trial)));
        }
    }
    assert_eq!(items, all);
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
        if let Err(error) = next.save(provider, prefs::visual_revision(cx), cx) {
            prefs::visual_error(error, cx);
        }
    }

    pub(in crate::ui) fn save(
        self,
        provider: &str,
        revision: u64,
        cx: &mut App,
    ) -> Result<u64, String> {
        let mut values = prefs::visual(cx)
            .package_visual_settings
            .get("model")
            .cloned()
            .unwrap_or_default();
        let mut connections = values
            .remove("picker")
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        if self == Self::default() {
            connections.remove(provider);
        } else {
            connections.insert(provider.to_owned(), serde_json::json!(self));
        }
        if !connections.is_empty() {
            values.insert("picker".into(), Value::Object(connections));
        }
        prefs::update_package_visual("model", revision, values, cx)
    }

    fn sort(&self, models: &mut [(&str, Vec<&str>)]) {
        self.sort_by(models, |(id, _)| *id);
    }

    pub(in crate::ui) fn sort_by<'a, T>(&self, models: &mut [T], name: impl Fn(&T) -> &'a str) {
        // A drag saves the complete displayed order. Only probe large catalogs
        // that could still be completely covered by it; new IDs must use the
        // original first-seen family order, including the already ranked IDs.
        let maybe_complete = models.len() >= 128 && self.order.len() >= models.len();
        if !maybe_complete {
            sort_versions(models, &name);
            if self.order.is_empty() {
                return;
            }
        }
        let rank: HashMap<_, _> = self
            .order
            .iter()
            .enumerate()
            .map(|(i, id)| (id.as_str(), i))
            .collect();
        if maybe_complete {
            // Check from the end first because newly offered/preset IDs may be
            // appended. Coverage is proven before mutating the catalog.
            if !models.iter().rev().all(|item| rank.contains_key(name(item))) {
                sort_versions(models, &name);
            }
            // Complete coverage makes version order irrelevant: distinct IDs
            // have distinct final ranks and equal IDs have equal version keys.
            // On a miss, equal unranked keys retain the version order above.
            // Cache the rank once per row in either case, including stale orders.
            models.sort_by_cached_key(|item| rank.get(name(item)).copied().unwrap_or(usize::MAX));
            return;
        }
        models.sort_by_key(|item| rank.get(name(item)).copied().unwrap_or(usize::MAX));
    }

    pub(in crate::ui) fn set_effort(&mut self, model: &str, level: &str, visible: bool) {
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
    pub(in crate::ui::settings) fn provider_label<'a>(id: &str, cx: &'a App) -> Option<&'a str> {
        prefs::visual(cx)
            .package_visual_settings
            .get("model")?
            .get("picker")?
            .get(id)?
            .get("label")?
            .as_str()
            .filter(|name| !name.is_empty())
    }

    pub(in crate::ui::settings) fn rename_provider(id: &str, window: &mut Window, cx: &mut App) {
        let id = id.to_owned();
        let prompt = crate::declarative::control::Prompt {
            title: "Имя подключения в этом окне".into(),
            value: Some(Self::provider_label(&id, cx).unwrap_or(&id).to_owned()),
            placeholder: Some(id.clone()),
            ok: Some("Сохранить".into()),
            stem: false,
        };
        kit::prompt(prompt, window, cx, move |value, cx| {
            let name = value.trim();
            Picker::update(&id, cx, |picker| {
                picker.label = if name == id {
                    String::new()
                } else {
                    name.chars().filter(|c| !c.is_control()).take(80).collect()
                }
            });
        });
    }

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
                let controls = shared::model_controls(
                    kit::copy_button(
                        hashed_id("copy-provider-model", &key),
                        shared::COPY,
                        move |_| Some(copy.clone()),
                    ),
                    (!levels.is_empty()).then(|| effort_menu(&provider, id, levels, hidden)),
                    kit::switch(hashed_id("model-visible", &key))
                        .checked(visible)
                        .hint(shared::VISIBLE, cx)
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
                let row = shared::model_row(
                    mono_line(id.to_owned(), cx),
                    reorder::controls(controls),
                    visible,
                    cx.theme().muted_foreground,
                );
                reorder::Row::new(id.to_owned(), id.to_owned(), row)
            })
            .collect();
        let (hint, body) = if ids.is_empty() {
            (
                None,
                note(shared::EMPTY, cx).into_any_element(),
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
            (Some(shared::HINT.into()), list.into_any_element())
        };
        crate::ui::settings::widgets::section(shared::TITLE, hint, None, card([body], cx), cx)
            .into_any_element()
    }
}

fn effort_menu(
    provider: &str,
    model: &str,
    levels: Vec<&str>,
    hidden: Option<&BTreeSet<String>>,
) -> AnyElement {
    let id = hashed_id("model-effort", &(provider, model));
    let visible = levels
        .iter()
        .filter(|level| !hidden.is_some_and(|set| set.contains(**level)))
        .count();
    let label = shared::effort_label(visible, levels.len());
    let levels: Vec<_> = levels.into_iter().map(str::to_owned).collect();
    let (provider, model) = (provider.to_owned(), model.to_owned());
    selector_menu(id, label, move |mut menu, _, _| {
        for level in &levels {
            menu = menu.item(effort_item(provider.clone(), model.clone(), level.clone()));
        }
        menu
    })
}

// A menu lives longer than the settings render that opened it. Read the
// current value in its render closure, not the snapshot on the trigger.
fn effort_item(provider: String, model: String, level: String) -> PopupMenuItem {
    let id = hashed_id("effort-visible", &(&provider, &model, &level));
    let toggle = {
        let (provider, model, level) = (provider.clone(), model.clone(), level.clone());
        move |cx: &mut App| {
            Picker::update(&provider, cx, |picker| {
                let hidden = picker
                    .hidden_efforts
                    .get(&model)
                    .is_some_and(|set| set.contains(&level));
                picker.set_effort(&model, &level, hidden);
            });
        }
    };
    let activate = toggle.clone();
    PopupMenuItem::element(move |_, cx| {
        let hidden = prefs::visual(cx)
            .package_visual_settings
            .get("model")
            .and_then(|pkg| pkg.get("picker"))
            .and_then(|all| all.get(&provider))
            .and_then(|p| p.get("hidden_efforts"))
            .and_then(|all| all.get(&model))
            .and_then(Value::as_array)
            .is_some_and(|levels| levels.iter().any(|entry| entry == &level));
        // Clicks on either the label or the switch keep the multi-select open.
        // The menu item itself handles keyboard activation and the outer inset.
        let toggle = toggle.clone();
        let switch = toggle.clone();
        shared::effort_row(
            mono_line(level.clone(), cx),
            kit::switch(id.clone())
                .checked(!hidden)
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    switch(cx);
                    window.refresh();
                }),
        )
        .id((id.clone(), "row"))
        .aria_label(level.clone())
        .aria_selected(!hidden)
        .cursor_pointer()
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            toggle(cx);
            window.refresh();
        })
    })
    .on_click(move |_, _, cx| activate(cx))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn numeric_versions_keep_overrides_and_compare_minor_components() {
        let mut models = [
            ("gpt-6-astra", vec![]),
            ("gpt-6.3-astra", vec![]),
            ("gpt-6.10", vec![]),
            ("gpt-6.2-sol", vec![]),
        ];
        Picker::default().sort(&mut models);
        assert_eq!(
            models.each_ref().map(|(n, _)| *n),
            ["gpt-6.10", "gpt-6.3-astra", "gpt-6.2-sol", "gpt-6-astra"]
        );
        Picker {
            order: vec!["gpt-6-astra".into()],
            ..Default::default()
        }
        .sort(&mut models);
        assert_eq!(models[0].0, "gpt-6-astra");
    }
    #[::core::prelude::v1::test]
    fn explicit_order_coverage_preserves_versions_ties_and_hidden_payloads() {
        fn legacy(picker: &Picker, models: &mut [(&str, Vec<&str>)]) {
            sort_versions(models, |(id, _)| *id);
            if !picker.order.is_empty() {
                let rank: HashMap<_, _> = picker
                    .order
                    .iter()
                    .enumerate()
                    .map(|(i, id)| (id.as_str(), i))
                    .collect();
                models.sort_by_key(|(id, _)| rank.get(id).copied().unwrap_or(usize::MAX));
            }
        }

        for n in [0, 1, 12, 127, 128, 129, 1024] {
            let special = [
                "β-v01-rc",
                "plain",
                "β-v1",
                "β-v.2",
                "β-v2..0",
                "alpha-8",
                "β-v3",
                "alpha-12",
                "β-v3.0",
                "β-v99999999999999999999999999999999999999999999999999999999",
            ];
            let names: Vec<_> = (0..n)
                .map(|i| {
                    special.get(i).map(|name| (*name).to_owned()).unwrap_or_else(|| {
                        let family = ["nova", "β", "gpt", "alpha"][i % 4];
                        format!("{family}-{:02}.{}-{i}", i / 16, i % 16)
                    })
                })
                .collect();
            let rows: Vec<_> = names
                .iter()
                .enumerate()
                .map(|(i, id)| (id.as_str(), vec![if i % 2 == 0 { "low" } else { "high" }]))
                .collect();
            let complete: Vec<_> = names.iter().rev().cloned().collect();
            let mut overfull = complete.clone();
            if let Some(id) = names.first() {
                overfull.push("retired".into());
                overfull.push(id.clone()); // Last occurrence overrides the earlier rank.
            }
            let mut stale_head = complete.clone();
            let mut stale_tail = complete.clone();
            if !complete.is_empty() {
                stale_head[n - 1] = "retired".into();
                stale_tail[0] = "retired".into();
            }
            for order in [
                Vec::new(),
                names.clone(),
                complete.clone(),
                overfull,
                stale_head,
                stale_tail,
                names.iter().step_by(3).cloned().collect(),
            ] {
                let mut picker = Picker {
                    order,
                    ..Default::default()
                };
                if let Some(id) = names.first() {
                    picker.hidden.insert(id.clone());
                    picker.set_effort(id, "low", false);
                }
                let before = serde_json::to_value(&picker).unwrap();
                let package = serde_json::json!({"picker":{"provider":before.clone()}});
                crate::visual_config::validate_package_preferences(package.as_object().unwrap())
                    .unwrap();

                let mut duplicated = rows.clone();
                if n >= 2 {
                    // Equal IDs have different payloads. Even a complete rank
                    // certificate must preserve their incoming relative order.
                    duplicated[1].0 = duplicated[0].0;
                }
                for mut actual in [rows.clone(), duplicated] {
                    let mut expected = actual.clone();
                    legacy(&picker, &mut expected);
                    picker.sort(&mut actual);
                    assert_eq!(actual, expected, "n={n}");
                    assert_eq!(serde_json::to_value(&picker).unwrap(), before);
                }
            }
        }
    }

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
