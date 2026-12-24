use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// Borrow request data until it is serialized into the bounded writer queue.
#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum Outgoing<'a> {
    Request {
        id: u64,
        method: &'a str,
        params: &'a Value,
    },
    Notification {
        method: &'a str,
        params: &'a Value,
    },
    Result {
        id: &'a Value,
        result: &'a Value,
    },
    Error {
        id: &'a Value,
        error: &'a RpcError,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    Io(String),
    Disconnected(String),
    Protocol(String),
    Overloaded,
    TimedOut,
    Remote(RpcError),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message) => write!(f, "Codex I/O: {message}"),
            Self::Disconnected(message) => write!(f, "Codex disconnected: {message}"),
            Self::Protocol(message) => write!(f, "Codex protocol: {message}"),
            Self::Overloaded => f.write_str("Codex transport queue is full"),
            Self::TimedOut => f.write_str("Codex request timed out; outcome is unknown"),
            Self::Remote(error) => write!(f, "Codex error {}: {}", error.code, error.message),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Debug, PartialEq)]
pub enum Event {
    Notification {
        method: String,
        params: Value,
    },
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Disconnected(String),
}

pub(crate) struct Budget(Arc<AtomicUsize>);

impl Budget {
    pub(crate) fn new() -> Self {
        Self(Arc::new(AtomicUsize::new(0)))
    }
    pub(crate) fn reserve(&self, bytes: usize, limit: usize) -> Result<Permit, Error> {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                current.checked_add(bytes).filter(|total| *total <= limit)
            })
            .map_err(|_| Error::Overloaded)?;
        Ok(Permit {
            bytes,
            used: self.0.clone(),
        })
    }
}

pub(crate) struct Permit {
    bytes: usize,
    used: Arc<AtomicUsize>,
}
impl Drop for Permit {
    fn drop(&mut self) {
        self.used.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

pub(crate) struct Envelope {
    pub event: Event,
    pub _permit: Permit,
}

/// Deliberately not Clone: competing consumers would steal each other's events.
pub struct EventReceiver(pub(crate) async_channel::Receiver<Envelope>);

impl Drop for EventReceiver {
    fn drop(&mut self) {
        // This is the only event consumer. Closing the channel alone leaves
        // unread events and byte permits alive while the client owns its sender.
        self.0.close();
        while self.0.try_recv().is_ok() {}
    }
}

impl EventReceiver {
    pub async fn recv(&self) -> Result<Event, async_channel::RecvError> {
        self.0.recv().await.map(|envelope| envelope.event)
    }
    pub fn recv_blocking(&self) -> Result<Event, async_channel::RecvError> {
        self.0.recv_blocking().map(|envelope| envelope.event)
    }
    pub fn try_recv(&self) -> Result<Event, async_channel::TryRecvError> {
        self.0.try_recv().map(|envelope| envelope.event)
    }
    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }
}

#[cfg(test)]
mod event_lifetime_tests {
    use super::*;

    #[test]
    fn dropping_the_event_consumer_releases_queued_payloads_and_budget() {
        let (sender, queue) = async_channel::bounded(2);
        let events = EventReceiver(queue);
        let budget = Budget::new();
        let bytes = 256 * 1024;
        let limit = bytes * 2;
        for _ in 0..2 {
            assert!(
                sender
                    .try_send(Envelope {
                        event: Event::Notification {
                            method: "delta".into(),
                            params: Value::String("x".repeat(bytes)),
                        },
                        _permit: budget.reserve(bytes, limit).unwrap(),
                    })
                    .is_ok()
            );
        }
        assert_eq!(sender.len(), 2);
        drop(events);
        assert!(sender.is_closed());
        assert_eq!(sender.len(), 0);
        assert!(budget.reserve(limit, limit).is_ok());
    }
}

#[cfg(test)]
mod outgoing_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn borrowed_frames_keep_original_json_values_and_byte_budgets() {
        let params = json!({"z": ["русский", null, {"x":"x".repeat(32_768)}], "a": false});
        let id = json!("opaque/β");
        for error in [
            RpcError {
                code: -123,
                message: "message".into(),
                data: None,
            },
            RpcError {
                code: -123,
                message: "message".into(),
                data: Some(params.clone()),
            },
        ] {
            for (frame, old) in [
                (
                    Outgoing::Request {
                        id: 9,
                        method: "echo",
                        params: &params,
                    },
                    json!({"id":9,"method":"echo","params":params}),
                ),
                (
                    Outgoing::Notification {
                        method: "notify",
                        params: &params,
                    },
                    json!({"method":"notify","params":params}),
                ),
                (
                    Outgoing::Result {
                        id: &id,
                        result: &params,
                    },
                    json!({"id":id,"result":params}),
                ),
                (
                    Outgoing::Error {
                        id: &id,
                        error: &error,
                    },
                    json!({"id":id,"error":error}),
                ),
            ] {
                let bytes = serde_json::to_vec(&frame).unwrap();
                assert_eq!(bytes.len(), serde_json::to_vec(&old).unwrap().len());
                assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), old);
            }
        }
    }
}
