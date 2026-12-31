//! Calendars followed by their secret link (Google Calendar, Outlook,
//! Todoist): read only, never written to. The links are kept sealed for this
//! Windows user in `data\calendars.json` (see `clipboard::secret`), and the
//! events fetched every half hour and kept in memory only.

use std::collections::HashSet;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::platform::clock;
use crate::time::date::Day;
use super::ics::{self, Event};
use super::presets;
use super::remind;
use super::words::DAY_MIN;
use crate::platform::dpapi as secret;
use crate::config::{CalendarCfg, Rgba, data_dir};
use crate::events::{AppEvent, EventSender};
use crate::net::{self, Net};
use crate::{kept, log};

/// How often the events are fetched again.
const RETRY: Duration = Duration::from_secs(60);
const EVERY: Duration = Duration::from_secs(30 * 60);
/// How often the clock is looked at for the notes before events.
const LOOK: Duration = Duration::from_secs(20);
/// The note comes this long before an event (minutes).
pub const NOTE_BEFORE: i64 = 10;
/// The days kept, around today.
const DAYS_BACK: i64 = 62;
const DAYS_ON: i64 = 400;
const MOST_FEEDS: usize = 8;
const LONGEST_LINK: usize = 2048;
/// A larger calendar file is refused.
const MOST_BYTES: u32 = 10 * 1024 * 1024;
/// A larger preset feed is refused.
const PRESET_MOST_BYTES: u32 = 2 * 1024 * 1024;
/// One colour per calendar, in turn.
const COLOURS: [Rgba; 6] = [
    Rgba(0x4C, 0x9A, 0xFF, 0xFF),
    Rgba(0x34, 0xC7, 0x59, 0xFF),
    Rgba(0xFF, 0x9F, 0x0A, 0xFF),
    Rgba(0xFF, 0x5E, 0x8A, 0xFF),
    Rgba(0xB4, 0x7C, 0xFF, 0xFF),
    Rgba(0x30, 0xC8, 0xC8, 0xFF),
];

/// One calendar as kept on disk.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Kept {
    name: String,
    /// The link, sealed.
    link: String,
    colour: usize,
}

/// One calendar followed.
#[derive(Clone, PartialEq)]
pub struct Feed {
    /// Its events are known by it, while the app runs.
    id: u64,
    pub name: String,
    link: String,
    pub colour: Rgba,
    colour_index: usize,
    /// Events found the last time it was read; `None` before.
    pub count: Option<usize>,
}

/// Without the link: it is secret.
impl std::fmt::Debug for Feed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Feed").field("id", &self.id).field("name", &self.name).field("colour_index", &self.colour_index).field("count", &self.count).finish()
    }
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn new_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Where adding a link stands, for Settings.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Check {
    #[default]
    Idle,
    Checking,
    Found {
        name: String,
        events: usize,
    },
    /// Not a web link that starts with https:// or webcal://.
    NotALink,
    /// The page answered, but with something else (often a sign-in page:
    /// the link is the calendar's public one, not its secret one).
    NotCalendar,
    NoAnswer,
    Already,
    TooMany,
}

#[derive(Default)]
struct State {
    /// The calendars were read from disk.
    loaded: bool,
    feeds: Vec<Feed>,
    /// Each with the id of the feed it came from.
    events: Vec<(u64, Event)>,
    check: Check,
    indonesia: bool,
    international: bool,
    online_indonesia: Option<Vec<Event>>,
    online_international: Option<Vec<Event>>,
}

static STATE: Mutex<State> = Mutex::new(State {
    loaded: false,
    feeds: Vec::new(),
    events: Vec::new(),
    check: Check::Idle,
    indonesia: false,
    international: false,
    online_indonesia: None,
    online_international: None,
});
/// Whether a note comes before events (`[calendar] notes`).
static NOTES: AtomicBool = AtomicBool::new(true);

pub fn configure(cfg: &CalendarCfg) {
    NOTES.store(cfg.notes, Ordering::Relaxed);
    let mut s = state();
    s.indonesia = cfg.indonesia;
    s.international = cfg.international;
    if !s.indonesia {
        s.online_indonesia = None;
    }
    if !s.international {
        s.online_international = None;
    }
}

