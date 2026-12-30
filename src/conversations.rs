//! Summary-only conversations shared by driver-specific transports and UI.
//! A Codex thread is never represented as a fabricated Core directory or UUID.

use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::Arc;

use proteus_contracts::app_protocol::{AppSessionActivity, AppSessionSummary};
use proteus_tabs::ChatKey;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    #[default]
    Proteus,
    Codex,
}

impl AgentKind {
    pub fn for_key(key: &ChatKey) -> Self {
        match key {
            ChatKey::Proteus(_) => Self::Proteus,
            ChatKey::Codex(_) => Self::Codex,
        }
    }
}

pub fn from_codex(summary: &crate::agents::codex::Summary) -> ConversationSummary {
    codex_summary(
        summary.id.clone(),
        summary.parent_thread_id.clone(),
        summary.cwd.clone(),
        summary.updated_at,
        (!summary.title.is_empty()).then(|| summary.title.clone()),
    )
}

pub fn from_codex_owned(summary: crate::agents::codex::Summary) -> ConversationSummary {
    fn tight(text: String) -> String {
        if text.capacity() == text.len() {
            text
        } else {
            text.clone()
        }
    }

    let cwd = if summary.cwd.capacity() == summary.cwd.as_os_str().len() {
        summary.cwd
    } else {
        summary.cwd.clone()
    };
    let title = (!summary.title.is_empty()).then(|| tight(summary.title));
    codex_summary(
        tight(summary.id),
        summary.parent_thread_id.map(tight),
        cwd,
        summary.updated_at,
        title,
    )
}

