//! Process children publish their lifecycle in the parent's transcript, not
//! in the HTTP roster of resumed chats. Never resume a child for a label.
use super::*;
use crate::transcript::{
    Change, Entry,
    subagent::{is_task, status, task_caption, task_link},
};
use proteus_contracts::app_protocol::{AppSubagentSession, AppTranscriptTool};

mod saved;
pub(super) use saved::ChildReads;

const UNNAMED: &str = "Субагент №";

// A follow-up message contains new instructions, not a rename. The target
// is the original logical name, even if the spawn has left the live window.
fn task_title(tool: &AppTranscriptTool) -> (&str, Option<&str>) {
    let (role, title) = task_caption(tool);
    if tool.metadata["tool"] == "followup_task" {
        let name = crate::transcript::tool_args(tool)["target"]
            .as_str()
            .map(|s| s.strip_prefix("/root/").unwrap_or(s));
        ("Субагент", name)
    } else {
        (role, title)
    }
}

#[derive(Default, PartialEq)]
pub(super) struct ChildLabels {
    connected: bool,
    labels: HashMap<uuid::Uuid, Label>,
}

#[derive(PartialEq)]
struct Label {
    dir: PathBuf,
    title: String,
    named: bool,
    running: bool,
    waiting: bool,
}

fn caption(text: &str) -> Option<&str> {
    match format::title_excerpt(text) {
        "" | crate::sessions::UNTITLED_SESSION | "Субагент" => None,
        title
            if title
                .strip_prefix(UNNAMED)
                .is_some_and(|n| n.parse::<usize>().is_ok()) =>
        {
            None
        }
        title => Some(title),
    }
}

impl ChildLabels {
    pub(super) fn read(chat: &Chat) -> Self {
        Self::from_entries(chat.session.transcript.entries(), chat.session.connected)
    }

    fn from_entries(entries: &[Entry], connected: bool) -> Self {
        let mut children = Self {
            connected,
            ..Self::default()
        };
        // The newest bound card owns the lifecycle. Its role (often just
        // "editor") must not mask a real name on the saved task, including
        // when Core folded both payloads into one row.
        for row in entries.iter().rev() {
            if let Some(card) = &row.subagent
                && let Some(binding) = &card.session
                && !card.child_thread_id.is_empty()
            {
                children.offer(
                    binding,
                    &card.role,
                    card.description.as_deref(),
                    status(&card.status),
                );
            }
        }
        for row in entries.iter().rev() {
            if let Some(tool) = &row.tool
                && let Some((_, binding)) = task_link(tool)
            {
                // A recorded spawn or followup only acknowledges the call.
                let (role, name) = task_title(tool);
                children.offer(&binding, role, name, "unknown");
            }
        }
        children
    }

    fn offer(&mut self, binding: &AppSubagentSession, role: &str, name: Option<&str>, state: &str) {
        if !binding.session_dir.is_absolute() || binding.session_id.is_nil() {
            return;
        }
        let label = self
            .labels
            .entry(binding.session_id)
            .or_insert_with(|| Label {
                dir: binding.session_dir.clone(),
                title: caption(role).unwrap_or_default().to_owned(),
                named: false,
                running: state == "running",
                waiting: matches!(state, "waiting_approval" | "waiting_input"),
            });
        if !label.named
            && label.dir.as_os_str() == binding.session_dir.as_os_str()
            && let Some(name) = name.and_then(caption)
            && name != role.trim()
        {
            name.clone_into(&mut label.title);
            label.named = true;
        }
    }

    fn get(&self, row: &ConversationSummary) -> Option<&Label> {
        self.by_identity(row.proteus_session_id?, row.key.proteus_dir()?)
    }

    fn by_identity(&self, id: uuid::Uuid, dir: &Path) -> Option<&Label> {
        let label = self.labels.get(&id)?;
        (dir.as_os_str() == label.dir.as_os_str()).then_some(label)
    }
}

