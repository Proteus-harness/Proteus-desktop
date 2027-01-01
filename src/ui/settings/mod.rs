//! Settings screen: the agent profile (`/config/builder`) and client
//! preferences of this device.

mod addons;
mod catalog;
mod client;
pub(in crate::ui) mod configurations;
mod context;
mod disclosures;
mod dismiss;
mod editors;
mod extension;
mod extension_instructions;
mod extensions;
mod fields;
mod fonts;
mod frame;
mod group;
mod hooks;
mod keys;
mod mcp;
mod mcp_editors;
mod mcp_form;
mod mcp_rows;
mod mode_editors;
mod model_editors;
mod models;
mod modes;
mod modules;
mod nav;
mod outbound;
mod packages;
mod params;
mod phone;
mod picker_menu;
mod provider_auth;
mod provider_creation;
mod providers;
pub(in crate::ui) use providers::Picker as ProviderPicker;
mod reveal;
mod save;
mod search;
mod shortcuts;
mod sizes;
mod skills;
mod slots;
mod spot;
mod tabs;
mod tags;
mod tools;
mod widgets;

#[cfg(test)]
mod audit_tests;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::*;
use gpui_kit::*;
use proteus_contracts::app_protocol::config_builder::ConfigBuilderSnapshot;

use crate::ui::kit::{self, WorkspaceSurface as _};

use crate::settings::Draft;
use crate::settings::catalog::{PageId, ToolQuery};
use crate::settings::mcp::mcp_problems;
use editors::Editors;

pub(in crate::ui) use context::SettingsContext;
pub(super) use keys::bind_keys;

const FEEDBACK_TIMEOUT: Duration = Duration::from_secs(4);

pub enum SettingsEvent {
    Saved,
    Close,
    NavigationChanged,
}

enum LoadState {
    Unavailable,
    Loading,
    Failed(SharedString),
    Ready(Box<ConfigBuilderSnapshot>),
}

struct Feedback {
    text: SharedString,
    error: bool,
}

