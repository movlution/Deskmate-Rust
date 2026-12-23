//! Media sessions from Windows' media controls (GSMTC): every app that shows
//! up in the Windows volume flyout — browser tabs, Spotify, media players.
//!
//! All WinRT work happens on threadpool/MTA threads; the UI thread only gets
//! `AppEvent::Media` snapshots and calls `act` for buttons (non-blocking).

use std::collections::VecDeque;
use std::sync::{
    Arc, Condvar, Mutex, Weak,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session, GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Storage::Streams::DataReader;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::SystemInformation::{GetSystemTimeAsFileTime, GetTickCount64};
use windows::core::Result;

use super::timeline::{ART_RETRIES, SessionState, art_retry_due, choose_art, counting_from, pick_session};
use super::{MediaSnapshot, MusicAction};
use crate::events::{AppEvent, EventSender};
use crate::log;

/// Largest thumbnail we read (bytes); art is small, this guards odd sources.
const MAX_ART_BYTES: u32 = 4 * 1024 * 1024;
const TICKS_PER_MS: i64 = 10_000;

struct Tracked {
    session: Session,
    id: String,
    playing: bool,
    last_active_ms: u64,
    /// When we saw it start playing again after a pause (tick ms); 0 if it
    /// was already playing when we first saw it.
    resumed_ms: u64,
    tokens: [i64; 3],
}

#[derive(Default)]
struct State {
    manager: Option<(Manager, i64, i64)>,
    sessions: Vec<Tracked>,
    /// The track the picture is for.
    art_key: Option<(String, String)>,
    art: Option<Arc<Vec<u8>>>,
    /// The last track's picture: a browser gives it a little longer.
    art_before: Option<Arc<Vec<u8>>>,
    /// Late-art lookups made for this track, and whether one is on its way.
    art_tries: u8,
    art_pending: bool,
    last_sent: Option<Option<MediaSnapshot>>,
    shown: Shown,
    next_binding: u64,
}

/// Wait between looks for art that arrives after the title.
const ART_RETRY_MS: u64 = 700;

#[derive(Default)]
struct Shown {
    session: Option<Session>,
    key: Option<(String, String, String, i64)>,
    binding: u64,
    start_ticks: i64,
    duration_ms: u64,
    no_seek: bool,
}

const ACTION_LIMIT: usize = 12;

#[derive(Default)]
struct Inbox {
    stopped: bool,
    refresh: bool,
    actions: VecDeque<(u64, MusicAction)>,
}

enum Work {
    Refresh,
    ArtRetry,
    Act(u64, MusicAction),
}

impl Inbox {
    fn action(&mut self, binding: u64, action: MusicAction) -> bool {
        if self.stopped || self.actions.len() >= ACTION_LIMIT {
            return false;
        }
        self.actions.push_back((binding, action));
        true
    }
}

struct Shared {
    source: u64,
    tx: EventSender,
    inbox: Mutex<Inbox>,
    wake: Condvar,
    binding: AtomicU64,
}

pub struct MusicService {
    shared: Arc<Shared>,
}

fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

/// Converts a WinRT DateTime (100 ns since 1601, same as FILETIME) to tick ms.
fn datetime_to_tick_ms(universal: i64) -> u64 {
    let ft = unsafe { GetSystemTimeAsFileTime() };
    let now_ft = ((ft.dwHighDateTime as i64) << 32) | ft.dwLowDateTime as i64;
    let now = now_ms();
    if universal <= 0 || universal > now_ft {
        return now;
    }
    now.saturating_sub(((now_ft - universal) / TICKS_PER_MS) as u64)
}

impl MusicService {
    pub fn start(tx: EventSender) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let shared = Arc::new(Shared { source: NEXT.fetch_add(1, Ordering::Relaxed), tx, inbox: Mutex::new(Inbox::default()), wake: Condvar::new(), binding: AtomicU64::new(0) });
        let worker = Arc::clone(&shared);
        if let Err(e) = std::thread::Builder::new().name("music".into()).spawn(move || {
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            run(&worker);
            if com {
                unsafe { CoUninitialize() };
            }
        }) {
            log::debug(&format!("music thread failed: {e}"));
        }
        Self { shared }
    }

    pub fn accepts(&self, source: u64) -> bool {
        self.shared.source == source
    }

    /// The UI queues only actions for the track it is actually showing.
    pub fn act(&self, binding: u64, action: MusicAction) -> bool {
        if !binding_matches(binding, self.shared.binding.load(Ordering::Acquire)) {
            return false;
        }
        let queued = self.shared.inbox.lock().unwrap_or_else(|e| e.into_inner()).action(binding, action);
        if queued {
            self.shared.wake.notify_one();
        }
        queued
    }
}

