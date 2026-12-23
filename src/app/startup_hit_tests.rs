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
    let click_at = |screen: POINT| {
        use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, GetWindowRgn, PtInRegion, ScreenToClient};
        let win = find(screen);
        assert_eq!(win, hwnd, "only the genuine app-selected test HWND receives the press");
        let mut client = screen;
        unsafe {
            assert!(ScreenToClient(win, &mut client).as_bool());
            let region = CreateRectRgn(0, 0, 0, 0);
            assert!(!region.is_invalid());
            let kind = GetWindowRgn(win, region);
            let inside_os_region = kind.0 > 1 && PtInRegion(region, client.x, client.y).as_bool();
            let _ = DeleteObject(region.into());
            assert!(inside_os_region, "same exact point must be inside the actual Windows region");
        }
        let lp = LPARAM((((client.y as i16 as u16 as usize)<<16) | (client.x as i16 as u16 as usize)) as isize);
        assert_eq!((lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32), (client.x, client.y));
        unsafe {
            SendMessageW(win, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(lp));
            SendMessageW(win, WM_LBUTTONUP, Some(WPARAM(0)), Some(lp));
        }
    };
    click_at(inside);
    assert_eq!(opened.get(),1,"first physical target's native down must open exactly once");
    eprintln!("real first hit: background outside, overlay inside; 1 activation, 0 cursor polls, 0 leave/re-entry events");
    // Mirror a genuine auto-close after the cursor left. The private desktop
    // has no real pointer; the app's normal native timer evaluates it outside.
    unsafe { SendMessageW(hwnd, WM_TIMER, Some(WPARAM(TIMER_COLLAPSE)), Some(LPARAM(0))); }
    let core = POINT { x: inside.x, y: target.top+2 };
    // This upper middle is painted in both open and closed shapes; outside
    // is blank in the closed view. Withhold the compositor callback and poll.
    let transient = find(core);
    eprintln!("first click DURING close: inside={transient:?}, background={bg:?}, owner={hwnd:?}");
    assert_eq!(transient, hwnd, "the original HWND owns the real first click during close; no extra input window");
    assert_eq!(find(outside), bg, "unused former expanded canvas still belongs to its app");
    click_at(core);
    assert_eq!(opened.get(),2,"first click on returning to the visibly shared notch core must re-open exactly once");
    // Rapid close/reopen while stale content and completion messages from the
    // previous generation are still queued. No mouse poll or enter is supplied.
    for expected in 3..=22 {
        unsafe {
            SendMessageW(hwnd, WM_TIMER, Some(WPARAM(TIMER_COLLAPSE)), Some(LPARAM(0)));
            SendMessageW(hwnd, WM_APP_ANIM_DONE, Some(WPARAM(1)), Some(LPARAM(0)));
            SendMessageW(hwnd, WM_TIMER, Some(WPARAM(TIMER_CONTENT)), Some(LPARAM(0)));
        }
        assert_eq!(find(outside), bg);
        click_at(core);
        assert_eq!(opened.get(),expected);
    }
    // The normal completion may fail to arrive for an open spring. Its own
    // native poll eventually snaps it; a stale generation cannot undo a reopen.
    let read = || unsafe { &*(windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd,windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA) as *const App) };
    if let Some((token, deadline)) = read().shape_recovery {
        unsafe { SendMessageW(hwnd,WM_APP_ANIM_DONE,Some(WPARAM(token.wrapping_sub(1))),Some(LPARAM(0))); }
        assert_eq!(read().shape_recovery.map(|p|p.0), Some(token));
        std::thread::sleep(std::time::Duration::from_millis(deadline.saturating_sub(App::now_ms())+5));
        unsafe { SendMessageW(hwnd,WM_TIMER,Some(WPARAM(TIMER_POLL)),Some(LPARAM(0))); }
        assert!(read().shape_at_rest && read().shape_recovery.is_none());
        assert_eq!(read().size,SizeClass::Expanded);
        eprintln!("omitted current completion recovered after real watchdog duration; obsolete generation did not settle the newer spring");
    }
    eprintln!("20 rapid close/first-click reopen cycles; stale callback and content timer do not disarm notch or steal background");
    unsafe { DestroyWindow(hwnd).unwrap(); DestroyWindow(bg).unwrap(); }
}

mod notes_dock;
mod todo_notch;

mod todo_dock;
