//! Marks the user keeps on saved sessions on this device: a custom title,
//! pinning, order and the archive. The server knows nothing about them; deleting a
//! session goes to the server and only forgets the marks here.

use std::collections::{BTreeMap, HashMap, btree_map::Entry};
use std::{path::Path, sync::Arc};

use crate::conversations::ConversationSummary;
use proteus_tabs::ChatKey;
use serde::{Deserialize, Serialize};

/// Longest custom title kept; longer input is cut.
pub(crate) const TITLE_LIMIT: usize = 120;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionMark {
    pub title: Option<String>,
    pub pinned: bool,
    pub archived: bool,
    // Preserve the existing persisted rank: for pins it orders shortcuts.
    #[serde(skip_serializing_if = "Option::is_none")]
    order: Option<usize>,
    /// An independent sibling rank is only needed while pinned.
    #[serde(skip_serializing_if = "Option::is_none")]
    tree_order: Option<usize>,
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

/// A shortcut and its tree row have separate UI identities, not separate chats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SessionPlace {
    Tree,
    Shortcut,
}

impl SessionMark {
    fn tree_order(&self) -> Option<usize> {
        if self.pinned {
            self.tree_order
        } else {
            self.order
        }
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Marks by canonical driver-neutral conversation id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct SessionMarks(Arc<BTreeMap<String, SessionMark>>);

impl Default for SessionMarks {
    fn default() -> Self {
        // Empty preference projections are frequent; don't allocate a map for each.
        static EMPTY: std::sync::LazyLock<Arc<BTreeMap<String, SessionMark>>> =
            std::sync::LazyLock::new(Default::default);
        Self(Arc::clone(&EMPTY))
    }
}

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
        Ok(if marks.is_empty() {
            Self::default()
        } else {
            Self(Arc::new(marks))
        })
    }
}

fn key(conversation: &ChatKey) -> String {
    conversation.tab_id()
}

static UNMARKED: std::sync::LazyLock<SessionMark> = std::sync::LazyLock::new(SessionMark::default);

enum LayoutMarks<'a> {
    Unmarked,
    Compact {
        slots: Vec<u8>,
        dictionary: Vec<&'a SessionMark>,
    },
    Dense(Vec<&'a SessionMark>),
}

impl<'a> LayoutMarks<'a> {
    fn for_catalog(
        stored: &'a BTreeMap<String, SessionMark>,
        sessions: &[ConversationSummary],
    ) -> (Self, bool) {
        if stored.is_empty() {
            return (Self::Unmarked, false);
        }
        let mut manually_ordered = false;
        let unmarked = &*UNMARKED;
        let mut id = String::new();
        let mut lookup = |summary: &ConversationSummary| {
            summary.key.with_tab_id_parts(|prefix, value| {
                id.clear();
                id.reserve(prefix.len() + value.len());
                id.push_str(prefix);
                id.push_str(value);
            });
            let mark = stored.get(id.as_str());
            manually_ordered |= mark.is_some_and(|mark| mark.tree_order().is_some());
            mark
        };
        // Keep one small ordinal per row when there are few distinct marks.
        // A duplicate catalog row takes the same ordinal, not another pointer.
        if stored.len() <= 8 && sessions.len() >= 256 {
            let dictionary = std::iter::once(unmarked)
                .chain(stored.values())
                .collect::<Vec<_>>();
            let slots =
                if let Some((key, mark)) = stored.first_key_value().filter(|_| stored.len() == 1) {
                    // A single saved title, archive or pin needs no joined ID.
                    sessions
                        .iter()
                        .map(|summary| {
                            let same = summary.key.with_tab_id_parts(|prefix, payload| {
                                key.strip_prefix(prefix) == Some(payload)
                            });
                            manually_ordered |= same && mark.tree_order().is_some();
                            u8::from(same)
                        })
                        .collect()
                } else {
                    sessions
                        .iter()
                        .map(|summary| {
                            lookup(summary).map_or(0, |mark| {
                                1 + dictionary[1..]
                                    .iter()
                                    .position(|&entry| std::ptr::eq(entry, mark))
                                    .expect("the layout dictionary contains all stored marks")
                                    as u8
                            })
                        })
                        .collect()
                };
            (Self::Compact { slots, dictionary }, manually_ordered)
        } else {
            let marks = sessions
                .iter()
                .map(|summary| lookup(summary).unwrap_or(unmarked))
                .collect();
            (Self::Dense(marks), manually_ordered)
        }
    }

