//! A group owns both the selection and any in-flight report. Closing a tab
//! detaches a viewer. Reattaching must neither resubmit work nor lose its ID.
use super::*;
use proteus_contracts::app_protocol::execution::{
    CreateExecutionReport, ExecutionReport, ExecutionReportRow, MAX_REPORT_ROWS,
};

#[derive(Default)]
pub(super) struct Reports {
    selection: Vec<ExecutionId>,
    attempted: Option<CreateExecutionReport>,
    pending: Option<Uuid>,
    preview: Vec<ExecutionReportRow>,
    published: Option<ExecutionReport>,
    error: Option<SharedString>,
}

impl Reports {
    fn toggle(&mut self, id: ExecutionId) {
        if self.pending.is_some() {
            return;
        }
        if let Some(slot) = self.selection.iter().position(|old| id == *old) {
            self.selection.remove(slot);
        } else if self.selection.len() < MAX_REPORT_ROWS {
            self.selection.push(id);
        } else {
            self.error = Some(format!("В отчёте может быть до {MAX_REPORT_ROWS} строк").into());
            return;
        }
        self.error = None;
    }

    fn submission(&mut self) -> Option<CreateExecutionReport> {
        if self.selection.is_empty() || self.pending.is_some() {
            return None;
        }
        if let Some(old) = &self.attempted
            && old.execution_ids == self.selection
        {
            return Some(old.clone());
        }
        let request = CreateExecutionReport {
            report_id: Uuid::new_v4(),
            execution_ids: self.selection.clone(),
        };
        self.attempted = Some(request.clone());
        Some(request)
    }

    fn finish(&mut self, outcome: Result<ExecutionReport>) {
        self.pending = None;
        self.preview.clear();
        match outcome {
            Ok(report) => {
                if let Some(attempted) = self
                    .attempted
                    .take_if(|q| q.report_id == report.report_id)
                    && self.selection == attempted.execution_ids
                {
                    // Opening a recovered report acknowledges its original
                    // selection, not edits made after a failed response.
                    self.selection.clear();
                }
                self.error = None;
                self.published = Some(report);
            }
            Err(error) => self.error = Some(format!("{error:#}").into()),
        }
    }
}

enum TaskKind {
    Create(CreateExecutionReport),
    Read(Uuid),
}

