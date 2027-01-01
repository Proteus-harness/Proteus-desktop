//! Presentation of the builder snapshot: pages, labels and lookups shared by
//! the settings screens. Slot ids are contract-level names, so mapping them to
//! pages and titles here does not depend on any concrete module.

use proteus_contracts::app_protocol::config_builder::{
    ConfigBuilderPlugin, ConfigBuilderPluginExport, ConfigBuilderSlot, ConfigBuilderSnapshot,
    ConfigBuilderTool, ConfigBuilderToolPack,
};
use proteus_contracts::domain::ModuleConfigSchema;
use serde_json::Value;

use std::collections::BTreeSet;

use super::draft::{Draft, Edit};
use super::models::ModelTarget;
pub use super::schema::{editable_field, editable_fields};

pub const MODEL_SLOT: &str = "model";
pub const HOOK_SLOT: &str = "hook";
pub const TOOL_SLOT: &str = "tool";
pub const CONTEXT_SLOT: &str = "context";
pub const CONTEXT_PROVIDER_SLOT: &str = "context_provider";
pub const POLICY_SLOT: &str = "policy";
pub const SESSION_STORAGE_SLOT: &str = "session_storage";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PageId {
    Providers,
    Models,
    Modes,
    Slot(String),
    Tools,
    Hooks,
    /// Process components of the profile with their exports.
    Modules,
    Catalog,
    Mcp,
    Skills,
    /// Agent Plugins packages.
    Packages,
    Configurations,
    Appearance,
    Chat,
    Shortcuts,
    Phone,
    /// Extension manager.
    Extensions,
    /// Page of one extension, by its id.
    Extension(String),
}

impl PageId {
    pub fn is_agent(&self) -> bool {
        !matches!(
            self,
            Self::Catalog
                | Self::Configurations
                | Self::Appearance
                | Self::Chat
                | Self::Shortcuts
                | Self::Phone
                | Self::Extensions
                | Self::Extension(_)
        )
    }
}

/// Technical name and purpose come from the same slot, built-in or profile-defined.
fn slot_text<'a>(snapshot: Option<&'a ConfigBuilderSnapshot>, slot: &'a str) -> (&'a str, &'a str) {
    match slot {
        MODEL_SLOT => ("Model", "Модель профиля и параметры её модуля."),
        "workflow" => (
            "Workflow",
            "Управляет шагами агента от запроса до результата.",
        ),
        "context" => (
            "Context",
            "Определяет, какие сведения из навыков, поиска и памяти получает модель.",
        ),
        CONTEXT_PROVIDER_SLOT => (
            "Context Providers",
            "Предоставляют навыки, поиск и память. Автоматическое чтение задаётся в настройках контекста.",
        ),
        POLICY_SLOT => (
            "Policy",
            "Режим прав профиля и политика, которая решает, какие действия требуют подтверждения. Режим текущего чата меняется в поле ввода.",
        ),
        TOOL_SLOT => ("Tools", "Инструменты, которые профиль разрешает агенту."),
        HOOK_SLOT => (
            "Hooks",
            "Хуки готовят и сжимают историю, отбирают инструменты для модели, проверяют вызовы и завершение работы. Выполняются по порядку списка.",
        ),
        SESSION_STORAGE_SLOT => (
            "Session Storage",
            "Где сохраняются история и вложения чатов.",
        ),
        _ => snapshot
            .and_then(|snapshot| find_slot(snapshot, slot))
            .map_or((slot, ""), |entry| (&entry.title, &entry.responsibility)),
    }
}

pub fn slot_title(snapshot: &ConfigBuilderSnapshot, slot: &str) -> String {
    slot_text(Some(snapshot), slot).0.to_owned()
}

/// Slot IDs underlying the fixed pages, then any additional implementations
/// in the order supplied by the profile. The other three slots are displayed
/// by Providers, Context and Tools instead of creating new pages here.
pub(crate) fn ordered_page_slots(
    snapshot: Option<&ConfigBuilderSnapshot>,
) -> impl Iterator<Item = &str> {
    let fixed = [
        "workflow",
        CONTEXT_SLOT,
        POLICY_SLOT,
        HOOK_SLOT,
        SESSION_STORAGE_SLOT,
    ];
    let mut extra: Vec<_> = snapshot
        .into_iter()
        .flat_map(|snapshot| &snapshot.slots)
        .filter(|slot| {
            let id = slot.id.as_str();
            !fixed.contains(&id) && !matches!(id, MODEL_SLOT | CONTEXT_PROVIDER_SLOT | TOOL_SLOT)
        })
        .collect();
    extra.sort_by_key(|slot| slot.order);
    fixed
        .into_iter()
        .chain(extra.into_iter().map(|slot| slot.id.as_str()))
}

