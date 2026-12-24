//! The dock's own Start menu, in place of Windows' (`[taskbar] start_menu`).
//! It holds what Start is mostly opened for, in one small panel: a box that
//! finds apps, settings pages and files as you type; the apps last opened
//! from here; every app from A to Z; and Settings, File Explorer and the
//! power choices at the bottom. Apps and their icons come from Windows'
//! Applications folder (`search::shell`), files from Windows' own index.
//! Only the recent apps are kept (`data\start.json`).

use std::collections::{HashMap, HashSet};

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_TAB, VK_UP};

use crate::platform::shell::icons::native_icon_px;
use super::gold;
use super::power::{self, Power};
use crate::config::{Rgba, Theme, data_dir};
use crate::events::{AppEvent, EventSender};
use crate::i18n::tr;
use crate::layout::RectF;
use crate::log;
use crate::render::device::RenderDevice;
use crate::render::image::upload_pbgra;
use crate::search::index::Files;
use crate::search::recent::Recent;
use crate::search::shell::Shell;
use crate::search::{AppItem, Found, News, Target, icon_source, rank, score, split_path};
use crate::ui::field::Field;
use crate::ui::painter::{Align, Painter, TextStyle};

mod catalog;
mod draw;
mod hand;

pub use catalog::Catalog;
pub use hand::HandSet;
use hand::HAND_H;

/// Its width, and its height as far as the screen has room (DIP).
pub const WIDTH: f32 = 400.0;
const MOST_H: f32 = 600.0;
const LEAST_H: f32 = 400.0;
/// Room left free on the screen: beside a dock across its end, or beside it.
const SPARE_ACROSS: f32 = 140.0;
const SPARE_BESIDE: f32 = 48.0;
const PAD: f32 = 16.0;
const BOX_H: f32 = 36.0;
const HEAD_TOP: f32 = 30.0;
/// The list's margin from the sides, and its rows' own inside.
const SIDE: f32 = 10.0;
const INDENT: f32 = 10.0;
const HEAD_H: f32 = 30.0;
const COLUMNS: usize = 4;
const TILE_H: f32 = 68.0;
const ICON: f32 = 32.0;
const ROW_H: f32 = 36.0;
const ROW_ICON: f32 = 22.0;
const LETTER_H: f32 = 28.0;
const FOOT_H: f32 = 52.0;
const BUTTON_H: f32 = 36.0;
/// Recent apps shown: two rows of tiles.
const RECENT: usize = 2 * COLUMNS;
/// How far a notch of the wheel scrolls.
const NOTCH: f32 = 54.0;
const MOST_ICONS: usize = 400;
/// Apps from the top of the list whose icons are kept while it is closed,
/// with the recent ones': what shows first when it opens.
const KEEP_ICONS: usize = 16;
/// The power choices.
const POWER_W: f32 = 180.0;
const POWER_ROW: f32 = 34.0;
const POWER_SEP: f32 = 9.0;
const DETAIL_W: f32 = 150.0;
const HINT: &str = "Search apps, settings and files";
const RECENT_HEAD: &str = "Recent";
const CLEAR: &str = "Clear";

const GLYPH_SEARCH: char = '\u{E721}';
const GLYPH_APP: char = '\u{ECAA}';
const GLYPH_SETTINGS: char = '\u{E713}';
const GLYPH_FILE: char = '\u{E8A5}';
const GLYPH_FOLDER: char = '\u{E8B7}';
const GLYPH_POWER: char = '\u{E7E8}';

/// Its height on a screen `screen_h` DIP high, with the dock across the
/// screen's end (below or above it) or beside it.
pub fn height_for(screen_h: f32, across: bool) -> f32 {
    let spare = if across { SPARE_ACROSS } else { SPARE_BESIDE };
    (screen_h - spare).clamp(LEAST_H, MOST_H)
}

/// The letter an app is listed under: its first, or "#" for a digit or sign.
fn letter_of(name: &str) -> char {
    match name.trim_start().chars().next() {
        Some(c) if c.is_alphabetic() => c.to_uppercase().next().unwrap_or(c),
        _ => '#',
    }
}

/// The apps from A to Z, those under "#" first, each once.
fn sorted(mut apps: Vec<AppItem>) -> Vec<AppItem> {
    let mut seen = HashSet::new();
    apps.retain(|a| seen.insert(a.id.clone()));
    apps.sort_by_cached_key(|a| (letter_of(&a.name) != '#', a.name.trim_start().to_lowercase()));
    apps
}

fn app_found(a: &AppItem) -> Found {
    Found { name: a.name.clone(), detail: "App".into(), target: Target::App(a.id.clone()) }
}

fn glyph_of(t: &Target) -> char {
    match t {
        Target::App(_) => GLYPH_APP,
        Target::Page(_) => GLYPH_SETTINGS,
        Target::File(_) => GLYPH_FILE,
        Target::Web(_) | Target::Answer(_) => GLYPH_SEARCH,
    }
}

