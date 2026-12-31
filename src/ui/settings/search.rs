//! Settings search over what the screen can show: pages, parameters of the
//! chosen modules, tools, modules, skills, connections and client rows. A
//! hit names its page, the disclosures on the way and the row to point at.

mod names;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use crate::settings::addons::LiveAddons;
use gpui_kit::*;
use proteus_contracts::app_protocol::config_builder::{ConfigBuilderModule, ConfigBuilderSnapshot};
use proteus_contracts::domain::{ConfigField, ConfigValueSchema, ModuleConfigSchema};

use super::SettingsView;
use super::client::{APPEARANCE_ROWS, CHAT_ROWS, TURN_INFO_ROWS, TURN_INFO_SECTION};
use super::mcp_form;
use super::models::{ADVANCED_FIELDS, ADVANCED_SWITCH, BASIC_SWITCH, PROFILE_MODEL_TITLE};
use super::spot;
use super::tools::pack_key;
use crate::declarative::manifest::Installed;
use crate::settings::addons;
use crate::settings::catalog::{
    CONTEXT_PROVIDER_SLOT, CONTEXT_SLOT, HOOK_SLOT, MODEL_SLOT, PageId, SESSION_STORAGE_SLOT,
    TOOL_SLOT, builtin_page_groups, editable_field, exports, find_slot, missing_tools, module_info,
    ordered_page_slots, page_text, page_title, selected_module, slot_page,
};
use crate::settings::mcp::McpText;
use crate::settings::models::{ModelAccess, ModelTarget, ModelText};
use crate::settings::{Draft, FieldPath};
use crate::shortcuts::Command;

/// More hits than fit the navigation column only scroll it.
const LIMIT: usize = 60;

pub(super) struct Hit {
    pub(super) title: String,
    pub(super) place: String,
    pub(super) target: spot::Destination,
    pub(super) extension: Option<std::sync::Arc<Installed>>,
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

    fn from_extension(entry: std::sync::Arc<Installed>) -> Self {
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
        let rank = self.rank(&hit.title, &hit.place, names, texts)?;
        self.accept(rank, || hit)
    }

    fn add_lazy(
        &mut self,
        title: &str,
        place: &str,
        texts: &[&str],
        make_hit: impl FnOnce() -> Hit,
    ) -> Option<&mut spot::Destination> {
        let rank = self.rank(title, place, &[], texts)?;
        self.accept(rank, make_hit)
    }

    fn rank(&mut self, title: &str, place: &str, names: &[&str], texts: &[&str]) -> Option<u8> {
        self.rank_folded(&folded_label(title), place, &mut None, names, texts)
    }

