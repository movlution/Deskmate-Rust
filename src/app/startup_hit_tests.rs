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
    unsafe {
        let a = &mut *(windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd,windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA) as *mut App);
        a.schedule_collapse();
        a.collapse_due = App::now_ms();
        SendMessageW(hwnd, WM_TIMER, Some(WPARAM(TIMER_COLLAPSE)), Some(LPARAM(0)));
    }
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
            let a = &mut *(windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd,windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA) as *mut App);
            a.schedule_collapse();
            a.collapse_due = App::now_ms();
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

/// Initial status after an update or source notification uses the real
/// click-mode popup target before any pointer poll. A rejected region clear
/// is retried as one semantic click, not replayed input. The background FIFO
/// must remain deferred to an input-priority timer during its startup burst.
#[test]
#[ignore = "requires verified private, non-input desktop"]
fn first_popup_click_retries_and_opens_before_startup_backlog_without_polling() {
    use windows::Win32::UI::WindowsAndMessaging as win;
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use crate::app::watching::QA_POLL_SAMPLE;
    let expected = std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("isolated desktop");
    assert!(expected.starts_with("DotDeskmateQa-Notes-"));
    let input = unsafe { OpenInputDesktop(0, 0, 1) };
    assert_ne!(desktop_name(input), expected);
    assert_eq!(desktop_name(unsafe { GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId()) }), expected);
    unsafe { CloseDesktop(input); }
    let _queue = crate::ui_thread().unwrap();
    let bg = overlay::create().unwrap();
    let hwnd = overlay::create().unwrap();
    let (tx, rx) = EventSender::new(hwnd);
    let (mut cfg, _) = ConfigHolder::startup(Ok(String::new()));
    cfg.current.general.show_tray_icon = false;
    cfg.current.panels = vec!["notes".into()];
    cfg.current.island.open_on = OpenOn::Click;
    cfg.current.island.collapsed_w = 154.0;
    cfg.current.island.collapsed_h = 19.0;
    cfg.current.island.top_offset = 7.0;
    cfg.current.island.dodge = Dodge::Off;
    let mut app = App::hidden(cfg, tx.clone(), rx).unwrap();
    let opened = Rc::new(Cell::new(0));
    let handled = Rc::new(Cell::new(0));
    struct QueueProbe(Rc<Cell<u32>>, Rc<Cell<u32>>);
    impl Panel for QueueProbe {
        fn id(&self) -> PanelId { PanelId::Notes }
        fn on_open(&mut self, _: &mut Ctx) { self.0.set(self.0.get()+1); }
        fn on_close(&mut self, _: &mut Ctx) {}
        fn draw(&mut self, _: &mut Painter, _: RectF, _: &mut Vec<HitRegion>) {}
        fn on_action(&mut self, _: &Action, _: &mut Ctx) -> bool { false }
        fn on_event(&mut self, e: &AppEvent, _: &mut Ctx) -> bool {
            if matches!(e, AppEvent::ClipboardChanged) { self.1.set(self.1.get()+1); }
            false
        }
    }
    app.panels = vec![Box::new(QueueProbe(opened.clone(), handled.clone()))];
    app.resize_content().unwrap();
    app.place(app.rest_size(), false).unwrap();
    app.redraw();
    app.push_popup(PopupKind::Note { glyph: 'i', title: "Update".into(), detail: "Private startup".into() });
    assert_eq!(app.size, SizeClass::Popup);
    assert!(app.shape_at_rest);
    let frame=app.window_rect;
    let target=app.target_rect;
    let outside=POINT{x:frame.left+1,y:frame.bottom-1};
    assert!(!target.contains(outside.x,outside.y));
    let center=POINT{x:target.left+target.width()/2,y:target.top+target.height()/2};
    unsafe { SetWindowPos(bg,Some(HWND_NOTOPMOST),frame.left,frame.top,frame.width(),frame.height(),SWP_NOACTIVATE|SWP_SHOWWINDOW).unwrap(); }
    for _ in 0..256 { tx.send(AppEvent::ClipboardChanged); }
    // A startup native loop may consume a foreground event with no attached
    // App. No real WinEvent hook is created for the private desktop test.
    assert!(foreground::qa_post(hwnd));
    unsafe {SendMessageW(hwnd,WM_APP_FOREGROUND,Some(WPARAM(0)),Some(LPARAM(0)));}
    assert!(!foreground::qa_pending(), "pre-attach receipt clears the coalescer");
    overlay::attach(hwnd,Box::new(app));
    assert!(foreground::qa_pending(), "PRESENT requests fresh foreground state");
    let ptr=|| unsafe { win::GetWindowLongPtrW(hwnd,win::GWLP_USERDATA) as *mut App };
    let find=|p:POINT|unsafe{WindowFromPoint(p)};
    assert!(unsafe{(*ptr()).rest_region.bounded()});
    assert_eq!(find(outside),bg);
    assert_eq!(find(center),hwnd,"visible startup popup must own first click");
    // A previously posted startup wake cannot jump ahead of the first input.
    unsafe { SendMessageW(hwnd, WM_APP_EVENT, Some(WPARAM(0)), Some(LPARAM(0))); }
    assert_eq!(handled.get(),0);
    assert!(unsafe { (*ptr()).event_retry_armed });
    let click=|p:POINT| {
        assert_eq!(find(p),hwnd);
        let mut client=p;
        unsafe {assert!(ScreenToClient(hwnd,&mut client).as_bool());}
        let lp=LPARAM((((client.y as i16 as u16 as usize)<<16)|(client.x as i16 as u16 as usize)) as isize);
        unsafe{SendMessageW(hwnd,WM_LBUTTONDOWN,Some(WPARAM(1)),Some(lp));SendMessageW(hwnd,WM_LBUTTONUP,Some(WPARAM(0)),Some(lp));}
    };
    unsafe { (*ptr()).rest_region.1=true; }
    let began=std::time::Instant::now();
    click(center);
    assert_eq!(opened.get(),0);
    assert!(unsafe{(*ptr()).pending_click_open.is_some()});
    assert_eq!(find(center),hwnd);
    let mut m=win::MSG::default();
    while opened.get()==0 {
        for _ in 0..64 {unsafe{
            if !win::PeekMessageW(&mut m,None,0,0,win::PM_REMOVE).as_bool(){break}
            if m.message != win::WM_QUIT {win::DispatchMessageW(&m);}
        }}
        assert!(began.elapsed()<std::time::Duration::from_millis(500),"valid click must retry promptly through real timer");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(opened.get(),1);
    assert!(handled.get()<256,"open should not wait for all background messages");
    assert!(unsafe{(*ptr()).pending_click_open.is_none()});
    eprintln!("startup popup first-click retry opened once in {:?}; {} of 256 queued events processed",began.elapsed(),handled.get());
    assert!(!foreground::qa_pending(), "deferred foreground message was dispatched");
    assert!(foreground::qa_post(hwnd), "next foreground change remains deliverable");
    unsafe {SendMessageW(hwnd,WM_APP_FOREGROUND,Some(WPARAM(0)),Some(LPARAM(0)));}
    assert!(!foreground::qa_pending());
    foreground::stop();

    // Close explicitly, then a level notification must remain clickable even
    // after a poll samples the underlying application, no further entry event.
    unsafe {
        let a=&mut *ptr();
        a.collapse();
        a.popups.push(PopupKind::Caps(true),App::now_ms(),2000);
        a.show_current_popup();
    }
    let level=unsafe{(*ptr()).target_rect};
    let level_center=POINT{x:level.left+level.width()/2,y:level.top+level.height()/2};
    assert!(unsafe{(*ptr()).rest_region.bounded()});
    QA_POLL_SAMPLE.set(Some((hwnd.0 as isize,outside.x,outside.y)));
    unsafe{SendMessageW(hwnd,WM_TIMER,Some(WPARAM(TIMER_POLL)),Some(LPARAM(0))); }
    QA_POLL_SAMPLE.set(None);
    assert_eq!(find(outside),bg);
    assert_eq!(find(level_center),hwnd);
    click(level_center);
    assert_eq!(opened.get(),2);
    // A collapse timer queued from the previous gesture must not close this one.
    unsafe {SendMessageW(hwnd,WM_TIMER,Some(WPARAM(TIMER_COLLAPSE)),Some(LPARAM(0)));}
    assert_eq!(unsafe{(*ptr()).size},SizeClass::Expanded);
    assert_eq!(opened.get(),2);
    // Even after rearming a genuinely new close, the old queued message
    // must not consume its new deadline.
    unsafe {
        let a=&mut *ptr();
        a.schedule_collapse();
        a.collapse_due=App::now_ms()+350;
        SendMessageW(hwnd,WM_TIMER,Some(WPARAM(TIMER_COLLAPSE)),Some(LPARAM(0)));
    }
    assert_eq!(unsafe{(*ptr()).size},SizeClass::Expanded);
    assert!(unsafe{(*ptr()).collapse_pending});
    eprintln!("level-popup first click after outside poll; stale collapse cannot close a new open or consume a new deadline");
    unsafe {DestroyWindow(hwnd).unwrap();DestroyWindow(bg).unwrap();}
}