    fn at(&self, row: usize, unmarked: &'a SessionMark) -> &'a SessionMark {
        match self {
            Self::Unmarked => unmarked,
            Self::Compact { slots, dictionary } => dictionary[usize::from(slots[row])],
            Self::Dense(marks) => marks[row],
        }
    }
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
        let key = key(dir);
        // Preference snapshots share the marks until an actual edit. A no-op
        // on a shared map only inspects the one affected mark.
        let Some(marks) = Arc::get_mut(&mut self.0) else {
            let previous = self.0.get(&key);
            let mut mark = previous.cloned().unwrap_or_default();
            change(&mut mark);
            if mark.is_empty() {
                if previous.is_some() {
                    Arc::make_mut(&mut self.0).remove(&key);
                }
            } else if previous != Some(&mark) {
                Arc::make_mut(&mut self.0).insert(key, mark);
            }
            return;
        };
        match marks.entry(key) {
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

    /// Replay local edits without dropping labels or pins on unrelated chats.
    pub(crate) fn apply_changes(&mut self, before: &Self, after: &Self) {
        if Arc::ptr_eq(&before.0, &after.0) {
            return;
        }
        let marks = Arc::make_mut(&mut self.0);
        marks.retain(|key, _| !before.0.contains_key(key) || after.0.contains_key(key));
        for (key, mark) in after.0.iter() {
            if before.0.get(key) != Some(mark) {
                marks.insert(key.clone(), mark.clone());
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
            if pinned && mark.archived {
                mark.tree_order = None;
                mark.order = None;
            } else if pinned && !mark.pinned {
                mark.tree_order = mark.order.take();
            } else if !pinned && mark.pinned {
                mark.order = mark.tree_order.take();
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
                mark.tree_order = None;
                mark.order = None;
            }
            mark.archived = archived;
            if archived {
                mark.pinned = false;
            }
        });
    }

    pub fn forget(&mut self, dir: &ChatKey) {
        let key = key(dir);
        if self.0.contains_key(&key) {
            Arc::make_mut(&mut self.0).remove(&key);
        }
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
        place: SessionPlace,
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
        let Some((group, at)) = sibling_group(&listing, source, target, place) else {
            return;
        };
        // Keep only catalog references while writing the new ranks.
        let mut order: Vec<_> = group.iter().map(|row| &sessions[row.index].key).collect();
        drop(listing);
        let before = order.get(at + usize::from(after)).copied();
        if crate::order::move_before(&mut order, &source, before.as_ref()) {
            for (rank, key) in order.into_iter().enumerate() {
                self.change(key, |mark| {
                    if place == SessionPlace::Tree && mark.pinned {
                        mark.tree_order = Some(rank);
                    } else {
                        mark.order = Some(rank);
                    }
                });
            }
        }
    }

    /// Build a summary-only forest. Pins and archive membership belong to
    /// each session independently; neither action moves its descendants.
    pub fn arrange<'a>(&'a self, sessions: &'a [ConversationSummary], view: &View) -> Listing<'a> {
        self.arrange_with_limits(sessions, view, |_| usize::MAX)
    }

    /// An open project may need only a prefix and the active branch; a
    /// closed one (None) needs only its heading and root count.
    pub fn arrange_with_limits<'a, Limit: Into<Option<usize>>>(
        &'a self,
        sessions: &'a [ConversationSummary],
        view: &View,
        root_limit: impl Fn(&Path) -> Limit,
    ) -> Listing<'a> {
        let search = view.search.trim().to_lowercase();
        let searching = !search.is_empty();
        let (marks, manually_ordered) = LayoutMarks::for_catalog(&self.0, sessions);
        let unmarked = &*UNMARKED;
        let mark_at = |row| marks.at(row, unmarked);
        let mut archived_count = 0;
        let mut pinned = Vec::new();
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Inclusion {
            Hidden,
            Ancestor,
            Direct,
        }
        let mut included: Vec<_> = if searching {
            // Reuse a prepared needle only on nontrivial repeated searches.
            let finder = (sessions.len() >= 8 && search.len() >= 4)
                .then(|| memchr::memmem::Finder::new(search.as_bytes()));
            let mut folded = String::new();
            sessions
                .iter()
                .enumerate()
                .map(|(index, summary)| {
                    let mark = mark_at(index);
                    let matches = title_holds(summary, mark, &search, finder.as_ref(), &mut folded);
                    archived_count += usize::from(matches && mark.archived);
                    if matches {
                        Inclusion::Direct
                    } else {
                        Inclusion::Hidden
                    }
                })
                .collect()
        } else {
            (0..sessions.len())
                .map(|index| {
                    let mark = mark_at(index);
                    archived_count += usize::from(mark.archived);
                    // Shortcuts are leaves, independent of the project visibility
                    // budget. Search uses only the original tree, once per hit.
                    if mark.pinned && !mark.archived {
                        let summary = &sessions[index];
                        pinned.push(Row {
                            index,
                            summary,
                            mark,
                            place: SessionPlace::Shortcut,
                            direct_match: true,
                            on_active_path: view.active == Some(&summary.key),
                            children: Vec::new(),
                        });
                    }
                    if !mark.archived || view.archived {
                        Inclusion::Direct
                    } else {
                        Inclusion::Hidden
                    }
                })
                .collect()
        };
        // A search with no rows has neither visible ancestry nor an archive count.
        if searching && !included.contains(&Inclusion::Direct) {
            return Listing::default();
        }
        let (parents, sparse) = resolve_parents(sessions, mark_at);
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
        let mut children = Children::new(next_sibling.len(), sparse);
        // Record roots in the reused slot instead of keeping another vector
        // that is almost as large as a mostly flat catalog.
        const ROOT: usize = usize::MAX;
        for i in 0..next_sibling.len() {
            if included[i] == Inclusion::Hidden {
                continue;
            }
            let parent = next_sibling[i];
            match parent.filter(|parent| included[*parent] != Inclusion::Hidden) {
                Some(parent) => {
                    let (first, last, len) = children.entry(parent);
                    if *len == 0 {
                        *first = i;
                    } else {
                        next_sibling[*last] = Some(i);
                    }
                    *last = i;
                    *len += 1;
                    next_sibling[i] = None;
                }
                None => next_sibling[i] = Some(ROOT),
            }
        }
        let make_row = |index: usize| Row {
            index,
            place: SessionPlace::Tree,
            summary: &sessions[index],
            mark: mark_at(index),
            direct_match: included[index] == Inclusion::Direct,
            on_active_path: view.active == Some(&sessions[index].key),
            children: Vec::with_capacity(children.get(index).map_or(0, |(_, _, len)| len)),
        };
        pinned.sort_by_key(|row| row.mark.order);
        let mut listing = Listing {
            pinned,
            archived_count,
            ..Listing::default()
        };
        let mut project_indices = HashMap::new();
        let mut pending = Vec::new();
        let roots = (0..sessions.len()).filter(|&i| {
            included[i] != Inclusion::Hidden
                && (next_sibling.is_empty() || next_sibling[i] == Some(ROOT))
        });
        for root in roots {
            let mark = mark_at(root);
            let project = if mark.archived {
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
                            root_count: 0,
                            // A later row may sort ahead of the current prefix.
                            limit: root_limit(path).into().map(|limit| {
                                if manually_ordered || searching {
                                    usize::MAX
                                } else {
                                    limit
                                }
                            }),
                        });
                        index
                    })
                };
                let project = &mut listing.projects[index];
                project.root_count += 1;
                if project
                    .limit
                    .is_none_or(|limit| project.root_count > limit && active_root != Some(root))
                {
                    // The folder order does not depend on hidden descendants.
                    continue;
                }
                Some(project)
            };
            // Only unfinished ancestors need a stack. Build each row in sibling
            // order, using its completed children as the cursor until sorting.
            let mut row = make_row(root);
            loop {
                let child = match row.children.last() {
                    Some(previous) => next_sibling[previous.index],
                    None => children
                        .get(row.index)
                        .and_then(|(first, _, len)| (len != 0).then_some(first)),
                };
                if let Some(child) = child {
                    pending.push(row);
                    row = make_row(child);
                    continue;
                }
                sort_siblings(&mut row.children);
                let Some(mut parent) = pending.pop() else {
                    break;
                };
                parent.on_active_path |= row.on_active_path;
                parent.children.push(row);
                row = parent;
            }
            if let Some(project) = project {
                project.rows.push(row);
            } else {
                listing.archived.push(row);
            }
        }
        drop(project_indices);
        for project in &mut listing.projects {
            sort_siblings(&mut project.rows);
        }
        // Sort by the visible folder label, not by the last activity of a
        // running chat. Same-name folders retain their order across reloads.
        listing.projects.sort_by_cached_key(|project| {
            let name = project.path.file_name().unwrap_or(project.path.as_os_str());
            let folded = name.to_string_lossy().to_lowercase();
            let folded = if folded.contains('ё') {
                folded.replace('ё', "е")
            } else {
                folded
            };
            (folded, project.path)
        });
        listing
    }
}

