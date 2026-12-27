//! A crowded tab strip borrows only the catalogue rows it can display.
use std::cell::{Cell, OnceCell};
use std::collections::HashMap;

use proteus_tabs::{ChatKey, chat_key, is_chat};

use crate::conversations::ConversationSummary;

pub(super) struct CatalogLabels<'a> {
    rows: &'a [ConversationSummary],
    tabs: Option<&'a [String]>,
    visited: Cell<usize>,
    // None after the scan is a known miss, not a reason to scan again.
    selected: OnceCell<HashMap<ChatKey, Option<&'a ConversationSummary>>>,
}

impl<'a> CatalogLabels<'a> {
    pub(super) fn direct(rows: &'a [ConversationSummary]) -> Self {
        Self {
            rows,
            tabs: None,
            visited: Cell::new(0),
            selected: OnceCell::new(),
        }
    }

    pub(super) fn for_strip(tabs: &'a [String], rows: &'a [ConversationSummary]) -> Self {
        let mut catalog = Self::direct(rows);
        const INDEX_MIN_ROWS: usize = 256;
        const INDEX_MIN_CHATS: usize = 8;
        if rows.len() >= INDEX_MIN_ROWS
            && tabs
                .iter()
                .filter(|tab| is_chat(tab))
                .take(INDEX_MIN_CHATS)
                .count()
                == INDEX_MIN_CHATS
        {
            catalog.tabs = Some(tabs);
        }
        catalog
    }

    fn index(&self, tabs: &[String]) -> HashMap<ChatKey, Option<&'a ConversationSummary>> {
        let mut selected: HashMap<_, _> = tabs
            .iter()
            .filter_map(|id| chat_key(id))
            .map(|key| (key, None))
            .collect();
        let mut remaining = selected.len();
        for summary in self.rows {
            if let Some(entry) = selected.get_mut(&summary.key)
                && entry.is_none()
            {
                // Match the old find() rule when a catalogue repeats a key.
                *entry = Some(summary);
                remaining -= 1;
                if remaining == 0 {
                    break;
                }
            }
        }
        selected
    }

    pub(super) fn summary(&self, key: &ChatKey) -> Option<&'a ConversationSummary> {
        if let Some(tabs) = self.tabs {
            // Recent tabs usually hit near the front. Build the requested-key
            // index only once direct title requests actually do substantial
            // work. Custom titles never request a catalogue lookup at all.
            if self.visited.get() >= (self.rows.len() / 8).max(256) {
                if let Some(row) = self.selected.get_or_init(|| self.index(tabs)).get(key) {
                    return *row;
                }
                // A foreign drag preview or closing tab was not in the strip.
            } else {
                let position = self.rows.iter().position(|summary| &summary.key == key);
                let visited = position.map_or(self.rows.len(), |position| position + 1);
                self.visited.set(self.visited.get().saturating_add(visited));
                return position.map(|position| &self.rows[position]);
            }
        }
        self.rows.iter().find(|summary| &summary.key == key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(key: ChatKey, title: &str) -> ConversationSummary {
        ConversationSummary {
            key,
            proteus_session_id: None,
            parent: None,
            workspace_path: "/synthetic".into(),
            message_count: 1,
            updated_at_ms: None,
            preview: Some(title.into()),
            activity: None,
        }
    }

    #[test]
    fn batched_titles_use_the_first_matching_row_and_the_same_driver() {
        let native = ChatKey::Proteus("/p/./typed-path".into());
        let external = ChatKey::Codex("/p/typed-path".into());
        let missing = ChatKey::Codex("unavailable:opaque".into());
        let departing = ChatKey::Codex("last-visible-while-closing".into());
        let mut rows: Vec<_> = (0..300)
            .map(|i| row(ChatKey::Codex(format!("catalog:{i}")), "base"))
            .collect();
        rows[9] = row(native.clone(), "first");
        rows[180] = row(native, "not the first");
        rows[230] = row(external.clone(), "same payload different driver");
        rows[299] = row(departing.clone(), "last");
        let mut tabs = vec![
            "chat:/p//typed-path".into(),
            external.tab_id(),
            missing.tab_id(),
        ];
        tabs.extend(rows[17..24].iter().map(|row| row.key.tab_id()));

        let indexed = CatalogLabels::for_strip(&tabs, &rows);
        let direct = CatalogLabels::direct(&rows);
        assert!(indexed.selected.get().is_none());
        assert!(indexed.summary(&missing).is_none());
        assert!(indexed.selected.get().is_none());
        for key in tabs.iter().filter_map(|id| chat_key(id)).chain([departing]) {
            let expected = direct.summary(&key).map(std::ptr::from_ref);
            assert_eq!(indexed.summary(&key).map(std::ptr::from_ref), expected);
        }
        let equivalent = ChatKey::Proteus("/p//typed-path".into());
        assert_eq!(
            indexed.summary(&equivalent).unwrap().preview.as_deref(),
            Some("first")
        );
        assert_eq!(indexed.selected.get().unwrap().get(&missing), Some(&None));
    }

    #[test]
    fn short_or_document_only_strips_do_not_build_an_index() {
        let rows: Vec<_> = (0..300)
            .map(|i| row(ChatKey::Codex(format!("row:{i}")), "base"))
            .collect();
        let recent: Vec<_> = rows[..12].iter().map(|row| row.key.tab_id()).collect();
        let early = CatalogLabels::for_strip(&recent, &rows);
        for row in &rows[..12] {
            assert!(early.summary(&row.key).is_some());
        }
        assert!(early.tabs.is_some() && early.selected.get().is_none());
        let short: Vec<_> = rows[250..253].iter().map(|row| row.key.tab_id()).collect();
        assert!(CatalogLabels::for_strip(&short, &rows).tabs.is_none());
        let mut documents: Vec<_> = (0..200).map(|i| format!("example:file/{i}")).collect();
        documents.extend(short);
        assert!(CatalogLabels::for_strip(&documents, &rows).tabs.is_none());
    }
}
