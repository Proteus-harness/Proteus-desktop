//! Modules overview: process components, overall switches and exact links to
//! the pages that own tool, hook and slot settings.

mod logo;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;

use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use proteus_contracts::app_protocol::config_builder::{
    ConfigBuilderPlugin, ConfigBuilderPluginExport, ConfigBuilderSnapshot, ConfigBuilderToolPack,
};

use super::SettingsView;
use super::spot::{self, Destination};
use super::tools::pack_key;
use super::widgets::{
    Tone, card, card_cell, chip, described, hashed_id, item_row, named, note,
    package_heading_with_icon,
};
use crate::api::SwitchScope;
use crate::settings::Draft;
use crate::settings::catalog::{
    CONTEXT_PROVIDER_SLOT, HOOK_SLOT, PackState, PageId, TOOL_SLOT, export_page, export_selected,
    pack_summary, page_title, slot_page, slot_title,
};
use crate::ui::kit;
use crate::ui::kit::Hint as _;
use crate::ui::kit::Pressable as _;
use crate::ui::tip::Tip as _;

#[derive(Default)]
pub(super) struct Switches {
    revision: Option<u64>,
    enabled: std::collections::HashMap<String, bool>,
}

fn module_key(id: &str) -> String {
    format!("module:{id}")
}

/// Every route to a Modules row unfolds its exact configured owner before
/// scrolling. Matching uses the same keys as the rendered rows, not ID parsing.
pub(super) fn disclosure_for_spot(snapshot: &ConfigBuilderSnapshot, key: &str) -> Option<String> {
    snapshot.plugins.iter().find_map(|plugin| {
        (key == spot::component(&plugin.id)
            || plugin
                .tool_packs
                .iter()
                .any(|pack| key == pack_key(&plugin.id, &pack.id))
            || plugin
                .exports
                .iter()
                .any(|export| key == spot::export(&export.slot, &export.id)))
        .then(|| module_key(&plugin.id))
    })
}

impl SettingsView {
    fn switches_mut(&mut self, scope: SwitchScope) -> &mut Switches {
        match scope {
            SwitchScope::Component => &mut self.component_switches,
            SwitchScope::Provider => &mut self.provider_switches,
        }
    }

    pub(super) fn provider_enabled(&self, id: &str) -> Option<bool> {
        if self.provider_switches.revision != Some(self.profile_revision) {
            return None;
        }
        self.provider_switches.enabled.get(id).copied()
    }

