//! Existing Alacritty implementation, retained for engine A/B.

use super::alacritty_screen as screen;
use super::{Base, Grid, Screen, Signal, Spawned, paste_bytes};
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::tty;
use anyhow::{Context as _, Result};

#[derive(Clone)]
struct Listener {
    signals: async_channel::Sender<Signal>,
    redraw: async_channel::Sender<()>,
    pty: Arc<OnceLock<EventLoopSender>>,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let signal = match event {
            // Coalesced: one pending redraw is enough however much arrives.
            Event::Wakeup => {
                let _ = self.redraw.try_send(());
                return;
            }
            Event::PtyWrite(text) => {
                if let Some(pty) = self.pty.get() {
                    let _ = pty.send(Msg::Input(Cow::Owned(text.into_bytes())));
                }
                return;
            }
            Event::Title(title) => Signal::Title(Some(title)),
            Event::ResetTitle => Signal::Title(None),
            Event::Bell => Signal::Bell,
            // The exit status arrives before the final PTY drain. Notify
            // the view only once the terminal, not just the child, is done.
            Event::Exit => Signal::Exited,
            _ => return,
        };
        let _ = self.signals.try_send(signal);
    }
}

impl Grid {
    fn window(self) -> WindowSize {
        WindowSize {
            num_lines: self.rows.min(u16::MAX as usize) as u16,
            num_cols: self.columns.min(u16::MAX as usize) as u16,
            cell_width: 1,
            cell_height: 1,
        }
    }
}

impl Dimensions for Grid {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

pub struct Terminal {
    term: Arc<FairMutex<Term<Listener>>>,
    pty: EventLoopSender,
    grid: Grid,
    frames: std::sync::Mutex<screen::Frames>,
}

impl Terminal {
    /// Starts the user's login shell (`$SHELL`) in `cwd`.
    pub fn spawn(cwd: &Path, grid: Grid) -> Result<Spawned> {
        let (signal_tx, signals) = async_channel::unbounded();
        let (redraw_tx, redraw) = async_channel::bounded(1);
        let shared = Arc::new(OnceLock::new());
        let listener = Listener {
            signals: signal_tx,
            redraw: redraw_tx,
            pty: shared.clone(),
        };
        let config = Config {
            scrolling_history: 10_000,
            ..Config::default()
        };
        let term = Arc::new(FairMutex::new(Term::new(config, &grid, listener.clone())));
        let options = tty::Options {
            shell: None,
            working_directory: Some(cwd.to_path_buf()),
            drain_on_exit: true,
            env: HashMap::from([
                ("TERM".to_owned(), "xterm-256color".to_owned()),
                ("COLORTERM".to_owned(), "truecolor".to_owned()),
            ]),
        };
        let pty = tty::new(&options, grid.window(), 0).context("не удалось открыть PTY")?;
        let event_loop = EventLoop::new(term.clone(), listener, pty, options.drain_on_exit, false)
            .context("не удалось запустить терминал")?;
        let sender = event_loop.channel();
        let _ = shared.set(sender.clone());
        event_loop.spawn();
        Ok(Spawned {
            terminal: super::Terminal::Alacritty(Self {
                term,
                pty: sender,
                grid,
                frames: Default::default(),
            }),
            signals,
            redraw,
        })
    }

    /// Sends keyboard input; typing always returns to the live screen.
    pub fn write(&self, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        self.term.lock().scroll_display(Scroll::Bottom);
        let _ = self.pty.send(Msg::Input(Cow::Owned(bytes)));
    }

    pub fn paste(&self, text: &str) {
        let bracketed = self.mode().contains(TermMode::BRACKETED_PASTE);
        self.write(paste_bytes(text, bracketed));
    }

    pub fn app_cursor(&self) -> bool {
        self.mode().contains(TermMode::APP_CURSOR)
    }

    fn mode(&self) -> TermMode {
        *self.term.lock().mode()
    }

    pub fn resize(&mut self, grid: Grid) {
        if grid == self.grid {
            return;
        }
        self.grid = grid;
        self.term.lock().resize(grid);
        let _ = self.pty.send(Msg::Resize(grid.window()));
    }

