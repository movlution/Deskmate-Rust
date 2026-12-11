//! The dock's own Start menu, in place of Windows' (`[taskbar] start_menu`).
//! It holds what Start is mostly opened for, in one small panel: a box that
//! finds apps, settings pages and files as you type; the apps last opened
//! from here; every app from A to Z; and Settings, File Explorer and the
//! power choices at the bottom. Apps and their icons come from Windows'
//! Applications folder (`search::shell`), files from Windows' own index.
//! Only the recent apps are kept (`data\start.json`).

use std::collections::{HashMap, HashSet};

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_UP};

use crate::platform::shell::icons::native_icon_px;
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
        Target::Web(_) => GLYPH_SEARCH,
    }
}

fn fade(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

/// A nearly solid fill for what lies over the list.
fn solid(theme: &Theme) -> Rgba {
    let t = theme.text;
    let light_text = 0.299 * f32::from(t.0) + 0.587 * f32::from(t.1) + 0.114 * f32::from(t.2) > 128.0;
    if light_text { Rgba(0x2C, 0x2C, 0x30, 0xF4) } else { Rgba(0xF6, 0xF6, 0xF8, 0xF4) }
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
            Line::Letter(_) => LETTER_H,
            Line::App(_) | Line::Found(_) | Line::Note(_) => ROW_H,
        }
    }
}

