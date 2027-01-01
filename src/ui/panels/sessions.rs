//! The session list panel: pinned chats, then every project's chats in a
//! folder of its own, with a filter by title.

mod project_order;

use proteus_tabs::ChatKey;
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::session_list::{ItemId, LayoutSlot, OrderGroup, branch_key};
use super::session_row::Look;
use crate::primitives::geometry::RowReveal;
use crate::sessions::{Project, Row, View};
use crate::ui::chrome::folder_name;
use crate::ui::context::RightClickMenu as _;
use crate::ui::fade::activity_label;
use crate::ui::kit;
use crate::ui::kit::ButtonLabel as _;
use crate::ui::kit::hover_card;
use crate::ui::tip::Tip as _;
use crate::ui::workspace::Workspace;
use crate::ui::{motion, prefs};

/// Chats a project folder shows before "show more".
const PROJECT_ROWS: usize = 5;

/// How long after the list arrives its rows still enter one by one.
const ENTRANCE: Duration = Duration::from_millis(600);
/// Motion key of the archived chats.
const ARCHIVE: &str = "sessions-archive";

/// A root containing the active chat stays visible even beyond the first
/// five. Only roots hidden when folded are new when the folder expands.
fn visit_project_rows(rows: &[Row], all: bool, mut show: impl FnMut(&Row, bool)) -> usize {
    let mut hidden = 0;
    for (index, row) in rows.iter().enumerate() {
        let extra = index >= PROJECT_ROWS && !row.on_active_path;
        if all || !extra {
            show(row, extra);
        } else {
            hidden += 1;
        }
    }
    hidden
}

enum Item {
    Heading(&'static str),
    Project {
        path: Rc<Path>,
        index: usize,
        open: bool,
        count: ProjectCount,
    },
    More {
        path: Rc<Path>,
        index: usize,
        hidden: usize,
        all: bool,
    },
    Archive {
        count: usize,
        animate: bool,
    },
    Session {
        key: Rc<ChatKey>,
        index: usize,
        ordinal: usize,
        appearing: bool,
        look: Look,
        has_children: bool,
        order_group: Option<Rc<OrderGroup>>,
    },
    Empty,
}

#[derive(Clone, Copy)]
struct ProjectCount {
    working: bool,
    roots: usize,
    searching: bool,
    has_more: bool,
}

impl ProjectCount {
    fn caption(self) -> String {
        let count = crate::ui::format::plural(self.roots, "чат", "чата", "чатов");
        if self.searching {
            format!("В результатах {count}")
        } else if self.has_more {
            format!("Загружено {count}")
        } else {
            count
        }
    }
}

impl Item {
    fn slot(&self) -> LayoutSlot {
        let id = match self {
            Self::Heading(label) => ItemId::Heading(label),
            Self::Project { path, .. } => ItemId::Project(path.clone()),
            Self::More { path, .. } => ItemId::More(path.clone()),
            Self::Archive { .. } => ItemId::Archive,
            Self::Session { key, look, .. } => ItemId::Session(key.clone(), look.place),
            Self::Empty => ItemId::Empty,
        };
        LayoutSlot { id, focus: None }
    }
}

struct SessionLayout<'a> {
    current: Option<&'a ChatKey>,
    branches: &'a std::collections::HashSet<ChatKey>,
    searching: bool,
    at: Instant,
    limit: usize,
    end: usize,
    reveals: Vec<RowReveal>,
    items: Vec<Item>,
    session_slots: Vec<usize>,
    first_match: Option<usize>,
}

impl SessionLayout<'_> {
    // Bound the travel of the edge, not eligibility for motion. GPUI walks
    // even zero-height slots until it fills the viewport. Never feed it an
    // unbounded clipped tail; at rest the remaining virtual slots join below
    // the overdraw. Descendants share their enclosing disclosure's budget.
    fn reveal(&mut self, progress: Option<f32>, build: impl FnOnce(&mut Self)) {
        let Some(progress) = progress else {
            build(self);
            return;
        };
        let start = self.items.len();
        let outer = self.end;
        self.end = outer.min(start + self.limit);
        build(self);
        self.end = outer;
        self.reveals.push(RowReveal {
            rows: start..self.items.len(),
            edge: progress * (self.items.len() - start) as f32,
        });
    }

    fn order_group(
        &self,
        len: usize,
        group: impl FnOnce() -> OrderGroup,
    ) -> Option<Rc<OrderGroup>> {
        (!self.searching && len > 1).then(|| Rc::new(group()))
    }

    fn add(
        &mut self,
        row: &Row,
        depth: usize,
        appearing: bool,
        order_group: Option<&Rc<OrderGroup>>,
        cx: &App,
    ) {
        if self.items.len() >= self.end {
            return;
        }
        let dir = &row.summary.key;
        let selected = self.current == Some(dir);
        // Search and ancestors of the selection are forced open. The selected
        // session itself is an ordinary disclosure, even past the fifth root.
        let branch_toggleable = !self.searching && (!row.on_active_path || selected);
        let open = !branch_toggleable || self.branches.contains(dir);
        let key = Rc::new(dir.clone());
        let ordinal = self.session_slots.len();
        self.session_slots.push(self.items.len());
        self.items.push(Item::Session {
            key: key.clone(),
            index: row.index,
            ordinal,
            appearing,
            look: Look {
                place: row.place,
                selected,
                cursor: false,
                depth,
                branch_open: open,
                branch_toggleable,
            },
            has_children: !row.children.is_empty(),
            order_group: order_group.cloned(),
        });
        if self.first_match.is_none() && row.direct_match {
            self.first_match = Some(ordinal);
        }
        if row.children.is_empty() || self.items.len() >= self.end {
            return;
        }
        let moving = branch_toggleable
            .then(|| motion::progress_at(&branch_key(dir), open, self.at, cx))
            .flatten();
        if open || moving.is_some() {
            let child_group = if row.mark.archived {
                None
            } else {
                self.order_group(row.children.len(), || OrderGroup::Children(key))
            };
            self.reveal(moving, |layout| {
                layout.add_all(
                    &row.children,
                    depth + 1,
                    appearing,
                    child_group.as_ref(),
                    cx,
                )
            });
        }
    }

    fn add_all(
        &mut self,
        rows: &[Row],
        depth: usize,
        appearing: bool,
        order_group: Option<&Rc<OrderGroup>>,
        cx: &App,
    ) {
        for row in rows {
            if self.items.len() >= self.end {
                break;
            }
            self.add(row, depth, appearing, order_group, cx);
        }
    }

    // The first five roots and the active tree are present on both sides
    // of More. Only the extras spend its budget. The active root can split
    // them into two runs, but the edge must cross them in order, not twice.
    fn project_rows(
        &mut self,
        project: &Project,
        all: bool,
        more: Option<f32>,
        group: Option<&Rc<OrderGroup>>,
        cx: &App,
    ) -> usize {
        let mut runs: Vec<Range<usize>> = Vec::new();
        let mut remaining = self.limit;
        let mut hidden = project.root_count - project.rows.len();
        let omitted = visit_project_rows(&project.rows, all || more.is_some(), |row, extra| {
            if !extra || more.is_none() {
                self.add(row, 1, false, group, cx);
                return;
            }
            hidden += usize::from(!all);
            let start = self.items.len();
            let outer = self.end;
            self.end = outer.min(start + remaining);
            self.add(row, 1, false, group, cx);
            self.end = outer;
            let end = self.items.len();
            remaining -= end - start;
            if let Some(run) = runs.last_mut().filter(|run| run.end == start) {
                run.end = end;
            } else if end > start {
                runs.push(start..end);
            }
        });
        if let Some(progress) = more {
            let mut edge = progress * (self.limit - remaining) as f32;
            for rows in runs {
                let len = rows.len();
                self.reveals.push(RowReveal { rows, edge });
                edge -= len as f32;
            }
        }
        hidden + omitted
    }

    fn opening(&self, key: &str, cx: &App) -> bool {
        !self.searching && motion::moving_at(key, true, self.at, cx)
    }
}

