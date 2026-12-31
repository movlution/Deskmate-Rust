//! What the Settings window shows: pages of rows, each bound to one config
//! key. Pure data plus the small maths the window needs.

use std::ops::Range;

use crate::config::{
    Rgba, BarApps, BatteryOpens, BarEdge, BarHide, BarMonitors, BarShape, BarSpeed, Config, ProfileWindowEffect, DOCK_MAX, DOCK_MIN, Dodge,
    FollowMode, Idle, OpenOn, PANELS, Shape, SortBy, with_panel,
};
use crate::i18n::Lang;
use crate::layout::{OPEN_WIDTH_MIN, SLIM_H_MAX, SLIM_H_MIN, SLIM_W_MAX, SLIM_W_MIN};
use crate::panels::PanelId;
use crate::window::hotkeys::Hotkey;

/// What to say about a tab besides its name.
fn panel_words(id: PanelId) -> &'static str {
    match id {
        PanelId::ScreenTime => k!("Off: nothing is counted. It never leaves your PC."),
        _ => "",
    }
}

const SEARCH_KEYS: &[(&str, &str)] = &[("alt+space", k!("Alt+Space")), ("ctrl+space", k!("Ctrl+Space")), ("off", k!("Off"))];
const SHOT_KEYS: &[(&str, &str)] = &[("ctrl+printscreen", k!("Ctrl+Print Screen")), ("ctrl+shift+s", k!("Ctrl+Shift+S")), ("off", k!("Off"))];

/// Which of `options` is in use; none when config.toml has other keys.
fn chosen_key(options: &'static [(&'static str, &'static str)], key: Hotkey) -> &'static str {
    options.iter().find(|(v, _)| key.is(v)).map_or("", |(v, _)| v)
}

pub enum Control {
    Toggle {
        table: &'static str,
        key: &'static str,
        get: fn(&Config) -> bool,
    },
    Choice {
        table: &'static str,
        key: &'static str,
        options: &'static [(&'static str, &'static str)],
        get: fn(&Config) -> &'static str,
    },
    Slider {
        table: &'static str,
        key: &'static str,
        min: f32,
        max: f32,
        step: f32,
        unit: &'static str,
        get: fn(&Config) -> f32,
    },
    /// One tab on or off (the top-level `panels` list).
    Panel(&'static str),
    /// Theme cards with colour swatches (top-level `theme`).
    Themes,
    /// Muted apps as chips; × unmutes.
    Muted,
    /// Data folder path and buttons.
    DataFolder,
    /// The version, whether there is a newer one, and a button.
    Updates,
    /// Calendars followed by their link, and how to add one.
    Calendars,
    /// The languages as chips (`general.language`).
    Language,
}

pub struct Row {
    pub label: &'static str,
    pub desc: &'static str,
    pub control: Control,
    /// Starts a new card, apart from the rows above.
    pub apart: bool,
}

impl Row {
    /// The same row, at the top of a card of its own.
    fn apart(self) -> Row {
        Row { apart: true, ..self }
    }
}

/// Config keys Settings has no row for on purpose, and why. Every other key
/// needs one: `every_config_key_has_a_place_in_settings` fails until a new
/// key gets a row or a line here.
#[cfg(test)]
const NOT_IN_SETTINGS: &[(&str, &str)] = &[
    ("ai.hidden", "chosen in AI > Manage"),
    ("ai.order", "reordered in AI > Manage"),
    ("ai.apps", "added and removed in AI > Manage"),
    ("general.fixed_monitor", "with follow = \"fixed\", a screen's id: config.toml only"),
    ("themes", "own themes are written in config.toml"),
    ("theme_profiles", "managed per selected theme by existing visual and animation controls"),
    ("panels_version", "kept by the app itself"),
    ("taskbar.preview", "for checking the dock's look while developing"),
    ("taskbar.hover", "the selected theme owns its hover style; legacy explicit overrides remain readable"),
    ("taskbar.icon_style", "the selected theme owns its icon style; legacy explicit overrides remain readable"),
    ("taskbar.marks", "the selected theme owns its running marks; legacy explicit overrides remain readable"),
    ("taskbar.search", "ignored: the button was taken out"),
    ("taskbar.icons", "ignored: zoom_size took its place"),
    ("taskbar.pinned", "pinned, unpinned and ordered on the dock itself"),
    ("widgets.place", "asked for in the Widgets tab"),
    ("wallpapers.from", "chosen in the Wallpapers tab"),
];

impl Control {
    /// The config keys this control writes, as `table.key` (or a top-level
    /// `key`).
    #[cfg(test)]
    fn keys(&self) -> Vec<String> {
        match self {
            Control::Toggle { table, key, .. } | Control::Choice { table, key, .. } | Control::Slider { table, key, .. } => vec![format!("{table}.{key}")],
            Control::Panel(_) => vec!["panels".into()],
            Control::Themes => vec!["theme".into()],
            Control::Muted => vec!["notifications.muted_apps".into()],
            Control::Language => vec!["general.language".into()],
            Control::DataFolder | Control::Updates | Control::Calendars => Vec::new(),
        }
    }

    /// Exact persistence scope; never infer it from a page's title or label.
    pub fn theme_scoped(&self) -> bool {
        match self {
            Self::Toggle { table, key, .. } | Self::Choice { table, key, .. } | Self::Slider { table, key, .. } =>
                Config::is_theme_visual_key(table, key),
            _ => false,
        }
    }

    /// Preserve dormant preferences without offering an action that has no
    /// visible effect in the current mode. The row still explains why.
    pub fn available(&self, cfg: &Config) -> bool {
        let (table, key) = match self {
            Self::Toggle { table, key, .. } | Self::Choice { table, key, .. } | Self::Slider { table, key, .. } => (*table, *key),
            _ => return true,
        };
        match (table, key) {
            ("island", "top_offset") => cfg.island.shape == Shape::Floating,
            ("island", "slim_w" | "slim_h") => cfg.island.dodge == Dodge::Slim || cfg.island.idle == Idle::Line || cfg.island.music_line,
            ("island", "hover_delay_ms") => cfg.island.open_on == OpenOn::Hover,
            ("taskbar", "vertical_align") => !matches!(cfg.taskbar.edge, BarEdge::Top | BarEdge::Bottom),
            ("taskbar", "gap") => cfg.taskbar.shape == BarShape::Island,
            ("taskbar", "zoom_size") => cfg.taskbar.zoom,
            ("taskbar", "desktop_line") => cfg.taskbar.desktop,
            ("taskbar", "hide") => cfg.taskbar.hiding() != BarHide::Off,
            ("taskbar", "under") => cfg.taskbar.hiding() == BarHide::Off,
            _ => true,
        }
    }

    /// Shows more than one line of things, so it has a card to itself.
    pub fn is_block(&self) -> bool {
        matches!(self, Control::Themes | Control::Muted | Control::DataFolder | Control::Updates | Control::Calendars | Control::Language)
    }
}

pub struct Page {
    pub title: &'static str,
    pub glyph: char,
    /// One line under the page's title.
    pub subtitle: &'static str,
    /// Behind the page's icon in the sidebar.
    pub colour: Rgba,
    pub rows: Vec<Row>,
}

fn row(label: &'static str, desc: &'static str, control: Control) -> Row {
    Row { label, desc, control, apart: false }
}

/// Which rows share a card: a block control has one to itself, the tabs
/// switched on and off share one, and a row marked apart starts a new one.
pub fn cards(rows: &[Row]) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        let joins = i > 0 && {
            let prev = &rows[i - 1];
            let tab = |c: &Control| matches!(c, Control::Panel(_));
            !r.apart && !r.control.is_block() && !prev.control.is_block() && tab(&r.control) == tab(&prev.control)
                && r.control.theme_scoped() == prev.control.theme_scoped()
        };
        match out.last_mut() {
            Some(card) if joins => card.end = i + 1,
            _ => out.push(i..i + 1),
        }
    }
    out
}

