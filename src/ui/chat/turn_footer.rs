//! Compact controls and per-turn metadata below chat messages.
use super::{Chat, stamp};
use crate::preferences::ViewPreferences;
use crate::transcript::Entry;
use crate::ui::kit::{self, ButtonLabel as _, Hint as _};
use crate::ui::{fade, prefs};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::{
    sync::{Arc, Weak},
    time::Duration,
};

fn footer_row(always: bool, cx: &App) -> Div {
    h_flex()
        .font_family(cx.theme().font_family.clone())
        .h_5()
        .gap_1()
        .items_center()
        .when(!always, |row| {
            // Keep the reserved line, but reveal it only over its own controls.
            row.opacity(0.).hover(|style| style.opacity(1.))
        })
        .text_color(cx.theme().chat_secondary_foreground)
}

pub(super) fn user_footer(entry: &Entry, copyable: bool, cx: &App) -> Option<AnyElement> {
    let view = prefs::visual(cx).view;
    let time = view
        .turn_time
        .then(|| stamp::time_text(entry.time))
        .flatten();
    (copyable || time.is_some()).then(|| {
        footer_row(view.turn_info_always, cx)
            .self_end()
            .when(copyable, |row| {
                row.child(
                    kit::Clipboard::new(ElementId::NamedInteger(
                        "copy-user-message".into(),
                        entry.key,
                    ))
                    .value_fn({
                        let text = entry.text.clone();
                        move |_, cx| {
                            TurnCopyIntent::retire(cx);
                            SharedString::from(text.clone())
                        }
                    })
                    .hint("Копировать сообщение", cx)
                    .xsmall(),
                )
            })
            .children(time.map(|time| div().flex_none().px_1().text_xs().child(time)))
            .into_any_element()
    })
}

