// Адаптировано из Zed: crates/agent_ui/src/conversation_view/thread_view.rs
// (переход от строки субагента к его чату).
use std::ops::Range;
use std::time::Instant;

use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use proteus_contracts::app_protocol::{AppTranscriptSubagent, AppTranscriptTool};

use super::images::{SentImages, render_sent_images};
use super::replies::{ReplyRoutes, blank_user_text};
use super::stamp;
use super::tool_chain::{nesting, render_chain_header, reveal_rows};
use super::tool_row::{ToolStatus, render_tool};
use super::{Chat, ChatEvent, chain_reveal_key, reveal_key, row_id};
use crate::transcript::{Entry, Role, ToolGroup, tool_chain_key, tool_group};
use crate::ui::fade::{caption, faded};
use crate::ui::kit::Pressable as _;
use crate::ui::motion::{self, fade_in_if};
use crate::ui::{format, prefs};

pub(super) const ROW_GROUP: &str = "chat-row";

enum ChainRender {
    Folded(FoldedChain),
    // A run of plain reasoning or the ungrouped tail of a tool run.
    Unfolded(Range<usize>),
}

impl ChainRender {
    fn covers(&self, index: usize) -> bool {
        match self {
            Self::Folded(chain) => chain.rows.contains(&index),
            Self::Unfolded(rows) => rows.contains(&index),
        }
    }

    fn folded(&self) -> Option<&FoldedChain> {
        match self {
            Self::Folded(chain) => Some(chain),
            Self::Unfolded(_) => None,
        }
    }

    fn hides(&self, index: usize) -> bool {
        self.folded().is_some_and(|chain| chain.hides(index))
    }
}

struct FoldedChain {
    key: u64,
    rows: Range<usize>,
    open: bool,
    moving: Option<SharedString>,
}

impl FoldedChain {
    fn hides(&self, index: usize) -> bool {
        (!self.open || self.moving.is_some())
            && index != self.rows.start
            && self.rows.contains(&index)
    }
}

#[derive(Default)]
struct RenderPass {
    chain: Option<ChainRender>,
    reply_routes: Option<ReplyRoutes>,
    progress: crate::transcript::subagent::ProgressRows,
}

/// The list still measures folded members at zero height. Within this
/// layout pass, those members can skip borrowing and rendering the chat.
pub(super) fn thread_renderer(
    chat: Entity<Chat>,
    frame_at: Instant,
    activity_head: Option<u64>,
    clock_head: Option<(u64, Instant)>,
) -> impl FnMut(usize, &mut Window, &mut App) -> AnyElement {
    // The list element owns this closure for one layout's stable transcript.
    let mut pass = RenderPass::default();
    move |index, window, cx| {
        if pass.chain.as_ref().is_some_and(|chain| chain.hides(index)) {
            return Empty.into_any_element();
        }
        // Row rendering may fill per-row presentation caches. Treat it like
        // Chat::render so rendering one row does not invalidate its siblings.
        chat.render_part(cx, |chat, cx| {
            chat.render_row(
                index,
                &mut pass,
                frame_at,
                activity_head,
                clock_head,
                window,
                cx,
            )
        })
    }
}

impl Chat {
    fn complete_stamp_tail(&self) -> bool {
        if let Some(binding) = &self.codex
            && binding.archive.is_some()
        {
            // A resident archive may have dropped the page containing the end.
            return binding.newest_page == 0;
        }
        self.history.at_live_tail(&self.session.transcript) && !self.session.running()
    }

    /// Tail settlement can change without a transcript splice (execution or
    /// Codex state). Invalidate just the former/new tail and its folded run.
    pub(super) fn prepare_turn_stamp(&mut self, tail_row: Option<usize>, cx: &mut Context<Self>) {
        let entries = self.display_transcript().entries();
        let tail = tail_row.map(|row| (entries[row].key, self.complete_stamp_tail()));
        if self.stamp_tail == tail {
            return;
        }
        let previous = self
            .stamp_tail
            .and_then(|(key, _)| self.row_of(key))
            .filter(|&row| Some(row) != tail_row);
        for row in previous.into_iter().chain(tail_row) {
            let rows = crate::transcript::affected_rows(entries, row);
            self.scroller
                .update(cx, |scroller, cx| scroller.remeasure_geometry(rows, cx));
        }
        self.stamp_tail = tail;
    }

