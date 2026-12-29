//! The Search tab: a field, and what it finds below.

use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_DOWN, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_UP};

use super::index::Files;
use super::recent::Recent;
use super::shell::Shell;
use crate::platform::shell::show_in_folder;
use super::{AppItem, Found, News, Target, icon_source, open, rank_with_answer};
use crate::clipboard::watch::{self, Payload};
use crate::config::{Rgba, data_dir};
use crate::events::AppEvent;
use crate::time::tick_ms;
use crate::i18n::{tr, trf};
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId};
use crate::render::image::upload_pbgra;
use crate::ui::field::Field;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};
use crate::ui::undo::{self, UNDO_TICK_MS, Undo};

// Bounded across close/reopen. A delayed clipboard owner or unresponsive
// path never holds the panel, and cannot create an unbounded set of workers.
use std::sync::atomic::AtomicUsize;
static PASTE_JOBS: AtomicUsize = AtomicUsize::new(0);
static PATH_JOBS: AtomicUsize = AtomicUsize::new(0);
fn search_worker(name: &'static str, count: &'static AtomicUsize, job: impl FnOnce() + Send + 'static) -> bool {
    if count.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < 2).then_some(n + 1)).is_err() { return false; }
    struct Slot(&'static AtomicUsize);
    impl Drop for Slot { fn drop(&mut self) { self.0.fetch_sub(1, Ordering::AcqRel); } }
    let slot = Slot(count);
    std::thread::Builder::new().name(name.into()).spawn(move || { let _slot = slot; job(); }).is_ok()
}

const FIELD_H: f32 = 34.0;
const FIELD_GAP: f32 = 8.0;
const ROW_H: f32 = 30.0;
/// What was opened before, in two columns.
const RECENT_HEAD: f32 = 22.0;
const RECENT_ROW: f32 = 27.0;
const COLUMNS: usize = 2;
const COLUMN_GAP: f32 = 12.0;
const FORGET_W: f32 = 24.0;
const ICON: f32 = 18.0;
/// Icons are kept at this size (px) and drawn smaller.
const ICON_PX: i32 = 32;
const MOST_ICONS: usize = 300;
const ICON_INFLIGHT: usize = 3;
const NEGATIVE_ICON_TTL_MS: u64 = 30_000;
const DETAIL_W: f32 = 190.0;
const SHOW_W: f32 = 26.0;

const GLYPH_SEARCH: char = '\u{E721}';
const GLYPH_APP: char = '\u{ECAA}';
const GLYPH_SETTINGS: char = '\u{E713}';
const GLYPH_FILE: char = '\u{E8A5}';
const GLYPH_WEB: char = '\u{E774}';
const GLYPH_FORGET: char = '\u{E711}';
const GLYPH_FOLDER: char = '\u{E838}';

#[derive(Clone, Debug, PartialEq)]
pub enum SearchAction {
    /// Type here.
    Focus,
    Open(usize),
    /// Open the folder a file is in.
    Show(usize),
    /// Take one, or all, off what was opened before.
    Forget(usize),
    ForgetAll,
    /// Puts back what was just taken off.
    Undo,
}

#[derive(Default)]
pub struct SearchPanel {
    field: Field,
    apps: Vec<AppItem>,
    /// The files for what is typed (or was, until new ones come).
    files: Vec<String>,
    /// Windows' search can't be asked.
    no_files: bool,
    asked: u64,
    /// At most one asynchronous clipboard acquisition; close or edit invalidates its ticket.
    paste_pending: Option<(u64, u64)>,
    path_pending: Option<(u64, u64)>,
    request_ticket: u64,
    found: Vec<Found>,
    /// What was opened before; it stands in `found` while nothing is typed.
    recent: Recent,
    selected: usize,
    /// The web row was gone to on purpose: Enter may send the words there.
    web_meant: bool,
    /// The selected result couldn't be opened.
    failed: bool,
    /// The first row on view.
    top: usize,
    rows: usize,
    icons: HashMap<String, ID2D1Bitmap1>,
    icons_asked: HashMap<String, u64>,
    icon_misses: HashMap<String, u64>,
    icon_generation: Arc<AtomicU64>,
    open: bool,
    shell: Option<Shell>,
    index: Option<Files>,
    /// What was just taken off the recent list, for a moment.
    undo: Undo<Found>,
}

