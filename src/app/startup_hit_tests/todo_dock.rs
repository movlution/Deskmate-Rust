//! Native Dock -> Todo -> Notch -> same Todo model on an isolated non-input desktop.
use super::*;
use crate::todo::{Todo, panel::{TodoAction, Filter, TodoPanel}};
use crate::taskbar::notes_dock_fixture;
use crate::window::notes;
use std::{fs, path::{Path, PathBuf}, time::{Duration, Instant}};
use windows::Win32::UI::WindowsAndMessaging as win;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::Graphics::Gdi::ClientToScreen;

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let dir=std::env::temp_dir().join(format!("deskmate-owned-todo-dock-{}-{}",std::process::id(),App::now_ms()));
        fs::create_dir(&dir).unwrap(); Self(dir)
    }
    fn file(&self)->PathBuf { self.0.join("todos.json") }
}
impl Drop for Temp {
    fn drop(&mut self) { let _=fs::remove_file(self.file()); let _=fs::remove_dir(&self.0); }
}
struct Own(HWND,HWND);
impl Drop for Own {
    fn drop(&mut self) { unsafe { let _=DestroyWindow(self.0); let _=DestroyWindow(self.1); } }
}
fn state<T>(island: HWND,f:impl FnOnce(&App)->T)->T {
    let ptr=unsafe{win::GetWindowLongPtrW(island,win::GWLP_USERDATA)} as *const App;
    assert!(!ptr.is_null());
    // Same thread, no native dispatch while the shared borrow is live.
    f(unsafe{&*ptr})
}
fn pump() {
    let mut m=win::MSG::default();
    for _ in 0..128 { unsafe {
        if !win::PeekMessageW(&mut m,None,0,0,win::PM_REMOVE).as_bool() {break}
        if m.message!=win::WM_QUIT {win::DispatchMessageW(&m);}
    }}
}
fn wait(why:&str, mut done:impl FnMut()->bool) {
    let start=Instant::now();
    loop {
        pump();
        if done() {return;}
        assert!(start.elapsed()<Duration::from_secs(8),"Todo native timeout: {why}");
        std::thread::sleep(Duration::from_millis(9));
    }
}
fn packed(x:i32,y:i32)->LPARAM {
    assert!(i16::try_from(x).is_ok() && i16::try_from(y).is_ok());
    LPARAM(((y as i16 as u16 as usize)<<16 | (x as i16 as u16 as usize)) as isize)
}
fn records(file:&Path)->Vec<Todo> {
    crate::kept::Snapshot::load_bounded::<Vec<Todo>>(file,512*1024).unwrap().1
}
fn msg(hwnd:HWND,m:u32,wp:usize,lp:LPARAM) {unsafe {win::SendMessageW(hwnd,m,Some(WPARAM(wp)),Some(lp));}}
fn type_text(hwnd:HWND,s:&str) {
    for c in s.encode_utf16() {msg(hwnd,win::WM_CHAR,c as usize,LPARAM(1));}
    pump();
}
fn full_hit(island:HWND,a:TodoAction)->Option<(HWND,LPARAM)> {
    let (hwnd,r)=state(island,|app| {
        let w=app.todo_window.as_ref()?;
        Some((w.hwnd,w.qa_hit_for_dock_route(&Action::Todo(a))?))
    })?;
    let s=unsafe{GetDpiForWindow(hwnd)}.max(96) as f32/96.0;
    assert!(r.w>0.0 && r.h>0.0);
    Some((hwnd,packed(((r.x+r.w*0.5)*s).round() as i32,((r.y+r.h*0.5)*s).round() as i32)))
}
fn full_click(island:HWND,a:TodoAction) {
    let (hwnd,lp)=full_hit(island,a.clone()).unwrap_or_else(||panic!("missing real full Todo hit {a:?}"));
    let mut p=POINT{x:lp.0 as i16 as i32,y:(lp.0>>16) as i16 as i32};
    assert!(unsafe{ClientToScreen(hwnd,&mut p)}.as_bool());
    assert_eq!(unsafe{WindowFromPoint(p)},hwnd,"native full Todo recipient at {a:?}");
    msg(hwnd,win::WM_LBUTTONDOWN,1,lp);msg(hwnd,win::WM_LBUTTONUP,0,lp);pump();
}
fn compact_click(island:HWND, target:Option<TodoAction>) {
    let (x,y,sx,sy)=state(island,|app| {
        let (x,y)=if let Some(a)=target.clone() {
            let h=app.hits.iter().find(|h|h.action==Action::Todo(a.clone())).expect("compact painted Todo action");
            let (ox,oy)=app.island_origin();
            (ox+((h.rect.x+h.rect.w*0.5)*app.monitor.scale).round() as i32,oy+((h.rect.y+h.rect.h*0.5)*app.monitor.scale).round() as i32)
        }else{
            let r=app.target_rect;(r.left+r.width()/2-app.window_rect.left,r.top+r.height()/2-app.window_rect.top)
        };
        (x,y,app.window_rect.left+x,app.window_rect.top+y)
    });
    if target.is_some(){
        use crate::app::watching::QA_POLL_SAMPLE;
        struct Reset;impl Drop for Reset{fn drop(&mut self){QA_POLL_SAMPLE.set(None);}}
        assert!(QA_POLL_SAMPLE.replace(Some((island.0 as isize,sx,sy))).is_none());
        let _reset=Reset;
        msg(island,win::WM_TIMER,TIMER_POLL,LPARAM(0));
    }
    assert_eq!(unsafe{WindowFromPoint(POINT{x:sx,y:sy})},island,"native compact hit {target:?}");
    let lp=packed(x,y);
    msg(island,win::WM_LBUTTONDOWN,1,lp);msg(island,win::WM_LBUTTONUP,0,lp);pump();
}
fn visible(hwnd:HWND)->bool {unsafe{win::IsWindowVisible(hwnd)}.as_bool()}
fn iconic(hwnd:HWND)->bool {unsafe{win::IsIconic(hwnd)}.as_bool()}