mod notes_dock;
mod todo_notch;

mod todo_dock;

mod detached_parity;

mod tools_notch;


#[test]
#[ignore = "private non-input desktop; checks real native notification popup click without activating any real app"]
fn owned_notification_popup_targets_exact_card_not_reused_id() {
    use windows::Win32::UI::WindowsAndMessaging as win;
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    let expected = std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("private desktop required");
    assert!(expected.starts_with("DotDeskmateQa-Notes-"));
    let ours = unsafe { GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId()) };
    let input = unsafe { OpenInputDesktop(0, 0, 1) };
    assert_eq!(desktop_name(ours),expected);
    assert_ne!(desktop_name(input),expected);
    unsafe { CloseDesktop(input); }
    let _queue = crate::ui_thread().unwrap();
    let hwnd = overlay::create().unwrap();
    let bg = overlay::create().unwrap();
    let (tx,rx)=EventSender::new(hwnd);
    let (mut cfg,_) = ConfigHolder::startup(Ok("panels = [\"notes\"]\npanels_version = 1".into()));
    cfg.current.general.show_tray_icon=false;
    cfg.current.general.updates=false;
    cfg.current.taskbar.enabled=false;
    cfg.current.island.open_on=OpenOn::Click;
    cfg.current.island.dodge=Dodge::Off;
    let mut a=App::hidden(cfg,tx,rx).unwrap();
    a.panels=vec![Box::new(Probe(Rc::new(Cell::new(0))))];
    a.resize_content().unwrap();
    a.place(SizeClass::Collapsed,false).unwrap();
    a.redraw();
    let card=|body: &str| PopupKind::Notification {id:42, at_ms:10, aumid:"QA.Chat".into(), app:"QA Chat".into(),title:"Same title".into(),body:body.into()};
    a.push_popup(card("chat A"));
    assert_eq!(a.size,SizeClass::Popup);
    let (frame,r)=(a.window_rect,a.target_rect);
    unsafe { SetWindowPos(bg,Some(HWND_NOTOPMOST),frame.left,frame.top,frame.width(),frame.height(),SWP_NOACTIVATE|SWP_SHOWWINDOW).unwrap(); }
    overlay::attach(hwnd,Box::new(a));
    let ptr=|| unsafe {win::GetWindowLongPtrW(hwnd,win::GWLP_USERDATA) as *mut App};
    let point=POINT{x:r.left+r.width()/2,y:r.top+r.height()/2};
    assert_eq!(unsafe{ WindowFromPoint(point) },hwnd);
    let mut client=point;
    unsafe{assert!(ScreenToClient(hwnd,&mut client).as_bool());}
    let lp=LPARAM((((client.y as i16 as u16 as usize)<<16)|(client.x as i16 as u16 as usize)) as isize);
    crate::notifications::activate::qa_begin();
    unsafe{
        SendMessageW(hwnd,WM_LBUTTONDOWN,Some(WPARAM(1)),Some(lp));
        let a=&mut *ptr();
        assert!(a.click_press.is_some());
        a.popups.clear();
        a.popups.push(card("chat B"),App::now_ms(),3000);
        a.show_current_popup();
        SendMessageW(hwnd,WM_LBUTTONUP,Some(WPARAM(0)),Some(lp));
    }
    assert!(crate::notifications::activate::qa_end().is_empty(), "old press cannot activate the replacement");
    crate::notifications::activate::qa_begin();
    assert_eq!(unsafe{WindowFromPoint(point)},hwnd);
    unsafe{
        SendMessageW(hwnd,WM_LBUTTONDOWN,Some(WPARAM(1)),Some(lp));
        SendMessageW(hwnd,WM_LBUTTONUP,Some(WPARAM(0)),Some(lp));
    }
    let opened=crate::notifications::activate::qa_end();
    assert_eq!(opened.len(),1);
    assert_eq!(opened[0].body,"chat B");
    assert_eq!(opened[0].id,42);
    assert_eq!(opened[0].at_ms,10);
    eprintln!("native popup: stale press rejected; fresh click dispatched exact replacement once; no real notifications touched");
    unsafe{DestroyWindow(hwnd).unwrap();DestroyWindow(bg).unwrap();}
}