/// Resolve the last matching row for each exact driver key. Most chats have
/// no parent; a few stored branches don't need an index of every root.
fn resolve_parents<'a>(
    sessions: &[ConversationSummary],
    mark_at: impl Fn(usize) -> &'a SessionMark,
) -> (Vec<Option<usize>>, bool) {
    let missing = sessions.len();
    let with_parents = || {
        sessions
            .iter()
            .enumerate()
            .filter_map(|(index, row)| Some((index, row.parent.as_ref()?)))
    };
    // Inspect only a bounded number of references before deciding to use
    // the dense path; long all-child catalogs keep one full index.
    let limit = 32.min(sessions.len() / 8);
    let requested: Vec<_> = with_parents().take(limit + 1).collect();
    if requested.is_empty() {
        return (Vec::new(), true);
    }
    let sparse = requested.len() <= limit;
    let mut parents = Vec::new();
    let mut set_parent = |i, parent| {
        let mark = mark_at(i);
        // Only the archive boundary separates related chats. Pinning adds a
        // shortcut and cannot move a child (even across workspace paths).
        if parent != missing && parent != i && mark.archived == mark_at(parent).archived {
            if parents.is_empty() {
                parents.resize(sessions.len(), None);
            }
            parents[i] = Some(parent);
        }
    };
    if sparse {
        let mut by_id: HashMap<_, _> = requested.iter().map(|&(_, key)| (key, missing)).collect();
        let mut unresolved = by_id.len();
        for (index, row) in sessions.iter().enumerate().rev() {
            if let Some(position) = by_id.get_mut(&row.key)
                && *position == missing
            {
                *position = index;
                unresolved -= 1;
                if unresolved == 0 {
                    break;
                }
            }
        }
        for (i, key) in requested {
            set_parent(i, by_id[key]);
        }
    } else {
        let by_id: HashMap<_, _> = sessions
            .iter()
            .enumerate()
            .map(|(i, row)| (&row.key, i))
            .collect();
        for (i, key) in with_parents() {
            if let Some(&parent) = by_id.get(key) {
                set_parent(i, parent);
            }
        }
    }
    if !parents.is_empty() {
        break_cycles(&mut parents);
    }
    (parents, sparse)
}

