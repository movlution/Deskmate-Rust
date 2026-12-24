//! Only windows that still occupy their pre-negotiation position may need
//! help following an acknowledged shell work-area change. Never broadcast a
//! resize, activate an app, or change a presentation or unsnapped window.
use super::{tasks, winwatch, workarea};
use crate::{layout::RectI, monitors, window::foreground};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, MonitorFromWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowArranged, IsZoomed,
    SetWindowPos, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOZORDER,
};
use windows::core::BOOL;

fn native(r: RectI) -> RECT { RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom } }
fn pixels(r: RECT) -> RectI { RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom } }

fn areas(mon: HMONITOR) -> Option<(RectI, RectI)> {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(mon, &mut info) }.as_bool().then(|| (pixels(info.rcMonitor), pixels(info.rcWork)))
}

#[derive(Debug, Clone, PartialEq)]
struct Sample {
    hwnd: HWND,
    thread: u32,
    pid: u32,
    class: String,
    rect: RectI,
    max: bool,
}

fn sample(hwnd: HWND, monitor: HMONITOR, screen: RectI) -> Option<Sample> {
    unsafe {
        let max = IsZoomed(hwnd).as_bool();
        if IsIconic(hwnd).as_bool() || (!max && !IsWindowArranged(hwnd).as_bool())
            || MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) != monitor { return None; }
        let facts = winwatch::facts(hwnd);
        if !tasks::counts_as_task(&facts) { return None; }
        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r).ok()?;
        let rect = pixels(r);
        let (framed, game_popup) = foreground::frame_flags(hwnd);
        if monitors::client_presents_fullscreen(foreground::visible_bounds(hwnd, rect), Some(rect), foreground::physical_client_bounds(hwnd), screen, monitors::physical_workarea(monitor), &facts.class, max, framed, game_popup) { return None; }
        let mut pid = 0;
        let thread = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        (pid != 0 && thread != 0).then_some(Sample { hwnd, thread, pid, class: facts.class, rect, max })
    }
}

#[derive(Debug)]
pub(super) struct Screen {
    monitor: HMONITOR,
    screen: RectI,
    old: RectI,
    windows: Vec<Sample>,
    // One submission at most; later timer turns only observe native geometry.
    submitted: Option<(RectI, Vec<usize>)>,
}

impl Screen {
    pub(super) fn capture(rect: RectI) -> Option<Self> {
        let monitor = unsafe { MonitorFromRect(&native(rect), MONITOR_DEFAULTTONEAREST) };
        let (screen, old) = areas(monitor)?;
        let mut snap = Self { monitor, screen, old, windows: Vec::new(), submitted: None };
        unsafe extern "system" fn each(h: HWND, arg: LPARAM) -> BOOL {
            let snap = unsafe { &mut *(arg.0 as *mut Screen) };
            if let Some(w) = sample(h, snap.monitor, snap.screen) { snap.windows.push(w); }
            BOOL::from(snap.windows.len() < 256)
        }
        let _ = unsafe { EnumWindows(Some(each), LPARAM((&mut snap as *mut Screen) as isize)) };
        Some(snap)
    }

    pub(super) fn matches_work(&self, want: RectI) -> bool {
        areas(self.monitor) == Some((self.screen, want))
    }

    /// Only the observed rcWork (not the requested appbar rect) is authoritative.
    /// True when this screen no longer needs to be sampled.
    pub(super) fn settle(&mut self) -> bool {
        let Some((screen, new)) = areas(self.monitor) else { return true; };
        if screen != self.screen || self.windows.is_empty() { return true; }
        if self.submitted.is_none() {
            if self.old == new { return false; }
            self.submitted = Some((new, self.apply(new)));
        }
        let (requested_work, windows) = self.submitted.as_ref().expect("just submitted");
        // Async cross-thread SetWindowPos success acknowledges queueing only.
        // Observe a bounded number of timer turns; never force or repeatedly
        // move a target which elects to keep its previous native geometry.
        *requested_work != new || windows.iter().all(|&i| {
            let old = &self.windows[i];
            sample(old.hwnd, self.monitor, self.screen).as_ref() != Some(old)
        })
    }

    pub(super) fn awaiting_geometry(&self) -> bool {
        self.submitted.as_ref().is_some_and(|(_, w)| !w.is_empty())
    }

