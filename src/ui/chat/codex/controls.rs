// Адаптировано из Zed: crates/agent_ui/src/agent_model_selector.rs
// (catalog-driven model selection in the conversation's input controls).
use super::*;
use crate::tool_display::{PlanStep, StepStatus};
use crate::ui::kit::{self, ButtonLabel as _, Hint as _};
use crate::ui::{motion, prefs};
use gpui_kit::assets::IconName;
use gpui_kit::base::Placement;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::*;

fn model_index(models: &[Model], selected: Option<&str>) -> Option<usize> {
    match selected {
        Some(id) => models.iter().position(|model| model.model == id),
        None => models.iter().position(|model| model.default),
    }
}

/// Keep the selected effort on the same effective model, but apply the
/// destination model's own default when switching to a different one.
fn select_model(
    models: &[Model],
    selected: &mut Option<String>,
    effort: &mut Option<String>,
    id: &str,
) -> bool {
    let Some(model) = model_index(models, Some(id)).map(|index| &models[index]) else {
        return false;
    };
    let same =
        model_index(models, selected.as_deref()).is_some_and(|index| models[index].model == id);
    let preferred = if same { effort.as_deref() } else { None };
    let next = crate::conversations::CodexSelection::for_model(model, preferred);
    if selected.as_deref() == Some(id) && *effort == next.effort {
        return false;
    }
    *selected = Some(next.model);
    *effort = next.effort;
    true
}

/// An effort popup belongs to the exact model that supplied its options.
fn select_effort(
    models: &[Model],
    selected: &mut Option<String>,
    effort: &mut Option<String>,
    shown_model: &str,
    chosen: &str,
) -> bool {
    let Some(model) = model_index(models, selected.as_deref()).map(|index| &models[index]) else {
        return false;
    };
    if model.model != shown_model || !model.efforts.iter().any(|value| value == chosen) {
        return false;
    }
    if selected.is_some() && effort.as_deref() == Some(chosen) {
        return false;
    }
    *selected = Some(model.model.clone());
    *effort = Some(chosen.to_owned());
    true
}

/// The retained dock needs the captions and icons, not the event envelope.
pub(super) struct Plan(Box<[(String, StepStatus)]>);

impl Plan {
    pub(super) fn project(mut update: Value) -> Option<Self> {
        let Value::Array(rows) = update.get_mut("plan")?.take() else {
            return None;
        };
        // Visibility follows the original array, even if all rows are malformed.
        if rows.is_empty() {
            return None;
        }
        let steps = rows.into_iter().filter_map(|mut row| {
            let Value::String(step) = row.get_mut("step")?.take() else {
                return None;
            };
            let status = match row.get("status").and_then(Value::as_str) {
                Some("completed") => StepStatus::Completed,
                Some("inProgress") => StepStatus::InProgress,
                _ => StepStatus::Pending,
            };
            Some((step, status))
        });
        Some(Self(steps.collect()))
    }

    fn steps(&self) -> impl Iterator<Item = PlanStep<'_>> {
        self.0.iter().map(|(step, status)| PlanStep {
            step,
            status: *status,
        })
    }
}