/// Shared display order for the sidebar, keyboard navigation and search.
/// Individual extension pages are tabs, not additional sidebar items.
pub fn builtin_page_groups(
    snapshot: Option<&ConfigBuilderSnapshot>,
) -> [(&'static str, Vec<PageId>); 4] {
    let mut agent = vec![PageId::Modules];
    agent.extend(
        ordered_page_slots(snapshot)
            .map(slot_page)
            .filter(|page| *page != PageId::Modes),
    );
    [
        (
            "Клиент",
            vec![
                PageId::Chat,
                PageId::Appearance,
                PageId::Shortcuts,
                PageId::Phone,
                PageId::Extensions,
            ],
        ),
        (
            "Профиль",
            vec![
                PageId::Providers,
                PageId::Models,
                PageId::Modes,
                PageId::Configurations,
            ],
        ),
        (
            "Инструменты и навыки",
            vec![
                PageId::Tools,
                PageId::Mcp,
                PageId::Skills,
                PageId::Packages,
                PageId::Catalog,
            ],
        ),
        ("Работа агента", agent),
    ]
}

/// The same heading and hint for navigation, page headers and search.
pub fn page_text<'a>(
    snapshot: Option<&'a ConfigBuilderSnapshot>,
    page: &'a PageId,
) -> (&'a str, &'a str) {
    match page {
        PageId::Providers => (
            "Провайдеры",
            "Подключения и авторизация. Несколько моделей могут использовать одно подключение.",
        ),
        PageId::Models => (
            "Модели",
            "Выбор и параметры моделей основного агента и субагентов.",
        ),
        PageId::Modes => (
            "Режимы и разрешения",
            "Права по умолчанию и правила для инструментов. Для каждого режима можно задать свои инструкции, инструменты, хуки и разрешения.",
        ),
        PageId::Slot(slot) => {
            let (technical, about) = slot_text(snapshot, slot);
            let title = match slot.as_str() {
                "workflow" => "Шаги агента",
                CONTEXT_SLOT => "Контекст",
                SESSION_STORAGE_SLOT => "Хранилище чатов",
                // Before loading a profile, other slot pages show their raw id.
                _ if snapshot.is_none() => slot.as_str(),
                _ => technical,
            };
            (title, about)
        }
        PageId::Tools => ("Инструменты", slot_text(None, TOOL_SLOT).1),
        PageId::Hooks => ("Хуки", slot_text(None, HOOK_SLOT).1),
        PageId::Modules => (
            "Модули",
            "Подключённые модули профиля, их инструменты, хуки и реализации слотов.",
        ),
        PageId::Catalog => ("Каталог", "Пакеты из подключённых репозиториев."),
        PageId::Mcp => (
            "MCP-серверы",
            "Здесь можно добавлять и менять серверы профиля. Серверы из пакетов можно только включать и выключать.",
        ),
        PageId::Skills => (
            "Навыки",
            "Навыки, которые нашли поставщики контекста. Выключенные навыки не загружаются и не видны модели.",
        ),
        PageId::Packages => (
            "Пакеты",
            "Пакеты добавляют навыки и MCP-серверы. При отключении пакета его навыки и серверы тоже отключаются.",
        ),
        PageId::Configurations => (
            "Конфигурации",
            "Выбор файлов агента и оформления, настроек по умолчанию и привязок для этого окна.",
        ),
        PageId::Appearance => (
            "Внешний вид",
            "Тема, шрифты, размеры, анимации и подсказки интерфейса.",
        ),
        PageId::Chat => ("Чат", "Вид сообщений и поведение чата."),
        PageId::Shortcuts => ("Сочетания клавиш", "Сочетания клавиш команд приложения."),
        PageId::Phone => (
            "Телефон и ПК",
            "Подключение к другому ПК и доступ к чатам с Android или компьютера по коду.",
        ),
        PageId::Extensions => (
            "Расширения",
            "Установка, включение и порядок виджетов, визуализаций, панелей и вкладок.",
        ),
        // The client names installed extension pages after their manifests.
        PageId::Extension(id) => (id, ""),
    }
}

