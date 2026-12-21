//! Both visible controls surfaces share one demand-driven Core Audio mixer.
//! Views and their input state remain private to each Controls service; only
//! native session discovery, validation and writes are serialized here.

use std::sync::{Arc, Mutex, Weak, mpsc};
use std::time::{Duration, Instant};

use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

use super::{Mixer, MixerChange, MixerError, MixerId, MixerPermit, MixerRow, MixerState, MIXER_REFRESH};
use crate::log;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const REQUEST_CAPACITY: usize = 8;

#[derive(Clone)]
pub(super) struct Snapshot {
    pub(super) state: MixerState,
    pub(super) endpoint: Option<String>,
}

impl Snapshot {
    pub(super) fn unavailable() -> Self {
        Self { state: MixerState::unavailable(), endpoint: None }
    }
}

#[derive(Clone)]
pub(super) struct Lease(Arc<Hub>);

struct Hub {
    send: mpsc::SyncSender<Request>,
}

static HUB: Mutex<Weak<Hub>> = Mutex::new(Weak::new());
// A reopened surface cannot create a second native binding before its
// previous cache and COM subscriptions have finished rundown.
static NATIVE: Mutex<()> = Mutex::new(());

enum Action {
    Read { recheck_output: bool },
    Write(MixerId, MixerChange, MixerPermit),
}

struct Response {
    snapshot: Arc<Snapshot>,
    error: Option<MixerError>,
}

struct Request {
    action: Action,
    expires: Instant,
    answer: mpsc::SyncSender<Response>,
}

fn lease_shared<T>(slot: &Mutex<Weak<T>>, start: impl FnOnce() -> Option<Arc<T>>) -> Option<Arc<T>> {
    let mut slot = slot.lock().ok()?;
    if let Some(current) = slot.upgrade() {
        return Some(current);
    }
    let current = start()?;
    *slot = Arc::downgrade(&current);
    Some(current)
}

impl Lease {
    pub(super) fn open() -> Option<Self> {
        lease_shared(&HUB, || {
            let (send, receive) = mpsc::sync_channel(REQUEST_CAPACITY);
            // The worker owns only the receiver. Dropping the last open Mixer
            // page disconnects and releases its COM subscriptions and cache.
            let spawned = std::thread::Builder::new().name("audio-mixer".into()).spawn(move || {
                serialize_native(&NATIVE, || {
                    if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
                        return;
                    }
                    run(receive);
                    unsafe { CoUninitialize() };
                });
            });
            if let Err(error) = spawned {
                log::debug(&format!("mixer thread failed to start: {error}"));
                return None;
            }
            Some(Arc::new(Hub { send }))
        })
        .map(Self)
    }

    fn request(&self, action: Action) -> Option<Response> {
        let (send, receive) = mpsc::sync_channel(1);
        self.0.send.try_send(Request { action, expires: Instant::now() + REQUEST_TIMEOUT, answer: send }).ok()?;
        receive.recv_timeout(REQUEST_TIMEOUT).ok()
    }

    pub(super) fn read(&self, recheck_output: bool) -> Option<Arc<Snapshot>> {
        self.request(Action::Read { recheck_output }).map(|response| response.snapshot)
    }

    pub(super) fn write(&self, id: MixerId, change: MixerChange, permit: MixerPermit) -> Option<(Arc<Snapshot>, Option<MixerError>)> {
        self.request(Action::Write(id, change, permit)).map(|response| (response.snapshot, response.error))
    }
}

trait Endpoint {
    fn snapshot(&mut self) -> Snapshot;
    fn default_is_current(&self) -> bool;
    fn adjust(&self, id: MixerId, change: MixerChange, permit: &MixerPermit) -> Result<MixerRow, MixerError>;
}

#[derive(Default)]
struct Native(Option<Mixer>);

impl Endpoint for Native {
    fn snapshot(&mut self) -> Snapshot {
        if self.0.is_none() {
            self.0 = Mixer::new().ok();
        }
        let Some(mixer) = &mut self.0 else { return Snapshot::unavailable() };
        let state = mixer.poll();
        Snapshot { state, endpoint: mixer.bound_id().map(str::to_owned) }
    }

    fn default_is_current(&self) -> bool {
        self.0.as_ref().is_some_and(Mixer::default_is_current)
    }

