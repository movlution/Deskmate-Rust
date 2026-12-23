//! The Calendar tab: the picked day and its reminders at the left, its month
//! at the right.

use crate::i18n::{tr, trf};
use windows::Win32::Graphics::DirectWrite::{DWRITE_TEXT_METRICS, IDWriteTextLayout};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::UI::WindowsAndMessaging::MB_ICONINFORMATION;

use super::dates::{Day, Month, distance, week_start};
use super::feeds;
use super::ics::Event;
use super::remind::{self, Reminder, Reminders, when_text};
use super::words::{self, DAY_MIN, Why};
use crate::config::{Rgba, data_dir};
use crate::events::{AppEvent, EventSender};
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId, StripIndicator};
use crate::popups::PopupKind;
use crate::taskbar::clock::{clock_text, time_of};
use crate::ui::field::Field;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};
use crate::ui::undo::{self, UNDO_TICK_MS, Undo};

/// The day's column, and the space between it and the month (DIP).
const DAY_W: f32 = 196.0;
const GAP: f32 = 18.0;
const HEAD_H: f32 = 26.0;
const NAMES_H: f32 = 18.0;
const BUTTON: f32 = 26.0;
/// The mark on the closed island for one that was missed.
const MISSED: Rgba = Rgba(0xFF, 0xC4, 0x4D, 0xFF);
/// The round mark on today and on the picked day.
const MARK: f32 = 24.0;
const WHEEL_NOTCH: i32 = 120;
/// How often the time is looked at.
const TICK_MS: u32 = 1000;

/// The day itself, a reminder's row and the box to write one in.
const DAY_H: f32 = 64.0;
const ROW_H: f32 = 25.0;
const WRITE_H: f32 = 30.0;
/// Four lines of a long one, and the line saying there are more.
const WORDS_MOST: f32 = 64.0;
const MORE_H: f32 = 15.0;

const GLYPH_BELL: char = '\u{EA8F}';
const GLYPH_DONE: char = '\u{E73E}';
const GLYPH_REMOVE: char = '\u{E711}';
const GLYPH_ADD: char = '\u{E710}';
const GLYPH_BACK: char = '\u{E76B}';
const GLYPH_ON: char = '\u{E76C}';

#[derive(Clone, Debug, PartialEq)]
pub enum CalAction {
    /// Months forward (or back).
    Move(i32),
    Pick(Day),
    Today,
    /// Into the box for a new reminder.
    Write,
    /// The one at this time, with these words.
    Remove(i64, String),
    /// Puts back the one just removed.
    Undo,
}

pub struct CalendarPanel {
    month: Month,
    picked: Day,
    week_starts: u8,
    /// Wheel movement not yet worth a month.
    wheel: i32,
    reminders: Reminders,
    field: Field,
    /// Pixel-like DIP scroll also reaches the bottom of a wrapped reminder.
    scroll: f32,
    reveal: Option<usize>,
    over_day: bool,
    /// The day's column as drawn last.
    day_area: RectF,
    popups: Vec<PopupKind>,
    /// The reminder just removed, for a moment.
    undo: Undo<Reminder>,
}

impl CalendarPanel {
    /// Without reminders.
    fn bare() -> Self {
        let today = Day::today();
        CalendarPanel {
            month: Month::of(today),
            picked: today,
            week_starts: 0,
            wheel: 0,
            reminders: Reminders::default(),
            field: Field::default(),
            scroll: 0.0,
            reveal: None,
            over_day: false,
            day_area: RectF::default(),
            popups: Vec::new(),
            undo: Undo::default(),
        }
    }

    /// They are waited for from the start, whether the tab is opened or not.
    pub fn new(tx: &EventSender) -> Self {
        feeds::start(tx.clone());
        CalendarPanel { reminders: Reminders::load(data_dir().join("reminders.json"), Some(tx.clone())), ..Self::bare() }
    }

    /// Enter: the reminder is set, and its day shown. Otherwise the words
    /// stay, with what is missing below them.
    fn set_reminder(&mut self, now: i64) {
        let Ok((what, at)) = words::read(&self.field.text, self.picked, now) else { return };
        if self.reminders.add(&what, at) {
            self.field.text.clear();
            let day = Day::from_number(at.div_euclid(DAY_MIN));
            self.go_to(day);
            let mine = self.reminders.on(day).iter().position(|r| r.at == at && r.what == what).unwrap_or(0);
            self.reveal = Some(mine);
        }
    }