#[test]
#[ignore="private non-input desktop only: actual Dock, native Todo, Notch and disposable encrypted store"]
fn owned_todo_dock_notch_native_single_model() {
    let expected=std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("private desktop required");
    assert!(expected.starts_with("DotDeskmateQa-Notes-"));
    let ours=unsafe{GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId())};
    let input=unsafe{OpenInputDesktop(0,0,1)};
    let original=desktop_name(input);
    assert_eq!(desktop_name(ours),expected);assert_ne!(original,expected);unsafe{CloseDesktop(input);}
    let _queue=crate::ui_thread().unwrap();
    let temp=Temp::new();let file=temp.file();
    let bg=overlay::create().unwrap();let island=overlay::create().unwrap();let _own=Own(island,bg);
    let (tx,rx)=EventSender::new(island);
    let (mut cfg,_)=ConfigHolder::startup(Ok("panels = [\"todo\"]\npanels_version = 1".into()));
    cfg.current.general.show_tray_icon=false;cfg.current.general.updates=false;cfg.current.general.start_with_windows=false;
    cfg.current.taskbar.enabled=false;cfg.current.popups.volume=false;
    cfg.current.island.open_on=OpenOn::Click;cfg.current.island.expanded_w=520.0;
    let mut app=App::hidden(cfg,tx.clone(),rx).unwrap();
    app.panels=vec![Box::new(TodoPanel::for_fixture(file.clone()))];
    app.resize_content().unwrap();app.place(SizeClass::Collapsed,false).unwrap();app.redraw();
    let frame=app.window_rect;
    unsafe{win::SetWindowPos(bg,Some(win::HWND_NOTOPMOST),frame.left,frame.top,frame.width(),frame.height(),win::SWP_NOACTIVATE|win::SWP_SHOWWINDOW)}.unwrap();
    assert_eq!(unsafe{WindowFromPoint(POINT{x:frame.left+1,y:frame.bottom-1})},bg);
    let dev=app.dev.clone();overlay::attach(island,Box::new(app));
    notes_dock_fixture::with(&dev,&tx,|dock|{
        // This fixture tests storage and handoff; native motion parity has its own fixture.
        dock.set_effect(crate::config::WindowEffect::Off);
        assert!(dock.todo_cell().width()>0 && dock.todo_cell().height()>0);
        assert_ne!(dock.todo_cell(),dock.cell());
        assert!(!notes::todo_running());
        dock.click_todo();
        wait("first Dock click creates and paints Todo",||state(island,|a|a.todo_window.as_ref().is_some_and(|w|w.is_open()&&visible(w.hwnd))));
        let hwnd=state(island,|a|a.todo_window.as_ref().unwrap().hwnd);
        assert!(notes::todo_owns(hwnd)&&notes::todo_running());assert!(!notes::owns(hwnd));
        assert!(state(island,|a|a.notes_window.is_none()));
        assert!(!file.exists(),"launch must not create an empty store");
        #[cfg(not(feature = "store"))]
        assert_eq!(crate::platform::win_facts::window_aumid(hwnd).as_deref(), Some(notes::DetachedApp::Todo.app_id()));
        msg(island, crate::events::WM_APP_SHOW, notes::DetachedApp::Todo.show_code(), LPARAM(0));
        pump();
        assert!(notes::todo_owns(hwnd) && visible(hwnd) && !iconic(hwnd));
        full_click(island,TodoAction::Write);
        type_text(hwnd,"water synthetic plant tomorrow\r");
        wait("dated task durably written",||file.exists()&&records(&file).len()==1);
        let dated=records(&file)[0].added_ms;
        assert!(records(&file)[0].due.is_some());
        full_click(island,TodoAction::Write);
        type_text(hwnd,"synthetic beta task\r");
        wait("second task durably written",||records(&file).len()==2);
        let beta=records(&file).iter().find(|t|t.added_ms!=dated).unwrap().added_ms;
        full_click(island, TodoAction::Edit(beta, false));
        full_click(island, TodoAction::Due(crate::todo::panel::QuickDate::Tomorrow));
        full_click(island, TodoAction::Add);
        wait("quick date persisted", || records(&file).iter().any(|t| t.added_ms == beta && t.due.is_some()));
        full_click(island, TodoAction::Remove(beta, false));
        wait("removed", || records(&file).len() == 1);
        full_click(island, TodoAction::Undo);
        wait("undo restored identity and date", || records(&file).iter().any(|t| t.added_ms == beta && t.due.is_some()));
        let sealed=fs::read(&file).unwrap();
        assert!(sealed.starts_with(b"sealed:")&&!String::from_utf8_lossy(&sealed).contains("synthetic"));
        // Press/release on different controls must not change either task.
        let (_,down)=full_hit(island,TodoAction::Toggle(dated,false)).unwrap();
        let (_,up)=full_hit(island,TodoAction::Remove(beta,false)).unwrap();
        msg(hwnd,win::WM_LBUTTONDOWN,1,down);msg(hwnd,win::WM_LBUTTONUP,0,up);pump();
        assert_eq!(fs::read(&file).unwrap(),sealed,"mismatched up/down changed the file");
        full_click(island,TodoAction::Search);
        type_text(hwnd,"beta");
        // The detached input mailbox is intentionally time-budgeted. Its
        // 10ms continuation timer may outlive an otherwise empty native
        // PeekMessage loop; even one typed letter could match just beta.
        wait("search filter applied and mailbox continuation drained",||
            state(island,|a|!a.event_retry_armed&&a.deferred_event.is_none())&&
            full_hit(island,TodoAction::Toggle(beta,false)).is_some()&&
            full_hit(island,TodoAction::Toggle(dated,false)).is_none());
        type_text(hwnd,"\u{8}\u{8}\u{8}\u{8}");
        wait("all search backspaces applied and both rows restored",||
            state(island,|a|!a.event_retry_armed&&a.deferred_event.is_none())&&
            full_hit(island,TodoAction::Toggle(beta,false)).is_some()&&
            full_hit(island,TodoAction::Toggle(dated,false)).is_some());
        full_click(island,TodoAction::Edit(beta,false));
        type_text(hwnd,"!");
        full_click(island,TodoAction::CancelEdit);
        assert_eq!(fs::read(&file).unwrap(),sealed,"cancel unexpectedly persisted an edit");
        full_click(island,TodoAction::Edit(beta,false));
        type_text(hwnd,"!");
        full_click(island,TodoAction::Add);
        wait("edit saved under same stable identifier",||records(&file).iter().any(|t|t.added_ms==beta&&t.text.ends_with('!')));
        full_click(island,TodoAction::Toggle(dated,false));
        wait("completed task ACK",||records(&file).iter().any(|t|t.added_ms==dated&&t.done));
        full_click(island,TodoAction::Filter(Filter::Completed));
        assert!(full_hit(island,TodoAction::Toggle(beta,false)).is_none());
        assert!(full_hit(island,TodoAction::Toggle(dated,true)).is_some());
        let bytes=fs::read(&file).unwrap();
        full_click(island,TodoAction::ClearDone);
        assert_eq!(fs::read(&file).unwrap(),bytes,"clear must require confirmation");
        let native_frame=super::detached_parity::actual_frame(hwnd);
        let epoch=notes::open_generation(hwnd);
        // On a private desktop foreground can be denied. Don't spoof it.
        unsafe{let _=win::SetForegroundWindow(hwnd);}
        let foreground=unsafe{win::GetForegroundWindow()}==hwnd;
        dock.click_todo();pump();
        if !foreground&&!iconic(hwnd){
            assert!(visible(hwnd)&&notes::todo_running(),"background Dock click must focus, not close");
            msg(hwnd,win::WM_SYSCOMMAND,win::SC_MINIMIZE as usize,LPARAM(0));
            eprintln!("private desktop lacked foreground grant: native caption minimize exercised instead of physical foreground Dock click");
        }
        wait("minimized Todo stays owned",||iconic(hwnd));
        assert!(notes::todo_running()&&state(island,|a|a.todo_window_open()));
        dock.click_todo();
        wait("Dock restores same Todo HWND without custom effect",||{
            assert!(dock.live_proxy().is_none()&&dock.live_projection().is_none()&&dock.morphs().is_empty());
            visible(hwnd)&&!iconic(hwnd)&&state(island,|a|a.todo_window.as_ref().unwrap().hwnd==hwnd)
        });
        assert_eq!(super::detached_parity::actual_frame(hwnd),native_frame);
        assert_eq!(notes::open_generation(hwnd),epoch);
        assert!(dock.open_decks().is_empty(),"Off mode creates no warm/cold cards");
        msg(hwnd,win::WM_CLOSE,0,LPARAM(0));
        wait("caption close hides without discarding model",||!visible(hwnd)&&!notes::todo_running());
        wait("Notch is at rest before compact input",||state(island,|a|a.size==SizeClass::Collapsed&&a.shape_at_rest));
        compact_click(island,None);
        wait("compact Todo expanded",||state(island,|a|a.size==SizeClass::Expanded&&a.content_shown));
        // Full view completion is immediately visible in the original compact panel.
        compact_click(island,Some(TodoAction::ShowDone));
        compact_click(island,Some(TodoAction::Toggle(dated,true)));
        wait("same existing compact model saved",||records(&file).iter().any(|t|t.added_ms==dated&&!t.done));
        compact_click(island,Some(TodoAction::OpenFull));
        wait("compact Open Full restores same native HWND",||visible(hwnd)&&state(island,|a|a.todo_window.as_ref().unwrap().hwnd==hwnd));
        full_click(island,TodoAction::Filter(Filter::All));
        assert!(full_hit(island,TodoAction::Toggle(dated,false)).is_some());
        assert!(full_hit(island,TodoAction::Toggle(beta,false)).is_some());
        // Refuse stale external write even in the native full surface.
        fs::write(&file,b"[ ]").unwrap();
        full_click(island,TodoAction::Toggle(dated,false));
        assert_eq!(fs::read(&file).unwrap(),b"[ ]");
        full_click(island,TodoAction::Retry);
        assert!(records(&file).is_empty());
        assert_eq!(fs::read(&file).unwrap(),b"[ ]","Retry must not replay a stale write");
        msg(hwnd,win::WM_CLOSE,0,LPARAM(0));wait("final close",||!visible(hwnd));
        assert!(dock.effects().iter().all(|(_,h,_)|*h!=hwnd.0 as isize),"Todo Off native behavior should not enter Notes Casino lane");
        assert!(state(island,|a|a.notes_window.is_none()));
    });
    let input=unsafe{OpenInputDesktop(0,0,1)};
    assert_eq!(desktop_name(input),original);unsafe{CloseDesktop(input);}
    eprintln!("private Dock/Notch/Todo single model: cold launch, two sealed writes, canceled click and edit, search, stable-id edit, completion, clear confirmation, minimize/restore, compact re-open, stale-save refusal and retry");
}

