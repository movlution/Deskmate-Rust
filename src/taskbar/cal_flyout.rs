//! The dock's Windows 11-style Calendar & Clock flyout: live time with seconds,
//! full date, interactive month grid with event/reminder dots, selected day's
//! agenda, and Windows notifications.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::calendar::dates::{Day, Month, distance, week_start};
use crate::calendar::feeds;
use crate::calendar::ics::Event;
use crate::calendar::remind::{self, Reminder, when_text};
use crate::calendar::words::DAY_MIN;
use crate::clipboard::panel::relative_time;
use crate::config::{Rgba, Theme, data_dir};
use crate::kept;
use crate::layout::RectF;
use crate::notifications::store::{NotifItem, NotifKey};
use crate::taskbar::clock::{clock_text_seconds, long_date, time_of};
use crate::ui::painter::{Align, Painter, TextStyle};

pub const WIDTH: f32 = 324.0;
pub const HEIGHT: f32 = 414.0;
const PAD: f32 = 14.0;
const CLOCK_H: f32 = 52.0;
const HEAD_H: f32 = 28.0;
const NAMES_H: f32 = 18.0;
const GRID_H: f32 = 168.0;
const MARK: f32 = 24.0;
const SECTION_HEAD_H: f32 = 26.0;
const ROW_H: f32 = 24.0;
const NOTIF_ROW_H: f32 = 46.0;
const WHEEL_NOTCH: i32 = 120;
const WHEEL_SCROLL: f32 = 36.0;

