//! Settings search over what the screen can show: pages, parameters of the
//! chosen modules, tools, modules, skills, connections and client rows. A
//! hit names its page, the disclosures on the way and the row to point at.

mod names;

use std::borrow::Cow;
use std::collections::HashSet;

use gpui_kit::*;
use proteus_contracts::app_protocol::addons::AppAddonsSnapshot;
use proteus_contracts::app_protocol::config_builder::ConfigBuilderSnapshot;
use proteus_contracts::domain::{ConfigField, ConfigValueSchema};

use super::SettingsView;
use super::client::{APPEARANCE_ROWS, CHAT_ROWS, TURN_INFO_ROWS, TURN_INFO_SECTION};
use super::mcp::{mcp_advanced_key, mcp_key};
use super::mcp_form;
use super::spot;
use super::tools::pack_key;
use crate::declarative::manifest::Installed;
use crate::settings::addons;
use crate::settings::catalog::{
    CONTEXT_PROVIDER_SLOT, CONTEXT_SLOT, HOOK_SLOT, MODEL_SLOT, POLICY_SLOT, PageId,
    SESSION_STORAGE_SLOT, TOOL_SLOT, builtin_page_groups, editable_field, exports, find_slot,
    missing_tools, module_info, page_description, page_title, selected_module, slot_pages,
};
use crate::settings::mcp::McpText;
use crate::settings::models::{ModelTarget, ModelText};
use crate::settings::{Draft, FieldPath};
use crate::shortcuts::Command;

/// More hits than fit the navigation column only scroll it.
const LIMIT: usize = 60;

pub(super) struct Hit {
    pub(super) title: String,
    pub(super) place: String,
    pub(super) target: spot::Destination,
    pub(super) extension: Option<&'static Installed>,
}

impl Hit {
    fn new(title: impl Into<String>, place: impl Into<String>, page: PageId) -> Self {
        Self {
            title: title.into(),
            place: place.into(),
            target: spot::Destination::new(page),
            extension: None,
        }
    }

    fn from_extension(entry: &'static Installed) -> Self {
        let page = PageId::Extension(entry.id().to_owned());
        let mut hit = Self::new(entry.manifest.title.as_str(), "Расширения", page);
        hit.extension = Some(entry);
        hit
    }

    fn spot(mut self, key: String) -> Self {
        self.target.spot = Some(key);
        self
    }

    fn open(mut self, keys: Vec<String>) -> Self {
        self.target.open = keys;
        self
    }
}

/// Exact titles and aliases come first, followed by title prefixes, other
/// name matches and finally descriptions. Ties keep navigation order.
struct Finder {
    terms: Vec<String>,
    description: String,
    hits: Vec<(u8, Hit)>,
    retained_by_rank: [usize; 4],
}

impl Finder {
    fn new(query: &str) -> Self {
        Self {
            terms: query.split_whitespace().map(fold).collect(),
            description: String::new(),
            hits: Vec::new(),
            retained_by_rank: [0; 4],
        }
    }

    fn add(&mut self, hit: Hit, texts: &[&str]) -> Option<&mut spot::Destination> {
        self.add_named(hit, &[], texts)
    }

    fn exact(&self, name: &str) -> bool {
        name.split_whitespace()
            .eq(self.terms.iter().map(String::as_str))
    }

