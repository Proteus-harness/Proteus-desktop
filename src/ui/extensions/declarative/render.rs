//! Native rendering of the widget tree an extension sends.

use std::sync::Arc;

use crate::ui::kit::Frame as _;
use gpui_kit::component::input::Textarea;
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::button::Fit;
use super::tone::{icon_tone, tone_color};
use super::view::DeclarativeView;
use crate::declarative::widget::{Direction, Gap, Node, TextSize, TextSource, Tone};
use crate::ui::fade::faded;
use crate::ui::kit;
use crate::ui::kit::ButtonLabel as _;
use crate::ui::prefs;

mod table;

impl DeclarativeView {
    pub(super) fn disclosure_mounted(&self, node: &Node, open: bool, moving: bool) -> bool {
        let mounted = open || moving;
        if let Some(gate) = self.fields.disclosure_layout.get(&std::ptr::from_ref(node)) {
            gate.set_descendants_active(mounted);
        }
        mounted
    }

    /// `path` is the position in the tree; it keys element ids and the
    /// selected tab, so they survive a new tree of the same shape.
    pub(super) fn node(&self, node: &Node, path: &str, cx: &mut Context<Self>) -> AnyElement {
        let element = match node {
            Node::SettingRow {
                id,
                label,
                description,
                control,
                reset,
                below,
            } => {
                let title = crate::ui::fade::caption(
                    ElementId::Name(format!("setting-row-title-{id}").into()),
                    label.as_str(),
                )
                .description(description.as_deref());
                let title = h_flex().min_w_0().gap_1().child(title).when_some(
                    reset.as_ref(),
                    |title, reset| {
                        let this = cx.entity().downgrade();
                        let action = reset.action.clone();
                        let value = reset.value.clone();
                        title.child(kit::setting_reset(
                            ElementId::Name(format!("setting-row-reset-{id}").into()),
                            reset.hint.clone().unwrap_or_else(|| "По умолчанию".into()),
                            move |window, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    this.focus_reset_root(window, cx);
                                    this.act(action.clone(), value.as_deref().cloned(), cx);
                                });
                            },
                            cx,
                        ))
                    },
                );
                let content = self.node(control, &format!("{path}.setting({}:{id})", id.len()), cx);
                let content = div()
                    .min_w_0()
                    .max_w_full()
                    .when(
                        !*below && matches!(control.as_ref(), Node::Input { .. }),
                        |cell| cell.w(prefs::scaled(160.)),
                    )
                    .child(content);
                let fit = if *below {
                    kit::RowFit::Below
                } else {
                    kit::RowFit::Fixed
                };
                kit::settings_row(title, content, fit)
                    .minimum_control_width(if matches!(control.as_ref(), Node::Input { .. }) {
                        64.
                    } else {
                        36.
                    })
                    .into_any_element()
            }
            Node::Person {
                name,
                detail,
                github_user_id,
                inline: true,
            } => h_flex()
                .min_w_0()
                .gap_1p5()
                .text_xs()
                .child(super::person::avatar(name, *github_user_id, 18.))
                .child(div().min_w_0().child(faded(name.as_str())))
                .when(!detail.is_empty(), |line| {
                    line.child(
                        div()
                            .min_w_0()
                            .text_color(cx.theme().muted_foreground)
                            .child(faded(detail.as_str())),
                    )
                })
                .into_any_element(),
            Node::Person {
                name,
                detail,
                github_user_id,
                inline: false,
            } => v_flex()
                .w_full()
                .items_center()
                .py_3()
                .gap_2()
                .child(super::person::avatar(name, *github_user_id, 36.))
                .child(div().max_w_full().text_lg().child(faded(name.as_str())))
                .child(
                    div()
                        .max_w_full()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(faded(detail.as_str())),
                )
                .into_any_element(),
            Node::Disclosure {
                id,
                label,
                open,
                children,
            } => {
                let opened = self.fields.disclosures.get(id).copied().unwrap_or(*open);
                let key: SharedString =
                    format!("extension-disclosure-{}-{id}", cx.entity_id()).into();
                let (id, toggle) = (id.clone(), key.clone());
                let density = if self.settings_page() {
                    kit::DisclosureDensity::Settings
                } else {
                    kit::DisclosureDensity::Compact
                };
                let header = kit::disclosure_header(ElementId::Name(key.clone()), density, cx)
                    .child(crate::ui::motion::chevron(
                        ElementId::Name(key.clone()),
                        opened,
                        cx.theme().muted_foreground,
                        cx,
                    ))
                    .child(faded(label.as_str()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.emit(super::view::WillResize);
                        if !opened {
                            this.reset_nested_disclosures(&id);
                        }
                        this.fields.disclosures.insert(id.clone(), !opened);
                        crate::ui::motion::toggled_in(cx.entity_id(), toggle.clone(), !opened, cx);
                        cx.notify();
                    }));
                // The motion helper takes an immutable App, but building the subtree
                // needs the mutable view context. Use one instant for both decisions.
                let at = std::time::Instant::now();
                let moving = !opened && crate::ui::motion::moving_at(&key, opened, at, cx);
                let body = if self.disclosure_mounted(node, opened, moving) {
                    let inset = cx
                        .theme()
                        .radius
                        .max(prefs::scaled(8.).to_pixels(cx.theme().font_size));
                    let content = self
                        .fill(children, path, cx)
                        .w_full()
                        .px(inset)
                        .pb(inset)
                        .into_any_element();
                    crate::ui::motion::reveal_at(key, opened, at, cx, || content)
                } else {
                    None
                };
                kit::surface(
                    v_flex()
                        .w_full()
                        .disclosure_frame(cx)
                        .child(header)
                        .children(body),
                    cx,
                )
            }
            Node::Cells {
                columns,
                legend,
                segments,
            } => super::cells::cells(path, *columns, *legend, segments, cx),
            Node::Graph { id, .. } => div()
                .flex_1()
                .min_h_0()
                .children(self.fields.graphs.get(id).cloned())
                .into_any_element(),
            Node::Select {
                id,
                label,
                options,
                action,
            } => {
                // The deferred popup keeps this render's options without copying their values.
                let (options, action, this) =
                    (Arc::clone(options), action.clone(), cx.weak_entity());
                crate::ui::context::menu_button(
                    ElementId::Name(format!("select-menu-{id}").into()),
                    kit::button(ElementId::Name(format!("select-{id}").into()))
                        .small()
                        .min_w_0()
                        .max_w_full()
                        .faded_label(label.clone())
                        .px_1p5(),
                    true,
                    move |menu: PopupMenu, _, _| {
                        options
                            .iter()
                            .enumerate()
                            .fold(menu, |menu, (index, option)| {
                                let (options, action, this) =
                                    (Arc::clone(&options), action.clone(), this.clone());
                                menu.item(
                                    crate::ui::selection::menu_option(
                                        option.label.clone(),
                                        option.selected,
                                    )
                                    .on_click(
                                        move |_, _, cx| {
                                            let _ = this.update(cx, |this, cx| {
                                                this.act(
                                                    action.clone(),
                                                    Some(options[index].value.clone()),
                                                    cx,
                                                )
                                            });
                                        },
                                    ),
                                )
                            })
                    },
                )
                .when(self.settings_page(), |menu| menu.settings_selector())
                .min_w_0()
                .max_w_full()
                .into_any_element()
            }
            Node::Menu { .. } => super::button::menu(node, path, Fit::Normal, cx),
            Node::Checkbox {
                label,
                checked,
                action,
                value,
            } => {
                let (action, value, checked) = (action.clone(), value.clone(), *checked);
                kit::checkbox(ElementId::Name(format!("decl-check-{path}").into()))
                    .label(label.clone())
                    .checked(checked)
                    .small()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let value =
                            serde_json::json!({"checked": !checked, "value": value.as_deref()});
                        this.act(action.clone(), Some(value), cx)
                    }))
                    .into_any_element()
            }
            Node::Unknown => div()
                .px_2()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("Этот элемент требует более новой версии Proteus.")
                .into_any_element(),
            Node::Fill { children } => self
                .fill(children, path, cx)
                .flex_1()
                .w_full()
                .min_h_0()
                .into_any_element(),
            Node::Bar { children, border } => {
                self.bar(children, *border, path, cx).into_any_element()
            }
            Node::PanelEditor { children } => {
                self.panel_editor(children, path, cx).into_any_element()
            }
            Node::Loading { text } => crate::ui::state::loading(
                SharedString::from(format!("loading-{path}")),
                text.clone(),
                cx,
            ),
            Node::Empty { text } => super::layout::empty(text, cx).into_any_element(),
            Node::Icon { name, tone } => Icon::new(super::icon(Some(name)))
                .small()
                .flex_none()
                .tone(icon_tone(*tone))
                .into_any_element(),
            Node::Split { children, widths } => {
                let border = cx.theme().border;
                let last = children.len().saturating_sub(1);
                h_flex()
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .children(children.iter().enumerate().map(|(index, child)| {
                        let path = format!("{path}.{index}");
                        let element = self.node(child, &path, cx);
                        let column = v_flex()
                            .h_full()
                            .min_h_0()
                            .min_w_0()
                            .when(index < last, |column| {
                                column.border_r_1().border_color(border)
                            });
                        let column = match widths.get(index).copied().flatten() {
                            Some(width) => column.w(prefs::scaled(width)).flex_none(),
                            None => column.flex_1(),
                        };
                        match child {
                            Node::Fill { .. }
                            | Node::Tree { .. }
                            | Node::Lanes { .. }
                            | Node::List { .. }
                            | Node::Diff { .. }
                            | Node::Terminal { .. } => column.child(element),
                            // Ordinary content scrolls inside its own column.
                            _ => {
                                let id = SharedString::from(format!("split-{path}"));
                                let scroll = v_flex()
                                    .id(id.clone())
                                    .size_full()
                                    .overflow_y_scroll()
                                    .p_3()
                                    .gap_3()
                                    .child(element);
                                column.child(crate::ui::wheel::fades::plain(
                                    id,
                                    scroll,
                                    self.scroll_background(cx),
                                ))
                            }
                        }
                    }))
                    .into_any_element()
            }
            Node::Input {
                id,
                search: true,
                placeholder,
                ..
            } => self
                .fields
                .inputs
                .get(id)
                .and_then(|input| match &input.state {
                    super::fields::Text::Line(input) => Some(
                        crate::ui::search::Search::new(
                            ElementId::Name(format!("search-{id}").into()),
                            input.clone(),
                            self.focus.clone(),
                            placeholder.clone(),
                        )
                        .into_any_element(),
                    ),
                    super::fields::Text::Area(_) => None,
                })
                .unwrap_or_else(|| div().into_any_element()),
            Node::Input {
                id, flush, mono, ..
            } => {
                let mono = mono.then(|| cx.theme().mono_font_family.clone());
                let input = self.fields.inputs.get(id);
                let settings = input.is_some_and(|input| input.settings);
                div()
                    .w_full()
                    .min_w_0()
                    .map(|field| {
                        if *flush {
                            field.pt_1p5()
                        } else if settings {
                            field
                        } else {
                            field.p_2()
                        }
                    })
                    .when_some(mono, |field, family| field.font_family(family))
                    .children(input.map(|input| {
                        match &input.state {
                            super::fields::Text::Line(state) => kit::input(state)
                                .w_full()
                                .map(|control| if settings { control.small() } else { control })
                                .appearance(!*flush)
                                .into_any_element(),
                            super::fields::Text::Area(state) => {
                                let area = if *flush {
                                    Textarea::new(state).appearance(false)
                                } else {
                                    kit::textarea(state, cx)
                                };
                                super::fields::textarea::render(
                                    input,
                                    id,
                                    state,
                                    area.small().w_full(),
                                    cx,
                                )
                            }
                        }
                    }))
                    .into_any_element()
            }
            Node::Svg {
                source,
                width,
                height,
                ..
            } => div()
                .w_full()
                .min_w_0()
                .children(self.images.get(source, *width, *height).map(|image| {
                    image
                        .element_in_box(
                            format!("svg-{path}"),
                            cx.entity_id(),
                            size(*width, *height),
                        )
                        .w(prefs::scaled(*width))
                        .h(prefs::scaled(*height))
                        .max_w_full()
                }))
                .into_any_element(),
            Node::RichText { id, .. } => self
                .fields
                .rich_text
                .get(id)
                .map(|text| text.element(self.host(cx).and_then(|host| host.content_chat())))
                .unwrap_or_else(|| div().into_any_element()),
            Node::Content { id, .. } => {
                let content = self
                    .fields
                    .contents
                    .get(id)
                    .map(|content| content.element());
                if self.is_document() {
                    crate::ui::wheel::middle::column(
                        SharedString::from(format!("document-content-{id}")),
                        v_flex()
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .p_3()
                            .children(content)
                            .overflow_y_scrollbar(),
                    )
                    .into_any_element()
                } else {
                    content.unwrap_or_else(|| div().into_any_element())
                }
            }
            Node::Code {
                id,
                text,
                language,
                wrap,
                embedded: true,
                ..
            } => match self.fields.codes.get(id) {
                Some(super::fields::Code::Plain(plain)) => plain.render(id, language, cx),
                state => super::rich_text::embedded_code(
                    id,
                    text,
                    language,
                    *wrap,
                    state.and_then(super::fields::Code::editor),
                    state.is_some_and(super::fields::Code::horizontal_overflow),
                    cx,
                ),
            },
            Node::Code { id, height, .. } => {
                let frame = div()
                    .when(height.is_none(), |node| node.flex_1())
                    .when_some(*height, |node, height| node.h(prefs::scaled(height)))
                    .min_h_0();
                if let Some(editor) = self
                    .fields
                    .codes
                    .get(id)
                    .and_then(super::fields::Code::editor)
                {
                    let frame = frame.child(
                        super::code_block::readonly_editor(editor, cx)
                            .when(self.is_document(), |editor| {
                                editor.bg(cx.theme().background)
                            })
                            .h_full(),
                    );
                    if self.is_document() {
                        crate::ui::wheel::middle::area(
                            SharedString::from(format!("document-code-{id}")),
                            frame,
                            crate::ui::wheel::middle::Target::Editor(editor.clone()),
                        )
                        .into_any_element()
                    } else {
                        frame.into_any_element()
                    }
                } else {
                    frame.into_any_element()
                }
            }
            Node::Diff { id, height, .. } => div()
                .when(height.is_none(), |node| node.flex_1())
                .when_some(*height, |node, height| node.h(prefs::scaled(height)))
                .min_h_0()
                .min_w_0()
                .children(self.fields.diffs.get(id).cloned())
                .into_any_element(),
            Node::Terminal { id, .. } => div()
                .flex_1()
                .min_h_0()
                .children(self.fields.terminals.get(id).cloned())
                .into_any_element(),
            Node::Tree { id, .. } => div()
                .when(!self.embedded, |view| view.flex_1())
                .min_h_0()
                .children(self.fields.trees.get(id).cloned())
                .into_any_element(),
            Node::Lanes { id, .. } => div()
                .flex_1()
                .min_h_0()
                .children(self.fields.lanes.get(id).cloned())
                .into_any_element(),
            Node::List { id, .. } => div()
                .flex_1()
                .min_h_0()
                .children(self.fields.lists.get(id).cloned())
                .into_any_element(),
            Node::Steps { id, .. } => div()
                .w_full()
                .p_1()
                .children(self.fields.steps.get(id).cloned())
                .into_any_element(),
            Node::Sortable { id, items, action } => {
                let rows = items
                    .iter()
                    .map(|item| {
                        let id = item.id.as_str();
                        let label = SharedString::from(item.label.as_str());
                        if item.children.is_empty() {
                            let child = div().px_3().py_2().text_sm().child(faded(label.clone()));
                            return crate::ui::reorder::Row::new(id, label, child);
                        }

                        let child_path = format!("{path}.sort({}:{id})", id.len());
                        let child = self.fill(&item.children, &child_path, cx).w_full();
                        let row = crate::ui::reorder::Row::new(id, label, child);
                        // A late drag preview keeps this accepted row, even
                        // if the extension replaces its tree before the lift.
                        let (view, children) =
                            (cx.weak_entity(), std::sync::Arc::clone(&item.children));
                        row.preview(move |cx| {
                            view.update(cx, |this, cx| {
                                this.fill(&children, &child_path, cx)
                                    .w_full()
                                    .into_any_element()
                            })
                            .ok()
                        })
                    })
                    .collect();
                let (this, action) = (cx.weak_entity(), action.clone());
                crate::ui::reorder::List::new(
                    ElementId::Name(format!("sortable-{}-{id}", cx.entity_id()).into()),
                    rows,
                    move |id, before, _, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.act(
                                action.clone(),
                                Some(serde_json::json!({"id":id.to_string(),"before":before.map(|id| id.to_string())})),
                                cx,
                            )
                        });
                    },
                )
                .revision(self.root_revision)
                .into_any_element()
            }
            Node::Picker { id, .. } => div()
                .w_full()
                .min_w_0()
                .children(self.fields.pickers.get(id).cloned())
                .into_any_element(),
            Node::Stack {
                direction,
                gap,
                transition,
                children,
                ..
            } => {
                let base = match direction {
                    Direction::Column => v_flex(),
                    Direction::Row if children.iter().all(inline) => {
                        h_flex().flex_wrap().items_center()
                    }
                    Direction::Row => h_flex().flex_wrap().items_start(),
                };
                let base = match gap {
                    Gap::None => base,
                    Gap::Small => base.gap_1p5(),
                    Gap::Medium => base.gap_3(),
                    Gap::Large => base.gap_5(),
                };
                let body = base.min_w_0().children(self.children(children, path, cx));
                match transition {
                    Some(key) => crate::ui::motion::PageTransition::new(
                        ElementId::Name(format!("view-{}-{path}-page", cx.entity_id()).into()),
                        key.clone(),
                        body.into_any_element(),
                    )
                    .resize(path == "root" && self.popup_page())
                    .into_any_element(),
                    None => body.into_any_element(),
                }
            }
            Node::Card { title, children } => kit::surface(
                v_flex()
                    .min_w_0()
                    .gap_2()
                    .px_4()
                    .py_3()
                    .surface_frame(cx)
                    .when_some(title.clone(), |card, title| {
                        card.child(div().text_sm().font_semibold().child(title))
                    })
                    .children(self.children(children, path, cx)),
                cx,
            ),
            Node::Text {
                text,
                single_line,
                tone,
                size,
                mono,
            } => {
                let text = div()
                    .min_w_0()
                    .text_color(tone_color(*tone, cx))
                    .map(|node| {
                        let text = native_text(text);
                        if *single_line {
                            node.child(faded(text))
                        } else {
                            node.child(text)
                        }
                    });
                let text = match size {
                    TextSize::Small => text.text_xs(),
                    TextSize::Normal => text.text_sm(),
                    TextSize::Large => text.text_lg().font_semibold(),
                };
                text.when(*mono, |text| {
                    text.font_family(cx.theme().mono_font_family.clone())
                })
                .into_any_element()
            }
            Node::Metric {
                label,
                value,
                detail,
                tone,
            } => {
                let muted = cx.theme().muted_foreground;
                v_flex()
                    .min_w(prefs::scaled(110.))
                    .gap_0p5()
                    .child(div().text_xs().text_color(muted).child(label.clone()))
                    .child(
                        div()
                            .text_lg()
                            .font_semibold()
                            .text_color(tone_color(*tone, cx))
                            .child(value.clone()),
                    )
                    .when_some(detail.clone(), |metric, detail| {
                        metric.child(div().text_xs().text_color(muted).child(detail))
                    })
                    .into_any_element()
            }
            Node::Progress { value, max, label } => {
                let theme = cx.theme();
                let fraction = (value / max).clamp(0., 1.) as f32;
                let fill = readable_on(
                    theme.progress_bar,
                    &[theme.background.blend(theme.muted)],
                    theme.foreground,
                    3.,
                );
                v_flex()
                    .gap_1()
                    .when_some(label.clone(), |progress, label| {
                        progress.child(
                            h_flex()
                                .justify_between()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(label)
                                .child(format!("{:.0}%", fraction * 100.)),
                        )
                    })
                    .child(
                        div()
                            .h_1p5()
                            .w_full()
                            .rounded_full()
                            .bg(theme.muted)
                            .child(div().h_full().rounded_full().bg(fill).w(relative(fraction))),
                    )
                    .into_any_element()
            }
            Node::Table {
                columns,
                rows,
                filterable,
            } => {
                if *filterable {
                    let id: SharedString = format!("table-filter-{path}").into();
                    table::Filterable {
                        query: self.fields.table_queries.get(&id).cloned(),
                        id,
                        columns: columns.clone(),
                        rows: rows.clone(),
                        owner: cx.weak_entity(),
                    }
                    .into_any_element()
                } else {
                    table::render(columns, rows.iter().map(Vec::as_slice), cx).into_any_element()
                }
            }
            Node::BarChart { bars, unit } => {
                let peak = bars.iter().map(|bar| bar.value).fold(0., f64::max);
                let theme = cx.theme();
                let unit = unit.as_deref().unwrap_or_default();
                v_flex()
                    .gap_1()
                    .children(bars.iter().map(|bar| {
                        let fraction = if peak > 0. {
                            (bar.value / peak) as f32
                        } else {
                            0.
                        };
                        let color = match bar.tone {
                            Tone::Default => theme.primary,
                            tone => tone_color(tone, cx),
                        };
                        h_flex()
                            .gap_2()
                            .text_xs()
                            .child(
                                div()
                                    .w(prefs::scaled(120.))
                                    .flex_none()
                                    .text_color(theme.muted_foreground)
                                    .child(faded(bar.label.as_str())),
                            )
                            .child(
                                div().flex_1().h_2().child(
                                    div()
                                        .h_full()
                                        .rounded(theme.radius / 2.)
                                        .bg(color)
                                        .w(relative(fraction)),
                                ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .min_w(prefs::scaled(56.))
                                    .text_right()
                                    .child(format!("{}{unit}", number(bar.value))),
                            )
                    }))
                    .into_any_element()
            }
            Node::Tabs { tabs, action } => self
                .tabs(tabs, action.as_deref(), path, false, cx)
                .into_any_element(),
            Node::Button { .. } => super::button::button(node, path, Fit::Normal, cx),
            Node::Badge { label, tone } => {
                let colors =
                    crate::ui::theme::tone_surface(super::tone::icon_tone(*tone), 0.08, cx.theme());
                div()
                    .px_1p5()
                    .rounded(cx.theme().radius / 2.)
                    .border_1()
                    .border_color(cx.theme().transparent)
                    .bg(colors.fill)
                    .text_xs()
                    .text_color(colors.ink)
                    .child(label.clone())
                    .into_any_element()
            }
            Node::BadgePreview { face } => self.badge_preview(face, path, cx),
            Node::Spacer {} => div().flex_1().into_any_element(),
            Node::Divider {} => div()
                .h(px(1.))
                .w_full()
                .bg(cx.theme().border)
                .into_any_element(),
        };
        // Native actionable descendants opt out of whole-row hold while
        // preserving their layout and all normal focus/click behavior.
        if matches!(
            node,
            Node::Input { .. }
                | Node::Checkbox { .. }
                | Node::Menu { .. }
                | Node::Button { .. }
                | Node::Select { .. }
                | Node::Picker { .. }
                | Node::RichText { .. }
                | Node::Content { .. }
                | Node::Code { .. }
                | Node::Terminal { .. }
                | Node::Tree { .. }
                | Node::List { .. }
                | Node::Lanes { .. }
                | Node::Graph { .. }
                | Node::Steps { .. }
                | Node::Table {
                    filterable: true,
                    ..
                }
                | Node::Tabs { .. }
                | Node::Disclosure { .. }
                | Node::Sortable { .. }
                | Node::Diff { .. }
        ) {
            crate::ui::reorder::interactive(element).into_any_element()
        } else {
            element
        }
    }

    pub(super) fn children(
        &self,
        nodes: &[Node],
        path: &str,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        nodes
            .iter()
            .enumerate()
            .map(|(index, node)| self.node(node, &child_path(path, index, node), cx))
            .collect()
    }
}

