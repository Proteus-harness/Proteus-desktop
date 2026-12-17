use proteus_contracts::app_protocol::http::SetConfigBuilderRequest;

use super::*;
use crate::settings::reconcile::CatalogChange;

pub(super) enum ProfileChange<'a> {
    Catalog(&'a CatalogChange),
    Connection(&'a Draft),
    Save(&'a Draft),
}

impl context::Profile {
    /// Keep the connection and session directory paired across the background
    /// write. Only the originating view may reconcile the result.
    pub(super) fn submit(
        self,
        request: SetConfigBuilderRequest,
        cx: &mut Context<SettingsView>,
        finish: impl FnOnce(
            &mut SettingsView,
            anyhow::Result<ConfigBuilderSnapshot>,
            &mut Context<SettingsView>,
        ) + 'static,
    ) {
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { self.api.save_config_builder(&self.dir, &request) })
                .await;
            this.update(cx, |this, cx| finish(this, result, cx)).ok();
        })
        .detach();
    }
}

impl SettingsView {
    /// Acknowledge the disk snapshot once. Overlay only edits newer than the
    /// submitted state and keep any newer raw editor inputs mounted.
    pub(super) fn accept_save(
        &mut self,
        snapshot: ConfigBuilderSnapshot,
        submitted_revision: u64,
        origin: ProfileChange<'_>,
    ) {
        if self.edit_revision == submitted_revision {
            self.accept(snapshot);
            return;
        }
        self.profile_conflict = None;
        self.accept_baseline(snapshot);
        if matches!(origin, ProfileChange::Save(sent) if sent == self.baseline.as_ref()) {
            // The acknowledged values already match the sent values. Keep
            // the newer draft and editors without a second reconciliation.
            return;
        }
        let manual = matches!(origin, ProfileChange::Save(_));
        let mut conflicts = Vec::new();
        let (previous_addons, replacement) = match origin {
            ProfileChange::Catalog(change) => (&change.before, change.replacement.as_ref()),
            ProfileChange::Connection(previous) | ProfileChange::Save(previous) => {
                if manual {
                    let raw = self
                        .editors
                        .json
                        .iter()
                        .filter_map(|((slot, module), field)| {
                            field
                                .revision
                                .edited_after(submitted_revision)
                                .then_some((slot.as_str(), module.as_str()))
                        });
                    conflicts.extend(
                        self.draft
                            .rebase_acknowledged(previous, &self.baseline, raw)
                            .into_iter()
                            .map(str::to_owned),
                    );
                } else {
                    self.draft.rebase_registration(previous, &self.baseline);
                }
                let model_conflict =
                    self.editors
                        .registered(previous, &self.draft, submitted_revision, manual);
                if model_conflict && !conflicts.iter().any(|area| area == "модели") {
                    conflicts.push("модели".into());
                }
                (&previous.addons, None)
            }
        };
        let before = self.draft.addons.mcp_servers.clone();
        let edited: std::collections::BTreeSet<String> = self
            .editors
            .mcp
            .iter()
            .filter_map(|(row, form)| {
                form.last_edit
                    .filter(|&revision| !manual || revision > submitted_revision)
                    .and_then(|_| before.get(self.mcp_rows.index(*row)?))
                    .map(|server| server.name.clone())
            })
            .collect();
        // A full Save ACK can also report an order change. Keep the order
        // from the server if this list itself has no later local intent.
        if manual {
            let addons = &mut self.draft.addons;
            let accepted = &self.baseline.addons;
            if addons.mcp_servers == previous_addons.mcp_servers && edited.is_empty() {
                addons.mcp_servers.clone_from(&accepted.mcp_servers);
            }
            if addons.addons.plugins == previous_addons.addons.plugins {
                addons.addons.plugins.clone_from(&accepted.addons.plugins);
            }
        }
        conflicts.extend(CatalogChange::rebase_addons(
            previous_addons,
            replacement,
            &mut self.draft.addons,
            &self.baseline.addons,
            &edited,
        ));
        self.remap_mcp_editors(&before);
        if !conflicts.is_empty() {
            let saved = if manual {
                "Профиль сохранён"
            } else {
                "Каталог сохранён"
            };
            self.clear_feedback();
            self.profile_conflict = Some(format!("{saved}. Конфликт: {}. Ваши правки оставлены несохранёнными; проверьте их перед «Сохранить» или сбросьте к сохранённому профилю.", conflicts.join(", ")).into());
        }
    }

    pub(super) fn save(&mut self, cx: &mut Context<Self>) {
        if !self.can_save() {
            return;
        }
        let Some(profile) = self.context.profile.clone() else {
            return;
        };
        let submitted = self.draft.clone();
        let request = submitted.changes(&self.baseline);
        let submitted_revision = self.edit_revision;
        self.saving = true;
        self.clear_feedback();
        cx.notify();
        profile.submit(request, cx, move |this, result, cx| {
            this.saving = false;
            match result {
                Ok(snapshot) => {
                    this.accept_save(
                        snapshot,
                        submitted_revision,
                        ProfileChange::Save(&submitted),
                    );
                    this.load_addons(cx);
                    let text = if this.dirty() {
                        "Сохранено · более новые изменения ещё не сохранены"
                    } else {
                        "Сохранено"
                    };
                    if this.profile_conflict.is_none() {
                        this.show_feedback(text, false, cx);
                    }
                    cx.emit(SettingsEvent::Saved);
                }
                Err(error) => {
                    this.show_feedback(format!("Не сохранено: {error:#}"), true, cx);
                }
            }
            cx.notify();
        });
    }
}
