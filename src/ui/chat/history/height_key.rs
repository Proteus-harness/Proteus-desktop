//! Persisted geometry follows the saved conversation, not a runtime incarnation.
use crate::ui::chat::{
    Session,
    scroller::{HeightCacheKey, height_hash},
};
use proteus_contracts::app_protocol::AppTranscriptCursor;
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub(super) fn key(session: &Session, cursor: &AppTranscriptCursor) -> Option<HeightCacheKey> {
    // No reusable height in this cursor: the last archived row still depends
    // on its mutable successor. Keep measuring locally without binding disk.
    if cursor.before <= 1 {
        return None;
    }
    let id = session.durable_id()?;
    Some(HeightCacheKey {
        identity: session
            .key
            .with_tab_id_parts(|prefix, value| identity_hash(prefix, value, id)),
        revision: height_hash(&cursor.revision),
        layout: [0; 32],
        // The cursor owns the archived prefix; its last row also depends on
        // the mutable successor's group/footer. Runtime roots may be absent
        // on idle reopen and are recreated by Core when execution resumes.
        prefix: cursor.before.saturating_sub(1),
        base: cursor.base.as_ref().map(|base| {
            (
                height_hash(&base.revision),
                base.common_prefix.saturating_sub(1),
            )
        }),
    })
}

/// Hash the existing persisted preimage without joining it on the heap.
fn identity_hash(prefix: &str, value: &str, id: Uuid) -> [u8; 32] {
    let mut hash = Sha256::new();
    let mut uuid = [0; uuid::fmt::Hyphenated::LENGTH];
    hash.update(prefix.as_bytes());
    hash.update(value.as_bytes());
    hash.update(b":");
    hash.update(id.hyphenated().encode_lower(&mut uuid).as_bytes());
    hash.finalize().into()
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    #[test]
    fn geometry_identity_keeps_the_legacy_formatted_preimage() {
        for (prefix, value) in [
            ("chat:", "/synthetic/ё"),
            ("codex:", "opaque:child"),
            ("", ""),
            ("chat:", "\n"),
        ] {
            let tab_id = format!("{prefix}{value}");
            for id in [Uuid::nil(), Uuid::max(), Uuid::from_u128(0xabcdef)] {
                assert_eq!(
                    identity_hash(prefix, value, id),
                    height_hash(format!("{tab_id}:{id}"))
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::chat::history::History;
    use proteus_contracts::app_protocol::{AppServerEvent, AppSessionSnapshot};
    use uuid::Uuid;

    #[test]
    fn idle_reopen_and_new_runtime_roots_share_the_saved_session_geometry() {
        let mut session = Session::new("/synthetic/saved-chat".into());
        let mut history = History::default();
        let cursor = AppTranscriptCursor {
            revision: "canonical".into(),
            before: 550,
            base: None,
        };
        assert!(
            key(&session, &cursor).is_none(),
            "unidentified chats cannot share disk geometry"
        );
        let snapshot = |id, stream: &str, root| AppSessionSnapshot {
            session_id: id,
            stream_id: stream.into(),
            seq: 0,
            root_thread_id: root,
            transcript: vec![],
            history: Some(cursor.clone()),
            execution: Default::default(),
        };
        let deliver = |session: &mut Session, history: &mut History, snapshot| {
            let event = AppServerEvent::SessionSnapshot {
                snapshot: Box::new(snapshot),
            };
            let previous = session
                .cursor
                .accept_with_previous(&event)
                .expect("accepted baseline");
            let AppServerEvent::SessionSnapshot { snapshot } = event else {
                unreachable!()
            };
            session.apply_snapshot(*snapshot, previous, history);
        };
        let id = Uuid::from_u128(1);
        // Actual Core idle restore: the progress projector has no root yet.
        deliver(
            &mut session,
            &mut history,
            snapshot(id, "first-process", None),
        );
        for before in [0, 1, 2] {
            let cursor = AppTranscriptCursor {
                before,
                ..cursor.clone()
            };
            assert_eq!(
                key(&session, &cursor).map(|key| key.prefix),
                (before > 1).then(|| before - 1),
            );
        }
        let saved = key(&session, history.cursor.as_ref().unwrap())
            .expect("idle restored chat must connect its persisted geometry");
        session.cursor.begin_connection();
        deliver(
            &mut session,
            &mut history,
            snapshot(id, "second-process", None),
        );
        assert_eq!(
            key(&session, history.cursor.as_ref().unwrap()),
            Some(saved.clone())
        );
        deliver(
            &mut session,
            &mut history,
            AppSessionSnapshot {
                seq: 1,
                ..snapshot(id, "second-process", Some(Uuid::from_u128(10)))
            },
        );
        assert_eq!(
            key(&session, history.cursor.as_ref().unwrap()),
            Some(saved.clone())
        );
        session.cursor.begin_connection();
        deliver(
            &mut session,
            &mut history,
            snapshot(id, "third-process", Some(Uuid::from_u128(20))),
        );
        assert_eq!(
            key(&session, history.cursor.as_ref().unwrap()),
            Some(saved.clone())
        );
        session.cursor.begin_connection();
        deliver(
            &mut session,
            &mut history,
            snapshot(Uuid::from_u128(2), "third-process", None),
        );
        assert_ne!(
            key(&session, history.cursor.as_ref().unwrap())
                .unwrap()
                .identity,
            saved.identity
        );
    }
}
