// Адаптировано из Zed: crates/agent_ui/src/conversation_view/thread_view.rs
// (bounded tool previews and output disclosure).
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::{RoundedFrameCover, SelectableText};
use gpui_kit::component::highlighter::{HighlightTheme, SyntaxHighlighter};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use proteus_contracts::app_protocol::AppTranscriptTool;
use serde_json::Value;
use std::{cell::RefCell, collections::HashMap, fmt, ops::Range, sync::Arc};

use super::patch::{PreparedDiff, displayed_patch};
use super::{Chat, reveal_key, row_id};
use crate::tool_display::{self, ArgumentValue, PlanStep, StepStatus};
use crate::transcript::tool_args;
use crate::ui::fade::faded;
use crate::ui::format;
use crate::ui::kit::{self, Frame as _, Pressable as _};
use crate::ui::motion::{self, OpeningPage, Spinner, chevron, preview_page, reveal};

mod command_syntax;
mod elapsed;
mod pages;
mod terminal;
use command_syntax::{Display, Styles};
pub(super) use elapsed::{CommandElapsed, ElapsedView};
pub(super) use pages::Pages;

/// Lines of a long block shown until the user asks for all of them.
const PEEK_LINES: usize = 12;
const PEEK_CHARS: usize = 2_000;
/// Limit work per page, not how far the reader can go.
const FULL_LINES: usize = 400;
const FULL_CHARS: usize = 40_000;

#[derive(Default)]
pub(super) struct CommandSyntax(
    RefCell<
        command_syntax::Cache<AppTranscriptTool, HighlightTheme, (Range<usize>, HighlightStyle)>,
    >,
);

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum BlockPart {
    Result,
    Subject,
    Argument(SharedString),
}

impl fmt::Display for BlockPart {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Result => formatter.write_str("result"),
            Self::Subject => formatter.write_str("subject"),
            Self::Argument(name) => write!(formatter, "arg-{name}"),
        }
    }
}

impl BlockPart {
    fn id(&self, action: &str, key: u64) -> ElementId {
        ElementId::NamedInteger(format!("tool-{action}-{self}").into(), key)
    }

    fn source<'a>(&self, tool: &'a AppTranscriptTool) -> Option<&'a str> {
        let args = tool_args(tool);
        match self {
            Self::Result => tool.result.as_deref(),
            Self::Subject => {
                tool_display::subject(&tool.name, args).and_then(|(_, value)| value.as_str())
            }
            Self::Argument(name) => args.get(name.as_ref()).and_then(Value::as_str),
        }
    }
}

/// An icon category, ordered by the priority of a folded tool chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ToolStatus {
    Done,
    Interrupted,
    Failed,
    WaitingApproval,
    Running,
}

impl ToolStatus {
    pub(super) fn from_agent(lifecycle: &str) -> Self {
        match crate::transcript::subagent::status(lifecycle) {
            "running" => Self::Running,
            "completed" => Self::Done,
            "failed" => Self::Failed,
            _ => Self::Interrupted,
        }
    }

    pub(super) fn from_wire(status: &str) -> Self {
        match status {
            status if is_running(status) => Self::Running,
            "waiting_approval" => Self::WaitingApproval,
            "failed" | "denied" => Self::Failed,
            "done" => Self::Done,
            _ => Self::Interrupted,
        }
    }

    /// A lost stream cannot confirm live work. Keep settled icons as-is.
    pub(super) fn visible(self, connected: bool) -> Self {
        if !connected && matches!(self, Self::Running | Self::WaitingApproval) {
            Self::Interrupted
        } else {
            self
        }
    }

    pub(super) fn icon(self, connected: bool) -> AnyElement {
        match self.visible(connected) {
            Self::Done => Icon::new(IconName::Check)
                .xsmall()
                .tone(IconTone::Success)
                .into_any_element(),
            Self::Failed => Icon::new(IconName::CircleX)
                .xsmall()
                .tone(IconTone::Danger)
                .into_any_element(),
            Self::WaitingApproval => Icon::new(IconName::CircleAlert)
                .xsmall()
                .tone(IconTone::Warning)
                .into_any_element(),
            Self::Running => Spinner::new().xsmall().into_any_element(),
            // Settled or unconfirmed state does not animate.
            Self::Interrupted => Icon::new(Lucide::CircleStop)
                .xsmall()
                .tone(IconTone::Muted)
                .into_any_element(),
        }
    }
}

pub(super) use crate::transcript::tool_is_running as is_running;

