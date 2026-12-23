// Адаптировано из Zed: crates/settings_ui/src/pages/tool_permissions_setup.rs
// (open tool rows within the page's scroll container).
//! Canonical Tools controls, pack parameters and residual origin groups.

use std::collections::{BTreeMap, HashSet};

use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use proteus_contracts::app_protocol::config_builder::{
    ConfigBuilderPlugin, ConfigBuilderTool, ConfigBuilderToolPack,
};

use super::SettingsView;
use super::spot::Destination;
use super::widgets::{
    Tone, card, changed_dot, chip, hashed_id, item_row, named, note, section, switch_row,
};
use crate::settings::Draft;
use crate::settings::addons::{ToolOrigin, package_state, tool_origin};
use crate::settings::catalog::{PageId, TOOL_SLOT, ToolPlacement, missing_tools};
use crate::ui::kit;
use crate::ui::kit::Hint as _;
use crate::ui::prefs;

pub(super) fn pack_key(component: &str, module: &str) -> String {
    format!("pack:{component}:{module}")
}

/// A draft switch changes the next profile. Registration describes the
/// running profile, and is meaningful only for an unchanged, enabled tool.
pub(super) struct ToolState {
    pub(super) on: bool,
    pub(super) changed: bool,
    pub(super) unavailable: bool,
}

pub(super) fn tool_state(tool: &ConfigBuilderTool, draft: &Draft, baseline: &Draft) -> ToolState {
    let on = tool.runtime_managed || draft.tools.contains(&tool.name);
    let changed = !tool.runtime_managed && on != baseline.tools.contains(&tool.name);
    ToolState {
        on,
        changed,
        unavailable: on && !changed && !tool.registered,
    }
}

impl SettingsView {
    pub(super) fn tools_page(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let Some(snapshot) = self.snapshot() else {
            return Vec::new();
        };
        let enabled = snapshot
            .tools
            .iter()
            .filter(|tool| tool.runtime_managed || self.draft.tools.contains(&tool.name))
            .count();
        let placements = ToolPlacement::new(snapshot);
        let mut bodies = Vec::new();
        for plugin in &snapshot.plugins {
            for pack in &plugin.tool_packs {
                bodies.extend(self.tool_pack_group(plugin, pack, &placements, cx));
            }
        }
        bodies.extend(self.tool_groups(&placements, cx));
        if bodies.is_empty() {
            bodies.push(note("Ничего не найдено.", cx).into_any_element());
        }
        let search = crate::ui::search::field(&self.tool_search)
            .small()
            .cleanable(true)
            .w(prefs::scaled(260.));
        vec![
            section(
                if snapshot.tools.len() > 1 {
                    format!("Инструменты · {enabled} из {}", snapshot.tools.len())
                } else {
                    "Инструменты".into()
                },
                None,
                Some(search.into_any_element()),
                v_flex().gap_4().children(bodies),
                cx,
            )
            .into_any_element(),
        ]
    }

