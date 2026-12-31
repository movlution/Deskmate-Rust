//! The Calendar tab: the picked day and its reminders at the left, its month
//! at the right.

use crate::i18n::{tr, trf};
use windows::Win32::Graphics::DirectWrite::{DWRITE_TEXT_METRICS, IDWriteTextLayout};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::UI::WindowsAndMessaging::MB_ICONINFORMATION;

use crate::time::date::{Day, Month, distance};
use super::feeds;
use super::ics::Event;
use super::marks::{DayMarks, run_rects};
use super::remind::{self, AddManyError, Reminder, Reminders, when_text};
use super::words::{self, DAY_MIN, MarkedWhy, Why};
use crate::config::{Rgba, data_dir};
use crate::events::{AppEvent, EventSender};
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId, StripIndicator};
use crate::popups::PopupKind;
use crate::platform::clock::{self, clock_text, time_of};
use crate::ui::field::Field;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};
use crate::ui::undo::{self, UNDO_TICK_MS, Undo};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RIGHT, VK_UP};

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
const GLYPH_CAL: char = '\u{E787}';
const GLYPH_DONE: char = '\u{E73E}';
const GLYPH_REMOVE: char = '\u{E711}';
const GLYPH_ADD: char = '\u{E710}';
const GLYPH_BACK: char = '\u{E76B}';
const GLYPH_ON: char = '\u{E76C}';

