//! The Widgets tab: three tiles side by side.

use std::f32::consts::TAU;

use windows::Foundation::Numerics::Vector2;
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::UI::WindowsAndMessaging::MB_ICONINFORMATION;

use super::drives::{self, Drive, LINE_H};
use super::sky::{self, Sky};
use super::timer::{self, State, Timer, left_text, now_ms};
use super::weather::{self, DAYS, DayAhead, Report, Trouble, degrees, degrees_unit};
use crate::platform::clock;
use crate::config::{Rgba, TempUnit, Theme};
use crate::events::AppEvent;
use crate::i18n::{tr, trf};
use crate::layout::RectF;
use crate::log;
use crate::panels::{Ctx, Panel, PanelId};
use crate::popups::PopupKind;
use crate::settings::edit::{save_key, toml_string};
use crate::ui::field::Field;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

const GAP: f32 = 8.0;
const DRIVES_W: f32 = 148.0;
const TIMER_W: f32 = 132.0;
const PAD: f32 = 14.0;
const RADIUS: f32 = 16.0;
const TILE_ALPHA: u8 = 0x12;
const BUTTON_ALPHA: u8 = 0x1C;
const DRIVES_HEAD: f32 = 22.0;
const TICK_MS: u32 = 1000;
const FRESH_MS: u64 = 30 * 60_000;
/// After a failure, opening the tab again tries once more.
const RETRY_MS: u64 = 20_000;
const RING: f32 = 104.0;
const RING_W: f32 = 6.0;
const MINUTES: [u32; 4] = [5, 15, 25, 60];
/// The timer's typed length, after one that couldn't be read.
const BAD: Rgba = Rgba(0xFF, 0x6B, 0x6B, 0x40);

const GLYPH_EDIT: char = '\u{E70F}';
const GLYPH_PAUSE: char = '\u{E769}';
const GLYPH_PLAY: char = '\u{E768}';
const GLYPH_STOP: char = '\u{E711}';
const GLYPH_DONE: char = '\u{E73E}';

