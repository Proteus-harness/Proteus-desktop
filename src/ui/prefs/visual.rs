//! One native window owns its appearance, selection intent and write queue.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{ClientPreferences, persistence};
use crate::preferences::VisualConfigRegistry;
use crate::visual_config::{self, SelectionOrigin, VisualConfig, WindowSelection};
use gpui_kit::*;

#[derive(Clone)]
pub(in crate::ui) struct WindowVisualPreferences {
    pub value: Arc<VisualConfig>,
    pub selection: WindowSelection,
    pub agent_path: Option<PathBuf>,
    pub revision: u64,
    pub problem: Option<String>,
    initialized: bool,
    source_generation: u64,
    pending_manual: Option<PendingManual>,
    write_revision: u64,
    chat_font: Option<SharedString>,
    user_chat_font: Option<SharedString>,
    writer: Option<Rc<persistence::Writer<VisualWrite>>>,
}
impl Global for WindowVisualPreferences {}

impl WindowVisualPreferences {
    /// Advance intent without publishing any unverified selection.
    fn advance_source(&mut self) -> u64 {
        self.source_generation = self.source_generation.wrapping_add(1);
        self.revision = fresh_revision();
        self.source_generation
    }
}

#[derive(Clone, Copy, Default)]
struct PendingManual {
    deferred_agent: bool,
}

/// Tokens identify visual state across native windows and moved surfaces.
/// This is identity metadata only, never a process-global visual preference.
fn fresh_revision() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

struct VisualWrite {
    path: PathBuf,
    value: Arc<VisualConfig>,
    agent: Option<PathBuf>,
}

/// Shutdown-only ownership survives closed windows and replaced file sources.
/// This global never stores preferences, selections, or native window state.
#[derive(Default)]
struct VisualWriters(Vec<persistence::Shutdown<VisualWrite>>);
impl Global for VisualWriters {}

