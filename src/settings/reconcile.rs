//! A catalog write changes saved addons while the settings draft can keep
//! moving. Rebase just that addon delta; unrelated profile fields and editor
//! buffers belong to the newer local draft.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

use proteus_contracts::app_protocol::addons::AppAddonsUpdate;

#[derive(Clone, Debug)]
pub enum Replacement {
    Plugin { old: PathBuf, new: PathBuf },
    Mcp { old: String, new: String },
}

pub struct CatalogChange {
    pub before: AppAddonsUpdate,
    /// Exact old/new binding supplied by the operation, never guessed from
    /// a manifest name or from similar paths.
    pub replacement: Option<Replacement>,
}

impl CatalogChange {
    #[cfg(test)]
    pub(crate) fn rebase(
        &self,
        current: &mut AppAddonsUpdate,
        accepted: &AppAddonsUpdate,
        edited_mcp: &BTreeSet<String>,
    ) -> Vec<String> {
        Self::rebase_addons(
            &self.before,
            self.replacement.as_ref(),
            current,
            accepted,
            edited_mcp,
        )
    }

    /// Keep overlapping local edits dirty and return their names for an
    /// explicit warning. An accepted remote write is still the new baseline.
    pub fn rebase_addons(
        before: &AppAddonsUpdate,
        replacement: Option<&Replacement>,
        current: &mut AppAddonsUpdate,
        accepted: &AppAddonsUpdate,
        edited_mcp: &BTreeSet<String>,
    ) -> Vec<String> {
        let mut conflicts = Vec::new();
        let mut skip_plugins = None;
        let mut skip_mcp = None;
        let mut preserved_rename = None;
        let disabled_mcp = &mut current.addons.disabled_mcp_servers;
        disabled_mcp.sort_unstable();
        disabled_mcp.dedup();
        let previous = &before.addons.disabled_mcp_servers;
        let sorted = previous.is_sorted();
        let switch_edit = |names: &[String], key: &String| {
            let old = if sorted {
                previous.binary_search(key).is_ok()
            } else {
                previous.contains(key)
            };
            let disabled = names.binary_search(key).is_ok();
            (disabled != old).then_some(disabled)
        };
        match replacement {
            Some(Replacement::Plugin { old, new }) => {
                let before = before
                    .addons
                    .plugins
                    .iter()
                    .find(|entry| entry.path == *old);
                let after = accepted
                    .addons
                    .plugins
                    .iter()
                    .find(|entry| entry.path == *new);
                if let (Some(before), Some(after)) = (before, after) {
                    skip_plugins = Some([old.as_path(), new.as_path()]);
                    let position = current
                        .addons
                        .plugins
                        .iter()
                        .position(|entry| entry.path == *old);
                    let already = current
                        .addons
                        .plugins
                        .iter()
                        .find(|entry| entry.path == *new);
                    match position {
                        Some(ix) if old == new || already.is_none() => {
                            let local = &current.addons.plugins[ix];
                            // The package switch may be changed while the version is
                            // downloading/saving. Carry it to the exact replacement,
                            // together with the accepted stable data identity.
                            if local.data_key == before.data_key {
                                let enabled = if local.enabled != before.enabled {
                                    local.enabled
                                } else {
                                    after.enabled
                                };
                                current.addons.plugins[ix] = after.clone();
                                current.addons.plugins[ix].enabled = enabled;
                            } else {
                                conflicts.push(format!("пакет {}", old.display()));
                            }
                        }
                        None if already == Some(after) => {}
                        _ => conflicts.push(format!("пакет {}", old.display())),
                    }
                }
            }
            Some(Replacement::Mcp { old, new }) if old != new => {
                let before = before.mcp_servers.iter().find(|entry| entry.name == *old);
                let after = accepted.mcp_servers.iter().find(|entry| entry.name == *new);
                if let (Some(before), Some(after)) = (before, after) {
                    skip_mcp = Some([old, new]);
                    let position = current
                        .mcp_servers
                        .iter()
                        .position(|entry| entry.name == *old);
                    let already = current.mcp_servers.iter().find(|entry| entry.name == *new);
                    match position {
                        Some(ix)
                            if current.mcp_servers[ix] == *before
                                && !edited_mcp.contains(old)
                                && already.is_none() =>
                        {
                            current.mcp_servers[ix] = after.clone();
                            if let Some(disabled) = switch_edit(disabled_mcp, old) {
                                super::addons::set_listed(disabled_mcp, old, false);
                                super::addons::set_listed(disabled_mcp, new, disabled);
                                preserved_rename = skip_mcp;
                            }
                        }
                        None if already == Some(after) => {}
                        _ => {
                            conflicts.push(format!("MCP {old}"));
                            preserved_rename = skip_mcp;
                        }
                    }
                }
            }
            _ => {}
        }
        conflicts.extend(
            merge_entries(
                &mut current.addons.plugins,
                &before.addons.plugins,
                &accepted.addons.plugins,
                |entry| entry.path.as_path(),
                skip_plugins,
                |_| false,
            )
            .into_iter()
            .map(|key| format!("пакет {}", key.display())),
        );
        // merge_entries already returns unique conflicts in key order.
        // A rename was handled above: neither endpoint gets a second warning.
        let conflicted_mcp = merge_entries(
            &mut current.mcp_servers,
            &before.mcp_servers,
            &accepted.mcp_servers,
            |entry| &entry.name,
            skip_mcp,
            |key| edited_mcp.contains(key) || switch_edit(disabled_mcp, key).is_some(),
        );
        conflicts.extend(conflicted_mcp.iter().map(|key| format!("MCP {key}")));
        merge_switches(
            &mut current.addons.disabled_skills,
            &before.addons.disabled_skills,
            &accepted.addons.disabled_skills,
            |_| false,
        );
        merge_switches(
            disabled_mcp,
            &before.addons.disabled_mcp_servers,
            &accepted.addons.disabled_mcp_servers,
            |key| {
                preserved_rename.is_some_and(|pair| pair.contains(&key))
                    || conflicted_mcp.binary_search(&key).is_ok()
            },
        );
        conflicts
    }
}