fn fade(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

/// A nearly solid fill for what lies over the list.
fn solid(theme: &Theme) -> Rgba {
    if gold::light_text(theme) { Rgba(0x2C, 0x2C, 0x30, 0xF4) } else { Rgba(0xF6, 0xF6, 0xF8, 0xF4) }
}

/// The part of `r` inside `to`.
fn clip(r: RectF, to: RectF) -> RectF {
    let (x, y) = (r.x.max(to.x), r.y.max(to.y));
    let (right, bottom) = ((r.x + r.w).min(to.x + to.w), (r.y + r.h).min(to.y + to.h));
    RectF { x, y, w: (right - x).max(0.0), h: (bottom - y).max(0.0) }
}

/// A line of the list.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Line {
    Head(&'static str),
    /// A row of recent apps' tiles, from this one on.
    Tiles(usize),
    /// The casino's hand of cards, all its items on one line.
    Hand,
    Letter(char),
    /// An app of the A to Z list.
    App(usize),
    /// What was found for what is typed.
    Found(usize),
    Note(&'static str),
}

impl Line {
    fn height(self) -> f32 {
        match self {
            Line::Head(_) => HEAD_H,
            Line::Tiles(_) => TILE_H,
            Line::Hand => HAND_H,
            Line::Letter(_) => LETTER_H,
            Line::App(_) | Line::Found(_) | Line::Note(_) => ROW_H,
        }
    }
}

/// The list's lines, each with where it starts (DIP from the list's top):
/// `tiles` recent apps (as a `hand` of cards in the casino) and the apps
/// under their `letters`, or, once something is typed, what was `found`.
fn lines(tiles: usize, letters: &[char], loaded: bool, found: Option<usize>, hand: bool) -> Vec<(f32, Line)> {
    let mut list = Vec::new();
    match found {
        Some(0) => list.push(Line::Note("No results")),
        Some(n) => list.extend((0..n).map(Line::Found)),
        None => {
            if hand {
                list.push(Line::Hand);
            } else if tiles > 0 {
                list.push(Line::Head(RECENT_HEAD));
                list.extend((0..tiles).step_by(COLUMNS).map(Line::Tiles));
            }
            list.push(Line::Head("All apps"));
            if letters.is_empty() {
                list.push(Line::Note(if loaded { "No apps found" } else { "Loading apps…" }));
            }
            for (i, c) in letters.iter().enumerate() {
                if i == 0 || letters[i - 1] != *c {
                    list.push(Line::Letter(*c));
                }
                list.push(Line::App(i));
            }
        }
    }
    let mut y = 0.0;
    list.into_iter()
        .map(|l| {
            let at = y;
            y += l.height();
            (at, l)
        })
        .collect()
}

/// Where each item of the list is (the tiles first) in a list `w` wide,
/// with the top of what belongs to it: a heading right above shows with it.
fn items(lines: &[(f32, Line)], tiles: usize, w: f32) -> Vec<(RectF, f32)> {
    let tile_w = w / COLUMNS as f32;
    let mut out = Vec::new();
    for (k, (y, line)) in lines.iter().enumerate() {
        let top = match k.checked_sub(1).map(|p| lines[p]) {
            Some((above, Line::Head(_) | Line::Letter(_))) => above,
            _ => *y,
        };
        match line {
            Line::Tiles(from) => {
                for t in *from..(*from + COLUMNS).min(tiles) {
                    out.push((RectF { x: (t - from) as f32 * tile_w, y: *y, w: tile_w, h: TILE_H }, top));
                }
            }
            // Each card is placed as it is drawn; here the hand stands for all.
            Line::Hand => out.extend((0..tiles).map(|_| (RectF { x: 0.0, y: *y, w, h: HAND_H }, top))),
            Line::App(_) | Line::Found(_) => out.push((RectF { x: 0.0, y: *y, w, h: ROW_H }, top)),
            Line::Head(_) | Line::Letter(_) | Line::Note(_) => {}
        }
    }
    out
}

/// The scroll that shows `top..bottom` in a view `view` high, moving as
/// little as it can (the top wins when it doesn't fit).
fn into_view(scroll: f32, top: f32, bottom: f32, view: f32) -> f32 {
    scroll.max(bottom - view).min(top)
}

/// Where an arrow or page key moves the selection among `tiles` recent apps
/// in rows of `cols`, followed by `rows` lines of a list (`page` of them
/// make a page). `None`: not a key for that, or nothing to select.
fn step(sel: Option<usize>, key: VIRTUAL_KEY, tiles: usize, cols: usize, rows: usize, page: usize) -> Option<usize> {
    let cols = cols.max(1);
    if ![VK_DOWN, VK_UP, VK_LEFT, VK_RIGHT, VK_NEXT, VK_PRIOR].contains(&key) {
        return None;
    }
    let last = (tiles + rows).checked_sub(1)?;
    let Some(s) = sel else { return Some(0) };
    let in_tiles = s < tiles;
    let col = s % cols;
    let last_row = tiles.saturating_sub(1) / cols;
    // Below the tiles: the list's first line, when it has one.
    let below = |or: usize| if rows > 0 { tiles } else { or };
    Some(match key {
        VK_LEFT if in_tiles && col > 0 => s - 1,
        VK_RIGHT if in_tiles && col + 1 < cols && s + 1 < tiles => s + 1,
        VK_LEFT | VK_RIGHT => s,
        VK_DOWN if in_tiles && s / cols < last_row => (s + cols).min(tiles - 1),
        VK_DOWN if in_tiles => below(s),
        VK_DOWN => (s + 1).min(last),
        VK_UP if in_tiles => s.checked_sub(cols).unwrap_or(s),
        VK_UP if s == tiles && tiles > 0 => last_row * cols,
        VK_UP => s.saturating_sub(1),
        VK_NEXT if in_tiles => below(last),
        VK_NEXT => (s + page).min(last),
        _ if s > tiles => s.saturating_sub(page).max(tiles),
        _ => 0,
    })
}

/// The power choices' rows and separators, from the top of their panel,
/// and its height: the session's choices, a line, the PC's.
fn power_layout(choices: &[Power]) -> (Vec<RectF>, Vec<f32>, f32) {
    let mut y = 6.0;
    let (mut rows, mut seps) = (Vec::new(), Vec::new());
    for (k, c) in choices.iter().enumerate() {
        if k > 0 && choices[k - 1].is_session() && !c.is_session() {
            seps.push(y + POWER_SEP / 2.0);
            y += POWER_SEP;
        }
        rows.push(RectF { x: 6.0, y, w: POWER_W - 12.0, h: POWER_ROW });
        y += POWER_ROW;
    }
    (rows, seps, y + 6.0)
}

/// What a click does.
#[derive(Clone, Debug, PartialEq)]
pub enum StartAction {
    /// The search box (it has the keyboard already).
    Focus,
    AllApps,
    Open(Found),
    Settings,
    Explorer,
    /// Forgets the recent apps.
    ClearRecent,
    /// Shows or hides the power choices.
    Power,
    Do(Power),
    /// A click beside the power choices.
    Dismiss,
    /// The casino's hand takes another set of apps.
    Hand(HandSet),
    /// The casino's row of cards moves one card on (or back).
    Slide(bool),
}

#[derive(Clone, Debug)]
pub struct StartHit {
    pub rect: RectF,
    pub hover: Option<RectF>,
    pub action: StartAction,
}

/// What a key asks for.
#[derive(Debug, PartialEq)]
pub enum Keyed {
    /// Not a key for the menu.
    Ignored,
    Redraw,
    Run(StartAction),
    Close,
}

/// The list as laid out: its lines, each item's place with the top of what
/// belongs to it, and how many items are recent tiles.
struct Laid {
    lines: Vec<(f32, Line)>,
    items: Vec<(RectF, f32)>,
    tiles: usize,
}

impl Laid {
    fn height(&self) -> f32 {
        self.lines.last().map_or(0.0, |(y, l)| y + l.height())
    }
}

/// Elapsed visual time, with a pace captured once per gesture.
fn paced_elapsed(now: u64, start: u64, pace: f32) -> f32 {
    now.saturating_sub(start) as f32 / pace.max(0.1)
}

/// The open menu.
pub struct StartMenu {
    pub field: Field,
    /// The Windows key went down while this window had the keyboard, with
    /// no other key since: its release closes the menu.
    pub win_held: bool,
    /// Drawn as the casino: recent apps as cards, gold marks, a coin for
    /// power. It follows the dock's `icon_style`.
    pub casino: bool,
    /// Opt-in from the actual Config: art only, never changes menu layout.
    pub(super) arcade_impact: bool,
    /// Windows' animations are on: cards turn over and the row slides.
    pub moving: bool,
    /// The dock's pins, for the hand's Pinned set.
    pub pins: Vec<String>,
    /// The time for what moves (ms), set before the menu is drawn or asked.
    pub now: u64,
    /// New animations read this pace. Active ones keep their original tempo.
    pace: f32,
    flip_pace: f32,
    slide_pace: f32,
    hand_set: HandSet,
    /// The card the row keeps to while the list has the selection.
    hand_focus: usize,
    hover_card: Option<usize>,
    /// The old set turning face down before the new turns up, and the
    /// row's first card it had; when that began.
    going: Vec<Found>,
    going_first: f32,
    flip_at: Option<u64>,
    /// The row sliding: its first card from, to, since.
    slide: (f32, f32, u64),
    /// Where the hand is and where its cards are, as last drawn.
    hand_rect: Option<RectF>,
    card_hits: Vec<(RectF, usize)>,
    height: f32,
    /// The files for what is typed (or was, until new ones come).
    files: Vec<String>,
    asked: u64,
    found: Vec<Found>,
    sel: Option<usize>,
    scroll: f32,
    /// The selected one couldn't be opened.
    failed: bool,
    /// The power choices while they show, and the one picked.
    power: Option<(Vec<Power>, Option<usize>)>,
    hits: Vec<StartHit>,
    pressed: Option<StartAction>,
    /// Exact published hit, not an app id shared with another row.
    pressed_rect: Option<RectF>,
    press_inside: bool,
    picked_result: bool,
}

impl StartMenu {
    pub fn new(height: f32) -> StartMenu {
        StartMenu {
            field: Field::default(),
            win_held: false,
            casino: false,
            arcade_impact: false,
            moving: false,
            pins: Vec::new(),
            now: 0,
            pace: 1.0,
            flip_pace: 1.0,
            slide_pace: 1.0,
            hand_set: HandSet::Recent,
            hand_focus: 0,
            hover_card: None,
            going: Vec::new(),
            going_first: 0.0,
            flip_at: None,
            slide: (0.0, 0.0, 0),
            hand_rect: None,
            card_hits: Vec::new(),
            height,
            files: Vec::new(),
            asked: 0,
            found: Vec::new(),
            sel: None,
            scroll: 0.0,
            failed: false,
            power: None,
            hits: Vec::new(),
            pressed: None,
            pressed_rect: None,
            press_inside: false,
            picked_result: false,
        }
    }

    pub fn size(&self) -> (f32, f32) {
        (WIDTH, self.height)
    }

    fn typed(&self) -> bool {
        !self.field.text.trim().is_empty()
    }

    /// Below the search box, above the footer.
    fn list_rect(&self) -> RectF {
        let top = PAD + HEAD_TOP + BOX_H + 8.0;
        RectF { x: SIDE, y: top, w: WIDTH - 2.0 * SIDE, h: self.height - FOOT_H - top }
    }

    /// What stands above the A to Z list: the recent apps, or the hand.
    fn tiles(&self, cat: &Catalog) -> Vec<Found> {
        if self.casino { hand::hand_apps(self.hand_set, cat.recent_apps(), &self.pins, &cat.apps).0 } else { cat.recent_apps() }
    }

    fn lay(&self, recent: usize, cat: &Catalog) -> Laid {
        let typed = self.typed();
        let tiles = if typed { 0 } else { recent };
        let lines = lines(tiles, &cat.letters, cat.loaded, typed.then_some(self.found.len()), self.casino);
        let items = items(&lines, tiles, self.list_rect().w);
        Laid { lines, items, tiles }
    }

    /// What item `k` opens.
    fn item(&self, k: usize, cat: &Catalog) -> Option<Found> {
        if self.typed() {
            return self.found.get(k).cloned();
        }
        let recent = self.tiles(cat);
        match recent.get(k) {
            Some(f) => Some(f.clone()),
            None => cat.apps.get(k - recent.len()).map(app_found),
        }
    }

    /// A typed character; whether anything changed.
    pub fn type_char(&mut self, c: char, cat: &Catalog) -> bool {
        // Enter and Esc come as keys.
        if matches!(c, '\r' | '\n' | '\t' | '\u{1b}') {
            return false;
        }
        let before = self.field.text.clone();
        self.field.type_char(c);
        if self.field.text == before {
            return false;
        }
        self.look(cat);
        true
    }

    fn look(&mut self, cat: &Catalog) {
        self.asked += 1;
        if let Some(files) = &cat.files {
            files.ask(self.asked, &self.field.text);
        }
        // Until the new files are there, the old ones that still fit stay.
        let text = self.field.text.clone();
        self.files.retain(|p| score(split_path(p).0, &text).is_some());
        (self.sel, self.scroll, self.power, self.picked_result) = (None, 0.0, None, false);
        self.refresh(cat);
    }

    /// What is found again; the selected result stays selected when better
    /// ones come in above it.
    fn refresh(&mut self, cat: &Catalog) {
        self.failed = false;
        if !self.typed() {
            self.found.clear();
            return;
        }
        let was = self.sel.filter(|s| *s > 0 || self.picked_result).and_then(|s| self.found.get(s).cloned());
        // Nothing here goes online.
        self.found = rank(&cat.apps, &self.files, &self.field.text).into_iter().filter(|f| !matches!(f.target, Target::Web(_))).collect();
        let retained = was.and_then(|w| self.found.iter().position(|f| *f == w));
        self.picked_result &= retained.is_some();
        self.sel = retained.or((!self.found.is_empty()).then_some(0));
        if let Some(sel) = retained {
            let view = self.list_rect().h;
            if let Some((r, top)) = self.lay(0, cat).items.get(sel) {
                self.scroll = into_view(self.scroll, *top, r.y + r.h, view).max(0.0);
            }
        }
    }

    /// The list of apps changed.
    pub fn on_apps(&mut self, cat: &Catalog) {
        if self.typed() {
            self.refresh(cat);
        } else {
            // What was selected moved.
            self.sel = None;
        }
    }

    /// Files for question number `asked`; whether they are for this one.
    pub fn on_files(&mut self, asked: u64, paths: Option<Vec<String>>, cat: &Catalog) -> bool {
        if asked != self.asked {
            return false;
        }
        self.files = paths.unwrap_or_default();
        self.refresh(cat);
        true
    }

    pub fn on_key(&mut self, key: VIRTUAL_KEY, cat: &Catalog) -> Keyed {
        if let Some((choices, picked)) = &mut self.power {
            let n = choices.len();
            return match key {
                VK_ESCAPE => {
                    self.power = None;
                    Keyed::Redraw
                }
                VK_RETURN => picked.and_then(|k| choices.get(k)).map_or(Keyed::Ignored, |p| Keyed::Run(StartAction::Do(*p))),
                VK_DOWN | VK_UP if n > 0 => {
                    let down = key == VK_DOWN;
                    *picked = Some(match *picked {
                        None if down => 0,
                        None => n - 1,
                        Some(k) if down => (k + 1) % n,
                        Some(k) => (k + n - 1) % n,
                    });
                    Keyed::Redraw
                }
                _ => Keyed::Ignored,
            };
        }
        match key {
            VK_ESCAPE if !self.field.text.is_empty() => {
                self.field.text.clear();
                self.look(cat);
                Keyed::Redraw
            }
            VK_ESCAPE => Keyed::Close,
            VK_RETURN => self.sel.and_then(|k| self.item(k, cat)).map_or(Keyed::Ignored, |f| Keyed::Run(StartAction::Open(f))),
            // Tab turns up the next set, as a click on it would.
            VK_TAB if self.casino && !self.typed() => {
                self.pick_set(self.hand_set.next(), cat);
                Keyed::Redraw
            }
            _ => {
                let laid = self.lay(self.tiles(cat).len(), cat);
                let view = self.list_rect().h;
                let page = ((view / ROW_H).floor() as usize).max(1);
                let cols = if self.casino { laid.tiles } else { COLUMNS };
                let Some(mut to) = step(self.sel, key, laid.tiles, cols, laid.items.len() - laid.tiles, page) else { return Keyed::Ignored };
                if self.casino && to < laid.tiles {
                    // Up from the list comes back to the card the row holds.
                    if self.sel.is_some_and(|s| s >= laid.tiles) {
                        to = self.hand_focus.min(laid.tiles - 1);
                    }
                    self.hand_focus = to;
                }
                (self.sel, self.failed, self.picked_result) = (Some(to), false, self.typed());
                if let Some((r, top)) = laid.items.get(to) {
                    self.scroll = into_view(self.scroll, *top, r.y + r.h, view).max(0.0);
                }
                Keyed::Redraw
            }
        }
    }

    /// Scrolls the list, or over the hand moves along its cards; whether it
    /// moved.
    pub fn on_wheel(&mut self, delta: i32, x: f32, y: f32, cat: &Catalog) -> bool {
        if self.power.is_some() {
            return false;
        }
        if self.hand_rect.is_some_and(|r| r.contains(x, y)) {
            return self.slide_hand(delta < 0, cat);
        }
        let most = (self.lay(self.tiles(cat).len(), cat).height() - self.list_rect().h).max(0.0);
        let to = (self.scroll - delta as f32 / 120.0 * NOTCH).clamp(0.0, most);
        let moved = to != self.scroll;
        self.scroll = to;
        moved
    }

    pub fn wants_wheel(&self, x: f32, y: f32) -> bool {
        self.power.is_none() && self.list_rect().contains(x, y)
    }

    pub fn context_app(&mut self, pointer: Option<(f32, f32)>, cat: &Catalog) -> Option<(Found, RectF)> {
        self.cancel_press();
        if self.power.is_some() {
            return None;
        }
        let hit = if let Some((x, y)) = pointer {
            self.hit_at(x, y)
        } else {
            let item = self.item(self.sel.unwrap_or(0), cat)?;
            self.hits.iter().find(|h| h.action == StartAction::Open(item.clone()))
        }?;
        match &hit.action {
            StartAction::Open(f) if matches!(f.target, Target::App(_)) => Some((f.clone(), hit.rect)),
            _ => None,
        }
    }

    fn arcade_feedback(&self) -> bool { self.casino && self.arcade_impact }

    /// Immediate, static feedback also works with reduced motion enabled.
    pub(super) fn pressed_at(&self) -> Option<RectF> {
        if !self.arcade_feedback() || !self.press_inside { return None; }
        let rect = self.pressed_rect?;
        let action = self.pressed.as_ref()?;
        if matches!(action, StartAction::Dismiss) { return None; }
        self.hit_at(rect.x+rect.w*0.5, rect.y+rect.h*0.5)
            .filter(|h| h.rect == rect && &h.action == action).map(|h| h.rect)
    }

    pub fn press(&mut self, x: f32, y: f32) -> bool {
        let was = self.pressed_at();
        let hit = self.hit_at(x, y).map(|h| (h.rect, h.action.clone()));
        self.pressed_rect = hit.as_ref().map(|(r, _)| *r);
        self.pressed = hit.map(|(_, a)| a);
        self.press_inside = self.pressed_rect.is_some();
        self.pressed_at() != was
    }

    pub(super) fn point_press(&mut self, x: f32, y: f32) -> bool {
        let was = self.pressed_at();
        self.press_inside = self.hit_at(x, y).is_some_and(|h|
            Some(h.rect) == self.pressed_rect && Some(&h.action) == self.pressed.as_ref());
        self.pressed_at() != was
    }

    pub fn release(&mut self, x: f32, y: f32) -> Option<StartAction> {
        let pressed = self.pressed.take();
        self.pressed_rect = None;
        self.press_inside = false;
        let pressed = pressed?;
        self.hit_at(x, y).filter(|h| h.action == pressed).map(|_| pressed)
    }

    pub fn cancel_press(&mut self) -> bool {
        let was = self.pressed_at().is_some();
        self.pressed = None;
        self.pressed_rect = None;
        self.press_inside = false;
        was
    }

    pub(super) fn set_arcade_impact(&mut self, enable: bool) -> bool {
        let changed = self.arcade_impact != enable;
        self.arcade_impact = enable;
        // An ink-only change does not disturb the action or its exact hit.
        changed
    }

    /// Switch the open menu's logical style in place. Its layout can
    /// change (cards vs tiles), so retire the old press and animation;
    /// preserve the same executable/search result rather than an index.
    pub(super) fn set_style(&mut self, casino: bool, arcade: bool, cat: &Catalog) -> bool {
        let ink_changed=self.set_arcade_impact(arcade);
        if self.casino==casino { return ink_changed; }

        let typed=self.typed();
        let old_tiles=if typed { 0 } else { self.tiles(cat).len() };
        let old_list=self.sel.filter(|i| !typed && *i>=old_tiles).map(|i| i-old_tiles);
        let old=self.sel.and_then(|i| self.item(i,cat));
        self.cancel_press();
        self.casino=casino;
        self.going.clear();
        self.going_first=0.0;
        self.flip_at=None;
        self.hover_card=None;
        self.hand_rect=None;
        self.card_hits.clear();
        self.hits.clear();

        if !typed {
            let tiles=self.tiles(cat);
            let n=tiles.len();
            self.sel=old.and_then(|f| {
                let same_list=old_list.filter(|i| cat.apps.get(*i).is_some_and(|a|app_found(a).target==f.target));
                same_list.map(|i|n+i)
                    .or_else(||tiles.iter().position(|item|item.target==f.target))
                    .or_else(||cat.apps.iter().position(|a|app_found(a).target==f.target).map(|i|n+i))
            });
            if self.sel.is_none() { self.failed=false; }
            if self.casino {
                self.hand_focus=self.sel.filter(|i|*i<n).unwrap_or(self.hand_focus).min(n.saturating_sub(1));
                let first=hand::first_shown(self.hand_focus,n,self.list_rect().w-2.0*INDENT) as f32;
                self.slide=(first,first,self.now);
            } else {
                self.slide=(0.0,0.0,self.now);
            }
            let laid=self.lay(n,cat);
            let view=self.list_rect().h;
            if let Some((r,top))=self.sel.and_then(|i|laid.items.get(i)) {
                self.scroll=into_view(self.scroll,*top,r.y+r.h,view);
            }
            self.scroll=self.scroll.clamp(0.0,(laid.height()-view).max(0.0));
        } else {
            // Typed results and their scroll/focus are independent of
            // hand/list layout. Leave them exactly as they were.
            self.slide=(0.0,0.0,self.now);
        }
        true
    }

    pub fn show_all_apps(&mut self, cat: &Catalog) {
        if self.typed() {
            self.field.text.clear();
            self.look(cat);
        }
        let recent = self.tiles(cat).len();
        let laid = self.lay(recent, cat);
        let Some((_, top)) = laid.items.get(recent) else { return };
        self.scroll = (*top - HEAD_H).clamp(0.0, (laid.height() - self.list_rect().h).max(0.0));
        self.sel = Some(recent);
    }

    pub fn hit_at(&self, x: f32, y: f32) -> Option<&StartHit> {
        self.hits.iter().rev().find(|h| h.rect.contains(x, y))
    }

    /// The hand takes `set`: the cards it holds turn face down and the new
    /// ones turn up. The same set again changes nothing.
    pub fn pick_set(&mut self, set: HandSet, cat: &Catalog) {
        if set == self.hand_set {
            return;
        }
        let old = self.tiles(cat);
        let first = self.slide.1;
        self.hand_set = set;
        let n = self.tiles(cat).len();
        if self.sel.is_some_and(|s| s < old.len()) {
            self.sel = None;
        } else if let Some(s) = self.sel {
            // The list below moves with the hand's length.
            self.sel = Some(s - old.len() + n);
        }
        (self.hand_focus, self.hover_card, self.failed) = (0, None, false);
        self.slide = (0.0, 0.0, self.now);
        if self.moving {
            (self.going, self.going_first, self.flip_at) = (old, first, Some(self.now));
            self.flip_pace = self.pace;
        }
    }

    /// The row picks the next card (or the one before); whether it moved.
    /// The selection follows while it is in the hand.
    pub fn slide_hand(&mut self, forward: bool, cat: &Catalog) -> bool {
        let n = self.tiles(cat).len();
        let from = self.sel.filter(|s| *s < n).unwrap_or(self.hand_focus);
        let to = if forward { (from + 1).min(n.saturating_sub(1)) } else { from.saturating_sub(1) };
        if to == from || n == 0 {
            return false;
        }
        self.hand_focus = to;
        if self.sel.is_some_and(|s| s < n) {
            self.sel = Some(to);
        }
        true
    }

    /// The menu opened: its cards turn face up.
    pub fn flip_in(&mut self) {
        if self.casino && self.moving {
            self.flip_at = Some(self.now);
            self.flip_pace = self.pace;
        }
    }

    pub(super) fn set_motion(&mut self, enabled: bool, pace: f32) {
        if !enabled { self.snap_motion(); }
        self.moving = enabled;
        self.pace = pace;
    }

    pub(super) fn snap_motion(&mut self) {
        self.moving = false;
        self.going.clear();
        self.flip_at = None;
        self.slide = (self.slide.1, self.slide.1, self.now);
    }

    /// Whether cards are still turning or the row sliding (at `now`).
    pub fn animating(&self) -> bool {
        let sliding = self.moving && self.slide.0 != self.slide.1 && paced_elapsed(self.now, self.slide.2, self.slide_pace) < hand::SLIDE_MS;
        self.flip_at.is_some() || sliding
    }

    /// The card under the pointer stands out; whether that changed.
    pub fn point_hand(&mut self, x: f32, y: f32) -> bool {
        let over = match self.hit_at(x, y).map(|h| &h.action) {
            Some(StartAction::Open(_)) => self.card_hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, i)| *i),
            _ => None,
        };
        let changed = over != self.hover_card;
        self.hover_card = over;
        changed
    }

    /// Shows or hides the power choices.
    pub fn toggle_power(&mut self) {
        self.power = match self.power {
            Some(_) => None,
            None => Some((power::choices(power::can_sleep()), None)),
        };
    }

    pub fn dismiss(&mut self) {
        self.power = None;
    }

    /// The pointer over the power choices picks one, as the keys do;
    /// whether that changed.
    pub fn point_power(&mut self, x: f32, y: f32) -> bool {
        let over = match self.hit_at(x, y).map(|h| &h.action) {
            Some(StartAction::Do(p)) => Some(*p),
            _ => None,
        };
        let Some((choices, picked)) = &mut self.power else { return false };
        let now = over.and_then(|p| choices.iter().position(|c| *c == p));
        let changed = now != *picked;
        *picked = now;
        changed
    }

    /// `f` couldn't be opened: it says so in its place.
    pub fn could_not_open(&mut self, f: &Found, cat: &Catalog) {
        let k = if self.typed() {
            self.found.iter().position(|x| x == f)
        } else {
            let recent = self.tiles(cat);
            recent.iter().position(|x| x == f).or_else(|| cat.apps.iter().position(|a| app_found(a) == *f).map(|i| i + recent.len()))
        };
        if k.is_some() {
            (self.sel, self.failed) = (k, true);
        }
    }
}

