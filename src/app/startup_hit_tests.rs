//! Genuine Windows hit routing on a private, non-input desktop; no system input injection.
use super::*;
use std::{cell::Cell, ffi::c_void, rc::Rc};
use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, IsWindowVisible, SendMessageW, WindowFromPoint, HWND_NOTOPMOST, SWP_SHOWWINDOW};

#[link(name = "user32")]
unsafe extern "system" {
    fn GetThreadDesktop(id: u32) -> *mut c_void;
    fn OpenInputDesktop(flags: u32, inherit: i32, access: u32) -> *mut c_void;
    fn CloseDesktop(h: *mut c_void) -> i32;
    fn GetUserObjectInformationW(h: *mut c_void, index: i32, data: *mut c_void, len: u32, needed: *mut u32) -> i32;
}

fn desktop_name(h: *mut c_void) -> String {
    assert!(!h.is_null());
    let mut name = [0u16;128];
    let mut n = 0;
    assert_ne!(unsafe { GetUserObjectInformationW(h, 2, name.as_mut_ptr().cast(), std::mem::size_of_val(&name) as u32, &mut n) }, 0);
    String::from_utf16_lossy(&name[..name.iter().position(|c| *c == 0).unwrap_or(name.len())])
}

struct Probe(Rc<Cell<u32>>);
impl Panel for Probe {
    fn id(&self) -> PanelId { PanelId::Notes }
    fn on_open(&mut self, _: &mut Ctx) { self.0.set(self.0.get()+1); }
    fn on_close(&mut self, _: &mut Ctx) {}
    fn draw(&mut self, _: &mut Painter, _: RectF, _: &mut Vec<HitRegion>) {}
    fn on_action(&mut self, _: &Action, _: &mut Ctx) -> bool { false }
    fn on_event(&mut self, _: &AppEvent, _: &mut Ctx) -> bool { false }
}

#[test]
#[ignore = "requires verified isolated non-input QA desktop; tests native target then routes only to owned HWND"]
fn first_click_activates_attached_notch_before_any_cursor_poll() {
    let expected = std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("isolated desktop required");
    assert!(expected.starts_with("DotDeskmateQa-Notes-"));
    let ours = unsafe { GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId()) };
    let input = unsafe { OpenInputDesktop(0, 0, 1) };
    assert_eq!(desktop_name(ours), expected);
    assert_ne!(desktop_name(input), expected);
    unsafe { CloseDesktop(input); }
    let _queue = crate::ui_thread().unwrap();
    let bg = overlay::create().unwrap();
    let hwnd = overlay::create().unwrap();
    let (tx, rx) = EventSender::new(hwnd);
    let (mut cfg, _) = ConfigHolder::startup(Ok(String::new()));
    cfg.current.general.show_tray_icon = false;
    cfg.current.panels = vec!["notes".into()];
    cfg.current.island.open_on = OpenOn::Click;
    let mut app = App::hidden(cfg, tx, rx).unwrap(); // deliberately no taskbar, hotkey, clipboard, update or config watcher
    let opened = Rc::new(Cell::new(0));
    app.panels = vec![Box::new(Probe(opened.clone()))];
    app.resize_content().unwrap();
    overlay::set_click_through(hwnd, true);
    app.place(SizeClass::Collapsed, false).unwrap();
    app.redraw();
    let (frame, target) = (app.window_rect, app.target_rect);
    // Force Windows' region-clear rejection before the first show. No animation,
    // panel open or expensive work may consume/blank the previous target.
    app.rest_region.apply(hwnd, Some(overlay::relative_target(target,frame))).unwrap();
    app.rest_region.1 = true;
    app.expand();
    assert!(app.content_shown && app.rest_region.bounded());
    assert_eq!(app.size, SizeClass::Collapsed);
    assert_eq!(opened.get(), 0);
    assert!(!app.rest_region.1, "injected failure was really consumed");
    // The startup half is a fresh-control test: release the fault-test mask
    // so PRESENT, not this fixture, must install the first native hit target.
    app.rest_region.apply(hwnd, None).unwrap();
    assert!(!app.rest_region.bounded());
    let inside = POINT { x: target.left+target.width()/2, y: target.top+target.height()/2 };
    let outside = POINT { x: frame.left+1, y: frame.bottom-1 };
    assert!(frame.contains(outside.x,outside.y) && !target.contains(outside.x, outside.y));
    // Model an ordinary underlying app (not a later, competing always-on-top window).
    unsafe { SetWindowPos(bg, Some(HWND_NOTOPMOST), frame.left, frame.top, frame.width(), frame.height(), SWP_NOACTIVATE|SWP_SHOWWINDOW) }.unwrap();
    assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
    let find = |pt| unsafe { WindowFromPoint(pt) };
    assert_eq!(find(inside), bg, "background sentinel must really participate in this desktop's native hit testing");
    overlay::attach(hwnd, Box::new(app));
    assert!(unsafe { IsWindowVisible(hwnd) }.as_bool());
    // No cursor movement, dwell, GetMessage or timer between first show and first press.
    assert_eq!(find(outside), bg, "the blank animation canvas must not steal a neighbor's click");
    let first = find(inside);
    eprintln!("frame={frame:?} target={target:?} bg={bg:?} ours={hwnd:?} inside={first:?} exstyle={:x}",unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd,windows::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE) });
    assert_eq!(first, hwnd, "freshly attached notch must win native hit testing on first entry");
    // WindowFromPoint, not the test, chose the recipient; only after validating
    // the handle do we inject the mouse message into this disposable window.
    let lp = LPARAM((((inside.y-frame.top) as u16 as usize)<<16 | (inside.x-frame.left) as u16 as usize) as isize);
    unsafe {
        SendMessageW(first, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(lp));
        SendMessageW(first, WM_LBUTTONUP, Some(WPARAM(0)), Some(lp));
    }
    assert_eq!(opened.get(),1,"first physical target's native down must open exactly once");
    eprintln!("real first hit: background outside, overlay inside; 1 activation, 0 cursor polls, 0 leave/re-entry events");
    unsafe { DestroyWindow(hwnd).unwrap(); DestroyWindow(bg).unwrap(); }
}
