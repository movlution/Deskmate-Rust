//! Hiding and restoring Windows' own taskbar.
//!
//! While ours runs, Windows' bar is switched to auto-hide (so the screen
//! space it reserves is freed) and its windows are suppressed with three
//! reversible layers: an empty clip region (`SetWindowRgn`), `WS_EX_LAYERED`
//! with `LWA_ALPHA = 0`, and `ShowWindow(SW_HIDE)`. Its original auto-hide
//! and layered-style settings are written to a marker file *before* anything
//! changes, so every restore path (quit, the watchdog, the next start) can
//! put it back exactly.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, SetWindowRgn};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::{ABM_GETSTATE, ABM_GETTASKBARPOS, ABM_SETSTATE, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_SHOW, GWL_EXSTYLE, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, LWA_ALPHA, OBJID_WINDOW, SW_HIDE,
    SW_SHOWNA, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    WINEVENT_OUTOFCONTEXT, WS_EX_LAYERED,
};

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
    // Whether Explorer's main tray already had WS_EX_LAYERED before takeover.
    layered_was: bool,
}

impl Marker {
    fn to_text(self) -> String {
        let mut text = format!("autohide_was={}\n", u8::from(self.autohide_was));
        if let Some(owner) = self.owner {
            text.push_str(&format!("owner={}:{}\n", owner.pid, owner.generation));
        }
        text.push_str(&format!("layered_was={}\n", u8::from(self.layered_was)));
        text
    }

    fn parse(s: &str) -> Option<Self> {
        let mut lines = s.trim().lines();
        let autohide_was = match lines.next()?.strip_prefix("autohide_was=")? {
            "1" => true,
            "0" => false,
            _ => return None,
        };
        let mut owner = None;
        let mut layered_was = false;
        if let Some(line) = lines.next() {
            if let Some(rest) = line.strip_prefix("owner=") {
                let (pid, generation) = rest.split_once(':')?;
                let parsed = Owner { pid: pid.parse().ok()?, generation: generation.parse().ok()? };
                if parsed.pid == 0 || parsed.generation == 0 {
                    return None;
                }
                owner = Some(parsed);
                if let Some(third) = lines.next() {
                    layered_was = match third.strip_prefix("layered_was=")? {
                        "1" => true,
                        "0" => false,
                        _ => return None,
                    };
                    if lines.next().is_some() {
                        return None;
                    }
                }
            } else {
                return None;
            }
        }
        Some(Self { autohide_was, owner, layered_was })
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

/// Windows' taskbar windows (main and per-monitor), never ours.
pub use crate::platform::explorer::{dismiss_windows_start, explorer_main_tray, explorer_trays};
use crate::platform::explorer::tray_xaml_children;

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

fn is_layered(h: HWND) -> bool {
    let ex = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) };
    (ex & WS_EX_LAYERED.0 as isize) != 0
}

/// Four-layer zero-flash suppression: empty window region (without forcing a
/// synchronous Explorer redraw), `WS_EX_LAYERED` with alpha 0, hiding Windows 11
/// XAML Island children (`DesktopWindowContentBridge` / `CoreWindow`), and
/// `SW_HIDE` on the tray window. Skips cross-process writes when already fully
/// suppressed unless `force` is set.
fn suppress_tray(h: HWND, force: bool) {
    unsafe {
        let children = tray_xaml_children(h);
        let vis = IsWindowVisible(h).as_bool();
        let layered = is_layered(h);
        let any_child_vis = children.iter().any(|&c| IsWindowVisible(c).as_bool());
        if !force && !vis && layered && !any_child_vis {
            return;
        }
        if force || vis || !layered {
            let rgn = CreateRectRgn(0, 0, 0, 0);
            if !rgn.is_invalid() && SetWindowRgn(h, Some(rgn), false) == 0 {
                let _ = DeleteObject(rgn.into());
            }
        }
        if force || !layered || vis {
            if !layered {
                let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
                let _ = SetWindowLongPtrW(h, GWL_EXSTYLE, ex | WS_EX_LAYERED.0 as isize);
            }
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 0, LWA_ALPHA);
        }
        for c in children {
            if force || IsWindowVisible(c).as_bool() {
                let _ = ShowWindow(c, SW_HIDE);
            }
        }
        if vis || force {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

/// Reverses `suppress_tray` completely and refreshes Explorer's frame/XAML host.
fn unsuppress_tray(h: HWND, layered_was: bool) {
    unsafe {
        let _ = SetWindowRgn(h, None, false);
        if is_layered(h) {
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
            if !layered_was {
                let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
                let _ = SetWindowLongPtrW(h, GWL_EXSTYLE, ex & !(WS_EX_LAYERED.0 as isize));
            }
        }
        for c in tray_xaml_children(h) {
            let _ = ShowWindow(c, SW_SHOWNA);
        }
        let _ = SetWindowPos(h, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
        let _ = ShowWindow(h, SW_SHOWNA);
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
        let marker = Marker { autohide_was: autohide_on(main), owner: Some(self.watchdog.owner()), layered_was: is_layered(main) };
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
        for h in explorer_trays() {
            suppress_tray(h, true);
        }
        if explorer_main_tray() != Some(main) || unsafe { IsWindowVisible(main) }.as_bool() {
            return Err("couldn't hide Explorer's taskbar".into());
        }
        self.keeper = Keeper::start();
        Ok(())
    }

    /// Hides the same Explorer again after it re-shows or un-layers one of its bars.
    pub(super) fn rehide(&self) {
        for h in explorer_trays() {
            suppress_tray(h, false);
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
    crate::platform::explorer::is_explorer_tray_class(class)
}

/// Keeps Windows' taskbar suppressed the moment Explorer shows or moves it,
/// for as long as this lives: Explorer can re-show its bar on its own (an app
/// asking for attention, Start/Search churn, or a display change).
pub struct Keeper(HWINEVENTHOOK, Option<HWINEVENTHOOK>);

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
            let show = SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_tray_event), pid, 0, WINEVENT_OUTOFCONTEXT);
            if show.is_invalid() {
                return None;
            }
            let loc = SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, None, Some(on_tray_event), pid, 0, WINEVENT_OUTOFCONTEXT);
            Some(Keeper(show, (!loc.is_invalid()).then_some(loc)))
        }
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWinEvent(self.0);
            if let Some(loc) = self.1.take() {
                let _ = UnhookWinEvent(loc);
            }
        }
    }
}