impl Workspace {
    pub(in crate::ui) fn child_running(&self, row: &ConversationSummary, _cx: &App) -> bool {
        let Some(parent) = &row.parent else {
            return false;
        };
        self.chats.get(&parent.tab_id()).is_some_and(|open| {
            open.children.connected && open.children.get(row).is_some_and(|label| label.running)
        })
    }

    // A saved child is a document, not a second live Chat. The tab can
    // open from the parent's task link before the catalog knows about it.
    pub(in crate::ui) fn saved_child_running(
        &self,
        target: &crate::ui::chat::readonly::Target,
        row: Option<&ConversationSummary>,
    ) -> bool {
        use proteus_contracts::app_protocol::AppSessionActivityStatus as Status;
        match row
            .and_then(|row| row.activity.as_ref())
            .map(|activity| activity.status)
        {
            Some(Status::WaitingInput | Status::WaitingApproval) => return false,
            Some(Status::Running) => return true,
            _ => {}
        }
        self.chats.get(&target.parent).is_some_and(|open| {
            open.children.connected
                && open
                    .children
                    .by_identity(target.session.session_id, &target.session.session_dir)
                    .is_some_and(|label| label.running)
        })
    }

    // A disconnected stream stops animating, but isn't proof of completion.
    pub(super) fn child_unsettled(&self, row: &ConversationSummary) -> bool {
        row.parent
            .as_ref()
            .and_then(|parent| self.chats.get(&parent.tab_id()))
            .and_then(|open| open.children.get(row))
            .is_some_and(|label| label.running || label.waiting)
    }

    pub(super) fn refresh_child_labels(
        &mut self,
        tab: &str,
        chat: &Entity<Chat>,
        event: &ChatEvent,
        cx: &mut Context<Self>,
    ) {
        // ToolFinished can supply the typed task link *after* SessionBound.
        // Don't scan on text deltas, nested tool progress, or paint.
        match event {
            ChatEvent::CatalogUpdated
            | ChatEvent::SubagentLifecycle { .. }
            | ChatEvent::RunSettled
            | ChatEvent::SessionEntriesChanged {
                change: Change::Spliced { .. },
                ..
            } => {}
            ChatEvent::SessionEntriesChanged { change, .. } => {
                let entries = chat.read(cx).session.transcript.entries();
                let row = match *change {
                    Change::Updated(index) => entries.get(index),
                    Change::Pushed => entries.last(),
                    _ => None,
                };
                if !row.is_some_and(|row| row.tool.as_deref().is_some_and(is_task)) {
                    return;
                }
            }
            ChatEvent::SessionStateChanged(_) => {
                if let Some(open) = self.chats.get_mut(tab).filter(|open| open.view == *chat) {
                    let connected = chat.read(cx).session.connected;
                    if open.children.connected != connected {
                        open.children.connected = connected;
                        if !open.children.labels.is_empty() {
                            cx.notify();
                        }
                    }
                }
                return;
            }
            _ => return,
        }
        let Some(open) = self.chats.get_mut(tab).filter(|open| open.view == *chat) else {
            return;
        };
        let next = ChildLabels::read(chat.read(cx));
        if next != open.children {
            let previous = std::mem::replace(&mut open.children, next);
            self.fill_child_titles(Some((tab, &previous)));
            cx.notify();
        }
    }

    // Core retains a child's parent UUID even when its directory can no
    // longer be resolved. Keep the last searchable caption across that
    // refresh without promoting an automatic label to a manual rename.
    pub(super) fn retain_child_titles(&self, incoming: &mut [AppSessionSummary]) {
        let mut blank = HashMap::new();
        // /sessions returns newest first. Number in creation order, before
        // any filtering, reordering, or archive grouping in the sidebar.
        let mut numbers = HashMap::<_, usize>::new();
        for row in incoming.iter_mut().rev() {
            let Some(parent) = row.parent_session_id else {
                continue;
            };
            let number = numbers.entry(parent).or_default();
            *number += 1;
            if row.preview.as_deref().and_then(caption).is_none() {
                row.preview = Some(format!("{UNNAMED}{number}"));
                blank.insert(row.session_id, row);
            }
        }
        if blank.is_empty() {
            return;
        }
        for old in self.sessions.iter() {
            if let Some(id) = old.proteus_session_id
                && let Some(row) = blank.get_mut(&id)
                && old.key.proteus_dir().map(Path::as_os_str) == Some(row.session_dir.as_os_str())
                && let Some(title) = old.preview.as_deref().and_then(caption)
                // A page can slide out of an *open* parent's transcript too.
                // Let the current card replace the old title only when it
                // actually has a name (a role alone isn't a rename).
                && !old.parent.as_ref()
                    .and_then(|parent| self.chats.get(&parent.tab_id()))
                    .and_then(|open| open.children.get(old))
                    .is_some_and(|label| label.named)
            {
                row.preview = Some(title.to_owned());
            }
        }
    }