/// A real presentation is already present when the first Notch frame is
/// published, then exits/re-enters on the same HWND without any WinEvent.
/// Pump only real TIMER_POLL messages targeting our owned Notch, never a
/// global event or injected input, so the watchdog cannot borrow hook credit.
#[test]
#[ignore = "requires verified isolated non-input desktop"]
fn owned_notch_yields_at_present_and_recovers_without_foreground_events() {
    use windows::Win32::UI::WindowsAndMessaging as win;
    let expected = std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("isolated desktop required");
    assert!(expected.starts_with("DotDeskmateQa-Notes-"));
    let ours = unsafe { GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId()) };
    let input = unsafe { OpenInputDesktop(0, 0, 1) };
    assert_eq!(desktop_name(ours), expected);
    assert_ne!(desktop_name(input), expected);
    unsafe { CloseDesktop(input); }
    let _queue = crate::ui_thread().unwrap();
    let hwnd = overlay::create().unwrap();
    let (tx,rx) = EventSender::new(hwnd);
    let (mut cfg,_) = ConfigHolder::startup(Ok(String::new()));
    cfg.current.general.show_tray_icon=false;
    cfg.current.general.follow=FollowMode::Primary;
    cfg.current.island.hide_in_fullscreen=true;
    cfg.current.island.dodge=Dodge::Off;
    cfg.current.island.open_on=OpenOn::Click;
    cfg.current.panels=vec!["notes".into()];
    let mut app=App::hidden(cfg,tx,rx).unwrap();
    app.panels=vec![Box::new(Probe(Rc::new(Cell::new(0))))];
    app.resize_content().unwrap();
    app.place(SizeClass::Collapsed,false).unwrap();
    app.redraw();
    let screen=app.monitor.rect;
    let name=windows::core::w!("DotQaNativePresentationNotch");
    let instance=unsafe{windows::Win32::System::LibraryLoader::GetModuleHandleW(None)}.unwrap();
    unsafe extern "system" fn proc(hwnd:HWND,msg:u32,w:WPARAM,l:LPARAM)->LRESULT {
        if msg==win::WM_NCHITTEST {return LRESULT(win::HTCLIENT as isize);}
        unsafe {win::DefWindowProcW(hwnd,msg,w,l)}
    }
    let class=win::WNDCLASSEXW{cbSize:std::mem::size_of::<win::WNDCLASSEXW>() as u32,lpfnWndProc:Some(proc),hInstance:instance.into(),lpszClassName:name,..Default::default()};
    assert_ne!(unsafe{win::RegisterClassExW(&class)},0);
    let bg=unsafe{win::CreateWindowExW(win::WS_EX_APPWINDOW,name,windows::core::w!("Private presentation"),
        win::WS_POPUP,screen.left,screen.top,screen.width(),screen.height(),None,None,Some(instance.into()),None)}.unwrap();
    let place=|r:RectI|unsafe{win::SetWindowPos(bg,Some(win::HWND_TOP),r.left,r.top,r.width(),r.height(),win::SWP_SHOWWINDOW|win::SWP_NOACTIVATE).unwrap()};
    place(screen);
    assert_eq!(app.compute_presence(),Presence::Hidden,"fixture must supply real presentation");
    assert_eq!(app.presence,Presence::Normal,"initial cached state intentionally predates presentation");
    overlay::attach(hwnd, Box::new(app));
    let read=||unsafe{&*(win::GetWindowLongPtrW(hwnd,win::GWLP_USERDATA) as *const App)};
    let visible=||unsafe{IsWindowVisible(hwnd)}.as_bool();
    let point=||{ let r=read().target_rect;POINT{x:r.left+r.width()/2,y:r.top+r.height()/2} };
    assert!(!visible() && !read().rest_region.bounded(),"PRESENT must never expose a stale clickable frame");
    assert_eq!(unsafe{WindowFromPoint(point())},bg);
    let normal=RectI{left:screen.left+24,top:screen.top+90,right:screen.left+344,bottom:screen.top+330};
    let wait_for=|want:bool|{
        let deadline=std::time::Instant::now()+std::time::Duration::from_secs(4);
        while visible()!=want && std::time::Instant::now()<deadline {
            let mut msg=win::MSG::default();
            if unsafe{win::PeekMessageW(&mut msg,Some(hwnd),WM_TIMER,WM_TIMER,win::PM_REMOVE)}.as_bool() && msg.wParam.0==TIMER_POLL {
                unsafe{win::DispatchMessageW(&msg);}
            }
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        assert_eq!(visible(),want,"real Notch health timer must follow silent presentation changes");
    };
    place(normal); wait_for(true);
    assert_eq!(read().polling_ms,Some(POLL_MS));
    assert_eq!(unsafe{WindowFromPoint(point())},hwnd);
    place(screen); wait_for(false);
    assert_eq!(read().polling_ms,Some(TOP_CHECK_MS as u32));
    unsafe{SendMessageW(hwnd,WM_TIMER,Some(WPARAM(TIMER_POPUP)),Some(LPARAM(0)));}
    assert!(!visible()); assert_eq!(unsafe{WindowFromPoint(point())},bg);
    place(normal); wait_for(true);
    assert_eq!(unsafe{WindowFromPoint(point())},hwnd);
    unsafe{DestroyWindow(hwnd).unwrap();DestroyWindow(bg).unwrap();}
}

mod setup_close;

