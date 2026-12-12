//! Standalone executions share the window group's Core, without opening a chat.
mod reports;

use std::rc::Rc;

use anyhow::{Result, bail, ensure};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::*;
use gpui_kit::*;
use proteus_contracts::{
    app_protocol::execution::{ExecutionResult, SubmitAggregateExecution},
    domain::ExecutionId,
};
use uuid::Uuid;

use super::extensions::{OpenDocument, SurfaceView};
use super::kit::{self, ButtonLabel as _};
use super::workspace::Workspace;

pub(super) const TAB: &str = "standalone-operations";

/// Keeping this in the window group lets the Core response arrive after the
/// tab closes, and keeps task state pinned to the backend's profile.
#[derive(Default)]
pub(in crate::ui) struct ExecutionState {
    running: bool,
    last_submission: Option<Attempt>,
    reports: reports::Reports,
    result: Option<ExecutionResult>,
    error: Option<SharedString>,
}

struct Attempt {
    request: SubmitAggregateExecution,
    execution_id: Option<ExecutionId>,
}

impl ExecutionState {
    fn submission_for(&mut self, values: Vec<i32>) -> SubmitAggregateExecution {
        if let Some(previous) = &self.last_submission
            && previous.request.values == values
        {
            return SubmitAggregateExecution {
                submission_id: previous.request.submission_id,
                values,
            };
        }
        let submission_id = Uuid::new_v4();
        self.last_submission = Some(Attempt {
            request: SubmitAggregateExecution {
                submission_id,
                values: values.clone(),
            },
            execution_id: None,
        });
        SubmitAggregateExecution {
            submission_id,
            values,
        }
    }

    fn accept_result(&mut self, is_submission: bool, result: ExecutionResult) {
        if let Some(attempt) = self.last_submission.as_mut() {
            let id = execution_id(&result);
            if is_submission {
                attempt.execution_id = Some(id);
            }
            if attempt.execution_id == Some(id)
                && matches!(result, ExecutionResult::Completed { .. })
            {
                self.last_submission = None;
            }
        }
        self.result = Some(result);
    }
}

/// A saved-result read must not claim the submission that is eligible for retry.
enum Operation {
    Submit(SubmitAggregateExecution),
    Read(ExecutionId),
}

struct Operations {
    workspace: WeakEntity<Workspace>,
    state: Entity<ExecutionState>,
    values: Entity<InputState>,
    saved_id: Entity<InputState>,
    report_id: Entity<InputState>,
    input_error: Option<SharedString>,
    _subscriptions: [Subscription; 4],
}

impl Workspace {
    pub(super) fn open_operations(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_document(
            TAB,
            OpenDocument {
                preview: false,
                focus: true,
            },
            window,
            cx,
        );
    }

    pub(super) fn ensure_operations_document(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SurfaceView {
        if let Some(surface) = self.documents.get(TAB) {
            return surface.clone();
        }
        let state = self.windows.operations(cx);
        let workspace = cx.weak_entity();
        let view = cx.new(|cx| Operations::new(state, workspace, window, cx));
        let focus = view.read(cx).values.read(cx).focus_handle(cx);
        let moved = view.downgrade();
        let surface = SurfaceView {
            view: view.into(),
            focus,
            rehost: Rc::new(move |workspace, window, cx| {
                moved
                    .update(cx, |view, cx| {
                        view.workspace = workspace;
                        for input in [&view.values, &view.saved_id, &view.report_id] {
                            input.update(cx, |input, cx| input.rehost(window, cx));
                        }
                        cx.notify();
                    })
                    .ok();
            }),
        };
        self.documents.insert(TAB.into(), surface.clone());
        surface
    }
}

impl Operations {
    fn new(
        state: Entity<ExecutionState>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let previous = state
            .read(cx)
            .last_submission
            .as_ref()
            .map(|request| {
                request
                    .request
                    .values
                    .iter()
                    .map(i32::to_string)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        let values = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Например, 3, −1, 7")
                .default_value(previous)
        });
        let saved_id = cx.new(|cx| InputState::new(window, cx).placeholder("ID выполнения"));
        let report_id =
            cx.new(|cx| InputState::new(window, cx).placeholder("ID сохранённого отчёта"));
        let subscriptions = [
            cx.subscribe(&report_id, |this, _, event, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.read_report(cx);
                }
            }),
            cx.observe(&state, |_, _, cx| cx.notify()),
            cx.subscribe(&values, |this, _, event, cx| match event {
                InputEvent::PressEnter { .. } => this.submit(cx),
                InputEvent::Change => this.clear_input_error(cx),
                _ => {}
            }),
            cx.subscribe(&saved_id, |this, _, event, cx| match event {
                InputEvent::PressEnter { .. } => this.read_saved(cx),
                InputEvent::Change => this.clear_input_error(cx),
                _ => {}
            }),
        ];
        Self {
            workspace,
            state,
            values,
            saved_id,
            report_id,
            input_error: None,
            _subscriptions: subscriptions,
        }
    }

    fn clear_input_error(&mut self, cx: &mut Context<Self>) {
        if self.input_error.take().is_some() {
            cx.notify();
        }
    }

    fn input_error(&mut self, error: anyhow::Error, cx: &mut Context<Self>) {
        self.input_error = Some(error.to_string().into());
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.state.read(cx).running {
            return;
        }
        match parse_values(&kit::trimmed_input(self.values.read(cx))) {
            Ok(values) => {
                let request = self
                    .state
                    .update(cx, |state, _| state.submission_for(values));
                self.run(Operation::Submit(request), cx);
            }
            Err(error) => self.input_error(error, cx),
        }
    }

    fn read_saved(&mut self, cx: &mut Context<Self>) {
        if self.state.read(cx).running {
            return;
        }
        let saved_id = kit::trimmed_input(self.saved_id.read(cx));
        let id = if saved_id.is_empty() {
            self.state.read(cx).result.as_ref().map(execution_id)
        } else {
            Uuid::parse_str(&saved_id).ok().map(ExecutionId::from_uuid)
        };
        if let Some(id) = id {
            self.run(Operation::Read(id), cx);
        } else {
            self.input_error(anyhow::anyhow!("Введите ID выполнения в формате UUID"), cx);
        }
    }

    fn run(&mut self, operation: Operation, cx: &mut Context<Self>) {
        let is_submission = matches!(operation, Operation::Submit(_));
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let (group, request) = {
            let workspace = workspace.read(cx);
            let request = workspace.core_job(
                move |api| match operation {
                    Operation::Submit(request) => api.submit_aggregate(&request),
                    Operation::Read(id) => api.execution_result(id),
                },
                cx,
            );
            (workspace.windows.clone(), request)
        };
        self.input_error = None;
        self.state.update(cx, |state, cx| {
            state.running = true;
            state.error = None;
            cx.notify();
        });
        let state = self.state.downgrade();
        cx.spawn(async move |_, cx| {
            let response = request.await;
            cx.update(|cx| {
                let response = response.and_then(|(api, response)| {
                    ensure!(
                        group.has_core_connection(api.connection_id()),
                        "Подключение к Core сменилось"
                    );
                    group.watch_backend(api.connection_id(), cx);
                    response
                });
                state
                    .update(cx, |state, cx| {
                        state.running = false;
                        match response {
                            Ok(result) => state.accept_result(is_submission, result),
                            Err(error) => state.error = Some(format!("{error:#}").into()),
                        }
                        cx.notify();
                    })
                    .ok();
            });
        })
        .detach();
    }
}

