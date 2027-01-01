//! Retained generic reply surfaces. Format policy and parsing belong to the
//! contributing process; the chat only supplies source and native lifetime.

use crate::tabs::ChatKey;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::base::SelectableText;
use gpui_kit::*;

use super::{Chat, row_id};
use crate::declarative::protocol::Content;
use crate::transcript::{Entry, Role};
use crate::ui::extensions::{Host, content};
use crate::ui::workspace::Workspace;

mod page;

#[derive(Default)]
pub(super) struct Replies {
    mounted: HashMap<u64, Reply>,
    pages: HashMap<u64, page::Page>,
    body_context: content::BodyContext,
}

#[derive(Clone)]
pub(super) enum Part {
    Plain(Arc<str>),
    Content(Entity<content::ContentView>),
    Paged(Box<page::Paged>),
}

impl Part {
    fn on_page(self, key: u64, page: Option<&page::Page>) -> Self {
        match page {
            Some(page) => page.part(key, self),
            None => self,
        }
    }

    pub(super) fn element(self, key: u64) -> AnyElement {
        match self {
            Self::Content(view) => view.into_any_element(),
            Self::Paged(page) => (*page).into_any_element(),
            Self::Plain(text) => {
                SelectableText::new(row_id("plain-reply", key), SharedString::from(text))
                    .into_any_element()
            }
        }
    }
}

const PLAIN: &str = "text/plain";
const MARKDOWN: &str = "text/markdown";
const NEARBY_REPLIES: usize = 24;

pub(super) struct ReplyRoutes {
    generation: u64,
    plain: Option<SharedString>,
    markdown: Option<SharedString>,
    languages: Rc<[content::LanguageBinding]>,
}

impl ReplyRoutes {
    /// Reuse the registry while the virtual list draws or replays its rows.
    /// A package or window preference change can invalidate a retained layout.
    pub(super) fn for_layout<'a>(routes: &'a mut Option<Self>, cx: &App) -> &'a Self {
        let generation = crate::ui::extensions::render_generation(cx);
        if routes
            .as_ref()
            .is_some_and(|routes| routes.generation != generation)
        {
            *routes = None;
        }
        routes.get_or_insert_with(|| {
            let ([plain, markdown], languages) = content::body_routes([PLAIN, MARKDOWN], cx);
            Self {
                generation,
                plain,
                markdown,
                languages: languages.into(),
            }
        })
    }

    fn renderer(&self, media_type: &str) -> Option<&SharedString> {
        match media_type {
            PLAIN => self.plain.as_ref(),
            MARKDOWN => self.markdown.as_ref(),
            _ => None,
        }
    }
}

struct Reply {
    role: Role,
    text: Arc<str>,
    languages: Rc<[content::LanguageBinding]>,
    renderer: SharedString,
    view: Entity<content::ContentView>,
    _changes: Subscription,
    _resize: Subscription,
}

/// Attachment-only user rows have no text surface, even before their next layout.
pub(super) fn blank_user_text(text: &str) -> bool {
    text.trim_start().is_empty()
}

fn media_type(role: Role) -> Option<&'static str> {
    match role {
        Role::User => Some(PLAIN),
        Role::Assistant | Role::Reasoning => Some(MARKDOWN),
        Role::System => None,
    }
}

impl Reply {
    /// A corrected item may retain its row key but need a different renderer.
    /// Never send the new source to the view for the previous format.
    fn sync(&mut self, entry: &Entry, page: Option<&page::Page>, cx: &mut Context<Chat>) -> bool {
        let Some(media_type) = media_type(entry.role).filter(|_| self.role == entry.role) else {
            return false;
        };
        // A stream can cross the paging threshold between two layouts. Never
        // send its full source to the previously mounted single-body surface.
        if page::needed(entry) && page.is_none() {
            return false;
        }
        if entry.role == Role::User
            && !Arc::ptr_eq(&self.text, &entry.text)
            && blank_user_text(&entry.text)
        {
            return false;
        }
        self.set_text(
            page.map_or(&entry.text, |page| &page.source),
            media_type,
            cx,
        );
        true
    }

