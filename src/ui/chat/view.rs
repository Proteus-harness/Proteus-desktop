use gpui_kit::base::SelectableText;
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::rc::Rc;
use std::time::Instant;

use super::Chat;
use super::row_layout::RowContext;
use super::scroller::{ChatList, ChatScroller, FooterState};
use crate::transcript::tool_chain_key;
use crate::ui::{motion, prefs};

impl Render for Chat {
    /// The conversation: thread, pending requests and composer.
    /// Files dropped anywhere on it attach to the draft.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_readonly_history(cx);
        let thread_entering = self
            .transcript_entered_at
            .get_or_insert_with(Instant::now)
            .elapsed()
            < motion::BASE;
        if !self.display_transcript().entries().is_empty() {
            crate::startup_trace::first("chat.transcript.render");
            if self.api.is_none() && self.codex.is_none() && self.readonly.is_none() {
                crate::startup_trace::first("chat.saved_tail.rendered");
            }
        }
        let compact_tools = prefs::visual(cx).view.compact_tools;
        let last_visible = self.last_visible_row();
        let tail_chain = last_visible.and_then(|row| self.chain_at(row, compact_tools));
        let tail_row = tail_chain.as_ref().map(|rows| rows.start).or(last_visible);
        self.prepare_turn_stamp(tail_row, cx);
        let live = !self.archived();
        let activity = live.then(|| self.session.activity()).flatten();
        let activity_chain = activity.as_ref().and_then(|_| {
            let entries = self.display_transcript().entries();
            let rows = tail_chain.as_ref()?;
            let head = tool_chain_key(entries, rows);
            Some((entries[rows.start].key, self.chain_open(head)))
        });
        let receipt = live
            .then(|| self.session.feedback.latest_receipt())
            .flatten()
            .map(|send| send.id.clone());
        let activity_head = activity_chain.and_then(|(key, open)| {
            (!open && self.history.at_live_tail(&self.session.transcript)).then_some(key)
        });
        // The stopwatch belongs to the root execution, not to the caption
        // (which moves below an open chain and can disappear while writing).
        let started = self
            .session
            .external
            .as_ref()
            .map_or_else(|| self.session.feedback.started_at(), |run| run.started_at);
        let clock_head = activity_chain.map(|(key, _)| key).zip(started);
        if self.run_elapsed.as_ref().map(|(start, _)| *start) != started {
            self.run_elapsed = None;
        }
        if let Some((_, start)) = clock_head {
            self.run_elapsed.get_or_insert_with(|| {
                (start, cx.new(|_| super::tool_row::ElapsedView::run(start)))
            });
        }
        // The provider has its own transport retry budget. Only elapsed time
        // is observable here. A chain already has its own root-run clock.
        let wait = self.session.feedback.model_wait_started().filter(|_| {
            activity_chain.is_none()
                && self.session.external.is_none()
                && activity
                    .as_ref()
                    .is_some_and(|a| a.animated && a.inline_key.is_none())
        });
        if self.model_elapsed.as_ref().map(|(start, _)| *start) != wait {
            self.model_elapsed = wait.map(|start| {
                (
                    start,
                    cx.new(|_| super::tool_row::ElapsedView::waiting(start)),
                )
            });
        }
        let caption_changed = activity.as_ref().is_some_and(|activity| {
            self.thinking_caption.update(cx, |caption, cx| {
                caption.set_caption(activity.text, activity.animated, cx)
            })
        });
        let already_shown = activity
            .as_ref()
            .and_then(|activity| activity.inline_key)
            .zip(last_visible)
            .is_some_and(|(key, row)| self.display_transcript().entries()[row].key == key);
        let queue = self
            .session
            .pending
            .as_ref()
            .filter(|p| live && !p.queued_user_messages.is_empty())
            .and_then(|p| {
                let count = self.session.visible_queue().count();
                (count != 0).then(|| {
                    (
                        p.stream_id.clone(),
                        p.seq,
                        count,
                        self.session.connected,
                        self.queue_busy,
                    )
                })
            });
        let thinking = activity.is_some() && activity_head.is_none() && !already_shown;
        // Streaming, TurnFinished, and the settled snapshot can be painted
        // separately. Share one line with the final timestamp / copy controls.
        // A tool can itself end a block at steering. Its activity is often
        // inside the header, not in the footer that normally fills this line.
        let reserve_stamp = !thinking
            && live
            && last_visible.is_some_and(|row| {
                let entry = &self.display_transcript().entries()[row];
                if !self.session.running() {
                    // Esc may settle execution before the final snapshot. A
                    // partial reply cannot show a stamp yet (stamp::turn_end).
                    return entry.streaming && self.history.at_live_tail(&self.session.transcript);
                }
                tail_chain.is_some()
                    || already_shown
                    || entry.role == crate::transcript::Role::Assistant
                    || entry.compaction().is_some()
                    || entry.tool.is_some()
                    || entry.subagent.is_some()
            });
        let footer_state = FooterState {
            turn_note: if live {
                self.notice.inline_revision()
            } else {
                None
            },
            queue,
            thinking,
            reserve_stamp,
            receipt,
        };
        let indent_activity = footer_state.thinking && activity_chain.is_some_and(|(_, open)| open);
        let running = self.session.connected && self.session.running();
        // This is still the same display transcript used for the stamp above.
        let row_context = super::row_layout::row_context(
            self.display_transcript().entries(),
            compact_tools,
            self.history.range(&self.session.transcript),
            |_| last_visible,
        );
        let thread = self.thread_view.read(cx);
        let previous_head = thread.activity_head;
        let previous_clock = thread.clock_head;
        if thread.row_context != row_context
            || thread.footer != footer_state
            || thread.indent_activity != indent_activity
            || previous_head != activity_head
            || previous_clock != clock_head
            || caption_changed
            || thread.running != running
        {
            if previous_head != activity_head {
                for key in previous_head.into_iter().chain(activity_head) {
                    self.remeasure_row(key, cx);
                }
            } else if caption_changed && let Some(key) = activity_head {
                // It is the same virtual row, but its retained layout may
                // still contain the previous caption width and paint.
                self.remeasure_row(key, cx);
            }
            if previous_clock != clock_head {
                for (key, _) in previous_clock.into_iter().chain(clock_head) {
                    if Some(key) != activity_head && Some(key) != previous_head {
                        self.remeasure_row(key, cx);
                    }
                }
            }
            self.thread_view.update(cx, |thread, cx| {
                thread.row_context = row_context;
                thread.footer = footer_state;
                thread.indent_activity = indent_activity;
                thread.activity_head = activity_head;
                thread.clock_head = clock_head;
                thread.running = running;
                cx.notify();
            });
        }
        v_flex()
            .id("chat")
            .relative()
            .when_some(
                self.readonly.as_ref().map(|binding| binding.focus.clone()),
                |view, focus| view.track_focus(&focus),
            )
            .size_full()
            // The pane covers its rounded corners above the chat. Supply the
            // same opaque backdrop inside it so history tiles can prove what
            // to rasterize text over. Translucent themes keep the pane fill.
            .when(cx.theme().background.a >= 1., |chat| {
                chat.bg(cx.theme().background)
            })
            .when(self.can_pick_images(), |chat| {
                chat.drag_over::<ExternalPaths>(|chat, _, _, cx| chat.bg(cx.theme().drop_target))
            })
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if this.readonly.is_none() && this.session.connected {
                    this.attach_files(paths.paths(), cx)
                }
            }))
            .children(self.render_readonly_header(cx))
            .child(motion::fade_in_if(
                div()
                    .relative()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .child(self.thread_view.clone())
                    .children(self.render_notice(cx).map(|note| {
                        super::shared::chat_toast(window).child(note)
                    })),
                "thread-enter",
                thread_entering,
            ))
            .capture_action(cx.listener(
                |this, _: &gpui_kit::component::input::Copy, window, cx| {
                    if this.readonly.is_none()
                        && this.composer.focus_handle(cx).is_focused(window)
                        && this.composer.read(cx).selected_range().is_empty()
                        && this.stop_from_keyboard(cx)
                    {
                        cx.stop_propagation();
                    }
                },
            ))
            .capture_action(cx.listener(
                |this, _: &gpui_kit::component::input::Escape, window, cx| {
                    if this.readonly.is_none()
                        && this.composer.focus_handle(cx).is_focused(window)
                        && (this.deny_pending(cx)
                            || (!this.has_draft(cx) && this.stop_from_keyboard(cx)))
                    {
                        cx.stop_propagation();
                    }
                },
            ))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.readonly.is_some() {
                    return;
                }
                let keystroke = &event.keystroke;
                let handled = match keystroke.key.as_str() {
                    // A popup or a free-answer field owns its Escape. Only
                    // the composer offers the chat's deny shortcut.
                    "enter"
                        if keystroke.modifiers == Modifiers::secondary_key(cx)
                            && this.composer.focus_handle(cx).is_focused(window)
                            && !this.has_draft(cx) =>
                    {
                        this.approve_from_composer(event.is_held, cx)
                    }
                    "escape" if this.composer.focus_handle(cx).is_focused(window) => {
                        this.deny_pending(cx)
                            || (!this.has_draft(cx) && this.stop_from_keyboard(cx))
                    }
                    key if !keystroke.modifiers.modified() => key
                        .parse::<usize>()
                        .is_ok_and(|digit| this.pick_option(digit, window, cx)),
                    _ => false,
                };
                if handled {
                    cx.stop_propagation();
                }
            }))
            .children(self.render_status(cx).map(|status| {
                super::shared::chat_status(window).child(status)
            }))
            .children(self.composer_host.as_ref().map(|host| host.view.clone()))
            .child(self.scrollbar.clone())
    }
}

