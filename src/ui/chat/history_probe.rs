//! Opt-in timing for a wheel-initiated older page, without transcript data.
use std::cell::Cell;
use std::io::Write;
use std::sync::{
    LazyLock,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Instant;

const MAX_ATTEMPTS: usize = 128;
static ENABLED: LazyLock<bool> =
    LazyLock::new(|| std::env::var("PROTEUS_OLDER_PAGE_TRACE").as_deref() == Ok("1"));
static ATTEMPTS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
pub(super) enum Source {
    Core,
    Codex,
}

impl Source {
    fn label(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Codex => "codex",
        }
    }
}

#[derive(Default)]
pub(super) struct Probe {
    gesture: Cell<Option<Instant>>,
    waiting: Cell<Option<(Reply, usize)>>,
    generation: Cell<u64>,
}

#[derive(Clone, Copy)]
pub(super) struct Attempt {
    id: usize,
    source: Source,
    gesture: Instant,
    generation: u64,
}

#[derive(Clone, Copy)]
pub(super) struct Reply(Attempt);

impl Probe {
    pub(super) fn wheel(&self, older: bool) {
        if *ENABLED {
            if older {
                self.begin_gesture(Instant::now);
            } else {
                self.reset();
            }
        }
    }

    fn begin_gesture(&self, now: impl FnOnce() -> Instant) {
        // Keep the first upward tick of this run until dispatch. Using the
        // last one hides the wait while further ticks cannot fetch a page.
        if self.gesture.get().is_none() {
            self.gesture.set(Some(now()));
        }
    }

    pub(super) fn reset(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        self.gesture.set(None);
        self.clear_rows();
    }

    pub(super) fn clear_rows(&self) {
        self.waiting.set(None);
    }

    fn claim_gesture(&self, source: Source) -> Option<Attempt> {
        let gesture = self.gesture.take()?;
        let id = ATTEMPTS
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < MAX_ATTEMPTS).then_some(n + 1)
            })
            .ok()?;
        Some(Attempt {
            id,
            source,
            gesture,
            generation: self.generation.get(),
        })
    }

    pub(super) fn begin(&self, source: Source) -> Option<Attempt> {
        let attempt = self.claim_gesture(source)?;
        attempt.record("dispatch", Instant::now());
        Some(attempt)
    }

    /// A valid startup reply was applied as a user-requested older page.
    /// The worker may have started before the wheel, so emit no dispatch.
    pub(super) fn adopted_startup_rows(&self, inserted: usize) {
        if inserted != 0
            && let Some(attempt) = self.claim_gesture(Source::Core)
        {
            self.arm_rows(Reply(attempt), inserted, "startup_applied");
        }
    }

    pub(super) fn await_rows(&self, reply: Option<Reply>, inserted: usize) {
        if inserted != 0
            && let Some(reply) = reply
            && reply.0.generation == self.generation.get()
        {
            self.arm_rows(reply, inserted, "applied");
        }
    }

    fn arm_rows(&self, reply: Reply, inserted: usize, stage: &str) {
        reply.0.record(stage, Instant::now());
        self.waiting.set(Some((reply, inserted)));
    }

    /// Called after native prepaint; geometry in the viewport, not a compositor present.
    pub(super) fn after_layout(&self, intersects: impl FnOnce(usize) -> bool) {
        if let Some((reply, inserted)) = self.waiting.get()
            && intersects(inserted)
        {
            self.clear_rows();
            reply.0.record("viewport", Instant::now());
        }
    }
}

impl Attempt {
    fn record(self, stage: &str, at: Instant) {
        let _ = writeln!(
            std::io::stderr().lock(),
            "PROTEUS_OLDER_PAGE {}",
            serde_json::json!({
                "attempt": self.id,
                "source": self.source.label(),
                "stage": stage,
                "since_wheel_ms": at.saturating_duration_since(self.gesture).as_secs_f64() * 1000.,
            })
        );
    }
}

/// Time the worker itself, excluding the UI's wait to receive the result.
pub(super) fn run<T>(
    attempt: Option<Attempt>,
    operation: impl FnOnce() -> T,
) -> (T, Option<Reply>) {
    if let Some(attempt) = attempt {
        attempt.record("worker", Instant::now());
        let result = operation();
        attempt.record("reply", Instant::now());
        (result, Some(Reply(attempt)))
    } else {
        (operation(), None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_page_waits_for_intersection_and_records_at_most_once() {
        let probe = Probe::default();
        probe.after_layout(|_| panic!("no page is pending"));
        probe.gesture.set(Some(Instant::now()));
        let attempt = probe.begin(Source::Core);
        assert!(
            probe.begin(Source::Core).is_none(),
            "consume a gesture once"
        );
        let (response, reply) = run(attempt, || 37);
        assert_eq!(response, 37);
        probe.await_rows(reply, 37);
        probe.after_layout(|inserted| {
            assert_eq!(inserted, 37);
            false
        });
        assert!(probe.waiting.get().is_some());
        probe.after_layout(|_| true);
        probe.after_layout(|_| panic!("complete page must not report twice"));
    }

    #[test]
    fn repeated_upward_ticks_preserve_the_first_origin_until_dispatch() {
        use std::time::Duration;

        let probe = Probe::default();
        let first = Instant::now();
        probe.begin_gesture(|| first);
        probe.begin_gesture(|| first + Duration::from_secs(4));
        assert_eq!(probe.begin(Source::Core).unwrap().gesture, first);

        let next = first + Duration::from_secs(5);
        probe.begin_gesture(|| next);
        assert_eq!(probe.begin(Source::Core).unwrap().gesture, next);
    }

    #[test]
    fn accepted_startup_rows_claim_the_gesture_without_an_ordinary_dispatch() {
        let probe = Probe::default();
        probe.adopted_startup_rows(50);
        assert!(probe.waiting.get().is_none(), "no wheel input");

        let first = Instant::now();
        probe.begin_gesture(|| first);
        probe.adopted_startup_rows(0);
        assert_eq!(probe.gesture.get(), Some(first));
        probe.adopted_startup_rows(50);
        let (Reply(attempt), count) = probe.waiting.get().unwrap();
        assert_eq!(count, 50);
        assert_eq!(attempt.gesture, first);
        assert!(probe.begin(Source::Core).is_none());

        probe.after_layout(|_| false);
        assert!(probe.waiting.get().is_some());
        probe.reset();
        probe.after_layout(|_| panic!("a reset must not credit old rows"));
        probe.adopted_startup_rows(50);
        assert!(probe.waiting.get().is_none());
    }

    #[test]
    fn hidden_or_retargeted_view_does_not_credit_an_in_flight_page() {
        let probe = Probe::default();
        probe.gesture.set(Some(Instant::now()));
        let attempt = probe.begin(Source::Codex);
        probe.reset();
        let (_, reply) = run(attempt, || ());
        probe.await_rows(reply, 100);
        probe.after_layout(|_| panic!("a late reply cannot arm viewport tracking"));
    }
}