fn turn_label(end: &stamp::TurnEnd, view: ViewPreferences) -> (String, bool) {
    use crate::preferences::TurnField;
    let metrics = end.metrics.as_deref();
    crate::turn_caption::Caption {
        time: view.turn_time.then(|| stamp::time_text(end.time)).flatten(),
        tps: end.tps(),
        input: metrics.and_then(|m| m.input_tokens),
        cached: metrics.and_then(|m| m.cached_input_tokens),
        output: metrics.and_then(|m| m.output_tokens),
    }
    .render(
        view.turn_order,
        |field| match field {
            TurnField::Time => view.turn_time,
            TurnField::Model => view.turn_model,
            TurnField::Tps => view.turn_tps,
            TurnField::Input => view.turn_input,
            TurnField::Output => view.turn_output,
            TurnField::Cache => view.turn_cache,
        },
        |add| {
            if let Some(metrics) = metrics {
                for model in &metrics.models {
                    let name = model.model.trim();
                    if !name.is_empty() && metrics.models.len() > 1 && !model.provider.is_empty() {
                        add(&format!("{}/{name}", model.provider));
                    } else {
                        add(name);
                    }
                }
            }
        },
    )
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum CopyPhase {
    #[default]
    Idle,
    Pending(u64),
    Copied(u64),
}

#[derive(Default)]
pub(super) struct CopyState {
    generation: u64,
    phase: CopyPhase,
    task: Option<Task<()>>,
}

/// The clipboard is shared by all windows. Per-chat generations still
/// own pending indicators, but a later answer or prompt copy wins.
#[derive(Default)]
struct TurnCopyIntent(Option<Arc<()>>);

impl Global for TurnCopyIntent {}

impl TurnCopyIntent {
    fn begin(cx: &mut App) -> Weak<()> {
        let intent = &mut cx.default_global::<Self>().0;
        // Only the app owns the marker. Either copy action can retire it
        // while workers still own their weak references.
        Arc::downgrade(intent.insert(Arc::new(())))
    }

    fn retire(cx: &mut App) {
        cx.default_global::<Self>().0 = None;
    }
}

impl Chat {
    pub(super) fn turn_footer(
        &self,
        key: u64,
        end_key: u64,
        end: stamp::TurnEnd,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let copied = self.turn_copy.phase == CopyPhase::Copied(key);
        let view = prefs::visual(cx).view;
        let (label, _) = turn_label(&end, view);
        footer_row(view.turn_info_always, cx)
            .self_start()
            .max_w_full()
            .min_w_0()
            .when(end.copyable, |row| {
                let copy = kit::button(ElementId::NamedInteger("copy-turn".into(), key))
                    .quiet(cx)
                    .xsmall()
                    .icon(if copied {
                        IconName::Check
                    } else {
                        IconName::Copy
                    })
                    .disabled(self.turn_copy.phase == CopyPhase::Pending(key))
                    .hint(
                        if copied {
                            "Скопировано"
                        } else {
                            "Копировать ответ"
                        },
                        cx,
                    )
                    .on_click(cx.listener(move |chat, _, _, cx| {
                        chat.copy_turn(key, end_key, cx);
                    }));
                row.child(div().flex_none().child(copy))
            })
            .when(!label.is_empty(), |row| {
                let caption =
                    fade::caption(ElementId::NamedInteger("turn-info".into(), key), label);
                row.child(div().min_w_0().px_1().text_xs().child(caption))
            })
            .into_any_element()
    }

    fn copy_turn(&mut self, key: u64, end_key: u64, cx: &mut Context<Self>) {
        let intent = TurnCopyIntent::begin(cx);
        let plan = match self.turn_copy_plan(end_key) {
            Ok(plan) => plan,
            Err(error) => {
                self.show_notice(format!("Не удалось скопировать ответ: {error}"), cx);
                return;
            }
        };
        self.turn_copy.generation = self.turn_copy.generation.wrapping_add(1);
        let generation = self.turn_copy.generation;
        self.turn_copy.phase = CopyPhase::Pending(key);
        let session = self.session.key.clone();
        let connection = self.api.as_ref().map(|api| api.connection_id());
        let navigation = self
            .workspace
            .upgrade()
            .map(|workspace| workspace.read(cx).navigation_generation);
        self.turn_copy.task = Some(cx.spawn(async move |this, cx| {
            let worker_intent = intent.clone();
            let result = cx
                .background_executor()
                .spawn(async move { plan.read(&worker_intent) })
                .await;
            let copied = this
                .update(cx, |chat, cx| {
                    if chat.turn_copy.generation != generation {
                        return false;
                    }
                    chat.turn_copy.phase = CopyPhase::Idle;
                    if intent.strong_count() == 0
                        || chat.session.key != session
                        || chat.api.as_ref().map(|api| api.connection_id()) != connection
                        || chat
                            .workspace
                            .upgrade()
                            .map(|workspace| workspace.read(cx).navigation_generation)
                            != navigation
                    {
                        cx.notify();
                        return false;
                    }
                    match result {
                        Ok(text) => {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                            chat.turn_copy.phase = CopyPhase::Copied(key);
                            cx.notify();
                            true
                        }
                        Err(error) => {
                            chat.show_notice(format!("Не удалось скопировать ответ: {error}"), cx);
                            false
                        }
                    }
                })
                .unwrap_or(false);
            if copied {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                this.update(cx, |chat, cx| {
                    if chat.turn_copy.generation == generation {
                        chat.turn_copy.phase = CopyPhase::Idle;
                        cx.notify();
                    }
                })
                .ok();
            }
        }));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{ViewPreferences, stamp, turn_label};
    use proteus_contracts::{app_protocol::AppTurnMetrics, domain::ModelRef};
    use std::sync::Arc;

    #[::core::prelude::v1::test]
    fn whole_answer_copy_intent_is_shared_within_one_app() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            use super::TurnCopyIntent;
            let older = TurnCopyIntent::begin(cx);
            assert_eq!(older.strong_count(), 1);
            let newer = TurnCopyIntent::begin(cx);
            assert_eq!(older.strong_count(), 0);
            assert_eq!(newer.strong_count(), 1);
        });
    }

    fn end(tokens: Option<u64>, ms: Option<u64>) -> stamp::TurnEnd {
        stamp::TurnEnd {
            copyable: true,
            time: None,
            metrics: Some(Arc::new(AppTurnMetrics {
                input_tokens: None,
                cached_input_tokens: None,
                models: vec![ModelRef::new("provider", "alpha")],
                output_tokens: tokens,
                elapsed_ms: ms,
            })),
        }
    }

    #[test]
    fn reported_tokens_obey_custom_order_and_never_fill_missing_cache() {
        let mut end = end(Some(12), None);
        let mut view = ViewPreferences {
            turn_input: true,
            turn_output: true,
            turn_cache: true,
            ..Default::default()
        };
        view.turn_order.rotate_left(3);
        for (input, hit, expected) in [
            (0, Some(0), ""),
            (100, None, ""),
            (100, Some(101), ""),
            (200, Some(189), "Cache hit 94,5 %  ·  "),
            (10000, Some(9999), "Cache hit >99,9 %  ·  "),
        ] {
            let metrics = Arc::make_mut(end.metrics.as_mut().unwrap());
            metrics.input_tokens = Some(input);
            metrics.cached_input_tokens = hit;
            assert_eq!(
                turn_label(&end, view).0,
                format!("{expected}Вход {input}  ·  Выход 12  ·  alpha")
            );
        }
    }
    #[test]
    fn footer_fields_are_independent_and_do_not_expose_disabled_values() {
        let mut end = end(Some(42), Some(2_000));
        let mut view = ViewPreferences::default();
        assert_eq!(turn_label(&end, view), ("21,0 TPS  ·  alpha".into(), true));
        view.turn_tps = false;
        assert_eq!(turn_label(&end, view), ("alpha".into(), false));
        view.turn_model = false;
        end.time = Some(1_700_000_000_000);
        assert_eq!(
            turn_label(&end, view).0,
            stamp::time_text(end.time).unwrap()
        );
        view.turn_time = false;
        assert_eq!(turn_label(&end, view), (String::new(), false));
        view.turn_tps = true;
        view.turn_info_always = true;
        assert_eq!(turn_label(&end, view), ("21,0 TPS".into(), true));
        end.metrics = None;
        assert_eq!(turn_label(&end, view), (String::new(), false));
    }

    #[test]
    fn footer_distinguishes_missing_usage_zero_and_slow_calls() {
        let view = ViewPreferences::default();
        for (tokens, ms) in [(None, None), (None, Some(50)), (Some(1), Some(0))] {
            assert_eq!(turn_label(&end(tokens, ms), view), ("alpha".into(), false));
        }
        assert_eq!(
            turn_label(&end(Some(0), Some(500)), view).0,
            "0,0 TPS  ·  alpha"
        );
        assert_eq!(
            turn_label(&end(Some(1), Some(45_000)), view).0,
            "<0,1 TPS  ·  alpha"
        );
        let mut multiple = end(None, None);
        Arc::make_mut(multiple.metrics.as_mut().unwrap())
            .models
            .push(ModelRef::new("other", "alpha"));
        assert_eq!(
            turn_label(&multiple, view).0,
            "provider/alpha  ·  other/alpha"
        );
    }
}