/// The thumb's hover, fade and wheel updates must not notify Chat. Every
/// retained row reads Chat, so that notification would rebuild them all.
pub(super) struct ChatScrollbar {
    handle: super::scroller::HistoryScrollbar,
    _position: Subscription,
    _input: Subscription,
}

impl ChatScrollbar {
    pub(super) fn new(
        scroller: &Entity<ChatScroller>,
        thread: &Entity<ChatListView>,
        cx: &mut Context<Self>,
    ) -> Self {
        let handle = scroller.read(cx).scrollbar_handle();
        let owner = scroller.entity_id();
        Self {
            handle,
            _position: cx.observe(thread, |_, _, cx| cx.notify()),
            _input: cx.observe_self(move |bar, cx| {
                if bar.handle.take_thumb_input() {
                    App::notify(cx, owner);
                }
            }),
        }
    }
}

impl Render for ChatScrollbar {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // The track spans the composer, while its handle measures the list.
        div().absolute().inset_0().child(
            Scrollbar::vertical(&self.handle)
                .id("chat-scrollbar")
                .viewport_from_layout()
                .scroll_viewport_from_handle(),
        )
    }
}

pub(super) struct ChatListView {
    chat: WeakEntity<Chat>,
    scroller: Entity<ChatScroller>,
    row_context: RowContext,
    pub(super) timeline: Entity<super::timeline::Timeline>,
    footer: FooterState,
    indent_activity: bool,
    activity_head: Option<u64>,
    clock_head: Option<(u64, Instant)>,
    running: bool,
    copy_source: gpui_kit::base::VirtualListCopySource,
    _scroll: Subscription,
}

