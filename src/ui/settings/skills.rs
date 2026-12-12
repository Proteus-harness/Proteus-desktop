//! Skills page: the providers' skill catalogs, switched by
//! `addons.disabled_skills` of the draft.

use std::collections::BTreeSet;

use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use proteus_contracts::domain::SkillDescriptor;

use super::SettingsView;
use super::widgets::{Tone, card, changed_dot, chip, hashed_id, item_row, named, note, section};
use crate::settings::addons::{package_of, skill_catalogs_reported, skills};
use crate::ui::kit;

impl SettingsView {
    pub(super) fn skills_page(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let mut parts: Vec<AnyElement> = self.addons_notice(cx).into_iter().collect();
        let Some(addons) = self.addons() else {
            return parts;
        };
        let problems: Vec<AnyElement> = addons
            .catalogs
            .iter()
            .flat_map(|catalog| {
                let provider = catalog.provider.as_str();
                catalog
                    .error
                    .iter()
                    .map(move |error| (Tone::Danger, format!("{provider}: {error}")))
                    .chain(
                        catalog
                            .catalog
                            .iter()
                            .flat_map(|catalog| &catalog.warnings)
                            .map(move |warning| (Tone::Warning, format!("{provider}: {warning}"))),
                    )
            })
            .map(|(tone, text)| problem(text, tone, cx))
            .collect();
        if !problems.is_empty() {
            parts.push(card(problems, cx).into_any_element());
        }
        let skills: Vec<_> = skills(addons).collect();
        let providers: BTreeSet<&str> = skills.iter().map(|(provider, _)| *provider).collect();
        let enabled = skills
            .iter()
            .filter(|(_, skill)| self.draft.skill_enabled(&skill.id))
            .count();
        let mut rows: Vec<AnyElement> = skills
            .iter()
            .map(|(provider, skill)| {
                self.skill_row(skill, (providers.len() > 1).then_some(*provider), cx)
            })
            .collect();
        if rows.is_empty() {
            let text = if skill_catalogs_reported(addons) {
                "Поставщики контекста не нашли навыков."
            } else {
                "Полный список навыков недоступен."
            };
            rows.push(note(text, cx).into_any_element());
        }
        parts.push(
            section(
                if skills.len() > 1 {
                    format!("Навыки · {enabled} из {}", skills.len())
                } else {
                    "Навыки".into()
                },
                None,
                None,
                card(rows, cx),
                cx,
            )
            .into_any_element(),
        );
        parts
    }

    fn skill_row(
        &self,
        skill: &SkillDescriptor,
        provider: Option<&str>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let on = self.draft.skill_enabled(&skill.id);
        let changed = on != self.baseline.skill_enabled(&skill.id);
        let mut chips = vec![chip(skill.source.clone(), Tone::Muted, cx)];
        chips.extend(provider.map(|provider| chip(provider.to_string(), Tone::Muted, cx)));
        // Off in the saved catalog though the list allows it: its package is off.
        if !skill.enabled && self.baseline.skill_enabled(&skill.id) {
            let package = self
                .addons()
                .and_then(|addons| package_of(addons, &skill.id));
            chips.push(chip(
                package.map_or("не загружается".to_string(), |package| {
                    format!("пакет {package} выключен")
                }),
                Tone::Warning,
                cx,
            ));
        }
        let id = skill.id.clone();
        let title = h_flex()
            .min_w_0()
            .gap_2()
            .items_center()
            .child(named(
                hashed_id("skill-name", &skill.id),
                skill.id.clone(),
                Some(skill.description.clone().into()),
                Some(skill.path.display().to_string().into()),
                cx,
            ))
            .when(changed, |line| line.child(changed_dot(cx)));
        let switch = kit::switch(hashed_id("skill", &skill.id))
            .checked(on)
            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                let checked = *checked;
                this.update_draft(cx, |draft| draft.set_skill(&id, checked));
            }));
        let trailing = chips
            .into_iter()
            .map(IntoElement::into_any_element)
            .chain([switch.into_any_element()]);
        self.spotted(
            &super::spot::skill(&skill.id),
            item_row(title, trailing),
            cx,
        )
    }
}

fn problem(text: String, tone: Tone, cx: &App) -> AnyElement {
    let theme = cx.theme();
    note(text, cx)
        .text_color(match tone {
            Tone::Danger => crate::ui::theme::danger_text(theme),
            _ => crate::ui::theme::warning_text(theme),
        })
        .into_any_element()
}
