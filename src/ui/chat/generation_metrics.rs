//! Session-local measurements of public output. No transcript fragments,
//! prompts or provider credentials are retained by the meter.
use std::time::{Duration, Instant};

use proteus_contracts::app_protocol::config::ConfigModel;
use proteus_contracts::domain::{Event, EventEnvelope, ModelRef, TurnId};

use crate::declarative::session::GenerationMetrics;

pub(super) const REFRESH: Duration = Duration::from_millis(500);
const STALE: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct Meter {
    // Usually one item. Switching away and back preserves that model's TTFT.
    totals: Vec<GenerationMetrics>,
    selected: Option<usize>,
    request: Option<Request>,
    expires: Option<Instant>,
    dirty: bool,
    scheduled: bool,
}

struct Request {
    turn: Option<TurnId>,
    prepared_ms: i64,
    window_ms: Option<i64>,
    bytes: u64,
}

impl Meter {
    pub(super) fn projection(&self, configured: Option<&ConfigModel>) -> Option<GenerationMetrics> {
        if self.request.is_none()
            && let Some(model) = configured
        {
            return self
                .totals
                .iter()
                .find(|item| {
                    item.model.provider == model.provider && item.model.model == model.name
                })
                .cloned();
        }
        self.selected.map(|index| self.totals[index].clone())
    }

    fn start(&mut self, envelope: &EventEnvelope, model: &ModelRef) {
        self.finish();
        let index = self
            .totals
            .iter()
            .position(|item| item.model == *model)
            .unwrap_or_else(|| {
                self.totals.push(GenerationMetrics {
                    model: model.clone(),
                    ttft_ms_sum: 0,
                    ttft_samples: 0,
                    live_tps: None,
                });
                self.totals.len() - 1
            });
        self.selected = Some(index);
        self.request = Some(Request {
            turn: envelope.turn_id,
            prepared_ms: envelope.timestamp_ms,
            window_ms: None,
            bytes: 0,
        });
    }

    pub(super) fn observe(&mut self, envelope: &EventEnvelope) {
        if let Event::ModelRequestPrepared { model } = &envelope.event {
            self.start(envelope, model);
            return;
        }
        if matches!(envelope.event, Event::TurnStarted { .. }) {
            self.finish();
            return;
        }
        let (Some(request), Some(index)) = (&mut self.request, self.selected) else {
            return;
        };
        if request.turn != envelope.turn_id {
            return;
        }
        let text = match &envelope.event {
            Event::AssistantTextDelta { text, .. }
            | Event::AssistantReasoningTextDelta { text, .. }
            | Event::AssistantReasoningDelta { text }
            | Event::AssistantToolArgsDelta {
                args_delta: text, ..
            } => text,
            Event::ModelResponseReceived { .. }
            | Event::TurnFinished { .. }
            | Event::Error { .. } => {
                self.finish();
                return;
            }
            // Completions can replay the full text of an already streamed item.
            _ => return,
        };
        let now = envelope.timestamp_ms;
        if text.is_empty() || now < request.window_ms.unwrap_or(request.prepared_ms) {
            return;
        }
        let totals = &mut self.totals[index];
        let Some(start) = request.window_ms else {
            totals.ttft_ms_sum = totals
                .ttft_ms_sum
                .saturating_add(now.abs_diff(request.prepared_ms));
            totals.ttft_samples = totals.ttft_samples.saturating_add(1);
            request.window_ms = Some(now);
            self.dirty = true;
            return;
        };
        // The first delta established a time origin; only count bytes delivered
        // after it. Four UTF-8 bytes per token is an estimate, never billed usage.
        request.bytes = request.bytes.saturating_add(text.len() as u64);
        let elapsed = now.abs_diff(start);
        if elapsed >= REFRESH.as_millis() as u64 {
            totals.live_tps = Some(request.bytes as f64 * 250. / elapsed as f64);
            request.window_ms = Some(now);
            request.bytes = 0;
            self.expires = Some(Instant::now() + STALE);
            self.dirty = true;
        }
    }

    pub(super) fn finish(&mut self) {
        self.request = None;
        self.expires = None;
        if let Some(index) = self.selected {
            self.dirty |= self.totals[index].live_tps.take().is_some();
        }
    }

    pub(super) fn reset_session(&mut self) {
        // A queued timer belongs to the Chat. It will only read current state.
        *self = Self {
            scheduled: self.scheduled,
            ..Self::default()
        };
    }

    pub(super) fn schedule(&mut self) -> bool {
        if self.scheduled || !(self.dirty || self.expires.is_some()) {
            return false;
        }
        self.scheduled = true;
        true
    }

    pub(super) fn tick(&mut self, now: Instant) -> bool {
        self.scheduled = false;
        if self.expires.is_some_and(|deadline| now >= deadline) {
            self.expires = None;
            if let Some(index) = self.selected {
                self.totals[index].live_tps = None;
                self.dirty = true;
            }
        }
        std::mem::take(&mut self.dirty)
    }
}
