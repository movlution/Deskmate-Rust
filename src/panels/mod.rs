//! Panels shown in the expanded island, and their order from config.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY;

use crate::config::{Config, Rgba};
use crate::events::{AppEvent, EventSender};
use crate::layout::RectF;
use crate::render::device::RenderDevice;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::Painter;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum PanelId {
    Music,
    Ai,
    Calendar,
    Todo,
    Notes,
    Widgets,
    Wallpapers,
    Search,
    Tools,
    Shelf,
    TaskMgr,
    ScreenTime,
    Clipboard,
    Notifications,
    Controls,
}

impl PanelId {
    #[cfg(test)]
    pub fn config_name(self) -> &'static str {
        match self {
            PanelId::Music => "music",
            PanelId::Ai => "ai",
            PanelId::Calendar => "calendar",
            PanelId::Todo => "todo",
            PanelId::Notes => "notes",
            PanelId::Widgets => "widgets",
            PanelId::Wallpapers => "wallpapers",
            PanelId::Search => "search",
            PanelId::Tools => "tools",
            PanelId::Shelf => "shelf",
            PanelId::TaskMgr => "taskmgr",
            PanelId::ScreenTime => "screentime",
            PanelId::Clipboard => "clipboard",
            PanelId::Notifications => "notifications",
            PanelId::Controls => "controls",
        }
    }

    pub fn from_config_name(s: &str) -> Option<PanelId> {
        match s.to_ascii_lowercase().as_str() {
            "music" => Some(PanelId::Music),
            "ai" => Some(PanelId::Ai),
            "calendar" => Some(PanelId::Calendar),
            "todo" => Some(PanelId::Todo),
            "notes" => Some(PanelId::Notes),
            "widgets" => Some(PanelId::Widgets),
            "wallpapers" => Some(PanelId::Wallpapers),
            "search" => Some(PanelId::Search),
            "tools" => Some(PanelId::Tools),
            "shelf" => Some(PanelId::Shelf),
            "taskmgr" => Some(PanelId::TaskMgr),
            "screentime" => Some(PanelId::ScreenTime),
            "clipboard" => Some(PanelId::Clipboard),
            "notifications" => Some(PanelId::Notifications),
            "controls" => Some(PanelId::Controls),
            _ => None,
        }
    }

    /// The tab's name, in English: translate it with `tr` where it is shown.
    pub fn title(self) -> &'static str {
        match self {
            PanelId::Music => k!("Music"),
            PanelId::Ai => k!("AI"),
            PanelId::Calendar => k!("Calendar"),
            PanelId::Todo => k!("Todo"),
            PanelId::Notes => k!("Notes"),
            PanelId::Widgets => k!("Widgets"),
            PanelId::Wallpapers => k!("Wallpapers"),
            PanelId::Search => k!("Search"),
            PanelId::Tools => k!("Tools"),
            PanelId::Shelf => k!("File shelf"),
            PanelId::TaskMgr => k!("Task Manager"),
            PanelId::ScreenTime => k!("Screen time"),
            PanelId::Clipboard => k!("Clipboard"),
            PanelId::Notifications => k!("Notifications"),
            PanelId::Controls => k!("Quick Controls"),
        }
    }

    /// Segoe Fluent Icons glyph for the tab.
    pub fn glyph(self) -> char {
        match self {
            PanelId::Music => '\u{E8D6}',
            PanelId::Ai => '\u{E99A}',
            PanelId::Calendar => '\u{E787}',
            PanelId::Todo => '\u{E73A}',
            PanelId::Notes => '\u{E70B}',
            PanelId::Widgets => '\u{ECA5}',
            PanelId::Wallpapers => '\u{E91B}',
            PanelId::Search => '\u{E721}',
            PanelId::Tools => '\u{E90F}',
            PanelId::Shelf => '\u{E7B8}',
            PanelId::TaskMgr => '\u{E9D9}',
            PanelId::ScreenTime => '\u{E823}',
            PanelId::Clipboard => '\u{E77F}',
            PanelId::Notifications => '\u{EA8F}',
            PanelId::Controls => '\u{E713}',
        }
    }
}

/// Panels in config order; unknown names and duplicates are dropped.
pub fn panel_order(names: &[String]) -> Vec<PanelId> {
    let mut out = Vec::new();
    for id in names.iter().filter_map(|n| PanelId::from_config_name(n)) {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// Provenance from the current window message, not inferred from note text.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TextInput {
    pub(crate) physical: bool,
    pub(crate) repeat: bool,
    pub(crate) shift: bool,
}

/// What a panel may use while handling input or events.
pub struct Ctx<'a> {
    pub cfg: &'a Config,
    pub tx: &'a EventSender,
    pub hwnd: HWND,
    pub dev: &'a RenderDevice,
}

/// A small live indicator shown on the collapsed strip (e.g. a missed reminder).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StripIndicator {
    pub glyph: char,
    pub color: Rgba,
}

/// One tab of the expanded island. Bool returns mean "needs redraw".
pub trait Panel {
    fn id(&self) -> PanelId;