pub(super) fn render_tool(
    chat: &Chat,
    entry: &crate::transcript::Entry,
    tool: &Arc<AppTranscriptTool>,
    expanded: bool,
    external_clip: bool,
    cx: &mut Context<Chat>,
) -> AnyElement {
    let key = entry.key;
    if expanded {
        chat.prepare_tool_diff(key, tool, cx);
    }
    let muted = cx.theme().chat_secondary_foreground;
    let reveal_id = reveal_key(cx.entity_id(), key);
    let fold = Fold {
        shell: matches!(tool.name.as_str(), "shell" | "exec_command"),
        key,
        tool,
        command_syntax: &chat.tool_command_syntax,
        full: chat.full_blocks.get(&key),
        clip: external_clip || crate::ui::motion::moving(&reveal_id, expanded, cx),
        chat: cx.entity().downgrade(),
    };
    let app: &App = cx;
    // The gap above the details is part of them, so it opens and closes
    // with them instead of jumping at the end.
    let details = reveal(reveal_id, expanded, app, || {
        // Closing disclosures can use the old view only if it still
        // matches the patch. Do not start new work while closing.
        let diffs = chat.tool_diffs.borrow();
        tool_details(&fold, tool, diffs.get(&key), app)
            .pt_1()
            .into_any_element()
    });
    // Arguments are already one click away. Only a collapsed, failed
    // call needs an extra diagnostic preview as the pointer passes over it.
    let name = div()
        .id(row_id("tool-name", key))
        .min_w_0()
        .child(faded(tool_display::display_name(&tool.name)));
    let name = if !expanded && matches!(tool.status.as_str(), "failed" | "denied") {
        super::tool_hint::row(name, cx.entity().downgrade(), key, tool.call_id.clone())
            .into_any_element()
    } else {
        name.self_start().max_w_full().into_any_element()
    };
    let mark = chat.projection.mark(entry);
    let row = v_flex().when(mark.is_some(), super::projection::dim);
    let header = h_flex()
        .gap_2()
        .font_family(cx.theme().font_family.clone())
        .text_sm()
        .min_w_0()
        .child(ToolStatus::from_wire(&tool.status).icon(chat.session.connected))
        .child(
            h_flex()
                .min_w_0()
                .child(name)
                .children(CommandElapsed::for_entry(entry, chat.session.connected)),
        )
        .children(
            chat.patch_stats
                .get(key, tool)
                .filter(|stats| *stats != (0, 0))
                .map(|(added, removed)| crate::ui::diff::stat(added, removed, cx)),
        )
        .id(row_id("tool", key))
        .chat_disclosure(cx)
        .when(tool.name == tool_display::CODE_MODE, |header| {
            header.debug_selector(|| "chat-code-mode-header".into())
        })
        .when(tool.parent_call_id.is_some(), |header| {
            header.debug_selector(|| "chat-nested-tool".into())
        })
        .children(
            (tool.name == tool_display::CODE_MODE)
                .then(|| tool.metadata["tool_calls"].as_u64())
                .flatten()
                .filter(|count| *count > 0)
                .map(|count| {
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(muted)
                        .child(format!("Вызовов: {count}"))
                }),
        )
        .children(mark)
        .child(chevron(row_id("tool-chevron", key), expanded, muted, cx))
        .on_click(cx.listener(move |this, _, _, cx| this.toggle_expanded(key, cx)));
    row.child(header).children(details).into_any_element()
}

/// Long blocks of one row are shown cut, with a fade, until the user asks
/// for all of them.
struct Fold<'a> {
    shell: bool,
    key: u64,
    tool: &'a Arc<AppTranscriptTool>,
    command_syntax: &'a CommandSyntax,
    full: Option<&'a HashMap<BlockPart, Pages>>,
    clip: bool,
    chat: WeakEntity<Chat>,
}

