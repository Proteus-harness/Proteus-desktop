//! Client preferences stored on this device, independent of agent profiles.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufWriter, Write as _};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow};
use serde::{Deserialize, Serialize};

pub use crate::declarative::badge_place::BadgePlace;
use crate::recent::RecentWorkspaces;
use crate::sessions::SessionMarks;
use crate::shortcuts::Shortcuts;
use crate::tabs::ChatSpaces;
#[cfg(test)]
use crate::tabs::TabLayout;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    System,
    #[default]
    Dark,
    Light,
}

pub const DEFAULT_DARK_THEME: &str = "Proteus Graphite";
pub const DEFAULT_LIGHT_THEME: &str = "Proteus Light";

/// Colour theme for each appearance, by theme name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeNames {
    pub dark: String,
    pub light: String,
}

impl Default for ThemeNames {
    fn default() -> Self {
        Self {
            dark: DEFAULT_DARK_THEME.to_owned(),
            light: DEFAULT_LIGHT_THEME.to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MotionPreference {
    #[default]
    Full,
    Reduced,
    Off,
}

/// When a caption's full title appears in its hover tooltip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitleHint {
    #[default]
    Clipped,
    Always,
    Never,
}

impl TitleHint {
    pub const fn shows(self, clipped: bool) -> bool {
        match self {
            Self::Clipped => clipped,
            Self::Always => true,
            Self::Never => false,
        }
    }
}

/// Delay before showing a tooltip after its trigger is entered, in ms.
pub const HINT_SHOW_DELAY: RangeInclusive<u16> = 0..=1000;

/// Appearance and timing of tooltips in a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Hints {
    pub show_delay_ms: u16,
    pub title: TitleHint,
    pub description: bool,
    pub shortcut: bool,
}

impl Default for Hints {
    fn default() -> Self {
        Self {
            show_delay_ms: 120,
            title: TitleHint::Clipped,
            description: true,
            shortcut: true,
        }
    }
}

impl Hints {
    pub(crate) fn validate(&self) -> Result<()> {
        if !HINT_SHOW_DELAY.contains(&self.show_delay_ms) {
            return Err(anyhow!(
                "show_delay_ms {} is outside {HINT_SHOW_DELAY:?}",
                self.show_delay_ms
            ));
        }
        Ok(())
    }
}

/// How single-line captions indicate that their text does not fit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LabelTruncation {
    #[default]
    Fade,
    Ellipsis,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendMode {
    #[default]
    Enter,
    CtrlEnter,
}

/// System notifications about chats while the window is in the background.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Notifications {
    #[default]
    Background,
    Off,
}

/// A file format revision, independent of the application version. Unmarked
/// files already use the same shape. Never carry an arbitrary revision forward.
const PREFERENCES_SCHEMA_VERSION: u64 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
struct PreferencesVersion;

impl From<PreferencesVersion> for u64 {
    fn from(_: PreferencesVersion) -> Self {
        PREFERENCES_SCHEMA_VERSION
    }
}

impl TryFrom<u64> for PreferencesVersion {
    type Error = String;

    fn try_from(version: u64) -> Result<Self, Self::Error> {
        if version != PREFERENCES_SCHEMA_VERSION {
            return Err(format!(
                "Неподдерживаемая schema_version {version}, ожидается {PREFERENCES_SCHEMA_VERSION}"
            ));
        }
        Ok(Self)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preferences {
    schema_version: PreferencesVersion,
    // Accept older device files without letting a past experiment select a driver.
    #[serde(skip_serializing)]
    pub preferred_agent: crate::conversations::AgentKind,
    pub codex_selection: crate::conversations::CodexSelections,
    pub theme: ThemePreference,
    pub themes: ThemeNames,
    pub fonts: FontPreferences,
    pub motion: MotionPreference,
    pub hints: Hints,
    pub label_truncation: LabelTruncation,
    pub send: SendMode,
    pub notifications: Notifications,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub show_frame_meter: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub show_memory_meter: bool,
    pub view: ViewPreferences,
    pub extensions: ExtensionPreferences,
    pub catalogs: crate::catalog::Preferences,
    pub sidebar: SidebarPreferences,
    pub tabs: ChatSpaces,
    pub tabs_workspace: Option<TabWorkspace>,
    pub sessions: SessionMarks,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub pinned_projects: BTreeSet<PathBuf>,
    /// Folds in the regular session list, keyed by full workspace path.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub collapsed_projects: BTreeSet<PathBuf>,
    /// Manual folder ranks. Pin membership always takes precedence.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub project_order: BTreeMap<PathBuf, usize>,
    pub recent: RecentWorkspaces,
    pub shortcuts: Shortcuts,
    pub visual_configs: VisualConfigRegistry,
}

/// Stored associations from agent profiles to visual documents.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VisualConfigRegistry {
    pub default_config: Option<PathBuf>,
    pub bindings: BTreeMap<PathBuf, PathBuf>,
}

impl VisualConfigRegistry {
    /// Missing files are reported when selected. Persisted metadata is still
    /// readable while a removable drive or an agent project is unavailable.
    fn validate(&self) -> Result<()> {
        for path in self
            .default_config
            .iter()
            .chain(self.bindings.keys())
            .chain(self.bindings.values())
        {
            if !path.is_absolute() {
                anyhow::bail!(
                    "visual config registry paths must be absolute: {}",
                    path.display()
                );
            }
        }
        Ok(())
    }
}

/// The server namespace a saved layout belongs to. Attached connections are
/// deliberately transient: their credentials and origins are never persisted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TabWorkspace {
    pub workspace: PathBuf,
    pub profile: Option<String>,
}

impl TabWorkspace {
    pub fn new(workspace: &Path, target: &crate::launch::Target) -> Option<Self> {
        let crate::launch::Target::Spawn { profile } = target else {
            return None;
        };
        Some(Self {
            workspace: workspace.canonicalize().ok()?,
            profile: profile.clone(),
        })
    }
}

impl Preferences {
    /// Only after a confirmed deletion, not when a catalog omits a row.
    pub(crate) fn forget_deleted_session(&mut self, key: &crate::tabs::ChatKey) {
        self.sessions.forget(key);
        if let crate::tabs::ChatKey::Codex(thread) = key {
            self.codex_selection.forget(thread);
        }
    }

    /// Unowned or differently scoped tabs cannot be rehosted into this folder.
    #[cfg(test)]
    pub fn tabs_for(&self, workspace: &Path, target: &crate::launch::Target) -> TabLayout {
        self.spaces_for(workspace, target).active_layout().clone()
    }

