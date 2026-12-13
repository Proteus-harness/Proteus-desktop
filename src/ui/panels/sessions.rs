//! The session list panel: pinned chats, then every project's chats in a
//! folder of its own, with a filter by title.

use proteus_tabs::ChatKey;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::hover_card;
use super::session_list::{ItemId, LayoutSlot, OrderGroup, branch_key};
use super::session_row::Look;
use crate::sessions::{Row, View};
use crate::ui::chrome::folder_name;
use crate::ui::context::RightClickMenu as _;
use crate::ui::fade::faded;
use crate::ui::kit;
use crate::ui::kit::ButtonLabel as _;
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
        animate: bool,
        count: ProjectCount,
    },
    More {
        path: Rc<Path>,
        index: usize,
        hidden: usize,
        all: bool,
        animate: bool,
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
    roots: usize,
    searching: bool,
    has_more: bool,
}

impl ProjectCount {
    fn caption(self) -> String {
        let count = crate::settings::catalog::plural(self.roots, "чат", "чата", "чатов");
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
    fn id(&self) -> ItemId {
        match self {
            Self::Heading(label) => ItemId::Heading(label),
            Self::Project { path, .. } => ItemId::Project(path.clone()),
            Self::More { path, .. } => ItemId::More(path.clone()),
            Self::Archive { .. } => ItemId::Archive,
            Self::Session { key, .. } => ItemId::Session(key.clone()),
            Self::Empty => ItemId::Empty,
        }
    }
}

struct SessionLayout<'a> {
    current: Option<&'a ChatKey>,
    branches: &'a std::collections::HashSet<ChatKey>,
    searching: bool,
    at: Instant,
    limit: usize,
    ordinal: usize,
    first_match: Option<usize>,
}

