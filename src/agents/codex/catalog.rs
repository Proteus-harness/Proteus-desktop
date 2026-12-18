//! Summary pagination never resumes a thread or reads its message history.
use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::{CodexService, Error, Summary};

/// The final summary wins when a page repeats an opaque thread ID. Consumers
/// still decide whether winning rows retain their old position or move.
pub(crate) fn last_catalog_rows(rows: &[Summary]) -> HashMap<&str, usize> {
    rows.iter()
        .enumerate()
        .map(|(index, row)| (row.id.as_str(), index))
        .collect()
}

#[derive(Default)]
pub(crate) struct CatalogCursor {
    loaded: bool,
    next: Option<String>,
    seen: HashSet<String>,
}

impl CatalogCursor {
    pub(crate) fn request(&self, refresh: bool) -> Option<Option<String>> {
        if refresh || !self.loaded {
            Some(None)
        } else {
            self.next.clone().map(Some)
        }
    }

    pub(crate) fn has_more(&self) -> bool {
        !self.loaded || self.next.is_some()
    }

    pub(crate) fn accept(
        &mut self,
        requested: Option<&str>,
        next: Option<String>,
    ) -> Result<(), Error> {
        self.loaded = true;
        if requested.is_none() {
            self.seen.clear();
        }
        let repeated = match (requested, &next) {
            (Some(requested), Some(next)) => {
                self.seen.insert(requested.to_owned());
                self.seen.contains(next)
            }
            _ => false,
        };
        self.next = next.filter(|_| !repeated);
        if self.next.is_none() {
            // No continuation can consult the cursor trail after this page.
            self.seen = HashSet::new();
        }
        if repeated {
            return Err(Error::Protocol(
                "Codex thread catalog repeated a cursor".into(),
            ));
        }
        Ok(())
    }
}

impl CodexService {
    /// A project's newest main thread may be behind pages of newer children.
    /// Stop at the first page with an eligible root, not an archived or
    /// deleting one. The caller owns the current UI availability policy.
    pub(crate) fn list_until_main(
        &self,
        cwd: &Path,
        available: impl Fn(&str) -> bool,
    ) -> Result<Vec<Summary>, Error> {
        let mut cursor = CatalogCursor::default();
        let mut summaries = Vec::new();
        while let Some(requested) = cursor.request(false) {
            let page = self.list(cwd, requested.as_deref())?;
            cursor.accept(requested.as_deref(), page.next_cursor)?;
            let winners = last_catalog_rows(&page.data);
            let main = page.data.iter().enumerate().any(|(ix, summary)| {
                summary.parent_thread_id.is_none()
                    && summary.cwd == cwd
                    && available(&summary.id)
                    && winners[summary.id.as_str()] == ix
            });
            summaries.extend(page.data);
            if main {
                break;
            }
        }
        Ok(summaries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finished_pages_release_the_cursor_trail_until_an_explicit_refresh() {
        for last in [None, Some("a".to_owned())] {
            let mut cursor = CatalogCursor::default();
            cursor.accept(None, Some("a".into())).unwrap();
            cursor.accept(Some("a"), Some("b".into())).unwrap();
            let cycle = last.is_some();
            assert_eq!(cursor.accept(Some("b"), last).is_err(), cycle);
            assert_eq!(cursor.seen.capacity(), 0);
            assert!(!cursor.has_more());
            assert_eq!(cursor.request(false), None);
            assert_eq!(cursor.request(true), Some(None));
            cursor.accept(None, Some("a".into())).unwrap();
            assert_eq!(cursor.request(false), Some(Some("a".into())));
        }
    }

    #[test]
    fn pages_keep_opaque_cursor_and_reject_cycles_without_repeating_requests() {
        let mut cursor = CatalogCursor::default();
        assert_eq!(cursor.request(false), Some(None));
        cursor.accept(None, Some("after:50".into())).unwrap();
        assert_eq!(cursor.request(false), Some(Some("after:50".into())));
        cursor
            .accept(Some("after:50"), Some("after:100".into()))
            .unwrap();
        assert!(
            cursor
                .accept(Some("after:100"), Some("after:50".into()))
                .is_err()
        );
        assert!(!cursor.has_more());
        assert_eq!(cursor.request(false), None);
        assert_eq!(cursor.request(true), Some(None));
        cursor.accept(None, None).unwrap();
        assert_eq!(cursor.request(false), None);
    }
}