impl ChatListView {
    pub(super) fn new(
        chat: WeakEntity<Chat>,
        scroller: Entity<ChatScroller>,
        cx: &mut Context<Self>,
    ) -> Self {
        let scroll = cx.observe(&scroller, |_, _, cx| cx.notify());
        let timeline = cx.new(|_| super::timeline::Timeline::new(chat.clone(), scroller.clone()));
        let copy_chat = chat.clone();
        let copy_source: gpui_kit::base::VirtualListCopySource = Rc::new(move |range, cx| {
            let Some(chat) = copy_chat.upgrade() else {
                return Vec::new();
            };
            let chat = chat.read(cx);
            let start = chat
                .history
                .range(&chat.session.transcript)
                .map_or(0, |range| range.start);
            let entries = chat.display_transcript().entries();
            let from = range.start.saturating_sub(start);
            let to = range.end.saturating_sub(start).min(entries.len());
            entries
                .get(from..to)
                .into_iter()
                .flatten()
                .filter(|entry| {
                    matches!(
                        entry.role,
                        crate::transcript::Role::User | crate::transcript::Role::Assistant
                    ) && !entry.streaming
                        && !entry.text.trim().is_empty()
                })
                .map(|entry| entry.text.clone())
                .collect()
        });
        Self {
            chat,
            scroller,
            row_context: RowContext::default(),
            timeline,
            footer: FooterState::default(),
            indent_activity: false,
            activity_head: None,
            clock_head: None,
            running: false,
            copy_source,
            _scroll: scroll,
        }
    }
}

impl Render for ChatListView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(chat) = self.chat.upgrade() else {
            return Empty.into_any_element();
        };
        motion::drive_owned(window, cx);
        let renderer = super::thread::thread_renderer(
            chat.clone(),
            Instant::now(),
            self.activity_head,
            self.clock_head,
        );
        let thinking = self.footer.thinking;
        let reserve_stamp = self.footer.reserve_stamp;
        let indent_activity = self.indent_activity;
        ChatList::new("thread", self.scroller.clone(), renderer)
            .scrollbar(false)
            .step_on_frame()
            .when(prefs::visual(cx).view.turn_markers, |list| {
                list.timeline(self.timeline.clone())
            })
            .row_context(self.row_context.clone())
            .copy_source(self.copy_source.clone())
            .footer(self.footer.clone(), move |window, cx| {
                chat.render_part(cx, |chat, cx| {
                    chat.render_feedback(thinking, reserve_stamp, indent_activity, window, cx)
                })
            })
            .running(self.running)
            .into_any_element()
    }
}