#[derive(Clone, Debug, PartialEq)]
pub enum WidgetAction {
    /// Type (another) place for the weather.
    EditPlace,
    ChoosePlace(u64, String),
    NextPlaces(u64, usize, usize),
    SwitchUnit,
    /// Start a timer this many seconds long.
    Start(u64),
    /// Type the timer's length.
    SetTimer,
    PauseOrGoOn,
    Stop,
    OpenDrive(char, drives::VolumeId),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Typing {
    Place,
    Timer,
}

#[derive(Default)]
pub struct WidgetsPanel {
    /// The place from the settings, as typed.
    place: String,
    units: TempUnit,
    field: Field,
    /// What the field is for while it is typed into.
    typing: Option<Typing>,
    /// The typed timer length couldn't be read.
    bad: bool,
    places: Places,
    report: Option<Report>,
    trouble: Option<Trouble>,
    /// When the weather was last asked for, and whether an answer is due.
    asked: Option<u64>,
    waiting: bool,
    drives: Vec<Drive>,
    drive_request: Option<u64>,
    drive_error: Option<char>,
    timer: Timer,
    popups: Vec<PopupKind>,
}

#[derive(Default)]
struct Places {
    serial: u64,
    pending: bool,
    names: Vec<String>,
    start: usize,
    error: Option<Trouble>,
}

impl Places {
    fn clear(&mut self) {
        self.pending = false;
        self.names.clear();
        self.start = 0;
        self.error = None;
    }
    fn begin(&mut self) -> Option<u64> {
        self.clear();
        self.serial = self.serial.checked_add(1)?;
        self.pending = true;
        Some(self.serial)
    }
    fn finish(&mut self, id: u64, answer: &Result<Vec<String>, Trouble>) -> bool {
        if !self.pending || self.serial != id { return false; }
        self.pending = false;
        match answer {
            Ok(names) if !names.is_empty() => self.names.clone_from(names),
            Ok(_) => self.error = Some(Trouble::NoSuchPlace),
            Err(err) => self.error = Some(*err),
        }
        true
    }
    fn is_choice(&self, id: u64, name: &str) -> bool {
        id == self.serial && self.names.iter().any(|n| n == name)
    }
}

fn faint(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

fn style(size: f32, weight: u16, color: Rgba) -> TextStyle {
    TextStyle { size, weight, color, ..TextStyle::default() }
}

fn button(p: &mut Painter, r: RectF, a: WidgetAction, hits: &mut Vec<HitRegion>) {
    let c = faint(p.theme.text, BUTTON_ALPHA);
    p.round_rect(r, r.h.min(r.w) / 2.0, c);
    hits.push(HitRegion { rect: r, action: Action::Widget(a), drag: false });
}

/// Points round a circle from the top, clockwise, for `part` (0..=1) of it.
fn arc(cx: f32, cy: f32, r: f32, part: f32) -> Vec<Vector2> {
    const STEPS: f32 = 96.0;
    let n = (STEPS * part.clamp(0.0, 1.0)).ceil().max(1.0) as usize;
    (0..=n)
        .map(|i| {
            let (sin, cos) = (TAU * part.clamp(0.0, 1.0) * i as f32 / n as f32).sin_cos();
            Vector2 { x: cx + r * sin, y: cy - r * cos }
        })
        .collect()
}

/// Whether to ask for the weather again on opening the tab.
fn stale(asked: Option<u64>, failed: bool, now: u64) -> bool {
    let keep = if failed { RETRY_MS } else { FRESH_MS };
    asked.is_none_or(|t| now.saturating_sub(t) >= keep)
}

impl WidgetsPanel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Follows the settings; another place makes the old report worthless.
    fn follow(&mut self, ctx: &Ctx) {
        let w = &ctx.cfg.widgets;
        self.units = w.units;
        if self.place != w.place.trim() {
            self.places.clear();
            self.place = w.place.trim().to_string();
            self.report = None;
            self.trouble = None;
            self.asked = None;
        }
    }

    fn ask(&mut self, ctx: &Ctx) {
        if self.place.is_empty() || !stale(self.asked, self.trouble.is_some(), now_ms()) {
            return;
        }
        self.asked = Some(now_ms());
        self.waiting = true;
        weather::fetch(self.place.clone(), ctx.tx.clone());
    }

    fn stop_editing(&mut self) {
        self.typing = None;
        self.bad = false;
        self.field.release();
    }

    /// Takes the keyboard for `what`, empty unless it was for it already.
    fn type_into(&mut self, what: Typing, ctx: &Ctx) {
        if what == Typing::Place { self.places.clear(); }
        if self.typing != Some(what) {
            self.typing = Some(what);
            self.bad = false;
            self.field.text.clear();
        }
        self.field.focus(ctx.hwnd);
    }

    fn start(&mut self, secs: u64, ctx: &Ctx) {
        self.timer = self.timer.start(secs, now_ms());
        timer::wait(self.timer, ctx.tx.clone());
    }

    fn draw_weather(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        p.round_rect(r, RADIUS, faint(theme.text, TILE_ALPHA));
        let inner = r.inset(PAD);
        if !self.places.names.is_empty() {
            return self.draw_places(p, inner, &theme, hits);
        }
        if self.places.pending || self.places.error.is_some() {
            return self.draw_ask(p, inner, &theme, hits);
        }
        match &self.report {
            Some(w) if self.typing != Some(Typing::Place) => self.draw_report(p, inner, w, &theme, hits),
            _ => self.draw_ask(p, inner, &theme, hits),
        }
    }

    fn draw_report(&self, p: &mut Painter, r: RectF, w: &Report, theme: &Theme, hits: &mut Vec<HitRegion>) {
        let head = RectF { h: 18.0, w: r.w - 22.0, ..r };
        p.text(&w.place, head, &style(12.5, 600, theme.text));
        let edit = RectF { x: r.x + r.w - 20.0, y: r.y - 2.0, w: 22.0, h: 22.0 };
        p.icon(GLYPH_EDIT, edit, 11.0, theme.subtext);
        hits.push(HitRegion { rect: edit, action: Action::Widget(WidgetAction::EditPlace), drag: false });

        let f = weather::fahrenheit(self.units, &w.country);
        let temp = RectF { y: r.y + 19.0, w: r.w - 62.0, h: 50.0, ..r };
        p.text(&degrees_unit(w.now, f), temp, &style(38.0, 600, theme.text));
        hits.push(HitRegion { rect: temp, action: Action::Widget(WidgetAction::SwitchUnit), drag: false });
        sky::draw(p, RectF { x: r.x + r.w - 58.0, y: r.y + 18.0, w: 58.0, h: 58.0 }, w.sky, w.is_day);
        let words = trf("{}, feels like {}", &[&tr(w.words), &degrees(w.feels, f)]);
        p.text(&words, RectF { y: r.y + 70.0, h: 16.0, ..r }, &style(11.5, 400, theme.text));
        let span = |d: &DayAhead| format!("{} – {}", degrees(d.low, f), degrees(d.high, f));
        if let Some(today) = w.days.first() {
            p.text(&trf("Today {} to {}", &[&degrees(today.low, f), &degrees(today.high, f)]), RectF { y: r.y + 86.0, h: 16.0, ..r }, &style(11.5, 400, theme.subtext));
        }

        let cw = r.w / DAYS as f32;
        let small = TextStyle { align: Align::Center, ..style(11.0, 600, theme.subtext) };
        for (i, d) in w.days.iter().skip(1).take(DAYS).enumerate() {
            let c = RectF { x: r.x + i as f32 * cw, y: r.y + 109.0, w: cw, h: r.h - 109.0 };
            p.text(&clock::format_day(d.day, "ddd"), RectF { h: 16.0, ..c }, &small);
            sky::draw(p, RectF { y: c.y + 18.0, h: 26.0, ..c }, d.sky, true);
            p.text(&span(d), RectF { y: c.y + 47.0, h: 16.0, ..c }, &TextStyle { color: theme.text, ..small });
        }
    }

    fn draw_places(&self, p: &mut Painter, r: RectF, theme: &Theme, hits: &mut Vec<HitRegion>) {
        const HEAD: f32 = 26.0;
        const ROW: f32 = 26.0;
        let fit = ((r.h - HEAD).max(0.0) / ROW).floor() as usize;
        let page = fit.max(1);
        let count = self.places.names.len();
        let start = (self.places.start.min(count.saturating_sub(1)) / page) * page;
        let has_pages = count > fit && fit > 0;
        let edit = RectF { x: r.x + r.w - 24.0, w: 24.0, h: 23.0, ..r };
        let pager_w = if has_pages { (r.w*0.38).min(74.0) } else { 0.0 };
        p.text(tr("Town or city"), RectF { w: (r.w-27.0-pager_w).max(0.0), h: 23.0, ..r }, &style(12.5,600,theme.text));
        p.icon(GLYPH_EDIT, edit, 11.0, theme.subtext);
        hits.push(HitRegion { rect: edit, action: Action::Widget(WidgetAction::EditPlace), drag:false });
        if has_pages {
            let next = if start + page >= count { 0 } else { start + page };
            let b = RectF {x:edit.x-pager_w-2.0,w:pager_w,h:23.0,..r};
            button(p,b,WidgetAction::NextPlaces(self.places.serial,self.places.start,next),hits);
            p.text(&format!("{}/{}  ›",start/page+1,count.div_ceil(page)),b,&TextStyle{ align: Align::Center,..style(11.0,500,theme.text) });
        }
        for (i,name) in self.places.names.iter().skip(start).take(fit).enumerate() {
            let row = RectF{y:r.y+HEAD+i as f32*ROW,h:ROW-3.0,..r};
            button(p,row,WidgetAction::ChoosePlace(self.places.serial,name.clone()),hits);
            p.text(name,RectF{x:row.x+8.0,w:(row.w-16.0).max(0.0),..row},&style(11.5,400,theme.text));
        }
    }

    /// No weather yet: ask for a place, or say what is going on.
    fn draw_ask(&self, p: &mut Painter, r: RectF, theme: &Theme, hits: &mut Vec<HitRegion>) {
        sky::draw(p, RectF { y: r.y + 4.0, h: 56.0, ..r }, Sky::Partly, true);
        let mid = |size, weight, color| TextStyle { align: Align::Center, ..style(size, weight, color) };
        p.text(tr("Weather"), RectF { y: r.y + 66.0, h: 20.0, ..r }, &mid(14.0, 600, theme.text));
        let editing = self.typing == Some(Typing::Place);
        let loading = (self.places.pending || (self.waiting && self.places.error.is_none())) && !editing;
        let note = match self.places.error.or(self.trouble) {
            _ if loading => tr("Looking outside…"),
            _ if editing => tr("Press Enter to save"),
            Some(Trouble::NoSuchPlace) => tr("No place by that name"),
            Some(Trouble::Offline) => tr("The weather service didn't answer"),
            None => tr("Type your town to see it here"),
        };
        p.text(note, RectF { y: r.y + 86.0, h: 18.0, ..r }, &mid(11.5, 400, theme.subtext));
        if loading && !self.places.pending {
            return;
        }
        let f = RectF { y: r.y + 120.0, h: 30.0, ..r };
        p.round_rect(f, f.h / 2.0, faint(theme.text, if editing { 0x2C } else { BUTTON_ALPHA }));
        let hint = if self.place.is_empty() { tr("Town or city") } else { self.place.as_str() };
        if editing {
            self.field.draw(p, RectF { x: f.x + 14.0, w: f.w - 28.0, ..f }, hint, 12.5);
        } else {
            p.text(hint, RectF { x: f.x + 14.0, w: f.w - 28.0, ..f }, &style(12.5, 400, if self.place.is_empty() { theme.subtext } else { theme.text }));
        }
        hits.push(HitRegion { rect: f, action: Action::Widget(WidgetAction::EditPlace), drag: false });
    }

    fn draw_drives(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        p.round_rect(r, RADIUS, faint(theme.text, TILE_ALPHA));
        let inner = r.inset(PAD);
        let head = RectF { h: 18.0, ..inner };
        let right = TextStyle { align: Align::Right, ..style(11.0, 400, theme.subtext) };
        let heading = if self.drive_error.is_some() { tr("Couldn't be opened") } else { tr("Drives") };
        p.text(heading, head, &style(12.5, 600, theme.text));
        let inner = RectF { y: inner.y + DRIVES_HEAD, h: inner.h - DRIVES_HEAD, ..inner };
        if self.drives.is_empty() && self.drive_request.is_some() {
            p.text("…", inner, &TextStyle { align: Align::Center, ..style(13.0, 400, theme.subtext) });
        }
        let cells = drives::cells(self.drives.len(), inner);
        let left_out = self.drives.len() - cells.len();
        if left_out > 0 && self.drive_error.is_none() {
            p.text(&trf("+{} more", &[&left_out]), head, &right);
        }
        for (d, cell) in self.drives.iter().zip(&cells) {
            let card = drives::card(*cell);
            if let Some(volume) = &d.volume {
                p.round_rect(card, 9.0, faint(theme.text, BUTTON_ALPHA));
                hits.push(HitRegion { rect: card, action: Action::Widget(WidgetAction::OpenDrive(d.letter, volume.clone())), drag: false });
            }
            if self.drive_error == Some(d.letter) {
                p.round_rect_stroke(card.inset(0.5), 9.0, 1.0, theme.text);
            }
            let wide = cell.w == inner.w;
            let inset = if wide { 8.0 } else { 4.0 };
            let line = RectF { x: card.x + inset, y: card.y + (card.h - LINE_H).max(0.0) / 2.0, w: (card.w - inset * 2.0).max(0.0), h: card.h.min(16.0) };
            let label = style(11.5, 400, theme.text);
            let mut name = if wide { trf("Drive {}", &[&d.letter]) } else { d.letter.to_string() };
            let mut free = if wide { trf("{} free", &[&d.free]) } else { d.free.clone() };
            if p.text_width(&name, &label) + p.text_width(&free, &right) + 5.0 > line.w { free = d.free.clone(); }
            if p.text_width(&name, &label) + p.text_width(&free, &right) + 5.0 > line.w { name = d.letter.to_string(); }
            let name_w = (p.text_width(&name, &label).ceil() + 1.0).min(line.w);
            p.text(&name, RectF { w: name_w, ..line }, &label);
            p.text(&free, RectF { x: line.x + name_w + 3.0, w: (line.w - name_w - 3.0).max(0.0), ..line }, &right);
            p.progress(RectF { y: (line.y + LINE_H - 6.0).min(card.y + card.h - 4.0), h: 4.0, ..line }, d.value, theme.accent);
        }
    }

    fn draw_timer(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        p.round_rect(r, RADIUS, faint(theme.text, TILE_ALPHA));
        let inner = r.inset(PAD);
        let mid = |size, weight, color| TextStyle { align: Align::Center, ..style(size, weight, color) };
        if self.timer.state == State::Idle {
            self.draw_set(p, RectF { y: inner.y - 4.0, h: 26.0, ..inner }, hits);
            let (w, h) = ((inner.w - GAP) / 2.0, (inner.h - 28.0 - GAP) / 2.0);
            for (i, m) in MINUTES.into_iter().enumerate() {
                let (col, row) = ((i % 2) as f32, (i / 2) as f32);
                let b = RectF { x: inner.x + col * (w + GAP), y: inner.y + 28.0 + row * (h + GAP), w, h };
                p.round_rect(b, 14.0, faint(theme.text, BUTTON_ALPHA));
                p.text(&m.to_string(), RectF { y: b.y + b.h / 2.0 - 20.0, h: 24.0, ..b }, &mid(18.0, 600, theme.text));
                p.text(tr("min"), RectF { y: b.y + b.h / 2.0 + 3.0, h: 14.0, ..b }, &mid(10.5, 400, theme.subtext));
                hits.push(HitRegion { rect: b, action: Action::Widget(WidgetAction::Start(u64::from(m) * 60)), drag: false });
            }
            return;
        }
        let now = now_ms();
        let done = self.timer.state == State::Done;
        let (cx, cy) = (inner.x + inner.w / 2.0, inner.y + RING / 2.0 + 2.0);
        let radius = (RING - RING_W) / 2.0;
        p.stroke(&arc(cx, cy, radius, 1.0), RING_W, faint(theme.accent, if done { 0xFF } else { 0x30 }));
        if !done && self.timer.fraction(now) > 0.0 {
            p.stroke(&arc(cx, cy, radius, self.timer.fraction(now)), RING_W, theme.accent);
        }
        let face = RectF { x: cx - RING / 2.0, y: cy - 16.0, w: RING, h: 32.0 };
        if done {
            p.text(tr("Time's up"), face, &mid(14.0, 600, theme.text));
        } else {
            let left = self.timer.left(now).unwrap_or(0);
            p.text(&left_text(left), face, &TextStyle { mono: true, ..mid(if left > 3_600_000 { 16.0 } else { 20.0 }, 600, theme.text) });
        }
        let y = inner.y + inner.h - 32.0;
        let b = |x: f32| RectF { x: x - 16.0, y, w: 32.0, h: 32.0 };
        if done {
            button(p, b(cx), WidgetAction::Stop, hits);
            p.icon(GLYPH_DONE, b(cx), 13.0, theme.text);
        } else {
            let running = matches!(self.timer.state, State::Running { .. });
            button(p, b(cx - 22.0), WidgetAction::PauseOrGoOn, hits);
            p.icon(if running { GLYPH_PAUSE } else { GLYPH_PLAY }, b(cx - 22.0), 13.0, theme.text);
            button(p, b(cx + 22.0), WidgetAction::Stop, hits);
            p.icon(GLYPH_STOP, b(cx + 22.0), 12.0, theme.text);
        }
    }

    /// The idle timer's top row: its title with a pencil, or the length
    /// being typed (tinted after one that couldn't be read).
    fn draw_set(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        hits.push(HitRegion { rect: r, action: Action::Widget(WidgetAction::SetTimer), drag: false });
        if self.typing != Some(Typing::Timer) {
            let title = style(13.0, 600, theme.text);
            let tw = p.text_width(tr("Timer"), &title).ceil();
            let x = r.x + (r.w - tw - 18.0) / 2.0;
            p.text(tr("Timer"), RectF { x, w: tw + 1.0, ..r }, &title);
            p.icon(GLYPH_EDIT, RectF { x: x + tw + 4.0, w: 14.0, ..r }, 10.0, theme.subtext);
            return;
        }
        p.round_rect(r, r.h / 2.0, if self.bad { BAD } else { faint(theme.text, 0x2C) });
        let f = RectF { x: r.x + 10.0, w: r.w - 20.0, ..r };
        if self.field.text.is_empty() {
            p.text(tr("10, 1:30, 2h"), RectF { x: f.x + 4.0, w: f.w - 4.0, ..f }, &style(11.5, 400, theme.subtext));
        }
        self.field.draw(p, f, "", 12.5);
    }

    /// Enter in the timer's field: starts it, or says it can't be read.
    fn set_timer(&mut self, ctx: &Ctx) {
        match timer::parse_length(&self.field.text) {
            Some(secs) => {
                self.stop_editing();
                self.start(secs, ctx);
            }
            None => self.bad = true,
        }
    }

    fn save_place(&mut self, place: String, ctx: &Ctx) {
        match save_key("widgets", "place", &toml_string(&place)) {
            Ok(_) => {
                self.places.clear();
                self.place = place;
                self.report = None;
                self.trouble = None;
                self.asked = None;
                self.ask(ctx);
            }
            Err(e) => log::debug(&e),
        }
    }
}

impl Panel for WidgetsPanel {
    fn working(&self) -> bool { self.places.pending || (self.waiting && self.places.error.is_none()) }