/// Private real Notch compositor pace. A scoped synthetic config reload
/// changes only the per-App settings and the shared pace hook; no registry,
/// global Windows motion preference, shell/taskbar or live data writes.
#[test]
#[ignore="private non-input desktop, actual Notch animation completion and reversal"]
fn owned_notch_motion_paces_live_change_and_reversal(){
    use crate::config::BarSpeed;
    use std::time::{Duration,Instant};
    use windows::Win32::UI::WindowsAndMessaging as win;
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    let expected=std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("private guard");
    assert!(expected.starts_with("DotDeskmateQa-Notes-"));
    let ours=unsafe{GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId())};
    let input=unsafe{OpenInputDesktop(0,0,1)};let original=desktop_name(input);
    assert_eq!(desktop_name(ours),expected);assert_ne!(original,expected);unsafe{CloseDesktop(input);}
    let _queue=crate::ui_thread().unwrap();
    assert!(windows_animates(),"native paced motion requires the host's existing animation preference enabled; fixture never changes it");
    let bg=overlay::create().unwrap();let hwnd=overlay::create().unwrap();
    struct Owned(HWND,HWND);impl Drop for Owned{fn drop(&mut self){unsafe{let _=DestroyWindow(self.0);let _=DestroyWindow(self.1);}}}
    let _owned=Owned(hwnd,bg);
    let(tx,rx)=EventSender::new(hwnd);
    let config=|speed:&str|format!("theme = \"balatro\"\npanels = [\"notes\"]\npanels_version = 1\n[general]\nshow_tray_icon = false\nstart_with_windows = false\nupdates = false\n[island]\nopen_on = \"click\"\nidle = \"pill\"\ndodge = \"off\"\n[taskbar]\nenabled = false\nspeed = \"{}\"",speed);
    let(cfg,err)=ConfigHolder::startup(Ok(config("normal")));assert!(err.is_none());
    let mut app=App::hidden(cfg,tx,rx).unwrap();
    let opened=Rc::new(Cell::new(0));app.panels=vec![Box::new(Probe(opened.clone()))];
    app.resize_content().unwrap();
    let rest=app.rest_size();assert_eq!(rest,SizeClass::Collapsed,"fixture explicitly uses empty idle pill");
    app.place(rest,false).unwrap();app.redraw();
    // Arcade chrome is an explicit Notch opt-in on the actual App visual.
    // Request the reduced-motion acknowledgement variant without touching
    // Windows' setting and prove the owned visual's endpoint cleanup.
    assert!(app.cfg.current.notch_arcade_ace());
    assert!(app.visual.arcade_notch_active());
    assert!(!app.visual.arcade_notch_ack_visible());
    let body=app.body_rect();
    let mark=RectF{x:body.x+body.w*0.5-8.0,y:body.y+4.0,w:16.0,h:10.0};
    let ink=app.cfg.current.notch_content_theme().accent;
    app.visual.notch_ack(mark,ink,false).unwrap();
    assert!(app.visual.arcade_notch_ack_visible());
    app.visual.clear_notch_ack().unwrap();
    assert!(!app.visual.arcade_notch_ack_visible());
    // Exact production config-boundary retirement, without reading/writing
    // settings or touching global Windows preferences. A captured stale
    // DIP rectangle and accepted-click/reward receipt may not cross it;
    // keyboard focus and the current compact model remain owned.
    let action=Action::SelectTab(PanelId::Notes);
    app.dragging=Some((mark,action.clone()));
    app.click_press=Some(action.clone());
    app.pending_click_open=Some((App::now_ms()+100,1));
    app.key_focus=Some(action.clone());
    app.popups.push(PopupKind::Timer{secs:30},App::now_ms(),1000);
    let receipt=app.popups.generation().unwrap();
    app.visual.notch_ack(mark,ink,false).unwrap();
    app.retire_notch_visual_boundary();
    assert!(app.dragging.is_none()&&app.click_press.is_none()&&app.pending_click_open.is_none());
    assert_eq!(app.key_focus,Some(action));
    assert!(!app.visual.arcade_notch_ack_visible()&&!app.popups.take_celebration(receipt));
    assert_eq!(app.size,rest);
    assert_eq!(opened.get(),0);
    app.key_focus=None;
    app.popups.clear();
    let frame=app.window_rect;let target=app.target_rect;
    unsafe{SetWindowPos(bg,Some(HWND_NOTOPMOST),frame.left,frame.top,frame.width(),frame.height(),SWP_NOACTIVATE|SWP_SHOWWINDOW).unwrap();}
    overlay::attach(hwnd,Box::new(app));
    let read=||unsafe{&*(win::GetWindowLongPtrW(hwnd,win::GWLP_USERDATA) as *const App)};
    let mutate=|speed:&str|{
        // Same config acceptance and pace hook as production reload, but no
        // live config/auto-start side effects. Production reload places the
        // current shape non-animated; model that explicit safe snap here.
        overlay::qa_setup_with_busy(||{
            let a=unsafe{&mut *(win::GetWindowLongPtrW(hwnd,win::GWLP_USERDATA) as *mut App)};
            assert!(a.cfg.reload_file(Ok(config(speed))).unwrap());
            a.sync_motion_pace();
            a.place(a.size,false).unwrap();a.redraw();
        });
    };
    let core=POINT{x:target.left+target.width()/2,y:target.top+target.height()/2};
    let outside=POINT{x:frame.left+1,y:frame.bottom-1};
    let click=||{
        assert_eq!(unsafe{WindowFromPoint(core)},hwnd,"native closed notch hit");
        let mut p=core;assert!(unsafe{ScreenToClient(hwnd,&mut p)}.as_bool());
        let lp=LPARAM((((p.y as i16 as u16 as usize)<<16)|(p.x as i16 as u16 as usize)) as isize);
        unsafe{
            SendMessageW(hwnd,WM_LBUTTONDOWN,Some(WPARAM(1)),Some(lp));
            SendMessageW(hwnd,WM_LBUTTONUP,Some(WPARAM(0)),Some(lp));
        }
    };
    let poll_core=||{
        // Expanded Notch intentionally has no fixed native input region:
        // its real pointer poll controls click-through. An inactive private
        // desktop cannot read a physical cursor, so use the existing scoped
        // test coordinate for this one owned HWND, never SetCursorPos.
        use crate::app::watching::QA_POLL_SAMPLE;
        struct Reset;impl Drop for Reset{fn drop(&mut self){QA_POLL_SAMPLE.set(None);}}
        assert!(read().target_rect.contains(core.x,core.y));
        assert!(QA_POLL_SAMPLE.replace(Some((hwnd.0 as isize,core.x,core.y))).is_none());
        let _reset=Reset;
        unsafe{SendMessageW(hwnd,WM_TIMER,Some(WPARAM(TIMER_POLL)),Some(LPARAM(0)));}
        assert_eq!(unsafe{WindowFromPoint(core)},hwnd,"expanded actual poll target must own core hit");
    };
    let close=||{
        let a=unsafe{&mut *(win::GetWindowLongPtrW(hwnd,win::GWLP_USERDATA) as *mut App)};
        a.schedule_collapse();a.collapse_due=App::now_ms();
        unsafe{SendMessageW(hwnd,WM_TIMER,Some(WPARAM(TIMER_COLLAPSE)),Some(LPARAM(0)));}
        assert_eq!(read().size,read().rest_size(),"close must publish configured production rest shape");
        assert_eq!(read().size,rest);
        assert!(read().shape_at_rest&&read().shape_recovery.is_none(),"click-mode closed shape snaps");
        assert!(read().target_rect.contains(core.x,core.y),"same fixture idle pill must contain its original core");
        assert_eq!(unsafe{WindowFromPoint(core)},hwnd,"settled/restored actual closed hit");
        assert_eq!(unsafe{WindowFromPoint(outside)},bg);
    };
    // Observe the actual posted current-token compositor notification;
    // never fabricate completion or count watchdog snap as success.
    let collect=|token:usize,began:Instant|->u64{
        let mut delivered=false;let mut msg=win::MSG::default();
        loop{
            for _ in 0..96{
                if !unsafe{win::PeekMessageW(&mut msg,None,0,0,win::PM_REMOVE)}.as_bool(){break}
                if msg.hwnd==hwnd&&msg.message==WM_APP_ANIM_DONE&&msg.wParam.0==token{delivered=true;}
                if msg.hwnd==hwnd&&msg.message==win::WM_TIMER&&msg.wParam.0==TIMER_POLL{
                    // Actual periodic poll on our private desktop: supply
                    // the same verified on-core point only for this dispatch
                    // so a transient absent cursor can't schedule collapse.
                    use crate::app::watching::QA_POLL_SAMPLE;
                    struct Reset;impl Drop for Reset{fn drop(&mut self){QA_POLL_SAMPLE.set(None);}}
                    assert!(read().target_rect.contains(core.x,core.y));
                    assert!(QA_POLL_SAMPLE.replace(Some((hwnd.0 as isize,core.x,core.y))).is_none());
                    let _reset=Reset;
                    unsafe{win::DispatchMessageW(&msg);}
                }else if msg.message!=win::WM_QUIT{unsafe{win::DispatchMessageW(&msg);}}
            }
            if read().shape_at_rest{
                assert!(delivered,"shape settled without current native compositor notification");
                return began.elapsed().as_millis() as u64;
            }
            assert!(began.elapsed()<Duration::from_millis(1950),"native spring completion timed out before watchdog");
            std::thread::sleep(Duration::from_millis(3));
        }
    };
    let mut durations=Vec::new();
    for (name,speed,ms) in [("calm",BarSpeed::Calm,150i64),("normal",BarSpeed::Normal,100),("quick",BarSpeed::Quick,60)]{
        mutate(name);
        assert_eq!(read().cfg.current.taskbar.speed,speed);
        assert_eq!(read().visual.motion_ms(100),ms);
        assert_eq!(read().visual.motion_pace(),speed.pace());
        assert_eq!(unsafe{WindowFromPoint(outside)},bg);
        let prior=opened.get();let began=Instant::now();click();
        assert_eq!(opened.get(),prior+1);
        assert_eq!(read().size,SizeClass::Expanded);
        assert!(!read().shape_at_rest);
        let token=read().shape_recovery.expect("real expansion token").0;
        let final_rect=read().target_rect;
        poll_core();
        unsafe{SendMessageW(hwnd,WM_APP_ANIM_DONE,Some(WPARAM(token.wrapping_sub(1))),Some(LPARAM(0)));}
        assert_eq!(read().shape_recovery.map(|p|p.0),Some(token));
        std::thread::sleep(Duration::from_millis(15));
        assert_eq!(read().target_rect,final_rect);
        poll_core();
        let elapsed=collect(token,began);durations.push(elapsed);
        eprintln!("Notch actual {name} completion = {elapsed} ms, rest={:?}",read().rest_size());
        assert_eq!(read().target_rect,final_rect);assert!(read().shape_recovery.is_none());poll_core();
        close();
    }
    // Reverse a real in-flight spring. A stale current-token notification
    // from the prior expansion cannot settle the next expansion.
    mutate("calm");click();let obsolete=read().shape_recovery.unwrap().0;
    close();let began=Instant::now();click();let current=read().shape_recovery.unwrap().0;
    assert_ne!(obsolete,current);
    unsafe{
        SendMessageW(hwnd,WM_APP_ANIM_DONE,Some(WPARAM(obsolete)),Some(LPARAM(0)));
        SendMessageW(hwnd,WM_TIMER,Some(WPARAM(TIMER_CONTENT)),Some(LPARAM(0)));
    }
    assert_eq!(read().shape_recovery.map(|p|p.0),Some(current));
    let _=collect(current,began);close();
    // Live speed change follows the normal config snap behavior, leaving
    // no old shape generation. Next real expansion uses the new quick pace.
    click();let obsolete=read().shape_recovery.unwrap().0;
    mutate("quick");assert_eq!(read().visual.motion_ms(100),60);
    assert!(read().shape_at_rest&&read().shape_recovery.is_none());
    unsafe{SendMessageW(hwnd,WM_APP_ANIM_DONE,Some(WPARAM(obsolete)),Some(LPARAM(0)));}
    assert_eq!(read().size,SizeClass::Expanded);assert!(read().shape_at_rest);
    close();let began=Instant::now();click();let token=read().shape_recovery.unwrap().0;
    let quick=collect(token,began);close();
    // Exact speed multipliers are asserted above; for actual wall-clock ordering,
    // use the faster of the two independently observed Quick runs to avoid
    // declaring a scheduler delay an animation regression.
    assert!(durations[0]>durations[2].min(quick), "native spring Calm should outlast Quick: {durations:?}, quick-repeat={quick}");
    eprintln!("native Notch pace: Calm/Normal/Quick compositor completion ms={durations:?}, live Quick={quick}; exact first/core/closed-background hits; stale token/timer and config snap verified, OS motion untouched");
    let input=unsafe{OpenInputDesktop(0,0,1)};assert_eq!(desktop_name(input),original);unsafe{CloseDesktop(input);}
}