impl Render for Operations {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.read(cx);
        let busy = state.running;
        let result = state.result.as_ref().map(|result| result_row(result, cx));
        let error = self.input_error.clone().or_else(|| state.error.clone());
        div()
            .id("standalone-operations")
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .max_w(rems(40.))
                    .mx_auto()
                    .gap_4()
                    .p_6()
                    .child(
                        v_flex().gap_2().child("Агрегация чисел").child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(kit::input(&self.values).disabled(busy)),
                                )
                                .child(
                                    kit::button("submit-aggregate")
                                        .faded_label("Выполнить")
                                        .disabled(busy)
                                        .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                                ),
                        ),
                    )
                    .child(
                        v_flex().gap_2().child("Сохранённый результат").child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(kit::input(&self.saved_id).disabled(busy)),
                                )
                                .child(
                                    kit::button("read-aggregate")
                                        .faded_label("Открыть")
                                        .disabled(busy)
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.read_saved(cx)),
                                        ),
                                ),
                        ),
                    )
                    .children(result)
                    .child(
                        div()
                            .text_sm()
                            .children(busy.then(|| {
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Ожидание ответа Core…")
                            }))
                            .children(error.map(|error| {
                                div()
                                    .text_color(super::theme::danger_text(cx.theme()))
                                    .child(error)
                            })),
                    )
                    .child(self.report_controls(cx)),
            )
    }
}

fn execution_id(result: &ExecutionResult) -> ExecutionId {
    match result {
        ExecutionResult::Pending { execution_id }
        | ExecutionResult::Completed { execution_id, .. } => *execution_id,
    }
}

fn result_text(response: &ExecutionResult) -> String {
    match response {
        ExecutionResult::Pending { .. } => {
            "Выполнение принято, результат ещё не подтверждён.".into()
        }
        ExecutionResult::Completed { result, .. } => aggregate_text(result),
    }
}

fn aggregate_text(result: &proteus_contracts::record_store::AggregateResult) -> String {
    format!(
        "Чисел: {} · Сумма: {} · Минимум: {} · Максимум: {}",
        result.count, result.sum, result.min, result.max
    )
}

fn result_row(response: &ExecutionResult, cx: &App) -> Div {
    let id = execution_id(response).to_string();
    v_flex()
        .gap_1()
        .text_sm()
        .child(result_text(response))
        .child(
            h_flex()
                .gap_2()
                .text_color(cx.theme().muted_foreground)
                .child(id.clone())
                .child(kit::copy_button(
                    "copy-execution-id",
                    "Скопировать ID выполнения",
                    move |_| Some(id.clone()),
                )),
        )
}

fn parse_values(input: &str) -> Result<Vec<i32>> {
    let mut values = Vec::new();
    for token in input
        .split(|ch: char| ch == ',' || ch.is_whitespace())
        .filter(|token| !token.is_empty())
    {
        ensure!(values.len() < 64, "Введите не больше 64 целых чисел");
        let normalized;
        let token = if let Some(rest) = token.strip_prefix('−') {
            normalized = format!("-{rest}");
            normalized.as_str()
        } else {
            token
        };
        let Ok(value) = token.parse::<i32>() else {
            bail!("Используйте целые числа через запятую или пробел");
        };
        ensure!(
            (-1_000_000..=1_000_000).contains(&value),
            "Числа должны быть в диапазоне от −1 000 000 до 1 000 000"
        );
        values.push(value);
    }
    ensure!(!values.is_empty(), "Введите хотя бы одно целое число");
    Ok(values)
}

#[cfg(test)]
mod tests;