pub fn page_title(snapshot: Option<&ConfigBuilderSnapshot>, page: &PageId) -> String {
    page_text(snapshot, page).0.to_owned()
}

/// Page that shows a slot's implementation.
pub fn slot_page(slot: &str) -> PageId {
    match slot {
        MODEL_SLOT => PageId::Providers,
        HOOK_SLOT => PageId::Hooks,
        TOOL_SLOT => PageId::Tools,
        POLICY_SLOT => PageId::Modes,
        // Providers are listed with the context module that reads them.
        CONTEXT_PROVIDER_SLOT => PageId::Slot(CONTEXT_SLOT.to_string()),
        _ => PageId::Slot(slot.to_string()),
    }
}

/// Some process exports are configured outside the editable module slots.
pub(crate) fn export_page(snapshot: &ConfigBuilderSnapshot, slot: &str) -> Option<PageId> {
    match slot_page(slot) {
        PageId::Slot(id) if id == slot && find_slot(snapshot, slot).is_none() => None,
        page => Some(page),
    }
}

/// Changed built-in sections first, then configured slots in source-key order.
pub fn changed_pages<'a>(
    draft: &'a Draft,
    baseline: &'a Draft,
) -> impl Iterator<Item = PageId> + 'a {
    let [
        mut models,
        mut modes,
        mut tools,
        mut hooks,
        mut mcp,
        mut skills,
        mut packages,
    ] = [false; 7];
    let mut slots = BTreeSet::new();
    for edit in draft.edits(baseline) {
        match edit {
            Edit::Model | Edit::Models | Edit::Role(..) => models = true,
            Edit::Mode(_) | Edit::Modes => modes = true,
            Edit::Tools => tools = true,
            Edit::Hooks => hooks = true,
            Edit::Module(slot, _) | Edit::Config(slot, ..) => {
                slots.insert(slot);
            }
            Edit::Addons => {
                let (before, after) = (&baseline.addons, &draft.addons);
                mcp = before.mcp_servers != after.mcp_servers
                    || before.addons.disabled_mcp_servers != after.addons.disabled_mcp_servers;
                skills = before.addons.disabled_skills != after.addons.disabled_skills;
                packages = before.addons.plugins != after.addons.plugins;
            }
        }
    }
    [
        models.then_some(PageId::Models),
        modes.then_some(PageId::Modes),
        tools.then_some(PageId::Tools),
        hooks.then_some(PageId::Hooks),
        mcp.then_some(PageId::Mcp),
        skills.then_some(PageId::Skills),
        packages.then_some(PageId::Packages),
    ]
    .into_iter()
    .flatten()
    .chain(slots.into_iter().map(slot_page))
}

/// Labels for the save bar; different pages may have the same title.
pub fn page_labels(
    snapshot: &ConfigBuilderSnapshot,
    pages: impl IntoIterator<Item = PageId>,
) -> Vec<String> {
    let mut labels: Vec<String> = Vec::new();
    for page in pages {
        let label = page_title(Some(snapshot), &page);
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    labels
}

/// What a permission mode lets the agent do, for its card under the mode name.
pub fn permission_description(mode: &str) -> &'static str {
    match mode {
        "plan" => "Агент может читать и искать. Инструменты записи и запуска команд заблокированы.",
        "normal" => "Агент спрашивает перед действиями, для которых профиль требует подтверждения.",
        "full_access" => {
            "Разрешённые профилем действия выполняются без запроса, в пределах доступа процесса."
        }
        "auto" => "Чтение и запись без запроса. Команды и сеть заблокированы.",
        _ => "",
    }
}

pub fn permission_title(mode: &str) -> &str {
    match mode {
        "plan" => "Только чтение",
        "normal" => "С подтверждением",
        "full_access" => "Полный доступ",
        "auto" => "Автоматически (прежний режим)",
        other => other,
    }
}

pub fn find_slot<'a>(
    snapshot: &'a ConfigBuilderSnapshot,
    slot: &str,
) -> Option<&'a ConfigBuilderSlot> {
    snapshot.slots.iter().find(|candidate| candidate.id == slot)
}