fn toggle(table: &'static str, key: &'static str, get: fn(&Config) -> bool) -> Control {
    Control::Toggle { table, key, get }
}

#[allow(clippy::too_many_arguments)]
fn slider(table: &'static str, key: &'static str, min: f32, max: f32, step: f32, unit: &'static str, get: fn(&Config) -> f32) -> Control {
    Control::Slider { table, key, min, max, step, unit, get }
}

pub fn pages() -> Vec<Page> {
    vec![
        Page {
            title: k!("General"),
            glyph: '\u{E713}',
            subtitle: k!("Startup, updates and where the island shows"),
            colour: Rgba(0x8A, 0x8F, 0x98, 0xFF),
            rows: vec![
                row(k!("Start with Windows"), k!("Open Deskmate when you sign in"), toggle("general", "start_with_windows", |c| c.general.start_with_windows)),
                row(k!("Look for updates"), k!("On GitHub, every 10 minutes; they are installed when you say so"), toggle("general", "updates", |c| c.general.updates)),
                row(
                    k!("Tray icon"),
                    k!("Settings, pause and quit; without it, open Settings from the Start menu"),
                    toggle("general", "show_tray_icon", |c| c.general.show_tray_icon),
                ),
                row(
                    k!("Screen"),
                    k!("Which monitor shows the island"),
                    Control::Choice {
                        table: "general",
                        key: "follow",
                        options: &[("follow", k!("Follow mouse")), ("primary", k!("Main screen"))],
                        // A fixed screen is set in config.toml; neither choice is it.
                        get: |c| match c.general.follow {
                            FollowMode::Primary => "primary",
                            FollowMode::Follow => "follow",
                            FollowMode::Fixed => "",
                        },
                    },
                )
                .apart(),
                row(k!("Hide in fullscreen"), k!("Games and videos get the whole screen"), toggle("island", "hide_in_fullscreen", |c| c.island.hide_in_fullscreen)),
                row(
                    k!("Over maximised windows"),
                    k!("Shrink to a thin line so it never covers tabs"),
                    Control::Choice {
                        table: "island",
                        key: "dodge",
                        options: &[("slim", k!("Thin line")), ("off", k!("Keep pill"))],
                        get: |c| if c.island.dodge == Dodge::Slim { "slim" } else { "off" },
                    },
                ),
                row(
                    k!("Thin line thickness"),
                    k!("When the island is a thin line"),
                    slider("island", "slim_h", SLIM_H_MIN, SLIM_H_MAX, 1.0, "", |c| c.island.slim_h.clamp(SLIM_H_MIN, SLIM_H_MAX)),
                ),
                row(
                    k!("Thin line length"),
                    k!("When the island is a thin line"),
                    slider("island", "slim_w", SLIM_W_MIN, SLIM_W_MAX, 10.0, "", |c| c.island.slim_w.clamp(SLIM_W_MIN, SLIM_W_MAX)),
                ),
                row(
                    k!("When nothing is playing"),
                    k!("What the closed island shows"),
                    Control::Choice {
                        table: "island",
                        key: "idle",
                        options: &[("clock", k!("Clock")), ("line", k!("Thin line")), ("pill", k!("Empty pill"))],
                        get: |c| match c.island.idle {
                            Idle::Clock => "clock",
                            Idle::Line => "line",
                            Idle::Pill => "pill",
                        },
                    },
                )
                .apart(),
                row(
                    k!("Thin line while music plays"),
                    k!("The closed island stays a thin line; hover it to see the music"),
                    toggle("island", "music_line", |c| c.island.music_line),
                ),
                row(k!("Language"), k!("Of the words in the island, the dock and Settings"), Control::Language),
            ],
        },
        Page {
            title: k!("Appearance"),
            glyph: '\u{E790}',
            subtitle: k!("Theme, shape and size of the island"),
            colour: Rgba(0xC9, 0x4F, 0xE0, 0xFF),
            rows: vec![
                row(k!("Theme"), k!("Design, palette and animation per theme"), Control::Themes),
                row(
                    k!("Animation speed"),
                    k!("Animation speed for this theme"),
                    Control::Choice {
                        table: "taskbar",
                        key: "speed",
                        options: &[("calm", k!("Calm")), ("normal", k!("Normal")), ("quick", k!("Quick"))],
                        get: |c| match c.taskbar.speed {
                            BarSpeed::Calm => "calm",
                            BarSpeed::Normal => "normal",
                            BarSpeed::Quick => "quick",
                        },
                    },
                ),
                row(
                    k!("Window animations"),
                    k!("Follows Windows animation settings"),
                    Control::Choice {
                        table: "taskbar",
                        key: "window_effect",
                        options: &[("theme", k!("Theme")), ("off", k!("Off"))],
                        get: |c| match c.profile_window_effect_mode() {
                            ProfileWindowEffect::Theme => "theme",
                            ProfileWindowEffect::Off => "off",
                            _ => "", // Fixed legacy effect is shown explicitly in the row's description.
                        },
                    },
                ),
                row(k!("Windows accent colour"), k!("Themes without an accent of their own use it, and follow when it changes"),
                    toggle("general", "windows_accent", |c| c.general.windows_accent)),
                row(k!("Opacity"), k!("Lower shows more of what is behind the island and the dock"),
                    slider("island", "opacity", 20.0, 100.0, 5.0, "%", |c| (f32::from(c.island_dock_theme().tint.3) / 2.55).round())),
                row(k!("Solid when closed"), k!("Windows behind don't show through; music colours still do"), toggle("island", "solid", |c| c.island.solid)),
                row(
                    k!("Shape"),
                    k!("Hanging joins the top edge like a laptop notch"),
                    Control::Choice {
                        table: "island",
                        key: "shape",
                        options: &[("hanging", k!("Hanging")), ("floating", k!("Floating"))],
                        get: |c| if c.island.shape == Shape::Hanging { "hanging" } else { "floating" },
                    },
                ),
                row(k!("Closed width"), "", slider("island", "collapsed_w", 100.0, 320.0, 2.0, "", |c| c.island.collapsed_w)).apart(),
                row(k!("Closed height"), "", slider("island", "collapsed_h", 18.0, 44.0, 1.0, "", |c| c.island.collapsed_h)),
                row(k!("Open width"), "", slider("island", "expanded_w", OPEN_WIDTH_MIN, 800.0, 10.0, "", |c| c.island.expanded_w)),
                row(k!("Open height"), "", slider("island", "expanded_h", 200.0, 400.0, 10.0, "", |c| c.island.expanded_h)),
                row(k!("Closed corners"), "", slider("island", "radius_collapsed", 4.0, 22.0, 1.0, "", |c| c.island.radius_collapsed)).apart(),
                row(k!("Open corners"), "", slider("island", "radius_expanded", 12.0, 40.0, 1.0, "", |c| c.island.radius_expanded)),
                row(k!("Gap from top"), k!("Floating shape only"), slider("island", "top_offset", 0.0, 24.0, 1.0, "", |c| c.island.top_offset)),
            ],
        },
        Page {
            title: k!("Behaviour"),
            glyph: '\u{E916}',
            subtitle: k!("How quickly the island opens and closes"),
            colour: Rgba(0xF5, 0x82, 0x2A, 0xFF),
            rows: vec![
                row(
                    k!("Open with"),
                    k!("Hover rests the pointer on it; a click lets it pass over"),
                    Control::Choice {
                        table: "island",
                        key: "open_on",
                        options: &[("hover", k!("Hover")), ("click", k!("Click"))],
                        get: |c| if c.island.open_on == OpenOn::Click { "click" } else { "hover" },
                    },
                ),
                row(
                    k!("Open after hovering"),
                    k!("How long the pointer rests before it opens"),
                    slider("island", "hover_delay_ms", 0.0, 1000.0, 50.0, " ms", |c| c.island.hover_delay_ms as f32),
                ),
                row(k!("Close after leaving"), "", slider("island", "collapse_delay_ms", 100.0, 1500.0, 50.0, " ms", |c| c.island.collapse_delay_ms as f32)),
                row(k!("Popup time"), k!("How long volume, caps lock… popups stay"), slider("popups", "duration_ms", 800.0, 5000.0, 100.0, " ms", |c| c.popups.duration_ms as f32)),
            ],
        },
        Page {
            title: k!("Popups"),
            glyph: '\u{E7E7}',
            subtitle: k!("What drops down from the island"),
            colour: Rgba(0x7C, 0x5C, 0xF5, 0xFF),
            rows: vec![
                row(k!("Volume"), "", toggle("popups", "volume", |c| c.popups.volume)),
                row(k!("Microphone mute"), "", toggle("popups", "mic", |c| c.popups.mic)),
                row(k!("Caps Lock"), "", toggle("popups", "caps_lock", |c| c.popups.caps_lock)),
                row(k!("Brightness"), "", toggle("popups", "brightness", |c| c.popups.brightness)),
                row(k!("Bluetooth devices"), "", toggle("popups", "bluetooth", |c| c.popups.bluetooth)),
                row(k!("Notifications"), k!("New notifications drop down from the island"), toggle("popups", "notifications", |c| c.popups.notifications)),
            ],
        },
        Page {
            title: k!("Taskbar"),
            glyph: '\u{E75B}',
            subtitle: k!("Deskmate's own dock"),
            colour: Rgba(0x2F, 0x7F, 0xEA, 0xFF),
            rows: vec![
                row(
                    k!("Use Deskmate's taskbar"),
                    k!("Hides Windows' taskbar while on. Right-click the dock for Show Windows taskbar."),
                    toggle("taskbar", "enabled", |c| c.taskbar.enabled),
                ),
                row(
                    k!("Shape"),
                    k!("Hang from the edge like the notch, float above it, or fill the whole edge"),
                    Control::Choice {
                        table: "taskbar",
                        key: "shape",
                        options: &[("notch", k!("Notch")), ("island", "Dock"), ("full", k!("Full width"))],
                        get: |c| match c.taskbar.shape {
                            BarShape::Notch => "notch",
                            BarShape::Island => "island",
                            BarShape::Full => "full",
                        },
                    },
                )
                .apart(),
                row(k!("Size"), k!("How thick the dock is"), slider("taskbar", "height", DOCK_MIN, DOCK_MAX, 2.0, "", |c| c.taskbar.height_set())),
                row(k!("Gap from edge"), k!("Space between an island dock and the screen edge"), slider("taskbar", "gap", 0.0, 24.0, 1.0, "", |c| c.taskbar.gap.clamp(0.0, 24.0))),
                row(
                    k!("Icons on a side dock"),
                    k!("Start at the top and add below, or centred along the side"),
                    Control::Choice {
                        table: "taskbar",
                        key: "vertical_align",
                        options: &[("centre", k!("Centred")), ("top", k!("From the top"))],
                        get: |c| match c.taskbar.vertical_align {
                            crate::config::VerticalAlign::Centre => "centre",
                            crate::config::VerticalAlign::Top => "top",
                        },
                    },
                ),
                row(k!("Icon zoom"), k!("Icons grow under the pointer"), toggle("taskbar", "zoom", |c| c.taskbar.zoom)).apart(),
                row(
                    k!("Zoom size"),
                    k!("How large an icon grows under the pointer"),
                    slider("taskbar", "zoom_size", 110.0, 200.0, 5.0, "%", |c| c.taskbar.zoom_size.clamp(110.0, 200.0)),
                ),
                row(k!("Line on Show desktop"), k!("Without it, the strip lights up only under the pointer"), toggle("taskbar", "desktop_line", |c| c.taskbar.desktop_line)),
                row(
                    k!("Side"),
                    k!("The dock sits in the middle of this edge"),
                    Control::Choice {
                        table: "taskbar",
                        key: "edge",
                        options: &[("auto", k!("Same as Windows")), ("bottom", k!("Bottom")), ("left", k!("Left")), ("right", k!("Right")), ("top", k!("Top"))],
                        get: |c| match c.taskbar.edge {
                            BarEdge::Auto => "auto",
                            BarEdge::Bottom => "bottom",
                            BarEdge::Left => "left",
                            BarEdge::Right => "right",
                            BarEdge::Top => "top",
                        },
                    },
                ),
                row(k!("Auto-hide"), k!("Push the pointer against the edge to bring the dock back"), toggle("taskbar", "autohide", |c| c.taskbar.hiding() != BarHide::Off)).apart(),
                row(
                    k!("Hide the dock"),
                    k!("With Auto-hide on"),
                    Control::Choice {
                        table: "taskbar",
                        key: "hide",
                        options: &[("maximized", k!("Over maximised windows")), ("always", k!("Always"))],
                        get: |c| match c.taskbar.hide {
                            BarHide::Always => "always",
                            BarHide::Maximized | BarHide::Off => "maximized",
                        },
                    },
                ),
                row(k!("Windows go under the dock"), k!("With Auto-hide off: maximised windows fill the screen"), toggle("taskbar", "under", |c| c.taskbar.under)),
                row(
                    k!("Screens"),
                    "",
                    Control::Choice {
                        table: "taskbar",
                        key: "monitors",
                        options: &[("all", k!("Every screen")), ("primary", k!("Main screen"))],
                        get: |c| match c.taskbar.monitors {
                            BarMonitors::All => "all",
                            BarMonitors::Primary => "primary",
                        },
                    },
                )
                .apart(),
                row(
                    k!("Apps on each screen"),
                    k!("With more than one screen"),
                    Control::Choice {
                        table: "taskbar",
                        key: "apps",
                        options: &[("all", k!("All apps")), ("screen", k!("Only that screen's"))],
                        get: |c| match c.taskbar.apps {
                            BarApps::All => "all",
                            BarApps::Screen => "screen",
                        },
                    },
                ),
                row(k!("Unread badges"), k!("Counts an app's new notifications on its icon"), toggle("taskbar", "badges", |c| c.taskbar.badges)).apart(),
                row(
                    k!("Own Start menu"),
                    k!("From the Start button and the Windows key unless another app takes it; off opens Windows' own"),
                    toggle("taskbar", "start_menu", |c| c.taskbar.start_menu),
                ),
                row(k!("Desktop launcher"), k!("App cards, calendar, todo, and notes on the primary desktop with the Balatro dock"), toggle("taskbar", "desktop_launcher", |c| c.taskbar.desktop_launcher)),
                row(k!("Microphone on the dock"), k!("Shows when it's muted or in use; a click opens its settings"), toggle("taskbar", "mic", |c| c.taskbar.mic)),
                row(k!("Wi-Fi on the dock"), k!("Shows network status; click opens Quick Settings"), toggle("taskbar", "wifi", |c| c.taskbar.wifi)),
                row(k!("Sound on the dock"), k!("Shows volume; click opens Quick Settings, scroll adjusts volume"), toggle("taskbar", "sound", |c| c.taskbar.sound)),
                row(
                    k!("Battery opens"),
                    k!("Quick Settings on the dock, in the notch, or in Windows"),
                    Control::Choice {
                        table: "taskbar",
                        key: "battery",
                        options: &[("dock", k!("Dock")), ("island", k!("Island")), ("windows", k!("Windows"))],
                        get: |c| match c.taskbar.battery {
                            BatteryOpens::Dock => "dock",
                            BatteryOpens::Island => "island",
                            BatteryOpens::Windows => "windows",
                        },
                    },
                ),
                row(k!("Clock on the dock"), k!("Shows time and date; click opens the calendar"), toggle("taskbar", "clock", |c| c.taskbar.clock)),
                row(k!("Volume with the wheel"), k!("Scroll over the dock to turn the volume"), toggle("taskbar", "wheel_volume", |c| c.taskbar.wheel_volume)),
                row(k!("Show desktop"), k!("A thin strip at the end of the dock"), toggle("taskbar", "desktop", |c| c.taskbar.desktop)),
            ],
        },
        Page {
            title: k!("Tabs"),
            glyph: '\u{E8A9}',
            subtitle: k!("Which tabs the open island has, in what order, and their keys"),
            colour: Rgba(0x13, 0xAF, 0xA8, 0xFF),
            rows: PANELS
                .iter()
                .filter_map(|name| PanelId::from_config_name(name).map(|id| row(id.title(), panel_words(id), Control::Panel(name))))
                .chain([
                    row(
                        k!("Search key"),
                        k!("Opens the Search tab from any app"),
                        Control::Choice { table: "search", key: "key", options: SEARCH_KEYS, get: |c| chosen_key(SEARCH_KEYS, c.search.key) },
                    )
                    .apart(),
                    row(
                        k!("Screenshot key"),
                        k!("Pick an area or a window, from any app"),
                        Control::Choice { table: "screenshots", key: "key", options: SHOT_KEYS, get: |c| chosen_key(SHOT_KEYS, c.screenshots.key) },
                    ),
                    row(k!("Copy screenshots"), k!("Ready to paste; each one is kept in the data folder too"), toggle("screenshots", "copy", |c| c.screenshots.copy)),
                    row(
                        k!("Preview files with Space"),
                        k!("In Explorer and on the desktop; arrow keys go on, Space or Esc closes"),
                        toggle("preview", "enabled", |c| c.preview.enabled),
                    )
                    .apart(),
                    row(
                        k!("New wallpaper every day"),
                        k!("From the section you switch \"Daily\" on for in the Wallpapers tab"),
                        toggle("wallpapers", "daily", |c| c.wallpapers.daily),
                    ),
                    row(
                        k!("Temperature"),
                        k!("For the weather in the Widgets tab"),
                        Control::Choice {
                            table: "widgets",
                            key: "units",
                            options: &[("auto", k!("Auto")), ("celsius", "°C"), ("fahrenheit", "°F")],
                            get: |c| c.widgets.units.name(),
                        },
                    ),
                    row(k!("Task Manager rows"), k!("Apps listed in the Task Manager tab"), slider("taskmgr", "rows", 4.0, 12.0, 1.0, "", |c| c.taskmgr.rows as f32)).apart(),
                    row(k!("Replace Windows Task Manager"), k!("Open Deskmate Task Manager with Ctrl+Shift+Esc and dock menus"), toggle("taskmgr", "replace_windows", |c| c.taskmgr.replace_windows)),
                    row(k!("Task Manager always on top"), k!("Keep the full Task Manager window above other windows"), toggle("taskmgr", "always_on_top", |c| c.taskmgr.always_on_top)),
                    row(k!("Task Manager update speed"), "", Control::Choice { table: "taskmgr", key: "update_speed", options: &[("high", k!("High")), ("normal", k!("Normal")), ("low", k!("Low")), ("paused", k!("Paused"))], get: |c| c.taskmgr.update_speed.name() }),
                    row(
                        k!("Task Manager order"),
                        "",
                        Control::Choice {
                            table: "taskmgr",
                            key: "sort",
                            options: &[("cpu", k!("CPU")), ("memory", k!("Memory"))],
                            get: |c| if c.taskmgr.sort == SortBy::Memory { "memory" } else { "cpu" },
                        },
                    ),
                ])
                .collect(),
        },
        Page {
            title: k!("Music"),
            glyph: '\u{E8D6}',
            subtitle: k!("Lyrics and colours while something plays"),
            colour: Rgba(0xF0, 0x48, 0x7F, 0xFF),
            rows: vec![
                row(k!("Synced lyrics"), k!("Fetched from LRCLIB using only the song title and artist"), toggle("music", "lyrics", |c| c.music.lyrics)),
                row(
                    k!("Backup lyrics source"),
                    k!("When LRCLIB has none, NetEase Cloud Music is asked with the same title and artist"),
                    toggle("music", "lyrics_backup", |c| c.music.lyrics_backup),
                ),
                row(k!("Island in the music's colour"), k!("While something plays"), toggle("music", "tint", |c| c.music.tint)),
            ],
        },
        Page {
            title: k!("Calendar"),
            glyph: '\u{E787}',
            subtitle: k!("Events from the calendars you use"),
            colour: Rgba(0xE8, 0x45, 0x45, 0xFF),
            rows: vec![
                row(k!("Your calendars"), k!("Google Calendar, Outlook or Todoist, by their secret link"), Control::Calendars),
                row(
                    k!("Indonesian calendar events"),
                    k!("National holidays, joint leave and commemorative days (updates from public APIs when online)"),
                    toggle("calendar", "indonesia", |c| c.calendar.indonesia),
                ),
                row(
                    k!("International calendar events"),
                    k!("UN international days and major global observances (updates from public feed when online)"),
                    toggle("calendar", "international", |c| c.calendar.international),
                ),
                row(k!("A note before events"), k!("On the island, 10 minutes before each one starts"), toggle("calendar", "notes", |c| c.calendar.notes)).apart(),
            ],
        },
        Page {
            title: k!("Clipboard"),
            glyph: '\u{E77F}',
            subtitle: k!("What you copy, kept for later"),
            colour: Rgba(0xE3, 0x9D, 0x12, 0xFF),
            rows: vec![
                row(k!("Clipboard history"), k!("Keep what you copy"), toggle("clipboard", "enabled", |c| c.clipboard.enabled)),
                row(k!("Paste on click"), k!("Clicking an item also pastes it where you were typing"), toggle("clipboard", "paste_on_click", |c| c.clipboard.paste_on_click)),
                row(
                    k!("Keep password copies"),
                    k!("Hidden on screen and encrypted for your Windows account"),
                    toggle("clipboard", "capture_private", |c| c.clipboard.capture_private),
                ),
                row(k!("Items to keep"), k!("Pinned items are always kept"), slider("clipboard", "max_items", 20.0, 500.0, 10.0, "", |c| c.clipboard.max_items as f32)),
            ],
        },
        Page {
            title: k!("Notifications"),
            glyph: '\u{EA8F}',
            subtitle: k!("Windows notifications in the island"),
            colour: Rgba(0x2E, 0xAD, 0x5B, 0xFF),
            rows: vec![
                row(k!("Show notifications"), k!("Mirror Windows notifications in the island"), toggle("notifications", "enabled", |c| c.notifications.enabled)),
                row(k!("Muted apps"), k!("These never pop up"), Control::Muted),
            ],
        },
        Page {
            title: k!("Data & about"),
            glyph: '\u{E946}',
            subtitle: k!("Where things are kept, and the version"),
            colour: Rgba(0xA0, 0x71, 0x4F, 0xFF),
            rows: vec![row(k!("Data folder"), k!("Settings and clipboard history live here"), Control::DataFolder), row(k!("Updates"), "", Control::Updates)],
        },
    ]
}