fn faint(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

/// The first row on view so that `selected` shows among `rows`.
fn scrolled(top: usize, selected: usize, rows: usize, count: usize) -> usize {
    let top = top.min(selected).max((selected + 1).saturating_sub(rows));
    top.min(count.saturating_sub(rows))
}

/// Where an arrow or page key moves the selection.
fn moved(selected: usize, key: VIRTUAL_KEY, rows: usize, count: usize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    Some(match key {
        VK_DOWN => (selected + 1).min(last),
        VK_UP => selected.saturating_sub(1),
        VK_NEXT => (selected + rows.max(1)).min(last),
        VK_PRIOR => selected.saturating_sub(rows.max(1)),
        _ => return None,
    })
}

/// The same among columns of `rows`, with the keys for left and right.
fn moved_across(selected: usize, key: VIRTUAL_KEY, rows: usize, count: usize) -> Option<usize> {
    match key {
        VK_RIGHT => Some(if selected + rows < count { selected + rows } else { selected }),
        VK_LEFT => Some(if selected >= rows { selected - rows } else { selected }),
        _ => moved(selected, key, rows, count),
    }
}

fn glyph_of(t: &Target) -> char {
    match t {
        Target::App(_) => GLYPH_APP,
        Target::Page(_) => GLYPH_SETTINGS,
        Target::File(_) => GLYPH_FILE,
        Target::Web(_) => GLYPH_WEB,
        Target::Answer(_) => '\u{E8EF}', // calculator
    }
}

impl SearchPanel {
    pub fn new() -> Self {
        Self::default()
    }

    fn look(&mut self) {
        self.asked += 1;
        self.paste_pending = None;
        self.path_pending = None;
        if super::direct_path(&self.field.text).is_none() {
            if let Some(i) = &self.index { i.ask(self.asked, &self.field.text); }
        }
        // Until the new files are there, the old ones that still fit stay.
        let text = self.field.text.clone();
        self.files.retain(|p| super::score(super::split_path(p).0, &text).is_some());
        self.selected = 0;
        self.web_meant = false;
        self.refresh();
    }

    fn refresh(&mut self) {
        self.failed = false;
        // The same result stays selected when better ones come in above it.
        let was = self.found.get(self.selected).filter(|_| self.selected > 0).cloned();
        self.found = if self.shows_recent() { self.recent.list().to_vec() } else { rank_with_answer(&self.apps, &self.files, &self.field.text) };
        self.selected = was.and_then(|w| self.found.iter().position(|f| *f == w)).unwrap_or(0);
        self.top = scrolled(0, self.selected, self.rows.max(1), self.found.len());
        self.icon_generation.fetch_add(1, Ordering::AcqRel);
        self.want_icons();
    }

    /// Nothing is typed.
    fn shows_recent(&self) -> bool {
        self.field.text.trim().is_empty()
    }

    fn want_icons(&mut self) {
        if super::direct_path(&self.field.text).is_some() { return; }
        let Some(shell) = self.shell.as_ref().filter(|_| self.open) else { return };
        let now = tick_ms();
        self.icon_misses.retain(|_, until| *until > now);
        let generation = self.icon_generation.load(Ordering::Acquire);
        for of in self.found.iter().filter_map(|f| icon_source(&f.target)) {
            if self.icons_asked.len() >= ICON_INFLIGHT {
                break;
            }
            if !self.icons.contains_key(&of)
                && !self.icon_misses.contains_key(&of)
                && !self.icons_asked.contains_key(&of)
                && shell.search_icon(&of, ICON_PX, Arc::clone(&self.icon_generation), generation)
            {
                self.icons_asked.insert(of, generation);
            }
        }
    }

    fn run(&mut self, i: usize, show: bool, ctx: &Ctx) {
        if self.paste_pending.take().is_some() { return; } // one explicit cancel, never a stale launch
        let Some(f) = self.found.get(i).cloned() else { return };
        if let Target::File(path) = &f.target {
            if super::direct_path(&self.field.text).is_some() {
                if self.path_pending.is_none() { self.check_path(path.clone(), show, ctx); }
                return;
            }
        }
        self.run_found(i, f, show, ctx);
    }

    fn check_path(&mut self, path: String, show: bool, ctx: &Ctx) {
        let asked = self.asked;
        self.request_ticket = self.request_ticket.wrapping_add(1);
        let ticket = self.request_ticket;
        let tx = ctx.tx.clone();
        let started = search_worker("search-path", &PATH_JOBS, move || {
            let usable = super::valid_local_target(&path);
            tx.send(AppEvent::Search(News::PathChecked { asked, ticket, show, usable }));
        });
        self.path_pending = started.then_some((asked, ticket));
        self.failed = !started;
    }

    fn run_found(&mut self, i: usize, f: Found, show: bool, ctx: &Ctx) {
        if let Target::Answer(answer) = &f.target {
            if !show && self.copy_answer(i, answer, |value| watch::write(ctx.hwnd, Payload::Text(value)).is_ok()) {
                // A copy opens no window. Normal panel close hands focus back.
                ctx.tx.send(AppEvent::CloseIsland);
            }
            return;
        }
        let opened = match &f.target {
            Target::File(path) if show => show_in_folder(path),
            t => open(t),
        };
        self.note_launch(i, &f, opened);
        if opened {
            // The keyboard goes to what opens, not back to the window before.
            self.field.let_go();
            ctx.tx.send(AppEvent::CloseIsland);
        }
    }

    /// Called only on explicit row activation/Enter, never as the query changes.
    fn copy_answer(&mut self, i: usize, answer: &str, write: impl FnOnce(&str) -> bool) -> bool {
        self.selected = i;
        self.failed = !write(answer);
        !self.failed
    }

    fn note_launch(&mut self, i: usize, found: &Found, opened: bool) {
        self.selected = i;
        self.failed = !opened;
        if opened {
            self.recent.add(found);
        }
    }

    /// Enter: the selected result. The web row only when it was gone to: it
    /// may be there alone because the files haven't come yet, and a file's
    /// name is nobody else's business.
    fn paste(&mut self, ctx: &Ctx) {
        if !self.open || !self.field.has_keyboard() { return; }
        self.request_ticket = self.request_ticket.wrapping_add(1);
        let ticket = self.request_ticket;
        self.path_pending = None;
        let asked = self.asked;
        let seq = watch::sequence();
        let tx = ctx.tx.clone();
        let hwnd = ctx.hwnd.0 as isize;
        let started = search_worker("search-paste", &PASTE_JOBS, move || {
            let text = watch::bounded_text_at(windows::Win32::Foundation::HWND(hwnd as *mut _), seq, 8192);
            tx.send(AppEvent::Search(News::Paste { asked, ticket, value: super::Pasted(text) }));
        });
        if started { self.paste_pending = Some((asked, ticket)); }
    }

    fn accept_paste(&mut self, asked: u64, ticket: u64, value: Option<&str>, focused: bool) -> bool {
        if self.paste_pending != Some((asked,ticket)) { return false; }
        self.paste_pending = None;
        if !focused || !self.open || asked != self.asked { return false; }
        let Some(text) = value.filter(|s| !s.is_empty() && !s.chars().any(char::is_control)) else { return false; };
        let next = format!("{}{text}", self.field.text);
        let cap = if super::direct_path(&next).is_some() { super::PATH_ROOM } else { crate::ui::field::MAX_TEXT };
        if next.encode_utf16().count() > cap { return false; }
        self.field.text = next;
        self.look();
        true
    }

    fn enter(&mut self, show: bool, ctx: &Ctx) {
        if self.paste_pending.take().is_some() { return; }
        if self.waits_for_word() {
            self.web_meant = true;
        } else {
            self.run(self.selected, show, ctx);
        }
    }

    /// The web row is selected only for want of others.
    fn waits_for_word(&self) -> bool {
        !self.web_meant && self.found.get(self.selected).is_some_and(|f| matches!(f.target, Target::Web(_)))
    }

    fn draw_row(&self, p: &mut Painter, r: RectF, i: usize, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let f = &self.found[i];
        let here = i == self.selected && !self.waits_for_word();
        if here {
            p.round_rect(r, 9.0, faint(theme.text, 0x1C));
        }
        let x = self.draw_icon(p, r, f);
        hits.push(HitRegion { rect: r, action: Action::Search(SearchAction::Open(i)), drag: false });
        let mut right = r.x + r.w - 10.0;
        if here && matches!(f.target, Target::File(_)) {
            let b = RectF { x: right - SHOW_W + 4.0, y: r.y, w: SHOW_W, h: r.h };
            p.icon(GLYPH_FOLDER, b, 13.0, theme.text);
            hits.push(HitRegion { rect: b, action: Action::Search(SearchAction::Show(i)), drag: false });
            right = b.x - 4.0;
        }
        let name_st = TextStyle { size: 13.0, weight: if here { 600 } else { 400 }, color: theme.text, ..TextStyle::default() };
        let name_w = if f.detail.is_empty() { right - x } else { (right - x - DETAIL_W).max(120.0).max((p.text_width(f.shown_name(), &name_st) + 2.0).min(right - x - 60.0)) };
        p.text(f.shown_name(), RectF { x, y: r.y, w: name_w, h: r.h }, &name_st);
        let dx = x + name_w + 10.0;
        let detail = if here && self.failed {
            if matches!(f.target, Target::Answer(_)) { tr("Couldn't copy") } else { tr("Couldn't be opened") }
        } else {
            f.shown_detail()
        };
        if !detail.is_empty() && right > dx {
            let st = TextStyle { size: 11.5, color: theme.subtext, align: Align::Right, ..TextStyle::default() };
            p.text(detail, RectF { x: dx, y: r.y, w: right - dx, h: r.h }, &st);
        }
    }

    fn draw_recent(&self, p: &mut Painter, list: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let head = RectF { x: list.x + 9.0, w: list.w - 18.0, h: RECENT_HEAD, ..list };
        let st = TextStyle { size: 11.5, weight: 600, color: theme.subtext, ..TextStyle::default() };
        p.text(tr("Recent"), head, &st);
        p.text(tr("Clear"), head, &TextStyle { align: Align::Right, ..st });
        let clear_w = p.text_width(tr("Clear"), &st).ceil() + 18.0;
        let clear = RectF { x: head.x + head.w - clear_w + 9.0, w: clear_w, ..head };
        hits.push(HitRegion { rect: clear, action: Action::Search(SearchAction::ForgetAll), drag: false });
        let w = (list.w - COLUMN_GAP * (COLUMNS - 1) as f32) / COLUMNS as f32;
        for i in 0..self.found.len().min(self.rows * COLUMNS) {
            let (column, row) = (i / self.rows, i % self.rows);
            let r = RectF { x: list.x + column as f32 * (w + COLUMN_GAP), y: list.y + RECENT_HEAD + row as f32 * RECENT_ROW, w, h: RECENT_ROW };
            self.draw_recent_row(p, r, i, hits);
        }
    }

    fn draw_recent_row(&self, p: &mut Painter, r: RectF, i: usize, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let f = &self.found[i];
        let here = i == self.selected && !self.waits_for_word();
        if here {
            p.round_rect(r, 9.0, faint(theme.text, 0x1C));
        }
        let x = self.draw_icon(p, r, f);
        let forget = RectF { x: r.x + r.w - FORGET_W - 4.0, w: FORGET_W, ..r };
        p.icon(GLYPH_FORGET, forget, 9.0, theme.subtext);
        let st = TextStyle { size: 13.0, color: theme.text, ..TextStyle::default() };
        let name = if here && self.failed { tr("Couldn't be opened") } else { f.shown_name() };
        p.text(name, RectF { x, w: forget.x - x - 4.0, ..r }, &st);
        hits.push(HitRegion { rect: r, action: Action::Search(SearchAction::Open(i)), drag: false });
        hits.push(HitRegion { rect: forget, action: Action::Search(SearchAction::Forget(i)), drag: false });
    }

    /// Draws a row's icon; where its name starts.
    fn draw_icon(&self, p: &mut Painter, r: RectF, f: &Found) -> f32 {
        let icon = RectF { x: r.x + 9.0, y: r.y + (r.h - ICON) / 2.0, w: ICON, h: ICON };
        let color = p.theme.subtext;
        match icon_source(&f.target).and_then(|of| self.icons.get(&of)) {
            Some(bmp) => p.scaled_image(bmp, icon),
            None => p.icon(glyph_of(&f.target), icon, 14.0, color),
        }
        icon.x + ICON + 10.0
    }

    fn draw_hint(&self, p: &mut Painter, r: RectF) {
        let theme = p.theme.clone();
        let st = TextStyle { size: 12.5, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
        let y = r.y + r.h / 2.0 - 22.0;
        p.text(tr("Apps, Windows settings and your files, by name"), RectF { y, h: 20.0, ..r }, &st);
        let keys = if self.no_files { tr("Windows' search isn't running, so files are left out") } else { tr("Enter opens  ·  Ctrl+Enter shows the folder  ·  Esc closes") };
        p.text(keys, RectF { y: y + 22.0, h: 20.0, ..r }, &TextStyle { size: 11.5, ..st });
    }

    fn draw_list(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let bar = RectF { h: FIELD_H, ..area };
        p.round_rect(bar, FIELD_H / 2.0, faint(theme.text, if self.field.active() { 0x20 } else { 0x14 }));
        p.icon(GLYPH_SEARCH, RectF { x: bar.x + 8.0, w: 28.0, ..bar }, 14.0, theme.subtext);
        self.field.draw(p, RectF { x: bar.x + 40.0, w: bar.w - 56.0, ..bar }, tr("Search"), 14.0);
        hits.push(HitRegion { rect: bar, action: Action::Search(SearchAction::Focus), drag: false });
        let list = RectF { y: area.y + FIELD_H + FIELD_GAP, h: area.h - FIELD_H - FIELD_GAP, ..area };
        if self.shows_recent() && !self.found.is_empty() {
            self.rows = (((list.h - RECENT_HEAD) / RECENT_ROW).floor() as usize).max(1);
            self.draw_recent(p, list, hits);
            return;
        }
        self.rows = ((list.h / ROW_H).floor() as usize).max(1);
        self.top = scrolled(self.top, self.selected, self.rows, self.found.len());
        if self.found.is_empty() {
            self.draw_hint(p, list);
            return;
        }
        for (k, i) in (self.top..self.found.len()).take(self.rows).enumerate() {
            self.draw_row(p, RectF { y: list.y + k as f32 * ROW_H, h: ROW_H, ..list }, i, hits);
        }
    }
}

impl Panel for SearchPanel {
    fn working(&self) -> bool { self.paste_pending.is_some() || self.path_pending.is_some() }

    fn id(&self) -> PanelId {
        PanelId::Search
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        self.open = true;
        let shell = self.shell.get_or_insert_with(|| Shell::start(ctx.tx.clone(), AppEvent::Search));
        // Apps may have been installed since; the old list serves meanwhile.
        shell.apps();
        self.index.get_or_insert_with(|| Files::start(ctx.tx.clone(), AppEvent::Search));
        if !self.recent.is_loaded() {
            self.recent = Recent::load(data_dir().join("search.json"));
        }
        self.refresh();
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.open = false;
        self.paste_pending = None;
        self.path_pending = None;
        self.icon_generation.fetch_add(1, Ordering::AcqRel);
        self.field.release();
        self.field.text.clear();
        self.files.clear();
        self.found.clear();
        self.selected = 0;
        self.top = 0;
        // Answers still on their way are for a search that is over.
        self.asked += 1;
        self.undo.take();
    }

    fn tick_ms(&self) -> Option<u32> {
        self.undo.is_held().then_some(UNDO_TICK_MS)
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        self.undo.expire(tick_ms());
        self.draw_list(p, area, hits);
        if let (true, Some(n)) = (self.shows_recent(), self.undo.count()) {
            let words = if n == 1 { tr("Removed").to_string() } else { trf("{} removed", &[&n]) };
            undo::pill(p, area, &words, Action::Search(SearchAction::Undo), hits);
        }
    }
    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Search(a) = a else { return false };
        match a {
            SearchAction::Focus => self.field.focus(ctx.hwnd),
            SearchAction::Open(i) => self.run(*i, false, ctx),
            SearchAction::Show(i) => self.run(*i, true, ctx),
            SearchAction::Forget(i) => {
                if let Some(f) = self.found.get(*i).cloned() {
                    let (_, removed) = undo::take_out(self.recent.list(), |r| r.target == f.target);
                    self.undo.hold(removed, tick_ms());
                    self.recent.forget(&f.target);
                    self.refresh();
                }
            }
            SearchAction::ForgetAll => {
                let removed = self.recent.list().iter().cloned().enumerate().collect();
                self.undo.hold(removed, tick_ms());
                self.recent.clear();
                self.refresh();
            }
            SearchAction::Undo => {
                if let Some(removed) = self.undo.take() {
                    self.recent.put_back(removed);
                    self.refresh();
                }
            }
        }
        true
    }

    fn on_char(&mut self, c: char, ctx: &mut Ctx) -> bool {
        match c {
            '\u{16}' => self.paste(ctx), // Ctrl+V; the reply edits only, it never submits.
            '\r' => self.enter(false, ctx),
            // Ctrl+Enter.
            '\n' => self.enter(true, ctx),
            '\u{1b}' if self.field.text.is_empty() => ctx.tx.send(AppEvent::CloseIsland),
            _ => {
                let before = self.field.text.clone();
                if !c.is_control() {
                    let cap = if super::direct_path(&self.field.text).is_some() { super::PATH_ROOM } else { crate::ui::field::MAX_TEXT };
                    if self.field.text.encode_utf16().count() + c.len_utf16() > cap { return false; }
                    self.field.text.push(c);
                } else {
                    self.field.type_char(c);
                }
                if self.field.text == before {
                    return false;
                }
                self.look();
            }
        }
        true
    }

    fn on_key(&mut self, key: VIRTUAL_KEY, _ctx: &mut Ctx) -> bool {
        let to = if self.shows_recent() { moved_across(self.selected, key, self.rows, self.found.len()) } else { moved(self.selected, key, self.rows, self.found.len()) };
        let Some(to) = to else { return false };
        self.selected = to;
        (self.web_meant, self.failed) = (true, false);
        true
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        // The wheel moves the selection, a row a notch.
        let key = if delta > 0 { VK_UP } else { VK_DOWN };
        let to = moved(self.selected, key, self.rows, self.found.len());
        let changed = to.is_some_and(|t| t != self.selected);
        self.selected = to.unwrap_or(self.selected);
        if changed {
            (self.web_meant, self.failed) = (true, false);
        }
        changed
    }

    fn holds_open(&self) -> bool {
        self.field.has_keyboard()
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        let AppEvent::Search(news) = e else { return false };
        match news {
            News::Paste { asked, ticket, value } => { let focused = self.field.has_keyboard(); return self.accept_paste(*asked, *ticket, value.0.as_deref(), focused); }
            News::PathChecked { asked, ticket, show, usable } => {
                if self.path_pending != Some((*asked,*ticket)) { return false; }
                self.path_pending = None;
                if !self.open || *asked != self.asked || !self.field.has_keyboard() { return false; }
                let Some(f) = self.found.first().cloned() else { return false; };
                if !matches!(&f.target, Target::File(p) if super::direct_path(&self.field.text) == Some(Some(p.clone()))) { return false; }
                if *usable { self.run_found(0, f, *show, ctx); } else { self.note_launch(0, &f, false); }
                return true;
            }
            News::Apps(list) => {
                self.apps = list.clone();
                self.refresh();
            }
            News::Files { asked, paths } => {
                if *asked != self.asked {
                    return false;
                }
                self.no_files = paths.is_none();
                self.files = paths.clone().unwrap_or_default();
                self.refresh();
            }
            News::Icon { of, size, pixels } => {
                let requested = self.icons_asked.remove(of);
                if !self.open || requested != Some(self.icon_generation.load(Ordering::Acquire)) {
                    self.want_icons();
                    return false;
                }
                let bitmap = (size.0 > 0 && size.1 > 0).then(|| upload_pbgra(ctx.dev, size.0, size.1, pixels).ok()).flatten();
                let drew = bitmap.is_some();
                if let Some(bmp) = bitmap {
                    if self.icons.len() >= MOST_ICONS {
                        let visible: Vec<_> = self.found.iter().filter_map(|f| icon_source(&f.target)).collect();
                        self.icons.retain(|key, _| visible.contains(key));
                    }
                    self.icons.insert(of.clone(), bmp);
                } else {
                    if self.icon_misses.len() >= MOST_ICONS {
                        self.icon_misses.clear();
                    }
                    self.icon_misses.insert(of.clone(), tick_ms().saturating_add(NEGATIVE_ICON_TTL_MS));
                }
                self.want_icons();
                return drew;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_paste_is_atomic_and_never_submits_after_edit_close_or_lost_focus() {
        let mut s = SearchPanel::new();
        s.open = true;
        s.asked = 12;
        s.paste_pending = Some((12,7));
        assert!(!s.accept_paste(12,6,Some("superseded"),true));
        assert!(s.accept_paste(12,7, Some(r"C:\temp\demo.txt"), true));
        assert_eq!(s.field.text, r"C:\temp\demo.txt");
        assert_eq!(s.found.len(), 1);
        assert!(s.recent.list().is_empty());
        for (text, focused, current) in [("X\nY", true, 13), ("later", false, 13), ("stale", true, 14)] {
            s.paste_pending = Some((13,8));
            s.asked = current;
            assert!(!s.accept_paste(13,8, Some(text), focused));
            assert_eq!(s.field.text, r"C:\temp\demo.txt");
        }
        s.open = false; s.paste_pending = Some((s.asked,9));
        assert!(!s.accept_paste(s.asked,9, Some("after close"), true));
    }


    #[test]
    fn the_selected_row_is_always_on_view() {
        assert_eq!(scrolled(0, 0, 5, 12), 0);
        assert_eq!(scrolled(0, 5, 5, 12), 1);
        assert_eq!(scrolled(4, 2, 5, 12), 2);
        // A shorter list never leaves empty rows below it.
        assert_eq!(scrolled(7, 2, 5, 3), 0);
    }

    #[test]
    fn keys_move_the_selection_and_stop_at_the_ends() {
        assert_eq!(moved(0, VK_DOWN, 5, 3), Some(1));
        assert_eq!(moved(2, VK_DOWN, 5, 3), Some(2));
        assert_eq!(moved(0, VK_UP, 5, 3), Some(0));
        assert_eq!(moved(1, VK_NEXT, 5, 12), Some(6));
        assert_eq!(moved(0, VK_DOWN, 5, 0), None);
        assert_eq!(moved(0, VIRTUAL_KEY(0x41), 5, 3), None);
    }

    #[test]
    fn left_and_right_go_to_the_other_column_if_there_is_a_row() {
        assert_eq!(moved_across(1, VK_RIGHT, 5, 10), Some(6));
        assert_eq!(moved_across(6, VK_LEFT, 5, 10), Some(1));
        assert_eq!(moved_across(3, VK_RIGHT, 5, 7), Some(3));
        assert_eq!(moved_across(1, VK_LEFT, 5, 7), Some(1));
        assert_eq!(moved_across(4, VK_DOWN, 5, 7), Some(5));
    }

    fn opened(names: &[&str]) -> SearchPanel {
        let mut s = SearchPanel::new();
        for n in names.iter().rev() {
            s.recent.add(&Found { name: n.to_string(), detail: String::new(), target: Target::File(format!("D:\\{n}")) });
        }
        s.refresh();
        s
    }

    #[test]
    fn what_was_opened_shows_until_something_is_typed() {
        let mut s = opened(&["b.txt", "a.txt"]);
        assert_eq!(s.found.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["b.txt", "a.txt"]);
        s.field.text = "bluetooth".into();
        s.look();
        assert!(s.found.iter().all(|f| f.name != "b.txt"));
        s.field.text.clear();
        s.look();
        assert_eq!(s.found.len(), 2);
    }

    /// Run with NP_SHOTS set to look at it.
    #[test]
    fn ten_fit_and_each_can_be_opened_or_taken_off() {
        let names = [
            "Holiday plan.docx",
            "A file with quite a long name that has to be cut somewhere.pdf",
            "Budget.xlsx",
            "Photos",
            "Song.mp3",
            "Notes.txt",
            "Invoice.pdf",
            "Report.docx",
            "Slides.pptx",
            "Plan.png",
        ];
        let mut s = opened(&names);
        let mut hits = Vec::new();
        crate::ui::painter::shot::take("search-recent", 528, 202, |p| s.draw(p, RectF { x: 0.0, y: 0.0, w: 528.0, h: 202.0 }, &mut hits));
        let has = |a: SearchAction| hits.iter().any(|h| matches!(&h.action, Action::Search(b) if *b == a));
        assert!(has(SearchAction::Open(9)) && has(SearchAction::Forget(9)) && has(SearchAction::ForgetAll));
        assert!(hits.iter().all(|h| h.rect.y + h.rect.h <= 202.0));
    }

    #[test]
    fn copying_an_answer_is_deliberate_retryable_and_not_a_recent_launch() {
        let mut s = opened(&["old.txt"]);
        s.field.text = "2^3^2".into();
        s.look();
        let answer = match &s.found[0].target { Target::Answer(a) => a.clone(), other => panic!("{other:?}") };
        assert_eq!(s.recent.list().len(), 1);
        assert!(!s.copy_answer(0, &answer, |_| false));
        assert!(s.failed);
        assert!(s.copy_answer(0, &answer, |v| v == "512"));
        assert!(!s.failed);
        assert_eq!(s.recent.list()[0].name, "old.txt");
    }

    #[test]
    fn the_web_row_is_only_meant_when_gone_to() {
        let mut s = SearchPanel::new();
        s.field.text = "my salary".into();
        s.look();
        assert!(s.found.len() == 1 && s.waits_for_word());
        s.web_meant = true;
        assert!(!s.waits_for_word());
        // Typing on takes it back; a file needs no second word.
        s.look();
        assert!(s.waits_for_word());
        s.files = vec!["D:\\my salary.xlsx".into()];
        s.refresh();
        assert!(!s.waits_for_word());
    }

    #[test]
    fn rejected_reveal_keeps_search_open_and_does_not_add_recent() {
        let mut panel = SearchPanel::new();
        let found = Found { name: "Sample".into(), detail: "Fixture".into(), target: Target::File("sample.txt".into()) };
        panel.note_launch(0, &found, false);
        assert!(panel.failed);
        assert!(panel.recent.list().is_empty());
        panel.note_launch(0, &found, true);
        assert!(!panel.failed);
        assert_eq!(panel.recent.list().len(), 1);
    }

    #[test]
    fn typing_finds_at_once_and_late_answers_are_dropped() {
        let mut s = SearchPanel::new();
        s.apps = vec![AppItem { name: "Notepad".into(), id: "n".into() }];
        s.field.text = "note".into();
        s.look();
        assert_eq!(s.found[0].name, "Notepad");
        s.files = vec!["D:\\notes.txt".into(), "D:\\other.txt".into()];
        s.look();
        assert_eq!(s.files, ["D:\\notes.txt"]);
        assert_eq!(s.asked, 2);
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_search() {
        let mut s = opened(&["Holiday plan.docx", "Budget.xlsx", "Photos", "Evening.mp3", "Notes.txt", "Invoice.pdf", "Report.docx", "Slides.pptx"]);
        crate::ui::painter::shot::tab(PanelId::Search, |p, area, hits| s.draw(p, area, hits));
    }

    #[test]
    #[ignore = "pictures to look at"]
    fn picture_undo_search() {
        let mut s = opened(&["Holiday plan.docx", "Budget.xlsx", "Photos", "Evening.mp3", "Notes.txt", "Invoice.pdf"]);
        let all = s.recent.list().iter().cloned().enumerate().collect();
        s.undo.hold(all, tick_ms());
        s.recent.clear();
        s.refresh();
        crate::ui::painter::shot::tab_as("undo-search", PanelId::Search, |p, area, hits| s.draw(p, area, hits));
    }
}