impl SessionLayout<'_> {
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
        items: &mut Vec<Item>,
        cx: &App,
    ) {
        let dir = &row.summary.key;
        let open = self.searching
            || self.branches.contains(dir)
            || (row.on_active_path && self.current != Some(dir));
        let branch_fits = !self.searching && row.children.len() <= self.limit;
        let key = Rc::new(dir.clone());
        items.push(Item::Session {
            key: key.clone(),
            index: row.index,
            ordinal: self.ordinal,
            appearing,
            look: Look {
                selected: self.current == Some(dir),
                cursor: false,
                depth,
                branch_open: open,
                branch_fits,
            },
            has_children: !row.children.is_empty(),
            order_group: order_group.cloned(),
        });
        if self.first_match.is_none() && row.direct_match {
            self.first_match = Some(self.ordinal);
        }
        self.ordinal += 1;
        if open && !row.children.is_empty() {
            let child_group = if row.mark.archived {
                None
            } else {
                self.order_group(row.children.len(), || OrderGroup::Children(key))
            };
            let appearing = appearing || (branch_fits && self.opening(&branch_key(dir), cx));
            self.add_all(
                &row.children,
                depth + 1,
                appearing,
                child_group.as_ref(),
                items,
                cx,
            );
        }
    }

    fn add_all(
        &mut self,
        rows: &[Row],
        depth: usize,
        appearing: bool,
        order_group: Option<&Rc<OrderGroup>>,
        items: &mut Vec<Item>,
        cx: &App,
    ) {
        for row in rows {
            self.add(row, depth, appearing, order_group, items, cx);
        }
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
            ordinal: 0,
            first_match: None,
        };
        let preferences = prefs::current(cx);
        let mut listing = preferences.sessions.arrange(
            &self.sessions,
            &View {
                archived: self.show_archived,
                search: &self.session_list.search,
                active: current.as_ref(),
            },
        );
        if !preferences.pinned_projects.is_empty() {
            listing
                .projects
                .sort_by_key(|project| !preferences.pinned_projects.contains(project.path));
        }
        let mut items = Vec::new();
        if !listing.pinned.is_empty() {
            items.push(Item::Heading("Закреплённые"));
            let group = layout.order_group(listing.pinned.len(), || OrderGroup::Pinned);
            layout.add_all(&listing.pinned, 0, false, group.as_ref(), &mut items, cx);
        }
        if !listing.projects.is_empty() {
            items.push(Item::Heading("Проекты"));
        }
        for (index, project) in listing.projects.iter().enumerate() {
            let path: Rc<Path> = project.path.into();
            let open = self.session_list.project_open(project.path);
            let all = layout.searching || self.session_list.expanded.contains(project.path);
            let animate = !all || project.rows.len() <= layout.limit;
            let has_more = self
                .codex_catalogs
                .get(project.path)
                .is_some_and(|cursor| cursor.has_more());
            items.push(Item::Project {
                path: path.clone(),
                index,
                open,
                animate,
                count: ProjectCount {
                    roots: project.rows.len(),
                    searching: layout.searching,
                    has_more,
                },
            });
            if !open {
                continue;
            }
            // The rows exist at their final height from the first frame.
            // A reveal only changes their opacity while the list scrolls.
            let appearing = animate && layout.opening(&fold_key(project.path), cx);
            let animate_more = project.rows.len().saturating_sub(PROJECT_ROWS) <= layout.limit;
            let opening_more = all && animate_more && layout.opening(&more_key(project.path), cx);
            let group =
                layout.order_group(project.rows.len(), || OrderGroup::Project(path.clone()));
            let hidden = visit_project_rows(&project.rows, all, |row, extra| {
                let appearing = appearing || (opening_more && extra);
                layout.add(row, 1, appearing, group.as_ref(), &mut items, cx);
            });
            if !layout.searching && (project.rows.len() > PROJECT_ROWS || has_more) {
                items.push(Item::More {
                    path,
                    index,
                    hidden,
                    all,
                    animate: animate_more,
                });
            }
        }
        if layout.searching {
            if !listing.archived.is_empty() {
                items.push(Item::Heading("Архив"));
                layout.add_all(&listing.archived, 0, false, None, &mut items, cx);
            }
        } else if listing.archived_count > 0 {
            let animate = listing.archived_count <= layout.limit;
            items.push(Item::Archive {
                count: listing.archived_count,
                animate,
            });
            if self.show_archived {
                let appearing = animate && layout.opening(ARCHIVE, cx);
                layout.add_all(&listing.archived, 0, appearing, None, &mut items, cx);
            }
        }
        let catalog_notice = self.render_codex_catalog_notice(cx);
        if layout.searching && items.is_empty() && catalog_notice.is_none() {
            items.push(Item::Empty);
        }
        let mut shown = Vec::new();
        let mut slots = Vec::with_capacity(items.len());
        for (slot, item) in items.iter().enumerate() {
            if let Item::Session { key, .. } = item {
                shown.push((key.clone(), slot));
            }
            slots.push(LayoutSlot {
                id: item.id(),
                focus: None,
            });
        }
        if let Some(renaming) = &self.renaming
            && let Some(&(_, slot)) = shown.iter().find(|(key, _)| key.as_ref() == &renaming.key)
        {
            slots[slot].focus = Some(renaming.input.read(cx).focus_handle(cx));
        }
        let first_match = layout.first_match;
        // Use the last completed layout until the new rows are measured.
        let scroll = self.session_list.scroll.clone();
        let overflowing = scroll.max_offset_for_scrollbar().y > px(0.);
        self.session_list
            .set_layout(slots, shown, first_match, window);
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
        let padding = if overflowing { rems(1.) } else { rems(0.5) };
        let owner = cx.entity_id();
        let gutter_probe = canvas(
            {
                let scroll = scroll.clone();
                move |_, _, cx| {
                    if overflowing != (scroll.max_offset_for_scrollbar().y > px(0.)) {
                        cx.notify(owner);
                    }
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size(px(0.));
        let list = list(
            scroll.clone(),
            cx.processor(move |this, index: usize, _, cx| {
                // Keep the list's wheel hitbox full width. GPUI Fast snaps
                // virtual row origins, so apply the side insets to the row.
                div()
                    .pb(kit::compact_row_gap())
                    .pl_2()
                    .pr(padding)
                    .w_full()
                    .children(
                        items
                            .get(index)
                            .map(|item| this.render_panel_item(item, entering, cx)),
                    )
                    .into_any_element()
            }),
        )
        .size_full()
        .pb_2();
        let list = self
            .session_list_actions(v_flex().flex_1().min_h_0().relative(), cx)
            .child(list)
            .child(gutter_probe)
            .vertical_scrollbar(&scroll);
        let list = crate::ui::wheel::middle::area(
            "session-list",
            list,
            crate::ui::wheel::middle::Target::List(scroll),
        )
        .fade_on(cx.theme().sidebar);
        v_flex().size_full().children(catalog_notice).child(list)
    }

    fn render_panel_item(&self, item: &Item, entering: bool, cx: &Context<Self>) -> AnyElement {
        match item {
            Item::Heading(label) => heading(label, cx).into_any_element(),
            Item::Project {
                path,
                index,
                open,
                animate,
                count,
            } => self
                .render_project(*index, path, !open, *animate, *count, cx)
                .into_any_element(),
            Item::More {
                path,
                index,
                hidden,
                all,
                animate,
            } => self
                .render_more(*index, path, *hidden, *all, *animate, cx)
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
                let id = ElementId::Name(format!("session-enter-{key}").into());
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
        animate: bool,
        count: ProjectCount,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let path = Rc::clone(path);
        let project = path.clone();
        let workspace = cx.weak_entity();
        let pinned = prefs::current(cx).pinned_projects.contains(path.as_ref());
        let card_path = path.clone();
        let row = h_flex()
            .id(("session-project", gi))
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
                .tone(IconTone::Custom(project_ink(&path, theme)))
                .small()
                .flex_none(),
            )
            .child(div().flex_1().min_w_0().child(faded(folder_name(&path))))
            .when(pinned, |row| {
                row.child(Icon::new(Lucide::Pin).xsmall().tone(IconTone::Muted))
            })
            .child(
                div()
                    .absolute()
                    .right_1()
                    .invisible()
                    .group_hover("project-row", |add| add.visible())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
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
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                let open = this.session_list.toggle_project(&path);
                if animate {
                    motion::toggled(fold_key(&path), open, cx);
                }
                cx.notify();
            }))
            .right_click_menu(move |menu, _, cx| {
                super::session_menu::project(menu, &project, &workspace, cx)
            })
            .trigger_style(StyleRefinement::default().w_full());
        hover_card::row(ElementId::Path(Arc::from(card_path.as_ref())), row, cx)
            .mt_1()
            .content(move |_, window, cx| project_card(&card_path, count, window, cx))
    }

    fn render_more(
        &self,
        gi: usize,
        path: &Rc<Path>,
        hidden: usize,
        expanded: bool,
        animate: bool,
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
                if animate {
                    motion::toggled(more_key(&path), all, cx);
                }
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

/// The whole path identifies a project even when several folders have the
/// same name. A fixed FNV-1a hash keeps the hue across restarts and sorting.
pub(in crate::ui) fn project_hue(path: &Path) -> u16 {
    let hash = path
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0x811c9dc5u32, |hash, byte| {
            (hash ^ u32::from(*byte)).wrapping_mul(0x01000193)
        });
    ((hash ^ (hash >> 16)) % 360) as u16
}

