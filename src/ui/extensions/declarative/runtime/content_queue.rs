//! One in-flight render and one replaceable latest source. The
//! caller owns the latest payload; this gate never retains obsolete text.

use std::path::PathBuf;

struct Inflight {
    revision: Option<u64>,
    request: Option<(String, Option<PathBuf>)>,
}

#[derive(Default)]
pub(super) struct ContentQueue {
    inflight: Option<Inflight>,
    pending: bool,
    source_line_start: Option<u64>,
}

impl ContentQueue {
    /// Materialize an owned wire payload only for an admitted request. The
    /// caller keeps its shared latest snapshot when an intermediate edit waits.
    pub(super) fn begin_with<T>(
        &mut self,
        revision: Option<u64>,
        materialize: impl FnOnce() -> T,
    ) -> Option<T> {
        self.begin(revision).then(materialize)
    }

    fn begin(&mut self, revision: Option<u64>) -> bool {
        if self.inflight.is_some() {
            self.pending = true;
            return false;
        }
        self.inflight = Some(Inflight {
            revision,
            request: None,
        });
        true
    }
    /// Own the session and generate the id and payload only after admission.
    /// The captured session identifies completion even after a rehost.
    pub(super) fn begin_tracked_with<T>(
        &mut self,
        revision: Option<u64>,
        session: &Option<PathBuf>,
        materialize: impl FnOnce() -> (String, T),
    ) -> Option<(String, T)> {
        if !self.begin(revision) {
            return None;
        }
        let (id, payload) = materialize();
        self.inflight.as_mut().expect("admitted render").request =
            Some((id.clone(), session.clone()));
        Some((id, payload))
    }
    /// Compatibility fallback for peers without the optional contract. A
    /// source revision cannot distinguish same-source unsolicited renders.
    pub(super) fn finish(&mut self, reply: Option<u64>, latest: Option<u64>) -> bool {
        if !self
            .inflight
            .as_ref()
            .is_some_and(|active| active.request.is_none() && active.revision == reply)
        {
            return false;
        }
        self.inflight = None;
        std::mem::take(&mut self.pending) || latest != reply
    }
    pub(super) fn matches_request(&self, id: &str, session: &Option<PathBuf>) -> bool {
        self.inflight
            .as_ref()
            .and_then(|active| active.request.as_ref())
            .is_some_and(|(expected, captured_session)| {
                expected == id && captured_session == session
            })
    }
    pub(super) fn matches_output(
        &self,
        id: &str,
        session: &Option<PathBuf>,
        revision: Option<u64>,
    ) -> bool {
        self.matches_request(id, session)
            && self
                .inflight
                .as_ref()
                .is_some_and(|active| active.revision == revision)
    }

    pub(super) fn replace_source_line(&mut self, revision: Option<u64>) {
        self.source_line_start = revision;
    }

    pub(super) fn allows_intermediate(
        &self,
        id: &str,
        session: &Option<PathBuf>,
        revision: Option<u64>,
        latest: Option<u64>,
    ) -> bool {
        let (Some(revision), Some(latest)) = (revision, latest) else {
            return false;
        };
        self.matches_output(id, session, Some(revision))
            && revision < latest
            && self.source_line_start.is_none_or(|first| revision >= first)
    }

    pub(super) fn finish_request(
        &mut self,
        id: &str,
        session: &Option<PathBuf>,
        latest: Option<u64>,
    ) -> bool {
        if !self.matches_request(id, session) {
            return false;
        }
        let active = self.inflight.take().expect("matched render");
        std::mem::take(&mut self.pending) || latest != active.revision
    }
    pub(super) fn reset(&mut self) {
        self.inflight = None;
        self.pending = false;
    }
}

#[cfg(test)]
mod tests {
    use super::ContentQueue;
    use crate::declarative::protocol::Content;
    use std::{cell::Cell, sync::Arc};

    #[test]
    fn tracked_results_can_advance_only_the_same_append_line() {
        let mut queue = ContentQueue::default();
        let session = Some("/current".into());
        assert!(
            queue
                .begin_tracked_with(Some(1), &session, || ("one".into(), ()))
                .is_some()
        );
        assert!(queue.allows_intermediate("one", &session, Some(1), Some(2)));
        assert!(!queue.allows_intermediate("one", &session, Some(0), Some(2)));
        assert!(!queue.allows_intermediate("one", &Some("/old".into()), Some(1), Some(2)));
        queue.replace_source_line(Some(2));
        assert!(!queue.allows_intermediate("one", &session, Some(1), Some(2)));
        assert!(queue.finish_request("one", &session, Some(2)));
        assert!(
            queue
                .begin_tracked_with(Some(2), &session, || ("two".into(), ()))
                .is_some()
        );
        assert!(queue.allows_intermediate("two", &session, Some(2), Some(3)));
        queue.reset();
        assert!(!queue.allows_intermediate("two", &session, Some(2), Some(3)));
    }

