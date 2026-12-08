use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::rc::Rc;
use std::time::Instant;

use super::Chat;
use super::row_layout::RowContext;
use super::scroller::{ChatList, ChatScroller, FooterState};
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
        self.prepare_tool_diffs(cx);
        let compact_tools = prefs::visual(cx).view.compact_tools;
        let last_visible = self.last_visible_row();
        let tail_chain = last_visible.and_then(|row| self.chain_at(row, compact_tools));
        let tail_row = tail_chain.as_ref().map(|rows| rows.start).or(last_visible);
        self.prepare_turn_stamp(tail_row, cx);
        let activity_chain = tail_chain.or_else(|| {
            // Streamed reasoning can briefly sit after a folded run while
            // the model decides its next call. It should not shuttle the
            // status into the footer and back for each reasoning segment.
            let entries = self.display_transcript().entries();
            let row = last_visible?;
            if !compact_tools || entries[row].role != crate::transcript::Role::Reasoning {
                return None;
            }
            let Some(crate::transcript::ToolGroup::Unfolded(rows)) =
                crate::transcript::tool_group(entries, row)
            else {
                return None;
            };
            self.chain_at(rows.start.checked_sub(1)?, true)
        });
        let live = !self.archived();
        let activity = live.then(|| self.session.activity()).flatten();
        let receipt = live
            .then(|| self.session.feedback.latest_receipt())
            .flatten()
            .map(|(send, previous)| (send.id.clone(), send.status(), previous));
        let activity_head = activity_chain.as_ref()
            .filter(|_| {
                activity.is_some()
                    && receipt.is_none()
                    && self.history.at_live_tail(&self.session.transcript)
            })
            .and_then(|rows| {
                let entries = self.display_transcript().entries();
                let head = crate::transcript::tool_chain_key(entries, rows);
                (!self.chain_open(head)).then_some(entries[rows.start].key)
            });
        let caption_changed = activity.as_ref().is_some_and(|activity| {
            self.thinking_caption.update(cx, |caption, cx| {
                caption.set_caption(activity.text, activity.animated, cx)
            })
        });
        let tool_already_shown = activity
            .as_ref()
            .and_then(|activity| activity.tool_call_id)
            .zip(last_visible)
            .is_some_and(|(call_id, row)| {
                self.display_transcript().entries()[row]
                    .tool
                    .as_ref()
                    .is_some_and(|tool| tool.call_id == call_id)
            });
        let footer_state = FooterState {
            thinking: activity.is_some() && activity_head.is_none() && !tool_already_shown,
            receipt,
        };
        let indent_activity = footer_state.thinking && activity_chain.as_ref().is_some_and(|rows| {
            self.chain_open(crate::transcript::tool_chain_key(self.display_transcript().entries(), rows))
        });
        let running = self.session.connected && self.session.running();
        // The track spans the composer, while its handle measures the list.
        let scrollbar = Scrollbar::vertical(&self.scrollbar)
            .id("chat-scrollbar")
            .viewport_from_layout()
            .scroll_viewport_from_handle();
        // This is still the same display transcript used for the stamp above.
        let row_context = super::row_layout::row_context(
            self.display_transcript().entries(),
            compact_tools,
            self.history.range(&self.session.transcript),
            |_| last_visible,
        );
        let thread = self.thread_view.read(cx);
        let previous_head = thread.activity_head;
        if thread.row_context != row_context
            || thread.footer != footer_state
            || thread.indent_activity != indent_activity
            || previous_head != activity_head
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
            self.thread_view.update(cx, |thread, cx| {
                thread.row_context = row_context;
                thread.footer = footer_state;
                thread.indent_activity = indent_activity;
                thread.activity_head = activity_head;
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
            .drag_over::<ExternalPaths>(|chat, _, _, cx| chat.bg(cx.theme().drop_target))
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
                    .children(self.render_notice(cx)),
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
            .when(self.readonly.is_none(), |view| {
                view.child(self.render_composer(window, cx))
            })
            .child(div().absolute().inset_0().child(scrollbar))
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
        let renderer =
            super::thread::thread_renderer(chat.clone(), Instant::now(), self.activity_head);
        let thinking = self.footer.thinking;
        let indent_activity = self.indent_activity;
        ChatList::new("thread", self.scroller.clone(), renderer)
            .scrollbar(false)
            .step_on_frame()
            .timeline(self.timeline.clone())
            .row_context(self.row_context.clone())
            .copy_source(self.copy_source.clone())
            .footer(self.footer.clone(), move |_, cx| {
                chat.read(cx)
                    .render_feedback(thinking, indent_activity, cx)
                    .unwrap_or_else(|| Empty.into_any_element())
            })
            .running(self.running)
            .into_any_element()
    }
}

