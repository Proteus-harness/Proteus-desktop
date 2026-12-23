//! The incarnation is fixed by the first complete snapshot of a connection.
use std::borrow::Borrow;

#[derive(Debug)]
pub(super) struct StreamRevision<S> {
    pub(super) session: S,
    pub(super) stream: String,
    seq: u64,
}

impl<S> StreamRevision<S> {
    pub(super) fn new(session: S, stream: String, seq: u64) -> Self {
        Self {
            session,
            stream,
            seq,
        }
    }

    /// Reopening can accept an earlier baseline, but only after the caller
    /// establishes that this is the same session and stream.
    pub(super) fn advance(&mut self, seq: u64, reopening: bool, allow_equal: bool) -> bool {
        if !reopening && (seq < self.seq || (seq == self.seq && !allow_equal)) {
            return false;
        }
        self.seq = seq;
        true
    }

    pub(super) fn accept<T>(
        cursor: &mut Option<Self>,
        session: &T,
        stream: &str,
        seq: u64,
        allow_equal: bool,
    ) -> bool
    where
        S: Borrow<T>,
        T: Eq + ToOwned<Owned = S> + ?Sized,
    {
        if let Some(current) = cursor {
            current.session.borrow() == session
                && current.stream == stream
                && current.advance(seq, false, allow_equal)
        } else {
            *cursor = Some(Self::new(session.to_owned(), stream.to_owned(), seq));
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepted_updates_keep_owned_ids_and_distinguish_equal_baseline() {
        let mut cursor: Option<StreamRevision<String>> = None;
        assert!(StreamRevision::accept(
            &mut cursor,
            "session",
            "stream",
            1,
            false
        ));
        let first = cursor.as_ref().unwrap();
        let ids = (first.session.as_ptr(), first.stream.as_ptr());
        assert!(!StreamRevision::accept(
            &mut cursor,
            "session",
            "stream",
            1,
            false
        ));
        assert!(StreamRevision::accept(
            &mut cursor,
            "session",
            "stream",
            1,
            true
        ));
        assert!(!StreamRevision::accept(
            &mut cursor,
            "session",
            "other",
            8,
            true
        ));
        assert!(!StreamRevision::accept(
            &mut cursor,
            "session",
            "stream",
            0,
            true
        ));
        assert!(StreamRevision::accept(
            &mut cursor,
            "session",
            "stream",
            8,
            false
        ));
        let latest = cursor.as_ref().unwrap();
        assert_eq!((latest.session.as_ptr(), latest.stream.as_ptr()), ids);
        assert_eq!(latest.seq, 8);
    }
}
