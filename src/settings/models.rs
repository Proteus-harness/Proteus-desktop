//! Edit provider/model pairs per agent while preserving source references.

use super::Draft;
use proteus_contracts::app_protocol::config_builder::{
    ConfigBuilderModelPreset, ConfigBuilderModelRole, ConfigBuilderSnapshot,
};
use proteus_contracts::domain::ReasoningConfig;

impl Draft {
    /// A read-only role can shadow a parent alias in its own catalogue.
    /// Its source name alone cannot identify a preset in this draft.
    pub fn model_for_role(
        &self,
        role: &ConfigBuilderModelRole,
    ) -> Option<&ConfigBuilderModelPreset> {
        if !role.editable {
            return None;
        }
        self.models.get(self.role_models.get(&role.name)?.as_ref()?)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ModelTarget {
    Root,
    Role(String),
}

/// Edits to the authored profile, not the live session's model selection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModelAccess {
    Locked,
    AliasOnly,
    Preset,
}

impl ModelAccess {
    pub fn can_edit_catalogue(snapshot: &ConfigBuilderSnapshot) -> bool {
        snapshot.writable && snapshot.models_writable
    }

    /// Only choices still present in the source and unchanged in this draft
    /// can be used when the catalogue itself belongs to another file.
    pub fn accepted_alias(draft: &Draft, alias: &str, saved: &ConfigBuilderModelPreset) -> bool {
        !alias.trim().is_empty() && draft.models.get(alias) == Some(saved)
    }
}

enum ModelWrite<'a> {
    Pick(Option<ConfigBuilderModelPreset>),
    Edit(Option<ConfigBuilderModelPreset>),
    Id(&'a str),
}

impl ModelTarget {
    pub fn alias<'a>(&self, draft: &'a Draft) -> Option<&'a str> {
        match self {
            Self::Root => draft.model.as_deref(),
            Self::Role(role) => draft.role_models.get(role)?.as_deref(),
        }
    }

    pub fn configured<'a>(&self, draft: &'a Draft) -> Option<&'a ConfigBuilderModelPreset> {
        draft.models.get(self.alias(draft)?)
    }

    /// Switching a connection keeps the most specific matching preset. The
    /// catalog fallback skips incomplete entries; an explicitly chosen one
    /// (including an empty model ID being edited) must still win.
    pub fn preset_for_provider(&self, draft: &Draft, provider: String) -> ConfigBuilderModelPreset {
        let matching = |model: &&ConfigBuilderModelPreset| model.provider == provider;
        let source = self
            .configured(draft)
            .filter(matching)
            .or_else(|| match self {
                Self::Root => None,
                Self::Role(_) => Self::Root.configured(draft).filter(matching),
            })
            .or_else(|| {
                draft
                    .models
                    .values()
                    .find(|model| matching(model) && !model.model.trim().is_empty())
            });
        source.cloned().unwrap_or_else(|| ConfigBuilderModelPreset {
            provider,
            stream: true,
            ..Default::default()
        })
    }

    // Both the ID picker and the binding prefer the saved alias, then the
    // current root, then the first matching definition in catalog order.
    fn preferred_alias(
        &self,
        draft: &Draft,
        baseline: &Draft,
        matches: impl Fn(&ConfigBuilderModelPreset) -> bool,
    ) -> Option<String> {
        [self.alias(baseline), Self::Root.alias(draft)]
            .into_iter()
            .flatten()
            .filter_map(|alias| draft.models.get_key_value(alias))
            .chain(draft.models.iter())
            .find_map(|(alias, preset)| matches(preset).then(|| alias.clone()))
    }

    /// Select within this connection without round-tripping the alias through
    /// an owned preset. Reuse the same binding rules for typing and menus.
    pub fn select_model_id(
        &self,
        draft: &mut Draft,
        baseline: &Draft,
        snapshot: &ConfigBuilderSnapshot,
        id: &str,
    ) -> bool {
        self.write_model(draft, baseline, snapshot, ModelWrite::Id(id))
    }

    pub(super) fn set_choice(&self, draft: &mut Draft, choice: Option<String>) {
        match self {
            Self::Root => draft.model = choice,
            Self::Role(role) => {
                draft.role_models.insert(role.clone(), choice);
            }
        }
    }

    pub fn access(&self, snapshot: &ConfigBuilderSnapshot) -> ModelAccess {
        let owns_choice = snapshot.writable
            && match self {
                Self::Root => snapshot.model_writable,
                Self::Role(name) => snapshot
                    .model_roles
                    .iter()
                    .any(|role| role.name == *name && role.editable),
            };
        if !owns_choice {
            ModelAccess::Locked
        } else if ModelAccess::can_edit_catalogue(snapshot) {
            ModelAccess::Preset
        } else {
            ModelAccess::AliasOnly
        }
    }

    /// An inherited catalogue can supply an existing alias, never a preset edit.
    /// Apply to the current snapshot and draft, not just the menu's old rows.
    pub fn select_alias(
        &self,
        draft: &mut Draft,
        snapshot: &ConfigBuilderSnapshot,
        alias: Option<String>,
    ) -> bool {
        if self.access(snapshot) != ModelAccess::AliasOnly
            || alias.as_deref().is_some_and(|name| {
                snapshot
                    .models
                    .get(name)
                    .is_none_or(|saved| !ModelAccess::accepted_alias(draft, name, saved))
            })
        {
            return false;
        }
        self.set_choice(draft, alias);
        true
    }

    /// A picker changes the binding. Editing a private preset in place here
    /// would delete the old ID from the list on the next profile reload.
    pub fn select_model(
        &self,
        draft: &mut Draft,
        baseline: &Draft,
        snapshot: &ConfigBuilderSnapshot,
        next: Option<ConfigBuilderModelPreset>,
    ) -> bool {
        self.write_model(draft, baseline, snapshot, ModelWrite::Pick(next))
    }

    fn generated_alias_prefix(&self) -> String {
        match self {
            Self::Root => "model-main".into(),
            Self::Role(role) => format!("model-role-{role}"),
        }
    }

    /// Replace only the selected agent's settings. A shared stored definition
    /// is copied before editing so explicit choices remain independent.
    /// Returns whether the stored choice or its preset actually changed.
    pub fn set_model(
        &self,
        draft: &mut Draft,
        baseline: &Draft,
        snapshot: &ConfigBuilderSnapshot,
        model: Option<ConfigBuilderModelPreset>,
    ) -> bool {
        self.write_model(draft, baseline, snapshot, ModelWrite::Edit(model))
    }

    fn write_model(
        &self,
        draft: &mut Draft,
        baseline: &Draft,
        snapshot: &ConfigBuilderSnapshot,
        write: ModelWrite<'_>,
    ) -> bool {
        if self.access(snapshot) != ModelAccess::Preset {
            return false;
        }
        let previous = self.alias(draft);
        let edit = matches!(write, ModelWrite::Edit(_));
        let (existing, model) = match write {
            ModelWrite::Id(id) => {
                let Some(current) = self.configured(draft).filter(|preset| preset.model != id)
                else {
                    return false;
                };
                let alias = self.preferred_alias(draft, baseline, |preset| {
                    preset.provider == current.provider && preset.model == id
                });
                // New IDs start without limits specific to the previous model.
                let model = alias.is_none().then(|| ConfigBuilderModelPreset {
                    provider: current.provider.clone(),
                    model: id.to_owned(),
                    stream: current.stream,
                    reasoning: ReasoningConfig::new(None, current.reasoning.summary),
                    reasoning_efforts: Vec::new(),
                });
                (alias, model)
            }
            ModelWrite::Pick(Some(next)) | ModelWrite::Edit(Some(next)) => {
                if self.configured(draft) == Some(&next) {
                    return false;
                }
                let alias = if edit {
                    self.alias(baseline)
                        .filter(|alias| draft.models.get(*alias) == Some(&next))
                        .map(str::to_owned)
                } else {
                    self.preferred_alias(draft, baseline, |preset| preset == &next)
                };
                (alias, Some(next))
            }
            // A dangling alias must still be cleared.
            ModelWrite::Pick(None) | ModelWrite::Edit(None) => {
                if previous.is_none() {
                    return false;
                }
                (None, None)
            }
        };
        if let Some(alias) = previous {
            if edit && existing.is_none() && model.is_some() {
                if !shared_model(draft, snapshot, alias)
                    && let Some(model) = model
                {
                    // A private edit changes the preset, not its binding.
                    draft.models.insert(alias.to_owned(), model);
                    return true;
                }
            } else if !baseline.models.contains_key(alias)
                && alias.starts_with(&self.generated_alias_prefix())
                && !shared_model(draft, snapshot, alias)
            {
                // Remove scratch presets before allocating the replacement alias.
                draft.models.remove(&alias.to_owned());
            }
        }
        let choice = existing.or_else(|| {
            let model = model?;
            let prefix = self.generated_alias_prefix();
            let mut alias = prefix.clone();
            for suffix in 2.. {
                if !draft.models.contains_key(&alias) {
                    break;
                }
                alias = format!("{prefix}-{suffix}");
            }
            draft.models.insert(alias.clone(), model);
            Some(alias)
        });
        self.set_choice(draft, choice);
        true
    }
}