    /// Restore all independent chat areas only in their saved server namespace.
    pub fn spaces_for(&self, workspace: &Path, target: &crate::launch::Target) -> ChatSpaces {
        self.saved_spaces_for(workspace, target)
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn saved_spaces_for(
        &self,
        workspace: &Path,
        target: &crate::launch::Target,
    ) -> Option<&ChatSpaces> {
        let owner = TabWorkspace::new(workspace, target);
        (owner.is_some() && owner == self.tabs_workspace).then_some(&self.tabs)
    }
}

// A setting's reset button must compare and restore the same field and default.
// Compare palette names by reference; own them only when the user resets one.
macro_rules! device_settings {
    ($($name:ident => $($field:ident).+ = $default:expr),+ $(,)?) => {
        /// One device-local setting. Reset restores its default or inherited value;
        /// unrelated preferences and workspace state are never touched.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Preference {
            $($name),+
        }

        impl Preference {
            pub fn is_default(self, prefs: &Preferences) -> bool {
                match self {
                    $(Self::$name => prefs.$($field).+ == $default),+
                }
            }

            pub fn reset(self, prefs: &mut Preferences) {
                match self {
                    $(Self::$name => prefs.$($field).+ = ($default).into()),+
                }
            }
        }
    };
}

device_settings! {
    Theme => theme = ThemePreference::default(),
    DarkPalette => themes.dark = DEFAULT_DARK_THEME,
    LightPalette => themes.light = DEFAULT_LIGHT_THEME,
    InterfaceFont => fonts.interface = None,
    InterfaceText => view.interface_text = ViewPreferences::default().interface_text,
    Scale => view.scale = ViewPreferences::default().scale,
    SurfaceRadius => view.surface_radius = ViewPreferences::default().surface_radius,
    Motion => motion = MotionPreference::default(),
    FrameMeter => show_frame_meter = false,
    MemoryMeter => show_memory_meter = false,
    HintDelay => hints.show_delay_ms = Hints::default().show_delay_ms,
    HintTitle => hints.title = Hints::default().title,
    HintDescription => hints.description = Hints::default().description,
    HintShortcut => hints.shortcut = Hints::default().shortcut,
    LabelTruncation => label_truncation = LabelTruncation::default(),
    Send => send = SendMode::default(),
    ChatFont => fonts.chat = None,
    UserChatFont => fonts.user_chat = None,
    ChatText => view.chat_text = ViewPreferences::default().chat_text,
    ChatWidth => view.chat_width = ViewPreferences::default().chat_width,
    SettingsWidth => view.settings_width = ViewPreferences::default().settings_width,
    CompactTools => view.compact_tools = ViewPreferences::default().compact_tools,
    TurnMarkers => view.turn_markers = ViewPreferences::default().turn_markers,
    Autoscroll => view.autoscroll = ViewPreferences::default().autoscroll,
    TurnTime => view.turn_time = ViewPreferences::default().turn_time,
    TurnModel => view.turn_model = ViewPreferences::default().turn_model,
    TurnTps => view.turn_tps = ViewPreferences::default().turn_tps,
    TurnCache => view.turn_cache = false,
    TurnInput => view.turn_input = false,
    TurnOutput => view.turn_output = false,
    TurnInfoAlways => view.turn_info_always = ViewPreferences::default().turn_info_always,
    Notifications => notifications = Notifications::default(),
}

/// Optional installed families; `None` inherits the theme/interface family.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FontPreferences {
    pub interface: Option<String>,
    pub chat: Option<String>,
    /// Sent messages and composer; absent inherits the agent chat family.
    pub user_chat: Option<String>,
}

impl FontPreferences {
    pub(crate) fn validate(&self) -> Result<()> {
        for (field, family) in [
            ("interface", &self.interface),
            ("chat", &self.chat),
            ("user_chat", &self.user_chat),
        ] {
            if let Some(family) = family
                && (family.is_empty()
                    || family.len() > 256
                    || family.trim() != family
                    || family.chars().any(char::is_control))
            {
                return Err(anyhow!("invalid {field} font family"));
            }
        }
        Ok(())
    }
}

/// Interface scale steps in percent, for the menu and Ctrl+=/Ctrl+-.
pub const SCALES: [u16; 9] = [75, 80, 90, 100, 110, 125, 150, 175, 200];
/// Base size of interface text and its surrounding controls, px at 100%.
pub const INTERFACE_TEXT: RangeInclusive<u16> = 12..=22;
pub const DEFAULT_INTERFACE_TEXT: u16 = 16;
/// Text size of chat messages and the composer, px at 100%.
pub const CHAT_TEXT: RangeInclusive<u16> = 12..=22;
/// Widest conversation column, px at 100%.
pub const CHAT_WIDTH: RangeInclusive<u16> = 420..=1600;
/// Maximum settings content width, px at 100%.
pub const SETTINGS_WIDTH: RangeInclusive<u16> = 420..=1600;
/// Radius of large surfaces, px at 100%.
pub const SURFACE_RADIUS: RangeInclusive<u16> = 0..=32;

pub use crate::turn_caption::TurnField;

/// Window layout and conversation presentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ViewPreferences {
    /// Interface scale in percent, one of [`SCALES`].
    pub scale: u16,
    pub interface_text: u16,
    pub chat_text: u16,
    pub chat_width: u16,
    pub settings_width: u16,
    /// Radius of large surfaces, px at 100%.
    pub surface_radius: u16,
    /// Fold runs of tool calls into one row.
    pub compact_tools: bool,
    /// The left-hand navigation strip; hiding it does not clear bookmarks.
    #[serde(skip_serializing_if = "turn_markers_default")]
    pub turn_markers: bool,
    /// Follow a streaming answer to the end of the chat.
    pub autoscroll: bool,
    /// Show when the assistant turn completed.
    pub turn_time: bool,
    /// Show the model reported for the assistant turn.
    pub turn_model: bool,
    /// Show the reported average generation rate in tokens per second.
    pub turn_tps: bool,
    pub turn_input: bool,
    pub turn_output: bool,
    pub turn_cache: bool,
    pub turn_order: [TurnField; 6],
    /// Show enabled assistant turn metadata without hovering.
    pub turn_info_always: bool,
}

fn turn_markers_default(value: &bool) -> bool {
    *value
}

impl Default for ViewPreferences {
    fn default() -> Self {
        Self {
            scale: 100,
            interface_text: DEFAULT_INTERFACE_TEXT,
            chat_text: 16,
            chat_width: 820,
            settings_width: 720,
            surface_radius: 16,
            compact_tools: true,
            turn_markers: true,
            autoscroll: true,
            turn_time: true,
            turn_model: true,
            turn_tps: true,
            turn_input: false,
            turn_output: false,
            turn_cache: false,
            turn_order: TurnField::DEFAULT,
            turn_info_always: false,
        }
    }
}

impl ViewPreferences {
    pub fn scale_factor(&self) -> f32 {
        f32::from(self.scale) / 100.
    }