/// Every export of the profile's process plugins for one slot.
pub fn exports<'a>(
    snapshot: &'a ConfigBuilderSnapshot,
    slot: &'a str,
) -> impl Iterator<Item = (&'a ConfigBuilderPlugin, &'a ConfigBuilderPluginExport)> + 'a {
    snapshot.plugins.iter().flat_map(move |plugin| {
        plugin
            .exports
            .iter()
            .filter(move |export| export.slot == slot)
            .map(move |export| (plugin, export))
    })
}

/// Module described by the snapshot: its schema and description.
pub struct ModuleInfo<'a> {
    pub schema: Option<&'a ModuleConfigSchema>,
    pub description: Option<&'a str>,
}

/// Saved keys remain editable as JSON even when a module has no usable
/// schema. An absent/empty module object alone does not need a disclosure.
pub fn editable_params(schema: Option<&ModuleConfigSchema>, saved: Option<&Value>) -> bool {
    schema.is_some_and(|schema| editable_fields(&schema.fields))
        || saved
            .and_then(Value::as_object)
            .is_some_and(|object| !object.is_empty())
}

pub fn module_info<'a>(
    snapshot: &'a ConfigBuilderSnapshot,
    slot: &str,
    module: &str,
) -> Option<ModuleInfo<'a>> {
    let modules = match slot {
        MODEL_SLOT => Some(&snapshot.model_modules),
        HOOK_SLOT => Some(&snapshot.hook_modules),
        _ => find_slot(snapshot, slot).map(|slot| &slot.modules),
    };
    if let Some(found) = modules
        .into_iter()
        .flatten()
        .find(|candidate| candidate.id == module)
    {
        return Some(ModuleInfo {
            schema: found.config_schema.as_ref(),
            description: found.description.as_deref(),
        });
    }
    snapshot
        .plugins
        .iter()
        .flat_map(|plugin| &plugin.exports)
        .find(|export| export.slot == slot && export.id == module)
        .map(|export| ModuleInfo {
            schema: export.config_schema.as_ref(),
            description: export.description.as_deref(),
        })
}

pub fn selected_module<'a>(
    snapshot: &'a ConfigBuilderSnapshot,
    draft: &'a Draft,
    slot: &str,
) -> Option<&'a str> {
    draft
        .modules
        .get(slot)
        .map(String::as_str)
        .or_else(|| find_slot(snapshot, slot)?.active_module.as_deref())
}

/// Whether an export is the one the draft uses in its slot.
pub fn export_selected(
    snapshot: &ConfigBuilderSnapshot,
    draft: &Draft,
    export: &ConfigBuilderPluginExport,
) -> bool {
    match export.slot.as_str() {
        // A preset selects its provider, not the preset name or the live chat model.
        MODEL_SLOT => match ModelTarget::Root.configured(draft) {
            Some(model) => model.provider == export.id,
            None => snapshot
                .model_modules
                .iter()
                .find(|module| module.active)
                .is_some_and(|module| module.id == export.id),
        },
        HOOK_SLOT => draft.hooks.contains(&export.id),
        TOOL_SLOT | CONTEXT_PROVIDER_SLOT => export.active,
        slot => match selected_module(snapshot, draft, slot) {
            Some(id) => id == export.id,
            // No editable selection: only the profile knows which exports it uses.
            None => export.active && find_slot(snapshot, slot).is_none(),
        },
    }
}

pub fn find_tool<'a>(
    snapshot: &'a ConfigBuilderSnapshot,
    name: &str,
) -> Option<&'a ConfigBuilderTool> {
    snapshot.tools.iter().find(|tool| tool.name == name)
}

/// Use this component's first matching export, even when its description is absent.
pub fn pack_description<'a>(
    plugin: &'a ConfigBuilderPlugin,
    pack: &ConfigBuilderToolPack,
) -> Option<&'a str> {
    plugin
        .exports
        .iter()
        .find(|export| export.slot == TOOL_SLOT && export.id == pack.id)
        .and_then(|export| export.description.as_deref())
}

type ToolPack<'a> = (&'a ConfigBuilderPlugin, &'a ConfigBuilderToolPack);

/// A borrowed index for one Tools page render. Explicit ownership wins over
/// declarations. Snapshot order breaks ties; stale owners stay in the residual list.
pub struct ToolPlacement<'a>(
    std::collections::HashMap<&'a str, (&'a ConfigBuilderTool, Option<ToolPack<'a>>)>,
);

