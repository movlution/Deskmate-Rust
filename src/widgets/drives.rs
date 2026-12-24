//! The built-in drives and how full they are. The processor and memory are
//! in the Stats tab.

use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeNameForVolumeMountPointW};
use windows::core::HSTRING;

use crate::layout::RectF;

const DRIVE_FIXED: u32 = 3;
/// The most drives shown, and the most in one column.
pub const MOST: usize = 12;
const ONE_COLUMN: usize = 5;
/// Fewer rows than this are spaced as if there were this many.
const ROWS_SPREAD: usize = 4;
const COLUMN_GAP: f32 = 12.0;
const CARD_GAP: f32 = 5.0;
/// What a drive's name and bar need.
pub const LINE_H: f32 = 24.0;

/// A mount-manager volume identity, kept out of UI/accessibility labels and debug logs.
#[derive(Clone, PartialEq, Eq)]
pub struct VolumeId(String);

impl std::fmt::Debug for VolumeId {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { out.write_str("VolumeId(..)") }
}

impl VolumeId {
    #[cfg(test)]
    pub(super) fn fixture(n: usize) -> Self { Self(format!("test:{n}")) }
}

fn volume_id(root: &HSTRING) -> Option<VolumeId> {
    let mut name = [0u16; 64];
    unsafe { GetVolumeNameForVolumeMountPointW(root, &mut name) }.ok()?;
    let end = name.iter().position(|&ch| ch == 0)?;
    (end > 0).then(|| VolumeId(String::from_utf16_lossy(&name[..end]).to_ascii_lowercase()))
}

/// A line of the tile: how full, 0..=1, and how much is free in short.
#[derive(Clone, Debug, PartialEq)]
pub struct Drive {
    pub letter: char,
    pub volume: Option<VolumeId>,
    pub free: String,
    pub value: f32,
}

impl Drive {
    fn new(letter: char, free: u64, total: u64) -> Self {
        let used = total.saturating_sub(free);
        Drive { letter, volume: None, free: size_text(free), value: used as f32 / total.max(1) as f32 }
    }
}

/// "812 GB", "1.2 TB".
fn size_text(bytes: u64) -> String {
    let gb = bytes as f64 / (1u64 << 30) as f64;
    if gb >= 1000.0 { format!("{:.1} TB", gb / 1024.0) } else { format!("{gb:.0} GB") }
}

/// Where each drive goes: one column for the usual few, two for more. Past
/// `MOST` there are fewer cells than drives.
pub fn cells(n: usize, area: RectF) -> Vec<RectF> {
    let n = n.min(MOST);
    let cols = if n > ONE_COLUMN { 2 } else { 1 };
    let w = (area.w - (cols - 1) as f32 * COLUMN_GAP) / cols as f32;
    let h = area.h / n.div_ceil(cols).max(ROWS_SPREAD) as f32;
    (0..n).map(|i| RectF { x: area.x + (i % cols) as f32 * (w + COLUMN_GAP), y: area.y + (i / cols) as f32 * h, w, h }).collect()
}

/// The visible card is also its hit box; gaps do not activate either row.
pub fn card(cell: RectF) -> RectF {
    let gap = (cell.h - LINE_H).clamp(0.0, CARD_GAP);
    RectF { y: cell.y + gap / 2.0, h: cell.h - gap, ..cell }
}

/// Accept only the fixed volume seen on press, still displayed and still mounted
/// at this same root on release. No directory enumeration or continuous polling.
fn open_checked(
    shown: &[Drive], letter: char, seen: &VolumeId, current_fixed: impl FnOnce(&str) -> Option<VolumeId>, explore: impl FnOnce(&str) -> bool,
) -> bool {
    if !letter.is_ascii_uppercase() || !shown.iter().take(MOST).any(|d| d.letter == letter && d.volume.as_ref() == Some(seen)) {
        return false;
    }
    let root = format!("{letter}:\\");
    current_fixed(&root).as_ref() == Some(seen) && explore(&root)
}

pub fn open(shown: &[Drive], letter: char, seen: &VolumeId) -> bool {
    open_checked(shown, letter, seen, |s| {
        let root = HSTRING::from(s);
        (unsafe { GetDriveTypeW(&root) } == DRIVE_FIXED).then(|| volume_id(&root)).flatten()
    }, |s| {
        // Ask for folder exploration only. ShellExecute returns a status encoded as HINSTANCE.
        use windows::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        let h = unsafe { ShellExecuteW(None, windows::core::w!("explore"), &HSTRING::from(s), None, None, SW_SHOWNORMAL) };
        (h.0 as isize) > 32
    })
}

/// Single-flight work: a stalled disk may delay its tile, never the Notch UI
/// or another worker on each rapid close/reopen. IDs reject stale panel results.
pub(crate) fn request(tx: crate::events::EventSender) -> Option<u64> {
    request_with(tx, read)
}

