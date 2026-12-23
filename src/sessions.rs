//! Marks the user keeps on saved sessions on this device: a custom title,
//! pinning, order and the archive. The server knows nothing about them; deleting a
//! session goes to the server and only forgets the marks here.

use std::collections::{BTreeMap, HashMap, btree_map::Entry};
use std::{path::Path, sync::Arc};

use crate::conversations::ConversationSummary;
use proteus_tabs::ChatKey;
use serde::{Deserialize, Serialize};

/// Longest custom title kept; longer input is cut.
const TITLE_LIMIT: usize = 120;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionMark {
    pub title: Option<String>,
    pub pinned: bool,
    pub archived: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    order: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bookmarks: Option<Arc<BTreeMap<usize, TurnBookmark>>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnBookmark {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<uuid::Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    pub title: String,
}

impl SessionMark {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Marks by canonical driver-neutral conversation id.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct SessionMarks(BTreeMap<String, SessionMark>);

// Read the previous preference format once, then persist canonical driver keys.
// Runtime lookup has a single namespace and never guesses a Codex id as a path.
impl<'de> Deserialize<'de> for SessionMarks {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut marks = BTreeMap::<String, SessionMark>::deserialize(deserializer)?;
        let paths: Vec<_> = marks
            .extract_if(.., |key, _| Path::new(key).is_absolute())
            .collect();
        for (path, mark) in paths {
            marks
                .entry(ChatKey::Proteus(path.into()).tab_id())
                .or_insert(mark);
        }
        Ok(Self(marks))
    }
}

fn key(conversation: &ChatKey) -> String {
    conversation.tab_id()
}

impl SessionMarks {
    pub fn get_ref(&self, dir: &ChatKey) -> Option<&SessionMark> {
        self.0.get(&key(dir))
    }

    /// The persisted namespace is decoded in one place, including opaque
    /// Codex ids with additional colon separators.
    pub(crate) fn archived_keys(&self) -> impl Iterator<Item = ChatKey> + '_ {
        self.0
            .iter()
            .filter(|(_, mark)| mark.archived)
            .filter_map(|(key, _)| proteus_tabs::chat_key(key))
    }

    pub fn get(&self, dir: &ChatKey) -> SessionMark {
        self.get_ref(dir).cloned().unwrap_or_default()
    }

    pub fn bookmarks(&self, dir: &ChatKey) -> Option<&BTreeMap<usize, TurnBookmark>> {
        self.get_ref(dir)?.bookmarks.as_deref()
    }

    pub fn set_bookmark(&mut self, dir: &ChatKey, row: usize, bookmark: Option<TurnBookmark>) {
        self.change(dir, |mark| {
            if let Some(bookmark) = bookmark {
                Arc::make_mut(mark.bookmarks.get_or_insert_with(Default::default))
                    .insert(row, bookmark);
            } else if let Some(bookmarks) = &mut mark.bookmarks {
                let bookmarks = Arc::make_mut(bookmarks);
                bookmarks.remove(&row);
                if bookmarks.is_empty() {
                    mark.bookmarks = None;
                }
            }
        });
    }

    fn change(&mut self, dir: &ChatKey, change: impl FnOnce(&mut SessionMark)) {
        match self.0.entry(key(dir)) {
            Entry::Occupied(mut entry) => {
                change(entry.get_mut());
                if entry.get().is_empty() {
                    entry.remove();
                }
            }
            Entry::Vacant(entry) => {
                let mut mark = SessionMark::default();
                change(&mut mark);
                if !mark.is_empty() {
                    entry.insert(mark);
                }
            }
        }
    }

    /// Sets a custom title; blank input returns to the automatic one.
    pub fn rename(&mut self, dir: &ChatKey, title: &str) {
        let mut words = title.split_whitespace();
        let title = words.next().map(|first| {
            let tail = words.flat_map(|word| std::iter::once(' ').chain(word.chars()));
            let mut bytes = [0; 4 * TITLE_LIMIT];
            let mut len = 0;
            for ch in first.chars().chain(tail).take(TITLE_LIMIT) {
                len += ch.encode_utf8(&mut bytes[len..]).len();
            }
            String::from_utf8(bytes[..len].to_vec()).expect("encoded title is UTF-8")
        });
        self.change(dir, |mark| mark.title = title);
    }

    pub fn set_pinned(&mut self, dir: &ChatKey, pinned: bool) {
        self.change(dir, |mark| {
            if mark.pinned != pinned || (pinned && mark.archived) {
                mark.order = None;
            }
            mark.pinned = pinned;
            if pinned {
                mark.archived = false;
            }
        });
    }

    /// Archiving hides a session from the list and unpins it.
    pub fn set_archived(&mut self, dir: &ChatKey, archived: bool) {
        self.change(dir, |mark| {
            if mark.archived != archived || (archived && mark.pinned) {
                mark.order = None;
            }
            mark.archived = archived;
            if archived {
                mark.pinned = false;
            }
        });
    }

    pub fn forget(&mut self, dir: &ChatKey) {
        self.0.remove(&key(dir));
    }

    /// Title the user gave a session, if any.
    pub fn title(&self, dir: &ChatKey) -> Option<&str> {
        self.get_ref(dir)?.title.as_deref()
    }

    /// Move a chat next to a sibling in the current, unfiltered tree.
    pub fn reorder(
        &mut self,
        sessions: &[ConversationSummary],
        source: &ChatKey,
        target: &ChatKey,
        after: bool,
    ) {
        let listing = self.arrange(
            sessions,
            &View {
                archived: false,
                search: "",
                active: None,
            },
        );
        let Some((group, at)) = sibling_group(&listing, source, target) else {
            return;
        };
        // Keep only catalog references while writing the new ranks.
        let mut order: Vec<_> = group.iter().map(|row| &sessions[row.index].key).collect();
        drop(listing);
        let before = order.get(at + usize::from(after)).copied();
        if crate::order::move_before(&mut order, &source, before.as_ref()) {
            for (rank, key) in order.into_iter().enumerate() {
                self.change(key, |mark| mark.order = Some(rank));
            }
        }
    }

    /// Build a summary-only forest. Pins and archive membership belong to
    /// each session independently; neither action moves its descendants.
    pub fn arrange<'a>(&'a self, sessions: &'a [ConversationSummary], view: &View) -> Listing<'a> {
        self.arrange_with_limits(sessions, view, |_| usize::MAX)
    }

    /// A folded project needs only a prefix and the active branch. Still count
    /// every root and include hidden descendants in the project's latest date.
    pub fn arrange_with_limits<'a>(
        &'a self,
        sessions: &'a [ConversationSummary],
        view: &View,
        root_limit: impl Fn(&Path) -> usize,
    ) -> Listing<'a> {
        let search = view.search.trim().to_lowercase();
        let mut manually_ordered = false;
        let searching = !search.is_empty();
        static UNMARKED: std::sync::LazyLock<SessionMark> =
            std::sync::LazyLock::new(SessionMark::default);
        let unmarked = &*UNMARKED;
        // An unmarked catalog needs no per-session mark index.
        let marks: Option<Vec<_>> = (!self.0.is_empty()).then(|| {
            let mut id = String::new();
            sessions
                .iter()
                .map(|summary| {
                    summary.key.with_tab_id_parts(|prefix, value| {
                        id.clear();
                        id.reserve(prefix.len() + value.len());
                        id.push_str(prefix);
                        id.push_str(value);
                    });
                    let mark = self.0.get(id.as_str()).unwrap_or(unmarked);
                    manually_ordered |= mark.order.is_some();
                    mark
                })
                .collect()
        });
        let mark_at = |index: usize| marks.as_ref().map_or(unmarked, |marks| marks[index]);
        let mut archived_count = 0;
        let mut folded = String::new();
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Inclusion {
            Hidden,
            Ancestor,
            Direct,
        }
        let mut included: Vec<_> = sessions
            .iter()
            .enumerate()
            .map(|(index, summary)| {
                let mark = mark_at(index);
                let matches = !searching || title_holds(summary, mark, &search, &mut folded);
                archived_count += usize::from(matches && mark.archived);
                if matches && (!mark.archived || view.archived || searching) {
                    Inclusion::Direct
                } else {
                    Inclusion::Hidden
                }
            })
            .collect();
        // A search with no rows has neither visible ancestry nor an archive count.
        if searching && !included.contains(&Inclusion::Direct) {
            return Listing::default();
        }
        // A flat catalog never consults parent IDs or child adjacency.
        let parents = if sessions.iter().any(|summary| summary.parent.is_some()) {
            let by_id: HashMap<_, _> = sessions
                .iter()
                .enumerate()
                .map(|(i, summary)| (&summary.key, i))
                .collect();
            let mut parents: Vec<_> = sessions
                .iter()
                .enumerate()
                .map(|(i, summary)| {
                    let parent = *by_id.get(summary.parent.as_ref()?)?;
                    // An explicit pin is its own root; archive never drags other
                    // sessions with it. Cross-folder children stay with their parent.
                    let mark = mark_at(i);
                    (parent != i && !mark.pinned && mark.archived == mark_at(parent).archived)
                        .then_some(parent)
                })
                .collect();
            break_cycles(&mut parents);
            parents
        } else {
            Vec::new()
        };
        let parent_at = |row: usize| parents.get(row).copied().flatten();
        // Searching a child reveals its ancestry without loading transcripts
        // or including unrelated siblings.
        if searching {
            for i in 0..sessions.len() {
                if included[i] == Inclusion::Hidden {
                    continue;
                }
                let mut parent = parent_at(i);
                while let Some(i) = parent {
                    if included[i] != Inclusion::Hidden {
                        break;
                    }
                    included[i] = Inclusion::Ancestor;
                    parent = parent_at(i);
                }
            }
        }
        // A folded project must still keep the root whose branch owns the
        // active session. Follow only visible links, exactly as the listing.
        let active_root = if manually_ordered || searching {
            None
        } else {
            view.active.and_then(|active| {
                let mut row = sessions.iter().position(|summary| &summary.key == active)?;
                if included[row] == Inclusion::Hidden {
                    return None;
                }
                while let Some(parent) =
                    parent_at(row).filter(|&i| included[i] != Inclusion::Hidden)
                {
                    row = parent;
                }
                Some(row)
            })
        };
        // Search ancestry is settled. Reuse the parent slots as sibling
        // links, writing only indices whose parent was already consumed.
        let mut next_sibling = parents;
        let mut children = vec![(0, 0, 0); next_sibling.len()];
        // Only trees need to remember roots while linking children. For
        // flat catalogs walk the visible indices directly in discovery order.
        let mut roots = Vec::new();
        for i in 0..next_sibling.len() {
            if included[i] == Inclusion::Hidden {
                continue;
            }
            let parent = next_sibling[i];
            match parent.filter(|parent| included[*parent] != Inclusion::Hidden) {
                Some(parent) => {
                    let (first, last, len) = &mut children[parent];
                    if *len == 0 {
                        *first = i;
                    } else {
                        next_sibling[*last] = Some(i);
                    }
                    *last = i;
                    *len += 1;
                    next_sibling[i] = None;
                }
                None => roots.push(i),
            }
        }
        let make_row = |index: usize| Row {
            index,
            summary: &sessions[index],
            mark: mark_at(index),
            direct_match: included[index] == Inclusion::Direct,
            on_active_path: view.active == Some(&sessions[index].key),
            children: Vec::with_capacity(children.get(index).map_or(0, |&(_, _, len)| len)),
        };
        let mut listing = Listing {
            archived_count,
            ..Listing::default()
        };
        // Keep the Vec in first-seen order: equal activity dates must stay stable.
        let mut project_indices = HashMap::new();
        let mut pending = Vec::new();
        let flat_len = if next_sibling.is_empty() {
            sessions.len()
        } else {
            0
        };
        let flat = (0..flat_len).filter(|&i| included[i] != Inclusion::Hidden);
        let mut scan = Vec::new();
        for root in roots.into_iter().chain(flat) {
            let mark = mark_at(root);
            let project = if mark.archived || mark.pinned {
                None
            } else {
                let path = sessions[root].workspace_path.as_path();
                // Single-folder lists need no hash lookup for each following row.
                let index = if listing.projects.last().is_some_and(|p| p.path == path) {
                    listing.projects.len() - 1
                } else {
                    *project_indices.entry(path).or_insert_with(|| {
                        let index = listing.projects.len();
                        listing.projects.push(Project {
                            path,
                            rows: Vec::new(),
                            latest: 0,
                            root_count: 0,
                            // A later row may sort ahead of the current prefix.
                            limit: if manually_ordered || searching {
                                usize::MAX
                            } else {
                                root_limit(path)
                            },
                        });
                        index
                    })
                };
                let project = &mut listing.projects[index];
                project.root_count += 1;
                if project.root_count > project.limit && active_root != Some(root) {
                    // An omitted family still contributes to project recency,
                    // but cannot change row order or the current selection.
                    project.latest = project.latest.max(subtree_latest(
                        root,
                        sessions,
                        &children,
                        &next_sibling,
                        &mut scan,
                    ));
                    continue;
                }
                Some(project)
            };
            // Only unfinished ancestors need a stack. Build each row in sibling
            // order, using its completed children as the cursor until sorting.
            let mut row = make_row(root);
            let mut latest = 0;
            loop {
                let child = children.get(row.index).and_then(|&(first, _, len)| {
                    match row.children.last() {
                        Some(previous) => next_sibling[previous.index],
                        None => (len != 0).then_some(first),
                    }
                });
                if let Some(child) = child {
                    pending.push(row);
                    row = make_row(child);
                    continue;
                }
                latest = latest.max(row.summary.updated_at_ms.unwrap_or(0));
                sort_siblings(&mut row.children);
                let Some(mut parent) = pending.pop() else {
                    break;
                };
                parent.on_active_path |= row.on_active_path;
                parent.children.push(row);
                row = parent;
            }
            if let Some(project) = project {
                project.latest = project.latest.max(latest);
                project.rows.push(row);
            } else if mark.archived {
                listing.archived.push(row);
            } else {
                listing.pinned.push(row);
            }
        }
        drop(project_indices);
        sort_siblings(&mut listing.pinned);
        for project in &mut listing.projects {
            sort_siblings(&mut project.rows);
        }
        listing
            .projects
            .sort_by_key(|project| std::cmp::Reverse(project.latest));
        listing
    }
}