    pub(super) fn toggle_expanded(&mut self, key: u64, cx: &mut Context<Self>) {
        let open = !self.expanded.remove(&key);
        if open {
            self.full_blocks.remove(&key);
            self.expanded.insert(key);
            // Keep an explicit anchor inside the chain if a later page
            // evicts its first call but retains the opened member.
            if let Some(row) = self.row_of(key)
                && let Some(rows) = self.chain_at(row, prefs::visual(cx).view.compact_tools)
                && self.chain_open(tool_chain_key(self.display_transcript().entries(), &rows))
            {
                self.open_chains.insert(key);
            }
        }
        motion::toggled_in(
            self.thread_view.entity_id(),
            reveal_key(cx.entity_id(), key),
            open,
            cx,
        );
        if let Some(row) = self.row_of(key) {
            let rows = nesting::disclosure_rows(self.display_transcript().entries(), row);
            self.scroller
                .update(cx, |scroller, cx| scroller.toggled(rows, true, cx));
        }
        cx.notify();
    }

    /// Opens just the chosen result/argument block, keeping its preview.
    pub(super) fn toggle_full(
        &mut self,
        key: u64,
        part: super::tool_row::BlockPart,
        cx: &mut Context<Self>,
    ) {
        let blocks = self.full_blocks.entry(key).or_default();
        let open = !blocks.remove(&part);
        if open {
            blocks.insert(part.clone());
        } else if blocks.is_empty() {
            self.full_blocks.remove(&key);
        }
        motion::toggled_in(
            self.thread_view.entity_id(),
            super::tool_row::full_reveal_key(cx.entity_id(), key, &part),
            open,
            cx,
        );
        self.toggled_row(key, true, cx);
        cx.notify();
    }

    pub(super) fn toggled_row(&mut self, key: u64, animated: bool, cx: &mut Context<Self>) {
        if let Some(row) = self.row_of(key) {
            self.scroller.update(cx, |scroller, cx| {
                scroller.toggled(row..row + 1, animated, cx)
            });
        }
    }

    /// Measures the row of entry `key` again on the next layout.
    pub(super) fn remeasure_row(&mut self, key: u64, cx: &mut Context<Self>) {
        if let Some(row) = self.row_of(key) {
            self.scroller.update(cx, |scroller, cx| {
                scroller.remeasure_geometry(row..row + 1, cx)
            });
        }
    }

    pub(super) fn row_of(&self, key: u64) -> Option<usize> {
        let row = self.row_positions.get(&key).copied()?;
        self.display_transcript()
            .entries()
            .get(row)
            .filter(|entry| entry.key == key)
            .map(|_| row)
    }