fn should_suppress_on_tray_event(event: u32, visible: bool) -> bool {
    event == EVENT_OBJECT_SHOW || visible
}

unsafe extern "system" fn on_tray_event(_hook: HWINEVENTHOOK, event: u32, hwnd: HWND, object: i32, child: i32, _thread: u32, _time: u32) {
    if object == OBJID_WINDOW.0 && child == 0 && is_tray_class(&winwatch::class_of(hwnd)) {
        let vis = unsafe { IsWindowVisible(hwnd).as_bool() };
        if should_suppress_on_tray_event(event, vis) {
            // Not `ShowWindowAsync`: a hide still on its way could overtake `restore`.
            suppress_tray(hwnd, false);
        }
    }
}

fn show_trays(layered_was: bool) -> Result<HWND, String> {
    let main = explorer_main_tray().ok_or("Windows' taskbar was not found")?;
    let trays = explorer_trays();
    for &h in &trays {
        unsuppress_tray(h, layered_was);
    }
    if !trays.contains(&main) || explorer_main_tray() != Some(main) || trays.iter().any(|h| !unsafe { IsWindowVisible(*h) }.as_bool()) {
        return Err("Explorer's taskbar couldn't be shown".into());
    }
    Ok(main)
}

/// The marker is only removed after Explorer is present and its state restored.
fn restore(m: Marker, docks: &[RectI]) -> Result<(), String> {
    let main = show_trays(m.layered_was)?;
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
                let _ = show_trays(false);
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
        for autohide_was in [true, false] {
            for layered_was in [true, false] {
                let marker = Marker { autohide_was, owner: Some(Owner { pid: 42, generation: 1 }), layered_was };
                assert_eq!(Marker::parse(&marker.to_text()), Some(marker));
            }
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
        assert_eq!(Marker::parse("autohide_was=1\n"), Some(Marker { autohide_was: true, owner: None, layered_was: false }));
        assert_eq!(Marker::parse("autohide_was=0\nowner=42:1\n"), Some(Marker { autohide_was: false, owner: Some(Owner { pid: 42, generation: 1 }), layered_was: false }));
        assert_eq!(Marker::parse("autohide_was=0\nowner=42:1\nlayered_was=1\n"), Some(Marker { autohide_was: false, owner: Some(Owner { pid: 42, generation: 1 }), layered_was: true }));
        assert_eq!(Marker::parse("garbage"), None);
        assert_eq!(Marker::parse("autohide_was=0\nowner=42:0"), None);
        assert_eq!(Marker::parse("autohide_was=0\nowner=42:1\ntrailing"), None);
        assert_eq!(Marker::parse("autohide_was=0\nowner=42:1\nlayered_was=2\n"), None);
        assert_eq!(Marker::parse("autohide_was=0\nowner=42:1\nlayered_was=0\nextra\n"), None);
    }

    #[test]
    fn an_old_watchdog_does_not_restore_another_takeover() {
        let owner = Owner { pid: 42, generation: 2 };
        let marker = Marker { autohide_was: false, owner: Some(owner), layered_was: false };
        assert!(marker.belongs_to(Some(owner)));
        assert!(marker.belongs_to(None));
        assert!(!marker.belongs_to(Some(Owner { generation: 1, ..owner })));
    }

    #[test]
    fn tray_event_only_suppresses_on_show_or_when_visible() {
        assert!(should_suppress_on_tray_event(EVENT_OBJECT_SHOW, false));
        assert!(should_suppress_on_tray_event(EVENT_OBJECT_SHOW, true));
        assert!(should_suppress_on_tray_event(EVENT_OBJECT_LOCATIONCHANGE, true));
        assert!(!should_suppress_on_tray_event(EVENT_OBJECT_LOCATIONCHANGE, false));
    }
}