/// Read recency without allocating rows. Only deferred siblings use the stack.
fn subtree_latest(
    root: usize,
    sessions: &[ConversationSummary],
    children: &[(usize, usize, usize)],
    siblings: &[Option<usize>],
    pending: &mut Vec<usize>,
) -> u64 {
    let mut latest = 0;
    let mut row = root;
    loop {
        latest = latest.max(sessions[row].updated_at_ms.unwrap_or(0));
        // A root whose parent is hidden can still have its old parent slot.
        let sibling = (row != root).then(|| siblings[row]).flatten();
        if let Some(&(first, _, len)) = children.get(row)
            && len != 0
        {
            pending.extend(sibling);
            row = first;
        } else if let Some(next) = sibling.or_else(|| pending.pop()) {
            row = next;
        } else {
            return latest;
        }
    }
}

/// New chats keep their automatic position ahead of manually ordered siblings.
fn sort_siblings(rows: &mut [Row<'_>]) {
    if rows.len() > 1 && rows.iter().any(|row| row.mark.order.is_some()) {
        rows.sort_by_key(|row| row.mark.order);
    }
}

fn sibling_group<'r, 's>(
    listing: &'r Listing<'s>,
    source: &ChatKey,
    target: &ChatKey,
) -> Option<(&'r [Row<'s>], usize)> {
    let mut pending = vec![listing.pinned.as_slice()];
    pending.extend(
        listing
            .projects
            .iter()
            .map(|project| project.rows.as_slice()),
    );
    while let Some(rows) = pending.pop() {
        if rows.iter().any(|row| &row.summary.key == source) {
            return rows
                .iter()
                .position(|row| &row.summary.key == target)
                .map(|at| (rows, at));
        }
        pending.extend(
            rows.iter()
                .filter(|row| !row.children.is_empty())
                .map(|row| row.children.as_slice()),
        );
    }
    None
}