    fn render_row(
        &mut self,
        ix: usize,
        pass: &mut RenderPass,
        frame_at: Instant,
        activity_head: Option<u64>,
        clock_head: Option<(u64, Instant)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entries = super::displayed(self.codex.as_ref(), &self.history, &self.session).entries();
        let RenderPass {
            chain: last_chain,
            reply_routes,
            progress,
        } = pass;
        // The same parent walk decides visibility and indents a shown tool.
        let mut visible_depth = |row, entry: &Entry| match &entry.tool {
            Some(tool) if progress.row(entries, tool).is_some() => None,
            Some(_) => self.nested_tool_depth(entries, row),
            None => Some(0),
        };
        let Some((entry, depth)) = entries
            .get(ix)
            .and_then(|entry| visible_depth(ix, entry).map(|depth| (entry, depth)))
        else {
            return div().w_full().min_w_0().into_any_element();
        };
        if !last_chain
            .as_ref()
            .is_some_and(|chain_this_frame| chain_this_frame.covers(ix))
        {
            *last_chain = prefs::visual(cx)
                .view
                .compact_tools
                .then(|| tool_group(entries, ix))
                .flatten()
                .map(|group| match group {
                    ToolGroup::Folded(rows) => {
                        let key = tool_chain_key(entries, &rows);
                        let open = self.chain_open(key);
                        let reveal = chain_reveal_key(cx.entity_id(), key);
                        let moving =
                            motion::moving_at(&reveal, open, frame_at, cx).then_some(reveal);
                        ChainRender::Folded(FoldedChain {
                            key,
                            rows,
                            open,
                            moving,
                        })
                    }
                    ToolGroup::Unfolded(rows) | ToolGroup::Tail(rows, _) => {
                        ChainRender::Unfolded(rows)
                    }
                });
        }
        let chain = last_chain.as_ref().and_then(ChainRender::folded);
        if chain.is_some_and(|chain| chain.hides(ix)) {
            return Empty.into_any_element();
        }
        let head_chain = chain.filter(|chain| ix == chain.rows.start);
        let end = head_chain
            .filter(|chain| !chain.open || chain.moving.is_some())
            .map_or(ix + 1, |chain| chain.rows.end);
        let footer = stamp::turn_end(entries, end, self.complete_stamp_tail(), |row, entry| {
            visible_depth(row, entry).is_none()
        })
        .filter(|ending| ending.copyable || ending.time.is_some() || ending.metrics.is_some());
        let end_key = entries[end - 1].key;
        let image_edge = super::images::thumbnail_edge(window, cx);
        let missing = self
            .api
            .as_ref()
            .map(|api| {
                self.sent_images.missing(
                    &entry.images,
                    api.connection_id(),
                    self.session.dir(),
                    image_edge,
                )
            })
            .unwrap_or_default();
        let expanded = self.expanded.contains(&entry.key);
        let fresh = self.fresh_rows.is_fresh(entry.key);
        let key = entry.key;
        let mut spacing = row_spacing(entry);
        if end > ix + 1 {
            spacing.bottom = row_spacing(&entries[end - 1]).bottom;
        }
        // The turn footer owns actions; the user bubble needs only a small gap.
        if ix > 0 && entries[ix - 1].role == Role::User && entry.role != Role::User {
            spacing.top = 4.;
        }
        // A moving chain draws several members in one layout, then returns
        // them to individual rows. Mount only summaries the reader opened.
        let reasoning_rows = match head_chain {
            Some(chain) if chain.moving.is_some() => reveal_rows(
                chain.rows.clone(),
                prefs::unscaled(window.viewport_size().height, window),
            ),
            Some(chain) if !chain.open => ix..ix,
            _ => ix..ix + 1,
        };
        for summary in entries[reasoning_rows]
            .iter()
            .filter(|e| e.role == Role::Reasoning)
        {
            if self.expanded.contains(&summary.key) {
                let routes = ReplyRoutes::for_layout(reply_routes, cx);
                self.replies.part(
                    summary,
                    routes,
                    &self.workspace,
                    &self.session.key,
                    self.readonly.is_some(),
                    window,
                    cx,
                );
            } else if !motion::moving(&reveal_key(cx.entity_id(), summary.key), false, cx) {
                self.replies.discard(summary.key);
            }
        }
        let body = match (head_chain, &entry.role, &entry.tool, &entry.subagent) {
            (Some(chain), _, _, _) => {
                let header = render_chain_header(
                    chain.key,
                    &entries[chain.rows.clone()],
                    chain.open,
                    self.session.connected,
                    &self.projection,
                    (activity_head == Some(entry.key)).then(|| self.activity_caption()),
                    self.run_elapsed.as_ref().and_then(|(start, view)| {
                        (clock_head == Some((entry.key, *start))).then(|| view.clone())
                    }),
                    cx,
                );
                let members = if let Some(reveal) = &chain.moving {
                    let height = prefs::unscaled(window.viewport_size().height, window);
                    let run = self.render_run(
                        reveal_rows(chain.rows.clone(), height),
                        Some((frame_at, chain.key)),
                        cx,
                    );
                    motion::reveal_at(reveal.clone(), chain.open, frame_at, cx, || run)
                } else {
                    chain.open.then(|| self.render_run(ix..ix + 1, None, cx))
                };
                v_flex().child(header).children(members).into_any_element()
            }
            (_, Role::User, _, _) if blank_user_text(&entry.text) => {
                // An attachment-only user row draws images and an optional
                // timestamp, not a text surface or a copy action.
                self.replies.discard(entry.key);
                render_user(entry, &self.sent_images, None, cx)
            }
            (_, Role::User | Role::Assistant, _, _) => {
                // A plain-text contributor adds links while preserving authored
                // Markdown syntax. The client owns no parsing policy.
                let routes = ReplyRoutes::for_layout(reply_routes, cx);
                let reply = self.replies.part(
                    entry,
                    routes,
                    &self.workspace,
                    &self.session.key,
                    self.readonly.is_some(),
                    window,
                    cx,
                );
                if entry.role == Role::User {
                    render_user(entry, &self.sent_images, Some(reply), cx)
                } else {
                    render_assistant(entry, reply, self.projection.mark(entry), cx)
                }
            }
            (_, Role::Reasoning, _, _) => self.render_reasoning(entry, expanded, cx),
            (_, Role::System, Some(tool), _) if crate::transcript::subagent::is_task(tool) => {
                render_subagent(
                    entry.key,
                    SubagentSource::Task(tool),
                    self.projection.mark(entry),
                    self.session.connected,
                    cx,
                )
            }
            (_, Role::System, Some(tool), _) => {
                nesting::indent(depth, render_tool(self, entry, tool, expanded, false, cx))
            }
            (_, Role::System, None, Some(agent)) => render_subagent(
                entry.key,
                SubagentSource::Progress(agent),
                None,
                self.session.connected,
                cx,
            ),
            (_, Role::System, None, None) => match entry.compaction() {
                Some(notice) => match notice.summary {
                    Some(summary) => {
                        self.render_summary(entry.key, notice.title, summary, expanded, cx)
                    }
                    None => render_note(entry, format!("{} · Сводка недоступна", notice.title), cx),
                },
                None => render_note(entry, entry.display_text().to_owned(), cx),
            },
        };
        let body = if entry.role == Role::User {
            body
        } else {
            div()
                .w_full()
                .when(chain.is_some_and(|chain| ix != chain.rows.start), |row| {
                    row.pl_4()
                })
                .child(body)
                .into_any_element()
        };
        #[cfg(debug_assertions)]
        let trace_chain = chain.map(|chain| (chain.key, chain.moving.is_some()));
        if !missing.is_empty() {
            self.fetch_images(missing, image_edge, cx);
        }
        let row = h_flex()
            .group(ROW_GROUP)
            .on_prepaint(move |bounds, window, _| {
                #[cfg(debug_assertions)]
                if let Some((head, chain_moving)) = trace_chain {
                    super::tool_chain::trace_bounds(head, key, chain_moving, frame_at, bounds);
                }
                let visible = window.content_mask().bounds;
                if bounds.size.width > px(0.)
                    && bounds.size.height > px(0.)
                    && visible.size.height > px(0.)
                    && bounds.top() < visible.bottom()
                    && bounds.bottom() > visible.top()
                {
                    crate::startup_trace::first("chat.transcript.layout");
                }
            })
            .w_full()
            .justify_center()
            .px_6()
            .pt(prefs::scaled(spacing.top * 4.))
            .pb(prefs::scaled(spacing.bottom * 4.))
            // Only the document has a top margin. A page boundary can
            // move while this same message is still on screen.
            .when(ix == 0 && self.history.window_start() == 0, |row| {
                row.pt_6()
            })
            .child(fade_in_if(
                v_flex()
                    .w_full()
                    .max_w(prefs::chat_width(cx))
                    .font_family(prefs::chat_font(cx))
                    .child(body)
                    .when_some(footer, |row, footer| {
                        row.child(
                            div()
                                .pt_1()
                                .child(self.turn_footer(key, end_key, footer, cx)),
                        )
                    }),
                row_id("enter", key),
                fresh,
            ));
        div().w_full().min_w_0().child(row).into_any_element()
    }