    #[test]
    fn unsolicited_roots_and_duplicate_done_cannot_release_a_tracked_request() {
        let mut queue = ContentQueue::default();
        let session = Some("/original".into());
        assert_eq!(
            queue.begin_tracked_with(Some(7), &session, || ("A".into(), ())),
            Some(("A".into(), ()))
        );
        assert!(
            queue
                .begin_tracked_with::<()>(Some(7), &session, || panic!(
                    "coalesced request was materialized"
                ))
                .is_none()
        );
        assert!(
            !queue.finish(Some(7), Some(7)),
            "same-source unsolicited View must not ack A"
        );
        assert!(!queue.finish_request("other", &session, Some(7)));
        assert!(!queue.finish_request("A", &Some("/foreign".into()), Some(7)));
        assert!(queue.matches_request("A", &session));
        assert!(queue.finish_request("A", &session, Some(7)));
        assert!(
            queue
                .begin_tracked_with(Some(7), &session, || ("B".into(), ()))
                .is_some()
        );
        assert!(
            !queue.finish_request("A", &session, Some(7)),
            "duplicate Done must not ack B"
        );
        assert!(queue.matches_request("B", &session));
        assert!(!queue.finish_request("B", &session, Some(7)));
        assert!(!queue.matches_request("B", &session));
    }

    #[test]
    fn completion_drains_captured_session_after_rehost_but_not_after_reset() {
        let mut queue = ContentQueue::default();
        let old_session = Some("/old".into());
        let mut current_session = old_session.clone();
        assert!(
            queue
                .begin_tracked_with(Some(1), &current_session, || ("old-process".into(), ()))
                .is_some()
        );
        current_session = Some("/new".into());
        assert!(
            queue
                .begin_tracked_with::<()>(Some(2), &current_session, || panic!("busy"))
                .is_none()
        );
        assert!(!queue.finish_request("old-process", &current_session, Some(2)));
        assert!(queue.finish_request("old-process", &old_session, Some(2)));
        assert!(
            queue
                .begin_tracked_with(Some(2), &current_session, || ("before-close".into(), ()))
                .is_some()
        );
        queue.reset();
        assert!(!queue.finish_request("before-close", &current_session, Some(2)));
        assert!(
            queue
                .begin_tracked_with(Some(2), &current_session, || ("new-process".into(), ()))
                .is_some()
        );
        assert!(!queue.finish_request("before-close", &current_session, Some(2)));
        assert!(queue.matches_request("new-process", &current_session));
    }

    #[test]
    fn tracked_requests_materialize_only_the_first_and_latest_source() {
        let mut queue = ContentQueue::default();
        let count = Cell::new(0);
        for revision in 1..=1000 {
            let result = queue.begin_tracked_with(Some(revision), &None, || {
                count.set(count.get() + 1);
                (format!("request-{revision}"), revision)
            });
            assert_eq!(result.is_some(), revision == 1);
        }
        assert_eq!(count.get(), 1);
        assert!(queue.finish_request("request-1", &None, Some(1000)));
        assert_eq!(
            queue.begin_tracked_with(Some(1000), &None, || ("request-1000".into(), 1000)),
            Some(("request-1000".into(), 1000))
        );
        assert!(!queue.finish_request("request-1000", &None, Some(1000)));
    }

    fn snapshot(revision: u64) -> Arc<Content> {
        Arc::new(Content {
            language: "fixture".into(),
            source: format!("revision {revision}\n{}", "αβ😀\n".repeat(1024)).into(),
            context: serde_json::json!({"custom": "preserved"}).into(),
            source_revision: Some(revision),
        })
    }

