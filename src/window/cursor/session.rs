//! The session pointer owner runs outside the UI process so a crash releases the scheme.
use super::{artwork, Face, CREAM, GOLD, NAVY, WINE};
use crate::platform::cursor::{Cursor, Scheme};
use std::{
    cell::RefCell,
    sync::atomic::{AtomicU64, Ordering},
};
use windows::core::{HSTRING, w};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, OpenProcess, PROCESS_SYNCHRONIZE, ReleaseMutex, SetEvent, SYNCHRONIZATION_ACCESS_RIGHTS, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const SWITCH: &str = "--cursor-session";

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct Session {
    stop: Handle,
    motion: bool,
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = unsafe { SetEvent(self.stop.0) };
    }
}
thread_local! {
    static SESSION: RefCell<Option<Session>> = const {RefCell::new(None)};
}

fn event(pid: u32, generation: u64) -> HSTRING {
    HSTRING::from(format!(r"Local\Deskmate.Cursor.{pid}.{generation}"))
}

pub(super) fn sync(enabled: bool) {
    // Unit and render fixtures must never replace the interactive desktop's pointers.
    if cfg!(test) {
        return;
    }
    let motion = enabled && crate::window::motion::enabled();
    SESSION.with_borrow_mut(|slot| {
        if slot.as_ref().map(|s| s.motion) == enabled.then_some(motion) {
            return;
        }
        slot.take();
        if !enabled {
            return;
        }
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let generation = NEXT.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let Ok(stop) = (unsafe { CreateEventW(None, true, false, &event(pid, generation)) }) else { return };
        *slot = Some(Session { stop: Handle(stop), motion });
        crate::net::spawn("cursor-start", move || {
            let result = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg(SWITCH).arg(pid.to_string()).arg(generation.to_string()).spawn());
            if let Err(e) = result {
                crate::log::debug(&format!("cursor helper: {e}"));
            }
        });
    });
}

pub(crate) fn dispatch(args: &[String]) -> bool {
    if args.get(1).map(String::as_str) != Some(SWITCH) {
        return false;
    }
    if let [_, _, pid, generation] = args
        && let (Ok(pid), Ok(generation)) = (pid.parse::<u32>(), generation.parse::<u64>())
        && pid != 0
        && generation != 0
        && let Err(e) = run(pid, generation)
    {
        crate::log::debug(&format!("cursor session: {e}"));
    }
    true
}

fn run(pid: u32, generation: u64) -> windows::core::Result<()> {
    unsafe {
        let parent = Handle(OpenProcess(PROCESS_SYNCHRONIZE, false, pid)?);
        let stop = Handle(OpenEventW(SYNCHRONIZATION_ACCESS_RIGHTS(PROCESS_SYNCHRONIZE.0), false, &event(pid, generation))?);
        let lock = Handle(CreateMutexW(None, false, w!("Local\\Deskmate.Cursor.Owner"))?);
        let signals = [parent.0, stop.0];
        // During rapid theme changes, the previous helper restores first.
        if !matches!(WaitForSingleObject(lock.0, 5000), WAIT_OBJECT_0 | WAIT_ABANDONED) {
            return Ok(());
        }
        let result = (|| {
            let base = crate::platform::registry::read_number(w!("Control Panel\\Cursors"), w!("CursorBaseSize")).unwrap_or(32);
            let size = (GetSystemMetrics(SM_CXCURSOR).max(32) as u32).max(base).min(192) as usize;
            let Some(roles) = build(size, crate::window::motion::enabled()) else {
                return Err(windows::core::Error::from_thread());
            };
            if WaitForMultipleObjects(&signals, false, 0) != WAIT_TIMEOUT {
                return Ok(());
            }
            let _scheme = Scheme::install(roles)?;
            let standard = ROLES.map(|id| LoadCursorW(None, windows::core::PCWSTR(id.0 as _)).unwrap_or_default());
            super::spark::wait(&signals, size, crate::window::motion::enabled(), &standard, pid);
            Ok(())
        })();
        let _ = ReleaseMutex(lock.0);
        result
    }
}

const ROLES: [SYSTEM_CURSOR_ID; 14] =
    [OCR_NORMAL, OCR_HAND, OCR_IBEAM, OCR_NO, OCR_WAIT, OCR_APPSTARTING, OCR_SIZEWE, OCR_SIZENS, OCR_SIZENWSE, OCR_SIZENESW, OCR_SIZEALL, OCR_CROSS, OCR_UP, OCR_HELP];