const NOTICE_MS: u64 = 3200;
const NOTICE_TICK_MS: u32 = 250;
const DANGER: Rgba = Rgba(0xFF, 0x6B, 0x62, 0xFF);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DesktopAddError {
    NoTime,
    NoTitle,
    Past,
    Full,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CalAction {
    /// Months forward (or back).
    Move(i32),
    Pick(Day),
    Today,
    ClearMarks,
    /// Into the box for a new reminder or event.
    Write,
    /// Submit the typed reminder or marked-dates event.
    Submit,
    /// The one at this time, with these words.
    Remove(i64, String),
    /// Puts back the one just removed.
    Undo,
}

pub struct CalendarPanel {
    month: Month,
    marks: DayMarks,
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
    created_notice: Option<(String, u64)>,
    create_error: Option<(String, u64)>,
    pending_handoff: Option<(Vec<Day>, Day)>,
    handoff_focused: bool,
}

impl CalendarPanel {
    /// Without reminders.
    fn bare() -> Self {
        let today = clock::today();
        CalendarPanel {
            month: Month::of(today),
            marks: DayMarks::new(today),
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
            created_notice: None,
            create_error: None,
            pending_handoff: None,
            handoff_focused: false,
        }
    }

    /// They are waited for from the start, whether the tab is opened or not.
    pub fn new(tx: &EventSender) -> Self {
        feeds::start(tx.clone());
        CalendarPanel { reminders: Reminders::load(data_dir().join("reminders.json"), Some(tx.clone())), ..Self::bare() }
    }

    /// Stores marked dates from a Dock flyout until `on_open` or immediate consumption.
    pub(crate) fn queue_handoff(&mut self, days: Vec<Day>, picked: Day) {
        self.pending_handoff = Some((days, picked));
    }

    /// Applies any queued Dock handoff and focuses the event input field.
    pub(crate) fn consume_handoff(&mut self, hwnd: HWND) -> bool {
        let Some((days, picked)) = self.pending_handoff.take() else { return false };
        self.marks.set_from_handoff(days, picked);
        self.month = Month::of(picked);
        self.scroll = 0.0;
        self.reveal = Some(0);
        self.created_notice = None;
        self.create_error = None;
        self.field.focus(hwnd);
        self.handoff_focused = true;
        true
    }

    pub(crate) fn take_handoff_focus(&mut self) -> bool {
        std::mem::take(&mut self.handoff_focused)
    }

    /// Enter or Submit: creates the reminder/event across marked dates (or the
    /// single picked day) and navigates to the created day.
    fn set_reminder(&mut self, now: i64) {
        self.create_error = None;
        let now_tick = crate::time::tick_ms();
        if !self.marks.is_empty() {
            let days = self.marks.days();
            let Ok(plan) = words::plan_for_days(&self.field.text, &days, now) else { return };
            let entries: Vec<(String, i64, bool)> = plan.entries.iter().map(|&(_, at, all_day)| (plan.what.clone(), at, all_day)).collect();
            match self.reminders.add_many(&entries) {
                Ok(_) => {
                    self.field.text.clear();
                    let first_day = plan.entries[0].0;
                    let count = plan.entries.len();
                    self.marks.reset(first_day);
                    self.go_to(first_day);
                    let mine = self
                        .reminders
                        .on(first_day)
                        .iter()
                        .position(|r| r.what == plan.what && r.all_day == plan.all_day)
                        .unwrap_or(0);
                    self.reveal = Some(feeds::on(first_day).len() + mine);
                    let msg = if count == 1 { tr("Event added").into() } else { trf("Added to {} days", &[&count]) };
                    self.created_notice = Some((msg, now_tick + NOTICE_MS));
                }
                Err(AddManyError::Full(room)) => {
                    let msg = if room == 0 { tr("Calendar is full").into() } else { trf("Only {} free slots left", &[&room]) };
                    self.create_error = Some((msg, now_tick + NOTICE_MS));
                }
            }
            return;
        }
        let Ok((what, at)) = words::read(&self.field.text, self.marks.picked(), now) else { return };
        if self.reminders.add(&what, at) {
            self.field.text.clear();
            let day = Day::from_number(at.div_euclid(DAY_MIN));
            self.marks.reset(day);
            self.go_to(day);
            let mine = self.reminders.on(day).iter().position(|r| r.at == at && r.what == what).unwrap_or(0);
            self.reveal = Some(feeds::on(day).len() + mine);
            self.created_notice = Some((tr("Event added").into(), now_tick + NOTICE_MS));
        } else {
            self.create_error = Some((tr("Calendar is full").into(), now_tick + NOTICE_MS));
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
        self.marks.set_picked(d);
        self.month = Month::of(d);
        self.sync_day_view(d);
    }

    fn sync_day_view(&mut self, d: Day) {
        // Those still to come are what matters (events come first).
        let events = feeds::on(d).len();
        self.scroll = 0.0;
        self.reveal = Some(if events > 0 { 0 } else { self.reminders.on(d).iter().position(|r| !r.said).unwrap_or(0) });
    }

    fn expire_notices(&mut self, now_tick: u64) {
        if self.created_notice.as_ref().is_some_and(|(_, until)| now_tick >= *until) {
            self.created_notice = None;
        }
        if self.create_error.as_ref().is_some_and(|(_, until)| now_tick >= *until) {
            self.create_error = None;
        }
    }

    fn draw_day(&self, p: &mut Painter, r: RectF, today: Day, preview: Option<(&str, bool, bool)>, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let d = self.marks.picked();
        let line = |size: f32, weight: u16, color: Rgba| TextStyle { size, weight, color, ..TextStyle::default() };
        let number = line(50.0, 600, theme.text);
        let nw = p.text_width(&d.day.to_string(), &number).ceil() + 2.0;
        p.text(&d.day.to_string(), RectF { y: r.y - 4.0, w: nw, ..r }, &number);
        let side = RectF { x: r.x + nw + 10.0, w: r.w - nw - 10.0, ..r };
        p.text(&clock::format_day(d, "dddd"), RectF { h: 20.0, ..side }, &line(14.5, 600, theme.accent));
        p.text(&format!("{}  ·  {}", distance(d, today), trf("W{}", &[&d.week()])), RectF { y: r.y + 19.0, h: 17.0, ..side }, &line(12.0, 400, theme.subtext));
        let clock = RectF { y: r.y + 35.0, h: 19.0, ..side };
        if let Some((words, good, is_err)) = preview {
            let color = if is_err { DANGER } else if good { theme.accent } else { theme.subtext };
            p.text(words, clock, &TextStyle { ellipsis: true, ..line(10.0, 600, color) });
        } else if !self.marks.is_empty() {
            let lbl = self.marks.count_label();
            let st = TextStyle { size: 10.5, weight: 600, color: theme.text, ellipsis: true, ..TextStyle::default() };
            let pw = (p.text_width(&lbl, &st).ceil() + 26.0).clamp(64.0, side.w);
            let pill = RectF { x: clock.x, y: clock.y + 1.0, w: pw, h: 18.0 };
            p.round_rect(pill, pill.h / 2.0, Rgba(theme.accent.0, theme.accent.1, theme.accent.2, 0x26));
            p.round_rect_stroke(pill, pill.h / 2.0, 1.0, Rgba(theme.accent.0, theme.accent.1, theme.accent.2, 0x80));
            p.text(&lbl, RectF { x: pill.x + 8.0, w: (pill.w - 24.0).max(0.0), ..pill }, &st);
            p.icon(GLYPH_REMOVE, RectF { x: pill.x + pill.w - 18.0, w: 18.0, ..pill }, 8.0, theme.subtext);
            hits.push(HitRegion { rect: pill, action: Action::Cal(CalAction::ClearMarks), drag: false });
        } else {
            p.text(&clock_text().0, clock, &line(13.5, 600, theme.text));
        }
    }

    fn draw_reminders(&mut self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let picked = self.marks.picked();
        let of_day = self.reminders.on(picked);
        let events = feeds::on(picked);
        if of_day.is_empty() && events.is_empty() {
            if !self.marks.is_empty() {
                let sum = self.marks.summary();
                p.text(&sum, RectF { h: 20.0, ..r }, &TextStyle { size: 12.0, weight: 600, color: theme.text, ellipsis: true, ..TextStyle::default() });
                p.text(
                    tr("Type event below to add"),
                    RectF { y: r.y + 21.0, h: 17.0, ..r },
                    &TextStyle { size: 11.5, color: theme.subtext, ellipsis: true, ..TextStyle::default() },
                );
                if !self.field.active() && r.h >= 68.0 {
                    let lbl = tr("Create event");
                    let st = TextStyle { size: 11.5, weight: 600, color: theme.accent, ..TextStyle::default() };
                    let bw = (p.text_width(lbl, &st).ceil() + 30.0).min(r.w);
                    let btn = RectF { x: r.x, y: r.y + 44.0, w: bw, h: 24.0 };
                    p.round_rect(btn, btn.h / 2.0, Rgba(theme.accent.0, theme.accent.1, theme.accent.2, 0x20));
                    p.round_rect_stroke(btn, btn.h / 2.0, 1.0, Rgba(theme.accent.0, theme.accent.1, theme.accent.2, 0x70));
                    p.icon(GLYPH_ADD, RectF { x: btn.x + 8.0, w: 12.0, ..btn }, 9.5, theme.accent);
                    p.text(lbl, RectF { x: btn.x + 22.0, w: (btn.w - 28.0).max(0.0), ..btn }, &st);
                    hits.push(HitRegion { rect: btn, action: Action::Cal(CalAction::Write), drag: false });
                }
                return;
            }
            let st = TextStyle { size: 12.0, color: theme.subtext, ..TextStyle::default() };
            let next = self.reminders.next().next().map(|n| (remind::when_label(n, remind::now()), n.what.clone()));
            p.text(tr("Nothing on this day"), RectF { h: 20.0, ..r }, &st);
            if let Some((when, what)) = next {
                p.text(&trf("Next: {}", &[&when]), RectF { y: r.y + 28.0, h: 17.0, ..r }, &TextStyle { weight: 600, ..st });
                p.text(&what, RectF { y: r.y + 45.0, h: 18.0, ..r }, &TextStyle { color: theme.text, ..st });
            }
            return;
        }
        let mut items: Vec<Item> = events.into_iter().map(|(c, e)| Item::Event(c, e)).chain(of_day.iter().map(|one| Item::Mine(one))).collect();
        items.sort_by_key(Item::order);
        let rows: Vec<Row> = items.iter().map(|i| i.row(p, r.w, picked)).collect();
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
                Item::Event(colour, e) => draw_event(p, at, *colour, e, picked, row),
            }
        }
        p.pop_clip();
        if let Some(hint) = hint {
            let hidden = items.len().saturating_sub(fully_visible);
            let st = TextStyle { size: 11.0, color: theme.subtext, ..TextStyle::default() };
            p.text(&trf("{} more, scroll here", &[&hidden]), RectF { x: hint.x + 20.0, w: hint.w - 20.0, ..hint }, &st);
        }
    }

    fn can_submit(&self, now: i64) -> bool {
        if self.field.text.trim().is_empty() {
            return false;
        }
        if !self.marks.is_empty() {
            words::plan_for_days(&self.field.text, &self.marks.days(), now).is_ok()
        } else {
            words::read(&self.field.text, self.marks.picked(), now).is_ok()
        }
    }

    /// The box for a new one, and above it what is understood so far.
    fn draw_write(&self, p: &mut Painter, r: RectF, can_submit: bool, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        p.round_rect(r, r.h / 2.0, Rgba(theme.text.0, theme.text.1, theme.text.2, if self.field.active() { 0x2A } else { 0x17 }));
        if !self.marks.is_empty() {
            p.round_rect_stroke(r, r.h / 2.0, 1.0, Rgba(theme.accent.0, theme.accent.1, theme.accent.2, if self.field.active() { 0xB8 } else { 0x70 }));
        }
        p.icon(GLYPH_ADD, RectF { x: r.x + 10.0, w: 14.0, ..r }, 10.0, theme.accent);
        let hint = if self.marks.is_empty() { "call mum 6pm" } else { tr("Add event, e.g. 9am") };
        let submit_reserve = if can_submit { 24.0 } else { 0.0 };
        self.field.draw(p, RectF { x: r.x + 31.0, w: (r.w - 43.0 - submit_reserve).max(0.0), ..r }, hint, 12.5);
        hits.push(HitRegion { rect: r, action: Action::Cal(CalAction::Write), drag: false });
        if can_submit {
            let btn = RectF { x: r.x + r.w - 26.0, y: r.y + 3.0, w: 23.0, h: r.h - 6.0 };
            p.round_rect(btn, btn.h / 2.0, theme.accent);
            p.icon(GLYPH_DONE, btn, 10.0, on_accent(theme.accent));
            hits.push(HitRegion { rect: btn, action: Action::Cal(CalAction::Submit), drag: false });
        }
    }

    /// Returns `(message, is_good, is_error)` for the live line above `write`.
    fn understood(&self, now: i64) -> Option<(String, bool, bool)> {
        if let Some((err, until)) = &self.create_error
            && crate::time::tick_ms() < *until
        {
            return Some((err.clone(), false, true));
        }
        if self.field.active() && !self.field.text.trim().is_empty() {
            if !self.marks.is_empty() {
                return Some(match words::plan_for_days(&self.field.text, &self.marks.days(), now) {
                    Ok(plan) => (remind::plan_preview(&plan, now), true, false),
                    Err(MarkedWhy::Empty) => return None,
                    Err(MarkedWhy::NoTitle) => (tr("Type an event title").into(), false, false),
                    Err(MarkedWhy::NoTime) => (tr("Add a time, like 6pm or tomorrow").into(), false, false),
                    Err(MarkedWhy::Past) => (tr("That time is over").into(), false, false),
                });
            }
            return Some(match words::read(&self.field.text, self.marks.picked(), now) {
                Ok((_, at)) => (format!("{}  ·  Enter", when_text(at, now)), true, false),
                Err(Why::NoTime) => (tr("Add a time, like 6pm or tomorrow").into(), false, false),
                Err(Why::Past) => (tr("That time is over").into(), false, false),
            });
        }
        if let Some((msg, until)) = &self.created_notice
            && crate::time::tick_ms() < *until
        {
            return Some((format!("\u{2713}  {msg}"), true, false));
        }
        None
    }

    fn draw_head(&self, p: &mut Painter, r: RectF, today: Day, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let title = TextStyle { size: 14.0, weight: 600, color: theme.text, ..TextStyle::default() };
        p.text(&clock::format_day(self.month.first(), "MMMM yyyy"), RectF { x: r.x + 12.0, w: r.w - 150.0, ..r }, &title);
        let on = RectF { x: r.x + r.w - BUTTON, w: BUTTON, ..r };
        let back = RectF { x: on.x - BUTTON, ..on };
        for (cell, glyph, by) in [(back, GLYPH_BACK, -1), (on, GLYPH_ON, 1)] {
            p.icon(glyph, cell, 11.0, theme.text);
            hits.push(HitRegion { rect: cell, action: Action::Cal(CalAction::Move(by)), drag: false });
        }
        if self.month != Month::of(today) || self.marks.picked() != today || !self.marks.is_empty() {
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
            p.text(&clock::format_day(*d, "ddd"), RectF { x: r.x + i as f32 * cw, y: r.y, w: cw, h: NAMES_H }, &name);
        }
        let grid_body = RectF { y: r.y + NAMES_H, h: (r.h - NAMES_H).max(0.0), ..r };
        for run in run_rects(&days, &self.marks, grid_body, (MARK, MARK)) {
            p.round_rect(run, MARK / 2.0, Rgba(theme.accent.0, theme.accent.1, theme.accent.2, 0x36));
            p.round_rect_stroke(run, MARK / 2.0, 1.2, Rgba(theme.accent.0, theme.accent.1, theme.accent.2, 0xCC));
        }
        let picked = self.marks.picked();
        for (i, d) in days.iter().enumerate() {
            let cell = RectF { x: r.x + (i % 7) as f32 * cw, y: r.y + NAMES_H + (i / 7) as f32 * ch, w: cw, h: ch };
            let mark = RectF { x: cell.x + (cw - MARK) / 2.0, y: cell.y + (ch - MARK) / 2.0, w: MARK, h: MARK };
            let ours = Month::of(*d) == self.month;
            let marked = self.marks.is_marked(*d);
            let color = if *d == today {
                p.round_rect(mark, MARK / 2.0, theme.accent);
                if marked {
                    p.round_rect_stroke(mark.inset(1.5), (MARK - 3.0) / 2.0, 1.2, on_accent(theme.accent));
                }
                on_accent(theme.accent)
            } else {
                if *d == picked {
                    let fill = if marked {
                        Rgba(theme.accent.0, theme.accent.1, theme.accent.2, 0x45)
                    } else {
                        Rgba(theme.text.0, theme.text.1, theme.text.2, 0x2E)
                    };
                    p.round_rect(mark, MARK / 2.0, fill);
                }
                let dim = Rgba(theme.subtext.0, theme.subtext.1, theme.subtext.2, theme.subtext.3 / 2);
                if ours || marked { theme.text } else { dim }
            };
            let weight = if *d == today || *d == picked || marked { 700 } else { 400 };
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
    /// All-day events and all-day reminders first, then everything by time.
    fn order(&self) -> (bool, i64) {
        match self {
            Item::Event(_, e) => (!e.all_day, e.start),
            Item::Mine(r) => (!r.all_day, r.at),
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
        if one.all_day {
            tr("All day").into()
        } else {
            time_of(one.at.rem_euclid(DAY_MIN) as u16)
        }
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
        let (glyph, color) = if one.said {
            (GLYPH_DONE, theme.subtext)
        } else if one.all_day {
            (GLYPH_CAL, theme.accent)
        } else {
            (GLYPH_BELL, theme.accent)
        };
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

impl CalendarPanel {
    pub(crate) fn desktop_reminders(&self) -> Vec<Reminder> {
        self.reminders.all().to_vec()
    }

    pub(crate) fn desktop_add_reminder(&mut self, text: &str, picked: Day) -> Result<(Day, usize), DesktopAddError> {
        let now = remind::now();
        match words::read(text, picked, now) {
            Ok((what, at)) => {
                if self.reminders.add(&what, at) {
                    Ok((Day::from_number(at.div_euclid(DAY_MIN)), 1))
                } else {
                    Err(DesktopAddError::Full)
                }
            }
            Err(Why::NoTime) => Err(DesktopAddError::NoTime),
            Err(Why::Past) => Err(DesktopAddError::Past),
        }
    }

    pub(crate) fn desktop_add_for_days(&mut self, text: &str, days: &[Day]) -> Result<(Day, usize), DesktopAddError> {
        let now = remind::now();
        let plan = words::plan_for_days(text, days, now).map_err(|e| match e {
            MarkedWhy::Empty | MarkedWhy::NoTitle => DesktopAddError::NoTitle,
            MarkedWhy::NoTime => DesktopAddError::NoTime,
            MarkedWhy::Past => DesktopAddError::Past,
        })?;
        let entries: Vec<(String, i64, bool)> = plan.entries.iter().map(|&(_, at, all_day)| (plan.what.clone(), at, all_day)).collect();
        self.reminders.add_many(&entries).map_err(|_| DesktopAddError::Full)?;
        Ok((plan.entries[0].0, plan.entries.len()))
    }

    pub(crate) fn desktop_remove_reminder(&mut self, at: i64, what: &str) -> bool {
        self.reminders.remove(at, what).is_some()
    }

    fn open_with(&mut self, hwnd: HWND) {
        self.week_starts = clock::week_start();
        self.wheel = 0;
        let today = clock::today();
        self.reminders.expire_past_all_day(today);
        if !self.consume_handoff(hwnd) {
            self.marks.reset(today);
            self.go_to(today);
        }
        self.reminders.see();
    }

    fn handle_action(&mut self, a: &CalAction, shift: bool, ctrl: bool, hwnd: HWND) -> bool {
        match a {
            CalAction::Move(by) => self.month = self.month.moved(*by),
            CalAction::Pick(d) => {
                self.created_notice = None;
                self.create_error = None;
                self.marks.click(*d, shift, ctrl);
                if !shift && !ctrl {
                    self.month = Month::of(*d);
                }
                self.sync_day_view(self.marks.picked());
            }
            CalAction::Today => {
                self.created_notice = None;
                self.create_error = None;
                let t = clock::today();
                self.marks.reset(t);
                self.go_to(t);
            }
            CalAction::ClearMarks => {
                self.created_notice = None;
                self.create_error = None;
                self.marks.clear_marks();
            }
            CalAction::Write => {
                self.created_notice = None;
                self.create_error = None;
                self.field.focus(hwnd);
            }
            CalAction::Submit => self.set_reminder(remind::now()),
            CalAction::Remove(at, what) => {
                let gone = self.reminders.remove(*at, what).map(|r| vec![(0, r)]).unwrap_or_default();
                self.undo.hold(gone, crate::time::tick_ms());
            }
            CalAction::Undo => {
                for (_, r) in self.undo.take().unwrap_or_default() {
                    self.reminders.put_back(r);
                }
            }
        }
        true
    }

    fn handle_key(&mut self, key: VIRTUAL_KEY, shift: bool, ctrl: bool) -> bool {
        if self.field.active() {
            return false;
        }
        if key == VK_ESCAPE && !self.marks.is_empty() {
            self.marks.clear_marks();
            return true;
        }
        let delta = match key {
            VK_LEFT => -1,
            VK_RIGHT => 1,
            VK_UP => -7,
            VK_DOWN => 7,
            _ => return false,
        };
        self.created_notice = None;
        self.create_error = None;
        let d = self.marks.step_with_modifiers(delta, shift, ctrl);
        self.month = Month::of(d);
        self.sync_day_view(d);
        true
    }
}

impl Panel for CalendarPanel {
    fn id(&self) -> PanelId {
        PanelId::Calendar
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn accessibility_name(&self, action: &Action) -> Option<String> {
        let Action::Cal(CalAction::Pick(day)) = action else { return None };
        if self.marks.is_marked(*day) {
            Some(format!("{}, {}", clock::format_day(*day, "dddd, d MMMM yyyy"), tr("Marked")))
        } else {
            None
        }
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        self.open_with(ctx.hwnd);
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.field.release();
        self.reminders.see();
        self.undo.take();
        self.marks.clear_marks();
        self.created_notice = None;
        self.create_error = None;
        self.pending_handoff = None;
        self.handoff_focused = false;
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        self.expire_notices(crate::time::tick_ms());
        let today = clock::today();
        let left = RectF { w: DAY_W, ..area };
        self.day_area = left;
        let write = RectF { y: left.y + left.h - WRITE_H, h: WRITE_H, ..left };
        let list = RectF { y: left.y + DAY_H, h: left.h - DAY_H - WRITE_H - 6.0, ..left };
        let now = remind::now();
        let understood = self.understood(now);
        let can_submit = self.can_submit(now);
        let compact = list.h - 18.0 < ROW_H + MORE_H;
        let head_hint = if compact { understood.as_ref().map(|(words, good, is_err)| (words.as_str(), *good, *is_err)) } else { None };
        self.draw_day(p, RectF { h: DAY_H, ..left }, today, head_hint, hits);
        match understood {
            Some((words, good, is_err)) if !compact => {
                let h = 18.0;
                self.draw_reminders(p, RectF { h: list.h - h, ..list }, hits);
                let color = if is_err { DANGER } else if good { p.theme.accent } else { p.theme.subtext };
                p.text(&words, RectF { x: list.x + 4.0, y: write.y - h - 3.0, w: list.w - 4.0, h }, &TextStyle { size: 11.5, weight: 600, color, ..TextStyle::default() });
            }
            _ => self.draw_reminders(p, list, hits),
        }
        self.undo.expire(crate::time::tick_ms());
        if self.undo.is_held() {
            undo::pill(p, list, tr("Reminder deleted"), Action::Cal(CalAction::Undo), hits);
        }
        self.draw_write(p, write, can_submit, hits);
        let right = RectF { x: area.x + DAY_W + GAP, w: area.w - DAY_W - GAP, ..area };
        self.draw_head(p, RectF { h: HEAD_H, ..right }, today, hits);
        self.draw_month(p, RectF { y: right.y + HEAD_H + 2.0, h: right.h - HEAD_H - 2.0, ..right }, today, hits);
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        self.on_action_with_modifiers(a, false, false, ctx)
    }

    fn on_action_with_modifiers(&mut self, a: &Action, shift: bool, ctrl: bool, ctx: &mut Ctx) -> bool {
        let Action::Cal(a) = a else { return false };
        self.handle_action(a, shift, ctrl, ctx.hwnd)
    }

    fn on_key_with_modifiers(&mut self, key: VIRTUAL_KEY, shift: bool, ctrl: bool, _ctx: &mut Ctx) -> bool {
        self.handle_key(key, shift, ctrl)
    }

    fn on_event(&mut self, e: &AppEvent, _ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::ReminderDue => self.say_due(remind::now()),
            AppEvent::CalendarsChanged | AppEvent::ConfigChanged => true,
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
        self.create_error = None;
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
        Some(if self.undo.is_held() {
            UNDO_TICK_MS
        } else if self.created_notice.is_some() || self.create_error.is_some() {
            NOTICE_TICK_MS
        } else {
            TICK_MS
        })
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
        assert_eq!((c.month, c.marks.picked().day), (Month { year: 2027, month: 1 }, 2));
    }

    #[test]
    fn a_reminder_goes_to_its_day_and_words_without_a_time_stay() {
        let now = 20_794 * DAY_MIN + 14 * 60;
        let mut c = CalendarPanel::bare();
        c.marks.pick_plain(Day::from_number(20_794));
        c.field.text = "call mum".into();
        c.set_reminder(now);
        assert_eq!(c.field.text, "call mum");
        c.field.text = "call mum tomorrow 6pm".into();
        c.set_reminder(now);
        assert_eq!((c.field.text.as_str(), c.marks.picked().number()), ("", 20_795));
        assert_eq!(c.reminders.on(c.marks.picked()).len(), 1);
    }

    #[test]
    fn shift_and_ctrl_marking_creates_events_on_all_marked_dates() {
        let base = clock::today().number() + 2;
        let d0 = Day::from_number(base);
        let d1 = Day::from_number(base + 1);
        let d2 = Day::from_number(base + 2);
        let d4 = Day::from_number(base + 4);
        let d5 = Day::from_number(base + 5);
        let now = d0.number() * DAY_MIN + 9 * 60;
        let hwnd = HWND::default();

        let mut c = CalendarPanel::bare();
        c.month = Month::of(d0);
        // Shift range d0..=d2
        c.handle_action(&CalAction::Pick(d0), false, false, hwnd);
        c.handle_action(&CalAction::Pick(d2), true, false, hwnd);
        assert_eq!(c.marks.days(), [d0, d1, d2]);
        // Ctrl adds d4 without losing d0..=d2
        c.handle_action(&CalAction::Pick(d4), false, true, hwnd);
        assert_eq!(c.marks.days(), [d0, d1, d2, d4]);
        // Ctrl+Shift+Right additively extends from d4 to d5 without losing d0..=d2
        assert!(c.handle_key(VK_RIGHT, true, true));
        assert_eq!(c.marks.days(), [d0, d1, d2, d4, d5]);
        // Ctrl toggles d5 back off
        c.handle_action(&CalAction::Pick(d5), false, true, hwnd);
        assert_eq!(c.marks.days(), [d0, d1, d2, d4]);
        // Accessible name reflects marked state
        assert!(c.accessibility_name(&Action::Cal(CalAction::Pick(d4))).is_some_and(|n| n.contains("Marked")));
        assert!(c.accessibility_name(&Action::Cal(CalAction::Pick(Day::from_number(base + 8)))).is_none());

        // Drawing with marks exposes ClearMarks and Submit hits when text is ready
        c.field = Field::typed("Workshop");
        let mut hits = Vec::new();
        crate::ui::painter::shot::drawn(&crate::ui::painter::shot::device(), (520, 260), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
            c.draw(p, RectF { x: 16.0, y: 46.0, w: 464.0, h: 202.0 }, &mut hits);
        });
        assert!(hits.iter().any(|h| h.action == Action::Cal(CalAction::ClearMarks)));
        assert!(hits.iter().any(|h| h.action == Action::Cal(CalAction::Submit)));

        // Create all-day event across all 4 marked dates via Submit action
        assert!(c.handle_action(&CalAction::Submit, false, false, hwnd));
        assert!(c.field.text.is_empty());
        assert!(c.marks.is_empty());
        assert_eq!(c.marks.picked(), d0);
        for d in [d0, d1, d2, d4] {
            let items = c.reminders.on(d);
            assert_eq!(items.len(), 1, "{d:?}");
            assert_eq!(items[0].what, "Workshop");
            assert!(items[0].all_day);
        }

        // Ctrl-mark d1 and d4 and create timed event
        c.handle_action(&CalAction::Pick(d1), false, true, hwnd);
        c.handle_action(&CalAction::Pick(d4), false, true, hwnd);
        c.field.text = "Sync 10am".into();
        c.set_reminder(now);
        assert_eq!(c.reminders.on(d1).len(), 2);
        assert_eq!(c.reminders.on(d1)[1].at, d1.number() * DAY_MIN + 10 * 60);
        assert!(!c.reminders.on(d1)[1].all_day);
        assert_eq!(c.reminders.on(d4)[1].at, d4.number() * DAY_MIN + 10 * 60);

        // Escape clears marked dates when not typing
        c.handle_action(&CalAction::Pick(d1), false, true, hwnd);
        assert!(!c.marks.is_empty());
        c.field.let_go();
        assert!(c.handle_key(VK_ESCAPE, false, false));
        assert!(c.marks.is_empty());

        // Handoff from Dock flyout preserves marked dates and arms handoff_focused on open
        c.queue_handoff(vec![d1, d2], d2);
        c.open_with(hwnd);
        assert_eq!(c.marks.days(), [d1, d2]);
        assert_eq!(c.marks.picked(), d2);
        assert!(c.take_handoff_focus());
        assert!(!c.take_handoff_focus());
    }

    #[test]
    #[ignore = "pictures to look at"]
    fn look_calendar_marked() {
        let mut c = CalendarPanel::bare();
        let today = clock::today();
        let base = today.number() + 2;
        let days = [Day::from_number(base), Day::from_number(base + 1), Day::from_number(base + 2), Day::from_number(base + 5)];
        c.marks.set_from_handoff(days.to_vec(), days[3]);
        c.month = Month::of(days[0]);
        c.field = Field::typed("Team offsite");
        crate::ui::painter::shot::tab_as("tab-calendar-marked", PanelId::Calendar, |p, area, hits| c.draw(p, area, hits));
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
        let today = clock::today().number() * DAY_MIN;
        c.reminders.add("Ask the landlord about the broken window in the kitchen", today + 2 * DAY_MIN + 600);
        if small {
            c.marks.reset(Day::from_number(clock::today().number() + 2));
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
        let today = clock::today().number() * DAY_MIN;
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
        let today = clock::today().number() * DAY_MIN;
        for (what, day, hour) in [("Water the plants", 0, 19), ("Call Mum", 0, 21), ("Dentist", 3, 10), ("Hand in the report", 8, 9), ("Film night", 12, 20)] {
            c.reminders.add(what, today + day * DAY_MIN + hour * 60);
        }
        crate::ui::painter::shot::tab(PanelId::Calendar, |p, area, hits| c.draw(p, area, hits));
    }

    #[test]
    #[ignore = "pictures to look at"]
    fn picture_undo_calendar() {
        let mut c = CalendarPanel::bare();
        let today = clock::today().number() * DAY_MIN;
        c.reminders.add("Water the plants", today + 19 * 60);
        c.reminders.add("Call Mum", today + 21 * 60);
        let gone = c.reminders.remove(today + 21 * 60, "Call Mum").unwrap();
        c.undo.hold(vec![(0, gone)], crate::time::tick_ms());
        crate::ui::painter::shot::tab_as("undo-calendar", PanelId::Calendar, |p, area, hits| c.draw(p, area, hits));
    }

    #[test]
    #[ignore = "pictures to look at"]
    fn look_calendar_presets() {
        let mut c = CalendarPanel::bare();
        let may_1 = Day { year: 2026, month: 5, day: 1 };
        c.marks.reset(may_1);
        c.month = Month::of(may_1);
        feeds::pretend(&[], Vec::new());
        feeds::pretend_presets(true, true);
        crate::ui::painter::shot::tab_as("tab-calendar-presets", PanelId::Calendar, |p, area, hits| c.draw(p, area, hits));
        feeds::pretend_presets(false, false);
    }
}
