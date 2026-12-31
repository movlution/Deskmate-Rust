//! The dock's Windows 11-style Calendar & Clock flyout: live time with seconds,
//! full date, interactive month grid with event/reminder dots, selected day's
//! agenda, and Windows notifications with honest pending/confirmed feedback.

use std::collections::HashSet;

use crate::platform::clock;
use crate::time::date::{Day, Month, distance};
use crate::calendar::feeds;
use crate::calendar::ics::Event;
use crate::calendar::marks::{DayMarks, run_rects};
use crate::calendar::remind::{self, Reminder};
use crate::calendar::words::DAY_MIN;
use crate::config::{Rgba, Theme, data_dir};
use crate::i18n::{tr, trf};
use crate::kept;
use crate::layout::RectF;
use crate::notifications::panel::card_lines;
use crate::notifications::store::{NotifItem, NotifKey, sort_newest};
use crate::taskbar::clock::{clock_text_seconds, long_date, time_of};
use crate::time::{clear_confirmed, now_unix_ms, relative_time, tick_ms};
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
const STATUS_H: f32 = 18.0;
const ROW_H: f32 = 24.0;
const NOTIF_ROW_H: f32 = 52.0;
const WHEEL_NOTCH: i32 = 120;
const WHEEL_SCROLL: f32 = 36.0;
const PENDING_TIMEOUT_MS: u64 = 5000;
const OPEN_TIMEOUT_MS: u64 = 8000;
const STATUS_SHOW_MS: u64 = 3000;
const DANGER: Rgba = Rgba(0xFF, 0x45, 0x3A, 0xFF);

const GLYPH_BACK: char = '\u{E76B}';
const GLYPH_ON: char = '\u{E76C}';
const GLYPH_BELL: char = '\u{EA8F}';
const GLYPH_CAL: char = '\u{E787}';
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
    ClearMarks,
    SwitchTab(CalTab),
    OpenCalendarTab,
    OpenNotif(NotifKey),
    DismissNotif(u32),
    ClearAllNotifs,
}

/// Side effect returned by `CalState::click` for the host to dispatch.
#[derive(Clone, Debug, PartialEq)]
pub enum CalCommand {
    None,
    OpenCalendarTab { days: Vec<Day>, picked: Day },
    OpenNotif(NotifItem),
    DismissNotif(Option<u32>),
}