    /// Lay out calls and reasoning with the same spacing as the settled rows.
    fn render_run(
        &self,
        run: Range<usize>,
        moving_at: Option<(Instant, u64)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entries = self.display_transcript().entries();
        let mut block = v_flex().pl_4();
        let visible = run.filter_map(|row| {
            self.nested_tool_depth(entries, row)
                .map(|depth| (row, depth))
        });
        for ((row, depth), first, last) in run_member_edges(visible) {
            let entry = &entries[row];
            let expanded = self.expanded.contains(&entry.key);
            let body = if let Some(tool) = &entry.tool {
                nesting::indent(
                    depth,
                    render_tool(self, entry, tool, expanded, moving_at.is_some(), cx),
                )
            } else {
                self.render_reasoning(entry, expanded, cx)
            };
            block = block.child(run_member(
                div().child(body),
                row_spacing(entry),
                first,
                last,
            ));
        }
        #[cfg(debug_assertions)]
        let block = block.when_some(moving_at, |block, (frame_at, head)| {
            block.on_prepaint(move |bounds, _, _| {
                super::tool_chain::trace_run(head, frame_at, bounds);
            })
        });
        block.into_any_element()
    }

    pub(super) fn last_visible_row(&self) -> Option<usize> {
        let entries = self.display_transcript().entries();
        stamp::last_visible_except(entries, |row| self.nested_tool_hidden(entries, row))
    }
}

