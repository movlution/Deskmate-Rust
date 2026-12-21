//! Hiding and restoring Windows' own taskbar.
//!
//! While ours runs, Windows' bar is switched to auto-hide (so the screen
//! space it reserves is freed) and its windows are hidden. Its original
//! auto-hide setting is written to a marker file *before* anything changes,
//! so every restore path (quit, the watchdog, the next start) can put it
//! back exactly.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::{ABM_GETSTATE, ABM_GETTASKBARPOS, ABM_SETSTATE, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_SHOW, FindWindowExW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, OBJID_WINDOW, SW_HIDE, SW_SHOWNA, ShowWindow, WINEVENT_OUTOFCONTEXT,
};
use windows::core::{PCWSTR, w};

use super::geometry::{Side, side_from_abe};
use super::watchdog::{Owner, Readiness, ShellLock, Watchdog};
use super::{winwatch, workarea};
use crate::layout::RectI;
use crate::log;

/// What to put back when Windows' bar is restored.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Marker {
    autohide_was: bool,
    // Legacy markers had only autohide_was; only normal startup recovers those.
    owner: Option<Owner>,
}

impl Marker {
    fn to_text(self) -> String {
        let mut text = format!("autohide_was={}\n", u8::from(self.autohide_was));
        if let Some(owner) = self.owner {
            text.push_str(&format!("owner={}:{}\n", owner.pid, owner.generation));
        }
        text
    }

    fn parse(s: &str) -> Option<Self> {
        let mut lines = s.trim().lines();
        let autohide_was = match lines.next()?.strip_prefix("autohide_was=")? {
            "1" => true,
            "0" => false,
            _ => return None,
        };
        let owner = if let Some(line) = lines.next() {
            let (pid, generation) = line.strip_prefix("owner=")?.split_once(':')?;
            let owner = Owner { pid: pid.parse().ok()?, generation: generation.parse().ok()? };
            if owner.pid == 0 || owner.generation == 0 || lines.next().is_some() {
                return None;
            }
            Some(owner)
        } else {
            None
        };
        Some(Self { autohide_was, owner })
    }

    fn belongs_to(self, owner: Option<Owner>) -> bool {
        owner.is_none() || self.owner == owner
    }
}

fn marker_path() -> PathBuf {
    crate::config::data_dir().join("taskbar-hidden.txt")
}

fn write_marker(path: &Path, marker: Marker) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(marker.to_text().as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(tmp, path)
}

fn read_marker(path: &Path) -> io::Result<Option<Marker>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Marker::parse(&text).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid taskbar recovery record")).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn remove_marker(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

fn windows_of_class(class: PCWSTR) -> Vec<HWND> {
    let me = std::process::id();
    let mut out = Vec::new();
    let mut after: Option<HWND> = None;
    unsafe {
        while let Ok(h) = FindWindowExW(None, after, class, None) {
            if h.is_invalid() {
                break;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid != me {
                out.push(h);
            }
            after = Some(h);
        }
    }
    out
}

/// Windows' taskbar windows (main and per-monitor), never ours.
pub fn explorer_trays() -> Vec<HWND> {
    let mut all = windows_of_class(w!("Shell_TrayWnd"));
    all.extend(windows_of_class(w!("Shell_SecondaryTrayWnd")));
    all
}

/// Where Windows' taskbars are (screen px), only those shown or hidden.
fn tray_rects(shown: bool) -> Vec<RectI> {
    explorer_trays()
        .into_iter()
        .filter(|h| unsafe { IsWindowVisible(*h).as_bool() } == shown)
        .filter_map(|h| {
            let mut r = RECT::default();
            unsafe { GetWindowRect(h, &mut r) }.ok()?;
            Some(RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom })
        })
        .collect()
}

/// Where Windows' taskbars are while hidden: space Windows may still count
/// as taken.
pub fn hidden_tray_rects() -> Vec<RectI> {
    tray_rects(false)
}

/// Windows' main taskbar window (Explorer's `Shell_TrayWnd`), never ours.
pub fn explorer_main_tray() -> Option<HWND> {
    windows_of_class(w!("Shell_TrayWnd")).into_iter().next()
}

fn appbar_data(hwnd: HWND, lparam: isize) -> APPBARDATA {
    APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: hwnd, lParam: LPARAM(lparam), ..Default::default() }
}

fn autohide_on(main: HWND) -> bool {
    let mut d = appbar_data(main, 0);
    let state = unsafe { SHAppBarMessage(ABM_GETSTATE, &mut d) } as u32;
    state & ABS_AUTOHIDE != 0
}

