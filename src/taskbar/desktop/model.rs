//! Ranking, productivity view models, and the same animated geometry for painting and picking.

use crate::time::date::Day;
use crate::calendar::ics::Event;
use crate::calendar::remind::{Reminder, when_text};
use crate::calendar::words::DAY_MIN;
use crate::config::Rgba;
use crate::i18n::{tr, trf};
use crate::notes::Note;
use crate::notes::format::{LineKind, parse_line};
use crate::platform::clock::time_of;
use crate::todo::{Todo, overdue};
use crate::ui::edit::{previous_grapheme, previous_word};

/// Only the first catalog may deal. Navigation changes ink, never the paper.
pub(super) fn deal_on_load(loaded: bool, motion: bool, folded: bool, searching: bool) -> bool {
    !loaded && motion && !folded && !searching
}

pub(super) fn blend(elapsed_ms: f32) -> f32 {
    let t = (elapsed_ms / 150.).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

pub(super) fn order(apps: &[(String, String)], pins: &[String], tab: usize, q: &str) -> Vec<usize> {
    let q = q.to_lowercase();
    let terms: &[&str] = match tab {
        1 => &["code", "visual studio", "terminal", "powershell", "notepad", "word", "excel", "calculator", "blender", "figma", "paint", "godot", "obsidian", "codex", "office"],
        2 => &[
            "spotify",
            "steam",
            "music",
            "video",
            "vlc",
            "youtube",
            "discord",
            "game",
            "media",
            "xbox",
            "netflix",
            "player",
            "photos",
            "film",
            "valorant",
            "riot client",
            "muse",
            "artcraft",
        ],
        _ => &["file explorer", "firefox", "chrome", "edge", "visual studio code", "terminal", "spotify", "notepad", "calculator", "codex", "settings"],
    };
    let mut rows = Vec::new();
    for (i, (name, id)) in apps.iter().enumerate() {
        let name = name.to_lowercase();
        if q.is_empty() && (name.starts_with("uninstall ") || name.starts_with("remove ")) {
            continue;
        }
        let score = if !q.is_empty() {
            let Some(pos) = name.find(&q) else { continue };
            pos
        } else if tab == 0
            && let Some(pos) = pins.iter().position(|pin| pin.eq_ignore_ascii_case(id))
        {
            pos
        } else if let Some(pos) = terms.iter().position(|s| name.contains(s)) {
            pins.len() + pos
        } else if tab == 0 {
            usize::MAX
        } else {
            continue;
        };
        rows.push((score, i));
    }
    rows.sort_unstable();
    rows.into_iter().map(|(_, i)| i).collect()
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Pose {
    pub x: f32,
    pub y: f32,
    pub angle: f32,
    pub w: f32,
    pub h: f32,
    pub back: bool,
}

impl Pose {
    pub fn hit(self, x: f32, y: f32) -> bool {
        if self.back {
            return false;
        }
        let (s, c) = self.angle.to_radians().sin_cos();
        let (x, y) = (x - self.x, y - self.y);
        (x * c + y * s).abs() < 70. * self.w && (y * c - x * s).abs() < 96. * self.h
    }
}

pub(super) fn pose(i: usize, count: usize, t: f32, lift: f32, tilt: f32, press: bool, hit: f32) -> Pose {
    let d = i as f32 - (count as f32 - 1.) / 2.;
    let u = ((t - i as f32 * 49.) / 505.).clamp(0., 1.);
    let rest = (1. - u).powi(3);
    let bump = (u * std::f32::consts::PI).sin();
    let pop = if press { 0.91 } else { 1. + 0.15 * (hit * 7.).sin() * (1. - hit).powi(2) };
    let h = (1. + lift * 0.075 - rest * 0.55) * pop;
    Pose {
        x: 720. + d * 136. * (1. - rest),
        y: 446. + d * d * 6.5 * (1. - lift) - 21. * lift + 355. * rest - 25. * bump,
        angle: d * 4.5 * (1. - lift) + lift * tilt - rest * 27.,
        w: h * ((u - 0.46).abs() * 3.2).clamp(0.025, 1.),
        h,
        back: u < 0.46,
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ProductivityData {
    pub todos: Vec<Todo>,
    pub todo_problem: Option<&'static str>,
    pub notes: Vec<(usize, Note)>,
    pub notes_revision: u64,
    pub notes_loading: bool,
    pub notes_problem: bool,
    pub reminders: Vec<Reminder>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum InputTarget {
    #[default]
    Search,
    Todo,
    Note,
    Cal,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum TodoFilter {
    #[default]
    Open,
    All,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum TodoRow {
    Task(usize),
    DoneToggle,
}

pub(super) fn todo_rows(todos: &[Todo], filter: TodoFilter, show_done: bool) -> (Vec<TodoRow>, usize, usize) {
    let open_count = todos.iter().filter(|t| !t.done).count();
    let done_count = todos.len() - open_count;
    let mut rows = Vec::with_capacity(todos.len() + 1);
    for (i, t) in todos.iter().enumerate() {
        if !t.done {
            rows.push(TodoRow::Task(i));
        }
    }
    match filter {
        TodoFilter::Open => {
            if done_count > 0 {
                rows.push(TodoRow::DoneToggle);
                if show_done {
                    for (i, t) in todos.iter().enumerate() {
                        if t.done {
                            rows.push(TodoRow::Task(i));
                        }
                    }
                }
            }
        }
        TodoFilter::All => {
            for (i, t) in todos.iter().enumerate() {
                if t.done {
                    rows.push(TodoRow::Task(i));
                }
            }
        }
    }
    (rows, open_count, done_count)
}

pub(super) fn todo_summary(todos: &[Todo], now: i64) -> (usize, usize) {
    let today = now.div_euclid(DAY_MIN);
    let mut late = 0usize;
    let mut due_today = 0usize;
    for t in todos {
        if t.done {
            continue;
        }
        if overdue(t, now) {
            late += 1;
        } else if t.due.is_some_and(|d| d.div_euclid(DAY_MIN) == today) {
            due_today += 1;
        }
    }
    (late, due_today)
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum AgendaItem {
    Event { color: Rgba, title: String, when: String, all_day: bool, start: i64 },
    Reminder { title: String, when: String, at: i64, all_day: bool, said: bool },
}

pub(super) fn event_time_label(e: &Event, day: Day) -> String {
    let midnight = day.number() * DAY_MIN;
    if e.all_day {
        tr("All day").into()
    } else if e.start < midnight {
        trf("Until {}", &[&time_of((e.end - midnight).clamp(0, DAY_MIN - 1) as u16)])
    } else {
        time_of((e.start - midnight) as u16)
    }
}

pub(super) fn build_agenda(day: Day, events: Vec<(Rgba, Event)>, reminders: &[Reminder]) -> Vec<AgendaItem> {
    let mut out: Vec<AgendaItem> = events
        .into_iter()
        .map(|(color, e)| AgendaItem::Event {
            when: event_time_label(&e, day),
            color,
            title: e.title.to_string(),
            all_day: e.all_day,
            start: e.start,
        })
        .chain(reminders.iter().filter(|r| r.day() == day).map(|r| AgendaItem::Reminder {
            title: r.what.clone(),
            when: if r.all_day { tr("All day").into() } else { time_of(r.at.rem_euclid(DAY_MIN) as u16) },
            at: r.at,
            all_day: r.all_day,
            said: r.said,
        }))
        .collect();
    out.sort_by_key(|it| match it {
        AgendaItem::Event { all_day, start, .. } => (!*all_day, *start),
        AgendaItem::Reminder { all_day, at, .. } => (!*all_day, *at),
    });
    out
}

pub(super) fn next_upcoming(
    today: Day,
    now: i64,
    reminders: &[Reminder],
    events_on: impl Fn(Day) -> Vec<(Rgba, Event)>,
) -> Option<(String, String)> {
    let next_rem = reminders
        .iter()
        .filter(|r| !r.said && if r.all_day { r.day() >= today } else { r.at >= now })
        .min_by_key(|r| r.at);
    let mut next_ev: Option<(i64, String, String)> = None;
    for offset in 0..=14 {
        let day = Day::from_number(today.number() + offset);
        for (_, ev) in events_on(day) {
            if offset == 0 && !ev.all_day && ev.start < now {
                continue;
            }
            let at = if ev.all_day { day.number() * DAY_MIN } else { ev.start };
            let when = if ev.all_day {
                let d = crate::time::date::distance(day, today);
                format!("{d} · {}", tr("All day"))
            } else {
                when_text(ev.start, now)
            };
            if next_ev.as_ref().is_none_or(|(best, _, _)| at < *best) {
                next_ev = Some((at, when, ev.title.to_string()));
            }
        }
        if next_ev.is_some() {
            break;
        }
    }
    match (next_rem, next_ev) {
        (Some(r), Some((eat, ewhen, etitle))) => {
            if r.at <= eat {
                Some((crate::calendar::remind::when_label(r, now), r.what.clone()))
            } else {
                Some((ewhen, etitle))
            }
        }
        (Some(r), None) => Some((crate::calendar::remind::when_label(r, now), r.what.clone())),
        (None, Some((_, ewhen, etitle))) => Some((ewhen, etitle)),
        (None, None) => None,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct NoteLine {
    pub at: usize,
    pub kind: LineKind,
    pub content: String,
}

pub(super) fn note_title(note: &Note) -> String {
    let raw = note.title();
    let parsed = parse_line(raw);
    if matches!(parsed.kind, LineKind::Heading(_)) && !parsed.content.trim().is_empty() {
        parsed.content.trim().to_owned()
    } else {
        raw.to_owned()
    }
}

pub(super) fn note_summary(note: &Note) -> (String, String, Option<(usize, usize)>) {
    let title = note_title(note);
    let mut skipped_title = false;
    let mut snippet = String::new();
    let mut checks = (0usize, 0usize);
    for line in note.text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed = parse_line(line);
        if let LineKind::Checklist { checked } = parsed.kind {
            checks.1 += 1;
            if checked {
                checks.0 += 1;
            }
        }
        if !skipped_title {
            skipped_title = true;
            continue;
        }
        if snippet.is_empty() {
            let clean = parsed.content.trim();
            if clean.starts_with("![](deskmate-attachment:") {
                snippet = format!("[{}]", tr("Images"));
            } else if !clean.is_empty() {
                snippet = clean.to_owned();
            } else if !trimmed.is_empty() {
                snippet = trimmed.to_owned();
            }
        }
    }
    (title, snippet, (checks.1 > 0).then_some(checks))
}

pub(super) fn parse_note_lines(text: &str) -> Vec<NoteLine> {
    let mut out = Vec::new();
    let mut at = 0usize;
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let parsed = parse_line(line);
        let trimmed = parsed.content.trim();
        let content = if trimmed.starts_with("![](deskmate-attachment:") {
            format!("[{}]", tr("Images"))
        } else {
            parsed.content.to_owned()
        };
        out.push(NoteLine { at, kind: parsed.kind, content });
        at += raw.len() + 1;
    }
    while out.last().is_some_and(|l| l.content.trim().is_empty() && matches!(l.kind, LineKind::Plain)) {
        out.pop();
    }
    out
}

pub(super) fn edit_input(s: &mut String, ch: char, max_chars: usize) -> bool {
    match ch {
        '\u{8}' => {
            if s.is_empty() {
                return false;
            }
            let cut = previous_grapheme(s, s.len());
            s.truncate(cut);
            true
        }
        '\u{7f}' => {
            if s.is_empty() {
                return false;
            }
            let cut = previous_word(s, s.len());
            s.truncate(cut);
            true
        }
        c if c.is_control() || s.chars().count() >= max_chars => false,
        c => {
            s.push(c);
            true
        }
    }
}

pub(super) fn clamp_scroll(scroll: f32, content_h: f32, view_h: f32) -> f32 {
    scroll.clamp(0., (content_h - view_h).max(0.))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_first_search_and_categories() {
        let a = vec![("Terminal".into(), "A".into()), ("Spotify".into(), "B".into()), ("Other".into(), "C".into())];
        assert_eq!(order(&a, &["C".into()], 0, ""), [2, 0, 1]);
        assert_eq!(order(&a, &[], 1, ""), [0]);
        assert_eq!(order(&a, &[], 2, ""), [1]);
        assert_eq!(order(&a, &[], 2, "TER"), [0]);
        assert!(order(&a, &[], 0, "missing").is_empty());
    }

    #[test]
    fn face_and_hit_settle() {
        for i in 0..5 {
            let p = pose(i, 5, 720., 0., 0., false, 1.);
            assert!(!p.back && p.hit(p.x, p.y) && !p.hit(p.x + 95., p.y));
            let back = pose(i, 5, 0., 0., 0., false, 1.);
            assert!(back.back && !back.hit(back.x, back.y));
        }
    }

    #[test]
    fn todo_rows_respect_filter_and_done_fold() {
        let todos = vec![
            Todo { text: "Open A".into(), due: None, done: false, added_ms: 1 },
            Todo { text: "Done B".into(), due: None, done: true, added_ms: 2 },
        ];
        let (rows, open, done) = todo_rows(&todos, TodoFilter::Open, false);
        assert_eq!((open, done), (1, 1));
        assert_eq!(rows, [TodoRow::Task(0), TodoRow::DoneToggle]);
        let (rows_unfolded, _, _) = todo_rows(&todos, TodoFilter::Open, true);
        assert_eq!(rows_unfolded, [TodoRow::Task(0), TodoRow::DoneToggle, TodoRow::Task(1)]);
        let (rows_all, _, _) = todo_rows(&todos, TodoFilter::All, false);
        assert_eq!(rows_all, [TodoRow::Task(0), TodoRow::Task(1)]);
    }

    #[test]
    fn note_summary_extracts_heading_snippet_and_checklist_counts() {
        let note = Note {
            text: "# Weekly Plan\n- [x] Ship launcher\n- [ ] Write docs\n".into(),
            at_ms: 100,
        };
        let (title, snippet, checks) = note_summary(&note);
        assert_eq!(title, "Weekly Plan");
        assert_eq!(snippet, "Ship launcher");
        assert_eq!(checks, Some((1, 2)));
    }

    #[test]
    fn agenda_sorts_all_day_events_then_timed_items() {
        let day = Day { year: 2026, month: 12, day: 30 };
        let mid = day.number() * DAY_MIN;
        let events = vec![
            (Rgba(10, 20, 30, 255), Event { title: "Standup".into(), start: mid + 9 * 60, end: mid + 9 * 60 + 30, all_day: false }),
            (Rgba(40, 50, 60, 255), Event { title: "Holiday".into(), start: mid, end: mid + DAY_MIN, all_day: true }),
        ];
        let rems = vec![
            Reminder { what: "Lunch".into(), at: mid + 12 * 60, all_day: false, said: false, seen: false },
            Reminder { what: "Early".into(), at: mid + 8 * 60, all_day: false, said: false, seen: false },
        ];
        let agenda = build_agenda(day, events, &rems);
        let titles: Vec<&str> = agenda
            .iter()
            .map(|a| match a {
                AgendaItem::Event { title, .. } | AgendaItem::Reminder { title, .. } => title.as_str(),
            })
            .collect();
        assert_eq!(titles, ["Holiday", "Early", "Standup", "Lunch"]);
    }

    #[test]
    fn next_upcoming_picks_earliest_future_reminder_or_event() {
        let today = Day { year: 2026, month: 12, day: 30 };
        let now = today.number() * DAY_MIN + 10 * 60;
        let rems = vec![
            Reminder { what: "Past".into(), at: now - 30, all_day: false, said: false, seen: false },
            Reminder { what: "Later Rem".into(), at: now + 180, all_day: false, said: false, seen: false },
        ];
        let next = next_upcoming(today, now, &rems, |d| {
            if d == today {
                vec![(Rgba(0, 0, 0, 255), Event { title: "Earlier Event".into(), start: now + 60, end: now + 90, all_day: false })]
            } else {
                vec![]
            }
        });
        assert_eq!(next.unwrap().1, "Earlier Event");
    }

    #[test]
    fn input_editor_respects_bounds_and_graphemes() {
        let mut s = "hello world".into();
        assert!(edit_input(&mut s, '\u{7f}', 64));
        assert_eq!(s, "hello ");
        assert!(edit_input(&mut s, '\u{8}', 64));
        assert_eq!(s, "hello");
        assert!(!edit_input(&mut s, '\r', 64));
        assert!(!edit_input(&mut s, '!', 5));
    }
}