    // Fetch only the visible scope. A component and one of its model exports
    // may have the same ID; their revisions and switches are independent.
    pub(super) fn prepare_switches(&mut self, cx: &mut Context<Self>) {
        let scope = match self.page {
            PageId::Modules => SwitchScope::Component,
            PageId::Providers => SwitchScope::Provider,
            _ => return,
        };
        let revision = self.profile_revision;
        if self.switches_mut(scope).revision == Some(revision)
            || !self.snapshot().is_some_and(|s| s.writable)
        {
            return;
        }
        let Some(profile) = self.context.profile.clone() else {
            return;
        };
        let switches = self.switches_mut(scope);
        switches.revision = Some(revision);
        switches.enabled.clear();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { profile.api.profile_switches(scope, &profile.dir) })
                .await;
            this.update(cx, |this, cx| {
                if this.profile_revision != revision {
                    return;
                }
                match result {
                    Ok(enabled) => this.switches_mut(scope).enabled = enabled,
                    Err(_) if scope == SwitchScope::Provider => (), // Older Core: no per-provider switch.
                    Err(error) => this.show_feedback(
                        format!("Переключение модулей недоступно: {error:#}"),
                        true,
                        cx,
                    ),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn switch_profile(
        &mut self,
        scope: SwitchScope,
        id: String,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let revision = self.profile_revision;
        let switches = self.switches_mut(scope);
        if switches.revision != Some(revision)
            || switches.enabled.get(&id) != Some(&!enabled)
            || self.has_unsaved_changes()
            || self.reloading
        {
            return;
        }
        let Some(profile) = self.context.profile.clone() else {
            return;
        };
        let previous = self.baseline.clone();
        let revision = self.edit_revision;
        self.saving = true;
        self.clear_feedback();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    profile
                        .api
                        .set_profile_enabled(scope, &profile.dir, &id, enabled)
                })
                .await;
            this.update(cx, |this, cx| {
                this.saving = false;
                match result {
                    Ok(snapshot) => {
                        this.accept_save(
                            snapshot,
                            revision,
                            super::save::ProfileChange::Connection(&previous),
                        );
                        this.load_addons(cx);
                        this.show_feedback(
                            match (scope, enabled) {
                                (SwitchScope::Component, true) => "Модуль включён",
                                (SwitchScope::Component, false) => {
                                    "Модуль отключён · настройки сохранены"
                                }
                                (SwitchScope::Provider, true) => "Подключение включено",
                                (SwitchScope::Provider, false) => {
                                    "Подключение отключено · настройки сохранены"
                                }
                            },
                            false,
                            cx,
                        );
                        cx.emit(super::SettingsEvent::Saved);
                    }
                    Err(error) => this.show_feedback(
                        format!("Не удалось изменить состояние: {error:#}"),
                        true,
                        cx,
                    ),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn modules_page(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let Some(snapshot) = self.snapshot() else {
            return Vec::new();
        };
        let mut parts: Vec<AnyElement> = snapshot
            .plugins
            .iter()
            .map(|component| self.component_card(component, cx))
            .collect();
        if parts.is_empty() {
            parts.push(card(
                [note("В профиле нет процессных модулей.", cx).into_any_element()],
                cx,
            ));
        }
        vec![v_flex().gap_2().children(parts).into_any_element()]
    }

    fn component_card(&self, plugin: &ConfigBuilderPlugin, cx: &Context<Self>) -> AnyElement {
        let snapshot = self.snapshot().expect("modules page needs a snapshot");
        let key = module_key(&plugin.id);
        let enabled = self.component_switches.enabled.get(&plugin.id).copied();
        let switch = enabled.map(|on| {
            let id = plugin.id.clone();
            let hint = if self.dirty() {
                "Сначала сохраните или сбросьте изменения"
            } else if on {
                "Отключить модуль сразу, сохранив его настройки"
            } else {
                "Включить модуль с прежними настройками"
            };
            kit::switch(hashed_id("component-switch", &id))
                .checked(on)
                .disabled(self.has_unsaved_changes() || self.reloading)
                .hint(hint, cx)
                .on_click(cx.listener(move |this, _: &bool, _, cx| {
                    this.switch_profile(SwitchScope::Component, id.clone(), !on, cx)
                }))
        });
        let header = item_row(
            package_heading_with_icon(
                logo::render(plugin, snapshot, cx),
                described(
                    hashed_id("component", &plugin.id),
                    plugin.id.clone().into(),
                    plugin.description.clone().map(Into::into),
                    Some(plugin.command.clone().into()),
                    cx,
                ),
                component_slots(plugin).into_iter().map(|slot| {
                    chip(slot_title(snapshot, slot), Tone::Muted, cx).into_any_element()
                }),
            ),
            (enabled == Some(false)).then(|| chip("отключён", Tone::Muted, cx).into_any_element()),
        );
        let disabled = plugin.exports.is_empty() && plugin.tool_packs.is_empty();
        let body = self.reveal(&key, cx, || {
            let mut rows = Vec::new();
            if !plugin.tool_packs.is_empty() {
                rows.extend(
                    plugin
                        .tool_packs
                        .iter()
                        .map(|pack| self.pack_overview(plugin, pack, cx)),
                );
            }
            rows.extend(
                plugin
                    .exports
                    .iter()
                    .filter(|export| export.slot == HOOK_SLOT)
                    .map(|export| self.hook_export_row(export, cx)),
            );
            rows.extend(
                plugin
                    .exports
                    .iter()
                    .filter(|export| export.slot != HOOK_SLOT && export.slot != TOOL_SLOT)
                    .map(|export| self.module_export_row(export, cx)),
            );
            v_flex()
                .children(rows.into_iter().map(|row| card_cell(row, true, cx)))
                .into_any_element()
        });
        let header = h_flex()
            .id(hashed_id("module-open", &plugin.id))
            .flex_1()
            .min_w_0()
            .relative()
            .when(!disabled, |row| {
                row.group("module-surface")
                    .cursor_pointer()
                    .pressable(cx)
                    .child(kit::surface_highlight("module-surface", cx))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_open(&key, cx)))
            })
            .child(header.w_full().min_w_0());
        // The disclosure and the switch are siblings so clicks never do both.
        let header = h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .pr_3()
            .child(header)
            .children(switch);
        card(
            [v_flex()
                .child(self.spotted(&spot::component(&plugin.id), header, cx))
                .children(body)
                .into_any_element()],
            cx,
        )
    }

    fn pack_overview(
        &self,
        plugin: &ConfigBuilderPlugin,
        pack: &ConfigBuilderToolPack,
        cx: &Context<Self>,
    ) -> AnyElement {
        let snapshot = self.snapshot().expect("modules page needs a snapshot");
        let summary = pack_summary(snapshot, &self.draft, pack);
        let key = pack_key(&plugin.id, &pack.id);
        let switchable = summary.switchable;
        let target = summary.state != PackState::On;
        let switch = kit::switch(hashed_id("pack-switch", &key))
            .checked(summary.state != PackState::Off)
            .disabled(switchable.is_empty())
            .hint(
                match summary.state {
                    PackState::On => "Выключить пакет",
                    PackState::Off => "Включить пакет",
                    PackState::Mixed => "Включить все",
                },
                cx,
            )
            .on_click(cx.listener(move |this, _: &bool, _, cx| {
                this.update_draft(cx, |draft| {
                    for name in &switchable {
                        draft.set_tool(name, target);
                    }
                });
            }));
        let mut trailing = Vec::new();
        if summary.state == PackState::Mixed {
            trailing.push(chip("частично", Tone::Warning, cx).into_any_element());
        }
        trailing.push(
            self.settings_link(
                hashed_id("pack-settings", &key),
                page_title(None, &PageId::Tools),
                Destination::new(PageId::Tools)
                    .open(vec![spot::params(TOOL_SLOT, &pack.id)])
                    .spot(key.clone()),
                cx,
            ),
        );
        trailing.push(switch.into_any_element());
        let changed = pack
            .tools
            .iter()
            .any(|name| self.draft.tools.contains(name) != self.baseline.tools.contains(name));
        let title = h_flex()
            .min_w_0()
            .gap_2()
            .items_center()
            .child(type_icon(TOOL_SLOT, &key, cx))
            .child(named(
                hashed_id("pack-name", &key),
                pack.id.clone(),
                crate::settings::catalog::pack_description(plugin, pack)
                    .map(|text| text.to_owned().into()),
                None,
                cx,
            ))
            .when(changed, |line| line.child(super::widgets::changed_dot(cx)));
        self.spotted(&key, item_row(title, trailing), cx)
    }

    fn hook_export_row(
        &self,
        export: &ConfigBuilderPluginExport,
        cx: &Context<Self>,
    ) -> AnyElement {
        let position = self.draft.hooks.iter().position(|hook| hook == &export.id);
        let (id, on) = (export.id.clone(), position.is_none());
        let state = match position {
            Some(ix) => chip(format!("№ {} в цепочке", ix + 1), Tone::Success, cx),
            None => chip("выключен", Tone::Muted, cx),
        };
        let link = self.settings_link(
            hashed_id("hook-settings", &export.id),
            page_title(None, &PageId::Hooks),
            Destination::new(PageId::Hooks)
                .open(vec![spot::params(HOOK_SLOT, &export.id)])
                .spot(spot::hook(&export.id)),
            cx,
        );
        let switch = kit::switch(hashed_id("hook-switch", &export.id))
            .checked(position.is_some())
            .on_click(cx.listener(move |this, _: &bool, _, cx| {
                this.update_draft(cx, |draft| draft.set_hook(&id, on))
            }));
        self.spotted(
            &spot::export(HOOK_SLOT, &export.id),
            export_row(
                export,
                [state.into_any_element(), link, switch.into_any_element()],
                cx,
            ),
            cx,
        )
    }

    fn module_export_row(
        &self,
        export: &ConfigBuilderPluginExport,
        cx: &Context<Self>,
    ) -> AnyElement {
        let snapshot = self.snapshot().expect("modules page needs a snapshot");
        let mut trailing =
            vec![chip(slot_title(snapshot, &export.slot), Tone::Muted, cx).into_any_element()];
        if let Some(label) = export_badge(snapshot, &self.draft, export) {
            trailing.push(chip(label, Tone::Success, cx).into_any_element());
        }
        if let Some(page) = export_page(snapshot, &export.slot) {
            let key = if export.slot == CONTEXT_PROVIDER_SLOT {
                spot::export(&export.slot, &export.id)
            } else {
                spot::module(&export.slot, &export.id)
            };
            let mut destination = Destination::new(page.clone())
                .open(super::slots::implementation_disclosures(&export.slot))
                .spot(key);
            if page == PageId::Providers {
                destination.provider = Some(export.id.clone());
            }
            trailing.push(self.settings_link(
                hashed_id("open-slot", &(&export.slot, &export.id)),
                page_title(Some(snapshot), &page),
                destination,
                cx,
            ));
        }
        self.spotted(
            &spot::export(&export.slot, &export.id),
            export_row(export, trailing, cx),
            cx,
        )
    }
}

fn export_badge(
    snapshot: &ConfigBuilderSnapshot,
    draft: &Draft,
    export: &ConfigBuilderPluginExport,
) -> Option<&'static str> {
    // Context providers are registered independently of the context module's
    // configured sources. Registration alone does not select one for a turn.
    export_selected(snapshot, draft, export).then_some(if export.slot == CONTEXT_PROVIDER_SLOT {
        "подключён"
    } else {
        "выбран"
    })
}

fn type_icon(slot: &str, id: &str, cx: &App) -> Stateful<Div> {
    let title = match slot {
        TOOL_SLOT => "Tools".to_string(),
        HOOK_SLOT => "Hooks".to_string(),
        _ => slot.to_owned(),
    };
    div()
        .id(hashed_id("module-kind", &(slot, id)))
        .flex_none()
        .text_color(cx.theme().muted_foreground)
        .tip_text(title)
        .child(super::nav::page_icon(&slot_page(slot)).small())
}

/// One chip per actual capability, irrespective of the number of exports.
fn component_slots(plugin: &ConfigBuilderPlugin) -> BTreeSet<&str> {
    let mut slots: BTreeSet<_> = plugin
        .exports
        .iter()
        .map(|export| export.slot.as_str())
        .collect();
    if !plugin.tool_packs.is_empty() {
        slots.insert(TOOL_SLOT);
    }
    slots
}

fn export_row(
    export: &ConfigBuilderPluginExport,
    trailing: impl IntoIterator<Item = AnyElement>,
    cx: &App,
) -> kit::SettingsRow {
    item_row(
        h_flex()
            .min_w_0()
            .gap_2()
            .items_center()
            .child(type_icon(&export.slot, &export.id, cx))
            .child(named(
                hashed_id("export", &(&export.slot, &export.id)),
                export.id.clone(),
                export.description.clone().map(Into::into),
                Some(format!("{}/{}", export.slot, export.id).into()),
                cx,
            )),
        trailing,
    )
}