    fn id(&self) -> PanelId {
        PanelId::Widgets
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        self.follow(ctx);
        self.ask(ctx);
        if self.drive_request.is_none() {
            self.drive_request = drives::request(ctx.tx.clone());
        }
        self.drive_error = None;
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.places.clear();
        self.stop_editing();
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let weather = RectF { w: area.w - DRIVES_W - TIMER_W - 2.0 * GAP, ..area };
        let drives = RectF { x: weather.x + weather.w + GAP, w: DRIVES_W, ..area };
        let timer = RectF { x: drives.x + DRIVES_W + GAP, w: TIMER_W, ..area };
        self.draw_weather(p, weather, hits);
        self.draw_drives(p, drives, hits);
        self.draw_timer(p, timer, hits);
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Widget(a) = a else { return false };
        match a {
            WidgetAction::EditPlace => self.type_into(Typing::Place, ctx),
            WidgetAction::ChoosePlace(id,name) => {
                if self.places.is_choice(*id,name) { self.save_place(name.clone(),ctx); }
            }
            WidgetAction::NextPlaces(id,from,to) => {
                if *id == self.places.serial && *from == self.places.start && *to < self.places.names.len() { self.places.start = *to; }
            }
            WidgetAction::SetTimer => self.type_into(Typing::Timer, ctx),
            WidgetAction::SwitchUnit => {
                let country = self.report.as_ref().map_or("", |r| r.country.as_str());
                let to = if weather::fahrenheit(self.units, country) { TempUnit::Celsius } else { TempUnit::Fahrenheit };
                match save_key("widgets", "units", &toml_string(to.name())) {
                    Ok(_) => self.units = to,
                    Err(e) => log::debug(&e),
                }
            }
            WidgetAction::Start(secs) => {
                if self.typing == Some(Typing::Timer) {
                    self.stop_editing();
                }
                self.start(*secs, ctx);
            }
            WidgetAction::PauseOrGoOn => {
                self.timer = self.timer.pause_or_go_on(now_ms());
                timer::wait(self.timer, ctx.tx.clone());
            }
            WidgetAction::Stop => self.timer = self.timer.stop(),
            WidgetAction::OpenDrive(letter, seen) => {
                if drives::open(&self.drives, *letter, seen) {
                    self.drive_error = None;
                    ctx.tx.send(AppEvent::CloseIsland);
                } else {
                    // Keep the panel open; a disconnected or replaced drive is not a success.
                    self.drive_error = Some(*letter);
                }
            }
        }
        true
    }

