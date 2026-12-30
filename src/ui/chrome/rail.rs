// Адаптировано из Zed: crates/workspace/src/dock.rs (native panel icon buttons).
//! The rail along the left edge, under the top bar: the panels it opens
//! beside itself, the narrow extension icons placed at either end, and the
//! settings at the bottom.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::{black, white, *};
use gpui_kit::*;

use crate::preferences::{BadgePlace, SESSIONS_PANEL};
use crate::shortcuts::Command;
use crate::ui::kit::Hint as _;
use crate::ui::workspace::Workspace;
use crate::ui::{kit, panels, prefs};

/// Rail width before zoom.
pub(in crate::ui) const RAIL_WIDTH: f32 = 40.;

/// Only invalidate the small glyph on ticks, never the settings tree.
pub(in crate::ui) struct SessionPulse;
impl Render for SessionPulse {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::ui::motion;
        let phase = motion::Shimmer::phase(window, cx);
        let theme = cx.theme();
        let (base, light) = (theme.chat_secondary_foreground, theme.foreground);
        let path = resolve_icon_path(Lucide::MessagesSquare.path(), cx);
        // A single opacity value blinks. Sweep the *same* cached glyph across
        // its width instead; snap the mask edges so no seams appear at zoom.
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let strips = if phase.is_some() { 8 } else { 1 };
                let width = bounds.size.width / strips as f32;
                for i in 0..strips {
                    let x = (i as f32 + 0.5) / strips as f32;
                    let amount = phase.map_or(0., |t| motion::Shimmer::strength(x, t));
                    let mut mask = bounds;
                    mask.origin.x += width * i as f32;
                    mask.size.width = width;
                    window.with_content_mask(Some(ContentMask { bounds: mask }), |window| {
                        let _ = window.paint_svg(
                            bounds,
                            path.clone(),
                            None,
                            Default::default(),
                            base.blend(light.opacity(amount)),
                            cx,
                        );
                    });
                }
            },
        )
        .size_4()
        .flex_none()
    }
}

impl Workspace {
    pub(in crate::ui) fn render_rail(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        v_flex()
            .flex_none()
            .w(prefs::scaled(RAIL_WIDTH))
            .h_full()
            .py_1()
            .gap_1()
            .items_center()
            .bg(theme.status_bar)
            .border_r_1()
            .border_color(theme.transparent)
            .text_color(theme.muted_foreground)
            .child(self.render_panel_buttons(cx))
            .children(self.render_badge_strip(BadgePlace::RailStart, cx))
            .child(div().flex_1())
            .children(self.render_badge_strip(BadgePlace::RailEnd, cx))
            .child(self.render_settings_button(cx))
    }

    /// An icon for each panel; the one shown beside the rail is marked.
    fn render_panel_buttons(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let shown = (self.settings.is_none())
            .then(|| prefs::visual(cx).sidebar.panel.as_deref())
            .flatten();
        let (files, panels) = panels::rail_panels(cx);
        let buttons = panels.map(|(panel, icon)| {
            let name = panel.name;
            let command = if name == SESSIONS_PANEL {
                Some(Command::ToggleSessions)
            } else if Some(&name) == files.as_ref() {
                Some(Command::ToggleFiles)
            } else {
                None
            };
            let keys = command.and_then(|command| kit::command_keys(command, cx));
            rail_button(
                ElementId::Name(format!("rail-panel-{name}").into()),
                icon,
                shown == Some(name.as_ref()),
                (name == SESSIONS_PANEL && self.settings.is_some() && self.running_chats(cx) > 0)
                    .then(|| self.session_pulse.clone()),
                panel.title.as_ref(),
                keys.as_deref(),
                cx,
            )
            .on_click(cx.listener(move |this, _, window, cx| this.press_panel(name.as_ref(), window, cx)))
        });
        v_flex().gap_1().items_center().children(buttons)
    }

    fn render_settings_button(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let keys = kit::command_keys(Command::ToggleSettings, cx);
        rail_button(
            "rail-settings",
            Lucide::Settings,
            self.settings.is_some(),
            None,
            "Настройки",
            keys.as_deref(),
            cx,
        )
        .on_click(cx.listener(|this, _, window, cx| this.toggle_settings(window, cx)))
    }
}

/// A button of the rail, marked while what it opens is shown.
fn rail_button(
    id: impl Into<ElementId>,
    icon: Lucide,
    active: bool,
    pulse: Option<Entity<SessionPulse>>,
    title: &str,
    keys: Option<&str>,
    cx: &App,
) -> Button {
    let theme = cx.theme();
    kit::button(id)
        .custom(ButtonCustomVariant::new(cx))
        .accessibility_label(title.to_owned())
        .size_8()
        .p_0()
        .relative()
        .group("rail-selection")
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme.radius)
        .cursor_pointer()
        .child(crate::ui::selection::background(
            active,
            false,
            "rail-selection",
            false,
            cx,
        ))
        .child(match pulse {
            Some(view) => view.into_any_element(),
            None => Icon::new(icon)
                .with_size(gpui_kit::component::Size::Medium)
                .tone(if active {
                    IconTone::Custom(if theme.mode.is_dark() {
                        white()
                    } else {
                        black()
                    })
                } else {
                    IconTone::Muted
                })
                .into_any_element(),
        })
        // The accessible name is the icon-only title, not a duplicate
        // description. Native button focus shares the common hover tooltip.
        .hint_keys("", keys, cx)
}