impl Drop for MusicService {
    fn drop(&mut self) {
        // Do not touch the WinRT state here. In particular a blocked provider
        // cannot block the window closing or the panel being removed.
        let mut inbox = self.shared.inbox.lock().unwrap_or_else(|e| e.into_inner());
        inbox.stopped = true;
        inbox.actions.clear();
        drop(inbox);
        self.shared.wake.notify_one();
    }
}

fn binding_matches(displayed: u64, live: u64) -> bool {
    displayed != 0 && displayed == live
}

fn changed(weak: &Weak<Shared>) {
    if let Some(shared) = weak.upgrade() {
        let mut inbox = shared.inbox.lock().unwrap_or_else(|e| e.into_inner());
        if !inbox.stopped {
            inbox.refresh = true;
            shared.wake.notify_one();
        }
    }
}

fn next(shared: &Shared, art: Option<Instant>, after_refresh: bool) -> Option<Work> {
    let mut inbox = shared.inbox.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if inbox.stopped {
            return None;
        }
        // Check newly signalled media changes before acting, but during a
        // flood give already-validated commands a chance to run.
        if after_refresh && let Some((binding, action)) = inbox.actions.pop_front() {
            return Some(Work::Act(binding, action));
        }
        if art.is_some_and(|at| at <= Instant::now()) {
            return Some(Work::ArtRetry);
        }
        if std::mem::take(&mut inbox.refresh) {
            return Some(Work::Refresh);
        }
        if let Some((binding, action)) = inbox.actions.pop_front() {
            return Some(Work::Act(binding, action));
        }
        inbox = if let Some(at) = art {
            shared.wake.wait_timeout(inbox, at.saturating_duration_since(Instant::now())).unwrap_or_else(|e| e.into_inner()).0
        } else {
            shared.wake.wait(inbox).unwrap_or_else(|e| e.into_inner())
        };
    }
}

fn run(shared: &Arc<Shared>) {
    let weak = Arc::downgrade(shared);
    let manager = match init(&weak) {
        Ok(manager) => manager,
        Err(e) => {
            log::debug(&format!("media sessions unavailable: {e}"));
            return;
        }
    };
    let mut state = State { manager: Some(manager), ..State::default() };
    changed(&weak);
    let mut retry = None;
    let mut after_refresh = false;
    while let Some(work) = next(shared, retry, after_refresh) {
        after_refresh = !matches!(work, Work::Act(..));
        match work {
            Work::Act(binding, action) => {
                // A pending command may have become stale while waiting.
                if binding_matches(binding, state.shown.binding) {
                    act(&state.shown, action);
                }
            }
            Work::Refresh | Work::ArtRetry => {
                if matches!(work, Work::ArtRetry) {
                    retry = None;
                    state.art_pending = false;
                }
                if refresh(shared, &mut state, &weak) {
                    retry = Some(Instant::now() + Duration::from_millis(ART_RETRY_MS));
                }
            }
        }
    }
    for t in state.sessions.drain(..) {
        unsubscribe(&t);
    }
    if let Some((manager, sessions, current)) = state.manager.take() {
        let _ = manager.RemoveSessionsChanged(sessions);
        let _ = manager.RemoveCurrentSessionChanged(current);
    }
}

fn act(shown: &Shown, action: MusicAction) {
    let Some(s) = &shown.session else { return };
    let result = match action {
        MusicAction::PlayPause => s.TryTogglePlayPauseAsync().map(drop),
        MusicAction::Next => s.TrySkipNextAsync().map(drop),
        MusicAction::Prev => s.TrySkipPreviousAsync().map(drop),
        MusicAction::Seek(f) => {
            if shown.no_seek || shown.duration_ms == 0 || !f.is_finite() { return; }
            let ms = (f.clamp(0.0, 1.0) as f64 * shown.duration_ms as f64) as i64;
            s.TryChangePlaybackPositionAsync(shown.start_ticks.saturating_add(ms.saturating_mul(TICKS_PER_MS))).map(drop)
        }
    };
    if let Err(e) = result {
        log::debug(&format!("media action failed: {e}"));
    }
}