impl Operations {
    fn toggle_result(&mut self, id: ExecutionId, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.reports.toggle(id);
            cx.notify();
        });
    }

    fn create_report(&mut self, cx: &mut Context<Self>) {
        let request = self.state.update(cx, |state, _| state.reports.submission());
        if let Some(request) = request {
            self.run_report(TaskKind::Create(request), cx);
        }
    }

    pub(super) fn read_report(&mut self, cx: &mut Context<Self>) {
        if self.state.read(cx).reports.pending.is_some() {
            return;
        }
        let raw = kit::trimmed_input(self.report_id.read(cx));
        let Some(id) = Uuid::parse_str(&raw).ok().filter(|id| !id.is_nil()) else {
            self.state.update(cx, |state, cx| {
                state.reports.error = Some("Укажите ID отчёта в формате UUID".into());
                cx.notify();
            });
            return;
        };
        self.run_report(TaskKind::Read(id), cx);
    }

    fn run_report(&mut self, kind: TaskKind, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let id = match &kind {
            TaskKind::Create(query) => query.report_id,
            TaskKind::Read(id) => *id,
        };
        let (tx, rx) = async_channel::bounded(MAX_REPORT_ROWS);
        let workspace = workspace.read(cx);
        let group = workspace.windows.clone();
        let task = workspace.core_job(
            move |api| match kind {
                TaskKind::Create(query) => api.create_execution_report(&query, |row| {
                    tx.try_send((api.connection_id(), row))
                        .map_err(|_| anyhow::anyhow!("Просмотр отчёта закрыт"))
                }),
                TaskKind::Read(id) => api.execution_report(id),
            },
            cx,
        );
        self.state.update(cx, |state, cx| {
            state.reports.pending = Some(id);
            state.reports.preview.clear();
            state.reports.error = None;
            cx.notify();
        });
        let state = self.state.downgrade();
        cx.spawn(async move |_, cx| {
            while let Ok((connection, row)) = rx.recv().await {
                if !group.has_core_connection(connection) {
                    continue;
                }
                if state
                    .update(cx, |state, cx| {
                        if state.reports.pending == Some(id) {
                            state.reports.preview.push(row);
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
            let result = task.await;
            cx.update(|cx| {
                let outcome = group.finish_operation(result, cx);
                let _ = state.update(cx, |state, cx| {
                    if state.reports.pending == Some(id) {
                        state.reports.finish(outcome);
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    pub(super) fn report_controls(&self, cx: &Context<Self>) -> Div {
        let state = self.state.read(cx);
        let reports = &state.reports;
        let busy = reports.pending.is_some();
        let muted = cx.theme().muted_foreground;
        let mut section = v_flex().gap_2().child("Отчёты");
        if let Some(ExecutionResult::Completed { execution_id, .. }) = state.result.as_ref() {
            let id = *execution_id;
            let selected = reports.selection.contains(&id);
            section = section.child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        kit::button("toggle-report-result")
                            .faded_label(if selected {
                                "Убрать результат"
                            } else {
                                "Добавить результат"
                            })
                            .disabled(busy || state.running)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.toggle_result(id, cx)),
                            ),
                    )
                    .child(div().text_sm().text_color(muted).child(format!(
                        "Выбрано {} из {MAX_REPORT_ROWS}",
                        reports.selection.len()
                    ))),
            );
        }
        if !reports.selection.is_empty() {
            section = section.child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        kit::button("publish-report")
                            .faded_label("Сохранить отчёт")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.create_report(cx))),
                    )
                    .children(
                        reports
                            .selection
                            .iter()
                            .copied()
                            .enumerate()
                            .map(|(i, id)| {
                                kit::button(("report-selection", i))
                                    .small()
                                    .faded_label(format!("{} · {} ×", i + 1, &id.to_string()[..8]))
                                    .disabled(busy)
                                    .on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.toggle_result(id, cx)
                                        }),
                                    )
                            }),
                    ),
            );
        }
        section = section.child(
            h_flex()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(kit::input(&self.report_id).disabled(busy)),
                )
                .child(
                    kit::button("open-report")
                        .faded_label("Открыть отчёт")
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| this.read_report(cx))),
                ),
        );
        if let Some(error) = &reports.error {
            section = section.child(
                div()
                    .text_sm()
                    .text_color(crate::ui::theme::danger_text(cx.theme()))
                    .child(error.clone()),
            );
        }
        let shown = if let Some(id) = reports.pending {
            Some((id, &reports.preview, "Получаем строки…"))
        } else {
            reports.published.as_ref().map(|report| {
                (
                    report.report_id,
                    &report.rows,
                    if reports.error.is_some() {
                        "Предыдущий отчёт"
                    } else {
                        "Сохранённый отчёт"
                    },
                )
            })
        };
        if let Some((id, rows, title)) = shown {
            section = section.child(
                v_flex()
                    .gap_1()
                    .text_sm()
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .child(div().font_semibold().child(title))
                            .child(div().text_color(muted).child(id.to_string()))
                            .child(kit::copy_button(
                                "copy-report-id",
                                "Скопировать ID отчёта",
                                move |_| Some(id.to_string()),
                            )),
                    )
                    .children(rows.iter().enumerate().map(|(i, row)| {
                        let id = row.execution_id;
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .child(div().text_color(muted).child(format!(
                                "{} · {}",
                                i + 1,
                                &id.to_string()[..8]
                            )))
                            .child(kit::copy_button(
                                ("copy-report-row", i),
                                "Скопировать ID выполнения",
                                move |_| Some(id.to_string()),
                            ))
                            .child(aggregate_text(&row.result))
                    })),
            );
        }
        section
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_contracts::record_store::AggregateResult;

    #[::core::prelude::v1::test]
    fn a_broken_stream_keeps_the_verified_report_and_same_retry_id_across_other_reads() {
        let first = ExecutionId::from_uuid(Uuid::from_u128(1));
        let second = ExecutionId::from_uuid(Uuid::from_u128(2));
        let row = ExecutionReportRow {
            execution_id: first,
            result: AggregateResult {
                count: 1,
                sum: 5,
                min: 5,
                max: 5,
            },
        };
        let mut reports = Reports::default();
        assert!(reports.submission().is_none());
        reports.toggle(first);
        reports.toggle(second);
        let request = reports.submission().unwrap();
        reports.pending = Some(request.report_id);
        reports.toggle(first);
        assert_eq!(reports.selection, [first, second]);
        reports.preview.push(row.clone());
        reports.finish(Err(anyhow::anyhow!("connection closed")));
        assert!(reports.preview.is_empty());
        assert!(reports.published.is_none());
        let old = ExecutionReport {
            report_id: Uuid::new_v4(),
            rows: vec![row],
            sha256: "fixture".into(),
        };
        reports.finish(Ok(old.clone()));
        assert_eq!(reports.submission().unwrap(), request);
        reports.finish(Err(anyhow::anyhow!("aborted")));
        assert_eq!(reports.published, Some(old));
        reports.toggle(first);
        assert_ne!(reports.submission().unwrap().report_id, request.report_id);
    }

    fn published(request: &CreateExecutionReport) -> ExecutionReport {
        ExecutionReport {
            report_id: request.report_id,
            rows: request
                .execution_ids
                .iter()
                .copied()
                .map(|execution_id| ExecutionReportRow {
                    execution_id,
                    result: AggregateResult {
                        count: 1,
                        sum: 5,
                        min: 5,
                        max: 5,
                    },
                })
                .collect(),
            sha256: "verified fixture".into(),
        }
    }

    #[::core::prelude::v1::test]
    fn reading_a_recovered_report_never_clears_a_new_or_reordered_selection() {
        let a = ExecutionId::from_uuid(Uuid::from_u128(1));
        let b = ExecutionId::from_uuid(Uuid::from_u128(2));
        let c = ExecutionId::from_uuid(Uuid::from_u128(3));
        for (removed, added, expected) in [(a, c, [b, c]), (a, a, [b, a])] {
            let mut reports = Reports::default();
            reports.toggle(a);
            reports.toggle(b);
            let attempted = reports.submission().unwrap();
            reports.pending = Some(attempted.report_id);
            reports.finish(Err(anyhow::anyhow!("response lost")));
            reports.toggle(removed);
            reports.toggle(added);

            reports.pending = Some(attempted.report_id);
            let recovered = published(&attempted);
            reports.finish(Ok(recovered.clone()));
            assert!(reports.pending.is_none());
            assert!(reports.attempted.is_none());
            assert_eq!(reports.published, Some(recovered.clone()));
            assert_eq!(reports.selection, expected);
            let next = reports.submission().unwrap();
            assert_ne!(next.report_id, attempted.report_id);
            assert_eq!(next.execution_ids, expected);

            // Reading the same old report again is still read-only to the
            // new pending draft and its retry identity.
            reports.pending = Some(attempted.report_id);
            reports.finish(Ok(recovered));
            assert_eq!(reports.selection, expected);
            assert_eq!(reports.submission(), Some(next));
        }
    }

    #[::core::prelude::v1::test]
    fn receiving_an_attempted_report_clears_only_its_unchanged_selection() {
        let a = ExecutionId::from_uuid(Uuid::from_u128(1));
        for recover in [false, true] {
            let mut reports = Reports::default();
            reports.toggle(a);
            let attempted = reports.submission().unwrap();
            reports.pending = Some(attempted.report_id);
            if recover {
                reports.finish(Err(anyhow::anyhow!("response lost")));
                assert_eq!(reports.submission(), Some(attempted.clone()));
                reports.pending = Some(attempted.report_id);
            }
            reports.finish(Ok(published(&attempted)));
            assert!(reports.selection.is_empty());
            assert!(reports.attempted.is_none());
            assert!(reports.submission().is_none());
        }
    }
}