impl Fold<'_> {
    /// A single surface owns both the disclosure and the text. In particular,
    /// the animated preview never paints an extra pair of rounded corners at
    /// the join or inserts a control above the first line when expanded.
    fn block(&self, part: BlockPart, id: ElementId, text: &str, failed: bool, cx: &App) -> Div {
        let pages = self.full.and_then(|parts| parts.get(&part));
        let full = pages.is_some();
        let long = text.len() > PEEK_CHARS || text.lines().nth(PEEK_LINES).is_some();
        let frame = |surface: Div| {
            clipped_surface(
                surface.when(failed, |block| {
                    block
                        .border_1()
                        .border_color(cx.theme().danger.opacity(0.5))
                }),
                self.clip,
                cx,
            )
        };
        let command = self.shell && part == BlockPart::Subject;
        let selectable = |text: SharedString, display| {
            let element = SelectableText::new(id.clone(), text.clone());
            if !command {
                return element;
            }
            let theme = &cx.theme().highlight_theme;
            let grammar = SyntaxHighlighter::language_revision();
            match self.command_syntax.0.borrow_mut().styles(
                (self.tool, display),
                theme,
                grammar,
                || {
                    let mut parser = SyntaxHighlighter::new("bash");
                    let complete =
                        parser.update(None, &gpui_kit::base::input::Rope::from_str(&text), None);
                    let styles = parser.styles(&(0..text.len()), theme.as_ref());
                    (
                        styles,
                        complete && SyntaxHighlighter::language_revision() == grammar,
                    )
                },
            ) {
                Styles::Owned(styles) => element.with_highlights(styles),
                Styles::Cached(styles) => element.with_highlights(styles.iter().cloned()),
            }
        };
        if !long {
            return frame(
                kit::code_surface(cx)
                    .min_w_0()
                    .whitespace_normal()
                    .child(selectable(text.trim_end().to_owned().into(), Display::Short)),
            );
        }
        let build = |text: SharedString, display, progress| {
            div()
                .w_full()
                .min_w_0()
                .px_3()
                .pt_2()
                .pb_1()
                .whitespace_normal()
                .child(if command || matches!(display, Display::Peek) {
                    selectable(text, display).into_any_element()
                } else {
                    OpeningPage {
                        id: id.clone(),
                        text,
                        progress,
                        paint_order: false,
                    }
                    .into_any_element()
                })
        };
        let peek = || format::peek_block(text, PEEK_LINES, PEEK_CHARS);
        let preview = (!full).then(peek);
        let theme = cx.theme();
        let chat = self.chat.clone();
        let copy_chat = self.chat.clone();
        let toggle_part = part.clone();
        let copy_part = part.clone();
        let key = self.key;
        let label = if full {
            "Свернуть".to_owned()
        } else if let Some(preview) = preview.as_ref().filter(|_| text.len() <= FULL_CHARS) {
            more_label(format::line_count(text).saturating_sub(format::line_count(preview)))
        } else {
            "Показать больше".to_owned()
        };
        let (number, start) = pages.map_or((0, 0), |state| state.current(self.tool));
        let end = if full { pages::end(text, start) } else { 0 };
        let controls = h_flex()
            .gap_1()
            .child(
                v_flex().flex_1().min_w_0().child(
                    h_flex()
                        .id(part.id("more", key))
                        .min_w_0()
                        .gap_1()
                        .text_xs()
                        .chat_disclosure(cx)
                        .child(motion::menu_chevron(
                            part.id("more-caret", key),
                            full,
                            theme.chat_secondary_foreground,
                            motion::moves(cx),
                        ))
                        .child(faded(label))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            chat.update(cx, |chat, cx| {
                                chat.toggle_full(key, toggle_part.clone(), cx)
                            })
                            .ok();
                        }),
                ),
            )
            .when(full && (number > 0 || end < text.len()), |bar| {
                let turn = |label: &'static str, next: Option<usize>| {
                    let part = part.clone();
                    let view = self.chat.clone();
                    let source = Arc::downgrade(self.tool);
                    h_flex()
                        .id(part.id(label, key))
                        .text_xs()
                        .chat_disclosure(cx)
                        .child(label)
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            let _ = view.update(cx, |chat, cx| {
                                let Some(row) = chat.row_of(key) else { return };
                                let Some(tool) = source.upgrade() else { return };
                                if !chat.display_transcript().entries()[row]
                                    .tool
                                    .as_ref()
                                    .is_some_and(|t| Arc::ptr_eq(t, &tool))
                                {
                                    return;
                                }
                                let Some(pages) = chat
                                    .full_blocks
                                    .get_mut(&key)
                                    .and_then(|blocks| blocks.get_mut(&part))
                                else {
                                    return;
                                };
                                if pages.current(&tool) != (number, start) {
                                    return;
                                }
                                pages.turn(&tool, next);
                                chat.scroller.update(cx, |state, cx| {
                                    state.toggled(row..row + 1, false, cx);
                                    state.jump_to_loaded_row(row, None, cx);
                                });
                                cx.notify();
                            });
                        })
                };
                bar.gap_2()
                    .when(number > 0, |b| b.child(turn("Назад", None)))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("Часть {}", number + 1)),
                    )
                    .when(end < text.len(), |b| b.child(turn("Далее", Some(end))))
            })
            .child(kit::copy_button(
                part.id("copy", key),
                "Копировать весь текст",
                move |cx| {
                    copy_chat
                        .read_with(cx, |chat, _| {
                            chat.tool_block_source(key, &copy_part).map(str::to_owned)
                        })
                        .ok()
                        .flatten()
                },
            ));
        let body = preview_page(
            full_reveal_key(self.chat.entity_id(), key, &part),
            full,
            cx,
            || {
                div()
                    .relative()
                    .overflow_hidden()
                    .child(build(preview.unwrap_or_else(peek).into(), Display::Peek, None))
                    .child(bottom_fade(theme.muted))
            },
            |progress| {
                let end = if full { end } else { pages::end(text, 0) };
                let slice = &text[start..end];
                let shown = shown_page(slice);
                build(
                    shown,
                    if start == 0 {
                        Display::Full
                    } else {
                        Display::Page(start)
                    },
                    progress,
                )
            },
        );
        frame(
            kit::code_surface(cx)
                .px_0()
                .py_0()
                .min_w_0()
                .flex()
                .flex_col()
                .child(body)
                .child(controls.w_full().px_3().pb_1()),
        )
    }
}