const GLYPH_BACK: char = '\u{E76B}';
const GLYPH_ON: char = '\u{E76C}';
const GLYPH_BELL: char = '\u{EA8F}';
const GLYPH_DONE: char = '\u{E73E}';
const GLYPH_CLOSE: char = '\u{E711}';
const GLYPH_ADD: char = '\u{E710}';

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalTab {
    Agenda,
    Notifications,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CalFlyoutAction {
    MoveMonth(i32),
    PickDay(Day),
    Today,
    SwitchTab(CalTab),
    OpenCalendarTab,
    OpenNotif(NotifKey),
    DismissNotif(u32),
    ClearAllNotifs,
}

#[derive(Clone, Debug)]
pub struct CalHit {
    pub rect: RectF,
    pub hover: Option<RectF>,
    pub action: CalFlyoutAction,
}

pub struct CalState {
    pub month: Month,
    pub picked: Day,
    pub week_starts: u8,
    pub tab: CalTab,
    wheel: i32,
    pub scroll: f32,
    reminders: Vec<Reminder>,
    pub notifications: Vec<NotifItem>,
    calendar_area: RectF,
    pub hits: Vec<CalHit>,
    pressed: Option<CalFlyoutAction>,
}

fn fade(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

fn on_accent(c: Rgba) -> Rgba {
    let light = 0.299 * f32::from(c.0) + 0.587 * f32::from(c.1) + 0.114 * f32::from(c.2);
    if light > 140.0 { Rgba(0x10, 0x10, 0x12, 0xFF) } else { Rgba(0xFF, 0xFF, 0xFF, 0xFF) }
}

fn now_unix_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn event_time(e: &Event, day: Day) -> String {
    let midnight = day.number() * DAY_MIN;
    match () {
        _ if e.all_day => "All day".into(),
        _ if e.start < midnight => format!("Until {}", time_of((e.end - midnight).clamp(0, DAY_MIN - 1) as u16)),
        _ => time_of((e.start - midnight) as u16),
    }
}

pub fn day_heading(picked: Day, today: Day) -> String {
    if (picked.number() - today.number()).abs() <= 1 { distance(picked, today) } else { picked.text("ddd, d MMM") }
}

impl CalState {
    pub fn open(notifications: Vec<NotifItem>) -> Self {
        let today = Day::today();
        let reminders = kept::load::<Vec<Reminder>>(&data_dir().join("reminders.json"));
        CalState {
            month: Month::of(today),
            picked: today,
            week_starts: week_start(),
            tab: CalTab::Agenda,
            wheel: 0,
            scroll: 0.0,
            reminders,
            notifications,
            calendar_area: RectF::default(),
            hits: Vec::new(),
            pressed: None,
        }
    }

    pub fn reload_reminders(&mut self) {
        self.reminders = kept::load::<Vec<Reminder>>(&data_dir().join("reminders.json"));
    }

    pub fn set_notifications(&mut self, all: Vec<NotifItem>) {
        self.notifications = all;
        if self.notifications.is_empty() {
            self.tab = CalTab::Agenda;
        }
    }

    pub fn hit_at(&self, x: f32, y: f32) -> Option<&CalHit> {
        self.hits.iter().rev().find(|h| h.rect.contains(x, y))
    }

    pub fn press(&mut self, x: f32, y: f32) {
        self.pressed = self.hit_at(x, y).map(|h| h.action.clone());
    }
    pub fn cancel_press(&mut self) { self.pressed = None; }
    pub fn release(&mut self, x: f32, y: f32) -> Option<CalFlyoutAction> {
        let pressed = self.pressed.take()?;
        self.hit_at(x, y).filter(|h| h.action == pressed).map(|h| h.action.clone())
    }
    pub fn on_wheel(&mut self, x: f32, y: f32, delta: i32) -> bool {
        self.cancel_press();
        if self.calendar_area.contains(x, y) {
            self.wheel += delta;
            let notches = self.wheel / WHEEL_NOTCH;
            self.wheel -= notches * WHEEL_NOTCH;
            if notches != 0 {
                self.month = self.month.moved(-notches);
                return true;
            }
            return false;
        }
        self.scroll = (self.scroll - delta as f32 / 120.0 * WHEEL_SCROLL).max(0.0);
        true
    }

    pub fn click(&mut self, a: &CalFlyoutAction) -> bool {
        match a {
            CalFlyoutAction::MoveMonth(by) => {
                self.month = self.month.moved(*by);
                true
            }
            CalFlyoutAction::PickDay(d) => {
                self.picked = *d;
                self.month = Month::of(*d);
                self.scroll = 0.0;
                self.tab = CalTab::Agenda;
                true
            }
            CalFlyoutAction::Today => {
                let t = Day::today();
                self.picked = t;
                self.month = Month::of(t);
                self.scroll = 0.0;
                true
            }
            CalFlyoutAction::SwitchTab(t) => {
                self.tab = *t;
                self.scroll = 0.0;
                true
            }
            CalFlyoutAction::DismissNotif(id) => {
                self.notifications.retain(|n| n.id != *id);
                if self.notifications.is_empty() {
                    self.tab = CalTab::Agenda;
                }
                true
            }
            CalFlyoutAction::ClearAllNotifs => {
                self.notifications.clear();
                self.tab = CalTab::Agenda;
                true
            }
            CalFlyoutAction::OpenCalendarTab | CalFlyoutAction::OpenNotif(_) => false,
        }
    }

    pub fn draw(&mut self, p: &mut Painter) {
        self.hits.clear();
        let theme = p.theme.clone();
        let today = Day::today();
        let inner = RectF { x: PAD, y: PAD, w: WIDTH - 2.0 * PAD, h: HEIGHT - 2.0 * PAD };

        // Live Clock + Full Date
        let time = clock_text_seconds();
        p.text(&time, RectF { h: 28.0, ..inner }, &TextStyle { size: 22.0, weight: 600, color: theme.text, mono: true, ..TextStyle::default() });
        p.text(&long_date(), RectF { y: inner.y + 29.0, h: 18.0, ..inner }, &TextStyle { size: 12.5, color: theme.subtext, ..TextStyle::default() });

        let mut y = inner.y + CLOCK_H;
        p.round_rect(RectF { x: inner.x, y, w: inner.w, h: 1.0 }, 0.5, fade(theme.subtext, 0x35));
        y += 8.0;

        // Month Header
        let head = RectF { x: inner.x, y, w: inner.w, h: HEAD_H };
        p.text(&self.month.first().text("MMMM yyyy"), RectF { w: inner.w - 120.0, ..head }, &TextStyle { size: 13.5, weight: 600, color: theme.text, ..TextStyle::default() });
        let next_btn = RectF { x: head.x + head.w - 26.0, y: head.y + 1.0, w: 26.0, h: 26.0 };
        let prev_btn = RectF { x: next_btn.x - 28.0, ..next_btn };
        for (r, g, by) in [(prev_btn, GLYPH_BACK, -1), (next_btn, GLYPH_ON, 1)] {
            p.icon(g, r, 10.5, theme.text);
            self.hits.push(CalHit { rect: r, hover: Some(r), action: CalFlyoutAction::MoveMonth(by) });
        }
        if self.month != Month::of(today) || self.picked != today {
            let b = RectF { x: prev_btn.x - 58.0, y: head.y + 3.0, w: 52.0, h: 22.0 };
            p.round_rect(b, 11.0, fade(theme.text, 0x1A));
            p.text("Today", b, &TextStyle { size: 11.5, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() });
            self.hits.push(CalHit { rect: b, hover: Some(b), action: CalFlyoutAction::Today });
        }
        y += HEAD_H + 4.0;

        // Month Grid
        let cal = RectF { x: inner.x, y, w: inner.w, h: NAMES_H + GRID_H };
        self.calendar_area = cal;
        self.draw_month(p, cal, today, &theme);
        y += NAMES_H + GRID_H + 8.0;

        p.round_rect(RectF { x: inner.x, y, w: inner.w, h: 1.0 }, 0.5, fade(theme.subtext, 0x35));
        y += 6.0;

        // Bottom Section Header (Agenda / Notifications)
        let sec = RectF { x: inner.x, y, w: inner.w, h: SECTION_HEAD_H };
        self.draw_section_head(p, sec, today, &theme);
        y += SECTION_HEAD_H + 4.0;

        let body = RectF { x: inner.x, y, w: inner.w, h: inner.y + inner.h - y };
        match self.tab {
            CalTab::Agenda => self.draw_agenda(p, body, &theme),
            CalTab::Notifications => self.draw_notifications(p, body, &theme),
        }
    }

    fn draw_month(&mut self, p: &mut Painter, r: RectF, today: Day, theme: &Theme) {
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
                    p.round_rect(mark, MARK / 2.0, fade(theme.text, 0x2C));
                }
                let dim = fade(theme.subtext, theme.subtext.3 / 2);
                if ours { theme.text } else { dim }
            };
            let weight = if *d == today || *d == self.picked { 700 } else { 400 };
            let mine = self.reminders.iter().any(|rem| !rem.said && rem.day() == *d).then_some(theme.accent);
            let dots: Vec<Rgba> = mine.into_iter().chain(feeds::colours_on(*d)).take(3).collect();
            let dots: Vec<Rgba> = if *d == today { dots.iter().map(|_| on_accent(theme.accent)).collect() } else { dots };
            for (k, c) in dots.iter().enumerate() {
                let x = cell.x + cw / 2.0 + (k as f32 - (dots.len() as f32 - 1.0) / 2.0) * 4.5;
                p.circle(x, mark.y + MARK - 3.0, 1.6, *c);
            }
            p.text(&d.day.to_string(), cell, &TextStyle { size: 12.0, weight, color, align: Align::Center, ..TextStyle::default() });
            self.hits.push(CalHit { rect: cell, hover: Some(mark), action: CalFlyoutAction::PickDay(*d) });
        }
    }

    fn draw_section_head(&mut self, p: &mut Painter, r: RectF, today: Day, theme: &Theme) {
        let label = day_heading(self.picked, today);
        let has_notes = !self.notifications.is_empty();
        if has_notes {
            let ag_w = 88.0;
            let ag = RectF { x: r.x, y: r.y + 2.0, w: ag_w, h: r.h - 4.0 };
            let nt_label = format!("Alerts ({})", self.notifications.len());
            let nt = RectF { x: ag.x + ag.w + 6.0, y: r.y + 2.0, w: 86.0, h: r.h - 4.0 };
            let active_bg = fade(theme.text, 0x22);
            let idle_bg = fade(theme.text, 0x0C);
            p.round_rect(ag, ag.h / 2.0, if self.tab == CalTab::Agenda { active_bg } else { idle_bg });
            p.round_rect(nt, nt.h / 2.0, if self.tab == CalTab::Notifications { active_bg } else { idle_bg });
            let st = |active: bool| TextStyle {
                size: 11.5,
                weight: if active { 600 } else { 400 },
                color: if active { theme.text } else { theme.subtext },
                align: Align::Center,
                ..TextStyle::default()
            };
            p.text(&label, ag, &st(self.tab == CalTab::Agenda));
            p.text(&nt_label, nt, &st(self.tab == CalTab::Notifications));
            self.hits.push(CalHit { rect: ag, hover: Some(ag), action: CalFlyoutAction::SwitchTab(CalTab::Agenda) });
            self.hits.push(CalHit { rect: nt, hover: Some(nt), action: CalFlyoutAction::SwitchTab(CalTab::Notifications) });
        } else {
            p.text(&label, RectF { w: r.w - 40.0, ..r }, &TextStyle { size: 12.5, weight: 600, color: theme.text, ..TextStyle::default() });
        }
        if self.tab == CalTab::Notifications && !self.notifications.is_empty() {
            let clr = RectF { x: r.x + r.w - 62.0, y: r.y + 2.0, w: 62.0, h: r.h - 4.0 };
            p.round_rect(clr, clr.h / 2.0, fade(theme.text, 0x12));
            p.text("Clear all", clr, &TextStyle { size: 11.0, weight: 600, color: theme.subtext, align: Align::Center, ..TextStyle::default() });
            self.hits.push(CalHit { rect: clr, hover: Some(clr), action: CalFlyoutAction::ClearAllNotifs });
        } else {
            let add = RectF { x: r.x + r.w - 26.0, y: r.y, w: 26.0, h: r.h };
            p.icon(GLYPH_ADD, add, 11.0, theme.subtext);
            self.hits.push(CalHit { rect: add, hover: Some(add), action: CalFlyoutAction::OpenCalendarTab });
        }
    }

    fn draw_agenda(&mut self, p: &mut Painter, r: RectF, theme: &Theme) {
        let events = feeds::on(self.picked);
        let rems: Vec<&Reminder> = self.reminders.iter().filter(|rem| rem.day() == self.picked).collect();
        if events.is_empty() && rems.is_empty() {
            let st = TextStyle { size: 12.0, color: theme.subtext, ..TextStyle::default() };
            p.text("Nothing scheduled", RectF { h: 20.0, ..r }, &st);
            if let Some(next) = self.reminders.iter().find(|rem| !rem.said) {
                let when = when_text(next.at, remind::now());
                p.text(&format!("Next: {when}"), RectF { y: r.y + 24.0, h: 17.0, ..r }, &TextStyle { weight: 600, ..st });
                p.text(&next.what, RectF { y: r.y + 42.0, h: 18.0, ..r }, &TextStyle { color: theme.text, ..st });
            }
            return;
        }
        enum Row<'a> {
            Ev(Rgba, Event),
            Rem(&'a Reminder),
        }
        let mut items: Vec<Row> = events.into_iter().map(|(c, e)| Row::Ev(c, e)).chain(rems.into_iter().map(Row::Rem)).collect();
        items.sort_by_key(|it| match it {
            Row::Ev(_, e) => (!e.all_day, e.start),
            Row::Rem(rem) => (true, rem.at),
        });
        let total = items.len() as f32 * ROW_H;
        self.scroll = self.scroll.clamp(0.0, (total - r.h).max(0.0));
        p.push_clip(r);
        let mut y = r.y - self.scroll;
        for it in items {
            let row = RectF { x: r.x, y, w: r.w, h: ROW_H };
            if row.y + row.h >= r.y && row.y <= r.y + r.h {
                match it {
                    Row::Ev(col, ev) => {
                        p.round_rect(RectF { x: row.x + 2.0, y: row.y + 5.0, w: 3.0, h: ROW_H - 10.0 }, 1.5, col);
                        let when = event_time(&ev, self.picked);
                        let bold = TextStyle { size: 11.5, weight: 600, color: theme.text, ..TextStyle::default() };
                        let tw = p.text_width(&when, &bold).ceil() + 2.0;
                        p.text(&when, RectF { x: row.x + 12.0, w: tw, ..row }, &bold);
                        let tx = row.x + 12.0 + tw + 6.0;
                        p.text(&ev.title, RectF { x: tx, w: row.x + row.w - tx, ..row }, &TextStyle { weight: 400, ..bold });
                    }
                    Row::Rem(rem) => {
                        let (g, col) = if rem.said { (GLYPH_DONE, theme.subtext) } else { (GLYPH_BELL, theme.accent) };
                        p.icon(g, RectF { x: row.x, w: 14.0, ..row }, 10.5, col);
                        let at = time_of(rem.at.rem_euclid(DAY_MIN) as u16);
                        let c = if rem.said { theme.subtext } else { theme.text };
                        let bold = TextStyle { size: 11.5, weight: 600, color: c, ..TextStyle::default() };
                        let tw = p.text_width(&at, &bold).ceil() + 2.0;
                        p.text(&at, RectF { x: row.x + 18.0, w: tw, ..row }, &bold);
                        let tx = row.x + 18.0 + tw + 6.0;
                        p.text(&rem.what, RectF { x: tx, w: row.x + row.w - tx, ..row }, &TextStyle { weight: 400, ..bold });
                    }
                }
            }
            y += ROW_H;
        }
        p.pop_clip();
    }

    fn draw_notifications(&mut self, p: &mut Painter, r: RectF, theme: &Theme) {
        if self.notifications.is_empty() {
            p.text("No notifications", r, &TextStyle { size: 12.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() });
            return;
        }
        let total = self.notifications.len() as f32 * (NOTIF_ROW_H + 4.0);
        self.scroll = self.scroll.clamp(0.0, (total - r.h).max(0.0));
        let now = now_unix_ms();
        let first_hit = self.hits.len();
        p.push_clip(r);
        let mut y = r.y - self.scroll;
        for n in &self.notifications {
            let card = RectF { x: r.x, y, w: r.w, h: NOTIF_ROW_H };
            if card.y + card.h >= r.y && card.y <= r.y + r.h {
                p.round_rect(card, 9.0, fade(theme.text, 0x10));
                let meta = format!("{} · {}", n.app, relative_time(now, n.at_ms));
                p.text(&meta, RectF { x: card.x + 10.0, y: card.y + 4.0, w: card.w - 42.0, h: 15.0 }, &TextStyle { size: 10.5, color: theme.subtext, ..TextStyle::default() });
                let title = if n.title.is_empty() { n.body.lines().next().unwrap_or("") } else { &n.title };
                p.text(
                    title,
                    RectF { x: card.x + 10.0, y: card.y + 20.0, w: card.w - 42.0, h: 20.0 },
                    &TextStyle { size: 12.0, weight: 600, color: theme.text, ..TextStyle::default() },
                );
                let x_btn = RectF { x: card.x + card.w - 28.0, y: card.y + 4.0, w: 24.0, h: 24.0 };
                p.icon(GLYPH_CLOSE, x_btn, 9.5, theme.subtext);
                self.hits.push(CalHit { rect: card, hover: Some(card), action: CalFlyoutAction::OpenNotif(n.key()) });
                self.hits.push(CalHit { rect: x_btn, hover: Some(x_btn), action: CalFlyoutAction::DismissNotif(n.id) });
            }
            y += NOTIF_ROW_H + 4.0;
        }
        p.pop_clip();
        let tail: Vec<CalHit> = self.hits.split_off(first_hit);
        self.hits.extend(tail.into_iter().filter(|h| h.rect.y + h.rect.h > r.y && h.rect.y < r.y + r.h));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn day_heading_uses_relative_words_near_today() {
        let today = Day { year: 2026, month: 12, day: 10 };
        assert_eq!(day_heading(today, today), "Today");
        assert_eq!(day_heading(Day::from_number(today.number() + 1), today), "Tomorrow");
        assert_eq!(day_heading(Day::from_number(today.number() - 1), today), "Yesterday");
        assert!(!day_heading(Day { year: 2026, month: 12, day: 25 }, today).is_empty());
    }

    #[test]
    fn calendar_flyout_draws_day_cells_and_handles_clicks() {
        let mut cal = CalState::open(Vec::new());
        crate::ui::painter::shot::drawn(&crate::ui::painter::shot::device(), (WIDTH as u32, HEIGHT as u32), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
            cal.draw(p);
        });
        let day_hits: Vec<_> = cal.hits.iter().filter(|h| matches!(h.action, CalFlyoutAction::PickDay(_))).collect();
        assert_eq!(day_hits.len(), 42);
        let cur = cal.month;
        assert!(cal.click(&CalFlyoutAction::MoveMonth(1)));
        assert_eq!(cal.month, cur.moved(1));
        assert!(cal.click(&CalFlyoutAction::Today));
        assert_eq!(cal.month, Month::of(Day::today()));

        // Notifications tab switches back to Agenda when all alerts are dismissed.
        cal.set_notifications(vec![
            NotifItem { id: 1, aumid: String::new(), app: "Mail".into(), title: "Hi".into(), body: String::new(), at_ms: 1000 },
            NotifItem { id: 2, aumid: String::new(), app: "Chat".into(), title: "Ping".into(), body: String::new(), at_ms: 2000 },
        ]);
        assert!(cal.click(&CalFlyoutAction::SwitchTab(CalTab::Notifications)));
        assert_eq!(cal.tab, CalTab::Notifications);
        crate::ui::painter::shot::drawn(&crate::ui::painter::shot::device(), (WIDTH as u32, HEIGHT as u32), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
            cal.draw(p);
        });
        let old_key = cal.notifications[0].key();
        let old = CalFlyoutAction::OpenNotif(old_key);
        let open_hit = cal.hits.iter().find(|h| h.action == old).expect("notification card hit").rect;
        let (x,y) = (open_hit.x + 8.0, open_hit.y + 8.0);
        cal.press(x,y);
        assert_eq!(cal.release(x,y), Some(old.clone()));
        cal.press(x,y);
        cal.notifications[0].body = "New conversation with same ID".into();
        crate::ui::painter::shot::drawn(&crate::ui::painter::shot::device(), (WIDTH as u32, HEIGHT as u32), 1.0, (0,0), Rgba(0,0,0,0), |p| cal.draw(p));
        assert!(cal.release(x,y).is_none(), "stale pressed notification must never open the replacement");
        assert_ne!(cal.notifications[0].key(), old_key);
        assert!(cal.click(&CalFlyoutAction::DismissNotif(1)));
        assert_eq!((cal.notifications.len(), cal.tab), (1, CalTab::Notifications));
        assert!(cal.click(&CalFlyoutAction::ClearAllNotifs));
        assert!(cal.notifications.is_empty() && cal.tab == CalTab::Agenda);
    }
}