/// What the list is asked to show.
pub struct View<'q> {
    pub archived: bool,
    pub search: &'q str,
    pub active: Option<&'q ChatKey>,
}

pub struct Row<'a> {
    /// Position in the summaries passed to `arrange`.
    pub index: usize,
    pub summary: &'a ConversationSummary,
    pub mark: &'a SessionMark,
    /// False only for ancestors included to give a search result context.
    pub direct_match: bool,
    /// This visible row is selected or contains the selected row.
    pub on_active_path: bool,
    pub children: Vec<Row<'a>>,
}

#[cfg(test)]
impl Row<'_> {
    pub fn contains(&self, dir: &ChatKey) -> bool {
        let mut pending = Vec::new();
        let mut row = self;
        loop {
            if &row.summary.key == dir {
                return true;
            }
            // Continue along the next DFS edge directly. Only siblings that
            // must wait need the stack; a leaf or a single-child chain is free.
            if let Some((last, siblings)) = row.children.split_last() {
                if !siblings.is_empty() {
                    pending.extend(siblings);
                }
                row = last;
            } else if let Some(next) = pending.pop() {
                row = next;
            } else {
                break;
            }
        }
        false
    }
}

pub(crate) const UNTITLED_SESSION: &str = "Новая сессия";

/// Full preview before the row clips it, or the title shown for an empty session.
pub(crate) fn preview_title(summary: &ConversationSummary) -> &str {
    summary
        .preview
        .as_deref()
        .map(str::trim)
        .filter(|preview| !preview.is_empty())
        .unwrap_or(UNTITLED_SESSION)
}