// Offscreen production content routes, with only synthetic data. The opaque
// theme backing is a representative surface: this is not a screenshot of
// the DWM backdrop/shoulders, nor a read of live apps or notifications.
#[cfg(test)]
mod arcade_notch_content_qa {
    use super::*;
    use crate::config::IconStyle;
    use crate::controls::{panel::ControlsPanel, tiles::{CtlAction, Slider}};
    use crate::notifications::panel::{NotifAction, NotifPanel};
    use crate::todo::panel::{TodoAction, TodoPanel};
    use crate::ui::painter::shot;

    struct Frame {
        name: &'static str,
        pixels: Vec<u8>,
        hits: Vec<HitRegion>,
    }

    fn frame(
        cfg: &Config, label: &str, dpi: f32, name: &'static str, size: SizeClass,
        draw: impl FnOnce(&mut Painter, RectF, &mut Vec<HitRegion>),
    ) -> Frame {
        let themed=cfg.notch_arcade_ace();
        let theme=cfg.notch_content_theme();
        let (w,h)=island_size_dip(&cfg.island,size);
        let sh=crate::layout::shoulder_snapped_dip(&cfg.island,size,dpi);
        // Same coordinate/shoulder rule as App::body_rect.
        let full=RectF{x:sh,y:0.0,w:w-2.0*sh,h};
        let file=format!("arcade-notch-{label}-{name}");
        let mut hits=vec![];
        let pixels=shot::themed_at(&file,w.round() as u32,h.round() as u32,dpi,&theme,|p|{
            assert!(!p.notch_arcade(),"the painter must not infer style from a theme");
            p.set_notch_arcade(themed);
            assert_eq!(p.notch_arcade(),themed);
            draw(p,full,&mut hits);
        });
        let (pw,ph)=((w*dpi).round() as usize,(h*dpi).round() as usize);
        assert_eq!(pixels.len(),pw*ph*4);
        for h in &hits {
            let r=h.rect;
            assert!(r.w>0.0&&r.h>0.0 && r.x>=full.x-0.02 && r.y>=full.y-0.02
                &&r.x+r.w<=full.x+full.w+0.02 && r.y+r.h<=full.y+full.h+0.02,
                "{file}: invalid/outside hit {:?}",h);
        }
        Frame{name,pixels,hits}
    }

    fn paint_set(cfg:&Config,label:&str,dpi:f32)->Vec<Frame>{
        let order=panel_order(&cfg.panels);
        assert!(order.contains(&PanelId::Controls)&&order.contains(&PanelId::Todo)&&order.contains(&PanelId::Notifications));
        let expanded=SizeClass::Expanded;
        let mut out=vec![];
        out.push(frame(cfg,label,dpi,"idle",SizeClass::Idle,|p,full,_|{
            let theme=cfg.notch_content_theme();
            draw_idle(p,full,&theme,None,Some("Review".into()),"08:42",None);
        }));
        out.push(frame(cfg,label,dpi,"collapsed",SizeClass::Collapsed,|p,full,_|{
            let art=live_sizes(full.h).0;
            let r=RectF{x:full.x+LIVE_PAD,y:(full.h-art)/2.0,w:art,h:art};
            let ink=p.theme.text;frames::draw_cover(p,r,None,ink,None);
        }));
        let mut controls=ControlsPanel::for_tile_feedback_picture();
        out.push(frame(cfg,label,dpi,"controls",expanded,|p,full,hits|{
            let area=draw_tabs_with_update(p,full,&order,PanelId::Controls,false,hits);
            controls.draw(p,area,hits);
        }));
        let sliders=out.last().unwrap();
        for slider in [Slider::Volume,Slider::Brightness]{
            let target=Action::Ctl(CtlAction::Slider(slider));
            let hit=sliders.hits.iter().find(|h|h.action==target).expect("actual painted slider");
            assert_eq!(crate::ui::hit::drag_action(&hit.action,0.37,false),Action::Ctl(CtlAction::Slide(slider,0.37,false)));
            assert_eq!(crate::ui::hit::drag_action(&hit.action,0.63,true),Action::Ctl(CtlAction::Slide(slider,0.63,true)));
        }
        let mut notif=NotifPanel::arcade_fixture();
        out.push(frame(cfg,label,dpi,"notifications",expanded,|p,full,hits|{
            let area=draw_tabs_with_update(p,full,&order,PanelId::Notifications,false,hits);
            notif.draw(p,area,hits);
        }));
        assert!(out.last().unwrap().hits.iter().any(|h|matches!(h.action,Action::Notif(NotifAction::Open(_)))));
        assert!(notif.on_wheel(-120));
        out.push(frame(cfg,label,dpi,"notifications-scroll",expanded,|p,full,hits|{
            let area=draw_tabs_with_update(p,full,&order,PanelId::Notifications,false,hits);
            notif.draw(p,area,hits);
        }));
        let notice=PopupKind::Notification{
            id:9,at_ms:1_700_000_000_000,aumid:"fixture.notice".into(),app:"Team Chat".into(),
            title:"Build ready".into(),body:"Your review is ready.".into(),
        };
        out.push(frame(cfg,label,dpi,"popup",SizeClass::Popup,|p,full,hits|{
            let icon=shot::app_icon(p,32,'\u{E715}',Rgba(80,112,174,255));
            popup::draw(p,full,&notice,Some(&icon),None);
            let expected=notice.notification_item().expect("fixture is notification").key();
            // Same exact target as App::redraw; decorations cannot own this hit.
            hits.push(HitRegion{rect:full,action:Action::Notif(NotifAction::Open(expected)),drag:false});
        }));
        let mut todo=TodoPanel::arcade_fixture();
        out.push(frame(cfg,label,dpi,"todo",expanded,|p,full,hits|{
            let area=draw_tabs_with_update(p,full,&order,PanelId::Todo,false,hits);
            todo.draw(p,area,hits);
            todo.on_hover(area.x+area.w/2.0,area.y+area.h-8.0);
        }));
        assert!(out.last().unwrap().hits.iter().any(|h|h.action==Action::Todo(TodoAction::Write)));
        assert!(out.last().unwrap().hits.iter().any(|h|matches!(h.action,Action::Todo(TodoAction::Toggle(_,false)))));
        assert!(todo.on_wheel(-120));
        out.push(frame(cfg,label,dpi,"todo-scroll",expanded,|p,full,hits|{
            let area=draw_tabs_with_update(p,full,&order,PanelId::Todo,false,hits);
            todo.draw(p,area,hits);
        }));
        out
    }