    fn rank_folded<'a>(
        &mut self,
        title: &str,
        place: &'a str,
        folded_place: &mut Option<Cow<'a, str>>,
        names: &[&str],
        texts: &[&str],
    ) -> Option<u8> {
        let in_title = |term: &str| contains(title, term);
        let in_name = |term: &str| in_title(term) || names.iter().any(|name| contains(name, term));
        let mut in_place = |term: &str| {
            self.terms.len() > 1
                && contains(
                    folded_place.get_or_insert_with(|| folded_label(place)),
                    term,
                )
        };
        let rank = if self.exact(title) || names.iter().any(|name| self.exact(name)) {
            0
        } else if title.starts_with(self.terms.first()?.as_str())
            && self.terms.iter().all(|term| in_title(term))
        {
            1
        } else if self.terms.iter().all(|term| in_name(term))
            || (self.terms.len() > 1
                && self.terms.iter().any(|term| in_name(term))
                && self
                    .terms
                    .iter()
                    .all(|term| in_name(term) || in_place(term)))
        {
            // A field named together with its section still beats incidental
            // text matches (e.g. “ID” inside the name of a provider).
            2
        } else {
            if self.hits.len() >= LIMIT {
                return None;
            }
            let rest = match texts {
                [] => Cow::Borrowed(""),
                [only] => folded_label(only),
                _ => folded_description(texts, &mut self.description),
            };
            let mut matched = false;
            for term in &self.terms {
                if in_name(term) || contains(&rest, term) {
                    matched = true;
                } else if !in_place(term) {
                    return None;
                }
            }
            if !matched {
                return None;
            }
            3
        };
        Some(rank)
    }

    fn accept(
        &mut self,
        rank: u8,
        make_hit: impl FnOnce() -> Hit,
    ) -> Option<&mut spot::Destination> {
        // Later ties cannot displace earlier hits of the same rank. Keep
        // discovery order here: field groups retarget their own appended hits.
        let retained = &mut self.retained_by_rank[usize::from(rank)];
        if *retained < LIMIT {
            *retained += 1;
            self.hits.push((rank, make_hit()));
            return self.hits.last_mut().map(|(_, hit)| &mut hit.target);
        }
        None
    }

    fn add_named_lazy(
        &mut self,
        title: &str,
        place: &str,
        names: &[&str],
        texts: &[&str],
        make_hit: impl FnOnce() -> Hit,
    ) {
        if let Some(rank) = self.rank(title, place, names, texts) {
            self.accept(rank, make_hit);
        }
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

fn folded_label(text: &str) -> Cow<'_, str> {
    if text
        .bytes()
        .all(|byte| byte.is_ascii() && !byte.is_ascii_uppercase())
    {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(fold(text))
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
        && (!matches!(term, "tps" | "fps" | "ram" | "pss" | "mcp" | "api")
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

/// The ID destination is the profile selector when its catalogue is
/// inherited, and a text/picker row only when the page actually renders one.
fn search_models(draft: &Draft, snapshot: &ConfigBuilderSnapshot, finder: &mut Finder) {
    let model_targets = std::iter::once((
        ModelTarget::Root,
        PROFILE_MODEL_TITLE,
        ModelTarget::Root.configured(draft),
    ))
    .chain(snapshot.model_roles.iter().map(|role| {
        (
            ModelTarget::Role(role.name.clone()),
            role.description.as_str(),
            draft.model_for_role(role),
        )
    }));
    let models = page_title(None, &PageId::Models);
    for (target, description, model) in model_targets {
        let title = match &target {
            ModelTarget::Root => "Основной агент",
            ModelTarget::Role(name) => name,
        };
        let first = finder.hits.len();
        let place = format!("{models} · {title}");
        let place_for = |label: &str| {
            if label == title {
                models.as_str()
            } else {
                place.as_str()
            }
        };
        // Most rows are not admitted. Build their focus paths and disclose
        // keys only when ranking actually needs to keep a destination.
        let key = std::cell::LazyCell::new(|| spot::model_target(&target));
        let hit = |label: &str, anchor: String| {
            let hit = Hit::new(label, place_for(label), PageId::Models).spot(anchor);
            if target == ModelTarget::Root {
                hit
            } else {
                hit.open(vec![(*key).clone()])
            }
        };
        finder.add_lazy(
            title,
            place_for(title),
            &[description, model.map_or("", |model| &model.model)],
            || hit(title, (*key).clone()),
        );
        let access = target.access(snapshot);
        if access.has_selector(model.is_some()) {
            let provider = model.map_or("", |model| model.provider.as_str());
            let names: &[&str] = match access {
                ModelAccess::AliasOnly => names::model_field(ModelText::Model),
                _ => &["подключение"],
            };
            let label = access.selector_title();
            finder.add_named_lazy(label, place_for(label), names, &[provider], || {
                hit(label, (*key).clone())
            });
        }
        if let Some(model) = model {
            let mut add = |label: &str, advanced: bool, names: &[&str]| {
                finder.add_named_lazy(label, place_for(label), names, &[&model.model], || {
                    let mut entry = hit(label, spot::model_row(&target, label));
                    if advanced {
                        entry.target.open.push(spot::model_advanced(&target));
                    }
                    entry
                });
            };
            for &field in access.basic_fields().iter().chain(&ADVANCED_FIELDS) {
                add(
                    field.title(),
                    ADVANCED_FIELDS.contains(&field),
                    names::model_field(field),
                );
            }
            add(ADVANCED_SWITCH.title, true, &ADVANCED_SWITCH.names);
            add(BASIC_SWITCH.title, false, &BASIC_SWITCH.names);
        }
        finder.keep_best(first);
    }
}

fn search_pages(snapshot: Option<&ConfigBuilderSnapshot>, finder: &mut Finder) {
    for (group, pages) in builtin_page_groups(snapshot) {
        let group_query = finder.exact(&fold(group));
        for page in pages {
            let (title, about) = page_text(snapshot, &page);
            let slot = match &page {
                PageId::Slot(slot) => slot.as_str(),
                _ => "",
            };
            finder.add_named(
                Hit::new(title, group, page.clone()),
                names::page(&page),
                &[about, slot, if group_query { group } else { "" }],
            );
        }
    }
}

/// Model/hook cards already visit the exact module list in source order.
/// For a long list, resolve each schema once rather than search it again
/// for every card. The first occurrence still owns parameters, even if its
/// schema is absent and a later duplicate has one.
fn module_schemas(
    modules: &[ConfigBuilderModule],
) -> impl Iterator<Item = (&ConfigBuilderModule, Option<&ModuleConfigSchema>)> {
    let mut first = (modules.len() >= 64).then(|| HashMap::with_capacity(modules.len()));
    modules.iter().map(move |module| {
        let owner = match &mut first {
            Some(first) => *first.entry(module.id.as_str()).or_insert(module),
            None => modules.iter().find(|row| row.id == module.id).unwrap(),
        };
        (module, owner.config_schema.as_ref())
    })
}

impl SettingsView {
    pub(super) fn search(&self, query: &str, cx: &App) -> Vec<Hit> {
        let mut finder = Finder::new(query);
        if finder.terms.is_empty() {
            return Vec::new();
        }
        let snapshot = self.snapshot();
        search_pages(snapshot, &mut finder);
        for entry in crate::ui::extensions::ordered(cx) {
            finder.add(
                Hit::from_extension(entry.clone()),
                &[entry.id(), &entry.manifest.description],
            );
        }
        search_client_rows(&mut finder);
        let place = page_title(None, &PageId::Shortcuts);
        for command in Command::ALL {
            finder.add_lazy(
                command.title(),
                &place,
                &[command.id(), "сочетание клавиш"],
                || {
                    Hit::new(command.title(), &place, PageId::Shortcuts)
                        .spot(spot::row(command.title()))
                },
            );
        }
        if let Some(snapshot) = snapshot {
            self.search_profile(snapshot, &mut finder);
            search_addons(&self.draft, self.addons(), &self.mcp_rows, &mut finder);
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
        search_models(&self.draft, snapshot, finder);
        let providers = page_title(None, &PageId::Providers);
        for (module, schema) in module_schemas(&snapshot.model_modules) {
            let kind = module
                .config_schema
                .as_ref()
                .and_then(|schema| super::providers::declaration(&schema.fields).0);
            let mut hit = Hit::new(&module.id, &providers, PageId::Providers)
                .spot(spot::module(MODEL_SLOT, &module.id));
            hit.target.provider = Some(module.id.clone());
            finder.add_named(
                hit,
                &[&fold(kind.unwrap_or_default())],
                &[module.description.as_deref().unwrap_or("")],
            );
            self.search_params(schema, finder, MODEL_SLOT, &module.id, &providers);
        }
        for slot in ordered_page_slots(Some(snapshot)) {
            // Hooks are indexed below from their dedicated module list.
            if slot == HOOK_SLOT {
                continue;
            }
            let page = slot_page(slot);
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
                self.search_params(
                    module_info(snapshot, slot, module).and_then(|info| info.schema),
                    finder,
                    slot,
                    module,
                    &name,
                );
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
                self.search_params(
                    module_info(snapshot, CONTEXT_PROVIDER_SLOT, &export.id)
                        .and_then(|info| info.schema),
                    finder,
                    CONTEXT_PROVIDER_SLOT,
                    &export.id,
                    &name,
                );
            }
        }
        search_tools(snapshot, &self.draft, finder);
        let hooks = page_title(None, &PageId::Hooks);
        for (module, schema) in module_schemas(&snapshot.hook_modules) {
            finder.add(
                Hit::new(&module.id, &hooks, PageId::Hooks).spot(spot::hook(&module.id)),
                &[module.description.as_deref().unwrap_or_default()],
            );
            self.search_params(schema, finder, HOOK_SLOT, &module.id, &hooks);
        }
        let modules = page_title(None, &PageId::Modules);
        let tools = page_title(None, &PageId::Tools);
        for plugin in &snapshot.plugins {
            finder.add(
                Hit::new(&plugin.id, &modules, PageId::Modules).spot(spot::component(&plugin.id)),
                &[plugin.description.as_deref().unwrap_or_default()],
            );
            for pack in &plugin.tool_packs {
                let about = crate::settings::catalog::pack_description(plugin, pack);
                finder.add(
                    Hit::new(
                        &pack.id,
                        format!("{modules} · {} · пакет инструментов", plugin.id),
                        PageId::Modules,
                    )
                    .spot(pack_key(&plugin.id, &pack.id)),
                    &[about.unwrap_or_default()],
                );
                self.search_params(
                    module_info(snapshot, TOOL_SLOT, &pack.id).and_then(|info| info.schema),
                    finder,
                    TOOL_SLOT,
                    &pack.id,
                    &tools,
                );
            }
        }
    }

    fn search_params(
        &self,
        schema: Option<&ModuleConfigSchema>,
        finder: &mut Finder,
        slot: &str,
        module: &str,
        page_title: &str,
    ) {
        let Some(schema) = schema else {
            return;
        };
        if schema.fields.is_empty() {
            return;
        }
        let page = &slot_page(slot);
        let mut open = match slot {
            CONTEXT_PROVIDER_SLOT | HOOK_SLOT | TOOL_SLOT => vec![spot::params(slot, module)],
            _ => super::slots::implementation_disclosures(slot),
        };
        let scope = Scope { slot, module, page };
        let place = format!("{page_title} · {module}");
        let first = finder.hits.len();
        let controls = if slot == MODEL_SLOT {
            super::providers::declaration(&schema.fields).1
        } else {
            &schema.fields
        };
        // Traversal pops nested groups, leaving only the card path for raw JSON.
        scope.fields(finder, controls, None, &place, &mut open);
        if finder.hits.len() > first && self.is_json(slot, module) {
            finder.keep_best(first);
            let hit = &mut finder.hits[first].1;
            hit.place.push_str(" · JSON");
            hit.target.open = open;
            hit.target.spot = Some(spot::params_json(slot, module));
        }
    }
}

// Like the MCP and package pages, profile entries are available even while
// discovery is pending. Index names and field metadata, never field values.
fn search_addons(
    draft: &Draft,
    addons: Option<&LiveAddons>,
    rows: &super::mcp_rows::Rows,
    finder: &mut Finder,
) {
    let skills = page_title(None, &PageId::Skills);
    for (provider, skill) in addons.into_iter().flat_map(addons::skills) {
        finder.add(
            Hit::new(&skill.id, &skills, PageId::Skills).spot(spot::skill(&skill.id)),
            &[&skill.name, &skill.description, provider],
        );
    }
    let mcp = page_title(None, &PageId::Mcp);
    let servers = &draft.addons.mcp_servers;
    // Most profiles are short. A larger search indexes borrowed names once;
    // duplicated draft names still point at their original row IDs.
    let repeated = (servers.len() > 16).then(|| {
        let mut names = HashMap::with_capacity(servers.len());
        for server in servers {
            names
                .entry(server.name.as_str())
                .and_modify(|duplicate| *duplicate = true)
                .or_insert(false);
        }
        names
    });
    let mut fields = None;
    let mut field_place = String::new();
    for server in addons::mcp_servers(draft, addons) {
        let (name, package) = server.label();
        let (row, place) = match server {
            addons::McpServer::Profile(ix, _) => {
                let duplicate = match &repeated {
                    Some(names) => names.get(name) == Some(&true),
                    None => servers
                        .iter()
                        .enumerate()
                        .any(|(other, server)| other != ix && server.name == name),
                };
                let place = if duplicate {
                    Cow::Owned(format!("{mcp} · строка {}", ix + 1))
                } else {
                    Cow::Borrowed(mcp.as_str())
                };
                (Some(rows.at(ix)), place)
            }
            addons::McpServer::Package(..) => (None, Cow::Borrowed(mcp.as_str())),
        };
        finder.add_lazy(name, &place, &[package.unwrap_or_default()], || {
            let mut hit = Hit::new(name, place.as_ref(), PageId::Mcp);
            hit.target = row.map_or_else(
                || spot::Destination::package_mcp(name),
                spot::Destination::profile_mcp,
            );
            hit
        });
        if let Some(row) = row {
            let fields = fields.get_or_insert_with(|| mcp_fields(finder));
            field_place.clear();
            field_place.push_str(&place);
            field_place.push_str(" · ");
            field_place.push_str(name);
            search_mcp_fields(finder, row, &field_place, fields);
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

struct McpField {
    title: &'static str,
    folded: Cow<'static, str>,
    key: &'static str,
    alias: &'static str,
    full_key: Option<String>,
    advanced: bool,
}

/// The displayed controls are identical across profile servers. Prepare the
/// query's common names once; the server label still narrows each row.
fn mcp_fields(finder: &Finder) -> Vec<McpField> {
    let full_key = finder
        .terms
        .iter()
        .any(|word| word.starts_with("tools.mcp_servers."));
    McpText::grouped()
        .map(|(field, advanced)| {
            let (title, _, key) = mcp_form::describe_field(field);
            ((title, key), advanced)
        })
        .chain([(mcp_form::SAFETY, false), (mcp_form::PARALLEL, true)])
        .map(|((title, key), advanced)| McpField {
            title,
            folded: folded_label(title),
            key,
            alias: if key == "timeout_ms" {
                "таймаут"
            } else {
                ""
            },
            full_key: full_key.then(|| format!("tools.mcp_servers.{key}")),
            advanced,
        })
        .collect()
}

fn search_mcp_fields(
    finder: &mut Finder,
    row: super::mcp_rows::Id,
    place: &str,
    fields: &[McpField],
) {
    let mut folded_place = None;
    for field in fields {
        let Some(rank) = finder.rank_folded(
            &field.folded,
            place,
            &mut folded_place,
            &[
                field.key,
                field.alias,
                field.full_key.as_deref().unwrap_or_default(),
            ],
            &[],
        ) else {
            continue;
        };
        finder.accept(rank, || {
            let mut hit = Hit::new(field.title, place, PageId::Mcp);
            hit.target = spot::Destination::profile_mcp(row).spot(row.field(field.key));
            if field.advanced {
                hit.target.open.push(row.advanced());
            }
            hit
        });
    }
}

fn search_client_rows(finder: &mut Finder) {
    for (page, section, rows) in [
        (PageId::Chat, "", CHAT_ROWS.as_slice()),
        (PageId::Chat, TURN_INFO_SECTION, TURN_INFO_ROWS.as_slice()),
        (PageId::Appearance, "", APPEARANCE_ROWS),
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
        finder.add_lazy(
            &tool.name,
            &tools,
            &[&tool.description, &tool.source],
            || {
                let mut hit = Hit::new(&tool.name, &tools, PageId::Tools);
                hit.target = super::tools::tool_target(&tool.name);
                hit
            },
        );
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
            let target = finder.add_lazy(
                &field.title,
                place,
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
                || Hit::new(&field.title, place, self.page.clone()),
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
                if self.slot == MODEL_SLOT {
                    target.provider = Some(self.module.to_owned());
                }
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
