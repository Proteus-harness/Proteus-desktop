//! Installing and removing catalog entries. Client extensions and skills
//! land in client folders; Agent Plugins and MCP servers are written into
//! the profile at once, past the settings draft.

use std::path::PathBuf;

use anyhow::{Result, anyhow};
use gpui_kit::*;
use proteus_contracts::app_protocol::http::SetConfigBuilderRequest;

use super::super::{SettingsEvent, SettingsView};
use super::{component::MODEL_TEMPLATE_UPGRADE_HOLD, in_profile};
use crate::catalog::{
    Installed, Locations, Source, git, install,
    schema::{Entry, Kind},
};
use crate::settings::{
    Draft,
    reconcile::{CatalogChange, Replacement},
};
use crate::ui::{extensions, prefs};

impl SettingsView {
    /// Why entries of this kind cannot change now.
    pub(super) fn catalog_blocked(&self, kind: Kind) -> Option<&'static str> {
        in_profile(kind).then(|| self.profile_blocked()).flatten()
    }

    /// Installing also reads the source's checkout, which a download replaces.
    pub(super) fn catalog_install_blocked(
        &self,
        source: &Source,
        kind: Kind,
    ) -> Option<&'static str> {
        self.catalog_install_gate(source, kind, self.profile_blocked())
    }

    /// The same check with `profile`, the verdict of `profile_blocked`,
    /// worked out once for a whole list: it compares the entire draft.
    pub(super) fn catalog_install_gate(
        &self,
        source: &Source,
        kind: Kind,
        profile: Option<&'static str>,
    ) -> Option<&'static str> {
        if self.catalogs.loading.contains(source) {
            return Some("Источник сейчас скачивается");
        }
        in_profile(kind).then_some(profile).flatten()
    }

    pub(in crate::ui::settings) fn profile_blocked(&self) -> Option<&'static str> {
        if self.context.profile.is_none() {
            return Some("Для этого нужен открытый чат Proteus");
        }
        if !self
            .snapshot()
            .is_some_and(|snapshot| snapshot.writable && snapshot.target_path.is_some())
        {
            return Some("Нужен загруженный профиль, доступный для записи");
        }
        self.dirty()
            .then_some("Сначала сохраните или сбросьте изменения на других страницах настроек")
    }

    pub(in crate::ui::settings) fn catalog_idle(&self) -> bool {
        !(self.catalogs.busy || self.saving || self.reloading)
    }

    pub(super) fn install_catalog_entry(
        &mut self,
        source: Source,
        entry: Entry,
        cx: &mut Context<Self>,
    ) {
        if !self.catalog_idle() {
            return;
        }
        if let Some(reason) = self.catalog_install_blocked(&source, entry.kind) {
            self.catalog_message(Err(anyhow!(reason)));
            cx.notify();
            return;
        }
        let profile = self
            .snapshot()
            .and_then(|snapshot| snapshot.target_path.as_deref())
            .map(PathBuf::from)
            .unwrap_or_default();
        let previous = install::receipt(
            &prefs::current(cx).catalogs.installed,
            &source,
            &entry,
            &profile,
        )
        .cloned()
        .or_else(|| {
            let present = self
                .catalogs
                .inventory
                .find(&source, entry.kind, &entry.id)?;
            let locations = Locations::local().ok()?;
            (entry.kind == Kind::ClientExtension
                && present.path == locations.extensions.join(&entry.id))
            .then(|| Installed {
                source: source.clone(),
                entry: entry.id.clone(),
                version: present.version.clone().unwrap_or_default(),
                kind: entry.kind,
                profile: None,
                target: crate::catalog::Target::Folder {
                    path: present.path.clone(),
                },
            })
        });
        if previous.as_ref().is_some_and(|old| {
            matches!(&old.target, crate::catalog::Target::Component { exports, .. }
                if crate::catalog::connections::model_templates_only(exports))
        }) {
            // Replacing this receipt can hide the old package's templates
            // while existing connections still use its executable.
            self.catalog_message(Err(anyhow!(MODEL_TEMPLATE_UPGRADE_HOLD)));
            cx.notify();
            return;
        }
        let Some((_, catalog)) = self.catalogs.loaded.iter().find(|(old, _)| *old == source) else {
            return;
        };
        let catalog = catalog.clone();
        let taken = extensions::ids()
            .into_iter()
            .filter(|id| extensions::folder(id).is_some())
            .map(str::to_string)
            .collect::<Vec<_>>();
        let expected_profile = profile.clone();
        self.catalogs.busy = true;
        self.catalogs.working = Some((source.clone(), entry.id.clone()));
        self.catalogs.message = Some((
            false,
            if entry.source.is_some() {
                format!("Сборка и установка «{}»…", entry.title)
            } else {
                format!("Установка «{}»…", entry.title)
            },
        ));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let old = previous.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let locations = Locations::local()?;
                    let folder = [entry.path.clone()];
                    let prepare = || {
                        install::prepare(
                            &locations,
                            &source,
                            &catalog,
                            &entry,
                            old.as_ref(),
                            &profile,
                            &taken,
                        )
                    };
                    let installed = if entry.source.is_some() { prepare() } else {
                        git::with_files(&locations.cache, &source, catalog.revision.as_deref(), &folder, prepare)
                    }?;
                    if installed.kind == Kind::ClientExtension { extensions::rescan_files(); }
                    Ok(installed)
                })
                .await;
            if let Ok(installed) = &result
                && installed.kind == Kind::ClientExtension
            {
                // The published package belongs to the app even when the
                // settings view has closed during installation.
                let receipt = installed.clone();
                let _ = cx.update(|cx| {
                    prefs::update(cx, |prefs| prefs.catalogs.remember(receipt));
                    extensions::packages_changed(cx);
                });
            }
            this.update(cx, |this, cx| {
                let installed = match result {
                    Ok(installed) => installed,
                    Err(error) => return this.catalog_failed(error, cx),
                };
                if in_profile(installed.kind)
                    && this.snapshot().and_then(|snapshot| snapshot.target_path.as_deref())
                        .map(std::path::Path::new) != Some(expected_profile.as_path()) {
                    return this.catalog_failed(anyhow!("Профиль сменился во время установки; откройте каталог нужного профиля и повторите подключение"), cx);
                }
                if installed.kind == Kind::ProcessModule {
                    return this.connect_catalog_component(installed, previous.as_ref(), cx);
                }
                if in_profile(installed.kind) {
                    let receipt = installed.clone();
                    let replacement = replacement(&installed, previous.as_ref());
                    return this.write_catalog_profile(
                        move |draft| install::connect(draft, &installed, previous.as_ref()),
                        replacement,
                        move |cx| prefs::update(cx, |prefs| prefs.catalogs.remember(receipt)),
                        "Установлено · профиль сохранён",
                        cx,
                    );
                }
                this.catalogs.busy = false;
                let kind = installed.kind;
                if kind != Kind::ClientExtension {
                    prefs::update(cx, |prefs| prefs.catalogs.remember(installed));
                }
                this.reload_installed(kind, cx);
                this.refresh_catalog_inventory(cx);
                this.catalog_message(Ok("Установлено"));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn remove_catalog_entry(&mut self, installed: Installed, cx: &mut Context<Self>) {
        if !self.catalog_idle() {
            return;
        }
        if let Some(reason) = self.catalog_blocked(installed.kind) {
            self.catalog_message(Err(anyhow!(reason)));
            cx.notify();
            return;
        }
        self.catalogs.busy = true;
        self.catalogs.working = Some((installed.source.clone(), installed.entry.clone()));
        self.catalogs.message = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let files = installed.clone();
            let result = cx.background_executor().spawn(async move {
                let locations = Locations::local()?;
                if files.kind == Kind::ClientExtension {
                    anyhow::ensure!(matches!(&files.target, crate::catalog::Target::Folder {path} if *path == locations.extensions.join(&files.entry)), "Установка находится вне управляемой папки");
                    extensions::remove_files(&files.entry).map(Some)
                } else { install::remove_files(&locations, &files).map(|_| None) }
            }).await;
            let applied = match &result {
                Ok(Some(receipt)) => extensions::settle_removal(&installed.entry, receipt, cx).await,
                _ => Ok(true),
            };
            if matches!((&result, &applied), (Ok(Some(_)), Ok(true))) {
                let _ = cx.update(|cx| {
                    prefs::update(cx, |prefs| {
                        prefs.catalogs.installed.retain(|old| *old != installed)
                    });
                });
            }
            this.update(cx, |this, cx| {
                if let Err(error) = result {
                    return this.catalog_failed(error, cx);
                }
                if in_profile(installed.kind) {
                    let receipt = installed.clone();
                    return this.write_catalog_profile(
                        move |draft| install::disconnect(draft, &installed),
                        None,
                        move |cx| {
                            prefs::update(cx, |prefs| {
                                prefs.catalogs.installed.retain(|old| *old != receipt)
                            })
                        },
                        "Удалено из профиля",
                        cx,
                    );
                }
                let applied = match applied {
                    Ok(applied) => applied,
                    Err(error) => return this.catalog_failed(error, cx),
                };
                this.catalogs.busy = false;
                if !applied {
                    this.refresh_catalog_inventory(cx);
                    this.catalog_message(Ok("Удаление завершено; более новое состояние сохранено"));
                    cx.notify();
                    return;
                }
                if installed.kind != Kind::ClientExtension {
                    prefs::update(cx, |prefs| { prefs.catalogs.installed.retain(|old| *old != installed); });
                }
                this.reload_installed(installed.kind, cx);
                this.refresh_catalog_inventory(cx);
                this.catalog_message(Ok("Удалено"));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Saves `change` applied to the saved profile, not to the draft, and
    /// keeps the receipt only when the profile accepted it.
    pub(in crate::ui::settings) fn write_catalog_profile(
        &mut self,
        change: impl FnOnce(&mut Draft) -> Result<()>,
        replacement: Option<Replacement>,
        saved: impl FnOnce(&mut App) + 'static,
        done: &'static str,
        cx: &mut Context<Self>,
    ) {
        let mut draft = self.baseline.clone();
        let check = match self.profile_blocked() {
            Some(reason) => Err(anyhow!(reason)),
            None => change(&mut draft),
        };
        if let Err(error) = check {
            return self.catalog_failed(error, cx);
        }
        if draft == self.baseline {
            self.catalogs.busy = false;
            saved(cx);
            self.catalog_message(Ok(done));
            cx.notify();
            return;
        }
        let request = draft.changes(&self.baseline);
        self.submit_catalog_profile(request, replacement, saved, done, cx);
    }

    /// Capture the baseline and revision together before either catalog write.
    pub(super) fn submit_catalog_profile(
        &mut self,
        request: SetConfigBuilderRequest,
        replacement: Option<Replacement>,
        saved: impl FnOnce(&mut App) + 'static,
        done: &'static str,
        cx: &mut Context<Self>,
    ) {
        let submitted_revision = self.edit_revision;
        let change = CatalogChange {
            before: self.baseline.addons.clone(),
            replacement,
        };
        let Some(super::super::context::Profile { api, dir }) = self.context.profile.clone() else {
            return self.catalog_failed(anyhow!("Для этого нужен открытый чат Proteus"), cx);
        };
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { api.save_config_builder(&dir, &request) })
                .await;
            this.update(cx, |this, cx| {
                this.finish_catalog_profile_write(
                    result,
                    submitted_revision,
                    &change,
                    saved,
                    done,
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }

    pub(in crate::ui::settings) fn finish_catalog_profile_write(
        &mut self,
        result: Result<proteus_contracts::app_protocol::config_builder::ConfigBuilderSnapshot>,
        submitted_revision: u64,
        change: &CatalogChange,
        saved: impl FnOnce(&mut App),
        done: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.catalogs.busy = false;
        match result {
            Ok(snapshot) => {
                saved(cx);
                self.accept_catalog_save(snapshot, submitted_revision, change);
                self.load_addons(cx);
                self.refresh_catalog_inventory(cx);
                self.catalog_message(Ok(done));
                cx.emit(SettingsEvent::Saved);
            }
            Err(error) => self.catalog_message(Err(error.context("Профиль не сохранён"))),
        }
        cx.notify();
    }

    fn reload_installed(&mut self, kind: Kind, cx: &mut Context<Self>) {
        match kind {
            Kind::Skill => self.load_addons(cx),
            Kind::ClientExtension | Kind::AgentPlugin | Kind::McpServer | Kind::ProcessModule => {}
        }
    }

    pub(super) fn catalog_failed(&mut self, error: anyhow::Error, cx: &mut Context<Self>) {
        self.catalogs.busy = false;
        self.catalog_message(Err(error));
        cx.notify();
    }
}

fn replacement(installed: &Installed, previous: Option<&Installed>) -> Option<Replacement> {
    use crate::catalog::Target;
    match (&installed.target, &previous?.target) {
        (Target::Folder { path: new }, Target::Folder { path: old })
            if installed.kind == Kind::AgentPlugin =>
        {
            Some(Replacement::Plugin {
                old: old.clone(),
                new: new.clone(),
            })
        }
        (Target::Mcp { server: new }, Target::Mcp { server: old }) => Some(Replacement::Mcp {
            old: old.name.clone(),
            new: new.name.clone(),
        }),
        _ => None,
    }
}
