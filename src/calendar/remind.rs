//! Reminders: kept in `data\reminders.json`, said once when their time comes
//! (or as soon as the app runs again after it).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use windows::Win32::System::SystemInformation::GetLocalTime;

use crate::platform::clock;
use crate::time::date::{Day, distance};
use super::words::DAY_MIN;
use crate::events::{AppEvent, EventSender};
use crate::{kept, log, net};

pub const MOST: usize = 200;
/// Those that were said stay in the calendar this long.
const KEEP: i64 = 7 * DAY_MIN;
/// The clock is looked at at least this often: the PC may have slept, or the
/// clock been set.
const LOOK: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reminder {
    pub what: String,
    /// Minutes of local time since 1970.
    pub at: i64,
    /// All-day local event (midnight-aligned; does not fire a timed alarm popup).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all_day: bool,
    /// The island has said it, and the user has seen the Calendar tab since.
    #[serde(default)]
    pub said: bool,
    #[serde(default)]
    pub seen: bool,
}

impl Reminder {
    pub fn day(&self) -> Day {
        Day::from_number(self.at.div_euclid(DAY_MIN))
    }
}

/// Now, as reminders count.
pub fn now() -> i64 {
    let (day, minute) = clock::local_day_and_minute();
    day.number() * DAY_MIN + i64::from(minute)
}

/// Counts changes: a wait begun before the last one is over.
static WAIT: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddManyError {
    Full(usize),
}

#[derive(Default)]
pub struct Reminders {
    list: Vec<Reminder>,
    file: Option<PathBuf>,
    tx: Option<EventSender>,
}

impl Reminders {
    /// Those kept in `file`; `ReminderDue` comes when one's time has come.
    pub fn load(file: PathBuf, tx: Option<EventSender>) -> Reminders {
        let now = now();
        let mut r = Reminders { list: without_old(&kept::load::<Vec<Reminder>>(&file), now), file: Some(file), tx };
        r.expire_past_all_day(Day::from_number(now.div_euclid(DAY_MIN)));
        r.wait();
        r
    }

    pub fn room(&self) -> usize {
        MOST.saturating_sub(self.list.len())
    }

    /// Those of a day, all-day items first, then by time.
    pub fn on(&self, d: Day) -> Vec<&Reminder> {
        let mut out: Vec<&Reminder> = self.list.iter().filter(|r| r.day() == d).collect();
        out.sort_by_key(|r| (!r.all_day, r.at));
        out
    }

    pub fn all(&self) -> &[Reminder] {
        &self.list
    }

    /// The next ones to come.
    pub fn next(&self) -> impl Iterator<Item = &Reminder> {
        self.list.iter().filter(|r| !r.said)
    }

    /// Said, but the user may not have been there.
    pub fn unseen(&self) -> bool {
        self.list.iter().any(|r| r.said && !r.seen)
    }

    /// Silently retires past all-day events without raising missed-reminder popups.
    pub fn expire_past_all_day(&mut self, today: Day) {
        let mut changed = false;
        for r in &mut self.list {
            if r.all_day && !r.said && r.day() < today {
                r.said = true;
                r.seen = true;
                changed = true;
            }
        }
        if changed {
            self.save();
        }
    }

    /// False when there are too many already.
    pub fn add(&mut self, what: &str, at: i64) -> bool {
        if self.list.len() >= MOST {
            return false;
        }
        let new = Reminder { what: what.into(), at, all_day: false, said: false, seen: false };
        let place = self.list.partition_point(|r| r.at <= at);
        self.list.insert(place, new);
        self.changed();
        true
    }

    /// Atomically adds a batch of events/reminders (skipping exact duplicates).
    pub fn add_many(&mut self, items: &[(String, i64, bool)]) -> Result<usize, AddManyError> {
        let mut fresh: Vec<(String, i64, bool)> = Vec::new();
        for (what, at, all_day) in items {
            let dup_existing = self.list.iter().any(|r| r.at == *at && r.what == *what && r.all_day == *all_day);
            let dup_fresh = fresh.iter().any(|(w, a, ad)| a == at && w == what && ad == all_day);
            if !dup_existing && !dup_fresh {
                fresh.push((what.clone(), *at, *all_day));
            }
        }
        let room = self.room();
        if fresh.len() > room {
            return Err(AddManyError::Full(room));
        }
        if fresh.is_empty() {
            return Ok(0);
        }
        for (what, at, all_day) in &fresh {
            let new = Reminder { what: what.clone(), at: *at, all_day: *all_day, said: false, seen: false };
            let place = self.list.partition_point(|r| (r.at, !r.all_day) <= (new.at, !new.all_day));
            self.list.insert(place, new);
        }
        self.changed();
        Ok(fresh.len())
    }