    /// Moves the scale `steps` positions along [`SCALES`]; 0 resets it.
    pub fn zoom(&mut self, steps: i32) {
        if steps == 0 {
            self.scale = Self::default().scale;
            return;
        }
        let at = SCALES
            .iter()
            .position(|scale| *scale >= self.scale)
            .unwrap_or(SCALES.len() - 1) as i32;
        let to = (at + steps).clamp(0, SCALES.len() as i32 - 1);
        self.scale = SCALES[to as usize];
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if !TurnField::DEFAULT
            .iter()
            .all(|field| self.turn_order.contains(field))
        {
            return Err(anyhow!("duplicate fields in turn_order"));
        }
        if !SCALES.contains(&self.scale) {
            return Err(anyhow!("scale {} is not one of {SCALES:?}", self.scale));
        }
        for (field, value, range) in [
            ("interface_text", self.interface_text, INTERFACE_TEXT),
            ("chat_text", self.chat_text, CHAT_TEXT),
            ("chat_width", self.chat_width, CHAT_WIDTH),
            ("settings_width", self.settings_width, SETTINGS_WIDTH),
            ("surface_radius", self.surface_radius, SURFACE_RADIUS),
        ] {
            if !range.contains(&value) {
                return Err(anyhow!("{field} {value} is outside {range:?}"));
            }
        }
        Ok(())
    }
}

/// Panel of the session list; other panels are named by their extension.
pub const SESSIONS_PANEL: &str = "sessions";
/// Width of the side panel, px at 100%.
pub const SIDEBAR_WIDTH: RangeInclusive<f32> = 180.0..=640.0;

/// The side panel between the rail and the tabs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SidebarPreferences {
    /// Panel shown: [`SESSIONS_PANEL`] or an extension id; none while the
    /// side panel is closed.
    pub panel: Option<String>,
    pub width: f32,
}

impl Default for SidebarPreferences {
    fn default() -> Self {
        Self {
            panel: Some(SESSIONS_PANEL.to_owned()),
            width: 264.,
        }
    }
}

impl SidebarPreferences {
    pub(crate) fn validate(&self) -> Result<()> {
        if !SIDEBAR_WIDTH.contains(&self.width) {
            return Err(anyhow!("width {} is outside {SIDEBAR_WIDTH:?}", self.width));
        }
        Ok(())
    }
}

/// Which client extensions are on, and where their icons are.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExtensionPreferences {
    /// Extension order in the settings list and their pages.
    pub order: Vec<String>,
    pub disabled: Vec<String>,
    /// Icon places chosen by the user; others use the extension default.
    pub badges: BTreeMap<String, BadgePlace>,
    pub badge_order: Vec<String>,
    /// Icons fixed in place: they cannot be dragged.
    pub pinned: Vec<String>,
}

impl ExtensionPreferences {
    pub fn is_enabled(&self, id: &str) -> bool {
        !self.disabled.iter().any(|disabled| disabled == id)
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) {
        self.disabled.retain(|disabled| disabled != id);
        if !enabled {
            self.disabled.push(id.to_string());
        }
    }

    /// Moves an extension in front of `before` or to the end of the list.
    pub fn move_extension(&mut self, known: &[&str], id: &str, before: Option<&str>) {
        move_before(&mut self.order, known, id, before);
    }

    /// Drops everything remembered about a removed extension.
    pub fn forget(&mut self, id: &str) {
        for list in [
            &mut self.order,
            &mut self.disabled,
            &mut self.badge_order,
            &mut self.pinned,
        ] {
            list.retain(|item| item != id);
        }
        self.badges.remove(id);
    }

    pub fn badge_place(&self, id: &str, default: BadgePlace) -> BadgePlace {
        self.badges.get(id).copied().unwrap_or(default)
    }

    pub fn set_badge_place(&mut self, id: &str, place: BadgePlace) {
        self.badges.insert(id.to_string(), place);
    }

    /// Puts an icon into `place`, in front of `before` or at its end.
    pub fn move_badge(
        &mut self,
        known: &[&str],
        id: &str,
        place: BadgePlace,
        before: Option<&str>,
    ) {
        self.set_badge_place(id, place);
        move_before(&mut self.badge_order, known, id, before);
    }

    pub fn is_pinned(&self, id: &str) -> bool {
        self.pinned.iter().any(|pinned| pinned == id)
    }

    pub fn set_pinned(&mut self, id: &str, pinned: bool) {
        self.pinned.retain(|item| item != id);
        if pinned {
            self.pinned.push(id.to_string());
        }
    }
}

fn move_before(saved: &mut Vec<String>, known: &[&str], id: &str, before: Option<&str>) {
    if before == Some(id) || !known.contains(&id) {
        return;
    }
    let mut items = crate::order::saved_then_rest(saved, known.iter().copied(), |id| id, Some);
    // A saved preference drop with a stale target has always meant append.
    let before = before.filter(|target| known.contains(target));
    crate::order::move_before(&mut items, &id, before.as_ref());
    // Persist the current catalogue even when the position did not change.
    *saved = items.into_iter().map(str::to_string).collect();
}

/// Directory of the client's files on this device.
pub fn config_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join(crate::APP_ID))
}

fn path() -> Option<PathBuf> {
    Some(config_dir()?.join("preferences.json"))
}

/// Broken settings are moved aside. Unsupported file formats stay in place.
pub fn load() -> Result<Preferences> {
    let Some(path) = path() else {
        return Ok(Preferences::default());
    };
    load_at(&path)
}

fn read_existing(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
    }
}

/// Skip the settings payload. Even when its fields are unknown to this build,
/// an unsupported revision is never treated as a corrupt preferences file.
fn check_schema(text: &str, path: &Path) -> Result<()> {
    #[derive(Deserialize)]
    struct Header {
        #[serde(default, rename = "schema_version")]
        _version: PreferencesVersion,
    }
    serde_json::from_str::<Header>(text).with_context(|| {
        format!(
            "Не удалось проверить schema_version настроек в {}. Файл оставлен без изменений",
            path.display()
        )
    })?;
    Ok(())
}

fn load_at(path: &Path) -> Result<Preferences> {
    let Some(text) = read_existing(path)? else {
        return Ok(Preferences::default());
    };
    match parse(&text, path) {
        Ok(preferences) => Ok(preferences),
        Err(error) => {
            // Retain the existing recovery path for malformed JSON.
            if serde_json::from_str::<serde::de::IgnoredAny>(&text).is_ok() {
                check_schema(&text, path)?;
            }
            Err(match set_aside(path) {
                Ok(kept) => error.context(format!("the file was moved to {}", kept.display())),
                Err(_) => error,
            })
        }
    }
}

fn parse(text: &str, path: &Path) -> Result<Preferences> {
    let preferences: Preferences = serde_json::from_str(text)
        .with_context(|| format!("invalid preferences in {}", path.display()))?;
    preferences
        .tabs
        .validate()
        .map_err(|error| anyhow!("invalid tab layout in {}: {error}", path.display()))?;
    preferences
        .view
        .validate()
        .with_context(|| format!("invalid view sizes in {}", path.display()))?;
    preferences
        .hints
        .validate()
        .with_context(|| format!("invalid tooltip settings in {}", path.display()))?;
    preferences
        .fonts
        .validate()
        .with_context(|| format!("invalid fonts in {}", path.display()))?;
    preferences
        .sidebar
        .validate()
        .with_context(|| format!("invalid side panel in {}", path.display()))?;
    preferences
        .shortcuts
        .validate()
        .with_context(|| format!("invalid shortcuts in {}", path.display()))?;
    preferences.visual_configs.validate()?;
    Ok(preferences)
}