    fn say_due(&mut self, now: i64) -> bool {
        let due = self.reminders.take_due(now);
        if due.is_empty() {
            return false;
        }
        self.popups.extend(due.iter().map(|r| PopupKind::Reminder { what: r.what.clone(), when: when_text(r.at, now) }));
        unsafe {
            let _ = MessageBeep(MB_ICONINFORMATION);
        }
        true
    }

    fn go_to(&mut self, d: Day) {
        self.picked = d;
        self.month = Month::of(d);
        // Those still to come are what matters (events come first).
        let events = feeds::on(d).len();
        self.scroll = 0.0;
        self.reveal = Some(if events > 0 { 0 } else { self.reminders.on(d).iter().position(|r| !r.said).unwrap_or(0) });
    }

    fn draw_day(&self, p: &mut Painter, r: RectF, today: Day, preview: Option<(&str, bool)>) {
        let theme = p.theme.clone();
        let d = self.picked;
        let line = |size: f32, weight: u16, color: Rgba| TextStyle { size, weight, color, ..TextStyle::default() };
        let number = line(50.0, 600, theme.text);
        let nw = p.text_width(&d.day.to_string(), &number).ceil() + 2.0;
        p.text(&d.day.to_string(), RectF { y: r.y - 4.0, w: nw, ..r }, &number);
        let side = RectF { x: r.x + nw + 10.0, w: r.w - nw - 10.0, ..r };
        p.text(&d.text("dddd"), RectF { h: 20.0, ..side }, &line(14.5, 600, theme.accent));
        p.text(&format!("{}  ·  {}", distance(d, today), trf("W{}", &[&d.week()])), RectF { y: r.y + 19.0, h: 17.0, ..side }, &line(12.0, 400, theme.subtext));
        let clock = RectF { y: r.y + 35.0, h: 19.0, ..side };
        if let Some((words, good)) = preview {
            p.text(words, clock, &line(10.0, 600, if good { theme.accent } else { theme.subtext }));
        } else {
            p.text(&clock_text().0, clock, &line(13.5, 600, theme.text));
        }
    }

    fn draw_reminders(&mut self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let of_day = self.reminders.on(self.picked);
        let events = feeds::on(self.picked);
        if of_day.is_empty() && events.is_empty() {
            let st = TextStyle { size: 12.0, color: theme.subtext, ..TextStyle::default() };
            let next = self.reminders.next().next().map(|n| (when_text(n.at, remind::now()), n.what.clone()));
            p.text(tr("Nothing on this day"), RectF { h: 20.0, ..r }, &st);
            if let Some((when, what)) = next {
                p.text(&trf("Next: {}", &[&when]), RectF { y: r.y + 28.0, h: 17.0, ..r }, &TextStyle { weight: 600, ..st });
                p.text(&what, RectF { y: r.y + 45.0, h: 18.0, ..r }, &TextStyle { color: theme.text, ..st });
            }
            return;
        }
        let mut items: Vec<Item> = events.into_iter().map(|(c, e)| Item::Event(c, e)).chain(of_day.iter().map(|one| Item::Mine(one))).collect();
        items.sort_by_key(Item::order);
        let rows: Vec<Row> = items.iter().map(|i| i.row(p,r.w,self.picked)).collect();
        let heights: Vec<f32> = rows.iter().map(|row| row.h).collect();
        let total = heights.iter().sum::<f32>();
        let (view, hint) = reminder_viewport(r, total);
        if let Some(i) = self.reveal.take() {
            self.scroll = heights.iter().take(i).sum();
        }
        self.scroll = self.scroll.clamp(0.0, (total - view.h).max(0.0));
        let mut y = r.y - self.scroll;
        let mut fully_visible = 0;
        p.push_clip(view);
        for ((item, row), h) in items.iter().zip(&rows).zip(&heights) {
            let at = RectF { y, h: *h, ..r };
            y += h;
            if y <= view.y || at.y >= view.y + view.h {
                continue;
            }
            if at.y >= view.y && y <= view.y + view.h {
                fully_visible += 1;
            }
            match item {
                Item::Mine(one) => {
                    row.draw(p, at, one);
                    let x = RectF { x: r.x + r.w - 22.0, w: 22.0, h: ROW_H, ..at };
                    p.icon(GLYPH_REMOVE, x, 9.0, theme.subtext);
                    if let Some(rect) = clip_reminder_hit(x, view) {
                        hits.push(HitRegion { rect, action: Action::Cal(CalAction::Remove(one.at, one.what.clone())), drag: false });
                    }
                }
                Item::Event(colour, e) => draw_event(p, at, *colour, e, self.picked,row),
            }
        }
        p.pop_clip();
        if let Some(hint) = hint {
            let hidden = items.len().saturating_sub(fully_visible);
            let st = TextStyle { size: 11.0, color: theme.subtext, ..TextStyle::default() };
            p.text(&trf("{} more, scroll here", &[&hidden]), RectF { x: hint.x + 20.0, w: hint.w - 20.0, ..hint }, &st);
        }
    }

