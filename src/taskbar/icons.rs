//! Dock-owned GPU icon cache. Shell failures must not permanently hide a button.
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

use crate::config::Rgba;
use crate::platform::shell::icons::icon_pixels;
use crate::render::{
    device::RenderDevice,
    image::{accent_from_pixels, upload_pbgra},
};
use super::buttons::now_ms;

const LIMIT: usize = 256;
const IN_FLIGHT: usize = 6;
type Pixels = (u32, u32, Vec<u8>);

/// Blank Shell placeholders are successful HRESULTs, but not usable artwork.
fn visible((w, h, b): &Pixels) -> bool {
    (*w as usize).checked_mul(*h as usize).and_then(|n| n.checked_mul(4)) == Some(b.len()) && b.chunks_exact(4).any(|p| p[3] != 0)
}

fn candidates<T>(sources: &[String], mut load: impl FnMut(&str) -> Option<T>) -> Option<(usize, T)> {
    let mut priority = 0;
    for (i, source) in sources.iter().enumerate() {
        if source.is_empty() || sources[..i].iter().any(|s| s == source) {
            continue;
        }
        if let Some(value) = load(source) {
            return Some((priority, value));
        }
        priority += 1;
    }
    None
}

fn pixels(sources: &[String], px: i32) -> Option<(usize, Pixels)> {
    candidates(sources, |s| icon_pixels(s, px).ok().filter(visible))
}

fn retry_delay(attempt: u8) -> u64 {
    [1000, 4000, 16000, 60000, 300000][usize::from(attempt.min(4))]
}

struct Entry<T> {
    id: u64,
    px: i32,
    sources: Vec<String>,
    used: u64,
    last_seen: u64,
    value: Option<(usize, T, Option<Rgba>)>,
    due: Option<u64>,
    waiting: bool,
    attempt: u8,
}

impl<T> Entry<T> {
    fn finish(&mut self, now: u64, incoming: Option<(usize, T, Option<Rgba>)>) {
        if let Some(result) = incoming
            && self.value.as_ref().is_none_or(|old| result.0 < old.0)
        {
            self.value = Some(result);
        }
        self.waiting = false;
        self.due =
            if self.value.as_ref().is_some_and(|r| r.0 == 0) || self.sources.iter().all(String::is_empty) { None } else { Some(now.saturating_add(retry_delay(self.attempt))) };
        self.attempt = self.attempt.saturating_add(1);
    }
}

#[derive(Default)]
struct Entries<T> {
    // More than one pin can share the same group key; its actual candidates distinguish its artwork.
    groups: HashMap<String, Vec<Entry<T>>>,
    stamp: u64,
    len: usize,
}

impl<T> Entries<T> {
    fn by_id_mut(&mut self, key: &str, id: u64) -> Option<&mut Entry<T>> {
        self.groups.get_mut(key)?.iter_mut().find(|e| e.id == id)
    }
    fn clear(&mut self) {
        self.groups.clear();
        self.len = 0;
        // Never reset the ticket counter: stale worker replies cannot alias new pins.
    }
    fn entry(&mut self, key: &str, sources: &[String], px: i32, now: u64, cold: impl FnOnce() -> Option<(usize, T, Option<Rgba>)>) -> &Entry<T> {
        self.find_or_insert(key, sources, px, now, Some(cold))
    }

    fn find_or_insert(&mut self, key: &str, sources: &[String], px: i32, now: u64, cold: Option<impl FnOnce() -> Option<(usize, T, Option<Rgba>)>>) -> &Entry<T> {
        self.stamp += 1;
        let index = self.groups.get(key).and_then(|v| v.iter().position(|e| e.px == px && e.sources == sources));
        if let Some(index) = index {
            let e = &mut self.groups.get_mut(key).unwrap()[index];
            e.used = self.stamp;
            e.last_seen = now;
            return e;
        }
        if self.len >= LIMIT {
            let (k, i) =
                self.groups.iter().flat_map(|(k, v)| v.iter().enumerate().map(move |(i, e)| (k, i, e.used))).min_by_key(|it| it.2).map(|(k, i, _)| (k.clone(), i)).unwrap();
            let bucket = self.groups.get_mut(&k).unwrap();
            bucket.swap_remove(i);
            if bucket.is_empty() {
                self.groups.remove(&k);
            }
            self.len -= 1;
        }
        let mut e = Entry { id: self.stamp, px, sources: sources.to_vec(), used: self.stamp, last_seen: now, value: None, due: None, waiting: false, attempt: 0 };
        if let Some(load) = cold {
            e.finish(now, load());
        } else if sources.iter().any(|s| !s.is_empty()) {
            // Initial artwork and subsequent retries use the same bounded STA worker.
            // No failed attempt has happened: submit at once, not after the first retry delay.
            e.due = Some(now);
        }
        self.len += 1;
        let bucket = self.groups.entry(key.to_owned()).or_default();
        bucket.push(e);
        bucket.last().unwrap()
    }
}