    fn on_event(&mut self, e: &AppEvent, _ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::WidgetDrives { request, drives } if self.drive_request == Some(*request) => {
                self.drive_request = None;
                self.drives.clone_from(drives);
                true
            }
            AppEvent::Places { request,names } => self.places.finish(*request,names),
            AppEvent::Weather { place, answer } if *place == self.place => {
                self.waiting = false;
                match answer {
                    Ok(r) => {
                        self.report = Some(r.clone());
                        self.trouble = None;
                    }
                    Err(t) => self.trouble = Some(*t),
                }
                true
            }
            AppEvent::TimerEnded(run) => {
                let Some(t) = self.timer.ended(*run) else { return false };
                self.timer = t;
                self.popups.push(PopupKind::Timer { secs: t.secs });
                unsafe {
                    let _ = MessageBeep(MB_ICONINFORMATION);
                }
                true
            }
            _ => false,
        }
    }

    fn tick_ms(&self) -> Option<u32> {
        Some(TICK_MS)
    }

    fn on_char(&mut self, c: char, ctx: &mut Ctx) -> bool {
        let Some(what) = self.typing.filter(|_| self.field.active()) else { return false };
        match (c, what) {
            ('\r', Typing::Place) => {
                let text = self.field.text.trim().to_string();
                self.stop_editing();
                if !text.is_empty() {
                    if let Some(id) = self.places.begin() { weather::find(id,text,ctx.tx.clone()); }
                }
            }
            ('\r', Typing::Timer) => self.set_timer(ctx),
            ('\u{1b}', _) => self.stop_editing(),
            (c, _) => {
                self.bad = false;
                self.field.type_char(c);
            }
        }
        true
    }

