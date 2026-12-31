//! The Todo tab: a line to write a task in, and the tasks under it. Done
//! ones fold away under "3 done".

use std::path::PathBuf;
use windows::Win32::System::SystemInformation::GetTickCount64;

use super::{MOST, Todo, ordered, overdue, parse};
use crate::calendar::remind::{self, when_text};
use crate::time::now_unix_ms;
use crate::config::{Rgba, data_dir};
use crate::events::AppEvent;
use crate::i18n::{tr, trf};
use crate::kept;
use crate::layout::RectF;
use crate::ui::tabs::arcade_notch as ace;
use crate::panels::{Ctx, Panel, PanelId};
use crate::ui::field::Field;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

const WRITE_H: f32 = 32.0;
const GAP: f32 = 8.0;
const ROW_H: f32 = 28.0;
const ROW_GAP: f32 = 2.0;
const BOX_W: f32 = 30.0;
const REMOVE_W: f32 = 26.0;
const DUE_W: f32 = 150.0;
const WHEEL_STEP: f32 = 30.0;
const DANGER: Rgba = Rgba(0xFF, 0x6B, 0x62, 0xFF);

const GLYPH_ADD: char = '\u{E710}';
const GLYPH_OPEN: char = '\u{E739}';
const GLYPH_TICKED: char = '\u{E73A}';
const GLYPH_REMOVE: char = '\u{E711}';
const GLYPH_FOLDED: char = '\u{E76C}';
const GLYPH_UNFOLDED: char = '\u{E70D}';