impl Workspace {
    pub(super) fn render_sessions(&mut self, window: &Window, cx: &mut Context<Self>) -> Div {
        self.render_sessions_at(window, cx, Instant::now())
    }

    fn render_sessions_at(&mut self, window: &Window, cx: &mut Context<Self>, at: Instant) -> Div {
        let current = self.active_chat_key();
        let mut layout = SessionLayout {
            current: current.as_ref(),
            branches: &self.session_list.branches,
            searching: !self.session_list.search.is_empty(),
            at,
            limit: self.session_list.animation_row_limit(window),
            end: usize::MAX,
            reveals: Vec::new(),
            items: Vec::new(),
            session_slots: Vec::new(),
            first_match: None,
        };
        let preferences = prefs::current(cx);
        let mut listing = preferences.sessions.arrange_with_limits(
            &self.sessions,
            &View {
                archived: self.show_archived,
                search: &self.session_list.search,
                active: current.as_ref(),
            },
            |path| {
                let open = self.session_list.project_open(path, preferences);
                if layout.searching {
                    return open.then_some(usize::MAX);
                }
                // The same bounded prefix on opening, closing and reversal.
                // Never request the full tail of a closing, expanded folder.
                let folding = motion::moving_at(&fold_key(path), open, at, cx);
                if !open && !folding {
                    return None;
                }
                let all = self.session_list.expanded.contains(path);
                let more = motion::moving_at(&more_key(path), all, at, cx);
                Some(if !all && !more {
                    PROJECT_ROWS
                } else if folding {
                    layout.limit
                } else if more {
                    // An active root inside this prefix is not an extra.
                    PROJECT_ROWS + layout.limit + usize::from(current.is_some())
                } else {
                    usize::MAX
                })
            },
        );
        project_order::sort(&mut listing.projects, preferences);
        if !listing.pinned.is_empty() {
            layout.items.push(Item::Heading("Закреплённые"));
            let group = layout.order_group(listing.pinned.len(), || OrderGroup::Pinned);
            layout.add_all(&listing.pinned, 0, false, group.as_ref(), cx);
        }
        if !listing.projects.is_empty() {
            layout.items.push(Item::Heading("Проекты"));
        }
        // Folded folders do not build their rows. Sample live state just once,
        // including local Codex sessions not yet reported by the catalog.
        let mut working = std::collections::HashSet::new();
        if listing
            .projects
            .iter()
            .any(|p| !self.session_list.project_open(p.path, preferences))
        {
            for summary in self.sessions.iter().filter(|s| {
                s.activity.as_ref().is_some_and(|a| {
                    a.status == proteus_contracts::app_protocol::AppSessionActivityStatus::Running
                }) || self.child_running(s, cx)
            }) {
                if !preferences
                    .sessions
                    .get_ref(&summary.key)
                    .is_some_and(|m| m.archived)
                {
                    working.insert(summary.workspace_path.as_path());
                }
            }
            for open in self.chats.values() {
                let session = &open.view.read(cx).session;
                if session.running()
                    && !preferences
                        .sessions
                        .get_ref(&session.key)
                        .is_some_and(|m| m.archived)
                    && let Some(path) = self.known_project(Some(&session.key))
                {
                    working.insert(path);
                }
            }
        }
        for (index, project) in listing.projects.iter().enumerate() {
            let path: Rc<Path> = project.path.into();
            let open = self.session_list.project_open(project.path, preferences);
            let all = layout.searching || self.session_list.expanded.contains(project.path);
            let has_more = self
                .codex_catalogs
                .get(project.path)
                .is_some_and(|cursor| cursor.has_more());
            layout.items.push(Item::Project {
                path: path.clone(),
                index,
                open,
                count: ProjectCount {
                    working: !open && working.contains(project.path),
                    roots: project.root_count,
                    searching: layout.searching,
                    has_more,
                },
            });
            let moving = (!layout.searching)
                .then(|| motion::progress_at(&fold_key(project.path), open, at, cx))
                .flatten();
            if !open && moving.is_none() {
                continue;
            }
            let show_more = !layout.searching && (project.root_count > PROJECT_ROWS || has_more);
            let more = show_more
                .then(|| motion::progress_at(&more_key(project.path), all, at, cx))
                .flatten();
            let group =
                layout.order_group(project.root_count, || OrderGroup::Project(path.clone()));
            layout.reveal(moving, |layout| {
                let hidden = layout.project_rows(project, all, more, group.as_ref(), cx);
                if show_more && layout.items.len() < layout.end {
                    layout.items.push(Item::More {
                        path,
                        index,
                        hidden,
                        all,
                    });
                }
            });
        }
        if layout.searching {
            if !listing.archived.is_empty() {
                layout.items.push(Item::Heading("Архив"));
                layout.add_all(&listing.archived, 0, false, None, cx);
            }
        } else if listing.archived_count > 0 {
            let animate = listing.archived_count <= layout.limit;
            layout.items.push(Item::Archive {
                count: listing.archived_count,
                animate,
            });
            if self.show_archived {
                let appearing = animate && layout.opening(ARCHIVE, cx);
                layout.add_all(&listing.archived, 0, appearing, None, cx);
            }
        }
        let catalog_notice = self.render_codex_catalog_notice(cx);
        let core_notice = self.session_catalog.failure().map(|detail| {
            h_flex()
                .flex_none()
                .w_full()
                .min_w_0()
                .px_4()
                .py_1()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Список чатов не обновлён")
                        .tip_text(detail.clone()),
                )
                .child(
                    kit::button("core-catalog-retry")
                        .debug_selector(|| "core-catalog-retry".into())
                        .quiet(cx)
                        .xsmall()
                        .faded_label("Повторить")
                        .on_click(cx.listener(|this, _, _, cx| this.refresh_sessions(cx))),
                )
        });
        if layout.searching
            && layout.items.is_empty()
            && catalog_notice.is_none()
            && core_notice.is_none()
        {
            layout.items.push(Item::Empty);
        }
        let mut items = layout.items;
        let reveals = layout.reveals;
        let session_slots = layout.session_slots;
        let mut slots: Vec<_> = items.iter().map(Item::slot).collect();
        if let Some(renaming) = &self.renaming
            && let Some(&slot) = session_slots
                .iter()
                .find(|&&slot| slots[slot].session() == Some((&renaming.key, renaming.place)))
        {
            slots[slot].focus = Some(renaming.input.read(cx).focus_handle(cx));
        }
        let first_match = layout.first_match;
        let scroll = self.session_list.scroll.clone();
        self.session_list
            .set_layout(slots, session_slots, first_match, window);
        self.session_list
            .remeasure_branches(reveals.iter().map(|reveal| reveal.rows.clone()));
        // Highlight the same visible target as the keyboard actions, not a
        // row remembered from before the list was filtered or folded.
        if self.session_list.focus.is_focused(window)
            && let Some((_, slot)) = self.session_list.visible_cursor(current.as_ref())
            && let Item::Session { look, .. } = &mut items[slot]
        {
            look.cursor = true;
        }
        let entering = self
            .sessions_arrived
            .is_some_and(|at| at.elapsed() < ENTRANCE);
        let list = list(
            scroll.clone(),
            cx.processor(move |this, index: usize, _, cx| {
                // Keep the list's wheel hitbox full width. GPUI Fast snaps
                // virtual row origins, so apply the side insets to the row.
                // Intersect a nested branch with its folder, never multiply
                // two heights. Fully clipped rows need no widgets or hitboxes.
                let part = reveals
                    .iter()
                    .filter(|r| r.rows.contains(&index))
                    .map(|r| r.visible_part(index))
                    .fold(1.0_f32, f32::min);
                if part <= 0. {
                    return div().h_0().into_any_element();
                }
                let row = div()
                    .pb(kit::compact_row_gap())
                    .pl_2()
                    // Always leave the track clear: expanding a group must not
                    // reflow existing titles, timestamps or row actions.
                    .pr_4()
                    .w_full()
                    .children(items.get(index).map(|item| {
                        this.render_panel_item(item, entering && reveals.is_empty(), cx)
                    }))
                    .into_any_element();
                if part < 1. {
                    motion::clip_row(("session-reveal", index), part, row)
                } else {
                    row
                }
            }),
        )
        .size_full()
        .pb_2();
        let list = self
            .session_list_actions(v_flex().flex_1().min_h_0().relative(), cx)
            .child(list)
            .vertical_scrollbar(&scroll);
        let list = crate::ui::wheel::middle::area(
            "session-list",
            list,
            crate::ui::wheel::middle::Target::List(scroll),
        )
        .fade_on(cx.theme().sidebar);
        v_flex()
            .size_full()
            .children(core_notice)
            .children(catalog_notice)
            .child(list)
    }

    fn render_panel_item(&self, item: &Item, entering: bool, cx: &Context<Self>) -> AnyElement {
        match item {
            Item::Heading(label) => heading(label, cx).into_any_element(),
            Item::Project {
                path,
                index,
                open,
                count,
            } => self
                .render_project(*index, path, !open, *count, cx)
                .into_any_element(),
            Item::More {
                path,
                index,
                hidden,
                all,
            } => self
                .render_more(*index, path, *hidden, *all, cx)
                .into_any_element(),
            Item::Archive { count, animate } => self
                .render_archive_toggle(*count, *animate, cx)
                .into_any_element(),
            Item::Session {
                key,
                index,
                ordinal,
                appearing,
                look,
                has_children,
                order_group,
            } => {
                let Some(summary) = self
                    .sessions
                    .get(*index)
                    .filter(|summary| &summary.key == key.as_ref())
                    .or_else(|| {
                        self.sessions
                            .iter()
                            .find(|summary| &summary.key == key.as_ref())
                    })
                else {
                    return div().into_any_element();
                };
                let mark = prefs::current(cx).sessions.get(key);
                let row = div().child(self.render_session_item(
                    *ordinal,
                    summary,
                    mark,
                    *has_children,
                    *look,
                    order_group.clone(),
                    cx,
                ));
                let id = ElementId::Name(format!("session-enter-{:?}-{key}", look.place).into());
                if entering {
                    motion::stagger_in(row, id, *ordinal, true, cx).into_any_element()
                } else {
                    motion::fade_in_if(row, id, *appearing).into_any_element()
                }
            }
            Item::Empty => div()
                .debug_selector(|| "sessions-no-matches".into())
                .px_2()
                .py_2()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("Ничего не найдено")
                .into_any_element(),
        }
    }

    /// A project folder's header: folds its chats and starts a new one there.
    fn render_project(
        &self,
        gi: usize,
        path: &Rc<Path>,
        collapsed: bool,
        count: ProjectCount,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let path = Rc::clone(path);
        let project = path.clone();
        let workspace = cx.weak_entity();
        let pinned = prefs::current(cx).pinned_projects.contains(path.as_ref());
        let card_path = path.clone();
        let hover_background = theme.sidebar.blend(theme.list_hover);
        let row = h_flex()
            .id(("session-project", gi))
            .debug_selector(move || format!("session-project-{gi}"))
            .w_full()
            .group("project-row")
            .relative()
            .px_2()
            .py_1()
            .gap_2()
            .rounded(theme.radius)
            .text_sm()
            .text_color(if collapsed {
                theme.muted_foreground
            } else {
                theme.sidebar_foreground
            })
            .cursor_pointer()
            .hover(|row| row.bg(theme.list_hover))
            .child(
                Icon::new(if collapsed {
                    Lucide::Folder
                } else {
                    Lucide::FolderOpen
                })
                .when(collapsed, |icon| icon.tone(IconTone::Muted))
                .small()
                .flex_none(),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(activity_label(folder_name(&path).into(), count.working)),
            )
            .when(pinned, |row| {
                row.child(
                    Icon::new(Lucide::Pin)
                        .xsmall()
                        .tone(IconTone::Muted)
                        .flex_none(),
                )
            })
            .child(
                h_flex()
                    .absolute()
                    .right_1()
                    .invisible()
                    .group_hover("project-row", |actions| actions.visible())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(div().w_3().h_5().bg(linear_gradient(
                        90.,
                        linear_color_stop(hover_background.opacity(0.), 0.),
                        linear_color_stop(hover_background, 1.),
                    )))
                    .child(
                        h_flex()
                            .gap_0p5()
                            .bg(hover_background)
                            .child(project_pin_button(
                                ("session-project-pin", gi),
                                &path,
                                pinned,
                                cx,
                            ))
                            .child(
                                kit::button(("session-project-new", gi))
                                    .icon(Lucide::SquarePen)
                                    .quiet(cx)
                                    .xsmall()
                                    .tip_text("Новый чат в этом проекте")
                                    .on_click(cx.listener({
                                        let path = path.clone();
                                        move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.new_chat_in(path.to_path_buf(), window, cx);
                                        }
                                    })),
                            ),
                    ),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                let open = this.session_list.toggle_project(&path, cx);
                if this.session_list.search.is_empty() {
                    motion::toggled(fold_key(&path), open, cx);
                }
                cx.notify();
            }));
        let row = if count.searching || self.renaming.is_some() {
            row
        } else {
            project_order::header(row, &project, pinned, cx)
        };
        let row = row
            .right_click_menu(move |menu, _, cx| {
                super::session_menu::project(menu, &project, &workspace, cx)
            })
            .trigger_style(StyleRefinement::default().w_full());
        hover_card::row(
            ElementId::Path(Arc::from(card_path.as_ref())),
            row,
            move |window, cx| project_card(&card_path, count, window, cx),
        )
        .mt_1()
    }

    fn render_more(
        &self,
        gi: usize,
        path: &Rc<Path>,
        hidden: usize,
        expanded: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let path = Rc::clone(path);
        div()
            .id(("session-more", gi))
            .pl_7()
            .pr_2()
            .py_1()
            .rounded(theme.radius)
            .text_xs()
            .text_color(theme.muted_foreground)
            .cursor_pointer()
            .hover(|row| row.text_color(theme.foreground))
            .child(if expanded {
                "Свернуть".to_string()
            } else if hidden > 0 {
                format!("Показать больше · {hidden}")
            } else {
                "Показать больше".to_string()
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                let expanded = &mut this.session_list.expanded;
                let all = !expanded.remove(path.as_ref());
                if all {
                    expanded.insert(path.to_path_buf());
                }
                this.session_list.more_toggled(&path, all);
                if all {
                    this.more_codex_sessions(path.to_path_buf(), cx);
                }
                motion::toggled(more_key(&path), all, cx);
                cx.notify();
            }))
    }

    fn render_archive_toggle(
        &self,
        count: usize,
        animate: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        h_flex()
            .id("sessions-archive")
            .mt_2()
            .px_2()
            .py_1()
            .gap_1()
            .rounded(theme.radius)
            .text_xs()
            .text_color(theme.muted_foreground)
            .cursor_pointer()
            .hover(|row| row.bg(theme.list_hover))
            .child(motion::chevron(
                "sessions-archive-chevron",
                self.show_archived,
                theme.muted_foreground,
                cx,
            ))
            .child(format!("Архив · {count}"))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.show_archived = !this.show_archived;
                if animate {
                    motion::toggled(ARCHIVE, this.show_archived, cx);
                }
                cx.notify();
            }))
    }
}

