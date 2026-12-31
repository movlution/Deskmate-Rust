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
pub use theme::{BALATRO_THEME, Theme, WALLPAPER_THEME, set_wallpaper_theme};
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

/// Sparse, typed theme-owned visual profile. Missing values inherit the
/// original global settings, never the previous theme's effective settings.
/// The schema cannot include shell ownership, input, pins, data or other
/// functional fields: serde rejects those along with any unknown keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeProfile {
    pub taskbar: TaskbarThemeProfile,
    pub island: IslandThemeProfile,
    pub music: MusicThemeProfile,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TaskbarThemeProfile {
    pub shape: Option<BarShape>,
    pub vertical_align: Option<VerticalAlign>,
    pub zoom: Option<bool>,
    pub zoom_size: Option<f32>,
    pub height: Option<f32>,
    pub gap: Option<f32>,
    pub speed: Option<BarSpeed>,
    pub window_effect: Option<ProfileWindowEffect>,
    pub icon_style: Option<IconStyle>,
    pub hover: Option<HoverLook>,
    pub marks: Option<RunningMarks>,
    pub desktop_line: Option<bool>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IslandThemeProfile {
    pub shape: Option<Shape>,
    pub collapsed_w: Option<f32>,
    pub collapsed_h: Option<f32>,
    pub expanded_w: Option<f32>,
    pub expanded_h: Option<f32>,
    pub radius_collapsed: Option<f32>,
    pub radius_expanded: Option<f32>,
    pub top_offset: Option<f32>,
    pub slim_w: Option<f32>,
    pub slim_h: Option<f32>,
    pub solid: Option<bool>,
    pub opacity: Option<f32>,
    pub idle: Option<Idle>,
    pub music_line: Option<bool>,
}

/// Persisted profile selection. `theme` follows the named design family
/// as it evolves; old manual engine choices remain readable and effective.
/// The runtime receives only the resolved WindowEffect, never this token.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProfileWindowEffect {
    Theme,
    Casino,
    Glide,
    Off,
}

impl ProfileWindowEffect {
    fn of(effect: WindowEffect) -> Self {
        match effect {
            WindowEffect::Casino => Self::Casino,
            WindowEffect::Glide => Self::Glide,
            WindowEffect::Off => Self::Off,
        }
    }

    fn resolve(self, native: WindowEffect) -> WindowEffect {
        match self {
            Self::Theme => native,
            Self::Casino => WindowEffect::Casino,
            Self::Glide => WindowEffect::Glide,
            Self::Off => WindowEffect::Off,
        }
    }
}

/// Historical pre-profile defaults were Casino/Cards/Chips for everyone.
/// Those defaults were never proof of a chosen theme design. Preserve
/// only divergent legacy preferences (especially a disabled effect) in
/// memory; explicit profile fields always override them. No file write.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct LegacyStyleChoices {
    icon_style: Option<IconStyle>,
    hover: Option<HoverLook>,
    marks: Option<RunningMarks>,
    window_effect: Option<WindowEffect>,
}