// LF-only pages can become the displayed SharedString directly. The source
// is borrowed only during this call; the UI still owns its exact bounded text.
fn shown_page(slice: &str) -> SharedString {
    let slice = slice
        .strip_suffix("\r\n")
        .or_else(|| slice.strip_suffix('\n'))
        .unwrap_or(slice);
    let mut matches = memchr::memmem::find_iter(slice.as_bytes(), b"\r\n");
    let Some(first) = matches.next() else {
        return slice.into();
    };
    let mut normalized = String::with_capacity(slice.len());
    let mut start = 0;
    for at in std::iter::once(first).chain(matches) {
        normalized.push_str(&slice[start..at]);
        normalized.push('\n');
        start = at + 2;
    }
    normalized.push_str(&slice[start..]);
    normalized.into()
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn displayed_page_matches_normalized_line_endings() {
    let parts = ["", "hello", "\n", "\r", "\r\n", "😀я", "\r\r\n", "\n\r"];
    for left in parts {
        for middle in parts {
            for right in parts {
                let text = [left, middle, right].concat();
                let expected = text
                    .strip_suffix("\r\n")
                    .or_else(|| text.strip_suffix('\n'))
                    .unwrap_or(&text)
                    .replace("\r\n", "\n");
                assert_eq!(shown_page(&text).as_ref(), expected);
            }
        }
    }
}

fn more_label(hidden: usize) -> String {
    if hidden == 0 {
        return "Показать больше".into();
    }
    let noun = format::count_form(hidden, ["строку", "строки", "строк"]);
    format!("Показать ещё {hidden} {noun}")
}

pub(super) fn full_reveal_key(chat: EntityId, key: u64, part: &BlockPart) -> SharedString {
    format!("tool-preview-{chat}-{key}-{part}").into()
}

impl Chat {
    /// Copy the source instead of the bounded preview; fetch it at click
    /// time, so large tool results are not cloned for a toolbar every frame.
    fn tool_block_source(&self, key: u64, part: &BlockPart) -> Option<&str> {
        let tool = self
            .display_transcript()
            .entries()
            .iter()
            .find(|entry| entry.key == key)
            .and_then(|entry| entry.tool.as_ref())?;
        part.source(tool)
    }
}

/// The end of a cut block melts into its background.
fn bottom_fade(background: Hsla) -> Div {
    crate::ui::fade::bottom(background, crate::ui::prefs::scaled(56.)).max_h(relative(1.))
}

/// Only actual surfaces follow the clipping edge of an outer tool/chain
/// disclosure. Headers, argument rows and the gaps between cards stay clear.
fn clipped_surface(surface: Div, clip: bool, cx: &App) -> Div {
    if !clip {
        return surface;
    }
    div().relative().w_full().min_w_0().child(surface).child(
        RoundedFrameCover::uniform(cx.theme().radius_lg)
            .backdrop(cx.theme().background)
            .clip_bottom_to_content_mask(true),
    )
}

fn tool_details(
    fold: &Fold<'_>,
    tool: &AppTranscriptTool,
    diff: Option<&PreparedDiff>,
    cx: &App,
) -> Div {
    let key = fold.key;
    let args = tool_args(tool);
    let code_mode = tool.name == tool_display::CODE_MODE;
    let details = v_flex().w_full().min_w_0().pl_5().gap_2();
    let patch = displayed_patch(tool);
    let mut plan = (tool.name == tool_display::UPDATE_PLAN)
        .then(|| tool_display::plan_steps(args))
        .into_iter()
        .flatten()
        .peekable();
    let diff = patch
        .and_then(|patch| diff?.view_for_patch(tool, patch, cx))
        .filter(|view| view.read(cx).has_files());
    let has_plan = plan.peek().is_some();
    let failed = matches!(tool.status.as_str(), "failed" | "denied");
    // A stale or empty preview cannot stand in for a real tool result.
    let show_result = failed || (diff.is_none() && !has_plan);
    let poll = (tool.name == "write_stdin" && !failed)
        .then(|| terminal::poll(args, tool.result.as_deref()?))
        .flatten();
    let details = match patch {
        Some(_) => details.children(diff.map(|diff| {
            clipped_surface(
                div()
                    .w_full()
                    .min_w_0()
                    .surface_frame(cx)
                    .overflow_hidden()
                    .child(diff),
                fold.clip,
                cx,
            )
        })),
        None if let Some(ref poll) = poll => {
            let view = fold.chat.clone();
            details.child(
                h_flex()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .text_xs()
                            .text_color(cx.theme().chat_secondary_foreground)
                            .child(SelectableText::new(
                                row_id("poll-caption", key),
                                poll.caption.clone(),
                            )),
                    )
                    .when(
                        poll.output.len() <= PEEK_CHARS
                            && poll.output.lines().nth(PEEK_LINES).is_none(),
                        |bar| {
                            bar.child(kit::copy_button(
                                row_id("copy-poll", key),
                                "Копировать исходный результат",
                                move |cx| {
                                    view.read_with(cx, |chat, _| {
                                        chat.tool_block_source(key, &BlockPart::Result)
                                            .map(str::to_owned)
                                    })
                                    .ok()
                                    .flatten()
                                },
                            ))
                        },
                    ),
            )
        }
        None if has_plan => details.child(plan_list(plan, cx)),
        None if code_mode => details,
        None => details.children(argument_details(fold, tool, cx)),
    };
    let result = tool
        .result
        .as_deref()
        .map(|raw| poll.as_ref().map_or(raw, |p| p.output))
        .filter(|result| show_result && !result.trim().is_empty())
        .map(|result| {
            fold.block(
                BlockPart::Result,
                row_id("tool-result", key),
                result,
                failed,
                cx,
            )
        });
    if code_mode {
        details
            .children(result.map(|output| detail_section("Вывод", output, cx)))
            .children(argument_details(fold, tool, cx))
    } else {
        details.children(result)
    }
}