    /// The box for a new one, and above it what is understood so far.
    fn draw_write(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        p.round_rect(r, r.h / 2.0, Rgba(theme.text.0, theme.text.1, theme.text.2, if self.field.active() { 0x2A } else { 0x17 }));
        p.icon(GLYPH_ADD, RectF { x: r.x + 10.0, w: 14.0, ..r }, 10.0, theme.accent);
        self.field.draw(p, RectF { x: r.x + 31.0, w: r.w - 43.0, ..r }, "call mum 6pm", 12.5);
        hits.push(HitRegion { rect: r, action: Action::Cal(CalAction::Write), drag: false });
    }

    fn understood(&self, now: i64) -> Option<(String, bool)> {
        if !self.field.active() || self.field.text.trim().is_empty() {
            return None;
        }
        Some(match words::read(&self.field.text, self.picked, now) {
            Ok((_, at)) => (format!("{}  ·  Enter", when_text(at, now)), true),
            Err(Why::NoTime) => (tr("Add a time, like 6pm or tomorrow").into(), false),
            Err(Why::Past) => (tr("That time is over").into(), false),
        })
    }

    fn draw_head(&self, p: &mut Painter, r: RectF, today: Day, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let title = TextStyle { size: 14.0, weight: 600, color: theme.text, ..TextStyle::default() };
        p.text(&self.month.first().text("MMMM yyyy"), RectF { x: r.x + 12.0, w: r.w - 150.0, ..r }, &title);
        let on = RectF { x: r.x + r.w - BUTTON, w: BUTTON, ..r };
        let back = RectF { x: on.x - BUTTON, ..on };
        for (cell, glyph, by) in [(back, GLYPH_BACK, -1), (on, GLYPH_ON, 1)] {
            p.icon(glyph, cell, 11.0, theme.text);
            hits.push(HitRegion { rect: cell, action: Action::Cal(CalAction::Move(by)), drag: false });
        }
        if self.month != Month::of(today) || self.picked != today {
            let st = TextStyle { size: 11.5, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
            // As wide as its word needs, at least as before.
            let w = (p.text_width(tr("Today"), &st).ceil() + 20.0).max(54.0);
            let b = RectF { x: back.x - 4.0 - w, y: r.y + 2.0, w, h: r.h - 4.0 };
            p.round_rect(b, b.h / 2.0, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x1F));
            p.text(tr("Today"), b, &st);
            hits.push(HitRegion { rect: b, action: Action::Cal(CalAction::Today), drag: false });
        }
    }