fn codex_summary(
    id: String,
    parent_thread_id: Option<String>,
    cwd: PathBuf,
    updated_at: i64,
    title: Option<String>,
) -> ConversationSummary {
    ConversationSummary {
        key: ChatKey::Codex(id),
        proteus_session_id: None,
        parent: parent_thread_id.map(ChatKey::Codex),
        workspace_path: cwd,
        message_count: 0,
        updated_at_ms: u64::try_from(updated_at)
            .ok()
            .map(|value| value.saturating_mul(1000)),
        preview: title,
        activity: None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationSummary {
    pub key: ChatKey,
    /// Durable server identity, retained without copying the directory in `key`.
    pub proteus_session_id: Option<uuid::Uuid>,
    pub parent: Option<ChatKey>,
    pub workspace_path: PathBuf,
    pub message_count: usize,
    pub updated_at_ms: Option<u64>,
    pub preview: Option<String>,
    pub activity: Option<AppSessionActivity>,
}

/// A detached window initially sees the same immutable catalog. A later
/// update to either window must not change the other window's snapshot.
#[derive(Clone, Default)]
pub(crate) struct CatalogRows(Arc<Vec<ConversationSummary>>);

impl Deref for CatalogRows {
    type Target = [ConversationSummary];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<Vec<ConversationSummary>> for CatalogRows {
    fn from(rows: Vec<ConversationSummary>) -> Self {
        Self(Arc::new(rows))
    }
}

impl CatalogRows {
    pub(crate) fn make_mut(&mut self) -> &mut Vec<ConversationSummary> {
        Arc::make_mut(&mut self.0)
    }

    pub(crate) fn upsert(&mut self, summary: ConversationSummary) {
        if let Some(rows) = Arc::get_mut(&mut self.0) {
            upsert_summary(rows, summary);
        } else if let Some(index) = self.iter().position(|row| row.key == summary.key) {
            // Merely resuming a known chat may report the same metadata.
            if self[index] != summary {
                self.make_mut()[index] = summary;
            }
        } else {
            self.make_mut().push(summary);
        }
    }

    pub(crate) fn forget(&mut self, keys: &HashSet<ChatKey>) {
        if let Some(rows) = Arc::get_mut(&mut self.0) {
            rows.retain(|row| !keys.contains(&row.key));
        } else if self.iter().any(|row| keys.contains(&row.key)) {
            // Delete notices go to every window, even those without the row.
            self.0 = Arc::new(
                self.iter()
                    .filter(|row| !keys.contains(&row.key))
                    .cloned()
                    .collect(),
            );
        }
    }

    pub(crate) fn refresh_core(&mut self, incoming: Vec<AppSessionSummary>) {
        // Desktop requests newest-created first. The ordinary metadata-only
        // refresh needs no index or sort, even while many chats are running.
        if self.is_empty()
            || (self.len() == incoming.len()
                && self.iter().zip(&incoming).all(|(old, new)| {
                    matches!(&old.key, ChatKey::Proteus(dir) if dir == &new.session_dir)
                        && old.proteus_session_id == Some(new.session_id)
                }))
        {
            if self.len() >= 2048
                && let Some(rows) = Arc::get_mut(&mut self.0)
            {
                // A large private catalog can release the previous rows before mapping
                // the new owned summaries. Detached windows keep their snapshot.
                *rows = Vec::new();
                *rows = from_proteus(incoming);
            } else {
                *self = Self::from(from_proteus(incoming));
            }
            return;
        }
        let mut codex = self
            .iter()
            .enumerate()
            .filter(|(_, row)| matches!(row.key, ChatKey::Codex(_)))
            .peekable();
        let count = codex.clone().count();
        if count == self.len() && incoming.is_empty() {
            return;
        }
        // Resolve parents in server order. A reused directory with another
        // UUID is a different conversation, not an update to the old row.
        let mut native = from_proteus(incoming);
        let ranks: HashMap<_, _> = self
            .iter()
            .enumerate()
            .map(|(i, row)| ((&row.key, row.proteus_session_id), i))
            .collect();
        let rank =
            |row: &ConversationSummary| ranks.get(&(&row.key, row.proteus_session_id)).copied();
        let mut known = native.iter().filter_map(rank).peekable();
        let shared = known.peek().is_some();
        // Keep the server's insertion points, including a late-published
        // draft between existing rows. Legacy Core lists by activity: if it
        // permutes known chats, retain their slots rather than following it.
        if !known.is_sorted() {
            native.sort_by_cached_key(rank);
        }
        if count == 0 {
            *self = Self::from(native);
            return;
        }

        // Keep foreign rows anchored to the surviving native rows. Without
        // a shared anchor retain the previous foreign-first convention.
        let mut next = Vec::with_capacity(count + native.len());
        for row in native {
            let before = if shared { rank(&row) } else { Some(self.len()) };
            if let Some(i) = before {
                while let Some((_, other)) = codex.next_if(|(j, _)| *j < i) {
                    next.push(other.clone());
                }
            }
            next.push(row);
        }
        next.extend(codex.map(|(_, row)| row.clone()));
        *self = Self::from(next);
    }
}

/// Refresh metadata in place. Merely opening an existing conversation must
/// not move its sidebar row; newly discovered conversations append normally.
pub fn upsert_summary(summaries: &mut Vec<ConversationSummary>, summary: ConversationSummary) {
    if let Some(existing) = summaries.iter_mut().find(|row| row.key == summary.key) {
        *existing = summary;
    } else {
        summaries.push(summary);
    }
}

/// Merge a nonempty Codex list page, retaining the same row positions as successive
/// single upserts. Index only the incoming opaque IDs, not the entire catalog.
pub fn merge_codex_page(
    summaries: &mut Vec<ConversationSummary>,
    mut page: Vec<crate::agents::codex::Summary>,
    deleting: &HashSet<ChatKey>,
) {
    let mut pending = crate::agents::codex::last_catalog_rows(&page);
    let mut writes = Vec::with_capacity(pending.len());
    for (index, row) in summaries.iter().enumerate() {
        if let ChatKey::Codex(id) = &row.key
            && let Some(source) = pending.remove(id.as_str())
        {
            if !deleting.contains(&row.key) {
                writes.push((source, Some(index)));
            }
            if pending.is_empty() {
                break;
            }
        }
    }
    // New IDs append in first-seen order, with the last incoming value.
    for item in &page {
        if pending.is_empty() {
            break;
        }
        if let Some(source) = pending.remove(item.id.as_str()) {
            writes.push((source, None));
        }
    }
    // The lookup borrows IDs only. Move the winning rows after it is gone.
    drop(pending);
    for (source, target) in writes {
        let row = from_codex_owned(std::mem::take(&mut page[source]));
        if let Some(target) = target {
            summaries[target] = row;
        } else if !deleting.contains(&row.key) {
            summaries.push(row);
        }
    }
}

/// Keep other drivers' rows in place and replace the native catalog.
pub fn refresh_proteus(rows: &mut Vec<ConversationSummary>, sessions: Vec<AppSessionSummary>) {
    rows.retain(|summary| matches!(summary.key, ChatKey::Codex(_)));
    let native_start = rows.len();
    let mut children = Vec::new();
    let incoming = sessions.into_iter().enumerate().map(|(index, summary)| {
        if let Some(parent) = summary.parent_session_id {
            children.push((index, parent));
        }
        ConversationSummary {
            key: ChatKey::Proteus(summary.session_dir),
            proteus_session_id: Some(summary.session_id),
            parent: None,
            workspace_path: summary.workspace_path,
            message_count: summary.message_count,
            updated_at_ms: summary.updated_at_ms,
            preview: summary.preview,
            activity: summary.activity,
        }
    });
    if native_start == 0 {
        *rows = incoming.collect();
    } else {
        rows.extend(incoming);
    }

    // Resolve parent UUIDs only against this complete native catalog. A
    // missing parent stays accessible as a root; no transcript is needed.
    let rows = &mut rows[native_start..];
    if !children.is_empty() {
        // A few child rows do not need an index of the entire catalog.
        // Keep the presized single-pass index for dense parent graphs.
        let positions = if children.len() <= rows.len() / 8 {
            let missing = rows.len();
            let mut positions = HashMap::new();
            for &(_, parent) in &children {
                positions.entry(parent).or_insert(missing);
            }
            let mut unresolved = positions.len();
            // First match in reverse is the last matching directory.
            for (index, row) in rows.iter().enumerate().rev() {
                if let Some(position) = row.proteus_session_id.and_then(|id| positions.get_mut(&id))
                    && *position == missing
                {
                    *position = index;
                    unresolved -= 1;
                    if unresolved == 0 {
                        break;
                    }
                }
            }
            positions
        } else {
            let mut positions = HashMap::with_capacity(rows.len());
            for (index, row) in rows.iter().enumerate() {
                if let Some(id) = row.proteus_session_id {
                    positions.insert(id, index);
                }
            }
            positions
        };
        for (child, id) in children {
            if let Some(parent) = positions.get(&id).and_then(|&parent| rows.get(parent)) {
                rows[child].parent = Some(parent.key.clone());
            }
        }
    }
}

pub fn from_proteus(sessions: Vec<AppSessionSummary>) -> Vec<ConversationSummary> {
    let mut rows = Vec::new();
    refresh_proteus(&mut rows, sessions);
    rows
}

/// Explicit native Codex choices, kept separate from server configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CodexSelection {
    pub model: String,
    pub effort: Option<String>,
}

impl CodexSelection {
    /// Use a supported saved effort first, then a supported catalog default.
    /// An explicit menu pick has no saved preference for this row.
    pub(crate) fn for_model(model: &crate::agents::codex::Model, preferred: Option<&str>) -> Self {
        let effort = preferred
            .into_iter()
            .chain([model.default_effort.as_str()])
            .find(|&effort| model.efforts.iter().any(|value| value == effort))
            .map(str::to_owned);
        Self {
            model: model.model.clone(),
            effort,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CodexSelections {
    pub last: Option<CodexSelection>,
    pub threads: std::collections::BTreeMap<String, CodexSelection>,
    pub recent: Vec<String>,
}

impl CodexSelections {
    pub fn remember(&mut self, thread: &str, selection: CodexSelection) {
        self.last = Some(selection.clone());
        self.threads.insert(thread.to_owned(), selection);
        self.recent.retain(|id| id != thread);
        self.recent.push(thread.to_owned());
        while self.recent.len() > 256 {
            let id = self.recent.remove(0);
            self.threads.remove(&id);
        }
    }

    /// A confirmed deletion only forgets the thread's own override.
    /// The last explicitly chosen model still seeds future new chats.
    pub(crate) fn forget(&mut self, thread: &str) {
        self.threads.remove(thread);
        self.recent.retain(|id| id != thread);
    }

    pub fn selection(
        &self,
        thread: &str,
        is_new: bool,
        models: &[crate::agents::codex::Model],
    ) -> Option<CodexSelection> {
        let saved = self
            .threads
            .get(thread)
            .or_else(|| is_new.then_some(self.last.as_ref()).flatten())?;
        let model = models.iter().find(|model| model.model == saved.model)?;
        Some(CodexSelection::for_model(model, saved.effort.as_deref()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_contracts::domain::SessionId;

    #[test]
    fn opening_and_refreshing_existing_summaries_preserve_sidebar_positions() {
        let summary = |id: &str| ConversationSummary {
            key: ChatKey::Codex(id.into()),
            proteus_session_id: None,
            parent: None,
            workspace_path: "/workspace".into(),
            message_count: 0,
            updated_at_ms: Some(123),
            preview: Some(id.into()),
            activity: None,
        };
        let mut rows: Vec<_> = ["home", "a", "b", "c"].into_iter().map(summary).collect();
        let expected: Vec<_> = rows.iter().map(|row| row.key.clone()).collect();
        for id in ["b", "a", "c", "b", "a", "home"] {
            let mut updated = summary(id);
            updated.preview = Some(format!("Updated {id}"));
            updated.message_count = 42;
            updated.parent = Some(ChatKey::Codex("parent".into()));
            upsert_summary(&mut rows, updated.clone());
            assert_eq!(
                rows.iter().map(|row| row.key.clone()).collect::<Vec<_>>(),
                expected
            );
            assert_eq!(
                rows.iter().find(|row| row.key == updated.key),
                Some(&updated)
            );
        }
        upsert_summary(&mut rows, summary("new"));
        assert_eq!(rows.len(), expected.len() + 1);
        assert_eq!(rows.last().unwrap().key, ChatKey::Codex("new".into()));
    }

    #[test]
    fn codex_page_matches_single_upserts_across_drivers_repeats_and_deletions() {
        let item = |id: &str, title: &str| crate::agents::codex::Summary {
            id: id.into(),
            title: title.into(),
            ..Default::default()
        };
        let mut core = from_codex(&item("shared", "not a Codex row"));
        core.key = ChatKey::Proteus("shared".into());
        let mut rows = vec![
            core,
            from_codex(&item("old", "before")),
            from_codex(&item("deleting", "leave untouched")),
            from_codex(&item("old", "second existing occurrence")),
        ];
        rows.extend((0..64).map(|i| from_codex(&item(&format!("other:{i}"), "unchanged"))));
        let mut expected = rows.clone();
        let deleting = ["deleting", "deleted-new"]
            .map(|id| ChatKey::Codex(id.into()))
            .into_iter()
            .collect::<HashSet<_>>();
        let page = [
            item("new", "first"),
            item("old", "updated"),
            item("shared", "distinct driver"),
            item("deleting", "stale"),
            item("old", "latest"),
            item("new", "latest"),
            item("deleted-new", "stale"),
            item("another", "arrived later"),
            item("new", "final value"),
        ];
        for item in &page {
            let row = from_codex(item);
            if !deleting.contains(&row.key) {
                upsert_summary(&mut expected, row);
            }
        }
        merge_codex_page(&mut rows, page.into(), &deleting);
        assert_eq!(rows, expected);
    }

    #[test]
    fn parent_uuid_is_resolved_to_the_real_driver_key_and_missing_parent_stays_accessible() {
        let summary = |id: u128, parent: Option<u128>| {
            let mut summary = AppSessionSummary::new(
                format!("/sessions/{id}").into(),
                SessionId::from_u128(id),
                "/workspace".into(),
                3,
                Some(12),
                Some("title".into()),
            );
            summary.parent_session_id = parent.map(SessionId::from_u128);
            summary
        };
        let rows = from_proteus(vec![
            summary(2, Some(1)),
            summary(1, None),
            summary(3, Some(9)),
        ]);
        assert_eq!(rows[0].parent, Some(rows[1].key.clone()));
        assert_eq!(rows[0].proteus_session_id, Some(SessionId::from_u128(2)));
        assert_eq!(rows[2].parent, None);
        assert_eq!(rows[0].message_count, 3);
        assert_eq!(rows[0].workspace_path, PathBuf::from("/workspace"));
    }
    #[test]
    fn parent_links_use_the_last_matching_directory_without_reordering_rows() {
        let input = [
            (1, None),
            (2, Some(1)),
            (3, Some(9)),
            (1, Some(1)),
            (4, Some(1)),
        ];
        let summaries = input
            .into_iter()
            .enumerate()
            .map(|(row, (id, parent))| {
                let mut summary = AppSessionSummary::new(
                    format!("/session/{row}").into(),
                    SessionId::from_u128(id),
                    "/workspace".into(),
                    row,
                    None,
                    None,
                );
                summary.parent_session_id = parent.map(SessionId::from_u128);
                summary
            })
            .collect();
        let rows = from_proteus(summaries);
        for (i, (row, (_, parent))) in rows.iter().zip(input).enumerate() {
            assert_eq!(row.key, ChatKey::Proteus(format!("/session/{i}").into()));
            assert_eq!(row.message_count, i);
            assert_eq!(
                row.parent.as_ref(),
                (parent == Some(1)).then_some(&rows[3].key)
            );
        }
    }

    #[test]
    fn sparse_parent_requests_keep_missing_links_and_use_last_matching_rows() {
        let mut summaries: Vec<_> = (0..160)
            .map(|index| {
                AppSessionSummary::new(
                    format!("/session/{index}").into(),
                    SessionId::from_u128(index),
                    "/workspace".into(),
                    index as usize,
                    None,
                    None,
                )
            })
            .collect();
        summaries[1].parent_session_id = Some(SessionId::from_u128(9));
        summaries[2].parent_session_id = Some(SessionId::from_u128(9));
        summaries[3].parent_session_id = Some(SessionId::from_u128(200));
        summaries[148].session_id = SessionId::from_u128(9);
        summaries[150].session_id = SessionId::from_u128(9);
        let rows = from_proteus(summaries);
        assert_eq!(rows.len(), 160);
        assert_eq!(rows[1].parent.as_ref(), Some(&rows[150].key));
        assert_eq!(rows[2].parent.as_ref(), Some(&rows[150].key));
        assert_eq!(rows[3].parent, None);
        assert_eq!(rows[150].message_count, 150);
    }

    #[test]
    fn activity_refresh_keeps_open_chats_in_place_and_new_ones_lead() {
        let record = |number: u128, tick: u64| {
            AppSessionSummary::new(
                format!("/sessions/{number}").into(),
                SessionId::from_u128(number),
                "/workspace".into(),
                tick as usize,
                Some(tick),
                Some(format!("{number}:{tick}")),
            )
        };
        let mut catalog = CatalogRows::default();
        catalog.refresh_core((1..=5).map(|n| record(n, 1)).collect());
        let keys = |rows: &CatalogRows| rows.iter().map(|s| s.key.clone()).collect::<Vec<_>>();
        let initial = keys(&catalog);
        let detached = catalog.clone();
        for (tick, active) in [4, 3, 1, 5, 2].into_iter().enumerate() {
            let mut update: Vec<_> = (1..=5)
                .map(|n| record(n, if n == active { 100 + tick as u64 } else { 2 }))
                .collect();
            update.sort_by_key(|s| std::cmp::Reverse(s.updated_at_ms));
            catalog.refresh_core(update);
            assert_eq!(keys(&catalog), initial);
            assert_eq!(catalog[active as usize - 1].message_count, 100 + tick);
        }
        assert_eq!(detached[3].message_count, 1);
        let mut replacement = record(1, 8);
        replacement.session_id = SessionId::from_u128(10);
        catalog.refresh_core(vec![record(6, 9), replacement, record(5, 7), record(3, 5)]);
        assert_eq!(
            catalog
                .iter()
                .map(|s| s.proteus_session_id.unwrap().as_u128())
                .collect::<Vec<_>>(),
            [6, 10, 3, 5]
        );
    }

    #[test]
    fn interleaved_codex_and_native_siblings_keep_their_slots() {
        let record = |n| {
            AppSessionSummary::new(
                format!("/{n}").into(),
                SessionId::from_u128(n),
                "/p".into(),
                1,
                None,
                None,
            )
        };
        let mut rows = from_proteus(vec![record(1), record(2)]);
        rows.insert(
            1,
            from_codex(&crate::agents::codex::Summary {
                id: "codex".into(),
                cwd: "/p".into(),
                ..Default::default()
            }),
        );
        let mut catalog = CatalogRows::from(rows.clone());
        catalog.refresh_core(vec![record(2), record(1)]);
        assert_eq!(&*catalog, rows);
    }

    #[test]
    fn detached_catalog_rows_share_until_private_changes() {
        let record = |number, title: &str| {
            AppSessionSummary::new(
                format!("/sessions/{number}").into(),
                SessionId::from_u128(number),
                "/workspace".into(),
                1,
                None,
                Some(title.into()),
            )
        };
        let mut source = CatalogRows::from(from_proteus(vec![record(1, "old")]));
        let codex = from_codex(&crate::agents::codex::Summary {
            id: "opaque".into(),
            title: "unchanged Codex".into(),
            ..Default::default()
        });
        source.upsert(codex.clone());
        let mut destination = source.clone();
        assert_eq!(source.as_ptr(), destination.as_ptr());
        assert_eq!(
            source[0].preview.as_ref().unwrap().as_ptr(),
            destination[0].preview.as_ref().unwrap().as_ptr()
        );

        destination.upsert(codex.clone());
        destination.forget(&[ChatKey::Codex("missing".into())].into());
        assert_eq!(source.as_ptr(), destination.as_ptr());

        let mut child = record(3, "child");
        child.parent_session_id = Some(SessionId::from_u128(2));
        source.refresh_core(vec![record(2, "new"), child]);
        assert_eq!(&source[0], &codex);
        assert_eq!(source[2].parent.as_ref(), Some(&source[1].key));
        assert_eq!(destination[0].preview.as_deref(), Some("old"));
        assert_eq!(&destination[1], &codex);
        assert_ne!(source.as_ptr(), destination.as_ptr());

        destination.forget(&[codex.key.clone()].into());
        assert_eq!(destination.len(), 1);
        assert_eq!(&source[0], &codex);
    }

    #[test]
    fn large_same_order_catalog_refresh_releases_private_rows_and_preserves_detached_snapshot() {
        let records = |updated: bool| {
            let mut rows = (0..2048)
                .map(|index| {
                    AppSessionSummary::new(
                        format!("/sessions/{index}").into(),
                        SessionId::from_u128(index as u128 + 1),
                        "/workspace".into(),
                        if updated { 2 } else { 1 },
                        None,
                        Some(if updated { "new".into() } else { "old".into() }),
                    )
                })
                .collect::<Vec<_>>();
            rows[2047].session_id = rows[3].session_id;
            if updated {
                rows[1].parent_session_id = Some(rows[3].session_id);
                rows[2].parent_session_id = Some(SessionId::from_u128(99999));
                rows[5].session_dir = "/sessions//5".into();
            }
            rows
        };
        let mut catalog = CatalogRows::from(from_proteus(records(false)));
        let owner = Arc::as_ptr(&catalog.0);
        let expected = from_proteus(records(true));
        catalog.refresh_core(records(true));
        assert_eq!(&*catalog, expected);
        assert_eq!(Arc::as_ptr(&catalog.0), owner);
        assert_eq!(catalog[1].parent.as_ref(), Some(&catalog[2047].key));
        assert_eq!(catalog[2].parent, None);
        assert_eq!(
            catalog[5].key.proteus_dir().unwrap().as_os_str(),
            std::ffi::OsStr::new("/sessions//5")
        );

        let detached = catalog.clone();
        catalog.refresh_core(records(false));
        assert_eq!(detached[0].preview.as_deref(), Some("new"));
        assert_eq!(catalog[0].preview.as_deref(), Some("old"));
        assert!(!Arc::ptr_eq(&catalog.0, &detached.0));
    }

    fn models() -> Vec<crate::agents::codex::Model> {
        ["server-model", "chosen-model"]
            .into_iter()
            .map(|name| crate::agents::codex::Model {
                model: name.into(),
                title: name.into(),
                default: name == "server-model",
                default_effort: "medium".into(),
                efforts: vec!["low".into(), "medium".into(), "high".into()],
            })
            .collect()
    }
    #[test]
    fn explicit_codex_selection_survives_restart_for_current_and_new_threads() {
        let mut preferences = CodexSelections::default();
        assert!(preferences.selection("empty", true, &models()).is_none());
        let first = CodexSelection {
            model: "chosen-model".into(),
            effort: Some("high".into()),
        };
        preferences.remember("opaque:first", first.clone());
        preferences.remember(
            "opaque:second",
            CodexSelection {
                model: "server-model".into(),
                effort: Some("low".into()),
            },
        );
        let restored: CodexSelections =
            serde_json::from_value(serde_json::to_value(preferences).unwrap()).unwrap();
        assert_eq!(
            restored.selection("opaque:first", false, &models()),
            Some(first)
        );
        assert_eq!(
            restored.selection("new", true, &models()).unwrap().model,
            "server-model"
        );
        assert!(
            restored
                .selection("unselected-existing", false, &models())
                .is_none()
        );
    }
    #[test]
    fn removed_models_are_not_sent_and_unsupported_effort_uses_model_default() {
        let mut preferences = CodexSelections::default();
        preferences.remember(
            "thread",
            CodexSelection {
                model: "removed".into(),
                effort: Some("high".into()),
            },
        );
        assert!(preferences.selection("thread", false, &models()).is_none());
        preferences.remember(
            "thread",
            CodexSelection {
                model: "chosen-model".into(),
                effort: Some("unsupported".into()),
            },
        );
        assert_eq!(
            preferences
                .selection("thread", false, &models())
                .unwrap()
                .effort
                .as_deref(),
            Some("medium")
        );
    }
    #[test]
    fn choosing_a_catalog_row_uses_only_its_supported_default() {
        let mut row = models().remove(0);
        let pick = CodexSelection::for_model(&row, None);
        assert_eq!(pick.model, row.model);
        assert_eq!(pick.effort.as_deref(), Some("medium"));
        row.default_effort = "removed".into();
        assert_eq!(CodexSelection::for_model(&row, None).effort, None);
        assert_eq!(
            CodexSelection::for_model(&row, Some("high"))
                .effort
                .as_deref(),
            Some("high")
        );
    }

    #[test]
    fn confirmed_deletion_releases_recent_space_without_resetting_the_new_chat_default() {
        let mut stored = CodexSelections::default();
        let live = CodexSelection {
            model: "chosen-model".into(),
            effort: Some("high".into()),
        };
        let latest = CodexSelection {
            model: "server-model".into(),
            effort: Some("low".into()),
        };
        stored.remember("opaque:live", live.clone());
        for index in 0..255 {
            stored.remember(&format!("opaque:old:{index}"), latest.clone());
        }
        stored.forget("opaque:old:254");
        stored.forget("opaque:old:254"); // acknowledgement and catalog may both report it
        assert!(
            stored
                .selection("opaque:old:254", false, &models())
                .is_none()
        );
        assert_eq!(
            stored.selection("new", true, &models()),
            Some(latest.clone())
        );
        assert_eq!(stored.recent.len(), 255);

        stored.remember("opaque:new", latest);
        let restored: CodexSelections =
            serde_json::from_value(serde_json::to_value(stored).unwrap()).unwrap();
        assert_eq!(
            restored.selection("opaque:live", false, &models()),
            Some(live)
        );
        assert!(!restored.recent.iter().any(|key| key == "opaque:old:254"));
        assert!(!restored.threads.contains_key("opaque:old:254"));
    }

    #[test]
    fn explicit_codex_thread_preferences_have_a_bounded_recent_cache() {
        let mut preferences = CodexSelections::default();
        for index in 0..300 {
            preferences.remember(
                &format!("thread:{index}"),
                CodexSelection {
                    model: "chosen-model".into(),
                    effort: None,
                },
            );
        }
        assert_eq!(preferences.threads.len(), 256);
        assert_eq!(preferences.recent.len(), 256);
        assert!(!preferences.threads.contains_key("thread:0"));
        assert!(preferences.threads.contains_key("thread:299"));
    }
}