fn detail_section(title: impl Into<SharedString>, body: impl IntoElement, cx: &App) -> Div {
    v_flex()
        .gap_1()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().chat_secondary_foreground)
                .child(faded(title)),
        )
        .child(body)
}

/// Keep compact values alongside their names and display long strings in
/// the same bounded, selectable surface as tool commands and results.
fn argument_details<'a>(
    fold: &'a Fold<'a>,
    tool: &'a AppTranscriptTool,
    cx: &'a App,
) -> impl Iterator<Item = AnyElement> + 'a {
    let key = fold.key;
    let theme = cx.theme();
    let args = tool_args(tool);
    let subject = tool_display::subject(&tool.name, args);
    let full_subject = subject
        .and_then(|(_, value)| value.as_str())
        // Empty polls, Enter and Ctrl-D have no useful text preview.
        // Keep their raw arguments available without an empty code surface.
        .filter(|text| {
            text.chars()
                .any(|ch| !ch.is_whitespace() && !ch.is_control())
        })
        .map(|text| {
            let block = fold.block(
                BlockPart::Subject,
                row_id("tool-subject", key),
                text,
                false,
                cx,
            );
            if tool.name == tool_display::CODE_MODE {
                detail_section("JavaScript", block, cx).into_any_element()
            } else {
                block.into_any_element()
            }
        })
        .or_else(|| {
            tool_display::path_list_preview(&tool.name, args)
                .map(|text| code_block(row_id("tool-paths", key), text, cx).into_any_element())
        });
    let mono = theme.mono_font_family.clone();
    // A headline subject is only excluded when the details actually show it.
    // Non-text subjects without a dedicated preview still belong in the list.
    let shown_subject = full_subject.as_ref().and(subject).map(|(key, _)| key);
    let rows = tool_display::other_args(args, shown_subject)
        .filter(move |(name, _)| {
            !(tool.name == "write_stdin"
                && *name == "chars"
                && args.get("chars").and_then(Value::as_str) == Some(""))
        })
        .map(move |(name, value)| {
            let name = SharedString::from(name);
            let part = BlockPart::Argument(name.clone());
            let value_id = part.id("argument", key);
            match value {
                ArgumentValue::Block(text) => {
                    let block = fold.block(part, value_id, text, false, cx);
                    detail_section(name, block, cx).into_any_element()
                }
                ArgumentValue::Inline(value) => h_flex()
                    .gap_2()
                    .items_start()
                    .min_w_0()
                    .text_xs()
                    .font_family(mono.clone())
                    .child(
                        div()
                            .flex_none()
                            .max_w(relative(0.4))
                            .text_color(theme.muted_foreground)
                            .child(faded(format!("{name}:"))),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .whitespace_normal()
                            .child(SelectableText::new(value_id, value)),
                    )
                    .into_any_element(),
            }
        });
    full_subject.into_iter().chain(rows)
}