#[derive(Clone, Debug, PartialEq)]
pub enum TodoAction {
    /// Type a new one.
    Write,
    OpenFull,
    Search,
    ClearSearch,
    Due(QuickDate),
    Undo,
    Add,
    Filter(Filter),
    Edit(u64, bool),
    FocusEdit,
    CancelEdit,
    /// Stable task identity and expected state; never act on a sorted row index.
    Toggle(u64, bool),
    Remove(u64, bool),
    Retry,
    /// Fold or unfold the done ones.
    ShowDone,
    ClearDone,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter { #[default] All, Open, Completed }

impl Filter {
    pub(crate) fn label(self) -> &'static str {
        match self { Self::All => k!("All"), Self::Open => k!("Open"), Self::Completed => k!("Completed") }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickDate { Today, Tomorrow, NoDate }

impl QuickDate {
    pub(crate) fn label(self) -> &'static str {
        match self { Self::Today => k!("Today"), Self::Tomorrow => k!("Tomorrow"), Self::NoDate => k!("No date") }
    }

    /// A day without an explicit time stays actionable until the end of that day.
    fn resolve(self, now: i64, typed: Option<i64>) -> Option<i64> {
        use crate::calendar::words::DAY_MIN;
        if self == Self::NoDate { return None; }
        let day = now.div_euclid(DAY_MIN) + i64::from(self == Self::Tomorrow);
        Some(day * DAY_MIN + typed.map_or(DAY_MIN - 1, |at| at.rem_euclid(DAY_MIN)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Group { Overdue, Today, Upcoming, NoDate, Completed }

fn group(task: &Todo, now: i64) -> Group {
    use crate::calendar::words::DAY_MIN;
    if task.done { Group::Completed }
    else if overdue(task, now) { Group::Overdue }
    else if task.due.is_some_and(|due| due.div_euclid(DAY_MIN) == now.div_euclid(DAY_MIN)) { Group::Today }
    else if task.due.is_some() { Group::Upcoming }
    else { Group::NoDate }
}

fn visible(task: &Todo, filter: Filter, query: &str) -> bool {
    (match filter { Filter::All => true, Filter::Open => !task.done, Filter::Completed => task.done })
        && task.text.to_lowercase().contains(&query.trim().to_lowercase())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Problem { Read, Save }

/// A short visual receipt for a durable toggle, never for an input attempt.
/// The key continues to identify the exact task after the list is sorted.
#[derive(Clone, Copy)]
struct ToggleReceipt {
    id: u64,
    done: bool,
    started: u64,
    length: u64,
    animated: bool,
}

impl ToggleReceipt {
    fn new(id: u64, done: bool, started: u64, pace: f32, animated: bool) -> Self {
        let length = if animated { (440.0 * pace.clamp(0.6, 1.5)).round() as u64 } else { 440 };
        Self { id, done, started, length, animated }
    }

    fn remaining(self, now: u64) -> u64 {
        self.length.saturating_sub(now.saturating_sub(self.started))
    }

    fn cancel(self, now: u64, motion: bool) -> bool {
        self.remaining(now) == 0 || (self.animated && !motion)
    }

    /// Brief ink impression, then settle. Reduced motion has a steady local cue.
    fn ink(self, now: u64, motion: bool) -> f32 {
        let left = self.remaining(now);
        if left == 0 { return 0.0; }
        if self.animated && motion { (left as f32 / self.length as f32).powf(1.6) } else { 1.0 }
    }
}

fn receipt_time() -> u64 { unsafe { GetTickCount64() } }

#[derive(Default)]
pub struct TodoPanel {
    /// Always in the order shown (`ordered`), so a row's number is its place.
    items: Vec<Todo>,
    /// Where they are kept, once read.
    file: Option<PathBuf>,
    snapshot: Option<kept::Snapshot>,
    problem: Option<Problem>,
    high_water: u64,
    confirm_clear: bool,
    // Independent choices keep a pending new task intact during an edit.
    new_date: Option<QuickDate>,
    edit_date: Option<QuickDate>,
    removed: Vec<Todo>,
    toggle_receipt: Option<ToggleReceipt>,
    field: Field,
    search: Field,
    edit: Option<(u64, bool, Field)>,
    filter: Filter,
    full_view: bool,
    action_error: bool,
    setup_ime_composing: bool,
    show_done: bool,
    scroll: f32,
    /// The list as drawn last, to know what the wheel is over.
    list: RectF,
    over_list: bool,
}

/// Date hints may truncate, never the entire field/task. All widths in DIP.
fn date_width(available: f32, measured: f32, reserve: f32) -> f32 {
    measured.max(0.0).min(DUE_W).min((available - reserve).max(0.0))
}

fn page_target(key: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY, scroll: f32, viewport: f32) -> Option<f32> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_UP, VK_DOWN, VK_PRIOR, VK_NEXT, VK_HOME, VK_END};
    let page = (viewport - 39.0).max(39.0);
    Some(match key {
        VK_UP => (scroll-39.0).max(0.0),
        VK_DOWN => scroll+39.0,
        VK_PRIOR => (scroll-page).max(0.0),
        VK_NEXT => scroll+page,
        VK_HOME => 0.0,
        VK_END => f32::MAX,
        _ => return None,
    })
}

fn faint(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

impl TodoPanel {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) fn arcade_fixture() -> Self {
        let task = |id, label: &str, done| Todo { added_ms: id, text: label.into(), done, due: None };
        Self { items: vec![task(3, "Test full-screen behavior", false), task(2, "Update release notes", false), task(1, "Review motion notes", true)], show_done: true, ..Self::default() }
    }

    #[cfg(test)]
    pub(crate) fn arcade_impact_fixture(completed: bool) -> Self {
        let mut panel = Self::arcade_fixture();
        let id = if completed { 1 } else { 2 };
        panel.toggle_receipt = Some(ToggleReceipt::new(id, completed, receipt_time(), 1.0, false));
        panel
    }

    #[cfg(test)]
    pub(crate) fn arcade_failed_fixture() -> Self {
        let mut panel = Self::arcade_fixture();
        panel.problem = Some(Problem::Save);
        panel
    }

    /// Read only on explicit open/Retry. An invalid or changed file is
    /// never interpreted as an empty task list and never overwritten.
    #[cfg(test)]
    pub(crate) fn for_fixture(file: PathBuf) -> Self {
        Self { file: Some(file), ..Self::default() }
    }

    fn load(&mut self, file: PathBuf) {
        self.confirm_clear = false;
        self.toggle_receipt = None;
        self.snapshot = None;
        self.removed.clear();
        self.file = Some(file.clone());
        match kept::Snapshot::load_bounded::<Vec<Todo>>(&file, 512 * 1024) {
            Ok((snapshot, items)) if Self::valid(&items) => {
                self.high_water = self.high_water.max(items.iter().map(|t| t.added_ms).max().unwrap_or(0));
                self.items = ordered(&items);
                self.snapshot = Some(snapshot);
                self.problem = None;
            }
            _ => { self.problem = Some(Problem::Read); }
        }
    }

    fn valid(items: &[Todo]) -> bool {
        let mut seen = std::collections::HashSet::new();
        items.len() <= MOST && items.iter().all(|t| {
            seen.insert(t.added_ms) && t.added_ms < u64::MAX && !t.text.trim().is_empty()
                && t.text.chars().count() <= 256 && !t.text.chars().any(char::is_control)
                && t.due.is_none_or(|d| (-194_000_000..=4_223_371_679).contains(&d))
        })
    }

    /// Only publish a change to the UI once it was written; a stale/corrupt
    /// source is never replaced. Retry reloads it without replaying an edit.
    fn commit(&mut self, next: Vec<Todo>) -> bool {
        self.toggle_receipt = None;
        if !Self::valid(&next) { return false }
        let (Some(file), Some(snapshot)) = (self.file.as_deref(), self.snapshot.as_mut()) else { return false };
        if snapshot.save_protected(file, &next).is_err() {
            self.snapshot = None;
            self.on_detached_focus_lost();
            self.problem = Some(Problem::Save);
            self.confirm_clear = false;
            return false;
        }
        self.removed.clear();
        self.items = ordered(&next);
        self.problem = None;
        self.confirm_clear = false;
        true
    }

    fn add(&mut self, text: &str, now: i64) -> bool {
        self.add_with_date(text, now, None)
    }

    fn add_with_date(&mut self, text: &str, now: i64, choice: Option<QuickDate>) -> bool {
        let Some((text, due)) = parse(text, now).filter(|_| self.items.len() < MOST) else { return false };
        let Some(next_id) = self.high_water.checked_add(1) else { return false };
        let id = (now_unix_ms().max(0) as u64).max(next_id);
        let mut next = self.items.clone();
        let due = choice.map_or(due, |day| day.resolve(now, due));
        next.push(Todo { text, due, done: false, added_ms: id });
        if !self.commit(next) { return false }
        self.high_water = id;
        true
    }

    fn toggle(&mut self, id: u64, was_done: bool) -> bool {
        let mut next = self.items.clone();
        let Some(t) = next.iter_mut().find(|t| t.added_ms == id && t.done == was_done) else { return false };
        t.done = !was_done;
        self.commit(next)
    }

    fn toggle_with_receipt(&mut self, id: u64, was_done: bool, arcade: bool, pace: f32, animated: bool) -> bool {
        self.toggle_receipt = None;
        if !self.toggle(id, was_done) { return false; }
        if arcade || self.full_view {
            self.toggle_receipt = Some(ToggleReceipt::new(id, !was_done, receipt_time(), pace, animated));
        }
        true
    }

    fn remove(&mut self, id: u64, was_done: bool) -> bool {
        let mut next = self.items.clone();
        let Some(i) = next.iter().position(|t| t.added_ms == id && t.done == was_done) else { return false };
        let removed = next.remove(i);
        if !self.commit(next) { return false; }
        if self.full_view { self.removed.push(removed); }
        true
    }

    fn undo_removal(&mut self) -> bool {
        if self.removed.is_empty() { return false; }
        let mut next = self.items.clone();
        next.extend_from_slice(&self.removed);
        if !self.commit(next) { return false; }
        self.scroll = 0.0;
        self.search.text.clear();
        self.filter = Filter::All;
        true
    }

    fn clear_done(&mut self) -> bool {
        if (!self.full_view && !self.show_done) || !self.items.iter().any(|t| t.done) || (self.full_view && (!self.search.text.trim().is_empty() || self.edit.is_some())) { return false }
        if !self.confirm_clear { self.confirm_clear = true; return true }
        let (removed, kept) = self.items.iter().cloned().partition(|t| t.done);
        if self.commit(kept) {
            if self.full_view { self.removed = removed; }
            self.show_done = false;
            return true;
        }
        false
    }

    fn open_count(&self) -> usize {
        self.items.iter().filter(|t| !t.done).count()
    }

    fn submit(&mut self, hwnd: windows::Win32::Foundation::HWND) {
        if self.full_view && self.edit.is_some() {
            let (id, done, f) = self.edit.as_ref().unwrap();
            let id = *id;
            let done = *done;
            let now = remind::now();
            let Some((text, due)) = parse(&f.text, now) else { self.action_error = true; return };
            let mut next = self.items.clone();
            let Some(task) = next.iter_mut().find(|t| t.added_ms == id && t.done == done) else { self.action_error = true; return };
            task.text = text;
            // An edit that only changes the task's description keeps its due date.
            task.due = self.edit_date.map_or(due.or(task.due), |day| day.resolve(now, due));
            if self.commit(next) { self.edit = None; self.edit_date = None; }
            else if self.problem.is_none() { self.action_error = true; }
        } else {
            let text = self.field.text.clone();
            if self.add_with_date(&text, remind::now(), self.new_date) {
                self.new_date = None;
                self.field.text.clear();
                if self.full_view { self.search.text.clear(); self.filter = Filter::All; self.scroll = 0.0; }
            }
            else if self.problem.is_none() { self.action_error = true; }
            if self.problem.is_none() { self.search.let_go(); self.field.focus(hwnd); }
        }
    }

    fn big_button(p: &mut Painter, r: RectF, label: &str, selected: bool, action: TodoAction, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        p.round_rect(r, 9.0, if selected { faint(theme.accent, 0x55) } else { faint(theme.text, 0x12) });
        if selected { p.round_rect_stroke(r.inset(0.5), 9.0, 1.0, theme.accent); }
        p.text(label, r.inset(4.0), &TextStyle { size: 12.5, weight: 600, align: Align::Center, color: theme.text, ..TextStyle::default() });
        hits.push(HitRegion { rect: r, action: Action::Todo(action), drag: false });
    }

    fn full_list(&mut self, p: &mut Painter, list: RectF, now: i64, hits: &mut Vec<HitRegion>) {
        self.list = list;
        let theme = p.theme.clone();
        let selected: Vec<(usize, Group)> = self.items.iter().enumerate().filter(|(_, t)| visible(t, self.filter, &self.search.text)).map(|(i,t)| (i,group(t,now))).collect();
        if selected.is_empty() {
            self.scroll = 0.0;
            p.text(if self.items.is_empty() { tr("Nothing to do") } else { tr("No matches") }, RectF { h: 54.0, ..list }, &TextStyle { size: 15.0, align: Align::Center, color: theme.subtext, ..Default::default() });
            return;
        }
        const HEAD: f32 = 30.0;
        const ROW: f32 = 39.0;
        let mut last = None;
        let mut rows = Vec::new();
        let mut height = 0.0;
        for (i, g) in selected {
            if last != Some(g) { rows.push((height, None, g, HEAD)); height += HEAD; last = Some(g); }
            rows.push((height, Some(i), g, ROW)); height += ROW;
        }
        self.scroll = self.scroll.clamp(0.0, (height - list.h).max(0.0));
        p.push_clip(list);
        let width = (list.w - 9.0).max(0.0);
        for (y, item, g, h) in rows {
            let row = RectF { y: list.y + y - self.scroll, h, w: width, ..list };
            let top = row.y.max(list.y);
            let bottom = (row.y + row.h).min(list.y + list.h);
            if bottom <= top { continue; }
            let seen = RectF { y: top, h: bottom - top, ..row };
            if let Some(i) = item {
                let t = &self.items[i];
                let edit_rect = RectF { x: row.x + row.w - 38.0, w: 34.0, ..row };
                let editing = self.edit.as_ref().is_some_and(|(id, _, _)| *id == t.added_ms);
                p.round_rect(row.inset(1.5), 9.0, if editing { faint(theme.accent, 0x28) } else { faint(theme.text, if t.done { 0x0b } else { 0x15 }) });
                if editing { p.round_rect_stroke(row.inset(1.5), 9.0, 1.0, theme.accent_ink()); }
                self.draw_task(p, RectF { w: (row.w - 39.0).max(0.0), ..row }, seen, i, now, hits);
                p.icon('\u{E70F}', edit_rect, 13.0, theme.subtext);
                hits.push(HitRegion { rect: RectF { y: seen.y, h: seen.h, ..edit_rect }, action: Action::Todo(TodoAction::Edit(t.added_ms, t.done)), drag: false });
            } else {
                let label = match g { Group::Overdue => tr("Overdue"), Group::Today => tr("Today"), Group::Upcoming => tr("Upcoming"), Group::NoDate => tr("No date"), Group::Completed => tr("Completed") };
                let clear = g == Group::Completed && self.search.text.trim().is_empty() && self.edit.is_none() && seen.h >= 28.0;
                if clear {
                    let button = RectF { x: row.x + row.w - 98.0, y: seen.y + 2.0, w: 96.0, h: seen.h - 4.0 };
                    let count = self.items.len() - self.open_count();
                    let text = if self.confirm_clear { tr("Clear?").to_owned() } else { format!("{} ({count})", tr("Clear")) };
                    let color = if self.confirm_clear { DANGER } else { theme.subtext };
                    p.round_rect(button, 7.0, faint(color, 0x1c));
                    p.text(&text, button, &TextStyle { size: 12.0, weight: 600, color, align: Align::Center, ..Default::default() });
                    hits.push(HitRegion { rect: button, action: Action::Todo(TodoAction::ClearDone), drag: false });
                }
                p.text(label, RectF { x: row.x + 7.0, w: (row.w - if clear { 110.0 } else { 14.0 }).max(0.0), ..row }, &TextStyle { size: 13.0, weight: 600, color: if g == Group::Overdue { DANGER } else { theme.subtext }, ..Default::default() });
            }
        }
        p.pop_clip();
        if height > list.h && list.h > 0.0 {
            let h = (list.h * list.h / height).max(12.0).min(list.h);
            let y = list.y + (list.h - h) * self.scroll / (height - list.h);
            p.round_rect(RectF { x: list.x + list.w - 4.0, y, w: 3.0, h }, 1.5, faint(theme.text, 0x5a));
        }
    }


    fn draw_write(&self, p: &mut Painter, r: RectF, now: i64, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        if self.full_view {
            p.round_rect(r, 10.0, faint(theme.text, 0x19));
            if self.field.active() { p.round_rect_stroke(r.inset(0.5), 10.0, 1.0, theme.accent_ink()); }
        } else if p.notch_arcade() {
            let edge = if self.field.active() { theme.accent_ink() } else { ace::EDGE };
            ace::stock(p, r, r.h / 2.0, if self.field.active() { ace::SELECTED } else { ace::SURFACE }, edge);
        } else {
            p.round_rect(r, r.h / 2.0, faint(theme.text, if self.field.active() { 0x2A } else { 0x17 }));
        }
        p.icon(GLYPH_ADD, RectF { x: r.x + 10.0, w: 14.0, ..r }, 10.0, theme.accent);
        // While typing, the day that is understood shows at the end.
        let typed = parse(&self.field.text, now).and_then(|(_, due)| due);
        let due = self.new_date.map_or(typed, |day| day.resolve(now, typed));
        let when = if self.full_view && !self.field.active() && self.new_date.is_none() && self.field.text.is_empty() && r.w > 330.0 {
            Some("Ctrl+N".to_owned())
        } else {
            due.filter(|_| self.field.active() || self.new_date.is_some()).map(|at| format!("{}  ·  Enter", when_text(at, now)))
        };
        let st = TextStyle { size: 11.5, color: theme.subtext, align: Align::Right, ..TextStyle::default() };
        let usable = (r.w - 43.0).max(0.0);
        let when_w = when.as_ref().map_or(0.0, |w| date_width(usable, p.text_width(w, &st).ceil() + 12.0, 128.0));
        self.field.draw(p, RectF { x: r.x + 31.0, w: usable - when_w, ..r }, tr("Add a task, e.g. Pay rent friday"), 12.5);
        if let Some(w) = &when {
            p.text(w, RectF { x: r.x + r.w - 14.0 - when_w, w: when_w, ..r }, &st);
        }
        hits.push(HitRegion { rect: r, action: Action::Todo(TodoAction::Write), drag: false });
    }

    fn draw_task(&self, p: &mut Painter, row: RectF, seen: RectF, i: usize, now: i64, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let t = &self.items[i];
        // Keep the full-window model and input identity intact. The print
        // cue belongs only to an already-completed row in the small island.
        if t.done && p.notch_arcade() && !self.full_view {
            p.round_rect(row.inset(0.5), 6.0, ace::SURFACE);
            p.round_rect(RectF { x: row.x + 1.0, y: row.y + 4.0, w: 1.5, h: (row.h - 8.0).max(0.0) }, 0.5, theme.accent_ink());
        }
        let tick = RectF { w: BOX_W, ..row };
        let mut tick_size = 14.0;
        if p.notch_arcade() && !self.full_view {
            if let Some(receipt) = self.toggle_receipt.filter(|r| r.id == t.added_ms && r.done == t.done) {
                let motion = crate::window::motion::enabled();
                let ink = receipt.ink(receipt_time(), motion);
                if ink > 0.0 {
                    // An undone task gets only a neutral return mark, not a success stamp.
                    let edge = if t.done { ace::GOLD } else { theme.subtext };
                    let a = (0xBC as f32 * ink).round() as u8;
                    p.round_rect_stroke(row.inset(1.5), 6.0, 1.2, faint(edge, a));
                    if t.done && receipt.animated && motion { tick_size += ink * 3.0; }
                }
            }
        }
        p.icon(if t.done { GLYPH_TICKED } else { GLYPH_OPEN }, tick, tick_size, if t.done { theme.accent } else { theme.text });
        let remove = RectF { x: row.x + row.w - REMOVE_W, w: REMOVE_W, ..row };
        p.icon(if self.full_view { '\u{E74D}' } else { GLYPH_REMOVE }, remove, if self.full_view { 12.0 } else { 10.0 }, theme.subtext);
        let late = overdue(t, now);
        let due = t.due.filter(|_| !t.done).map(|at| when_text(at, now));
        let due_st = TextStyle { size: 11.5, color: if late { DANGER } else { theme.subtext }, align: Align::Right, ..TextStyle::default() };
        let text_x = row.x + BOX_W + 4.0;
        let usable = (remove.x - text_x - 6.0).max(0.0);
        let due_w = due.as_ref().map_or(0.0, |d| date_width(usable, p.text_width(d, &due_st).ceil() + 8.0, 96.0));
        let text_w = usable - due_w;
        let st = TextStyle { size: if self.full_view { 14.0 } else { 13.0 }, color: if t.done { theme.subtext } else { theme.text }, ..TextStyle::default() };
        p.text(&t.text, RectF { x: text_x, w: text_w, ..row }, &st);
        if self.full_view && t.done {
            let width = p.text_width(&t.text, &st).min(text_w);
            p.round_rect(RectF { x: text_x, y: row.y + row.h * 0.53, w: width, h: 1.0 }, 0.5, faint(theme.subtext, 0xb0));
        }
        if let Some(d) = &due {
            p.text(d, RectF { x: remove.x - due_w - 4.0, w: due_w, ..row }, &due_st);
        }
        // The text and the box both tick; only the parts on view are clickable.
        let clip = |r: RectF| RectF { y: seen.y, h: seen.h, ..r };
        hits.push(HitRegion { rect: clip(RectF { w: remove.x - row.x, ..row }), action: Action::Todo(TodoAction::Toggle(t.added_ms, t.done)), drag: false });
        hits.push(HitRegion { rect: clip(remove), action: Action::Todo(TodoAction::Remove(t.added_ms, t.done)), drag: false });
    }

    fn draw_done_line(&self, p: &mut Painter, row: RectF, seen: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let done = self.items.len() - self.open_count();
        let receipt_ink = if p.notch_arcade() && !self.full_view {
            self.toggle_receipt.filter(|r| r.done && self.items.iter().any(|t| t.added_ms == r.id && t.done))
                .map_or(0.0, |r| r.ink(receipt_time(), crate::window::motion::enabled()))
        } else { 0.0 };
        // If completed tasks are folded or off-screen, the count itself
        // receives the small print impression. Never move its hit target.
        if receipt_ink > 0.0 && row.w > 90.0 {
            let box_rect = RectF { x: row.x + 1.0, w: row.w - 80.0, ..row }.inset(1.0);
            p.round_rect(box_rect, 6.0, faint(ace::CHERRY, (0x68 as f32 * receipt_ink) as u8));
            p.round_rect_stroke(box_rect, 6.0, 1.0, faint(ace::GOLD, (0xD0 as f32 * receipt_ink) as u8));
        }
        p.icon(if self.show_done { GLYPH_UNFOLDED } else { GLYPH_FOLDED }, RectF { w: BOX_W, ..row }, 10.0, theme.subtext);
        let st = TextStyle { size: 12.0, weight: 600, color: if receipt_ink > 0.0 { theme.text } else { theme.subtext }, ..TextStyle::default() };
        p.text(&trf("{} done", &[&done]), RectF { x: row.x + BOX_W + 4.0, w: row.w - BOX_W - 90.0, ..row }, &st);
        let fold = RectF { y: seen.y, h: seen.h, w: row.w - 80.0, ..row };
        hits.push(HitRegion { rect: fold, action: Action::Todo(TodoAction::ShowDone), drag: false });
        if self.show_done {
            let b = RectF { x: row.x + row.w - 70.0, y: row.y + 3.0, w: 66.0, h: row.h - 6.0 };
            p.round_rect(b, b.h / 2.0, faint(theme.text, 0x1C));
            p.text(if self.confirm_clear { tr("Clear?") } else { tr("Clear") }, b, &TextStyle { size: 11.5, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() });
            let top = b.y.max(seen.y);
            let bottom = (b.y + b.h).min(seen.y + seen.h);
            if bottom > top {
                hits.push(HitRegion { rect: RectF { y: top, h: bottom - top, ..b }, action: Action::Todo(TodoAction::ClearDone), drag: false });
            }
        }
    }

    fn draw_list(&mut self, p: &mut Painter, list: RectF, now: i64, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        self.list = list;
        if self.items.is_empty() {
            let st = TextStyle { size: 12.5, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
            p.text(tr("Nothing to do"), RectF { h: ROW_H, ..list }, &st);
            return;
        }
        let open = self.open_count();
        let done = self.items.len() - open;
        // The open tasks, the "done" line, and the done tasks while unfolded.
        let rows: Vec<Option<usize>> = (0..open).map(Some).chain((done > 0).then_some(None)).chain((open..self.items.len()).filter(|_| self.show_done).map(Some)).collect();
        let all = rows.len() as f32 * (ROW_H + ROW_GAP) - ROW_GAP;
        self.scroll = self.scroll.min(all - list.h).max(0.0);
        p.push_clip(list);
        for (k, what) in rows.iter().enumerate() {
            let row = RectF { y: list.y + k as f32 * (ROW_H + ROW_GAP) - self.scroll, h: ROW_H, ..list };
            if row.y + row.h <= list.y || row.y >= list.y + list.h {
                continue;
            }
            let top = row.y.max(list.y);
            let seen = RectF { y: top, h: (row.y + row.h).min(list.y + list.h) - top, ..row };
            match what {
                Some(i) => self.draw_task(p, row, seen, *i, now, hits),
                None => self.draw_done_line(p, row, seen, hits),
            }
        }
        p.pop_clip();
    }
}

impl TodoPanel {
    pub(crate) fn ensure_loaded(&mut self) {
        if self.snapshot.is_none() && self.problem.is_none() {
            let path = self.file.clone().unwrap_or_else(|| data_dir().join("todos.json"));
            self.load(path);
        }
    }

    pub(crate) fn desktop_snapshot(&self) -> (Vec<Todo>, Option<&'static str>) {
        let problem = self.problem.map(|p| match p {
            Problem::Read => k!("That file can't be read"),
            Problem::Save => k!("It couldn't be saved"),
        });
        (self.items.clone(), problem)
    }

    pub(crate) fn desktop_add(&mut self, text: &str) -> bool {
        self.ensure_loaded();
        if self.problem.is_some() {
            return false;
        }
        self.add(text, remind::now())
    }

    pub(crate) fn desktop_toggle(&mut self, id: u64, was_done: bool) -> bool {
        self.ensure_loaded();
        if self.problem.is_some() || self.edit.as_ref().is_some_and(|(edited, _, _)| *edited == id) {
            return false;
        }
        self.toggle(id, was_done)
    }

    pub(crate) fn desktop_remove(&mut self, id: u64, was_done: bool) -> bool {
        self.ensure_loaded();
        if self.problem.is_some() || self.edit.as_ref().is_some_and(|(edited, _, _)| *edited == id) {
            return false;
        }
        self.remove(id, was_done)
    }

    pub(crate) fn desktop_clear_done(&mut self) -> bool {
        self.ensure_loaded();
        if self.problem.is_some() || self.edit.is_some() || !self.items.iter().any(|t| t.done) {
            return false;
        }
        self.commit(self.items.iter().filter(|t| !t.done).cloned().collect())
    }

    pub(crate) fn desktop_retry(&mut self) {
        if self.problem.is_some()
            && let Some(f) = self.file.clone()
        {
            self.load(f);
        }
    }
}

impl Panel for TodoPanel {
    fn id(&self) -> PanelId {
        PanelId::Todo
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn set_motion_pace(&mut self, _pace: f32) {
        // A changed animation configuration must not resume an old receipt.
        self.toggle_receipt = None;
    }

    fn on_visibility(&mut self, visible: bool) {
        if !visible { self.toggle_receipt = None; }
    }

    fn on_open(&mut self, _ctx: &mut Ctx) {
        self.toggle_receipt = None;
        if self.snapshot.is_none() && self.problem.is_none() {
            let path = self.file.clone().unwrap_or_else(|| data_dir().join("todos.json"));
            self.load(path);
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.setup_ime_composing = false;
        self.field.release();
        self.search = Default::default();
        if let Some((_, _, f)) = self.edit.as_mut() { f.let_go(); }
        self.full_view = false;
        self.removed.clear();
        if self.field.text.trim().is_empty() { self.new_date = None; }
        self.confirm_clear = false;
        self.toggle_receipt = None;
        self.scroll = 0.0;
    }

    // Preserve even unsubmitted whitespace and edits when setup, not a user, closes us.
    fn setup_blocks_close(&self) -> bool {
        // prepare_remove already rejects ordinary drafts and edit sessions.
        self.setup_ime_composing || (!self.field.text.is_empty() && self.field.text.trim().is_empty())
    }
    fn on_text_composition(&mut self, active: bool) -> bool { self.setup_ime_composing = active; false }

    fn prepare_remove(&mut self) -> bool { self.field.text.trim().is_empty() && self.edit.is_none() }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        self.full_view = false;
        if !p.notch_arcade() || self.toggle_receipt.is_some_and(|r| r.cancel(receipt_time(), crate::window::motion::enabled())) {
            self.toggle_receipt = None;
        }
        if let Some(problem) = self.problem {
            let r = RectF { h: WRITE_H, ..area };
            let retry = RectF { x: r.x + (r.w - 78.0).max(0.0), w: 78.0_f32.min(r.w), ..r };
            let msg = match problem { Problem::Read => tr("That file can't be read"), Problem::Save => tr("It couldn't be saved") };
            let color = p.theme.text;
            p.text(msg, RectF { w: (r.w-retry.w-4.0).max(0.0), ..r }, &TextStyle { size:12.0, color, ..Default::default() });
            p.round_rect(retry, 12.0, faint(color, 0x24));
            p.text(tr("Retry"), retry, &TextStyle {size:12.0,color,align:Align::Center,..Default::default()});
            hits.push(HitRegion { rect:retry,action:Action::Todo(TodoAction::Retry),drag:false });
            return;
        }
        let now = remind::now();
        let button = RectF { x: area.x + area.w - 34.0, y: area.y, w: 34.0, h: WRITE_H };
        self.draw_write(p, RectF { h: WRITE_H, w: (area.w - 42.0).max(0.0), ..area }, now, hits);
        if p.notch_arcade() {
            ace::stock(p, button, 11.0, ace::SURFACE, ace::EDGE);
        } else {
            p.round_rect(button, 11.0, faint(p.theme.text, 0x20));
        }
        p.icon('\u{E740}', button, 13.0, p.theme.text);
        hits.push(HitRegion { rect: button, action: Action::Todo(TodoAction::OpenFull), drag: false });
        let list = RectF { y: area.y + WRITE_H + GAP, h: area.h - WRITE_H - GAP, ..area };
        self.draw_list(p, list, now, hits);
    }

    fn draw_detached(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let pad = 22.0_f32.min(area.w * 0.05);
        let a = RectF { x: area.x + pad, y: area.y + 12.0, w: (area.w - 2.0*pad).max(0.0), h: (area.h-24.0).max(0.0) };
        if self.problem.is_some() { self.draw(p, a, hits); self.full_view = true; return; }
        self.full_view = true;
        if self.toggle_receipt.is_some_and(|r| r.cancel(receipt_time(), crate::window::motion::enabled())) {
            self.toggle_receipt = None;
        }
        let title = RectF { h: 40.0, ..a };
        let count = self.items.len();
        let done = count - self.open_count();
        let pct = if count == 0 { 0.0 } else { done as f32 / count as f32 };
        p.text(tr("Todo"), RectF { w: a.w * 0.42, ..title }, &TextStyle { size: 26.0, weight: 600, color: theme.text, ..Default::default() });
        let metric = RectF { x: a.x + a.w * 0.56, w: a.w * 0.44, h: 24.0, ..a };
        p.text(&format!("{}  ·  {}%", trf("{} done", &[&done]), (pct * 100.0).round()), metric, &TextStyle { size: 16.0, weight: 600, color: theme.text, align: Align::Right, ..Default::default() });
        let meter = RectF { y: a.y+29.0, h: 6.0, ..metric };
        p.round_rect(meter, 3.0, faint(theme.text, 0x26));
        if pct > 0.0 { p.round_rect(RectF { w: meter.w*pct, ..meter }, 3.0, theme.accent); }
        if let Some(receipt) = self.toggle_receipt {
            let ink = receipt.ink(receipt_time(), crate::window::motion::enabled());
            let color = if receipt.done { theme.accent_ink() } else { theme.subtext };
            p.round_rect_stroke(meter.inset(-2.0), 5.0, 1.0, faint(color, (200.0 * ink) as u8));
        }
        let write = RectF { y: a.y + 52.0, h: 40.0, ..a };
        let now = remind::now();
        let add = RectF { x: write.x+write.w-70.0, w: 70.0, ..write };
        if let Some((_, _, field)) = self.edit.as_ref() {
            let cancel = RectF { x: add.x - 72.0, w: 67.0, ..add };
            let field_rect = RectF { w: (cancel.x-write.x-8.0).max(0.0), ..write };
            p.round_rect(field_rect, 10.0, faint(theme.text, 0x24));
            if field.active() { p.round_rect_stroke(field_rect.inset(0.5), 10.0, 1.0, theme.accent_ink()); }
            field.draw(p, field_rect.inset(9.0), tr("Edit"), 13.0);
            hits.push(HitRegion { rect: field_rect, action: Action::Todo(TodoAction::FocusEdit), drag: false });
            Self::big_button(p,cancel,tr("Cancel"),false,TodoAction::CancelEdit,hits);
            Self::big_button(p,add,tr("Save"),true,TodoAction::Add,hits);
        } else {
            self.draw_write(p, RectF { w: (write.w-78.0).max(0.0), ..write }, now, hits);
            Self::big_button(p,add,tr("Add"),true,TodoAction::Add,hits);
        }
        let dates = RectF { y: write.y + write.h + 7.0, h: 28.0, ..a };
        let choice = if self.edit.is_some() { self.edit_date } else { self.new_date };
        let chip_w = ((dates.w - 120.0) / 3.0).min(104.0).max(0.0);
        for (i, day) in [QuickDate::Today, QuickDate::Tomorrow, QuickDate::NoDate].into_iter().enumerate() {
            let r = RectF { x: dates.x + (chip_w + 5.0) * i as f32, w: chip_w, ..dates };
            Self::big_button(p, r, tr(day.label()), choice == Some(day), TodoAction::Due(day), hits);
        }
        let side = RectF { x: dates.x + dates.w - 98.0, w: 98.0, ..dates };
        if !self.removed.is_empty() {
            Self::big_button(p, side, &format!("{} ({})", tr("Undo"), self.removed.len()), false, TodoAction::Undo, hits);
        } else if let Some((id, _, field)) = &self.edit {
            let typed = parse(&field.text, now).and_then(|(_, due)| due);
            let previous = self.items.iter().find(|t| t.added_ms == *id).and_then(|t| t.due);
            let due = choice.map_or(typed.or(previous), |day| day.resolve(now, typed));
            let available = (dates.w - (chip_w + 5.0) * 3.0).max(0.0);
            if let Some(at) = due {
                let r = RectF { x: dates.x + dates.w - available, w: available, ..dates };
                p.text(&when_text(at, now), r, &TextStyle { size: 12.0, align: Align::Right, color: theme.subtext, ..Default::default() });
            }
        }
        let controls = RectF { y: dates.y + dates.h + 15.0, h: 33.0, ..a };
        let sw = (controls.w*0.38).min(280.0);
        let search = RectF { w: sw, ..controls };
        let clear = self.search.draw_search(p, search);
        hits.push(HitRegion { rect: RectF { w: sw - clear.map_or(0.0, |r| r.w), ..search }, action: Action::Todo(TodoAction::Search), drag: false });
        if let Some(rect) = clear { hits.push(HitRegion { rect, action: Action::Todo(TodoAction::ClearSearch), drag: false }); }
        let set = [(Filter::All, count), (Filter::Open, count - done), (Filter::Completed, done)];
        let right = controls.x + controls.w;
        let chip = ((controls.w-sw-22.0)/3.0).max(0.0).min(115.0);
        for (i, (filter, n)) in set.into_iter().enumerate() {
            let r = RectF { x: right - (chip+5.0)*(3-i) as f32 + 5.0, w: chip, ..controls };
            let label = tr(filter.label());
            let counted = format!("{label}  {n}");
            let fits = p.text_width(&counted, &TextStyle { size: 12.5, weight: 600, ..Default::default() }) < chip - 10.0;
            Self::big_button(p, r, if fits { &counted } else { label }, filter == self.filter, TodoAction::Filter(filter), hits);
        }
        let mut y = controls.y + controls.h + 6.0;
        if self.action_error {
            p.text(tr("Couldn't update the task."), RectF { y, h: 22.0, ..a }, &TextStyle { size: 12.0, color: DANGER, ..Default::default() });
            y += 22.0;
        }
        self.full_list(p, RectF { y, h: (a.y+a.h-y).max(0.0), ..a }, now, hits);
    }


    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Todo(a) = a else { return false };
        if matches!(a, TodoAction::Retry) {
            if let Some(f) = self.file.clone() { self.load(f); return true }
            return false;
        }
        if self.problem.is_some() { return false }
        // This result requests a repaint, not a save ACK. A newly refused write must show Retry now.
        self.action_error = false;
        if *a != TodoAction::ClearDone { self.confirm_clear = false; }
        match a {
            TodoAction::Retry | TodoAction::OpenFull => return false,
            TodoAction::Write => { self.search.let_go(); self.field.focus(ctx.hwnd); if let Some((_, _, f)) = self.edit.as_mut() { f.let_go(); } },
            TodoAction::ClearSearch | TodoAction::Search => {
                if *a == TodoAction::ClearSearch { self.search.text.clear(); self.scroll = 0.0; }
                self.field.let_go();
                if let Some((_, _, f)) = self.edit.as_mut() { f.let_go(); }
                self.search.focus(ctx.hwnd);
            }
            TodoAction::Due(day) => {
                self.search.let_go();
                let choice = if let Some((_, _, field)) = &mut self.edit {
                    field.focus(ctx.hwnd);
                    &mut self.edit_date
                } else {
                    self.field.focus(ctx.hwnd);
                    &mut self.new_date
                };
                *choice = (*choice != Some(*day)).then_some(*day);
            }
            TodoAction::Undo => {
                if !self.undo_removal() { self.action_error = true; }
            }
            TodoAction::Add => { self.submit(ctx.hwnd); },
            TodoAction::Filter(filter) => { self.filter = *filter; self.scroll = 0.0; self.confirm_clear = false; },
            TodoAction::Edit(id, done) => {
                if let Some((current, _, f)) = self.edit.as_mut() { if *current == *id { self.field.let_go(); self.search.let_go(); f.focus(ctx.hwnd); return true; } self.action_error = true; return true; }
                if let Some(t) = self.items.iter().find(|t| t.added_ms == *id && t.done == *done) {
                    self.field.let_go(); self.search.let_go();
                    let mut f = Field::default(); f.text = t.text.clone(); f.focus(ctx.hwnd);
                    self.edit_date = None;
                    self.edit = Some((*id, *done, f));
                }
            },
            TodoAction::FocusEdit => { self.field.let_go(); self.search.let_go(); if let Some((_, _, f)) = self.edit.as_mut() { f.focus(ctx.hwnd); } },
            TodoAction::CancelEdit => { self.edit = None; },
            TodoAction::Toggle(id, done) => {
                if self.edit.as_ref().is_some_and(|(edited, _, _)| edited == id) { self.action_error = true; return true; }
                return self.toggle_with_receipt(*id, *done, ctx.cfg.notch_arcade_ace(), ctx.cfg.taskbar.speed.pace(), crate::window::motion::enabled()) || self.problem.is_some();
            },
            TodoAction::Remove(id, done) => { if self.edit.as_ref().is_some_and(|(edited, _, _)| edited == id) { self.action_error = true; return true; } return self.remove(*id, *done) || self.problem.is_some(); },
            TodoAction::ShowDone => { self.show_done = !self.show_done; self.confirm_clear = false; }
            TodoAction::ClearDone => return self.clear_done() || self.problem.is_some(),
        }
        true
    }

    fn on_event(&mut self, _e: &AppEvent, _ctx: &mut Ctx) -> bool {
        false
    }

    fn on_char(&mut self, c: char, ctx: &mut Ctx) -> bool {
        if self.problem.is_some() { return false; }
        self.action_error = false;
        self.confirm_clear = false;
        if self.full_view && self.search.active() {
            self.search.type_char(c);
            if matches!(c, '\r' | '\u{1b}') { self.search.let_go(); }
            self.scroll = 0.0;
            return true;
        }
        if self.full_view && self.edit.as_ref().is_some_and(|(_, _, f)| f.active()) {
            if c == '\r' { self.submit(ctx.hwnd); }
            else if c == '\u{1b}' { self.edit = None; }
            else if let Some((_, _, f)) = self.edit.as_mut() { f.type_char_bounded(c, 256); }
            return true;
        }
        if !self.field.active() { return false; }
        match c {
            '\r' => { self.submit(ctx.hwnd); }
            '\u{1b}' if self.field.text.is_empty() => { self.new_date = None; self.field.release(); }
            '\u{1b}' => { self.new_date = None; self.field.text.clear(); }
            c => self.field.type_char_bounded(c, 256),
        }
        true
    }

    fn has_transient_input(&self) -> bool { self.field.active() || self.search.active() || self.edit.as_ref().is_some_and(|(_, _, f)| f.active()) }

    fn on_detached_focus_lost(&mut self) {
        self.setup_ime_composing = false;
        self.field.let_go(); self.search.let_go();
        if let Some((_, _, f)) = self.edit.as_mut() { f.let_go(); }
        self.confirm_clear = false;
    }

    fn tick_ms(&self) -> Option<u32> {
        // Reuse the open-panel timer and only for the bounded local receipt.
        // A stationary reduced-motion receipt needs just one expiry repaint.
        let Some(r) = self.toggle_receipt else { return Some(30_000); };
        let left = r.remaining(receipt_time()).max(1) as u32;
        Some(if r.animated && crate::window::motion::enabled() { left.min(33) } else { left })
    }
    fn on_key_with_modifiers(&mut self, key: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY, shift: bool, ctrl: bool, _ctx: &mut Ctx) -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
        // TranslateMessage sends Ctrl+Backspace as U+007F; consume it only in on_char.
        if key == VK_ESCAPE && !self.has_transient_input() && self.edit.is_some() { self.edit = None; return true; }
        if self.full_view && ctrl && !shift && key.0 == b'Z' as u16 && !self.has_transient_input() && !self.removed.is_empty() {
            return self.undo_removal() || self.problem.is_some();
        }
        if self.full_view && !self.has_transient_input() && let Some(next) = page_target(key,self.scroll,self.list.h) {
            self.scroll = next;
            return true;
        }
        false
    }

    fn on_hover(&mut self, x: f32, y: f32) {
        self.over_list = self.list.contains(x, y);
    }

    fn holds_open(&self) -> bool {
        self.field.has_keyboard() || self.search.has_keyboard() || self.edit.as_ref().is_some_and(|(_, _, f)| f.has_keyboard())
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        if !self.over_list {
            return false;
        }
        self.confirm_clear = false;
        self.scroll -= delta as f32 / 120.0 * WHEEL_STEP;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::words::DAY_MIN;

    /// A Monday, 14:05, in minutes of local time.
    const NOW: i64 = 20_794 * DAY_MIN + 14 * 60 + 5;

    fn panel(name: &str) -> TodoPanel {
        let mut t = TodoPanel::new();
        t.load(kept::test_file(name));
        t
    }

    #[test]
    fn receipt_only_follows_a_durable_toggle_at_the_stable_id() {
        let mut t = panel("impact-receipt");
        assert!(t.add("Review notes", 0));
        let id = t.items[0].added_ms;
        assert!(t.toggle_with_receipt(id, false, true, 1.0, true));
        assert!(matches!(t.toggle_receipt, Some(r) if r.id == id && r.done));
        assert!(!t.toggle_with_receipt(id, false, true, 1.0, true));
        assert!(t.toggle_receipt.is_none());
        assert!(t.toggle_with_receipt(id, true, true, 1.0, false));
        assert!(matches!(t.toggle_receipt, Some(r) if r.id == id && !r.done && !r.animated));
        // No receipt for a plain compact commit or a refused save.
        assert!(t.toggle_with_receipt(id, false, false, 1.0, true));
        assert!(t.toggle_receipt.is_none());
        t.snapshot = None;
        assert!(!t.toggle_with_receipt(id, true, true, 1.0, true));
        assert!(t.toggle_receipt.is_none());
    }

    #[test]
    fn hiding_or_reconfiguring_cancels_receipts_not_tasks() {
        let mut t = TodoPanel::arcade_impact_fixture(true);
        let original = t.items.iter().map(|t| (t.added_ms, t.done)).collect::<Vec<_>>();
        assert!(t.toggle_receipt.is_some());
        t.on_visibility(true);
        assert!(t.toggle_receipt.is_some());
        t.on_visibility(false);
        assert!(t.toggle_receipt.is_none());
        assert_eq!(t.tick_ms(), Some(30_000));
        t.toggle_receipt = Some(ToggleReceipt::new(1, true, 0, 1.0, true));
        t.set_motion_pace(0.6);
        assert!(t.toggle_receipt.is_none());
        assert_eq!(t.items.iter().map(|t| (t.added_ms, t.done)).collect::<Vec<_>>(), original);
    }

    #[test]
    fn receipt_fades_bounded_by_pace_or_stays_still_with_reduced_motion() {
        for (pace, len) in [(0.6, 264), (1.0, 440), (1.5, 660)] {
            let r = ToggleReceipt::new(1, true, 100, pace, true);
            assert_eq!(r.length, len);
            assert!(r.ink(100, true) > r.ink(150, true));
            assert_eq!(r.ink(100 + len - 1, false), 1.0);
            assert_eq!(r.ink(100 + len, true), 0.0);
            assert!(r.cancel(100, false));
            assert!(!r.cancel(100, true));
            assert!(r.cancel(100 + len, true));
        }
        let r = ToggleReceipt::new(1, false, 100, 0.6, false);
        assert_eq!(r.ink(250, true), 1.0);
        assert!(!r.cancel(250, true)); // a stationary cue never begins moving
        assert_eq!(r.ink(540, true), 0.0);
    }

    fn texts(t: &TodoPanel) -> Vec<(&str, bool)> {
        t.items.iter().map(|i| (i.text.as_str(), i.done)).collect()
    }

    #[test]
    fn quick_dates_and_undo_preserve_task_identity_and_reject_stale_restores() {
        let mut t = panel("todo-quick-undo");
        t.full_view = true;
        let start = NOW.div_euclid(DAY_MIN) * DAY_MIN;
        assert_eq!(QuickDate::Today.resolve(NOW, None), Some(start + DAY_MIN - 1));
        assert_eq!(QuickDate::Tomorrow.resolve(NOW, Some(start + 60)), Some(start + DAY_MIN + 60));
        assert_eq!(QuickDate::NoDate.resolve(NOW, Some(NOW)), None);
        assert!(t.add_with_date("Book", NOW, Some(QuickDate::Tomorrow)));
        let task = t.items[0].clone();
        assert_eq!(task.due, Some(start + 2 * DAY_MIN - 1));
        assert!(t.remove(task.added_ms, false));
        assert!(t.undo_removal());
        assert!(!t.undo_removal());
        assert_eq!(t.items, [task.clone()]);
        assert!(t.toggle_with_receipt(task.added_ms, false, false, 1.0, false));
        assert!(t.toggle_receipt.is_some_and(|r| !r.animated && r.done));
        assert!(t.clear_done() && t.clear_done());
        assert!(t.items.is_empty());
        assert!(t.undo_removal());
        assert_eq!(t.items[0].due, task.due);
        assert!(t.items[0].done);
        assert!(t.remove(task.added_ms, true));
        assert!(t.add("Different task", NOW));
        assert!(!t.undo_removal());
        assert_eq!(texts(&t), [("Different task", false)]);
        assert!(t.remove(t.items[0].added_ms, false));
        let path = kept::test_file("todo-quick-undo");
        std::fs::write(&path, b"[ ]").unwrap();
        assert!(!t.undo_removal());
        assert!(t.items.is_empty() && t.problem == Some(Problem::Save));
        assert_eq!(std::fs::read(&path).unwrap(), b"[ ]");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn what_is_added_is_there_next_time() {
        let mut t = panel("todo-again");
        assert!(t.add("buy milk", NOW));
        assert!(t.add("pay rent friday", NOW));
        assert!(!t.add("   ", NOW));
        drop(t);
        let t = panel("todo-again");
        assert_eq!(texts(&t), [("Pay rent", false), ("buy milk", false)]);
        std::fs::remove_file(kept::test_file("todo-again")).unwrap();
    }

    #[test]
    fn clicking_the_old_row_after_sorting_does_not_change_another_task() {
        let mut t = panel("todo-r2-ids");
        assert!(t.add("a", NOW));
        let a = t.items[0].added_ms;
        assert!(t.add("b", NOW));
        let b = t.items[0].added_ms;
        assert!(t.toggle(a, false));
        assert!(!t.toggle(a, false)); // stale click cannot invert it back
        assert!(!t.remove(a, false));
        assert_eq!(texts(&t), [("b", false), ("a", true)]);
        t.show_done = true;
        assert!(t.clear_done()); // confirmation only
        assert_eq!(t.items.len(), 2);
        assert!(t.clear_done());
        assert_eq!(texts(&t), [("b", false)]);
        assert!(t.remove(b, false));
        assert!(!t.remove(b, false));
        std::fs::remove_file(kept::test_file("todo-r2-ids")).unwrap();
    }

    #[test]
    fn failed_read_or_external_edit_preserves_exact_file_and_draft() {
        let path = kept::test_file("todo-r2-protect");
        std::fs::write(&path, b"not a task list").unwrap();
        let mut t = TodoPanel::new();
        t.load(path.clone());
        assert_eq!(t.problem, Some(Problem::Read));
        assert!(!t.add("draft", NOW));
        assert_eq!(std::fs::read(&path).unwrap(), b"not a task list");
        std::fs::write(&path, b"[]").unwrap();
        t.load(path.clone());
        assert!(t.add("private synthetic task", NOW));
        let sealed = std::fs::read(&path).unwrap();
        assert!(sealed.starts_with(b"sealed:"));
        assert!(!String::from_utf8_lossy(&sealed).contains("private synthetic task"));
        let id = t.items[0].added_ms;
        t.field.text = "retained draft".into();
        std::fs::write(&path, b"[  ]").unwrap();
        assert!(!t.toggle(id, false));
        assert_eq!(t.problem, Some(Problem::Save));
        assert!(!t.items[0].done);
        assert_eq!(std::fs::read(&path).unwrap(), b"[  ]");
        t.load(path.clone()); // explicit retry does not replay the change
        assert!(t.items.is_empty());
        assert_eq!(t.field.text, "retained draft");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn due_hints_leave_the_edit_and_task_columns_readable() {
        for (width, reserve) in [(520.0 - 43.0,128.0), (520.0-30.0-4.0-26.0-6.0,96.0), (126.0,96.0)] {
            let hint = date_width(width, 2000.0, reserve);
            assert!(hint <= 150.0 && width-hint >= reserve);
        }
        assert_eq!(date_width(64.0,900.0,128.0),0.0);
    }

    #[test]
    fn oversized_and_invalid_task_files_are_never_replaced() {
        let path = kept::test_file("todo-r2-bounds");
        let mut t = TodoPanel::new();
        for bytes in [
            vec![b' '; 512 * 1024 + 1],
            serde_json::to_vec(&vec![Todo { text:"x".into(),due:Some(i64::MAX),done:false,added_ms:3 }; 2]).unwrap(),
        ] {
            std::fs::write(&path, &bytes).unwrap();
            t.load(path.clone());
            assert_eq!(t.problem, Some(Problem::Read));
            assert!(!t.add("no", NOW));
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn date_groups_and_search_keep_model_order_and_ignore_case() {
        let task = |text: &str, due, done| Todo { text: text.into(), due, done, added_ms: 3 };
        for (t, g) in [
            (task("Pay rent", Some(NOW-1), false), Group::Overdue),
            (task("Buy milk", Some(NOW+1), false), Group::Today),
            (task("Call team", Some(NOW+DAY_MIN), false), Group::Upcoming),
            (task("Read", None, false), Group::NoDate),
            (task("Pay rent", Some(NOW-1), true), Group::Completed),
        ] { assert_eq!(group(&t,NOW),g); }
        assert!(visible(&task("Pay rent",None,false),Filter::Open," PAY "));
        assert!(!visible(&task("Pay rent",None,false),Filter::Completed,"pay"));
        assert!(visible(&task("Pay rent",None,true),Filter::Completed,"pay"));
        assert!(!visible(&task("Pay rent",None,true),Filter::All,"milk"));
    }

    #[test]
    fn full_clear_does_not_remove_completed_items_hidden_by_search_or_draft() {
        let mut t = panel("todo-full-clear");
        assert!(t.add("Pay rent",NOW)); let id=t.items[0].added_ms;
        assert!(t.toggle(id,false));
        t.full_view=true; t.search.text="other".into();
        assert!(!t.clear_done()); assert!(t.items[0].done);
        t.search.text.clear(); assert!(t.clear_done()); assert_eq!(t.items.len(),1);
        assert!(t.clear_done()); assert!(t.items.is_empty());
        t.field.text="unsaved draft".into(); assert!(!t.prepare_remove());
        t.field.text.clear(); assert!(t.prepare_remove());
        t.field.text=" ".into();
        assert!(t.prepare_remove()); // unchanged explicit tray behavior
        assert!(t.setup_blocks_close()); // setup cannot discard even whitespace
        assert_eq!(t.field.text, " ");
        t.field.text.clear(); t.on_text_composition(true);
        assert!(t.setup_blocks_close()); t.on_text_composition(false);
        assert!(!t.setup_blocks_close());
        std::fs::remove_file(kept::test_file("todo-full-clear")).unwrap();
    }

    #[test]
    fn keyboard_scroll_accesses_offscreen_tasks() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_UP,VK_DOWN,VK_PRIOR,VK_NEXT,VK_HOME,VK_END,VK_RETURN};
        assert_eq!(page_target(VK_DOWN,0.0,210.0),Some(39.0));
        assert_eq!(page_target(VK_UP,10.0,210.0),Some(0.0));
        assert_eq!(page_target(VK_NEXT,39.0,210.0),Some(210.0));
        assert_eq!(page_target(VK_PRIOR,210.0,210.0),Some(39.0));
        assert_eq!(page_target(VK_HOME,400.0,210.0),Some(0.0));
        assert_eq!(page_target(VK_END,0.0,210.0),Some(f32::MAX));
        assert_eq!(page_target(VK_RETURN,0.0,210.0),None);
    }

    #[test]
    fn no_more_than_the_most_are_taken() {
        let mut t = TodoPanel::new();
        t.items = (0..MOST).map(|i| Todo { text: i.to_string(), due: None, done: false, added_ms: 0 }).collect();
        assert!(!t.add("one too many", NOW));
    }

}