/// The list's lines, each with where it starts (DIP from the list's top):
/// `tiles` recent apps and the apps under their `letters`, or, once
/// something is typed, what was `found`.
fn lines(tiles: usize, letters: &[char], loaded: bool, found: Option<usize>) -> Vec<(f32, Line)> {
    let mut list = Vec::new();
    match found {
        Some(0) => list.push(Line::Note("No results")),
        Some(n) => list.extend((0..n).map(Line::Found)),
        None => {
            if tiles > 0 {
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
/// in rows of `COLUMNS`, followed by `rows` lines of a list (`page` of them
/// make a page). `None`: not a key for that, or nothing to select.
fn step(sel: Option<usize>, key: VIRTUAL_KEY, tiles: usize, rows: usize, page: usize) -> Option<usize> {
    if ![VK_DOWN, VK_UP, VK_LEFT, VK_RIGHT, VK_NEXT, VK_PRIOR].contains(&key) {
        return None;
    }
    let last = (tiles + rows).checked_sub(1)?;
    let Some(s) = sel else { return Some(0) };
    let in_tiles = s < tiles;
    let col = s % COLUMNS;
    let last_row = tiles.saturating_sub(1) / COLUMNS;
    // Below the tiles: the list's first line, when it has one.
    let below = |or: usize| if rows > 0 { tiles } else { or };
    Some(match key {
        VK_LEFT if in_tiles && col > 0 => s - 1,
        VK_RIGHT if in_tiles && col + 1 < COLUMNS && s + 1 < tiles => s + 1,
        VK_LEFT | VK_RIGHT => s,
        VK_DOWN if in_tiles && s / COLUMNS < last_row => (s + COLUMNS).min(tiles - 1),
        VK_DOWN if in_tiles => below(s),
        VK_DOWN => (s + 1).min(last),
        VK_UP if in_tiles => s.checked_sub(COLUMNS).unwrap_or(s),
        VK_UP if s == tiles && tiles > 0 => last_row * COLUMNS,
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

/// What the Start menu keeps between openings: the apps with their icons,
/// and what was opened from it.
#[derive(Default)]
pub struct Catalog {
    /// Every app, A to Z, each once, and the letter each is listed under.
    apps: Vec<AppItem>,
    letters: Vec<char>,
    /// The list came at least once.
    loaded: bool,
    /// Asked for it, not answered yet.
    asking: bool,
    recent: Recent,
    icons: HashMap<String, ID2D1Bitmap1>,
    icons_asked: HashSet<String>,
    /// The size icons are fetched at (px).
    icon_px: i32,
    shell: Option<Shell>,
    files: Option<Files>,
}

impl Catalog {
    /// Starts reading the apps before the menu first opens.
    pub fn prefetch(&mut self, tx: &EventSender) {
        if !self.loaded && !self.asking {
            self.ask_apps(tx);
        }
    }

    fn ask_apps(&mut self, tx: &EventSender) {
        self.shell.get_or_insert_with(|| Shell::start(tx.clone(), AppEvent::Start)).apps();
        self.asking = true;
    }

    /// The menu opens on a screen at `scale`. The apps are read again
    /// (some may have come or gone); the old list serves meanwhile.
    pub fn on_open(&mut self, tx: &EventSender, scale: f32) {
        self.ask_apps(tx);
        self.files.get_or_insert_with(|| Files::start(tx.clone(), AppEvent::Start));
        if !self.recent.is_loaded() {
            self.recent = Recent::load(data_dir().join("start.json"));
        }
        let px = native_icon_px(ICON, scale);
        if px != self.icon_px {
            self.icon_px = px;
            self.icons.clear();
            self.icons_asked.clear();
        }
    }

    /// The menu closed: its threads end once done, and of the icons, those
    /// it shows first stay.
    pub fn on_close(&mut self) {
        (self.shell, self.files, self.asking) = (None, None, false);
        let first = self.shown_first();
        self.icons.retain(|of, _| first.contains(of));
        // Asked for and not come: asked again next time.
        self.icons_asked.retain(|of| self.icons.contains_key(of));
    }

    /// The icons of what shows first when the menu opens.
    fn shown_first(&self) -> HashSet<String> {
        self.recent_apps().into_iter().chain(self.apps.iter().take(KEEP_ICONS).map(app_found)).filter_map(|f| icon_source(&f.target)).collect()
    }

    /// Apps and icons; whether the menu shows anything new.
    pub fn on_news(&mut self, dev: &RenderDevice, news: News) -> bool {
        match news {
            News::Apps(list) => self.set_apps(list),
            News::Icon { of, size, pixels } => match upload_pbgra(dev, size.0, size.1, &pixels) {
                Ok(bmp) => {
                    self.icons.insert(of, bmp);
                    true
                }
                Err(e) => {
                    log::debug(&format!("start menu icon failed: {e}"));
                    false
                }
            },
            // For the open menu.
            News::Files { .. } => false,
        }
    }

    /// Whether the list is another now (it is read again at each opening).
    fn set_apps(&mut self, list: Vec<AppItem>) -> bool {
        let list = sorted(list);
        let changed = !self.loaded || list != self.apps;
        if changed {
            self.letters = list.iter().map(|a| letter_of(&a.name)).collect();
            self.apps = list;
        }
        (self.loaded, self.asking) = (true, false);
        changed
    }

    /// The recent apps still there, the last opened first.
    fn recent_apps(&self) -> Vec<Found> {
        let there = |id: &str| !self.loaded || self.apps.iter().any(|a| a.id == id);
        self.recent.list().iter().filter(|f| matches!(&f.target, Target::App(id) if there(id))).take(RECENT).cloned().collect()
    }

    /// Recent starts empty again.
    pub fn clear_recent(&mut self) {
        self.recent.clear();
    }

    /// Something was opened from the menu: an app comes first in Recent.
    pub fn opened(&mut self, f: &Found) {
        if matches!(f.target, Target::App(_)) {
            self.recent.add(&Found { detail: "App".into(), ..f.clone() });
        }
    }

    /// The icon for `t`, asked for when it isn't there yet.
    fn icon(&mut self, t: &Target) -> Option<ID2D1Bitmap1> {
        let of = icon_source(t)?;
        if let Some(b) = self.icons.get(&of) {
            return Some(b.clone());
        }
        if self.icons.len() > MOST_ICONS {
            self.icons.clear();
            self.icons_asked.clear();
        }
        if let Some(shell) = &self.shell
            && self.icons_asked.insert(of.clone())
        {
            shell.icon(&of, self.icon_px);
        }
        None
    }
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

/// The open menu.
pub struct StartMenu {
    pub field: Field,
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
    picked_result: bool,
}

impl StartMenu {
    pub fn new(height: f32) -> StartMenu {
        StartMenu {
            field: Field::default(),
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

    fn lay(&self, recent: usize, cat: &Catalog) -> Laid {
        let typed = self.typed();
        let tiles = if typed { 0 } else { recent };
        let lines = lines(tiles, &cat.letters, cat.loaded, typed.then_some(self.found.len()));
        let items = items(&lines, tiles, self.list_rect().w);
        Laid { lines, items, tiles }
    }

    /// What item `k` opens.
    fn item(&self, k: usize, cat: &Catalog) -> Option<Found> {
        if self.typed() {
            return self.found.get(k).cloned();
        }
        let recent = cat.recent_apps();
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
            _ => {
                let laid = self.lay(cat.recent_apps().len(), cat);
                let view = self.list_rect().h;
                let page = ((view / ROW_H).floor() as usize).max(1);
                let Some(to) = step(self.sel, key, laid.tiles, laid.items.len() - laid.tiles, page) else { return Keyed::Ignored };
                (self.sel, self.failed, self.picked_result) = (Some(to), false, self.typed());
                if let Some((r, top)) = laid.items.get(to) {
                    self.scroll = into_view(self.scroll, *top, r.y + r.h, view).max(0.0);
                }
                Keyed::Redraw
            }
        }
    }

    /// Scrolls the list; whether it moved.
    pub fn on_wheel(&mut self, delta: i32, cat: &Catalog) -> bool {
        if self.power.is_some() {
            return false;
        }
        let most = (self.lay(cat.recent_apps().len(), cat).height() - self.list_rect().h).max(0.0);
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

    pub fn press(&mut self, x: f32, y: f32) {
        self.pressed = self.hit_at(x, y).map(|h| h.action.clone());
    }

    pub fn release(&mut self, x: f32, y: f32) -> Option<StartAction> {
        let pressed = self.pressed.take()?;
        self.hit_at(x, y).filter(|h| h.action == pressed).map(|_| pressed)
    }

    pub fn cancel_press(&mut self) {
        self.pressed = None;
    }

    pub fn show_all_apps(&mut self, cat: &Catalog) {
        if self.typed() {
            self.field.text.clear();
            self.look(cat);
        }
        let recent = cat.recent_apps().len();
        let laid = self.lay(recent, cat);
        let Some((_, top)) = laid.items.get(recent) else { return };
        self.scroll = (*top - HEAD_H).clamp(0.0, (laid.height() - self.list_rect().h).max(0.0));
        self.sel = Some(recent);
    }

    pub fn hit_at(&self, x: f32, y: f32) -> Option<&StartHit> {
        self.hits.iter().rev().find(|h| h.rect.contains(x, y))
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
            let recent = cat.recent_apps();
            recent.iter().position(|x| x == f).or_else(|| cat.apps.iter().position(|a| app_found(a) == *f).map(|i| i + recent.len()))
        };
        if k.is_some() {
            (self.sel, self.failed) = (k, true);
        }
    }

    pub fn draw(&mut self, p: &mut Painter, cat: &mut Catalog) {
        self.hits.clear();
        let theme = p.theme.clone();
        self.draw_header(p, cat, &theme);
        self.draw_box(p, &theme);
        self.draw_list(p, cat, &theme);
        self.draw_foot(p, &theme);
        self.draw_power(p, &theme);
    }

    fn draw_header(&mut self, p: &mut Painter, cat: &Catalog, theme: &Theme) {
        let head = RectF { x: PAD + 2.0, y: PAD - 3.0, w: WIDTH - 2.0 * PAD, h: 26.0 };
        let title = TextStyle { size: 18.0, weight: 600, color: theme.text, ..TextStyle::default() };
        p.text(tr("Start"), RectF { w: head.w - 125.0, ..head }, &title);
        if !cat.apps.is_empty() && (self.typed() || !cat.recent_apps().is_empty()) {
            let st = TextStyle { size: 12.0, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
            let label = tr("All apps");
            let w = (p.text_width(label, &st).ceil() + 18.0).clamp(64.0, 120.0);
            let r = RectF { x: WIDTH - PAD - w, w, ..head };
            p.round_rect(r, 8.0, fade(theme.text, 0x16));
            p.text(label, r, &st);
            self.hits.push(StartHit { rect: r, hover: Some(r), action: StartAction::AllApps });
        }
    }

    fn draw_box(&mut self, p: &mut Painter, theme: &Theme) {
        let r = RectF { x: PAD, y: PAD + HEAD_TOP, w: WIDTH - 2.0 * PAD, h: BOX_H };
        p.round_rect(r, 10.0, fade(theme.text, if self.field.active() { 0x20 } else { 0x15 }));
        if self.field.active() {
            p.round_rect(RectF { x: r.x + 10.0, y: r.y + r.h - 2.0, w: r.w - 20.0, h: 1.5 }, 0.75, theme.accent);
        }
        p.icon(GLYPH_SEARCH, RectF { x: r.x + 8.0, w: 30.0, ..r }, 14.0, theme.subtext);
        let text = RectF { x: r.x + 42.0, w: r.w - 56.0, ..r };
        if self.field.text.is_empty() {
            p.text(HINT, text, &TextStyle { size: 14.0, color: theme.subtext, ..TextStyle::default() });
        }
        self.field.draw(p, text, "", 14.0);
        self.hits.push(StartHit { rect: r, hover: None, action: StartAction::Focus });
    }

    fn draw_list(&mut self, p: &mut Painter, cat: &mut Catalog, theme: &Theme) {
        let list = self.list_rect();
        let recent = cat.recent_apps();
        let laid = self.lay(recent.len(), cat);
        self.scroll = self.scroll.clamp(0.0, (laid.height() - list.h).max(0.0));
        let scroll = self.scroll;
        p.round_rect(RectF { x: PAD, y: list.y - 2.0, w: WIDTH - 2.0 * PAD, h: 1.0 }, 0.5, fade(theme.text, 0x25));
        let shows = |r: &RectF| r.y + r.h > list.y && r.y < list.y + list.h;
        p.push_clip(list);
        for (y, line) in &laid.lines {
            let r = RectF { x: list.x + INDENT, y: list.y + y - scroll, w: list.w - 2.0 * INDENT, h: line.height() };
            if !shows(&r) {
                continue;
            }
            match line {
                Line::Head(t) => {
                    let head = RectF { y: r.y + 4.0, h: r.h - 4.0, ..r };
                    p.text(t, head, &TextStyle { size: 13.0, weight: 600, color: theme.text, ..TextStyle::default() });
                    if *t == RECENT_HEAD {
                        // As in the Search tab: what was opened can be forgotten.
                        let st = TextStyle { size: 12.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
                        let w = p.text_width(CLEAR, &st).ceil() + 16.0;
                        let b = RectF { x: head.x + head.w + 8.0 - w, y: head.y + (head.h - 24.0) / 2.0, w, h: 24.0 };
                        p.text(CLEAR, b, &st);
                        let hit = clip(b, list);
                        self.hits.push(StartHit { rect: hit, hover: Some(hit), action: StartAction::ClearRecent });
                    }
                }
                Line::Letter(c) => p.text(&c.to_string(), r, &TextStyle { size: 13.0, weight: 600, color: theme.text, ..TextStyle::default() }),
                Line::Note(t) => p.text(t, r, &TextStyle { size: 12.5, color: theme.subtext, ..TextStyle::default() }),
                Line::Tiles(_) | Line::App(_) | Line::Found(_) => {}
            }
        }
        let typed = self.typed();
        for (k, (place, _)) in laid.items.iter().enumerate() {
            let r = RectF { x: list.x + place.x, y: list.y + place.y - scroll, ..*place };
            if !shows(&r) {
                continue;
            }
            let found = match k {
                _ if typed => self.found.get(k).cloned(),
                _ if k < laid.tiles => recent.get(k).cloned(),
                _ => cat.apps.get(k - laid.tiles).map(app_found),
            };
            let Some(f) = found else { continue };
            let here = self.sel == Some(k);
            let tile = k < laid.tiles;
            if tile || here {
                let back = if tile { RectF { x: r.x + 2.0, y: r.y + 3.0, w: r.w - 4.0, h: r.h - 6.0 } } else { r };
                p.round_rect(back, 8.0, fade(theme.text, if here { 0x25 } else { 0x0D }));
            }
            if here {
                p.round_rect(RectF { x: r.x + 3.0, y: r.y + (r.h - 14.0) / 2.0, w: 2.0, h: 14.0 }, 1.0, theme.accent);
            }
            let icon = cat.icon(&f.target);
            if k < laid.tiles {
                draw_tile(p, r, &f, icon.as_ref(), here && self.failed, theme);
            } else {
                draw_row(p, r, &f, icon.as_ref(), typed, here && self.failed, theme);
            }
            let hit = clip(r, list);
            self.hits.push(StartHit { rect: hit, hover: Some(hit), action: StartAction::Open(f) });
        }
        p.pop_clip();
        if let Some((y, h)) = scroll_thumb(list.h, laid.height(), scroll) {
            p.round_rect(RectF { x: WIDTH - 7.0, y: list.y + y, w: 2.5, h }, 1.25, fade(theme.text, 0x66));
        }
    }

    fn power_button(&self) -> RectF {
        let y = self.height - FOOT_H + (FOOT_H - BUTTON_H) / 2.0;
        RectF { x: WIDTH - PAD + 6.0 - BUTTON_H, y, w: BUTTON_H, h: BUTTON_H }
    }

    fn draw_foot(&mut self, p: &mut Painter, theme: &Theme) {
        let top = self.height - FOOT_H;
        p.round_rect(RectF { x: PAD, y: top, w: WIDTH - 2.0 * PAD, h: 1.0 }, 0.5, fade(theme.subtext, 0x30));
        let y = top + (FOOT_H - BUTTON_H) / 2.0;
        let st = TextStyle { size: 12.5, color: theme.text, ..TextStyle::default() };
        let mut x = PAD - 6.0;
        for (glyph, label, action) in [(GLYPH_SETTINGS, tr("Settings"), StartAction::Settings), (GLYPH_FOLDER, tr("File Explorer"), StartAction::Explorer)] {
            let b = RectF { x, y, w: (38.0 + p.text_width(label, &st).ceil() + 14.0).min(155.0), h: BUTTON_H };
            p.icon(glyph, RectF { x: b.x + 10.0, w: 20.0, ..b }, 14.0, theme.text);
            p.text(label, RectF { x: b.x + 38.0, w: b.w - 42.0, ..b }, &st);
            self.hits.push(StartHit { rect: b, hover: Some(b), action });
            x += b.w + 4.0;
        }
        let b = self.power_button();
        p.round_rect(b, 8.0, fade(theme.text, if self.power.is_some() { 0x28 } else { 0x15 }));
        p.icon(GLYPH_POWER, b, 15.0, theme.text);
        self.hits.push(StartHit { rect: b, hover: Some(b), action: StartAction::Power });
    }

    /// The power choices over the rest, when they show. Their highlight is
    /// drawn here: the pointer's would be under them.
    fn draw_power(&mut self, p: &mut Painter, theme: &Theme) {
        let Some((choices, picked)) = self.power.clone() else { return };
        self.hits.push(StartHit { rect: RectF { x: 0.0, y: 0.0, w: WIDTH, h: self.height }, hover: None, action: StartAction::Dismiss });
        let (rows, seps, h) = power_layout(&choices);
        let b = self.power_button();
        let panel = RectF { x: b.x + b.w - POWER_W, y: b.y - 6.0 - h, w: POWER_W, h };
        p.round_rect(RectF { x: panel.x - 1.0, y: panel.y - 1.0, w: panel.w + 2.0, h: panel.h + 2.0 }, 11.0, fade(theme.text, 0x26));
        p.round_rect(panel, 10.0, solid(theme));
        for s in seps {
            p.round_rect(RectF { x: panel.x + 12.0, y: panel.y + s - 0.5, w: panel.w - 24.0, h: 1.0 }, 0.5, fade(theme.subtext, 0x38));
        }
        let st = TextStyle { size: 13.0, color: theme.text, ..TextStyle::default() };
        for (k, (row, c)) in rows.iter().zip(&choices).enumerate() {
            let r = RectF { x: panel.x + row.x, y: panel.y + row.y, ..*row };
            if picked == Some(k) {
                p.round_rect(r, 8.0, fade(theme.text, 0x1C));
            }
            p.icon(c.glyph(), RectF { x: r.x + 8.0, w: 22.0, ..r }, 14.0, theme.text);
            p.text(c.label(), RectF { x: r.x + 38.0, w: r.w - 44.0, ..r }, &st);
            self.hits.push(StartHit { rect: r, hover: None, action: StartAction::Do(*c) });
        }
    }
}

fn scroll_thumb(view: f32, content: f32, scroll: f32) -> Option<(f32, f32)> {
    let track = (view - 6.0).max(0.0);
    if track < 24.0 || content <= view {
        return None;
    }
    let h = (track * view / content).clamp(24.0, track);
    Some((3.0 + (track - h) * (scroll / (content - view)).clamp(0.0, 1.0), h))
}

fn draw_tile(p: &mut Painter, r: RectF, f: &Found, icon: Option<&ID2D1Bitmap1>, failed: bool, theme: &Theme) {
    let i = RectF { x: r.x + (r.w - ICON) / 2.0, y: r.y + 8.0, w: ICON, h: ICON };
    match icon {
        Some(b) => p.scaled_image(b, i),
        None => p.icon(GLYPH_APP, i, 20.0, theme.subtext),
    }
    let name = if failed { "Couldn't open" } else { f.name.as_str() };
    let st = TextStyle { size: 11.5, color: theme.text, align: Align::Center, ..TextStyle::default() };
    p.text(name, RectF { x: r.x + 6.0, y: r.y + 44.0, w: r.w - 12.0, h: 20.0 }, &st);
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
    use super::*;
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
        let laid = lines(5, &['#', 'A', 'A', 'B'], true, None);
        let kinds: Vec<Line> = laid.iter().map(|(_, l)| *l).collect();
        assert_eq!(kinds, [Head("Recent"), Tiles(0), Tiles(4), Head("All apps"), Letter('#'), App(0), Letter('A'), App(1), App(2), Letter('B'), App(3)]);
        assert_eq!(laid[3].0, HEAD_H + 2.0 * TILE_H);
        // Nothing opened yet, or the list not read yet.
        assert_eq!(lines(0, &['A'], true, None)[0].1, Head("All apps"));
        assert_eq!(lines(0, &[], false, None)[1].1, Note("Loading apps…"));
    }

    #[test]
    fn typing_shows_only_what_is_found() {
        let kinds = |found| lines(5, &['A'], true, Some(found)).into_iter().map(|(_, l)| l).collect::<Vec<_>>();
        assert_eq!(kinds(2), [Line::Found(0), Line::Found(1)]);
        assert_eq!(kinds(0), [Line::Note("No results")]);
    }

    #[test]
    fn tiles_stand_four_in_a_row_and_a_heading_shows_with_its_first_item() {
        let laid = lines(5, &['A', 'A'], true, None);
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
        let s = |sel, key| step(sel, key, 6, 3, 2);
        assert_eq!(s(None, VK_DOWN), Some(0));
        assert_eq!((s(Some(0), VK_RIGHT), s(Some(3), VK_RIGHT), s(Some(4), VK_LEFT)), (Some(1), Some(3), Some(4)));
        assert_eq!((s(Some(1), VK_DOWN), s(Some(3), VK_DOWN), s(Some(5), VK_DOWN)), (Some(5), Some(5), Some(6)));
        assert_eq!((s(Some(6), VK_UP), s(Some(5), VK_UP), s(Some(1), VK_UP)), (Some(4), Some(1), Some(1)));
        assert_eq!((s(Some(8), VK_DOWN), s(Some(6), VK_RIGHT)), (Some(8), Some(6)));
        assert_eq!((s(Some(2), VK_NEXT), s(Some(6), VK_NEXT), s(Some(7), VK_PRIOR), s(Some(6), VK_PRIOR)), (Some(6), Some(8), Some(6), Some(0)));
        // Results only.
        assert_eq!((step(Some(0), VK_DOWN, 0, 3, 5), step(Some(0), VK_UP, 0, 3, 5)), (Some(1), Some(0)));
        assert_eq!((step(None, VK_DOWN, 0, 0, 2), s(Some(1), VIRTUAL_KEY(0x41))), (None, None));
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
            m.on_wheel(-120, &cat);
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
    }
}