    fn adjust(&self, id: MixerId, change: MixerChange, permit: &MixerPermit) -> Result<MixerRow, MixerError> {
        self.0.as_ref().ok_or(MixerError::Unavailable)?.adjust_while(id, change, || permit.live())
    }
}

struct Cache<E> {
    endpoint: E,
    next: Option<Instant>,
    snapshot: Arc<Snapshot>,
}

impl<E: Endpoint> Cache<E> {
    fn new(endpoint: E) -> Self {
        Self { endpoint, next: None, snapshot: Arc::new(Snapshot::unavailable()) }
    }

    fn refresh(&mut self, now: Instant, recheck_output: bool) {
        if self.next.is_none_or(|at| now >= at) || (recheck_output && !self.endpoint.default_is_current()) {
            self.refresh_now(now);
        }
    }

    fn refresh_now(&mut self, now: Instant) {
        self.snapshot = Arc::new(self.endpoint.snapshot());
        self.next = Some(Instant::now().max(now) + MIXER_REFRESH);
    }

    fn handle(&mut self, action: Action, now: Instant) -> Response {
        let error = match action {
            Action::Read { recheck_output } => {
                self.refresh(now, recheck_output);
                None
            }
            Action::Write(id, change, permit) => match self.endpoint.adjust(id, change, &permit) {
                Ok(row) => {
                    if let Some(old) = Arc::make_mut(&mut self.snapshot).state.rows.iter_mut().find(|r| r.id == id) {
                        *old = row;
                    }
                    None
                }
                Err(error) => {
                    self.refresh_now(now);
                    Some(error)
                }
            },
        };
        Response { snapshot: self.snapshot.clone(), error }
    }
}

fn answer<E: Endpoint>(cache: &mut Cache<E>, request: Request, now: Instant) {
    // A request that sat too long in the queue must never become a write on
    // an old route after the client has already stopped waiting.
    let live = match &request.action {
        Action::Read { .. } => true,
        Action::Write(_, _, permit) => permit.live(),
    };
    if live && now < request.expires {
        let response = cache.handle(request.action, now);
        let _ = request.answer.send(response);
    }
}

fn serialize_native(ownership: &Mutex<()>, run: impl FnOnce()) {
    let _rundown = ownership.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    run();
}