fn project_pin_button(
    id: impl Into<ElementId>,
    path: &Rc<Path>,
    pinned: bool,
    cx: &App,
) -> impl IntoElement {
    let path = Rc::clone(path);
    kit::button(id)
        .icon(if pinned { Lucide::PinOff } else { Lucide::Pin })
        .accessibility_label(super::session_menu::project_pin_label(pinned))
        .quiet(cx)
        .xsmall()
        .tip_text(super::session_menu::project_pin_label(pinned))
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            super::session_menu::set_project_pinned(&path, !pinned, cx);
        })
}

fn project_card(path: &Rc<Path>, count: ProjectCount, window: &Window, cx: &App) -> Stateful<Div> {
    let pinned = prefs::current(cx).pinned_projects.contains(path.as_ref());
    let pin = project_pin_button("pin-session-project", path, pinned, cx);
    hover_card::surface(
        folder_name(path),
        Some(pin.into_any_element()),
        [count.caption(), path.display().to_string()],
        window,
        cx,
    )
}

/// Motion keys of a project folder's chats and of its chats past the first.
fn fold_key(path: &Path) -> SharedString {
    format!("sessions-fold-{}", path.display()).into()
}

fn more_key(path: &Path) -> SharedString {
    format!("sessions-more-{}", path.display()).into()
}