pub(super) fn plan_list<'a>(steps: impl IntoIterator<Item = PlanStep<'a>>, cx: &App) -> Div {
    let theme = cx.theme();
    v_flex()
        .gap_1()
        .text_sm()
        .children(steps.into_iter().map(|step| {
            let (icon, tone) = match step.status {
                StepStatus::Completed => (Lucide::CircleCheck, IconTone::Success),
                StepStatus::InProgress => (Lucide::CircleDot, IconTone::Warning),
                StepStatus::Pending => (Lucide::Minus, IconTone::Muted),
            };
            h_flex()
                .gap_2()
                .items_start()
                .child(Icon::new(icon).xsmall().tone(tone).mt_0p5())
                .child(
                    div()
                        .min_w_0()
                        .when(step.status == StepStatus::Completed, |text| {
                            text.text_color(theme.muted_foreground)
                        })
                        .child(SharedString::from(step.step)),
                )
        }))
}

pub(super) fn code_block(id: ElementId, text: String, cx: &App) -> Div {
    kit::code_surface(cx)
        .min_w_0()
        .whitespace_normal()
        .child(SelectableText::new(id, text))
}

#[cfg(test)]
mod status_tests {
    use super::{ToolStatus, more_label};

    #[test]
    fn browsing_an_old_output_does_not_pin_it_or_reuse_offsets_for_a_new_revision() {
        use super::{AppTranscriptTool, Arc, Pages, Value};
        let mut pages = Pages::default();
        let mut tool = Arc::new(AppTranscriptTool {
            parent_call_id: None,
            call_id: "one".into(),
            name: "fixture".into(),
            args: Value::Null,
            effective_args: None,
            status: "done".into(),
            result: Some("row\n".repeat(540)),
            metadata: Value::Null,
            terminal: None,
        });
        pages.turn(&tool, Some(1600));
        assert_eq!(pages.current(&tool), (1, 1600));
        assert_eq!(Arc::strong_count(&tool), 1);
        pages.turn(&tool, None);
        assert_eq!(pages.current(&tool), (0, 0));
        pages.turn(&tool, Some(1600));
        Arc::make_mut(&mut tool).result = Some("short".into());
        assert_eq!(pages.current(&tool), (0, 0));
    }

    #[test]
    fn footer_counts_actual_missing_lines_and_handles_a_single_clipped_line() {
        assert_eq!(more_label(0), "Показать больше");
        for (n, noun) in [
            (1, "строку"),
            (2, "строки"),
            (12, "строк"),
            (21, "строку"),
            (24, "строки"),
            (58, "строк"),
            (111, "строк"),
        ] {
            assert_eq!(more_label(n), format!("Показать ещё {n} {noun}"));
        }
    }

    #[test]
    fn disconnected_pending_calls_are_unknown_and_reconnect_restores_their_status() {
        for canonical in ["running", "approved", "waiting_approval"] {
            let status = ToolStatus::from_wire(canonical);
            assert_eq!(status.visible(false), ToolStatus::Interrupted);
            assert_eq!(status.visible(true), status);
        }
        // Settled outcomes keep their presentation.
        for canonical in ["done", "failed", "denied", "interrupted", "canceled"] {
            let status = ToolStatus::from_wire(canonical);
            assert_eq!(status.visible(false), status);
            assert_eq!(status.visible(true), status);
        }
    }
}