    fn draw_month(&self, p: &mut Painter, r: RectF, today: Day, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let days = self.month.grid(self.week_starts);
        let (cw, ch) = (r.w / 7.0, (r.h - NAMES_H) / 6.0);
        let name = TextStyle { size: 10.5, weight: 600, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
        for (i, d) in days[..7].iter().enumerate() {
            p.text(&d.text("ddd"), RectF { x: r.x + i as f32 * cw, y: r.y, w: cw, h: NAMES_H }, &name);
        }
        for (i, d) in days.iter().enumerate() {
            let cell = RectF { x: r.x + (i % 7) as f32 * cw, y: r.y + NAMES_H + (i / 7) as f32 * ch, w: cw, h: ch };
            let mark = RectF { x: cell.x + (cw - MARK) / 2.0, y: cell.y + (ch - MARK) / 2.0, w: MARK, h: MARK };
            let ours = Month::of(*d) == self.month;
            let color = if *d == today {
                p.round_rect(mark, MARK / 2.0, theme.accent);
                on_accent(theme.accent)
            } else {
                if *d == self.picked {
                    p.round_rect(mark, MARK / 2.0, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x2E));
                }
                let dim = Rgba(theme.subtext.0, theme.subtext.1, theme.subtext.2, theme.subtext.3 / 2);
                if ours { theme.text } else { dim }
            };
            let weight = if *d == today || *d == self.picked { 700 } else { 400 };
            let mine = self.reminders.on(*d).iter().any(|r| !r.said).then_some(theme.accent);
            let dots: Vec<Rgba> = mine.into_iter().chain(feeds::colours_on(*d)).take(MOST_DOTS).collect();
            let dots: Vec<Rgba> = if *d == today { dots.iter().map(|_| on_accent(theme.accent)).collect() } else { dots };
            for (k, c) in dots.iter().enumerate() {
                let x = cell.x + cw / 2.0 + (k as f32 - (dots.len() as f32 - 1.0) / 2.0) * DOT_GAP;
                p.circle(x, mark.y + MARK - 3.5, 1.8, *c);
            }
            p.text(&d.day.to_string(), cell, &TextStyle { size: 12.0, weight, color, align: Align::Center, ..TextStyle::default() });
            hits.push(HitRegion { rect: cell, action: Action::Cal(CalAction::Pick(*d)), drag: false });
        }
    }
}

/// The most dots under a day: a reminder's, then one per calendar.
const MOST_DOTS: usize = 3;
const DOT_GAP: f32 = 4.5;

/// One line of the day's list.
enum Item<'a> {
    /// An event of a followed calendar, in its colour.
    Event(Rgba, Event),
    Mine(&'a Reminder),
}

impl Item<'_> {
    /// All-day events first, then everything by time.
    fn order(&self) -> (bool, i64) {
        match self {
            Item::Event(_, e) => (!e.all_day, e.start),
            Item::Mine(r) => (true, r.at),
        }
    }

    /// How it is laid out in a list `w` wide.
    fn row(&self, p: &Painter, w: f32, day: Day) -> Row {
        match self {
            Item::Event(_, e) => Row::fit(p, &event_time(e, day), &e.title, w, EVENT_SPARE, &event_style(p)),
            Item::Mine(one) => Row::fit(p, &Row::time(one), &one.what, w, REMOVE_W, &Row::style(p, one)),
        }
    }
}

/// When an event is, as the day's list says it.
fn event_time(e: &Event, day: Day) -> String {
    let midnight = day.number() * DAY_MIN;
    match () {
        _ if e.all_day => tr("All day").into(),
        _ if e.start < midnight => trf("Until {}", &[&time_of((e.end - midnight).clamp(0, DAY_MIN - 1) as u16)]),
        _ => time_of((e.start - midnight) as u16),
    }
}

/// An event: its calendar's colour, when, and what.
fn event_style(p: &Painter) -> TextStyle {
    TextStyle { size: 12.0, weight: 600, color: p.theme.text, ..TextStyle::default() }
}

fn draw_event(p: &mut Painter, r: RectF, colour: Rgba, e: &Event, day: Day, row: &Row) {
    let line = RectF { h: ROW_H, ..r };
    p.round_rect(RectF { x: r.x + 5.0, y: line.y + 6.0, w: 3.0, h: r.h - 12.0 }, 1.5, colour);
    let when = event_time(e, day);
    let bold = event_style(p);
    let tw = p.text_width(&when, &bold).ceil() + 1.0;
    p.text(&when, RectF { x: r.x + 20.0, w: tw, ..line }, &bold);
    if row.draw_words(p, r, bold.color) {
        return;
    }
    let x = r.x + 20.0 + tw + 7.0;
    p.text(&e.title, RectF { x, w: r.x + r.w - x, ..line }, &TextStyle { weight: 400, ellipsis: true, ..bold });
}