    fn set_text(&mut self, text: &Arc<str>, media_type: &str, cx: &mut Context<Chat>) -> bool {
        if Arc::ptr_eq(&self.text, text) {
            return false;
        }
        self.text = text.clone();
        self.view.update(cx, |view, cx| {
            view.set_source(media_type, Arc::clone(text), cx)
        })
    }
}

impl Replies {
    pub(super) fn rendered(&self, key: u64) -> Option<Part> {
        let page = self.pages.get(&key);
        let body = match self.mounted.get(&key) {
            Some(reply) => Part::Content(reply.view.clone()),
            None => Part::Plain(page?.source.clone()),
        };
        Some(body.on_page(key, page))
    }

    pub(super) fn discard(&mut self, key: u64) {
        self.mounted.remove(&key);
        self.pages.remove(&key);
    }

    pub(super) fn part(
        &mut self,
        entry: &Entry,
        routes: &ReplyRoutes,
        workspace: &WeakEntity<Workspace>,
        session: &ChatKey,
        readonly: bool,
        window: &mut Window,
        cx: &mut Context<Chat>,
    ) -> Part {
        let key = entry.key;
        self.sync_page(entry);
        if page::needed(entry)
            && let std::collections::hash_map::Entry::Vacant(slot) = self.pages.entry(key)
        {
            self.mounted.remove(&key);
            slot.insert(page::Page::new(entry, cx.weak_entity()));
        }
        let page = self.pages.get(&key);
        let text = page.map_or(&entry.text, |page| &page.source);
        let selected = media_type(entry.role).and_then(|media_type| {
            routes
                .renderer(media_type)
                .map(|renderer| (media_type, renderer))
        });
        let Some((media_type, renderer)) = selected else {
            self.mounted.remove(&key);
            return Part::Plain(text.clone()).on_page(key, page);
        };
        let languages = &routes.languages;
        if let Some(reply) = self.mounted.get_mut(&key)
            && reply.role == entry.role
            && &reply.renderer == renderer
        {
            // A paused reader can leave an already mounted streaming body
            // below the list's overdraw. Catch up before measuring it again.
            // Unchanged sources are a pointer comparison only.
            reply.set_text(text, media_type, cx);
            if &reply.languages != languages {
                reply.languages = languages.clone();
                let view = reply.view.downgrade();
                window.defer(cx, move |_, cx| {
                    let _ = view.update(cx, |view, cx| view.refresh_source_context(cx));
                });
            }
            return Part::Content(reply.view.clone()).on_page(key, page);
        }
        let payload = Content {
            language: media_type.into(),
            source: Arc::clone(text),
            context: self.body_context.for_routes(languages),
            source_revision: Some(0),
        };
        let host =
            Host::new(workspace.clone(), renderer.clone()).for_chat(cx.weak_entity(), session.clone());
        let host = if readonly { host.content_only() } else { host };
        let defer_body_source = media_type == MARKDOWN && !entry.streaming;
        let view = cx.new(|cx| {
            content::ContentView::body(host, key.to_string(), payload, window, cx)
                .observe_body_layout()
                .defer_body_source(defer_body_source)
        });
        // A content surface can settle while a reader scrolls. Read the
        // current row by key without updating the whole Chat: every retained
        // row subscribes to it, even when only this body's height changed.
        let owner = cx.weak_entity();
        let locate = move |cx: &App| {
            let chat = owner.upgrade()?;
            let chat = chat.read(cx);
            Some((chat.scroller.clone(), chat.row_of(key)?))
        };
        let layout = locate.clone();
        let changes = App::subscribe(cx, &view, move |_, _: &content::LayoutChanged, cx| {
            if let Some((scroller, row)) = layout(cx) {
                scroller.update(cx, |scroller, cx| {
                    scroller.remeasure_geometry(row..row + 1, cx)
                });
            }
        });
        let resize = App::subscribe(cx, &view, move |_, _: &content::WillResize, cx| {
            if let Some((scroller, row)) = locate(cx) {
                scroller.update(cx, |scroller, cx| scroller.toggled(row..row + 1, true, cx));
            }
        });
        self.mounted.insert(
            key,
            Reply {
                role: entry.role,
                text: text.clone(),
                languages: languages.clone(),
                renderer: renderer.clone(),
                view: view.clone(),
                _changes: changes,
                _resize: resize,
            },
        );
        Part::Content(view).on_page(key, page)
    }

