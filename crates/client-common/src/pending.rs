//! Ordering of complete pending snapshots, independent of a UI framework.

use proteus_contracts::domain::SessionId;

use super::stream_revision::StreamRevision;

#[derive(Debug, Default)]
pub struct PendingCursor {
    revision: Option<StreamRevision<SessionId>>,
}

impl PendingCursor {
    /// A reopened SSE connection must establish its own pending baseline.
    pub fn begin_connection(&mut self) {
        self.revision = None;
    }

    /// The initial stream snapshot establishes the live session incarnation.
    /// Subsequent complete snapshots may skip revisions, but never go back.
    pub fn accept_stream(&mut self, session: &SessionId, stream: &str, seq: u64) -> bool {
        StreamRevision::accept(&mut self.revision, session, stream, seq, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_events_cannot_restore_removed_pending_items() {
        let mut cursor = PendingCursor::default();
        let session = SessionId::from_u128(1);
        cursor.begin_connection();
        assert!(cursor.accept_stream(&session, "live", 4));
        assert!(cursor.accept_stream(&session, "live", 7));
        assert!(!cursor.accept_stream(&session, "live", 5));
        assert!(!cursor.accept_stream(&session, "live", 7));
        assert!(cursor.accept_stream(&session, "live", 9));
        assert!(!cursor.accept_stream(&session, "live", 8));
        assert!(cursor.accept_stream(&session, "live", 10));
    }

    #[test]
    fn reconnect_accepts_a_restarted_session_only_after_opening_a_new_stream() {
        let mut cursor = PendingCursor::default();
        let a = SessionId::from_u128(1);
        let b = SessionId::from_u128(2);
        cursor.begin_connection();
        assert!(cursor.accept_stream(&a, "old", 90));
        cursor.begin_connection();
        assert!(cursor.accept_stream(&a, "new", 0));
        assert!(!cursor.accept_stream(&a, "old", 93));
        assert!(!cursor.accept_stream(&b, "new", 1));
        assert!(cursor.accept_stream(&a, "new", 1));
        cursor.begin_connection();
        assert!(cursor.accept_stream(&b, "other", 0));
    }
}