/// The `panels` list after switching `name` on or off; switched-on tabs go
/// back to their usual place relative to the others.
pub fn toggle_panel(current: &[String], name: &str, on: bool) -> Vec<String> {
    if on { with_panel(current, name) } else { current.iter().filter(|p| p.as_str() != name).cloned().collect() }
}

/// Puts the tab rows (`Control::Panel`, at the top of their page) in the
/// order the island shows them: the switched-on ones as in `panels`, then
/// the others in their usual order.
pub fn order_tabs(rows: &mut [Row], panels: &[String]) {
    let rank = |r: &Row| match r.control {
        Control::Panel(name) => panels.iter().position(|p| p == name).unwrap_or_else(|| panels.len() + PANELS.iter().position(|p| *p == name).unwrap_or(PANELS.len())),
        _ => usize::MAX,
    };
    let n = rows.iter().take_while(|r| matches!(r.control, Control::Panel(_))).count();
    rows[..n].sort_by_key(rank);
}

/// The `panels` list with `name` moved one place earlier (`by` < 0) or
/// later; at the end already, it stays.
pub fn move_panel(current: &[String], name: &str, by: i32) -> Vec<String> {
    let mut out = current.to_vec();
    if let Some(i) = out.iter().position(|p| p == name) {
        let j = i as i64 + by.signum() as i64;
        if (0..out.len() as i64).contains(&j) {
            out.swap(i, j as usize);
        }
    }
    out
}