impl Chat {
    /// A local send receipt is visible in the first frame after Enter. The
    /// canonical thread stays server-owned and replaces it on its own echo.
    fn render_feedback(&self, thinking: bool, indent_activity: bool, cx: &App) -> Option<AnyElement> {
        if self.archived() {
            return None;
        }
        let receipt = self.session.feedback.latest_receipt();
        if receipt.is_none() && !thinking {
            return None;
        }
        let theme = cx.theme();
        Some(
            h_flex()
                .w_full()
                .justify_center()
                .px_6()
                .child(
                    v_flex()
                        .w_full()
                        .max_w(prefs::chat_width(cx))
                        .max_h(prefs::scaled(176.))
                        .overflow_hidden()
                        .gap_2()
                        .children(receipt.map(|(send, previous)| {
                            let preview = send.preview();
                            let clipped = preview.len() < send.text.len();
                            v_flex()
                                .id(SharedString::from(format!("sending-{}", send.id)))
                                .w_full()
                                .items_end()
                                .gap_0p5()
                                .child(
                                    v_flex()
                                        .font_family(prefs::user_chat_font(cx))
                                        .max_w(relative(0.85))
                                        .px_3()
                                        .py_2()
                                        .gap_1()
                                        .rounded(theme.radius_lg)
                                        .bg(theme.secondary)
                                        .text_color(theme.secondary_foreground)
                                        .when(!preview.is_empty(), |bubble| {
                                            bubble.child(
                                                div()
                                                    .relative()
                                                    .max_h(prefs::scaled(96.))
                                                    .overflow_hidden()
                                                    .text_size(prefs::chat_text(cx))
                                                    .child(SharedString::from(preview))
                                                    .when(clipped, |block| {
                                                        block.child(crate::ui::fade::bottom(
                                                            theme.secondary,
                                                            prefs::scaled(20.),
                                                        ))
                                                    }),
                                            )
                                        })
                                        .when(!send.images.is_empty(), |bubble| {
                                            bubble.child(div().text_sm().child(format!(
                                                "Изображений: {}",
                                                send.images.len()
                                            )))
                                        }),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "sending-status-{}",
                                            send.id
                                        )))
                                        .flex_initial()
                                        .max_w_full()
                                        .text_xs()
                                        .text_color(theme.chat_secondary_foreground)
                                        .hover(|style| style.text_color(theme.foreground))
                                        .child(if previous == 0 {
                                            send.status().to_owned()
                                        } else {
                                            format!("{} · ещё сообщений: {previous}", send.status())
                                        }),
                                )
                        }))
                        .when(thinking, |footer| {
                            footer.child(
                                h_flex()
                                    .debug_selector(|| "chat-activity-tail".into())
                                    .min_w_0()
                                    .when(indent_activity, |row| row.pl_4())
                                    .font_family(theme.font_family.clone())
                                    .text_sm()
                                    .child(self.thinking_caption.clone()),
                            )
                        }),
                )
                .into_any_element(),
        )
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
            let change = session.transcript.reset(
                ["code_mode".into(), "long_tool_name_".repeat(20)]
                    .into_iter()
                    .enumerate()
                    .map(|(row, name)| AppTranscriptMessage {
                        timestamp_ms: None,
                        message_id: None,
                        phase: None,
                        role: "tool".into(),
                        text: String::new(),
                        images: vec![],
                        subagent: None,
                        streaming: false,
                        tool: Some(AppTranscriptTool {
                            parent_call_id: (row == 1).then(|| "call-0".into()),
                            call_id: format!("call-{row}"),
                            name,
                            args: serde_json::Value::Null,
                            effective_args: None,
                            status: if row == 0 { "done" } else { "running" }.into(),
                            result: None,
                            metadata: serde_json::Value::Null,
                            terminal: None,
                        }),
                    })
                    .collect(),
            );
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
        let header = visual.debug_bounds("chat-tool-chain-header").unwrap();
        let caption = visual.debug_bounds("chat-status-caption").unwrap();
        assert!(header.contains(&caption.center()));
        assert!(
            caption.right() < header.right(),
            "leave the chevron visible"
        );
        assert!(header.contains(&visual.debug_bounds("chat-tool-chain-count").unwrap().center()));
        assert!(visual.debug_bounds("chat-activity-tail").is_none());

        chat.update(visual, |chat, cx| {
            let change = chat.session.transcript.apply_runtime_owned(
                uuid::Uuid::nil(),
                proteus_contracts::domain::Event::AssistantReasoningTextDelta {
                    offset: 0,
                    message_id: uuid::Uuid::from_u128(10),
                    text: "Reasoning between tool calls".into(),
                },
            );
            chat.apply_change(change, cx);
            cx.notify();
        });
        draw(visual);
        assert!(visual.debug_bounds("chat-activity-tail").is_none());
        let header = visual.debug_bounds("chat-tool-chain-header").unwrap();
        visual.simulate_click(header.center(), Default::default());
        draw(visual);
        let open_header = visual.debug_bounds("chat-tool-chain-header").unwrap();
        let tail = visual.debug_bounds("chat-activity-tail").unwrap();
        assert_eq!(open_header.size.height, header.size.height);
        assert!(tail.top() >= open_header.bottom());
        assert!(tail.contains(&visual.debug_bounds("chat-status-caption").unwrap().center()));
        assert!(visual.debug_bounds("chat-nested-tool").is_none());
        let code_mode = visual.debug_bounds("chat-code-mode-header").unwrap();
        assert_eq!(visual.debug_bounds("chat-status-caption").unwrap().left(), code_mode.left());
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