fn set_aside(path: &Path) -> std::io::Result<PathBuf> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let kept = path.with_extension(format!("json.broken-{stamp}"));
    fs::rename(path, &kept)?;
    Ok(kept)
}

/// Independent Desktop processes can share a settings directory. Serialize
/// read/merge/replace on a stable sibling, never on the inode being replaced.
/// This is called on the background writer only.
pub fn save_changes(before: &Preferences, after: &Preferences) -> Result<()> {
    let path = path().context("no HOME or XDG_CONFIG_HOME for preferences")?;
    save_changes_at(before, after, &path)
}

fn save_changes_at(before: &Preferences, after: &Preferences, path: &Path) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let lock = fs::File::options()
        .create(true)
        .append(true)
        .read(true)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let Some(existing) = read_existing(path)? else {
        return save_at(after, path);
    };
    let mut disk = parse(&existing, path)?;
    if &disk == before {
        return publish(after, path);
    }
    // Only local edits win. A sidebar action in another app must not reset
    // this app's session labels, other projects' pins or the active layout.
    macro_rules! changed {
        ($($field:ident),*) => {$(
            if before.$field != after.$field {
                disk.$field.clone_from(&after.$field);
            }
        )*};
    }
    changed!(
        codex_selection,
        theme,
        themes,
        fonts,
        motion,
        hints,
        label_truncation,
        send,
        notifications,
        show_frame_meter,
        show_memory_meter,
        view,
        extensions,
        catalogs,
        sidebar,
        shortcuts,
        visual_configs
    );
    if before.tabs_workspace != after.tabs_workspace || before.tabs != after.tabs {
        disk.tabs_workspace.clone_from(&after.tabs_workspace);
        disk.tabs.clone_from(&after.tabs);
    }
    disk.sessions
        .apply_changes(&before.sessions, &after.sessions);
    for (saved, old, new) in [
        (
            &mut disk.pinned_projects,
            &before.pinned_projects,
            &after.pinned_projects,
        ),
        (
            &mut disk.collapsed_projects,
            &before.collapsed_projects,
            &after.collapsed_projects,
        ),
    ] {
        for path in old.difference(new) {
            saved.remove(path);
        }
        saved.extend(new.difference(old).cloned());
    }
    // A reorder in one pin group must not replace another writer's ranks
    // for other projects (including catalogs not loaded by this process).
    if before.project_order != after.project_order {
        disk.project_order.retain(|path, _| {
            !before.project_order.contains_key(path) || after.project_order.contains_key(path)
        });
        for (path, rank) in &after.project_order {
            if before.project_order.get(path) != Some(rank) {
                disk.project_order.insert(path.clone(), *rank);
            }
        }
    }
    if before.recent != after.recent {
        for path in before
            .recent
            .iter()
            .filter(|p| !after.recent.iter().any(|q| q == *p))
        {
            disk.recent.forget(path);
        }
        // Several touches can coalesce into a single background write. Replay
        // only the moved prefix; don't raise unchanged older entries over a
        // different process's newly opened workspace.
        let old: Vec<_> = before.recent.iter().collect();
        let mut previous = old.iter().rev();
        let new: Vec<_> = after.recent.iter().collect();
        let mut moved = new.len();
        for path in new.iter().rev() {
            if !previous.any(|item| item == path) {
                break;
            }
            moved -= 1;
        }
        for path in new[..moved].iter().rev() {
            disk.recent.touch(path);
        }
    }
    publish(&disk, path)
}

#[test]
fn project_order_survives_reopen_and_merges_by_full_path() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("preferences.json");
    let mut base = parse("{}", &file).unwrap();
    assert!(
        serde_json::to_value(&base)
            .unwrap()
            .get("project_order")
            .is_none()
    );
    let a = PathBuf::from("/one/Проект");
    let b = PathBuf::from("/two/Проект");
    base.project_order.insert(a.clone(), 0);
    base.project_order.insert(b.clone(), 1);
    save_at(&base, &file).unwrap();
    assert_eq!(load_at(&file).unwrap(), base);

    let mut other = base.clone();
    other.pinned_projects.insert("/remote".into());
    other.project_order.insert("/remote".into(), 0);
    save_changes_at(&base, &other, &file).unwrap();
    let mut local = base.clone();
    local.project_order.insert(a.clone(), 1);
    local.project_order.insert(b.clone(), 0);
    save_changes_at(&base, &local, &file).unwrap();
    let saved = load_at(&file).unwrap();
    assert_eq!(saved.pinned_projects, other.pinned_projects);
    assert_eq!(saved.project_order[&a], 1);
    assert_eq!(saved.project_order[&b], 0);
    assert_eq!(saved.project_order[Path::new("/remote")], 0);
}

#[test]
fn project_folds_survive_restart_and_merge_by_path() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("preferences.json");
    let base = parse("{}", &file).unwrap();
    assert!(base.collapsed_projects.is_empty());
    let mut first = base.clone();
    let a = PathBuf::from("/one/Проект");
    let b = PathBuf::from("/two/Проект");
    first.collapsed_projects.insert(a.clone());
    save_changes_at(&base, &first, &file).unwrap();
    assert_eq!(load_at(&file).unwrap(), first);
    let mut second = base.clone();
    second.collapsed_projects.insert(b.clone());
    save_changes_at(&base, &second, &file).unwrap();
    assert_eq!(
        load_at(&file).unwrap().collapsed_projects,
        BTreeSet::from([a, b])
    );
    save_changes_at(&first, &base, &file).unwrap();
    assert_eq!(load_at(&file).unwrap(), second);
    save_changes_at(&second, &base, &file).unwrap();
    assert_eq!(load_at(&file).unwrap(), base);
    assert!(
        !fs::read_to_string(file)
            .unwrap()
            .contains("collapsed_projects")
    );
}

#[test]
fn separate_desktop_writers_preserve_unrelated_changes_and_removals() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("preferences.json");
    let empty = Preferences::default();
    let mut a = empty.clone();
    let mut b = empty.clone();
    let x = crate::tabs::ChatKey::Proteus("/a/chat".into());
    let y = crate::tabs::ChatKey::Proteus("/b/chat".into());
    a.sessions.rename(&x, "first");
    a.pinned_projects.insert("/a".into());
    a.recent.touch(Path::new("/a"));
    b.sessions.rename(&y, "second");
    b.pinned_projects.insert("/b".into());
    b.recent.touch(Path::new("/c"));
    b.recent.touch(Path::new("/b"));
    b.theme = ThemePreference::Light;
    save_changes_at(&empty, &a, &path).unwrap();
    save_changes_at(&empty, &b, &path).unwrap();
    let merged = load_at(&path).unwrap();
    assert_eq!(merged.sessions.title(&x), Some("first"));
    assert_eq!(merged.sessions.title(&y), Some("second"));
    assert_eq!(merged.pinned_projects.len(), 2);
    assert_eq!(
        merged.recent.iter().collect::<Vec<_>>(),
        ["/b", "/c", "/a"].map(Path::new)
    );
    save_changes_at(&a, &empty, &path).unwrap();
    assert_eq!(load_at(&path).unwrap(), b);
}