    /// Index all names in one pass so a match in both an alias and the
    /// visible title still produces one row. The place can narrow a query
    /// ("MCP таймаут"), but never list every field of a page by itself.
    fn add_named(
        &mut self,
        hit: Hit,
        names: &[&str],
        texts: &[&str],
    ) -> Option<&mut spot::Destination> {
        let title = fold(&hit.title);
        let in_title = |term: &str| contains(&title, term);
        let in_name = |term: &str| in_title(term) || names.iter().any(|name| contains(name, term));
        let rank = if self.exact(&title) || names.iter().any(|name| self.exact(name)) {
            0
        } else if title.starts_with(self.terms.first()?.as_str())
            && self.terms.iter().all(|term| in_title(term))
        {
            1
        } else if self.terms.iter().all(|term| in_name(term)) {
            2
        } else {
            if self.hits.len() >= LIMIT {
                return None;
            }
            let rest = match texts {
                [] => Cow::Borrowed(""),
                [only] => Cow::Owned(fold(only)),
                _ => folded_description(texts, &mut self.description),
            };
            let mut place = None;
            let mut matched = false;
            for term in &self.terms {
                if in_name(term) || contains(&rest, term) {
                    matched = true;
                } else if self.terms.len() == 1
                    || !contains(place.get_or_insert_with(|| fold(&hit.place)), term)
                {
                    return None;
                }
            }
            if !matched {
                return None;
            }
            3
        };
        // Later ties cannot displace earlier hits of the same rank. Keep
        // discovery order here: field groups retarget their own appended hits.
        let retained = &mut self.retained_by_rank[usize::from(rank)];
        if *retained < LIMIT {
            *retained += 1;
            self.hits.push((rank, hit));
            return self.hits.last_mut().map(|(_, hit)| &mut hit.target);
        }
        None
    }

    /// A role card or JSON editor has one anchor for all its fields. Keep
    /// the best label before duplicate matches can crowd out later results.
    fn keep_best(&mut self, start: usize) {
        if let Some((best, rest)) = self.hits[start..].split_first_mut() {
            for other in rest {
                if other.0 < best.0 {
                    std::mem::swap(best, other);
                }
                self.retained_by_rank[usize::from(other.0)] -= 1;
            }
            self.hits.truncate(start + 1);
        }
    }

    fn finish(mut self) -> Vec<Hit> {
        self.hits.sort_by_key(|(rank, _)| *rank);
        // Multiple catalogs can report the same skill or tool.
        let mut seen = HashSet::new();
        self.hits
            .into_iter()
            .map(|(_, hit)| hit)
            .filter(|hit| {
                hit.target
                    .spot
                    .as_ref()
                    .is_none_or(|spot| seen.insert((hit.target.page.clone(), spot.clone())))
            })
            .take(LIMIT)
            .collect()
    }
}

fn fold(text: &str) -> String {
    let lower = text.to_lowercase();
    if lower.contains('ё') {
        lower.replace('ё', "е")
    } else {
        lower
    }
}

// Match abbreviations inside technical keys (view.turn_tps), but do not
// mistake the end of every https URL for a token rate.
fn contains(text: &str, term: &str) -> bool {
    text.contains(term)
        && (!matches!(term, "tps" | "fps" | "mcp" | "api")
            || text
                .split(|ch: char| !ch.is_alphanumeric())
                .any(|word| word == term))
}

fn folded_description<'a>(texts: &[&str], scratch: &'a mut String) -> Cow<'a, str> {
    scratch.clear();
    for (index, text) in texts.iter().enumerate() {
        if index != 0 {
            scratch.push('\n');
        }
        scratch.push_str(text);
    }
    if scratch.is_ascii() {
        scratch.make_ascii_lowercase();
        Cow::Borrowed(scratch)
    } else {
        // Keep whole-string Unicode lowercasing, including final sigma.
        Cow::Owned(fold(scratch))
    }
}

fn search_pages(snapshot: Option<&ConfigBuilderSnapshot>, finder: &mut Finder) {
    for (group, pages) in builtin_page_groups(snapshot) {
        let group_query = finder.exact(&fold(group));
        for page in pages {
            let about = page_description(snapshot, &page);
            let slot = match &page {
                PageId::Slot(slot) => slot.as_str(),
                _ => "",
            };
            finder.add_named(
                Hit::new(page_title(snapshot, &page), group, page.clone()),
                names::page(&page),
                &[&about, slot, if group_query { group } else { "" }],
            );
        }
    }
}

