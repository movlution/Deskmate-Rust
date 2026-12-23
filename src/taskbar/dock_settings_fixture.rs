//! Real private-dock settings refresh and owned native window coverage. No Explorer,
//! appbar registration, network/audio watcher, tray takeover, or user config/data.
use super::*;
use crate::config::{ConfigHolder, BarHide};
use crate::taskbar::hide::Place;
use std::{ffi::c_void,time::{Duration,Instant}};
use windows::Win32::UI::WindowsAndMessaging as win;

#[link(name="user32")]
unsafe extern "system" {
    fn GetThreadDesktop(id:u32)->*mut c_void;
    fn OpenInputDesktop(flags:u32,inherit:i32,access:u32)->*mut c_void;
    fn CloseDesktop(h:*mut c_void)->i32;
    fn GetUserObjectInformationW(h:*mut c_void,index:i32,data:*mut c_void,len:u32,needed:*mut u32)->i32;
}
fn desktop(h:*mut c_void)->String {
    assert!(!h.is_null());
    let mut buf=[0u16;128];let mut needed=0;
    assert_ne!(unsafe{GetUserObjectInformationW(h,2,buf.as_mut_ptr().cast(),std::mem::size_of_val(&buf) as u32,&mut needed)},0);
    String::from_utf16_lossy(&buf[..buf.iter().position(|&u|u==0).unwrap_or(buf.len())])
}
struct Own(HWND);
impl Drop for Own {fn drop(&mut self){unsafe{let _=win::DestroyWindow(self.0);}}}
fn visible(hwnd:HWND)->bool{unsafe{win::IsWindowVisible(hwnd)}.as_bool()}
const FULL_CLASS: windows::core::PCWSTR=windows::core::w!("DotDeskmateQaFullscreenDummy");
unsafe extern "system" fn fullscreen_proc(hwnd:HWND,msg:u32,wp:WPARAM,lp:LPARAM)->LRESULT {
    // A top-level STATIC window deliberately passes hit testing through, even
    // when it fills the screen. The disposable popup must model an ordinary
    // app client, not a static-text transparent control.
    if msg==win::WM_NCHITTEST {return LRESULT(win::HTCLIENT as isize)}
    unsafe{win::DefWindowProcW(hwnd,msg,wp,lp)}
}
fn fullscreen_dummy(screen:RectI)->Own{
    let instance=unsafe{windows::Win32::System::LibraryLoader::GetModuleHandleW(None)}.unwrap();
    let class=win::WNDCLASSEXW{
        cbSize:std::mem::size_of::<win::WNDCLASSEXW>() as u32,
        lpfnWndProc:Some(fullscreen_proc),hInstance:instance.into(),lpszClassName:FULL_CLASS,..Default::default()
    };
    assert_ne!(unsafe{win::RegisterClassExW(&class)},0,"register owned fullscreen app class");
    Own(unsafe{win::CreateWindowExW(win::WS_EX_APPWINDOW,FULL_CLASS,windows::core::w!("Private fullscreen fixture"),
        win::WS_POPUP,screen.left,screen.top,screen.width(),screen.height(),None,None,Some(instance.into()),None)}.unwrap())
}
fn rect(hwnd:HWND)->RectI {
    let mut r=windows::Win32::Foundation::RECT::default();
    unsafe{win::GetWindowRect(hwnd,&mut r)}.unwrap();
    RectI{left:r.left,top:r.top,right:r.right,bottom:r.bottom}
}
fn pump(){
    let mut m=win::MSG::default();
    for _ in 0..96{unsafe{
        if !win::PeekMessageW(&mut m,None,0,0,win::PM_REMOVE).as_bool(){break}
        if m.message!=win::WM_QUIT{win::DispatchMessageW(&m);}
    }}
}
fn wait(why:&str,mut done:impl FnMut()->bool){
    let now=Instant::now();loop{
        pump();if done(){return}
        assert!(now.elapsed()<Duration::from_secs(6),"dock config QA timeout: {why}");
        std::thread::sleep(Duration::from_millis(8));
    }
}
fn config_text(autohide:bool,under:bool,hide:&str,shape:&str,height:f32,gap:f32)->String{
    format!("panels = [\"notes\", \"todo\"]\npanels_version = 1\n[taskbar]\npreview = true\nenabled = false\nautohide = {autohide}\nunder = {under}\nhide = \"{hide}\"\nshape = \"{shape}\"\nheight = {height}\ngap = {gap}\nwindow_effect = \"off\"\nwifi = false\nsound = false\nmic = false\nstart_menu = false\npinned = []")
}
fn inspect<T>(f:impl FnOnce(&Host)->T)->T{HOST.with_borrow(|s|f(s.as_ref().expect("isolated host")))}
fn mutate<T>(f:impl FnOnce(&mut Host)->T)->T{
    enter(|s|f(s.as_mut().expect("isolated host"))).expect("private host not reentered")
}
fn safe_host(h:&Host,hwnd:HWND){
    assert!(h.mode==Mode::Preview && h.cfg.preview && !h.cfg.enabled);
    assert!(h.takeover.is_none()&&h.pending_takeover.is_none()&&h.tray.is_none()&&h.watching.is_none());
    assert!(h.net_watch.is_none()&&h.audio.is_none()&&h.held.is_empty());
    assert_eq!(h.bars.len(),1);assert_eq!(h.bars[0].hwnd,hwnd);
    assert!(h.bars[0].appbar.held().is_none(),"fixture must never reserve actual Shell work area");
}
fn change(holder:&mut ConfigHolder,text:String,dev:&RenderDevice,tx:&EventSender,hwnd:HWND){
    assert!(holder.reload_file(Ok(text)).unwrap(),"synthetic accepted settings should change");
    let next=&holder.current;
    inspect(|h|{
        safe_host(h,hwnd);
        assert_eq!(mode_of(&next.taskbar),Some(Mode::Preview));
        assert!(same_bars(&h.cfg,&next.taskbar),"fixture must use existing-host config path, never Host::start");
        assert_eq!(h.cfg.pinned,next.taskbar.pinned);
        assert!(!next.taskbar.wifi&&!next.taskbar.mic&&!next.taskbar.sound&&!next.taskbar.start_menu);
    });
    // Same public production entry reached after successful App settings-file
    // parsing. Do not invoke App::reload_config, which also alters the real
    // user's autostart registry and source subscriptions.
    sync(next,dev,tx);
    inspect(|h|{safe_host(h,hwnd);assert_eq!(h.cfg,next.taskbar);});
}
fn track(hwnd:HWND){
    assert!(winwatch::facts(hwnd).visible);
    mutate(|h|{
        h.tasks.upsert(tasks::TaskWindow{hwnd:hwnd.0 as isize,title:"Private owned fixture".into(),aumid:None,exe:String::new()});
        h.refresh_hiding();
    });
}
fn point_of(r:RectI)->POINT{POINT{x:r.left+r.width()/2,y:r.top+r.height()/2}}
fn assert_cell(hwnd:HWND,part:BarHit)->RectI{
    let r=inspect(|h|h.bars[0].part_on_screen(part).expect("painted app cell"));
    assert!(r.width()>0&&r.height()>0);
    let mut p=point_of(r);
    assert_eq!(unsafe{win::WindowFromPoint(p)},hwnd,"actual dock HWND did not own {:?} center",part);
    assert!(unsafe{ScreenToClient(hwnd,&mut p)}.as_bool());
    assert_eq!(inspect(|h|h.bars[0].hit(p.x,p.y)),Some(part),"native geometry and app hit map disagree");
    r
}

