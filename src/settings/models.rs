//! Edit provider/model pairs per agent while preserving source references.

use super::Draft;
use proteus_contracts::app_protocol::config_builder::{
    ConfigBuilderModelPreset, ConfigBuilderModelRole, ConfigBuilderSnapshot,
};

impl Draft {
    /// Read-only roles keep their binding in the source, not in role_models.
    pub fn model_for_role(
        &self,
        role: &ConfigBuilderModelRole,
    ) -> Option<&ConfigBuilderModelPreset> {
        let alias = if role.editable {
            self.role_models.get(&role.name)?.as_ref()?
        } else {
            role.model.as_ref()?
        };
        self.models.get(alias)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ModelTarget {
    Root,
    Role(String),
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

    /// Resolve a new ID within the current connection. Existing definitions
    /// keep their settings. A new ID starts without model-specific limits.
    pub fn preset_for_model_id(
        &self,
        draft: &Draft,
        baseline: &Draft,
        id: &str,
    ) -> Option<ConfigBuilderModelPreset> {
        let current = self.configured(draft)?;
        if current.model == id {
            return None;
        }
        let matches = |preset: &&ConfigBuilderModelPreset| {
            preset.provider == current.provider && preset.model == id
        };
        if let Some(preset) = self
            .alias(baseline)
            .and_then(|alias| draft.models.get(alias))
            .filter(matches)
            .or_else(|| Self::Root.configured(draft).filter(matches))
            .or_else(|| draft.models.values().find(matches))
        {
            return Some(preset.clone());
        }
        let mut preset = current.clone();
        preset.model = id.to_owned();
        preset.reasoning_efforts.clear();
        preset.reasoning.effort = None;
        preset.reasoning.budget_tokens = None;
        Some(preset)
    }

    pub fn set_choice(&self, draft: &mut Draft, choice: Option<String>) {
        match self {
            Self::Root => draft.model = choice,
            Self::Role(role) => {
                draft.role_models.insert(role.clone(), choice);
            }
        }
    }

    pub fn choice_writable(&self, snapshot: &ConfigBuilderSnapshot) -> bool {
        snapshot.writable
            && match self {
                Self::Root => snapshot.model_writable,
                Self::Role(name) => snapshot
                    .model_roles
                    .iter()
                    .any(|role| role.name == *name && role.editable),
            }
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
        if !snapshot.models_writable || !self.choice_writable(snapshot) {
            return false;
        }
        let Some(next) = next else {
            return self.set_model(draft, baseline, snapshot, None);
        };
        if self.configured(draft) == Some(&next) {
            return false;
        }
        let alias = self
            .alias(baseline)
            .filter(|key| draft.models.get(*key) == Some(&next))
            .or_else(|| {
                Self::Root
                    .alias(draft)
                    .filter(|key| draft.models.get(*key) == Some(&next))
            })
            .or_else(|| {
                draft
                    .models
                    .iter()
                    .find_map(|(key, preset)| (preset == &next).then_some(key.as_str()))
            })
            .map(str::to_owned);
        // Discard an uncommitted scratch preset, but retain saved definitions
        // and anything pinned by another role.
        self.set_model(draft, baseline, snapshot, None);
        if let Some(alias) = alias {
            self.set_choice(draft, Some(alias));
        } else {
            self.set_model(draft, baseline, snapshot, Some(next));
        }
        true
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
        if !snapshot.models_writable || !self.choice_writable(snapshot) {
            return false;
        }
        let previous = self.alias(draft);
        let unchanged = match &model {
            Some(model) => self.configured(draft) == Some(model),
            // An absent preset does not mean the choice was already cleared.
            None => previous.is_none(),
        };
        if unchanged {
            return false;
        }
        let original = model.as_ref().and_then(|model| {
            self.alias(baseline)
                .filter(|alias| draft.models.get(*alias) == Some(model))
        });
        if let Some(model) = model
            && original.is_none()
        {
            if let Some(alias) = previous.filter(|alias| !shared_model(draft, snapshot, alias)) {
                // A private edit changes the preset, not its binding.
                draft.models.insert(alias.to_owned(), model);
            } else {
                let prefix = self.generated_alias_prefix();
                let mut alias = prefix.clone();
                for suffix in 2.. {
                    if !draft.models.contains_key(&alias) {
                        break;
                    }
                    alias = format!("{prefix}-{suffix}");
                }
                draft.models.insert(alias.clone(), model);
                self.set_choice(draft, Some(alias));
            }
            return true;
        }

        // Clearing or restoring a binding can orphan a temporary preset.
        // Inspect it while the current target is still one of its owners.
        if let Some(alias) = previous
            && !baseline.models.contains_key(alias)
            && alias.starts_with(&self.generated_alias_prefix())
            && !shared_model(draft, snapshot, alias)
        {
            draft.models.remove(&alias.to_owned());
        }
        self.set_choice(draft, original.map(str::to_owned));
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

pub fn set_model_text(
    model: &mut ConfigBuilderModelPreset,
    field: ModelText,
    text: &str,
) -> Result<(), String> {
    match field {
        ModelText::Model => model.model = text.to_owned(),
        ModelText::Effort => model.reasoning.effort = (!text.is_empty()).then(|| text.to_owned()),
        ModelText::Budget => {
            model.reasoning.budget_tokens = if text.is_empty() {
                None
            } else {
                Some(
                    text.parse::<u32>()
                        .map_err(|_| "Укажите целое число от 0 до 4294967295".to_owned())?,
                )
            }
        }
        ModelText::Efforts => {
            model.reasoning_efforts = text
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect()
        }
    }
    Ok(())
}

/// Undo restores the exact source representation of only the edited field.
/// Display strings can be lossy (notably comma-separated opaque effort IDs).
pub fn edit_model_text(
    model: &mut ConfigBuilderModelPreset,
    baseline: Option<&ConfigBuilderModelPreset>,
    field: ModelText,
    text: &str,
) -> Result<(), String> {
    if let Some(saved) = baseline.filter(|saved| model_text(saved, field) == text) {
        match field {
            ModelText::Model => model.model = saved.model.clone(),
            ModelText::Effort => model.reasoning.effort = saved.reasoning.effort.clone(),
            ModelText::Budget => model.reasoning.budget_tokens = saved.reasoning.budget_tokens,
            ModelText::Efforts => model.reasoning_efforts = saved.reasoning_efforts.clone(),
        }
        Ok(())
    } else {
        set_model_text(model, field, text)
    }
}

pub fn model_problems(draft: &Draft, snapshot: &ConfigBuilderSnapshot) -> Vec<String> {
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
        // Valid presets (and the alias-only error) need no role label.
        // Resolve it once only if a diagnostic actually names this model.
        let mut title = None;
        let mut target = || {
            *title.get_or_insert_with(|| {
                if draft.model.as_deref() == Some(name) {
                    "Основной агент"
                } else {
                    draft
                        .role_models
                        .iter()
                        .find_map(|(role, choice)| {
                            (choice.as_deref() == Some(name)).then_some(role.as_str())
                        })
                        .unwrap_or(&model.model)
                }
            })
        };
        if name.trim().is_empty() {
            problems.push("У модели должно быть непустое имя".into());
        }
        if model.provider.trim().is_empty() {
            problems.push(format!("{}: выберите подключение", target()));
        } else if !snapshot.model_modules.is_empty()
            && !snapshot
                .model_modules
                .iter()
                .any(|module| module.id == model.provider)
        {
            problems.push(format!(
                "{}: подключение {} недоступно",
                target(),
                model.provider
            ));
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
        if let Some(name) = choice
            && !draft.models.contains_key(name)
        {
            problems.push(format!("{role}: отсутствующая модель {name}"));
        }
    }
    problems
}
