#[cfg(all(
    feature = "jemalloc",
    target_os = "linux",
    target_env = "gnu",
    target_arch = "x86_64"
))]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

mod agents;
mod assets;
#[path = "../vendor/proteus-ui/mod.rs"]
mod primitives;
mod api;
mod attention;
mod backend;
mod catalog;
mod connection;
mod context_usage;
mod conversations;
mod declarative;
mod graphics;
mod json_size;
mod launch;
mod navigation;
mod notify;
mod order;
mod owned_child;
mod packages;
mod preferences;
mod recent;
#[cfg(test)]
mod renderer_tests;
mod sessions;
mod settings;
mod shortcuts;
mod startup_trace;
mod terminal;
mod tool_display;
mod transcript;
mod turn_caption;
mod ui;
mod version;
mod visual_config;
#[cfg(test)]
mod window_global_tests;

use gpui_kit::*;
use proteus_diff as diff;
use proteus_tabs as tabs;

use launch::Launch;
use ui::Launcher;

const APP_ID: &str = "dev.proteus.native";

fn main() {
    if version::requested() {
        println!("{}", version::LABEL);
        return;
    }
    startup_trace::mark("process.start");
    let mut launch = match Launch::from_args() {
        Ok(options) => options,
        Err(error) => {
            eprintln!("proteus-native: {error:#}");
            eprintln!(
                "usage: proteus-native [WORKSPACE | --choose-workspace] [--agent proteus|codex] [--config PROFILE | --origin URL --token TOKEN]"
            );
            std::process::exit(2);
        }
    };
    graphics::prepare_environment();
    let preferences = preferences::load();
    if let Ok(preferences) = &preferences {
        launch.restore_workspace(preferences);
    }
    let preparation = ui::Preparation::launch(&launch, preferences.as_ref().ok());

    gpui_kit::application()
        .with_assets(assets::Assets)
        .run(move |cx| {
            startup_trace::mark("application.ready");
            // Register before component initialization or the installed-font inventory:
            // Swash cannot rasterize Fedora's COLRv1-only Noto Color Emoji face.
            cx.text_system()
                .add_fonts(vec![std::borrow::Cow::Borrowed(include_bytes!(
                    "../assets/fonts/noto-color-emoji/NotoColorEmoji.ttf"
                ))])
                .expect("register bundled Noto Color Emoji");
            gpui_kit::init(cx);
            startup_trace::mark("components.ready");
            ui::init(cx, preferences);
            startup_trace::mark("ui.ready");
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let window_options = window_options(cx);
            let opened = gpui_kit::open_window(window_options, cx, move |window, cx| {
                startup_trace::mark("window.create");
                cx.new(|cx| {
                    Launcher::new(
                        launch.workspace,
                        launch.target,
                        launch.agent,
                        preparation,
                        window,
                        cx,
                    )
                })
            });
            cx.spawn(async move |cx| {
                let result = opened.await;
                cx.update(|cx| match result {
                    Ok(_) => cx.activate(true),
                    Err(error) => {
                        eprintln!("proteus-native: could not open window: {error:#}");
                        cx.quit();
                    }
                });
            })
            .detach();
        });
    // Closing a tab only requests actor shutdown. Drain owned PTYs before the
    // process exits, so background jobs also finish after the last window closes.
    terminal::shutdown_all();
}

/// Shared decoration, sizing and frame policy for every application window.
fn window_options(cx: &App) -> WindowOptions {
    // The top bar draws the window controls and moves the window itself.
    let base = gpui_kit::component::TitleBar::window_options();
    WindowOptions {
        app_id: Some(APP_ID.to_owned()),
        titlebar: base.titlebar.map(|titlebar| TitlebarOptions {
            title: Some("Proteus".into()),
            ..titlebar
        }),
        window_decorations: Some(window_decorations()),
        window_bounds: Some(WindowBounds::centered(None, size(px(1180.), px(820.)), cx)),
        // Scrolling does not focus the window on every compositor, and
        // the default ~30 fps cap for inactive windows makes glides
        // and animations under the pointer stutter.
        inactive_frame_interval: None,
        ..base
    }
}

/// niri draws no window frame and sends no tiled state to a client-decorated
/// window, so the client frame there would only add a margin and a
/// full-window shadow that costs integrated graphics as much as the rest of
/// the interface on every frame.
fn window_decorations() -> WindowDecorations {
    let niri = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| {
        desktop
            .split(':')
            .any(|name| name.eq_ignore_ascii_case("niri"))
    });
    if niri {
        WindowDecorations::Server
    } else {
        WindowDecorations::Client
    }
}