/// Lists retain the local order. A saved replacement stays in place, a new
/// entry is appended, and changes to other entries survive a delayed ACK.
fn merge_entries<'a, T: Clone + PartialEq, K: Ord + ?Sized + 'a>(
    current: &mut Vec<T>,
    before: &'a [T],
    accepted: &'a [T],
    key: impl Fn(&T) -> &K,
    skip: Option<[&K; 2]>,
    protected: impl Fn(&K) -> bool,
) -> Vec<&'a K> {
    let mut conflicts = Vec::new();
    // Sorted keys keep warning and append order stable. Retain
    // the first occurrence of each key in both snapshots.
    let mut entries = BTreeMap::<_, (Option<&T>, Option<&T>, Option<usize>)>::new();
    for entry in before {
        entries
            .entry(key(entry))
            .or_default()
            .0
            .get_or_insert(entry);
    }
    for entry in accepted {
        entries
            .entry(key(entry))
            .or_default()
            .1
            .get_or_insert(entry);
    }
    entries.retain(|name, (old, saved, _)| {
        !skip.is_some_and(|pair| pair.contains(name)) && old != saved
    });
    let indexed = entries.len() > 4;
    if indexed {
        // Only changed keys need locations. Capture the first local record
        // just like the point lookup, and keep indices stable until the end.
        for (index, entry) in current.iter().enumerate() {
            if let Some((_, _, position)) = entries.get_mut(key(entry)) {
                position.get_or_insert(index);
            }
        }
    }
    let mut removed = Vec::new();
    for (name, (old, saved, position)) in entries {
        let position = if indexed {
            position
        } else {
            current.iter().position(|entry| key(entry) == name)
        };
        let local = position.map(|ix| &current[ix]);
        if local == saved {
            continue;
        }
        if local != old || protected(name) {
            conflicts.push(name);
            continue;
        }
        match (position, saved) {
            (Some(ix), Some(saved)) => current[ix] = saved.clone(),
            (Some(ix), None) if indexed => removed.push(ix),
            (Some(ix), None) => {
                current.remove(ix);
            }
            (None, Some(saved)) => current.push(saved.clone()),
            (None, None) => {}
        }
    }
    if !removed.is_empty() {
        removed.sort_unstable();
        let mut removed = removed.into_iter().peekable();
        let mut index = 0;
        current.retain(|_| {
            let keep = removed.next_if_eq(&index).is_none();
            index += 1;
            keep
        });
    }
    conflicts
}

