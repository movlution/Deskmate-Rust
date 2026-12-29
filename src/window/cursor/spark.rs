//! Mouse contact feedback in the cursor helper. It never owns focus or captures input.
use super::{CREAM, GOLD, NAVY, WINE};
use std::time::{Duration, Instant};
use windows::core::{w, Result, PCWSTR};
use windows::Win32::{
    Foundation::{COLORREF, HANDLE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Graphics::Gdi::*,
    System::{
        LibraryLoader::GetModuleHandleW,
        Threading::{INFINITE, WaitForMultipleObjects},
    },
    UI::{Input::*, WindowsAndMessaging::*},
};

const CLASS: PCWSTR = w!("DeskmateCursorSpark");
const FRAME_MS: u32 = 16;
const LIFE: u32 = 224;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Left,
    Right,
    Middle,
    Accent,
}

fn contact(flags: u32) -> Option<Kind> {
    if flags & RI_MOUSE_LEFT_BUTTON_DOWN != 0 {
        Some(Kind::Left)
    } else if flags & RI_MOUSE_RIGHT_BUTTON_DOWN != 0 {
        Some(Kind::Right)
    } else if flags & RI_MOUSE_MIDDLE_BUTTON_DOWN != 0 {
        Some(Kind::Middle)
    } else {
        None
    }
}

fn duration(kind: Kind, motion: bool) -> u32 {
    if !motion || kind == Kind::Accent { 112 } else { LIFE }
}

// Stepped four-point print marks. Leave a clear center over the exact click.
fn draw(pixels: &mut [u32], n: usize, kind: Kind, elapsed: u32, motion: bool) -> u8 {
    pixels.fill(0);
    let age = if motion { elapsed.min(LIFE) } else { 0 };
    let tint = match kind {
        Kind::Left => GOLD,
        Kind::Right => 0xffdf7189,
        Kind::Middle => CREAM,
        Kind::Accent => GOLD,
    };
    let size = n as i32;
    let mut star = |x: i32, y: i32, r: i32, color: u32| {
        let unit = (size / 48).max(1);
        let cx = size / 2 + x * size / 48;
        let cy = size / 2 + y * size / 48;
        for dy in -r - 1..=r + 1 {
            for dx in -r - 1..=r + 1 {
                let d = dx.abs() + dy.abs();
                if d > r + 1 || dx.abs().min(dy.abs()) > 1 {
                    continue;
                }
                let ink = if d == 0 {
                    CREAM
                } else if d > r || dx * dy != 0 {
                    NAVY
                } else {
                    color
                };
                for yy in 0..unit {
                    let row = cy + dy * unit + yy;
                    if !(0..size).contains(&row) {
                        continue;
                    }
                    for xx in 0..unit {
                        let col = cx + dx * unit + xx;
                        if (0..size).contains(&col) {
                            pixels[(row * size + col) as usize] = ink;
                        }
                    }
                }
            }
        }
    };
    if kind == Kind::Accent {
        star(12, -6, 2, tint);
        return 240;
    }
    let travel = age as i32;
    let radius = 9 + 11 * travel * (448 - travel) / (224 * 224);
    let diag = radius * 7 / 10;
    for (x, y) in [(radius, 0), (-radius, 0), (0, radius), (0, -radius)] {
        star(x, y, if age < 130 { 2 } else { 1 }, tint);
    }
    if motion {
        for (x, y) in [(diag, diag), (-diag, diag), (-diag, -diag), (diag, -diag)] {
            star(x, y, 1, if kind == Kind::Right { GOLD } else { WINE });
        }
    }
    if age < 80 { 255 } else { ((LIFE - age) * 255 / (LIFE - 80)) as u8 }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

struct Surface {
    hwnd: HWND,
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    side: usize,
    registered: bool,
}

fn mouse(hwnd: HWND, remove: bool) -> Result<()> {
    let device = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 2, dwFlags: if remove { RIDEV_REMOVE } else { RIDEV_INPUTSINK }, hwndTarget: hwnd };
    unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32) }
}