impl Chat {
    pub(super) fn activity_caption(&self) -> AnyElement {
        crate::ui::surfaces::feedback::activity()
            .child(self.thinking_caption.clone())
            .children(self.model_elapsed.as_ref().map(|(_, timer)| timer.clone()))
            .into_any_element()
    }

    /// A local send receipt is visible in the first frame after Enter. The
    /// canonical thread stays server-owned and replaces it on its own echo.
    fn render_feedback(
        &self,
        thinking: bool,
        reserve_stamp: bool,
        indent_activity: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        if self.archived() {
            return Empty.into_any_element();
        }
        let receipt = self.session.feedback.latest_receipt();
        let mut queue = self.session.visible_queue().peekable();
        let note = self.render_turn_note(cx);
        if note.is_none()
            && receipt.is_none()
            && !thinking
            && !reserve_stamp
            && queue.peek().is_none()
        {
            return Empty.into_any_element();
        }
        let theme = cx.theme();
        super::shared::chat_column(h_flex(), window)
            .justify_center()
            .child(
                v_flex()
                    .w_full()
                    .max_w(prefs::chat_width(cx))
                    .when(reserve_stamp, |footer| footer.child(div().h_6()))
                    .when(thinking, |footer| {
                        footer.child(
                            h_flex()
                                .debug_selector(|| "chat-activity-tail".into())
                                .h_6()
                                .min_w_0()
                                .when(indent_activity, |row| row.pl_4())
                                .font_family(theme.font_family.clone())
                                .text_sm()
                                .child(self.activity_caption()),
                        )
                    })
                    .children(note.map(|note| div().pt_1().min_w_0().child(note)))
                    .children(
                        queue.map(|message| super::composer::queued_bubble(message, self, cx)),
                    )
                    .children(receipt.map(|send| {
                        v_flex()
                            .id(SharedString::from(format!("sending-{}", send.id)))
                            .pt_4()
                            .w_full()
                            .items_end()
                            .gap_0p5()
                            .children(send.attachments.render_pending(cx))
                            .when(!send.text.is_empty(), |row| {
                                row.child(super::thread::user_bubble(
                                    "pending-bubble".into(),
                                    SelectableText::new("pending-text", send.text.clone()),
                                    cx,
                                ))
                            })
                            // Same height *and gap* as queue actions and user_footer.
                            .child(div().h_5())
                    })),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use ::gpui::{TestAppContext, VisualTestContext};
    use proteus_contracts::app_protocol::{
        AppRun, AppRunStatus, AppTranscriptMessage, AppTranscriptTool,
    };

    use super::*;

    #[::core::prelude::v1::test]
    fn expanded_patch_views_are_prepared_only_when_their_members_mount() {
        let mut app = TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
            prefs::update_settings(cx, |prefs| prefs.view.compact_tools = false);
            cx.set_reduce_motion(true);
        });
        let visual = app.add_empty_window();
        let first_patch = "*** Begin Patch\n*** Update File: file\n@@\n-old\n+new\n*** End Patch";
        let next_patch = "*** Begin Patch\n*** Update File: file\n@@\n-old\n+next\n*** End Patch";
        let chat = visual.update(|window, cx| {
            let mut session = crate::ui::chat::Session::new("/synthetic/mounted-diffs".into());
            let change = session.transcript.reset(
                (0..100)
                    .map(|index| AppTranscriptMessage {
                        timestamp_ms: None,
                        message_id: None,
                        phase: None,
                        role: "tool".into(),
                        text: String::new(),
                        images: vec![],
                        subagent: None,
                        turn_metrics: None,
                        streaming: false,
                        tool: Some(AppTranscriptTool {
                            parent_call_id: None,
                            call_id: format!("patch-{index}"),
                            name: "apply_patch".into(),
                            args: serde_json::json!({"patch": first_patch}),
                            effective_args: None,
                            status: "done".into(),
                            result: None,
                            metadata: serde_json::Value::Null,
                            terminal: None,
                        }),
                    })
                    .collect(),
            );
            cx.new(|cx| {
                let mut chat = Chat::base(
                    None,
                    WeakEntity::new_invalid(),
                    session,
                    Rc::new(|_, _, _| None),
                    window,
                    cx,
                );
                chat.apply_change(change, cx);
                chat.expanded.extend(
                    chat.session
                        .transcript
                        .entries()
                        .iter()
                        .map(|entry| entry.key),
                );
                chat
            })
        });
        visual.update(|window, cx| {
            chat.update(cx, |chat, cx| {
                let _ = chat.render(window, cx);
                assert!(
                    chat.tool_diffs.borrow().is_empty(),
                    "shell paint is not a patch mount"
                );
            });
            let mut render_row =
                super::super::thread::thread_renderer(chat.clone(), Instant::now(), None, None);
            let _ = render_row(10, window, cx);
            let _ = render_row(20, window, cx);
            let (key, source, identity) = {
                let chat = chat.read(cx);
                let first = &chat.session.transcript.entries()[10];
                let second = &chat.session.transcript.entries()[20];
                let diffs = chat.tool_diffs.borrow();
                assert_eq!(diffs.len(), 2);
                assert!(diffs.contains_key(&second.key));
                let source = first.tool.as_ref().unwrap();
                let view = diffs[&first.key]
                    .view_for_patch(source, first_patch, cx)
                    .unwrap();
                assert!(view.read(cx).has_files());
                (first.key, source.clone(), view.entity_id())
            };
            let _ = render_row(10, window, cx);
            chat.update(cx, |chat, cx| {
                let diffs = chat.tool_diffs.borrow();
                assert_eq!(
                    diffs[&key]
                        .view_for_patch(&source, first_patch, cx)
                        .unwrap()
                        .entity_id(),
                    identity
                );
                drop(diffs);
                chat.expanded.remove(&key);
            });
            let _ = render_row(10, window, cx);
            chat.update(cx, |chat, cx| {
                let mut replacement = source.clone();
                std::sync::Arc::make_mut(&mut replacement).args =
                    serde_json::json!({"patch": next_patch});
                // Reopening a changed tool revision refreshes the existing
                // diff instead of discarding its fold/scroll identity.
                chat.expanded.insert(key);
                chat.prepare_tool_diff(key, &replacement, cx);
                let diffs = chat.tool_diffs.borrow();
                let view = diffs[&key]
                    .view_for_patch(&replacement, next_patch, cx)
                    .unwrap();
                assert_eq!(view.entity_id(), identity);
                assert!(view.read(cx).matches_patch_source(next_patch));
                assert!(
                    diffs[&key]
                        .view_for_patch(&source, first_patch, cx)
                        .is_none()
                );
                assert_eq!(diffs.len(), 2);
            });
        });
        visual.run_until_parked();
    }

