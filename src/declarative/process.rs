//! A running extension process: bounded, ordered JSONL over stdio.
//!
//! App-wide budgets cover queued messages and their current delivery/write.
//! Wire bytes are logical limits: parsing, widget allocations and fixed pipe
//! buffers are additional memory, not a promise of an exact process RSS cap.

mod budget;
mod io;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::io::{BufReader, Write};
use std::os::{fd::RawFd, unix::process::CommandExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use anyhow::{Context as _, Result};
pub use budget::Busy;
use budget::{Budget, Permit};

use super::generation::PinnedPackage;
use super::manifest::{self, Installed};
use super::protocol::{self, Incoming, Outgoing};

const LOG_LINES: usize = 20;
const QUEUE_COUNT: usize = 128;
const INCOMING_BYTES: usize = 64 * 1024 * 1024;
const OUTGOING_BYTES: usize = 32 * 1024 * 1024;
const PER_PROCESS_COUNT: usize = 40;
const PER_PROCESS_BYTES: usize = io::MAX_FRAME + 1 + 1024 * 1024;
const CONTROL_HEADROOM_COUNT: usize = 8;
const CONTROL_HEADROOM_BYTES: usize = 256 * 1024;
/// How long a stopped extension may take to exit before it is killed.
const STOP_TIMEOUT: Duration = Duration::from_secs(1);

/// What the reader threads report.
#[derive(Debug)]
pub enum Signal {
    Message(Incoming),
    Invalid(String),
    /// A normal exit or a terminal transport failure; restarting is explicit.
    Exited(String),
}

/// The permit belongs to the delivery, not just to the channel slot. This is
/// deliberately not Clone: two consumers must not steal each other's actions.
pub struct Delivery {
    // The bounded channel allocates every slot up front, even for idle
    // extensions. Only allocate the potentially large message when queued.
    signal: Box<Signal>,
    _reservation: Option<Permit>,
}

impl Delivery {
    pub fn with_signal<R>(self, handler: impl FnOnce(Signal) -> R) -> R {
        let Self {
            signal,
            _reservation,
        } = self;
        let result = handler(*signal);
        drop(_reservation);
        result
    }
}

pub struct Signals {
    incoming: async_channel::Receiver<Delivery>,
    state: Arc<State>,
}

impl Signals {
    /// Failure also closes `incoming`, so it wakes a pending receive. Check it
    /// on both sides of receiving to prioritize it over a full data queue.
    pub async fn recv(&self) -> Result<Delivery, async_channel::RecvError> {
        if let Some(error) = self.state.lifecycle.take_failure() {
            return Ok(terminal(error));
        }
        let delivery = self.incoming.recv().await;
        self.prioritize_failure(delivery)
    }

    fn prioritize_failure(
        &self,
        delivery: Result<Delivery, async_channel::RecvError>,
    ) -> Result<Delivery, async_channel::RecvError> {
        match self.state.lifecycle.take_failure() {
            Some(error) => Ok(terminal(error)),
            None => delivery,
        }
    }

    #[cfg(test)]
    fn recv_blocking(&self) -> Result<Delivery, async_channel::RecvError> {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(error) = self.state.lifecycle.take_failure() {
                return Ok(terminal(error));
            }
            match self.incoming.try_recv() {
                Ok(delivery) => return self.prioritize_failure(Ok(delivery)),
                Err(async_channel::TryRecvError::Closed) => {
                    return self.prioritize_failure(Err(async_channel::RecvError));
                }
                Err(async_channel::TryRecvError::Empty) => {}
            }
            assert!(
                std::time::Instant::now() < deadline,
                "extension fixture timed out"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        self.state.stop(None);
    }
}

fn terminal(message: String) -> Delivery {
    Delivery {
        signal: Box::new(Signal::Exited(message)),
        _reservation: None,
    }
}

enum Payload {
    Encoded(Vec<u8>),
    Render {
        message: Box<Outgoing<'static>>,
        empty_source_bytes: usize,
    },
}

struct Frame {
    payload: Payload,
    shared: Permit,
    local: Permit,
}

struct RunningChild {
    process: Child,
    package: Option<PinnedPackage>,
}

/// A transport can publish one terminal state. Until then even the hot
/// reserve/read paths inspect it without taking a lock.
#[derive(Default)]
struct Lifecycle(OnceLock<Termination>);

enum Termination {
    Stopped,
    Poisoned(Mutex<Option<String>>),
}

impl Lifecycle {
    fn is_closed(&self) -> bool {
        self.0.get().is_some()
    }

    fn terminate(&self, failure: Option<String>) -> bool {
        let termination = match failure {
            Some(error) => Termination::Poisoned(Mutex::new(Some(error))),
            None => Termination::Stopped,
        };
        self.0.set(termination).is_ok()
    }

    fn take_failure(&self) -> Option<String> {
        match self.0.get()? {
            Termination::Stopped => None,
            Termination::Poisoned(reason) => reason.lock().unwrap().take(),
        }
    }
}

struct State {
    child: Mutex<Option<RunningChild>>,
    lifecycle: Lifecycle,
    incoming: Arc<Budget>,
    outgoing: Arc<Budget>,
    local_outgoing: Arc<Budget>,
    messages: async_channel::Sender<Delivery>,
    // Receivers are used only to release queued allocations at terminal stop.
    queued_messages: async_channel::Receiver<Delivery>,
    writer: async_channel::Sender<Frame>,
    queued_writes: async_channel::Receiver<Frame>,
}

impl State {
    fn stop(&self, failure: Option<String>) {
        if !self.lifecycle.terminate(failure) {
            return;
        }
        // Publish the terminal state before closing either queue or waking
        // shared-budget waiters: the first failure is already observable.
        self.messages.close();
        self.writer.close();
        self.incoming.wake_stopped();
        while self.queued_messages.try_recv().is_ok() {}
        while self.queued_writes.try_recv().is_ok() {}
        let Some(RunningChild {
            mut process,
            package,
        }) = self.child.lock().unwrap().take()
        else {
            return;
        };
        let group = process.id() as libc::pid_t;
        // SAFETY: spawn creates a separate process group for this child.
        unsafe { libc::killpg(group, libc::SIGTERM) };
        thread::spawn(move || {
            // Keep the group leader unreaped until the final signal. Reaping
            // it first could allow the numeric process-group id to be reused.
            thread::sleep(STOP_TIMEOUT);
            unsafe { libc::killpg(group, libc::SIGKILL) };
            let _ = process.wait();
            drop(package);
        });
    }
}

pub struct Process {
    state: Arc<State>,
}

fn shared_budgets() -> (Arc<Budget>, Arc<Budget>) {
    static BUDGETS: OnceLock<(Arc<Budget>, Arc<Budget>)> = OnceLock::new();
    let budgets = BUDGETS.get_or_init(|| {
        (
            Budget::new(QUEUE_COUNT, INCOMING_BYTES),
            Budget::new(QUEUE_COUNT, OUTGOING_BYTES),
        )
    });
    (budgets.0.clone(), budgets.1.clone())
}

impl Process {
    pub fn spawn(extension: &Installed) -> Result<(Self, Signals)> {
        Self::spawn_with_budgets(extension, shared_budgets())
    }

    fn spawn_with_budgets(
        extension: &Installed,
        budgets: (Arc<Budget>, Arc<Budget>),
    ) -> Result<(Self, Signals)> {
        Self::spawn_for_root(extension, budgets, manifest::root().as_deref())
    }

    fn spawn_for_root(
        extension: &Installed,
        budgets: (Arc<Budget>, Arc<Budget>),
        root: Option<&Path>,
    ) -> Result<(Self, Signals)> {
        let (program, args) = extension
            .manifest
            .command
            .split_first()
            .context("command is empty")?;
        let package = root
            .filter(|root| extension.dir.parent() == Some(root))
            .map(|root| PinnedPackage::open(root, extension))
            .transpose()?;
        let directory = package
            .as_ref()
            .map_or(&extension.dir, |package| &package.dir);
        let program_path = if program.contains('/') && !Path::new(program).is_absolute() {
            let base = if inside_package(Path::new(program)) {
                directory
            } else {
                &extension.dir
            };
            base.join(program)
        } else {
            package_path(program, &extension.dir, directory)
        };
        let mut command = Command::new(program_path);
        command
            .args(
                args.iter()
                    .map(|arg| package_path(arg, &extension.dir, directory)),
            )
            .current_dir(directory)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let lease = package.as_ref().map(PinnedPackage::lease_fd);
        // SAFETY: prctl, getpid/getppid and fcntl are safe after fork. The
        // spawning thread holds the lease fd through Command::spawn.
        unsafe {
            let parent = libc::getpid();
            command.pre_exec(move || prepare_child(parent, lease));
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("cannot start `{program}`"))?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let (messages, incoming) = async_channel::bounded(QUEUE_COUNT);
        let (writer, lines) = async_channel::bounded::<Frame>(QUEUE_COUNT);
        let state = Arc::new(State {
            child: Mutex::new(Some(RunningChild {
                process: child,
                package,
            })),
            lifecycle: Lifecycle::default(),
            incoming: budgets.0,
            outgoing: budgets.1,
            local_outgoing: Budget::new(PER_PROCESS_COUNT, PER_PROCESS_BYTES),
            messages,
            queued_messages: incoming.clone(),
            writer,
            queued_writes: lines.clone(),
        });
        let log = Arc::new(Mutex::new(VecDeque::new()));
        {
            let log = log.clone();
            thread::spawn(move || {
                io::read_log(BufReader::new(stderr), |line| {
                    let mut log = log.lock().unwrap();
                    if log.len() == LOG_LINES {
                        log.pop_front();
                    }
                    log.push_back(line);
                })
            });
        }
        {
            let state = state.clone();
            thread::spawn(move || {
                let mut stdout = BufReader::new(stdout);
                loop {
                    match io::read_frame(&mut stdout, &state.incoming, &state.lifecycle, |bytes| {
                        let line = String::from_utf8_lossy(bytes);
                        if line.trim().is_empty() {
                            return None;
                        }
                        Some(match protocol::parse(line.trim_end_matches('\r')) {
                            Ok(message) => Signal::Message(message),
                            Err(error) => Signal::Invalid(format!("{error:#}")),
                        })
                    }) {
                        Ok(Some((signal, reservation))) => {
                            let Some(signal) = signal else {
                                continue;
                            };
                            if state
                                .messages
                                .send_blocking(Delivery {
                                    signal: Box::new(signal),
                                    _reservation: Some(reservation),
                                })
                                .is_err()
                            {
                                return;
                            }
                        }
                        Ok(None) => {
                            if state.lifecycle.is_closed() {
                                return;
                            }
                            // Keep the normal exit ordered after all preceding messages.
                            thread::sleep(Duration::from_millis(50));
                            let tail: Vec<String> = log.lock().unwrap().iter().cloned().collect();
                            let mut text = "процесс расширения завершился".to_string();
                            if !tail.is_empty() {
                                text.push_str(":\n");
                                text.push_str(&tail.join("\n"));
                            }
                            let _ = state.messages.send_blocking(terminal(text));
                            state.messages.close();
                            return;
                        }
                        Err(error) => {
                            if !state.lifecycle.is_closed() {
                                state.stop(Some(format!("ошибка чтения расширения: {error:#}")));
                            }
                            return;
                        }
                    }
                }
            });
        }
        {
            let state = state.clone();
            thread::spawn(move || {
                while let Ok(mut frame) = lines.recv_blocking() {
                    if state.lifecycle.is_closed() {
                        return;
                    }
                    let written = (|| -> Result<()> {
                        match frame.payload {
                            Payload::Encoded(bytes) => {
                                stdin.write_all(&bytes)?;
                                stdin.flush()?;
                            }
                            Payload::Render {
                                message,
                                empty_source_bytes,
                            } => {
                                let source = match message.as_ref() {
                                    Outgoing::Render {
                                        content: Some(content),
                                        ..
                                    } => Some(content.source.as_ref()),
                                    _ => None,
                                };
                                let size = io::encoded_render_size(empty_source_bytes, source)?;
                                frame.shared.shrink(size);
                                frame.local.shrink(size);
                                io::write_render(&mut stdin, &message, size)?;
                            }
                        }
                        Ok(())
                    })();
                    if let Err(error) = written {
                        state.stop(Some(format!("ошибка записи расширению: {error}")));
                        return;
                    }
                    // The reservation is released only AFTER the complete write/flush.
                }
            });
        }
        Ok((
            Self {
                state: state.clone(),
            },
            Signals { incoming, state },
        ))
    }

    /// Synchronous control frames own their bytes before crossing the queue.
    /// Backpressure is an explicit rejection and does not stop a process.
    pub fn send(&self, message: &Outgoing<'_>) -> Result<()> {
        let result = (|| {
            let size = io::encoded_size(message)?;
            let action = matches!(message, Outgoing::Action { .. });
            let (shared, local) = self.reserve(
                size,
                if action {
                    CONTROL_HEADROOM_COUNT / 2
                } else {
                    0
                },
            )?;
            let bytes = io::encode(message, size)?;
            self.enqueue(Frame {
                payload: Payload::Encoded(bytes),
                shared,
                local,
            })
        })();
        self.check_send(result)
    }

    /// Only metadata is measured in the caller. Escaping and allocation of
    /// the potentially large source both happen in the writer.
    pub fn send_render(&self, mut message: Outgoing<'static>) -> Result<()> {
        let result = (|| {
            let Outgoing::Render { content, .. } = &mut message else {
                anyhow::bail!("expected a render request");
            };
            let source = content
                .as_mut()
                .map(|content| std::mem::replace(&mut content.source, "".into()));
            let empty_source_bytes = io::encoded_size(&message)?;
            let raw = source.as_ref().map_or(0, |source| source.len());
            if let Outgoing::Render {
                content: Some(content),
                ..
            } = &mut message
            {
                content.source = source.expect("render contains source");
            }
            anyhow::ensure!(
                raw <= io::MAX_FRAME,
                "исходник расширения превышает лимит 16 МиБ"
            );
            // Each source byte can expand to at most one six-byte JSON escape.
            let reserved = empty_source_bytes
                .saturating_add(raw.saturating_mul(6))
                .min(io::MAX_FRAME + 1);
            let (shared, local) = self.reserve(reserved, CONTROL_HEADROOM_COUNT)?;
            self.enqueue(Frame {
                payload: Payload::Render {
                    message: Box::new(message),
                    empty_source_bytes,
                },
                shared,
                local,
            })
        })();
        self.check_send(result)
    }

    fn reserve(&self, bytes: usize, count: usize) -> Result<(Permit, Permit)> {
        let space = CONTROL_HEADROOM_BYTES * count / CONTROL_HEADROOM_COUNT;
        let local = self.state.local_outgoing.try_reserve_with_headroom(
            bytes,
            &self.state.lifecycle,
            count,
            space,
        )?;
        let shared = self.state.outgoing.try_reserve_with_headroom(
            bytes,
            &self.state.lifecycle,
            count,
            space,
        )?;
        Ok((shared, local))
    }

    fn enqueue(&self, frame: Frame) -> Result<()> {
        self.state.writer.try_send(frame).map_err(|error| {
            if error.is_full() {
                Busy.into()
            } else {
                anyhow::anyhow!("транспорт расширения закрыт")
            }
        })
    }

    fn check_send(&self, result: Result<()>) -> Result<()> {
        if let Err(error) = &result
            && !error.is::<Busy>()
        {
            self.state.stop(Some(format!(
                "не удалось отправить сообщение расширению: {error:#}"
            )));
        }
        result
    }
}

/// Existing manifests may use an absolute path inside the logical package.
fn package_path(arg: &str, logical: &Path, physical: &Path) -> PathBuf {
    let path = Path::new(arg);
    if path.is_absolute()
        && let Ok(relative) = path.strip_prefix(logical)
        && inside_package(relative)
    {
        physical.join(relative)
    } else {
        path.to_owned()
    }
}

fn inside_package(path: &Path) -> bool {
    let mut depth = 0;
    for component in path.components() {
        match component {
            Component::Normal(_) => depth += 1,
            Component::ParentDir if depth > 0 => depth -= 1,
            Component::CurDir => {}
            _ => return false,
        }
    }
    true
}

fn prepare_child(parent: libc::pid_t, lease: Option<RawFd>) -> std::io::Result<()> {
    // SAFETY: the spawning thread keeps the lease descriptor alive; this
    // changes its close-on-exec bit only in the forked child.
    unsafe {
        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0
            || lease.is_some_and(|fd| libc::fcntl(fd, libc::F_SETFD, 0) != 0)
        {
            return Err(std::io::Error::last_os_error());
        }
        // The client may have exited between fork and PR_SET_PDEATHSIG.
        if libc::getppid() != parent {
            return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
        }
    }
    Ok(())
}

impl Drop for Process {
    fn drop(&mut self) {
        self.state.stop(None);
    }
}