type Siblings = (usize, usize, usize);

enum Children {
    Dense(Vec<Siblings>),
    Sparse(HashMap<usize, Siblings>),
}

impl Children {
    fn new(rows: usize, sparse: bool) -> Self {
        if rows != 0 && sparse {
            Self::Sparse(HashMap::new())
        } else {
            Self::Dense(vec![(0, 0, 0); rows])
        }
    }

    fn entry(&mut self, parent: usize) -> &mut Siblings {
        match self {
            Self::Dense(children) => &mut children[parent],
            Self::Sparse(children) => children.entry(parent).or_default(),
        }
    }

    fn get(&self, parent: usize) -> Option<Siblings> {
        match self {
            Self::Dense(children) => children.get(parent).copied(),
            Self::Sparse(children) => children.get(&parent).copied(),
        }
    }
}

/// New chats keep their automatic position ahead of manually ordered siblings.
fn sort_siblings(rows: &mut [Row<'_>]) {
    if rows.len() > 1 && rows.iter().any(|row| row.mark.tree_order().is_some()) {
        rows.sort_by_key(|row| row.mark.tree_order());
    }
}

fn sibling_group<'r, 's>(
    listing: &'r Listing<'s>,
    source: &ChatKey,
    target: &ChatKey,
    place: SessionPlace,
) -> Option<(&'r [Row<'s>], usize)> {
    let mut pending = Vec::new();
    if place == SessionPlace::Shortcut {
        pending.push(listing.pinned.as_slice());
    } else {
        pending.extend(
            listing
                .projects
                .iter()
                .map(|project| project.rows.as_slice()),
        );
    }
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
    pub place: SessionPlace,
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
        .unwrap_or(if summary.parent.is_some() { "Субагент" } else { UNTITLED_SESSION })
}

fn title_holds(
    summary: &ConversationSummary,
    mark: &SessionMark,
    search: &str,
    finder: Option<&memchr::memmem::Finder<'_>>,
    folded: &mut String,
) -> bool {
    let contains = |title: &str| match finder {
        Some(finder) => finder.find(title.as_bytes()).is_some(),
        None => title.contains(search),
    };
    let title = mark
        .title
        .as_deref()
        .unwrap_or_else(|| preview_title(summary));
    // Reuse one buffer across ASCII titles. Unicode lowercasing can depend
    // on neighboring characters (e.g. final sigma), so keep str semantics.
    if !title.is_ascii() {
        return contains(&title.to_lowercase());
    }
    folded.clear();
    folded.push_str(title);
    folded.make_ascii_lowercase();
    contains(folded)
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
    limit: Option<usize>,
}