    fn tool_pack_group(
        &self,
        plugin: &ConfigBuilderPlugin,
        pack: &ConfigBuilderToolPack,
        placements: &ToolPlacement<'_>,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let pick = |name| match placements.get(name) {
            Some((tool, placed)) => (self.tool_query.matches_tool(tool)
                && placed
                    .is_some_and(|(owner, group)| owner.id == plugin.id && group.id == pack.id))
            .then_some((name, Some(tool))),
            None => self.tool_query.is_empty().then_some((name, None)),
        };
        let mut names = pack.tools.iter().map(String::as_str);
        // A search consumes the first match. Keep it and continue with the remaining names.
        let first = if self.tool_query.is_empty() {
            None
        } else {
            Some(names.find_map(pick)?)
        };
        let key = pack_key(&plugin.id, &pack.id);
        let source = self.settings_link(
            hashed_id("pack-source", &key),
            "Открыть модуль",
            Destination::new(PageId::Modules).spot(key.clone()),
            cx,
        );
        let changed = self.draft.module_config(TOOL_SLOT, &pack.id)
            != self.baseline.module_config(TOOL_SLOT, &pack.id);
        let title = h_flex()
            .min_w_0()
            .gap_2()
            .items_center()
            .child(named(
                hashed_id("tool-pack-title", &key),
                format!("{} / {}", plugin.id, pack.id),
                crate::settings::catalog::pack_description(plugin, pack)
                    .map(|text| text.to_owned().into()),
                None,
                cx,
            ))
            .when(changed, |line| line.child(changed_dot(cx)));
        let mut rows = vec![self.spotted(&key, item_row(title, [source]), cx)];
        let mut shown: HashSet<_> = first.iter().map(|(name, _)| *name).collect();
        let rest = names.filter(|name| shown.insert(*name)).filter_map(pick);
        for (name, tool) in first.into_iter().chain(rest) {
            if let Some(tool) = tool {
                rows.push(self.tool_row(tool, cx));
            } else {
                rows.push(
                    item_row(
                        named(
                            hashed_id("pack-missing-name", &(&plugin.id, &pack.id, name)),
                            name.to_owned(),
                            None,
                            None,
                            cx,
                        ),
                        [chip("нет в списке инструментов", Tone::Warning, cx).into_any_element()],
                    )
                    .into_any_element(),
                );
            }
        }
        if pack.tools.is_empty() {
            rows.push(note("Пакет не сообщил инструментов.", cx).into_any_element());
        }
        rows.extend(self.params_disclosure(TOOL_SLOT, &pack.id, cx));
        Some(card(rows, cx))
    }

    /// Tools not actually placed in a process pack keep their reported origin.
    fn tool_groups(&self, placements: &ToolPlacement<'_>, cx: &Context<Self>) -> Vec<AnyElement> {
        let Some(snapshot) = self.snapshot() else {
            return Vec::new();
        };
        let mut groups = BTreeMap::<ToolOrigin<'_>, Vec<&ConfigBuilderTool>>::new();
        for tool in snapshot.tools.iter().filter(|tool| {
            placements.pack(&tool.name).is_none() && self.tool_query.matches_tool(tool)
        }) {
            groups
                .entry(tool_origin(tool, self.addons()))
                .or_default()
                .push(tool);
        }
        let mut bodies: Vec<AnyElement> = groups
            .into_iter()
            .map(|(origin, tools)| {
                section(
                    origin_title(origin),
                    None,
                    self.tool_source_action(origin, cx),
                    card(tools.into_iter().map(|tool| self.tool_row(tool, cx)), cx),
                    cx,
                )
                .into_any_element()
            })
            .collect();
        let missing: Vec<_> = missing_tools(snapshot, &self.draft)
            .filter(|name| self.tool_query.matches_name(name))
            .collect();
        if !missing.is_empty() {
            bodies.push(
                section(
                    "Недоступные инструменты",
                    None,
                    None,
                    card(
                        missing.iter().map(|name| self.missing_tool_row(name, cx)),
                        cx,
                    ),
                    cx,
                )
                .into_any_element(),
            );
        }
        bodies
    }

    /// Source links use the same exact row navigation as settings search.
    fn tool_source_action(&self, origin: ToolOrigin<'_>, cx: &Context<Self>) -> Option<AnyElement> {
        let target = match origin {
            ToolOrigin::Module { component, module } => {
                let plugin = self
                    .snapshot()?
                    .plugins
                    .iter()
                    .find(|plugin| plugin.id == component)?;
                let key = pack_key(component, module);
                if plugin.tool_packs.iter().any(|pack| pack.id == module) {
                    Destination::new(PageId::Modules).spot(key)
                } else {
                    Destination::new(PageId::Modules).spot(super::spot::component(component))
                }
            }
            ToolOrigin::Mcp { server, .. } => {
                let addons = self.addons()?;
                if crate::settings::addons::package_servers(addons)
                    .any(|entry| entry.name == server)
                {
                    Destination::package_mcp(server)
                } else {
                    let mut rows = self
                        .draft
                        .addons
                        .mcp_servers
                        .iter()
                        .enumerate()
                        .filter(|(_, entry)| entry.name == server);
                    match (rows.next(), rows.next()) {
                        (Some((ix, _)), None) => Destination::profile_mcp(self.mcp_rows.at(ix)),
                        _ => Destination::new(PageId::Mcp),
                    }
                }
            }
            ToolOrigin::Package(package) => {
                let addons = self.addons()?;
                let entry = self.draft.addons.addons.plugins.iter().find(|entry| {
                    package_state(addons, &entry.path).and_then(|state| state.name.as_deref())
                        == Some(package)
                        || entry.path.to_string_lossy() == package
                })?;
                Destination::new(PageId::Packages).spot(super::spot::package(&entry.path))
            }
            ToolOrigin::Source(_) => return None,
        };
        Some(self.settings_link(
            hashed_id("tool-source", &origin_title(origin)),
            "Открыть источник",
            target,
            cx,
        ))
    }

    pub(super) fn tool_row(&self, tool: &ConfigBuilderTool, cx: &Context<Self>) -> AnyElement {
        let ToolState {
            on,
            changed,
            unavailable,
        } = tool_state(tool, &self.draft, &self.baseline);
        let mut chips = vec![chip(
            match tool.safety.as_str() {
                "ReadOnly" => "Чтение",
                "WritesFiles" => "Изменение файлов",
                "RunsCommands" => "Команды",
                "Network" => "Сеть",
                "Dangerous" => "Опасные действия",
                other => other,
            }
            .to_owned(),
            if tool.safety == "Dangerous" {
                Tone::Danger
            } else {
                Tone::Muted
            },
            cx,
        )];
        if unavailable {
            chips.push(chip("Недоступен", Tone::Warning, cx));
        }
        let name = tool.name.clone();
        let switch = kit::switch(hashed_id("tool-switch", &tool.name))
            .checked(on)
            .disabled(tool.runtime_managed)
            .hint(
                if tool.runtime_managed {
                    "Включается автоматически"
                } else {
                    "Доступность инструмента для агента; разрешения задаёт политика"
                },
                cx,
            )
            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                let checked = *checked;
                this.update_draft(cx, |draft| draft.set_tool(&name, checked));
            }));
        let label = named(
            hashed_id("tool-name", &tool.name),
            tool.name.clone(),
            Some(tool.description.clone().into()),
            Some(format!("Источник: {}", tool.source).into()),
            cx,
        );
        self.spotted(
            &super::spot::tool(&tool.name),
            switch_row(label, changed, chips, switch, cx),
            cx,
        )
    }

    fn missing_tool_row(&self, name: &str, cx: &Context<Self>) -> AnyElement {
        let target = name.to_string();
        let switch = kit::switch(hashed_id("missing-tool", &name))
            .checked(true)
            .hint("Убрать из разрешённых", cx)
            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                let checked = *checked;
                this.update_draft(cx, |draft| draft.set_tool(&target, checked));
            }));
        self.spotted(
            &super::spot::tool(name),
            item_row(
                named(
                    hashed_id("missing-tool-name", &name),
                    name.to_string(),
                    None,
                    None,
                    cx,
                ),
                [
                    chip("Не найден в текущей сборке", Tone::Danger, cx).into_any_element(),
                    switch.into_any_element(),
                ],
            ),
            cx,
        )
    }
}

/// The canonical row and the disclosures needed to mount it.
pub(super) fn tool_target(name: &str) -> Destination {
    // Pack tool rows are always visible; only their parameters fold.
    Destination::new(PageId::Tools).spot(super::spot::tool(name))
}

fn origin_title(origin: ToolOrigin<'_>) -> String {
    match origin {
        ToolOrigin::Module { component, module } => format!("Модуль · {component} / {module}"),
        ToolOrigin::Mcp {
            package: Some(package),
            server,
        } => format!("MCP · {server} · пакет {package}"),
        ToolOrigin::Mcp {
            package: None,
            server,
        } => format!("MCP · {server}"),
        ToolOrigin::Package(package) => format!("Пакет · {package}"),
        ToolOrigin::Source("builtin:builtin") => "Встроенные инструменты".to_string(),
        ToolOrigin::Source("") => "Источник не указан".to_string(),
        ToolOrigin::Source(source) => format!("Источник · {source}"),
    }
}
