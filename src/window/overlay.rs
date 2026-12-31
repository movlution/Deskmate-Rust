//! The overlay window: class registration, styles and the window procedure.
//!
//! The window is a borderless, topmost tool window that never activates on
//! click. Its rectangle always matches the island (see `App::place`), so
//! clicks anywhere else go straight to the windows underneath.

use std::cell::Cell;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, GWLP_USERDATA, GetWindowLongPtrW, IDC_ARROW, LoadCursorW, DestroyWindow, ENDSESSION_CLOSEAPP, MA_NOACTIVATE, MSGFLT_ALLOW,
    PostQuitMessage, RegisterClassExW, SetWindowLongPtrW, WM_CLOSE, WM_DESTROY, WM_ENDSESSION, WM_MOUSEACTIVATE, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_EX_LAYERED, WS_EX_TRANSPARENT, GWL_EXSTYLE, LWA_ALPHA, SetLayeredWindowAttributes,
};
use windows::core::{PCWSTR, Result, w};

use crate::app::App;
use crate::events::{self, WM_APP_EVENT, WM_APP_QUIT, WM_APP_SETUP_CLOSE_QUERY, WM_APP_SETUP_CLOSE_REQUEST,
    SETUP_CLOSE_READY, SETUP_CLOSE_BUSY, SETUP_CLOSE_BLOCKED, SETUP_CLOSE_ACCEPTED};
use super::notch_access;

/// Private synchronous startup handoff. The first ShowWindow must run through
/// the normal guarded wndproc, not through a second mutable App reference.
pub(crate) const PRESENT: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x251;
pub const CLASS_NAME: PCWSTR = w!("DeskmateOverlay");

thread_local! {
    /// True while `App::handle_message` runs. Modal loops (tray menu) can
    /// re-enter the window procedure; we must not hand out a second `&mut App`.
    static BUSY: Cell<bool> = const { Cell::new(false) };
    /// Events arrived while busy; drain them once the outer call returns.
    static PENDING_DRAIN: Cell<bool> = const { Cell::new(false) };
    static PENDING_URGENT: Cell<bool> = const { Cell::new(false) };
    static PENDING_FOREGROUND: Cell<bool> = const { Cell::new(false) };
    static PENDING_ACCESS: Cell<bool> = const { Cell::new(false) };
    static PENDING_SHAPE: Cell<Option<usize>> = const { Cell::new(None) };
    static PENDING_ALT_TAB: std::cell::RefCell<std::collections::VecDeque<(usize, isize)>> = const {
        std::cell::RefCell::new(std::collections::VecDeque::new())
    };
    /// Asked to quit while busy: destroying the window frees the `App`.
    static PENDING_QUIT: Cell<bool> = const { Cell::new(false) };
}

pub fn create() -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        // Layered (fully opaque) so WS_EX_TRANSPARENT can make the closed
        // island click-through; see `set_click_through`.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED,
            CLASS_NAME,
            w!("Deskmate"),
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
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
        let _ = ChangeWindowMessageFilterEx(hwnd, events::WM_APP_SHOW, MSGFLT_ALLOW, None);
        // Desktop windows opt in on Windows 11 before the compositor's
        // host-backdrop (blurred glass) brush renders blur; Windows 10 skips it.
        let _ = crate::platform::dwm::enable_host_backdrop(hwnd);
        Ok(hwnd)
    }
}

/// Hands the app to the window procedure. The box is leaked for the life of
/// the process; it is reclaimed in `WM_DESTROY`.
pub fn attach(hwnd: HWND, app: Box<App>) {
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(app) as isize);
        windows::Win32::UI::WindowsAndMessaging::SendMessageW(hwnd, PRESENT, Some(WPARAM(0)), Some(LPARAM(0)));
    }
}

/// Windows is about to replace or remove the app and will end it next. This
/// is the moment to give Windows' taskbar back. Signing out is left alone.
fn is_being_closed(msg: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
    msg == WM_ENDSESSION && wparam.0 != 0 && lparam.0 as u32 & ENDSESSION_CLOSEAPP != 0
}

fn setup_deadline_live(deadline: usize, now: usize) -> bool {
    (1..=5_000).contains(&deadline.wrapping_sub(now))
}

/// The installer owns the sole original handle to a fresh count-one semaphore.
/// No receiver handle survives the slow save: if setup exits or cancels, the
/// second open fails or finds the credit consumed. Only setup or this request
/// can claim the ticket, never both. No pointers or caller-supplied handles.
fn setup_gate(deadline: usize, claim: bool) -> bool {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::SystemInformation::GetTickCount64;
    use windows::Win32::System::Threading::{GetCurrentProcessId, OpenSemaphoreW, SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject};
    unsafe {
        if !setup_deadline_live(deadline, GetTickCount64() as usize) { return false; }
        let name = events::setup_close_gate_name(GetCurrentProcessId(), deadline);
        let Ok(h) = OpenSemaphoreW(SYNCHRONIZATION_SYNCHRONIZE, false, &name) else { return false };
        let available = !claim || WaitForSingleObject(h, 0) == WAIT_OBJECT_0;
        let _ = CloseHandle(h);
        available && setup_deadline_live(deadline, GetTickCount64() as usize)
    }
}