    /// The one taken out, to be put back if wanted.
    pub fn remove(&mut self, at: i64, what: &str) -> Option<Reminder> {
        let i = self.list.iter().position(|r| r.at == at && r.what == what)?;
        let gone = self.list.remove(i);
        self.changed();
        Some(gone)
    }

    /// Puts back one just removed, as it was.
    pub fn put_back(&mut self, r: Reminder) {
        if self.list.contains(&r) {
            return;
        }
        let place = self.list.partition_point(|o| o.at <= r.at);
        self.list.insert(place, r);
        self.changed();
    }

    pub fn see(&mut self) {
        if self.unseen() {
            self.list.iter_mut().filter(|r| r.said).for_each(|r| r.seen = true);
            self.save();
        }
    }

    /// Those whose time has come, each only once (never fires alarms for all-day events).
    pub fn take_due(&mut self, now: i64) -> Vec<Reminder> {
        let today = Day::from_number(now.div_euclid(DAY_MIN));
        let due: Vec<Reminder> = self.list.iter().filter(|r| !r.all_day && !r.said && r.at <= now).cloned().collect();
        let mut expired_all_day = false;
        for r in &mut self.list {
            if r.all_day && !r.said && r.day() < today {
                r.said = true;
                r.seen = true;
                expired_all_day = true;
            }
        }
        self.list = without_old(&self.list, now);
        if !due.is_empty() || expired_all_day {
            self.list.iter_mut().filter(|r| !r.all_day && r.at <= now).for_each(|r| r.said = true);
            self.save();
        }
        self.wait();
        due
    }

    fn changed(&self) {
        self.save();
        self.wait();
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        if let Err(e) = kept::save(file, &self.list) {
            log::debug(&format!("keeping the reminders failed: {e}"));
        }
    }

    /// Waits for the next timed reminder in the background, and only for that.
    fn wait(&self) {
        let run = WAIT.fetch_add(1, Ordering::Relaxed) + 1;
        let (Some(tx), Some(next)) = (self.tx.clone(), self.list.iter().find(|r| !r.said && !r.all_day)) else { return };
        let at = next.at;
        net::spawn("reminder", move || {
            while WAIT.load(Ordering::Relaxed) == run {
                let left = at - now();
                if left <= 0 {
                    tx.send(AppEvent::ReminderDue);
                    return;
                }
                let t = unsafe { GetLocalTime() };
                let to_minute = Duration::from_millis(clock::ms_to_next_minute(t.wSecond, t.wMilliseconds).into());
                std::thread::sleep(to_minute.min(LOOK));
            }
        });
    }
}