    pub(super) fn rehost(
        &mut self,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Chat>,
    ) {
        for reply in self.mounted.values() {
            reply
                .view
                .update(cx, |view, cx| view.rehost(workspace.clone(), window, cx));
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.mounted.is_empty() && self.pages.is_empty()
    }

    fn sync_page(&mut self, entry: &Entry) {
        let Some(page) = self.pages.get_mut(&entry.key) else {
            return;
        };
        if !page::needed(entry) || page.role != entry.role {
            self.discard(entry.key);
        } else if page.refresh(entry) {
            self.mounted.remove(&entry.key);
        }
    }

    /// Only a single mounted reply can keep its current presentation. A
    /// page change, including crossing the paging threshold, needs layout.
    pub(super) fn extend_stream(&mut self, entry: &Entry, cx: &mut Context<Chat>) -> bool {
        entry.role == Role::Assistant
            && !page::needed(entry)
            && !self.pages.contains_key(&entry.key)
            && self.mounted.get_mut(&entry.key).is_some_and(|reply| {
                reply.role == entry.role && reply.set_text(&entry.text, MARKDOWN, cx)
            })
    }

    pub(super) fn sync_entry(&mut self, entry: &Entry, cx: &mut Context<Chat>) {
        self.sync_page(entry);
        if self
            .mounted
            .get_mut(&entry.key)
            .is_some_and(|reply| !reply.sync(entry, self.pages.get(&entry.key), cx))
        {
            self.mounted.remove(&entry.key);
        }
    }

    pub(super) fn reconcile(
        &mut self,
        entries: &[Entry],
        rows: &HashMap<u64, usize>,
        cx: &mut Context<Chat>,
    ) {
        // Releasing historical rows closes their surfaces and child workers.
        self.pages.retain(|key, page| {
            let Some(&row) = rows.get(key) else {
                return false;
            };
            let entry = &entries[row];
            let keep = page::needed(entry) && page.role == entry.role;
            if !keep || page.refresh(entry) {
                self.mounted.remove(key);
            }
            keep
        });
        self.mounted.retain(|key, reply| {
            let Some(&row) = rows.get(key) else {
                return false;
            };
            reply.sync(&entries[row], self.pages.get(key), cx)
        });
    }

    fn trim_outside(
        &mut self,
        nearby: Range<usize>,
        rows: &HashMap<u64, usize>,
        cx: &mut Context<Chat>,
    ) -> bool {
        let before = self.mounted.len();
        self.mounted.retain(|key, reply| {
            let Some(&row) = rows.get(key) else {
                return true;
            };
            if nearby.contains(&row)
                || reply.role == Role::Reasoning
                || !reply.view.read(cx).can_rebuild_body(cx)
            {
                return true;
            }
            // A retained GPUI row records the views it drew. Invalidate that
            // recording before dropping our last strong reply handle.
            App::notify(cx, reply.view.entity_id());
            false
        });
        if self.mounted.len() == before {
            return false;
        }
        self.mounted.shrink_to_fit();
        true
    }
}

impl Chat {
    /// Release previously visited prose outside the return viewport. The
    /// transcript, native list's geometry and the surrounding reply entities
    /// stay available when the reader shows this tab again.
    pub(in crate::ui) fn trim_parked_replies(
        &mut self,
        owner: EntityId,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.workspace.entity_id() != owner {
            return true;
        }
        for diff in self.tool_diffs.get_mut().values() {
            diff.release_syntax(cx);
        }
        if self.replies.mounted.len() <= NEARBY_REPLIES {
            return true;
        }
        let transcript = super::displayed(self.codex.as_ref(), &self.history, &self.session);
        if self.session.running() || transcript.has_streaming_rows() {
            return false;
        }
        let Some(viewport) = self.scroller.read(cx).parked_reply_viewport() else {
            return true;
        };
        let nearby = reply_neighborhood(
            viewport,
            self.replies
                .mounted
                .keys()
                .filter_map(|key| self.row_positions.get(key).copied()),
        );
        if self.replies.trim_outside(nearby, &self.row_positions, cx) {
            self.thread_view.update(cx, |_, cx| cx.notify());
        }
        true
    }
}

#[cfg(test)]
impl Chat {
    /// Exact native accepted prose roots for ownership tests, without launching
    /// an extension process or reading a user's transcript.
    pub(in crate::ui) fn test_seed_parked_child_prose(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (
        ListState,
        Vec<(
            u64,
            WeakEntity<content::ContentView>,
            std::sync::Weak<String>,
        )>,
    ) {
        use proteus_contracts::app_protocol::{AppTranscriptMessage, AppTranscriptPage};
        assert!(self.readonly_target().is_some());
        let messages = (0..50)
            .map(|n| AppTranscriptMessage {
                message_id: Some(uuid::Uuid::from_u128(n + 1)),
                timestamp_ms: None,
                phase: None,
                role: "assistant".into(),
                text: format!("{}finish", "ordinary words ".repeat(2048)),
                images: Vec::new(),
                tool: None,
                subagent: None,
                turn_metrics: None,
                streaming: false,
            })
            .collect();
        self.apply_saved_tail(
            AppTranscriptPage {
                revision: "fixture".into(),
                start: 0,
                total: 50,
                messages,
                base: None,
            },
            cx,
        );
        let rows = self
            .display_transcript()
            .entries()
            .iter()
            .map(|row| (row.key, Arc::clone(&row.text)))
            .collect::<Vec<_>>();
        let witnesses = rows
            .into_iter()
            .map(|(key, text)| {
                let html = Arc::new(format!("<p>{text}</p>"));
                let payload = Arc::downgrade(&html);
                let view = content::ContentView::test_unstarted(
                    Content {
                        language: MARKDOWN.into(),
                        source: text.clone(),
                        context: serde_json::Value::Null.into(),
                        source_revision: Some(0),
                    },
                    window,
                    cx,
                );
                view.update(cx, |view, cx| {
                    view.test_set_parked_rich_body(html, window, cx)
                });
                let weak = view.downgrade();
                self.replies.mounted.insert(
                    key,
                    Reply {
                        role: Role::Assistant,
                        text,
                        languages: Rc::from([]),
                        renderer: "markdown-render".into(),
                        _changes: cx.observe(&view, |_, _, _| {}),
                        _resize: cx.observe(&view, |_, _, _| {}),
                        view,
                    },
                );
                (key, weak, payload)
            })
            .collect();
        let list = self.scroller.read(cx).test_list_state();
        list.scroll_to(ListOffset {
            item_ix: 49,
            offset_in_item: px(0.),
        });
        (list, witnesses)
    }

    pub(in crate::ui) fn test_parked_child_viewport(&self, cx: &App) -> Option<Range<usize>> {
        self.scroller.read(cx).parked_reply_viewport()
    }

    pub(in crate::ui) fn test_reopen_parked_child_source(
        &mut self,
        key: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Arc<str> {
        assert!(!self.replies.mounted.contains_key(&key));
        let row = self.display_transcript().entries()[self.row_of(key).unwrap()].clone();
        // Actual Replies::part remount path with the built-in plain fallback.
        // The accepted RichText ownership fixture above does not need an
        // installed renderer process on the test host.
        let routes = ReplyRoutes {
            generation: 0,
            plain: None,
            markdown: None,
            languages: Rc::from([]),
        };
        let Part::Plain(source) = self.replies.part(
            &row,
            &routes,
            &self.workspace,
            &self.session.key,
            true,
            window,
            cx,
        ) else {
            panic!("expected the untrimmed canonical source");
        };
        assert!(Arc::ptr_eq(&source, &row.text));
        source
    }
}

fn reply_neighborhood(
    viewport: Range<usize>,
    mounted: impl Iterator<Item = usize>,
) -> Range<usize> {
    // Only the nearest mounted rows on either side can set the boundary.
    // A long reading session need not copy and sort its entire reply set.
    let mut before = BinaryHeap::with_capacity(NEARBY_REPLIES);
    let mut after = BinaryHeap::with_capacity(NEARBY_REPLIES);
    for row in mounted {
        if row < viewport.start {
            remember_nearby(&mut before, Reverse(row));
        }
        if row >= viewport.end {
            remember_nearby(&mut after, row);
        }
    }
    let start = before.peek().map_or(viewport.start, |row| row.0);
    let end = after.peek().map_or(viewport.end, |row| row + 1);
    start..end
}

/// Max-heap keeps the farthest of the retained rows at its root.
fn remember_nearby<T: Ord>(nearest: &mut BinaryHeap<T>, row: T) {
    if nearest.len() < NEARBY_REPLIES {
        nearest.push(row);
    } else if let Some(mut farthest) = nearest.peek_mut()
        && row < *farthest
    {
        *farthest = row;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn parking_keeps_mounted_replies_near_the_viewport_across_sparse_rows() {
        assert_eq!(reply_neighborhood(150..155, (0..320).step_by(5)), 30..271);
        assert_eq!(reply_neighborhood(0..5, [2, 6, 9].into_iter()), 0..10);
        assert_eq!(reply_neighborhood(5..10, [7].into_iter()), 5..10);
        assert_eq!(reply_neighborhood(5..10, std::iter::empty()), 5..10);
    }

    #[::core::prelude::v1::test]
    fn parking_bounds_unsorted_rows_without_counting_replies_inside_the_viewport() {
        let inner = (100..1000).rev();
        let outer = (0..100).rev().chain(1000..1200);
        assert_eq!(reply_neighborhood(100..1000, inner.chain(outer)), 76..1024,);

        let repeated = [1, 6].into_iter().cycle().take(48);
        let rows = [2, 11].into_iter().chain(repeated);
        // Equal offsets still count as separate entries, just as before.
        assert_eq!(reply_neighborhood(3..5, rows), 1..7);
    }

    #[::core::prelude::v1::test]
    fn parked_trim_releases_the_old_surface_and_keeps_the_return_surface() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let visual = app.add_empty_window();
        let (chat, old, nearby) = visual.update(|window, cx| {
            let chat = cx.new(|cx| {
                Chat::base(
                    None,
                    WeakEntity::new_invalid(),
                    super::super::Session::new("/synthetic/parked-replies".into()),
                    Rc::new(|_, _, _| None),
                    window,
                    cx,
                )
            });
            let (old, nearby) = chat.update(cx, |chat, cx| {
                let mut mount = |key| {
                    let text: Arc<str> = "settled source".into();
                    let view = content::ContentView::test_unstarted(
                        Content {
                            language: MARKDOWN.into(),
                            source: text.clone(),
                            context: serde_json::Value::Null.into(),
                            source_revision: Some(0),
                        },
                        window,
                        cx,
                    );
                    view.update(cx, |view, cx| view.test_set_settled_body(cx));
                    let weak = view.downgrade();
                    chat.replies.mounted.insert(
                        key,
                        Reply {
                            role: Role::Assistant,
                            text,
                            languages: Rc::from([]),
                            renderer: "markdown-render".into(),
                            _changes: cx.observe(&view, |_, _, _| {}),
                            _resize: cx.observe(&view, |_, _, _| {}),
                            view,
                        },
                    );
                    weak
                };
                let old = mount(1);
                let nearby = mount(2);
                let positions = HashMap::from([(1, 0), (2, 100)]);
                assert!(chat.replies.trim_outside(75..125, &positions, cx));
                assert!(!chat.replies.mounted.contains_key(&1));
                assert_eq!(
                    chat.replies.mounted[&2].view.entity_id(),
                    nearby.entity_id()
                );
                (old, nearby)
            });
            (chat, old, nearby)
        });
        assert!(old.upgrade().is_none());
        visual.update(|_, cx| {
            let Some(Part::Content(view)) = chat.read(cx).replies.rendered(2) else {
                panic!("the return viewport must retain its content view");
            };
            assert_eq!(view.entity_id(), nearby.entity_id());
        });
    }

    #[::core::prelude::v1::test]
    fn retained_layout_refreshes_routes_only_after_a_renderer_change() {
        let app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
            let mut routes = None;
            let first = ReplyRoutes::for_layout(&mut routes, cx).languages.clone();
            for _ in 0..200 {
                let current = ReplyRoutes::for_layout(&mut routes, cx);
                assert!(Rc::ptr_eq(&first, &current.languages));
            }
            crate::ui::extensions::bump_render_generation(cx);
            let updated = ReplyRoutes::for_layout(&mut routes, cx);
            assert!(!Rc::ptr_eq(&first, &updated.languages));
        });
    }