    /// Visible foreground work only. Background refreshes stay quiet.
    fn working(&self) -> bool { false }
    /// Decorative motion only, not data polling or model time.
    fn set_motion_pace(&mut self, _pace: f32) {}
    fn on_open(&mut self, ctx: &mut Ctx);
    fn on_close(&mut self, ctx: &mut Ctx);
    /// Incomplete input which an unattended installer must never discard.
    fn setup_blocks_close(&self) -> bool { false }
    /// Whether Deskmate may discard this panel on its own quit/restart or configuration change.
    fn prepare_remove(&mut self) -> bool {
        true
    }
    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>);
    /// Detached presentation reuses the owning model and event handlers.
    fn draw_detached(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        self.draw(p, area, hits);
    }
    /// Releases one Notes view and flushes edits without resetting editor state.
    fn notes_handoff(&mut self) {}
    fn on_detached_focus_lost(&mut self) {}
    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool;
    /// Action triggered while Shift or Control may be held.
    fn on_action_with_modifiers(&mut self, a: &Action, _shift: bool, _ctrl: bool, ctx: &mut Ctx) -> bool {
        self.on_action(a, ctx)
    }
    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool;
    fn strip_indicator(&self) -> Option<StripIndicator> {
        None
    }
    /// How often the open panel needs redrawing (e.g. a moving seek wave);
    /// `None` when it only changes on events.
    fn tick_ms(&self) -> Option<u32> {
        None
    }
    /// The live 0..1 value of a supported draggable control, for keyboard/UIA.
    fn slider_value(&self, _action: &Action) -> Option<f32> {
        None
    }
    /// Visible, state-aware accessible name for a panel action; fall back to
    /// the shared static action name when the panel has no extra context.
    fn accessibility_name(&self, _action: &Action) -> Option<String> {
        None
    }
    /// A typed character while the panel has keyboard focus.
    fn on_char(&mut self, _c: char, _ctx: &mut Ctx) -> bool {
        false
    }
    /// A key that types nothing (arrows) while the panel has the keyboard.
    fn on_text_input(&mut self, c: char, _input: TextInput, ctx: &mut Ctx) -> bool {
        self.on_char(c, ctx)
    }

    fn has_transient_input(&self) -> bool {
        false
    }

    fn dismiss_transient_input(&mut self) -> bool {
        false
    }

    fn on_text_composition(&mut self, _active: bool) -> bool {
        false
    }

    fn on_key(&mut self, _key: VIRTUAL_KEY, _ctx: &mut Ctx) -> bool {
        false
    }
    /// A key with modifiers captured by the window before deferred dispatch.
    fn on_key_with_modifiers(&mut self, key: VIRTUAL_KEY, _shift: bool, _ctrl: bool, ctx: &mut Ctx) -> bool {
        self.on_key(key, ctx)
    }
    /// The mouse button went down at a point of the island; true: the panel
    /// wants to know where it goes (`on_press_move`) until it is up.
    fn on_press(&mut self, _x: f32, _y: f32, _ctx: &mut Ctx) -> bool {
        false
    }
    fn on_press_move(&mut self, _x: f32, _y: f32) {}
    /// Where the pointer is (before a wheel turn).
    fn on_hover(&mut self, _x: f32, _y: f32) {}
    /// In use though the pointer is elsewhere: the island stays open.
    fn holds_open(&self) -> bool {
        false
    }
    /// Mouse wheel over the open panel (120 per notch, positive = away).
    fn on_wheel(&mut self, _delta: i32) -> bool {
        false
    }
    /// The island was shown or hidden (fullscreen app, paused).
    fn on_visibility(&mut self, _visible: bool) {}
    /// Popups the panel wants shown (new notifications).
    fn take_popups(&mut self) -> Vec<crate::popups::PopupKind> {
        Vec::new()
    }
    fn popup_icon(&self, _popup: &crate::popups::PopupKind) -> Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap1> {
        None
    }
    /// A countdown to show on the closed island while nothing plays.
    fn countdown(&self) -> Option<String> {
        None
    }
    /// Something live to show on the closed island (music playing).
    fn live(&self) -> Option<Live> {
        None
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        None
    }
}

/// What the closed island shows for a live activity.
pub struct Live {
    pub art: Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap1>,
    pub color: crate::config::Rgba,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_order_keeps_config_order_drops_unknown_and_dupes() {
        let names = ["clipboard", "bogus", "music", "clipboard"].map(String::from);
        assert_eq!(panel_order(&names), [PanelId::Clipboard, PanelId::Music]);
    }

    #[test]
    fn config_names_round_trip() {
        let names = crate::config::Config::default().panels;
        let order = panel_order(&names);
        assert_eq!(order.len(), names.len());
        assert_eq!(order.iter().map(|id| id.config_name()).collect::<Vec<_>>(), names);
        assert_eq!(PanelId::from_config_name("MUSIC"), Some(PanelId::Music));
    }
}
