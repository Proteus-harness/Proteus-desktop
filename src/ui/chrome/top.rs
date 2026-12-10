//! The bar above the tabs: the logo menu and extension icons at both ends,
//! drawn inside the window's own title bar.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::logo::logo;
use super::projects::Projects;
use super::title::title_bar;
use crate::preferences::BadgePlace;
use crate::ui::chat::ChatState;
use crate::ui::kit;
use crate::ui::kit::ButtonLabel as _;
use crate::ui::tip::Tip as _;
use crate::ui::workspace::{Status, Workspace};

/// Logo cell size before zoom.
const LOGO_CELL: f32 = 1.75;

impl Workspace {
    pub(in crate::ui) fn render_top_bar(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let workspace = cx.weak_entity();
        let ready = matches!(self.status, Status::Ready);
        let busy = self
            .chats
            .values()
            .any(|chat| matches!(chat.view.read(cx).session.state(), ChatState::Busy(_)));
        let left = h_flex()
            .min_w_0()
            .gap_1()
            .items_center()
            .child(logo_button(
                busy,
                logo_menu(None, ready.then_some(workspace)),
                cx,
            ))
            .when_some(self.profile_path(cx), |left, path| {
                let file = std::path::Path::new(path)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(path);
                let name = file.split_once('.').map_or(file, |(prefix, _)| prefix);
                let caption = match name {
                    "config" => "По умолчанию",
                    "" => file,
                    other => other,
                };
                left.child(
                    div()
                        .id("title-bar-profile")
                        .min_w_0()
                        .max_w(rems(14.))
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(crate::ui::fade::faded(caption.to_owned()))
                        .tip_text(path.to_owned()),
                )
            })
            .when(ready, |left| {
                left.children(self.render_badge_strip(BadgePlace::HeaderStart, cx))
            });
        let right = h_flex().gap_1().items_center().when(ready, |right| {
            right.children(self.render_badge_strip(BadgePlace::HeaderEnd, cx))
        });
        title_bar(left, right, window, cx)
    }
}

/// The bar of the folder picker: only the logo menu.
pub(in crate::ui) fn picker_top_bar(
    projects: Projects,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    title_bar(
        logo_button(false, logo_menu(Some(projects), None), cx),
        div(),
        window,
        cx,
    )
}

fn logo_button<M>(busy: bool, menu: M, cx: &App) -> impl IntoElement + use<M>
where
    M: Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
{
    crate::ui::context::menu_button(
        "top-logo-menu",
        kit::icon_button("top-logo")
            // Match the rail's 32px square: its centre stays on the same
            // vertical axis instead of inheriting caption padding.
            .size_8()
            .quiet(cx)
            .tip_text(if busy {
                "Proteus · агент работает"
            } else {
                "Proteus"
            })
            .child(logo(LOGO_CELL)),
        false,
        menu,
    )
}

/// Projects of the picker screen, the settings of a running workspace, the
/// version and quitting.
fn logo_menu(
    projects: Option<Projects>,
    settings: Option<WeakEntity<Workspace>>,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |mut menu, _, cx| {
        if let Some(projects) = &projects {
            menu = projects.items(menu, cx).separator();
        }
        if let Some(workspace) = settings.clone() {
            let operations = workspace.clone();
            menu = menu
                .item(
                    PopupMenuItem::new("Задачи")
                        .icon(Icon::new(Lucide::ListChecks))
                        .on_click(move |_, window, cx| {
                            operations
                                .update(cx, |this, cx| this.open_operations(window, cx))
                                .ok();
                        }),
                )
                .item(
                    PopupMenuItem::new("Настройки")
                        .icon(Icon::new(Lucide::Settings))
                        .on_click(move |_, window, cx| {
                            workspace
                                .update(cx, |this, cx| this.toggle_settings(window, cx))
                                .ok();
                        }),
                )
                .separator();
        }
        menu.label(crate::version::LABEL).item(
            PopupMenuItem::new("Выход")
                .icon(Icon::new(Lucide::LogOut))
                .on_click(|_, _, cx| cx.quit()),
        )
    }
}