    #[::core::prelude::v1::test]
    fn visible_summary_uses_the_same_markdown_route_as_the_answer() {
        use crate::transcript::Role;
        assert_eq!(super::media_type(Role::Reasoning), Some("text/markdown"));
        assert_eq!(super::media_type(Role::System), None);
        assert_eq!(super::media_type(Role::User), Some("text/plain"));
    }

    #[::core::prelude::v1::test]
    fn plain_rows_draw_current_text_without_retaining_reply_surfaces() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let visual = app.add_empty_window();
        let chat = visual.update(|window, cx| {
            let contributors: Vec<_> = crate::ui::extensions::catalog()
                .into_iter()
                .filter(|entry| entry.manifest.surfaces.content.is_some())
                .map(|entry| entry.manifest.id.clone())
                .collect();
            crate::ui::prefs::update_visual(cx, |prefs| {
                for id in contributors {
                    prefs.extensions.set_enabled(id.as_ref(), false);
                }
            });
            cx.new(|cx| {
                Chat::base(
                    None,
                    WeakEntity::new_invalid(),
                    super::super::Session::new("/synthetic/plain-replies".into()),
                    std::rc::Rc::new(|_, _, _| None),
                    window,
                    cx,
                )
            })
        });
        for version in ["initial", "updated"] {
            visual.draw(
                point(px(0.), px(0.)),
                size(px(600.), px(800.)),
                |window, cx| {
                    chat.update(cx, |chat, cx| {
                        let mut rows = div().flex().flex_col();
                        let mut route_cache = None;
                        let routes = ReplyRoutes::for_layout(&mut route_cache, cx);
                        for key in 0..200 {
                            let current: Arc<str> = format!("{version} reply {key}").into();
                            let entry = Entry {
                                key,
                                message_id: None,
                                role: if key % 2 == 0 {
                                    Role::Assistant
                                } else {
                                    Role::User
                                },
                                text: current.clone(),
                                images: Vec::new(),
                                tool: None,
                                subagent: None,
                                turn_metrics: None,
                                streaming: false,
                                time: None,
                            };
                            let part = chat.replies.part(
                                &entry,
                                routes,
                                &chat.workspace,
                                &chat.session.key,
                                false,
                                window,
                                cx,
                            );
                            let Part::Plain(text) = part else {
                                panic!("disabled contributors must fall back to text");
                            };
                            assert!(Arc::ptr_eq(&text, &current));
                            rows = rows.child(SharedString::from(text));
                        }
                        assert!(chat.replies.is_empty());
                        rows
                    })
                },
            );
        }
    }