// C01: split before drawing. Rows and their controls are clipped to the
// same viewport, so even a tall reminder cannot run into the preview.
fn reminder_viewport(area: RectF, total: f32) -> (RectF, Option<RectF>) {
    let area = RectF { h: area.h.max(0.0), ..area };
    if total <= area.h || area.h < ROW_H + MORE_H {
        return (area, None);
    }
    let height = area.h - MORE_H;
    (RectF { h: height, ..area }, Some(RectF { y: area.y + height, h: MORE_H, ..area }))
}

fn clip_reminder_hit(rect: RectF, view: RectF) -> Option<RectF> {
    let y = rect.y.max(view.y);
    let h = (rect.y + rect.h).min(view.y + view.h) - y;
    (h > 0.0).then_some(RectF { y, h, ..rect })
}

/// A reminder in the day's list: on one line, or its words below the time.
const REMOVE_W: f32 = 24.0;
const EVENT_SPARE: f32 = 2.0;

struct Row {
    h: f32,
    lines: Option<IDWriteTextLayout>,
}

impl Row {
    fn time(one: &Reminder) -> String {
        time_of(one.at.rem_euclid(DAY_MIN) as u16)
    }

    fn style(p: &Painter, one: &Reminder) -> TextStyle {
        TextStyle { size: 12.0, weight: 600, color: if one.said { p.theme.subtext } else { p.theme.text }, ..TextStyle::default() }
    }

    /// `spare` is what is kept free at the end of the first line.
    fn fit(p: &Painter, when: &str, words: &str, w: f32, spare: f32, bold: &TextStyle) -> Row {
        let soft = TextStyle { weight: 400, ..*bold };
        let used = p.text_width(when, bold) + p.text_width(words, &soft);
        let lines = (used + 28.0 + spare > w).then(|| p.lines(words, w - 24.0, &soft)).flatten();
        let mut m = DWRITE_TEXT_METRICS::default();
        match lines {
            Some(l) if unsafe { l.GetMetrics(&mut m) }.is_ok() => Row { h: ROW_H + m.height.min(WORDS_MOST) + 1.0, lines: Some(l) },
            _ => Row { h: ROW_H, lines: None },
        }
    }

    fn draw(&self, p: &mut Painter, r: RectF, one: &Reminder) {
        let theme = p.theme.clone();
        let line = RectF { h: ROW_H, ..r };
        let (glyph, color) = if one.said { (GLYPH_DONE, theme.subtext) } else { (GLYPH_BELL, theme.accent) };
        p.icon(glyph, RectF { w: 14.0, ..line }, 11.0, color);
        let (time, at) = (Self::style(p, one), Self::time(one));
        let tw = p.text_width(&at, &time).ceil() + 1.0;
        p.text(&at, RectF { x: r.x + 20.0, w: tw, ..line }, &time);
        if !self.draw_words(p, r, time.color) {
            let x = r.x + 20.0 + tw + 7.0;
            p.text(&one.what, RectF { x, w: r.x + r.w - REMOVE_W - x, ..line }, &TextStyle { weight: 400, ..time });
        }
    }

    /// The words below the time; false when they go beside it.
    fn draw_words(&self, p: &mut Painter, r: RectF, color: Rgba) -> bool {
        let Some(l) = &self.lines else { return false };
        p.push_clip(RectF { y: r.y + ROW_H - 4.0, h: r.h - ROW_H + 3.0, ..r });
        p.draw_lines(l, r.x + 20.0, r.y + ROW_H - 4.0, color);
        p.pop_clip();
        true
    }
}

/// Black or white, whichever reads better on the accent.
fn on_accent(c: Rgba) -> Rgba {
    let light = 0.299 * f32::from(c.0) + 0.587 * f32::from(c.1) + 0.114 * f32::from(c.2);
    if light > 140.0 { Rgba(0x10, 0x10, 0x12, 0xFF) } else { Rgba(0xFF, 0xFF, 0xFF, 0xFF) }
}

impl Panel for CalendarPanel {
    fn id(&self) -> PanelId {
        PanelId::Calendar
    }