fn merge_switches(
    current: &mut Vec<String>,
    before: &[String],
    accepted: &[String],
    skip: impl Fn(&String) -> bool,
) {
    current.sort_unstable();
    current.dedup();
    if before == accepted {
        return;
    }
    // Collect the sorted delta before editing the local list. Applying
    // each removal/insert individually shifts the rest of a large catalog.
    let before = sorted_ids(before);
    let accepted = sorted_ids(accepted);
    let removals = switch_delta(&before, &accepted, &skip);
    let additions = switch_delta(&accepted, &before, &skip);
    if removals.len() + additions.len() <= 4 {
        for id in removals {
            super::addons::set_listed(current, id, false);
        }
        for id in additions {
            super::addons::set_listed(current, id, true);
        }
        return;
    }
    let mut removals = removals.into_iter().peekable();
    current.retain(|id| {
        while removals.next_if(|other| *other < id).is_some() {}
        !removals.next_if(|other| *other == id).is_some()
    });
    let own = current.len();
    for id in additions {
        if current[..own].binary_search(id).is_err() {
            current.push(id.clone());
        }
    }
    current.sort_unstable();
}

fn sorted_ids(values: &[String]) -> Vec<&String> {
    let mut ids: Vec<_> = values.iter().collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn switch_delta<'a>(
    ids: &[&'a String],
    other: &[&String],
    skip: &impl Fn(&String) -> bool,
) -> Vec<&'a String> {
    let mut other = other.iter().copied().peekable();
    ids.iter()
        .copied()
        .filter(|id| {
            while other.next_if(|previous| previous < id).is_some() {}
            other.peek() != Some(id) && !skip(id)
        })
        .collect()
}

#[cfg(test)]
#[test]
fn bulk_entry_rebase_scans_local_catalog_once_and_keeps_edit_order() {
    use std::cell::Cell;

    let count = 1024u32;
    let before: Vec<_> = (0..count).map(|id| (id, 0)).collect();
    let accepted: Vec<_> = (0..count)
        .filter(|id| id % 2 != 0)
        .map(|id| (id, 1))
        .chain([(count + 1, 2), (count, 2)])
        .collect();
    let mut local: Vec<_> = before.iter().rev().copied().collect();
    local[0].1 = 9; // Concurrent edit conflicts, instead of being overwritten.
    local.push((0, 7)); // Only the first occurrence is eligible for removal.
    let probes = Cell::new(0);
    let conflicts = merge_entries(
        &mut local,
        &before,
        &accepted,
        |row| {
            probes.set(probes.get() + 1);
            &row.0
        },
        Some([&2, &3]),
        |key| *key == 4,
    );
    let expected: Vec<_> = (0..count)
        .rev()
        .filter_map(|id| match id {
            id if id == count - 1 => Some((id, 9)),
            2..=4 => Some((id, 0)),
            id if id % 2 != 0 => Some((id, 1)),
            _ => None,
        })
        .chain([(0, 7), (count, 2), (count + 1, 2)])
        .collect();
    assert_eq!(local, expected);
    assert_eq!(conflicts, [&4, &(count - 1)]);
    let bound = before.len() + accepted.len() + count as usize + 1;
    assert!(probes.get() <= bound, "{} key reads > {bound}", probes.get());
}

#[cfg(test)]
#[test]
fn bulk_switch_rebase_preserves_edited_switches_and_ignores_duplicate_inputs() {
    let name = |prefix, index| format!("{prefix}-{index:02}");
    let before: Vec<_> = (0..64).rev().map(|ix| name("old", ix)).collect();
    let mut accepted: Vec<_> = (0..64).rev().map(|ix| name("new", ix)).collect();
    accepted.push(name("new", 8));
    accepted.push(name("old", 12));
    let mut current = before.clone();
    current.push("local".into());
    current.push(name("new", 3));
    let skip = |id: &String| matches!(id.as_str(), "old-24" | "new-27");

    let mut expected: Vec<_> = accepted.iter().filter(|id| !skip(id)).cloned().collect();
    expected.extend([name("old", 24), "local".into()]);
    expected.sort_unstable();
    expected.dedup();
    merge_switches(&mut current, &before, &accepted, skip);
    assert_eq!(current, expected);
}

#[cfg(test)]
mod tests;