impl<'a> ToolPlacement<'a> {
    pub fn new(snapshot: &'a ConfigBuilderSnapshot) -> Self {
        let mut entries = std::collections::HashMap::new();
        if snapshot
            .plugins
            .iter()
            .all(|plugin| plugin.tool_packs.is_empty())
        {
            return Self(entries);
        }
        entries.reserve(snapshot.tools.len());
        for tool in &snapshot.tools {
            entries.entry(tool.name.as_str()).or_insert((tool, None));
        }
        for plugin in &snapshot.plugins {
            for pack in &plugin.tool_packs {
                for name in &pack.tools {
                    if let Some((tool, placed @ None)) = entries.get_mut(name.as_str())
                        && tool.owner.as_ref().is_none_or(|owner| {
                            owner.component_id == plugin.id && owner.module_id == pack.id
                        })
                    {
                        *placed = Some((plugin, pack));
                    }
                }
            }
        }
        Self(entries)
    }

    pub fn get(&self, name: &str) -> Option<(&'a ConfigBuilderTool, Option<ToolPack<'a>>)> {
        self.0.get(name).copied()
    }

    pub fn pack(&self, name: &str) -> Option<ToolPack<'a>> {
        self.get(name).and_then(|(_, pack)| pack)
    }
}

/// Every term in a normalized query must occur in some visible field.
/// Fold each field at most once, trying long descriptions last.
pub(crate) fn matches_words<const N: usize>(query: &str, name: &str, fields: [&str; N]) -> bool {
    let name = name.to_lowercase();
    let fields = fields.map(|field| std::cell::LazyCell::new(move || field.to_lowercase()));
    query
        .split_whitespace()
        .all(|word| name.contains(word) || fields.iter().any(|field| field.contains(word)))
}

/// The Tools filter, like Settings search, requires every query word.
/// Normalize on input change and reuse across rows and redraws.
#[derive(Default)]
pub struct ToolQuery(String);

impl ToolQuery {
    pub fn new(query: &str) -> Self {
        Self(query.trim().to_lowercase())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn matches_tool(&self, tool: &ConfigBuilderTool) -> bool {
        self.0.is_empty() || matches_words(&self.0, &tool.name, [&tool.description])
    }

    /// A row without a registered tool has only a name.
    pub fn matches_name(&self, name: &str) -> bool {
        self.0.is_empty() || matches_words(&self.0, name, [])
    }
}

#[cfg(test)]
mod tool_search_tests {
    use super::ToolQuery;

    #[test]
    fn matches_all_visible_words_without_searching_unavailable_metadata() {
        let description = "Show the current git branch and working tree status in short format.";
        let tool = super::ConfigBuilderTool {
            name: "git_status".into(),
            description: description.into(),
            ..Default::default()
        };
        let matches = |text| ToolQuery::new(text).matches_tool(&tool);
        assert!(matches("git status"));
        assert!(matches("Status BRANCH"));
        assert!(matches(" git_status "));
        assert!(ToolQuery::new("status  git").matches_name("git_status"));
        assert!(!ToolQuery::new("branch").matches_name("git_status"));
        assert!(!matches("changed files"));
    }
}

/// Tool names enabled in the draft that the snapshot does not know.
pub fn missing_tools<'a>(
    snapshot: &ConfigBuilderSnapshot,
    draft: &'a Draft,
) -> impl Iterator<Item = &'a str> {
    draft
        .tools
        .iter()
        .filter(move |name| find_tool(snapshot, name).is_none())
        .map(String::as_str)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackState {
    On,
    Off,
    Mixed,
}

pub struct PackSummary {
    /// Tools a pack switch toggles: runtime-managed ones stay as they are.
    pub switchable: Vec<String>,
    pub state: PackState,
}

pub fn pack_summary(
    snapshot: &ConfigBuilderSnapshot,
    draft: &Draft,
    pack: &ConfigBuilderToolPack,
) -> PackSummary {
    let mut switchable = Vec::new();
    let mut on = 0;
    for name in &pack.tools {
        if !find_tool(snapshot, name).is_some_and(|tool| tool.runtime_managed) {
            on += usize::from(draft.tools.contains(name));
            switchable.push(name.clone());
        }
    }
    let state = match on {
        0 => PackState::Off,
        on if on == switchable.len() => PackState::On,
        _ => PackState::Mixed,
    };
    PackSummary { switchable, state }
}
