//! Provider reads are independent of the transcript pump and history requests.
use crate::api::Api;
use proteus_contracts::{app_protocol::config::ConfigModel, contracts::ModelQuotaSnapshot};
use proteus_remote::{Quota, QuotaAmount, QuotaBucket, QuotaCredits, QuotaWindow};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

const REFRESH: Duration = Duration::from_secs(60);
const MAX_BUCKETS: usize = 32;
const MAX_WINDOWS: usize = 64;
const MAX_BYTES: usize = 16 * 1024;

// Reject the entire sample rather than hiding a binding limit in the tail.
// Neither provider diagnostics nor any of the config used for routing is public.
fn project(sample: ModelQuotaSnapshot) -> Option<Quota> {
    let label = |text: &str| text.len() <= 256 && !text.chars().any(char::is_control);
    let mut windows = 0;
    let mut reported = sample.credits.is_some();
    if sample.buckets.len() > MAX_BUCKETS
        || !sample.plan.as_deref().is_none_or(label)
        || !sample
            .credits
            .as_ref()
            .and_then(|c| c.balance.as_deref())
            .is_none_or(label)
    {
        return None;
    }
    for bucket in &sample.buckets {
        windows += bucket.windows.len();
        if windows > MAX_WINDOWS
            || !label(&bucket.id)
            || !bucket.name.as_deref().is_none_or(label)
            || bucket
                .windows
                .iter()
                .any(|w| !label(&w.id) || w.amount.as_ref().is_some_and(|a| !label(&a.unit)))
        {
            return None;
        }
        reported |= bucket.allowed.is_some()
            || bucket.limit_reached.is_some()
            || !bucket.windows.is_empty();
    }
    if !reported {
        return None;
    }
    sample.validate().ok()?;
    let quota = Quota {
        observed_at: sample.observed_at,
        plan: sample.plan,
        credits: sample.credits.map(|c| QuotaCredits {
            available: c.available,
            unlimited: c.unlimited,
            balance: c.balance,
        }),
        buckets: sample
            .buckets
            .into_iter()
            .map(|b| QuotaBucket {
                id: b.id,
                name: b.name,
                allowed: b.allowed,
                limit_reached: b.limit_reached,
                informational: b.informational,
                windows: b
                    .windows
                    .into_iter()
                    .map(|w| QuotaWindow {
                        id: w.id,
                        used_percent: w.used_percent,
                        duration_seconds: w.duration_seconds,
                        resets_at: w.resets_at,
                        amount: w.amount.map(|a| QuotaAmount {
                            used: a.used,
                            limit: a.limit,
                            unit: a.unit,
                        }),
                    })
                    .collect(),
            })
            .collect(),
    };
    crate::json_size::bounded(&quota, MAX_BYTES, "quota exceeds phone budget").ok()?;
    Some(quota)
}

struct Reading {
    key: (u64, ConfigModel),
    expires: Instant,
    value: Option<Quota>,
}

type Slot = Arc<Mutex<Option<Reading>>>;

// Reconnecting or opening a second watch on the same service must not bypass
// the 60s deadline, including on unsupported providers and failed reads.
#[derive(Default)]
pub(super) struct Cache(Mutex<VecDeque<(String, Slot)>>);

impl Cache {
    fn slot(&self, chat: &str) -> Slot {
        let mut recent = self.0.lock().unwrap();
        let entry = if let Some(i) = recent.iter().position(|(id, _)| id == chat) {
            recent.remove(i).unwrap()
        } else {
            if recent.len() >= 16 {
                // Don't evict an active viewer while other chats churn.
                if let Some(i) = recent
                    .iter()
                    .position(|(_, slot)| Arc::strong_count(slot) == 1)
                {
                    recent.remove(i);
                } else {
                    recent.pop_front();
                }
            }
            (chat.to_owned(), Slot::default())
        };
        let slot = entry.1.clone();
        recent.push_back(entry);
        slot
    }
}

fn model(api: &Api, dir: &Path) -> Option<(u64, ConfigModel)> {
    // Local view: no provider catalog discovery or model credentials.
    let config = api.local_config(dir).ok()?;
    Some((config.module_epoch, config.model?))
}