/// The slider value under `frac` (0..=1 along the track), snapped to `step`.
pub fn slider_value(frac: f32, min: f32, max: f32, step: f32) -> f32 {
    let v = min + frac.clamp(0.0, 1.0) * (max - min);
    ((v - min) / step).round() * step + min
}

/// A slider value as TOML: whole numbers without a decimal point where the
/// config field is an integer.
pub fn slider_toml(v: f32, step: f32) -> String {
    if step >= 1.0 && v.fract() == 0.0 { format!("{}", v as i64) } else { format!("{v:.1}") }
}

/// The choices of `general.language`: its value and what the chip says,
/// following Windows first. Each language's name is in its own words.
pub fn languages() -> Vec<(&'static str, &'static str)> {
    std::iter::once((crate::i18n::SYSTEM, k!("Same as Windows"))).chain(Lang::ALL.into_iter().map(|l| (l.code(), l.native_name()))).collect()
}

/// Which of `languages` is chosen: an unknown value follows Windows.
pub fn chosen_language(value: &str) -> &'static str {
    Lang::from_code(value).map_or(crate::i18n::SYSTEM, Lang::code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::edit::{set_value, toml_string};

    /// The keys the config accepts in `text`'s place, as serde names them
    /// when it meets an unknown one.
    fn accepted(table: Option<&str>) -> Vec<String> {
        let text = match table {
            Some(t) => format!("[{t}]\n__nothing__ = 1"),
            None => "__nothing__ = 1".into(),
        };
        let Err(e) = toml::from_str::<Config>(&text) else { return Vec::new() };
        let m = e.message().to_string();
        m.find("expected").map_or(Vec::new(), |i| m[i..].split('`').skip(1).step_by(2).map(String::from).collect())
    }

    #[test]
    fn every_config_key_has_a_place_in_settings() {
        let shown: std::collections::HashSet<String> = pages().iter().flat_map(|p| p.rows.iter().flat_map(|r| r.control.keys())).collect();
        let mut all = Vec::new();
        for top in accepted(None) {
            match accepted(Some(&top)).as_slice() {
                [] => all.push(top),
                keys => all.extend(keys.iter().map(|k| format!("{top}.{k}"))),
            }
        }
        assert!(all.len() > 50, "the config's keys were read: {all:?}");
        let missing: Vec<_> = all.iter().filter(|k| !shown.contains(*k) && !NOT_IN_SETTINGS.iter().any(|(n, _)| n == k)).collect();
        assert!(missing.is_empty(), "give these a row in Settings, or a reason in NOT_IN_SETTINGS: {missing:?}");
        let stale: Vec<_> = NOT_IN_SETTINGS.iter().filter(|(n, _)| !all.iter().any(|k| k == n) || shown.contains(*n)).collect();
        assert!(stale.is_empty(), "no longer true: {stale:?}");
    }

    #[test]
    fn every_row_writes_a_key_the_config_accepts() {
        let c = Config::default();
        for page in pages() {
            for r in page.rows {
                let (table, key, value) = match r.control {
                    Control::Toggle { table, key, get } => (table, key, get(&c).to_string()),
                    Control::Choice { table, key, get, .. } => (table, key, toml_string(get(&c))),
                    Control::Slider { table, key, step, get, .. } => (table, key, slider_toml(get(&c), step)),
                    _ => continue,
                };
                let section = if Config::is_theme_visual_key(table, key) { format!("theme_profiles.glass.{table}") } else { table.to_owned() };
                let text = set_value("", &section, key, &value);
                let parsed = crate::config::parse(&text);
                assert!(parsed.is_ok(), "{table}.{key} = {value}: {:?}", parsed.err());
                if key == "opacity" {
                    let new = parsed.unwrap();
                    assert_eq!(new.island_dock_theme(), c.island_dock_theme());
                    assert_eq!(new.active_theme(), c.active_theme());
                    continue;
                }
                assert!(parsed.unwrap().same_effective_settings(&c), "{table}.{key} default must round-trip");
            }
        }
    }

    #[test]
    fn taskbar_page_edits_the_taskbar_section() {
        let page = pages().into_iter().find(|p| p.title == "Taskbar").expect("Taskbar page");
        let keys: Vec<&str> = page
            .rows
            .iter()
            .filter_map(|r| match r.control {
                Control::Toggle { table: "taskbar", key, .. } | Control::Choice { table: "taskbar", key, .. } | Control::Slider { table: "taskbar", key, .. } => Some(key),
                _ => None,
            })
            .collect();
        assert_eq!(keys, [
            "enabled", "shape", "height", "gap", "vertical_align", "zoom", "zoom_size", "desktop_line",
            "edge", "autohide", "hide", "under", "monitors", "apps", "badges", "start_menu", "desktop_launcher", "mic", "wifi",
            "sound", "battery", "clock", "wheel_volume", "desktop",
        ]);
    }

    #[test]
    fn choice_options_are_valid_values() {
        for page in pages() {
            for r in page.rows {
                if let Control::Choice { table, key, options, .. } = r.control {
                    for (v, _) in options {
                        let section = if Config::is_theme_visual_key(table, key) { format!("theme_profiles.glass.{table}") } else { table.to_owned() };
                        assert!(crate::config::parse(&set_value("", &section, key, &toml_string(v))).is_ok(), "{table}.{key} = {v}");
                    }
                }
            }
        }
    }

    #[test]
    fn panels_switch_back_on_in_their_usual_place() {
        let cur = ["music", "clipboard"].map(String::from);
        assert_eq!(toggle_panel(&cur, "taskmgr", true), ["music", "taskmgr", "clipboard"]);
        assert_eq!(toggle_panel(&cur, "music", false), ["clipboard"]);
        assert_eq!(toggle_panel(&cur, "music", true), ["music", "clipboard"]);
    }

    #[test]
    fn tabs_move_one_place_and_their_rows_follow() {
        let cur = ["music", "notes", "clipboard"].map(String::from);
        assert_eq!(move_panel(&cur, "notes", -1), ["notes", "music", "clipboard"]);
        assert_eq!(move_panel(&cur, "notes", 1), ["music", "clipboard", "notes"]);
        assert_eq!(move_panel(&cur, "music", -1), cur, "the first stays first");
        assert_eq!(move_panel(&cur, "clipboard", 1), cur, "the last stays last");
        assert_eq!(move_panel(&cur, "tools", 1), cur, "a tab that is off doesn't move");
        let mut page = pages().into_iter().find(|p| p.title == "Tabs").expect("Tabs page");
        order_tabs(&mut page.rows, &["clipboard", "music"].map(String::from));
        let names: Vec<&str> = page.rows.iter().filter_map(|r| if let Control::Panel(n) = r.control { Some(n) } else { None }).collect();
        assert_eq!(&names[..2], ["clipboard", "music"]);
        assert_eq!(names.len(), PANELS.len());
        assert!(!matches!(page.rows.last().unwrap().control, Control::Panel(_)), "the other rows stay below");
    }

    fn cards_of(title: &str) -> Vec<std::ops::Range<usize>> {
        cards(&pages().into_iter().find(|p| p.title == title).expect("page").rows)
    }

    #[test]
    fn rows_are_grouped_into_cards() {
        // Shared cards may never mix global and visual profile controls.
        for page in pages() {
            for group in cards(&page.rows) {
                let scope = page.rows[group.start].control.theme_scoped();
                assert!(group.clone().all(|i| page.rows[i].control.theme_scoped() == scope), "{}: {group:?}", page.title);
            }
        }
        assert_eq!(cards_of("General"), [0..3, 3..6, 6..8, 8..10, 10..11]);
        assert_eq!(cards_of("Appearance"), [0..1, 1..3, 3..4, 4..7, 7..11, 11..14]);
        let behaviour = cards_of("Behaviour");
        assert_eq!((behaviour.len(), behaviour[0].clone()), (1, 0..4));
        assert_eq!(cards_of("Data & about"), [0..1, 1..2]);
        let tabs = cards_of("Tabs");
        assert_eq!(tabs[0], 0..PANELS.len(), "tabs on and off share the first card");
    }

    #[test]
    fn native_motion_choices_and_dependent_rows_are_truthful() {
        let all = pages();
        let appearance = all.iter().find(|p| p.title == "Appearance").unwrap();
        let motion = appearance.rows.iter().find_map(|r| match r.control {
            Control::Choice { table: "taskbar", key: "window_effect", options, get } => Some((options, get)),
            _ => None,
        }).unwrap();
        assert_eq!(motion.0.iter().map(|(v, _)| *v).collect::<Vec<_>>(), ["theme", "off"]);
        for (input, expected) in [
            ("theme = \"balatro\"", "theme"),
            ("theme = \"glass\"", "theme"),
            ("theme = \"balatro\"\n[theme_profiles.balatro.taskbar]\nwindow_effect = \"off\"", "off"),
            ("theme = \"balatro\"\n[theme_profiles.balatro.taskbar]\nwindow_effect = \"glide\"", ""),
            ("theme = \"balatro\"\n[theme_profiles.balatro.taskbar]\nwindow_effect = \"casino\"", ""),
        ] {
            assert_eq!((motion.1)(&crate::config::parse(input).unwrap()), expected, "{input}");
        }
        let default = Config::default();
        let explicitly_inactive = [
            ("island", "top_offset"), ("taskbar", "vertical_align"),
        ];
        let lookup = |table, key| all.iter().flat_map(|p| p.rows.iter()).find(|r| match r.control {
            Control::Toggle { table: t, key: k, .. } | Control::Choice { table: t, key: k, .. } | Control::Slider { table: t, key: k, .. } => (t, k) == (table, key),
            _ => false,
        }).unwrap();
        assert!(!lookup(explicitly_inactive[0].0, explicitly_inactive[0].1).control.available(&default));
        let mut cfg = default;
        cfg.taskbar.edge = BarEdge::Bottom;
        cfg.taskbar.zoom = false;
        cfg.taskbar.desktop = false;
        cfg.island.open_on = OpenOn::Click;
        assert!(!lookup(explicitly_inactive[1].0, explicitly_inactive[1].1).control.available(&cfg));
        assert!(!lookup("taskbar", "zoom_size").control.available(&cfg));
        assert!(!lookup("taskbar", "desktop_line").control.available(&cfg));
        assert!(!lookup("island", "hover_delay_ms").control.available(&cfg));
        assert!(lookup("taskbar", "height").control.available(&cfg));
        assert!(lookup("taskbar", "speed").control.available(&cfg));
        cfg.island.dodge = Dodge::Off;
        cfg.island.idle = Idle::Clock;
        cfg.island.music_line = false;
        assert!(!lookup("island", "slim_w").control.available(&cfg));
        cfg.island.idle = Idle::Line;
        assert!(lookup("island", "slim_h").control.available(&cfg));
        cfg.island.idle = Idle::Clock;
        cfg.island.music_line = true;
        assert!(lookup("island", "slim_h").control.available(&cfg));
        cfg.island.music_line = false;
        cfg.island.dodge = Dodge::Slim;
        assert!(lookup("island", "slim_w").control.available(&cfg));
    }

    #[test]
    fn every_row_is_in_exactly_one_card() {
        for page in pages() {
            let all: Vec<usize> = cards(&page.rows).into_iter().flatten().collect();
            assert_eq!(all, (0..page.rows.len()).collect::<Vec<_>>(), "{}", page.title);
        }
    }

    #[test]
    fn each_page_has_its_own_colour_and_a_subtitle() {
        let all = pages();
        for (i, a) in all.iter().enumerate() {
            assert!(!a.subtitle.is_empty(), "{}", a.title);
            assert_eq!(a.colour.3, 0xFF, "{}", a.title);
            for b in &all[i + 1..] {
                assert_ne!(a.colour, b.colour, "{} and {}", a.title, b.title);
            }
        }
    }

    #[test]
    fn every_language_is_offered_after_following_windows() {
        let all = languages();
        assert_eq!(all.len(), 1 + Lang::ALL.len());
        assert!(all.contains(&("vi", "Tiếng Việt")));
        assert!(all.contains(&("tr", "Türkçe")));
        assert_eq!(all[0], ("system", "Same as Windows"));
        assert!(all.iter().any(|&(v, name)| v == "zh-CN" && name == "简体中文"));
        for (v, _) in &all {
            let text = set_value("", "general", "language", &toml_string(v));
            assert_eq!(crate::config::parse(&text).expect("language parses").general.language, *v);
            assert_eq!(chosen_language(v), *v);
        }
        assert_eq!(chosen_language("tlh"), "system");
        assert_eq!(chosen_language("PT-br"), "pt-BR");
    }

    #[test]
    fn slider_snaps_to_its_step() {
        assert_eq!(slider_value(0.0, 0.0, 1000.0, 50.0), 0.0);
        assert_eq!(slider_value(0.26, 0.0, 1000.0, 50.0), 250.0);
        assert_eq!(slider_value(2.0, 4.0, 12.0, 1.0), 12.0);
        assert_eq!(slider_toml(250.0, 50.0), "250");
    }
}
