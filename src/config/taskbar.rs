//! The `[taskbar]` section: the dock's screens, edge, hiding, speed, size
//! and what its buttons open.

use super::*;

/// Relative start of the application rail on a vertical dock only.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum VerticalAlign {
    #[default]
    Centre,
    Top,
}

/// Which monitors get a taskbar.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BarMonitors {
    #[default]
    All,
    Primary,
}

/// Which screen edge the taskbar sits on.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BarEdge {
    /// The same edge as Windows' own taskbar.
    #[default]
    Auto,
    Bottom,
    Top,
    Left,
    Right,
}

/// When the dock tucks itself into its edge. (It always makes way for a
/// fullscreen app.)
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BarHide {
    /// Never: maximised windows stop beside it.
    Off,
    /// While a window is maximised, or snapped under the dock.
    #[default]
    Maximized,
    /// Always, until the pointer calls it.
    Always,
}

/// What a click on the dock's battery opens.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BatteryOpens {
    #[default]
    Dock,
    /// The island's quick controls.
    Island,
    /// Windows' own quick settings.
    Windows,
}

/// How fast the dock moves: its springs, fades and growing icons.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BarSpeed {
    Calm,
    #[default]
    Normal,
    Quick,
}

/// Which running apps each screen's dock shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BarApps {
    #[default]
    All,
    /// Only those with a window on that screen (and the pinned ones).
    Screen,
}

/// How the dock meets its screen edge.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BarShape {
    /// Hangs flush from the edge with curved shoulders, like the island's notch.
    #[default]
    Notch,
    /// A rounded pill floating `gap` away from the edge.
    Island,
    /// Along the whole edge, square, like Windows' own taskbar.
    Full,
}

/// Optional visual feedback for dock windows and native window controls.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum WindowEffect {
    /// An ace on launch, with distinct cues for minimize, maximize, restore and close.
    #[default]
    Casino,
    /// A line of light in the app's colour, sparks on the way back.
    Glide,
    Off,
}

/// How the dock's icons act: the casino's (a card turned on a click, coins
/// for badges, gold for attention, cards dealt in and taken out when
/// pinned and unpinned) or the plain one.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum IconStyle {
    #[default]
    Casino,
    Plain,
}

/// How the icons under the pointer grow: lifted like cards and fanned out,
/// or only larger.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum HoverLook {
    #[default]
    Cards,
    Zoom,
}

/// What marks a running app: poker chips (gold for the app in front), or
/// short lines.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum RunningMarks {
    #[default]
    Chips,
    Lines,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TaskbarCfg {
    /// Replace Windows' taskbar with ours (hides Windows' while on).
    pub enabled: bool,
    /// Draw our bars over Windows' taskbar without hiding it or taking over
    /// its jobs: for checking the look only.
    pub preview: bool,
    pub monitors: BarMonitors,
    pub shape: BarShape,
    pub edge: BarEdge,
    pub vertical_align: VerticalAlign,
    /// Off: the dock stays, and maximised windows stop beside it.
    pub autohide: bool,
    /// With `autohide` off: maximised windows fill the screen, and the dock
    /// floats over them.
    pub under: bool,
    /// When it hides, with `autohide` on.
    pub hide: BarHide,
    pub apps: BarApps,
    /// Unread notifications counted on the app icons.
    pub badges: bool,
    /// Our own Start menu, from the Start button and (when no other app
    /// claims it) the Windows key. Off: Windows' own.
    pub start_menu: bool,
    pub desktop_launcher: bool,
    /// Icons grow under the pointer.
    pub zoom: bool,
    /// How fast it moves.
    pub speed: BarSpeed,
    /// What plays when an app's window opens or closes.
    pub window_effect: WindowEffect,
    pub icon_style: IconStyle,
    pub hover: HoverLook,
    pub marks: RunningMarks,
    /// A thin strip at the end that shows the desktop.
    pub desktop: bool,
    /// The short line on the Show Desktop strip.
    pub desktop_line: bool,
    /// The dock's button for Windows' search was taken out. A config.toml
    /// that still sets it must load, so the key is read and ignored.
    #[serde(rename = "search")]
    pub _search: IgnoredAny,
    /// The microphone's button; a click opens its settings.
    pub mic: bool,
    /// Where the battery button opens Quick Settings.
    pub battery: BatteryOpens,
    /// Network / Wi-Fi status icon; a click opens Quick Settings.
    pub wifi: bool,
    /// Sound / volume icon; a click opens Quick Settings, scroll adjusts volume.
    pub sound: bool,
    /// The time and date on the dock too (click opens the calendar).
    pub clock: bool,
    /// The mouse wheel over the dock turns the volume.
    pub wheel_volume: bool,
    /// Dock thickness in DIPs (24..=72; everything on it grows and shrinks with it): its height, or its width on a side edge.
    pub height: f32,
    /// Gap between the dock and the screen edge in DIPs (0..=24).
    pub gap: f32,
    /// How large the icon under the pointer grows, in percent (110..=200); past
    /// about 130 it stands out of the dock.
    pub zoom_size: f32,
    /// The app icons' size, which no longer is set: a config that still
    /// sets it must load, so the key is read and ignored.
    #[serde(rename = "icons")]
    pub _icons: IgnoredAny,
    /// Pinned apps: paths or `shell:AppsFolder\<id>`. Absent until imported
    /// once from Windows' own pins.
    pub pinned: Option<Vec<String>>,
}

impl Default for TaskbarCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            preview: false,
            monitors: BarMonitors::All,
            shape: BarShape::Notch,
            edge: BarEdge::Auto,
            vertical_align: VerticalAlign::Centre,
            autohide: true,
            under: false,
            hide: BarHide::Maximized,
            apps: BarApps::All,
            badges: true,
            start_menu: true,
            desktop_launcher: false,
            zoom: true,
            speed: BarSpeed::Normal,
            window_effect: WindowEffect::Casino,
            icon_style: IconStyle::Casino,
            hover: HoverLook::Cards,
            marks: RunningMarks::Chips,
            desktop: false,
            desktop_line: true,
            _search: IgnoredAny,
            mic: true,
            battery: BatteryOpens::Dock,
            wifi: true,
            sound: true,
            clock: true,
            wheel_volume: false,
            height: 48.0,
            gap: 8.0,
            zoom_size: 125.0,
            _icons: IgnoredAny,
            pinned: None,
        }
    }
}
