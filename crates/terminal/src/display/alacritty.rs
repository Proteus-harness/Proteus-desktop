//! Zed's display-only Term/Processor pattern, without tty or EventLoop.
use crate::{Base, Grid, Screen, Signal};
use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::Processor;

#[derive(Clone)]
struct Listener(async_channel::Sender<Signal>);
impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let signal = match event {
            Event::Title(title) => Signal::Title(Some(title)),
            Event::ResetTitle => Signal::Title(None),
            Event::Bell => Signal::Bell,
            // In particular ignore PtyWrite: observers do not answer queries.
            _ => return,
        };
        let _ = self.0.try_send(signal);
    }
}
pub(super) struct Engine {
    term: Term<Listener>,
    parser: Processor,
    frames: crate::alacritty_screen::Frames,
}
fn history_limit(columns: usize) -> usize {
    let line_bytes = columns
        .saturating_mul(std::mem::size_of::<alacritty_terminal::term::cell::Cell>())
        .max(1);
    (8 * 1024 * 1024 / line_bytes).min(10_000)
}
fn config(scrolling_history: usize) -> Config {
    Config {
        scrolling_history,
        ..Config::default()
    }
}
impl Engine {
    pub(super) fn new(grid: Grid, signals: async_channel::Sender<Signal>) -> Self {
        Self {
            term: Term::new(
                config(history_limit(grid.columns)),
                &grid,
                Listener(signals),
            ),
            parser: Processor::new(),
            frames: Default::default(),
        }
    }
    pub(super) fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
    }
    pub(super) fn app_cursor(&self) -> bool {
        self.term.mode().contains(TermMode::APP_CURSOR)
    }
    pub(super) fn bracketed_paste(&self) -> bool {
        self.term.mode().contains(TermMode::BRACKETED_PASTE)
    }
    pub(super) fn resize(&mut self, grid: Grid) {
        let limit = history_limit(grid.columns);
        // A row-only resize, or a width in the same cap bucket, does not
        // change configuration. set_options republishes the current title
        // and marks all rows damaged even when its options are identical.
        if limit != history_limit(self.term.columns()) {
            self.term.set_options(config(limit));
        }
        self.term.resize(grid);
    }
    pub(super) fn scroll(&mut self, lines: Option<i32>) {
        self.term
            .scroll_display(lines.map_or(Scroll::Bottom, Scroll::Delta));
    }
    pub(super) fn snapshot(&mut self, base: Base) -> Screen {
        self.frames.snapshot(&mut self.term, base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn height_only_resize_does_not_republish_terminal_title() {
        let (signals, received) = async_channel::bounded(8);
        let mut engine = Engine::new(Grid::new(80, 2), signals);
        engine.feed(b"\x1b]0;active command\x07");
        assert_eq!(
            received.try_recv().unwrap(),
            Signal::Title(Some("active command".into()))
        );

        let mut repeated = 0;
        for rows in 3..100 {
            engine.resize(Grid::new(80, rows));
            let screen = engine.snapshot(Base::DEFAULT);
            assert_eq!(screen.rows.len(), rows);
            if let Ok(Signal::Title(Some(_))) = received.try_recv() {
                repeated += 1;
            }
        }
        assert_eq!(repeated, 0);
        engine.feed(b"\x1b]0;new command\x07");
        assert_eq!(
            received.try_recv().unwrap(),
            Signal::Title(Some("new command".into()))
        );
    }

    #[test]
    fn widening_retains_the_existing_scrollback_budget() {
        let (signals, _received) = async_channel::bounded(8);
        let mut engine = Engine::new(Grid::new(20, 2), signals);
        engine.feed("row\r\n".repeat(1200).as_bytes());
        let before = engine.snapshot(Base::DEFAULT);
        assert!(before.history > history_limit(900));
        engine.resize(Grid::new(900, 2));
        let after = engine.snapshot(Base::DEFAULT);
        assert_eq!(after.columns, 900);
        assert!(after.history <= history_limit(900));
    }
}