struct Request {
    key: String,
    id: u64,
    sources: Vec<String>,
    px: i32,
}
struct Reply {
    key: String,
    id: u64,
    found: Option<(usize, Pixels)>,
}

type Wake = std::sync::Arc<dyn Fn() + Send + Sync>;

struct Worker {
    tx: SyncSender<Request>,
    rx: Receiver<Reply>,
}
impl Worker {
    fn start(wake: Option<Wake>) -> Option<Self> {
        let (tx, jobs) = sync_channel::<Request>(IN_FLIGHT);
        let (done, rx) = sync_channel(IN_FLIGHT);
        std::thread::Builder::new()
            .name("dock-icon-retry".into())
            .spawn(move || {
                let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
                while let Ok(j) = jobs.recv() {
                    let found = if com { pixels(&j.sources, j.px) } else { None };
                    if done.send(Reply { key: j.key, id: j.id, found }).is_err() {
                        break;
                    }
                    if let Some(wake) = &wake { wake(); }
                }
                if com {
                    unsafe { CoUninitialize() };
                }
            })
            .ok()?;
        Some(Self { tx, rx })
    }
}

pub struct IconCache {
    entries: Entries<ID2D1Bitmap1>,
    worker: Option<Worker>,
    wake: Option<Wake>,
    pending: usize,
    next_check: u64,
}

impl Default for IconCache {
    fn default() -> Self {
        Self { entries: Entries { groups: HashMap::new(), stamp: 0, len: 0 }, worker: None, wake: None, pending: 0, next_check: u64::MAX }
    }
}

fn upload(dev: &RenderDevice, incoming: Option<(usize, Pixels)>) -> Option<(usize, ID2D1Bitmap1, Option<Rgba>)> {
    let (rank, (w, h, buf)) = incoming?;
    Some((rank, upload_pbgra(dev, w, h, &buf).ok()?, accent_from_pixels(&buf)))
}

impl IconCache {
    pub(super) fn with_wake(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self { wake: Some(std::sync::Arc::new(wake)), ..Self::default() }
    }

    pub fn get(&mut self, dev: &RenderDevice, key: &str, sources: &[String], px: i32) -> Option<ID2D1Bitmap1> {
        let now = now_ms();
        let entry = self.entries.entry(key, sources, px, now, || upload(dev, pixels(sources, px)));
        if let Some(due) = entry.due {
            self.next_check = self.next_check.min(due);
        }
        entry.value.as_ref().map(|r| r.1.clone())
    }

    /// Paint-time lookup: register demand only, never call Shell on the UI thread.
    /// Keep the preferred size and candidate identity. Try a smaller size only if
    /// the preferred lookup actually failed, not simply because it is in flight.
    pub(super) fn dock_art(&mut self, key: &str, sources: &[String], px: i32, smaller: Option<i32>) -> Option<ID2D1Bitmap1> {
        let now = now_ms();
        let entry = self.entries.find_or_insert(key, sources, px, now, None::<fn() -> Option<_>>);
        if !entry.waiting && self.pending < IN_FLIGHT && let Some(due) = entry.due {
            self.next_check = self.next_check.min(due);
        }
        let failed = entry.attempt != 0;
        if let Some((_, art, _)) = &entry.value {
            return Some(art.clone());
        }
        if let Some(small) = smaller.filter(|s| *s != px) {
            if failed {
                return self.dock_art(key, sources, small, None);
            }
            // Menus may already have loaded this resolution. Don't enqueue it twice.
            return self.entries.groups.get(key)?.iter()
                .find(|e| e.px == small && e.sources == sources)?.value.as_ref().map(|r| r.1.clone());
        }
        None
    }