fn title_holds(
    summary: &ConversationSummary,
    mark: &SessionMark,
    search: &str,
    folded: &mut String,
) -> bool {
    let title = mark
        .title
        .as_deref()
        .unwrap_or_else(|| preview_title(summary));
    // Reuse one buffer across ASCII titles. Unicode lowercasing can depend
    // on neighboring characters (e.g. final sigma), so keep str semantics.
    if !title.is_ascii() {
        return title.to_lowercase().contains(search);
    }
    folded.clear();
    folded.push_str(title);
    folded.make_ascii_lowercase();
    folded.contains(search)
}

/// Each node has at most one parent: a three-colour walk breaks one edge
/// per cycle in linear time and leaves every session accessible.
fn break_cycles(parents: &mut [Option<usize>]) {
    let mut colors = vec![0u8; parents.len()];
    for start in 0..parents.len() {
        if colors[start] != 0 {
            continue;
        }
        let mut next = Some(start);
        while let Some(i) = next {
            if colors[i] != 0 {
                break;
            }
            colors[i] = 1;
            next = parents[i];
        }
        let cycle = next.filter(|&i| colors[i] == 1);
        // Rewalk only this path's active nodes. Keep the links intact until
        // they are all marked, including when the edge to cut is at start.
        let mut next = Some(start);
        while let Some(i) = next {
            if colors[i] != 1 {
                break;
            }
            colors[i] = 2;
            next = parents[i];
        }
        if let Some(i) = cycle {
            parents[i] = None;
        }
    }
}

/// The sessions of one workspace folder.
pub struct Project<'a> {
    pub path: &'a Path,
    pub rows: Vec<Row<'a>>,
    /// Includes roots left out of a folded project's rows.
    pub root_count: usize,
    limit: usize,
    /// Latest activity among this project's included roots and descendants.
    latest: u64,
}