// These terminal leaves never use the structural path when rendered.
fn child_path<'a>(parent: &'a str, index: usize, node: &Node) -> std::borrow::Cow<'a, str> {
    if matches!(
        node,
        Node::Text { .. }
            | Node::Metric { .. }
            | Node::Progress { .. }
            | Node::Badge { .. }
            | Node::Spacer {}
            | Node::Divider {}
    ) {
        std::borrow::Cow::Borrowed(parent)
    } else {
        std::borrow::Cow::Owned(format!("{parent}.{index}"))
    }
}


#[cfg(test)]
mod child_path_tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn display_leaves_borrow_while_actions_keep_their_child_index() {
        let parent = "root.panel.日本語";
        for (index, json) in [
            r#"{"type":"text","text":"value"}"#,
            r#"{"type":"metric","label":"Done","value":"23"}"#,
            r#"{"type":"progress","value":34}"#,
            r#"{"type":"badge","label":"OK"}"#,
            r#"{"type":"spacer"}"#,
            r#"{"type":"divider"}"#,
            r#"{"type":"button","label":"Run","action":"run"}"#,
            r#"{"type":"loading","text":"Wait"}"#,
        ]
        .into_iter()
        .enumerate()
        {
            let node: Node = serde_json::from_str(json).unwrap();
            let path = child_path(parent, index, &node);
            if index < 6 {
                assert!(matches!(path, std::borrow::Cow::Borrowed(p) if p == parent));
            } else {
                assert_eq!(path, format!("{parent}.{index}"));
            }
        }
    }
}