/// Vertical padding of a row in 4px units: tool calls sit tightly together,
/// a user turn opens with extra space.
#[derive(Clone, Copy)]
struct Spacing {
    top: f32,
    bottom: f32,
}

const TOOL_SPACING: Spacing = Spacing {
    top: 1.,
    bottom: 1.,
};

/// Keep the same separate paddings as the settled virtual rows. GPUI snaps
/// authored lengths to device pixels before layout: round(bottom + top)
/// differs from round(bottom) + round(top) at fractional interface scales.
const REASONING_SPACING: Spacing = Spacing {
    top: 2.,
    bottom: 2.,
};

fn row_spacing(entry: &Entry) -> Spacing {
    match (&entry.role, &entry.tool) {
        (Role::User, _) => Spacing {
            top: 4.,
            bottom: 0.,
        },
        (Role::Assistant, _) => Spacing {
            top: 2.,
            bottom: 0.,
        },
        (Role::System, Some(_)) => TOOL_SPACING,
        (Role::Reasoning, _) => REASONING_SPACING,
        (Role::System, None) => Spacing {
            top: 2.,
            bottom: 2.,
        },
    }
}

/// Hidden descendants do not reserve spacing. Only the outer row owns
/// the final padding, so mark the edges of the visible projection.
fn run_member_edges<T>(visible: impl Iterator<Item = T>) -> impl Iterator<Item = (T, bool, bool)> {
    let mut visible = visible.enumerate().peekable();
    std::iter::from_fn(move || {
        let (position, row) = visible.next()?;
        Some((row, position == 0, visible.peek().is_none()))
    })
}

fn run_member(call: Div, spacing: Spacing, first: bool, last: bool) -> Div {
    let call = if first {
        call.pt_1()
    } else {
        call.pt(prefs::scaled(spacing.top * 4.))
    };
    if last {
        call
    } else {
        call.pb(prefs::scaled(spacing.bottom * 4.))
    }
}

#[cfg(test)]
#[path = "thread/layout_tests.rs"]
mod layout_tests;

fn render_user(
    entry: &Entry,
    images: &SentImages,
    reply: Option<super::replies::Part>,
    cx: &App,
) -> AnyElement {
    let has_text = reply.is_some();
    v_flex()
        .w_full()
        .items_end()
        .gap_0p5()
        .children(render_sent_images(&entry.images, images, cx))
        .when_some(reply, |row, reply| {
            row.child(user_bubble(
                row_id("user-bubble", entry.key),
                reply.element(entry.key),
                cx,
            ))
        })
        .children(super::turn_footer::user_footer(entry, has_text, cx))
        .into_any_element()
}

pub(super) fn user_bubble(id: ElementId, content: impl IntoElement, cx: &App) -> AnyElement {
    let theme = cx.theme();
    super::shared::user_surface(
        id,
        theme.secondary,
        theme.secondary_foreground,
        theme.radius_lg,
    )
    .child(
        div()
            .font_family(prefs::user_chat_font(cx))
            .text_size(prefs::chat_text(cx))
            .child(content),
    )
    .into_any_element()
}

fn render_assistant(
    entry: &Entry,
    reply: super::replies::Part,
    mark: Option<Div>,
    cx: &App,
) -> AnyElement {
    v_flex()
        .when(mark.is_some(), super::projection::dim)
        .relative()
        // The left inset belongs to the interactive timeline. Use the inner
        // part of the 24px right inset, clear of the scrollbar and body text.
        .children(mark.map(|icon| icon.absolute().right(prefs::scaled(-15.)).top_1()))
        .w_full()
        .font_family(prefs::chat_font(cx))
        .text_size(prefs::chat_text(cx))
        .child(reply.element(entry.key))
        .into_any_element()
}