/// Apply the device's project pin/rank overrides to the alphabetical groups.
pub(crate) fn sort_projects(projects: &mut [Project<'_>], prefs: &crate::preferences::Preferences) {
    if prefs.pinned_projects.is_empty() && prefs.project_order.is_empty() {
        return;
    }
    // Stable: new folders keep the catalog's alphabetical order after ranked ones.
    projects.sort_by_cached_key(|project| {
        (
            !prefs.pinned_projects.contains(project.path),
            prefs
                .project_order
                .get(project.path)
                .copied()
                .unwrap_or(usize::MAX),
        )
    });
}

#[derive(Default)]
pub struct Listing<'a> {
    pub pinned: Vec<Row<'a>>,
    /// Projects in alphabetical folder order, independent of message activity.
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

    use super::{SessionMarks, SessionPlace, View};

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
    fn compact_catalog_marks_keep_exact_persisted_identity_and_pins() {
        let mut catalog: Vec<_> = (0..300)
            .map(|row| summary(&format!("/unknown/{row}")))
            .collect();
        let plain = key("/s/one");
        let spelling = key("/s//one");
        let driver = ChatKey::Codex("/s/one".into());
        catalog[2].key = plain.clone();
        catalog[14].key = spelling.clone();
        catalog[32].key = driver.clone();
        catalog[299].key = spelling.clone();
        let mut marks = SessionMarks::default();
        marks.rename(&plain, "Native");
        marks.rename(&spelling, "Spelling");
        marks.set_archived(&spelling, true);
        marks.rename(&driver, "External");
        marks.set_pinned(&driver, true);
        marks.change(&key("/unavailable"), |mark| mark.order = Some(0));
        let (index, ordered) = super::LayoutMarks::for_catalog(&marks.0, &catalog);
        assert!(matches!(index, super::LayoutMarks::Compact { .. }));
        assert!(
            !ordered,
            "a missing saved rank must not disable the folded limit"
        );
        for (row, session) in catalog.iter().enumerate() {
            assert_eq!(index.at(row, &super::UNMARKED), &marks.get(&session.key));
        }
        let visible = marks.arrange_with_limits(&catalog, &view(false, ""), |_| 5);
        assert_eq!(dirs(&visible.pinned), [driver.clone()]);
        assert_eq!(visible.archived_count, 2);
        assert_eq!(visible.projects[0].root_count, 298);
        assert_eq!(visible.projects[0].rows.len(), 5);
        let search = marks.arrange_with_limits(&catalog, &view(false, "spelling"), |_| 5);
        assert_eq!(search.archived_count, 2);
        assert_eq!(
            search
                .archived
                .iter()
                .map(|row| row.index)
                .collect::<Vec<_>>(),
            [14, 299]
        );
        assert!(search.pinned.is_empty() && search.projects.is_empty());
        let search = marks.arrange_with_limits(&catalog, &view(false, "external"), |_| 5);
        assert!(search.pinned.is_empty());
        assert_eq!(shown(&search), [driver]);
        assert!(search.projects[0].rows[0].mark.pinned);
    }

    #[test]
    fn duplicate_rows_share_mark_ordinals_without_losing_any_marks() {
        let mut catalog: Vec<_> = (0..300)
            .map(|row| summary(&format!("/other/{row}")))
            .collect();
        let first = key("/duplicate");
        let last = ChatKey::Codex("opaque:id".into());
        let mut marks = SessionMarks::default();
        marks.rename(&first, "First");
        marks.set_pinned(&first, true);
        marks.rename(&last, "Last");
        marks.change(&last, |mark| mark.order = Some(2));
        for row in [2, 11, 43].into_iter().chain(111..192) {
            catalog[row].key = first.clone();
        }
        catalog[299].key = last;
        let (index, ordered) = super::LayoutMarks::for_catalog(&marks.0, &catalog);
        assert!(matches!(index, super::LayoutMarks::Compact { .. }));
        assert!(ordered);
        for (row, session) in catalog.iter().enumerate() {
            assert_eq!(index.at(row, &super::UNMARKED), &marks.get(&session.key));
        }
    }

    #[test]
    fn shortcut_order_and_tree_order_survive_reopen_and_unpin_independently() {
        let rows = [summary("/a"), summary("/b"), summary("/c")];
        let [a, b, c] = ["/a", "/b", "/c"].map(key);
        // Older preferences saved the pinned-list rank in `order`.
        let mut marks: SessionMarks = serde_json::from_str(
            r#"{"chat:/a":{"pinned":true,"order":1},"chat:/b":{"pinned":true,"order":0}}"#,
        )
        .unwrap();
        let v = view(false, "");
        let listing = marks.arrange(&rows, &v);
        assert_eq!(dirs(&listing.pinned), [b.clone(), a.clone()]);
        assert_eq!(dirs(&listing.projects[0].rows), ["/a", "/b", "/c"].map(key));
        marks.reorder(&rows, &c, &a, SessionPlace::Tree, false);
        marks.set_pinned(&c, true);
        marks.reorder(&rows, &c, &b, SessionPlace::Shortcut, true);
        let mut reopened: SessionMarks =
            serde_json::from_value(serde_json::to_value(&marks).unwrap()).unwrap();
        let listing = reopened.arrange(&rows, &v);
        assert_eq!(dirs(&listing.pinned), ["/b", "/c", "/a"].map(key));
        assert_eq!(dirs(&listing.projects[0].rows), ["/c", "/a", "/b"].map(key));
        reopened.set_pinned(&c, false);
        let listing = reopened.arrange(&rows, &v);
        assert_eq!(dirs(&listing.pinned), [b, a]);
        assert_eq!(dirs(&listing.projects[0].rows), ["/c", "/a", "/b"].map(key));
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
        assert_eq!(
            shown(&listing)[1..],
            [key("/s/a"), key("/s/c"), key("/s/d")]
        );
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
    fn folded_projects_keep_counts_and_active_branch() {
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
        marks.reorder(&sessions, &key("/3"), &key("/1"), SessionPlace::Tree, false);
        let manual = marks.arrange_with_limits(&sessions, &v, limit);
        assert_eq!(manual.projects[0].rows[0].summary.key, key("/3"));
        assert_eq!(shown(&manual), shown(&marks.arrange(&sessions, &v)));
    }

    #[test]
    fn closed_project_keeps_its_heading_without_building_even_the_active_branch() {
        let mut rows = [
            changed("/parent", "/closed", Some(1), Some("earlier")),
            changed("/child", "/child-workspace", Some(40), Some("MATCH")),
            changed("/sibling", "/closed", Some(2), Some("match again")),
            changed("/show", "/open", Some(20), Some("match in open")),
            changed("/pinned", "/closed", Some(8), Some("match pinned")),
            changed("/archived", "/closed", Some(80), Some("match archived")),
        ];
        rows[1].parent = Some(rows[0].key.clone());
        let mut marks = SessionMarks::default();
        marks.set_pinned(&rows[4].key, true);
        marks.set_archived(&rows[5].key, true);
        marks.reorder(&rows, &rows[2].key, &rows[0].key, SessionPlace::Tree, false);

        for search in ["", "mAtCh"] {
            let v = View {
                archived: true,
                search,
                active: Some(&rows[1].key),
            };
            let complete = marks.arrange(&rows, &v);
            let closed = marks.arrange_with_limits(&rows, &v, |path| {
                (path != Path::new("/closed")).then_some(5)
            });
            let heads = |list: &super::Listing<'_>| {
                list.projects
                    .iter()
                    .map(|p| (p.path.to_path_buf(), p.root_count))
                    .collect::<Vec<_>>()
            };
            assert_eq!(heads(&closed), heads(&complete));
            assert_eq!(closed.projects[0].path, Path::new("/closed"));
            assert_eq!(closed.projects[0].root_count, 3);
            assert!(closed.projects[0].rows.is_empty());
            assert_eq!(
                dirs(&closed.projects[1].rows),
                dirs(&complete.projects[1].rows)
            );
            assert_eq!(dirs(&closed.pinned), dirs(&complete.pinned));
            assert_eq!(dirs(&closed.archived), dirs(&complete.archived));
            assert_eq!(closed.archived_count, complete.archived_count);
            assert!(
                complete.projects[0]
                    .rows
                    .iter()
                    .any(|row| row.on_active_path),
                "reopening exposes the active branch again"
            );
        }
    }

    #[test]
    fn sessions_group_by_project_alphabetically() {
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
            [Path::new("/a"), Path::new("/b"), Path::new("/c")]
        );
        assert_eq!(
            shown(&listing),
            ["/s/a1", "/s/a2", "/s/b1", "/s/c1"].map(key)
        );
    }

    #[test]
    fn creation_order_survives_parallel_updates_late_rows_and_manual_ranks() {
        use crate::conversations::CatalogRows;
        use proteus_contracts::app_protocol::AppSessionSummary;

        let row = |id, updated| {
            AppSessionSummary::new(
                format!("/s/{id}").into(),
                uuid::Uuid::from_u128(id),
                "/w".into(),
                1,
                Some(updated),
                None,
            )
        };
        let mut catalog = CatalogRows::default();
        let mut marks = SessionMarks::default();
        let v = view(false, "");
        catalog.refresh_core(vec![row(3, 30), row(1, 90)]);
        assert_eq!(
            shown(&marks.arrange(&catalog, &v)),
            ["/s/3", "/s/1"].map(key)
        );
        // Chat 2 was created before 3 but only now received its first input.
        for active in [1, 2, 3, 1] {
            catalog.refresh_core(
                [3, 2, 1]
                    .map(|id| row(id, if id == active { 500 } else { 100 }))
                    .into(),
            );
            assert_eq!(
                shown(&marks.arrange(&catalog, &v)),
                ["/s/3", "/s/2", "/s/1"].map(key)
            );
        }
        marks.reorder(
            &catalog,
            &key("/s/1"),
            &key("/s/3"),
            SessionPlace::Tree,
            false,
        );
        let saved: SessionMarks =
            serde_json::from_value(serde_json::to_value(marks).unwrap()).unwrap();
        catalog.refresh_core(vec![row(4, 40), row(3, 30), row(2, 800), row(1, 10)]);
        assert_eq!(
            shown(&saved.arrange(&catalog, &v)),
            ["/s/4", "/s/1", "/s/3", "/s/2"].map(key)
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
        marks.reorder(
            &sessions,
            &key("/s/a"),
            &key("/s/c"),
            SessionPlace::Tree,
            true,
        );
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
            ("/s/d", "/s/a"),
            ("/s/b", "/s/f"),
            ("/s/a1", "/s/c1"),
            ("/s/a", "/s/a1"),
        ] {
            marks.reorder(
                &sessions,
                &key(source),
                &key(target),
                SessionPlace::Tree,
                true,
            );
        }
        marks.reorder(
            &sessions,
            &key("/s/d"),
            &key("/s/b"),
            SessionPlace::Shortcut,
            true,
        );
        assert_eq!(marks, before);

        marks.reorder(
            &sessions,
            &key("/s/a1"),
            &key("/s/a2"),
            SessionPlace::Tree,
            true,
        );
        marks.reorder(
            &sessions,
            &key("/s/c"),
            &key("/s/a"),
            SessionPlace::Tree,
            false,
        );
        marks.reorder(
            &sessions,
            &key("/s/d"),
            &key("/s/e"),
            SessionPlace::Shortcut,
            true,
        );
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
    fn folder_order_uses_the_label_and_survives_activity_and_catalog_reversal() {
        let mut sessions = [
            changed("/1", "/one/ФинУчет", Some(20), None),
            changed("/2", "/two/уат", Some(13), None),
            changed("/3", "/one/TMS OZON", None, None),
            changed("/4", "/two/ati", Some(1), None),
            changed("/5", "/one/ATI", Some(10), None),
            changed("/6", "/two/Ёлка", Some(2), None),
        ];
        let marks = SessionMarks::default();
        for _ in 0..2 {
            let listing = marks.arrange(&sessions, &view(false, ""));
            assert_eq!(
                shown(&listing),
                ["/5", "/4", "/3", "/6", "/2", "/1"].map(key)
            );
            sessions.reverse();
            sessions[0].updated_at_ms = Some(500);
        }
    }

    #[test]
    fn filtering_out_a_new_descendant_does_not_move_its_project() {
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
        assert_eq!(shown(&listing), ["/s/a1", "/s/a2", "/s/b", "/s/c"].map(key));
        assert_eq!(
            dirs(&listing.projects[0].rows[0].children),
            [key("/s/child")]
        );
        assert_eq!(
            shown(&marks.arrange(&sessions, &view(false, "root"))),
            ["/s/a1", "/s/a2", "/s/b", "/s/c"].map(key)
        );
    }

    #[test]
    fn alphabetical_projects_retain_pinned_children_but_exclude_archives() {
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
        assert_eq!(listing.projects[0].path, Path::new("/a"));
        assert_eq!(listing.projects[1].path, Path::new("/b"));
        assert_eq!(
            dirs(&listing.projects[0].rows[0].children),
            [key("/s/pinned")]
        );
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
    fn folded_projects_keep_the_whole_active_family() {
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
        assert_eq!(listing.projects[1].path, Path::new("/w"));
        assert_eq!(listing.projects[1].root_count, 3);
        let rows = &listing.projects[1].rows;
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
        assert_eq!(active_path(&marks, &leaf, false, ""), [0, 2, 3, 4]);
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
        assert!(listing.pinned[0].children.is_empty());
        assert!(listing.projects[0].rows[0].contains(&key("/s/3")));
        marks.set_pinned(&key("/s/2"), true);
        let listing = marks.arrange(&sessions, &view(false, ""));
        assert_eq!(listing.pinned.len(), 2);
        assert!(listing.pinned[0].children.is_empty());
        assert!(listing.pinned[1].children.is_empty());
        assert!(listing.projects[0].rows[0].children[0].contains(&key("/s/3")));
        marks.set_archived(&key("/s/2"), true);
        let listing = marks.arrange(&sessions, &view(true, ""));
        assert_eq!(dirs(&listing.archived), [key("/s/2")]);
        assert_eq!(dirs(&listing.projects[0].rows), [key("/s/1"), key("/s/3")]);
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
    fn sparse_catalog_branches_choose_last_matching_driver_and_keep_ancestry() {
        let mut rows: Vec<_> = (0..128)
            .map(|i| changed(&format!("/s/{i}"), "/w", Some(i as u64), None))
            .collect();
        let same = rows[0].key.clone();
        rows[120].key = same.clone();
        rows[121].key = ChatKey::Codex("/s/0".into());
        rows[1].parent = Some(same.clone());
        rows[2].parent = Some(rows[1].key.clone());
        rows[2].preview = Some("needle".into());
        rows[3].parent = Some(same.clone());
        rows[4].parent = Some(same.clone());
        rows[5].parent = Some(ChatKey::Codex("/s/0".into()));
        rows[6].parent = Some(key("/missing"));
        rows[7].parent = Some(rows[8].key.clone());
        rows[8].parent = Some(rows[7].key.clone());
        let mut marks = SessionMarks::default();
        marks.set_archived(&rows[3].key, true);
        marks.set_pinned(&rows[4].key, true);
        let blank = super::SessionMark::default();
        let (parents, sparse) =
            super::resolve_parents(&rows, |i| marks.get_ref(&rows[i].key).unwrap_or(&blank));
        assert!(sparse);
        assert_eq!(
            &parents[..9],
            &[
                None,
                Some(120),
                Some(1),
                None,
                Some(120),
                Some(121),
                None,
                None,
                Some(7)
            ]
        );
        let found = marks.arrange(&rows, &view(false, "needle"));
        let root = &found.projects[0].rows[0];
        assert_eq!((root.index, root.direct_match), (120, false));
        assert_eq!(
            (root.children[0].index, root.children[0].direct_match),
            (1, false)
        );
        assert_eq!(
            (
                root.children[0].children[0].index,
                root.children[0].children[0].direct_match
            ),
            (2, true)
        );
        let active = View {
            active: Some(&rows[2].key),
            ..view(false, "")
        };
        let folded = marks.arrange_with_limits(&rows, &active, |_| 1);
        assert_eq!(folded.pinned[0].index, 4);
        assert_eq!(folded.archived_count, 1);
        assert_eq!(
            folded.projects[0]
                .rows
                .iter()
                .map(|row| row.index)
                .collect::<Vec<_>>(),
            [0, 120]
        );
        assert!(folded.projects[0].rows[1].on_active_path);

        // Extra unresolved references can switch the strategy without
        // changing the row order, ancestry or archive/pin decisions.
        for row in &mut rows[9..40] {
            row.parent = Some(key("/also-missing"));
        }
        let (dense, sparse) =
            super::resolve_parents(&rows, |i| marks.get_ref(&rows[i].key).unwrap_or(&blank));
        assert!(!sparse);
        assert_eq!(dense, parents);
        let after = marks.arrange_with_limits(
            &rows,
            &View {
                active: Some(&rows[2].key),
                ..view(false, "")
            },
            |_| 1,
        );
        assert_eq!(
            after.projects[0]
                .rows
                .iter()
                .map(|row| row.index)
                .collect::<Vec<_>>(),
            [0, 120]
        );
        assert!(after.projects[0].rows[1].on_active_path);
    }

    #[test]
    fn unresolved_and_policy_excluded_edges_need_no_adjacency() {
        let mut rows: Vec<_> = (0..64)
            .map(|index| summary(&format!("/s/{index}")))
            .collect();
        rows[1].parent = Some(rows[0].key.clone());
        rows[2].parent = Some(key("/missing"));
        rows[3].parent = Some(rows[3].key.clone());
        let mut marks = SessionMarks::default();
        marks.set_archived(&rows[1].key, true);
        let blank = super::SessionMark::default();
        let (parents, sparse) =
            super::resolve_parents(&rows, |i| marks.get_ref(&rows[i].key).unwrap_or(&blank));
        assert!(sparse);
        assert!(parents.is_empty());
        let shown = marks.arrange(&rows, &view(false, ""));
        assert_eq!(shown.archived_count, 1);
        assert_eq!(shown.projects[0].root_count, 63);
        assert!(
            shown.projects[0]
                .rows
                .iter()
                .all(|row| row.children.is_empty())
        );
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
    fn preference_snapshots_share_marks_until_a_real_change() {
        let key = ChatKey::Proteus("/sessions/snapshot".into());
        let unrelated = ChatKey::Codex("other:opaque".into());
        let mut original = SessionMarks::default();
        let empty = original.clone();
        original.set_bookmark(&key, 0, None);
        assert!(Arc::ptr_eq(&original.0, &empty.0));
        assert_eq!(serde_json::to_string(&original).unwrap(), "{}");

        original.rename(&key, "Original");
        original.set_pinned(&key, true);
        let mut updated = original.clone();
        assert!(Arc::ptr_eq(&original.0, &updated.0));
        updated.rename(&key, "Original");
        updated.forget(&unrelated);
        assert!(Arc::ptr_eq(&original.0, &updated.0));
        updated.rename(&key, "Updated");
        assert!(!Arc::ptr_eq(&original.0, &updated.0));
        assert_eq!(original.title(&key), Some("Original"));
        assert_eq!(updated.title(&key), Some("Updated"));

        let mut merged = original.clone();
        merged.set_archived(&unrelated, true);
        merged.apply_changes(&original, &updated);
        assert_eq!(merged.title(&key), Some("Updated"));
        assert!(merged.get(&unrelated).archived);
        let retained = merged.clone();
        merged.apply_changes(&updated, &updated);
        assert!(Arc::ptr_eq(&merged.0, &retained.0));
        let wire = serde_json::to_string(&merged).unwrap();
        assert_eq!(serde_json::from_str::<SessionMarks>(&wire).unwrap(), merged);
    }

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