pub(super) struct Reply {
    revision: u64,
    value: Option<Quota>,
}

pub(super) struct Watch {
    refresh: mpsc::SyncSender<u64>,
    revision: u64,
}

impl Watch {
    pub(super) fn new(
        cache: &Cache,
        chat: &str,
        api: Api,
        dir: PathBuf,
    ) -> (Self, async_channel::Receiver<Reply>) {
        let slot = cache.slot(chat);
        let (refresh, requests) = mpsc::sync_channel(1);
        let (changes, replies) = async_channel::bounded(1);
        let _ = std::thread::Builder::new()
            .name("proteus-mobile-quota".into())
            .spawn(move || {
                // Wait for the first accepted session baseline. Dropping the
                // watch interrupts the deadline, even for a completely idle chat.
                let Ok(mut revision) = requests.recv() else {
                    return;
                };
                while !changes.is_closed() {
                    // A concurrent viewer may already be reading this chat.
                    // Wait interruptibly without clearing a still-visible sample.
                    let wait = if let Ok(mut cached) = slot.try_lock() {
                        let (value, wait) = read(&mut cached, &api, &dir, &changes);
                        if changes.force_send(Reply { revision, value }).is_err() {
                            break;
                        }
                        wait
                    } else {
                        Duration::from_millis(250)
                    };
                    match requests.recv_timeout(wait) {
                        Ok(next) => revision = next,
                        Err(mpsc::RecvTimeoutError::Timeout) => (),
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            });
        (
            Self {
                refresh,
                revision: 0,
            },
            replies,
        )
    }

    pub(super) fn reset(&mut self) {
        // A full channel already holds a not-yet-started read of the latest model.
        if self.refresh.try_send(self.revision + 1).is_ok() {
            self.revision += 1;
        }
    }

    pub(super) fn apply(&self, reply: Reply, current: &mut Option<Quota>) -> bool {
        if reply.revision != self.revision || *current == reply.value {
            return false;
        }
        *current = reply.value;
        true
    }
}

fn read(
    cached: &mut Option<Reading>,
    api: &Api,
    dir: &Path,
    changes: &async_channel::Sender<Reply>,
) -> (Option<Quota>, Duration) {
    let Some(key) = model(api, dir) else {
        return (None, REFRESH);
    };
    if let Some(reading) = cached.as_ref()
        && reading.key == key
        && let Some(left) = reading.expires.checked_duration_since(Instant::now())
    {
        return (reading.value.clone(), left);
    }
    if changes.is_closed() {
        return (None, REFRESH);
    }
    let value = api.model_quota(dir).ok().flatten().and_then(project);
    // A different Core client may have switched models during the GET without
    // going through our local setting notifications.
    if value.is_some() {
        if changes.is_closed() {
            return (None, REFRESH);
        }
        match model(api, dir) {
            Some(current) if current != key => return (None, Duration::from_millis(250)),
            None => return (None, REFRESH),
            _ => (),
        }
    }
    *cached = Some(Reading {
        key,
        expires: Instant::now() + REFRESH,
        value: value.clone(),
    });
    (value, REFRESH)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> ModelQuotaSnapshot {
        serde_json::from_value(json!({
            "observed_at": 1_800_000_000, "plan": "Pro",
            "notices": ["private diagnostic: /private/session"],
            "credits": {"available": true, "unlimited": false, "balance": "0.01"},
            "buckets": [{"id":"budget", "informational":true, "windows":[{
                "id":"monthly", "used_percent":125, "duration_seconds":3600,
                "resets_at":1_800_003_600, "amount":{"used":12.5,"limit":10,"unit":"USD"}
            }]}, {"id":"shared", "allowed":false, "limit_reached":true, "windows":[]}]
        }))
        .unwrap()
    }

    #[test]
    fn only_complete_provider_limits_are_exposed() {
        let mut expected = serde_json::to_value(sample()).unwrap();
        expected.as_object_mut().unwrap().remove("notices");
        let value = project(sample()).unwrap();
        assert_eq!(serde_json::to_value(&value).unwrap(), expected);
        let mut empty = sample();
        empty.buckets.clear();
        assert!(project(empty.clone()).is_some()); // Credits only.
        empty.credits = None;
        assert!(project(empty).is_none());
        let mut bad = sample();
        bad.buckets[0].windows[0].used_percent = f64::NAN;
        assert!(project(bad).is_none());
        let mut large = sample();
        large.buckets[1].name = Some("x".repeat(257));
        assert!(project(large).is_none());
        let mut large = sample();
        for i in 0..MAX_BUCKETS {
            let mut bucket = large.buckets[0].clone();
            bucket.id = format!("extra-{i}");
            large.buckets.insert(0, bucket);
        }
        assert!(project(large).is_none()); // Never lose the last, exhausted bucket.
        let mut large = sample();
        let windows = &mut large.buckets[0].windows;
        for i in 1..MAX_WINDOWS {
            let mut window = windows[0].clone();
            window.id = format!("{i:0256}");
            windows.push(window);
        }
        large.validate().unwrap();
        assert!(project(large).is_none()); // Per-label bounds alone are insufficient.
    }

    #[test]
    fn a_model_switch_retires_even_a_queued_reply() {
        let (refresh, requests) = mpsc::sync_channel(1);
        let mut watch = Watch {
            refresh,
            revision: 0,
        };
        watch.reset();
        let old = requests.try_recv().unwrap();
        watch.reset();
        watch.reset(); // coalesced while pending
        let new = requests.try_recv().unwrap();
        let reply = |revision| Reply {
            revision,
            value: project(sample()),
        };
        let mut current = None;
        assert!(!watch.apply(reply(old), &mut current));
        assert!(current.is_none());
        assert!(watch.apply(reply(new), &mut current));
        assert!(!watch.apply(reply(new), &mut current));
    }

    #[test]
    fn session_get_rechecks_the_model_and_reuses_only_fresh_results() {
        use proteus_contracts::app_protocol::config::ConfigSummary;
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let api = Api::new(
            &format!("http://{}", listener.local_addr().unwrap()),
            "synthetic",
        );
        let server = std::thread::spawn(move || {
            let config = |name: &str| {
                serde_json::to_string(&ConfigSummary {
                    model: Some(ConfigModel {
                        name: name.into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .unwrap()
            };
            let reply = |path: &str, body: String| {
                let (mut socket, _) = listener.accept().unwrap();
                let mut lines = BufReader::new(&socket).lines().map(Result::unwrap);
                let request = lines.next().unwrap();
                assert!(
                    request.starts_with(&format!("GET {path}?session_dir=synthetic ")),
                    "{request}"
                );
                let headers: Vec<_> = lines.take_while(|l| !l.is_empty()).collect();
                assert!(
                    headers
                        .iter()
                        .any(|l| l.eq_ignore_ascii_case("authorization: Bearer synthetic"))
                );
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            };
            reply("/config/local", config("a"));
            reply("/model/quota", serde_json::to_string(&sample()).unwrap());
            reply("/config/local", config("b")); // changed during lookup
            reply("/config/local", config("b"));
            reply("/model/quota", serde_json::to_string(&sample()).unwrap());
            reply("/config/local", config("b"));
            reply("/config/local", config("b")); // cache hit
            reply("/config/local", config("b"));
            reply("/model/quota", "null".into());
            reply("/config/local", config("b")); // cached unsupported
        });
        let (changes, _replies) = async_channel::bounded(1);
        let get = |cache: &mut Option<Reading>| read(cache, &api, Path::new("synthetic"), &changes);
        let mut cache = None;
        assert!(get(&mut cache).0.is_none());
        assert!(cache.is_none());
        assert_eq!(get(&mut cache), (project(sample()), REFRESH));
        assert_eq!(get(&mut cache).0, project(sample()));
        cache.as_mut().unwrap().expires = Instant::now() - REFRESH;
        assert_eq!(get(&mut cache), (None, REFRESH));
        assert!(get(&mut cache).0.is_none());
        server.join().unwrap();
    }
}