#[derive(Default)]
pub struct Listing<'a> {
    pub pinned: Vec<Row<'a>>,
    /// Projects with sessions to show, the one that changed last first.
    pub projects: Vec<Project<'a>>,
    pub archived: Vec<Row<'a>>,
    /// Archived sessions, shown or not.
    pub archived_count: usize,
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::conversations::ConversationSummary;
    use proteus_tabs::ChatKey;

    use super::{SessionMarks, View};

    fn key(path: &str) -> ChatKey {
        ChatKey::Proteus(path.into())
    }

    fn view(archived: bool, search: &str) -> View<'_> {
        View {
            archived,
            search,
            active: None,
        }
    }

    fn summary(dir: &str) -> ConversationSummary {
        changed(dir, "/w", None, None)
    }

    fn changed(
        dir: &str,
        workspace: &str,
        updated_at_ms: Option<u64>,
        preview: Option<&str>,
    ) -> ConversationSummary {
        ConversationSummary {
            key: key(dir),
            proteus_session_id: None,
            parent: None,
            workspace_path: workspace.into(),
            message_count: 1,
            preview: preview.map(str::to_owned),
            updated_at_ms,
            activity: None,
        }
    }

    fn dirs<'r>(rows: impl IntoIterator<Item = &'r super::Row<'r>>) -> Vec<ChatKey> {
        rows.into_iter()
            .map(|row| row.summary.key.clone())
            .collect()
    }

    /// Rows in the order they are shown.
    fn shown(listing: &super::Listing<'_>) -> Vec<ChatKey> {
        let projects = listing.projects.iter().flat_map(|project| &project.rows);
        dirs(
            listing
                .pinned
                .iter()
                .chain(projects)
                .chain(&listing.archived),
        )
    }

    #[test]
    fn titles_are_trimmed_and_blank_ones_dropped() {
        let mut marks = SessionMarks::default();
        let dir = &key("/s/a");
        assert_eq!(marks.title(dir), None);
        marks.rename(dir, "  Сборка \n  релиза ");
        assert_eq!(marks.title(dir), Some("Сборка релиза"));
        marks.rename(dir, "   ");
        assert_eq!(marks.title(dir), None);
        assert_eq!(marks, SessionMarks::default(), "empty marks are dropped");
    }

    #[test]
    fn listing_keeps_exact_mark_keys_when_path_lengths_and_drivers_change() {
        let mut codex = summary("/unused");
        codex.key = ChatKey::Codex("/s/x".into());
        let sessions = [
            summary("/s/conversation-with-a-longer-id"),
            summary("/s/x"),
            summary("/s//x"),
            codex,
        ];
        let mut marks = SessionMarks::default();
        marks.rename(&sessions[0].key, "Long");
        marks.rename(&sessions[1].key, "Native");
        marks.rename(&sessions[2].key, "Spelling");
        marks.rename(&sessions[3].key, "Codex");
        marks.set_archived(&sessions[2].key, true);
        let listing = marks.arrange(&sessions, &view(false, ""));
        assert_eq!(listing.archived_count, 1);
        assert_eq!(
            listing.projects[0]
                .rows
                .iter()
                .map(|row| (row.summary.key.tab_id(), row.mark.title.as_deref()))
                .collect::<Vec<_>>(),
            [
                (
                    "chat:/s/conversation-with-a-longer-id".to_owned(),
                    Some("Long")
                ),
                ("chat:/s/x".to_owned(), Some("Native")),
                ("codex:/s/x".to_owned(), Some("Codex")),
            ]
        );
        let search = marks.arrange(&sessions, &view(false, "spelling"));
        assert!(search.projects.is_empty());
        assert_eq!(search.archived_count, 1);
        assert_eq!(search.archived[0].summary.key.tab_id(), "chat:/s//x");
    }

    #[test]
    fn pinned_first_and_archive_hidden() {
        let sessions = [
            summary("/s/a"),
            summary("/s/b"),
            summary("/s/c"),
            summary("/s/d"),
        ];
        let mut marks = SessionMarks::default();
        marks.set_pinned(&key("/s/c"), true);
        marks.set_archived(&key("/s/b"), true);
        let listing = marks.arrange(&sessions, &view(false, ""));
        assert_eq!(dirs(&listing.pinned), [key("/s/c")]);
        assert_eq!(shown(&listing)[1..], [key("/s/a"), key("/s/d")]);
        assert!(listing.archived.is_empty());
        assert_eq!(listing.archived_count, 1);
        let listing = marks.arrange(&sessions, &view(true, ""));
        assert_eq!(dirs(&listing.archived), [key("/s/b")]);

        // Archiving unpins; pinning brings a session back from the archive.
        marks.set_archived(&key("/s/c"), true);
        assert!(!marks.get(&key("/s/c")).pinned);
        marks.set_pinned(&key("/s/b"), true);
        assert!(!marks.get(&key("/s/b")).archived);
        marks.forget(&key("/s/b"));
        assert_eq!(marks.get(&key("/s/b")), Default::default());
    }

    #[test]
    fn folded_projects_keep_newest_activity_counts_and_active_branch() {
        let mut sessions = [
            changed("/1", "/a", Some(1), Some("match")),
            changed("/2", "/b", Some(5), Some("match")),
            changed("/3", "/a", Some(9), Some("match")),
            changed("/4", "/a", Some(1), Some("match")),
            changed("/5", "/a", Some(1), Some("match")),
            changed("/6", "/b", Some(1), Some("match")),
        ];
        sessions[4].parent = Some(key("/4"));
        let mut marks = SessionMarks::default();
        let active = key("/5");
        let v = View {
            active: Some(&active),
            ..view(false, "")
        };
        let limit = |path: &Path| {
            if path == Path::new("/a") {
                1
            } else {
                usize::MAX
            }
        };
        let folded = marks.arrange_with_limits(&sessions, &v, limit);
        let a = &folded.projects[0];
        assert_eq!(a.path, Path::new("/a"));
        assert_eq!(a.root_count, 3);
        assert_eq!(dirs(&a.rows), [key("/1"), key("/4")]);
        assert!(a.rows[1].on_active_path);
        assert_eq!(folded.projects[1].rows.len(), 2);

        let search = view(false, "match");
        assert_eq!(
            shown(&marks.arrange_with_limits(&sessions, &search, limit)),
            shown(&marks.arrange(&sessions, &search))
        );
        marks.reorder(&sessions, &key("/3"), &key("/1"), false);
        let manual = marks.arrange_with_limits(&sessions, &v, limit);
        assert_eq!(manual.projects[0].rows[0].summary.key, key("/3"));
        assert_eq!(shown(&manual), shown(&marks.arrange(&sessions, &v)));
    }

    #[test]
    fn sessions_group_by_project_latest_first() {
        let sessions = [
            changed("/s/a1", "/a", Some(10), None),
            changed("/s/b1", "/b", Some(30), None),
            changed("/s/a2", "/a", Some(20), None),
            changed("/s/c1", "/c", None, None),
        ];
        let marks = SessionMarks::default();
        let listing = marks.arrange(&sessions, &view(false, ""));
        let projects: Vec<_> = listing
            .projects
            .iter()
            .map(|project| project.path)
            .collect();
        assert_eq!(
            projects,
            [Path::new("/b"), Path::new("/a"), Path::new("/c")]
        );
        assert_eq!(
            shown(&listing),
            ["/s/b1", "/s/a1", "/s/a2", "/s/c1"].map(key)
        );
    }

    #[test]
    fn project_order_survives_reload_and_new_chats_keep_their_automatic_position() {
        let mut sessions = vec![
            changed("/s/a", "/a", Some(90), None),
            changed("/s/b", "/a", Some(80), None),
            changed("/s/c", "/a", Some(70), None),
        ];
        let mut marks = SessionMarks::default();
        marks.reorder(&sessions, &key("/s/a"), &key("/s/c"), true);
        marks = serde_json::from_value(serde_json::to_value(&marks).unwrap()).unwrap();

        sessions.insert(0, changed("/s/new", "/a", Some(100), None));
        let listing = marks.arrange(&sessions, &view(false, ""));
        assert_eq!(
            dirs(&listing.projects[0].rows),
            ["/s/new", "/s/b", "/s/c", "/s/a"].map(key)
        );
    }

    #[test]
    fn drops_stay_within_projects_pins_and_sibling_branches() {
        let mut a1 = changed("/s/a1", "/a", Some(140), None);
        let mut a2 = changed("/s/a2", "/a", Some(135), None);
        a1.parent = Some(key("/s/a"));
        a2.parent = a1.parent.clone();
        let mut c1 = changed("/s/c1", "/a", Some(130), None);
        c1.parent = Some(key("/s/c"));
        let sessions = [
            a1,
            a2,
            c1,
            changed("/s/a", "/a", Some(120), None),
            changed("/s/c", "/a", Some(110), None),
            changed("/s/b", "/b", Some(100), None),
            changed("/s/d", "/b", Some(90), None),
            changed("/s/e", "/b", Some(80), None),
            changed("/s/f", "/b", Some(70), None),
        ];
        let mut marks = SessionMarks::default();
        marks.set_pinned(&key("/s/d"), true);
        marks.set_pinned(&key("/s/e"), true);
        marks.set_archived(&key("/s/f"), true);
        let before = marks.clone();
        for (source, target) in [
            ("/s/a", "/s/b"),
            ("/s/d", "/s/b"),
            ("/s/b", "/s/f"),
            ("/s/a1", "/s/c1"),
            ("/s/a", "/s/a1"),
        ] {
            marks.reorder(&sessions, &key(source), &key(target), true);
        }
        assert_eq!(marks, before);

        marks.reorder(&sessions, &key("/s/a1"), &key("/s/a2"), true);
        marks.reorder(&sessions, &key("/s/c"), &key("/s/a"), false);
        marks.reorder(&sessions, &key("/s/d"), &key("/s/e"), true);
        let listing = marks.arrange(&sessions, &view(false, ""));
        assert_eq!(dirs(&listing.pinned), ["/s/e", "/s/d"].map(key));
        assert_eq!(dirs(&listing.projects[0].rows), ["/s/c", "/s/a"].map(key));
        assert_eq!(
            dirs(&listing.projects[0].rows[1].children),
            ["/s/a2", "/s/a1"].map(key)
        );

        marks.set_pinned(&key("/s/d"), false);
        assert_eq!(marks.get(&key("/s/d")), Default::default());
    }

    #[test]
    fn project_recency_uses_visible_descendants_and_keeps_equal_keys_stable() {
        let first = changed("/s/first", "/z", Some(5), Some("root"));
        let second = changed("/s/second", "/m", Some(10), Some("root"));
        let third = changed("/s/third", "/a", Some(10), Some("root"));
        let mut child = changed("/s/child", "/elsewhere", Some(20), Some("child"));
        child.parent = Some(first.key.clone());
        let sessions = [first, second, third, child];
        let marks = SessionMarks::default();
        let projects = |search| {
            marks
                .arrange(&sessions, &view(false, search))
                .projects
                .into_iter()
                .map(|project| project.path)
                .collect::<Vec<_>>()
        };
        assert_eq!(projects(""), ["/z", "/m", "/a"].map(Path::new));
        assert_eq!(projects("root"), ["/m", "/a", "/z"].map(Path::new));
    }

    #[test]
    fn project_sort_uses_included_descendants_and_preserves_first_seen_ties() {
        let mut child = changed("/s/child", "/elsewhere", Some(50), Some("child"));
        child.parent = Some(key("/s/a1"));
        let sessions = [
            changed("/s/b", "/b", Some(50), Some("root")),
            changed("/s/a1", "/a", None, Some("root")),
            changed("/s/c", "/c", Some(30), Some("root")),
            changed("/s/a2", "/a", Some(10), Some("root")),
            child,
        ];
        let marks = SessionMarks::default();
        let listing = marks.arrange(&sessions, &view(false, ""));
        assert_eq!(shown(&listing), ["/s/b", "/s/a1", "/s/a2", "/s/c"].map(key));
        assert_eq!(
            dirs(&listing.projects[1].rows[0].children),
            [key("/s/child")]
        );
        // Filtering out the newest descendant changes the project order.
        assert_eq!(
            shown(&marks.arrange(&sessions, &view(false, "root"))),
            ["/s/b", "/s/c", "/s/a1", "/s/a2"].map(key)
        );
    }

    #[test]
    fn project_sort_does_not_count_activity_of_detached_pins_or_archived_chats() {
        let mut archived = changed("/s/archived", "/a", Some(200), Some("archived"));
        archived.parent = Some(key("/s/a"));
        let mut pinned = changed("/s/pinned", "/a", Some(100), Some("pinned"));
        pinned.parent = Some(key("/s/a"));
        let sessions = [
            changed("/s/a", "/a", Some(1), Some("ancestor")),
            changed("/s/b", "/b", Some(50), Some("other project")),
            pinned,
            archived,
        ];
        let mut marks = SessionMarks::default();
        marks.set_pinned(&key("/s/pinned"), true);
        marks.set_archived(&key("/s/archived"), true);
        let listing = marks.arrange(&sessions, &view(true, ""));
        assert_eq!(dirs(&listing.pinned), [key("/s/pinned")]);
        assert_eq!(dirs(&listing.archived), [key("/s/archived")]);
        assert_eq!(listing.archived_count, 1);
        assert_eq!(listing.projects[0].path, Path::new("/b"));
        assert_eq!(listing.projects[1].path, Path::new("/a"));
        assert!(listing.projects[1].rows[0].children.is_empty());
    }

    #[test]
    fn mixed_search_preserves_unicode_and_clears_longer_ascii_matches() {
        let rows = [
            changed("/a", "/w", None, Some("LONG TITLE")),
            changed("/b", "/w", None, Some("a")),
            changed("/c", "/w", None, Some("ΟΣ")),
        ];
        let marks = SessionMarks::default();
        assert_eq!(
            shown(&marks.arrange(&rows, &view(false, "TITLE"))),
            [key("/a")]
        );
        assert_eq!(
            shown(&marks.arrange(&rows, &view(false, "ος"))),
            [key("/c")]
        );
    }

    #[test]
    fn search_matches_titles_and_reaches_the_archive() {
        let sessions = [
            changed("/s/a", "/w", Some(0), Some("Почини сборку релиза")),
            changed("/s/b", "/w", Some(0), Some("Обзор тестов")),
            changed("/s/c", "/w", Some(0), None),
            changed("/s/d", "/w", Some(0), Some("Сборка")),
        ];
        let mut marks = SessionMarks::default();
        marks.rename(&key("/s/c"), "Ночная СБОРКА");
        marks.set_archived(&key("/s/d"), true);
        let listing = marks.arrange(&sessions, &view(false, "  сборк "));
        assert_eq!(shown(&listing), ["/s/a", "/s/c", "/s/d"].map(key));
        assert_eq!(listing.archived_count, 1);
        assert!(shown(&marks.arrange(&sessions, &view(false, "нет такого"))).is_empty());
    }

    #[test]
    fn search_finds_the_displayed_title_of_empty_sessions() {
        let sessions = [
            changed("/s/a", "/w", None, None),
            changed("/s/b", "/w", None, Some("")),
            changed("/s/c", "/w", None, Some(" \n\t ")),
            changed("/s/d", "/w", None, Some("Обзор")),
        ];
        let marks = SessionMarks::default();
        let listing = marks.arrange(&sessions, &view(false, " НОВАЯ СЕССИЯ "));
        assert_eq!(shown(&listing), ["/s/a", "/s/b", "/s/c"].map(key));
    }

    fn linked(id: u128, parent: Option<u128>, title: &str) -> ConversationSummary {
        let mut summary = changed(&format!("/s/{id}"), "/w", Some(id as u64), Some(title));
        summary.parent = parent.map(|id| key(&format!("/s/{id}")));
        summary
    }

    #[test]
    fn children_are_nested_recursively_and_search_keeps_only_their_ancestry() {
        let sessions = [
            linked(3, Some(2), "needle"),
            linked(4, Some(1), "sibling"),
            linked(2, Some(1), "worker"),
            linked(1, None, "main"),
        ];
        let marks = SessionMarks::default();
        let listing = marks.arrange(&sessions, &view(false, ""));
        let roots = &listing.projects[0].rows;
        assert_eq!(dirs(roots), [key("/s/1")]);
        assert_eq!(dirs(&roots[0].children), ["/s/4", "/s/2"].map(key));
        assert_eq!(dirs(&roots[0].children[1].children), [key("/s/3")]);
        assert!(roots[0].contains(&key("/s/3")));
        let listing = marks.arrange(&sessions, &view(false, "needle"));
        let root = &listing.projects[0].rows[0];
        assert!(!root.direct_match);
        assert!(!root.children[0].direct_match);
        assert!(root.children[0].children[0].direct_match);
        assert_eq!(dirs(&root.children), [key("/s/2")]);
        assert_eq!(dirs(&root.children[0].children), [key("/s/3")]);
    }

    #[test]
    fn folded_projects_keep_hidden_recency_and_the_whole_active_family() {
        let mut other_project = linked(7, None, "another project");
        other_project.workspace_path = "/other".into();
        let sessions = [
            other_project,
            linked(1, None, "first visible"),
            linked(2, None, "hidden"),
            linked(3, Some(2), "hidden child"),
            linked(4, Some(2), "hidden sibling"),
            linked(10, Some(3), "hidden latest"),
            linked(5, None, "active family"),
            linked(6, Some(5), "active child"),
        ];
        let marks = SessionMarks::default();
        let listing = marks.arrange_with_limits(
            &sessions,
            &View {
                active: Some(&sessions[7].key),
                ..view(false, "")
            },
            |_| 1,
        );
        assert_eq!(listing.projects[0].path, Path::new("/w"));
        assert_eq!(listing.projects[0].latest, 10);
        assert_eq!(listing.projects[0].root_count, 3);
        let rows = &listing.projects[0].rows;
        assert_eq!(dirs(rows), [key("/s/1"), key("/s/5")]);
        assert!(rows.last().unwrap().contains(&key("/s/6")));
        assert!(rows.last().unwrap().on_active_path);
    }

    #[test]
    fn active_path_follows_visible_edges_after_pin_archive_filter_and_cycle_cut() {
        let sessions = [
            linked(1, None, "root"),
            linked(2, Some(1), "side"),
            linked(3, Some(1), "chain"),
            linked(4, Some(3), "child"),
            linked(5, Some(4), "leaf"),
            linked(6, Some(7), "cycle a"),
            linked(7, Some(6), "cycle b"),
        ];
        let mut marks = SessionMarks::default();

        let active_path = |marks: &SessionMarks, active: &ChatKey, archived, search| {
            let listing = marks.arrange(
                &sessions,
                &View {
                    active: Some(active),
                    ..view(archived, search)
                },
            );
            let mut pending: Vec<_> = listing
                .pinned
                .iter()
                .chain(listing.projects.iter().flat_map(|project| &project.rows))
                .chain(&listing.archived)
                .collect();
            let mut path = Vec::new();
            while let Some(row) = pending.pop() {
                assert_eq!(row.on_active_path, row.contains(active));
                if row.on_active_path {
                    path.push(row.index);
                }
                pending.extend(&row.children);
            }
            path
        };

        let leaf = key("/s/5");
        assert_eq!(active_path(&marks, &leaf, false, ""), [0, 2, 3, 4]);
        assert_eq!(active_path(&marks, &key("/s/2"), false, ""), [0, 1]);
        assert!(active_path(&marks, &ChatKey::Codex("/s/5".into()), false, "").is_empty());
        assert!(active_path(&marks, &leaf, false, "side").is_empty());
        assert_eq!(active_path(&marks, &leaf, false, "leaf"), [0, 2, 3, 4]);
        assert!(active_path(&marks, &key("/s/6"), false, "").contains(&5));

        marks.set_pinned(&key("/s/3"), true);
        assert_eq!(active_path(&marks, &leaf, false, ""), [2, 3, 4]);
        marks.set_archived(&key("/s/4"), true);
        marks.set_archived(&leaf, true);
        assert!(active_path(&marks, &leaf, false, "").is_empty());
        assert_eq!(active_path(&marks, &leaf, true, ""), [3, 4]);
    }

    #[test]
    fn missing_parents_and_cycles_do_not_hide_sessions() {
        let sessions = [
            linked(1, Some(99), "orphan"),
            linked(2, Some(3), "cycle a"),
            linked(3, Some(2), "cycle b"),
            linked(4, Some(4), "self"),
        ];
        let marks = SessionMarks::default();
        let listing = marks.arrange(&sessions, &view(false, ""));
        let roots = &listing.projects[0].rows;
        assert_eq!(roots.len(), 3);
        for id in 1..=4 {
            assert!(
                roots
                    .iter()
                    .any(|root| root.contains(&key(&format!("/s/{id}"))))
            );
        }
    }

    #[test]
    fn pin_and_archive_do_not_cascade_to_descendants() {
        let sessions = [
            linked(1, None, "main"),
            linked(2, Some(1), "worker"),
            linked(3, Some(2), "nested"),
        ];
        let mut marks = SessionMarks::default();
        marks.set_pinned(&key("/s/1"), true);
        let listing = marks.arrange(&sessions, &view(false, ""));
        assert_eq!(listing.pinned.len(), 1);
        assert!(listing.pinned[0].contains(&key("/s/3")));
        marks.set_pinned(&key("/s/2"), true);
        let listing = marks.arrange(&sessions, &view(false, ""));
        assert_eq!(listing.pinned.len(), 2);
        assert!(listing.pinned[0].children.is_empty());
        assert!(listing.pinned[1].contains(&key("/s/3")));
        marks.set_archived(&key("/s/2"), true);
        let listing = marks.arrange(&sessions, &view(true, ""));
        assert_eq!(dirs(&listing.archived), [key("/s/2")]);
        assert_eq!(dirs(&listing.projects[0].rows), [key("/s/3")]);
        assert_eq!(listing.archived_count, 1);
    }

    #[test]
    fn marks_round_trip_as_a_map() {
        let mut marks = SessionMarks::default();
        marks.set_pinned(&key("/s/a"), true);
        let json = serde_json::to_value(&marks).expect("json");
        assert_eq!(
            json,
            serde_json::json!({"chat:/s/a": {"title": null, "pinned": true, "archived": false}})
        );
        assert_eq!(serde_json::from_value::<SessionMarks>(json).unwrap(), marks);
        assert!(
            serde_json::from_value::<SessionMarks>(
                serde_json::json!({"chat:/s/a": {"star": true}})
            )
            .is_err()
        );
    }

    #[test]
    fn turn_bookmarks_roundtrip_with_session_metadata_and_forget_with_it() {
        let session = key("/s/bookmarked");
        let mut marks = SessionMarks::default();
        let bookmark = super::TurnBookmark {
            message_id: Some(uuid::Uuid::from_u128(17)),
            revision: Some("saved".into()),
            title: "Original message".into(),
        };
        marks.set_bookmark(&session, 62, Some(bookmark.clone()));
        let encoded = serde_json::to_string(&marks).unwrap();
        let mut reopened: SessionMarks = serde_json::from_str(&encoded).unwrap();
        assert_eq!(
            reopened.bookmarks(&session).unwrap().get(&62),
            Some(&bookmark)
        );

        reopened.set_bookmark(&session, 62, None);
        assert_eq!(reopened, SessionMarks::default());
        reopened.set_bookmark(&session, 62, Some(bookmark));
        reopened.forget(&session);
        assert_eq!(reopened, SessionMarks::default());
    }

    #[test]
    fn native_driver_keys_do_not_collide_and_codex_children_use_the_same_forest() {
        let proteus = summary("/s/shared");
        let codex = ConversationSummary {
            key: ChatKey::Codex("/s/shared".into()),
            preview: Some("Codex parent".into()),
            ..summary("/unused")
        };
        let child = ConversationSummary {
            key: ChatKey::Codex("child".into()),
            parent: Some(codex.key.clone()),
            preview: Some("needle".into()),
            ..summary("/unused")
        };
        let sessions = [proteus, codex, child];
        let mut marks = SessionMarks::default();
        marks.rename(&sessions[0].key, "Core title");
        marks.rename(&sessions[1].key, "Codex title");
        assert_eq!(marks.title(&sessions[0].key), Some("Core title"));
        assert_eq!(marks.title(&sessions[1].key), Some("Codex title"));
        let listing = marks.arrange(&sessions, &view(false, "needle"));
        let roots = &listing.projects[0].rows;
        assert_eq!(dirs(roots), [sessions[1].key.clone()]);
        assert_eq!(dirs(&roots[0].children), [sessions[2].key.clone()]);
        let json = serde_json::to_value(&marks).unwrap();
        assert!(json.get("chat:/s/shared").is_some());
        assert!(json.get("codex:/s/shared").is_some());
    }

    #[test]
    fn cycle_cut_keeps_the_same_edge_when_other_chains_join_it() {
        let mut parents = [
            Some(1),
            Some(2),
            Some(0), // the first walk returns to index 0
            Some(2),
            Some(3), // enter the same cycle from other components
            Some(6),
            Some(7),
            Some(6), // a later walk starts outside a cycle
            None,
            Some(8),
        ];
        super::break_cycles(&mut parents);
        assert_eq!(
            parents,
            [
                None,
                Some(2),
                Some(0),
                Some(2),
                Some(3),
                Some(6),
                None,
                Some(6),
                None,
                Some(8)
            ]
        );
    }
}