/// Short controls that line up on one baseline in a row.
fn inline(node: &Node) -> bool {
    matches!(
        node,
        Node::Button { .. }
            | Node::Text { .. }
            | Node::Badge { .. }
            | Node::Select { .. }
            | Node::Menu { .. }
            | Node::Checkbox { .. }
            | Node::Icon { .. }
            | Node::Spacer {}
    )
}

/// Compact bar labels; a positive value must not round all the way to a zero label.
fn number(value: f64) -> String {
    if value > 0. && value < 0.005 {
        format!("{value:.2e}")
    } else if value.fract() == 0. && value.abs() < 1e15 {
        format!("{value:.0}")
    } else {
        format!("{value:.2}")
    }
}

fn native_text(text: &TextSource) -> SharedString {
    match text {
        TextSource::Owned(text) => SharedString::from(text.as_str()),
        TextSource::Shared(text) => SharedString::from(Arc::clone(text)),
    }
}

/// The face of a compact icon: short text and its color taken from a badge,
/// text, metric or progress at the top of the tree.
pub(super) fn compact(node: &Node, cx: &App) -> Option<(SharedString, Hsla)> {
    match node {
        Node::Badge { label, tone } => Some((label.as_str().into(), tone_color(*tone, cx))),
        Node::Text { text, tone, .. } => Some((native_text(text), tone_color(*tone, cx))),
        Node::Metric { value, tone, .. } => Some((value.as_str().into(), tone_color(*tone, cx))),
        Node::Progress { value, max, .. } => Some((
            format!("{:.0}%", (value / max).clamp(0., 1.) * 100.).into(),
            cx.theme().foreground,
        )),
        Node::Stack { children, .. } => children.first().and_then(|child| compact(child, cx)),
        _ => None,
    }
}

#[cfg(test)]
mod bar_number_tests {
    use super::number;

    #[::core::prelude::v1::test]
    fn small_positive_bars_remain_visible_in_their_labels() {
        assert_eq!(number(0.001), "1.00e-3");
        assert_eq!(number(0.004), "4.00e-3");
        assert_eq!(number(0.), "0");
        assert_eq!(number(0.005), "0.01");
        assert_eq!(number(12.5), "12.50");
    }
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn borrowed_native_text_shares_the_wire_owner_without_changing_bytes() {
    let text: Arc<str> = Arc::from("native text ".repeat(4096));
    let source = TextSource::Shared(Arc::clone(&text));
    let first = native_text(&source);
    let next = native_text(&source);
    assert_eq!(first.as_str(), text.as_ref());
    assert_eq!(first.as_ptr(), text.as_ptr());
    assert_eq!(first.as_ptr(), next.as_ptr());
    let owned = TextSource::Owned("line\r\n🦀".repeat(4096));
    assert_eq!(native_text(&owned).as_str(), owned.as_str());
}