    pub(super) fn fill_child_titles(&mut self, previous: Option<(&str, &ChildLabels)>) {
        let chats = &self.chats;
        if let Some((tab, previous)) = previous {
            let Some(open) = chats.get(tab) else { return };
            fill_child_titles_in(&mut self.sessions, Some(previous), |parent, row| {
                parent
                    .with_tab_id_parts(|prefix, payload| tab.strip_prefix(prefix) == Some(payload))
                    .then(|| open.children.get(row))
                    .flatten()
            });
        } else {
            fill_child_titles_in(&mut self.sessions, None, |parent, row| {
                let tab = parent.tab_id();
                chats.get(&tab).and_then(|open| open.children.get(row))
            });
        }
    }
}

fn fill_child_titles_in<'a>(
    sessions: &mut crate::conversations::CatalogRows,
    previous: Option<&ChildLabels>,
    label_for: impl Fn(&ChatKey, &ConversationSummary) -> Option<&'a Label>,
) {
    for index in 0..sessions.len() {
        let row = &sessions[index];
        let Some(parent) = &row.parent else { continue };
        let Some(label) = label_for(parent, row) else {
            continue;
        };
        // Replace our own role fallback when a late task caption arrives,
        // not a real catalog preview. Manual names stay in SessionMarks.
        let preview = row.preview.as_deref().unwrap_or_default();
        if !label.title.is_empty()
            && preview != label.title
            && (caption(preview).is_none()
                || previous
                    .and_then(|old| old.get(row))
                    .is_some_and(|old| preview == old.title && (label.named || !old.named)))
        {
            sessions.make_mut()[index].preview = Some(label.title.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::prefs;
    use proteus_contracts::app_protocol::AppTranscriptMessage;
    use serde_json::json;
    use uuid::Uuid;

    fn catalog() -> Vec<AppSessionSummary> {
        (1..=3)
            .map(|n| {
                let mut row = AppSessionSummary::new(
                    format!("/synthetic/{n}").into(),
                    Uuid::from_u128(n),
                    "/synthetic".into(),
                    0,
                    None,
                    None,
                );
                row.parent_session_id = (n > 1).then_some(Uuid::from_u128(1));
                row
            })
            .collect()
    }

    fn task() -> AppTranscriptMessage {
        serde_json::from_value(json!({"role":"system", "text":"", "images":[], "streaming":false,
            "tool":{"name":"spawn_agent", "call_id":"spawn", "status":"done",
                "args":{"task_name":"draft"},
                "effective_args":{"agent_type":"editor", "task_name":"  Проверка кэша\nprivate body"},
                "metadata":{"tool":"spawn_agent", "child_thread_id":"logical", "subagent_session":{
                    "session_id":Uuid::from_u128(2), "session_dir":"/synthetic/2"}}}
        })).unwrap()
    }

    fn card(state: &str, name: Option<&str>) -> AppTranscriptMessage {
        serde_json::from_value(json!({"role":"system", "text":"", "images":[], "streaming":false,
            "subagent":{"role":"editor", "description":name, "status":state, "tools":[],
                "child_thread_id":"logical", "session":{"session_id":Uuid::from_u128(2), "session_dir":"/synthetic/2"}}
        })).unwrap()
    }

    #[::core::prelude::v1::test]
    fn continuation_keeps_the_target_not_the_instructions() {
        let mut followup = task().tool.unwrap();
        followup.metadata["tool"] = json!("followup_task");
        for target in ["/root/check_layout", "check_layout"] {
            followup.effective_args = Some(json!({"target":target,"message":"private body"}));
            assert_eq!(task_title(&followup).1, Some("check_layout"));
        }
        followup.effective_args = Some(json!({"message":"private body"}));
        assert_eq!(task_title(&followup).1, None);
    }

    #[::core::prelude::v1::test]
    fn older_parent_page_recovers_titles_only_from_the_exact_binding() {
        let id = Uuid::from_u128(2);
        let mut children = HashMap::from([(id, PathBuf::from("/synthetic/2"))]);
        let page = |start, message| AppTranscriptPage {
            revision: "a".into(),
            start,
            total: 2,
            messages: vec![message],
            base: None,
        };
        let first = page(1, card("running", None));
        let (names, complete) = saved::scan(&children, Some(first.clone()), |cursor| {
            assert_eq!((cursor.revision.as_str(), cursor.before), ("a", 1));
            Some(page(0, task()))
        });
        assert!(complete);
        assert_eq!(names[&id], "Проверка кэша");
        for mut old in [page(0, task()), page(1, task())] {
            if old.start == 0 {
                old.revision = "b".into();
            }
            let (names, complete) =
                saved::scan(&children, Some(first.clone()), |_| Some(old.clone()));
            assert!(!complete && names.is_empty());
        }
        children.insert(id, "/synthetic/3".into());
        let (names, complete) = saved::scan(&children, Some(first), |_| Some(page(0, task())));
        assert!(complete && names.is_empty());
    }

    #[::core::prelude::v1::test]
    fn folded_task_supplies_name_but_only_the_bound_lifecycle_animates() {
        let rows = crate::conversations::from_proteus(catalog());
        let child = &rows[1];
        let mut transcript = crate::transcript::Transcript::default();
        let mut folded = task();
        folded.subagent = card("running", None).subagent;
        for (messages, running, name) in [
            (vec![task()], false, "Проверка кэша"),
            (vec![folded.clone()], true, "Проверка кэша"),
            (
                vec![card("running", Some("Редактор")), task()],
                true,
                "Редактор",
            ),
            (
                vec![folded, card("done", None), task()],
                false,
                "Проверка кэша",
            ),
        ] {
            transcript.replace_snapshot(messages);
            let labels = ChildLabels::from_entries(transcript.entries(), true);
            let label = labels.get(child).unwrap();
            assert_eq!(label.title, name);
            assert_eq!(label.running, running);
            let mut wrong = child.clone();
            wrong.key = rows[2].key.clone();
            assert!(labels.get(&wrong).is_none());
            wrong.key = child.key.clone();
            wrong.proteus_session_id = rows[2].proteus_session_id;
            assert!(labels.get(&wrong).is_none());
        }
    }

    #[::core::prelude::v1::test]
    fn late_task_title_is_searchable_and_background_shimmer_tracks_the_child() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        app.add_empty_window().update(|window, cx| {
            let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
            let chat = cx.new(|cx| {
                let mut chat = Chat::from_saved_tail(
                    workspace.downgrade(),
                    "/synthetic/1".into(),
                    AppTranscriptPage {
                        revision: "r".into(),
                        start: 0,
                        total: 0,
                        messages: vec![],
                        base: None,
                    },
                    Rc::new(|_, _, _| None),
                    window,
                    cx,
                );
                chat.session.connected = true;
                chat.session
                    .transcript
                    .replace_snapshot(vec![card("running", None)]);
                chat
            });
            workspace.update(cx, |ws, cx| {
                let mut rows = catalog();
                rows[1].preview = Some("Новая сессия".into());
                ws.set_sessions(rows.clone(), cx);
                assert_eq!(ws.sessions[1].preview.as_deref(), Some("Субагент №2"));
                assert_eq!(ws.sessions[2].preview.as_deref(), Some("Субагент №1"));
                let tab = ws.sessions[0].key.tab_id();
                let key = ws.sessions[1].key.clone();
                ws.spaces.select(&tab);
                ws.bind_chat(&tab, chat.clone(), cx);
                let mut target = crate::ui::chat::readonly::Target {
                    owner: tab.clone(),
                    parent: tab.clone(),
                    child_thread_id: Some("logical".into()),
                    session: AppSubagentSession {
                        session_id: Uuid::from_u128(2),
                        session_dir: "/synthetic/2".into(),
                    },
                };
                let document = target.id();
                assert!(ws.test_tab_busy(&document, cx));
                assert!(ws.saved_child_running(&target, None));
                assert!(
                    !ws.test_tab_busy(&tab, cx),
                    "the idle parent does not inherit the child's sweep"
                );
                target.session.session_dir = "/synthetic/3".into();
                assert!(
                    !ws.test_tab_busy(&target.id(), cx),
                    "wrong directory for this UUID"
                );
                assert_eq!(ws.session_title_text(&key, cx), "editor");
                assert!(ws.child_running(&ws.sessions[1], cx));
                assert!(!ws.child_running(&ws.sessions[2], cx));
                let before = ws.sessions.clone();
                assert_eq!(
                    ws.finished_descendants(&ws.sessions[0].key, &before, cx),
                    vec![ws.sessions[2].key.clone()]
                );
                chat.update(cx, |chat, _| {
                    chat.session
                        .transcript
                        .replace_snapshot(vec![task(), card("running", None)])
                });
                ws.on_chat_event(
                    &tab,
                    &chat,
                    &ChatEvent::SessionEntriesChanged {
                        change: Change::Updated(0),
                        event_id: 1,
                        refresh_saved_children: true,
                    },
                    cx,
                );
                assert_eq!(ws.session_title_text(&key, cx), "Проверка кэша");
                let view = crate::sessions::View {
                    archived: false,
                    search: "кэша",
                    active: None,
                };
                let listing = prefs::current(cx).sessions.arrange(&ws.sessions, &view);
                assert_eq!(listing.projects[0].rows[0].children[0].summary.key, key);
                ws.on_chat_event(&tab, &chat, &ChatEvent::RunSettled, cx);
                assert!(ws.child_running(&ws.sessions[1], cx));
                for connected in [false, true] {
                    chat.update(cx, |chat, _| chat.session.connected = connected);
                    ws.on_chat_event(&tab, &chat, &ChatEvent::SessionStateChanged(2), cx);
                    assert_eq!(ws.child_running(&ws.sessions[1], cx), connected);
                    assert_eq!(ws.test_tab_busy(&document, cx), connected);
                }
                chat.update(cx, |chat, _| {
                    chat.session
                        .transcript
                        .replace_snapshot(vec![task(), card("cancelled", None)])
                });
                ws.on_chat_event(
                    &tab,
                    &chat,
                    &ChatEvent::SubagentLifecycle {
                        child_thread_id: "logical".into(),
                        status: "cancelled".into(),
                    },
                    cx,
                );
                assert!(!ws.child_running(&ws.sessions[1], cx));
                assert!(!ws.test_tab_busy(&document, cx));
                chat.update(cx, |chat, _| {
                    chat.session.transcript.replace_snapshot(vec![])
                });
                ws.on_chat_event(&tab, &chat, &ChatEvent::RunSettled, cx);
                ws.set_sessions(rows.clone(), cx);
                assert_eq!(ws.session_title_text(&key, cx), "Проверка кэша");
                rows[1].preview = Some("Из каталога".into());
                ws.set_sessions(rows, cx);
                assert_eq!(ws.session_title_text(&key, cx), "Из каталога");
                prefs::update(cx, |p| p.sessions.rename(&key, "Моё имя"));
                ws.set_sessions(catalog(), cx);
                assert_eq!(ws.session_title_text(&key, cx), "Моё имя");
                assert_eq!(ws.chats.len(), 1);
                assert!(ws.opening.is_empty());
            });
        });
    }
}