fn render_note(entry: &Entry, label: String, cx: &mut Context<Chat>) -> AnyElement {
    let raw = entry.text.clone();
    div()
        .id(row_id("note", entry.key))
        .debug_selector(|| "chat-note".into())
        .self_start()
        .max_w_full()
        .text_xs()
        .text_color(cx.theme().chat_secondary_foreground)
        .hover(|style| style.text_color(cx.theme().foreground))
        .min_w_0()
        .whitespace_normal()
        .cursor_pointer()
        .child(label)
        .on_click(cx.listener(move |chat, _, _, cx| {
            cx.stop_propagation();
            cx.write_to_clipboard(ClipboardItem::new_string(raw.to_string()));
            chat.show_notice("Скопировано", cx);
        }))
        .into_any_element()
}

enum SubagentSource<'a> {
    Task(&'a AppTranscriptTool),
    Progress(&'a AppTranscriptSubagent),
}

fn render_subagent(
    key: u64,
    source: SubagentSource<'_>,
    mark: Option<Div>,
    connected: bool,
    cx: &mut Context<Chat>,
) -> AnyElement {
    use crate::transcript::subagent::{task_caption, task_link, task_status};
    let (role, description, lifecycle, link) = match source {
        SubagentSource::Task(tool) => {
            let (role, description) = task_caption(tool);
            let description = description
                .map(|text| {
                    let mut text = format::clip(text, 200);
                    // Keep the old second trim at the cap without producing
                    // another owned copy of the caption.
                    text.truncate(text.trim_end().len());
                    text
                })
                .filter(|text| !text.is_empty());
            (
                SharedString::from(format::clip(role, 80)),
                description,
                task_status(tool),
                task_link(tool).map(|(id, session)| (id.to_owned(), session)),
            )
        }
        SubagentSource::Progress(agent) => (
            SharedString::from(agent.role.as_str()),
            agent
                .description
                .as_deref()
                .filter(|text| !text.is_empty())
                .map(|text| format::clip(text, 200)),
            agent.status.as_str(),
            agent
                .session
                .as_ref()
                .filter(|session| session.session_dir.is_absolute())
                .map(|session| (agent.child_thread_id.clone(), session.clone())),
        ),
    };
    let theme = cx.theme();
    // Agent lifecycle statuses mapped onto the tool status icons.
    let status = match crate::transcript::subagent::status(lifecycle) {
        "running" => ToolStatus::Running,
        "completed" | "done" => ToolStatus::Done,
        "errored" | "failed" => ToolStatus::Failed,
        _ => ToolStatus::Interrupted,
    };
    let available = link.is_some();
    let action = if available {
        "Открыть чат субагента в соседней панели"
    } else {
        "У этой задачи нет сохранённой привязки к чату субагента"
    };
    h_flex()
        .id(row_id("subagent", key))
        .when(mark.is_some(), super::projection::dim)
        .flex_initial()
        .self_start()
        .max_w_full()
        .min_w_0()
        .gap_2()
        .py_1()
        .text_sm()
        .when_some(link, |row, (child_thread_id, session)| {
            row.chat_disclosure(cx)
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(ChatEvent::OpenSubagent {
                        child_thread_id: child_thread_id.clone(),
                        session: session.clone(),
                    });
                }))
        })
        .when(!available, |row| {
            row.text_color(theme.chat_secondary_foreground)
                .hover(|style| style.text_color(theme.foreground))
        })
        .child(if lifecycle == "unknown" {
            Icon::new(gpui_kit::assets::IconName::MessageSquare)
                .small()
                .tone(IconTone::Muted)
                .into_any_element()
        } else {
            status.icon(connected)
        })
        .child(
            div()
                .min_w_0()
                .max_w(relative(0.35))
                .font_semibold()
                .child(caption(row_id("subagent-role", key), role).description(Some(action))),
        )
        .when_some(description, |row, description| {
            row.child(div().flex_1().min_w_0().child(faded(description)))
        })
        .children(mark)
        .into_any_element()
}
