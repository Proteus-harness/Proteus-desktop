use std::time::{Duration, Instant};

use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::transcript::Entry;
use crate::ui::fade::faded;

use crate::primitives::feedback::Clock;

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
    clock: Clock,
    timestamp: Option<i64>,
    observed: Instant,
    initial_age: Duration,
    refresh: Option<Task<()>>,
}

impl ElapsedView {
    pub(in crate::ui::chat) fn run(started: Instant) -> Self {
        Self {
            clock: Clock::Run,
            observed: started,
            ..Self::new(None)
        }
    }
    pub(in crate::ui::chat) fn waiting(started: Instant) -> Self {
        Self {
            observed: started,
            ..Self::new(None)
        }
    }

    fn new(timestamp: Option<i64>) -> Self {
        Self {
            clock: Clock::Delayed,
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
        let next = self.clock.next_update(rendered);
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
        let text = self.clock.label(age);
        let show = text.is_some();
        crate::ui::surfaces::feedback::timer(cx.theme().chat_secondary_foreground)
            .relative()
            .min_w_0()
            .when_some(text, |label, text| {
                label
                    .when(self.clock == Clock::Delayed, |label| label.pl_2())
                    .child(faded(text))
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

#[cfg(test)]
mod tests {
    use super::{Clock, known_age};
    use crate::primitives::feedback::SHOW_AFTER;
    use std::time::Duration;

    #[test]
    fn command_age_uses_known_time_and_waits_for_first_visible_second() {
        assert_eq!(known_age(Some(1_000), 10_250), Duration::from_millis(9_250));
        assert_eq!(known_age(Some(11_000), 10_250), Duration::ZERO);
        assert_eq!(known_age(None, 10_250), Duration::ZERO);
        assert_eq!(
            Clock::Delayed.next_update(Duration::from_secs(1)),
            SHOW_AFTER
        );
        assert_eq!(
            Clock::Delayed.next_update(Duration::from_millis(9_250)),
            Duration::from_secs(10)
        );
    }
}