    #[test]
    #[ignore="isolated WARP Notch content colors and exact typed hit/scroll parity; NP_SHOTS required"]
    fn picture_arcade_notch_style_matrix(){
        let out=std::path::PathBuf::from(std::env::var_os("NP_SHOTS").expect("fixture output"));
        assert!(out.is_dir());
        for (w,h,dpi) in [(520.0_f32,200.0_f32,1.0_f32),(560.0,260.0,1.25)]{
            for (theme,intended) in [("glass",false),(config::BALATRO_THEME,true),("black",false),("light",false)]{
                let mut cfg=Config::default();
                cfg.theme=theme.into();cfg.island.expanded_w=w;cfg.island.expanded_h=h;
                // User can opt out of Todo; include it here for the widest real tab row.
                if !cfg.panels.iter().any(|n|n=="todo"){cfg.panels.insert(2,"todo".into());}
                cfg.taskbar.icon_style=IconStyle::Plain;
                let base=cfg.active_theme().clone();
                assert!(!cfg.notch_arcade_ace());
                assert_eq!(cfg.notch_content_theme(),base);
                let plain=paint_set(&cfg,&format!("{theme}-{w:.0}-plain"),dpi);
                cfg.taskbar.icon_style=IconStyle::Casino;
                assert_eq!(cfg.notch_arcade_ace(),intended);
                // Feature-specific derived Notch palette must not mutate the global
                // theme underlying Dock, Start or detached Notes/Todo.
                assert_eq!(cfg.active_theme(),&base);
                if theme==config::BALATRO_THEME{assert_eq!(cfg.notch_content_theme(),base,"Balatro is the global selected palette, not a Casino-only tint");}
                let casino=paint_set(&cfg,&format!("{theme}-{w:.0}-casino"),dpi);
                for (a,b) in plain.iter().zip(casino.iter()){
                    assert_eq!(a.name,b.name);
                    assert_eq!(a.hits,b.hits,"{theme} {w} {} changed typed actions or geometry",a.name);
                    for h in &a.hits{
                        let (x,y)=(h.rect.x+h.rect.w/2.0,h.rect.y+h.rect.h/2.0);
                        assert_eq!(hit_test(&a.hits,x,y),hit_test(&b.hits,x,y),"{theme} {} altered winning hit",a.name);
                    }
                    let decorated=intended && (theme!=config::BALATRO_THEME || !matches!(a.name,"idle"|"collapsed"));
                    // Balatro owns the base colors in Plain too. Idle and the
                    // cover-only content have no Casino print art in this WARP
                    // pass; their optional shell trim is tested natively.
                    if decorated {assert!(a.pixels!=b.pixels,"{theme} {w} {} omitted Arcade decoration",a.name);}
                    else {assert!(a.pixels==b.pixels,"{theme} {w} {} leaked Casino paint tokens into this content",a.name);}
                }
                eprintln!("{theme} {w} DIP @ {dpi}: {} content scenes, exact typed hit/scroll geometry; Arcade={intended}",plain.len());
            }
        }
    }


    #[test]
    fn explicit_custom_graphite_renders_identically_in_plain_and_casino(){
        // An explicit user theme with the historical key is not the removed
        // stock theme. Exercise a real panel while preserving its own ink
        // and actions, without using a default alias or reading a user file.
        let mut cfg=config::parse("theme = \"graphite\"\n[themes.graphite]\nbackdrop = \"solid\"\ntint = \"#20283A\"\ntext = \"#E4D7C0\"\nsubtext = \"#ACB7C3\"\naccent = \"#4090C0\"").unwrap();
        assert_eq!(cfg.theme,"graphite");
        let base=cfg.active_theme().clone();
        assert_eq!(base.tint,Rgba(0x20,0x28,0x3a,0xff));
        cfg.island.expanded_w=520.0;cfg.island.expanded_h=240.0;
        let order=panel_order(&cfg.panels);
        let render=|cfg:&Config,label:&str|{
            assert!(!cfg.notch_arcade_ace());
            assert_eq!(cfg.notch_content_theme(),base);
            frame(cfg,label,1.0,"custom-controls",SizeClass::Expanded,|p,full,hits|{
                let area=draw_tabs_with_update(p,full,&order,PanelId::Controls,false,hits);
                ControlsPanel::for_tile_feedback_picture().draw(p,area,hits);
            })
        };
        cfg.taskbar.icon_style=IconStyle::Plain;
        let plain=render(&cfg,"custom-graphite-plain");
        cfg.taskbar.icon_style=IconStyle::Casino;
        let casino=render(&cfg,"custom-graphite-casino");
        assert_eq!(plain.hits,casino.hits);
        assert_eq!(plain.pixels,casino.pixels);
    }
    // Synthetic receipts use the real panel renderers, but never perform a
    // conversion, dismissal, settings change or persistent Todo edit.
    fn earned_set(cfg:&Config,label:&str,dpi:f32)->Vec<Frame>{
        use crate::tools::panel::{ToolAction,ToolsPanel,GLYPH_TROUBLE};
        let order=panel_order(&cfg.panels);
        let expanded=SizeClass::Expanded;
        let mut out=Vec::new();
        for (name,pending) in [("controls-rest",false),("controls-pending",true)]{
            out.push(frame(cfg,label,dpi,name,expanded,|p,full,hits|{
                let area=draw_tabs_with_update(p,full,&order,PanelId::Controls,false,hits);
                let mut panel=if pending{ControlsPanel::arcade_impact_fixture()}else{ControlsPanel::for_tile_feedback_picture()};
                panel.draw(p,area,hits);
            }));
            let hits=&out.last().unwrap().hits;
            for slider in [Slider::Volume,Slider::Brightness]{
                let act=Action::Ctl(CtlAction::Slider(slider));
                let hit=hits.iter().find(|h|h.action==act).expect("real slider retained");
                assert_eq!(drag_action(&hit.action,0.68,true),Action::Ctl(CtlAction::Slide(slider,0.68,true)));
            }
        }
        for (name,mode) in [("todo-loaded",0u8),("todo-committed",1),("todo-reopened",2),("todo-failed",3)]{
            out.push(frame(cfg,label,dpi,name,expanded,|p,full,hits|{
                let area=draw_tabs_with_update(p,full,&order,PanelId::Todo,false,hits);
                let mut panel=match mode{
                    0=>TodoPanel::arcade_fixture(),1=>TodoPanel::arcade_impact_fixture(true),
                    2=>TodoPanel::arcade_impact_fixture(false),_=>TodoPanel::arcade_failed_fixture(),
                };
                panel.draw(p,area,hits);
            }));
            let hits=&out.last().unwrap().hits;
            if mode==3{
                assert!(hits.iter().any(|h|h.action==Action::Todo(TodoAction::Retry)));
                assert!(!hits.iter().any(|h|matches!(h.action,Action::Todo(TodoAction::Toggle(..)))));
            }else{
                assert!(hits.iter().any(|h|h.action==Action::Todo(TodoAction::Write)));
                assert!(hits.iter().any(|h|h.action==Action::Todo(TodoAction::ShowDone)));
            }
        }
        let loaded=out.iter().find(|f|f.name=="todo-loaded").unwrap();
        let committed=out.iter().find(|f|f.name=="todo-committed").unwrap();
        assert_eq!(loaded.hits,committed.hits,"earned Todo mark cannot own an action");
        if cfg.notch_arcade_ace(){
            assert!(loaded.pixels!=committed.pixels,"confirmed synthetic receipt should show a bounded local mark");
        }else{
            assert!(loaded.pixels==committed.pixels,"compact Arcade receipt leaked into plain/Light content");
        }
        for (name,mode) in [("notif-pending",0u8),("notif-confirmed",1),("notif-unconfirmed",2),("notif-partial",3)]{
            out.push(frame(cfg,label,dpi,name,expanded,|p,full,hits|{
                let area=draw_tabs_with_update(p,full,&order,PanelId::Notifications,false,hits);
                let mut panel=NotifPanel::arcade_impact_fixture(mode);
                panel.draw(p,area,hits);
            }));
            let hits=&out.last().unwrap().hits;
            let opens=hits.iter().filter_map(|h|match h.action{
                Action::Notif(NotifAction::Open(key))=>Some(key.id),_=>None,
            }).collect::<Vec<_>>();
            match mode{
                0=>{
                    assert!(opens.contains(&1));
                    assert!(!hits.iter().any(|h|matches!(h.action,Action::Notif(NotifAction::Dismiss(_)|NotifAction::DismissAll))));
                },
                1=>{assert!(opens.contains(&2)&&!opens.contains(&1));},
                2=>{assert!(opens.contains(&1));},
                3=>{assert!(opens.contains(&1)&&!opens.contains(&2));},
                _=>unreachable!(),
            }
        }
        for (name,mode) in [("converter-running",0u8),("converter-complete",1),("converter-partial",2),("converter-stopped",3),("converter-failed",4),("converter-stopped-zero",5)]{
            out.push(frame(cfg,label,dpi,name,expanded,|p,full,hits|{
                let area=draw_tabs_with_update(p,full,&order,PanelId::Tools,false,hits);
                let mut panel=ToolsPanel::arcade_impact_fixture(mode);
                panel.draw(p,area,hits);
            }));
            let hits=&out.last().unwrap().hits;
            assert_eq!(hits.iter().any(|h|h.action==Action::Tool(ToolAction::Cancel)),mode==0);
            // Partial/stopped jobs may legitimately have made files; never
            // remove access to them or let zero-output errors claim a file.
            assert_eq!(hits.iter().any(|h|h.action==Action::Tool(ToolAction::Show)),(1..=3).contains(&mode));
        }
        let full=PopupKind::Note{glyph:popup::DONE_GLYPH,title:"Converted".into(),detail:"Saved as fixture.mp3".into()};
        let partial=PopupKind::Note{glyph:GLYPH_TROUBLE,title:"Not all converted".into(),detail:"Some output saved".into()};
        let error=PopupKind::Error("No output was made".into());
        let timer=PopupKind::Timer{secs:60};
        for (name,k,earned) in [("popup-complete",full,true),("popup-partial",partial,false),("popup-error",error,false),("popup-timer",timer,true)]{
            assert_eq!(k.celebrates(),earned);
            out.push(frame(cfg,label,dpi,name,SizeClass::Popup,|p,full,_|popup::draw(p,full,&k,None,None)));
        }
        assert_eq!(out.len(),20);
        out
    }