/// A row of the A to Z list, or a result with what it is (`detail`).
fn draw_row(p: &mut Painter, r: RectF, f: &Found, icon: Option<&ID2D1Bitmap1>, detail: bool, failed: bool, theme: &Theme) {
    let i = RectF { x: r.x + INDENT, y: r.y + (r.h - ROW_ICON) / 2.0, w: ROW_ICON, h: ROW_ICON };
    match icon {
        Some(b) => p.scaled_image(b, i),
        None => p.icon(glyph_of(&f.target), i, 15.0, theme.subtext),
    }
    let x = i.x + ROW_ICON + 12.0;
    let right = r.x + r.w - INDENT;
    let side = match () {
        _ if failed => "Couldn't be opened",
        _ if detail => f.detail.as_str(),
        _ => "",
    };
    let st = TextStyle { size: 13.0, color: theme.text, ..TextStyle::default() };
    if side.is_empty() {
        p.text(&f.name, RectF { x, w: right - x, ..r }, &st);
        return;
    }
    let side_st = TextStyle { size: 11.5, color: theme.subtext, align: Align::Right, ..TextStyle::default() };
    let w = (p.text_width(side, &side_st).ceil() + 2.0).min(DETAIL_W);
    p.text(&f.name, RectF { x, w: (right - w - 10.0 - x).max(0.0), ..r }, &st);
    p.text(side, RectF { x: right - w, w, ..r }, &side_st);
}