    /// Scrolls the history; positive moves up.
    pub fn scroll(&self, lines: i32) {
        self.term.lock().scroll_display(Scroll::Delta(lines));
    }

    pub fn snapshot(&self, base: Base) -> Screen {
        let mut term = self.term.lock();
        self.frames.lock().unwrap().snapshot(&mut term, base)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.pty.send(Msg::Shutdown);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn empty_terminal_input_preserves_local_pty_scrollback() {
        use std::time::{Duration, Instant};
        let local = super::Terminal::spawn(&std::env::temp_dir(), Grid::new(48, 3)).unwrap();
        let term = local.terminal;
        term.write(
            b"printf 'history line\\n%.0s' 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16\r".to_vec(),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while term.snapshot(Base::DEFAULT).history < 10 {
            assert!(Instant::now() < deadline, "PTY did not produce scrollback");
            std::thread::sleep(Duration::from_millis(5));
        }
        term.scroll(6);
        assert_eq!(term.snapshot(Base::DEFAULT).scrolled, 6);
        term.write(Vec::new());
        assert_eq!(term.snapshot(Base::DEFAULT).scrolled, 6);
        term.write(b"a".to_vec());
        assert_eq!(term.snapshot(Base::DEFAULT).scrolled, 0);
    }

    #[test]
    fn empty_clipboard_in_bracketed_mode_keeps_local_pty_scrolled_back() {
        use std::time::{Duration, Instant};

        let local = super::Terminal::spawn(&std::env::temp_dir(), Grid::new(48, 3)).unwrap();
        let terminal = local.terminal;
        let pty = match &terminal {
            crate::Terminal::Alacritty(pty) => pty,
            #[cfg(feature = "ghostty-vt")]
            crate::Terminal::Ghostty(_) => unreachable!(),
        };
        terminal.write(
            b"printf 'older line\\n%.0s' 1 2 3 4 5 6 7 8 9 10 11 12; printf '\\033[?2004h'\r"
                .to_vec(),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pty.mode().contains(TermMode::BRACKETED_PASTE)
            || terminal.snapshot(Base::DEFAULT).history < 8
        {
            assert!(
                Instant::now() < deadline,
                "PTY did not enter bracketed mode"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        terminal.scroll(6);
        assert_eq!(terminal.snapshot(Base::DEFAULT).scrolled, 6);
        terminal.paste("");
        assert_eq!(terminal.snapshot(Base::DEFAULT).scrolled, 6);
        terminal.paste("a");
        assert_eq!(terminal.snapshot(Base::DEFAULT).scrolled, 0);
    }

    #[test]
    fn child_exit_does_not_signal_completion_before_the_terminal_has_drained() {
        let (signal_tx, signals) = async_channel::unbounded();
        let (redraw, _) = async_channel::bounded(1);
        let listener = Listener {
            signals: signal_tx,
            redraw,
            pty: Arc::new(OnceLock::new()),
        };

        // Alacritty first reports the wait status, then drains the terminal
        // and emits the terminal's own Exit. Only the latter can settle UI.
        listener.send_event(Event::ChildExit(0));
        assert!(signals.try_recv().is_err());
        listener.send_event(Event::Exit);
        assert_eq!(signals.try_recv().unwrap(), Signal::Exited);
        assert!(signals.try_recv().is_err());
    }
    #[test]
    fn terminal_exit_keeps_the_final_line_in_the_read_only_screen() {
        use std::time::{Duration, Instant};

        let spawned = Terminal::spawn(&std::env::temp_dir(), Grid::new(60, 8)).unwrap();
        spawned
            .terminal
            .write(b"printf 'proteus-final-%s\n' line; exit\r".to_vec());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match spawned.signals.try_recv() {
                Ok(Signal::Exited) => break,
                Ok(signal) if matches!(signal, Signal::Failed(_)) => {
                    panic!("PTY failed before completion: {signal:?}");
                }
                _ => {
                    assert!(Instant::now() < deadline, "PTY did not exit");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
        // The shell echoed the percent placeholder, not the assembled text.
        let screen = spawned.terminal.snapshot(Base::DEFAULT);
        assert!(
            screen.text().contains("proteus-final-line"),
            "{}",
            screen.text()
        );
    }
}
