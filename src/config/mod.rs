//! Configuration: types, defaults, parsing and live-reload holder.
//!
//! The config file is `<exe dir>\data\config.toml`. Every key is optional;
//! an empty file means "all defaults". Unknown keys are errors so typos are
//! reported instead of silently ignored.

pub(crate) mod accent;
mod taskbar;
mod theme;
pub mod watch;

pub use taskbar::{BarApps, BarEdge, BarHide, BarMonitors, BarShape, BarSpeed, BatteryOpens, HoverLook, IconStyle, RunningMarks, TaskbarCfg, VerticalAlign, WindowEffect};
pub use theme::{Theme, WALLPAPER_THEME, set_wallpaper_theme};
pub(crate) use theme::{over, readable_ink};
use theme::builtin_themes;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer};

use crate::wallpaper::sources::Section;
use crate::window::hotkeys::Hotkey;

/// An RGBA colour, written in the config as `"#RRGGBB"` or `"#RRGGBBAA"`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

impl Rgba {
    pub fn parse(s: &str) -> Option<Rgba> {
        let hex = s.strip_prefix('#')?;
        if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
        match hex.len() {
            6 => Some(Rgba(byte(0)?, byte(2)?, byte(4)?, 0xFF)),
            8 => Some(Rgba(byte(0)?, byte(2)?, byte(4)?, byte(6)?)),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for Rgba {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Rgba::parse(&s).ok_or_else(|| serde::de::Error::custom(format!("invalid colour {s:?}, expected \"#RRGGBB\" or \"#RRGGBBAA\"")))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum FollowMode {
    #[default]
    Follow,
    Primary,
    Fixed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Shape {
    Floating,
    /// Flush with the top edge, with curved shoulders (like a laptop notch).
    #[default]
    Hanging,
}

/// What the closed island shows while nothing is going on.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Idle {
    /// A small pill with the time and the day.
    #[default]
    Clock,
    /// Only the thin line at the top edge.
    Line,
    /// The empty pill.
    Pill,
}

/// What the collapsed island does when a maximized window is under it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Dodge {
    /// Shrink to a thin line at the top edge; grows back on hover.
    #[default]
    Slim,
    /// Stay as the normal pill.
    Off,
}

/// What opens the closed island.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum OpenOn {
    /// Resting the pointer on it for `hover_delay_ms`.
    #[default]
    Hover,
    /// A click on it; the pointer passes over it without opening it.
    Click,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Backdrop {
    #[default]
    Glass,
    Solid,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SortBy {
    #[default]
    Cpu,
    Memory,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct General {
    pub start_with_windows: bool,
    /// Look for new versions on GitHub.
    pub updates: bool,
    /// The icon in the notification area; Settings also opens from the
    /// Start menu without it.
    pub show_tray_icon: bool,
    pub follow: FollowMode,
    pub fixed_monitor: Option<String>,
    /// The words' language: `system` (Windows' own), or `en`, `pt-BR`,
    /// `zh-CN`, `es`, `fr`, `de`, `hi`, `ja`, `ko`, `ru`, `vi`, `tr`. Anything else
    /// follows Windows too.
    pub language: String,
    /// Opt in to the Windows accent when a theme does not supply its own.
    pub windows_accent: bool,
}

impl Default for General {
    fn default() -> Self {
        Self { start_with_windows: true, updates: true, show_tray_icon: true, follow: FollowMode::Follow, fixed_monitor: None, language: crate::i18n::SYSTEM.to_string(), windows_accent: false }
    }
}

/// Island geometry. All sizes are in DIPs (scaled by monitor DPI at runtime).
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IslandCfg {
    pub shape: Shape,
    pub collapsed_w: f32,
    pub collapsed_h: f32,
    pub expanded_w: f32,
    pub expanded_h: f32,
    pub radius_collapsed: f32,
    pub radius_expanded: f32,
    /// Gap from the top edge; ignored when `shape = "hanging"`.
    pub top_offset: f32,
    pub collapse_delay_ms: u32,
    /// How long the pointer must rest on the closed island before it opens.
    pub hover_delay_ms: u32,
    pub open_on: OpenOn,
    pub hide_in_fullscreen: bool,
    pub dodge: Dodge,
    pub idle: Idle,
    pub slim_w: f32,
    pub slim_h: f32,
    /// The closed island in its theme's colour, solid: what is behind it
    /// doesn't show through (the music's colour still does).
    pub solid: bool,
    /// Optional background opacity percentage for the Island and Dock only.
    pub opacity: Option<f32>,
    /// The closed island stays a thin line while music plays too.
    pub music_line: bool,
}

impl Default for IslandCfg {
    fn default() -> Self {
        Self {
            shape: Shape::Hanging,
            collapsed_w: 200.0,
            collapsed_h: 34.0,
            expanded_w: 560.0,
            expanded_h: 260.0,
            radius_collapsed: 17.0,
            radius_expanded: 28.0,
            top_offset: 8.0,
            collapse_delay_ms: 350,
            hover_delay_ms: 250,
            open_on: OpenOn::Hover,
            hide_in_fullscreen: true,
            dodge: Dodge::Slim,
            idle: Idle::Clock,
            slim_w: 120.0,
            slim_h: 6.0,
            solid: false,
            opacity: None,
            music_line: false,
        }
    }
}

/// Every tab, in the usual order.
pub const PANELS: [&str; 15] =
    ["music", "search", "ai", "calendar", "todo", "notes", "widgets", "wallpapers", "tools", "shelf", "taskmgr", "screentime", "clipboard", "notifications", "controls"];

/// Optional tabs are discoverable in Settings, never inserted into existing layouts.
fn default_panels() -> Vec<String> {
    PANELS.into_iter().filter(|name| *name != "todo").map(String::from).collect()
}

/// Which tabs there were when `panels` was written.
pub const PANELS_VERSION: u32 = 1;

/// Tabs that came later, and with which version.
const LATER_PANELS: [(&str, u32); 3] = [("notes", 1), ("shelf", 1), ("screentime", 1)];

/// `list` with the tab `name` after the one it usually comes after (or the
/// next one before that which is there).
pub fn with_panel(list: &[String], name: &str) -> Vec<String> {
    let mut out: Vec<String> = list.iter().filter(|p| p.as_str() != name).cloned().collect();
    let before = PANELS.iter().position(|p| *p == name).unwrap_or(PANELS.len());
    let at = PANELS[..before].iter().rev().find_map(|b| out.iter().position(|p| p == b)).map_or(0, |i| i + 1);
    out.insert(at, name.to_string());
    out
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PopupsCfg {
    pub volume: bool,
    pub mic: bool,
    pub caps_lock: bool,
    pub brightness: bool,
    pub bluetooth: bool,
    pub notifications: bool,
    pub duration_ms: u32,
}

impl Default for PopupsCfg {
    fn default() -> Self {
        Self { volume: true, mic: true, caps_lock: true, brightness: true, bluetooth: true, notifications: true, duration_ms: 1500 }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MusicCfg {
    /// Synced lyrics from LRCLIB. Off by default.
    pub lyrics: bool,
    /// With lyrics on, NetEase Cloud Music is asked when LRCLIB has none.
    pub lyrics_backup: bool,
    /// The island takes on the music's colour while it plays.
    pub tint: bool,
}

impl Default for MusicCfg {
    fn default() -> Self {
        Self { lyrics: false, lyrics_backup: true, tint: false }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CalendarCfg {
    /// A note on the island shortly before a followed calendar's events.
    pub notes: bool,
}

impl Default for CalendarCfg {
    fn default() -> Self {
        Self { notes: true }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClipboardCfg {
    pub enabled: bool,
    pub max_items: usize,
    /// Also keep copies from password managers (masked, encrypted on disk).
    /// Off at first: they ask to stay out of history, as Windows' own does.
    pub capture_private: bool,
    /// Clicking a card also pastes it into the app you were typing in.
    pub paste_on_click: bool,
}

impl Default for ClipboardCfg {
    fn default() -> Self {
        Self { enabled: true, max_items: 200, capture_private: false, paste_on_click: true }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotificationsCfg {
    pub enabled: bool,
    pub muted_apps: Vec<String>,
}

impl Default for NotificationsCfg {
    fn default() -> Self {
        Self { enabled: true, muted_apps: Vec::new() }
    }
}

impl BarSpeed {
    /// How long its animations take next to the usual ones.
    pub fn pace(self) -> f32 {
        match self {
            BarSpeed::Calm => 1.5,
            BarSpeed::Normal => 1.0,
            BarSpeed::Quick => 0.6,
        }
    }
}

/// The dock's thickness (DIP): the least and most it may be, and the one its
/// contents are laid out for (the default). At any other thickness all of it
/// is drawn larger or smaller from there, so icons, tray, text and clock keep
/// their proportion to the dock.
pub const DOCK_MIN: f32 = 24.0;
pub const DOCK_MAX: f32 = 72.0;
const DOCK_LAID: f32 = 48.0;

impl TaskbarCfg {
    /// Whether maximised windows stop beside the dock: it stays, and isn't
    /// floated over them.
    pub fn keeps_room(&self) -> bool {
        self.hiding() == BarHide::Off && !self.under
    }

    pub fn hiding(&self) -> BarHide {
        if self.autohide { self.hide } else { BarHide::Off }
    }

    /// How thick the dock's contents are laid out (DIP): always the same;
    /// `dock_zoom` makes the dock asked for from that.
    pub fn height_dip(&self) -> f32 {
        DOCK_LAID
    }

    /// The thickness asked for, within what the dock allows (DIP).
    pub fn height_set(&self) -> f32 {
        self.height.clamp(DOCK_MIN, DOCK_MAX)
    }

    /// How much larger (or smaller) than its laid-out size the dock is drawn.
    pub fn dock_zoom(&self) -> f32 {
        self.height_set() / DOCK_LAID
    }

    /// How much larger the icon under the pointer grows (0.1..=0.5).
    pub fn zoom_growth(&self) -> f32 {
        self.zoom_size.clamp(110.0, 200.0) / 100.0 - 1.0
    }

    /// The space between the dock and its edge: none for a notch.
    pub fn gap_dip(&self) -> f32 {
        match self.shape {
            BarShape::Notch | BarShape::Full => 0.0,
            BarShape::Island => self.gap.clamp(0.0, 24.0),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TaskMgrCfg {
    pub rows: usize,
    pub sort: SortBy,
}

impl Default for TaskMgrCfg {
    fn default() -> Self {
        Self { rows: 8, sort: SortBy::Cpu }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TempUnit {
    /// As they do where the weather is.
    #[default]
    Auto,
    Celsius,
    Fahrenheit,
}

impl TempUnit {
    pub fn name(self) -> &'static str {
        match self {
            TempUnit::Auto => "auto",
            TempUnit::Celsius => "celsius",
            TempUnit::Fahrenheit => "fahrenheit",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct WidgetsCfg {
    /// The town whose weather to show; none is asked for while empty.
    pub place: String,
    pub units: TempUnit,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct WallpapersCfg {
    /// Put a new picture on the desktop every day by itself.
    pub daily: bool,
    /// The section of the Wallpapers tab it comes from.
    pub from: Section,
}

impl WallpapersCfg {
    /// Where a new picture comes from every day, if that is on.
    pub fn section(&self) -> Option<Section> {
        self.daily.then_some(self.from)
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PreviewCfg {
    /// Space on a file in Explorer shows what is in it.
    pub enabled: bool,
}

impl Default for PreviewCfg {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SearchCfg {
    /// Opens the Search tab from any app.
    pub key: Hotkey,
}

impl Default for SearchCfg {
    fn default() -> Self {
        Self { key: Hotkey::parse("alt+space").unwrap_or_default() }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScreenshotsCfg {
    /// Takes one from any app.
    pub key: Hotkey,
    /// Each one goes on the clipboard too, ready to paste.
    pub copy: bool,
}

impl Default for ScreenshotsCfg {
    fn default() -> Self {
        Self { key: Hotkey::parse("ctrl+printscreen").unwrap_or_default(), copy: true }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub general: General,
    pub island: IslandCfg,
    pub theme: String,
    pub themes: BTreeMap<String, Theme>,
    /// A stock theme may be replaced by a user table with the same name.
    /// Keep its provenance across live reloads; never reinterpret it as
    /// Arcade Ace even when it happens to use neutral stock colours.
    #[serde(skip)]
    explicit_theme_names: BTreeSet<String>,
    pub panels: Vec<String>,
    /// `PANELS_VERSION` when `panels` was written: tabs that came later are
    /// added to it, those left out on purpose aren't.
    pub panels_version: u32,
    pub popups: PopupsCfg,
    pub music: MusicCfg,
    pub ai: crate::ai::model::AiCfg,
    pub calendar: CalendarCfg,
    pub clipboard: ClipboardCfg,
    pub notifications: NotificationsCfg,
    pub taskmgr: TaskMgrCfg,
    pub taskbar: TaskbarCfg,
    pub widgets: WidgetsCfg,
    pub wallpapers: WallpapersCfg,
    pub search: SearchCfg,
    pub preview: PreviewCfg,
    pub screenshots: ScreenshotsCfg,
}

impl Default for Config {
    fn default() -> Self {
        let mut c = Self {
            general: General::default(),
            island: IslandCfg::default(),
            theme: "glass".into(),
            themes: BTreeMap::new(),
            explicit_theme_names: BTreeSet::new(),
            panels: default_panels(),
            panels_version: 0,
            popups: PopupsCfg::default(),
            music: MusicCfg::default(),
            ai: crate::ai::model::AiCfg::default(),
            calendar: CalendarCfg::default(),
            clipboard: ClipboardCfg::default(),
            notifications: NotificationsCfg::default(),
            taskmgr: TaskMgrCfg::default(),
            taskbar: TaskbarCfg::default(),
            widgets: WidgetsCfg::default(),
            wallpapers: WallpapersCfg::default(),
            search: SearchCfg::default(),
            preview: PreviewCfg::default(),
            screenshots: ScreenshotsCfg::default(),
        };
        c.add_builtin_themes();
        c
    }
}

impl Config {
    /// Adds built-in themes that the user hasn't overridden.
    fn add_builtin_themes(&mut self) {
        for (name, theme) in builtin_themes() {
            self.themes.entry(name.to_string()).or_insert(theme);
        }
    }

    /// Every theme's name: the built-in ones, then the user's own.
    pub fn theme_names(&self) -> Vec<&str> {
        let built_in = builtin_themes().map(|(n, _)| n);
        let own = self.themes.keys().map(String::as_str).filter(|n| !built_in.contains(n));
        built_in.into_iter().chain(own).collect()
    }

    /// Adds the tabs that are newer than the user's list of them.
    fn add_later_panels(&mut self) {
        if self.panels.is_empty() {
            return;
        }
        for (name, since) in LATER_PANELS {
            if since > self.panels_version && !self.panels.iter().any(|p| p.eq_ignore_ascii_case(name)) {
                self.panels = with_panel(&self.panels, name);
            }
        }
    }

    /// The selected theme, or `glass` when the name is unknown.
    pub(crate) fn island_dock_theme(&self) -> Theme {
        let mut t = self.active_theme().clone();
        if let Some(percent) = self.island.opacity.filter(|v| v.is_finite()) {
            t.tint.3 = (percent.clamp(20.0, 100.0) * 2.55).round() as u8;
            t.backdrop = if t.tint.3 == 255 { Backdrop::Solid } else { Backdrop::Glass };
        }
        t
    }

    /// Casino's shared design language on the Notch is opt-out with Plain
    /// or a different theme. Only unmodified stock neutral themes qualify;
    /// unknown, custom, wallpaper, light and coloured themes stay literal.
    pub(crate) fn notch_arcade_ace(&self) -> bool {
        if self.taskbar.icon_style != IconStyle::Casino || self.explicit_theme_names.contains(&self.theme) {
            return false;
        }
        let stock = match self.theme.as_str() {
            "glass" => Theme::default(),
            "graphite" => Theme { backdrop: Backdrop::Solid, tint: Rgba(0x2B, 0x2B, 0x2E, 0xFF), ..Theme::default() },
            "black" => Theme { backdrop: Backdrop::Solid, tint: Rgba(0, 0, 0, 0xFF), ..Theme::default() },
            _ => return false,
        };
        let active = self.active_theme();
        // Also protect a colour override made programmatically, outside the
        // config-file parse path. The only stock variation is Windows accent.
        active.backdrop == stock.backdrop && active.tint == stock.tint
            && active.text == stock.text && active.subtext == stock.subtext
            && (self.general.windows_accent || active.accent == stock.accent)
    }

    /// Compositing palette for the Notch's actual shell. Preserve the
    /// user-selected opacity (including 100% solid), and keep music tints
    /// and the closed-solid override in App's existing island_theme path.
    pub(crate) fn notch_theme(&self) -> Theme {
        let base = self.island_dock_theme();
        if self.notch_arcade_ace() { base.into_arcade_notch(self.general.windows_accent) } else { base }
    }

    /// A separate paint palette for content: as before, panel drawing uses
    /// the selected theme's baseline opacity, not the compositing override.
    /// Only the Notch entry points use this method.
    pub(crate) fn notch_content_theme(&self) -> Theme {
        let base = self.active_theme().clone();
        if self.notch_arcade_ace() { base.into_arcade_notch(self.general.windows_accent) } else { base }
    }

    pub fn active_theme(&self) -> &Theme {
        self.themes
            .get(&self.theme)
            .or_else(|| self.themes.get("glass"))
            // `add_builtin_themes` always inserts "glass", so this cannot fail.
            .expect("built-in glass theme is always present")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConfigError {
    pub line: Option<usize>,
    pub message: String,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(l) => write!(f, "config.toml line {l}: {}", self.message),
            None => write!(f, "config.toml: {}", self.message),
        }
    }
}

/// Parses config text. Missing keys take defaults; built-in themes are always present.
pub fn parse(text: &str) -> Result<Config, ConfigError> {
    let mut cfg: Config =
        toml::from_str(text).map_err(|e| ConfigError { line: e.span().map(|s| text[..s.start.min(text.len())].matches('\n').count() + 1), message: e.message().to_string() })?;
    cfg.explicit_theme_names = accent::named_in(text).0;
    cfg.add_builtin_themes();
    accent::apply(&mut cfg, text);
    cfg.add_later_panels();
    Ok(cfg)
}

/// `<dir of current exe>\data`, created if missing. Never under %APPDATA%,
/// except for the copy from the Store, which has its own folder there.
pub fn data_dir() -> PathBuf {
    // Windows made that one; after an uninstall it must not come back.
    if let Some(dir) = crate::store::folder() {
        return dir;
    }
    let beside = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("data")));
    let dir = beside.unwrap_or_else(|| PathBuf::from("data"));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.toml")
}

/// Read an actual config. A packaged copy must never fall back to another install's data.
pub fn read_text() -> std::io::Result<String> {
    let path = if crate::store::STORE {
        crate::store::folder().ok_or_else(|| std::io::Error::other("Windows could not find the package data folder"))?.join("config.toml")
    } else {
        config_path()
    };
    std::fs::read_to_string(path)
}

#[derive(Debug)]
pub enum ReloadError {
    Read(std::io::Error),
    Parse(ConfigError),
}

/// An I/O or syntax error never changes the last accepted text or settings.
pub struct ConfigHolder {
    pub current: Config,
    text: Option<String>,
}

impl ConfigHolder {
    pub fn startup(read: std::io::Result<String>) -> (Self, Option<ReloadError>) {
        // Start with a minimal, useful UI, not the usual background services.
        // Without the user's settings, their opt-outs could otherwise be lost.
        let mut current = Config { panels: vec!["tools".into()], ..Config::default() };
        current.clipboard.enabled = false;
        current.notifications.enabled = false;
        current.calendar.notes = false;
        let mut holder = Self { current, text: None };
        // A first run with no file is normal. A lost file after startup isn't.
        let read = match read {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            other => other,
        };
        let error = holder.reload_file(read).err();
        (holder, error)
    }

    pub fn has_confirmed_text(&self) -> bool {
        self.text.is_some()
    }

    pub fn reload_file(&mut self, read: std::io::Result<String>) -> Result<bool, ReloadError> {
        let text = match read {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && self.text.as_deref() == Some("") => return Ok(false),
            other => other.map_err(ReloadError::Read)?,
        };
        if self.text.as_deref() == Some(text.as_str()) {
            return Ok(false);
        }
        self.current = parse(&text).map_err(ReloadError::Parse)?;
        self.text = Some(text);
        Ok(true)
    }

    /// Only repaint colour consumers: no input reset, file writes or panel reconfiguration.
    pub(crate) fn refresh_accent(&mut self) -> bool {
        if !self.current.general.windows_accent || !accent::set(accent::read()) { return false; }
        let Some(config) = self.text.as_deref().and_then(|text| parse(text).ok()) else { return false };
        self.current.themes = config.themes;
        true
    }

    pub fn refresh_wallpaper_theme(&mut self) -> bool {
        if self.current.theme == WALLPAPER_THEME
            && let Some(text) = &self.text
            && let Ok(config) = parse(text)
        {
            self.current = config;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_neutral_casino_derives_only_notch_palettes() {
        for name in ["glass", "graphite", "black"] {
            let cfg = parse(&format!("theme = \"{name}\"")).unwrap();
            let original = cfg.active_theme().clone();
            let content = cfg.notch_content_theme();
            let shell = cfg.notch_theme();
            assert!(cfg.notch_arcade_ace(), "{name}");
            assert!(content.is_arcade_notch() && shell.is_arcade_notch(), "{name}");
            assert_eq!(content.tint.3, original.tint.3, "{name}");
            assert_eq!(content.backdrop, original.backdrop, "{name}");
            assert_eq!(content.accent, Rgba(0xD2, 0xAB, 0x6A, 0xFF));
            assert_eq!(cfg.active_theme(), &original);
            assert_eq!(cfg.island_dock_theme(), original);
            assert!(theme::contrast_ratio(content.text, content.tint) >= 4.5);
            assert!(theme::contrast_ratio(content.subtext, content.tint) >= 4.5);
            assert!(theme::contrast_ratio(content.accent, content.tint) >= 4.5);
        }
    }

    #[test]
    fn arcade_notch_gate_preserves_plain_light_coloured_and_custom_themes() {
        let variations = [
            "[taskbar]\nicon_style = \"plain\"",
            "theme = \"light\"",
            "theme = \"ocean\"",
            "theme = \"wallpaper\"",
            "theme = \"nonexistent\"",
            "theme = \"mine\"\n[themes.mine]\ntint = \"#171A29\"\ntext = \"#F4E8CC\"\nsubtext = \"#B0BACB\"",
            "[themes.glass]\naccent = \"#2BE4EA\"",
            "[themes.glass]\ntint = \"#1C1C1E80\"",
            "theme = \"graphite\"\n[themes.graphite]\nbackdrop = \"solid\"\ntint = \"#2B2B2E\"",
            "theme = \"black\"\n[themes.black]\nbackdrop = \"solid\"\ntint = \"#000000\"",
        ];
        for source in variations {
            let cfg = parse(source).unwrap();
            assert!(!cfg.notch_arcade_ace(), "{source}");
            assert_eq!(cfg.notch_content_theme(), *cfg.active_theme(), "{source}");
            assert_eq!(cfg.notch_theme(), cfg.island_dock_theme(), "{source}");
        }
        let mut custom = Config::default();
        custom.themes.get_mut("glass").unwrap().tint = Rgba(1, 2, 3, 128);
        assert!(!custom.notch_arcade_ace());
        let mut known = Config::default();
        known.themes.get_mut("glass").unwrap().accent = Rgba(1, 2, 3, 255);
        assert!(!known.notch_arcade_ace());
    }

    #[test]
    fn arcade_notch_shell_respects_opacity_and_opted_in_windows_accent() {
        for (percent, glass, a) in [(20, true, 51), (60, true, 153), (100, false, 255)] {
            let cfg = parse(&format!("theme = \"graphite\"\n[island]\nopacity = {percent}")).unwrap();
            let shell = cfg.notch_theme();
            assert!(shell.is_arcade_notch() && cfg.notch_content_theme().is_arcade_notch());
            assert_eq!(shell.tint.3, a);
            assert_eq!(shell.backdrop, if glass { Backdrop::Glass } else { Backdrop::Solid });
            assert_eq!(cfg.notch_content_theme().tint.3, 255);
            assert_eq!(cfg.island_dock_theme().tint, Rgba(0x2B, 0x2B, 0x2E, a));
        }
        // Supply a representatively resolved accent without competing with
        // Windows/Wallpaper globals in parallel tests.
        let mut cfg = Config::default();
        cfg.theme = "graphite".into();
        cfg.general.windows_accent = true;
        let c = Rgba(0x50, 0x82, 0xF0, 255);
        cfg.themes.get_mut("graphite").unwrap().accent = c;
        assert!(cfg.notch_arcade_ace());
        assert_eq!(cfg.notch_theme().accent, c);
        assert_eq!(cfg.notch_content_theme().accent, c);
    }

    #[test]
    fn island_opacity_is_optional_and_leaves_other_surfaces_and_accents_untouched() {
        let plain = parse("theme = \"black\"").unwrap();
        assert_eq!(&plain.island_dock_theme(), plain.active_theme());
        let less = parse("theme = \"black\"\n[island]\nopacity = 60").unwrap();
        assert_eq!(less.island_dock_theme().tint, Rgba(0,0,0,153));
        assert_eq!(less.active_theme().tint.3, 255, "full Notes and Settings are not dimmed");
        assert_eq!(parse("[island]\nopacity = 5").unwrap().island_dock_theme().tint.3, 51);
        assert_eq!(parse("[island]\nopacity = 120").unwrap().island_dock_theme().backdrop, Backdrop::Solid);
        let invalid = parse("[island]\nopacity = nan").unwrap();
        assert_eq!(&invalid.island_dock_theme(), invalid.active_theme());
    }

    #[test]
    fn password_copies_are_left_out_until_switched_on() {
        assert!(!Config::default().clipboard.capture_private);
        assert!(parse("[clipboard]\ncapture_private = true\n").unwrap().clipboard.capture_private);
    }

    #[test]
    fn side_dock_alignment_is_opt_in() {
        assert_eq!(parse("").unwrap().taskbar.vertical_align, VerticalAlign::Centre);
        assert_eq!(parse("[taskbar]\nvertical_align = \"top\"").unwrap().taskbar.vertical_align, VerticalAlign::Top);
        assert_eq!(parse("[taskbar]\nvertical_align = \"centre\"").unwrap().taskbar.vertical_align, VerticalAlign::Centre);
        assert!(parse("[taskbar]\nvertical_align = \"bottom\"").is_err());
    }

    #[test]
    fn taskbar_defaults_off_48_all_monitors_not_imported() {
        let t = Config::default().taskbar;
        assert!(!t.enabled && !t.preview);
        assert_eq!((t.monitors, t.edge, t.height, t.pinned.clone()), (BarMonitors::All, BarEdge::Auto, 48.0, None));
    }

    #[test]
    fn a_config_that_still_sets_the_dock_search_loads() {
        let t = parse("[taskbar]\nenabled = true\nsearch = false\n").unwrap().taskbar;
        assert_eq!(t, TaskbarCfg { enabled: true, ..TaskbarCfg::default() });
    }

    #[test]
    fn the_dock_opens_its_own_start_menu_unless_told_otherwise() {
        assert!(TaskbarCfg::default().start_menu);
        let t = parse("[taskbar]\nstart_menu = false\n").unwrap().taskbar;
        assert_eq!(t, TaskbarCfg { start_menu: false, ..TaskbarCfg::default() });
    }

    #[test]
    fn an_island_dock_gap_defaults_to_8_and_is_clamped() {
        let island = TaskbarCfg { shape: BarShape::Island, ..TaskbarCfg::default() };
        assert_eq!(island.gap_dip(), 8.0);
        assert_eq!(TaskbarCfg { gap: 99.0, ..island }.gap_dip(), 24.0);
    }

    #[test]
    fn the_dock_hangs_flush_from_its_edge_by_default() {
        let t = TaskbarCfg::default();
        assert_eq!((t.shape, t.gap_dip()), (BarShape::Notch, 0.0));
        assert_eq!(parse("[taskbar]\nshape = \"island\"\n").unwrap().taskbar.shape, BarShape::Island);
        let full = parse("[taskbar]\nshape = \"full\"\ngap = 8\n").unwrap().taskbar;
        assert_eq!((full.shape, full.gap_dip()), (BarShape::Full, 0.0));
    }

    #[test]
    fn the_dock_hides_over_maximised_windows_by_default() {
        assert_eq!(TaskbarCfg::default().hiding(), BarHide::Maximized);
        let hiding = |text: &str| parse(text).unwrap().taskbar.hiding();
        assert_eq!(hiding("[taskbar]\nhide = \"always\"\n"), BarHide::Always);
        assert_eq!(hiding("[taskbar]\nautohide = false\nhide = \"always\"\n"), BarHide::Off);
    }

    #[test]
    fn edge_parses_and_defaults_to_auto() {
        assert_eq!(TaskbarCfg::default().edge, BarEdge::Auto);
        assert_eq!(parse("[taskbar]\nedge = \"left\"\n").unwrap().taskbar.edge, BarEdge::Left);
    }

    #[test]
    fn the_music_colour_on_the_island_is_off_until_chosen() {
        assert!(!MusicCfg::default().tint);
        assert!(
            parse(
                "[music]
tint = true
"
            )
            .unwrap()
            .music
            .tint
        );
    }

    #[test]
    fn the_docks_speed_and_show_desktop_are_read() {
        let d = TaskbarCfg::default();
        assert_eq!((d.speed, d.desktop), (BarSpeed::Normal, false));
        let c = parse(
            "[taskbar]
speed = \"calm\"
desktop = true
",
        )
        .unwrap();
        assert_eq!((c.taskbar.speed, c.taskbar.desktop), (BarSpeed::Calm, true));
        assert_eq!(
            parse(
                "[taskbar]
speed = \"quick\"
"
            )
            .unwrap()
            .taskbar
            .speed,
            BarSpeed::Quick
        );
        assert!(BarSpeed::Calm.pace() > BarSpeed::Normal.pace() && BarSpeed::Normal.pace() > BarSpeed::Quick.pace());
        assert_eq!(BarSpeed::Normal.pace(), 1.0);
    }

    #[test]
    fn everything_on_the_dock_grows_and_shrinks_with_its_thickness() {
        let dock = |height| TaskbarCfg { height, ..TaskbarCfg::default() };
        assert_eq!((dock(48.0).height_dip(), dock(48.0).dock_zoom()), (48.0, 1.0));
        assert_eq!((dock(72.0).height_dip(), dock(72.0).dock_zoom()), (48.0, 1.5));
        assert_eq!((dock(24.0).height_dip(), dock(24.0).dock_zoom()), (48.0, 0.5));
        assert_eq!((dock(10.0).height_set(), dock(10.0).dock_zoom()), (24.0, 0.5));
        // Drawn as thick as asked, so what is on it keeps its proportion.
        for h in [24.0, 28.0, 40.0, 60.0, 72.0] {
            assert_eq!(dock(h).height_dip() * dock(h).dock_zoom(), h);
        }
    }

    #[test]
    fn taskbar_section_parses() {
        let c = parse("[taskbar]\nenabled = true\nmonitors = \"primary\"\ngap = 4\nheight = 100\npinned = ['C:\\x.exe']\n").unwrap();
        assert!(c.taskbar.enabled);
        assert_eq!((c.taskbar.monitors, c.taskbar.gap), (BarMonitors::Primary, 4.0));
        assert_eq!(c.taskbar.height_set(), 72.0);
        assert_eq!(c.taskbar.pinned, Some(vec!["C:\\x.exe".to_string()]));
    }

    #[test]
    fn the_new_dock_and_island_options_default_to_todays_look() {
        let d = parse("").unwrap();
        assert!(d.taskbar.desktop_line, "Show desktop keeps its line");
        assert!(!d.taskbar.under, "maximised windows stop beside a dock that stays");
        assert!(!d.taskbar.wheel_volume, "the wheel over the dock does nothing");
        assert!(!d.island.music_line, "music shows on the closed island");
        let c = parse("[taskbar]\ndesktop_line = false\nunder = true\nwheel_volume = true\n[island]\nmusic_line = true").unwrap();
        assert!(!c.taskbar.desktop_line && c.taskbar.under && c.taskbar.wheel_volume && c.island.music_line);
    }

    #[test]
    fn only_a_dock_that_stays_and_is_not_floated_over_keeps_room() {
        let room = |toml: &str| parse(toml).unwrap().taskbar.keeps_room();
        assert!(!room(""), "auto-hide gives windows the whole screen");
        assert!(room("[taskbar]\nautohide = false"));
        assert!(!room("[taskbar]\nautohide = false\nunder = true"));
    }

    #[test]
    fn the_tray_icon_key_of_newer_versions_is_known() {
        assert!(parse("").unwrap().general.show_tray_icon);
        assert!(!parse("[general]\nshow_tray_icon = false\n").unwrap().general.show_tray_icon);
    }

    #[test]
    fn the_battery_opens_the_island_unless_windows_is_chosen() {
        assert_eq!(parse("").unwrap().taskbar.battery, BatteryOpens::Dock);
        assert_eq!(parse("[taskbar]\nbattery = \"windows\"").unwrap().taskbar.battery, BatteryOpens::Windows);
    }

    #[test]
    fn the_language_follows_windows_unless_chosen() {
        assert_eq!(parse("").unwrap().general.language, "system");
        assert_eq!(parse("[general]\nlanguage = \"pt-BR\"").unwrap().general.language, "pt-BR");
        // A language we don't have isn't an error: it follows Windows.
        let odd = parse("[general]\nlanguage = \"tlh\"").expect("unknown language still loads");
        assert_eq!(crate::i18n::resolve(&odd.general.language, "ja-JP"), crate::i18n::Lang::Ja);
        assert!(parse("[general]\nlanguage = 3").is_err());
    }

    #[test]
    fn empty_text_gives_defaults() {
        let c = parse("").unwrap();
        assert_eq!(c.panels, default_panels());
        assert!(!c.panels.iter().any(|p| p == "todo"));
        assert!(PANELS.contains(&"todo"));
        assert_eq!(parse("panels = [\"todo\"]\npanels_version = 1").unwrap().panels, ["todo"]);
        assert_eq!(c.theme, "glass");
        assert!(!c.music.lyrics);
        assert_eq!(c.clipboard.max_items, 200);
        assert_eq!(c.island.collapsed_w, 200.0);
        assert_eq!(c.island.shape, Shape::Hanging);
    }

    #[test]
    fn new_tabs_join_an_older_list_once() {
        let panels = |text: &str| parse(text).unwrap().panels;
        assert_eq!(panels("panels = [\"controls\", \"calendar\", \"clipboard\"]"), ["controls", "calendar", "notes", "shelf", "screentime", "clipboard"]);
        assert_eq!(panels("panels = [\"music\", \"tools\"]"), ["music", "notes", "tools", "shelf", "screentime"]);
        assert_eq!(panels("panels = [\"music\", \"tools\"]\npanels_version = 1"), ["music", "tools"]);
    }

    #[test]
    fn user_theme_overrides_builtin_and_builtins_remain() {
        let c = parse("[themes.black]\nbackdrop=\"solid\"\ntint=\"#101010\"").unwrap();
        assert_eq!(c.themes["black"].tint, Rgba(0x10, 0x10, 0x10, 0xFF));
        assert!(c.themes.contains_key("glass"));
    }

    #[test]
    fn themes_are_listed_built_in_ones_first() {
        let c = parse("[themes.aqua]\ntint=\"#101010\"").unwrap();
        let names = c.theme_names();
        assert_eq!((names[0], names[1], *names.last().unwrap()), ("wallpaper", "glass", "aqua"));
        assert_eq!(names.len(), c.themes.len());
        assert_eq!(parse("theme = \"ocean\"").unwrap().active_theme().accent, Rgba(0x66, 0xCC, 0xFF, 0xFF));
    }

    #[test]
    fn unknown_key_is_error_with_line() {
        let e = parse("theme = \"glass\"\ntheem = \"x\"").unwrap_err();
        assert_eq!(e.line, Some(2));
    }

    #[test]
    fn bad_color_is_error() {
        assert!(parse("[themes.x]\ntint=\"blue\"").is_err());
    }

    #[test]
    fn reload_keeps_last_good_on_error() {
        let (mut h, error) = ConfigHolder::startup(Ok("theme=\"black\"".into()));
        assert!(error.is_none());
        assert!(matches!(h.reload_file(Ok("theme = ".into())), Err(ReloadError::Parse(_))));
        assert_eq!(h.current.theme, "black");
    }

    #[test]
    fn read_errors_do_not_apply_defaults_or_forget_the_last_good_file() {
        use std::io::ErrorKind;
        let text = "[general]\nstart_with_windows = false\n[taskbar]\nenabled = true";
        let (mut h, error) = ConfigHolder::startup(Ok(text.into()));
        assert!(error.is_none());
        for kind in [ErrorKind::PermissionDenied, ErrorKind::NotFound, ErrorKind::InvalidData] {
            assert!(matches!(h.reload_file(Err(kind.into())), Err(ReloadError::Read(_))));
            assert!(!h.current.general.start_with_windows);
            assert!(h.current.taskbar.enabled);
        }
        assert!(!h.reload_file(Ok(text.into())).unwrap());
        assert!(h.reload_file(Ok(String::new())).unwrap());
        assert!(h.current.general.start_with_windows);
        assert!(!h.current.taskbar.enabled);
    }

    #[test]
    fn startup_distinguishes_missing_from_unreadable_and_accepts_a_later_read() {
        use std::io::ErrorKind;
        let (mut fresh, error) = ConfigHolder::startup(Err(ErrorKind::NotFound.into()));
        assert!(error.is_none());
        assert!(!fresh.reload_file(Err(ErrorKind::NotFound.into())).unwrap());
        let (mut unreadable, error) = ConfigHolder::startup(Err(ErrorKind::PermissionDenied.into()));
        assert!(matches!(error, Some(ReloadError::Read(_))));
        assert!(!unreadable.has_confirmed_text());
        assert_eq!(unreadable.current.panels, ["tools"]);
        assert!(!unreadable.current.clipboard.enabled);
        assert!(!unreadable.current.notifications.enabled);
        assert!(!unreadable.current.calendar.notes);
        assert!(unreadable.reload_file(Ok(String::new())).unwrap());
        assert!(unreadable.has_confirmed_text());
        assert_eq!(unreadable.current.panels, default_panels());
    }

    #[test]
    fn island_defaults_include_hover_dwell_and_slim_dodge() {
        let i = parse("").unwrap().island;
        assert_eq!(i.hover_delay_ms, 250);
        assert_eq!(i.dodge, Dodge::Slim);
        assert_eq!(i.open_on, OpenOn::Hover);
        assert_eq!(parse("[island]\nopen_on = \"click\"").unwrap().island.open_on, OpenOn::Click);
        assert_eq!((i.slim_w, i.slim_h), (120.0, 6.0));
        assert_eq!(
            parse(
                "[island]
dodge = \"off\""
            )
            .unwrap()
            .island
            .dodge,
            Dodge::Off
        );
    }

    #[test]
    fn parse_accepts_utf8_bom_from_editors() {
        assert_eq!(parse("\u{FEFF}theme = \"black\"").unwrap().theme, "black");
    }

    #[test]
    fn unknown_theme_name_falls_back_to_glass() {
        let c = parse("theme=\"nope\"").unwrap();
        assert_eq!(c.active_theme().backdrop, Backdrop::Glass);
    }
}
