//! Put newer local profile edits on top of an acknowledged snapshot.
//! Registration starts with a clean draft; ordinary Save uses the exact
//! submitted draft, so reversing a submitted change is still a new edit.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use proteus_contracts::{
    app_protocol::config_builder::ConfigBuilderModelPreset, domain::BehaviorModeDefinition,
};
use serde_json::Value;

use super::Draft;

// Each path names one independently editable field. If both sides created
// the entry, there is no common baseline and the local version wins.
macro_rules! retained_fields {
    ($local:ident, $old:ident, $saved:ident; $($($field:ident).+),+ $(,)?) => {{
        let Some(old) = $old else { return true; };
        false $(| scalar(&mut $local.$($field).+, &old.$($field).+, &$saved.$($field).+))+
    }};
}

impl Draft {
    /// Addons are rebased separately by `CatalogChange`, which also accounts
    /// for edited raw MCP forms and exact package replacements.
    pub fn rebase_registration(&mut self, previous: &Draft, accepted: &Draft) {
        self.rebase_profile(previous, accepted, false);
    }

    /// Compare against the submitted draft, never the previous disk state.
    /// A raw object edited during Save stays a single unit, not a synthesized
    /// merge whose contents the open JSON editor has never shown.
    pub fn rebase_acknowledged<'a>(
        &mut self,
        submitted: &Draft,
        accepted: &Draft,
        raw_edited: impl Iterator<Item = (&'a str, &'a str)>,
    ) -> Vec<&'static str> {
        let raw: Vec<_> = raw_edited
            .filter_map(|(slot, module)| {
                let before = submitted.module_config(slot, module);
                let saved = accepted.module_config(slot, module);
                let current = self.module_config(slot, module);
                (before != saved && current != saved).then(|| (slot, module, current.cloned()))
            })
            .collect();
        let mut conflicts = self.rebase_profile(submitted, accepted, true);
        if !raw.is_empty() {
            if !conflicts.contains(&"модули") {
                conflicts.push("модули");
            }
            for (slot, module, current) in raw {
                if let Some(value) = current {
                    Arc::make_mut(self.config.entry(slot.to_owned()).or_default())
                        .insert(module.to_owned(), value);
                } else if let Some(values) = self.config.get_mut(slot) {
                    if values.contains_key(module) {
                        Arc::make_mut(values).remove(module);
                    }
                }
            }
        }
        conflicts
    }

    fn rebase_profile(
        &mut self,
        previous: &Draft,
        accepted: &Draft,
        report: bool,
    ) -> Vec<&'static str> {
        let model = scalar(&mut self.model, &previous.model, &accepted.model)
            | map(
                &mut self.role_models,
                &previous.role_models,
                &accepted.role_models,
                |_, _, _, _| true,
            )
            | map(
                &mut self.models,
                &previous.models,
                &accepted.models,
                |_, local, old, saved| {
                    // Reasoning controls belong to a provider/model pair. Never
                    // graft a draft edit from one model onto the other owner's ID.
                    let same_model =
                        |a: &ConfigBuilderModelPreset, b: &ConfigBuilderModelPreset| {
                            a.provider == b.provider && a.model == b.model
                        };
                    if report
                        && old.is_some_and(|old| !same_model(local, old) || !same_model(saved, old))
                    {
                        return true;
                    }
                    retained_fields!(local, old, saved;
                        provider, model, stream, reasoning.effort, reasoning.summary,
                        reasoning.budget_tokens, reasoning_efforts,
                    )
                },
            );
        let modes = map(
            &mut self.modes,
            &previous.modes,
            &accepted.modes,
            |_, local: &mut BehaviorModeDefinition, old, saved| retained_fields!(local, old, saved; title, instructions, tools, hooks, permission_mode),
        );
        let mode = scalar(&mut self.mode, &previous.mode, &accepted.mode);
        let hooks = scalar(&mut self.hooks, &previous.hooks, &accepted.hooks);
        let modules = map(
            &mut self.modules,
            &previous.modules,
            &accepted.modules,
            |_, _, _, _| true,
        );
        let config = map(
            &mut self.config,
            &previous.config,
            &accepted.config,
            |_, local, old, saved| {
                map(
                    Arc::make_mut(local),
                    old.map(Arc::as_ref).unwrap_or(&BTreeMap::new()),
                    saved,
                    |_, local, old, saved| json(local, old, saved),
                )
            },
        );
        for key in previous.tools.union(&accepted.tools) {
            if self.tools.contains(key) == previous.tools.contains(key) {
                if accepted.tools.contains(key) {
                    self.tools.insert(key.clone());
                } else {
                    self.tools.remove(key);
                }
            }
        }
        if !report {
            return Vec::new();
        }
        [
            (model, "модели"),
            (modes | mode, "режимы"),
            (hooks, "обработчики"),
            (modules | config, "модули"),
        ]
        .into_iter()
        .filter_map(|(conflict, area)| conflict.then_some(area))
        .collect()
    }
}

/// Keep a real overlap local, but report it instead of hiding it in a later Save.
fn scalar<T: Clone + PartialEq>(local: &mut T, old: &T, saved: &T) -> bool {
    if local == old {
        *local = saved.clone();
        false
    } else {
        old != saved && local != saved
    }
}

// BTreeMap and serde_json::Map have the same keyed operations but no shared
// map trait. Visit the sorted union of the two snapshots, never local-only keys.
macro_rules! merge_entries {
    ($local:ident, $old:ident, $saved:ident, $merge:ident) => {{
        let keys: BTreeSet<_> = $old.keys().chain($saved.keys()).collect();
        let mut conflict = false;
        for key in keys {
            let before = $old.get(key);
            let accepted = $saved.get(key);
            let current = $local.get(key);
            if before == accepted || current == accepted {
                continue;
            }
            if current == before {
                if let Some(value) = accepted {
                    $local.insert(key.clone(), value.clone());
                } else {
                    $local.remove(key);
                }
            } else if let (Some(value), Some(saved)) = ($local.get_mut(key), accepted) {
                conflict |= $merge(key, value, before, saved);
            } else {
                conflict = true;
            }
        }
        conflict
    }};
}

/// Only retained entries need field-level merging. A local deletion or a
/// conflicting local creation stays local; accepted additions are preserved.
fn map<T: Clone + PartialEq>(
    local: &mut BTreeMap<String, T>,
    old: &BTreeMap<String, T>,
    saved: &BTreeMap<String, T>,
    merge: impl Fn(&str, &mut T, Option<&T>, &T) -> bool,
) -> bool {
    merge_entries!(local, old, saved, merge)
}

fn json(local: &mut Value, old: Option<&Value>, saved: &Value) -> bool {
    // merge_entries! already handled unchanged values, including explicit nulls.
    let empty = serde_json::Map::new();
    let old = match old {
        Some(Value::Object(old)) => old,
        None => &empty,
        _ => return true,
    };
    if let (Value::Object(local), Value::Object(saved)) = (local, saved) {
        let merge = |_: &str, local: &mut Value, old: Option<&Value>, saved: &Value| {
            json(local, old, saved)
        };
        merge_entries!(local, old, saved, merge)
    } else {
        true
    }
}

#[cfg(test)]
mod tests;
