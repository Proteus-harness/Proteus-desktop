//! Module-owned connection templates. Discovery runs on a worker; rendering
//! receives immutable choices and never guesses provider implementations.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::Path,
};

use anyhow::{Context, Result, ensure};
use proteus_contracts::app_protocol::{
    config_builder::ConfigBuilderSnapshot,
    http::{ComponentPackageInstall, SetConfigBuilderRequest},
};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    Installed, Target, bundled_modules, local_backend, module_root,
    schema::{self, Kind},
};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Template {
    pub id: String,
    pub title: String,
    pub description: String,
    pub module_id: String,
    pub module_config: Value,
    pub env_allowlist: Vec<String>,
    #[serde(default)]
    pub auth: Option<Authentication>,
}

/// Management argv owned by the installed module, outside the model protocol.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Authentication {
    pub command: Vec<String>,
    pub credential_file_key: String,
}

impl Authentication {
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.command.is_empty()
                && self.command.len() <= 16
                && self.command.iter().all(|arg| {
                    !arg.is_empty() && arg.len() <= 1024 && !arg.chars().any(char::is_control)
                })
                && !self.credential_file_key.is_empty()
                && !self.credential_file_key.chars().any(char::is_control),
            "Неверная команда авторизации модуля"
        );
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModuleManifest {
    pub id: String,
    pub version: String,
    pub command: Vec<String>,
    pub exports: BTreeMap<String, Vec<String>>,
    pub sha256: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub model_connections: Vec<Template>,
}

impl ModuleManifest {
    pub(crate) fn validate_connections(&self) -> Result<()> {
        let mut seen = BTreeSet::new();
        for template in &self.model_connections {
            identity(&template.id)?;
            identity(&template.module_id)?;
            ensure!(
                seen.insert(&template.id),
                "Повтор варианта подключения: {}",
                template.id
            );
            if let Some(auth) = &template.auth {
                auth.validate()?;
            }
            ensure!(
                !template.title.trim().is_empty(),
                "У варианта подключения нет названия"
            );
            ensure!(
                template.module_config.is_object(),
                "Параметры подключения должны быть объектом"
            );
            ensure!(
                self.exports
                    .get("model")
                    .is_some_and(|ids| ids.iter().any(|id| id == "*" || id == &template.module_id)),
                "Вариант подключения не объявлен в экспортах пакета"
            );
        }
        Ok(())
    }
}

/// A source of named connection templates, not a concrete profile component.
pub(crate) fn model_templates_only(exports: &BTreeMap<String, Vec<String>>) -> bool {
    exports.len() == 1
        && exports
            .get("model")
            .is_some_and(|ids| matches!(ids.as_slice(), [id] if id == "*"))
}

/// Mirrors the receipt identity used by Preferences::remember. Check the
/// current inventory again at publish, not only what a settings view captured.
pub(crate) fn template_receipt_would_replace(candidate: &Installed, current: &[Installed]) -> bool {
    current.iter().any(|old| {
        old.source == candidate.source
            && old.entry == candidate.entry
            && old.profile == candidate.profile
    })
}

#[derive(Clone, Debug)]
pub struct Choice {
    pub package: String,
    pub command: Vec<String>,
    pub icon: Option<String>,
    pub template: Template,
    /// Whether the package can instantiate a caller-named model export.
    pub named: bool,
}

impl Choice {
    pub fn key(&self) -> String {
        super::key(&format!("{:?}\n{}", self.command, self.template.id))
    }

    pub fn available_id(&self, snapshot: &ConfigBuilderSnapshot) -> String {
        let base = &self.template.module_id;
        if !self.named {
            return base.clone();
        }
        (1..)
            .map(|number| {
                if number == 1 {
                    base.clone()
                } else {
                    format!("{base}-{number}")
                }
            })
            .find(|id| self.check_id(id, snapshot).is_ok())
            .expect("unbounded unique connection id")
    }

    pub fn check_id(&self, id: &str, snapshot: &ConfigBuilderSnapshot) -> Result<()> {
        identity(id)?;
        ensure!(
            self.named || id == self.template.module_id,
            "Этот модуль использует фиксированное имя подключения"
        );
        ensure!(
            !connection_exists(snapshot, id),
            "Подключение {id} уже есть в конфиге"
        );
        ensure!(
            !snapshot
                .module_config
                .get("model")
                .is_some_and(|config| config.contains_key(id)),
            "Параметры с именем {id} уже есть в конфиге"
        );
        Ok(())
    }

    pub fn request(
        &self,
        id: &str,
        snapshot: &ConfigBuilderSnapshot,
    ) -> Result<SetConfigBuilderRequest> {
        self.check_id(id, snapshot)?;
        let base = format!("model-{id}");
        let component = (1..)
            .map(|number| {
                if number == 1 {
                    base.clone()
                } else {
                    format!("{base}-{number}")
                }
            })
            .find(|id| !snapshot.plugins.iter().any(|plugin| &plugin.id == id))
            .expect("unbounded unique component id");
        Ok(SetConfigBuilderRequest {
            component_packages: vec![ComponentPackageInstall {
                id: component,
                command: self.command.clone(),
                icon: self.icon.clone(),
                exports: BTreeMap::from([("model".into(), vec![id.to_owned()])]),
                env_allowlist: self.template.env_allowlist.clone(),
                initial_config: BTreeMap::from([(
                    "model".into(),
                    BTreeMap::from([(id.to_owned(), self.template.module_config.clone())]),
                )]),
                replace: Vec::new(),
            }],
            ..Default::default()
        })
    }
}