impl LegacyStyleChoices {
    fn capture(t: &TaskbarCfg) -> Self {
        Self {
            icon_style: (t.icon_style != IconStyle::Casino).then_some(t.icon_style),
            hover: (t.hover != HoverLook::Cards).then_some(t.hover),
            marks: (t.marks != RunningMarks::Chips).then_some(t.marks),
            window_effect: (t.window_effect != WindowEffect::Casino).then_some(t.window_effect),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ThemeStyle {
    pub icon_style: IconStyle,
    pub hover: HoverLook,
    pub marks: RunningMarks,
    pub window_effect: WindowEffect,
}

impl ThemeStyle {
    const BALATRO: Self = Self { icon_style: IconStyle::Casino, hover: HoverLook::Cards, marks: RunningMarks::Chips, window_effect: WindowEffect::Casino };
    const NEUTRAL: Self = Self { icon_style: IconStyle::Plain, hover: HoverLook::Zoom, marks: RunningMarks::Lines, window_effect: WindowEffect::Glide };

    fn apply(self, target: &mut TaskbarCfg, old: LegacyStyleChoices) {
        target.icon_style=old.icon_style.unwrap_or(self.icon_style);
        target.hover=old.hover.unwrap_or(self.hover);
        target.marks=old.marks.unwrap_or(self.marks);
        target.window_effect=old.window_effect.unwrap_or(self.window_effect);
    }
}

/// Tint follows the selected visual profile; lyrics, providers and other
/// playback behavior are deliberately left in the global MusicCfg.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MusicThemeProfile {
    pub tint: Option<bool>,
}

// Each section has one explicit key set used for capture, merge and
// Settings routing. All fields are Copy and share the base config's types.
macro_rules! visual_section {
    ($profile:ident, $base:ident, [$($field:ident),* $(,)?], [$($optional:ident),* $(,)?]) => {
        impl $profile {
            fn accepts(key: &str) -> bool {
                matches!(key, $(stringify!($field))|* $(| stringify!($optional))*)
            }

            fn capture(base: &$base) -> Self {
                Self { $($field: Some(base.$field),)* $($optional: base.$optional,)* }
            }

            fn apply(&self, base: &mut $base) {
                $(if let Some(v) = self.$field { base.$field = v; })*
                $(if let Some(v) = self.$optional { base.$optional = Some(v); })*
            }
        }
    };
}
impl TaskbarThemeProfile {
    fn accepts(key:&str)->bool {
        matches!(key,"shape"|"vertical_align"|"zoom"|"zoom_size"|"height"|"gap"|"speed"|
            "window_effect"|"icon_style"|"hover"|"marks"|"desktop_line")
    }

    fn capture(t:&TaskbarCfg)->Self {
        Self{shape:Some(t.shape),vertical_align:Some(t.vertical_align),zoom:Some(t.zoom),zoom_size:Some(t.zoom_size),
            height:Some(t.height),gap:Some(t.gap),speed:Some(t.speed),window_effect:Some(ProfileWindowEffect::of(t.window_effect)),
            icon_style:Some(t.icon_style),hover:Some(t.hover),marks:Some(t.marks),desktop_line:Some(t.desktop_line)}
    }

    fn apply(&self,t:&mut TaskbarCfg,native:WindowEffect) {
        macro_rules! set { ($($field:ident),*$(,)?)=>{$(if let Some(v)=self.$field { t.$field=v; })*}; }
        set!(shape,vertical_align,zoom,zoom_size,height,gap,speed,icon_style,hover,marks,desktop_line);
        if let Some(effect)=self.window_effect { t.window_effect=effect.resolve(native); }
    }
}
visual_section!(IslandThemeProfile, IslandCfg,
    [shape, collapsed_w, collapsed_h, expanded_w, expanded_h, radius_collapsed,
        radius_expanded, top_offset, slim_w, slim_h, solid, idle, music_line], [opacity]);
visual_section!(MusicThemeProfile, MusicCfg, [tint], []);

impl ThemeProfile {
    fn capture(taskbar: &TaskbarCfg, island: &IslandCfg, music: &MusicCfg) -> Self {
        Self { taskbar: TaskbarThemeProfile::capture(taskbar), island: IslandThemeProfile::capture(island),
            music: MusicThemeProfile::capture(music) }
    }

    fn apply(&self, taskbar: &mut TaskbarCfg, island: &mut IslandCfg, music: &mut MusicCfg, native: WindowEffect) {
        self.taskbar.apply(taskbar,native);
        self.island.apply(island);
        self.music.apply(music);
    }

    /// A baseline snapshot is complete, except optional opacity can itself
    /// be absent. Reset it before applying the captured values.
    fn restore_baseline(&self, taskbar: &mut TaskbarCfg, island: &mut IslandCfg, music: &mut MusicCfg) {
        island.opacity = None;
        self.apply(taskbar, island, music, WindowEffect::Off);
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
    /// Built-in Indonesian national holidays, joint leave and commemorative days.
    pub indonesia: bool,
    /// Built-in UN international days and major global observances.
    pub international: bool,
}

impl Default for CalendarCfg {
    fn default() -> Self {
        Self { notes: true, indonesia: false, international: false }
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

#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TaskUpdateSpeed {
    High,
    #[default]
    Normal,
    Low,
    Paused,
}

impl TaskUpdateSpeed {
    pub fn interval_ms(self) -> Option<u64> {
        match self {
            TaskUpdateSpeed::High => Some(500),
            TaskUpdateSpeed::Normal => Some(1000),
            TaskUpdateSpeed::Low => Some(2000),
            TaskUpdateSpeed::Paused => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            TaskUpdateSpeed::High => "high",
            TaskUpdateSpeed::Normal => "normal",
            TaskUpdateSpeed::Low => "low",
            TaskUpdateSpeed::Paused => "paused",
        }
    }

    pub fn next(self) -> Self {
        match self {
            TaskUpdateSpeed::High => TaskUpdateSpeed::Normal,
            TaskUpdateSpeed::Normal => TaskUpdateSpeed::Low,
            TaskUpdateSpeed::Low => TaskUpdateSpeed::Paused,
            TaskUpdateSpeed::Paused => TaskUpdateSpeed::High,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TaskMgrCfg {
    pub rows: usize,
    pub sort: SortBy,
    pub replace_windows: bool,
    pub always_on_top: bool,
    pub update_speed: TaskUpdateSpeed,
}

impl Default for TaskMgrCfg {
    fn default() -> Self {
        Self { rows: 8, sort: SortBy::Cpu, replace_windows: false, always_on_top: false, update_speed: TaskUpdateSpeed::Normal }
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
#[serde(default = "Config::raw_default", deny_unknown_fields)]
pub struct Config {
    pub general: General,
    pub island: IslandCfg,
    pub theme: String,
    pub themes: BTreeMap<String, Theme>,
    /// Per-theme visual settings. Raw sparse values remain intact when
    /// inactive, even when a previous profile is fully resolved at runtime.
    pub theme_profiles: BTreeMap<String, ThemeProfile>,
    /// Captured only when there is a profile to resolve. Never serialized or
    /// used for shell/functional keys. A preview theme switch reuses this
    /// baseline rather than inheriting the previous theme's appearance.
    #[serde(skip)]
    theme_baseline: Option<ThemeProfile>,
    #[serde(skip)]
    legacy_style: LegacyStyleChoices,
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
        let mut c=Self::raw_default();
        c.resolve_theme_profile();
        c
    }
}

impl Config {
    /// Deserialize legacy raw settings against the historical defaults,
    /// then resolve the chosen family once. Never interpret the already
    /// resolved default Glass style as explicit legacy overrides.
    fn raw_default() -> Self {
        let mut c = Self {
            general: General::default(),
            island: IslandCfg::default(),
            theme: "glass".into(),
            themes: BTreeMap::new(),
            theme_profiles: BTreeMap::new(),
            theme_baseline: None,
            legacy_style: LegacyStyleChoices::default(),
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

    /// Stable allowlist for settings routing and validation. No dotted key
    /// or unexpected section is treated as a theme-owned visual setting.
    pub(crate) fn is_theme_visual_key(table: &str, key: &str) -> bool {
        match table {
            "taskbar" => TaskbarThemeProfile::accepts(key),
            "island" => IslandThemeProfile::accepts(key),
            "music" => MusicThemeProfile::accepts(key),
            _ => false,
        }
    }

    /// Scope profile edits to this exact, canonical selection. Unknown
    /// names may display Glass as their fallback palette, but their writes
    /// stay isolated under their own name instead of modifying Glass.
    pub(crate) fn theme_profile_id(&self) -> &str {
        self.selected_theme_name()
    }

    pub(crate) fn theme_style(&self) -> ThemeStyle {
        if self.is_stock_balatro() { ThemeStyle::BALATRO } else { ThemeStyle::NEUTRAL }
    }

    pub(crate) fn theme_window_effect(&self) -> WindowEffect {
        self.theme_style().window_effect
    }

    fn legacy_graphite_profile_applies(&self, name:&str)->bool {
        name == BALATRO_THEME && !self.explicit_theme_names.contains("graphite")
            && !self.explicit_theme_names.contains(BALATRO_THEME) && !self.themes.contains_key("graphite")
    }

    /// The actual saved intent, not merely the currently resolved engine.
    /// Fixed Casino/Glide can match today's design but do not future-follow.
    pub(crate) fn profile_window_effect_mode(&self)->ProfileWindowEffect {
        let name=self.theme_profile_id();
        self.theme_profiles.get(name).and_then(|p|p.taskbar.window_effect)
            .or_else(||if self.legacy_graphite_profile_applies(name) {
                self.theme_profiles.get("graphite").and_then(|p|p.taskbar.window_effect)
            } else { None })
            .or_else(||self.legacy_style.window_effect.map(ProfileWindowEffect::of))
            .unwrap_or(ProfileWindowEffect::Theme)
    }

    pub(crate) fn window_effect_follows_theme(&self)->bool {
        self.profile_window_effect_mode()==ProfileWindowEffect::Theme
    }

    fn resolve_theme_profile(&mut self) {
        if self.theme_profiles.is_empty() {
            if let Some(base) = self.theme_baseline.take() {
                base.restore_baseline(&mut self.taskbar, &mut self.island, &mut self.music);
            }
        } else {
            let base = self.theme_baseline.unwrap_or_else(|| ThemeProfile::capture(&self.taskbar, &self.island, &self.music));
            self.theme_baseline = Some(base);
            base.restore_baseline(&mut self.taskbar, &mut self.island, &mut self.music);
        }

        let native=self.theme_style();
        native.apply(&mut self.taskbar,self.legacy_style);
        let name = self.theme_profile_id().to_owned();
        // A hand-authored old stock Graphite profile follows its migrated
        // name, but never consumes a real custom Graphite/Balatro profile.
        // Canonical sparse overrides win field-by-field. Both tables stay
        // untouched in the raw map and TOML.
        if self.legacy_graphite_profile_applies(&name) {

            if let Some(profile) = self.theme_profiles.get("graphite") {
                profile.apply(&mut self.taskbar, &mut self.island, &mut self.music, native.window_effect);
            }
        }
        if let Some(profile) = self.theme_profiles.get(&name) {
            profile.apply(&mut self.taskbar, &mut self.island, &mut self.music, native.window_effect);
        }
    }

    /// For an isolated Settings preview or programmatic test: select a
    /// different theme and resolve it from the raw baseline. Does not save
    /// anything or change the user-selected theme on another Config.
    pub(crate) fn select_preview_theme(&mut self, name: &str) {
        self.theme = name.to_owned();
        self.theme = self.selected_theme_name().to_owned();
        self.resolve_theme_profile();
    }

    /// For visual save receipts: a new sparse override equal to the current
    /// inherited value may be stored, but is not an effective visual change.
    /// Ignore only the profile storage and baseline, not active/global state.
    pub(crate) fn same_effective_settings(&self, other: &Self) -> bool {
        // The simplified choice distinguishes following the theme from a
        // pinned engine, even if their present rendering happens to agree.
        if self.profile_window_effect_mode()!=other.profile_window_effect_mode() {return false;}
        let mut a = self.clone();
        let mut b = other.clone();
        a.theme_profiles.clear();
        b.theme_profiles.clear();
        a.theme_baseline = None;
        b.theme_baseline = None;
        a.legacy_style = LegacyStyleChoices::default();
        b.legacy_style = LegacyStyleChoices::default();
        // Historically accepted NaN metrics/opacity may be ignored or
        // clamped by their consumer. The exact same signed NaN is not a
        // fresh edit in a different control's visual acknowledgment.
        fn equivalent_nan(x:&mut f32,y:&mut f32) {
            if x.is_nan() && y.is_nan() && x.is_sign_negative()==y.is_sign_negative() {
                *x=0.0;*y=0.0;
            }
        }
        macro_rules! metrics { ($section:ident,$($field:ident),*)=>{
            $(equivalent_nan(&mut a.$section.$field,&mut b.$section.$field);)*
        }; }
        metrics!(taskbar,height,gap,zoom_size);
        metrics!(island,collapsed_w,collapsed_h,expanded_w,expanded_h,radius_collapsed,radius_expanded,top_offset,slim_w,slim_h);
        if let (Some(x),Some(y))=(&mut a.island.opacity,&mut b.island.opacity) {equivalent_nan(x,y);}
        a == b
    }

    /// Settings' stock Balatro thumbnail advertises its design-default gold,
    /// while the live preview and actual surfaces use active_theme() and
    /// thus honour an opted-in Windows accent. Custom themes, including a
    /// custom table with the canonical name, keep their literal swatches.
    pub(crate) fn theme_swatch(&self, name: &str) -> Option<Theme> {
        let actual = self.themes.get(name)?;
        if name == BALATRO_THEME && !self.explicit_theme_names.contains(name) {
            let stock = theme::balatro_theme();
            if actual.backdrop == stock.backdrop && actual.tint == stock.tint
                && actual.text == stock.text && actual.subtext == stock.subtext
                && (self.general.windows_accent || actual.accent == stock.accent) {
                return Some(stock);
            }
        }
        Some(actual.clone())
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

    /// Balatro's local decorative language belongs to stock Balatro alone,
    /// and follows the selected profile's independent Casino/Plain choice.
    /// Other themes retain their own palette and independent icon/window
    /// effects until deliberately designed, never Balatro's decoration.
    pub(crate) fn notch_arcade_ace(&self) -> bool {
        self.is_stock_balatro() && self.taskbar.icon_style == IconStyle::Casino
    }

    /// Decorative identity is independent of the effect engine: legacy
    /// Casino opt-in on another theme cannot acquire Balatro-specific art.
    pub(crate) fn is_stock_balatro(&self) -> bool {
        let name = self.selected_theme_name();
        if name != BALATRO_THEME || self.explicit_theme_names.contains(name) {
            return false;
        }
        let stock = theme::balatro_theme();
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

    /// A legacy name without a corresponding custom table denotes the
    /// replacement built-in. Also covers programmatically chosen old
    /// stock Graphite, without creating a duplicate theme/swatches row.
    fn selected_theme_name(&self) -> &str {
        if self.theme == "graphite" && !self.themes.contains_key("graphite")
            && !self.explicit_theme_names.contains(BALATRO_THEME) {
            BALATRO_THEME
        } else {
            &self.theme
        }
    }

    pub fn active_theme(&self) -> &Theme {
        self.themes
            .get(self.selected_theme_name())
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
    // Parse old built-in Graphite as a canonical Balatro selection in
    // memory. ConfigHolder retains the original text; Settings writes a
    // new key only on a deliberate theme edit. A custom Graphite is not
    // a legacy built-in and must still own its name and colours.
    if cfg.theme == "graphite" && !cfg.explicit_theme_names.contains("graphite") {
        if cfg.explicit_theme_names.contains(BALATRO_THEME) {
            // A custom Balatro predating this release is unrelated to
            // stock Graphite. Keep the old selection/appearance and one
            // compatibility row until the user chooses another theme.
            // Do not overwrite either user's table or create a default
            // Graphite duplicate in ordinary (non-collision) configs.
            cfg.themes.entry("graphite".to_string()).or_insert_with(theme::legacy_graphite_theme);
        } else {
            cfg.theme = BALATRO_THEME.to_string();
        }
    }
    cfg.add_builtin_themes();
    accent::apply(&mut cfg, text);
    cfg.legacy_style=LegacyStyleChoices::capture(&cfg.taskbar);
    cfg.resolve_theme_profile();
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
    fn only_stock_balatro_casino_derives_its_notch_palette() {
        for name in [BALATRO_THEME, "graphite"] {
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
            "theme = \"glass\"",
            "theme = \"black\"",
            "theme = \"light\"",
            "theme = \"ocean\"",
            "theme = \"wallpaper\"",
            "theme = \"nonexistent\"",
            "theme = \"mine\"\n[themes.mine]\ntint = \"#171A29\"\ntext = \"#F4E8CC\"\nsubtext = \"#B0BACB\"",
            "[themes.glass]\naccent = \"#2BE4EA\"",
            "[themes.glass]\ntint = \"#1C1C1E80\"",
            "theme = \"graphite\"\n[themes.graphite]\nbackdrop = \"solid\"\ntint = \"#2B2B2E\"",
            "theme = \"balatro\"\n[taskbar]\nicon_style = \"plain\"",
            "theme = \"balatro\"\n[themes.balatro]\nbackdrop = \"solid\"\ntint = \"#171A29\"\ntext = \"#F4E8CC\"\nsubtext = \"#B0BACB\"\naccent = \"#D2AB6A\"",
            "theme = \"black\"\n[themes.black]\nbackdrop = \"solid\"\ntint = \"#000000\"",
        ];
        for source in variations {
            let cfg = parse(source).unwrap();
            assert!(!cfg.notch_arcade_ace(), "{source}");
            assert_eq!(cfg.notch_content_theme(), *cfg.active_theme(), "{source}");
            assert_eq!(cfg.notch_theme(), cfg.island_dock_theme(), "{source}");
        }
        let mut custom = Config::default();
        custom.theme=BALATRO_THEME.into();
        custom.themes.get_mut(BALATRO_THEME).unwrap().tint = Rgba(1, 2, 3, 128);
        assert!(!custom.notch_arcade_ace());
        let mut known = Config::default();
        known.theme=BALATRO_THEME.into();
        known.themes.get_mut(BALATRO_THEME).unwrap().accent = Rgba(1, 2, 3, 255);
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
            assert_eq!(cfg.island_dock_theme().tint, Rgba(0x17, 0x1A, 0x29, a));
        }
        // Supply a representatively resolved accent without competing with
        // Windows/Wallpaper globals in parallel tests.
        let mut cfg = Config::default();
        cfg.select_preview_theme(BALATRO_THEME);
        cfg.general.windows_accent = true;
        let c = Rgba(0x50, 0x82, 0xF0, 255);
        cfg.themes.get_mut(BALATRO_THEME).unwrap().accent = c;
        assert!(cfg.notch_arcade_ace());
        assert_eq!(cfg.notch_theme().accent, c);
        assert_eq!(cfg.notch_content_theme().accent, c);
        assert_eq!(cfg.theme_swatch(BALATRO_THEME).unwrap().accent,Rgba(0xD2,0xAB,0x6A,255));
        assert_eq!(cfg.active_theme().accent,c,"only the thumbnail uses the stock design accent");
        assert_eq!(cfg.theme_swatch("light").unwrap(),cfg.themes["light"]);
    }

    #[test]
    fn stock_graphite_becomes_one_balatro_slot_and_canonical_selection() {
        let canonical=parse("theme = \"balatro\"").unwrap();
        let old=parse("theme = \"graphite\"").unwrap();
        let expected=Theme{backdrop:Backdrop::Solid,tint:Rgba(0x17,0x1A,0x29,255),
            text:Rgba(0xF4,0xE8,0xCC,255),subtext:Rgba(0xB0,0xBA,0xCB,255),accent:Rgba(0xD2,0xAB,0x6A,255)};
        assert_eq!(old.theme,BALATRO_THEME);
        assert_eq!(canonical.theme,BALATRO_THEME);
        assert_eq!(old.active_theme(),&expected);
        assert_eq!(canonical.active_theme(),&expected);
        assert_eq!(old.theme_names(),["wallpaper","glass","black",BALATRO_THEME,"light","ocean","forest","sunset","rose","violet"]);
        assert!(!old.themes.contains_key("graphite"));
        let mut programmatic=Config::default();
        programmatic.select_preview_theme("graphite");
        assert_eq!(programmatic.active_theme(),&expected);
        assert!(programmatic.notch_arcade_ace());

        let plain=parse("theme = \"balatro\"\n[taskbar]\nicon_style = \"plain\"\nwindow_effect = \"off\"").unwrap();
        assert_eq!(plain.active_theme(),&expected);
        assert_eq!(plain.notch_content_theme(),expected);
        assert!(!plain.notch_arcade_ace());
        assert_eq!(plain.taskbar.icon_style,IconStyle::Plain);
        assert_eq!(plain.taskbar.window_effect,WindowEffect::Off);
    }

    #[test]
    fn custom_graphite_and_balatro_keep_name_and_literal_values() {
        let body="[themes.graphite]\nbackdrop = \"solid\"\ntint = \"#231D2EFF\"\ntext = \"#FFFFFF\"\nsubtext = \"#B0B0B0\"\naccent = \"#FF8270\"\n[themes.balatro]\nbackdrop = \"glass\"\ntint = \"#31425AA0\"\naccent = \"#CCAA99\"\n";
        let source=format!("theme = \"graphite\"\n{body}");
        let graphite=parse(&source).unwrap();
        assert_eq!(graphite.theme,"graphite");
        assert_eq!(graphite.theme_names().len(),11);
        assert_eq!(graphite.theme_names().iter().filter(|&&n|n=="graphite").count(),1);
        assert_eq!(graphite.active_theme().tint,Rgba(0x23,0x1D,0x2E,255));
        assert_eq!(graphite.active_theme().accent,Rgba(255,130,112,255));
        assert!(!graphite.notch_arcade_ace());
        let balatro=parse(&format!("theme = \"balatro\"\n{body}")).unwrap();
        assert_eq!(balatro.theme,BALATRO_THEME);
        assert_eq!(balatro.active_theme().backdrop,Backdrop::Glass);
        assert_eq!(balatro.active_theme().tint,Rgba(0x31,0x42,0x5A,0xA0));
        assert_eq!(balatro.active_theme().accent,Rgba(0xCC,0xAA,0x99,255));
        assert_eq!(balatro.theme_swatch(BALATRO_THEME).as_ref(),Some(balatro.active_theme()));
        assert_eq!(balatro.notch_theme(),balatro.island_dock_theme());
        assert!(!balatro.notch_arcade_ace());
        // Collision: never turn an old, unrelated stock Graphite
        // selection into an existing custom Balatro theme.
        let old=parse("theme = \"graphite\"\n[themes.balatro]\ntint = \"#31425AA0\"").unwrap();
        assert_eq!(old.theme,"graphite");
        assert_eq!(old.active_theme(),&theme::legacy_graphite_theme());
        assert_eq!(old.themes[BALATRO_THEME].tint,Rgba(0x31,0x42,0x5A,0xA0));
        assert_eq!(old.theme_names().len(),11);
        assert!(!old.notch_arcade_ace(),"collision Graphite is not stock Balatro");
        assert_eq!(old.theme_swatch(BALATRO_THEME).unwrap(),old.themes[BALATRO_THEME]);
        // Once deliberately selecting another theme, the temporary
        // compatibility row is no longer needed.
        let chose=parse("theme = \"balatro\"\n[themes.balatro]\ntint = \"#31425AA0\"").unwrap();
        assert_eq!(chose.theme,BALATRO_THEME);
        assert_eq!(chose.active_theme().tint,Rgba(0x31,0x42,0x5A,0xA0));
        assert!(!chose.themes.contains_key("graphite"));
        assert!(!chose.notch_arcade_ace());
    }

    #[test]
    fn legacy_theme_reload_keeps_exact_receipt_until_explicit_selection() {
        let source="theme = \"graphite\"\n[taskbar]\nicon_style = \"plain\"\n";
        let (mut h,error)=ConfigHolder::startup(Ok(source.into()));
        assert!(error.is_none());
        assert_eq!(h.current.theme,BALATRO_THEME);
        assert_eq!(h.text.as_deref(),Some(source));
        assert!(!h.reload_file(Ok(source.into())).unwrap());
        assert!(matches!(h.reload_file(Ok("theme = ".into())),Err(ReloadError::Parse(_))));
        assert_eq!(h.text.as_deref(),Some(source));
        let explicit="theme = \"balatro\"\n[taskbar]\nicon_style = \"plain\"\n";
        assert!(h.reload_file(Ok(explicit.into())).unwrap());
        assert_eq!(h.current.theme,BALATRO_THEME);
        assert_eq!(h.text.as_deref(),Some(explicit));
        assert_eq!(h.current.taskbar.icon_style,IconStyle::Plain);
        let custom="theme = \"graphite\"\n[themes.graphite]\ntint = \"#101010\"";
        assert!(h.reload_file(Ok(custom.into())).unwrap());
        assert_eq!(h.current.theme,"graphite");
        assert_eq!(h.current.active_theme().tint,Rgba(0x10,0x10,0x10,255));
    }

    #[test]
    fn every_other_builtin_and_unknown_fallback_retains_its_palette() {
        for (name,tint,accent) in [
            ("glass",Rgba(0x1C,0x1C,0x1E,0x80),theme::ACCENT),
            ("black",Rgba(0,0,0,255),theme::ACCENT),
            ("light",Rgba(0xF2,0xF2,0xF7,0xB3),theme::ACCENT),
            ("ocean",Rgba(0x0B,0x25,0x3B,0xB8),Rgba(0x66,0xCC,0xFF,255)),
            ("forest",Rgba(0x0F,0x29,0x1C,0xB8),Rgba(0x83,0xE3,0xA2,255)),
            ("sunset",Rgba(0x35,0x18,0x14,0xB8),Rgba(0xFF,0xA5,0x6E,255)),
            ("rose",Rgba(0x34,0x13,0x28,0xB8),Rgba(0xFF,0x98,0xC8,255)),
            ("violet",Rgba(0x22,0x18,0x3A,0xB8),Rgba(0xBE,0xA6,0xFF,255)),
        ] {
            let cfg=parse(&format!("theme = \"{name}\"")).unwrap();
            assert_eq!(cfg.theme,name);
            assert_eq!(cfg.active_theme().tint,tint,"{name}");
            assert_eq!(cfg.active_theme().accent,accent,"{name}");
        }
        let unknown=parse("theme = \"unknown\"").unwrap();
        assert_eq!(unknown.theme,"unknown");
        assert_eq!(unknown.active_theme(),&Theme::default());
        assert!(!unknown.notch_arcade_ace());
    }

    #[test]
    fn profile_switch_restores_raw_baseline_and_keeps_functional_settings_global() {
        let text=r##"
theme = "graphite"
[taskbar]
height = 36
gap = 7
speed = "calm"
icon_style = "casino"
enabled = true
autohide = false
under = true
edge = "left"
monitors = "primary"
pinned = ["C:\\Synthetic\\app.exe"]
[island]
expanded_w = 550
opacity = 70
open_on = "click"
hide_in_fullscreen = false
dodge = "off"
hover_delay_ms = 77
[music]
tint = true
lyrics = true
lyrics_backup = true
[theme_profiles.balatro.music]
tint = false
[theme_profiles.balatro.taskbar]
shape = "island"
vertical_align = "top"
zoom = false
zoom_size = 175
height = 54
gap = 11
speed = "quick"
window_effect = "glide"
icon_style = "plain"
hover = "zoom"
marks = "lines"
desktop_line = false
[theme_profiles.balatro.island]
shape = "floating"
collapsed_w = 210
collapsed_h = 30
expanded_w = 660
expanded_h = 350
radius_collapsed = 12
radius_expanded = 25
top_offset = 12
slim_w = 85
slim_h = 8
solid = true
opacity = 55
idle = "line"
music_line = true
[theme_profiles.light.taskbar]
height = 28
speed = "normal"
icon_style = "casino"
[theme_profiles.light.island]
opacity = 85
[theme_profiles."custom.name".taskbar]
height = 62
window_effect = "off"
[themes."custom.name"]
tint = "#123456"
"##;
        let cfg=parse(text).unwrap();
        assert_eq!(cfg.theme_profile_id(),BALATRO_THEME);
        let (t,i)=(&cfg.taskbar,&cfg.island);
        assert_eq!((t.shape,t.vertical_align,t.zoom,t.zoom_size,t.height,t.gap,t.speed,t.window_effect,t.icon_style,t.hover,t.marks,t.desktop_line),
            (BarShape::Island,VerticalAlign::Top,false,175.0,54.0,11.0,BarSpeed::Quick,WindowEffect::Glide,IconStyle::Plain,HoverLook::Zoom,RunningMarks::Lines,false));
        assert_eq!((i.shape,i.collapsed_w,i.collapsed_h,i.expanded_w,i.expanded_h,i.radius_collapsed,i.radius_expanded,i.top_offset,i.slim_w,i.slim_h),
            (Shape::Floating,210.0,30.0,660.0,350.0,12.0,25.0,12.0,85.0,8.0));
        assert_eq!((i.solid,i.opacity,i.idle,i.music_line),(true,Some(55.0),Idle::Line,true));
        assert_eq!((t.enabled,t.autohide,t.under,t.edge,t.monitors),(true,false,true,BarEdge::Left,BarMonitors::Primary));
        assert_eq!(t.pinned.as_ref().unwrap(),&[String::from(r"C:\Synthetic\app.exe")]);
        assert_eq!((i.open_on,i.hide_in_fullscreen,i.dodge,i.hover_delay_ms),(OpenOn::Click,false,Dodge::Off,77));
        assert!(!cfg.notch_arcade_ace(),"Plain in this profile disables decoration");
        assert_eq!((cfg.music.tint,cfg.music.lyrics,cfg.music.lyrics_backup),(false,true,true));

        let mut preview=cfg.clone();
        preview.select_preview_theme("light");
        assert_eq!(preview.theme_profile_id(),"light");
        assert_eq!((preview.taskbar.height,preview.taskbar.speed,preview.taskbar.gap,preview.taskbar.shape,preview.taskbar.icon_style),
            (28.0,BarSpeed::Normal,7.0,BarShape::Notch,IconStyle::Casino));
        assert_eq!((preview.island.expanded_w,preview.island.opacity,preview.island.shape),(550.0,Some(85.0),Shape::Hanging));
        assert_eq!(preview.taskbar.window_effect,WindowEffect::Glide,"uses Light family, not Balatro");
        assert!(!preview.notch_arcade_ace());
        assert_eq!((preview.music.tint,preview.music.lyrics,preview.music.lyrics_backup),(true,true,true));
        preview.select_preview_theme("custom.name");
        assert_eq!(preview.theme_profile_id(),"custom.name");
        assert_eq!((preview.taskbar.height,preview.taskbar.speed,preview.taskbar.window_effect),(62.0,BarSpeed::Calm,WindowEffect::Off));
        assert_eq!(preview.island.opacity,Some(70.0));
        preview.select_preview_theme("ocean");
        assert_eq!((preview.taskbar.height,preview.taskbar.speed,preview.taskbar.zoom),(36.0,BarSpeed::Calm,true));
        assert_eq!((preview.island.expanded_w,preview.island.opacity),(550.0,Some(70.0)));
        preview.select_preview_theme("graphite");
        assert_eq!(preview,cfg,"round trip exactly restores the chosen profile");
    }

    #[test]
    fn profiles_do_not_change_absent_optional_defaults_or_unknown_fallback_scope() {
        let cfg=parse("theme = \"balatro\"\n[theme_profiles.balatro.island]\nopacity = 35\n[theme_profiles.unknown.taskbar]\nheight = 68").unwrap();
        assert_eq!(cfg.island.opacity,Some(35.0));
        assert!(cfg.notch_arcade_ace());
        let mut switch=cfg.clone();
        switch.select_preview_theme("glass");
        assert_eq!(switch.island.opacity,None,"unrelated theme restores absent global opacity");
        assert_eq!(switch.taskbar.height,48.0);
        assert!(!switch.notch_arcade_ace());
        switch.select_preview_theme("unknown");
        assert_eq!(switch.theme_profile_id(),"unknown");
        assert_eq!(switch.active_theme(),&Theme::default());
        assert_eq!(switch.taskbar.height,68.0);
        switch.select_preview_theme("glass");
        assert_eq!(switch.taskbar.height,48.0);
        // A plain default without a profile need not install a baseline
        // snapshot, and temporary programmatic fixture state stays intact.
        let mut direct=Config::default();
        direct.island.collapsed_w=101.0;
        direct.select_preview_theme("light");
        assert_eq!(direct.island.collapsed_w,101.0);
        assert!(direct.theme_baseline.is_none());
        assert!(parse("").unwrap().theme_baseline.is_none());
        let base=parse("").unwrap();
        let mut no_op=base.clone();
        no_op.theme_profiles.insert("glass".into(),ThemeProfile{
            taskbar:TaskbarThemeProfile{height:Some(48.0),..TaskbarThemeProfile::default()},
            ..ThemeProfile::default()
        });
        no_op.resolve_theme_profile();
        assert!(base.same_effective_settings(&no_op));
        no_op.theme_profiles.get_mut("glass").unwrap().taskbar.height=Some(52.0);
        no_op.resolve_theme_profile();
        assert!(!base.same_effective_settings(&no_op));
    }

    #[test]
    fn legacy_profile_fallback_is_sparse_and_never_steals_custom_names() {
        let old=r#"
theme = "graphite"
[theme_profiles.graphite.taskbar]
height = 31
window_effect = "glide"
[theme_profiles.graphite.island]
expanded_w = 620
[theme_profiles.balatro.taskbar]
height = 51
"#;
        let cfg=parse(old).unwrap();
        assert_eq!(cfg.theme_profile_id(),BALATRO_THEME);
        assert_eq!((cfg.taskbar.height,cfg.taskbar.window_effect,cfg.island.expanded_w),(51.0,WindowEffect::Glide,620.0));
        assert_eq!(cfg.theme_profiles["graphite"].taskbar.height,Some(31.0));
        let mut off=cfg.clone();
        off.select_preview_theme("light");
        assert_eq!((off.taskbar.height,off.taskbar.window_effect,off.island.expanded_w),(48.0,WindowEffect::Glide,560.0));
        let custom=parse(&format!("{old}\n[themes.graphite]\ntint = \"#101010\"")).unwrap();
        assert_eq!(custom.theme_profile_id(),"graphite");
        assert_eq!(custom.taskbar.height,31.0);
        let mut profile=custom.clone();
        profile.select_preview_theme(BALATRO_THEME);
        assert_eq!((profile.taskbar.height,profile.taskbar.window_effect,profile.island.expanded_w),(51.0,WindowEffect::Casino,560.0));
        let collision=parse(&format!("{old}\n[themes.balatro]\ntint = \"#223355\"")).unwrap();
        assert_eq!(collision.theme_profile_id(),"graphite");
        assert_eq!(collision.taskbar.height,31.0);
        assert!(!collision.notch_arcade_ace());
        let mut chose=collision.clone();
        chose.select_preview_theme(BALATRO_THEME);
        assert_eq!((chose.taskbar.height,chose.taskbar.window_effect,chose.island.expanded_w),(51.0,WindowEffect::Glide,560.0));
    }

    #[test]
    fn named_family_presets_do_not_inherit_historical_casino_defaults() {
        let fresh=Config::default();
        assert_eq!(fresh.theme_style(),ThemeStyle::NEUTRAL);
        assert_eq!((fresh.taskbar.icon_style,fresh.taskbar.hover,fresh.taskbar.marks,fresh.taskbar.window_effect),
            (IconStyle::Plain,HoverLook::Zoom,RunningMarks::Lines,WindowEffect::Glide));
        let old=r#"
theme = "graphite"
[taskbar]
icon_style = "casino"
hover = "cards"
marks = "chips"
window_effect = "casino"
speed = "calm"
"#;
        let mut cfg=parse(old).unwrap();
        assert!(cfg.is_stock_balatro() && cfg.notch_arcade_ace());
        assert_eq!((cfg.taskbar.icon_style,cfg.taskbar.hover,cfg.taskbar.marks,cfg.taskbar.window_effect),
            (IconStyle::Casino,HoverLook::Cards,RunningMarks::Chips,WindowEffect::Casino));
        assert!(cfg.window_effect_follows_theme());
        cfg.select_preview_theme("light");
        assert_eq!((cfg.taskbar.icon_style,cfg.taskbar.hover,cfg.taskbar.marks,cfg.taskbar.window_effect),
            (IconStyle::Plain,HoverLook::Zoom,RunningMarks::Lines,WindowEffect::Glide));
        assert_eq!(cfg.taskbar.speed,BarSpeed::Calm);
        assert!(!cfg.is_stock_balatro() && !cfg.notch_arcade_ace());
        cfg.select_preview_theme(BALATRO_THEME);
        assert!(cfg.notch_arcade_ace());
        let fresh=parse("theme = \"balatro\"").unwrap();
        assert!(fresh.notch_arcade_ace(),"fresh named Balatro must use its family");
        let manual=parse("theme = \"light\"\n[theme_profiles.light.taskbar]\nicon_style = \"casino\"\nhover = \"cards\"\nmarks = \"chips\"\nwindow_effect = \"casino\"").unwrap();
        assert_eq!(manual.taskbar.icon_style,IconStyle::Casino);
        assert_eq!(manual.taskbar.window_effect,WindowEffect::Casino);
        assert_eq!(manual.profile_window_effect_mode(),ProfileWindowEffect::Casino);
        assert!(!manual.is_stock_balatro() && !manual.notch_arcade_ace(),"legacy explicit choices do not acquire new art");
        let custom=parse("theme = \"balatro\"\n[themes.balatro]\ntint = \"#171A29\"").unwrap();
        assert_eq!(custom.taskbar.icon_style,IconStyle::Plain);
        assert_eq!(custom.theme_window_effect(),WindowEffect::Glide);
        assert!(!custom.notch_arcade_ace());
    }

    #[test]
    fn legacy_opt_out_and_explicit_theme_follow_token_are_distinct() {
        let source=r#"
theme = "balatro"
[taskbar]
window_effect = "off"
icon_style = "plain"
hover = "zoom"
marks = "lines"
"#;
        let mut legacy=parse(source).unwrap();
        assert_eq!(legacy.taskbar.window_effect,WindowEffect::Off);
        assert_eq!(legacy.profile_window_effect_mode(),ProfileWindowEffect::Off);
        assert!(!legacy.window_effect_follows_theme());
        assert_eq!(legacy.taskbar.icon_style,IconStyle::Plain);
        legacy.select_preview_theme("glass");
        assert_eq!(legacy.taskbar.window_effect,WindowEffect::Off,"legacy global accessibility opt-out");
        let follow=parse(&format!("{source}\n[theme_profiles.balatro.taskbar]\nwindow_effect = \"theme\"")).unwrap();
        assert!(follow.window_effect_follows_theme());
        assert_eq!(follow.taskbar.window_effect,WindowEffect::Casino);
        assert_eq!(follow.taskbar.icon_style,IconStyle::Plain,"independent old choices remain");
        let fixed=parse("theme = \"balatro\"\n[theme_profiles.balatro.taskbar]\nwindow_effect = \"casino\"").unwrap();
        let mut next=fixed.clone();
        next.theme_profiles.get_mut(BALATRO_THEME).unwrap().taskbar.window_effect=Some(ProfileWindowEffect::Theme);
        next.resolve_theme_profile();
        assert_eq!(fixed.taskbar.window_effect,next.taskbar.window_effect);
        assert!(!fixed.window_effect_follows_theme());
        assert!(next.window_effect_follows_theme());
        assert!(!fixed.same_effective_settings(&next),"future-follow selection is meaningful state");
        let inherited=parse("theme = \"balatro\"").unwrap();
        let mut same=inherited.clone();
        same.theme_profiles.insert(BALATRO_THEME.into(),ThemeProfile{taskbar:TaskbarThemeProfile{
            window_effect:Some(ProfileWindowEffect::Theme),..Default::default()},..Default::default()});
        same.resolve_theme_profile();
        assert!(inherited.same_effective_settings(&same),"inherited and explicit follow are no-op equivalents");
        let alias=parse("theme = \"graphite\"\n[theme_profiles.graphite.taskbar]\nwindow_effect = \"off\"\n[theme_profiles.balatro.taskbar]\nheight=45").unwrap();
        assert_eq!(alias.profile_window_effect_mode(),ProfileWindowEffect::Off);
        assert_eq!(alias.taskbar.window_effect,WindowEffect::Off);
    }

    #[test]
    fn unchanged_signed_nan_does_not_make_a_profile_noop_look_like_success() {
        let initial=parse("theme=\"balatro\"\n[taskbar]\nzoom_size=nan\n[island]\nopacity=nan").unwrap();
        let mut same=initial.clone();
        same.theme_profiles.insert(BALATRO_THEME.into(),ThemeProfile{
            taskbar:TaskbarThemeProfile{height:Some(initial.taskbar.height),..Default::default()},..Default::default()
        });
        same.resolve_theme_profile();
        assert!(initial.same_effective_settings(&same));
        same.island.opacity=Some(f32::NAN.copysign(-1.0));
        assert!(!initial.same_effective_settings(&same));
    }

    #[test]
    fn typed_profiles_reject_functional_unknown_invalid_or_dotted_keys() {
        let taskbar=["shape","vertical_align","zoom","zoom_size","height","gap","speed","window_effect","icon_style","hover","marks","desktop_line"];
        let island=["shape","collapsed_w","collapsed_h","expanded_w","expanded_h","radius_collapsed","radius_expanded","top_offset","slim_w","slim_h","solid","opacity","idle","music_line"];
        assert!(taskbar.into_iter().all(|key|Config::is_theme_visual_key("taskbar",key)));
        assert!(island.into_iter().all(|key|Config::is_theme_visual_key("island",key)));
        assert!(Config::is_theme_visual_key("music","tint"));
        for (section,key,raw) in [
            ("taskbar","enabled","true"),("taskbar","autohide","true"),("taskbar","under","true"),
            ("taskbar","hide","\"off\""),("taskbar","edge","\"top\""),("taskbar","monitors","\"all\""),
            ("taskbar","pinned","[]"),("taskbar","sound","false"),("taskbar","start_menu","false"),
            ("island","open_on","\"click\""),("island","hide_in_fullscreen","false"),("island","dodge","\"off\""),
            ("island","hover_delay_ms","100"),("island","collapse_delay_ms","100"),("island","unknown","true"),
            ("music","lyrics","true"),("music","lyrics_backup","true"),
        ] {
            assert!(!Config::is_theme_visual_key(section,key));
            // Reject even a dormant profile, before applying any values.
            let bad=format!("[theme_profiles.light.{section}]\n{key} = {raw}");
            assert!(parse(&bad).is_err(),"{bad}");
        }
        assert!(!Config::is_theme_visual_key("general","windows_accent"));
        assert!(!Config::is_theme_visual_key("theme_profiles.balatro.taskbar","height"));
        for malformed in [
            "[theme_profiles.balatro.taskbar]\nspeed = \"fastest\"",
            "[theme_profiles.balatro.taskbar]\nheight = \"large\"",
            "[theme_profiles.light.island]\nshape = \"triangle\"",
            "[theme_profiles.light.island]\nopacity = true",
            "[theme_profiles.light.music]\ntint = \"blue\"",
            "[theme_profiles.light]\nextra = true",
            "[theme_profiles.light.taskbar]\nheight.other = 12",
        ] { assert!(parse(malformed).is_err(),"{malformed}"); }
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
        assert_eq!(t, TaskbarCfg { enabled: true, ..Config::default().taskbar });
    }

    #[test]
    fn the_dock_opens_its_own_start_menu_unless_told_otherwise() {
        assert!(TaskbarCfg::default().start_menu);
        let t = parse("[taskbar]\nstart_menu = false\n").unwrap().taskbar;
        assert_eq!(t, TaskbarCfg { start_menu: false, ..Config::default().taskbar });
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
    fn calendar_presets_default_off_and_parse_from_toml() {
        let def = CalendarCfg::default();
        assert!(def.notes);
        assert!(!def.indonesia && !def.international);
        assert!(!TaskMgrCfg::default().replace_windows);
        let parsed = parse("[calendar]\nindonesia = true\ninternational = true\n").unwrap().calendar;
        assert!(parsed.notes && parsed.indonesia && parsed.international);
    }

    #[test]
    fn unknown_theme_name_falls_back_to_glass() {
        let c = parse("theme=\"nope\"").unwrap();
        assert_eq!(c.active_theme().backdrop, Backdrop::Glass);
    }
}
