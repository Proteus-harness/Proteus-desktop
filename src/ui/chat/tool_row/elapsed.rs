use std::time::{Duration, Instant};

use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::transcript::Entry;
use crate::ui::fade::faded;

const SHOW_AFTER: Duration = Duration::from_secs(3);

#[derive(IntoElement)]
pub(in crate::ui::chat) struct CommandElapsed {
    key: u64,
    timestamp: Option<i64>,
}

impl CommandElapsed {
    pub(in crate::ui::chat) fn for_entry(entry: &Entry, connected: bool) -> Option<Self> {
        let tool = entry.tool.as_deref()?;
        let status = tool.status.as_str();
        if !connected
            || !super::is_running(status)
            || !matches!(tool.name.as_str(), "exec_command" | "shell" | "write_stdin")
        {
            return None;
        }
        // Approval can take arbitrarily long. With no start date for the
        // approved execution, begin at the first observation of that state.
        let timestamp = entry.time.filter(|_| status == "running");
        Some(Self {
            key: entry.key,
            timestamp,
        })
    }
}

impl RenderOnce for CommandElapsed {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = ElementId::NamedInteger("command-elapsed".into(), self.key);
        let view = window.use_keyed_state(id, cx, |_, _| ElapsedView::new(self.timestamp));
        if view.read(cx).timestamp != self.timestamp {
            view.update(cx, |view, cx| {
                *view = ElapsedView::new(self.timestamp);
                cx.notify();
            });
        }
        div().min_w_0().child(view)
    }
}

pub(in crate::ui::chat) struct ElapsedView {
    run: bool,
    timestamp: Option<i64>,
    observed: Instant,
    initial_age: Duration,
    refresh: Option<Task<()>>,
}

impl ElapsedView {
    pub(in crate::ui::chat) fn run(started: Instant) -> Self {
        Self {
            run: true,
            observed: started,
            ..Self::new(None)
        }
    }
    fn new(timestamp: Option<i64>) -> Self {
        Self {
            run: false,
            timestamp,
            observed: Instant::now(),
            initial_age: known_age(timestamp, chrono::Utc::now().timestamp_millis()),
            refresh: None,
        }
    }

    fn age(&self) -> Duration {
        self.initial_age + self.observed.elapsed()
    }

    fn schedule(&mut self, rendered: Duration, window: &Window, cx: &mut Context<Self>) {
        if self.refresh.is_some() {
            return;
        }
        let next = if self.run {
            Duration::from_secs(rendered.as_secs() + 1)
        } else {
            next_update(rendered)
        };
        let delay = next.saturating_sub(self.age());
        self.refresh = Some(cx.spawn_in(window, async move |view, cx| {
            cx.background_executor().timer(delay).await;
            view.update(cx, |view, cx| {
                view.refresh = None;
                cx.notify();
            })
            .ok();
        }));
    }
}

impl Render for ElapsedView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let age = self.age();
        let view = cx.weak_entity();
        let show = self.run || age >= SHOW_AFTER;
        div()
            .relative()
            .min_w_0()
            .when(show, |label| {
                label
                    .when(!self.run, |label| label.pl_2())
                    .text_sm()
                    .text_color(cx.theme().chat_secondary_foreground)
                    .child(faded(if self.run {
                        format!("{} с", age.as_secs())
                    } else {
                        format!("Команда выполняется {} с", age.as_secs())
                    }))
            })
            .on_prepaint(move |bounds, window, cx| {
                // List measurement and clipped disclosure members do not
                // schedule work. Leaving the viewport can drain one tick.
                let mask = window.content_mask().bounds;
                // The unlabelled clock has no area. Its layout anchor must
                // still be able to start the first tick.
                let visible = if !show {
                    mask.contains(&bounds.origin)
                } else {
                    mask.intersects(&bounds)
                };
                if window.is_visible() && visible {
                    view.update(cx, |view, cx| view.schedule(age, window, cx))
                        .ok();
                }
            })
    }
}

fn known_age(timestamp: Option<i64>, now_ms: i64) -> Duration {
    timestamp
        .filter(|&at| at > 0)
        .map(|at| Duration::from_millis(now_ms.saturating_sub(at).max(0) as u64))
        .unwrap_or_default()
}

fn next_update(age: Duration) -> Duration {
    Duration::from_secs(age.as_secs() + 1).max(SHOW_AFTER)
}

#[cfg(test)]
mod tests {
    use super::{SHOW_AFTER, known_age, next_update};
    use std::time::Duration;

    #[test]
    fn command_age_uses_known_time_and_waits_for_first_visible_second() {
        assert_eq!(known_age(Some(1_000), 10_250), Duration::from_millis(9_250));
        assert_eq!(known_age(Some(11_000), 10_250), Duration::ZERO);
        assert_eq!(known_age(None, 10_250), Duration::ZERO);
        assert_eq!(next_update(Duration::from_secs(1)), SHOW_AFTER);
        assert_eq!(
            next_update(Duration::from_millis(9_250)),
            Duration::from_secs(10)
        );
    }
}