    #[::core::prelude::v1::test]
    fn thumb_chrome_stays_local_but_drag_input_reaches_the_list_once() {
        use gpui_kit::component::scroll::ScrollbarHandle as _;
        let app = TestAppContext::single();
        let changes = Rc::new(Cell::new(0));
        let (track, thread, _observe) = app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
            let state = cx.new(|_| ChatScroller::new(true));
            let thread =
                cx.new(|cx| ChatListView::new(WeakEntity::new_invalid(), state.clone(), cx));
            let track = cx.new(|cx| ChatScrollbar::new(&state, &thread, cx));
            let count = changes.clone();
            let observe = cx.observe(&thread, move |_, _| count.set(count.get() + 1));
            (track, thread, observe)
        });
        // The scrollbar emits these for wheel activity and the fade timer.
        for _ in 0..8 {
            app.update(|cx| cx.notify(track.entity_id()));
        }
        assert_eq!(changes.get(), 0);
        app.update(|cx| {
            let handle = &track.read(cx).handle;
            handle.start_drag();
            handle.set_offset(point(px(0.), px(-40.)));
            cx.notify(track.entity_id());
        });
        assert_eq!(changes.get(), 1);
        app.update(|cx| {
            track.read(cx).handle.end_drag();
            cx.notify(track.entity_id());
        });
        assert_eq!(changes.get(), 2);
        // Reflecting the new position must not notify the list recursively.
        app.update(|cx| cx.notify(thread.entity_id()));
        assert_eq!(changes.get(), 3);
    }

    #[::core::prelude::v1::test]
    fn scrolling_reuses_the_composer_but_chat_updates_rebuild_it() {
        let mut app = TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        let builds = Rc::new(Cell::new(0));
        let chat = app.open_window(size(px(800.), px(600.)), |window, cx| {
            window.set_view_retention(true);
            let count = builds.clone();
            Chat::base(
                None,
                WeakEntity::new_invalid(),
                crate::ui::chat::Session::new("/synthetic/composer-scroll".into()),
                Rc::new(move |_, slot, _| {
                    if slot == super::super::ComposerSlot::ControlsStart {
                        count.set(count.get() + 1);
                    }
                    None
                }),
                window,
                cx,
            )
        });
        let scroller = chat
            .read_with(&app, |chat, _| chat.scroller.clone())
            .unwrap();
        let scroll = |app: &mut TestAppContext| {
            app.update(|cx| scroller.update(cx, |_, cx| cx.notify()));
        };
        for _ in 0..3 {
            scroll(&mut app);
        }
        let settled = builds.get();
        assert_ne!(settled, 0);
        for _ in 0..6 {
            scroll(&mut app);
        }
        assert_eq!(builds.get(), settled);
        chat.update(&mut app, |chat, _, cx| {
            chat.attachments_loading = true;
            cx.notify();
        })
        .unwrap();
        assert!(builds.get() > settled);
    }

    #[::core::prelude::v1::test]
    fn unchanged_chat_render_does_not_notify_the_thread_view() {
        let mut app = TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        let visual = app.add_empty_window();
        let chat = visual.update(|window, cx| {
            cx.new(|cx| {
                Chat::base(
                    None,
                    WeakEntity::new_invalid(),
                    crate::ui::chat::Session::new("/synthetic/thread-presentation".into()),
                    Rc::new(|_, _, _| None),
                    window,
                    cx,
                )
            })
        });
        let notifications = Rc::new(Cell::new(0));
        let _observation = visual.update(|_, cx| {
            let thread = chat.read(cx).thread_view.clone();
            let notifications = notifications.clone();
            cx.observe(&thread, move |_, _| {
                notifications.set(notifications.get() + 1)
            })
        });

        for _ in 0..2 {
            visual.update(|window, cx| {
                chat.update(cx, |chat, cx| {
                    let _ = chat.render(window, cx);
                });
            });
        }
        visual.run_until_parked();
        assert_eq!(notifications.get(), 0);
    }

    #[::core::prelude::v1::test]
    fn canceled_reply_reserves_stamp_until_final_snapshot() {
        let mut app = TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        let visual = app.add_empty_window();
        visual.update(|window, cx| {
            let mut session = crate::ui::chat::Session::new("/synthetic/esc".into());
            session.connected = true;
            session.execution.last = Some(AppRun {
                run_id: "interrupted".into(),
                options: Default::default(),
                status: AppRunStatus::Canceled,
                error: None,
            });
            let chat = cx.new(|cx| {
                Chat::base(
                    None,
                    WeakEntity::new_invalid(),
                    session,
                    Rc::new(|_, _, _| None),
                    window,
                    cx,
                )
            });
            chat.update(cx, |chat, cx| {
                for streaming in [true, false] {
                    let change = chat.session.transcript.reset(vec![AppTranscriptMessage {
                        timestamp_ms: Some(1000),
                        message_id: Some(uuid::Uuid::nil()),
                        phase: None,
                        role: "assistant".into(),
                        text: "Partial reply".into(),
                        images: vec![],
                        subagent: None,
                        turn_metrics: None,
                        streaming,
                        tool: None,
                    }]);
                    chat.apply_change(change, cx);
                    let _ = chat.render(window, cx);
                    let footer = &chat.thread_view.read(cx).footer;
                    assert!(!footer.thinking);
                    assert_eq!(footer.reserve_stamp, streaming);
                }
            });
        });
    }

    #[::core::prelude::v1::test]
    fn activity_moves_between_the_collapsed_header_and_the_compact_tail() {
        let mut app = TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
            prefs::update_settings(cx, |prefs| prefs.view.compact_tools = true);
            cx.set_reduce_motion(true);
        });
        let visual = app.add_empty_window();
        visual.simulate_resize(size(px(480.), px(480.)));
        let chat = visual.update(|window, cx| {
            let mut session = crate::ui::chat::Session::new("/synthetic/activity".into());
            session.connected = true;
            session.execution.active = Some(AppRun {
                run_id: "active".into(),
                options: Default::default(),
                status: AppRunStatus::Running,
                error: None,
            });
            session.feedback.execution(&session.execution);
            session.transcript.set_root_thread(Some(uuid::Uuid::nil()));
            let change = session.transcript.reset(vec![AppTranscriptMessage {
                timestamp_ms: None,
                message_id: None,
                phase: None,
                role: "tool".into(),
                text: String::new(),
                images: vec![],
                subagent: None,
                turn_metrics: None,
                streaming: false,
                tool: Some(AppTranscriptTool {
                    parent_call_id: None,
                    call_id: "call-0".into(),
                    name: "code_mode".into(),
                    args: serde_json::Value::Null,
                    effective_args: None,
                    status: "done".into(),
                    result: None,
                    metadata: serde_json::Value::Null,
                    terminal: None,
                }),
            }]);
            let chat = cx.new(|cx| {
                let mut chat = Chat::base(
                    None,
                    WeakEntity::new_invalid(),
                    session,
                    Rc::new(|_, _, _| None),
                    window,
                    cx,
                );
                chat.apply_change(change, cx);
                chat
            });
            window.replace_root(cx, |window, cx| {
                gpui_kit::component::Root::new(chat.clone(), window, cx)
            });
            chat
        });
        fn draw(visual: &mut VisualTestContext) {
            visual.update(|window, cx| window.draw(cx).clear(cx));
            visual.run_until_parked();
        }
        draw(visual);
        let single = visual.debug_bounds("chat-code-mode-header").unwrap();
        assert!(visual.debug_bounds("chat-tool-chain-header").is_none());
        chat.update(visual, |chat, cx| {
            let change = chat.session.transcript.apply_runtime_owned(
                uuid::Uuid::nil(),
                proteus_contracts::domain::Event::ToolCallRequested {
                    call: proteus_contracts::domain::ToolCall::new(
                        "call-1",
                        "long_tool_name_".repeat(20),
                        serde_json::Value::Null,
                    ),
                    parent_call_id: Some("call-0".into()),
                },
            );
            chat.apply_change(change, cx);
            cx.notify();
        });
        draw(visual);
        let header = visual.debug_bounds("chat-tool-chain-header").unwrap();
        assert_eq!(single.top(), header.top());
        assert_eq!(single.size.height, header.size.height);
        assert!(visual.debug_bounds("chat-code-mode-header").is_none());
        let caption = visual.debug_bounds("chat-status-caption").unwrap();
        chat.read_with(visual, |chat, cx| {
            let footer = &chat.thread_view.read(cx).footer;
            assert!(
                footer.reserve_stamp && !footer.thinking,
                "a tool may receive the response stamp before a steering message"
            );
        });
        let check_clock = |visual: &mut VisualTestContext| {
            let count = visual.debug_bounds("chat-tool-chain-count").unwrap();
            let elapsed = visual.debug_bounds("chat-run-seconds").unwrap();
            let arrow = visual.debug_bounds("chat-tool-chain-chevron").unwrap();
            assert!(elapsed.size.width > px(0.));
            assert!(count.right() <= elapsed.left() && elapsed.right() <= arrow.left());
        };
        check_clock(visual);
        assert!(header.contains(&caption.center()));
        assert!(
            caption.right() < header.right(),
            "leave the chevron visible"
        );
        assert!(
            header.contains(
                &visual
                    .debug_bounds("chat-tool-chain-count")
                    .unwrap()
                    .center()
            )
        );
        assert!(visual.debug_bounds("chat-activity-tail").is_none());

        chat.update(visual, |chat, cx| {
            // The previous nested call has finished. A concurrently running
            // child would own a distinct caption, not the thinking indicator.
            let change = chat.session.transcript.apply_runtime_owned(
                uuid::Uuid::nil(),
                proteus_contracts::domain::Event::ToolFinished {
                    result: proteus_contracts::domain::ToolResult::error(
                        "call-1".into(),
                        "finished",
                    ),
                },
            );
            chat.apply_change(change, cx);
            let event = proteus_contracts::domain::Event::AssistantReasoningTextDelta {
                offset: 0,
                message_id: uuid::Uuid::from_u128(10),
                text: "Reasoning between tool calls".into(),
            };
            chat.session.feedback.runtime(&event);
            let change = chat
                .session
                .transcript
                .apply_runtime_owned(uuid::Uuid::nil(), event);
            chat.apply_change(change, cx);
            cx.notify();
        });
        draw(visual);
        assert!(visual.debug_bounds("chat-activity-tail").is_none());
        assert!(visual.debug_bounds("chat-reasoning-header").is_none());
        assert!(visual.debug_bounds("chat-summary-line").is_none());
        let running = visual.debug_bounds("chat-tool-chain-header").unwrap();
        assert_eq!(running.top(), header.top());
        assert_eq!(running.size.height, header.size.height);
        assert!(running.contains(&visual.debug_bounds("chat-status-caption").unwrap().center()));
        chat.read_with(visual, |chat, cx| {
            assert!(chat.thread_view.read(cx).footer.reserve_stamp);
        });
        visual.simulate_click(running.center(), Default::default());
        draw(visual);
        assert!(visual.debug_bounds("chat-summary-line").is_some());
        assert!(
            visual.debug_bounds("chat-activity-tail").is_none(),
            "the streaming summary already shows progress"
        );
        assert!(visual.debug_bounds("chat-status-caption").is_none());
        let expanded = visual.debug_bounds("chat-tool-chain-header").unwrap();
        visual.simulate_click(expanded.center(), Default::default());
        draw(visual);
        chat.update(visual, |chat, cx| {
            let change = chat.session.transcript.apply_runtime_owned(
                uuid::Uuid::nil(),
                proteus_contracts::domain::Event::AssistantReasoningMessageCompleted {
                    message_id: uuid::Uuid::from_u128(10),
                    text: "Reasoning between tool calls".into(),
                },
            );
            chat.apply_change(change, cx);
            cx.notify();
        });
        draw(visual);
        assert!(visual.debug_bounds("chat-reasoning-header").is_none());
        assert!(visual.debug_bounds("chat-summary-line").is_none());
        chat.read_with(visual, |chat, cx| {
            assert!(
                chat.thread_view.read(cx).footer.reserve_stamp,
                "a folded summary must not remove the footer of a tool chain"
            );
        });
        let header = visual.debug_bounds("chat-tool-chain-header").unwrap();
        visual.simulate_click(header.center(), Default::default());
        draw(visual);
        let open_header = visual.debug_bounds("chat-tool-chain-header").unwrap();
        check_clock(visual);
        assert!(visual.debug_bounds("chat-summary-line").is_some());
        assert!(visual.debug_bounds("chat-reasoning-header").is_none());
        let tail = visual.debug_bounds("chat-activity-tail").unwrap();
        chat.read_with(visual, |chat, cx| {
            let footer = &chat.thread_view.read(cx).footer;
            assert!(
                !footer.reserve_stamp && footer.thinking,
                "visible activity already occupies the stamp line"
            );
        });
        assert_eq!(open_header.size.height, header.size.height);
        assert!(tail.top() >= open_header.bottom());
        assert!(tail.contains(&visual.debug_bounds("chat-status-caption").unwrap().center()));
        assert!(visual.debug_bounds("chat-nested-tool").is_none());
        let code_mode = visual.debug_bounds("chat-code-mode-header").unwrap();
        assert_eq!(
            visual.debug_bounds("chat-status-caption").unwrap().left(),
            code_mode.left()
        );
        visual.simulate_click(code_mode.center(), Default::default());
        draw(visual);
        let nested = visual.debug_bounds("chat-nested-tool").unwrap();
        assert!(nested.top() >= code_mode.bottom());
        assert!(nested.left() > code_mode.left());
        visual.simulate_click(code_mode.center(), Default::default());
        draw(visual);
        assert!(visual.debug_bounds("chat-nested-tool").is_none());

        let header = visual.debug_bounds("chat-tool-chain-header").unwrap();
        visual.simulate_click(header.center(), Default::default());
        draw(visual);
        assert!(visual.debug_bounds("chat-activity-tail").is_none());
        visual.update(|_, cx| prefs::update_settings(cx, |prefs| prefs.view.compact_tools = false));
        draw(visual);
        assert!(visual.debug_bounds("chat-tool-chain-header").is_none());
        assert!(visual.debug_bounds("chat-run-seconds").is_none());
        assert_eq!(
            visual
                .debug_bounds("chat-activity-tail")
                .unwrap()
                .size
                .height,
            tail.size.height
        );

        chat.update(visual, |chat, cx| {
            let change = chat.session.transcript.apply_runtime_owned(
                uuid::Uuid::nil(),
                proteus_contracts::domain::Event::ToolCallRequested {
                    call: proteus_contracts::domain::ToolCall::new(
                        "standalone",
                        "exec_command",
                        serde_json::Value::Null,
                    ),
                    parent_call_id: None,
                },
            );
            chat.apply_change(change, cx);
            cx.notify();
        });
        draw(visual);
        assert!(visual.debug_bounds("chat-activity-tail").is_none());

        chat.update(visual, |chat, cx| {
            chat.session.execution.active = None;
            chat.session.feedback.execution(&chat.session.execution);
            cx.notify();
        });
        draw(visual);
        assert!(visual.debug_bounds("chat-status-caption").is_none());
    }
}
