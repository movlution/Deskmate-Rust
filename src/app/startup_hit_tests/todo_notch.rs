//! Real Notch HWND + real panel keyboard/hit/paint path on a non-input desktop.
//! Never reads or writes the user's settings, Tasks, Notes or clipboard.
use super::*;
use crate::todo::{Todo, panel::{TodoAction, TodoPanel}};
use std::{fs, path::{Path,PathBuf}};
use windows::Win32::UI::WindowsAndMessaging as win;

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let name = format!("deskmate-todo-native-{}-{}", std::process::id(), App::now_ms());
        let dir = std::env::temp_dir().join(name);
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn tasks(&self) -> PathBuf { self.0.join("todos.json") }
}
impl Drop for Temp {
    fn drop(&mut self) {
        // Only our exact fixture file and its now-empty unique directory.
        let _ = fs::remove_file(self.tasks());
        let _ = fs::remove_dir(&self.0);
    }
}
struct Own(HWND, HWND);
impl Drop for Own { fn drop(&mut self) { unsafe { let _=DestroyWindow(self.0); let _=DestroyWindow(self.1); } } }

fn state<T>(hwnd: HWND, copy: impl FnOnce(&App)->T) -> T {
    let ptr = unsafe { win::GetWindowLongPtrW(hwnd,win::GWLP_USERDATA) } as *const App;
    assert!(!ptr.is_null());
    // All messages below are synchronous and on this same thread. Release
    // this borrow before dispatching anything into the real window procedure.
    copy(unsafe { &*ptr })
}
fn click(hwnd: HWND, sx: i32, sy: i32, lp: LPARAM, phase: &str) {
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    let mut actual = POINT { x: lp.0 as i16 as i32, y: (lp.0 >> 16) as i16 as i32 };
    assert!(unsafe { ClientToScreen(hwnd, &mut actual) }.as_bool());
    assert_eq!((actual.x,actual.y),(sx,sy),"{phase}: rendered point must agree with the OS client transform");
    let expanded=state(hwnd, |a|a.size == SizeClass::Expanded);
    if expanded {
        // Windows gives no physical cursor to a non-input desktop. Supply only
        // that environmental sample to one real WM_TIMER poll, not the hit HWND,
        // click-through bit, active control, keyboard, or application dispatch.
        use crate::app::watching::QA_POLL_SAMPLE;
        struct Clear; impl Drop for Clear { fn drop(&mut self){ QA_POLL_SAMPLE.set(None); } }
        assert!(QA_POLL_SAMPLE.replace(Some((hwnd.0 as isize,sx,sy))).is_none());
        let _clear=Clear;
        unsafe { SendMessageW(hwnd,WM_TIMER,Some(WPARAM(TIMER_POLL)),Some(LPARAM(0))); }
    }
    let hit=unsafe { WindowFromPoint(actual) };
    let (ready,bounded,visible,frame,target)=state(hwnd, |a|(a.startup_presented,a.rest_region.bounded(),unsafe { IsWindowVisible(hwnd) }.as_bool(),a.window_rect,a.target_rect));
    let ex=unsafe { win::GetWindowLongPtrW(hwnd,win::GWL_EXSTYLE) };
    assert_eq!(hit, hwnd,"{phase}: OS hit at ({sx},{sy}), expanded={expanded} ready={ready} visible={visible} bounded={bounded} ex={ex:x} frame={frame:?} target={target:?}");
    unsafe {
        SendMessageW(hwnd,WM_LBUTTONDOWN,Some(WPARAM(1)),Some(lp));
        SendMessageW(hwnd,WM_LBUTTONUP,Some(WPARAM(0)),Some(lp));
    }
}
fn packed(x:i32,y:i32)->LPARAM {
    assert!(i16::try_from(x).is_ok() && i16::try_from(y).is_ok());
    LPARAM(((y as i16 as u16 as usize)<<16 | (x as i16 as u16 as usize)) as isize)
}
fn press(hwnd:HWND, target:&TodoAction) {
    let (sx,sy,lp)=state(hwnd,|a| {
        let h=a.hits.iter().find(|h| h.action==Action::Todo(target.clone())).expect("expected real painted Todo hit");
        assert!(h.rect.w>0.0 && h.rect.h>0.0 && !h.drag);
        let (ox,oy)=a.island_origin();
        let x=ox+((h.rect.x+h.rect.w*0.5)*a.monitor.scale).round() as i32;
        let y=oy+((h.rect.y+h.rect.h*0.5)*a.monitor.scale).round() as i32;
        (a.window_rect.left+x,a.window_rect.top+y,packed(x,y))
    });
    click(hwnd,sx,sy,lp,&format!("{target:?}"));
}
fn type_text(hwnd:HWND,text:&str) {
    for u in text.encode_utf16() { unsafe { SendMessageW(hwnd,WM_CHAR,Some(WPARAM(usize::from(u))),Some(LPARAM(1))); } }
}
fn records(path:&Path)->Vec<Todo> {
    crate::kept::Snapshot::load_bounded::<Vec<Todo>>(path,512*1024).unwrap().1
}
fn open_at(path:&Path)->Own {
    let bg=overlay::create().unwrap();
    let hwnd=overlay::create().unwrap();
    let own=Own(hwnd,bg);
    let (tx,rx)=EventSender::new(hwnd);
    let (mut cfg,_) = ConfigHolder::startup(Ok("panels = [\"todo\"]\npanels_version = 1".to_owned()));
    cfg.current.general.show_tray_icon=false;
    cfg.current.general.updates=false;
    cfg.current.general.start_with_windows=false;
    cfg.current.taskbar.enabled=false;
    cfg.current.popups.volume=false;
    cfg.current.island.open_on=OpenOn::Click;
    cfg.current.island.expanded_w=520.0;
    let mut a=App::hidden(cfg,tx,rx).unwrap();
    assert_eq!(a.panels.iter().map(|p|p.id()).collect::<Vec<_>>(),[PanelId::Todo]);
    a.panels=vec![Box::new(TodoPanel::for_fixture(path.to_path_buf()))];
    a.resize_content().unwrap();
    a.place(SizeClass::Collapsed,false).unwrap();
    a.redraw();
    let (frame,r)=(a.window_rect,a.target_rect);
    // Mirror the existing first-click fixture: an actual non-topmost backdrop
    // proves the private desktop participates before testing the Notch HWND.
    unsafe { win::SetWindowPos(bg,Some(win::HWND_NOTOPMOST),frame.left,frame.top,frame.width(),frame.height(),win::SWP_NOACTIVATE|win::SWP_SHOWWINDOW) }.unwrap();
    let outside=POINT { x:frame.left+1,y:frame.bottom-1 };
    assert_eq!(unsafe { WindowFromPoint(outside) },bg,"private desktop background sentinel is reachable");
    overlay::attach(hwnd,Box::new(a));
    assert!(unsafe{IsWindowVisible(hwnd)}.as_bool());
    let (x,y)=(r.left+r.width()/2,r.top+r.height()/2);
    click(hwnd,x,y,packed(x-frame.left,y-frame.top),"initial closed target");
    assert!(state(hwnd,|app| app.size==SizeClass::Expanded && app.content_shown &&
        ((app.target_rect.width() as f32 / app.monitor.scale)-520.0).abs()<1.6));
    own
}