fn project_ink(path: &Path, theme: &Theme) -> Hsla {
    let hue = f32::from(project_hue(path)) / 360.;
    let (base, lightness) = if theme.is_dark() {
        (gpui_kit::black(), 0.68)
    } else {
        (gpui_kit::white(), 0.40)
    };
    let sidebar = base.blend(theme.background).blend(theme.sidebar);
    readable_on(
        hsla(hue, 0.65, lightness, 1.),
        &[sidebar, sidebar.blend(theme.list_hover)],
        theme.sidebar_foreground,
        4.5,
    )
}

fn project_card(path: &Rc<Path>, count: ProjectCount, window: &Window, cx: &App) -> Stateful<Div> {
    let preferences = prefs::current(cx);
    let pinned = preferences.pinned_projects.contains(path.as_ref());
    let pin = kit::button("pin-session-project")
        .icon(if pinned { Lucide::PinOff } else { Lucide::Pin })
        .quiet(cx)
        .xsmall()
        .tip_text(if pinned {
            "Открепить проект"
        } else {
            "Закрепить проект"
        })
        .on_click({
            let path = Rc::clone(path);
            move |_, _, cx| {
                cx.stop_propagation();
                prefs::update(cx, |preferences| {
                    if pinned {
                        preferences.pinned_projects.remove(path.as_ref());
                    } else {
                        preferences.pinned_projects.insert(path.to_path_buf());
                    }
                });
                cx.refresh_windows();
            }
        });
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

    #[::core::prelude::v1::test]
    fn folder_ink_is_path_stable_and_readable_on_both_sidebar_states() {
        let left = Path::new("/alpha/repo");
        let right = Path::new("/beta/repo");
        for (mode, panel, text) in [
            (ThemeMode::Light, gpui_kit::white(), gpui_kit::black()),
            (ThemeMode::Dark, gpui_kit::black(), gpui_kit::white()),
        ] {
            let mut theme = Theme::default();
            theme.mode = mode;
            theme.background = panel;
            theme.sidebar = panel;
            theme.list_hover = text.opacity(0.12);
            theme.sidebar_foreground = text;
            let ink = project_ink(left, &theme);
            assert_ne!(ink, project_ink(right, &theme));
            assert_eq!(ink, project_ink(left, &theme));
            for path in [left, right, Path::new("/проект")] {
                let ink = project_ink(path, &theme);
                for surface in [panel, panel.blend(theme.list_hover)] {
                    assert!(contrast_ratio(ink, surface) >= 4.5);
                }
            }
        }
    }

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
                workspace
                    .sessions
                    .extend(project_chats(&format!("/synthetic/{i}"), 100 - i, 12));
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
    fn show_more_keeps_a_newly_visible_chat_anchored_through_the_fade() {
        with_session_panel(|workspace, window, cx| {
            let path = "/synthetic/project";
            let key = more_key(Path::new(path));
            workspace.sessions = project_chats(path, 100, 9);
            workspace
                .sessions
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
            // Scroll inside the first newly visible chat while it is fading
            // in. Its neighbor and the More button must have separate slots.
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
    fn overlapping_folder_toggles_keep_the_scrolled_chat_and_its_offset() {
        with_session_panel(|workspace, window, cx| {
            let earlier = Path::new("/synthetic/first");
            let middle = "/synthetic/middle";
            let later = Path::new("/synthetic/last");
            workspace.sessions = project_chats(earlier.to_str().unwrap(), 300, 5);
            workspace.sessions.extend(project_chats(middle, 200, 5));
            workspace
                .sessions
                .extend(project_chats(later.to_str().unwrap(), 100, 5));
            assert!(!workspace.session_list.toggle_project(later));
            let _ = workspace.render_sessions(window, cx);

            let anchor = project_chat(middle, 2);
            let top = ListOffset {
                item_ix: chat_slot(workspace, &anchor),
                offset_in_item: px(9.),
            };
            workspace.session_list.scroll.scroll_to(top);

            assert!(!workspace.session_list.toggle_project(earlier));
            motion::toggled(fold_key(earlier), false, cx);
            assert!(workspace.session_list.toggle_project(later));
            motion::toggled(fold_key(later), true, cx);
            let at = Instant::now();
            let _ = workspace.render_sessions_at(window, cx, at);
            let shifted = ListOffset {
                item_ix: top.item_ix - 5,
                ..top
            };
            assert_eq!(chat_slot(workspace, &anchor), shifted.item_ix);
            assert_eq!(workspace.session_list.scroll.logical_scroll_top(), shifted);

            // Reverse both while the first pair of fades is in flight.
            assert!(workspace.session_list.toggle_project(earlier));
            motion::toggled(fold_key(earlier), true, cx);
            assert!(!workspace.session_list.toggle_project(later));
            motion::toggled(fold_key(later), false, cx);
            let reversed_at = Instant::now();
            let _ = workspace.render_sessions_at(window, cx, reversed_at);
            assert_eq!(chat_slot(workspace, &anchor), top.item_ix);
            assert_eq!(workspace.session_list.scroll.logical_scroll_top(), top);
            let _ = workspace.render_sessions_at(window, cx, reversed_at + motion::SLOW);
            assert_eq!(workspace.session_list.scroll.logical_scroll_top(), top);
        });
    }
}