#[test]
#[ignore="requires private non-input desktop; never starts Explorer takeover or actual shell reservation"]
fn owned_dock_settings_reload_and_fullscreen_visibility(){
    let expected=std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("private desktop guard");
    assert!(expected.starts_with("DotDeskmateQa-Notes-"));
    let ours=unsafe{GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId())};
    let input=unsafe{OpenInputDesktop(0,0,1)};let orig=desktop(input);
    assert_eq!(desktop(ours),expected);assert_ne!(orig,expected);unsafe{CloseDesktop(input);}
    let _queue=crate::ui_thread().unwrap();
    let dev=RenderDevice::new().unwrap();
    let sink=Own(crate::window::overlay::create().unwrap());let (tx,_rx)=EventSender::new(sink.0);
    let (mut holder,err)=ConfigHolder::startup(Ok(config_text(false,false,"maximized","notch",48.0,8.0)));
    assert!(err.is_none(),"fixture settings parse failed");
    notes_dock_fixture::with(&dev,&tx,|dock|{
        let bar=dock.hwnd();
        // Existing private Fixture host differs from normal settings only to
        // avoid OS services. Match the synthetic initial parsed config in
        // memory, keeping its already-created layout and physical HWND.
        mutate(|h|{
            assert!(h.takeover.is_none()&&h.tray.is_none()&&h.watching.is_none());
            h.cfg=holder.current.taskbar.clone();
            h.motion=false;
            assert!(h.draw_bar(0));
            h.bars[0].finish_reveal_without_notification().unwrap();
        });
        inspect(|h|safe_host(h,bar));
        let screen=inspect(|h|h.bars[0].monitor.rect);
        let max=Own(unsafe{win::CreateWindowExW(win::WS_EX_APPWINDOW,windows::core::w!("STATIC"),windows::core::w!("Private maximize fixture"),
            win::WS_OVERLAPPEDWINDOW,screen.left+20,screen.top+20,320,240,None,None,None,None)}.unwrap());
        unsafe{let _=win::ShowWindow(max.0,win::SW_SHOWMAXIMIZED);}
        wait("native maximized HWND",||visible(max.0)&&unsafe{win::IsZoomed(max.0)}.as_bool());
        super::reflow::exercise_owned_maximized(max.0, rect);
        track(max.0);
        let notes0=assert_cell(bar,BarHit::Notes);let todo0=assert_cell(bar,BarHit::Todo);
        assert_ne!(notes0,todo0);
        let area0=inspect(|h|h.bars[0].area);
        change(&mut holder,config_text(true,false,"maximized","notch",48.0,8.0),&dev,&tx,bar);
        assert_eq!(inspect(|h|h.cfg.hiding()),BarHide::Maximized);
        assert!(inspect(|h|h.bars[0].hiding.place()==Place::Tucked||h.bars[0].hiding.watching()),"maximized should tuck unless pointer/keyboard currently calling it");
        // Change a setting while the maximized application stays in place.
        change(&mut holder,config_text(false,false,"maximized","notch",48.0,8.0),&dev,&tx,bar);
        assert!(inspect(|h|h.cfg.keeps_room()&&h.bars[0].hiding.place()==Place::Out&&!h.bars[0].hiding.watching()));
        wait("setting change reveals physical dock without foreground notification",||visible(bar));
        assert_cell(bar,BarHit::Notes);assert_cell(bar,BarHit::Todo);
        // Size and shape changes use accepted settings, not a forced reload of
        // the entire Host, and must refresh both render and hit geometry.
        change(&mut holder,config_text(false,false,"maximized","island",66.0,16.0),&dev,&tx,bar);
        wait("geometry refresh paints same native dock",||visible(bar));
        let area1=inspect(|h|h.bars[0].area);
        let notes1=assert_cell(bar,BarHit::Notes);let todo1=assert_cell(bar,BarHit::Todo);
        assert_ne!(area1,area0,"changed effective size/gap did not reconfigure strip");
        assert_ne!(notes1,notes0,"Notes hit did not follow settings change");
        assert_ne!(todo1,todo0,"Todo hit did not follow settings change");
        assert_ne!(notes1,todo1);
        assert_eq!(inspect(|h|h.bars[0].hwnd),bar);
        // A real covering borderless popup, not a synthetic 'fullscreen'
        // boolean. Hide the maximized peer to eliminate ambiguous z-order.
        unsafe{let _=win::ShowWindow(max.0,win::SW_HIDE);}
        let full=fullscreen_dummy(screen);
        unsafe{let _=win::ShowWindow(full.0,win::SW_SHOW);win::SetWindowPos(full.0,Some(win::HWND_TOP),screen.left,screen.top,screen.width(),screen.height(),win::SWP_SHOWWINDOW|win::SWP_NOACTIVATE).unwrap();}
        assert_eq!(rect(full.0),screen);
        assert!(visible(full.0),"owned fullscreen dummy did not become visible");
        assert_eq!(unsafe{win::WindowFromPoint(point_of(screen))},full.0,"opaque fullscreen client must be genuinely hit-testable before testing the dock");
        let former=point_of(notes1);
        assert!(screen.contains(former.x,former.y),"former dock center must lie inside dummy fullscreen extent");
        track(full.0);
        wait("fullscreen hides dock",||!visible(bar));
        assert_eq!(inspect(|h|h.bars[0].hiding.place()),Place::Gone);
        assert_eq!(unsafe{win::WindowFromPoint(point_of(notes1))},full.0,"fullscreen must receive the former dock hit");
        for (auto,under,mode,shape,height,gap) in [
            (false,true,"maximized","island",66.0,16.0),
            (true,false,"always","notch",40.0,0.0),
            (true,false,"maximized","notch",48.0,8.0),
            (false,false,"maximized","notch",48.0,8.0),
        ]{
            change(&mut holder,config_text(auto,under,mode,shape,height,gap),&dev,&tx,bar);
            assert_eq!(inspect(|h|h.bars[0].hiding.place()),Place::Gone);
            assert!(!visible(bar),"configuration edit exposed fullscreen-covered Dock");
            assert_eq!(unsafe{win::WindowFromPoint(point_of(notes1))},full.0);
        }
        unsafe{let _=win::ShowWindow(full.0,win::SW_HIDE);}
        unsafe{let _=win::ShowWindow(max.0,win::SW_SHOWMAXIMIZED);}
        mutate(|h|{h.tasks.remove(full.0.0 as isize);h.refresh_hiding();});
        wait("covered fullscreen retires and maximized Dock returns",||visible(bar));
        assert_cell(bar,BarHit::Notes);assert_cell(bar,BarHit::Todo);
        assert_eq!(inspect(|h|h.bars[0].hiding.place()),Place::Out);
        // Always Allow over a normal maximized window, without reserve; this
        // deliberately differs from true fullscreen.
        change(&mut holder,config_text(false,true,"maximized","notch",48.0,8.0),&dev,&tx,bar);
        assert!(inspect(|h|!h.cfg.keeps_room()&&h.bars[0].hiding.place()==Place::Out));
        assert!(visible(bar));
        inspect(|h|safe_host(h,bar));
        eprintln!("private real HWNDs: live auto-hide/always, size+shape+gap, exact native cell hits, true fullscreen hidden across four config edits, maximized restore; no shell appbar/work area modifications");
    });
    let input=unsafe{OpenInputDesktop(0,0,1)};assert_eq!(desktop(input),orig);unsafe{CloseDesktop(input);}
}