impl Chat {
    pub(in crate::ui::chat) fn render_codex_dock(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let binding = self.codex.as_ref()?;
        let model_index = model_index(&binding.models, binding.model.as_deref());
        let model = model_index.map(|index| &binding.models[index]);
        let selected = binding.model.clone();
        let title = model
            .map(|model| model.title.clone())
            .or_else(|| selected.clone())
            .unwrap_or_else(|| "Модель Codex".into());
        let has_efforts = model.is_some_and(|model| !model.efforts.is_empty());
        let models = binding.models.clone();
        let chat = cx.weak_entity();
        let busy = self.session.running();
        let model_menu = crate::ui::context::menu_button(
            "codex-model-menu",
            kit::button("codex-model")
                .faded_label(title)
                .hint("Модель Codex", cx)
                .quiet(cx)
                .small()
                .px_1()
                .max_w(prefs::scaled(240.))
                .disabled(busy || models.is_empty()),
            false,
            move |menu, _, _| {
                models.iter().fold(menu, |menu, model| {
                    let chat = chat.clone();
                    // Resolve the option again against the current catalog on click.
                    let model_id = model.model.clone();
                    menu.item(
                        crate::ui::selection::menu_option(
                            model.title.clone(),
                            Some(&model.model) == selected.as_ref(),
                        )
                        .on_click(move |_, _, cx| {
                            chat.update(cx, |this, cx| {
                                if this.session.running() {
                                    return;
                                }
                                let Some(binding) = this.codex.as_mut() else {
                                    return;
                                };
                                if select_model(
                                    &binding.models,
                                    &mut binding.model,
                                    &mut binding.effort,
                                    &model_id,
                                ) {
                                    this.remember_codex_selection(cx);
                                    cx.notify();
                                }
                            })
                            .ok();
                        }),
                    )
                })
            },
        )
        .floating();
        let models = binding.models.clone();
        let selected = binding.effort.clone();
        let chat = cx.weak_entity();
        let effort_menu = crate::ui::context::menu_button(
            "codex-effort-menu",
            kit::button("codex-effort")
                .faded_label(selected.clone().unwrap_or_else(|| "По умолчанию".into()))
                .hint("Глубина рассуждений", cx)
                .quiet(cx)
                .small()
                .px_1()
                .disabled(busy || !has_efforts),
            false,
            move |menu, _, _| {
                let Some(index) = model_index else {
                    return menu;
                };
                let model = &models[index];
                model.efforts.iter().fold(menu, |menu, effort| {
                    let chat = chat.clone();
                    let model_id = model.model.clone();
                    let effort = effort.clone();
                    menu.item(
                        crate::ui::selection::menu_option(
                            effort.clone(),
                            Some(&effort) == selected.as_ref(),
                        )
                        .on_click(move |_, _, cx| {
                            chat.update(cx, |this, cx| {
                                if this.session.running() {
                                    return;
                                }
                                let Some(binding) = this.codex.as_mut() else {
                                    return;
                                };
                                if select_effort(
                                    &binding.models,
                                    &mut binding.model,
                                    &mut binding.effort,
                                    &model_id,
                                    &effort,
                                ) {
                                    this.remember_codex_selection(cx);
                                    cx.notify();
                                }
                            })
                            .ok();
                        }),
                    )
                })
            },
        )
        .floating();
        let pending = self.render_codex_requests(window, cx);
        let error = self.session.link_error.clone();
        let plan = self
            .codex
            .as_ref()
            .and_then(|binding| binding.plan.as_ref());
        let plan = plan.map(|_| {
            let chat = cx.weak_entity();
            crate::ui::context::menu_button(
                "codex-plan-menu",
                kit::button("codex-plan")
                    .icon(IconName::ListChecks)
                    .faded_label("План")
                    .quiet(cx)
                    .small()
                    .px_1(),
                false,
                move |menu, _, _| {
                    let chat = chat.clone();
                    menu.item(
                        PopupMenuItem::element(move |window, cx| {
                            let width = prefs::scaled(264.)
                                .to_pixels(window.rem_size())
                                .min((motion::popup_inner_width(window) - px(24.)).max(px(0.)));
                            let steps = chat
                                .upgrade()
                                .and_then(|chat| chat.read(cx).codex.as_ref()?.plan.as_ref())
                                .into_iter()
                                .flat_map(Plan::steps);
                            div()
                                .w(width)
                                .child(super::super::tool_row::plan_list(steps, cx))
                        })
                        .disabled(true),
                    )
                },
            )
            .widget_panel(Placement::Top)
        });
        Some(
            v_flex()
                .w_full()
                .gap_2()
                .p_2()
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("Codex"),
                        )
                        .child(model_menu)
                        .child(effort_menu)
                        .children(plan),
                )
                .children(error.map(|error| {
                    div()
                        .text_xs()
                        .text_color(crate::ui::theme::danger_text(cx.theme()))
                        .child(error)
                }))
                .children(pending)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Model, model_index, select_effort, select_model};

    #[test]
    fn codex_plan_keeps_menu_visibility_and_protocol_statuses() {
        use super::{Plan, StepStatus::*};
        use serde_json::json;

        for update in [
            json!({"preview":"…","truncated":true}),
            json!({"plan":[]}),
            json!({"plan":null}),
        ] {
            assert!(Plan::project(update).is_none());
        }
        let malformed = Plan::project(json!({"plan":[null, {"step":false}]})).unwrap();
        assert_eq!(malformed.steps().count(), 0);
        let plan = Plan::project(json!({"plan":[
            {"step":"A", "status":"completed"}, null, {"step":"Б", "status":"inProgress"},
            {"step":"", "status":"in_progress"}, {"step":"A"}
        ]}))
        .unwrap();
        assert_eq!(
            plan.steps()
                .map(|row| (row.step, row.status))
                .collect::<Vec<_>>(),
            [
                ("A", Completed),
                ("Б", InProgress),
                ("", Pending),
                ("A", Pending)
            ]
        );
    }

    #[test]
    fn codex_choices_preserve_effort_and_reject_a_previous_models_popup() {
        let model = |id: &str, default, default_effort: &str, efforts: &[&str]| Model {
            model: id.into(),
            title: id.into(),
            default,
            default_effort: default_effort.into(),
            efforts: efforts.iter().map(|value| (*value).into()).collect(),
        };
        let models = [
            model("first", true, "low", &["low", "high"]),
            model("second", false, "medium", &["medium", "low"]),
        ];
        let (mut selected, mut effort) = (None, None);
        assert!(select_effort(
            &models,
            &mut selected,
            &mut effort,
            "first",
            "high"
        ));
        assert!(!select_model(&models, &mut selected, &mut effort, "first"));
        assert_eq!(effort.as_deref(), Some("high"));
        assert!(select_model(&models, &mut selected, &mut effort, "second"));
        assert_eq!(effort.as_deref(), Some("medium"));
        assert!(!select_effort(
            &models,
            &mut selected,
            &mut effort,
            "first",
            "low"
        ));
        assert!(!select_effort(
            &models,
            &mut selected,
            &mut effort,
            "second",
            "high"
        ));
        assert!(!select_model(
            &models,
            &mut selected,
            &mut effort,
            "removed"
        ));
        assert_eq!(selected.as_deref(), Some("second"));
        assert_eq!(effort.as_deref(), Some("medium"));
        assert!(select_effort(
            &models,
            &mut selected,
            &mut effort,
            "second",
            "low"
        ));
        assert!(!select_effort(
            &models,
            &mut selected,
            &mut effort,
            "second",
            "low"
        ));
    }

    #[test]
    fn explicit_model_and_catalog_default_choose_the_first_matching_row() {
        let model = |id: &str, default| Model {
            model: id.into(),
            title: id.into(),
            default,
            default_effort: String::new(),
            efforts: Vec::new(),
        };
        let models = [
            model("manual", false),
            model("default", true),
            model("manual", true),
        ];
        assert_eq!(model_index(&models, None), Some(1));
        assert_eq!(model_index(&models, Some("manual")), Some(0));
        assert_eq!(model_index(&models, Some("missing")), None);
        assert_eq!(model_index(&models[..1], None), None);
    }
}