    fn apply(&self, new: RectI) -> Vec<usize> {
        let mut submitted = Vec::new();
        for (i, old) in self.windows.iter().enumerate() {
            // Identity, monitor, state and exact rectangle must all still match.
            // In particular, do not apply a second 4px delta after Windows has
            // already resized the app (also within the 24px frame tolerance).
            if sample(old.hwnd, self.monitor, self.screen).as_ref() != Some(old) { continue; }
            if let Some(to) = workarea::followed(old.rect, self.old, new)
                && to.width() > 0 && to.height() > 0 {
                let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
                match unsafe { SetWindowPos(old.hwnd, None, to.left, to.top, to.width(), to.height(), flags) } {
                    Ok(()) => submitted.push(i),
                    Err(e) => crate::log::debug(&format!("taskbar: window declined work-area resize: {e}")),
                }
            }
        }
        submitted
    }
}

/// Private non-input desktop integration seam: only the fixture's explicit
/// test-thread-owned window, never EnumWindows, SPI, or a real reservation.
#[cfg(test)]
pub(super) fn exercise_owned_maximized(hwnd: HWND, rect: impl Fn(HWND) -> RectI) {
    use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let (screen, old) = areas(monitor).expect("native fixture monitor");
    let first = sample(hwnd, monitor, screen).expect("eligible framed maximized HWND");
    assert!(first.max && first.pid == unsafe { GetCurrentProcessId() } && first.thread == unsafe { GetCurrentThreadId() });
    let original = first.rect;
    let mut original_work = Screen { monitor, screen, old, windows: vec![first], submitted: None };
    assert!(!original_work.settle() && !original_work.awaiting_geometry());
    assert_eq!(rect(hwnd), original, "unchanged real rcWork cannot trigger a resize");

    // A maximized frame at the actual native monitor edge can be clamped
    // there by Windows when asked to move only a few pixels without changing
    // rcWork. Keep the real desktop untouched: stage a 72px reservation on
    // this HWND only; both endpoints of the strict 4px test are now away
    // from that system edge. The production path uses actual rcWork.
    let staged = RectI { bottom: old.bottom - 72, ..old };
    assert_eq!(original_work.apply(staged), [0]);
    let start = workarea::followed(original, old, staged).unwrap();
    assert_eq!(rect(hwnd), start);
    let first = sample(hwnd, monitor, screen).expect("staged frame remains maximized");
    assert!(first.max);
    let next = RectI { bottom: staged.bottom - 4, ..staged };
    let expected = workarea::followed(start, staged, next).expect("maximized window follows bottom edge");
    let snap = Screen { monitor, screen, old: staged, windows: vec![first], submitted: None };
    assert_eq!(snap.apply(next), [0]);
    assert_eq!(rect(hwnd), expected, "production apply did not resize owned native window");
    // Although still within frame tolerance, the *old* snapshot must not
    // apply again to another target or overwrite a window Windows moved.
    assert!(snap.apply(RectI { bottom: staged.bottom - 12, ..staged }).is_empty());
    assert_eq!(rect(hwnd), expected, "stale sample moved the already-reflowed HWND");
    assert_eq!(areas(monitor), Some((screen, old)), "test must not touch shell work area");
    // Put the fixture's native window back with the inverse reflow.
    let back = sample(hwnd, monitor, screen).expect("window remains maximized after reflow");
    assert!(back.max);
    assert_eq!(Screen { monitor, screen, old: next, windows: vec![back], submitted: None }.apply(staged), [0]);
    assert_eq!(rect(hwnd), start, "inverse reflow did not restore exact geometry");
    let back = sample(hwnd, monitor, screen).unwrap();
    assert_eq!(Screen { monitor, screen, old: staged, windows: vec![back], submitted: None }.apply(old), [0]);
    assert_eq!(rect(hwnd), original);
    assert!(unsafe { IsZoomed(hwnd) }.as_bool());
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_small_resize_is_not_applied_twice_or_to_a_recycled_handle() {
        let r = RectI { left: -8, top: -8, right: 1928, bottom: 1048 };
        let old = Sample { hwnd: HWND(25 as *mut _), thread: 3, pid: 7, class: "normal".into(), rect: r, max: true };
        let moved = Sample { rect: RectI { bottom: 1044, ..r }, ..old.clone() };
        assert_ne!(old, moved);
        assert_ne!(old, Sample { pid: 8, ..old.clone() });
        assert_ne!(old, Sample { max: false, ..old.clone() });
        assert_eq!(Some(&old), Some(&old.clone()));
    }
}