impl SettingsView {
    pub(super) fn search(&self, query: &str, cx: &App) -> Vec<Hit> {
        let mut finder = Finder::new(query);
        if finder.terms.is_empty() {
            return Vec::new();
        }
        let snapshot = self.snapshot();
        search_pages(snapshot, &mut finder);
        for entry in self.extension_page_entries(cx) {
            finder.add(
                Hit::from_extension(entry),
                &[entry.id(), &entry.manifest.description],
            );
        }
        search_client_rows(&mut finder);
        let place = page_title(None, &PageId::Shortcuts);
        for command in Command::ALL {
            finder.add(
                Hit::new(command.title(), place.clone(), PageId::Shortcuts)
                    .spot(spot::row(command.title())),
                &[command.id(), "сочетание клавиш"],
            );
        }
        if let Some(snapshot) = snapshot {
            self.search_profile(snapshot, &mut finder);
            search_addons(&self.draft, self.addons(), &mut finder);
        }
        finder.finish()
    }

    fn search_profile(&self, snapshot: &ConfigBuilderSnapshot, finder: &mut Finder) {
        for (name, mode) in &self.draft.modes {
            let key = super::modes::mode_key(name);
            finder.add(
                Hit::new(
                    mode.title.as_deref().unwrap_or(name),
                    page_title(Some(snapshot), &PageId::Modes),
                    PageId::Modes,
                )
                .open(vec![key.clone()])
                .spot(key),
                &[name],
            );
        }
        let model_targets = std::iter::once((
            ModelTarget::Root,
            "",
            ModelTarget::Root.configured(&self.draft),
        ))
        .chain(snapshot.model_roles.iter().map(|role| {
            (
                ModelTarget::Role(role.name.clone()),
                role.description.as_str(),
                self.draft.model_for_role(role),
            )
        }));
        let models = page_title(None, &PageId::Models);
        for (target, description, model) in model_targets {
            let key = spot::model_target(&target);
            let title = match &target {
                ModelTarget::Root => "Основной агент",
                ModelTarget::Role(name) => name,
            };
            let first = finder.hits.len();
            let place = format!("{models} · {title}");
            let hit = |label: &str| {
                let place = if label == title { &models } else { &place };
                let hit = Hit::new(label, place, PageId::Models).spot(key.clone());
                if target == ModelTarget::Root {
                    hit
                } else {
                    hit.open(vec![key.clone()])
                }
            };
            finder.add(
                hit(title),
                &[description, model.map_or("", |model| &model.model)],
            );
            let writable = target.choice_writable(snapshot);
            let provider = model.map_or("", |model| model.provider.as_str());
            if writable && !snapshot.models_writable {
                finder.add_named(hit("Модель профиля"), &["модель", "ID модели"], &[provider]);
            } else if writable || model.is_some() {
                finder.add_named(hit("Провайдер"), &["подключение"], &[provider]);
            }
            if let Some(model) = model {
                let row = |title: &str, advanced: bool| {
                    let mut entry = hit(title).spot(spot::model_row(&target, title));
                    if advanced {
                        entry.target.open.push(spot::model_advanced(&target));
                    }
                    entry
                };
                for field in ModelText::ALL {
                    if field == ModelText::Model && writable && !snapshot.models_writable {
                        continue;
                    }
                    let names: &[&str] = match field {
                        ModelText::Model => &["model", "ID модели"],
                        ModelText::Effort => &["reasoning.effort", "effort", "уровень рассуждений"],
                        ModelText::Budget => &["reasoning.budget_tokens", "бюджет рассуждения"],
                        ModelText::Efforts => &["reasoning_efforts", "доступные уровни effort"],
                    };
                    finder.add_named(
                        row(
                            field.title(),
                            matches!(field, ModelText::Budget | ModelText::Efforts),
                        ),
                        names,
                        &[&model.model],
                    );
                }
                finder.add_named(
                    row("Потоковый ответ", true),
                    &["stream", "стриминг"],
                    &[&model.model],
                );
                finder.add_named(
                    row("Сводка рассуждений", false),
                    &["reasoning.summary", "краткие рассуждения"],
                    &[&model.model],
                );
            }
            finder.keep_best(first);
        }
        let providers = page_title(None, &PageId::Providers);
        for module in &snapshot.model_modules {
            let kind = module
                .config_schema
                .as_ref()
                .and_then(|schema| super::providers::declaration(&schema.fields).0);
            finder.add_named(
                Hit::new(&module.id, &providers, PageId::Providers)
                    .spot(spot::module(MODEL_SLOT, &module.id)),
                &[&fold(kind.unwrap_or_default())],
                &[module.description.as_deref().unwrap_or("")],
            );
            let place = format!("{providers} · {}", module.id);
            self.search_params(
                snapshot,
                finder,
                MODEL_SLOT,
                &module.id,
                &PageId::Providers,
                &place,
                &[],
            );
        }
        for page in slot_pages(Some(snapshot)) {
            let slot = match &page {
                PageId::Modes => POLICY_SLOT,
                PageId::Slot(slot) => slot.as_str(),
                _ => continue,
            };
            let name = page_title(Some(snapshot), &page);
            if slot == SESSION_STORAGE_SLOT {
                // Only the active export can expose the separate startup control.
                if find_slot(snapshot, slot).is_some()
                    && let Some(id) = selected_module(snapshot, &self.draft, slot)
                {
                    finder.add(
                        Hit::new(id, &name, page.clone()).spot(spot::module(slot, id)),
                        &[],
                    );
                    if super::storage::supported(snapshot, id) {
                        finder.add_named(
                            Hit::new("Формат новых чатов", name, page.clone())
                                .spot(super::storage::SPOT.into()),
                            &["new_conversations", "conversation"],
                            &["следующий запуск агента", "формат хранения"],
                        );
                    }
                }
                continue;
            }
            let open = super::slots::implementation_disclosures(slot);
            for module in find_slot(snapshot, slot)
                .map(|info| info.modules.as_slice())
                .unwrap_or_default()
            {
                finder.add(
                    Hit::new(&module.id, format!("{name} · реализация"), page.clone())
                        .open(open.clone())
                        .spot(spot::module(slot, &module.id)),
                    &[module.description.as_deref().unwrap_or_default()],
                );
            }
            if let Some(module) = selected_module(snapshot, &self.draft, slot) {
                let place = format!("{name} · {module}");
                self.search_params(snapshot, finder, slot, module, &page, &place, &open);
            }
            if slot != CONTEXT_SLOT {
                continue;
            }
            for (plugin, export) in exports(snapshot, CONTEXT_PROVIDER_SLOT) {
                finder.add(
                    Hit::new(
                        &export.id,
                        format!("{name} · поставщик контекста"),
                        page.clone(),
                    )
                    .spot(spot::export(CONTEXT_PROVIDER_SLOT, &export.id)),
                    &[
                        export.description.as_deref().unwrap_or_default(),
                        &plugin.id,
                    ],
                );
                let open = [format!("params:{CONTEXT_PROVIDER_SLOT}:{}", export.id)];
                let place = format!("{name} · {}", export.id);
                self.search_params(
                    snapshot,
                    finder,
                    CONTEXT_PROVIDER_SLOT,
                    &export.id,
                    &page,
                    &place,
                    &open,
                );
            }
        }
        search_tools(snapshot, &self.draft, finder);
        let hooks = page_title(None, &PageId::Hooks);
        for module in &snapshot.hook_modules {
            finder.add(
                Hit::new(&module.id, &hooks, PageId::Hooks).spot(spot::hook(&module.id)),
                &[module.description.as_deref().unwrap_or_default()],
            );
            let page = PageId::Hooks;
            let place = format!("{hooks} · {}", module.id);
            let open = [format!("params:{HOOK_SLOT}:{}", module.id)];
            self.search_params(
                snapshot, finder, HOOK_SLOT, &module.id, &page, &place, &open,
            );
        }
        let modules = page_title(None, &PageId::Modules);
        let tools = page_title(None, &PageId::Tools);
        for plugin in &snapshot.plugins {
            finder.add(
                Hit::new(&plugin.id, &modules, PageId::Modules).spot(spot::component(&plugin.id)),
                &[plugin.description.as_deref().unwrap_or_default()],
            );
            for pack in &plugin.tool_packs {
                let key = pack_key(&plugin.id, &pack.id);
                let about = plugin
                    .exports
                    .iter()
                    .find(|export| export.slot == TOOL_SLOT && export.id == pack.id)
                    .and_then(|export| export.description.as_deref())
                    .unwrap_or_default();
                finder.add(
                    Hit::new(
                        &pack.id,
                        format!("{modules} · {} · пакет инструментов", plugin.id),
                        PageId::Modules,
                    )
                    .spot(key.clone()),
                    &[about],
                );
                let place = format!("{tools} · {}", pack.id);
                let open = [format!("params:{TOOL_SLOT}:{}", pack.id)];
                self.search_params(
                    snapshot,
                    finder,
                    TOOL_SLOT,
                    &pack.id,
                    &PageId::Tools,
                    &place,
                    &open,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn search_params(
        &self,
        snapshot: &ConfigBuilderSnapshot,
        finder: &mut Finder,
        slot: &str,
        module: &str,
        page: &PageId,
        place: &str,
        open: &[String],
    ) {
        let Some(schema) = module_info(snapshot, slot, module).and_then(|info| info.schema) else {
            return;
        };
        if schema.fields.is_empty() {
            return;
        }
        let scope = Scope { slot, module, page };
        let first = finder.hits.len();
        let controls = if slot == MODEL_SLOT {
            super::providers::declaration(&schema.fields).1
        } else {
            &schema.fields
        };
        scope.fields(finder, controls, None, place, &mut open.to_vec());
        if finder.hits.len() > first && self.is_json(slot, module) {
            finder.keep_best(first);
            let hit = &mut finder.hits[first].1;
            hit.place.push_str(" · JSON");
            open.clone_into(&mut hit.target.open);
            hit.target.spot = Some(spot::params_json(slot, module));
        }
    }
}

// Like the MCP and package pages, profile entries are available even while
// discovery is pending. Index names and field metadata, never field values.
fn search_addons(draft: &Draft, addons: Option<&AppAddonsSnapshot>, finder: &mut Finder) {
    let skills = page_title(None, &PageId::Skills);
    for (provider, skill) in addons.into_iter().flat_map(addons::skills) {
        finder.add(
            Hit::new(&skill.id, &skills, PageId::Skills).spot(spot::skill(&skill.id)),
            &[&skill.name, &skill.description, provider],
        );
    }
    let mcp = page_title(None, &PageId::Mcp);
    for server in addons::mcp_servers(draft, addons) {
        finder.add(
            Hit::new(server.name, &mcp, PageId::Mcp)
                .open(vec![mcp_key(server.name)])
                .spot(spot::mcp(server.name)),
            &[server.package.unwrap_or_default()],
        );
        if server.configured.is_some() {
            search_mcp_fields(finder, server.name, &format!("{mcp} · {}", server.name));
        }
    }
    let packages = page_title(None, &PageId::Packages);
    for package in &draft.addons.addons.plugins {
        let state = addons.and_then(|addons| addons::package_state(addons, &package.path));
        let title = state
            .and_then(|state| state.name.as_deref())
            .or_else(|| package.path.file_name()?.to_str())
            .unwrap_or("Пакет");
        let about = state.and_then(|state| state.description.as_deref());
        finder.add(
            Hit::new(title, &packages, PageId::Packages).spot(spot::package(&package.path)),
            &[about.unwrap_or_default()],
        );
    }
}

fn search_mcp_fields(finder: &mut Finder, server: &str, place: &str) {
    let full_key = finder
        .terms
        .iter()
        .any(|word| word.starts_with("tools.mcp_servers."));
    let mut add = |(title, key): (&str, &str), advanced: bool| {
        let hit = Hit::new(title, place, PageId::Mcp);
        let alias = if key == "timeout_ms" {
            "таймаут"
        } else {
            ""
        };
        let path = full_key.then(|| format!("tools.mcp_servers.{key}"));
        if let Some(target) =
            finder.add_named(hit, &[key, alias, path.as_deref().unwrap_or_default()], &[])
        {
            target.spot = Some(mcp_form::field_spot(server, key));
            target.open.push(mcp_key(server));
            if advanced {
                target.open.push(mcp_advanced_key(server));
            }
        }
    };
    for field in McpText::ALL {
        let (title, _, key) = mcp_form::describe_field(field);
        add((title, key), mcp_form::ADVANCED.contains(&field));
    }
    add(mcp_form::SAFETY, false);
    add(mcp_form::PARALLEL, true);
}

fn search_client_rows(finder: &mut Finder) {
    for (page, section, rows) in [
        (PageId::Chat, "", CHAT_ROWS.as_slice()),
        (PageId::Chat, TURN_INFO_SECTION, TURN_INFO_ROWS.as_slice()),
        (PageId::Appearance, "", APPEARANCE_ROWS.as_slice()),
    ] {
        let mut place = page_title(None, &page);
        if !section.is_empty() {
            place.push_str(" · ");
            place.push_str(section);
        }
        let aliases = if section == TURN_INFO_SECTION {
            "подписи ответов подписи сообщений сведения об ответе footer"
        } else {
            ""
        };
        for row in rows {
            finder.add_named(
                Hit::new(row.title, &place, page.clone()).spot(spot::row(row.title)),
                names::preference(row.field),
                &[row.about.unwrap_or_default(), section, aliases],
            );
        }
    }
}

/// All editable tool rows, including stale enabled names, share Tools.
fn search_tools(snapshot: &ConfigBuilderSnapshot, draft: &Draft, finder: &mut Finder) {
    let tools = page_title(None, &PageId::Tools);
    for tool in &snapshot.tools {
        let mut hit = Hit::new(&tool.name, &tools, PageId::Tools);
        hit.target = super::tools::tool_target(&tool.name);
        finder.add(hit, &[&tool.description, &tool.source]);
    }
    for name in missing_tools(snapshot, draft) {
        finder.add(
            Hit::new(
                name,
                format!("{tools} · недоступный инструмент"),
                PageId::Tools,
            )
            .spot(spot::tool(name)),
            &["недоступный не найден"],
        );
    }
}

/// Parameters of one module on one page.
struct Scope<'a> {
    slot: &'a str,
    module: &'a str,
    page: &'a PageId,
}

impl Scope<'_> {
    /// Fields of one object level; advanced ones and nested groups add their
    /// disclosures to the way.
    fn fields(
        &self,
        finder: &mut Finder,
        fields: &[ConfigField],
        parent: Option<&FieldPath>,
        place: &str,
        way: &mut Vec<String>,
    ) {
        let scope = crate::settings::form_scope(
            self.slot,
            self.module,
            parent.map_or(&[], |path| path.keys.as_slice()),
        );
        let parent_depth = way.len();
        let prefix = parent
            .filter(|_| finder.terms.iter().any(|word| word.contains('.')))
            .map(FieldPath::dotted);
        for field in fields.iter().filter(|field| editable_field(field)) {
            let dotted = prefix
                .as_ref()
                .map(|prefix| format!("{prefix}.{}", field.key));
            let target = finder.add(
                Hit::new(&field.title, place, self.page.clone()),
                &[
                    dotted.as_deref().unwrap_or(&field.key),
                    &field.description,
                    field
                        .section
                        .as_ref()
                        .map_or("", |section| section.title.as_str()),
                    field
                        .section
                        .as_ref()
                        .map_or("", |section| section.description.as_str()),
                ],
            );
            let nested = match &field.value {
                ConfigValueSchema::Object { fields } if !fields.is_empty() => Some(fields),
                _ => None,
            };
            if target.is_none() && nested.is_none() {
                continue;
            }
            let path = match parent {
                None => FieldPath::new(self.slot, self.module, &field.key),
                Some(parent) => parent.child(&field.key),
            };
            if field.advanced {
                if parent.is_none() && self.page == &PageId::Providers {
                    way.push(super::providers::advanced_key(self.module));
                } else {
                    way.push(format!(
                        "advanced:{}",
                        crate::settings::section_scope(&scope, field)
                    ));
                }
            }
            if let Some(target) = target {
                target.open.clone_from(way);
                target.spot = Some(spot::field(&path));
            }
            if let Some(nested) = nested {
                way.push(format!(
                    "group:{}",
                    crate::settings::form_scope(self.slot, self.module, &path.keys)
                ));
                let place = format!("{place} · {}", field.title);
                self.fields(finder, nested, Some(&path), &place, way);
            }
            way.truncate(parent_depth);
        }
    }
}

#[cfg(test)]
mod tests;
