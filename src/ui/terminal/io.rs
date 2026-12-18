//! One read and one ordered input write in flight, scoped to the exact view.
use super::{OutputPhase, Remote, pending::Pending};
use crate::terminal::Signal;
use gpui_kit::*;
use std::time::Duration;

impl Remote {
    pub(super) fn connect(
        &mut self,
        spawned: crate::terminal::SpawnedDisplay,
        cx: &mut Context<Self>,
    ) {
        self.display = Some(std::rc::Rc::new(spawned.display));
        let redraw = spawned.redraw;
        let signals = spawned.signals;
        let input = spawned.input;
        let api = self.api.clone();
        let target = self.target.clone();
        self._tasks.push(cx.spawn(async move |this, cx| {
            while redraw.recv().await.is_ok() {
                if this
                    .update(cx, |view, cx| {
                        if view.visible(cx.entity_id(), cx) {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        self._tasks.push(cx.spawn(async move |this, cx| {
            while let Ok(signal) = signals.recv().await {
                if this
                    .update(cx, |view, cx| {
                        if !view.current(cx.entity_id(), cx) {
                            return;
                        }
                        match signal {
                            Signal::Failed(_) => {
                                view.error = Some("Не удалось отобразить терминал".into())
                            }
                            Signal::InputRejected(_) => {
                                view.notice =
                                    Some("Очередь ввода заполнена; ввод не отправлен".into())
                            }
                            _ => return,
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        self._tasks.push(cx.spawn(async move |this, cx| {
            while let Ok(bytes) = input.recv().await {
                let permitted = this
                    .read_with(cx, |view, cx| {
                        view.current(this.entity_id(), cx) && view.writable()
                    })
                    .unwrap_or(false);
                if !permitted {
                    continue;
                }
                let api = api.clone();
                let target = target.clone();
                // No retry. Bytes live only in this bounded input queue/request.
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        api.terminal_input(&target.session_dir, target.terminal.id, &bytes)
                    })
                    .await;
                if result.is_err() {
                    while input.try_recv().is_ok() {}
                }
                if this
                    .update(cx, |view, cx| {
                        if !view.current(cx.entity_id(), cx) {
                            return;
                        }
                        if result.is_err() {
                            view.notice =
                                Some("Ввод не подтверждён; повторной отправки не было".into());
                            view.input_blocked = true;
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    pub(super) fn ensure_read(&mut self, cx: &mut Context<Self>) {
        if self.reading
            || self.scheduled
            || self.error.is_some()
            || !self.visible(cx.entity_id(), cx)
        {
            return;
        }
        if !self.apply_pending(cx) {
            self.schedule(cx);
            return;
        }
        if self.output == OutputPhase::Drained {
            return;
        }
        self.reading = true;
        let api = self.api.clone();
        let target = self.target.clone();
        let cursor = self.cursor;
        cx.spawn(async move |this, cx| {
            let result =
                cx.background_executor()
                    .spawn(async move {
                        api.terminal_read(&target.session_dir, target.terminal.id, cursor)
                    })
                    .await;
            this.update(cx, |view, cx| {
                view.reading = false;
                if !view.current(cx.entity_id(), cx) {
                    return;
                }
                let catch_up = match result.and_then(|snapshot| Pending::new(snapshot, cursor)) {
                    Ok(pending) => {
                        let has_backlog = pending.has_backlog();
                        view.pending = Some(pending);
                        // The display queue owns backpressure. Once it accepts
                        // a progressing chunk, drain a known server backlog
                        // without paying the idle retry delay for every 64 KiB.
                        view.apply_pending(cx) && has_backlog
                    }
                    Err(_) => {
                        view.error = Some(
                            "Терминал недоступен. Возможно, процесс или сервер уже завершён."
                                .into(),
                        );
                        cx.notify();
                        false
                    }
                };
                view.schedule_after(
                    if catch_up {
                        Duration::ZERO
                    } else {
                        crate::ui::motion::TERMINAL_REFRESH
                    },
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn apply_pending(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(pending) = &mut self.pending else {
            return true;
        };
        let Some(display) = &self.display else {
            return false;
        };
        if pending.reset {
            if !display.reset() {
                return false;
            }
            pending.reset = false;
            if !self.gap {
                self.gap = true;
                cx.notify();
            }
            self.pipe_cr = false;
        }
        if !self.target.terminal.tty || !pending.snapshot.tty {
            pending.pipe_newlines(self.pipe_cr);
        }
        let bytes = pending.bytes.take().expect("pending output owns bytes");
        if let Err(bytes) = display.try_feed(bytes) {
            pending.bytes = Some(bytes);
            return false;
        }
        let pending = self.pending.take().unwrap();
        if let Some(cr) = pending.pipe_end {
            self.pipe_cr = cr;
        }
        self.cursor = Some(pending.snapshot.next_cursor);
        let tty = self.target.terminal.tty && pending.snapshot.tty;
        let output = if !pending.snapshot.finished {
            OutputPhase::Running
        } else if pending.snapshot.next_cursor == pending.snapshot.end_cursor {
            OutputPhase::Drained
        } else {
            OutputPhase::Draining
        };
        // Output redraws arrive from the display worker. A read with no
        // output only needs a UI update when the controls or status change.
        if self.tty != tty
            || self.output != output
            || self.exit_code != pending.snapshot.exit_code
            || self.resume_input
        {
            cx.notify();
        }
        self.tty = tty;
        self.output = output;
        if self.resume_input {
            self.input_blocked = false;
            self.resume_input = false;
            self.notice = None;
        }
        self.exit_code = pending.snapshot.exit_code;
        true
    }

    pub(super) fn schedule(&mut self, cx: &mut Context<Self>) {
        self.schedule_after(crate::ui::motion::TERMINAL_REFRESH, cx);
    }

    fn schedule_after(&mut self, delay: Duration, cx: &mut Context<Self>) {
        if self.scheduled
            || self.error.is_some()
            || self.output == OutputPhase::Drained
            || !self.visible(cx.entity_id(), cx)
        {
            return;
        }
        self.scheduled = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |view, cx| {
                view.scheduled = false;
                view.ensure_read(cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn ensure_resize(&mut self, cx: &mut Context<Self>) {
        if !self.writable()
            || self.resize_inflight
            || self.remote_grid == Some(self.grid)
            || !self.visible(cx.entity_id(), cx)
        {
            return;
        }
        self.resize_inflight = true;
        let grid = self.grid;
        let api = self.api.clone();
        let target = self.target.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    api.terminal_resize(
                        &target.session_dir,
                        target.terminal.id,
                        grid.columns as u16,
                        grid.rows as u16,
                    )
                })
                .await;
            this.update(cx, |view, cx| {
                view.resize_inflight = false;
                if !view.current(cx.entity_id(), cx) {
                    return;
                }
                // An uncertain response must not cause the same resize to loop.
                view.resize_finished(grid, result.is_err());
                view.ensure_resize(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn resize_finished(&mut self, grid: crate::terminal::Grid, failed: bool) {
        self.remote_grid = Some(grid);
        if failed && self.output == OutputPhase::Running {
            self.input_blocked = true;
            self.notice = Some("Изменение размера терминала не подтверждено".into());
        }
    }

    pub(super) fn stop(&mut self, cx: &mut Context<Self>) {
        if self.output != OutputPhase::Running || self.stopping || !self.current(cx.entity_id(), cx)
        {
            return;
        }
        self.stopping = true;
        let api = self.api.clone();
        let target = self.target.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { api.terminal_stop(&target.session_dir, target.terminal.id) })
                .await;
            this.update(cx, |view, cx| {
                if !view.current(cx.entity_id(), cx) {
                    return;
                }
                view.error = None;
                if result.is_err() {
                    view.stopping = false;
                    view.input_blocked = true;
                    view.notice = Some("Остановка процесса не подтверждена".into());
                }
                view.ensure_read(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }
}
