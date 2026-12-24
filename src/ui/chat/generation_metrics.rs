//! Session-local measurements of public output. No transcript fragments,
//! prompts or provider credentials are retained by the meter.
use std::time::{Duration, Instant};

use proteus_contracts::app_protocol::config::ConfigModel;
use proteus_contracts::domain::{Event, EventEnvelope, ModelRef, TurnId};

use crate::declarative::session::GenerationMetrics;

pub(super) const REFRESH: Duration = Duration::from_millis(500);
const STALE: Duration = Duration::from_secs(2);
const RECENT_MODELS: usize = 64;

#[derive(Default)]
pub(super) struct Meter {
    // Least recent first; the active model is always last. Bound UI-only
    // estimates independently of the provider's session-long model history.
    totals: Vec<GenerationMetrics>,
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
        self.totals.last().cloned()
    }

    fn start(&mut self, envelope: &EventEnvelope, model: &ModelRef) {
        let same_active =
            self.request.is_some() && self.totals.last().is_some_and(|item| item.model == *model);
        self.clear_request();
        if let Some(index) = self.totals.iter().position(|item| item.model == *model) {
            self.totals[index..].rotate_left(1);
        } else {
            if self.totals.len() == RECENT_MODELS {
                self.totals.remove(0);
            }
            self.totals.push(GenerationMetrics {
                model: model.clone(),
                ttft_ms_sum: 0,
                ttft_samples: 0,
                live_tps: None,
            });
        }
        // Preparing a fallback changes the public model before any output.
        // A retry in the same model only needs an update if its TPS cleared.
        self.dirty |= !same_active;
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
        let (Some(request), Some(totals)) = (&mut self.request, self.totals.last_mut()) else {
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
        // Idle projection can return to the configured model even when
        // the active request never had a live rate.
        let was_active = self.clear_request();
        self.dirty |= was_active;
    }

    fn clear_request(&mut self) -> bool {
        let was_active = self.request.take().is_some();
        self.expires = None;
        if let Some(totals) = self.totals.last_mut() {
            self.dirty |= totals.live_tps.take().is_some();
        }
        was_active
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
            if let Some(totals) = self.totals.last_mut() {
                totals.live_tps = None;
                self.dirty = true;
            }
        }
        std::mem::take(&mut self.dirty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_contracts::domain::EventContext;
    use proteus_contracts::model_standard::FinishReason;
    use uuid::Uuid;

    #[::core::prelude::v1::test]
    fn generation_meter_retains_only_recent_models_and_keeps_a_revisited_sample() {
        let mut meter = Meter::default();
        let event = |at, event| {
            let context = EventContext::new(Uuid::nil(), Uuid::nil(), Some(Uuid::from_u128(1)));
            let mut result = EventEnvelope::new(context, at, event);
            result.timestamp_ms = at as i64;
            result
        };
        let prepared = |name: &str| {
            event(
                10,
                Event::ModelRequestPrepared {
                    model: ModelRef::new("fixture", name),
                },
            )
        };
        meter.observe(&prepared("saved"));
        meter.observe(&event(
            42,
            Event::AssistantReasoningDelta {
                text: "data".into(),
            },
        ));
        for index in 0..RECENT_MODELS - 1 {
            meter.observe(&prepared(&index.to_string()));
        }
        meter.observe(&prepared("saved"));
        meter.observe(&prepared("new"));
        assert_eq!(meter.totals.len(), RECENT_MODELS);
        assert!(!meter.totals.iter().any(|item| item.model.model == "0"));
        assert_eq!(meter.projection(None).unwrap().model.model, "new");
        meter.observe(&prepared("saved"));
        let sample = meter.projection(None).unwrap();
        assert_eq!((sample.ttft_ms_sum, sample.ttft_samples), (32, 1));
    }

    #[::core::prelude::v1::test]
    fn a_fallback_with_no_output_publishes_both_model_transitions_once() {
        let mut meter = Meter::default();
        let envelope = |at, event| {
            let context = EventContext::new(Uuid::nil(), Uuid::nil(), Some(Uuid::from_u128(1)));
            let mut result = EventEnvelope::new(context, at, event);
            result.timestamp_ms = at as i64;
            result
        };
        let prepare = |model| Event::ModelRequestPrepared {
            model: ModelRef::new("fixture", model),
        };
        let configured = ConfigModel {
            provider: "fixture".into(),
            name: "configured".into(),
            ..Default::default()
        };
        let now = Instant::now();
        meter.observe(&envelope(10, prepare("configured")));
        if meter.schedule() {
            assert!(meter.tick(now));
        }
        meter.observe(&envelope(
            42,
            Event::AssistantReasoningDelta {
                text: "summary".into(),
            },
        ));
        assert!(meter.schedule());
        assert!(meter.tick(now));
        let response = || Event::ModelResponseReceived {
            finish_reason: FinishReason::Stop,
        };
        meter.observe(&envelope(50, response()));
        if meter.schedule() {
            assert!(meter.tick(now));
        }

        meter.observe(&envelope(100, prepare("fallback")));
        assert_eq!(
            meter.projection(Some(&configured)).unwrap().model.model,
            "fallback"
        );
        assert!(
            meter.schedule(),
            "publish fallback without waiting for text"
        );
        assert!(!meter.schedule(), "coalesce the outstanding projection");
        assert!(meter.tick(now));

        meter.observe(&envelope(110, prepare("fallback")));
        assert!(
            !meter.schedule(),
            "same-model retry without output changes nothing"
        );
        meter.observe(&envelope(120, response()));
        assert!(
            meter.schedule(),
            "publish return to configured model without live TPS"
        );
        assert!(meter.tick(now));
        let metric = meter.projection(Some(&configured)).unwrap();
        assert_eq!(metric.model.model, "configured");
        assert_eq!((metric.ttft_ms_sum, metric.ttft_samples), (32, 1));
        assert_eq!(metric.live_tps, None);
        assert!(!meter.schedule());
    }
}