    /// Drained on worker completion; existing pointer, clock and paint-health pulses are fallbacks.
    /// Shell retries are bounded, off-thread, and never block painting.
    pub(super) fn maintain(&mut self, dev: &RenderDevice, now: u64) -> bool {
        if self.pending == 0 && now < self.next_check {
            return false;
        }
        let mut repaint = false;
        let mut received = false;
        if let Some(worker) = &self.worker {
            while let Ok(reply) = worker.rx.try_recv() {
                received = true;
                self.pending = self.pending.saturating_sub(1);
                if let Some(e) = self.entries.by_id_mut(&reply.key, reply.id) {
                    let was = e.value.as_ref().map(|r| r.0);
                    e.finish(now, upload(dev, reply.found));
                    // First completed miss can enable the smaller-size fallback in dock_art.
                    repaint |= was != e.value.as_ref().map(|r| r.0) || (was.is_none() && e.attempt == 1);
                }
            }
        }
        if received { self.next_check = 0; }
        self.submit_due(now);
        repaint
    }

    /// First frame submits demand independently of optional pointer/timer notifications.
    /// CPU pixels only cross the worker boundary. Never repaint recursively from draw.
    pub(super) fn submit_due(&mut self, now: u64) {
        if now < self.next_check { return; }
        self.next_check = u64::MAX;
        for (key, bucket) in &mut self.entries.groups {
            for e in bucket {
                let Some(due) = e.due else { continue };
                if e.waiting || now.saturating_sub(e.last_seen) > 90000 {
                    continue;
                }
                if due > now {
                    self.next_check = self.next_check.min(due);
                    continue;
                }
                if self.pending >= IN_FLIGHT {
                    self.next_check = self.next_check.min(now + 250);
                    continue;
                }
                if self.worker.is_none() {
                    self.worker = Worker::start(self.wake.clone());
                }
                if let Some(w) = &self.worker
                    && w.tx.try_send(Request { key: key.clone(), id: e.id, sources: e.sources.clone(), px: e.px }).is_ok()
                {
                    e.waiting = true;
                    self.pending += 1;
                } else {
                    e.due = Some(now + 60000);
                    self.next_check = self.next_check.min(now + 60000);
                }
            }
        }
    }

    /// Only reuse artwork already resolved by the dock.
    pub(super) fn cached(&self, key: &str) -> Option<ID2D1Bitmap1> {
        self.entries.groups.get(key)?.iter().filter(|e| e.value.is_some()).max_by_key(|e| e.used)?.value.as_ref().map(|v| v.1.clone())
    }

    pub fn accent(&self, key: &str) -> Option<Rgba> {
        self.entries.groups.get(key)?.iter().filter(|e| e.value.is_some()).max_by_key(|e| e.used)?.value.as_ref()?.2
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.next_check = u64::MAX;
        // Keep the generation counter: late results must never overwrite a new pin.
    }
}

#[cfg(test)]
mod tests {
    use crate::platform::shell::icons::icon_pixels;
    #[test]
    fn dock_cold_entry_is_due_now_and_coalesces_without_touching_shell() {
        let mut entries = super::Entries::<u8>::default();
        let s = ["synthetic shortcut".into()];
        let e = entries.find_or_insert("group", &s, 28, 7, None::<fn() -> Option<_>>);
        assert_eq!((e.attempt, e.due, e.value), (0, Some(7), None));
        let id = e.id;
        entries.by_id_mut("group", id).unwrap().waiting = true;
        let again = entries.entry("group", &s, 28, 8, || panic!("in-flight Shell work repeated on the UI thread"));
        assert!(again.waiting);
        assert_eq!(again.id, id);
        let e = entries.by_id_mut("group", id).unwrap();
        e.finish(20, None);
        assert_eq!((e.attempt, e.due), (1, Some(1020)));
        e.finish(1020, Some((0, 42, None)));
        assert_eq!((e.due, e.value.unwrap().1), (None, 42));
        assert_eq!(entries.find_or_insert("empty", &[], 28, 7, None::<fn() -> Option<_>>).due, None);
    }

    #[test]
    fn different_shortcuts_sharing_an_exe_do_not_share_artwork() {
        let mut c = super::Entries::<u8>::default();
        let (a, b) = (vec!["one.lnk".into()], vec!["two.lnk".into()]);
        assert_eq!(c.entry("same.exe", &a, 24, 0, || Some((0, 4, None))).value.unwrap().1, 4);
        assert_eq!(c.entry("same.exe", &b, 24, 1, || Some((0, 7, None))).value.unwrap().1, 7);
        assert_eq!(c.entry("same.exe", &a, 24, 2, || panic!("cached")).value.unwrap().1, 4);
        assert_eq!(c.len, 2);
    }