#[cfg(test)]
mod tests {
    use super::draw::scroll_thumb;
    use super::*;

    #[test]
    fn reduced_motion_finishes_existing_start_flip_and_slide_without_losing_selection() {
        let mut menu = StartMenu::new(560.0);
        menu.casino = true;
        menu.moving = true;
        menu.now = 249;
        menu.hand_focus = 3;
        menu.slide = (0.0, 2.0, 240);
        menu.flip_in();
        assert!(menu.animating());
        menu.snap_motion();
        assert!(!menu.animating());
        assert_eq!(menu.slide, (2.0, 2.0, 249));
        assert_eq!(menu.hand_focus, 3);
    }
    #[test]
    fn start_hand_tempo_is_captured_and_next_transition_uses_new_pace() {
        let mut menu = StartMenu::new(560.0);
        menu.casino = true;
        menu.set_motion(true, 1.5);
        menu.now = 20;
        menu.slide = (0.0, 2.0, 20);
        menu.slide_pace = menu.pace;
        menu.flip_in();
        menu.now = 170;
        menu.set_motion(true, 0.6);
        assert_eq!(paced_elapsed(menu.now, menu.flip_at.unwrap(), menu.flip_pace), 100.0);
        assert_eq!(paced_elapsed(menu.now, menu.slide.2, menu.slide_pace), 100.0);
        assert!(menu.animating());
        menu.flip_in();
        assert_eq!(menu.flip_pace, 0.6);
        menu.set_motion(false, 1.0);
        assert!(!menu.animating());
        menu.set_motion(true, 1.0);
        menu.flip_in();
        assert!(menu.animating());
    }
    use crate::ui::painter::shot;