#[cfg(test)]
mod preference_upgrade {
    use super::*;

    #[test]
    fn canonical_marks_win_and_empty_updates_do_not_leave_entries() {
        let legacy = if cfg!(windows) {
            "C:/sessions/test"
        } else {
            "/sessions/test"
        };
        let chat = ChatKey::Proteus(legacy.into());
        let id = chat.tab_id();
        let json = serde_json::json!({
            (legacy): {"title": "old", "pinned": true},
            (id): {"title": "new"}
        });
        let mut marks: SessionMarks = serde_json::from_value(json).unwrap();
        assert_eq!(marks.title(&chat), Some("new"));
        assert!(!marks.get(&chat).pinned);
        marks.rename(&chat, "");
        assert_eq!(marks, SessionMarks::default());
        marks.set_bookmark(&chat, 7, None);
        assert_eq!(marks, SessionMarks::default());
    }

    #[test]
    fn old_titles_pins_and_archive_are_preserved_in_canonical_namespace() {
        let marks: SessionMarks = serde_json::from_str(r#"{"/sessions/a":{"title":"Saved","pinned":true},"/sessions/b":{"archived":true},"codex:opaque":{"title":"Codex"}}"#).unwrap();
        assert_eq!(
            marks.title(&ChatKey::Proteus("/sessions/a".into())),
            Some("Saved")
        );
        assert!(marks.get(&ChatKey::Proteus("/sessions/a".into())).pinned);
        assert!(marks.get(&ChatKey::Proteus("/sessions/b".into())).archived);
        assert_eq!(marks.title(&ChatKey::Codex("opaque".into())), Some("Codex"));
        let saved = serde_json::to_value(&marks).unwrap();
        assert!(saved.get("/sessions/a").is_none());
        assert!(saved.get("chat:/sessions/a").is_some());
    }
}