    #[test]
    fn blank_icon_yields_to_next_source_but_black_art_is_not_blank() {
        let names = ["empty", "empty", "valid"].map(str::to_owned);
        let mut seen = Vec::new();
        let v = super::candidates(&names, |s| {
            seen.push(s.to_owned());
            let p = (1, 1, vec![0, 0, 0, if s == "valid" { 255 } else { 0 }]);
            super::visible(&p).then_some(p)
        })
        .unwrap();
        assert_eq!(seen, ["empty", "valid"]);
        assert_eq!(v.0, 1);
        assert!(!super::visible(&(2, 1, vec![255; 4])));
    }

    #[test]
    fn failure_retries_fallback_holds_and_first_choice_recovers() {
        let mut c = super::Entries::<u8>::default();
        let names = ["app.lnk", "app.exe"].map(str::to_owned);
        c.entry("k", &names, 24, 50, || None);
        let e = &mut c.groups.get_mut("k").unwrap()[0];
        assert_eq!(e.due, Some(1050));
        e.finish(1050, Some((1, 7, None)));
        assert_eq!(e.due, Some(5050));
        e.finish(5050, None);
        assert_eq!(e.value.unwrap().1, 7);
        assert_eq!(e.due, Some(21050));
        e.finish(21050, Some((0, 9, None)));
        assert_eq!(e.value.unwrap().1, 9);
        assert_eq!(e.due, None);
    }
    #[test]
    fn caching_is_bounded_and_eviction_never_reuses_job_id() {
        let mut c = super::Entries::<u8>::default();
        let names = ["app".into()];
        let old = c.entry("0", &names, 24, 0, || None).id;
        for n in 1..=super::LIMIT {
            c.entry(&n.to_string(), &names, 24, 0, || None);
        }
        assert_eq!(c.len, super::LIMIT);
        assert!(!c.groups.contains_key("0"));
        assert_ne!(c.entry("0", &names, 24, 0, || None).id, old);
        assert_eq!(c.len, super::LIMIT);
    }

    #[test]
    fn clear_cannot_relabel_a_late_worker_reply() {
        let mut c = super::Entries::<u8>::default();
        let s = ["pin".into()];
        let old = c.entry("x", &s, 24, 0, || None).id;
        c.clear();
        let current = c.entry("x", &s, 24, 20, || Some((0, 9, None))).id;
        assert_ne!(old, current);
        assert!(c.by_id_mut("x", old).is_none());
        assert_eq!(c.by_id_mut("x", current).unwrap().value.unwrap().1, 9);
    }
    /// Live check (run with --ignored): icons come back exactly the size
    /// asked for, after our downscale.
    #[test]
    #[ignore]
    fn live_pin_icons_are_the_slot_size() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        for e in super::super::pins::import_windows_pins() {
            let (w, h, px) = icon_pixels(&e, 24).expect("icon");
            assert_eq!((w, h, px.len()), (24, 24, 24 * 24 * 4));
        }
    }

    /// Live check (run with --ignored): no pin's icon has a pixel brighter
    /// than its alpha (those show as a hard, jagged outline).
    #[test]
    #[ignore]
    fn live_pin_icons_have_soft_edges() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        for (i, e) in super::super::pins::import_windows_pins().iter().enumerate() {
            let (_, _, b) = icon_pixels(e, 24).expect("icon");
            let over = b.chunks_exact(4).filter(|p| p[0].max(p[1]).max(p[2]) > p[3]).count();
            assert_eq!(over, 0, "pin {i}");
        }
    }

    /// Live check on this PC (run with --ignored): how many of the pins'
    /// icons load, and how colourful they are. Counts only.
    #[test]
    #[ignore]
    fn live_pin_icons_load() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let pins = super::super::pins::import_windows_pins();
        for (i, e) in pins.iter().enumerate() {
            match icon_pixels(e, 30) {
                Ok((w, h, px)) => {
                    let opaque = px.chunks_exact(4).filter(|p| p[3] > 0x80).count();
                    let grey = px.chunks_exact(4).filter(|p| p[3] > 0x80 && p[0].abs_diff(p[1]) < 12 && p[1].abs_diff(p[2]) < 12).count();
                    println!("pin {i}: {w}x{h}, opaque {opaque}, grey {grey}");
                }
                Err(err) => println!("pin {i}: failed {:?}", err.code()),
            }
        }
    }
}
