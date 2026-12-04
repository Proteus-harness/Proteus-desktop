//! Optional in-process Wayland pacing trace. No display content, no I/O during
//! event dispatch, and no inference of presentation from a frame callback.
use std::{
    cell::RefCell,
    fs::File,
    io::{BufWriter, Write},
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

const LIMIT: usize = 8192;
static ENABLED: AtomicBool = AtomicBool::new(false);
thread_local! { static CAPTURE: RefCell<Option<Capture>> = const { RefCell::new(None) }; }

#[derive(Clone, Copy, Default)]
pub(super) struct Scope {
    pub(super) window: u64,
    pub(super) surface: u32,
    pub(super) callback: u32,
    pub(super) pending: u32,
}

impl Scope {
    pub(super) fn from_surface(surface: u32) -> Self {
        Self {
            surface,
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Event {
    CallbackRequested,
    CallbackDoneAccepted,
    CallbackDoneIgnored,
    CallbackDoneOrphan,
    EmptyRetryCommit,
    LocalPingAccepted,
    InputRetryArmSuppressed,
    InputRetryRegistered,
    InputRetryRegisterFailed,
    InputRetryAccepted,
    InputRetryIgnored,
    InputRetryOrphan,
    FrameRetryRegistered,
    FrameRetryRegisterFailed,
    FrameRetryAccepted,
    FrameRetryIgnored,
    FrameRetryOrphan,
    RendererSucceeded,
    ScrollSurfaceSubmitted,
    ScrollSurfaceFullFrame,
    RendererRejected,
    RendererRecovery,
    RendererUnavailable,
}

struct Record {
    monotonic_ns: u64,
    event: Event,
    scope: Scope,
    detail: u64,
}

#[derive(Default)]
struct Capture {
    records: Vec<Record>,
    dropped: u64,
    clock_misses: u64,
}

#[must_use]
pub(in crate::linux) struct Guard(Option<PathBuf>);

impl Guard {
    pub(in crate::linux) fn start() -> Self {
        let path = std::env::var_os("GPUI_WAYLAND_PACING_CAPTURE")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from);
        if path.is_some() {
            CAPTURE.with_borrow_mut(|slot| {
                *slot = Some(Capture {
                    records: Vec::with_capacity(LIMIT),
                    ..Capture::default()
                });
            });
            ENABLED.store(true, Ordering::Relaxed);
        }
        Self(path)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let Some(path) = self.0.take() else { return };
        ENABLED.store(false, Ordering::Relaxed);
        let Some(capture) = CAPTURE.with_borrow_mut(Option::take) else {
            return;
        };
        // Explicit opt-in path, never replace another file. This runs after
        // the Linux event loop stops, not inside a callback or renderer.
        let result = File::create_new(path).and_then(|file| {
            let mut output = BufWriter::new(file);
            writeln!(
                output,
                "# gpui_wayland_pacing_v1 clock=CLOCK_MONOTONIC dropped={} clock_misses={}",
                capture.dropped, capture.clock_misses,
            )?;
            writeln!(
                output,
                "monotonic_ns,event,window,surface,callback,pending,detail"
            )?;
            for row in capture.records {
                let Scope {
                    window,
                    surface,
                    callback,
                    pending,
                } = row.scope;
                writeln!(
                    output,
                    "{},{:?},{window},{surface},{callback},{pending},{}",
                    row.monotonic_ns, row.event, row.detail,
                )?;
            }
            output.flush()
        });
        if let Err(error) = result {
            eprintln!("GPUI_WAYLAND_PACING_CAPTURE save failed: {error}");
        }
    }
}

pub(super) fn mark_renderer_start() -> Option<Instant> {
    ENABLED.load(Ordering::Relaxed).then(Instant::now)
}

fn monotonic_ns() -> Option<u64> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: this is a writable local timespec for the duration of the call.
    let result = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    if result != 0 || !(0..1_000_000_000).contains(&ts.tv_nsec) {
        return None;
    }
    u64::try_from(ts.tv_sec)
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(ts.tv_nsec as u64)
}

pub(super) fn record(event: Event, fields: impl FnOnce() -> (Scope, u64)) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    CAPTURE.with_borrow_mut(|slot| {
        let Some(capture) = slot.as_mut() else { return };
        if capture.records.len() == LIMIT {
            capture.dropped = capture.dropped.saturating_add(1);
            return;
        }
        let Some(monotonic_ns) = monotonic_ns() else {
            capture.clock_misses = capture.clock_misses.saturating_add(1);
            return;
        };
        let (scope, detail) = fields();
        capture.records.push(Record {
            monotonic_ns,
            event,
            scope,
            detail,
        });
    });
}