/// The current target already binds this alias. Stop at the second owner.
fn shared_model(draft: &Draft, snapshot: &ConfigBuilderSnapshot, alias: &str) -> bool {
    let external = snapshot
        .model_roles
        .iter()
        .filter(|role| !role.editable)
        .filter_map(|role| role.model.as_ref());
    draft
        .model
        .iter()
        .chain(draft.role_models.values().flatten())
        .chain(external)
        .filter(|choice| choice.as_str() == alias)
        .nth(1)
        .is_some()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ModelText {
    Model,
    Effort,
    Budget,
    Efforts,
}
impl ModelText {
    pub const ALL: [Self; 4] = [Self::Model, Self::Effort, Self::Budget, Self::Efforts];
    pub fn title(self) -> &'static str {
        match self {
            Self::Model => "Модель",
            Self::Effort => "Глубина рассуждений",
            Self::Budget => "Лимит токенов на рассуждения",
            Self::Efforts => "Доступные уровни",
        }
    }
    pub fn placeholder(self) -> &'static str {
        match self {
            Self::Model => "Точный ID модели",
            Self::Effort => "По умолчанию",
            Self::Budget => "Не задано",
            Self::Efforts => "low, medium, high",
        }
    }
}

pub fn model_text(model: &ConfigBuilderModelPreset, field: ModelText) -> String {
    match field {
        ModelText::Model => model.model.clone(),
        ModelText::Effort => model.reasoning.effort.clone().unwrap_or_default(),
        ModelText::Budget => model
            .reasoning
            .budget_tokens
            .map(|value| value.to_string())
            .unwrap_or_default(),
        ModelText::Efforts => model.reasoning_efforts.join(", "),
    }
}