pub struct SettingsView {
    context: SettingsContext,
    chat_models: models::ChatModels,
    state: LoadState,
    /// One profile read is running; an already shown page stays in place.
    reloading: bool,
    addons: addons::AddonsState,
    /// A submitted connection can retain this exact accepted generation across a reload.
    baseline: Rc<Draft>,
    draft: Draft,
    editors: Editors,
    provider_templates: provider_creation::Templates,
    mcp_rows: mcp_rows::Rows,
    provider_creation: Option<provider_creation::Creation>,
    provider_auth: provider_auth::State,
    /// Modules whose parameters are edited as raw JSON.
    json: HashSet<(String, String)>,
    /// Open disclosures by key.
    open: HashSet<String>,
    disclosures: disclosures::Paths,
    saving: bool,
    /// Includes raw editor changes that have no parsed draft value yet.
    edit_revision: u64,
    /// Local sequence of accepted profile snapshots, independent of edits.
    profile_revision: u64,
    feedback: Option<Feedback>,
    feedback_timer: Option<Task<()>>,
    phone_refresh: Option<Task<()>>,
    outbound: outbound::Panel,
    /// A write acknowledgement overlaps newer local edits. Keep the
    /// warning visible through unrelated edits until Save or a reset.
    profile_conflict: Option<SharedString>,
    page: PageId,
    tabs: tabs::Tabs,
    component_switches: modules::Switches,
    provider_switches: modules::Switches,
    /// Scroll positions of the visited pages.
    scrolls: HashMap<PageId, ScrollHandle>,
    focus_reveal: std::rc::Rc<reveal::Owner>,
    /// Settings search and the row its last hit points at.
    search: Entity<InputState>,
    query: String,
    spot: Option<spot::Spot>,
    tool_search: Entity<InputState>,
    tool_query: ToolQuery,
    sizes: sizes::SizeSliders,
    fonts: fonts::Fonts,
    catalogs: catalog::State,
    workspace: WeakEntity<crate::ui::workspace::Workspace>,
    extension_view: extension::SurfaceSlot,
    /// On-demand, synthetic preview; dropped after collapse or navigation.
    extension_preview: extension::SurfaceSlot,
    /// One packaged skill, read only after an explicit settings action.
    extension_instructions: Option<extension_instructions::Instructions>,
    /// Result of the last extension install or removal.
    extension_notice: Option<Feedback>,
    /// Installed extension whose removal waits for confirmation.
    removing: Option<String>,
    /// Command whose new shortcut is being recorded.
    recording: Option<(crate::shortcuts::Command, Subscription)>,
    focus_handle: FocusHandle,
    /// The selected navigation row, a single stop for Tab walked with arrows.
    nav_focus: FocusHandle,
    /// The open page, holding focus between its controls.
    page_focus: FocusHandle,
    _subscriptions: [Subscription; 4],
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl SettingsView {
    pub(in crate::ui) fn new(
        workspace: WeakEntity<crate::ui::workspace::Workspace>,
        context: SettingsContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let tool_search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Поиск по имени или описанию"));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Поиск настроек"));
        let sizes = sizes::SizeSliders::new(window, cx);
        let fonts = fonts::Fonts::new(cx);
        let (catalogs, catalog_changes) = catalog::State::new(window, cx);
        let subscriptions = [
            catalog_changes,
            cx.observe_global_in::<crate::ui::prefs::WindowVisualPreferences>(
                window,
                |this, window, cx| {
                    this.sizes.synchronize(window, cx);
                    cx.notify();
                },
            ),
            cx.subscribe_in(
                &search,
                window,
                |this, state, event, window, cx| match event {
                    InputEvent::Change => {
                        this.query = kit::trimmed_input(state.read(cx));
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        if let Some(hit) = this.search(&this.query, cx).into_iter().next() {
                            this.go_to(&hit.target, window, cx);
                        }
                    }
                    _ => {}
                },
            ),
            cx.subscribe_in(&tool_search, window, |this, state, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let input = state.read(cx);
                    this.tool_query = match input.text().as_str() {
                        Some(text) => ToolQuery::new(text),
                        None => ToolQuery::new(&kit::trimmed_input(input)),
                    };
                    cx.notify();
                }
            }),
        ];
        // Keeps window shortcuts routed while no control inside the screen is focused.
        let focus_handle = cx.focus_handle();
        let nav_focus = cx.focus_handle().tab_stop(true);
        nav_focus.focus(window, cx);
        let page = context.initial_page();
        let mut view = Self {
            context,
            chat_models: models::ChatModels::default(),
            state: LoadState::Loading,
            reloading: false,
            addons: addons::AddonsState::Loading {
                previous: None,
                _request: Task::ready(()),
            },
            baseline: Rc::default(),
            draft: Draft::default(),
            editors: Editors::default(),
            provider_templates: Default::default(),
            mcp_rows: mcp_rows::Rows::default(),
            provider_creation: None,
            provider_auth: provider_auth::State::default(),
            json: HashSet::new(),
            open: HashSet::new(),
            disclosures: disclosures::Paths::default(),
            saving: false,
            edit_revision: 0,
            profile_revision: 0,
            feedback: None,
            feedback_timer: None,
            phone_refresh: None,
            outbound: outbound::Panel::default(),
            profile_conflict: None,
            page,
            tabs: tabs::Tabs::default(),
            component_switches: modules::Switches::default(),
            provider_switches: modules::Switches::default(),
            scrolls: HashMap::new(),
            focus_reveal: Default::default(),
            search,
            query: String::new(),
            spot: None,
            tool_search,
            tool_query: ToolQuery::default(),
            sizes,
            fonts,
            catalogs,
            workspace,
            extension_view: None,
            extension_preview: None,
            extension_instructions: None,
            extension_notice: None,
            removing: None,
            recording: None,
            focus_handle,
            nav_focus,
            page_focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        view.load(cx);
        view
    }

    /// Reads the profile; a shown one stays on screen until the new arrives.
    fn load(&mut self, cx: &mut Context<Self>) {
        if self.reloading {
            return;
        }
        let Some(context::Profile { api, dir }) = self.context.profile.clone() else {
            self.state = LoadState::Unavailable;
            return;
        };
        self.reloading = true;
        if self.snapshot().is_none() {
            self.state = LoadState::Loading;
        }
        let profile_revision = self.profile_revision;
        let edit_revision = self.edit_revision;
        self.load_addons(cx);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { api.config_builder(&dir) })
                .await;
            this.update(cx, |this, cx| {
                this.finish_load(result, profile_revision, edit_revision, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_load(
        &mut self,
        result: anyhow::Result<ConfigBuilderSnapshot>,
        profile_revision: u64,
        edit_revision: u64,
        cx: &mut Context<Self>,
    ) {
        self.reloading = false;
        match result {
            // A newer accepted snapshot supersedes this read, including errors.
            _ if profile_revision != self.profile_revision => {}
            // Raw edits and edit-then-undo also win even when dirty is false.
            Ok(_) if edit_revision != self.edit_revision || self.dirty() => {}
            Ok(snapshot) => self.accept(snapshot),
            Err(error) if self.snapshot().is_some() => self.show_feedback(
                format!("Не удалось перечитать профиль: {error:#}"),
                true,
                cx,
            ),
            Err(error) => self.state = LoadState::Failed(format!("{error:#}").into()),
        }
        // An invalidated first read has no previous page to fall back to.
        // Never leave Tools and the other profile pages spinning without a
        // pending request. Keep newer edits and expose the normal retry action.
        if matches!(self.state, LoadState::Loading) {
            self.state = LoadState::Failed(
                "Профиль изменился во время загрузки. Загрузите список заново.".into(),
            );
        }
        cx.notify();
    }

    /// Accept a profile snapshot without changing newer local editor state.
    fn accept_baseline(&mut self, snapshot: ConfigBuilderSnapshot) {
        self.baseline = Rc::new(Draft::from_snapshot(&snapshot));
        self.state = LoadState::Ready(Box::new(snapshot));
        self.profile_revision = self.profile_revision.wrapping_add(1);
    }

    fn accept(&mut self, snapshot: ConfigBuilderSnapshot) {
        self.profile_conflict = None;
        self.accept_baseline(snapshot);
        self.reset_draft();
    }

    fn snapshot(&self) -> Option<&ConfigBuilderSnapshot> {
        match &self.state {
            LoadState::Ready(snapshot) => Some(snapshot),
            _ => None,
        }
    }

    fn dirty(&self) -> bool {
        self.draft.is_dirty(&self.baseline) || self.editors.has_errors()
    }

    pub(super) fn has_unsaved_changes(&self) -> bool {
        self.dirty() || self.saving || self.catalogs.busy()
    }

    fn can_save(&self) -> bool {
        // An action must always verify the current draft, even after a redraw.
        self.save_allowed(|| self.dirty(), || self.has_errors())
    }

    fn save_allowed(
        &self,
        dirty: impl FnOnce() -> bool,
        has_errors: impl FnOnce() -> bool,
    ) -> bool {
        self.snapshot().is_some_and(|snapshot| snapshot.writable)
            && !self.saving
            && !self.catalogs.busy()
            && dirty()
            && !has_errors()
    }

    /// Text that does not parse, or profile MCP servers that cannot be saved.
    fn has_errors(&self) -> bool {
        self.editors.has_errors()
            || !crate::settings::modes::problems(&self.draft).is_empty()
            || !mcp_problems(&self.draft, self.addons()).is_empty()
            || self.snapshot().is_some_and(|snapshot| {
                !crate::settings::models::model_problems(&self.draft, &self.baseline, snapshot)
                    .is_empty()
            })
    }

    fn draft_revision(&self) -> (u64, u64) {
        (self.profile_revision, self.edit_revision)
    }

    fn is_current_draft(&self, page: &PageId, revision: (u64, u64)) -> bool {
        &self.page == page && self.draft_revision() == revision
    }

    /// A popup can outlive the page, draft or accepted profile that gave
    /// meaning to its choices (including aliases, server indices and IDs).
    fn draft_choice<T: 'static, F>(
        &self,
        cx: &Context<Self>,
        select: F,
    ) -> impl Fn(T, &mut Window, &mut App) + use<T, F>
    where
        F: Fn(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    {
        let view = cx.weak_entity();
        let page = self.page.clone();
        let revision = self.draft_revision();
        move |value, window, cx| {
            let _ = view.update(cx, |this, cx| {
                if this.is_current_draft(&page, revision) {
                    select(this, value, window, cx);
                }
            });
        }
    }

    fn update_draft(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Draft)) {
        change(&mut self.draft);
        self.draft_changed(cx);
    }

    fn draft_changed(&mut self, cx: &mut Context<Self>) {
        self.edit_revision = self.edit_revision.wrapping_add(1);
        self.clear_feedback();
        cx.notify();
    }

    fn discard(&mut self, cx: &mut Context<Self>) {
        self.profile_conflict = None;
        self.reset_draft();
        self.edit_revision = self.edit_revision.wrapping_add(1);
        self.clear_feedback();
        cx.notify();
    }

    fn reset_draft(&mut self) {
        let baseline = self.baseline.as_ref().clone();
        let before = std::mem::replace(&mut self.draft, baseline);
        self.remap_mcp_editors(&before.addons.mcp_servers);
        self.editors = Editors::default();
        self.json.clear();
    }

    pub(super) fn location(&self) -> (Option<String>, PageId) {
        (self.context.chat.clone(), self.page.clone())
    }

    pub(super) fn is_for_chat(&self, chat: Option<&str>) -> bool {
        self.context.chat.as_deref() == chat
    }

    pub(super) fn navigate_to(
        &mut self,
        page: PageId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_page(page, window, cx);
        // Search replaces the page list, so its navigation focus is then
        // unmounted. Keep window shortcuts routed through a visible node.
        window.focus(
            if self.query.is_empty() {
                &self.nav_focus
            } else {
                &self.focus_handle
            },
            cx,
        );
    }

    fn select_page(&mut self, page: PageId, window: &mut Window, cx: &mut Context<Self>) {
        let keep_nav = self.nav_focus.contains_focused(window, cx)
            || self.search.read(cx).focus_handle(cx).is_focused(window);
        // A retained font control must not keep an open popup or focus on
        // the page that navigation is about to unmount.
        self.fonts.close(window, cx);
        if page == PageId::Catalog {
            self.open_catalogs(cx);
            window.focus(&self.catalogs.focus, cx);
        }
        self.set_page(page, cx);
        if matches!(self.page, PageId::Extension(_)) || (self.page != PageId::Catalog && !keep_nav)
        {
            // Адаптировано из Zed: crates/settings_ui/src/settings_ui.rs
            // (pop_sub_page). Navigation hands focus to a surviving page
            // container when a card or old page is about to unmount;
            // leaving its focus behind removes ProteusSettings from the
            // key path. Navigation and its search keep their own focus.
            self.page_focus.focus(window, cx);
        }
    }

    fn set_page(&mut self, page: PageId, cx: &mut Context<Self>) {
        if self.page != page {
            self.extension_instructions = None;
            // The shortcut recorder is only visible on its owning page.
            self.recording = None;
        }
        self.page = page;
        self.phone_refresh = (self.page == PageId::Phone).then(|| self.poll_phone(cx));
        cx.emit(SettingsEvent::NavigationChanged);
        self.removing = None;
        self.spot = None;
        cx.notify();
    }

    /// Toggle this disclosure without keeping the settings view alive.
    fn toggler(key: impl AsRef<str> + 'static, cx: &Context<Self>) -> impl Fn(&mut App) + 'static {
        let view = cx.weak_entity();
        move |cx| {
            let _ = view.update(cx, |this, cx| this.toggle_open(key.as_ref(), cx));
        }
    }

    fn toggle_open(&mut self, key: &str, cx: &mut Context<Self>) {
        let open = !self.open.remove(key);
        if open {
            self.disclosures.reset(key, &mut self.open);
            self.open.insert(key.to_string());
        }
        crate::ui::motion::toggled(reveal_key(key), open, cx);
        cx.notify();
    }

    fn is_open(&self, key: &str) -> bool {
        let open = self.open.contains(key);
        if open {
            self.disclosures.record(key);
        }
        open
    }

    /// Content under the disclosure `key`, animated after `toggle_open`.
    fn reveal(
        &self,
        key: &str,
        cx: &App,
        content: impl FnOnce() -> AnyElement,
    ) -> Option<AnyElement> {
        crate::ui::motion::reveal(reveal_key(key), self.is_open(key), cx, || {
            self.disclosures.nested(key, content)
        })
    }

    /// Client pages have no profile save bar; Catalog routes its own notice.
    fn client_page_profile_error(&self) -> Option<&SharedString> {
        if self.page.is_agent() || self.page == PageId::Catalog {
            return None;
        }
        self.feedback
            .as_ref()
            .filter(|feedback| feedback.error)
            .map(|feedback| &feedback.text)
            .or(self.profile_conflict.as_ref())
    }

    fn clear_feedback(&mut self) {
        self.feedback = None;
        self.feedback_timer = None;
    }

    fn show_feedback(
        &mut self,
        text: impl Into<SharedString>,
        error: bool,
        cx: &mut Context<Self>,
    ) {
        self.feedback = Some(Feedback {
            text: text.into(),
            error,
        });
        self.feedback_timer = (!error).then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(FEEDBACK_TIMEOUT).await;
                this.update(cx, |this, cx| {
                    this.feedback = None;
                    cx.notify();
                })
                .ok();
            })
        });
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.disclosures.retain_open(&self.open);
        self.sync_tabs();
        self.prepare_provider_templates(cx);
        self.prepare_switches(cx);
        self.release_closed_instructions(cx);
        let extension = match &self.page {
            PageId::Extension(id) => super::extensions::find(id),
            _ => None,
        };
        self.sync_extension_surfaces(extension.clone(), window, cx);
        self.prepare_editors(window, cx);
        if !self.scrolls.contains_key(&self.page) {
            self.scrolls
                .insert(self.page.clone(), ScrollHandle::default());
        }
        crate::ui::motion::drive(window, cx);
        let (radius, chrome, panel, background) = (
            cx.theme().radius_lg,
            cx.theme().status_bar,
            cx.theme().sidebar,
            cx.theme().background,
        );
        let screen = h_flex()
            .size_full()
            .bg(panel)
            .key_context(super::SETTINGS_CONTEXT)
            .track_focus(&self.focus_handle);
        self.settings_keys(screen, cx)
            .on_action(
                cx.listener(|this, _: &super::NextSettingsPage, window, cx| {
                    this.step_page(1, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &super::PreviousSettingsPage, window, cx| {
                    this.step_page(-1, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &super::FocusSettingsSearch, window, cx| {
                    crate::ui::search::focus(&this.search, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &super::DismissSettings, window, cx| {
                    this.dismiss(window, cx)
                }),
            )
            .child(self.render_nav(window, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .bg(background)
                    .child(self.disclosures.render(|| {
                        let page = self.render_frame(extension.as_ref(), window, cx);
                        let Some(error) = self.client_page_profile_error() else {
                            return page;
                        };
                        v_flex()
                            .size_full()
                            .child(div().flex_1().min_h_0().child(page))
                            .child(widgets::operation_status(
                                "settings-profile-feedback",
                                Some((error.clone(), true)),
                                false,
                                cx,
                            ))
                            .into_any_element()
                    }))
                    .workspace_surface(radius, panel),
            )
            .workspace_surface(radius, chrome)
    }
}

fn reveal_key(key: &str) -> SharedString {
    format!("settings-{key}").into()
}
