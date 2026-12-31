//! Multi-date calendar marking with Shift (range) and Control (toggle), plus
//! shared month-grid run geometry (pure).

use std::collections::BTreeSet;

use crate::platform::clock;
use crate::time::date::{CELLS, Day, YEARS};
use crate::i18n::{tr, trf};
use crate::layout::RectF;

/// Maximum dates marked in one selection so cross-year Shift+clicks stay bounded.
pub const MAX_MARKED: usize = 180;

/// Selection state for a calendar month grid: one focused `picked` day plus an
/// optional set of explicitly marked dates created with Shift or Control.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DayMarks {
    picked: Day,
    anchor: Option<Day>,
    explicit: bool,
    marked: BTreeSet<Day>,
}

impl DayMarks {
    pub fn new(today: Day) -> Self {
        Self { picked: today, anchor: Some(today), explicit: false, marked: BTreeSet::new() }
    }

    pub fn picked(&self) -> Day {
        self.picked
    }

    pub fn is_marked(&self, d: Day) -> bool {
        self.marked.contains(&d)
    }

    pub fn is_empty(&self) -> bool {
        self.marked.is_empty()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.marked.len()
    }

    /// Marked dates in chronological order.
    pub fn days(&self) -> Vec<Day> {
        self.marked.iter().copied().collect()
    }

    /// Resets to a single un-marked `day` (e.g. on open or Today).
    pub fn reset(&mut self, day: Day) {
        self.picked = day;
        self.anchor = Some(day);
        self.explicit = false;
        self.marked.clear();
    }

    /// Updates `picked` to `day` without clearing existing marks (e.g. daily rollover).
    pub fn set_picked(&mut self, day: Day) {
        self.picked = day;
        self.anchor = Some(day);
    }

    /// Plain click on `day`: clears multi-marks and picks `day`.
    pub fn pick_plain(&mut self, day: Day) {
        self.picked = day;
        self.anchor = Some(day);
        self.explicit = true;
        self.marked.clear();
    }

    /// Clears marked dates while staying on `picked`.
    pub fn clear_marks(&mut self) {
        self.marked.clear();
        self.anchor = Some(self.picked);
        self.explicit = false;
    }

    /// Restores marks handed off from another calendar surface (e.g. Dock flyout).
    pub fn set_from_handoff(&mut self, days: Vec<Day>, picked: Day) {
        self.marked = days.into_iter().take(MAX_MARKED).collect();
        self.picked = picked;
        self.anchor = Some(picked);
        self.explicit = !self.marked.is_empty();
    }

    /// Applies a pointer/keyboard click on `day` with Shift and Control modifiers.
    pub fn click(&mut self, day: Day, shift: bool, ctrl: bool) {
        match (shift, ctrl) {
            (false, false) => self.pick_plain(day),
            (false, true) => self.toggle_ctrl(day),
            (true, false) => self.range_shift(day, false),
            (true, true) => self.range_shift(day, true),
        }
    }

    fn toggle_ctrl(&mut self, day: Day) {
        if self.marked.is_empty() {
            // If the user previously clicked a specific day, include it as the
            // first marked day when Ctrl-clicking a second day.
            if self.explicit && self.picked != day {
                self.marked.insert(self.picked);
            }
            self.marked.insert(day);
            self.picked = day;
            self.anchor = Some(day);
            self.explicit = true;
            return;
        }
        if self.marked.remove(&day) {
            if self.marked.is_empty() {
                self.picked = day;
                self.anchor = Some(day);
                self.explicit = false;
            } else {
                if self.picked == day {
                    self.picked = nearest_day(&self.marked, day);
                }
                self.anchor = Some(self.picked);
            }
        } else if self.marked.len() < MAX_MARKED {
            self.marked.insert(day);
            self.picked = day;
            self.anchor = Some(day);
            self.explicit = true;
        }
    }

    fn range_shift(&mut self, day: Day, additive: bool) {
        let start = self.anchor.unwrap_or(self.picked);
        if !additive {
            self.marked.clear();
        }
        let s_num = start.number();
        let d_num = day.number();
        let step = if d_num >= s_num { 1 } else { -1 };
        let total = (d_num - s_num).abs() + 1;
        let mut last = start;
        for offset in 0..total {
            let candidate = Day::from_number(s_num + offset * step);
            if !self.marked.contains(&candidate) && self.marked.len() >= MAX_MARKED {
                break;
            }
            self.marked.insert(candidate);
            last = candidate;
        }
        self.picked = last;
        self.anchor = Some(start);
        self.explicit = true;
    }