impl Surface {
    fn open(side: usize) -> Result<Self> {
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSEXW { cbSize: size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(proc), hInstance: instance.into(), lpszClassName: CLASS, ..Default::default() };
            RegisterClassExW(&class);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                CLASS,
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(instance.into()),
                None,
            )?;
            let mut s = Self { hwnd, dc: CreateCompatibleDC(None), bitmap: HBITMAP::default(), old: HGDIOBJ::default(), bits: std::ptr::null_mut(), side, registered: false };
            if s.dc.is_invalid() {
                return Err(windows::core::Error::from_thread());
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: side as i32,
                    biHeight: -(side as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            s.bitmap = CreateDIBSection(Some(s.dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            s.bits = bits.cast();
            s.old = SelectObject(s.dc, s.bitmap.into());
            if s.old.is_invalid() || s.bits.is_null() {
                return Err(windows::core::Error::from_thread());
            }
            mouse(hwnd, false)?;
            s.registered = true;
            Ok(s)
        }
    }

    fn present(&mut self, at: POINT, kind: Kind, age: u32, motion: bool) -> Result<()> {
        unsafe {
            let _ = GdiFlush();
            let pixels = std::slice::from_raw_parts_mut(self.bits, self.side * self.side);
            let alpha = draw(pixels, self.side, kind, age, motion);
            let n = self.side as i32;
            let origin = POINT { x: at.x - n / 2, y: at.y - n / 2 };
            let blend = BLENDFUNCTION { AlphaFormat: AC_SRC_ALPHA as u8, SourceConstantAlpha: alpha, ..Default::default() };
            UpdateLayeredWindow(self.hwnd, None, Some(&origin), Some(&SIZE { cx: n, cy: n }), Some(self.dc), Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA)?;
            if age == 0 {
                SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW)?;
            }
            Ok(())
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            if self.registered {
                let _ = mouse(HWND::default(), true);
            }
            if !self.old.is_invalid() {
                SelectObject(self.dc, self.old);
            }
            if !self.bitmap.is_invalid() {
                let _ = DeleteObject(self.bitmap.into());
            }
            if !self.dc.is_invalid() {
                let _ = DeleteDC(self.dc);
            }
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn buttons(lp: LPARAM) -> Option<u32> {
    unsafe {
        let mut raw = RAWINPUT::default();
        let mut size = size_of::<RAWINPUT>() as u32;
        let got = GetRawInputData(HRAWINPUT(lp.0 as _), RID_INPUT, Some((&mut raw as *mut RAWINPUT).cast()), &mut size, size_of::<RAWINPUTHEADER>() as u32);
        if got == u32::MAX || raw.header.dwType != RIM_TYPEMOUSE.0 {
            return None;
        }
        Some(raw.data.mouse.Anonymous.Anonymous.usButtonFlags as u32)
    }
}

fn visible_pointer() -> Option<CURSORINFO> {
    let mut ci = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
    unsafe {
        GetCursorInfo(&mut ci).ok()?;
    }
    (ci.flags == CURSOR_SHOWING).then_some(ci)
}

fn custom_target(ci: &CURSORINFO, standard: &[HCURSOR], owner: u32) -> bool {
    if standard.contains(&ci.hCursor) || ci.hCursor.is_invalid() {
        return false;
    }
    // Deskmate already draws its own contact and hover shapes.
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(WindowFromPoint(ci.ptScreenPos), Some(&mut pid));
    }
    pid != 0 && pid != owner
}

fn fullscreen(pt: POINT) -> bool {
    let front = unsafe { GetForegroundWindow() };
    let Some(bounds) = crate::window::foreground::physical_client_bounds(front) else { return false };
    let monitor = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return false;
    }
    let m = info.rcMonitor;
    let screen = crate::layout::RectI { left: m.left, top: m.top, right: m.right, bottom: m.bottom };
    bounds.left <= m.left
        && bounds.top <= m.top
        && bounds.right >= m.right
        && bounds.bottom >= m.bottom
        && crate::monitors::is_fullscreen(bounds, screen, &crate::platform::win_facts::class_of(front))
}

// Drain a bounded batch before painting. A high-rate mouse cannot starve shutdown.
pub(super) fn wait(signals: &[HANDLE], size: usize, motion: bool, standard: &[HCURSOR], owner: u32) {
    let Ok(mut surface) = Surface::open((size * 2).clamp(64, 192)) else {
        crate::log::debug("Cursor spark unavailable, keeping the Windows cursor scheme active");
        unsafe {
            WaitForMultipleObjects(signals, false, INFINITE);
        }
        return;
    };
    let mut active: Option<(Kind, POINT, Instant)> = None;
    let mut next = Instant::now();
    let mut sample = Instant::now();
    loop {
        let timeout = if active.is_none() { INFINITE } else { next.saturating_duration_since(Instant::now()).as_millis().clamp(1, 500) as u32 };
        let result = unsafe { MsgWaitForMultipleObjectsEx(Some(signals), timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        if result != WAIT_TIMEOUT && result.0 != WAIT_OBJECT_0.0 + signals.len() as u32 {
            break;
        }
        let mut click = None;
        let mut moved = false;
        for _ in 0..64 {
            let mut msg = MSG::default();
            if !unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                break;
            }
            if msg.message == WM_QUIT {
                return;
            }
            if msg.message == WM_INPUT
                && let Some(flags) = buttons(msg.lParam)
            {
                click = contact(flags).or(click);
                moved |= flags == 0;
            }
            unsafe {
                DispatchMessageW(&msg);
            }
        }
        let now = Instant::now();
        let accent = motion && moved && now >= sample && active.is_none_or(|(k, _, _)| k == Kind::Accent);
        if click.is_some() || accent {
            sample = now + Duration::from_millis(24);
            if let Some(ci) = visible_pointer()
                && let Some(kind) = click.or_else(|| custom_target(&ci, standard, owner).then_some(Kind::Accent))
                && !fullscreen(ci.ptScreenPos)
            {
                active = Some((kind, ci.ptScreenPos, now));
                next = now;
            }
        }
        if let Some((kind, point, start)) = active
            && now >= next
        {
            let elapsed = now.duration_since(start).as_millis() as u32;
            let end = duration(kind, motion);
            if elapsed >= end || surface.present(point, kind, elapsed, motion).is_err() {
                unsafe {
                    let _ = ShowWindow(surface.hwnd, SW_HIDE);
                }
                active = None;
            } else {
                next = if motion && kind != Kind::Accent { now + Duration::from_millis(FRAME_MS as u64) } else { start + Duration::from_millis(end as u64) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_button_down_starts_a_burst() {
        for flags in [0, RI_MOUSE_LEFT_BUTTON_UP, RI_MOUSE_RIGHT_BUTTON_UP, RI_MOUSE_MIDDLE_BUTTON_UP, RI_MOUSE_WHEEL] {
            assert_eq!(contact(flags), None);
        }
        assert_eq!(contact(RI_MOUSE_LEFT_BUTTON_DOWN), Some(Kind::Left));
        assert_eq!(contact(RI_MOUSE_RIGHT_BUTTON_DOWN), Some(Kind::Right));
        assert_eq!(contact(RI_MOUSE_MIDDLE_BUTTON_DOWN), Some(Kind::Middle));
    }

    #[test]
    fn marks_leave_the_hotspot_clear_and_settle_even_without_motion() {
        for n in [64, 80, 96, 128, 192] {
            let mut pixels = vec![0; n * n];
            for kind in [Kind::Left, Kind::Right, Kind::Middle, Kind::Accent] {
                for motion in [false, true] {
                    let end = duration(kind, motion);
                    assert!(end <= LIFE);
                    assert!(draw(&mut pixels, n, kind, 0, motion) > 0);
                    let initial = pixels.clone();
                    assert!(initial.iter().any(|&c| c != 0));
                    for age in (0..end).step_by(16) {
                        draw(&mut pixels, n, kind, age, motion);
                        assert_eq!(pixels[n / 2 * n + n / 2], 0);
                        if !motion {
                            assert_eq!(initial, pixels);
                        }
                    }
                    if kind != Kind::Accent && motion {
                        assert_ne!(pixels, initial);
                        assert_eq!(draw(&mut pixels, n, kind, end, motion), 0);
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "uses a temporary native layered window and raw mouse registration"]
    fn spark_surface_keeps_input_and_focus_with_the_original_window() {
        let mut surface = Surface::open(96).unwrap();
        unsafe {
            let front = GetForegroundWindow();
            let pt = POINT { x: 48, y: 48 };
            let target = WindowFromPoint(pt);
            for kind in [Kind::Left, Kind::Right, Kind::Middle, Kind::Accent] {
                surface.present(pt, kind, 0, true).unwrap();
                assert!(IsWindowVisible(surface.hwnd).as_bool());
                assert_eq!(WindowFromPoint(pt), target);
                assert_eq!(GetForegroundWindow(), front);
                assert_eq!(SendMessageW(surface.hwnd, WM_NCHITTEST, None, None).0, HTTRANSPARENT as isize);
            }
            let handle = surface.hwnd;
            drop(surface);
            assert!(!IsWindow(Some(handle)).as_bool());
        }
    }

    #[test]
    #[ignore = "writes the synthetic contact frames to NP_SHOTS"]
    fn picture_spark_sequence() {
        let mut out = Vec::new();
        let mut pixels = vec![0; 96 * 96];
        for t in (0..LIFE).step_by(16) {
            for kind in [Kind::Left, Kind::Right, Kind::Middle, Kind::Accent] {
                let opacity = draw(&mut pixels, 96, kind, t, true);
                for &color in &pixels {
                    let mut p = color.to_le_bytes();
                    if p[3] != 0 {
                        p[3] = opacity;
                    }
                    out.extend_from_slice(&p);
                }
            }
        }
        std::fs::write(std::path::PathBuf::from(std::env::var_os("NP_SHOTS").unwrap()).join("spark.bgra"), out).unwrap();
    }
}
