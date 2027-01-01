//! Older calls are often outside the parent's loaded window. On disclosure
//! only, read the parent's saved, immutable pages. Don't open/resume children,
//! move the reader's cursor, or revive old running/waiting indicators.
use super::*;
use proteus_contracts::app_protocol::AppTranscriptCursor;
use uuid::Uuid;

#[derive(Default)]
pub(in crate::ui::chats) struct ChildReads {
    pending: HashSet<(u64, Uuid)>,
    // One negative cache entry for repeated toggling of a legacy branch.
    last: Option<Missing>,
}

#[derive(PartialEq)]
struct Missing {
    connection: u64,
    parent: Uuid,
    dir: PathBuf,
    updated: Option<u64>,
    children: HashMap<Uuid, PathBuf>,
}

impl Workspace {
    fn missing_names(&self, key: &ChatKey, connection: u64) -> Option<Missing> {
        let dir = key.proteus_dir()?;
        let root = self.sessions.iter().find(|row| row.key == *key)?;
        let parent = root.proteus_session_id.filter(|id| !id.is_nil())?;
        let open = self.chats.get(&key.tab_id());
        let mut children = HashMap::new();
        for row in self
            .sessions
            .iter()
            .filter(|row| row.parent.as_ref() == Some(key))
        {
            let (Some(id), Some(path)) = (row.proteus_session_id, row.key.proteus_dir()) else {
                continue;
            };
            let title = row.preview.as_deref().and_then(caption);
            let role_only = open
                .and_then(|chat| chat.children.get(row))
                .is_some_and(|label| !label.named && title == Some(&label.title));
            if (title.is_none() || role_only) && !id.is_nil() && id != parent {
                children.insert(id, path.to_owned());
            }
        }
        (!children.is_empty()).then(|| Missing {
            connection,
            parent,
            dir: dir.to_owned(),
            updated: root.updated_at_ms,
            children,
        })
    }

    pub(in crate::ui) fn restore_child_names(&mut self, key: &ChatKey, cx: &mut Context<Self>) {
        let Some(api) = self.current_catalog_api() else {
            return;
        };
        let Some(missing) = self.missing_names(key, api.connection_id()) else {
            return;
        };
        let reads = &mut self.session_catalog.child_reads;
        let request = (missing.connection, missing.parent);
        if reads.last.as_ref() == Some(&missing) || !reads.pending.insert(request) {
            return;
        }
        let key = key.clone();
        let read = cx.background_executor().spawn(async move {
            let first = api.initial_history_page(&missing.dir).ok();
            let result = scan(&missing.children, first, |cursor| {
                // This projection omits large tool output but keeps typed bindings.
                api.mobile_archive_page(&missing.dir, cursor).ok()
            });
            (missing, result)
        });
        cx.spawn(async move |this, cx| {
            let (old, (mut titles, complete)) = read.await;
            this.update(cx, |this, cx| {
                this.session_catalog.child_reads.pending.remove(&request);
                let Some(api) = this.current_catalog_api() else {
                    return;
                };
                if api.connection_id() != old.connection {
                    return;
                }
                let Some(mut now) = this.missing_names(&key, old.connection) else {
                    return;
                };
                if now.parent != old.parent || now.dir.as_os_str() != old.dir.as_os_str() {
                    return;
                }
                let mut changed = false;
                for index in 0..this.sessions.len() {
                    let row = &this.sessions[index];
                    let Some(id) = row.proteus_session_id else {
                        continue;
                    };
                    if row.parent.as_ref() == Some(&key)
                        && let Some(path) = now.children.get(&id)
                        && old
                            .children
                            .get(&id)
                            .is_some_and(|d| d.as_os_str() == path.as_os_str())
                        && row.key.proteus_dir().map(Path::as_os_str) == Some(path.as_os_str())
                        && let Some(title) = titles.remove(&id)
                    {
                        this.sessions.make_mut()[index].preview = Some(title);
                        now.children.remove(&id);
                        changed = true;
                    }
                }
                if complete
                    && old.updated == now.updated
                    && !now.children.is_empty()
                    && now
                        .children
                        .iter()
                        .all(|(id, path)| old.children.get(id) == Some(path))
                {
                    this.session_catalog.child_reads.last = Some(now);
                }
                if changed {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }
}

// Keep one page at a time and only the requested captions. A failed read is
// retryable on the next disclosure; a stale cursor must never mix revisions.
pub(super) fn scan(
    children: &HashMap<Uuid, PathBuf>,
    first: Option<AppTranscriptPage>,
    mut older: impl FnMut(&AppTranscriptCursor) -> Option<AppTranscriptPage>,
) -> (HashMap<Uuid, String>, bool) {
    let mut titles = HashMap::new();
    let Some(mut page) = first else {
        return (titles, false);
    };
    let total = page.total;
    let mut cursor = AppTranscriptCursor {
        revision: page.revision.clone(),
        before: total,
        base: None,
    };
    // Cap the cost of expanding a huge imported history with no bindings.
    for index in 0..32 {
        if page.revision.is_empty()
            || page.revision != cursor.revision
            || page.total != total
            || page.start.checked_add(page.messages.len()) != Some(cursor.before)
            || page.messages.is_empty() && total != 0
        {
            return (titles, false);
        }
        for row in page.messages.iter().rev() {
            let mut offer = |session: &AppSubagentSession, name: Option<&str>| {
                if children
                    .get(&session.session_id)
                    .is_some_and(|dir| dir.as_os_str() == session.session_dir.as_os_str())
                    && let Some(title) = name.and_then(caption)
                {
                    titles
                        .entry(session.session_id)
                        .or_insert_with(|| title.to_owned());
                }
            };
            if let Some(agent) = &row.subagent
                && !agent.child_thread_id.is_empty()
                && let Some(session) = &agent.session
            {
                offer(
                    session,
                    agent
                        .description
                        .as_deref()
                        .filter(|name| *name != agent.role),
                );
            }
            if let Some(tool) = &row.tool
                && let Some((_, session)) = task_link(tool)
            {
                offer(&session, task_title(tool).1);
            }
        }
        if titles.len() == children.len() || page.start == 0 {
            return (titles, true);
        }
        if index == 31 {
            break;
        }
        cursor.before = page.start;
        drop(page);
        let Some(next) = older(&cursor) else { break };
        page = next;
    }
    (titles, false)
}