    fn on_open(&mut self, _ctx: &mut Ctx) {
        self.week_starts = week_start();
        self.wheel = 0;
        self.go_to(Day::today());
        self.reminders.see();
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.field.release();
        self.reminders.see();
        self.undo.take();
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let today = Day::today();
        let left = RectF { w: DAY_W, ..area };
        self.day_area = left;
        let write = RectF { y: left.y + left.h - WRITE_H, h: WRITE_H, ..left };
        let list = RectF { y: left.y + DAY_H, h: left.h - DAY_H - WRITE_H - 6.0, ..left };
        let understood = self.understood(remind::now());
        let compact = list.h - 18.0 < ROW_H + MORE_H;
        let head_hint = if compact { understood.as_ref().map(|(words, good)| (words.as_str(), *good)) } else { None };
        self.draw_day(p, RectF { h: DAY_H, ..left }, today, head_hint);
        match understood {
            Some((words, good)) if !compact => {
                let h = 18.0;
                self.draw_reminders(p, RectF { h: list.h - h, ..list }, hits);
                let color = if good { p.theme.accent } else { p.theme.subtext };
                p.text(&words, RectF { x: list.x + 4.0, y: write.y - h - 3.0, w: list.w - 4.0, h }, &TextStyle { size: 11.5, weight: 600, color, ..TextStyle::default() });
            }
            _ => self.draw_reminders(p, list, hits),
        }
        self.undo.expire(crate::clipboard::panel::tick_ms());
        if self.undo.is_held() {
            undo::pill(p, list, tr("Reminder deleted"), Action::Cal(CalAction::Undo), hits);
        }
        self.draw_write(p, write, hits);
        let right = RectF { x: area.x + DAY_W + GAP, w: area.w - DAY_W - GAP, ..area };
        self.draw_head(p, RectF { h: HEAD_H, ..right }, today, hits);
        self.draw_month(p, RectF { y: right.y + HEAD_H + 2.0, h: right.h - HEAD_H - 2.0, ..right }, today, hits);
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Cal(a) = a else { return false };
        match a {
            CalAction::Move(by) => self.month = self.month.moved(*by),
            CalAction::Pick(d) => self.go_to(*d),
            CalAction::Today => self.go_to(Day::today()),
            CalAction::Write => self.field.focus(ctx.hwnd),
            CalAction::Remove(at, what) => {
                let gone = self.reminders.remove(*at, what).map(|r| vec![(0, r)]).unwrap_or_default();
                self.undo.hold(gone, crate::clipboard::panel::tick_ms());
            }
            CalAction::Undo => {
                for (_, r) in self.undo.take().unwrap_or_default() {
                    self.reminders.put_back(r);
                }
            }
        }
        true
    }