#[test]
#[ignore = "private non-input desktop only; Notch hit, text entry, encrypted writes, reopening and rejected external changes"]
fn opt_in_todo_real_notch_clicks_and_keyboard_preserve_files_across_reopening() {
    let expected=std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("private desktop required");
    assert!(expected.starts_with("DotDeskmateQa-Notes-"));
    let ours=unsafe { GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId()) };
    let input=unsafe { OpenInputDesktop(0,0,1) };
    assert_eq!(desktop_name(ours),expected);
    assert_ne!(desktop_name(input),expected);
    unsafe { CloseDesktop(input); }
    let _queue=crate::ui_thread().unwrap();
    let temp=Temp::new();
    let file=temp.tasks();
    let first=open_at(&file);
    assert!(!file.exists(),"opening does not persist a blank list");
    press(first.0,&TodoAction::Write);
    type_text(first.0,"water the synthetic plant tomorrow\r");
    let list=records(&file);
    assert_eq!(list.len(),1);
    assert!(list[0].due.is_some() && !list[0].done);
    let id=list[0].added_ms;
    assert!(fs::read(&file).unwrap().starts_with(b"sealed:"));
    press(first.0,&TodoAction::Toggle(id,false));
    assert!(records(&file)[0].done);
    press(first.0,&TodoAction::ShowDone);
    press(first.0,&TodoAction::ClearDone);
    assert!(records(&file)[0].done,"first Clear only requests confirmation");
    drop(first);
    let next=open_at(&file);
    press(next.0,&TodoAction::ShowDone);
    press(next.0,&TodoAction::Toggle(id,true));
    assert!(!records(&file)[0].done,"recreated panel uses only the synthetic saved file");
    // Simulate an unrelated change, then exercise actual stale save + Retry.
    fs::write(&file,b"[ ]").unwrap();
    press(next.0,&TodoAction::Toggle(id,false));
    assert_eq!(fs::read(&file).unwrap(),b"[ ]");
    assert!(state(next.0,|a| a.hits.iter().any(|h|h.action==Action::Todo(TodoAction::Retry))));
    press(next.0,&TodoAction::Retry);
    assert!(records(&file).is_empty());
    assert!(state(next.0,|a| a.hits.iter().any(|h|h.action==Action::Todo(TodoAction::Write))));
    assert_eq!(fs::read(&file).unwrap(),b"[ ]","retry reloads; does not replay stale write");
    drop(next);
    eprintln!("private Notch, 520 DIP: first click, painted hits -> type dated task -> sealed ACK -> toggle/fold -> retained on reopen -> external change refused -> retry verified");
}
