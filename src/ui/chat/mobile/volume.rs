//! Project only the bounded, numeric `/usage/summary` response. Never transfer
//! the request ledger or derive a session total from the mobile history window.
use crate::api::Api;
use proteus_remote::{CacheStats, TurnInfo};
use serde::Deserialize;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Deserialize)]
struct Average {
    sum: f64,
    n: u64,
}

impl Average {
    fn ratio(&self) -> Option<f64> {
        (self.n != 0 && self.sum >= 0. && self.sum <= self.n as f64)
            .then(|| self.sum / self.n as f64)
    }
}

#[derive(Deserialize)]
struct Summary {
    requests: u64,
    input: Option<u64>,
    output: Option<u64>,
    cache_input: u64,
    cache_hits: u64,
    cache_unmeasured: u64,
    mean: Average,
    recent: Average,
    last: Option<f64>,
}

pub(super) type Volume = (TurnInfo, CacheStats);

impl Summary {
    fn volume(self) -> Option<Volume> {
        if self.cache_hits > self.cache_input || self.cache_input > self.input.unwrap_or(0) {
            return None;
        }
        Some((
            TurnInfo {
                input_tokens: self.input,
                cached_input_tokens: (self.cache_input > 0).then_some(self.cache_hits),
                output_tokens: self.output,
                tps: None,
                model: String::new(),
            },
            CacheStats {
                requests: self.requests,
                input: self.cache_input,
                hits: self.cache_hits,
                unmeasured: self.cache_unmeasured,
                mean: self.mean.ratio(),
                recent: self.recent.ratio(),
                last: self.last.filter(|n| (0.0..=1.).contains(n)),
            },
        ))
    }
}

// Coalesce live updates outside rendering, context/history requests and the
// event pump. Unsupported hosts are never retried using the unbounded /usage.
pub(super) fn watch(
    api: Api,
    dir: PathBuf,
) -> (async_channel::Sender<()>, async_channel::Receiver<Volume>) {
    let (tx, rx) = async_channel::bounded(1);
    let (updates, results) = async_channel::bounded(1);
    let _ = std::thread::Builder::new()
        .name("proteus-mobile-volume".into())
        .spawn(move || {
            let mut due = Instant::now();
            while rx.recv_blocking().is_ok() {
                if let Some(delay) = due.checked_duration_since(Instant::now()) {
                    std::thread::sleep(delay);
                    let _ = rx.try_recv();
                }
                if rx.is_closed() {
                    break;
                }
                let value = api
                    .usage_summary::<Summary>(&dir)
                    .ok()
                    .and_then(Summary::volume);
                due = Instant::now() + Duration::from_secs(if value.is_some() { 1 } else { 10 });
                if let Some(volume) = value
                    && updates.send_blocking(volume).is_err()
                {
                    break;
                }
            }
        });
    (tx, results)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn volume_uses_measured_cache_denominator_not_all_input() {
        let mut sample = serde_json::json!({"requests":3,"input":1000,"output":100,"cache_input":200,
            "cache_hits":150,"cache_unmeasured":1,"recent":{"sum":1.2,"n":2},"mean":{"sum":0.,"n":0},
            "last":0.8,"groups":[{"model":"redacted"}]});
        let read = |v| serde_json::from_value::<Summary>(v).unwrap().volume();
        let (totals, cache) = read(sample.clone()).unwrap();
        assert_eq!(
            (totals.input_tokens, cache.input, cache.hits),
            (Some(1000), 200, 150)
        );
        assert_eq!(
            (cache.recent, cache.mean, cache.unmeasured),
            (Some(0.6), None, 1)
        );
        assert!(totals.model.is_empty());
        sample["cache_hits"] = 201.into();
        assert!(read(sample).is_none());
    }
}