/// Undo restores the exact source representation of only the edited field.
/// Display strings can be lossy (notably comma-separated opaque effort IDs).
pub fn edit_model_text(
    model: &mut ConfigBuilderModelPreset,
    baseline: Option<&ConfigBuilderModelPreset>,
    field: ModelText,
    text: &str,
) -> Result<(), String> {
    match field {
        ModelText::Model => model.model = text.to_owned(),
        ModelText::Effort => {
            model.reasoning.effort = (!text.is_empty()
                || baseline.is_some_and(|saved| saved.reasoning.effort.as_deref() == Some("")))
            .then(|| text.to_owned());
        }
        ModelText::Budget => {
            model.reasoning.budget_tokens = if text.is_empty() {
                None
            } else {
                Some(
                    text.parse::<u32>()
                        .map_err(|_| "Укажите целое число от 0 до 4294967295".to_owned())?,
                )
            };
        }
        ModelText::Efforts => {
            model.reasoning_efforts =
                match baseline.filter(|saved| model_text(saved, field) == text) {
                    Some(saved) => saved.reasoning_efforts.clone(),
                    None => text
                        .split(',')
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned)
                        .collect(),
                };
        }
    }
    Ok(())
}

pub fn model_problems(
    draft: &Draft,
    baseline: &Draft,
    snapshot: &ConfigBuilderSnapshot,
) -> Vec<String> {
    let mut problems = Vec::new();
    if !snapshot.model_writable && draft.model != snapshot.model {
        problems.push(
            "Выбор модели принадлежит другому источнику. Правьте его в исходном конфиге.".into(),
        );
    }
    if !snapshot.models_writable && draft.models != snapshot.models {
        problems.push("Модели принадлежат другому файлу. Правьте их в исходном конфиге.".into());
    }
    for (name, model) in &draft.models {
        // An external, read-only role can shadow a name in this catalogue.
        // Only resolve a local owner for missing connections and diagnostics.
        let owner = std::cell::LazyCell::new(|| {
            if draft.model.as_deref() == Some(name) {
                Some("Основной агент")
            } else {
                draft.role_models.iter().find_map(|(role, choice)| {
                    (choice.as_deref() == Some(name)).then_some(role.as_str())
                })
            }
        });
        let target = || (*owner).unwrap_or(&model.model);
        if name.trim().is_empty() {
            problems.push("У модели должно быть непустое имя".into());
        }
        if model.provider.trim().is_empty() {
            problems.push(format!("{}: выберите подключение", target()));
        } else if !snapshot
            .model_modules
            .iter()
            .any(|module| module.id == model.provider)
        {
            // A disabled connection stays declared but leaves the live catalogue.
            // Keep its saved presets intact, never offer them as usable routes.
            let declared = snapshot
                .plugins
                .iter()
                .flat_map(|plugin| &plugin.exports)
                .any(|export| {
                    export.slot == super::catalog::MODEL_SLOT && export.id == model.provider
                });
            let unavailable = if declared {
                owner.is_some() || baseline.models.get(name) != Some(model)
            } else {
                // Older snapshots without a catalogue cannot establish availability.
                !snapshot.model_modules.is_empty()
            };
            if unavailable {
                problems.push(format!(
                    "{}: подключение {} недоступно",
                    target(),
                    model.provider
                ));
            }
        }
        if model.model.trim().is_empty() {
            problems.push(format!("{}: укажите ID модели", target()));
        }
        if model
            .reasoning
            .effort
            .as_ref()
            .is_some_and(|value| value.trim().is_empty())
        {
            problems.push(format!(
                "{}: effort должен быть непустым или отсутствовать",
                target()
            ));
        }
    }
    if let Some(name) = &draft.model
        && !draft.models.contains_key(name)
    {
        problems.push(format!(
            "Основной агент ссылается на отсутствующую модель {name}"
        ));
    }
    for (role, choice) in &draft.role_models {
        // An accepted profile lists only roles we can still edit. Registration
        // rebases keep newer local choices, including an explicit reset.
        if !baseline.role_models.contains_key(role) {
            problems.push(format!(
                "{role}: роль удалена или выбор модели теперь задаётся в другом источнике. Правка осталась в черновике. «Сбросить» отменит все несохранённые изменения профиля."
            ));
        } else if let Some(name) = choice
            && !draft.models.contains_key(name)
        {
            problems.push(format!("{role}: отсутствующая модель {name}"));
        }
    }
    problems
}