    #[test]
    #[ignore="isolated WARP earned/pending/failure state stock and exact action parity; NP_SHOTS required"]
    fn picture_arcade_earned_impact_matrix(){
        let out=std::path::PathBuf::from(std::env::var_os("NP_SHOTS").expect("fixture output"));
        assert!(out.is_dir());
        for (w,h,dpi) in [(520.0_f32,240.0_f32,1.0_f32),(560.0,260.0,1.25)]{
            for (theme,intended) in [(config::BALATRO_THEME,true),("light",false)]{
                let mut cfg=Config::default();
                cfg.theme=theme.into();cfg.island.expanded_w=w;cfg.island.expanded_h=h;
                for id in ["todo","tools","controls","notifications"]{
                    if !cfg.panels.iter().any(|n|n==id){cfg.panels.push(id.into());}
                }
                cfg.taskbar.icon_style=IconStyle::Plain;
                let plain=earned_set(&cfg,&format!("impact-{theme}-{w:.0}-plain"),dpi);
                cfg.taskbar.icon_style=IconStyle::Casino;
                assert_eq!(cfg.notch_arcade_ace(),intended);
                let casino=earned_set(&cfg,&format!("impact-{theme}-{w:.0}-casino"),dpi);
                for (a,b) in plain.iter().zip(casino.iter()){
                    assert_eq!(a.name,b.name);
                    assert_eq!(a.hits,b.hits,"{theme} {w} {} impact changed actual action geometry",a.name);
                    for h in &a.hits{
                        let (x,y)=(h.rect.x+h.rect.w/2.0,h.rect.y+h.rect.h/2.0);
                        assert_eq!(hit_test(&a.hits,x,y),hit_test(&b.hits,x,y));
                    }
                    let decorated=intended && !matches!(a.name,"popup-complete"|"popup-partial"|"popup-error"|"popup-timer");
                    // Result/Timer/Error popup content has identical Balatro
                    // base ink in either icon style. The earned burst is a
                    // separate real compositor visual, not a synthetic frame.
                    if decorated {assert!(a.pixels!=b.pixels,"{theme} {w} {} missed scoped Casino impact",a.name);}
                    else {assert!(a.pixels==b.pixels,"{theme} {w} {} leaked impact into base-only content",a.name);}
                }
                eprintln!("{theme} {w} DIP @ {dpi}: {} pending/committed/failed/partial/stopped/level states, exact winning hit parity",plain.len());
            }
        }
    }

}