fn heading(label: &'static str, cx: &App) -> impl IntoElement {
    div()
        .px_2()
        .pt_2()
        .pb_0p5()
        .text_xs()
        .font_semibold()
        .text_color(cx.theme().muted_foreground)
        .child(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project_chats(
        path: &str,
        recent: u64,
        count: usize,
    ) -> Vec<crate::conversations::ConversationSummary> {
        (0..count)
            .map(|i| crate::conversations::ConversationSummary {
                key: project_chat(path, i),
                proteus_session_id: None,
                parent: None,
                workspace_path: path.into(),
                message_count: 1,
                updated_at_ms: Some(recent),
                preview: Some(format!("Synthetic row {i}").into()),
                activity: None,
            })
            .collect()
    }

    fn project_chat(path: &str, index: usize) -> ChatKey {
        ChatKey::Proteus(format!("{path}/chat-{index}").into())
    }

    fn with_session_panel(test: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>)) {
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        app.add_empty_window().update(|window, cx| {
            let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
            workspace.update(cx, |workspace, cx| test(workspace, window, cx));
        });
    }

    fn chat_slot(workspace: &Workspace, key: &ChatKey) -> usize {
        let (shown, slot) = workspace.session_list.visible_cursor(Some(key)).unwrap();
        assert_eq!(shown, key);
        slot
    }

    #[::core::prelude::v1::test]
    fn folder_pin_moves_a_whole_project_and_keeps_its_fold_state() {
        with_session_panel(|workspace, window, cx| {
            let mut rows = project_chats("/first/shared", 2, 2);
            rows.extend(project_chats("/last/shared", 1, 1));
            workspace.sessions = rows.into();
            let folder = Path::new("/last/shared");
            let first = project_chat("/first/shared", 0);
            let last = project_chat("/last/shared", 0);
            let _ = workspace.render_sessions(window, cx);
            assert!(chat_slot(workspace, &first) < chat_slot(workspace, &last));
            super::super::session_menu::set_project_pinned(folder, true, cx);
            let _ = workspace.render_sessions(window, cx);
            assert!(chat_slot(workspace, &last) < chat_slot(workspace, &first));
            assert!(!workspace.session_list.toggle_project(folder, cx));
            super::super::session_menu::set_project_pinned(folder, false, cx);
            let _ = workspace.render_sessions(window, cx);
            assert!(workspace.session_list.visible_cursor(Some(&last)).is_none());
            assert!(workspace.session_list.toggle_project(folder, cx));
            let _ = workspace.render_sessions(window, cx);
            assert!(chat_slot(workspace, &first) < chat_slot(workspace, &last));
        });
    }

    #[::core::prelude::v1::test]
    fn folder_drag_moves_the_whole_branch_and_respects_pins_and_search() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        let cx = app.add_empty_window();
        let a = "/first/shared";
        let b = "/last/shared";
        let panel = cx.update(|window, cx| {
            window.activate_window();
            let workspace = cx.new(|cx| {
                let mut ws = Workspace::test_empty(window, cx);
                let mut rows = project_chats(a, 3, 2);
                rows[1].parent = Some(project_chat(a, 0));
                ws.session_list.branches.insert(project_chat(a, 0));
                rows.extend(project_chats(b, 1, 1));
                ws.sessions = rows.into();
                ws
            });
            let panel = BranchPanel {
                workspace,
                at: Rc::new(std::cell::Cell::new(Instant::now())),
            };
            let view = cx.new(|_| panel.clone());
            window.replace_root(cx, |window, cx| Root::new(view, window, cx));
            panel
        });
        let drag = |cx: &mut ::gpui::VisualTestContext, enabled| {
            panel.draw(cx, Instant::now());
            let first = cx.debug_bounds("session-project-0").unwrap();
            let second = cx.debug_bounds("session-project-1").unwrap();
            assert!(first.size.height > px(8.) && second.top() > first.bottom());
            let from = first.center();
            let to = point(second.center().x, second.bottom() - px(3.));
            cx.simulate_mouse_move(from, None, Modifiers::none());
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
            panel.draw(cx, Instant::now());
            assert_eq!(cx.update(|_, cx| cx.has_active_drag()), enabled);
            cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
            panel.draw(cx, Instant::now() + motion::SLOW);
            assert_eq!(
                cx.debug_bounds("session-project-1").unwrap().top(),
                second.top()
            );
            cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
            panel.draw(cx, Instant::now());
        };
        drag(cx, true);
        let saved = panel.workspace.read_with(cx, |ws, cx| {
            let parent = chat_slot(ws, &project_chat(a, 0));
            assert!(chat_slot(ws, &project_chat(b, 0)) < parent);
            assert_eq!(chat_slot(ws, &project_chat(a, 1)), parent + 1);
            prefs::current(cx).project_order.clone()
        });
        cx.update(|_, cx| super::super::session_menu::set_project_pinned(Path::new(a), true, cx));
        drag(cx, true);
        cx.update(|_, cx| {
            panel.workspace.update(cx, |ws, cx| {
                assert_eq!(prefs::current(cx).project_order, saved);
                assert!(prefs::current(cx).pinned_projects.contains(Path::new(a)));
                assert!(chat_slot(ws, &project_chat(a, 0)) < chat_slot(ws, &project_chat(b, 0)));
                ws.session_list.search = "Synthetic".into();
            });
        });
        drag(cx, false);
        cx.update(|_, cx| {
            panel
                .workspace
                .update(cx, |ws, _| ws.session_list.search.clear());
        });
        panel.draw(cx, Instant::now());
        let header = cx.debug_bounds("session-project-0").unwrap();
        cx.simulate_click(header.center(), Default::default());
        panel.workspace.read_with(cx, |ws, cx| {
            assert!(
                !ws.session_list
                    .project_open(Path::new(a), prefs::current(cx))
            );
            assert_eq!(prefs::current(cx).project_order, saved);
        });
    }

    #[::core::prelude::v1::test]
    fn restored_fold_hides_even_the_active_chat_on_first_catalog() {
        with_session_panel(|ws, window, cx| {
            let path = "/first/shared";
            let active = project_chat(path, 0);
            ws.active_chat = Some(active.tab_id());
            prefs::set_project_open(Path::new(path), false, cx);
            let _ = ws.render_sessions(window, cx);
            let mut rows = project_chats(path, 2, 1);
            rows.extend(project_chats("/last/shared", 1, 1));
            ws.sessions = rows.into();
            let _ = ws.render_sessions(window, cx);
            assert!(ws.session_list.visible_cursor(Some(&active)).is_none());
            chat_slot(ws, &project_chat("/last/shared", 0));
            assert!(ws.session_list.toggle_project(Path::new(path), cx));
            assert!(prefs::current(cx).collapsed_projects.is_empty());
            let _ = ws.render_sessions(window, cx);
            chat_slot(ws, &active);
        });
    }

    #[::core::prelude::v1::test]
    fn first_catalog_does_not_move_the_empty_panel_anchor_to_the_last_project() {
        with_session_panel(|workspace, window, cx| {
            let _ = workspace.render_sessions(window, cx);
            // An empty prepaint may leave an explicit top at the end of an
            // empty list. Inserting all sessions must not follow that end.
            workspace.session_list.scroll.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
            for i in 0..7 {
                workspace.sessions.make_mut().extend(project_chats(
                    &format!("/synthetic/{i}"),
                    100 - i,
                    12,
                ));
            }
            let _ = workspace.render_sessions(window, cx);
            assert_eq!(
                workspace.session_list.scroll.logical_scroll_top().item_ix,
                0
            );
            workspace.session_list.scroll.scroll_to(ListOffset {
                item_ix: 10,
                offset_in_item: px(5.),
            });
            let _ = workspace.render_sessions(window, cx);
            assert_eq!(
                workspace.session_list.scroll.logical_scroll_top(),
                ListOffset {
                    item_ix: 10,
                    offset_in_item: px(5.)
                }
            );
        });
    }

    #[::core::prelude::v1::test]
    fn active_nested_root_stays_visible_without_becoming_an_extra() {
        use crate::conversations::ConversationSummary;
        use crate::sessions::SessionMarks;

        let key = |i| ChatKey::Codex(format!("c{i}"));
        let summaries: Vec<_> = (0..9)
            .map(|i| ConversationSummary {
                key: key(i),
                proteus_session_id: None,
                parent: (i == 8).then(|| key(7)),
                workspace_path: "/synthetic/project".into(),
                message_count: 0,
                updated_at_ms: Some(100 - i),
                preview: None,
                activity: None,
            })
            .collect();
        let marks = SessionMarks::default();
        let listing = marks.arrange(
            &summaries,
            &View {
                archived: false,
                search: "",
                active: Some(&key(8)),
            },
        );
        let roots = &listing.projects[0].rows;
        let mut shown = Vec::new();
        let hidden = visit_project_rows(roots, false, |row, extra| {
            assert!(!extra);
            shown.push(row.summary.key.clone());
        });
        assert_eq!(shown, [0, 1, 2, 3, 4, 7].map(key));
        assert_eq!(hidden, 2);

        shown.clear();
        let mut extras = Vec::new();
        let hidden = visit_project_rows(roots, true, |row, extra| {
            shown.push(row.summary.key.clone());
            if extra {
                extras.push(row.summary.key.clone());
            }
        });
        assert_eq!(shown, [0, 1, 2, 3, 4, 5, 6, 7].map(key));
        assert_eq!(extras, [key(5), key(6)]);
        assert_eq!(hidden, 0);
    }

    #[::core::prelude::v1::test]
    fn moving_edge_never_slices_the_labels_of_several_rows_at_once() {
        for (progress, expected) in [(0., [0., 0., 0.]), (0.5, [1., 0.5, 0.]), (1., [1., 1., 1.])] {
            let reveal = RowReveal {
                rows: 7..10,
                edge: progress * 3.,
            };
            assert_eq!([7, 8, 9].map(|i| reveal.visible_part(i)), expected);
        }
    }

    #[::core::prelude::v1::test]
    fn folding_a_project_includes_the_more_button_and_respects_reduced_motion() {
        with_session_panel(|ws, window, cx| {
            let path = Path::new("/a");
            let mut rows = project_chats("/a", 10, 8);
            rows.extend(project_chats("/b", 1, 1));
            ws.sessions = rows.into();
            let _ = ws.render_sessions(window, cx);
            let next = project_chat("/b", 0);
            let expanded = chat_slot(ws, &next);
            assert!(!ws.session_list.toggle_project(path, cx));
            motion::toggled(fold_key(path), false, cx);
            let now = Instant::now();
            let _ = ws.render_sessions_at(window, cx, now + motion::SLOW / 2);
            assert_eq!(chat_slot(ws, &next), expanded);
            let _ = ws.render_sessions_at(window, cx, now + motion::SLOW);
            assert_eq!(chat_slot(ws, &next), expanded - PROJECT_ROWS - 1);
            cx.set_reduce_motion(true);
            for open in [true, false] {
                assert_eq!(ws.session_list.toggle_project(path, cx), open);
                motion::toggled(fold_key(path), open, cx);
                let _ = ws.render_sessions(window, cx);
                assert_eq!(
                    chat_slot(ws, &next),
                    if open {
                        expanded
                    } else {
                        expanded - PROJECT_ROWS - 1
                    }
                );
            }
        });
    }

    #[::core::prelude::v1::test]
    fn nested_branch_moves_the_following_chat_without_combining_slots() {
        // List prepaint and icon loading need a current GPUI view, not a bare Div.
        struct Panel {
            workspace: Entity<Workspace>,
            at: Instant,
        }

        impl Render for Panel {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                self.workspace
                    .update(cx, |ws, cx| ws.render_sessions_at(window, cx, self.at))
            }
        }

        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        let cx = app.add_empty_window();
        let path = "/synthetic/branch";
        let key = |i| project_chat(path, i);
        let workspace = cx.update(|window, cx| {
            cx.new(|cx| {
                let mut workspace = Workspace::test_empty(window, cx);
                workspace.sessions = project_chats(path, 100, 4).into();
                workspace.sessions.make_mut()[1].parent = Some(key(0));
                workspace.sessions.make_mut()[2].parent = Some(key(1));
                workspace.session_list.branches.insert(key(1));
                workspace
            })
        });
        let panel = cx.update(|_, cx| {
            cx.new(|_| Panel {
                workspace: workspace.clone(),
                at: Instant::now(),
            })
        });
        let mut draw = |open: bool, elapsed: Duration| {
            cx.update(|_, cx| {
                workspace.update(cx, |ws, cx| {
                    if open && ws.session_list.branches.insert(key(0)) {
                        motion::toggled(branch_key(&key(0)), true, cx);
                    }
                });
                panel.update(cx, |panel, _| panel.at = Instant::now() + elapsed);
            });
            cx.draw(point(px(0.), px(0.)), size(px(340.), px(440.)), |_, _| {
                panel.clone().into_any_element()
            });
            workspace.read_with(cx, |ws, _| {
                let parent = chat_slot(ws, &key(0));
                let next = chat_slot(ws, &key(3));
                if open {
                    assert_eq!(chat_slot(ws, &key(1)), parent + 1);
                    assert_eq!(chat_slot(ws, &key(2)), parent + 2);
                }
                ws.session_list.scroll.bounds_for_item(next).unwrap().top()
            })
        };
        let closed = draw(false, Duration::ZERO);
        let opening = draw(true, motion::SLOW / 2);
        let opened = draw(true, motion::SLOW);
        assert!(closed < opening && opening < opened);
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                let parent = chat_slot(ws, &key(0));
                let scroll = ws.session_list.scroll.clone();
                assert!(scroll.bounds_for_item(parent + 1).is_some());
                ws.session_list.toggle_branch(&key(0), cx);
                let _ = ws.render_sessions_at(window, cx, Instant::now() + motion::SLOW / 2);
                assert_eq!(chat_slot(ws, &key(3)), parent + 3);
                assert!(scroll.bounds_for_item(parent).is_some());
                assert!(scroll.bounds_for_item(parent + 1).is_none());
                assert!(scroll.bounds_for_item(parent + 2).is_none());
                assert!(scroll.bounds_for_item(parent + 3).is_some());
            });
        });
    }

    // Drive the real chevron and GPUI list. Only the layout sample time is
    // controlled; production owns the click, target and disclosure clock.
    const WIDE: &str = "/synthetic/wide";
    const CHILDREN: usize = 256;

    #[derive(Clone)]
    struct BranchPanel {
        workspace: Entity<Workspace>,
        at: Rc<std::cell::Cell<Instant>>,
    }

    impl Render for BranchPanel {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(px(340.))
                .h(px(440.))
                .child(self.workspace.update(cx, |ws, cx| {
                    ws.render_sessions_at(window, cx, self.at.get())
                }))
        }
    }

    impl BranchPanel {
        fn draw(&self, cx: &mut ::gpui::VisualTestContext, at: Instant) {
            self.at.set(at);
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
        }

        fn click(&self, cx: &mut ::gpui::VisualTestContext) -> Instant {
            let toggle = cx.debug_bounds("session-branch-toggle-0").unwrap();
            cx.simulate_click(toggle.center(), Default::default());
            Instant::now()
        }

        // Check the actual measured run, not just the number of model rows.
        fn check_edge(&self, cx: &mut ::gpui::VisualTestContext, open: bool) -> Pixels {
            cx.update(|window, cx| {
                let ws = self.workspace.read(cx);
                let list = &ws.session_list;
                let parent = chat_slot(ws, &project_chat(WIDE, 0));
                let next = chat_slot(ws, &project_chat(WIDE, CHILDREN + 1));
                let limit = list.animation_row_limit(window);
                assert!(limit > PROJECT_ROWS && limit < CHILDREN);
                assert_eq!(next - parent - 1, limit);
                let progress = motion::progress_at(
                    &branch_key(&project_chat(WIDE, 0)),
                    open,
                    self.at.get(),
                    cx,
                )
                .unwrap();
                let edge = progress * limit as f32;
                assert!(edge > 0. && edge < limit as f32);
                let bounds = |ix| list.scroll.bounds_for_item(ix).unwrap();
                let height = bounds(parent).size.height;
                for offset in 0..limit {
                    let slot = parent + 1 + offset;
                    assert_eq!(chat_slot(ws, &project_chat(WIDE, offset + 1)), slot);
                    let expected = height * (edge - offset as f32).clamp(0., 1.);
                    assert!((bounds(slot).size.height - expected).abs() <= px(1.));
                }
                let displacement = bounds(next).top() - bounds(parent).bottom();
                assert!((displacement - height * edge).abs() <= px(1.));
                displacement
            })
        }
    }

    fn with_wide_branch(
        nested: bool,
        open: bool,
        test: impl FnOnce(BranchPanel, &mut ::gpui::VisualTestContext),
    ) {
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        let cx = app.add_empty_window();
        let panel = cx.update(|window, cx| {
            let workspace = cx.new(|cx| {
                let mut ws = Workspace::test_empty(window, cx);
                let mut rows = project_chats(WIDE, 100, CHILDREN + 2);
                let parent = project_chat(WIDE, 0);
                for (i, row) in rows[1..=CHILDREN].iter_mut().enumerate() {
                    row.parent = Some(project_chat(WIDE, usize::from(nested && i > 0)));
                }
                ws.sessions = rows.into();
                ws.active_chat = Some(parent.tab_id());
                if nested {
                    ws.session_list.branches.insert(project_chat(WIDE, 1));
                }
                if open {
                    ws.session_list.branches.insert(parent);
                }
                ws
            });
            let panel = BranchPanel {
                workspace,
                at: Rc::new(std::cell::Cell::new(Instant::now())),
            };
            let view = cx.new(|_| panel.clone());
            window.replace_root(cx, |window, cx| Root::new(view, window, cx));
            panel
        });
        panel.draw(cx, Instant::now());
        test(panel, cx);
    }

    #[::core::prelude::v1::test]
    fn wide_active_branch_click_reveals_one_bounded_edge_then_restores_the_tail() {
        with_wide_branch(false, false, |panel, cx| {
            let next = project_chat(WIDE, CHILDREN + 1);
            let top = |ws: &Workspace| {
                ws.session_list
                    .scroll
                    .bounds_for_item(chat_slot(ws, &next))
                    .unwrap()
                    .top()
            };
            let closed = panel.workspace.read_with(cx, |ws, _| top(ws));
            let clicked = panel.click(cx);
            // The sample before the clock started must not expose any labels.
            panel.draw(cx, panel.at.get());
            panel
                .workspace
                .read_with(cx, |ws, _| assert_eq!(top(ws), closed));
            panel.draw(cx, clicked + motion::SLOW / 3);
            let moved = panel.check_edge(cx, true);
            panel.workspace.read_with(cx, |ws, _| {
                assert!((top(ws) - closed - moved).abs() <= px(1.))
            });
            panel.draw(cx, clicked + motion::SLOW);
            panel.workspace.read_with(cx, |ws, _| {
                let parent = chat_slot(ws, &project_chat(WIDE, 0));
                let last = chat_slot(ws, &project_chat(WIDE, CHILDREN));
                assert_eq!(last, parent + CHILDREN);
                assert_eq!(chat_slot(ws, &next), last + 1);
                assert!(ws.session_list.scroll.bounds_for_item(last).is_none());
            });
        });
    }

    #[::core::prelude::v1::test]
    fn closing_a_single_child_with_many_open_descendants_moves_the_same_edge_back() {
        with_wide_branch(true, true, |panel, cx| {
            let clicked = panel.click(cx);
            panel.draw(cx, clicked + motion::SLOW * 2 / 3);
            let closing = panel.check_edge(cx, false);
            panel.draw(cx, clicked + motion::SLOW * 3 / 4);
            assert!(panel.check_edge(cx, false) < closing);
            panel.draw(cx, clicked + motion::SLOW);
            panel.workspace.read_with(cx, |ws, _| {
                let parent = chat_slot(ws, &project_chat(WIDE, 0));
                let next = chat_slot(ws, &project_chat(WIDE, CHILDREN + 1));
                assert_eq!(next, parent + 1);
                let scroll = &ws.session_list.scroll;
                assert_eq!(
                    scroll.bounds_for_item(next).unwrap().top(),
                    scroll.bounds_for_item(parent).unwrap().bottom()
                );
                assert!(ws.session_list.branches.contains(&project_chat(WIDE, 1)));
            });
        });
    }

    #[::core::prelude::v1::test]
    fn closing_branch_keeps_the_anchor_through_reversal_and_settles_without_motion() {
        with_session_panel(|workspace, window, cx| {
            let path = "/synthetic/branch";
            let parent = project_chat(path, 0);
            let child = project_chat(path, 1);
            workspace.sessions = project_chats(path, 100, 3).into();
            workspace.sessions.make_mut()[1].parent = Some(parent.clone());
            workspace.session_list.branches.insert(parent.clone());
            let _ = workspace.render_sessions(window, cx);
            let top = ListOffset {
                item_ix: chat_slot(workspace, &child),
                offset_in_item: px(5.),
            };
            workspace.session_list.scroll.scroll_to(top);
            workspace.session_list.toggle_branch(&parent, cx);
            let _ = workspace.render_sessions(window, cx);
            assert_eq!(chat_slot(workspace, &child), top.item_ix);
            let key = branch_key(&parent);
            let closing = motion::progress_at(&key, false, Instant::now(), cx).unwrap();
            workspace.session_list.toggle_branch(&parent, cx);
            let reversed = motion::progress_at(&key, true, Instant::now(), cx).unwrap();
            assert!(closing > 0.9 && (closing - reversed).abs() < 0.01);
            let _ = workspace.render_sessions(window, cx);
            assert_eq!(workspace.session_list.scroll.logical_scroll_top(), top);

            cx.set_reduce_motion(true);
            workspace.session_list.toggle_branch(&parent, cx);
            let _ = workspace.render_sessions(window, cx);
            assert!(
                workspace
                    .session_list
                    .visible_cursor(Some(&child))
                    .is_none()
            );
        });
    }

    #[::core::prelude::v1::test]
    fn long_folder_budgets_more_around_the_active_tree_and_folds_only_a_prefix() {
        with_session_panel(|ws, window, cx| {
            let path = Path::new(WIDE);
            let key = |i| project_chat(WIDE, i);
            let mut rows = project_chats(WIDE, 100, CHILDREN);
            rows[7].parent = Some(key(6));
            rows.extend(project_chats("/synthetic/z", 1, 1));
            let next = project_chat("/synthetic/z", 0);
            ws.sessions = rows.into();
            ws.active_chat = Some(key(7).tab_id());
            let _ = ws.render_sessions(window, cx);
            let first = chat_slot(ws, &key(0));
            let limit = ws.session_list.animation_row_limit(window);
            assert_eq!(chat_slot(ws, &key(7)), first + PROJECT_ROWS + 1);
            ws.session_list.expanded.insert(path.into());
            motion::toggled(more_key(path), true, cx);
            let at = Instant::now();
            let _ = ws.render_sessions_at(window, cx, at + motion::SLOW / 2);
            assert_eq!(chat_slot(ws, &key(7)), first + 7);
            // Five persistent roots, two active rows, bounded extras, More
            // and the next project header, all in separate slots.
            assert_eq!(chat_slot(ws, &next), first + PROJECT_ROWS + 2 + limit + 2);
            let _ = ws.render_sessions_at(window, cx, at + motion::SLOW);
            assert_eq!(chat_slot(ws, &key(CHILDREN - 1)), first + CHILDREN - 1);
            assert!(!ws.session_list.toggle_project(path, cx));
            motion::toggled(fold_key(path), false, cx);
            let at = Instant::now();
            let _ = ws.render_sessions_at(window, cx, at + motion::SLOW / 2);
            assert_eq!(chat_slot(ws, &next), first + limit + 1);
            let _ = ws.render_sessions_at(window, cx, at + motion::SLOW);
            assert_eq!(chat_slot(ws, &next), first + 1);
        });
    }

    #[::core::prelude::v1::test]
    fn show_more_keeps_a_newly_visible_chat_anchored_through_the_reveal() {
        with_session_panel(|workspace, window, cx| {
            let path = "/synthetic/project";
            let key = more_key(Path::new(path));
            workspace.sessions = project_chats(path, 100, 9).into();
            workspace
                .sessions
                .make_mut()
                .extend(project_chats("/synthetic/next", 50, 12));
            let _ = workspace.render_sessions(window, cx);
            let extra = project_chat(path, 5);
            assert!(
                workspace
                    .session_list
                    .visible_cursor(Some(&extra))
                    .is_none()
            );

            let button = chat_slot(workspace, &project_chat(path, 4)) + 1;
            workspace.session_list.scroll.scroll_to(ListOffset {
                item_ix: button,
                offset_in_item: px(0.),
            });
            workspace
                .session_list
                .more_toggled(&Path::new(path).into(), true);
            workspace.session_list.expanded.insert(path.into());
            motion::toggled(key.clone(), true, cx);
            let at = Instant::now();
            assert!(motion::moving_at(&key, true, at, cx));
            let _ = workspace.render_sessions_at(window, cx, at);
            let slot = chat_slot(workspace, &extra);
            assert_eq!(
                workspace.session_list.scroll.logical_scroll_top().item_ix,
                slot
            );
            // Scroll inside the first newly visible chat while opening.
            // Its neighbor and the More button must have separate slots.
            assert_eq!(chat_slot(workspace, &project_chat(path, 6)), slot + 1);
            let top = ListOffset {
                item_ix: slot,
                offset_in_item: px(9.),
            };
            workspace.session_list.scroll.scroll_to(top);
            let _ = workspace.render_sessions_at(window, cx, at + motion::SLOW);
            assert_eq!(chat_slot(workspace, &extra), top.item_ix);
            assert_eq!(workspace.session_list.scroll.logical_scroll_top(), top);
        });
    }

    #[::core::prelude::v1::test]
    fn a_project_update_keeps_the_same_rows_and_scroll_offset() {
        with_session_panel(|workspace, window, cx| {
            let paths = ["/test/ФинУчет", "/test/ATI", "/test/УАТ", "/test/TMS"];
            for path in paths {
                workspace
                    .sessions
                    .make_mut()
                    .extend(project_chats(path, 5, 1));
            }
            let _ = workspace.render_sessions(window, cx);
            let slots = |workspace: &Workspace| {
                [1, 3, 2, 0].map(|i| chat_slot(workspace, &project_chat(paths[i], 0)))
            };
            let before = slots(workspace);
            assert!(before.windows(2).all(|pair| pair[0] < pair[1]));
            let top = ListOffset {
                item_ix: before[1],
                offset_in_item: px(7.),
            };
            workspace.session_list.scroll.scroll_to(top);
            let rows = workspace.sessions.make_mut();
            rows[0].updated_at_ms = Some(900);
            rows.rotate_right(1);
            let _ = workspace.render_sessions(window, cx);
            assert_eq!(slots(workspace), before);
            assert_eq!(workspace.session_list.scroll.logical_scroll_top(), top);
        });
    }

    #[::core::prelude::v1::test]
    fn overlapping_folder_toggles_keep_the_scrolled_chat_and_its_offset() {
        with_session_panel(|workspace, window, cx| {
            let earlier = Path::new("/synthetic/first");
            let middle = "/synthetic/middle";
            let later = Path::new("/synthetic/third");
            workspace.sessions = project_chats(earlier.to_str().unwrap(), 300, 5).into();
            workspace
                .sessions
                .make_mut()
                .extend(project_chats(middle, 200, 5));
            workspace
                .sessions
                .make_mut()
                .extend(project_chats(later.to_str().unwrap(), 100, 5));
            assert!(!workspace.session_list.toggle_project(later, cx));
            let _ = workspace.render_sessions(window, cx);

            let anchor = project_chat(middle, 2);
            let top = ListOffset {
                item_ix: chat_slot(workspace, &anchor),
                offset_in_item: px(9.),
            };
            workspace.session_list.scroll.scroll_to(top);

            assert!(!workspace.session_list.toggle_project(earlier, cx));
            motion::toggled(fold_key(earlier), false, cx);
            assert!(workspace.session_list.toggle_project(later, cx));
            motion::toggled(fold_key(later), true, cx);
            let at = Instant::now();
            let _ = workspace.render_sessions_at(window, cx, at);
            // Both bodies still occupy distinct slots while moving. The
            // earlier folder only leaves the list after it fully closes.
            assert_eq!(chat_slot(workspace, &anchor), top.item_ix);
            assert_eq!(workspace.session_list.scroll.logical_scroll_top(), top);

            // Reverse both while the first pair of reveals is in flight.
            assert!(workspace.session_list.toggle_project(earlier, cx));
            motion::toggled(fold_key(earlier), true, cx);
            assert!(!workspace.session_list.toggle_project(later, cx));
            motion::toggled(fold_key(later), false, cx);
            let reversed_at = Instant::now();
            let _ = workspace.render_sessions_at(window, cx, reversed_at);
            assert_eq!(chat_slot(workspace, &anchor), top.item_ix);
            assert_eq!(workspace.session_list.scroll.logical_scroll_top(), top);
            let _ = workspace.render_sessions_at(window, cx, reversed_at + motion::SLOW);
            assert_eq!(workspace.session_list.scroll.logical_scroll_top(), top);
            assert!(!workspace.session_list.toggle_project(earlier, cx));
            motion::toggled(fold_key(earlier), false, cx);
            let _ = workspace.render_sessions_at(window, cx, Instant::now() + motion::SLOW);
            let shifted = ListOffset {
                item_ix: top.item_ix - 5,
                ..top
            };
            assert_eq!(chat_slot(workspace, &anchor), shifted.item_ix);
            assert_eq!(workspace.session_list.scroll.logical_scroll_top(), shifted);
        });
    }
}
