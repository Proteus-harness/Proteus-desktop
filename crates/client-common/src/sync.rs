//! Session stream ordering, independent of transport and UI framework.
use proteus_contracts::{app_protocol::AppServerEvent, domain::SessionId};

use super::stream_revision::StreamRevision;

#[derive(Debug, Default)]
enum Phase {
    #[default]
    Opening,
    Live,
    Lagged,
}

/// How an accepted snapshot relates to the last admitted one, even across a reconnect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PreviousSnapshot {
    pub same_session: bool,
    pub same_stream: bool,
}

#[derive(Debug, Default)]
pub struct SessionCursor {
    revision: Option<StreamRevision<SessionId>>,
    phase: Phase,
}

impl SessionCursor {
    pub fn begin_connection(&mut self) {
        self.phase = Phase::Opening;
    }

    /// The last admitted durable identity, also while waiting for a new baseline.
    pub fn session_id(&self) -> Option<SessionId> {
        self.revision.as_ref().map(|revision| revision.session)
    }

    /// A connection or lag must establish a complete baseline before deltas.
    /// Pending has its own revision; activity may address background sessions.
    pub fn accept(&mut self, event: &AppServerEvent) -> bool {
        self.accept_with_previous(event).is_some()
    }

    /// Also returns the prior relation for an accepted snapshot.
    /// Other admitted events do not carry a prior snapshot relation.
    pub fn accept_with_previous(&mut self, event: &AppServerEvent) -> Option<PreviousSnapshot> {
        let accepted = match event {
            AppServerEvent::SessionSnapshot { snapshot } => {
                let previous =
                    self.revision
                        .as_ref()
                        .map_or(PreviousSnapshot::default(), |revision| {
                            let same_session = revision.session == snapshot.session_id;
                            PreviousSnapshot {
                                same_session,
                                same_stream: same_session && revision.stream == snapshot.stream_id,
                            }
                        });
                let opening = matches!(self.phase, Phase::Opening);
                if previous.same_stream {
                    // One identity comparison supplies both the relation and the gate.
                    // Reopening the same stream can rebase its sequence without
                    // recreating the owned stream identifier.
                    let current = self.revision.as_mut().expect("same stream has a revision");
                    if !current.advance(snapshot.seq, opening, matches!(self.phase, Phase::Lagged))
                    {
                        return None;
                    }
                } else {
                    if !opening && self.revision.is_some() {
                        return None;
                    }
                    self.revision = Some(StreamRevision::new(
                        snapshot.session_id,
                        snapshot.stream_id.clone(),
                        snapshot.seq,
                    ));
                }
                self.phase = Phase::Live;
                return Some(previous);
            }
            AppServerEvent::EventStreamLagged { .. } => {
                // Lag before the first baseline must not pin the previous connection.
                if matches!(self.phase, Phase::Live) {
                    self.phase = Phase::Lagged;
                }
                true
            }
            AppServerEvent::PendingRequestsUpdated { .. }
            | AppServerEvent::SessionActivityUpdated { .. }
            | AppServerEvent::SessionCatalogUpdated
            | AppServerEvent::Error { .. }
            | AppServerEvent::Shutdown => true,
            AppServerEvent::Runtime { envelope } => {
                matches!(self.phase, Phase::Live) && self.session_id() == Some(envelope.session_id)
            }
            _ => matches!(self.phase, Phase::Live),
        };
        accepted.then_some(PreviousSnapshot::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_contracts::{app_protocol::AppSessionSnapshot, domain::new_session_id};

    #[test]
    fn same_stream_reconnect_reuses_id_and_allows_a_lower_baseline() {
        let session_id = new_session_id();
        let snapshot = |seq| AppServerEvent::SessionSnapshot {
            snapshot: Box::new(AppSessionSnapshot {
                history: None,
                session_id,
                stream_id: "persistent-stream".into(),
                seq,
                root_thread_id: None,
                transcript: vec![],
                execution: Default::default(),
            }),
        };
        let mut cursor = SessionCursor::default();
        assert!(cursor.accept(&snapshot(90)));
        let stream = &mut cursor.revision.as_mut().unwrap().stream;
        stream.reserve(4096);
        let identity = (stream.as_ptr(), stream.capacity());
        assert!(!cursor.accept(&snapshot(2)));
        cursor.begin_connection();
        assert_eq!(
            cursor.accept_with_previous(&snapshot(2)),
            Some(PreviousSnapshot {
                same_session: true,
                same_stream: true,
            }),
        );
        let stream = &cursor.revision.as_ref().unwrap().stream;
        assert_eq!((stream.as_ptr(), stream.capacity()), identity);
        assert!(!cursor.accept(&snapshot(2)));
        assert!(cursor.accept(&snapshot(3)));
    }

    #[test]
    fn reconnect_and_lag_require_a_current_baseline() {
        let session_id = new_session_id();
        let snapshot = |stream: &str, seq| AppServerEvent::SessionSnapshot {
            snapshot: Box::new(AppSessionSnapshot {
                history: None,
                session_id,
                stream_id: stream.into(),
                seq,
                root_thread_id: None,
                transcript: vec![],
                execution: Default::default(),
            }),
        };
        let delta = AppServerEvent::UserMessageSubmitted {
            images: Vec::new(),
            text: "hello".into(),
        };
        let mut cursor = SessionCursor::default();
        cursor.begin_connection();
        assert!(!cursor.accept(&delta));
        assert!(cursor.accept(&snapshot("first", 3)));
        assert!(cursor.accept(&delta));
        let foreign = AppServerEvent::Runtime {
            envelope: Box::new(proteus_contracts::domain::EventEnvelope::new(
                proteus_contracts::domain::EventContext::new(
                    new_session_id(),
                    proteus_contracts::domain::new_thread_id(),
                    None,
                ),
                0,
                proteus_contracts::domain::Event::AssistantReasoningDelta {
                    text: "foreign".into(),
                },
            )),
        };
        assert!(!cursor.accept(&foreign));
        assert!(!cursor.accept(&snapshot("first", 3)));
        assert!(!cursor.accept(&snapshot("foreign", 4)));
        assert!(cursor.accept(&AppServerEvent::EventStreamLagged { count: 2 }));
        assert!(!cursor.accept(&delta));
        assert!(!cursor.accept(&snapshot("first", 2)));
        assert!(cursor.accept(&snapshot("first", 6)));
        assert!(cursor.accept(&delta));
        // Background activity can lag without changing this session's seq.
        // Its replacement baseline must still release the delta gate.
        assert!(cursor.accept(&AppServerEvent::EventStreamLagged { count: 1 }));
        assert!(cursor.accept(&snapshot("first", 6)));
        assert!(cursor.accept(&delta));
        cursor.begin_connection();
        assert!(!cursor.accept(&delta));
        assert!(cursor.accept(&snapshot("restarted", 0)));
        assert!(cursor.accept(&delta));
    }
}