fn set_autohide(main: HWND, on: bool) {
    let mut d = appbar_data(main, if on { ABS_AUTOHIDE as isize } else { 0 });
    unsafe {
        SHAppBarMessage(ABM_SETSTATE, &mut d);
    }
}

/// The edge Windows' own taskbar is on; `None` when Windows can't say.
pub fn windows_side() -> Option<Side> {
    let mut d = appbar_data(HWND::default(), 0);
    let ok = unsafe { SHAppBarMessage(ABM_GETTASKBARPOS, &mut d) } != 0;
    if ok { side_from_abe(d.uEdge) } else { None }
}

/// Replaces the shell only after the dock is visible, the watchdog has
/// acknowledged startup, and the original state is on disk.
pub(super) struct Takeover {
    path: PathBuf,
    marker: Marker,
    watchdog: Watchdog,
    keeper: Option<Keeper>,
    // Held until we've restored Explorer or handed the retry to our watchdog.
    _lock: ShellLock,
}

/// Creating the watchdog doesn't wait for its acknowledgement on the UI thread.
pub(super) struct PendingTakeover {
    path: PathBuf,
    watchdog: Watchdog,
}

impl PendingTakeover {
    pub(super) fn start() -> Result<Self, String> {
        let path = marker_path();
        let watchdog = Watchdog::start(&path)?;
        Ok(Self { path, watchdog })
    }

    pub(super) fn readiness(&mut self) -> Readiness {
        self.watchdog.readiness()
    }

    pub(super) fn acquire(mut self) -> Result<Takeover, String> {
        if self.readiness() != Readiness::Ready {
            return Err("watchdog isn't ready to recover Explorer".into());
        }
        let lock = ShellLock::acquire(0)?;
        restore_marker(&self.path, None)?;
        let main = explorer_main_tray().ok_or("Windows' taskbar was not found")?;
        let marker = Marker { autohide_was: autohide_on(main), owner: Some(self.watchdog.owner()) };
        write_marker(&self.path, marker).map_err(|e| format!("can't save taskbar recovery: {e}"))?;
        let mut session = Takeover { path: self.path, marker, watchdog: self.watchdog, keeper: None, _lock: lock };
        if let Err(e) = session.hide(main) {
            session.finish(&[]);
            return Err(e);
        }
        Ok(session)
    }
}

impl Takeover {
    pub(super) fn running(&mut self) -> bool {
        self.watchdog.running()
    }

    /// Reacquires Explorer after it restarted, keeping the original marker.
    pub(super) fn hide(&mut self, main: HWND) -> Result<(), String> {
        if !self.running() {
            return Err("watchdog is no longer running".into());
        }
        self.keeper = None;
        set_autohide(main, true);
        if explorer_main_tray() != Some(main) || !autohide_on(main) {
            return Err("couldn't confirm that Explorer is set to auto-hide".into());
        }
        self.rehide();
        if explorer_main_tray() != Some(main) || unsafe { IsWindowVisible(main) }.as_bool() {
            return Err("couldn't hide Explorer's taskbar".into());
        }
        self.keeper = Keeper::start();
        Ok(())
    }

    /// Hides the same Explorer again after it re-shows one of its bars.
    pub(super) fn rehide(&self) {
        for h in explorer_trays() {
            unsafe {
                let _ = ShowWindow(h, SW_HIDE);
            }
        }
    }

    pub(super) fn finish(mut self, docks: &[RectI]) {
        self.keeper = None; // Never hide a taskbar we are about to show again.
        let result = restore(self.marker, docks).and_then(|()| remove_marker(&self.path).map_err(|e| e.to_string()));
        if let Err(e) = result {
            log::debug(&format!("taskbar: restore incomplete; keeping the recovery record: {e}"));
            self.watchdog.retry();
        }
    }
}

/// Whether a window of that class is a taskbar of Windows'.
fn is_tray_class(class: &str) -> bool {
    matches!(class, "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

/// Hides Windows' taskbar the moment Explorer shows it, for as long as this
/// lives: Explorer does so on its own now and then (an app asking for
/// attention, a screen coming or going), without any window coming to the
/// front, and its bar would stay beside ours until the next click.
pub struct Keeper(HWINEVENTHOOK);

impl Keeper {
    /// Watches the Explorer that runs now; `None` without one.
    pub fn start() -> Option<Keeper> {
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(explorer_main_tray()?, Some(&mut pid));
            // 0 would mean every process.
            if pid == 0 {
                return None;
            }
            let hook = SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_show), pid, 0, WINEVENT_OUTOFCONTEXT);
            (!hook.is_invalid()).then_some(Keeper(hook))
        }
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWinEvent(self.0);
        }
    }
}