impl Drop for Reminders {
    fn drop(&mut self) {
        if self.tx.is_some() {
            WAIT.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn without_old(list: &[Reminder], now: i64) -> Vec<Reminder> {
    let mut out: Vec<Reminder> = list.iter().filter(|r| !r.said || r.at > now - KEEP).cloned().collect();
    out.sort_by_key(|r| r.at);
    out
}

/// "Today, 18:00", "Friday 11 Dec, 18:00".
pub fn when_text(at: i64, now: i64) -> String {
    let (d, today) = (Day::from_number(at.div_euclid(DAY_MIN)), Day::from_number(now.div_euclid(DAY_MIN)));
    let day = match d.number() - today.number() {
        -1..=1 => distance(d, today),
        _ => clock::format_day(d, "dddd d MMM"),
    };
    format!("{day}, {}", clock::time_of(at.rem_euclid(DAY_MIN) as u16))
}

/// Human summary for an upcoming reminder or all-day event.
pub fn when_label(r: &Reminder, now: i64) -> String {
    if r.all_day {
        let today = Day::from_number(now.div_euclid(DAY_MIN));
        format!("{} \u{00B7} {}", distance(r.day(), today), crate::i18n::tr("All day"))
    } else {
        when_text(r.at, now)
    }
}

/// Live preview line shown above the input field for a `MarkedPlan`.
pub fn plan_preview(plan: &super::words::MarkedPlan, now: i64) -> String {
    use crate::i18n::{tr, trf};
    if plan.entries.len() == 1 && plan.skipped_past == 0 {
        let (day, at, all_day) = plan.entries[0];
        let when = if all_day {
            let today = Day::from_number(now.div_euclid(DAY_MIN));
            if day == today {
                tr("All day").into()
            } else {
                format!("{} \u{00B7} {}", distance(day, today), tr("All day"))
            }
        } else {
            when_text(at, now)
        };
        return format!("{when}  \u{00B7}  Enter");
    }
    let time_part = if plan.all_day {
        tr("All day").to_owned()
    } else {
        clock::time_of(plan.entries[0].1.rem_euclid(DAY_MIN) as u16)
    };
    let head = if plan.skipped_past == 0 {
        trf("{} days \u{00B7} {}", &[&plan.entries.len(), &time_part])
    } else {
        trf("{} of {} days \u{00B7} {}", &[&plan.entries.len(), &plan.total_days, &time_part])
    };
    format!("{head}  \u{00B7}  Enter")
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 20_794 * DAY_MIN + 14 * 60;

    fn what(list: &[Reminder]) -> Vec<&str> {
        list.iter().map(|r| r.what.as_str()).collect()
    }

    #[test]
    fn each_is_said_once_even_after_the_app_was_off() {
        let file = kept::test_file("remind-once");
        let mut r = Reminders::load(file.clone(), None);
        r.add("late", NOW + 90);
        r.add("soon", NOW + 10);
        r.add("same", NOW + 10);
        assert_eq!(what(&r.list), ["soon", "same", "late"]);
        assert!(r.take_due(NOW + 9).is_empty() && !r.unseen());
        drop(r);
        let mut r = Reminders::load(file.clone(), None);
        assert_eq!(what(&r.take_due(NOW + 60)), ["soon", "same"]);
        assert!(r.take_due(NOW + 60).is_empty() && r.unseen());
        r.see();
        assert!(!r.unseen());
        assert_eq!(r.next().map(|r| r.what.as_str()).collect::<Vec<_>>(), ["late"]);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn those_said_go_after_a_week_the_others_never() {
        let old = Reminder { what: "old".into(), at: NOW - KEEP - 1, all_day: false, said: true, seen: true };
        let missed = Reminder { said: false, what: "missed".into(), ..old.clone() };
        let last = Reminder { at: NOW - KEEP + 1, what: "last".into(), ..old.clone() };
        assert_eq!(what(&without_old(&[last, old, missed], NOW)), ["missed", "last"]);
    }

    #[test]
    fn legacy_json_without_all_day_deserializes_and_all_day_never_rings_alarm() {
        let legacy = r#"[{"what":"Legacy","at":29944200,"said":false,"seen":false}]"#;
        let parsed: Vec<Reminder> = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed.len(), 1);
        assert!(!parsed[0].all_day);

        let mut r = Reminders::default();
        let today = Day::from_number(NOW.div_euclid(DAY_MIN));
        let yesterday = Day::from_number(today.number() - 1);
        let tomorrow = Day::from_number(today.number() + 1);
        assert_eq!(
            r.add_many(&[
                ("Holiday".into(), yesterday.number() * DAY_MIN, true),
                ("Holiday".into(), today.number() * DAY_MIN, true),
                ("Holiday".into(), tomorrow.number() * DAY_MIN, true),
                ("Holiday".into(), tomorrow.number() * DAY_MIN, true),
            ]),
            Ok(3)
        );
        assert!(r.take_due(NOW).is_empty());
        assert!(!r.unseen());
        assert!(r.list[0].said && r.list[0].seen);
        assert!(!r.list[1].said && !r.list[2].said);
    }

    #[test]
    fn add_many_is_atomic_when_near_capacity() {
        let mut r = Reminders::default();
        for i in 0..(MOST - 2) {
            assert!(r.add(&format!("t{i}"), NOW + 100 + i as i64));
        }
        assert_eq!(r.room(), 2);
        let batch = vec![
            ("Trip".into(), NOW + DAY_MIN, true),
            ("Trip".into(), NOW + 2 * DAY_MIN, true),
            ("Trip".into(), NOW + 3 * DAY_MIN, true),
        ];
        assert_eq!(r.add_many(&batch), Err(AddManyError::Full(2)));
        assert_eq!(r.all().len(), MOST - 2);
        assert_eq!(r.add_many(&batch[..2]), Ok(2));
        assert_eq!(r.room(), 0);
    }

    #[test]
    fn days_have_their_own() {
        let mut r = Reminders::default();
        r.add("a", NOW + DAY_MIN);
        r.add("b", NOW + 5);
        assert_eq!(r.on(Day::from_number(20_795)).iter().map(|r| r.what.as_str()).collect::<Vec<_>>(), ["a"]);
        let gone = r.remove(NOW + DAY_MIN, "a").unwrap();
        assert_eq!(r.remove(NOW + DAY_MIN, "b"), None);
        assert_eq!(what(&r.list), ["b"]);
        r.put_back(gone.clone());
        r.put_back(gone);
        assert_eq!(what(&r.list), ["b", "a"], "back in its place, once");
    }

    #[test]
    fn near_days_are_called_so() {
        assert!(when_text(NOW + 60, NOW).starts_with("Today, "));
        assert!(when_text(NOW + DAY_MIN, NOW).starts_with("Tomorrow, "));
        assert!(when_text(NOW - DAY_MIN, NOW).starts_with("Yesterday, "));
        assert!(when_text(NOW + 4 * DAY_MIN, NOW).contains("11"));
    }
}