    fn on_event(&mut self, e: &AppEvent, _ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::ReminderDue => self.say_due(remind::now()),
            AppEvent::CalendarsChanged => true,
            AppEvent::EventSoon { what, at } => {
                self.popups.push(PopupKind::Reminder { what: what.clone(), when: when_text(*at, remind::now()) });
                true
            }
            _ => false,
        }
    }

    fn on_char(&mut self, c: char, _ctx: &mut Ctx) -> bool {
        if !self.field.active() {
            return false;
        }
        match c {
            '\r' => self.set_reminder(remind::now()),
            '\u{1b}' if self.field.text.is_empty() => self.field.release(),
            c => self.field.type_char(c),
        }
        true
    }

    fn holds_open(&self) -> bool {
        self.field.has_keyboard()
    }

    fn take_popups(&mut self) -> Vec<PopupKind> {
        std::mem::take(&mut self.popups)
    }

    /// One was said that the user may have missed.
    fn strip_indicator(&self) -> Option<StripIndicator> {
        self.reminders.unseen().then_some(StripIndicator { glyph: GLYPH_BELL, color: MISSED })
    }

    fn on_hover(&mut self, x: f32, y: f32) {
        self.over_day = self.day_area.contains(x, y);
    }

    fn tick_ms(&self) -> Option<u32> {
        Some(if self.undo.is_held() { UNDO_TICK_MS } else { TICK_MS })
    }

    /// One notch, one month; touchpads send notches in small pieces.
    fn on_wheel(&mut self, delta: i32) -> bool {
        if self.over_day {
            self.reveal = None;
            self.scroll -= delta as f32 * ROW_H / WHEEL_NOTCH as f32;
            return delta != 0;
        }
        self.wheel += delta;
        let notches = self.wheel / WHEEL_NOTCH;
        self.wheel -= notches * WHEEL_NOTCH;
        self.month = self.month.moved(-notches);
        notches != 0
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_long_event_title_goes_on_below_its_time() {
        let e = |title: &str| Item::Event(Rgba(0, 0, 0, 0xFF), Event { title: title.into(), start: 600, end: 660, all_day: false });
        let mut heights = Vec::new();
        crate::ui::painter::shot::take("event-rows", 196, 60, |p| {
            heights = ["Stand-up", "Assignment 2: compare two sorting algorithms"].map(|t| e(t).row(p, DAY_W, Day::from_number(0)).h).to_vec();
        });
        assert_eq!(heights[0], ROW_H);
        assert!(heights[1] > ROW_H + 20.0, "{heights:?}");
    }

    use super::*;

    #[test]
    fn an_event_says_when_it_is_on_the_day_shown() {
        let d = Day { year: 2026, month: 12, day: 10 };
        let midnight = d.number() * DAY_MIN;
        let ev = |start: i64, end: i64, all_day| Event { title: "".into(), start, end, all_day };
        assert_eq!(event_time(&ev(midnight, midnight + DAY_MIN, true), d), "All day");
        assert_eq!(event_time(&ev(midnight + 570, midnight + 600, false), d), time_of(570));
        assert_eq!(event_time(&ev(midnight - 60, midnight + 90, false), d), format!("Until {}", time_of(90)));
    }

    #[test]
    fn the_wheel_moves_whole_months_and_collects_small_steps() {
        let mut c = CalendarPanel::bare();
        c.month = Month { year: 2026, month: 12 };
        assert!(c.on_wheel(-120));
        assert_eq!(c.month, Month { year: 2027, month: 1 });
        assert!(!c.on_wheel(60));
        assert!(c.on_wheel(60));
        assert_eq!(c.month, Month { year: 2026, month: 12 });
    }

    #[test]
    fn picking_a_neighbouring_months_day_goes_there() {
        let mut c = CalendarPanel::bare();
        c.go_to(Day { year: 2027, month: 1, day: 2 });
        assert_eq!((c.month, c.picked.day), (Month { year: 2027, month: 1 }, 2));
    }

    #[test]
    fn a_reminder_goes_to_its_day_and_words_without_a_time_stay() {
        let now = 20_794 * DAY_MIN + 14 * 60;
        let mut c = CalendarPanel::bare();
        c.picked = Day::from_number(20_794);
        c.field.text = "call mum".into();
        c.set_reminder(now);
        assert_eq!(c.field.text, "call mum");
        c.field.text = "call mum tomorrow 6pm".into();
        c.set_reminder(now);
        assert_eq!((c.field.text.as_str(), c.picked.number()), ("", 20_795));
        assert_eq!(c.reminders.on(c.picked).len(), 1);
    }

    #[test]
    fn c01_compact_reminder_viewport_keeps_rows_actions_and_hint_separate() {
        let area = RectF { x: 28.0, y: 110.0, w: 196.0, h: 42.0 };
        let (view, hint) = reminder_viewport(area, 114.0);
        let hint = hint.unwrap();
        assert_eq!(view.y + view.h, hint.y);
        assert_eq!(hint.y + hint.h, area.y + area.h);
        let cut = clip_reminder_hit(RectF { y: hint.y - 4.0, h: ROW_H, ..area }, view).unwrap();
        assert_eq!(cut.h, 4.0);
        assert!(clip_reminder_hit(RectF { y: hint.y + 2.0, h: ROW_H, ..area }, view).is_none());
        assert!(reminder_viewport(RectF { h: 24.0, ..area }, ROW_H).1.is_none());
    }

    #[test]
    fn numbers_stay_readable_on_any_accent() {
        assert_eq!(on_accent(Rgba(0x2B, 0xE4, 0xEA, 0xFF)).0, 0x10);
        assert_eq!(on_accent(Rgba(0x10, 0x20, 0x90, 0xFF)).0, 0xFF);
    }

    /// Its other looks: typing with a full day, and an empty day.
    #[test]
    #[ignore = "pictures to look at"]
    fn look_calendar() {
        let small = std::env::var("NP_WIDTH").is_ok_and(|w| w == "520");
        let mut c = CalendarPanel::bare();
        let today = Day::today().number() * DAY_MIN;
        c.reminders.add("Ask the landlord about the broken window in the kitchen", today + 2 * DAY_MIN + 600);
        if small {
            c.picked = Day::from_number(Day::today().number() + 2);
            c.field = Field::typed("");
        } else {
            for (i, what) in ["Stretch", "Ask the landlord about the broken window", "Water the plants", "Call Mum", "Read", "Sleep"].iter().enumerate() {
                c.reminders.add(what, today + i as i64 * 60);
            }
            c.reminders.take_due(today + 100);
            c.field = Field::typed("ask about the broken window in the kitchen tomorrow at 18:30");
        }
        crate::ui::painter::shot::tab(PanelId::Calendar, |p, area, hits| c.draw(p, area, hits));
    }

    #[test]
    #[ignore = "pictures to look at"]
    fn look_calendar_with_events() {
        let mut c = CalendarPanel::bare();
        let today = Day::today().number() * DAY_MIN;
        c.reminders.add("Call Mum", today + 18 * 60);
        let ev = |title: &str, start: i64, len: i64, all_day| Event { title: title.into(), start, end: start + len, all_day };
        feeds::pretend(
            &["Work", "Todoist"],
            vec![
                (0, ev("Stand-up", today + 9 * 60 + 30, 15, false)),
                (0, ev("Design review with the whole team", today + 14 * 60, 60, false)),
                (1, ev("Pay rent", today, DAY_MIN, true)),
                (0, ev("Sync", today + 3 * DAY_MIN + 600, 30, false)),
                (1, ev("Groceries", today + 3 * DAY_MIN, DAY_MIN, true)),
            ],
        );
        crate::ui::painter::shot::tab_as("tab-calendar-events", PanelId::Calendar, |p, area, hits| c.draw(p, area, hits));
    }

    /// A reminder being typed, letter by letter, and then set.
    #[test]
    #[ignore = "for scripts/film.py"]
    fn film_calendar() {
        use crate::ui::painter::shot;
        let text = "call mum tomorrow 6pm";
        let mut c = CalendarPanel::bare();
        for i in 0..=text.len() {
            c.field = Field::typed(&text[..i]);
            shot::tab_as(&format!("film-calendar-{i:03}"), PanelId::Calendar, |p, area, hits| c.draw(p, area, hits));
        }
        c.set_reminder(remind::now());
        shot::tab_as(&format!("film-calendar-{:03}", text.len() + 1), PanelId::Calendar, |p, area, hits| c.draw(p, area, hits));
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_calendar() {
        let mut c = CalendarPanel::bare();
        let today = Day::today().number() * DAY_MIN;
        for (what, day, hour) in [("Water the plants", 0, 19), ("Call Mum", 0, 21), ("Dentist", 3, 10), ("Hand in the report", 8, 9), ("Film night", 12, 20)] {
            c.reminders.add(what, today + day * DAY_MIN + hour * 60);
        }
        crate::ui::painter::shot::tab(PanelId::Calendar, |p, area, hits| c.draw(p, area, hits));
    }

    #[test]
    #[ignore = "pictures to look at"]
    fn picture_undo_calendar() {
        let mut c = CalendarPanel::bare();
        let today = Day::today().number() * DAY_MIN;
        c.reminders.add("Water the plants", today + 19 * 60);
        c.reminders.add("Call Mum", today + 21 * 60);
        let gone = c.reminders.remove(today + 21 * 60, "Call Mum").unwrap();
        c.undo.hold(vec![(0, gone)], crate::clipboard::panel::tick_ms());
        crate::ui::painter::shot::tab_as("undo-calendar", PanelId::Calendar, |p, area, hits| c.draw(p, area, hits));
    }
}