#[cfg(test)]
pub(crate) fn qa_setup_with_busy<T>(f: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset { fn drop(&mut self) { BUSY.set(self.0); } }
    let _reset = Reset(BUSY.replace(true));
    f()
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if crate::window::cursor::handle(hwnd, msg, wparam, lparam) {
        return LRESULT(1);
    }
    unsafe {
        let app = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;

        if msg == WM_DESTROY {
            if !app.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(app));
            }
            PostQuitMessage(0);
            return LRESULT(0);
        }
        if msg == windows::Win32::UI::WindowsAndMessaging::WM_GETOBJECT
            && let Some(result) = notch_access::get_object(hwnd, wparam, lparam)
        {
            return result;
        }
        if msg == notch_access::NOTIFY {
            notch_access::notify(hwnd);
            return LRESULT(0);
        }
        if msg == WM_MOUSEACTIVATE {
            return LRESULT(MA_NOACTIVATE as isize);
        }

        let setup = matches!(msg, WM_APP_SETUP_CLOSE_QUERY | WM_APP_SETUP_CLOSE_REQUEST);
        if setup {
            use windows::Win32::UI::WindowsAndMessaging::{InSendMessageEx, ISMEX_SEND};
            // Never defer or latch a setup request received during a modal call.
            if app.is_null() || BUSY.get() || PENDING_QUIT.get() {
                return LRESULT(SETUP_CLOSE_BUSY as isize);
            }
            if InSendMessageEx(None) != ISMEX_SEND || lparam.0 != 0
                || (msg == WM_APP_SETUP_CLOSE_QUERY && wparam.0 != 0) {
                return LRESULT(SETUP_CLOSE_BLOCKED as isize);
            }
        }

        if msg == WM_APP_QUIT || is_being_closed(msg, wparam, lparam) {
            if BUSY.get() {
                PENDING_QUIT.set(true);
            } else {
                let _ = DestroyWindow(hwnd);
            }
            return LRESULT(0);
        }

        if app.is_null() && msg == crate::events::WM_APP_FOREGROUND {
            // A COM/native loop may deliver a hook notification before attach.
            // Acknowledge its latch and request a fresh state after PRESENT.
            super::foreground::received();
            PENDING_FOREGROUND.set(true);
            return LRESULT(0);
        }
        if !app.is_null() {
            if BUSY.get() {
                if msg == crate::events::WM_APP_ANIM_DONE {
                    // A modal/nested dispatch must not discard an already received completion.
                    if PENDING_SHAPE.get().is_none_or(|old| (wparam.0.wrapping_sub(old) as isize) >= 0) {
                        PENDING_SHAPE.set(Some(wparam.0));
                    }
                    return LRESULT(0);
                }
                if msg == notch_access::ACT {
                    PENDING_ACCESS.set(true);
                    return LRESULT(0);
                }
                if msg == crate::events::WM_APP_FOREGROUND {
                    PENDING_FOREGROUND.set(true);
                    return LRESULT(0);
                }
                if msg == WM_APP_EVENT {
                    PENDING_DRAIN.set(true);
                    if wparam.0 == 1 { PENDING_URGENT.set(true); }
                    return LRESULT(0);
                }
                if msg == crate::events::WM_APP_ALT_TAB {
                    PENDING_ALT_TAB.with(|q| {
                        let mut q = q.borrow_mut();
                        if q.len() >= 64 {
                            let _ = q.pop_front();
                        }
                        q.push_back((wparam.0, lparam.0));
                    });
                    return LRESULT(0);
                }
            } else {
                BUSY.set(true);
                let handled = if setup {
                    // No other mutable App reference may exist across any of these calls.
                    // REQUEST either destroys synchronously in this call or does nothing.
                    let status = if !(*app).setup_idle() {
                        SETUP_CLOSE_BUSY
                    } else if msg == WM_APP_SETUP_CLOSE_QUERY {
                        SETUP_CLOSE_READY
                    } else if !setup_gate(wparam.0, false) || !(*app).prepare_setup_close() {
                        SETUP_CLOSE_BLOCKED
                    } else if PENDING_QUIT.get() || !(*app).setup_idle() {
                        SETUP_CLOSE_BUSY
                    } else if !setup_gate(wparam.0, true) {
                        SETUP_CLOSE_BLOCKED
                    } else if DestroyWindow(hwnd).is_ok() {
                        // WM_DESTROY has reclaimed the App; do not touch its pointer.
                        BUSY.set(false);
                        return LRESULT(SETUP_CLOSE_ACCEPTED as isize);
                    } else {
                        SETUP_CLOSE_BLOCKED
                    };
                    Some(LRESULT(status as isize))
                } else {
                    (*app).handle_message(msg, wparam, lparam)
                };
                while !PENDING_QUIT.get() {
                    let events = PENDING_DRAIN.replace(false);
                    let urgent = PENDING_URGENT.replace(false);
                    let access = PENDING_ACCESS.replace(false);
                    let shape = PENDING_SHAPE.take();
                    let alt_tab = PENDING_ALT_TAB.with(|q| q.borrow_mut().pop_front());
                    if !events && !access && shape.is_none() && alt_tab.is_none() { break; }
                    if let Some((wp, lp)) = alt_tab {
                        (*app).handle_message(crate::events::WM_APP_ALT_TAB, WPARAM(wp), LPARAM(lp));
                    }
                    if let Some(seq) = shape {
                        (*app).handle_message(crate::events::WM_APP_ANIM_DONE, WPARAM(seq), LPARAM(0));
                    }
                    if events {
                        (*app).handle_message(WM_APP_EVENT, WPARAM(usize::from(urgent)), LPARAM(0));
                    }
                    if access {
                        (*app).handle_message(notch_access::ACT, WPARAM(0), LPARAM(0));
                    }
                }
                BUSY.set(false);
                if PENDING_FOREGROUND.replace(false) && !PENDING_QUIT.get() {
                    super::foreground::repost();
                }
                if PENDING_QUIT.replace(false) {
                    let _ = DestroyWindow(hwnd);
                    return handled.unwrap_or_default();
                }
                if let Some(r) = handled {
                    return r;
                }
            }
        }
        // Alt+F4 in the search field closes the island, never the app.
        if msg == WM_CLOSE {
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

/// Occupied screen-space rectangle in coordinates relative to the native overlay.
pub(crate) fn relative_target(target: crate::layout::RectI, frame: crate::layout::RectI) -> crate::layout::RectI {
    crate::layout::RectI { left: target.left - frame.left, top: target.top - frame.top, right: target.right - frame.left, bottom: target.bottom - frame.top }
}

/// Resting click targets use Windows' own region. The otherwise-expanded
/// animation canvas cannot cover another app. Windows owns a successfully
/// attached HRGN; never free it or memoize a rejected request.
#[derive(Default)]
pub(crate) struct RestRegion(Option<crate::layout::RectI>, #[cfg(test)] pub(crate) bool);

impl RestRegion {
    pub fn bounded(&self) -> bool { self.0.is_some() }
    pub fn apply(&mut self, hwnd: HWND, target: Option<crate::layout::RectI>) -> Result<()> {
        use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, SetWindowRgn};
        if target == self.0 { return Ok(()); }
        #[cfg(test)]
        if target.is_none() && std::mem::take(&mut self.1) {
            return Err(windows::Win32::Foundation::E_FAIL.into());
        }
        let handle = if let Some(r) = target {
            let h = unsafe { CreateRectRgn(r.left, r.top, r.right, r.bottom) };
            if h.is_invalid() { return Err(windows::core::Error::from_thread()); }
            Some(h)
        } else { None };
        if unsafe { SetWindowRgn(hwnd, handle, true) } == 0 {
            let err = windows::core::Error::from_thread();
            if let Some(h) = handle { unsafe { let _ = DeleteObject(h.into()); } }
            return Err(err);
        }
        self.0 = target;
        Ok(())
    }
}

/// Lets mouse input pass through the window to whatever is underneath
/// (closed island) or catches it again (open island).
pub fn set_click_through(hwnd: HWND, on: bool) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let t = WS_EX_TRANSPARENT.0 as isize;
        let new = if on { ex | t } else { ex & !t };
        if new != ex {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_deadline_rejects_abandoned_far_future_and_expired_requests() {
        assert!(setup_deadline_live(4_100, 100));
        assert!(!setup_deadline_live(100, 100));
        assert!(!setup_deadline_live(99, 100));
        assert!(!setup_deadline_live(5_101, 100));
        assert!(setup_deadline_live(1, usize::MAX));
        assert_ne!(WM_APP_SETUP_CLOSE_REQUEST, WM_APP_QUIT);
    }

    #[test]
    fn an_uninstall_closes_the_app_but_signing_out_does_not() {
        let closed = |msg, w, l| is_being_closed(msg, WPARAM(w), LPARAM(l));
        assert!(closed(WM_ENDSESSION, 1, 1));
        // Signing out, and an uninstall that was called off.
        assert!(!closed(WM_ENDSESSION, 1, 0x8000_0000));
        assert!(!closed(WM_ENDSESSION, 0, 1));
        assert!(!closed(WM_CLOSE, 1, 1));
    }
}