/// Explicit destination for the serial background writer and isolated fixtures.
pub(crate) fn save_at(preferences: &Preferences, path: &Path) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;
    }
    // The device file may have been replaced by a newer client since startup.
    if let Some(existing) = read_existing(path)? {
        check_schema(&existing, path)?;
    }
    publish(preferences, path)
}

fn publish(preferences: &Preferences, path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut staging = tempfile::Builder::new();
    staging.prefix(".preferences-").suffix(".tmp");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        // Match File::create's ordinary mode, still constrained by umask.
        staging.permissions(fs::Permissions::from_mode(0o666));
    }
    let mut draft = staging
        .tempfile_in(parent)
        .with_context(|| format!("failed to stage {}", path.display()))?;
    {
        let mut write = BufWriter::with_capacity(8 * 1024, draft.as_file_mut());
        serde_json::to_writer_pretty(&mut write, preferences)
            .with_context(|| format!("failed to write {}", path.display()))?;
        write
            .flush()
            .with_context(|| format!("failed to write {}", path.display()))?;
    }
    // A failed serialization or flush drops only this writer's sibling.
    // Publish only the complete pretty JSON, without a document-sized String.
    draft
        .persist(path)
        .map(|_| ())
        .map_err(|error| error.error)
        .with_context(|| format!("failed to write {}", path.display()))
}

#[cfg(test)]
mod chat_spaces_tests;

#[cfg(test)]
mod tests {
    use super::{
        BadgePlace, ExtensionPreferences, Preference, Preferences, SETTINGS_WIDTH, SURFACE_RADIUS,
        ViewPreferences,
    };

    #[test]
    fn saved_visual_registry_roundtrips_only_absolute_paths() {
        use serde_json::json;

        let root = if cfg!(windows) {
            "C:/unavailable-proteus-visual-fixture"
        } else {
            "/unavailable-proteus-visual-fixture"
        };
        let default = format!("{root}/default.json");
        let agent = format!("{root}/agent.toml");
        let visual = format!("{root}/bound.json");
        let registry = json!({"default_config": default, "bindings": {(&agent): visual}});
        let saved = |registry| json!({"visual_configs": registry}).to_string();
        let path = std::path::Path::new("fixture.json");
        let prefs = super::parse(&saved(registry.clone()), path).unwrap();
        assert_eq!(
            serde_json::to_value(prefs).unwrap()["visual_configs"],
            registry
        );

        for invalid in [
            json!({"default_config": "default.json"}),
            json!({"bindings": {"agent.toml": visual}}),
            json!({"bindings": {(&agent): "bound.json"}}),
        ] {
            assert!(super::parse(&saved(invalid), path).is_err());
        }
    }