fn identity(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty() && id.trim() == id && id != "*" && !id.chars().any(char::is_control),
        "Укажите непустое имя подключения без управляющих символов"
    );
    Ok(())
}

pub fn connection_exists(snapshot: &ConfigBuilderSnapshot, id: &str) -> bool {
    snapshot.model_modules.iter().any(|module| module.id == id)
        || snapshot
            .plugins
            .iter()
            .flat_map(|plugin| &plugin.exports)
            .any(|export| export.slot == "model" && export.id == id)
}

#[derive(Default)]
pub struct Discovery {
    pub choices: Vec<Choice>,
    pub problems: Vec<String>,
}

/// Bundled and already installed packages share one metadata format. No
/// provider calls, key reads or package downloads are part of discovery.
pub fn discover(installed: &[Installed]) -> Discovery {
    let backend = local_backend();
    discover_with_root(installed, backend.as_deref().and_then(module_root))
}

struct RecordedComponent<'a> {
    id: &'a str,
    version: &'a str,
    command: &'a [String],
}

fn discover_with_root(installed: &[Installed], root: Option<&Path>) -> Discovery {
    let mut paths = BTreeMap::new();
    if let Some(root) = root {
        for (id, path) in bundled_modules(root) {
            paths.insert(
                path.join("module.json"),
                (root.to_path_buf(), id, Vec::new()),
            );
        }
    }
    for entry in installed {
        if let Target::Component { path, command, .. } = &entry.target {
            let (_, _, recorded) = paths
                .entry(
                    path.join("share/modules")
                        .join(&entry.entry)
                        .join("module.json"),
                )
                .or_insert_with(|| (path.clone(), entry.entry.clone(), Vec::new()));
            // The installer saves an exact argv and nonempty version.
            // Keep legacy entries without that association discoverable.
            if entry.kind == Kind::ProcessModule
                && !entry.version.trim().is_empty()
                && command
                    .first()
                    .is_some_and(|arg| Path::new(arg).is_absolute())
            {
                recorded.push(RecordedComponent {
                    id: &entry.entry,
                    version: &entry.version,
                    command,
                });
            }
        }
    }
    let mut result = Discovery::default();
    let mut seen = BTreeSet::new();
    for (manifest, (root, id, recorded)) in paths {
        match read_choices(&manifest, &root, &recorded) {
            Ok(choices) => {
                for choice in choices {
                    if seen.insert(choice.key()) {
                        result.choices.push(choice);
                    }
                }
            }
            Err(error) => result.problems.push(format!("{id}: {error:#}")),
        }
    }
    result.choices.sort_by(|a, b| {
        a.template
            .title
            .cmp(&b.template.title)
            .then(a.package.cmp(&b.package))
    });
    result
}

fn read_choices(
    manifest_path: &Path,
    root: &Path,
    recorded: &[RecordedComponent<'_>],
) -> Result<Vec<Choice>> {
    let metadata = match std::fs::metadata(manifest_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.len() <= 128 * 1024,
        "module.json превышает 128 КиБ"
    );
    let manifest: ModuleManifest =
        serde_json::from_slice(&std::fs::read(manifest_path)?).context("Неверный module.json")?;
    if manifest.model_connections.is_empty() {
        return Ok(Vec::new());
    }
    manifest.validate_connections()?;
    let first = manifest.command.first().context("У модуля нет команды")?;
    schema::relative(Path::new(first))?;
    let executable = root.join(first);
    let mut command = manifest.command;
    command[0] = executable
        .to_str()
        .context("Путь модуля не в UTF-8")?
        .to_owned();
    if !recorded.is_empty() {
        ensure!(
            recorded.iter().any(|entry| {
                entry.id == manifest.id
                    && entry.version == manifest.version
                    && entry.command == command.as_slice()
            }),
            "id, версия или команда module.json не соответствуют сохранённой установке"
        );
    }
    let mut file = std::fs::File::open(&executable)?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    ensure!(
        format!("{:x}", hash.finalize()).eq_ignore_ascii_case(&manifest.sha256),
        "Исполняемый файл не соответствует module.json"
    );
    let named = manifest
        .exports
        .get("model")
        .is_some_and(|ids| ids.iter().any(|id| id == "*"));
    let icon = module_icon(
        manifest.icon.as_deref(),
        manifest_path.parent().context("У модуля нет папки")?,
    );
    Ok(manifest
        .model_connections
        .into_iter()
        .map(|template| Choice {
            package: manifest.id.clone(),
            command: command.clone(),
            icon: icon.clone(),
            template,
            named,
        })
        .collect())
}

/// Relative author artwork belongs to the module package. Persist its stable
/// location with the executable; plain Lucide names and bundled assets stay IDs.
pub(crate) fn module_icon(value: Option<&str>, directory: &Path) -> Option<String> {
    let value = value.filter(|value| !value.is_empty())?;
    let path = Path::new(value);
    if !path.is_absolute()
        && !value.contains(':')
        && (value.contains('/') || value.ends_with(".svg") || value.ends_with(".png"))
    {
        Some(directory.join(path).to_string_lossy().into_owned())
    } else {
        Some(value.to_owned())
    }
}

#[cfg(test)]
mod tests;