/// Genuine App and compositor path on the private desktop, driven by
/// synthetic popup receipts and explicit test timestamps. No outside app,
/// pointer, system setting, or conversion is accessed.
#[test]
#[ignore="private non-input desktop, verifies real App earned-popup receipt and cancellation"]
fn owned_arcade_popup_earned_feedback(){
    use windows::Win32::UI::WindowsAndMessaging as win;
    let expected=std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("isolated desktop required");
    assert!(expected.starts_with("DotDeskmateQa-Notes-"));
    let ours=unsafe{GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId())};
    let input=unsafe{OpenInputDesktop(0,0,1)};
    let original=desktop_name(input);
    assert_eq!(desktop_name(ours),expected);
    assert_ne!(original,expected);
    unsafe{CloseDesktop(input);}
    let _queue=crate::ui_thread().unwrap();
    assert!(windows_animates(),"host motion must already be enabled; this fixture never changes it");
    let hwnd=overlay::create().unwrap();
    struct Owned(HWND);
    impl Drop for Owned{fn drop(&mut self){unsafe{let _=DestroyWindow(self.0);}}}
    let _owned=Owned(hwnd);
    let(tx,rx)=EventSender::new(hwnd);
    let cfg="theme = \"graphite\"\npanels = [\"tools\"]\npanels_version = 1\n[general]\nshow_tray_icon = false\nstart_with_windows = false\nupdates = false\n[island]\nopen_on = \"click\"\nidle = \"pill\"\ndodge = \"off\"\n[taskbar]\nenabled = false\nicon_style = \"casino\"\nspeed = \"normal\"\nheight = 48.0\n[theme_profiles.balatro.taskbar]\nspeed=\"calm\"\nheight=42.0\n[theme_profiles.balatro.island]\nexpanded_w=560.0\ncollapsed_w=216.0\nopacity=85.0\n[theme_profiles.glass.taskbar]\nspeed=\"quick\"\nheight=30.0\nicon_style=\"plain\"\n[theme_profiles.glass.island]\nexpanded_w=520.0\ncollapsed_w=188.0\nopacity=55.0";
    let(holder,err)=ConfigHolder::startup(Ok(cfg.into()));
    assert!(err.is_none());
    let mut app=App::hidden(holder,tx,rx).unwrap();
    app.panels=vec![Box::new(Probe(Rc::new(Cell::new(0))))];
    app.resize_content().unwrap();app.place(SizeClass::Collapsed,false).unwrap();app.redraw();
    overlay::attach(hwnd,Box::new(app));
    overlay::qa_setup_with_busy(||{
        let a=unsafe{&mut *(win::GetWindowLongPtrW(hwnd,win::GWLP_USERDATA) as *mut App)};
        assert_eq!(a.cfg.current.theme,config::BALATRO_THEME,"legacy stock Graphite parses as canonical Balatro");
        assert_eq!(a.cfg.current.active_theme().tint,Rgba(0x17,0x1a,0x29,0xff));
        assert_eq!(a.cfg.current.taskbar.height,42.0);
        assert_eq!(a.visual.motion_pace(),1.5);
        assert_eq!(a.cfg.current.island.expanded_w,560.0);
        assert!(a.cfg.current.notch_arcade_ace());
        assert!(a.visual.arcade_notch_active());
        assert_eq!(a.presence,Presence::Normal);
        let error=PopupKind::Error("Synthetic conversion failed".into());
        let full=|tag:&str|PopupKind::Note{glyph:popup::DONE_GLYPH,title:"Converted".into(),detail:format!("Saved fixture {tag}.mp3")};
        let partial=PopupKind::Note{glyph:crate::tools::panel::GLYPH_TROUBLE,title:"Not all converted".into(),detail:"Some output saved".into()};
        let one=full("one");
        let two=full("two");
        a.push_popup(error.clone());
        assert_eq!(a.popups.peek(),Some(&error));
        assert!(!a.visual.arcade_celebration_visible());
        a.push_popup(one.clone());
        assert_eq!(a.popups.peek(),Some(&error),"queued success cannot decorate the active failure");
        assert!(!a.visual.arcade_celebration_visible());
        let advance=|a:&mut App,k:&PopupKind|{
            let due=a.popups.deadline().expect("currently displayed popup");
            assert_eq!(a.popups.current(due),Some(k));
            a.show_current_popup();
            assert_eq!(a.popups.peek(),Some(k));
        };
        advance(a,&one);
        assert_eq!(a.size,SizeClass::Popup);
        assert!(a.visual.arcade_celebration_visible(),"confirmed current success owns the real local visual");
        a.visual.stop_arcade_celebration().unwrap();
        a.show_current_popup();
        assert!(!a.visual.arcade_celebration_visible(),"redraw/refresh must not repeat this receipt");
        a.push_popup(partial.clone());
        assert_eq!(a.popups.peek(),Some(&partial),"same variant replaces current note");
        assert!(!a.visual.arcade_celebration_visible(),"partial output is not complete success");
        a.push_popup(error.clone());
        assert!(!a.visual.arcade_celebration_visible());
        advance(a,&error);
        a.push_popup(two.clone());
        assert!(!a.visual.arcade_celebration_visible(),"second queued success never celebrates on older error");
        advance(a,&two);
        assert!(a.visual.arcade_celebration_visible(),"later real success receives its own one-time cue");
        // In-memory config reload, same safe hooks as the private pace
        // fixture (no tray/autostart/host settings or user file writes).
        // Keep the real popup receipt while changing the selected profile.
        let receipt=a.popups.generation();
        let inherited=|theme:&str,src:&str|src.replacen("theme = \"glass\"",&format!("theme = \"{theme}\""),1);
        let switch=|a:&mut App,text:String|{
            assert!(a.cfg.reload_file(Ok(text)).unwrap());
            a.sync_motion_pace();
            a.set_island_theme();
            a.resize_content().unwrap();a.place(a.size,false).unwrap();a.redraw();
            assert_eq!(a.window_rect,frame_rect(a.monitor.rect,a.monitor.scale,&a.cfg.current.island));
            assert_eq!(a.popups.generation(),receipt,"theme/profile reload must not replace the popup");
            assert_eq!(a.popups.peek(),Some(&two));
            a.show_current_popup();
            assert!(!a.visual.arcade_celebration_visible(),"theme/profile reload cannot replay the old result");
        };
        let initial_frame=a.window_rect;
        let glass=cfg.replacen("theme = \"graphite\"","theme = \"glass\"",1);
        switch(a,glass.clone());
        assert_eq!(a.cfg.current.theme,"glass");
        assert_eq!(a.cfg.current.taskbar.height,30.0);
        assert_eq!(a.cfg.current.taskbar.icon_style,crate::config::IconStyle::Plain);
        assert_eq!(a.cfg.current.island.expanded_w,520.0);
        assert_eq!(a.cfg.current.island.opacity,Some(55.0));
        assert_eq!(a.visual.motion_pace(),0.6);
        assert!(!a.visual.arcade_notch_active());
        assert_ne!(a.window_rect.width(),initial_frame.width(),"actual frame tracks selected layout");
        let glass_edited=glass.replace("height=30.0","height=36.0");
        switch(a,glass_edited.clone());
        assert_eq!(a.cfg.current.taskbar.height,36.0);
        switch(a,inherited("light",&glass_edited));
        assert_eq!(a.cfg.current.taskbar.height,48.0,"absent profile inherits original legacy baseline");
        assert_eq!(a.visual.motion_pace(),1.0);
        assert!(!a.visual.arcade_notch_active());
        switch(a,inherited(config::BALATRO_THEME,&glass_edited));
        assert_eq!(a.cfg.current.taskbar.height,42.0,"another theme's edit never changes Balatro");
        assert_eq!(a.cfg.current.island.expanded_w,560.0);
        assert_eq!(a.cfg.current.island.opacity,Some(85.0));
        assert_eq!(a.visual.motion_pace(),1.5);
        assert!(a.visual.arcade_notch_active());
        assert_eq!(a.window_rect.width(),initial_frame.width());
        assert!(!a.cfg.current.taskbar.enabled,"global behavior unchanged across all profiles");
        a.push_popup(full("three"));
        assert!(a.visual.arcade_celebration_visible(),"only a newly earned receipt after switching may play");
        a.visual.set_visible(false).unwrap();
        assert!(!a.visual.arcade_celebration_visible(),"hide retires the earned art");
        a.visual.set_visible(true).unwrap();
        a.show_current_popup();
        assert!(!a.visual.arcade_celebration_visible(),"revealing the same receipt cannot replay art");
        let body=a.body_rect();
        let s=a.monitor.scale;
        let body=RectF{x:body.x*s,y:body.y*s,w:body.w*s,h:body.h*s};
        a.visual.arcade_celebration(body,s,false).unwrap();
        assert!(!a.visual.arcade_celebration_visible(),"explicit reduced-motion path cannot show a burst");
        a.popups.clear();
    });
    let input=unsafe{OpenInputDesktop(0,0,1)};
    assert_eq!(desktop_name(input),original);unsafe{CloseDesktop(input);}
    eprintln!("owned Arcade popup: error then queued success, one receipt, redraw no replay, partial silent, new success own receipt, profile switch/confirm preserves prior profile, hide and reduced motion clear; no input, live config or OS preference change");
}