    fn holds_open(&self) -> bool {
        self.field.has_keyboard()
    }

    fn take_popups(&mut self) -> Vec<PopupKind> {
        std::mem::take(&mut self.popups)
    }

    fn countdown(&self) -> Option<String> {
        matches!(self.timer.state, State::Running { .. }).then(|| left_text(self.timer.left(now_ms()).unwrap_or(0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_visible_drive_is_a_stable_non_drag_button_and_gaps_are_inert() {
        use crate::ui::{hit::hit_test, painter::shot};
        let dev = shot::device();
        for n in [0usize, 1, 4, 8, drives::MOST + 1] {
            let mut w = WidgetsPanel::new();
            w.drives = (0..n).map(|i| Drive { letter: char::from(b'C' + i as u8), volume: Some(drives::VolumeId::fixture(i)), free: "812 GB".into(), value: 0.5 }).collect();
            let mut hits = vec![];
            let r = RectF { x: 0.0, y: 0.0, w: 200.0, h: 228.0 };
            shot::drawn(&dev, (200, 228), 1.0, (0, 0), Rgba(0,0,0,0), |p| w.draw_drives(p, r, &mut hits));
            assert_eq!(hits.len(), n.min(drives::MOST));
            for (i, h) in hits.iter().enumerate() {
                assert!(!h.drag);
                assert_eq!(h.action, Action::Widget(WidgetAction::OpenDrive(w.drives[i].letter, drives::VolumeId::fixture(i))));
                assert_eq!(hit_test(&hits, h.rect.x + h.rect.w / 2.0, h.rect.y + h.rect.h / 2.0), Some(h));
            }
            if let Some(first) = hits.first() {
                assert!(hit_test(&hits, first.rect.x + 2.0, first.rect.y - 0.5).is_none());
            }
        }
    }

    #[test]
    fn an_old_or_failed_place_lookup_cannot_select_or_replace_a_city() {
        let mut q = Places::default();
        let old = q.begin().unwrap();
        q.clear();
        let choices = Ok(vec!["London, Ontario".to_string()]);
        assert!(!q.finish(old,&choices));
        let retry = q.begin().unwrap();
        assert!(!q.finish(old,&choices));
        assert!(q.finish(retry,&Err(Trouble::Offline)) && q.names.is_empty());
        let current = q.begin().unwrap();
        assert!(q.finish(current,&choices));
        assert!(!q.finish(current,&Err(Trouble::Offline)));
        assert!(!q.is_choice(old,"London, Ontario"));
        assert!(q.is_choice(current,"London, Ontario"));
    }

    #[test]
    fn weather_is_asked_again_after_half_an_hour_or_sooner_after_a_failure() {
        assert!(stale(None, false, 0));
        assert!(!stale(Some(0), false, FRESH_MS - 1));
        assert!(stale(Some(0), false, FRESH_MS));
        assert!(!stale(Some(0), true, RETRY_MS - 1));
        assert!(stale(Some(0), true, RETRY_MS));
    }

    #[test]
    fn the_ring_starts_at_the_top_and_ends_where_its_part_ends() {
        let near = |p: Vector2, x: f32, y: f32| (p.x - x).abs() < 0.01 && (p.y - y).abs() < 0.01;
        let quarter = arc(0.0, 0.0, 10.0, 0.25);
        assert!(near(quarter[0], 0.0, -10.0) && near(*quarter.last().unwrap(), 10.0, 0.0));
        assert!(near(*arc(0.0, 0.0, 10.0, 1.0).last().unwrap(), 0.0, -10.0));
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_widgets() {
        use super::super::sky::Sky;
        use super::super::weather::DayAhead;
        let day = |n: u8, sky, high, low| DayAhead { day: crate::time::date::Day { year: 2026, month: 12, day: n }, sky, high, low };
        let days = vec![day(7, Sky::Partly, 9.0, 3.0), day(8, Sky::Clear, 11.0, 2.0), day(9, Sky::Rain, 8.0, 5.0), day(10, Sky::Cloudy, 7.0, 4.0), day(11, Sky::Snow, 1.0, -3.0)];
        let report = Report { place: "Lisbon".into(), country: "PT".into(), now: 8.0, feels: 6.0, sky: Sky::Partly, words: "Partly cloudy", is_day: true, days };
        let drive = |letter, free: &str, value| Drive { letter, volume: Some(drives::VolumeId::fixture(letter as usize)), free: free.into(), value };
        let mut w = WidgetsPanel { report: Some(report), place: "Lisbon".into(), ..WidgetsPanel::new() };
        w.drives = vec![drive('C', "182 GB", 0.62), drive('D', "640 GB", 0.34)];
        crate::ui::painter::shot::tab(PanelId::Widgets, |p, area, hits| w.draw(p, area, hits));
    }

    /// The timer's own length being typed, once fine and once unreadable.
    #[test]
    #[ignore = "a picture of typing the timer's length"]
    fn picture_widgets_timer_typed() {
        for (name, text, bad) in [("widgets-timer-typed", "1h 30", false), ("widgets-timer-bad", "1:75", true)] {
            let mut w = WidgetsPanel { typing: Some(Typing::Timer), bad, ..WidgetsPanel::new() };
            w.field.text = text.into();
            crate::ui::painter::shot::tab_as(name, PanelId::Widgets, |p, area, hits| w.draw(p, area, hits));
        }
    }
}