#[derive(Clone, Debug)]
pub struct CalHit {
    pub rect: RectF,
    pub hover: Option<RectF>,
    pub action: CalFlyoutAction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CalStatus {
    Removed(usize),
    Partial(usize),
    Unconfirmed,
    OpenUnavailable,
}

struct PendingDismiss {
    ids: HashSet<u32>,
    started: u64,
}

pub struct CalState {
    pub month: Month,
    pub marks: DayMarks,
    pub week_starts: u8,
    pub tab: CalTab,
    wheel: i32,
    pub scroll: f32,
    reminders: Vec<Reminder>,
    pub notifications: Vec<NotifItem>,
    calendar_area: RectF,
    pub hits: Vec<CalHit>,
    pressed: Option<CalFlyoutAction>,
    clear_armed: Option<u64>,
    pending_dismiss: Option<PendingDismiss>,
    opening: Option<(NotifKey, u64)>,
    status: Option<(CalStatus, u64)>,
}

fn fade(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

fn on_accent(c: Rgba) -> Rgba {
    let light = 0.299 * f32::from(c.0) + 0.587 * f32::from(c.1) + 0.114 * f32::from(c.2);
    if light > 140.0 { Rgba(0x10, 0x10, 0x12, 0xFF) } else { Rgba(0xFF, 0xFF, 0xFF, 0xFF) }
}

fn clip_rect(r: RectF, bounds: RectF) -> Option<RectF> {
    let top = r.y.max(bounds.y);
    let bottom = (r.y + r.h).min(bounds.y + bounds.h);
    let left = r.x.max(bounds.x);
    let right = (r.x + r.w).min(bounds.x + bounds.w);
    (right > left && bottom > top).then_some(RectF { x: left, y: top, w: right - left, h: bottom - top })
}

fn event_time(e: &Event, day: Day) -> String {
    let midnight = day.number() * DAY_MIN;
    match () {
        _ if e.all_day => tr("All day").into(),
        _ if e.start < midnight => trf("Until {}", &[&time_of((e.end - midnight).clamp(0, DAY_MIN - 1) as u16)]),
        _ => time_of((e.start - midnight) as u16),
    }
}

pub fn day_heading(picked: Day, today: Day) -> String {
    if (picked.number() - today.number()).abs() <= 1 { distance(picked, today) } else { clock::format_day(picked, "ddd, d MMM") }
}

impl CalState {
    pub fn open(mut notifications: Vec<NotifItem>) -> Self {
        sort_newest(&mut notifications);
        let today = clock::today();
        let reminders = kept::load::<Vec<Reminder>>(&data_dir().join("reminders.json"));
        CalState {
            month: Month::of(today),
            marks: DayMarks::new(today),
            week_starts: clock::week_start(),
            tab: CalTab::Agenda,
            wheel: 0,
            scroll: 0.0,
            reminders,
            notifications,
            calendar_area: RectF::default(),
            hits: Vec::new(),
            pressed: None,
            clear_armed: None,
            pending_dismiss: None,
            opening: None,
            status: None,
        }
    }

    pub fn reload_reminders(&mut self) {
        self.reminders = kept::load::<Vec<Reminder>>(&data_dir().join("reminders.json"));
    }

    pub fn set_notifications(&mut self, mut all: Vec<NotifItem>) {
        sort_newest(&mut all);
        self.notifications = all;
        if let Some(p) = &mut self.pending_dismiss {
            let live: HashSet<u32> = self.notifications.iter().map(|n| n.id).collect();
            p.ids.retain(|id| live.contains(id));
            if p.ids.is_empty() {
                self.pending_dismiss = None;
            }
        }
        if self.notifications.is_empty() && self.status.is_none() {
            self.tab = CalTab::Agenda;
        }
    }

    pub fn on_dismiss_finished(&mut self, remaining: Option<&HashSet<u32>>) -> bool {
        let now = tick_ms();
        let Some(pending) = self.pending_dismiss.take() else {
            if let Some(ids) = remaining {
                let before = self.notifications.len();
                self.notifications.retain(|n| ids.contains(&n.id));
                if self.notifications.is_empty() {
                    self.tab = CalTab::Agenda;
                }
                return self.notifications.len() != before;
            }
            return false;
        };
        let total = pending.ids.len();
        let removed = match remaining {
            Some(ids) => {
                self.notifications.retain(|n| ids.contains(&n.id));
                pending.ids.iter().filter(|id| !ids.contains(id)).count()
            }
            None => 0,
        };
        let outcome = match removed {
            0 => CalStatus::Unconfirmed,
            n if n == total => CalStatus::Removed(n),
            n => CalStatus::Partial(n),
        };
        self.status = Some((outcome, now + STATUS_SHOW_MS));
        if self.notifications.is_empty() && matches!(outcome, CalStatus::Removed(_)) {
            self.tab = CalTab::Agenda;
        }
        true
    }

    pub(super) fn working(&self) -> bool { self.opening.is_some() || self.pending_dismiss.is_some() }

    pub fn waiting_open(&self) -> bool {
        self.opening.is_some()
    }

    pub fn on_open_result(&mut self, opened: Option<NotifKey>) -> bool {
        let had = self.opening.take();
        match opened {
            Some(key) => had.is_some_and(|(k, _)| k == key),
            None => {
                if had.is_some() || self.tab == CalTab::Notifications {
                    self.status = Some((CalStatus::OpenUnavailable, tick_ms() + STATUS_SHOW_MS));
                    true
                } else {
                    false
                }
            }
        }
    }

    pub fn settle(&mut self, now: u64) -> bool {
        let mut changed = false;
        if self.clear_armed.is_some() && !clear_confirmed(self.clear_armed, now) {
            self.clear_armed = None;
            changed = true;
        }
        if self.pending_dismiss.as_ref().is_some_and(|p| now.saturating_sub(p.started) >= PENDING_TIMEOUT_MS) {
            self.pending_dismiss = None;
            self.status = Some((CalStatus::Unconfirmed, now + STATUS_SHOW_MS));
            changed = true;
        }
        if self.opening.is_some_and(|(_, started)| now.saturating_sub(started) >= OPEN_TIMEOUT_MS) {
            self.opening = None;
            self.status = Some((CalStatus::OpenUnavailable, now + STATUS_SHOW_MS));
            changed = true;
        }
        if self.status.is_some_and(|(_, until)| now >= until) {
            self.status = None;
            if self.notifications.is_empty() {
                self.tab = CalTab::Agenda;
            }
            changed = true;
        }
        changed
    }

    pub fn hit_at(&self, x: f32, y: f32) -> Option<&CalHit> {
        self.hits.iter().rev().find(|h| h.rect.contains(x, y))
    }

    pub fn press(&mut self, x: f32, y: f32) -> bool {
        let next = self.hit_at(x, y).map(|h| h.action.clone());
        let changed = self.pressed != next;
        self.pressed = next;
        changed
    }

    pub fn cancel_press(&mut self) -> bool {
        self.pressed.take().is_some()
    }

    pub fn has_press(&self) -> bool {
        self.pressed.is_some()
    }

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

    #[cfg(test)]
    pub fn click(&mut self, a: &CalFlyoutAction) -> (bool, CalCommand) {
        self.click_with_modifiers(a, false, false)
    }

    pub fn click_with_modifiers(&mut self, a: &CalFlyoutAction, shift: bool, ctrl: bool) -> (bool, CalCommand) {
        let now = tick_ms();
        match a {
            CalFlyoutAction::MoveMonth(by) => {
                self.clear_armed = None;
                self.month = self.month.moved(*by);
                (true, CalCommand::None)
            }
            CalFlyoutAction::PickDay(d) => {
                self.clear_armed = None;
                self.marks.click(*d, shift, ctrl);
                if !shift && !ctrl {
                    self.month = Month::of(*d);
                }
                self.scroll = 0.0;
                self.tab = CalTab::Agenda;
                (true, CalCommand::None)
            }
            CalFlyoutAction::Today => {
                self.clear_armed = None;
                let t = clock::today();
                self.marks.reset(t);
                self.month = Month::of(t);
                self.scroll = 0.0;
                (true, CalCommand::None)
            }
            CalFlyoutAction::ClearMarks => {
                self.clear_armed = None;
                self.marks.clear_marks();
                (true, CalCommand::None)
            }
            CalFlyoutAction::SwitchTab(t) => {
                self.clear_armed = None;
                self.tab = *t;
                self.scroll = 0.0;
                (true, CalCommand::None)
            }
            CalFlyoutAction::DismissNotif(id) => {
                self.clear_armed = None;
                if !self.notifications.iter().any(|n| n.id == *id) {
                    return (false, CalCommand::None);
                }
                if let Some(p) = &mut self.pending_dismiss {
                    if !p.ids.insert(*id) {
                        return (false, CalCommand::None);
                    }
                    p.started = now;
                } else {
                    self.status = None;
                    self.pending_dismiss = Some(PendingDismiss { ids: HashSet::from([*id]), started: now });
                }
                (true, CalCommand::DismissNotif(Some(*id)))
            }
            CalFlyoutAction::ClearAllNotifs => {
                if self.notifications.is_empty() {
                    return (false, CalCommand::None);
                }
                if !clear_confirmed(self.clear_armed, now) {
                    self.clear_armed = Some(now);
                    return (true, CalCommand::None);
                }
                self.clear_armed = None;
                self.status = None;
                let ids: HashSet<u32> = self.notifications.iter().map(|n| n.id).collect();
                self.pending_dismiss = Some(PendingDismiss { ids, started: now });
                (true, CalCommand::DismissNotif(None))
            }
            CalFlyoutAction::OpenCalendarTab => (
                false,
                CalCommand::OpenCalendarTab { days: self.marks.days(), picked: self.marks.picked() },
            ),
            CalFlyoutAction::OpenNotif(key) => {
                if self.opening.is_some() {
                    return (false, CalCommand::None);
                }
                let Some(item) = self.notifications.iter().find(|n| n.key() == *key).cloned() else {
                    return (false, CalCommand::None);
                };
                self.clear_armed = None;
                self.status = None;
                self.opening = Some((*key, now));
                (true, CalCommand::OpenNotif(item))
            }
        }
    }

    pub fn draw(&mut self, p: &mut Painter) {
        self.settle(tick_ms());
        self.hits.clear();
        let theme = p.theme.clone();
        let today = clock::today();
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
        p.text(&clock::format_day(self.month.first(), "MMMM yyyy"), RectF { w: inner.w - 120.0, ..head }, &TextStyle { size: 13.5, weight: 600, color: theme.text, ..TextStyle::default() });
        let next_btn = RectF { x: head.x + head.w - 26.0, y: head.y + 1.0, w: 26.0, h: 26.0 };
        let prev_btn = RectF { x: next_btn.x - 28.0, ..next_btn };
        for (r, g, by) in [(prev_btn, GLYPH_BACK, -1), (next_btn, GLYPH_ON, 1)] {
            p.icon(g, r, 10.5, theme.text);
            self.hits.push(CalHit { rect: r, hover: Some(r), action: CalFlyoutAction::MoveMonth(by) });
        }
        if self.month != Month::of(today) || self.marks.picked() != today || !self.marks.is_empty() {
            let today_lbl = tr("Today");
            let st = TextStyle { size: 11.5, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
            let tw = (p.text_width(today_lbl, &st).ceil() + 18.0).clamp(52.0, 76.0);
            let b = RectF { x: prev_btn.x - tw - 6.0, y: head.y + 3.0, w: tw, h: 22.0 };
            p.round_rect(b, 11.0, fade(theme.text, 0x1A));
            p.text(today_lbl, b, &st);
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
            p.text(&clock::format_day(*d, "ddd"), RectF { x: r.x + i as f32 * cw, y: r.y, w: cw, h: NAMES_H }, &name);
        }
        let grid_body = RectF { y: r.y + NAMES_H, h: (r.h - NAMES_H).max(0.0), ..r };
        for run in run_rects(&days, &self.marks, grid_body, (MARK, MARK)) {
            p.round_rect(run, MARK / 2.0, fade(theme.accent, 0x36));
            p.round_rect_stroke(run, MARK / 2.0, 1.2, fade(theme.accent, 0xCC));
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
                    p.round_rect(mark, MARK / 2.0, if marked { fade(theme.accent, 0x45) } else { fade(theme.text, 0x2C) });
                }
                let dim = fade(theme.subtext, theme.subtext.3 / 2);
                if ours || marked { theme.text } else { dim }
            };
            let weight = if *d == today || *d == picked || marked { 700 } else { 400 };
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
        let picked = self.marks.picked();
        let has_marks = !self.marks.is_empty();
        let label = if has_marks { self.marks.count_label() } else { day_heading(picked, today) };
        let has_notes = !self.notifications.is_empty() || self.status.is_some();
        let armed = clear_confirmed(self.clear_armed, tick_ms());
        let clear_label = if armed { tr("Clear all?") } else { tr("Clear all") };
        let clear_st = TextStyle {
            size: 11.0,
            weight: 600,
            color: if armed { DANGER } else { theme.subtext },
            align: Align::Center,
            ..TextStyle::default()
        };
        let show_clear = self.tab == CalTab::Notifications && !self.notifications.is_empty();
        let right_w = if show_clear {
            (p.text_width(tr("Clear all"), &clear_st).max(p.text_width(tr("Clear all?"), &clear_st)).ceil() + 16.0).clamp(62.0, 108.0)
        } else if has_marks {
            50.0
        } else {
            26.0
        };
        if has_notes {
            let tabs_max = (r.w - right_w - 8.0).max(110.0);
            let ag_w = (tabs_max * 0.48).clamp(64.0, 114.0);
            let nt_w = (tabs_max - ag_w - 6.0).max(58.0);
            let ag = RectF { x: r.x, y: r.y + 2.0, w: ag_w, h: r.h - 4.0 };
            let nt_label = trf("Alerts ({})", &[&self.notifications.len()]);
            let nt = RectF { x: ag.x + ag.w + 6.0, y: r.y + 2.0, w: nt_w, h: r.h - 4.0 };
            let active_bg = fade(theme.text, 0x22);
            let idle_bg = fade(theme.text, 0x0C);
            p.round_rect(ag, ag.h / 2.0, if self.tab == CalTab::Agenda { active_bg } else { idle_bg });
            p.round_rect(nt, nt.h / 2.0, if self.tab == CalTab::Notifications { active_bg } else { idle_bg });
            let st = |active: bool| TextStyle {
                size: 11.5,
                weight: if active { 600 } else { 400 },
                color: if active { theme.text } else { theme.subtext },
                align: Align::Center,
                ellipsis: true,
                ..TextStyle::default()
            };
            p.text(&label, ag, &st(self.tab == CalTab::Agenda));
            p.text(&nt_label, nt, &st(self.tab == CalTab::Notifications));
            self.hits.push(CalHit { rect: ag, hover: Some(ag), action: CalFlyoutAction::SwitchTab(CalTab::Agenda) });
            self.hits.push(CalHit { rect: nt, hover: Some(nt), action: CalFlyoutAction::SwitchTab(CalTab::Notifications) });
        } else {
            let color = if has_marks { theme.accent } else { theme.text };
            p.text(&label, RectF { w: r.w - right_w - 6.0, ..r }, &TextStyle { size: 12.5, weight: 600, color, ellipsis: true, ..TextStyle::default() });
        }
        if show_clear {
            let clr = RectF { x: r.x + r.w - right_w, y: r.y + 2.0, w: right_w, h: r.h - 4.0 };
            let pressed = self.pressed == Some(CalFlyoutAction::ClearAllNotifs);
            let bg = if armed {
                fade(DANGER, if pressed { 0x48 } else { 0x30 })
            } else {
                fade(theme.text, if pressed { 0x24 } else { 0x12 })
            };
            p.round_rect(clr, clr.h / 2.0, bg);
            p.text(clear_label, clr, &clear_st);
            self.hits.push(CalHit { rect: clr, hover: Some(clr), action: CalFlyoutAction::ClearAllNotifs });
        } else {
            if has_marks {
                let clr = RectF { x: r.x + r.w - 50.0, y: r.y + 2.0, w: 22.0, h: r.h - 4.0 };
                p.round_rect(clr, clr.h / 2.0, fade(theme.text, 0x14));
                p.icon(GLYPH_CLOSE, clr, 9.0, theme.subtext);
                self.hits.push(CalHit { rect: clr, hover: Some(clr), action: CalFlyoutAction::ClearMarks });
            }
            let add = RectF { x: r.x + r.w - 26.0, y: r.y + 1.0, w: 26.0, h: r.h - 2.0 };
            if has_marks {
                p.round_rect(add, add.h / 2.0, theme.accent);
                p.icon(GLYPH_ADD, add, 11.0, on_accent(theme.accent));
            } else {
                p.icon(GLYPH_ADD, add, 11.0, theme.subtext);
            }
            self.hits.push(CalHit { rect: add, hover: Some(add), action: CalFlyoutAction::OpenCalendarTab });
        }
    }

    fn draw_agenda(&mut self, p: &mut Painter, r: RectF, theme: &Theme) {
        let picked = self.marks.picked();
        let events = feeds::on(picked);
        let rems: Vec<&Reminder> = self.reminders.iter().filter(|rem| rem.day() == picked).collect();
        if events.is_empty() && rems.is_empty() {
            let st = TextStyle { size: 12.0, color: theme.subtext, ..TextStyle::default() };
            if !self.marks.is_empty() {
                p.text(&self.marks.summary(), RectF { h: 20.0, ..r }, &TextStyle { weight: 600, color: theme.text, ..st });
                let btn_label = tr("Create event");
                let btn_st = TextStyle {
                    size: 11.5,
                    weight: 600,
                    color: on_accent(theme.accent),
                    align: Align::Center,
                    ..TextStyle::default()
                };
                let btn_w = (p.text_width(btn_label, &btn_st).ceil() + 34.0).clamp(112.0, r.w.min(190.0));
                let btn = RectF { x: r.x, y: r.y + 24.0, w: btn_w, h: 24.0 };
                p.round_rect(btn, btn.h / 2.0, theme.accent);
                p.icon(GLYPH_ADD, RectF { x: btn.x + 10.0, y: btn.y, w: 12.0, h: btn.h }, 11.0, on_accent(theme.accent));
                p.text(btn_label, RectF { x: btn.x + 22.0, y: btn.y, w: btn.w - 28.0, h: btn.h }, &btn_st);
                self.hits.push(CalHit { rect: btn, hover: Some(btn), action: CalFlyoutAction::OpenCalendarTab });
                return;
            }
            p.text("Nothing scheduled", RectF { h: 20.0, ..r }, &st);
            if let Some(next) = self.reminders.iter().find(|rem| !rem.said) {
                let when = remind::when_label(next, remind::now());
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
            Row::Rem(rem) => (!rem.all_day, rem.at),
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
                        let when = event_time(&ev, picked);
                        let bold = TextStyle { size: 11.5, weight: 600, color: theme.text, ..TextStyle::default() };
                        let tw = p.text_width(&when, &bold).ceil() + 2.0;
                        p.text(&when, RectF { x: row.x + 12.0, w: tw, ..row }, &bold);
                        let tx = row.x + 12.0 + tw + 6.0;
                        p.text(&ev.title, RectF { x: tx, w: row.x + row.w - tx, ..row }, &TextStyle { weight: 400, ..bold });
                    }
                    Row::Rem(rem) => {
                        let (g, col) = if rem.said {
                            (GLYPH_DONE, theme.subtext)
                        } else if rem.all_day {
                            (GLYPH_CAL, theme.accent)
                        } else {
                            (GLYPH_BELL, theme.accent)
                        };
                        p.icon(g, RectF { x: row.x, w: 14.0, ..row }, 10.5, col);
                        let at = if rem.all_day { tr("All day").into() } else { time_of(rem.at.rem_euclid(DAY_MIN) as u16) };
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

    fn status_banner(&self) -> Option<(String, bool)> {
        if self.opening.is_some() {
            return Some((tr("Opening…").into(), false));
        }
        if self.pending_dismiss.is_some() {
            return Some((tr("Removing notifications…").into(), false));
        }
        match self.status.map(|(s, _)| s) {
            Some(CalStatus::Removed(n)) => Some((trf("{} cleared", &[&n]), false)),
            Some(CalStatus::Partial(n)) => Some((trf("{} cleared; others remain", &[&n]), true)),
            Some(CalStatus::Unconfirmed) => Some((tr("Removal not confirmed").into(), true)),
            Some(CalStatus::OpenUnavailable) => Some((tr("This notification has no direct target.").into(), true)),
            None => None,
        }
    }

    fn draw_notifications(&mut self, p: &mut Painter, r: RectF, theme: &Theme) {
        let mut list = r;
        if let Some((msg, bad)) = self.status_banner() {
            let st = TextStyle { size: 11.0, weight: 600, color: if bad { DANGER } else { theme.accent }, ..TextStyle::default() };
            p.text(&msg, RectF { x: r.x + 2.0, y: r.y, w: r.w - 4.0, h: STATUS_H }, &st);
            list = RectF { y: r.y + STATUS_H + 2.0, h: (r.h - STATUS_H - 2.0).max(0.0), ..r };
        }
        if self.notifications.is_empty() {
            p.text(tr("You're all caught up"), list, &TextStyle { size: 12.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() });
            return;
        }
        let total = self.notifications.len() as f32 * (NOTIF_ROW_H + 4.0);
        self.scroll = self.scroll.clamp(0.0, (total - list.h).max(0.0));
        let now = now_unix_ms();
        let first_hit = self.hits.len();
        p.push_clip(list);
        let mut y = list.y - self.scroll;
        for n in &self.notifications {
            let card = RectF { x: list.x, y, w: list.w, h: NOTIF_ROW_H };
            if card.y + card.h > list.y && card.y < list.y + list.h {
                let open_act = CalFlyoutAction::OpenNotif(n.key());
                let dismiss_act = CalFlyoutAction::DismissNotif(n.id);
                let pending_dismiss = self.pending_dismiss.as_ref().is_some_and(|pd| pd.ids.contains(&n.id));
                let pending_open = self.opening.is_some_and(|(k, _)| k == n.key());
                let card_pressed = self.pressed.as_ref() == Some(&open_act);
                let x_pressed = self.pressed.as_ref() == Some(&dismiss_act);
                let bg = if pending_dismiss || pending_open {
                    fade(theme.accent, 0x28)
                } else if card_pressed {
                    fade(theme.text, 0x22)
                } else {
                    fade(theme.text, 0x10)
                };
                p.round_rect(card, 9.0, bg);
                let meta = format!("{} · {}", n.app, relative_time(now, n.at_ms));
                let (headline, body_line) = card_lines(n);
                p.text(&meta, RectF { x: card.x + 10.0, y: card.y + 4.0, w: card.w - 40.0, h: 14.0 }, &TextStyle { size: 10.0, color: theme.subtext, ..TextStyle::default() });
                p.text(
                    &headline,
                    RectF { x: card.x + 10.0, y: card.y + 18.0, w: card.w - 40.0, h: 16.0 },
                    &TextStyle { size: 11.5, weight: 600, color: theme.text, ..TextStyle::default() },
                );
                if !body_line.is_empty() {
                    p.text(
                        &body_line,
                        RectF { x: card.x + 10.0, y: card.y + 34.0, w: card.w - 20.0, h: 14.0 },
                        &TextStyle { size: 10.5, color: theme.subtext, ..TextStyle::default() },
                    );
                }
                let x_btn = RectF { x: card.x + card.w - 28.0, y: card.y + 4.0, w: 24.0, h: 24.0 };
                if x_pressed {
                    p.round_rect(x_btn, 6.0, fade(theme.text, 0x24));
                }
                let x_col = if pending_dismiss { fade(theme.subtext, theme.subtext.3 / 2) } else { theme.subtext };
                p.icon(GLYPH_CLOSE, x_btn, 9.5, x_col);
                self.hits.push(CalHit { rect: card, hover: Some(card), action: open_act });
                self.hits.push(CalHit { rect: x_btn, hover: Some(x_btn), action: dismiss_act });
            }
            y += NOTIF_ROW_H + 4.0;
        }
        p.pop_clip();
        // Strictly clip hit & hover rectangles to the scrollable list viewport
        // so scrolled notification cards never steal clicks from the header.
        let tail: Vec<CalHit> = self.hits.split_off(first_hit);
        for mut h in tail {
            if let Some(rect) = clip_rect(h.rect, list) {
                h.rect = rect;
                h.hover = h.hover.and_then(|hv| clip_rect(hv, list));
                self.hits.push(h);
            }
        }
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
    fn calendar_flyout_draws_day_cells_and_uses_honest_confirmed_notification_actions() {
        let mut cal = CalState::open(Vec::new());
        crate::ui::painter::shot::drawn(&crate::ui::painter::shot::device(), (WIDTH as u32, HEIGHT as u32), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
            cal.draw(p);
        });
        let day_hits: Vec<_> = cal.hits.iter().filter(|h| matches!(h.action, CalFlyoutAction::PickDay(_))).collect();
        assert_eq!(day_hits.len(), 42);
        let cur = cal.month;
        assert_eq!(cal.click(&CalFlyoutAction::MoveMonth(1)), (true, CalCommand::None));
        assert_eq!(cal.month, cur.moved(1));
        assert_eq!(cal.click(&CalFlyoutAction::Today), (true, CalCommand::None));
        assert_eq!(cal.month, Month::of(clock::today()));

        // Shift and Ctrl marking on the Dock Calendar flyout carries over to OpenCalendarTab.
        let d0 = Day { year: 2026, month: 12, day: 10 };
        let d2 = Day { year: 2026, month: 12, day: 12 };
        let d5 = Day { year: 2026, month: 12, day: 15 };
        assert_eq!(cal.click_with_modifiers(&CalFlyoutAction::PickDay(d0), false, false), (true, CalCommand::None));
        assert_eq!(cal.click_with_modifiers(&CalFlyoutAction::PickDay(d2), true, false), (true, CalCommand::None));
        assert_eq!(cal.click_with_modifiers(&CalFlyoutAction::PickDay(d5), false, true), (true, CalCommand::None));
        crate::ui::painter::shot::drawn(&crate::ui::painter::shot::device(), (WIDTH as u32, HEIGHT as u32), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
            cal.draw(p);
        });
        assert!(cal.hits.iter().any(|h| h.action == CalFlyoutAction::ClearMarks), "clear-marks button must be drawn when dates are marked");
        assert!(cal.hits.iter().filter(|h| h.action == CalFlyoutAction::OpenCalendarTab).count() >= 1);
        assert_eq!(
            cal.click(&CalFlyoutAction::OpenCalendarTab),
            (
                false,
                CalCommand::OpenCalendarTab {
                    days: vec![d0, Day { year: 2026, month: 12, day: 11 }, d2, d5],
                    picked: d5,
                }
            )
        );
        assert_eq!(cal.click(&CalFlyoutAction::ClearMarks), (true, CalCommand::None));
        assert!(cal.marks.is_empty());

        // Notifications are sorted newest-first and verified by exact identity on press/release.
        cal.set_notifications(vec![
            NotifItem { id: 1, aumid: String::new(), app: "Mail".into(), title: "Hi".into(), body: String::new(), at_ms: 1000 },
            NotifItem { id: 2, aumid: String::new(), app: "Chat".into(), title: "Ping".into(), body: String::new(), at_ms: 2000 },
        ]);
        assert_eq!(cal.notifications.iter().map(|n| n.id).collect::<Vec<_>>(), [2, 1]);
        assert_eq!(cal.click(&CalFlyoutAction::SwitchTab(CalTab::Notifications)), (true, CalCommand::None));
        assert_eq!(cal.tab, CalTab::Notifications);
        crate::ui::painter::shot::drawn(&crate::ui::painter::shot::device(), (WIDTH as u32, HEIGHT as u32), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
            cal.draw(p);
        });
        let old_key = cal.notifications[0].key();
        let old = CalFlyoutAction::OpenNotif(old_key);
        let open_hit = cal.hits.iter().find(|h| h.action == old).expect("notification card hit").rect;
        let (x, y) = (open_hit.x + 8.0, open_hit.y + 8.0);
        assert!(cal.press(x, y));
        assert_eq!(cal.release(x, y), Some(old.clone()));
        cal.press(x, y);
        cal.notifications[0].body = "New conversation with same ID".into();
        crate::ui::painter::shot::drawn(&crate::ui::painter::shot::device(), (WIDTH as u32, HEIGHT as u32), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| cal.draw(p));
        assert!(cal.release(x, y).is_none(), "stale pressed notification must never open the replacement");
        assert_ne!(cal.notifications[0].key(), old_key);

        // Dismiss is honest: clicking × marks pending without speculatively deleting the item.
        assert_eq!(cal.click(&CalFlyoutAction::DismissNotif(2)), (true, CalCommand::DismissNotif(Some(2))));
        assert_eq!(cal.notifications.len(), 2);
        // Unconfirmed failure keeps the item and surfaces an error.
        assert!(cal.on_dismiss_finished(Some(&HashSet::from([1, 2]))));
        assert_eq!(cal.notifications.len(), 2);
        assert_eq!(cal.status.map(|(s, _)| s), Some(CalStatus::Unconfirmed));

        // Clear all requires a confirmation click first, then confirms on OS response.
        assert_eq!(cal.click(&CalFlyoutAction::ClearAllNotifs), (true, CalCommand::None));
        assert_eq!(cal.notifications.len(), 2);
        assert_eq!(cal.click(&CalFlyoutAction::ClearAllNotifs), (true, CalCommand::DismissNotif(None)));
        assert_eq!(cal.notifications.len(), 2, "must wait for Windows confirmation");
        assert!(cal.on_dismiss_finished(Some(&HashSet::new())));
        assert!(cal.notifications.is_empty() && cal.tab == CalTab::Agenda);
    }

    #[test]
    fn scrolled_notification_hits_are_clipped_and_never_overlap_section_header() {
        let items: Vec<NotifItem> = (1..=6)
            .map(|id| NotifItem { id, aumid: String::new(), app: "Mail".into(), title: format!("Message {id}"), body: "Body".into(), at_ms: i64::from(id) * 1000 })
            .collect();
        let mut cal = CalState::open(items);
        cal.tab = CalTab::Notifications;
        cal.scroll = 24.0;
        crate::ui::painter::shot::drawn(&crate::ui::painter::shot::device(), (WIDTH as u32, HEIGHT as u32), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
            cal.draw(p);
        });
        let clear_hit = cal.hits.iter().find(|h| h.action == CalFlyoutAction::ClearAllNotifs).expect("clear all button").rect;
        let header_bottom = clear_hit.y + clear_hit.h;
        for h in &cal.hits {
            if matches!(h.action, CalFlyoutAction::OpenNotif(_) | CalFlyoutAction::DismissNotif(_)) {
                assert!(h.rect.y >= header_bottom, "scrolled card hit ({:?}) overlapped header ({header_bottom})", h.rect);
            }
        }
        // Clicking the Clear all button hits ClearAllNotifs, not a scrolled notification card.
        assert_eq!(cal.hit_at(clear_hit.x + 10.0, clear_hit.y + 6.0).map(|h| &h.action), Some(&CalFlyoutAction::ClearAllNotifs));
    }

    #[test]
    fn event_time_formats_all_day_and_spanning_events() {
        let d = Day { year: 2026, month: 5, day: 1 };
        let midnight = d.number() * DAY_MIN;
        assert_eq!(event_time(&Event { title: "Hari Buruh".into(), start: midnight, end: midnight + DAY_MIN, all_day: true }, d), "All day");
        assert_eq!(event_time(&Event { title: "Shift".into(), start: midnight - 60, end: midnight + 90, all_day: false }, d), format!("Until {}", time_of(90)));
    }
}