fn run(receive: mpsc::Receiver<Request>) {
    let mut cache = Cache::new(Native::default());
    while let Ok(request) = receive.recv() {
        answer(&mut cache, request, Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct AudioFixture {
        reads: Cell<u32>,
        writes: Cell<u32>,
        route: Cell<u64>,
        current: Cell<u64>,
        level: Cell<f32>,
    }

    impl Default for AudioFixture {
        fn default() -> Self {
            Self { reads: Cell::new(0), writes: Cell::new(0), route: Cell::new(1), current: Cell::new(0), level: Cell::new(0.25) }
        }
    }

    impl AudioFixture {
        fn row(&self) -> MixerRow {
            MixerRow { id: MixerId::synthetic(self.route.get()), name: "Fixture".into(), level: self.level.get(), muted: false, mixed_mute: false, mixed_level: false }
        }
    }

    impl Endpoint for AudioFixture {
        fn snapshot(&mut self) -> Snapshot {
            self.reads.set(self.reads.get() + 1);
            self.current.set(self.route.get());
            Snapshot { state: MixerState { rows: vec![self.row()], unavailable: false }, endpoint: Some(self.current.get().to_string()) }
        }

        fn default_is_current(&self) -> bool {
            self.route.get() == self.current.get()
        }

        fn adjust(&self, id: MixerId, change: MixerChange, permit: &MixerPermit) -> Result<MixerRow, MixerError> {
            if !permit.live() || id != self.row().id || !self.default_is_current() {
                return Err(MixerError::Stale);
            }
            if let MixerChange::Level(level) = change {
                self.level.set(level);
            }
            self.writes.set(self.writes.get() + 1);
            Ok(self.row())
        }
    }

    #[test]
    fn overlapping_surfaces_hold_one_backend_until_both_close() {
        let slot = Mutex::new(Weak::new());
        let first = lease_shared(&slot, || Some(Arc::new(40))).unwrap();
        let second = lease_shared(&slot, || panic!("second surface tried to open another worker")).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        drop(first);
        assert_eq!(Arc::strong_count(&second), 1);
        drop(second);
        assert!(slot.lock().unwrap().upgrade().is_none());
        assert_eq!(*lease_shared(&slot, || Some(Arc::new(41))).unwrap(), 41);
    }

    #[test]
    fn a_rapid_reopen_waits_for_previous_native_rundown() {
        let ownership = Mutex::new(());
        let (begin, previous_inside) = mpsc::channel();
        let (release, stop_previous) = mpsc::channel();
        let (try_reopen, reopen_attempt) = mpsc::channel();
        let (finished, new_inside) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                serialize_native(&ownership, move || {
                    begin.send(()).unwrap();
                    stop_previous.recv().unwrap();
                })
            });
            previous_inside.recv().unwrap();
            scope.spawn(|| {
                try_reopen.send(()).unwrap();
                serialize_native(&ownership, move || finished.send(()).unwrap());
            });
            reopen_attempt.recv().unwrap();
            let previous_owns_native = matches!(ownership.try_lock(), Err(std::sync::TryLockError::WouldBlock));
            let entered_early = new_inside.try_recv().is_ok();
            release.send(()).unwrap();
            if !entered_early {
                new_inside.recv().unwrap();
            }
            assert!(previous_owns_native && !entered_early);
        });
    }

    #[test]
    fn shared_snapshots_deduplicate_reads_and_switch_routes_safely() {
        let mut cache = Cache::new(AudioFixture::default());
        let now = Instant::now();
        let dock = cache.handle(Action::Read { recheck_output: false }, now);
        let notch = cache.handle(Action::Read { recheck_output: false }, now + Duration::from_millis(1));
        assert!(Arc::ptr_eq(&dock.snapshot, &notch.snapshot));
        assert_eq!(cache.endpoint.reads.get(), 1);

        let update = cache.handle(Action::Write(MixerId::synthetic(1), MixerChange::Level(0.75), MixerPermit::new()), now);
        assert_eq!(update.snapshot.state.rows[0].level, 0.75);
        assert_eq!(notch.snapshot.state.rows[0].level, 0.25);
        assert_eq!(cache.endpoint.reads.get(), 1);
        assert_eq!(cache.endpoint.writes.get(), 1);

        cache.endpoint.route.set(2);
        let rebound = cache.handle(Action::Read { recheck_output: true }, now);
        assert_eq!(rebound.snapshot.endpoint.as_deref(), Some("2"));
        assert_eq!(rebound.snapshot.state.rows[0].id, MixerId::synthetic(2));
        let stale = cache.handle(Action::Write(MixerId::synthetic(1), MixerChange::Level(1.0), MixerPermit::new()), now);
        assert_eq!(stale.error, Some(MixerError::Stale));
        assert_eq!(cache.endpoint.writes.get(), 1);
    }

    #[test]
    fn a_closed_surface_cannot_write_through_another_live_lease() {
        let mut cache = Cache::new(AudioFixture::default());
        let now = Instant::now();
        cache.handle(Action::Read { recheck_output: false }, now);
        let old = MixerPermit::new();
        old.revoke();
        let (send, receive) = mpsc::sync_channel(1);
        answer(&mut cache, Request { action: Action::Write(MixerId::synthetic(1), MixerChange::Level(0.9), old), expires: now + Duration::from_secs(1), answer: send }, now);
        assert!(receive.try_recv().is_err());
        assert_eq!(cache.endpoint.writes.get(), 0);
        let response = cache.handle(Action::Write(MixerId::synthetic(1), MixerChange::Level(0.59), MixerPermit::new()), now);
        assert_eq!(response.snapshot.state.rows[0].level, 0.59);
        assert_eq!(cache.endpoint.writes.get(), 1);
    }

    #[test]
    fn expired_queued_write_does_not_touch_audio() {
        let mut cache = Cache::new(AudioFixture::default());
        let now = Instant::now();
        let (send, receive) = mpsc::sync_channel(1);
        answer(&mut cache, Request { action: Action::Write(MixerId::synthetic(1), MixerChange::Level(0.9), MixerPermit::new()), expires: now, answer: send }, now);
        assert!(receive.try_recv().is_err());
        assert_eq!(cache.endpoint.writes.get(), 0);
    }
}
