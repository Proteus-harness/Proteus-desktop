//! Compact controls and per-turn metadata below chat messages.
use super::{Chat, stamp};
use crate::preferences::ViewPreferences;
use crate::transcript::Entry;
use crate::ui::kit::{self, ButtonLabel as _, Hint as _};
use crate::ui::{fade, prefs};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::time::Duration;

pub(super) const GROUP: &str = "turn-footer-owner";

fn footer_row(always: bool, cx: &App) -> Div {
    h_flex()
        .font_family(cx.theme().font_family.clone())
        .h_5()
        .gap_1()
        .items_center()
        .when(!always, |row| {
            row.invisible().group_hover(GROUP, |style| style.visible())
        })
        .text_color(cx.theme().chat_secondary_foreground)
}

pub(super) fn user_footer(entry: &Entry, copyable: bool, cx: &App) -> Option<AnyElement> {
    let time = stamp::time_text(entry.time, true);
    (copyable || time.is_some()).then(|| {
        footer_row(false, cx)
            .self_end()
            .when(copyable, |row| {
                row.child(
                    kit::Clipboard::new(ElementId::NamedInteger(
                        "copy-user-message".into(),
                        entry.key,
                    ))
                    .value(SharedString::from(entry.text.clone()))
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
    let mut text = String::new();
    let mut rate_shown = false;
    let mut add = |part: &str| {
        if !part.is_empty() {
            if !text.is_empty() {
                text.push_str("  ·  ");
            }
            text.push_str(part);
        }
    };
    for field in view.turn_order {
        if field == TurnField::Time
            && view.turn_time
            && let Some(time) = stamp::time_text(end.time, false)
        {
            add(&time);
        }
        let Some(metrics) = end.metrics.as_deref() else {
            continue;
        };
        match field {
            TurnField::Model if view.turn_model => {
                for model in &metrics.models {
                    let name = model.model.trim();
                    if !name.is_empty() && metrics.models.len() > 1 && !model.provider.is_empty() {
                        add(&format!("{}/{name}", model.provider));
                    } else {
                        add(name);
                    }
                }
            }
            TurnField::Tps if view.turn_tps => {
                if let Some(rate) = end.tps() {
                    if rate > 0. && rate < 0.05 {
                        add("<0,1 TPS");
                    } else {
                        add(&format!("{rate:.1} TPS").replace('.', ","));
                    }
                    rate_shown = true;
                }
            }
            TurnField::Input if view.turn_input => {
                if let Some(n) = metrics.input_tokens {
                    add(&format!("Вход {n}"));
                }
            }
            TurnField::Output if view.turn_output => {
                if let Some(n) = metrics.output_tokens {
                    add(&format!("Выход {n}"));
                }
            }
            TurnField::Cache if view.turn_cache => {
                if let (Some(hit), Some(input)) =
                    (metrics.cached_input_tokens, metrics.input_tokens)
                    && input > 0
                    && hit <= input
                {
                    let tenths =
                        (u128::from(hit) * 1000 + u128::from(input) / 2) / u128::from(input);
                    match tenths {
                        0 if hit != 0 => add("Cache hit <0,1 %"),
                        1000 if hit < input => add("Cache hit >99,9 %"),
                        n if n % 10 == 0 => add(&format!("Cache hit {} %", n / 10)),
                        n => add(&format!("Cache hit {},{} %", n / 10, n % 10)),
                    }
                }
            }
            _ => {}
        }
    }
    (text, rate_shown)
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
        let (label, rate) = turn_label(&end, view);
        footer_row(view.turn_info_always, cx)
            .self_start()
            .w_full()
            .min_w_0()
            .when(end.copyable, |row| {
                let copy = kit::button(ElementId::NamedInteger("copy-turn".into(), key))
                    .quiet(cx)
                    .xsmall()
                    .icon(if copied { IconName::Check } else { IconName::Copy })
                    .disabled(self.turn_copy.phase == CopyPhase::Pending(key))
                    .hint(if copied { "Скопировано" } else { "Копировать ответ" }, cx)
                    .on_click(cx.listener(move |chat, _, _, cx| {
                        chat.copy_turn(key, end_key, cx);
                    }));
                let slot = div().flex_none().when(view.turn_info_always, |button| {
                    button.invisible().group_hover(GROUP, |style| style.visible())
                });
                row.child(slot.child(copy))
            })
            .when(!label.is_empty(), |row| {
                let caption = fade::caption(ElementId::NamedInteger("turn-info".into(), key), label)
                    .description(rate.then_some(
                        "Среднее число выходных токенов в секунду за ход. Учитывается время запросов к модели без пауз между ними.",
                    ));
                row.child(div().min_w_0().px_1().text_xs().child(caption))
            })
            .into_any_element()
    }

    fn copy_turn(&mut self, key: u64, end_key: u64, cx: &mut Context<Self>) {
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
            let result = cx
                .background_executor()
                .spawn(async move { plan.read() })
                .await;
            let copied = this
                .update(cx, |chat, cx| {
                    if chat.turn_copy.generation != generation {
                        return false;
                    }
                    chat.turn_copy.phase = CopyPhase::Idle;
                    if chat.session.key != session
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
            stamp::time_text(end.time, false).unwrap()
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
