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
        let ready = matches!(self.status, Status::Ready);
        let workspace = ready.then(|| cx.weak_entity());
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
                move |menu, _| menu.when_some(workspace.as_ref(), workspace_items),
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
                        .child(crate::ui::fade::faded(caption))
                        .tip_text(path),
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
        logo_button(
            false,
            move |menu, cx| projects.items(menu, cx).separator(),
            cx,
        ),
        div(),
        window,
        cx,
    )
}

fn logo_button<M>(busy: bool, items: M, cx: &App) -> impl IntoElement + use<M>
where
    M: Fn(PopupMenu, &App) -> PopupMenu + 'static,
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
        move |menu, _, cx| {
            items(menu, cx).label(crate::version::LABEL).item(
                PopupMenuItem::new("Выход")
                    .icon(Icon::new(Lucide::LogOut))
                    .on_click(|_, _, cx| cx.quit()),
            )
        },
    )
}

/// Commands available only in a ready workspace.
fn workspace_items(menu: PopupMenu, workspace: &WeakEntity<Workspace>) -> PopupMenu {
    // The aggregation/report harness is for exercising Core without a chat.
    let menu = if std::env::var_os("PROTEUS_DEMO_OPERATIONS").as_deref()
        == Some(std::ffi::OsStr::new("1"))
    {
        let operations = workspace.clone();
        menu.item(
            PopupMenuItem::new("Задачи")
                .icon(Icon::new(Lucide::ListChecks))
                .on_click(move |_, window, cx| {
                    operations
                        .update(cx, |this, cx| this.open_operations(window, cx))
                        .ok();
                }),
        )
    } else {
        menu
    };
    let workspace = workspace.clone();
    menu.item(
        PopupMenuItem::new("Настройки")
            .icon(Icon::new(Lucide::Settings))
            .on_click(move |_, window, cx| {
                workspace
                    .update(cx, |this, cx| this.toggle_settings(window, cx))
                    .ok();
            }),
    )
    .separator()
}