    fn app(name: &str) -> AppItem {
        AppItem { name: name.into(), id: format!("id-{name}") }
    }

    /// The apps `names`, and `recent` as if opened last to first.
    fn catalog(names: &[&str], recent: &[&str]) -> Catalog {
        let mut c = Catalog::default();
        c.set_apps(names.iter().map(|n| app(n)).collect());
        for n in recent.iter().rev() {
            c.opened(&app_found(&app(n)));
        }
        c
    }

    #[test]
    fn apps_are_listed_a_to_z_with_numbers_first_and_each_once() {
        let mut c = catalog(&["Paint", "7-Zip", "notepad", "Access", "Notes"], &[]);
        assert_eq!(c.apps.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["7-Zip", "Access", "notepad", "Notes", "Paint"]);
        assert_eq!(c.letters, ['#', 'A', 'N', 'N', 'P']);
        assert!(c.set_apps(vec![app("Paint"), app("Paint")]));
        assert_eq!(c.apps.len(), 1);
        // Read again unchanged: what is selected stays.
        assert!(!c.set_apps(vec![app("Paint")]));
        assert_eq!((letter_of(" éclair"), letter_of("(x)")), ('É', '#'));
    }

    #[test]
    fn while_it_is_closed_only_the_icons_shown_first_are_kept() {
        let names: Vec<String> = (0..30).map(|n| format!("App {n:02}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let c = catalog(&names, &["App 29"]);
        let first = c.shown_first();
        assert_eq!(first.len(), KEEP_ICONS + 1);
        assert!(first.iter().any(|of| of.ends_with("id-App 29")));
        assert!(first.iter().any(|of| of.ends_with("id-App 00")));
        assert!(!first.iter().any(|of| of.ends_with("id-App 20")));
    }

    #[test]
    fn the_list_has_recent_tiles_then_every_app_under_its_letter() {
        use Line::*;
        let laid = lines(5, &['#', 'A', 'A', 'B'], true, None, false);
        let kinds: Vec<Line> = laid.iter().map(|(_, l)| *l).collect();
        assert_eq!(kinds, [Head("Recent"), Tiles(0), Tiles(4), Head("All apps"), Letter('#'), App(0), Letter('A'), App(1), App(2), Letter('B'), App(3)]);
        assert_eq!(laid[3].0, HEAD_H + 2.0 * TILE_H);
        // Nothing opened yet, or the list not read yet.
        assert_eq!(lines(0, &['A'], true, None, false)[0].1, Head("All apps"));
        assert_eq!(lines(0, &[], false, None, false)[1].1, Note("Loading apps…"));
    }

    #[test]
    fn typing_shows_only_what_is_found() {
        let kinds = |found| lines(5, &['A'], true, Some(found), false).into_iter().map(|(_, l)| l).collect::<Vec<_>>();
        assert_eq!(kinds(2), [Line::Found(0), Line::Found(1)]);
        assert_eq!(kinds(0), [Line::Note("No results")]);
    }

    #[test]
    fn tiles_stand_four_in_a_row_and_a_heading_shows_with_its_first_item() {
        let laid = lines(5, &['A', 'A'], true, None, false);
        let it = items(&laid, 5, 380.0);
        assert_eq!(it.len(), 7);
        assert_eq!(it[1], (RectF { x: 95.0, y: HEAD_H, w: 95.0, h: TILE_H }, 0.0));
        assert_eq!(it[4].0.y, HEAD_H + TILE_H);
        let first_app = HEAD_H + 2.0 * TILE_H + HEAD_H;
        assert_eq!(it[5], (RectF { x: 0.0, y: first_app + LETTER_H, w: 380.0, h: ROW_H }, first_app));
        assert_eq!(it[6].1, it[6].0.y);
    }

    #[test]
    fn arrows_go_through_the_tiles_then_down_the_list() {
        // Tiles 0 1 2 3, then 4 5; then the rows 6 7 8.
        let s = |sel, key| step(sel, key, 6, COLUMNS, 3, 2);
        assert_eq!(s(None, VK_DOWN), Some(0));
        assert_eq!((s(Some(0), VK_RIGHT), s(Some(3), VK_RIGHT), s(Some(4), VK_LEFT)), (Some(1), Some(3), Some(4)));
        assert_eq!((s(Some(1), VK_DOWN), s(Some(3), VK_DOWN), s(Some(5), VK_DOWN)), (Some(5), Some(5), Some(6)));
        assert_eq!((s(Some(6), VK_UP), s(Some(5), VK_UP), s(Some(1), VK_UP)), (Some(4), Some(1), Some(1)));
        assert_eq!((s(Some(8), VK_DOWN), s(Some(6), VK_RIGHT)), (Some(8), Some(6)));
        assert_eq!((s(Some(2), VK_NEXT), s(Some(6), VK_NEXT), s(Some(7), VK_PRIOR), s(Some(6), VK_PRIOR)), (Some(6), Some(8), Some(6), Some(0)));
        // Results only.
        assert_eq!((step(Some(0), VK_DOWN, 0, COLUMNS, 3, 5), step(Some(0), VK_UP, 0, COLUMNS, 3, 5)), (Some(1), Some(0)));
        assert_eq!((step(None, VK_DOWN, 0, COLUMNS, 0, 2), s(Some(1), VIRTUAL_KEY(0x41))), (None, None));
    }

    #[test]
    fn the_selected_one_is_scrolled_into_view_with_its_heading() {
        assert_eq!(into_view(0.0, 150.0, 186.0, 100.0), 86.0);
        assert_eq!(into_view(300.0, 220.0, 284.0, 100.0), 220.0);
        assert_eq!(into_view(100.0, 120.0, 156.0, 100.0), 100.0);
    }

    #[test]
    fn a_row_half_scrolled_away_is_hit_only_where_it_shows() {
        let list = RectF { x: 10.0, y: 60.0, w: 380.0, h: 400.0 };
        assert_eq!(clip(RectF { x: 10.0, y: 40.0, w: 380.0, h: 36.0 }, list), RectF { x: 10.0, y: 60.0, w: 380.0, h: 16.0 });
        assert_eq!(clip(RectF { x: 10.0, y: 0.0, w: 380.0, h: 36.0 }, list).h, 0.0);
    }

    #[test]
    fn a_line_parts_the_sessions_choices_from_the_pcs() {
        let (rows, seps, h) = power_layout(&power::choices(true));
        assert_eq!(rows.len(), 5);
        assert_eq!(seps, [6.0 + 2.0 * POWER_ROW + POWER_SEP / 2.0]);
        assert_eq!(rows[2].y, 6.0 + 2.0 * POWER_ROW + POWER_SEP);
        assert_eq!(h, 12.0 + 5.0 * POWER_ROW + POWER_SEP);
    }

    #[test]
    fn it_is_as_tall_as_the_screen_has_room_for() {
        assert_eq!(height_for(864.0, true), MOST_H);
        assert_eq!(height_for(600.0, true), 460.0);
        assert_eq!(height_for(480.0, true), LEAST_H);
        assert_eq!(height_for(600.0, false), 552.0);
    }

    #[test]
    fn enter_opens_the_best_result_and_esc_clears_before_it_closes() {
        let cat = catalog(&["Notepad", "Paint", "Notes"], &[]);
        let mut m = StartMenu::new(560.0);
        for c in "note".chars() {
            assert!(m.type_char(c, &cat));
        }
        assert!(!m.type_char('\r', &cat));
        assert_eq!(m.found[0].name, "Notepad");
        assert_eq!(m.on_key(VK_RETURN, &cat), Keyed::Run(StartAction::Open(app_found(&app("Notepad")))));
        assert_eq!((m.on_key(VK_DOWN, &cat), m.sel), (Keyed::Redraw, Some(1)));
        assert_eq!(m.on_key(VK_ESCAPE, &cat), Keyed::Redraw);
        assert!(m.field.text.is_empty() && m.sel.is_none());
        assert_eq!(m.on_key(VK_ESCAPE, &cat), Keyed::Close);
        assert_eq!(m.on_key(VK_RETURN, &cat), Keyed::Ignored);
    }

    #[test]
    fn files_for_an_older_question_are_dropped() {
        let cat = catalog(&["Paint"], &[]);
        let mut m = StartMenu::new(560.0);
        m.type_char('p', &cat);
        m.type_char('l', &cat);
        assert!(!m.on_files(1, Some(vec!["D:\\a\\plan.txt".into()]), &cat));
        assert!(m.on_files(2, Some(vec!["D:\\a\\plan.txt".into()]), &cat));
        assert_eq!(m.found[0].target, Target::File("D:\\a\\plan.txt".into()));
    }

    #[test]
    fn the_power_choices_take_the_keys_while_they_show() {
        let cat = catalog(&[], &[]);
        let mut m = StartMenu::new(560.0);
        m.power = Some((power::choices(false), None));
        assert_eq!(m.on_key(VK_RETURN, &cat), Keyed::Ignored);
        assert_eq!(m.on_key(VK_UP, &cat), Keyed::Redraw);
        assert_eq!(m.on_key(VK_RETURN, &cat), Keyed::Run(StartAction::Do(Power::ShutDown)));
        assert_eq!(m.on_key(VK_ESCAPE, &cat), Keyed::Redraw);
        assert!(m.power.is_none());
    }

    const NAMES: [&str; 14] = ["Calculator", "Camera", "Clock", "Mail", "Maps", "Music", "Notepad", "Paint", "Photos", "Recorder", "Snipping", "Terminal", "Weather", "Zoom"];

    fn drawn(m: &mut StartMenu, cat: &mut Catalog) {
        let h = m.height as u32;
        shot::drawn(&shot::device(), (WIDTH as u32, h), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| m.draw(p, cat));
    }

    #[test]
    fn every_part_can_be_clicked_and_stays_inside() {
        let mut cat = catalog(&NAMES, &["Paint", "Notepad"]);
        let mut m = StartMenu::new(460.0);
        drawn(&mut m, &mut cat);
        let has = |m: &StartMenu, a: StartAction| m.hits.iter().any(|h| h.action == a);
        assert!(has(&m, StartAction::Settings) && has(&m, StartAction::Explorer) && has(&m, StartAction::Power) && has(&m, StartAction::ClearRecent));
        let tile = m.hits.iter().find(|h| h.action == StartAction::Open(app_found(&app("Paint")))).expect("a tile").rect;
        assert_eq!(m.hit_at(tile.x + 4.0, tile.y + 4.0).map(|h| &h.action), Some(&StartAction::Open(app_found(&app("Paint")))));
        let inside = |r: RectF| r.x >= 0.0 && r.y >= 0.0 && r.x + r.w <= WIDTH && r.y + r.h <= 460.0;
        assert!(m.hits.iter().all(|h| inside(h.rect)));
        // At the end of the list the last app shows, never over the footer.
        for _ in 0..40 {
            m.on_wheel(-120, 0.0, 0.0, &cat);
        }
        drawn(&mut m, &mut cat);
        let opens: Vec<&StartHit> = m.hits.iter().filter(|h| matches!(h.action, StartAction::Open(_))).collect();
        assert!(opens.iter().any(|h| h.action == StartAction::Open(app_found(&app("Zoom")))));
        assert!(opens.iter().all(|h| h.rect.y + h.rect.h <= 460.0 - FOOT_H));
        // With the power choices up, a click beside them only closes them.
        m.power = Some((power::choices(true), None));
        drawn(&mut m, &mut cat);
        assert_eq!(m.hit_at(40.0, 120.0).map(|h| &h.action), Some(&StartAction::Dismiss));
        let off = m.hits.iter().find(|h| h.action == StartAction::Do(Power::ShutDown)).expect("shut down").rect;
        assert!(inside(off) && m.point_power(off.x + 4.0, off.y + 4.0));
        assert_eq!(m.power.as_ref().map(|(_, k)| *k), Some(Some(4)));
    }

    #[test]
    fn start_all_apps_jumps_without_discarding_recents_and_rejects_a_mismatched_release() {
        let mut cat = catalog(&NAMES, &["Paint", "Notepad"]);
        let mut m = StartMenu::new(400.0);
        drawn(&mut m, &mut cat);
        let jump = m.hits.iter().find(|h| h.action == StartAction::AllApps).unwrap().rect;
        let power = m.hits.iter().find(|h| h.action == StartAction::Power).unwrap().rect;
        m.press(jump.x + 2.0, jump.y + 2.0);
        assert_eq!(m.release(power.x + 2.0, power.y + 2.0), None);
        m.press(jump.x + 2.0, jump.y + 2.0);
        assert_eq!(m.release(jump.x + 2.0, jump.y + 2.0), Some(StartAction::AllApps));
        m.show_all_apps(&cat);
        assert!(m.scroll > 0.0);
        assert_eq!(m.item(m.sel.unwrap(), &cat), Some(app_found(&app("Calculator"))));
        assert_eq!(cat.recent_apps().len(), 2);
        assert!(!m.wants_wheel(jump.x + 2.0, jump.y + 2.0));
        assert!(m.wants_wheel(40.0, 160.0));
    }

    #[test]
    fn context_hit_is_an_app_in_recent_all_apps_and_search_but_not_settings() {
        let mut cat = catalog(&NAMES, &["Paint"]);
        let mut m = StartMenu::new(460.0);
        drawn(&mut m, &mut cat);
        let check = |m: &mut StartMenu, cat: &Catalog, name: &str| {
            let hit = m.hits.iter().find(|h| h.action == StartAction::Open(app_found(&app(name)))).unwrap().rect;
            assert_eq!(m.context_app(Some((hit.x + 3.0, hit.y + 3.0)), cat).map(|(f, _)| f.name), Some(name.to_owned()));
        };
        check(&mut m, &cat, "Paint");
        m.show_all_apps(&cat);
        drawn(&mut m, &mut cat);
        check(&mut m, &cat, "Calculator");
        m.field = Field::typed("paint");
        m.refresh(&cat);
        drawn(&mut m, &mut cat);
        check(&mut m, &cat, "Paint");
        assert_eq!(m.context_app(None, &cat).map(|(f, _)| f.name), Some("Paint".into()));
        let r = m.hits.iter().find(|h| h.action == StartAction::Settings).unwrap().rect;
        assert!(m.context_app(Some((r.x + 4.0, r.y + 4.0)), &cat).is_none());
    }

    #[test]
    fn scrollbar_marker_exists_only_for_a_long_list() {
        assert!(scroll_thumb(220.0, 220.0, 0.0).is_none());
        let a = scroll_thumb(220.0, 620.0, 0.0).unwrap();
        let b = scroll_thumb(220.0, 620.0, 400.0).unwrap();
        assert!(a.0 < b.0 && a.1 == b.1 && b.0 + b.1 <= 220.0);
    }

    #[test]
    fn the_recent_apps_can_be_forgotten() {
        let mut cat = catalog(&NAMES, &["Paint", "Notepad"]);
        let mut m = StartMenu::new(460.0);
        drawn(&mut m, &mut cat);
        let clear = m.hits.iter().find(|h| h.action == StartAction::ClearRecent).expect("Clear").rect;
        // At the end of the heading, above the tiles.
        let tile = m.hits.iter().find(|h| matches!(h.action, StartAction::Open(_))).expect("a tile").rect;
        assert!(clear.x > WIDTH / 2.0 && clear.y + clear.h <= tile.y);
        cat.clear_recent();
        drawn(&mut m, &mut cat);
        assert!(cat.recent_apps().is_empty());
        assert!(!m.hits.iter().any(|h| h.action == StartAction::ClearRecent));
    }

    #[test]
    fn what_could_not_be_opened_says_so_in_its_place() {
        let cat = catalog(&NAMES, &["Paint"]);
        let mut m = StartMenu::new(460.0);
        m.could_not_open(&app_found(&app("Clock")), &cat);
        // The tile comes first, then Calculator, Camera, Clock.
        assert_eq!((m.sel, m.failed), (Some(3), true));
    }

    #[test]
    fn the_casino_hand_takes_another_set_by_click_or_tab_and_keeps_its_place() {
        let mut cat = catalog(&NAMES, &["Paint", "Notepad"]);
        let mut m = StartMenu::new(560.0);
        m.casino = true;
        m.pins = vec!["shell:AppsFolder\\id-Mail".into()];
        drawn(&mut m, &mut cat);
        let sets: Vec<&StartAction> = m.hits.iter().map(|h| &h.action).filter(|a| matches!(a, StartAction::Hand(_))).collect();
        assert_eq!(sets.len(), 3);
        assert!(m.hits.iter().any(|h| h.action == StartAction::Open(app_found(&app("Notepad")))));
        // Right goes along the cards, down leaves them, up comes back to the same.
        assert_eq!(m.on_key(VK_RIGHT, &cat), Keyed::Redraw);
        assert_eq!(m.on_key(VK_RIGHT, &cat), Keyed::Redraw);
        assert_eq!(m.sel, Some(1));
        m.on_key(VK_DOWN, &cat);
        assert_eq!(m.sel, Some(2));
        m.on_key(VK_UP, &cat);
        assert_eq!(m.sel, Some(1));
        // Tab turns up the pins; the same set again changes nothing.
        assert_eq!(m.on_key(VK_TAB, &cat), Keyed::Redraw);
        assert_eq!((m.hand_set, m.sel, m.tiles(&cat).len()), (HandSet::Pinned, None, 1));
        m.pick_set(HandSet::Pinned, &cat);
        assert_eq!(m.hand_set, HandSet::Pinned);
        // Without animations nothing is left to turn.
        assert!(!m.animating());
    }

    #[test]
    fn the_arrows_move_along_a_long_row_and_stop_at_its_ends() {
        let mut cat = catalog(&NAMES, &[]);
        let mut m = StartMenu::new(560.0);
        m.casino = true;
        m.pick_set(HandSet::All, &cat);
        drawn(&mut m, &mut cat);
        let slides: Vec<&StartAction> = m.hits.iter().map(|h| &h.action).filter(|a| matches!(a, StartAction::Slide(_))).collect();
        assert_eq!(slides.len(), 2, "more cards than fit: arrows at both ends");
        assert!(!m.slide_hand(false, &cat), "the first card is the end");
        assert!(m.slide_hand(true, &cat) && m.hand_focus == 1);
        // The selection follows while it is in the hand.
        m.sel = Some(1);
        assert!(m.slide_hand(true, &cat));
        assert_eq!((m.sel, m.hand_focus), (Some(2), 2));
        // A short hand has no arrows.
        let mut short = catalog(&NAMES, &["Paint", "Notepad"]);
        let mut m = StartMenu::new(560.0);
        m.casino = true;
        drawn(&mut m, &mut short);
        assert!(!m.hits.iter().any(|h| matches!(h.action, StartAction::Slide(_))));
    }

    #[test]
    fn the_wheel_over_the_hand_moves_along_it_and_elsewhere_scrolls_the_list() {
        let mut cat = catalog(&NAMES, &[]);
        let mut m = StartMenu::new(560.0);
        m.casino = true;
        m.pick_set(HandSet::All, &cat);
        drawn(&mut m, &mut cat);
        let hand = m.hand_rect.expect("the hand shows");
        let (x, y) = (hand.x + hand.w / 2.0, hand.y + hand.h / 2.0);
        assert!(m.on_wheel(-120, x, y, &cat));
        assert_eq!((m.hand_focus, m.scroll), (1, 0.0));
        assert!(m.on_wheel(120, x, y, &cat) && m.hand_focus == 0);
        assert!(!m.on_wheel(120, x, y, &cat), "the first card is the end");
        assert!(m.on_wheel(-120, 200.0, 500.0, &cat) && m.scroll > 0.0);
    }

    #[test]
    fn cards_turn_face_up_when_it_opens_and_then_stop() {
        let mut cat = catalog(&NAMES, &["Paint", "Notepad"]);
        let mut m = StartMenu::new(560.0);
        (m.casino, m.moving, m.now) = (true, true, 5000);
        m.flip_in();
        assert!(m.animating());
        drawn(&mut m, &mut cat);
        m.now = 9000;
        drawn(&mut m, &mut cat);
        assert!(!m.animating());
    }

    #[test]
    fn arcade_press_uses_the_exact_hit_and_cancels_without_an_action_or_motion() {
        let mut cat = catalog(&NAMES, &["Paint", "Notepad"]);
        let mut m = StartMenu::new(560.0);
        m.casino = true;
        m.set_arcade_impact(true);
        let draw = |menu: &mut StartMenu, cat: &mut Catalog| {
            shot::drawn(&shot::device(), (WIDTH as u32, 560), 1.0, (0, 0),
                Rgba(0, 0, 0, 0), |p| menu.draw(p, cat))
        };
        let original = draw(&mut m, &mut cat);
        let hit = m.hits.iter().find(|h| h.action == StartAction::Open(app_found(&app("Paint")))).expect("paint").clone();
        let (x,y) = (hit.rect.x+hit.rect.w/2.0, hit.rect.y+hit.rect.h/2.0);
        let before: Vec<_> = m.hits.iter().map(|h|(h.rect,h.action.clone())).collect();
        assert!(m.press(x,y));
        assert_eq!(m.pressed_at(),Some(hit.rect));
        let pressed = draw(&mut m, &mut cat);
        assert_ne!(pressed,original,"the press is visible without animation");
        assert_eq!(before,m.hits.iter().map(|h|(h.rect,h.action.clone())).collect::<Vec<_>>());
        assert!(m.point_press(-1.0,-1.0));
        assert_eq!(m.pressed_at(),None);
        assert!(m.point_press(x,y));
        assert!(m.cancel_press());
        assert_eq!(m.release(x,y),None);
        assert_eq!(draw(&mut m,&mut cat),original);
        assert!(m.press(x,y));
        assert_eq!(m.release(x,y),Some(hit.action));
        assert_eq!(draw(&mut m,&mut cat),original);
        assert!(!m.animating());
        m.set_arcade_impact(false);
        assert!(!m.press(x,y) && m.pressed_at().is_none(),"legacy visual is untouched");
        m.cancel_press();
    }

    #[test]
    fn live_start_style_change_remaps_selection_and_retires_old_hits_in_place() {
        let mut cat=catalog(&NAMES,&["Paint","Notepad"]);
        let mut m=StartMenu::new(560.0);
        m.set_style(true,true,&cat);
        m.set_motion(true,1.0);
        m.pick_set(HandSet::All,&cat);
        // A list selection may have the same app in the hand. Preserve the
        // actual selected list occurrence (not the hand's index).
        let i=cat.apps.iter().position(|a|a.name=="Clock").unwrap();
        m.sel=Some(m.tiles(&cat).len()+i);
        let selected=m.item(m.sel.unwrap(),&cat).unwrap();
        m.snap_motion();
        drawn(&mut m,&mut cat);
        let old_hit=m.hits.iter().find(|h|h.action==StartAction::AllApps).unwrap().rect;
        assert!(m.press(old_hit.x+2.0,old_hit.y+2.0));
        assert!(m.set_style(false,false,&cat));
        assert!(!m.casino && !m.arcade_impact && m.hits.is_empty());
        assert_eq!(m.sel,Some(m.tiles(&cat).len()+i));
        assert_eq!(m.item(m.sel.unwrap(),&cat),Some(selected.clone()));
        drawn(&mut m,&mut cat);
        assert_eq!(m.release(old_hit.x+2.0,old_hit.y+2.0),None);
        assert!(!m.animating());
        assert!(m.set_style(true,true,&cat));
        assert!(m.casino && m.arcade_impact);
        assert_eq!(m.item(m.sel.unwrap(),&cat),Some(selected));

        m.field=Field::typed("pa");
        m.refresh(&cat);
        let old=(m.sel,m.scroll,m.found.clone(),m.field.text.clone());
        assert!(m.set_style(false,false,&cat));
        assert_eq!((m.sel,m.scroll,m.found.clone(),m.field.text.clone()),old);
        assert!(m.set_style(true,true,&cat));
        assert_eq!((m.sel,m.scroll,m.found.clone(),m.field.text.clone()),old);
        assert!(!m.set_style(true,true,&cat));
    }

    #[test]
    fn an_unavailable_hand_only_selection_does_not_alias_another_app_on_plain() {
        let cat=catalog(&NAMES,&["Paint"]);
        let mut m=StartMenu::new(560.0);
        m.set_style(true,true,&cat);
        m.pins=vec!["C:\\Synthetic\\not-in-catalog.exe".into()];
        m.pick_set(HandSet::Pinned,&cat);
        m.sel=Some(0);
        m.failed=true;
        assert!(m.item(0,&cat).is_some());
        assert!(m.set_style(false,false,&cat));
        assert_eq!(m.sel,None);
        assert!(!m.failed);
    }

    /// Independent paint sequence: back, edge, face, selection and static
    /// press/cancel/typed search. Existing geometry and actual action hits
    /// are tested separately; these files are production renderer frames.
    #[test]
    #[ignore = "production Arcade Ace Start render sequence"]
    fn picture_start_arcade_impact() {
        let mut cat = catalog(&NAMES, &["Paint", "Notepad", "Terminal", "Photos", "Weather", "Mail"]);
        let mut m = StartMenu::new(560.0);
        m.casino = true;
        m.set_arcade_impact(true);
        m.set_motion(true,1.0);
        m.now=1000;
        m.flip_in();
        let draw = |name:&str, menu:&mut StartMenu, cat:&mut Catalog| {
            shot::take(name, WIDTH as u32, 560, |p| menu.draw(p, cat));
        };
        for (name,ms) in [("ace-start-00-back",0),("ace-start-01-edge",55),
            ("ace-start-02-reveal",85),("ace-start-03-front",230)] {
            m.now=1000+ms;
            draw(name,&mut m,&mut cat);
            if ms==0 { assert!(m.card_hits.is_empty()); }
            if ms==230 { assert!(!m.card_hits.is_empty()); }
        }
        assert!(!m.animating());
        m.on_key(VK_RIGHT,&cat);
        draw("ace-start-04-key-selection",&mut m,&mut cat);
        let hit=m.card_hits[0].0;
        let (x,y)=(hit.x+hit.w/2.0,hit.y+hit.h/2.0);
        assert!(m.press(x,y));
        draw("ace-start-05-press",&mut m,&mut cat);
        m.cancel_press();
        draw("ace-start-06-cancel",&mut m,&mut cat);
        m.set_motion(false,1.0);
        m.pick_set(HandSet::All,&cat);
        draw("ace-start-07-reduced",&mut m,&mut cat);
        assert!(!m.animating());
        m.field=Field::typed("pa");
        m.refresh(&cat);
        m.sel=Some(0);
        draw("ace-start-08-search",&mut m,&mut cat);
    }

    /// Run with NP_SHOTS set to look at it.
    #[test]
    #[ignore = "a picture to look at"]
    fn picture_start() {
        const COLOURS: [Rgba; 6] = [
            Rgba(0x3B, 0x82, 0xF6, 0xFF),
            Rgba(0xEA, 0xB3, 0x08, 0xFF),
            Rgba(0x0E, 0xA5, 0xA5, 0xFF),
            Rgba(0xF9, 0x73, 0x55, 0xFF),
            Rgba(0xA8, 0x55, 0xF7, 0xFF),
            Rgba(0x22, 0xC5, 0x5E, 0xFF),
        ];
        const GLYPHS: [char; 6] = ['\u{E8EF}', '\u{E722}', '\u{E823}', '\u{E715}', '\u{E707}', '\u{E8D6}'];
        let with_icons = |p: &mut Painter, cat: &mut Catalog| {
            for (k, n) in NAMES.iter().enumerate() {
                let icon = shot::app_icon(p, 64, GLYPHS[k % 6], COLOURS[k % 6]);
                cat.icons.insert(format!("shell:AppsFolder\\id-{n}"), icon);
            }
        };
        let h = 560.0;
        let mut cat = catalog(&NAMES, &["Paint", "Notepad", "Terminal", "Photos", "Weather", "Mail"]);
        let mut m = StartMenu::new(h);
        shot::take("start", WIDTH as u32, h as u32, |p| {
            with_icons(p, &mut cat);
            m.draw(p, &mut cat);
        });
        let mut m = StartMenu::new(h);
        m.field = Field::typed("pa");
        m.files = vec!["D:\\Work\\Packing list.docx".into(), "D:\\Pictures\\Panorama.jpg".into()];
        m.refresh(&cat);
        shot::take("start-search", WIDTH as u32, h as u32, |p| {
            with_icons(p, &mut cat);
            m.draw(p, &mut cat);
        });
        let mut m = StartMenu::new(h);
        m.power = Some((power::choices(true), Some(1)));
        shot::take("start-power", WIDTH as u32, h as u32, |p| {
            with_icons(p, &mut cat);
            m.draw(p, &mut cat);
        });
        let casino = || {
            let mut m = StartMenu::new(h);
            m.casino = true;
            m.pins = vec!["shell:AppsFolder\\id-Mail".into(), "shell:AppsFolder\\id-Maps".into(), "shell:AppsFolder\\id-Clock".into()];
            m
        };
        let mut m = casino();
        m.sel = Some(2);
        shot::take("start-casino", WIDTH as u32, h as u32, |p| {
            with_icons(p, &mut cat);
            m.draw(p, &mut cat);
        });
        m.sel = Some(9);
        m.power = Some((power::choices(true), Some(1)));
        shot::take("start-casino-power", WIDTH as u32, h as u32, |p| {
            with_icons(p, &mut cat);
            m.draw(p, &mut cat);
        });
        // Nothing opened from Start yet: the pins stand in.
        let mut empty = catalog(&NAMES, &[]);
        let mut m = casino();
        shot::take("start-casino-empty", WIDTH as u32, h as u32, |p| {
            with_icons(p, &mut empty);
            m.draw(p, &mut empty);
        });
        // Every app as a card, the row slid to the tenth.
        let mut m = casino();
        m.pick_set(HandSet::All, &cat);
        m.sel = Some(9);
        shot::take("start-casino-all", WIDTH as u32, h as u32, |p| {
            with_icons(p, &mut cat);
            m.draw(p, &mut cat);
        });
        // Halfway through turning face up.
        let mut m = casino();
        (m.moving, m.now) = (true, 1000);
        m.flip_in();
        m.now = 1090;
        shot::take("start-casino-turning", WIDTH as u32, h as u32, |p| {
            with_icons(p, &mut cat);
            m.draw(p, &mut cat);
        });
    }
}