pub fn sync(cfg: &CalendarCfg, tx: &EventSender) {
    NOTES.store(cfg.notes, Ordering::Relaxed);
    let (changed, need_fetch) = {
        let mut s = state();
        let changed = s.indonesia != cfg.indonesia || s.international != cfg.international;
        s.indonesia = cfg.indonesia;
        s.international = cfg.international;
        if !s.indonesia {
            s.online_indonesia = None;
        }
        if !s.international {
            s.online_international = None;
        }
        (changed, (s.indonesia && s.online_indonesia.is_none()) || (s.international && s.online_international.is_none()))
    };
    let started = if cfg.indonesia || cfg.international { start_if_needed(tx.clone()) } else { false };
    if need_fetch && !started {
        wake();
    }
    if changed {
        tx.send(AppEvent::CalendarsChanged);
    }
}

/// Tells the fetching thread to fetch now.
static WAKE: OnceLock<Mutex<Sender<()>>> = OnceLock::new();

/// The calendars, read from disk the first time.
fn state() -> std::sync::MutexGuard<'static, State> {
    let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if !s.loaded {
        s.feeds = load();
        s.loaded = true;
    }
    s
}

fn file() -> std::path::PathBuf {
    data_dir().join("calendars.json")
}

/// Loads the calendars and fetches their events now and every half hour,
/// with a note `NOTE_BEFORE` minutes before each (see `configure`).
pub fn start(tx: EventSender) {
    let _ = start_if_needed(tx);
}

fn start_if_needed(tx: EventSender) -> bool {
    if WAKE.get().is_some() {
        return false;
    }
    let (wake, woken) = mpsc::channel();
    if WAKE.set(Mutex::new(wake)).is_err() {
        return false;
    }
    net::spawn("calendars", move || run(&tx, &woken));
    true
}

fn load() -> Vec<Feed> {
    let kept: Vec<Kept> = kept::load(&file());
    kept.into_iter()
        .filter_map(|k| {
            let link = secret::unseal(&k.link)?;
            Some(Feed { id: new_id(), name: k.name, link, colour: COLOURS[k.colour % COLOURS.len()], colour_index: k.colour, count: None })
        })
        .collect()
}

fn save(feeds: &[Feed]) {
    let kept: Vec<Kept> = feeds
        .iter()
        .filter_map(|f| {
            let link = secret::seal(&f.link);
            if link.is_none() {
                // Never the link itself.
                log::debug(&format!("sealing the link of calendar {} failed: it isn't kept", f.id));
            }
            Some(Kept { name: f.name.clone(), link: link?, colour: f.colour_index })
        })
        .collect();
    if let Err(e) = kept::save(&file(), &kept) {
        log::debug(&format!("keeping the calendars failed: {e}"));
    }
}

fn wake() {
    if let Some(w) = WAKE.get() {
        let _ = w.lock().unwrap_or_else(|e| e.into_inner()).send(());
    }
}

