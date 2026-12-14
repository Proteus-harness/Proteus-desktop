//! Resolve saved visual associations without writing either document.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use super::select_path;
use crate::preferences::VisualConfigRegistry;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionOrigin {
    #[default]
    Default,
    Binding,
    Manual,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowSelection {
    /// None selects the existing built-in/default Desktop visual values.
    pub path: Option<PathBuf>,
    pub origin: SelectionOrigin,
}

/// Window-owned selection intent; late session loads cannot undo a manual pick.
impl WindowSelection {
    /// Returns whether the automatic source changed. The caller only loads a
    /// newly selected source, so ordinary model/session events do not reload it.
    pub fn apply_agent_binding(
        &mut self,
        registry: &VisualConfigRegistry,
        agent: Option<&Path>,
    ) -> Result<bool> {
        if self.origin == SelectionOrigin::Manual {
            return Ok(false);
        }
        let selected = registry.resolve(agent)?;
        let changed = *self != selected;
        *self = selected;
        Ok(changed)
    }
}

impl VisualConfigRegistry {
    pub fn bind(&mut self, agent: &Path, visual: &Path) -> Result<()> {
        let agent = canonical_agent(agent)?;
        let visual = select_path(visual, Some(&agent))?;
        super::load(&visual, Some(&agent))?;
        self.bindings.insert(agent, visual);
        Ok(())
    }

    pub fn set_default(&mut self, path: Option<&Path>) -> Result<()> {
        let selected = path.map(|path| select_path(path, None)).transpose()?;
        if let Some(path) = selected.as_deref() {
            super::load(path, None)?;
        }
        self.default_config = selected;
        Ok(())
    }

    pub fn resolve(&self, agent: Option<&Path>) -> Result<WindowSelection> {
        if let Some(agent) = agent {
            let agent = canonical_agent(agent)?;
            if let Some(path) = self.bindings.get(&agent) {
                return Ok(WindowSelection {
                    path: Some(select_path(path, Some(&agent))?),
                    origin: SelectionOrigin::Binding,
                });
            }
        }
        Ok(WindowSelection {
            path: self
                .default_config
                .as_deref()
                .map(|path| select_path(path, agent))
                .transpose()?,
            origin: SelectionOrigin::Default,
        })
    }
}

pub(super) fn canonical_agent(path: &Path) -> Result<PathBuf> {
    path.canonicalize()
        .with_context(|| format!("agent configuration is unavailable: {}", path.display()))
}