fn request_with(tx: crate::events::EventSender, read: impl FnOnce() -> Vec<Drive> + Send + 'static) -> Option<u64> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static ACTIVE: AtomicU64 = AtomicU64::new(0);
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed).max(1);
    if let Err(active) = ACTIVE.compare_exchange(0, id, Ordering::AcqRel, Ordering::Acquire) {
        return Some(active);
    }
    match std::thread::Builder::new().name("widget-drives".into()).spawn(move || {
        let drives = read();
        ACTIVE.store(0, Ordering::Release);
        tx.send(crate::events::AppEvent::WidgetDrives { request: id, drives });
    }) {
        Ok(_) => Some(id),
        Err(e) => {
            ACTIVE.store(0, Ordering::Release);
            crate::log::debug(&format!("widget drives worker unavailable: {e}"));
            None
        }
    }
}

/// The built-in drives, and those plugged in that Windows counts as such.
pub fn read() -> Vec<Drive> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let letter = char::from(b'A' + i);
            let root = HSTRING::from(format!("{letter}:\\"));
            if unsafe { GetDriveTypeW(&root) } != DRIVE_FIXED {
                return None;
            }
            let (mut free, mut total) = (0u64, 0u64);
            unsafe { GetDiskFreeSpaceExW(&root, Some(&mut free), Some(&mut total), None) }.ok()?;
            let mut drive = Drive::new(letter, free, total);
            drive.volume = volume_id(&root);
            Some(drive)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_drive_enumeration_is_single_flight_and_off_the_input_thread() {
        use std::{sync::mpsc, time::Duration};
        use crate::events::{AppEvent, EventSender};
        let (tx, rx) = EventSender::new(windows::Win32::Foundation::HWND::default());
        let (ready_tx, ready_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let first = request_with(tx.clone(), move || {
            ready_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            vec![Drive::new('C', 1, 2)]
        }).unwrap();
        ready_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let next = request_with(tx, || panic!("a second cold disk scan must not start")).unwrap();
        assert_eq!(first, next);
        assert!(rx.try_recv().is_err());
        release_tx.send(()).unwrap();
        match rx.recv_timeout(Duration::from_secs(2)).unwrap() {
            AppEvent::WidgetDrives { request, drives } => { assert_eq!(request, first); assert_eq!(drives.len(), 1); }
            e => panic!("unexpected event: {e:?}"),
        }
    }

    #[test]
    fn drive_activation_is_bound_to_the_same_visible_and_still_fixed_volume() {
        let id = VolumeId::fixture(4);
        let ds: Vec<_> = ('A'..='N').map(|letter| Drive { volume: Some(id.clone()), ..Drive::new(letter, 10, 20) }).collect();
        let current = |s: &str| { assert_eq!(s, "D:\\"); Some(id.clone()) };
        assert!(open_checked(&ds, 'D', &id, current, |s| s == "D:\\"));
        assert!(!open_checked(&ds, 'D', &id, current, |_| false), "Shell refusal is not success");
        let never = |_: &str| -> bool { panic!("must not open an invalid/replaced target") };
        for letter in ['M', 'Z', 'd', ':', '/'] { assert!(!open_checked(&ds, letter, &id, |_| panic!(), never)); }
        assert!(!open_checked(&[], 'D', &id, |_| panic!(), never));
        assert!(!open_checked(&ds, 'D', &VolumeId::fixture(9), |_| panic!(), never), "stale gesture");
        assert!(!open_checked(&ds, 'D', &id, |_| None, never), "removed or no longer a fixed volume");
        assert!(!open_checked(&ds, 'D', &id, |_| Some(VolumeId::fixture(9)), never), "different fixed volume at same letter");
    }

    #[test]
    fn sizes_are_short() {
        assert_eq!(size_text(500 << 30), "500 GB");
        assert_eq!(size_text(1229 << 30), "1.2 TB");
    }

    #[test]
    fn a_drive_shows_its_letter_whats_free_and_how_full_it_is() {
        let d = Drive::new('F', 100 << 30, 400 << 30);
        assert_eq!(d, Drive { letter: 'F', volume: None, free: "100 GB".into(), value: 0.75 });
        // A drive that reports no size isn't a division by zero.
        assert_eq!(Drive::new('G', 0, 0).value, 0.0);
    }

    #[test]
    fn this_pcs_drives_are_listed_by_letter() {
        let letters: Vec<char> = read().iter().map(|d| d.letter).collect();
        assert!(!letters.is_empty() && letters.is_sorted());
    }

    #[test]
    fn however_many_drives_there_are_their_cells_stay_apart_and_inside() {
        let area = RectF { x: 10.0, y: 20.0, w: 120.0, h: 152.0 };
        assert!(cells(0, area).is_empty());
        for n in 1..=26 {
            let c = cells(n, area);
            assert_eq!(c.len(), n.min(MOST));
            for (i, a) in c.iter().enumerate() {
                assert!(a.h >= LINE_H && a.x >= area.x && a.y >= area.y, "{n}");
                assert!(a.x + a.w <= area.x + area.w + 0.01 && a.y + a.h <= area.y + area.h + 0.01, "{n}");
                assert!(c[..i].iter().all(|b| a.x >= b.x + b.w || a.y >= b.y + b.h - 0.01), "{n}");
            }
        }
        // The usual few have the whole width.
        assert_eq!((cells(4, area)[0].w, cells(5, area)[4].w), (120.0, 120.0));
    }
}
