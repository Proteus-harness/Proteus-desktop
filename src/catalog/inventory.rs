//! Packages already present outside catalog receipts. Read once on a worker;
//! rendering only looks up the small immutable inventory.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::Deserialize;

use super::{
    Source, bundled_modules, local_backend, module_root,
    open::{EXTENSIONS, MODULES},
    schema::{self, Kind},
};

#[derive(Clone, Debug)]
pub struct Package {
    /// Older extension manifests do not declare a version.
    pub version: Option<String>,
    pub path: PathBuf,
    pub problem: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Inventory {
    modules: BTreeMap<String, Package>,
    extensions: BTreeMap<String, Package>,
    bundled_extensions: PathBuf,
}

impl Inventory {
    pub fn local() -> Self {
        let backend = local_backend();
        let bundled = crate::declarative::manifest::bundled_root();
        let user = crate::declarative::manifest::root();
        Self::read(backend.as_deref(), &bundled, user.as_deref())
    }

    pub fn read(backend: Option<&Path>, bundled: &Path, user: Option<&Path>) -> Self {
        let mut inventory = Self {
            bundled_extensions: bundled.to_owned(),
            ..Self::default()
        };
        if let Some(backend) = backend {
            inventory.read_modules(backend);
        }
        let (extensions, problems) = crate::declarative::manifest::discover_presence(bundled, user);
        for installed in extensions {
            inventory.extensions.insert(
                installed.id,
                Package {
                    version: None,
                    path: installed.dir,
                    problem: None,
                },
            );
        }
        // Report broken packages from the same sources as the runtime.
        for problem in problems {
            if let Some(id) = problem.dir.file_name().and_then(|id| id.to_str())
                && schema::slug(id)
                && !inventory.extensions.contains_key(id)
            {
                inventory.extensions.insert(
                    id.to_owned(),
                    Package {
                        version: None,
                        path: problem.dir,
                        problem: Some(problem.error),
                    },
                );
            }
        }
        inventory
    }

    pub fn is_bundled_extension(&self, id: &str) -> bool {
        self.extensions
            .get(id)
            .is_some_and(|package| package.path.parent() == Some(self.bundled_extensions.as_path()))
    }

    /// Matching ids in an unrelated repository do not establish provenance.
    /// Receipted third-party packages are matched by the caller before this.
    pub fn find(&self, source: &Source, kind: Kind, id: &str) -> Option<&Package> {
        match kind {
            Kind::ProcessModule if MODULES.matches(source) => self.modules.get(id),
            Kind::ClientExtension if EXTENSIONS.matches(source) => self.extensions.get(id),
            _ => None,
        }
    }

    fn read_modules(&mut self, backend: &Path) {
        let Some(root) = module_root(backend) else {
            return;
        };
        for (id, path) in bundled_modules(root) {
            let manifest = path.join("module.json");
            let parsed = (|| -> anyhow::Result<Module> {
                anyhow::ensure!(
                    std::fs::metadata(&manifest)?.len() <= 128 * 1024,
                    "module.json превышает 128 КиБ"
                );
                let module: Module = serde_json::from_slice(&std::fs::read(manifest)?)?;
                anyhow::ensure!(
                    module.id == id && !module.version.is_empty(),
                    "Неверные id или version модуля"
                );
                let command = module
                    .command
                    .first()
                    .ok_or_else(|| anyhow::anyhow!("Нет команды модуля"))?;
                let executable = Path::new(command);
                schema::relative(executable)?;
                anyhow::ensure!(
                    root.join(executable).is_file(),
                    "Не найден исполняемый файл модуля: {command}"
                );
                Ok(module)
            })();
            let (version, problem) = match parsed {
                Ok(module) => (Some(module.version), None),
                Err(error) => (None, Some(format!("{error:#}"))),
            };
            self.modules.insert(
                id,
                Package {
                    version,
                    path,
                    problem,
                },
            );
        }
    }
}

#[derive(Deserialize)]
struct Module {
    id: String,
    version: String,
    command: Vec<String>,
}

#[cfg(test)]
mod tests;