fn init(weak: &Weak<Shared>) -> Result<(Manager, i64, i64)> {
    let manager = Manager::RequestAsync()?.join()?;
    let w = weak.clone();
    let sessions = manager.SessionsChanged(&TypedEventHandler::new(move |_, _| {
        changed(&w);
        Ok(())
    }))?;
    let w = weak.clone();
    let current = manager
        .CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
            changed(&w);
            Ok(())
        }))
        .inspect_err(|_| {
            let _ = manager.RemoveSessionsChanged(sessions);
        })?;
    Ok((manager, sessions, current))
}

fn subscribe(session: &Session, weak: &Weak<Shared>) -> [i64; 3] {
    let mk = || {
        let w = weak.clone();
        move || changed(&w)
    };
    let a = mk();
    let b = mk();
    let c = mk();
    [
        session.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
            a();
            Ok(())
        })),
        session.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
            b();
            Ok(())
        })),
        session.TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| {
            c();
            Ok(())
        })),
    ]
    .map(|r| r.unwrap_or(0))
}

fn unsubscribe(t: &Tracked) {
    let [a, b, c] = t.tokens;
    let _ = t.session.RemoveMediaPropertiesChanged(a);
    let _ = t.session.RemovePlaybackInfoChanged(b);
    let _ = t.session.RemoveTimelinePropertiesChanged(c);
}

fn is_playing(s: &Session) -> bool {
    s.GetPlaybackInfo().and_then(|p| p.PlaybackStatus()).map(|st| st == Status::Playing).unwrap_or(false)
}

/// Re-reads all sessions, picks one, and sends a snapshot if anything changed.
fn refresh(shared: &Shared, st: &mut State, weak: &Weak<Shared>) -> bool {
    let Some((manager, _, _)) = st.manager.clone() else { return false };
    let now = now_ms();

    // Sync the tracked list with the manager's sessions.
    let list: Vec<Session> = manager.GetSessions().map(|v| v.into_iter().collect()).unwrap_or_default();
    let mut kept = Vec::with_capacity(list.len());
    let mut old = std::mem::take(&mut st.sessions);
    for s in list {
        let t = match old.iter().position(|t| t.session == s) {
            Some(i) => old.swap_remove(i),
            None => Tracked {
                id: s.SourceAppUserModelId().map(|h| h.to_string_lossy()).unwrap_or_default(),
                tokens: subscribe(&s, weak),
                playing: is_playing(&s),
                session: s,
                last_active_ms: now,
                resumed_ms: 0,
            },
        };
        kept.push(t);
    }
    for gone in &old {
        unsubscribe(gone);
    }
    for t in &mut kept {
        let playing = is_playing(&t.session);
        if playing && !t.playing {
            t.last_active_ms = now;
            t.resumed_ms = now;
        }
        t.playing = playing;
    }
    st.sessions = kept;

    let current = manager.GetCurrentSession().ok().and_then(|s| st.sessions.iter().position(|t| t.session == s));
    let current_id = current.map(|i| st.sessions[i].id.clone());
    let states: Vec<SessionState> = st.sessions.iter().map(|t| SessionState { id: t.id.clone(), playing: t.playing, last_active_ms: t.last_active_ms }).collect();
    // Prefer exactly Windows' current session object when ids repeat (browser tabs).
    let pick = pick_session(&states, current_id.as_deref()).map(|i| if !states[i].playing && current.is_some() { current.unwrap_or(i) } else { i });

    let built = pick.and_then(|i| snapshot(st, i));
    let (mut snap, start_ticks) = built.map_or((None, 0), |(s, start)| (Some(s), start));
    st.shown = match (&mut snap, pick) {
        (Some(s), Some(i)) => {
            let session = &st.sessions[i].session;
            let key = (s.title.clone(), s.artist.clone(), s.album.clone(), start_ticks);
            if st.shown.session.as_ref() != Some(session) || st.shown.key.as_ref() != Some(&key) {
                st.next_binding = st.next_binding.wrapping_add(1).max(1);
            }
            s.binding = st.next_binding;
            Shown { session: Some(session.clone()), key: Some(key), binding: s.binding, start_ticks, duration_ms: s.duration_ms, no_seek: s.no_seek }
        }
        _ => Shown::default(),
    };
    let retry = snap.is_some() && wants_art_retry(st);
    // There is one publisher. The mailbox lock guards only the final stopped
    // check and non-blocking post, never a provider call.
    let inbox = shared.inbox.lock().unwrap_or_else(|e| e.into_inner());
    if !inbox.stopped {
        shared.binding.store(st.shown.binding, Ordering::Release);
        if st.last_sent.as_ref() != Some(&snap) {
            st.last_sent = Some(snap.clone());
            shared.tx.send(AppEvent::Media { source: shared.source, snapshot: snap });
        }
    }
    retry
}