    #[::core::prelude::v1::test]
    fn same_key_role_change_discards_retained_renderer_before_syncing_text() {
        use crate::agents::codex::{Item, ItemKind};
        use crate::transcript::Change;

        let item = |kind| Item {
            id: "one-item".into(),
            turn_id: "one-turn".into(),
            kind,
            status: "completed".into(),
            timestamp_ms: None,
        };
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let visual = app.add_empty_window();
        for reconcile in [false, true] {
            let (chat, renderer, key) = visual.update(|window, cx| {
                let chat = cx.new(|cx| {
                    Chat::base(
                        None,
                        WeakEntity::new_invalid(),
                        super::super::Session::new("/synthetic/role-correction".into()),
                        std::rc::Rc::new(|_, _, _| None),
                        window,
                        cx,
                    )
                });
                let (renderer, key) = chat.update(cx, |chat, cx| {
                    let transcript = &mut chat.session.transcript;
                    let change = transcript.external_upsert(item(ItemKind::Assistant {
                        text: "Draft answer".into(),
                    }));
                    assert_eq!(change, Change::Pushed);
                    let initial = &transcript.entries()[0];
                    let (key, text) = (initial.key, initial.text.clone());
                    chat.apply_change(change, cx);
                    let format = media_type(Role::Assistant).unwrap();
                    let renderer = content::ContentView::test_unstarted(
                        Content {
                            language: format.into(),
                            source: Arc::clone(&text),
                            context: serde_json::Value::Null.into(),
                            source_revision: Some(0),
                        },
                        window,
                        cx,
                    );
                    chat.replies.mounted.insert(
                        key,
                        Reply {
                            role: Role::Assistant,
                            text,
                            languages: Rc::from([]),
                            renderer: "readiness-fixture".into(),
                            view: renderer.clone(),
                            _changes: cx.observe(&renderer, |_, _, _| {}),
                            _resize: cx.observe(&renderer, |_, _, _| {}),
                        },
                    );
                    (renderer, key)
                });
                (chat, renderer, key)
            });
            visual.update(|window, cx| {
                chat.update(cx, |chat, cx| {
                    let edit = chat
                        .session
                        .transcript
                        .external_upsert(item(ItemKind::Assistant {
                            text: "Edited answer".into(),
                        }));
                    assert_eq!(edit, Change::Updated(0));
                    chat.apply_change(edit, cx);
                    assert_eq!(
                        chat.replies.mounted[&key].view.entity_id(),
                        renderer.entity_id()
                    );
                    assert_eq!(renderer.read(cx).test_payload(), ("Edited answer", Some(1)));

                    // The same retained surface may have skipped offscreen deltas.
                    // Its first materialization catches up without replacing the editor.
                    let change =
                        chat.session
                            .transcript
                            .external_upsert(item(ItemKind::Assistant {
                                text: "Caught up".into(),
                            }));
                    assert_eq!(change, Change::Updated(0));
                    let routes = ReplyRoutes {
                        generation: 0,
                        plain: None,
                        markdown: Some("readiness-fixture".into()),
                        languages: Rc::from([]),
                    };
                    let part = chat.replies.part(
                        &chat.session.transcript.entries()[0],
                        &routes,
                        &chat.workspace,
                        &chat.session.key,
                        false,
                        window,
                        cx,
                    );
                    assert!(matches!(part, Part::Content(view) if view == renderer));
                    assert_eq!(renderer.read(cx).test_payload(), ("Caught up", Some(2)));

                    let kind = if reconcile {
                        ItemKind::Reasoning {
                            text: "Notes".into(),
                        }
                    } else {
                        ItemKind::User {
                            text: "Corrected prompt".into(),
                        }
                    };
                    let edit = chat.session.transcript.external_upsert(item(kind));
                    assert_eq!(edit, Change::Updated(0));
                    assert_eq!(chat.session.transcript.entries()[0].key, key);
                    chat.apply_change(
                        if reconcile {
                            Change::Spliced {
                                start: 0,
                                removed: 1,
                                inserted: 1,
                            }
                        } else {
                            edit
                        },
                        cx,
                    );
                    assert!(chat.replies.is_empty());
                    assert_eq!(renderer.read(cx).test_payload(), ("Caught up", Some(2)));
                });
            });
        }
    }
}