pub(super) fn init(cx: &mut App) {
    let value = VisualConfig::from_preferences(super::current(cx));
    let chat_font = super::super::theme::resolve(value.fonts.chat.as_deref(), cx);
    let user_chat_font = super::super::theme::resolve(value.fonts.user_chat.as_deref(), cx);
    cx.set_global(WindowVisualPreferences {
        value: Arc::new(value),
        selection: WindowSelection::default(),
        agent_path: None,
        revision: 0,
        problem: None,
        initialized: false,
        source_generation: 0,
        pending_manual: None,
        write_revision: 0,
        chat_font,
        user_chat_font,
        writer: None,
    });
    cx.set_global(VisualWriters::default());
    cx.register_window_global::<WindowVisualPreferences>();
    super::super::extensions::register_visual_globals(cx);
    super::appearance::register(cx);
    super::super::motion::register_window_globals(cx);
    if cx.has_global::<gpui_kit::component::Theme>() {
        cx.register_window_global::<gpui_kit::component::Theme>();
    }
    if cx.has_global::<gpui_kit::base::Theme>() {
        cx.register_window_global::<gpui_kit::base::Theme>();
    }
    if cx.has_global::<gpui_kit::base::TextViewDefaults>() {
        cx.register_window_global::<gpui_kit::base::TextViewDefaults>();
    }
    cx.on_app_quit(|cx| {
        let pending = std::mem::take(&mut cx.global_mut::<VisualWriters>().0);
        for shutdown in &pending {
            shutdown.begin();
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        for shutdown in pending {
            shutdown.wait(deadline.saturating_duration_since(std::time::Instant::now()));
        }
        async {}
    })
    .detach();
}

pub(super) fn update_application_default(value: &crate::preferences::Preferences, cx: &mut App) {
    let value = Arc::new(VisualConfig::from_preferences(value));
    let chat_font = super::super::theme::resolve(value.fonts.chat.as_deref(), cx);
    let user_chat_font = super::super::theme::resolve(value.fonts.user_chat.as_deref(), cx);
    let state = cx.global_mut::<WindowVisualPreferences>();
    state.value = value;
    state.chat_font = chat_font;
    state.user_chat_font = user_chat_font;
    state.revision = fresh_revision();
}

pub(in crate::ui) fn current(cx: &App) -> &VisualConfig {
    &cx.global::<WindowVisualPreferences>().value
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::ui) struct VisualIntent {
    source: u64,
    revision: u64,
}

pub(in crate::ui) fn intent(cx: &App) -> VisualIntent {
    let state = cx.global::<WindowVisualPreferences>();
    VisualIntent {
        source: state.source_generation,
        revision: state.revision,
    }
}

pub(in crate::ui) fn select_if_current(
    expected: VisualIntent,
    path: PathBuf,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    if intent(cx) != expected {
        return false;
    }
    select(path, window, cx);
    true
}

pub(in crate::ui) fn revision(cx: &App) -> u64 {
    cx.global::<WindowVisualPreferences>().revision
}

pub(in crate::ui) fn chat_font(cx: &App) -> Option<SharedString> {
    cx.global::<WindowVisualPreferences>().chat_font.clone()
}

pub(in crate::ui) fn user_chat_font(cx: &App) -> Option<SharedString> {
    cx.global::<WindowVisualPreferences>()
        .user_chat_font
        .clone()
}

pub(in crate::ui) fn snapshot(cx: &App) -> WindowVisualPreferences {
    let mut snapshot = cx.global::<WindowVisualPreferences>().clone();
    snapshot.writer = None;
    snapshot.pending_manual = None;
    snapshot
}

/// Detached windows start with the source's values, then evolve independently.
pub(in crate::ui) fn inherit(mut snapshot: WindowVisualPreferences, cx: &mut App) {
    snapshot.writer = None;
    snapshot.initialized = true;
    snapshot.pending_manual = None;
    snapshot.advance_source();
    cx.set_global(snapshot);
    apply(cx);
}

fn registry(cx: &App) -> VisualConfigRegistry {
    let mut registry = super::current(cx).visual_configs.clone();
    // Headless in-memory contexts must not inspect the user's default file.
    if !cx.global::<ClientPreferences>().persistent {
        return registry;
    }
    if registry.default_config.is_none() {
        if let Some(path) =
            crate::preferences::config_dir().map(|root| root.join("desktop/default.json"))
        {
            if path.is_file() {
                registry.default_config = Some(path);
            }
        }
    }
    registry
}

pub(in crate::ui) fn initialize(window: &mut Window, cx: &mut App) {
    if cx.global::<WindowVisualPreferences>().initialized {
        return;
    }
    {
        let state = cx.global_mut::<WindowVisualPreferences>();
        state.initialized = true;
        state.revision = fresh_revision();
    }
    apply(cx);
    let registry = registry(cx);
    match registry.resolve(None) {
        Ok(selection) => load_selection(selection, window, cx),
        Err(error) => report(format!("Визуальный конфиг: {error:#}"), cx),
    }
}

pub(in crate::ui) fn set_agent(path: &Path, window: &mut Window, cx: &mut App) {
    let path = match path.canonicalize() {
        Ok(path) => path,
        Err(_) => return,
    };
    let state = cx.global_mut::<WindowVisualPreferences>();
    if state.agent_path.as_ref() == Some(&path) {
        return;
    }
    state.agent_path = Some(path);
    if let Some(pending) = &mut state.pending_manual {
        pending.deferred_agent = true;
        return;
    }
    follow_agent_binding(window, cx);
}

fn follow_agent_binding(window: &mut Window, cx: &mut App) {
    let state = cx.global::<WindowVisualPreferences>();
    let mut selection = state.selection.clone();
    match selection.apply_agent_binding(&registry(cx), state.agent_path.as_deref()) {
        Ok(true) => load_selection(selection, window, cx),
        Ok(false) => {}
        Err(error) => report(format!("Привязка визуального конфига: {error:#}"), cx),
    }
}

pub(in crate::ui) fn reset_auto(window: &mut Window, cx: &mut App) {
    let agent = cx.global::<WindowVisualPreferences>().agent_path.clone();
    match registry(cx).resolve(agent.as_deref()) {
        Ok(selection) => load_selection(selection, window, cx),
        Err(error) => {
            let state = cx.global_mut::<WindowVisualPreferences>();
            state.pending_manual = None;
            state.advance_source();
            report(format!("Визуальная привязка не применена: {error:#}"), cx);
        }
    }
}

pub(in crate::ui) fn reset_default(window: &mut Window, cx: &mut App) {
    let selection = WindowSelection {
        path: registry(cx).default_config,
        origin: SelectionOrigin::Manual,
    };
    load_selection(selection, window, cx);
}

pub(in crate::ui) fn select(path: PathBuf, window: &mut Window, cx: &mut App) {
    load_selection(
        WindowSelection {
            path: Some(path),
            origin: SelectionOrigin::Manual,
        },
        window,
        cx,
    );
}

fn load_selection(selection: WindowSelection, window: &mut Window, cx: &mut App) {
    let state = cx.global_mut::<WindowVisualPreferences>();
    let manual = selection.origin == SelectionOrigin::Manual;
    // A newer file choice supersedes the old read but inherits any automatic
    // agent selection already deferred behind the user's choice.
    state.pending_manual = manual.then(|| state.pending_manual.unwrap_or_default());
    let generation = state.advance_source();
    let agent = state.agent_path.clone();
    let builtin = selection
        .path
        .is_none()
        .then(|| VisualConfig::from_preferences(super::current(cx)));
    let handle = window.window_handle();
    let load = cx.background_executor().spawn(async move {
        let value = match &selection.path {
            Some(path) => visual_config::load(path, agent.as_deref()),
            None => Ok(builtin.expect("captured built-in selection")),
        };
        (selection, agent, value)
    });
    cx.spawn(async move |cx| {
        let (selection, agent, loaded) = load.await;
        let _ = handle.update(cx, |_, window, cx| {
            let state = cx.global_mut::<WindowVisualPreferences>();
            // The current automatic source may already be installed. In
            // that case switching back schedules no newer read, but a read
            // started for the previous agent still cannot publish.
            if state.source_generation != generation || (!manual && state.agent_path != agent) {
                return;
            }
            if manual && state.agent_path != agent {
                // Recheck the same file against the current agent before
                // committing. The older request checked a different owner.
                load_selection(selection, window, cx);
                return;
            }
            let pending = state.pending_manual.take();
            match loaded {
                Ok(value) => install(selection, value, window, cx),
                Err(error) => {
                    if pending.is_some_and(|pending| pending.deferred_agent) {
                        follow_agent_binding(window, cx);
                    }
                    report(format!("Визуальный конфиг не применён: {error:#}"), cx);
                }
            }
        });
    })
    .detach();
}

fn install(selection: WindowSelection, value: VisualConfig, _window: &mut Window, cx: &mut App) {
    let state = cx.global_mut::<WindowVisualPreferences>();
    state.selection = selection;
    state.value = Arc::new(value);
    state.revision = fresh_revision();
    state.problem = None;
    state.writer = None;
    apply(cx);
}

pub(in crate::ui) fn update(cx: &mut App, change: impl FnOnce(&mut VisualConfig)) {
    if let Err(error) = edit(cx, Validate::Changed, change) {
        report(format!("Визуальный конфиг: {error:#}"), cx);
    }
}

enum Validate {
    Changed,
    /// A package request checks the entire document even if its values match.
    Always,
}

fn edit(
    cx: &mut App,
    validate: Validate,
    change: impl FnOnce(&mut VisualConfig),
) -> anyhow::Result<()> {
    let previous = current(cx);
    let mut value = previous.clone();
    change(&mut value);
    let changed = value != *previous;
    if changed || matches!(validate, Validate::Always) {
        value.validate()?;
    }
    if !changed {
        return Ok(());
    }
    let state = cx.global_mut::<WindowVisualPreferences>();
    state.value = Arc::new(value);
    state.selection.origin = SelectionOrigin::Manual;
    state.pending_manual = None;
    state.advance_source();
    apply(cx);
    persist(cx);
    Ok(())
}

fn apply(cx: &mut App) {
    let value = cx.global::<WindowVisualPreferences>().value.clone();
    let chat_font = super::super::theme::resolve(value.fonts.chat.as_deref(), cx);
    let user_chat_font = super::super::theme::resolve(value.fonts.user_chat.as_deref(), cx);
    let state = cx.global_mut::<WindowVisualPreferences>();
    state.chat_font = chat_font;
    state.user_chat_font = user_chat_font;
    super::super::extensions::bump_visual_render_generation(cx);
    super::apply_theme(
        value.theme,
        &value.themes,
        value.fonts.interface.as_deref(),
        value.view,
        cx,
    );
    super::apply_motion(value.motion, cx);
    // Notify dependent chats/renderers only with their explicit owner window.
    cx.refresh_windows();
}

fn persist(cx: &mut App) {
    if !cx.global::<ClientPreferences>().persistent {
        return;
    }
    let state = cx.global::<WindowVisualPreferences>();
    let promote = state.selection.path.is_none();
    let path =
        match state.selection.path.clone().or_else(|| {
            crate::preferences::config_dir().map(|path| path.join("desktop/default.json"))
        }) {
            Some(path) => path,
            None => return report("Папка визуальных конфигов недоступна".into(), cx),
        };
    let handle = match cx.current_execution_window_id().and_then(|id| {
        cx.windows()
            .into_iter()
            .find(|handle| handle.window_id() == id)
    }) {
        Some(handle) => handle,
        None => {
            return report(
                "Нет владельца окна для сохранения визуального конфига".into(),
                cx,
            );
        }
    };
    if state.writer.is_none() {
        let created = persistence::Writer::new(|write: &VisualWrite| {
            if let Some(parent) = write.path.parent() {
                std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            visual_config::save(&write.path, &write.value, write.agent.as_deref())
                .map(|_| ())
                .map_err(|error| format!("{error:#}"))
        });
        let (writer, receiver) = match created {
            Ok(pair) => pair,
            Err(error) => {
                return report(
                    format!("Не удалось сохранять визуальный конфиг: {error}"),
                    cx,
                );
            }
        };
        let shutdown = writer.shutdown_handle();
        let registry = cx.global_mut::<VisualWriters>();
        registry.0.retain(|pending| !pending.is_finished());
        registry.0.push(shutdown);
        let writer = Rc::new(writer);
        let identity = Rc::as_ptr(&writer) as usize;
        cx.global_mut::<WindowVisualPreferences>().writer = Some(writer);
        let promoted_path = path.clone();
        cx.spawn(async move |cx| {
            while receiver.recv().await.is_ok() {
                if handle
                    .update(cx, |_, _, cx| {
                        let state = cx.global::<WindowVisualPreferences>();
                        if !state
                            .writer
                            .as_ref()
                            .is_some_and(|writer| Rc::as_ptr(writer) as usize == identity)
                        {
                            return;
                        }
                        let Some(completion) =
                            state.writer.as_ref().and_then(|writer| writer.completion())
                        else {
                            return;
                        };
                        if completion.result.is_ok() && promote {
                            cx.global_mut::<WindowVisualPreferences>().selection.path =
                                Some(promoted_path.clone());
                            super::update(cx, |prefs| {
                                if prefs.visual_configs.default_config.is_none() {
                                    prefs.visual_configs.default_config =
                                        Some(promoted_path.clone());
                                }
                            });
                        }
                        if let Some(problem) = completion
                            .problem_for(cx.global::<WindowVisualPreferences>().write_revision)
                        {
                            cx.global_mut::<WindowVisualPreferences>().problem = problem;
                            cx.refresh_windows();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }
    let state = cx.global::<WindowVisualPreferences>();
    let write = Arc::new(VisualWrite {
        path,
        value: Arc::clone(&state.value),
        agent: state.agent_path.clone(),
    });
    match state.writer.as_ref().unwrap().submit(write) {
        Ok(revision) => cx.global_mut::<WindowVisualPreferences>().write_revision = revision,
        Err(error) => report(error.into(), cx),
    }
}

pub(in crate::ui) fn report(message: String, cx: &mut App) {
    cx.global_mut::<WindowVisualPreferences>().problem = Some(message);
    cx.refresh_windows();
}

pub(in crate::ui) fn package_update(
    package: &str,
    expected_revision: u64,
    values: serde_json::Map<String, serde_json::Value>,
    cx: &mut App,
) -> Result<u64, String> {
    if revision(cx) != expected_revision {
        return Err("Визуальная конфигурация уже изменилась".into());
    }
    if package.is_empty()
        || !package
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Err("Некорректный пакет визуальных настроек".into());
    }
    edit(cx, Validate::Always, |config| {
        config
            .package_visual_settings
            .insert(package.into(), values);
    })
    .map_err(|error| format!("{error:#}"))?;
    Ok(revision(cx))
}