/// Counts a late-art lookup for the shown track, one at a time.
fn wants_art_retry(st: &mut State) -> bool {
    let due = !st.art_pending && art_retry_due(st.art_tries);
    if due {
        st.art_tries += 1;
        st.art_pending = true;
    }
    due
}

/// Apple Music for Windows puts "Artist — Album" in the artist and leaves
/// the album empty, which hides the song from the lyrics search. Only spaced
/// em or en dashes split it, so a name like "AC-DC" stays whole.
const APPLE_MUSIC_ID: &str = "applemusic";
const APPLE_SEPARATORS: [&str; 2] = [" \u{2014} ", " \u{2013} "];

/// The artist and album, told apart when the app ran them together.
fn artist_and_album(app_id: &str, artist: &str, album: &str) -> (String, String) {
    let whole = (artist.to_string(), album.to_string());
    if !album.is_empty() || !app_id.to_ascii_lowercase().contains(APPLE_MUSIC_ID) {
        return whole;
    }
    APPLE_SEPARATORS
        .iter()
        .find_map(|sep| artist.split_once(sep))
        .map(|(a, b)| (a.trim().to_string(), b.trim().to_string()))
        .filter(|(a, _)| !a.is_empty())
        .unwrap_or(whole)
}

/// Extracts (position_ms, duration_ms, start_ticks) from GSMTC timeline ticks,
/// falling back to MinSeekTime/MaxSeekTime when a player leaves EndTime at 0.
fn parse_timeline(start: i64, end: i64, min_seek: i64, max_seek: i64, pos: i64) -> (u64, u64, i64) {
    let (origin, finish) = if end > start {
        (start, end)
    } else if max_seek > min_seek {
        (min_seek, max_seek)
    } else if max_seek > 0 {
        (0, max_seek)
    } else {
        (start, end)
    };
    let pos_ms = (pos.saturating_sub(origin).max(0) / TICKS_PER_MS) as u64;
    let dur_ms = (finish.saturating_sub(origin).max(0) / TICKS_PER_MS) as u64;
    (pos_ms, dur_ms, origin)
}

fn snapshot(st: &mut State, i: usize) -> Option<(MediaSnapshot, i64)> {
    let t = &st.sessions[i];
    let props = t.session.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
    let title = props.Title().map(|h| h.to_string_lossy()).unwrap_or_default();
    let artist = props.Artist().map(|h| h.to_string_lossy()).unwrap_or_default();
    let album = props.AlbumTitle().map(|h| h.to_string_lossy()).unwrap_or_default();
    let (artist, album) = artist_and_album(&t.id, &artist, &album);
    let info = t.session.GetPlaybackInfo().ok();
    let no_seek = info.as_ref().and_then(|p| p.Controls().ok()).and_then(|c| c.IsPlaybackPositionEnabled().ok()) == Some(false);
    let rate = info.as_ref().and_then(|p| p.PlaybackRate().ok()).and_then(|r| r.Value().ok()).unwrap_or(1.0);
    let (position_ms, duration_ms, start_ticks, updated_at_ms) = match t.session.GetTimelineProperties() {
        Ok(tl) => {
            let start = tl.StartTime().map(|d| d.duration).unwrap_or(0);
            let end = tl.EndTime().map(|d| d.duration).unwrap_or(0);
            let pos = tl.Position().map(|d| d.duration).unwrap_or(0);
            let upd = tl.LastUpdatedTime().map(|d| d.universal_time).unwrap_or(0);
            let min = tl.MinSeekTime().map(|d| d.duration).unwrap_or(0);
            let max = tl.MaxSeekTime().map(|d| d.duration).unwrap_or(0);
            let (position, duration, origin) = parse_timeline(start, end, min, max, pos);
            (position, duration, origin, counting_from(datetime_to_tick_ms(upd), t.resumed_ms))
        }
        Err(_) => (0, 0, 0, now_ms()),
    };
    let playing = t.playing;
    let app_id = t.id.clone();

    let key = (title.clone(), artist.clone());
    if st.art_key.as_ref() != Some(&key) {
        st.art_before = st.art.take().or(st.art_before.take());
        st.art_key = Some(key);
        st.art_tries = 0;
    }
    // Apps often send the title first and the thumbnail a moment later, so
    // it is read again until the last late look.
    if st.art_tries <= ART_RETRIES {
        let settled = st.art_tries == ART_RETRIES && !st.art_pending;
        let read = read_thumbnail(&props).map(Arc::new);
        st.art = choose_art(read, st.art.take(), st.art_before.as_ref(), settled);
        if settled {
            st.art_tries += 1;
        }
    }
    Some((MediaSnapshot { binding: 0, no_seek, app_id, title, artist, album, playing, position_ms, duration_ms, updated_at_ms, rate, art: st.art.clone() }, start_ticks))
}