    #[test]
    fn coalesced_sources_are_shared_and_only_admitted_payloads_are_materialized() {
        let mut queue = ContentQueue::default();
        let materializations = Cell::new(0);
        let materialize = |source: &Content| {
            materializations.set(materializations.get() + 1);
            source.clone()
        };
        let mut latest = snapshot(1);
        let first = queue
            .begin_with(latest.source_revision, || materialize(&latest))
            .unwrap();
        assert_eq!(first, *latest);

        for revision in 2..=300 {
            let obsolete = Arc::downgrade(&latest);
            latest = snapshot(revision);
            assert!(obsolete.upgrade().is_none(), "obsolete source was retained");
            let shell = Arc::clone(&latest);
            assert!(Arc::ptr_eq(&shell, &latest));
            assert!(
                queue
                    .begin_with(latest.source_revision, || materialize(&latest))
                    .is_none()
            );
        }
        assert_eq!(materializations.get(), 1);
        assert!(!queue.finish(Some(0), latest.source_revision));
        assert!(queue.finish(first.source_revision, latest.source_revision));
        let final_payload = queue
            .begin_with(latest.source_revision, || materialize(&latest))
            .unwrap();
        assert_eq!(final_payload, *latest);
        assert_eq!(final_payload.source_revision, Some(300));
        assert_eq!(materializations.get(), 2);
        assert!(!queue.finish(first.source_revision, latest.source_revision));
        assert!(!queue.finish(final_payload.source_revision, latest.source_revision));
    }

    #[test]
    fn reset_admits_the_retained_latest_source_and_drops_pending_work() {
        let mut queue = ContentQueue::default();
        let first = snapshot(1);
        assert!(
            queue
                .begin_with(first.source_revision, || first.as_ref().clone())
                .is_some()
        );
        let latest = snapshot(2);
        assert!(
            queue
                .begin_with(latest.source_revision, || panic!(
                    "busy queue materialized source"
                ))
                .is_none()
        );
        queue.reset();
        let restarted = queue
            .begin_with(latest.source_revision, || latest.as_ref().clone())
            .unwrap();
        assert_eq!(restarted, *latest);
        assert!(!queue.finish(first.source_revision, latest.source_revision));
        assert!(!queue.finish(restarted.source_revision, latest.source_revision));
    }

    #[test]
    fn absent_payload_is_an_admitted_request_not_a_busy_queue() {
        let mut queue = ContentQueue::default();
        assert_eq!(queue.begin_with(None, || None::<Content>), Some(None));
        assert!(queue.begin_with(None, || None::<Content>).is_none());
        assert!(queue.finish(None, None));
        assert_eq!(queue.begin_with(None, || None::<Content>), Some(None));
        assert!(!queue.finish(None, None));
    }

    #[test]
    fn slow_render_coalesces_hundreds_of_edits_to_the_latest_source() {
        let mut queue = ContentQueue::default();
        assert!(queue.begin(Some(1)));
        let mut latest = 1;
        for revision in 2..=300 {
            latest = revision;
            assert!(!queue.begin(Some(revision)));
        }
        assert!(queue.finish(Some(1), Some(latest)));
        assert!(queue.begin(Some(latest)));
        assert!(
            !queue.finish(Some(1), Some(latest)),
            "old reply cannot release revision 300"
        );
        assert!(!queue.begin(Some(301)));
        assert!(queue.finish(Some(300), Some(301)));
        assert!(queue.begin(Some(301)));
    }
    #[test]
    fn declined_or_restarted_source_does_not_block_the_next_render() {
        let mut queue = ContentQueue::default();
        assert!(queue.begin(None));
        assert!(queue.finish(None, Some(2)));
        assert!(queue.begin(Some(2)));
        queue.reset();
        assert!(queue.begin(Some(3)));
    }

    #[test]
    fn invalidation_coalesces_without_a_source_revision_change_or_queue_reset() {
        let mut queue = ContentQueue::default();
        assert!(queue.begin(Some(7)));
        for _ in 0..100 {
            assert!(!queue.begin(Some(7)));
        }
        assert!(!queue.finish(Some(6), Some(7)));
        assert!(
            queue.finish(Some(7), Some(7)),
            "settings invalidation must refresh even when the source is unchanged"
        );
        assert!(queue.begin(Some(7)));
        assert!(!queue.finish(Some(7), Some(7)));

        assert!(queue.begin(Some(7)));
        assert!(!queue.begin(Some(8)));
        assert!(!queue.begin(Some(8)));
        assert!(queue.finish(Some(7), Some(8)));
        assert!(queue.begin(Some(8)));
        assert!(!queue.finish(Some(8), Some(8)));
    }
}