    /// Keyboard arrow step (without Control): plain moves focus, Shift extends range.
    #[cfg(test)]
    pub fn step(&mut self, delta_days: i64, shift: bool) -> Day {
        self.step_with_modifiers(delta_days, shift, false)
    }

    /// Keyboard arrow step: Shift builds a range, Ctrl+Shift adds to existing marks,
    /// and Ctrl+Arrow moves focus without erasing marked dates.
    pub fn step_with_modifiers(&mut self, delta_days: i64, shift: bool, ctrl: bool) -> Day {
        let target = Day::from_number(self.picked.number() + delta_days);
        let clamped = if YEARS.contains(&target.year) { target } else { self.picked };
        if shift {
            self.click(clamped, true, ctrl);
        } else if ctrl && !self.marked.is_empty() {
            self.set_picked(clamped);
        } else {
            self.click(clamped, false, false);
        }
        self.picked
    }

    /// Short localized label for the marked count ("1 day marked", "4 days marked").
    pub fn count_label(&self) -> String {
        match self.marked.len() {
            0 => String::new(),
            1 => tr("1 day marked").into(),
            n => trf("{} days marked", &[&n]),
        }
    }

    /// Compact summary of the marked dates ("5 Jan – 8 Jan" or "5 Jan, 8 Jan, +2 more").
    pub fn summary(&self) -> String {
        let Some(&first) = self.marked.first() else { return String::new() };
        let Some(&last) = self.marked.last() else { return String::new() };
        if self.marked.len() == 1 {
            return clock::format_day(first, "ddd, d MMM");
        }
        if last.number() - first.number() + 1 == self.marked.len() as i64 {
            return format!("{} \u{2013} {}", clock::format_day(first, "d MMM"), clock::format_day(last, "d MMM"));
        }
        let shown: Vec<String> = self.marked.iter().take(3).map(|d| clock::format_day(*d, "d MMM")).collect();
        let extra = self.marked.len().saturating_sub(3);
        if extra == 0 {
            shown.join(", ")
        } else {
            format!("{}, {}", shown.join(", "), trf("+{} more", &[&extra]))
        }
    }
}

fn nearest_day(set: &BTreeSet<Day>, target: Day) -> Day {
    let t = target.number();
    set.iter().copied().min_by_key(|d| ((d.number() - t).abs(), d.number())).unwrap_or(target)
}