    #[test]
    fn shortcut_reset_roundtrip_preserves_other_preferences() {
        use crate::shortcuts::Command;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("build/verification/preference-tests")
            .join(uuid::Uuid::new_v4().to_string());
        let path = dir.join("preferences.json");
        let mut prefs = Preferences::default();
        prefs.themes.dark = "Synthetic retained theme".into();
        prefs.shortcuts.add(Command::NewTerminal, "ctrl-n").unwrap();
        prefs.shortcuts.reset(Command::NewSession);
        super::save_at(&prefs, &path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let restored = super::parse(&text, &path).unwrap();
        assert_eq!(
            serde_json::to_value(restored).unwrap(),
            serde_json::to_value(prefs).unwrap()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    const KNOWN: [&str; 3] = ["context", "plan", "files"];

    #[test]
    fn saved_tabs_restore_only_in_their_folder_and_profile() {
        use super::TabWorkspace;
        use crate::launch::Target;
        let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let target = Target::Spawn {
            profile: Some("fixture".into()),
        };
        let mut prefs = Preferences::default();
        let mut layout = crate::tabs::TabLayout::default();
        layout.open("file:relative/source.rs", |_| false);
        prefs.tabs.save_active(layout);
        // Ownerless preferences are not guessed into the current server.
        assert!(
            !prefs
                .tabs_for(workspace, &target)
                .contains("file:relative/source.rs")
        );
        prefs.tabs_workspace = TabWorkspace::new(workspace, &target);
        assert!(
            prefs
                .tabs_for(workspace, &target)
                .contains("file:relative/source.rs")
        );
        assert!(
            !prefs
                .tabs_for(workspace.parent().unwrap(), &target)
                .contains("file:relative/source.rs")
        );
        assert!(
            !prefs
                .tabs_for(workspace, &Target::Spawn { profile: None })
                .contains("file:relative/source.rs")
        );
        let attached = Target::Attach {
            origin: "http://localhost:9".into(),
            token: "never-persist-this".into(),
        };
        assert!(TabWorkspace::new(workspace, &attached).is_none());
        assert!(
            !prefs
                .tabs_for(workspace, &attached)
                .contains("file:relative/source.rs")
        );
        let encoded = serde_json::to_string(&prefs).unwrap();
        assert!(!encoded.contains("never-persist-this"));
        let reopened: Preferences = serde_json::from_str(&encoded).unwrap();
        assert!(
            reopened
                .tabs_for(workspace, &target)
                .contains("file:relative/source.rs")
        );
        // Canonically equivalent folder names share the layout.
        assert!(
            reopened
                .tabs_for(&workspace.join("."), &target)
                .contains("file:relative/source.rs")
        );
    }

    #[test]
    fn extensions_start_enabled_but_explicit_disable_survives_reopen() {
        let mut prefs: Preferences = serde_json::from_str("{}").unwrap();
        assert!(prefs.extensions.is_enabled("plan"));
        prefs.extensions.set_enabled("plan", false);
        let reopened: Preferences =
            serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
        assert!(!reopened.extensions.is_enabled("plan"));
        let explicit: Preferences =
            serde_json::from_str(r#"{"extensions":{"disabled":[]}}"#).unwrap();
        assert!(explicit.extensions.is_enabled("plan"));
    }

    #[test]
    fn project_pins_default_to_empty_and_survive_reopen() {
        use std::path::{Path, PathBuf};

        let path = Path::new("fixture.json");
        let mut preferences = super::parse("{}", path).unwrap();
        assert!(preferences.pinned_projects.is_empty());
        assert!(
            serde_json::to_value(&preferences)
                .unwrap()
                .get("pinned_projects")
                .is_none()
        );

        preferences
            .pinned_projects
            .insert(PathBuf::from("/workspace/Проект"));
        let saved = serde_json::to_string(&preferences).unwrap();
        let reopened = super::parse(&saved, path).unwrap();
        assert_eq!(reopened.pinned_projects, preferences.pinned_projects);
    }

    #[test]
    fn truncation_defaults_for_old_files_and_roundtrips() {
        let legacy = super::parse("{}", std::path::Path::new("fixture.json")).unwrap();
        assert_eq!(legacy.label_truncation, super::LabelTruncation::Fade);
        let mut value = legacy;
        value.label_truncation = super::LabelTruncation::Ellipsis;
        let reopened = super::parse(
            &serde_json::to_string(&value).unwrap(),
            std::path::Path::new("fixture.json"),
        )
        .unwrap();
        assert_eq!(reopened.label_truncation, super::LabelTruncation::Ellipsis);
    }

    #[test]
    fn title_hint_modes_respect_actual_clipping() {
        use super::TitleHint::*;
        for (mode, clipped, shown) in [
            (Clipped, false, false),
            (Clipped, true, true),
            (Always, false, true),
            (Always, true, true),
            (Never, false, false),
            (Never, true, false),
        ] {
            assert_eq!(mode.shows(clipped), shown, "{mode:?}, clipped={clipped}");
        }
    }

    #[test]
    fn tooltip_parts_default_and_roundtrip_independently() {
        use super::{Hints, TitleHint};
        let path = std::path::Path::new("fixture.json");
        let default = super::parse("{}", path).unwrap().hints;
        assert_eq!(default.show_delay_ms, 120);
        assert_eq!(default.title, TitleHint::Clipped);
        assert!(default.description);
        assert!(default.shortcut);
        assert_eq!(
            super::parse(r#"{"hints":{}}"#, path).unwrap().hints,
            default
        );
        for title in [TitleHint::Clipped, TitleHint::Always, TitleHint::Never] {
            for description in [false, true] {
                for shortcut in [false, true] {
                    let expected = Hints {
                        show_delay_ms: if description { 0 } else { 1000 },
                        title,
                        description,
                        shortcut,
                    };
                    let mut prefs = Preferences::default();
                    prefs.hints = expected;
                    let text = serde_json::to_string(&prefs).unwrap();
                    assert_eq!(super::parse(&text, path).unwrap().hints, expected);
                }
            }
        }
    }

    #[test]
    fn preferences_schema_version_is_written_only_on_save_and_protects_newer_files() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("build/verification/preference-tests")
            .join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("preferences.json");
        let source =
            r#"{"theme":"light","hints":{"title":"always"},"extensions":{"disabled":["quota"]}}"#;
        std::fs::write(&path, source).unwrap();
        let prefs = super::load_at(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
        super::save_at(&prefs, &path).unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["schema_version"], 1);
        assert_eq!(saved["theme"], "light");
        assert_eq!(saved["hints"]["title"], "always");
        assert_eq!(saved["extensions"]["disabled"][0], "quota");
        assert_eq!(super::load_at(&path).unwrap(), prefs);

        for version in ["2", "0", "-1", "1.0", "null", r#""1""#, "false"] {
            let future = format!(r#"{{"future":{{}},"schema_version":{version}}}"#);
            std::fs::write(&path, &future).unwrap();
            let error = super::load_at(&path).unwrap_err();
            assert!(format!("{error:#}").contains("schema_version"));
            assert!(super::save_at(&prefs, &path).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), future);
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        }

        std::fs::write(&path, r#"{"schema_version":1,"unknown":"retain me"}"#).unwrap();
        assert!(super::load_at(&path).is_err());
        assert!(!path.exists());
        let backup = std::fs::read_dir(&dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert!(
            std::fs::read_to_string(backup)
                .unwrap()
                .contains("retain me")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn staged_preferences_keep_the_exact_pretty_wire_on_create_and_replace() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preferences.json");
        let mut prefs = Preferences::default();
        for i in 0..1024 {
            let key = dir.path().join(format!("project {i} Пример"));
            let value = dir.path().join(format!("visual {i} 🎨.json"));
            prefs.visual_configs.bindings.insert(key, value);
        }
        for theme in ["Тема\"\n", "Dark 🎨"] {
            prefs.themes.dark = theme.to_owned();
            super::save_at(&prefs, &path).unwrap();
            assert_eq!(
                std::fs::read(&path).unwrap(),
                serde_json::to_string_pretty(&prefs).unwrap().into_bytes()
            );
            assert_eq!(super::load_at(&path).unwrap(), prefs);
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[cfg(unix)]
    #[test]
    fn failed_preference_serialization_keeps_the_previous_file_and_no_partial_stage() {
        use std::os::unix::ffi::OsStringExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preferences.json");
        let mut prefs = Preferences::default();
        super::save_at(&prefs, &path).unwrap();
        let original = std::fs::read(&path).unwrap();
        // On Unix a real filesystem name can fail JSON's UTF-8 requirement.
        // Put it after enough valid data to force writes to the staging file.
        let values = &mut prefs.visual_configs.bindings;
        for i in 0..1024 {
            values.insert(
                dir.path().join(format!("project-{i}")),
                dir.path().join("valid.json"),
            );
        }
        values.insert(
            dir.path().join("zzz-invalid"),
            dir.path().join(std::ffi::OsString::from_vec(vec![0xff])),
        );
        assert!(super::save_at(&prefs, &path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn malformed_tooltips_and_unrelated_corruption_still_fail() {
        let path = std::path::Path::new("fixture.json");
        for source in [
            r#"{"hints":"full"}"#,
            r#"{"hints":"description"}"#,
            r#"{"hints":"keys"}"#,
            r#"{"hints":"off"}"#,
            r#"{"hints":"unknown"}"#,
            r#"{"hints":null}"#,
            r#"{"hints":{"title":"sometimes"}}"#,
            r#"{"hints":{"description":"false"}}"#,
            r#"{"hints":{"shortcut":0}}"#,
            r#"{"hints":{"show_delay_ms":1001}}"#,
            r#"{"hints":{"unknown":true}}"#,
            r#"{"hints":"off","view":{"scale":13}}"#,
            r#"{"view":{"interface_text":11}}"#,
            r#"{"view":{"interface_text":23}}"#,
            r#"{"hints":"full","unknown":true}"#,
        ] {
            assert!(super::parse(source, path).is_err(), "{source}");
        }
    }

    #[test]
    fn memory_meter_is_opt_in_and_resets_independently_of_fps() {
        use super::Preference::{FrameMeter, MemoryMeter};

        let mut prefs: Preferences = serde_json::from_str(r#"{"show_frame_meter":true}"#).unwrap();
        assert!(prefs.show_frame_meter);
        assert!(MemoryMeter.is_default(&prefs));
        let legacy = serde_json::to_value(&prefs).unwrap();
        assert!(legacy.get("show_memory_meter").is_none());

        prefs.show_memory_meter = true;
        let saved = serde_json::to_value(&prefs).unwrap();
        assert_eq!(saved["show_memory_meter"], true);
        let mut restored: Preferences = serde_json::from_value(saved).unwrap();
        assert!(!MemoryMeter.is_default(&restored));
        FrameMeter.reset(&mut restored);
        assert!(restored.show_memory_meter);
        assert!(!restored.show_frame_meter);

        MemoryMeter.reset(&mut prefs);
        assert_eq!(serde_json::to_value(&prefs).unwrap(), legacy);
    }

    #[test]
    fn resetting_markers_restores_the_sparse_legacy_view_without_changing_other_settings() {
        let mut prefs = Preferences::default();
        prefs.view.autoscroll = false;
        let before = serde_json::to_value(&prefs).unwrap();
        assert!(before.pointer("/view/turn_markers").is_none());
        prefs.view.turn_markers = false;
        let changed = serde_json::to_value(&prefs).unwrap();
        assert_eq!(changed["view"]["turn_markers"], false);
        let mut restored: Preferences = serde_json::from_value(changed).unwrap();
        assert!(!Preference::TurnMarkers.is_default(&restored));
        Preference::TurnMarkers.reset(&mut restored);
        assert!(restored.view.turn_markers);
        assert_eq!(serde_json::to_value(restored).unwrap(), before);
    }

    #[test]
    fn each_setting_reset_changes_only_its_value_and_preserves_workspace_state() {
        use super::Preference::*;
        use serde_json::{Value, json};

        let fields = [
            (Theme, "/theme", json!("light")),
            (DarkPalette, "/themes/dark", json!("Custom dark")),
            (LightPalette, "/themes/light", json!("Custom light")),
            (InterfaceFont, "/fonts/interface", json!("Interface")),
            (InterfaceText, "/view/interface_text", json!(20)),
            (Scale, "/view/scale", json!(150)),
            (SurfaceRadius, "/view/surface_radius", json!(4)),
            (Motion, "/motion", json!("off")),
            (HintDelay, "/hints/show_delay_ms", json!(350)),
            (HintTitle, "/hints/title", json!("always")),
            (HintDescription, "/hints/description", json!(false)),
            (HintShortcut, "/hints/shortcut", json!(false)),
            (LabelTruncation, "/label_truncation", json!("ellipsis")),
            (Send, "/send", json!("ctrl_enter")),
            (ChatFont, "/fonts/chat", json!("Chat")),
            (UserChatFont, "/fonts/user_chat", json!("User")),
            (ChatText, "/view/chat_text", json!(20)),
            (ChatWidth, "/view/chat_width", json!(1200)),
            (SettingsWidth, "/view/settings_width", json!(1000)),
            (CompactTools, "/view/compact_tools", json!(false)),
            (Autoscroll, "/view/autoscroll", json!(false)),
            (TurnTime, "/view/turn_time", json!(false)),
            (TurnModel, "/view/turn_model", json!(false)),
            (TurnTps, "/view/turn_tps", json!(false)),
            (TurnCache, "/view/turn_cache", json!(true)),
            (TurnInput, "/view/turn_input", json!(true)),
            (TurnOutput, "/view/turn_output", json!(true)),
            (TurnInfoAlways, "/view/turn_info_always", json!(true)),
            (Notifications, "/notifications", json!("off")),
        ];
        let defaults = Preferences::default();
        let default_json = serde_json::to_value(&defaults).unwrap();
        let mut modified = default_json.clone();
        for (field, path, changed) in &fields {
            assert!(field.is_default(&defaults), "{field:?}");
            *modified.pointer_mut(path).unwrap() = changed.clone();
        }
        *modified.pointer_mut("/sidebar/width").unwrap() = json!(333.0);
        *modified.pointer_mut("/extensions/disabled").unwrap() = json!(["plan", "quota"]);
        let modified_prefs: Preferences = serde_json::from_value(modified.clone()).unwrap();
        for (field, path, _) in &fields {
            let mut prefs = modified_prefs.clone();
            assert!(!field.is_default(&prefs), "{field:?}");
            field.reset(&mut prefs);
            assert!(field.is_default(&prefs), "{field:?}");
            let mut expected: Value = modified.clone();
            *expected.pointer_mut(path).unwrap() = default_json.pointer(path).unwrap().clone();
            assert_eq!(serde_json::to_value(&prefs).unwrap(), expected, "{field:?}");
            field.reset(&mut prefs);
            assert_eq!(
                serde_json::to_value(&prefs).unwrap(),
                expected,
                "idempotent {field:?}"
            );
            let restored: Preferences = serde_json::from_value(expected).unwrap();
            assert_eq!(restored, prefs);
        }
    }

    #[test]
    fn footer_order_round_trips_and_rejects_duplicate_fields() {
        let mut view = super::ViewPreferences::default();
        view.turn_order.rotate_left(2);
        assert_eq!(
            view,
            serde_json::from_str(&serde_json::to_string(&view).unwrap()).unwrap()
        );
        assert!(view.validate().is_ok());
        view.turn_order[0] = view.turn_order[1];
        assert!(view.validate().is_err());
    }

    #[test]
    fn assistant_turn_footer_settings_inherit_defaults_from_older_preferences() {
        let prefs = super::parse(
            r#"{"view":{"chat_text":18}}"#,
            std::path::Path::new("fixture.json"),
        )
        .unwrap();
        assert_eq!(prefs.view.chat_text, 18);
        assert!(prefs.view.turn_time);
        assert!(prefs.view.turn_model);
        assert!(prefs.view.turn_tps);
        assert!(!prefs.view.turn_info_always);
    }

    #[test]
    fn old_preferences_inherit_fonts_and_independent_choices_roundtrip() {
        let legacy = super::parse(
            r#"{"view":{"chat_text":18}}"#,
            std::path::Path::new("fixture.json"),
        )
        .unwrap();
        assert_eq!(legacy.fonts, super::FontPreferences::default());
        assert_eq!(legacy.view.interface_text, super::DEFAULT_INTERFACE_TEXT);
        assert_eq!(legacy.view.chat_text, 18);

        let mut value = Preferences::default();
        value.fonts.interface = Some("Noto Sans".into());
        value.fonts.chat = Some("Шрифт беседы".into());
        value.fonts.user_chat = Some("Шрифт пользователя".into());
        let serialized = serde_json::to_string(&value).unwrap();
        let reopened = super::parse(&serialized, std::path::Path::new("fixture.json")).unwrap();
        assert_eq!(reopened.fonts, value.fonts);
        value.fonts.interface = None;
        let reopened = super::parse(
            &serde_json::to_string(&value).unwrap(),
            std::path::Path::new("fixture.json"),
        )
        .unwrap();
        assert_eq!(reopened.fonts.interface, None);
        assert_eq!(reopened.fonts.chat.as_deref(), Some("Шрифт беседы"));
        value.fonts.chat = None;
        value.fonts.user_chat = None;
        let reopened = super::parse(
            &serde_json::to_string(&value).unwrap(),
            std::path::Path::new("fixture.json"),
        )
        .unwrap();
        assert_eq!(reopened.fonts, super::FontPreferences::default());
    }

    #[test]
    fn malformed_font_names_are_rejected_but_unavailable_family_remains_portable() {
        for name in [
            "",
            " Noto Sans",
            "Noto Sans ",
            "Noto\nSans",
            "Noto\0Sans",
            &"x".repeat(257),
        ] {
            for key in ["interface", "chat", "user_chat"] {
                let source = serde_json::json!({"fonts":{key:name}}).to_string();
                assert!(
                    super::parse(&source, std::path::Path::new("fixture.json")).is_err(),
                    "{source}"
                );
            }
        }
        // Device-specific availability belongs to native font resolution,
        // not file validity: moving a profile must not quarantine it.
        let saved = super::parse(
            r#"{"fonts":{"chat":"Uninstalled synthetic family"}}"#,
            std::path::Path::new("fixture.json"),
        )
        .unwrap();
        assert_eq!(
            saved.fonts.chat.as_deref(),
            Some("Uninstalled synthetic family")
        );
    }

    #[test]
    fn switches_and_pins_toggle() {
        let mut extensions = ExtensionPreferences::default();
        extensions.set_enabled("files", false);
        assert!(!extensions.is_enabled("files"));
        extensions.set_enabled("files", true);
        assert!(extensions.is_enabled("files"));
        assert!(extensions.disabled.is_empty());
        extensions.set_pinned("plan", true);
        extensions.set_pinned("plan", true);
        assert!(extensions.is_pinned("plan") && extensions.pinned.len() == 1);
        extensions.set_pinned("plan", false);
        assert!(!extensions.is_pinned("plan"));
    }

    fn in_saved_order<'a>(saved: &[String], known: &[&'a str]) -> Vec<&'a str> {
        crate::order::saved_then_rest(saved, known.iter().copied(), |id| id, Some)
    }

    #[test]
    fn badges_move_between_places() {
        let mut extensions = ExtensionPreferences::default();
        assert_eq!(in_saved_order(&extensions.badge_order, &KNOWN), KNOWN);
        assert_eq!(
            extensions.badge_place("plan", BadgePlace::ComposerStart),
            BadgePlace::ComposerStart
        );
        extensions.move_badge(&KNOWN, "files", BadgePlace::HeaderEnd, Some("context"));
        assert_eq!(
            extensions.badge_place("files", BadgePlace::ComposerStart),
            BadgePlace::HeaderEnd
        );
        assert_eq!(
            in_saved_order(&extensions.badge_order, &KNOWN),
            ["files", "context", "plan"]
        );
        // Dropping an icon onto itself keeps the order.
        extensions.move_badge(&KNOWN, "plan", BadgePlace::ComposerStart, Some("plan"));
        assert_eq!(
            in_saved_order(&extensions.badge_order, &KNOWN),
            ["files", "context", "plan"]
        );
        // An extension added later joins at the end; a removed one is skipped.
        assert_eq!(
            in_saved_order(&extensions.badge_order, &["plan", "quota", "files"]),
            ["files", "plan", "quota"]
        );
    }

    #[test]
    fn extension_order_materializes_known_ids_and_appends_on_stale_target() {
        let mut prefs = ExtensionPreferences::default();
        let known = ["a", "b", "c"];
        prefs.move_extension(&known, "a", Some("b"));
        assert_eq!(prefs.order, ["a", "b", "c"]);
        prefs.move_extension(&known, "a", Some("removed"));
        assert_eq!(prefs.order, ["b", "c", "a"]);
        prefs.move_extension(&known, "removed", None);
        assert_eq!(prefs.order, ["b", "c", "a"]);
    }

    #[test]
    fn extensions_reorder_and_are_forgotten_on_removal() {
        let mut extensions = ExtensionPreferences::default();
        extensions.move_extension(&KNOWN, "files", Some("context"));
        assert_eq!(
            in_saved_order(&extensions.order, &KNOWN),
            ["files", "context", "plan"]
        );
        extensions.set_enabled("files", false);
        extensions.move_badge(&KNOWN, "files", BadgePlace::HeaderEnd, None);
        extensions.set_pinned("files", true);
        extensions.forget("files");
        assert_eq!(
            in_saved_order(&extensions.order, &KNOWN),
            ["context", "plan", "files"]
        );
        assert!(extensions.is_enabled("files") && !extensions.is_pinned("files"));
        assert!(extensions.badges.is_empty() && extensions.badge_order.len() == 2);
    }

    #[test]
    fn zoom_walks_the_scale_steps() {
        let mut view = ViewPreferences::default();
        view.zoom(1);
        assert_eq!(view.scale, 110);
        view.zoom(-3);
        assert_eq!(view.scale, 80);
        view.zoom(-5);
        assert_eq!(view.scale, 75);
        view.zoom(20);
        assert_eq!(view.scale, 200);
        view.zoom(0);
        assert_eq!(view.scale, 100);
        assert!(view.validate().is_ok());
        view.chat_width = 100;
        assert!(view.validate().is_err());
    }

    #[test]
    fn settings_width_validates_and_roundtrips_as_a_visual_setting() {
        for width in [*SETTINGS_WIDTH.start(), 720, *SETTINGS_WIDTH.end()] {
            let mut view = ViewPreferences::default();
            view.settings_width = width;
            assert!(view.validate().is_ok());
            let encoded = serde_json::to_string(&view).unwrap();
            assert_eq!(
                serde_json::from_str::<ViewPreferences>(&encoded).unwrap(),
                view
            );
        }
        for width in [*SETTINGS_WIDTH.start() - 1, *SETTINGS_WIDTH.end() + 1] {
            let mut view = ViewPreferences::default();
            view.settings_width = width;
            assert!(view.validate().is_err());
        }
    }

    #[test]
    fn surface_radius_defaults_validates_and_roundtrips() {
        let defaults = ViewPreferences::default();
        assert_eq!(defaults.surface_radius, 16);
        assert!(defaults.validate().is_ok());

        // Older preference files omit the new field and keep its default.
        let legacy: Preferences = serde_json::from_str(
            r#"{"view":{"scale":100,"chat_text":16,"chat_width":820,"compact_tools":true,"autoscroll":true}}"#,
        )
        .unwrap();
        assert!(legacy.view.turn_markers);
        assert_eq!(legacy.view.surface_radius, 16);
        assert_eq!(legacy.view.settings_width, 720);

        for radius in [*SURFACE_RADIUS.start(), 16, *SURFACE_RADIUS.end()] {
            let mut preferences = Preferences::default();
            preferences.view.surface_radius = radius;
            assert!(preferences.view.validate().is_ok());
            let serialized = serde_json::to_string(&preferences).unwrap();
            let roundtrip: Preferences = serde_json::from_str(&serialized).unwrap();
            assert_eq!(roundtrip, preferences);
        }

        let mut invalid = defaults;
        invalid.surface_radius = *SURFACE_RADIUS.end() + 1;
        assert!(invalid.validate().is_err());
    }
}