fn read_thumbnail(props: &windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties) -> Option<Vec<u8>> {
    let stream = props.Thumbnail().ok()?.OpenReadAsync().ok()?.join().ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > MAX_ART_BYTES as u64 {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).ok()?).ok()?;
    let n = reader.LoadAsync(size as u32).ok()?.join().ok()?;
    let mut buf = vec![0u8; n as usize];
    reader.ReadBytes(&mut buf).ok()?;
    Some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    const APPLE: &str = "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App";

    #[test]
    fn apple_music_artist_and_album_are_told_apart() {
        // Apple Music for Windows sends "Artist — Album" as the artist and
        // leaves the album empty.
        let got = artist_and_album(APPLE, "Queen \u{2014} A Night at the Opera", "");
        assert_eq!(got, ("Queen".to_string(), "A Night at the Opera".to_string()));
        let got = artist_and_album(APPLE, "Queen \u{2013} Jazz", "");
        assert_eq!(got, ("Queen".to_string(), "Jazz".to_string()));
    }

    #[test]
    fn other_artists_and_apps_are_left_as_they_are() {
        let keep = |id: &str, a: &str, b: &str| artist_and_album(id, a, b) == (a.to_string(), b.to_string());
        assert!(keep(APPLE, "AC-DC", ""));
        assert!(keep(APPLE, "Queen \u{2014} Live", "Live Killers"));
        assert!(keep("Spotify.exe", "Queen \u{2014} Jazz", ""));
    }
    #[test]
    fn timeline_falls_back_to_seek_bounds_when_end_time_is_zero() {
        assert_eq!(parse_timeline(0, 0, 0, 180_000 * TICKS_PER_MS, 45_000 * TICKS_PER_MS), (45_000, 180_000, 0));
        assert_eq!(parse_timeline(10 * TICKS_PER_MS, 100 * TICKS_PER_MS, 0, 0, 40 * TICKS_PER_MS), (30, 90, 10 * TICKS_PER_MS));
        assert_eq!(parse_timeline(0, 0, 0, 0, 0), (0, 0, 0));
    }



    #[test]
    fn dropping_music_never_waits_for_a_blocked_provider() {
        use std::sync::mpsc;
        let (tx, _events) = EventSender::new(Default::default());
        let shared = Arc::new(Shared { source: 1, tx, inbox: Mutex::new(Inbox::default()), wake: Condvar::new(), binding: AtomicU64::new(1) });
        let service = MusicService { shared: Arc::clone(&shared) };
        let (entered, seeing_provider) = mpsc::channel();
        let (release, provider) = mpsc::channel();
        let caller = std::thread::spawn(move || {
            assert!(matches!(next(&shared, None, false), Some(Work::Refresh)));
            entered.send(()).unwrap();
            provider.recv().unwrap(); // fake a delayed WinRT read
            assert!(next(&shared, None, true).is_none());
        });
        changed(&Arc::downgrade(&service.shared));
        seeing_provider.recv_timeout(Duration::from_secs(3)).unwrap();
        let (closed, done) = mpsc::channel();
        let close = std::thread::spawn(move || {
            drop(service);
            let _ = closed.send(());
        });
        let closed_before_provider = done.recv_timeout(Duration::from_secs(3)).is_ok();
        release.send(()).unwrap();
        close.join().unwrap();
        caller.join().unwrap();
        assert!(closed_before_provider);
    }

    #[test]
    fn media_action_must_match_the_displayed_track_and_inbox_is_bounded() {
        assert!(binding_matches(8, 8));
        assert!(!binding_matches(7, 8));
        assert!(!binding_matches(0, 0));
        let mut inbox = Inbox::default();
        for _ in 0..ACTION_LIMIT {
            assert!(inbox.action(8, MusicAction::PlayPause));
        }
        assert!(!inbox.action(8, MusicAction::Next));
        inbox.actions.clear();
        inbox.stopped = true;
        assert!(!inbox.action(8, MusicAction::Next));
    }
}