/// Contiguous horizontal marked-date runs across the 7×6 month `days` grid,
/// returned as rectangles inside `grid` sized around each cell's `mark` pill.
pub fn run_rects(days: &[Day; CELLS], marks: &DayMarks, grid: RectF, mark: (f32, f32)) -> Vec<RectF> {
    if marks.is_empty() {
        return Vec::new();
    }
    let (cw, ch) = (grid.w / 7.0, grid.h / 6.0);
    let (mw, mh) = mark;
    let mut out = Vec::new();
    for row in 0..6 {
        let mut col = 0;
        while col < 7 {
            if !marks.is_marked(days[row * 7 + col]) {
                col += 1;
                continue;
            }
            let start = col;
            while col + 1 < 7 && marks.is_marked(days[row * 7 + col + 1]) {
                col += 1;
            }
            let x = grid.x + start as f32 * cw + (cw - mw) / 2.0;
            let right = grid.x + col as f32 * cw + (cw + mw) / 2.0;
            let y = grid.y + row as f32 * ch + (ch - mh) / 2.0;
            out.push(RectF { x, y, w: (right - x).max(0.0), h: mh });
            col += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use crate::time::date::Month;
    use super::*;

    fn d(year: i32, month: u8, day: u8) -> Day {
        Day { year, month, day }
    }

    #[test]
    fn ctrl_click_from_unexplicit_today_marks_only_clicked_dates() {
        let today = d(2026, 12, 31);
        let mut m = DayMarks::new(today);
        assert!(m.is_empty());

        m.click(d(2027, 1, 5), false, true);
        assert_eq!(m.days(), [d(2027, 1, 5)]);
        assert_eq!(m.picked(), d(2027, 1, 5));

        m.click(d(2027, 1, 8), false, true);
        assert_eq!(m.days(), [d(2027, 1, 5), d(2027, 1, 8)]);

        // Toggle off leaves the other marked day focused and anchored.
        m.click(d(2027, 1, 8), false, true);
        assert_eq!(m.days(), [d(2027, 1, 5)]);
        assert_eq!(m.picked(), d(2027, 1, 5));

        // Toggling off the last day returns to unmarked state without ghost selection.
        m.click(d(2027, 1, 5), false, true);
        assert!(m.is_empty());
        m.click(d(2027, 1, 10), false, true);
        assert_eq!(m.days(), [d(2027, 1, 10)]);
    }

    #[test]
    fn ctrl_click_after_plain_pick_keeps_both_dates() {
        let mut m = DayMarks::new(d(2026, 12, 31));
        m.click(d(2027, 1, 5), false, false);
        assert!(m.is_empty());
        m.click(d(2027, 1, 9), false, true);
        assert_eq!(m.days(), [d(2027, 1, 5), d(2027, 1, 9)]);

        // Plain click clears all marks and selects just the clicked day.
        m.click(d(2027, 1, 12), false, false);
        assert!(m.is_empty());
        assert_eq!(m.picked(), d(2027, 1, 12));
    }

    #[test]
    fn shift_click_selects_and_adjusts_range_around_anchor_and_ctrl_shift_adds() {
        let mut m = DayMarks::new(d(2026, 12, 31));
        m.click(d(2027, 1, 10), false, false);
        m.click(d(2027, 1, 13), true, false);
        assert_eq!(m.days(), [d(2027, 1, 10), d(2027, 1, 11), d(2027, 1, 12), d(2027, 1, 13)]);

        // Shift-clicking earlier than anchor reverses range cleanly while keeping anchor=10.
        m.click(d(2027, 1, 8), true, false);
        assert_eq!(m.days(), [d(2027, 1, 8), d(2027, 1, 9), d(2027, 1, 10)]);

        // Ctrl+click adds day 15 as new anchor, then Ctrl+Shift+click adds 15..=17 without losing 8..=10.
        m.click(d(2027, 1, 15), false, true);
        m.click(d(2027, 1, 17), true, true);
        assert_eq!(
            m.days(),
            [
                d(2027, 1, 8),
                d(2027, 1, 9),
                d(2027, 1, 10),
                d(2027, 1, 15),
                d(2027, 1, 16),
                d(2027, 1, 17),
            ]
        );
    }

    #[test]
    fn huge_shift_range_is_bounded_and_keyboard_steps_work() {
        let mut m = DayMarks::new(d(2026, 1, 1));
        m.click(d(2028, 12, 31), true, false);
        assert_eq!(m.len(), MAX_MARKED);

        m.pick_plain(d(2026, 12, 10));
        m.step(2, true);
        assert_eq!(m.days(), [d(2026, 12, 10), d(2026, 12, 11), d(2026, 12, 12)]);
        m.step(1, false);
        assert!(m.is_empty());
        assert_eq!(m.picked(), d(2026, 12, 13));
    }

    #[test]
    fn run_rects_merges_contiguous_cells_per_row_and_splits_across_rows() {
        let grid_month = Month { year: 2026, month: 12 };
        let days = grid_month.grid(0); // Monday start: Dec 7..13 is row 1, Dec 14 is row 2
        let mut m = DayMarks::new(d(2026, 12, 1));
        m.click(d(2026, 12, 11), false, false); // Fri row 1 (col 4)
        m.click(d(2026, 12, 15), true, false);  // Tue row 2 (col 1): marks Fri..Sun (3) + Mon..Tue (2)
        m.click(d(2026, 12, 18), false, true); // Isolated Fri row 2 (col 4)

        let rects = run_rects(&days, &m, RectF { x: 0.0, y: 0.0, w: 280.0, h: 180.0 }, (24.0, 24.0));
        assert_eq!(rects.len(), 3);
        // First run spans cols 4..=6 on row 1
        assert!((rects[0].w - (2.0 * 40.0 + 24.0)).abs() < 0.01);
        // Second run spans cols 0..=1 on row 2
        assert!((rects[1].w - (1.0 * 40.0 + 24.0)).abs() < 0.01);
        // Third run is single cell at col 4 on row 2
        assert!((rects[2].w - 24.0).abs() < 0.01);
    }
}