fn run(tx: &EventSender, woken: &Receiver<()>) {
    let mut failures = 0u32;
    let mut fetched: Option<Instant> = None;
    let mut noted: HashSet<(i64, std::sync::Arc<str>)> = HashSet::new();
    loop {
        if fetched.is_none_or(|t| t.elapsed() >= wait_after(failures)) {
            failures = if fetch_all() { 0 } else { failures.saturating_add(1) };
            fetched = Some(Instant::now());
            tx.send(AppEvent::CalendarsChanged);
        }
        if NOTES.load(Ordering::Relaxed) {
            let events: Vec<Event> = state().events.iter().map(|(_, e)| e.clone()).collect();
            for e in due(&events, remind::now(), &noted) {
                noted.insert((e.start, e.title.clone()));
                tx.send(AppEvent::EventSoon { what: e.title.chars().take(200).collect(), at: e.start });
            }
        }
        match woken.recv_timeout(LOOK) {
            Ok(()) => fetched = None,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// How long until the next fetch, after `failures` in a row: at sign-in the
/// network often isn't there yet (#294).
fn wait_after(failures: u32) -> Duration {
    match failures {
        0 => EVERY,
        n => RETRY.saturating_mul(1 << (n - 1).min(10)).min(EVERY),
    }
}

/// Events that start within the next `NOTE_BEFORE` minutes and were not
/// noted yet (all-day ones never are).
fn due<'a>(events: &'a [Event], now: i64, noted: &HashSet<(i64, std::sync::Arc<str>)>) -> Vec<&'a Event> {
    events.iter().filter(|e| !e.all_day && e.start > now && e.start - now <= NOTE_BEFORE && !noted.contains(&(e.start, e.title.clone()))).collect()
}

/// The window of events kept: local minutes around today.
fn window() -> (i64, i64) {
    let today = clock::today().number();
    ((today - DAYS_BACK) * DAY_MIN, (today + DAYS_ON) * DAY_MIN)
}

fn preset_window() -> (i64, i64) {
    let today = clock::today().number();
    ((today - 366) * DAY_MIN, (today + 800) * DAY_MIN)
}

fn local(t: chrono::DateTime<chrono::Utc>) -> chrono::NaiveDateTime {
    t.with_timezone(&chrono::Local).naive_local()
}

/// The calendar behind `link`: `Err` with why not.
fn fetch(link: &str) -> Result<(Option<String>, Vec<Event>), Check> {
    fetch_window(link, window())
}

fn fetch_window(link: &str, (from, to): (i64, i64)) -> Result<(Option<String>, Vec<Event>), Check> {
    let net = Net::new().map_err(|_| Check::NoAnswer)?;
    let bytes = net.bytes_up_to(link, MOST_BYTES).map_err(|_| Check::NoAnswer)?.ok_or(Check::NoAnswer)?;
    let text = String::from_utf8_lossy(&bytes);
    let events = ics::read(&text, from, to, &local).ok_or(Check::NotCalendar)?;
    Ok((ics::name(&text), events))
}

fn fetch_json_bytes(net: &Net, url: &str) -> Option<Vec<u8>> {
    net.bytes_up_to(url, PRESET_MOST_BYTES).ok().flatten()
}

/// Fetches Indonesian public holidays via keyless public APIs:
/// 1. Gliana Labs SKB 3 Menteri JSON API (`libur_nasional` + `cuti_bersama`)
/// 2. Nager.Date Public Holidays JSON API for years not yet in Gliana
/// 3. Google Calendar Indonesian holiday ICS if JSON APIs couldn't cover today's year
fn fetch_indonesia_online() -> Result<Vec<Event>, Check> {
    let net = Net::new().map_err(|_| Check::NoAnswer)?;
    let today = clock::today();
    let years = presets::indonesia_target_years(today, DAYS_ON);
    let mut events = Vec::new();
    let mut covered: HashSet<i32> = HashSet::new();
    let mut gliana_years: HashSet<i32> = HashSet::new();

    if let Some(bytes) = fetch_json_bytes(&net, &presets::gliana_indonesia_url(today.year))
        && let Some((evs, available)) = presets::parse_gliana_indonesia(&bytes)
    {
        covered.insert(today.year);
        events.extend(evs);
        gliana_years.extend(available);
    }
    for &y in &years {
        if !covered.contains(&y)
            && gliana_years.contains(&y)
            && let Some(bytes) = fetch_json_bytes(&net, &presets::gliana_indonesia_url(y))
            && let Some((evs, _)) = presets::parse_gliana_indonesia(&bytes)
        {
            covered.insert(y);
            events.extend(evs);
        }
    }
    for &y in &years {
        if !covered.contains(&y)
            && let Some(bytes) = fetch_json_bytes(&net, &presets::nager_holidays_url(y, "ID"))
            && let Some(evs) = presets::parse_nager_holidays(&bytes)
        {
            covered.insert(y);
            events.extend(evs);
        }
    }
    if !covered.contains(&today.year)
        && let Ok((_, ics_evs)) = fetch_window(presets::INDONESIA_URL, preset_window())
    {
        events = presets::merge_indonesia_sources(events, &covered, ics_evs);
    } else {
        presets::dedup_day_events(&mut events);
    }
    if events.is_empty() {
        log::debug("built-in Indonesian calendar public APIs couldn't be read");
        return Err(Check::NoAnswer);
    }
    Ok(events)
}

fn fetch_international_online() -> Result<Vec<Event>, Check> {
    let (_, mut events) = fetch_window(presets::INTERNATIONAL_ICS_URL, preset_window()).inspect_err(|_| {
        log::debug("built-in International calendar feed couldn't be read");
    })?;
    presets::dedup_day_events(&mut events);
    if events.is_empty() {
        return Err(Check::NotCalendar);
    }
    Ok(events)
}

fn fetch_all() -> bool {
    let (feeds, want_id, want_intl): (Vec<(u64, String)>, bool, bool) = {
        let s = state();
        (s.feeds.iter().map(|f| (f.id, f.link.clone())).collect(), s.indonesia, s.international)
    };
    let fetched: Vec<_> = feeds
        .into_iter()
        .map(|(id, link)| {
            let found = fetch(&link).map(|(_, list)| list);
            if found.is_err() {
                // The link is secret: never in the log.
                log::debug(&format!("calendar {id} couldn't be read"));
            }
            (id, found)
        })
        .collect();
    let id_fetched = want_id.then(fetch_indonesia_online);
    let intl_fetched = want_intl.then(fetch_international_online);
    let all = fetched.iter().all(|(_, found)| found.is_ok())
        && id_fetched.as_ref().is_none_or(Result::is_ok)
        && intl_fetched.as_ref().is_none_or(Result::is_ok);
    let mut s = state();
    apply(&mut s, fetched);
    apply_indonesia(&mut s, id_fetched);
    apply_international(&mut s, intl_fetched);
    all
}

fn apply_indonesia(s: &mut State, fetched: Option<Result<Vec<Event>, Check>>) {
    if !s.indonesia {
        s.online_indonesia = None;
        return;
    }
    if let Some(Ok(list)) = fetched {
        s.online_indonesia = Some(list);
    }
}

fn apply_international(s: &mut State, fetched: Option<Result<Vec<Event>, Check>>) {
    if !s.international {
        s.online_international = None;
        return;
    }
    if let Some(Ok(list)) = fetched {
        s.online_international = Some(list);
    }
}

/// Takes in what was fetched: for calendars still followed only (one may
/// have been removed meanwhile), and one that couldn't be read keeps the
/// events it had.
fn apply(s: &mut State, fetched: Vec<(u64, Result<Vec<Event>, Check>)>) {
    for (id, found) in fetched {
        let Ok(list) = found else { continue };
        let Some(feed) = s.feeds.iter_mut().find(|f| f.id == id) else { continue };
        feed.count = Some(list.len());
        s.events.retain(|(of, _)| *of != id);
        s.events.extend(list.into_iter().map(|e| (id, e)));
    }
}

/// Stops following calendar `i` and forgets its events, not the others'.
fn drop_feed(s: &mut State, i: usize) -> bool {
    if i >= s.feeds.len() {
        return false;
    }
    let id = s.feeds.remove(i).id;
    s.events.retain(|(of, _)| *of != id);
    true
}

/// Whether one more calendar, behind `link`, can be followed.
fn room_for(feeds: &[Feed], link: &str) -> Result<(), Check> {
    if feeds.iter().any(|f| f.link == link) {
        return Err(Check::Already);
    }
    if feeds.len() >= MOST_FEEDS {
        return Err(Check::TooMany);
    }
    Ok(())
}

/// The link as fetched: webcal:// is https://, and nothing else is taken.
pub fn normal_link(text: &str) -> Option<String> {
    let t = text.trim();
    if t.is_empty() || t.len() > LONGEST_LINK || t.chars().any(char::is_whitespace) {
        return None;
    }
    let lower = t.to_ascii_lowercase();
    let rest = ["https://", "webcal://", "webcals://"].iter().find_map(|p| lower.starts_with(p).then(|| &t[p.len()..]))?;
    (rest.contains('.') && !rest.starts_with('/')).then(|| format!("https://{rest}"))
}

/// A name for a calendar without one of its own, from where it comes.
pub fn name_from_link(link: &str) -> String {
    let host = link.trim_start_matches("https://").split(['/', '?']).next().unwrap_or("").to_ascii_lowercase();
    let name = if host.ends_with("google.com") {
        "Google Calendar"
    } else if host.contains("outlook") || host.ends_with("office365.com") || host.ends_with("live.com") {
        "Outlook"
    } else if host.ends_with("todoist.com") {
        "Todoist"
    } else {
        "Calendar"
    };
    name.into()
}

/// The first colour not taken yet (or the next in turn).
fn free_colour(feeds: &[Feed]) -> usize {
    (0..COLOURS.len()).find(|c| feeds.iter().all(|f| f.colour_index != *c)).unwrap_or(feeds.len() % COLOURS.len())
}

/// Follows the calendar behind the link on the clipboard: checked first,
/// in the background (see `check`).
pub fn add(text: &str) {
    let Some(link) = normal_link(text) else {
        state().check = Check::NotALink;
        return;
    };
    {
        let mut s = state();
        if s.check == Check::Checking {
            // One at a time.
            return;
        }
        s.check = match room_for(&s.feeds, &link) {
            Ok(()) => Check::Checking,
            Err(why) => why,
        };
        if s.check != Check::Checking {
            return;
        }
    }
    net::spawn("calendar check", move || {
        let found = fetch(&link);
        let mut s = state();
        // Asked again: the list may have changed while it was read.
        s.check = match found.and_then(|f| room_for(&s.feeds, &link).map(|()| f)) {
            Ok((name, events)) => {
                let name = name.unwrap_or_else(|| name_from_link(&link));
                let colour_index = free_colour(&s.feeds);
                let count = events.len();
                let id = new_id();
                s.feeds.push(Feed { id, name: name.clone(), link, colour: COLOURS[colour_index], colour_index, count: Some(count) });
                s.events.extend(events.into_iter().map(|e| (id, e)));
                save(&s.feeds);
                Check::Found { name, events: count }
            }
            Err(why) => why,
        };
        drop(s);
        wake();
    });
}

/// Stops following calendar `i`; its link is forgotten.
pub fn remove(i: usize) {
    let mut s = state();
    if !drop_feed(&mut s, i) {
        return;
    }
    save(&s.feeds);
    s.check = Check::Idle;
    drop(s);
    // So the calendar shows it gone.
    wake();
}

pub fn feeds() -> Vec<Feed> {
    state().feeds.clone()
}

pub fn check() -> Check {
    state().check.clone()
}

/// A visual hint must never load the feed list or wait for the worker.
pub(crate) fn checking() -> bool {
    STATE.try_lock().is_ok_and(|s| s.check == Check::Checking)
}

/// Whether an event lasting from `start` to `end` is on day `d`.
fn touches(start: i64, end: i64, d: Day) -> bool {
    let day = d.number() * DAY_MIN;
    start < day + DAY_MIN && end.max(start + 1) > day
}

/// The events on day `d`, in their calendar's colour: all-day ones first.
pub fn on(d: Day) -> Vec<(Rgba, Event)> {
    on_in(&state(), d)
}

fn on_in(s: &State, d: Day) -> Vec<(Rgba, Event)> {
    let colour = |id: u64| s.feeds.iter().find(|f| f.id == id).map_or(COLOURS[0], |f| f.colour);
    let mut out: Vec<(Rgba, Event)> = s.events.iter().filter(|(_, e)| touches(e.start, e.end, d)).map(|(id, e)| (colour(*id), e.clone())).collect();
    if s.indonesia {
        out.extend(presets::indonesia_on(d, s.online_indonesia.as_deref()).into_iter().map(|e| (presets::INDONESIA_COLOUR, e)));
    }
    if s.international {
        out.extend(presets::international_on(d, s.online_international.as_deref()).into_iter().map(|e| (presets::INTERNATIONAL_COLOUR, e)));
    }
    out.sort_by_key(|(_, e)| (!e.all_day, e.start));
    out
}

/// The colours of the calendars with events on day `d`, once each.
pub fn colours_on(d: Day) -> Vec<Rgba> {
    colours_on_in(&state(), d)
}

fn colours_on_in(s: &State, d: Day) -> Vec<Rgba> {
    let seen: HashSet<u64> = s.events.iter().filter(|(_, e)| touches(e.start, e.end, d)).map(|(id, _)| *id).collect();
    let mut out: Vec<Rgba> = s.feeds.iter().filter(|f| seen.contains(&f.id)).map(|f| f.colour).collect();
    if s.indonesia && presets::has_indonesia_on(d, s.online_indonesia.as_deref()) {
        out.push(presets::INDONESIA_COLOUR);
    }
    if s.international && presets::has_international_on(d, s.online_international.as_deref()) {
        out.push(presets::INTERNATIONAL_COLOUR);
    }
    out
}

/// Calendars and events as if fetched, for pictures.
#[cfg(test)]
pub fn pretend(names: &[&str], events: Vec<(usize, Event)>) {
    let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    s.loaded = true;
    s.indonesia = false;
    s.international = false;
    s.online_indonesia = None;
    s.online_international = None;
    s.feeds = names
        .iter()
        .enumerate()
        .map(|(i, n)| Feed {
            id: i as u64,
            name: (*n).into(),
            link: String::new(),
            colour: COLOURS[i],
            colour_index: i,
            count: Some(events.iter().filter(|(f, _)| *f == i).count()),
        })
        .collect();
    s.events = events.into_iter().map(|(i, e)| (i as u64, e)).collect();
}

/// Calendars and events as if fetched, for pictures.
#[cfg(test)]
pub fn pretend_presets(indonesia: bool, international: bool) {
    let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    s.loaded = true;
    s.indonesia = indonesia;
    s.international = international;
    s.online_indonesia = None;
    s.online_international = None;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_failed_fetch_is_tried_again_soon_and_less_often_each_time() {
        assert_eq!(wait_after(0), EVERY);
        let minutes: Vec<u64> = (1..=6).map(|n| wait_after(n).as_secs() / 60).collect();
        assert_eq!(minutes, [1, 2, 4, 8, 16, 30]);
        assert_eq!(wait_after(u32::MAX), EVERY);
    }



    #[test]
    #[ignore = "fetches Google's public holiday calendar"]
    fn live_a_public_google_calendar_reads() {
        let link = normal_link("https://calendar.google.com/calendar/ical/en.usa%23holiday%40group.v.calendar.google.com/public/basic.ics").unwrap();
        let t = Instant::now();
        let (name, events) = fetch(&link).expect("read");
        println!("name given: {}, events: {}, all day: {}, took {} ms", name.is_some(), events.len(), events.iter().filter(|e| e.all_day).count(), t.elapsed().as_millis());
        assert!(!events.is_empty() && events.iter().all(|e| e.all_day && e.end > e.start));
        assert!(matches!(fetch("https://calendar.google.com/"), Err(Check::NotCalendar | Check::NoAnswer)));
    }

    #[test]
    fn only_web_links_are_taken_and_webcal_is_https() {
        assert_eq!(normal_link("  webcal://p01.calendar.example.com/a.ics "), Some("https://p01.calendar.example.com/a.ics".into()));
        assert_eq!(
            normal_link("https://calendar.google.com/calendar/ical/x/private-y/basic.ics").as_deref(),
            Some("https://calendar.google.com/calendar/ical/x/private-y/basic.ics")
        );
        assert_eq!(normal_link("HTTPS://Example.com/x").as_deref(), Some("https://Example.com/x"));
        for bad in ["", "http://example.com/a.ics", "file:///C:/x.ics", "https://", "https:///x", "call mum at 6", "https://a b.com", "javascript:alert(1)"] {
            assert_eq!(normal_link(bad), None, "{bad}");
        }
        assert_eq!(normal_link(&format!("https://e.com/{}", "a".repeat(LONGEST_LINK))), None);
    }

    #[test]
    fn a_calendar_without_a_name_is_named_after_where_it_comes_from() {
        assert_eq!(name_from_link("https://calendar.google.com/calendar/ical/x/basic.ics"), "Google Calendar");
        assert_eq!(name_from_link("https://outlook.live.com/owa/calendar/x/calendar.ics"), "Outlook");
        assert_eq!(name_from_link("https://outlook.office365.com/owa/calendar/x/calendar.ics"), "Outlook");
        assert_eq!(name_from_link("https://ext.todoist.com/export/ical/todoist?user_id=1"), "Todoist");
        assert_eq!(name_from_link("https://example.org/cal.ics"), "Calendar");
    }

    fn ev(start: i64, all_day: bool) -> Event {
        Event { title: format!("e{start}").into(), start, end: start + 30, all_day }
    }

    #[test]
    fn the_note_comes_within_ten_minutes_of_the_start_and_only_once() {
        let events = [ev(1000, false), ev(1005, false), ev(1011, false), ev(990, false), ev(1003, true)];
        let mut noted = HashSet::new();
        let first: Vec<i64> = due(&events, 1000, &noted).iter().map(|e| e.start).collect();
        assert_eq!(first, [1005], "not one already begun, too far off or all day");
        noted.insert((1005, "e1005".into()));
        assert!(due(&events, 1000, &noted).is_empty(), "noted once");
        let later: Vec<i64> = due(&events, 1001, &noted).iter().map(|e| e.start).collect();
        assert_eq!(later, [1011], "now 10 minutes away");
    }

    #[test]
    fn an_event_is_on_every_day_it_touches() {
        let d = Day { year: 2026, month: 12, day: 10 };
        let midnight = d.number() * DAY_MIN;
        assert!(touches(midnight + 600, midnight + 660, d));
        assert!(!touches(midnight + DAY_MIN, midnight + DAY_MIN + 60, d), "the next day's");
        assert!(!touches(midnight - DAY_MIN, midnight, d), "yesterday's all-day event ends at midnight");
        assert!(touches(midnight - 60, midnight + 60, d), "over midnight");
        assert!(touches(midnight, midnight, d), "no length at all");
    }

    fn followed(id: u64, link: &str) -> Feed {
        Feed { id, name: format!("f{id}"), link: link.into(), colour: COLOURS[id as usize % COLOURS.len()], colour_index: id as usize, count: None }
    }

    fn three() -> State {
        State {
            loaded: true,
            feeds: vec![followed(1, "https://a.com/1"), followed(2, "https://a.com/2"), followed(3, "https://a.com/3")],
            events: Vec::new(),
            check: Check::Idle,
            indonesia: false,
            international: false,
            online_indonesia: None,
            online_international: None,
        }
    }

    fn ids_of(s: &State) -> Vec<(u64, i64)> {
        s.events.iter().map(|(id, e)| (*id, e.start)).collect()
    }

    #[test]
    fn a_calendar_removed_while_fetching_takes_no_one_elses_events() {
        let mut s = three();
        let fetched = vec![(1, Ok(vec![ev(10, false)])), (2, Ok(vec![ev(20, false)])), (3, Ok(vec![ev(30, false)]))];
        drop_feed(&mut s, 1);
        apply(&mut s, fetched);
        assert_eq!(ids_of(&s), [(1, 10), (3, 30)]);
        assert_eq!(s.feeds.iter().map(|f| f.count).collect::<Vec<_>>(), [Some(1), Some(1)]);
    }

    #[test]
    fn a_calendar_that_cant_be_read_keeps_its_last_events() {
        let mut s = three();
        apply(&mut s, vec![(1, Ok(vec![ev(10, false)])), (2, Ok(vec![ev(20, false), ev(21, false)]))]);
        apply(&mut s, vec![(1, Err(Check::NoAnswer)), (2, Ok(vec![ev(22, false)]))]);
        assert_eq!(ids_of(&s), [(1, 10), (2, 22)]);
        assert_eq!(s.feeds[0].count, Some(1), "still the last count");
    }

    #[test]
    fn removing_a_calendar_leaves_the_others_events() {
        let mut s = three();
        apply(&mut s, vec![(1, Ok(vec![ev(10, false)])), (2, Ok(vec![ev(20, false)])), (3, Ok(vec![ev(30, false)]))]);
        drop_feed(&mut s, 0);
        assert_eq!(ids_of(&s), [(2, 20), (3, 30)]);
        drop_feed(&mut s, 9);
        assert_eq!(s.feeds.len(), 2, "no such calendar: nothing happens");
    }

    #[test]
    fn the_same_link_twice_or_one_too_many_is_refused() {
        let s = three();
        assert_eq!(room_for(&s.feeds, "https://a.com/2"), Err(Check::Already));
        assert_eq!(room_for(&s.feeds, "https://a.com/4"), Ok(()));
        let full: Vec<Feed> = (0..MOST_FEEDS as u64).map(|i| followed(i, &format!("https://b.com/{i}"))).collect();
        assert_eq!(room_for(&full, "https://a.com/4"), Err(Check::TooMany));
    }

    #[test]
    fn a_calendars_secret_link_is_never_printed() {
        let f = followed(1, "https://calendar.google.com/private-secret123/basic.ics");
        let shown = format!("{f:?}");
        assert!(!shown.contains("secret123") && shown.contains("f1"), "{shown}");
    }

    #[test]
    fn each_calendar_gets_a_colour_of_its_own() {
        let feed = |c: usize| Feed { id: c as u64, name: String::new(), link: String::new(), colour: COLOURS[c], colour_index: c, count: None };
        assert_eq!(free_colour(&[]), 0);
        assert_eq!(free_colour(&[feed(0), feed(2)]), 1);
        let all: Vec<Feed> = (0..COLOURS.len()).map(feed).collect();
        assert_eq!(free_colour(&all), 0);
    }

    #[test]
    fn builtin_indonesia_and_international_calendars_combine_without_touching_user_feeds() {
        let mut s = three();
        s.indonesia = true;
        s.international = true;
        let may_1 = Day { year: 2026, month: 5, day: 1 };
        let items = on_in(&s, may_1);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0], (presets::INDONESIA_COLOUR, Event { title: "Hari Buruh Internasional".into(), start: may_1.number() * DAY_MIN, end: (may_1.number() + 1) * DAY_MIN, all_day: true }));
        assert_eq!(items[1], (presets::INTERNATIONAL_COLOUR, Event { title: "International Workers' Day".into(), start: may_1.number() * DAY_MIN, end: (may_1.number() + 1) * DAY_MIN, all_day: true }));
        assert_eq!(colours_on_in(&s, may_1), [presets::INDONESIA_COLOUR, presets::INTERNATIONAL_COLOUR]);
        assert_eq!(s.feeds.len(), 3, "preset calendars do not consume user feed slots");
        let raw_events: Vec<Event> = items.into_iter().map(|(_, e)| e).collect();
        assert!(due(&raw_events, may_1.number() * DAY_MIN - 5, &HashSet::new()).is_empty(), "all-day presets never pop up");

        // Stale online Indonesian fetch is discarded if the option was disabled mid-flight.
        s.indonesia = false;
        apply_indonesia(&mut s, Some(Ok(vec![Event { title: "Hari Tahun Baru".into(), start: 0, end: DAY_MIN, all_day: true }])));
        assert!(s.online_indonesia.is_none());
        assert_eq!(colours_on_in(&s, may_1), [presets::INTERNATIONAL_COLOUR]);
        // Stale online International fetch is discarded if disabled mid-flight too.
        s.international = false;
        apply_international(&mut s, Some(Ok(vec![Event { title: "World Cancer Day".into(), start: may_1.number() * DAY_MIN, end: (may_1.number() + 1) * DAY_MIN, all_day: true }])));
        assert!(s.online_international.is_none());
        assert!(colours_on_in(&s, may_1).is_empty());
    }

    #[test]
    #[ignore = "fetches live public Indonesian and International holiday APIs"]
    fn live_indonesian_and_international_public_apis_read() {
        let id_events = fetch_indonesia_online().expect("read Indonesian public APIs");
        assert!(!id_events.is_empty() && id_events.iter().all(|e| e.all_day && e.end > e.start));
        let (_, google_ics) = fetch_window(presets::INDONESIA_URL, preset_window()).expect("read Google Indonesian ICS");
        assert!(!google_ics.is_empty());
        let intl_events = fetch_international_online().expect("read International UN ICS");
        assert!(!intl_events.is_empty() && intl_events.iter().all(|e| e.all_day && e.end > e.start));
        println!("Indonesia online events: {}, Google ID ICS events: {}, International UN events: {}", id_events.len(), google_ics.len(), intl_events.len());
    }
}
