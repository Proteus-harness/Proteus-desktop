use super::*;
use ::gpui::{TestAppContext, VisualTestContext};
use std::{cell::Cell, rc::Rc};

#[::core::prelude::v1::test]
fn a_long_running_ticker_still_resolves_quarters_of_a_turn() {
    let period = Duration::from_millis(1_200);
    for days in [0, 7, 30, 120] {
        let start = Duration::from_secs(days * 86_400);
        for quarter in 0..4 {
            let t = start + Duration::from_millis(quarter * 300);
            assert!((phase_at(t, period) - quarter as f32 / 4.).abs() < 1e-6);
        }
    }
    let almost = period - Duration::from_nanos(1);
    assert!((0.0..1.0).contains(&phase_at(almost, period)));
}

/// A real rendered view subscribes once when armed. Timer notifications can
/// redraw it, but do not start another timer until the test arms it again.
struct TickView {
    armed: bool,
}

impl Render for TickView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.armed) {
            next_tick(window, cx);
            // Several animations in one view still require one notification.
            next_tick(window, cx);
        }
        div()
    }
}

struct TickWindow {
    cx: VisualTestContext,
    view: Entity<TickView>,
    id: WindowId,
    notifications: Rc<Cell<usize>>,
    _observer: Subscription,
}

impl TickWindow {
    fn new(app: &mut TestAppContext) -> Self {
        let window = app.add_window(|_, _| TickView { armed: false });
        let view = window.root(app).unwrap();
        let notifications = Rc::new(Cell::new(0));
        let observer = app.update(|cx| {
            cx.observe(&view, {
                let notifications = notifications.clone();
                move |_, _| notifications.set(notifications.get() + 1)
            })
        });
        Self {
            cx: VisualTestContext::from_window(window.into(), app),
            view,
            id: window.window_id(),
            notifications,
            _observer: observer,
        }
    }

    fn queue(&mut self) {
        self.view.update(&mut self.cx, |view, _| view.armed = true);
        self.cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        // Poll the actual window task so its executor timer starts now.
        self.cx.run_until_parked();
    }

    fn is_waiting(&self) -> bool {
        WAITING.with_borrow(|windows| {
            windows.get(&self.id).is_some_and(|batch| {
                assert_eq!(
                    batch.views,
                    [self.view.entity_id()],
                    "deduplicate this view"
                );
                true
            })
        })
    }

    fn close(&mut self) {
        self.cx.update(|window, _| window.remove_window());
        self.cx.run_until_parked();
        assert!(
            !self
                .cx
                .windows()
                .iter()
                .any(|window| window.window_id() == self.id)
        );
    }
}

fn two_windows() -> (TestAppContext, TickWindow, TickWindow) {
    let mut app = TestAppContext::single();
    let mut idle = TickWindow::new(&mut app);
    let mut active = TickWindow::new(&mut app);
    active.cx.update(|window, _| window.activate_window());
    app.run_until_parked();
    assert!(!idle.cx.update(|window, _| window.is_window_active()));
    assert!(active.cx.update(|window, _| window.is_window_active()));
    (app, idle, active)
}

fn advance(app: &TestAppContext, milliseconds: u64) {
    app.executor()
        .advance_clock(Duration::from_millis(milliseconds));
    app.run_until_parked();
}

fn independent_cadences(idle_first: bool) {
    let (app, mut idle, mut active) = two_windows();
    if idle_first {
        idle.queue();
        active.queue();
    } else {
        active.queue();
        idle.queue();
    }
    assert!(idle.is_waiting() && active.is_waiting());

    // Active is 30 Hz (33.3 ms), idle is 8 Hz (125 ms), regardless of which
    // window first requested a tick. Both clocks start at the same test time.
    advance(&app, 34);
    assert_eq!(active.notifications.get(), 1);
    assert_eq!(idle.notifications.get(), 0);
    assert!(!active.is_waiting());
    assert!(idle.is_waiting());

    // Completing one timer frees only its own slot for the next frame.
    active.queue();
    advance(&app, 34);
    assert_eq!(active.notifications.get(), 2);
    assert_eq!(idle.notifications.get(), 0);
    assert!(idle.is_waiting());

    advance(&app, 57);
    assert_eq!(active.notifications.get(), 2);
    assert_eq!(idle.notifications.get(), 1);
    assert!(!active.is_waiting() && !idle.is_waiting());
    app.quit();
}

#[::core::prelude::v1::test]
fn idle_window_does_not_throttle_active_ticker() {
    independent_cadences(true);
}

#[::core::prelude::v1::test]
fn active_window_does_not_drain_idle_ticker() {
    independent_cadences(false);
}

#[::core::prelude::v1::test]
fn closing_active_window_cleans_its_timer_without_losing_idle_tick() {
    let (app, mut idle, mut active) = two_windows();
    active.queue();
    idle.queue();
    active.close();
    assert!(active.is_waiting() && idle.is_waiting());

    advance(&app, 34);
    assert_eq!(active.notifications.get(), 0, "closed window cannot update");
    assert!(!active.is_waiting(), "failed window update still cleans up");
    assert_eq!(idle.notifications.get(), 0);
    assert!(idle.is_waiting());

    advance(&app, 91);
    assert_eq!(idle.notifications.get(), 1);
    assert!(!idle.is_waiting());
    app.quit();
}

#[::core::prelude::v1::test]
fn closing_idle_window_does_not_steal_new_active_subscription() {
    let (app, mut idle, mut active) = two_windows();
    idle.queue();
    active.queue();
    idle.close();

    advance(&app, 100);
    assert_eq!(active.notifications.get(), 1);
    assert_eq!(idle.notifications.get(), 0);
    assert!(idle.is_waiting());
    active.queue(); // A new active deadline at 133.3 ms, after the old idle one.

    advance(&app, 25);
    assert_eq!(idle.notifications.get(), 0);
    assert!(!idle.is_waiting());
    assert_eq!(active.notifications.get(), 1);
    assert!(active.is_waiting());

    advance(&app, 9);
    assert_eq!(active.notifications.get(), 2);
    assert!(!active.is_waiting());
    app.quit();
}

#[::core::prelude::v1::test]
fn activating_a_window_advances_its_tick_without_draining_the_next_batch() {
    let (app, mut idle, _) = two_windows();
    idle.queue();
    advance(&app, 20);

    idle.cx.update(|window, _| window.activate_window());
    app.run_until_parked();
    idle.queue();
    advance(&app, 34);
    assert_eq!(
        idle.notifications.get(),
        1,
        "do not wait for the idle deadline"
    );

    advance(&app, 46);
    idle.queue();
    advance(&app, 25);
    assert_eq!(idle.notifications.get(), 1, "the old idle timer is stale");
    assert!(idle.is_waiting());
    advance(&app, 9);
    assert_eq!(idle.notifications.get(), 2);
    app.quit();
}