fn hotspot(role: SYSTEM_CURSOR_ID, n: usize) -> (usize, usize) {
    match role {
        OCR_NORMAL | OCR_HAND | OCR_APPSTARTING | OCR_HELP => (0, 0),
        OCR_UP => (n / 2, 0),
        _ => (n / 2, n / 2),
    }
}

fn build(n: usize, motion: bool) -> Option<Vec<(SYSTEM_CURSOR_ID, Cursor)>> {
    ROLES
        .into_iter()
        .map(|id| {
            let tip = hotspot(id, n);
            let animated = motion && matches!(id, OCR_WAIT | OCR_APPSTARTING);
            let cursor =
                animated.then(|| Cursor::animated(n, tip.0, |phase, x, y| paint(id, x, y, n, phase))).flatten().or_else(|| Cursor::new(n, tip, |x, y| paint(id, x, y, n, 0)))?;
            Some((id, cursor))
        })
        .collect()
}

fn paint(id: SYSTEM_CURSOR_ID, x: usize, y: usize, n: usize, phase: u8) -> u32 {
    let (u, v) = ((x * 16 / n) as i32, (y * 16 / n) as i32);
    let (a, b) = (u - 8, v - 8);
    let (dx, dy) = (a.abs(), b.abs());
    let slide = |x, y| artwork(Face::Slide, x, y, n);
    match id {
        OCR_HAND => artwork(Face::Gold, x, y, n),
        OCR_IBEAM => artwork(Face::Beam, x, y, n),
        OCR_NO => artwork(Face::Blocked, x, y, n),
        OCR_APPSTARTING => artwork(Face::Chip(phase), x, y, n),
        OCR_WAIT => {
            let r = a * a + b * b;
            let edge = match phase {
                0 => dx <= 1,
                1 => (a - b).abs() <= 1,
                2 => dy <= 1,
                _ => (a + b).abs() <= 1,
            };
            match r {
                50.. => 0,
                37.. => NAVY,
                17.. if edge => CREAM,
                17.. => WINE,
                10.. => GOLD,
                _ if dx + dy <= 2 => WINE,
                _ => CREAM,
            }
        }
        OCR_SIZEWE => slide(x, y),
        OCR_SIZENS => slide(y, x),
        OCR_SIZEALL => {
            if dx >= dy {
                slide(x, y)
            } else {
                slide(y, x)
            }
        }
        OCR_SIZENWSE | OCR_SIZENESW => {
            let d = if id == OCR_SIZENWSE { (a - b).abs() } else { (a + b).abs() };
            let end = dx.max(dy);
            if end > 6 {
                0
            } else if d <= 1 && end < 6 {
                CREAM
            } else if end >= 3 && d <= 4 && end < 6 && dx.min(dy) >= 1 {
                GOLD
            } else if d <= 2 || (end >= 3 && d <= 5) {
                NAVY
            } else {
                0
            }
        }
        OCR_CROSS => {
            if dx.max(dy) > 7 || dx.min(dy) > 1 {
                0
            } else if dx + dy <= 1 {
                WINE
            } else if dx.min(dy) == 0 {
                CREAM
            } else {
                NAVY
            }
        }
        OCR_UP => {
            if dx == 0 && v > 0 && v < 15 {
                CREAM
            } else if v < 7 && dx < v {
                GOLD
            } else if dx <= 1 || (v <= 7 && dx <= v) {
                NAVY
            } else {
                0
            }
        }
        OCR_HELP if u >= 9 && v < 8 => {
            let mark = [14, 17, 1, 2, 4, 0, 4, 0];
            if mark[v as usize] & (1 << (15 - u)) != 0 { GOLD } else { 0 }
        }
        _ => artwork(Face::Idle, x, y, n),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn standard_roles_have_distinct_ids_and_visible_tips() {
        for (i, id) in ROLES.into_iter().enumerate() {
            assert!(!ROLES[..i].contains(&id));
            for n in [32, 40, 48, 64, 96] {
                let (x, y) = hotspot(id, n);
                assert_ne!(paint(id, x, y, n, 0), 0, "{id:?}");
            }
        }
        assert_eq!(build(32, false).unwrap().len(), ROLES.len());
    }
    #[test]
    fn windows_accepts_both_animated_pointer_resources() {
        for id in [OCR_WAIT, OCR_APPSTARTING] {
            let n = 32;
            assert!(Cursor::animated(n, hotspot(id, n).0, |phase, x, y| paint(id, x, y, n, phase)).is_some());
        }
    }
}