unsafe extern "system" fn on_show(_hook: HWINEVENTHOOK, _event: u32, hwnd: HWND, object: i32, child: i32, _thread: u32, _time: u32) {
    if object == OBJID_WINDOW.0 && child == 0 && is_tray_class(&winwatch::class_of(hwnd)) {
        // Not `ShowWindowAsync`: a hide still on its way could overtake
        // `restore`.
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

fn show_trays() -> Result<HWND, String> {
    let main = explorer_main_tray().ok_or("Windows' taskbar was not found")?;
    let trays = explorer_trays();
    for &h in &trays {
        unsafe {
            let _ = ShowWindow(h, SW_SHOWNA);
        }
    }
    if !trays.contains(&main) || explorer_main_tray() != Some(main) || trays.iter().any(|h| !unsafe { IsWindowVisible(*h) }.as_bool()) {
        return Err("Explorer's taskbar couldn't be shown".into());
    }
    Ok(main)
}

/// The marker is only removed after Explorer is present and its state restored.
fn restore(m: Marker, docks: &[RectI]) -> Result<(), String> {
    let main = show_trays()?;
    // ABM_SETSTATE always returns true, so check the observed state instead.
    set_autohide(main, m.autohide_was);
    if explorer_main_tray() != Some(main) || autohide_on(main) != m.autohide_was {
        return Err("Explorer's auto-hide setting couldn't be restored".into());
    }
    let here = if m.autohide_was { Vec::new() } else { tray_rects(true) };
    workarea::give_back(docks, &here);
    Ok(())
}

/// Requires ShellLock. A waiting watchdog never restores a new dock's marker.
fn restore_marker(path: &Path, owner: Option<Owner>) -> Result<(), String> {
    let record = match read_marker(path) {
        Ok(record) => record,
        Err(e) => {
            // During main startup there is no live dock under the lock.
            // Make Windows usable without guessing the lost auto-hide setting.
            if owner.is_none() {
                let _ = show_trays();
            }
            return Err(e.to_string());
        }
    };
    if let Some(marker) = record
        && marker.belongs_to(owner)
    {
        restore(marker, &[])?;
        remove_marker(path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn try_recover(path: &Path, owner: Option<Owner>) -> Result<(), String> {
    let _lock = ShellLock::acquire(100)?;
    restore_marker(path, owner)
}

/// Explorer may not exist until logon settles, or might be restarting. Keep
/// retrying briefly (off the UI thread) rather than discarding its state.
pub(super) fn recover_later(path: &Path, owner: Option<Owner>) {
    for _ in 0..30 {
        if try_recover(path, owner).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    log::debug("taskbar: couldn't restore Explorer yet; recovery record kept for next start");
}

pub fn recover_at_startup() {
    let path = marker_path();
    if let Err(e) = try_recover(&path, None) {
        log::debug(&format!("taskbar: will retry startup recovery: {e}"));
        crate::net::spawn("taskbar-recover", move || recover_later(&path, None));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_round_trips() {
        for v in [true, false] {
            let marker = Marker { autohide_was: v, owner: Some(Owner { pid: 42, generation: 1 }) };
            assert_eq!(Marker::parse(&marker.to_text()), Some(marker));
        }
    }

    #[test]
    fn only_windows_taskbars_are_kept_hidden() {
        assert!(is_tray_class("Shell_TrayWnd") && is_tray_class("Shell_SecondaryTrayWnd"));
        // The desktop, File Explorer, Start's and Alt+Tab's window.
        for other in ["Progman", "WorkerW", "CabinetWClass", "XamlExplorerHostIslandWindow", ""] {
            assert!(!is_tray_class(other), "{other}");
        }
    }

    #[test]
    fn marker_parses_only_valid_legacy_or_owned_records() {
        assert_eq!(Marker::parse("autohide_was=1\n"), Some(Marker { autohide_was: true, owner: None }));
        assert_eq!(Marker::parse("garbage"), None);
        assert_eq!(Marker::parse("autohide_was=0\nowner=42:0"), None);
        assert_eq!(Marker::parse("autohide_was=0\nowner=42:1\ntrailing"), None);
    }

    #[test]
    fn an_old_watchdog_does_not_restore_another_takeover() {
        let owner = Owner { pid: 42, generation: 2 };
        let marker = Marker { autohide_was: false, owner: Some(owner) };
        assert!(marker.belongs_to(Some(owner)));
        assert!(marker.belongs_to(None));
        assert!(!marker.belongs_to(Some(Owner { generation: 1, ..owner })));
    }
}
