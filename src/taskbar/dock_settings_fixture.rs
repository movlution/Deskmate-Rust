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
// Count only delivered native minimized-size transitions for one disposable
// HWND on this private fixture thread; no global hook or foreign input.
thread_local! {
    static QA_MIN_COUNT:std::cell::Cell<(isize,u32)>=const{std::cell::Cell::new((0,0))};
}
fn watch_owned_min(hwnd:HWND){QA_MIN_COUNT.with(|c|c.set((hwnd.0 as isize,0)));}
fn owned_min_events()->u32 {QA_MIN_COUNT.with(|c|c.get().1)}
fn normal_placement(hwnd:HWND)->RectI {
    let mut p=win::WINDOWPLACEMENT{length:std::mem::size_of::<win::WINDOWPLACEMENT>() as u32,..Default::default()};
    unsafe{win::GetWindowPlacement(hwnd,&mut p)}.unwrap();
    let r=p.rcNormalPosition;RectI{left:r.left,top:r.top,right:r.right,bottom:r.bottom}
}
unsafe extern "system" fn fullscreen_proc(hwnd:HWND,msg:u32,wp:WPARAM,lp:LPARAM)->LRESULT {
    // A top-level STATIC window deliberately passes hit testing through, even
    // when it fills the screen. The disposable popup must model an ordinary
    // app client, not a static-text transparent control.
    if msg==win::WM_SIZE && wp.0==win::SIZE_MINIMIZED as usize {
        QA_MIN_COUNT.with(|c|{let (w,n)=c.get();if hwnd.0 as isize==w{c.set((w,n+1));}});
    }
    if msg==win::WM_NCHITTEST {return LRESULT(win::HTCLIENT as isize)}
    // A browser/game can retain WS_OVERLAPPEDWINDOW while removing all nonclient space.
    if msg==win::WM_NCCALCSIZE && unsafe{win::GetWindowLongPtrW(hwnd,win::GWLP_USERDATA)}==1 {return LRESULT(0)}
    unsafe{win::DefWindowProcW(hwnd,msg,wp,lp)}
}
fn register_dummy(){
    let instance=unsafe{windows::Win32::System::LibraryLoader::GetModuleHandleW(None)}.unwrap();
    let class=win::WNDCLASSEXW{
        cbSize:std::mem::size_of::<win::WNDCLASSEXW>() as u32,
        lpfnWndProc:Some(fullscreen_proc),hInstance:instance.into(),lpszClassName:FULL_CLASS,..Default::default()
    };
    assert_ne!(unsafe{win::RegisterClassExW(&class)},0,"register owned fullscreen app class");
}
fn dummy(r:RectI,style:win::WINDOW_STYLE,ex:win::WINDOW_EX_STYLE,owner:Option<HWND>)->Own{
    let instance=unsafe{windows::Win32::System::LibraryLoader::GetModuleHandleW(None)}.unwrap();
    Own(unsafe{win::CreateWindowExW(ex,FULL_CLASS,windows::core::w!("Private fullscreen fixture"),
        style,r.left,r.top,r.width(),r.height(),owner,None,Some(instance.into()),None)}.unwrap())
}
fn client_rect(hwnd: HWND)->RectI {
    let mut r=windows::Win32::Foundation::RECT::default();
    unsafe{win::GetClientRect(hwnd,&mut r)}.unwrap();
    let mut a=POINT{x:r.left,y:r.top};
    let mut b=POINT{x:r.right,y:r.bottom};
    unsafe{
        assert!(windows::Win32::Graphics::Gdi::ClientToScreen(hwnd,&mut a).as_bool());
        assert!(windows::Win32::Graphics::Gdi::ClientToScreen(hwnd,&mut b).as_bool());
    }
    RectI{left:a.x,top:a.y,right:b.x,bottom:b.y}
}
fn full_style(hwnd:HWND,screen:RectI,retain_frame:bool){
    unsafe{
        let _=win::ShowWindow(hwnd,win::SW_RESTORE);
        win::SetWindowLongPtrW(hwnd,win::GWLP_USERDATA,retain_frame as isize);
        let style=if retain_frame {win::WS_OVERLAPPEDWINDOW} else {win::WS_POPUP};
        win::SetWindowLongPtrW(hwnd,win::GWL_STYLE,(style|win::WS_VISIBLE).0 as isize);
        win::SetWindowPos(hwnd,Some(win::HWND_TOP),screen.left,screen.top,screen.width(),screen.height(),
            win::SWP_FRAMECHANGED|win::SWP_SHOWWINDOW|win::SWP_NOACTIVATE).unwrap();
    }
    wait("owned full client mapped to exact monitor",||rect(hwnd)==screen&&client_rect(hwnd)==screen);
    assert!(visible(hwnd)&&!unsafe{win::IsZoomed(hwnd)}.as_bool());
}
fn dwm_rect(hwnd:HWND)->Option<RectI>{
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute,DWMWA_EXTENDED_FRAME_BOUNDS};
    let mut r=windows::Win32::Foundation::RECT::default();
    unsafe{DwmGetWindowAttribute(hwnd,DWMWA_EXTENDED_FRAME_BOUNDS,(&raw mut r).cast(),size_of_val(&r) as u32)}.ok()?;
    Some(RectI{left:r.left,top:r.top,right:r.right,bottom:r.bottom})
}
fn html_from_maximized(hwnd:HWND,screen:RectI){
    assert!(unsafe{win::IsZoomed(hwnd)}.as_bool(),"fixture must enter HTML fullscreen from maximized, not restored");
    unsafe{
        // Model the real browser presentation contract: remove native frame
        // and popup flag, but preserve the maximized flag and maximize box.
        // WM_NCCALCSIZE makes the actual physical client cover the whole HWND.
        win::SetWindowLongPtrW(hwnd,win::GWLP_USERDATA,1);
        let style=win::WS_VISIBLE|win::WS_MAXIMIZE|win::WS_MAXIMIZEBOX|win::WS_CLIPCHILDREN|win::WS_CLIPSIBLINGS;
        win::SetWindowLongPtrW(hwnd,win::GWL_STYLE,style.0 as isize);
        win::SetWindowPos(hwnd,Some(win::HWND_TOP),screen.left,screen.top,screen.width(),screen.height(),
            win::SWP_FRAMECHANGED|win::SWP_SHOWWINDOW|win::SWP_NOACTIVATE).unwrap();
    }
    wait("HTML-from-maximized actual outer and mapped client",||rect(hwnd)==screen&&client_rect(hwnd)==screen);
    wait("HTML-from-maximized DWM physical visible bounds",||dwm_rect(hwnd)==Some(screen));
    let style=unsafe{win::GetWindowLongPtrW(hwnd,win::GWL_STYLE)} as u32;
    assert!(visible(hwnd)&&unsafe{win::IsZoomed(hwnd)}.as_bool());
    assert_ne!(style&win::WS_MAXIMIZE.0,0);
    assert_ne!(style&win::WS_MAXIMIZEBOX.0,0);
    assert_eq!(style&(win::WS_POPUP|win::WS_THICKFRAME|win::WS_CAPTION).0,0);
    eprintln!("native HTML presentation from max: style={style:#010x} IsZoomed=true outer={:?} mapped_client={:?} DWM={:?}",rect(hwnd),client_rect(hwnd),dwm_rect(hwnd));
}
fn restore_maximized(hwnd:HWND,screen:RectI){
    unsafe{
        win::SetWindowLongPtrW(hwnd,win::GWLP_USERDATA,0);
        win::SetWindowLongPtrW(hwnd,win::GWL_STYLE,(win::WS_OVERLAPPEDWINDOW|win::WS_VISIBLE).0 as isize);
        win::SetWindowPos(hwnd,Some(win::HWND_TOP),screen.left+20,screen.top+20,320,240,
            win::SWP_FRAMECHANGED|win::SWP_SHOWWINDOW|win::SWP_NOACTIVATE).unwrap();
        let _=win::ShowWindow(hwnd,win::SW_SHOWMAXIMIZED);
    }
    wait("same framed HWND maximizes normally",||visible(hwnd)&&unsafe{win::IsZoomed(hwnd)}.as_bool());
}
fn native_reveal(bar:HWND){
    wait("maximized Auto Hide tucks native Dock",||inspect(|h|h.bars[0].hiding.place()==Place::Tucked&&!h.bars[0].is_tucking()));
    let strip=inspect(|h|h.bars[0].strip());
    let mut p=point_of(strip);
    assert_eq!(unsafe{win::WindowFromPoint(p)},bar,"real tucked strip must receive native hit");
    // Feed only the owned dock the same physical edge-coordinate handler;
    // no system cursor or mouse injection on the interactive desktop.
    mutate(|h|h.on_edge_point(0,p.x,p.y));
    assert!(inspect(|h|h.bars[0].edge_touched));
    assert!(unsafe{windows::Win32::Graphics::Gdi::ScreenToClient(bar,&mut p)}.as_bool());
    let lp=LPARAM((((p.y as i16 as u16 as usize)<<16)|(p.x as i16 as u16 as usize)) as isize);
    unsafe{win::SendMessageW(bar,win::WM_LBUTTONUP,Some(WPARAM(0)),Some(lp));}
    wait("owned native edge click reveals tucked dock",||visible(bar)&&inspect(|h|h.bars[0].hiding.place()==Place::Out));
    assert!(inspect(|h|h.bars[0].hiding.watching()));
}
fn periodic_presentation_check(bar:HWND){
    // Exercise the real fallback timer after its slow cadence, without a
    // foreground, task, shell or appbar notification for the transition.
    std::thread::sleep(Duration::from_millis(DOCK_TOP_CHECK_MS+25));
    unsafe{win::SendMessageW(bar,win::WM_TIMER,Some(WPARAM(TIMER_DOCK_POINTER)),Some(LPARAM(0)));}
    pump();
}
fn shell_presentation_check(bar:HWND, entering:bool){
    // ABN_FULLSCREENAPP is a wake-up only: the real monitor/window geometry
    // still decides which Dock hides. Do not register a shell appbar.
    unsafe{win::SendMessageW(bar,WM_APP_APPBAR,Some(WPARAM(ABN_FULLSCREENAPP as usize)),Some(LPARAM(entering as isize)));}
    pump();
}
fn no_fullscreen_reveal(hwnd:HWND,screen:RectI,bar:HWND,former:POINT){
    wait("fullscreen hides real Dock",||!visible(bar)&&inspect(|h|h.bars[0].hiding.place()==Place::Gone));
    assert!(crate::window::foreground::screen_state(&crate::window::foreground::app_windows(screen),screen).0,
        "Notch and Dock must agree on actual fullscreen surface");
    assert_eq!(unsafe{win::WindowFromPoint(former)},hwnd,"fullscreen owns former Dock hit");
    let edge=point_of(inspect(|h|h.bars[0].strip()));
    mutate(|h|h.on_edge_point(0,edge.x,edge.y));
    assert!(!inspect(|h|h.bars[0].edge_touched));
    unsafe{
        for timer in [tuck::TIMER_EDGE,tuck::TIMER_AWAY,tuck::TIMER_TUCK,tuck::TIMER_REVEAL]{
            win::SendMessageW(bar,win::WM_TIMER,Some(WPARAM(timer)),Some(LPARAM(0)));
        }
        win::SendMessageW(bar,win::WM_LBUTTONUP,Some(WPARAM(0)),Some(LPARAM(0)));
    }
    pump();
    assert_eq!(inspect(|h|h.bars[0].hiding.place()),Place::Gone);
    assert!(!visible(bar),"stale edge/reveal/tuck events resurrected Dock in fullscreen");
    assert_eq!(unsafe{win::WindowFromPoint(former)},hwnd);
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
/// Match the fixture's synthetic parsed configuration on its existing private
/// HWND. Subsequent changes use the actual production sync path.
fn seed_config(h:&mut Host,cfg:&crate::config::Config){
    h.cfg=cfg.taskbar.clone();
    h.theme_profile=cfg.theme_profile_id().to_owned();
    h.arcade_theme=cfg.is_stock_balatro();
    h.arcade_start=cfg.notch_arcade_ace();
    h.set_theme(&cfg.island_dock_theme());
    for b in &mut h.bars { b.style=bar::Style::for_theme(&h.cfg,h.arcade_theme); }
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
        h.tasks.upsert(winwatch::task(hwnd).expect("native private task description"));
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
            seed_config(h,&holder.current);
            assert!(!h.arcade_theme&&!h.bars[0].style.arcade&&!h.bars[0].style.casino,
                "ordinary neutral Dock fixture does not silently use Balatro");
            assert_eq!(h.cfg.window_effect,crate::config::WindowEffect::Off);
            h.motion=false;
            assert!(h.draw_bar(0));
            h.bars[0].finish_reveal_without_notification().unwrap();
        });
        inspect(|h|safe_host(h,bar));
        let screen=inspect(|h|h.bars[0].monitor.rect);
        register_dummy();
        let max=dummy(RectI{left:screen.left+20,top:screen.top+20,right:screen.left+340,bottom:screen.top+260},win::WS_OVERLAPPEDWINDOW,win::WS_EX_APPWINDOW,None);
        unsafe{let _=win::ShowWindow(max.0,win::SW_SHOWMAXIMIZED);}
        wait("native maximized HWND",||visible(max.0)&&unsafe{win::IsZoomed(max.0)}.as_bool());
        super::reflow::exercise_owned_maximized(max.0, rect);
        track(max.0);
        let notes0=assert_cell(bar,BarHit::Notes);let todo0=assert_cell(bar,BarHit::Todo);
        assert_ne!(notes0,todo0);
        let area0=inspect(|h|h.bars[0].area);
        // Same live preview messages used by the real Settings window, before
        // mouse-up. Verify native hit geometry and unchanged committed space.
        use crate::settings::dock_preview::{Metric, Request, Sample};
        let mut previews = 0;
        crate::settings::window::owned_dock_slider_gesture(&dev, &holder.current, |request| {
            match request {
                Request::Preview(sample) => {
                    preview_metric(Request::Preview(sample));
                    inspect(|h| {
                        safe_host(h, bar);
                        assert!(h.bars[0].previewing);
                        assert_eq!(h.cfg.height_set(), holder.current.taskbar.height_set());
                        assert_eq!(h.bars[0].reservation_area(&h.cfg), area0);
                        assert_ne!(h.bars[0].area, area0);
                    });
                    assert_cell(bar, BarHit::Notes);
                    previews += 1;
                }
                end @ Request::End { .. } => preview_metric(end),
            }
        });
        assert_eq!(previews, 3);
        assert_eq!(inspect(|h| h.bars[0].area), area0);
        assert!(!inspect(|h| h.bars[0].previewing));
        assert_cell(bar, BarHit::Notes);
        // A release may arrive before the final timer; normal config sync must
        // still retire a preview and publish the exact committed size.
        preview_metric(Request::Preview(Sample { metric: Metric::Height, base:48.0,value:56.0,theme:holder.current.theme_profile_id().to_owned() }));
        assert!(inspect(|h|h.bars[0].previewing));
        change(&mut holder,config_text(false,false,"maximized","notch",50.0,8.0),&dev,&tx,bar);
        assert!(!inspect(|h|h.bars[0].previewing));
        assert_eq!(inspect(|h|h.cfg.height_set()),50.0);
        change(&mut holder,config_text(false,false,"maximized","notch",48.0,8.0),&dev,&tx,bar);
        assert_eq!(inspect(|h|h.bars[0].area),area0);

        // Change only visual profile while both have exactly the same
        // persisted height/gap. A reentrant stale sample or End must not
        // be admitted, nor cancel the new theme's live scrub.
        let old_theme=holder.current.theme_profile_id().to_owned();
        let other=if old_theme=="light"{"glass"}else{"light"};
        let sample_for=|theme:&str,value|Request::Preview(Sample{metric:Metric::Height,base:48.0,value,theme:theme.to_owned()});
        let end_for=|theme:&str|Request::End{reload:false,theme:theme.to_owned()};
        preview_metric(sample_for(&old_theme,56.0));
        assert!(inspect(|h|h.bars[0].previewing));
        let switched=format!("theme = \"{other}\"\n{}",config_text(false,false,"maximized","notch",48.0,8.0));
        change(&mut holder,switched,&dev,&tx,bar);
        let new_theme=holder.current.theme_profile_id().to_owned();
        assert_ne!(new_theme,old_theme);
        inspect(|h|{
            safe_host(h,bar);
            assert_eq!(h.theme_profile,new_theme);
            assert_eq!(h.cfg.height_set(),48.0);
            assert!(!h.bars[0].previewing);
            assert_eq!(h.bars[0].area,area0);
            assert_eq!(h.bars[0].reservation_area(&h.cfg),area0);
        });
        preview_metric(sample_for(&old_theme,62.0));
        assert!(!inspect(|h|h.bars[0].previewing),"stale equal-base profile rejected by actual Host");
        preview_metric(sample_for(&new_theme,54.0));
        let new_area=inspect(|h|{safe_host(h,bar);assert!(h.bars[0].previewing);h.bars[0].area});
        assert_ne!(new_area,area0);
        preview_metric(end_for(&old_theme));
        preview_metric(sample_for(&old_theme,62.0));
        inspect(|h|{
            safe_host(h,bar);
            assert!(h.bars[0].previewing,"stale End or sample did not clear new profile scrub");
            assert_eq!(h.bars[0].area,new_area);
            assert_eq!(h.bars[0].reservation_area(&h.cfg),area0);
        });
        preview_metric(end_for(&new_theme));
        assert!(!inspect(|h|h.bars[0].previewing));
        assert_eq!(inspect(|h|h.bars[0].area),area0);
        assert_cell(bar,BarHit::Notes);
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
        // Auto Hide normal maximize exposes the real edge strip. Reveal it
        // by a native message to that exact HWND, then enter fullscreen on
        // the SAME app window without replacing its TaskList identity.
        change(&mut holder,config_text(true,false,"maximized","island",66.0,16.0),&dev,&tx,bar);
        native_reveal(bar);
        let former=point_of(assert_cell(bar,BarHit::Notes));
        let task_id=max.0.0 as isize;
        assert!(inspect(|h|h.tasks.window(task_id).is_some()));
        full_style(max.0,screen,false);
        // Deliberately miss task, foreground, location and shell messages.
        // The real 250ms fallback must sample the unchanged task HWND.
        periodic_presentation_check(bar);
        no_fullscreen_reveal(max.0,screen,bar,former);
        assert!(inspect(|h|h.tasks.window(task_id).is_some()));
        for (auto,under,mode,shape,height,gap) in [
            (false,true,"maximized","island",66.0,16.0),
            (true,false,"always","notch",40.0,0.0),
            (true,false,"maximized","notch",48.0,8.0),
            (false,false,"maximized","notch",48.0,8.0),
        ]{
            change(&mut holder,config_text(auto,under,mode,shape,height,gap),&dev,&tx,bar);
            no_fullscreen_reveal(max.0,screen,bar,former);
        }
        // A custom-drawn frame may retain the normal style yet use the
        // whole monitor as client area via WM_NCCALCSIZE.
        full_style(max.0,screen,true);
        assert_ne!(unsafe{win::GetWindowLongPtrW(max.0,win::GWL_STYLE)} as u32&win::WS_CAPTION.0,0);
        shell_presentation_check(bar,true);
        no_fullscreen_reveal(max.0,screen,bar,former);
        restore_maximized(max.0,screen);
        // Same task identity and title, normal window notification only.
        unsafe{win::SendMessageW(bar,WM_APP_TASKS,Some(WPARAM(task_id as usize)),Some(LPARAM(0)));}
        pump();
        wait("framed maximized same HWND restores Always Show Dock",||visible(bar)&&inspect(|h|h.bars[0].hiding.place()==Place::Out));
        assert!(!crate::window::foreground::screen_state(&crate::window::foreground::app_windows(screen),screen).0);
        assert_cell(bar,BarHit::Notes);assert_cell(bar,BarHit::Todo);
        // Normal maximized window is the negative control. Even on a
        // monitor whose work area is the whole screen, a native framed
        // maximum is not a presentation (border/outer overhang or client
        // exclusion is retained).
        assert!(unsafe{win::IsZoomed(max.0)}.as_bool());
        assert_ne!(unsafe{win::GetWindowLongPtrW(max.0,win::GWL_STYLE)} as u32&win::WS_THICKFRAME.0,0);
        eprintln!("native normal maximize: outer={:?} mapped_client={:?} DWM={:?}",rect(max.0),client_rect(max.0),dwm_rect(max.0));
        html_from_maximized(max.0,screen);
        periodic_presentation_check(bar);
        no_fullscreen_reveal(max.0,screen,bar,former);
        // Switching modes while the already-maximized HTML surface retains
        // its zoom flag must not make the Dock or its edge strip visible.
        change(&mut holder,config_text(true,false,"maximized","notch",48.0,8.0),&dev,&tx,bar);
        no_fullscreen_reveal(max.0,screen,bar,former);
        change(&mut holder,config_text(false,false,"maximized","notch",48.0,8.0),&dev,&tx,bar);
        no_fullscreen_reveal(max.0,screen,bar,former);
        restore_maximized(max.0,screen);
        unsafe{win::SendMessageW(bar,WM_APP_TASKS,Some(WPARAM(task_id as usize)),Some(LPARAM(0)));}
        pump();
        wait("exit HTML fullscreen returns ordinary maximized Dock",||visible(bar)&&inspect(|h|h.bars[0].hiding.place()==Place::Out));
        assert!(!crate::window::foreground::screen_state(&crate::window::foreground::app_windows(screen),screen).0);
        assert_cell(bar,BarHit::Notes);assert_cell(bar,BarHit::Todo);
        // Fullscreen can be presented in a separate owner-associated popup
        // with NO independent task button (e.g. a game or browser video).
        // Never register it in TaskList; use actual owner + native bounds.
        let owned=dummy(screen,win::WS_POPUP,win::WS_EX_TOOLWINDOW|win::WS_EX_NOACTIVATE,Some(max.0));
        unsafe{win::SetWindowPos(owned.0,Some(win::HWND_TOP),screen.left,screen.top,screen.width(),screen.height(),
            win::SWP_SHOWWINDOW|win::SWP_NOACTIVATE).unwrap();}
        assert!(visible(owned.0)&&client_rect(owned.0)==screen);
        assert!(winwatch::task(owned.0).is_none(),"owned fullscreen surface must not have a task chip");
        assert!(inspect(|h|h.tasks.window(owned.0.0 as isize).is_none()));
        shell_presentation_check(bar,true);
        no_fullscreen_reveal(owned.0,screen,bar,former);
        unsafe{let _=win::ShowWindow(owned.0,win::SW_HIDE);}
        // Also miss exit notification: hidden bar must recover periodically.
        periodic_presentation_check(bar);
        wait("owned fullscreen popup hidden -> Dock restored",||visible(bar)&&inspect(|h|h.bars[0].hiding.place()==Place::Out));
        assert_cell(bar,BarHit::Notes);assert_cell(bar,BarHit::Todo);
        // Fullscreen -> maximized Auto Hide returns to an edge strip,
        // never Gone; the same native reveal works a second time.
        change(&mut holder,config_text(true,false,"maximized","notch",48.0,8.0),&dev,&tx,bar);
        native_reveal(bar);
        change(&mut holder,config_text(false,false,"maximized","notch",48.0,8.0),&dev,&tx,bar);
        // Always Allow over a normal maximized window, without reserve; this
        // deliberately differs from true fullscreen.
        change(&mut holder,config_text(false,true,"maximized","notch",48.0,8.0),&dev,&tx,bar);
        assert!(inspect(|h|!h.cfg.keeps_room()&&h.bars[0].hiding.place()==Place::Out));
        assert!(visible(bar));
        inspect(|h|safe_host(h,bar));
        // New/reconnected monitor (or initial startup) can be painted while
        // a fullscreen app is already presenting. No synthetic task for it.
        let first_full=dummy(screen,win::WS_POPUP,win::WS_EX_APPWINDOW,None);
        unsafe{win::SetWindowPos(first_full.0,Some(win::HWND_TOP),screen.left,screen.top,screen.width(),screen.height(),
            win::SWP_SHOWWINDOW|win::SWP_NOACTIVATE).unwrap();}
        assert_eq!(client_rect(first_full.0),screen);
        assert!(inspect(|h|h.tasks.window(first_full.0.0 as isize).is_none()));
        let rebuilt=mutate(|h|{
            let monitor=h.bars[0].monitor.clone();
            h.bars.clear();
            h.add_bars(vec![monitor]);
            assert_eq!(h.bars.len(),1);
            let fresh=&h.bars[0];
            // Inspect before leaving this host call, before a native timer,
            // queue flush or post-paint refresh can repair an incorrect show.
            assert_eq!(fresh.hiding.place(),Place::Gone);
            assert!(!visible(fresh.hwnd),"first paint published Dock above an existing fullscreen app");
            assert!(fresh.ready_for_takeover(),"intentionally hidden initial paint must be healthy");
            fresh.hwnd
        });
        assert_eq!(unsafe{win::WindowFromPoint(former)},first_full.0);
        inspect(|h|safe_host(h,rebuilt));
        no_fullscreen_reveal(first_full.0,screen,rebuilt,former);
        unsafe{let _=win::ShowWindow(first_full.0,win::SW_HIDE);}
        periodic_presentation_check(rebuilt);
        wait("initial fullscreen hidden bar recovers when presentation ends",||visible(rebuilt)&&inspect(|h|h.bars[0].hiding.place()==Place::Out));
        assert_cell(rebuilt,BarHit::Notes);assert_cell(rebuilt,BarHit::Todo);
        inspect(|h|safe_host(h,rebuilt));
        eprintln!("private real HWNDs: live auto-hide/always, size+shape+gap, native edge reveal, same HWND popup and retained-style fullscreen; owned non-task popup; stale timers cannot reveal, four config edits, maximized restore, initial/rebuilt bar hidden before first publish and recovers; no shell appbar/work area modifications");
    });
    let input=unsafe{OpenInputDesktop(0,0,1)};assert_eq!(desktop(input),orig);unsafe{CloseDesktop(input);}
}





// Keep the same physical Dock and its native message dispatcher across every
// speed. The test samples actual compositor completion and overlay expiry;
// timing tolerances include scheduler latency, not a synthetic forced settle.
#[test]
#[ignore="private non-input desktop, real Dock pace/compositor and no shell reservation"]
fn owned_dock_animation_paces_and_live_changes(){
    use crate::config::BarSpeed;
    let expected=std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("private desktop guard");
    assert!(expected.starts_with("DotDeskmateQa-Notes-"));
    let ours=unsafe{GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId())};
    let input=unsafe{OpenInputDesktop(0,0,1)};let original=desktop(input);
    assert_eq!(desktop(ours),expected);assert_ne!(original,expected);unsafe{CloseDesktop(input);}
    let _queue=crate::ui_thread().unwrap();let dev=RenderDevice::new().unwrap();
    let sink=Own(crate::window::overlay::create().unwrap());let(tx,_rx)=EventSender::new(sink.0);
    let settings=|speed:&str,auto:bool|format!("theme = \"balatro\"\n{}\nspeed = \"{}\"",config_text(auto,false,"maximized","notch",48.0,8.0).replace("window_effect = \"off\"","window_effect = \"casino\""),speed);
    let (mut holder,err)=ConfigHolder::startup(Ok(settings("normal",false)));assert!(err.is_none());
    notes_dock_fixture::with(&dev,&tx,|dock|{
        let bar=dock.hwnd();
        mutate(|h|{seed_config(h,&holder.current);h.motion=true;
            assert!(h.arcade_theme&&h.bars[0].style.arcade);
            assert_eq!(h.cfg.window_effect,crate::config::WindowEffect::Casino);
            assert!(h.draw_bar(0));h.bars[0].finish_reveal_without_notification().unwrap();});
        inspect(|h|safe_host(h,bar));
        let screen=dock.monitor_rect();register_dummy();
        let max=dummy(RectI{left:screen.left+60,top:screen.top+60,right:screen.left+400,bottom:screen.top+300},win::WS_OVERLAPPEDWINDOW,win::WS_EX_APPWINDOW,None);
        unsafe{let _=win::ShowWindow(max.0,win::SW_SHOWMAXIMIZED);}
        wait("private paced maximized app",||visible(max.0)&&unsafe{win::IsZoomed(max.0)}.as_bool());
        track(max.0);
        let mut deck_times=Vec::new();let mut reveal_times=Vec::new();
        for (name,speed) in [("calm",BarSpeed::Calm),("normal",BarSpeed::Normal),("quick",BarSpeed::Quick)]{
            change(&mut holder,settings(name,false),&dev,&tx,bar);
            assert_eq!(inspect(|h|h.cfg.speed),speed);
            let cell=assert_cell(bar,BarHit::Task(0));
            let began=Instant::now();
            assert!(dock.repeat_external_deal(0));
            let decks=dock.open_decks();assert_eq!(decks.len(),1);
            let (overlay,anchor,owner,cards,remaining,_)=decks[0];
            let duration=(720.0*speed.pace()).round() as u64;
            assert_eq!((anchor,owner,cards),(cell,None,3));
            assert!(visible(overlay)&&remaining<=duration+30&&remaining+180>=duration);
            std::thread::sleep(Duration::from_millis(duration/3));pump();
            assert!(visible(overlay),"three-card compositor still visible at paced mid-point");
            assert_eq!(dock.open_decks()[0].1,cell);assert_cell(bar,BarHit::Task(0));
            wait("paced actual deck hide timer",||!visible(overlay)&&dock.open_decks().is_empty());
            let elapsed=began.elapsed().as_millis() as u64;
            assert!(elapsed+40>=duration&&elapsed<duration+550,"{name} deck elapsed {elapsed}, expected {duration}");
            deck_times.push(elapsed);

            change(&mut holder,settings(name,true),&dev,&tx,bar);
            wait("paced actual tuck completes",||inspect(|h|h.bars[0].hiding.place()==Place::Tucked&&!h.bars[0].is_tucking()));
            let began=Instant::now();native_reveal(bar);
            let reveal_ms=(160.0*speed.pace()).round() as u64;
            let rest=inspect(|h|h.bars[0].current_dock());
            let slot=assert_cell(bar,BarHit::Task(0));
            assert!(!inspect(|h|h.bars[0].can_zoom()),"first native reveal must still own its animation");
            // An obsolete compositor completion or timer may already be
            // queued: neither can settle the current generation early.
            let token=inspect(|h|h.bars[0].visual.animation_token());
            unsafe{
                win::SendMessageW(bar,WM_APP_ANIM_DONE,Some(WPARAM(token.wrapping_sub(1))),Some(LPARAM(0)));
                win::SendMessageW(bar,win::WM_TIMER,Some(WPARAM(tuck::TIMER_REVEAL)),Some(LPARAM(0)));
            }
            assert!(!inspect(|h|h.bars[0].can_zoom()));
            std::thread::sleep(Duration::from_millis(reveal_ms/4));pump();
            assert_eq!(inspect(|h|h.bars[0].current_dock()),rest);
            assert_eq!(assert_cell(bar,BarHit::Task(0)),slot);
            wait("actual paced native reveal compositor completion",||inspect(|h|h.bars[0].can_zoom()));
            let elapsed=began.elapsed().as_millis() as u64;
            // Distinguish actual completion from the much longer watchdog.
            assert!(elapsed+40>=reveal_ms&&elapsed<reveal_ms+400,"{name} reveal elapsed {elapsed}, expected {reveal_ms}");
            reveal_times.push(elapsed);
            change(&mut holder,settings(name,false),&dev,&tx,bar);
        }
        assert!(deck_times[0]>deck_times[1]&&deck_times[1]>deck_times[2],"{deck_times:?}");
        assert!(reveal_times[0]>reveal_times[2],"{reveal_times:?}");
        // Changing speed while a cold deck is visible preserves its original
        // identity and elapsed duration; the next gesture uses the new pace.
        change(&mut holder,settings("calm",false),&dev,&tx,bar);
        assert!(dock.repeat_external_deal(0));let old=dock.open_decks()[0];
        std::thread::sleep(Duration::from_millis(70));pump();
        change(&mut holder,settings("quick",false),&dev,&tx,bar);
        let live=dock.open_decks()[0];
        assert_eq!((live.0,live.1),(old.0,old.1));assert!(live.4<old.4&&live.4>432);
        wait("original calm deck settles despite quick preference",||!visible(old.0)&&dock.open_decks().is_empty());
        assert!(dock.repeat_external_deal(0));let next=dock.open_decks()[0];assert!(next.4<=462);
        dock.set_motion(false);
        assert!(!visible(next.0)&&dock.open_decks().is_empty());
        assert!(!dock.repeat_external_deal(0));
        change(&mut holder,settings("quick",true),&dev,&tx,bar);
        native_reveal(bar);
        assert!(inspect(|h|h.bars[0].can_zoom()),"reduced motion reveals complete hit surface immediately");
        assert_cell(bar,BarHit::Task(0));inspect(|h|safe_host(h,bar));
        eprintln!("native pace: Calm/Normal/Quick deck ms={deck_times:?}, reveal ms={reveal_times:?}; live speed retained ongoing deck, next accelerated; stale callback/timer rejected; reduced motion snapped");
    });
    let input=unsafe{OpenInputDesktop(0,0,1)};assert_eq!(desktop(input),original);unsafe{CloseDesktop(input);}
}



/// External pinned and unpinned windows: real native minimize/restore,
/// exact private Dock cells, immediate native dispatch and confirmed
/// three-card local Snap cues. Only external shell/foreground fallback is stubbed.
#[test]
#[ignore="private non-input desktop; own real Win32 windows, no shell activation or work-area changes"]
fn owned_external_three_card_morph_exact_slots_and_immediate_native_restore(){
    use crate::config::BarSpeed;
    let expected=std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("private desktop guard");
    assert!(expected.starts_with("DotDeskmateQa-Notes-"));
    let ours=unsafe{GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId())};
    let input=unsafe{OpenInputDesktop(0,0,1)};let original=desktop(input);
    assert_eq!(desktop(ours),expected);assert_ne!(original,expected);unsafe{CloseDesktop(input);}
    let _queue=crate::ui_thread().unwrap();let dev=RenderDevice::new().unwrap();
    let sink=Own(crate::window::overlay::create().unwrap());let(tx,_rx)=EventSender::new(sink.0);
    let settings=|speed:&str|format!("theme = \"balatro\"\n{}\nspeed = \"{}\"",config_text(false,false,"maximized","notch",48.0,8.0)
        .replace("window_effect = \"off\"","window_effect = \"casino\"")
        .replace("pinned = []","pinned = [\"qa-morph-pin-a.lnk\", \"qa-morph-pin-b.lnk\"]"),speed);
    let(mut holder,err)=ConfigHolder::startup(Ok(settings("normal")));assert!(err.is_none());
    notes_dock_fixture::with(&dev,&tx,|dock|{
        let bar=dock.hwnd();let screen=dock.monitor_rect();register_dummy();
        let pinned=dummy(RectI{left:screen.left+60,top:screen.top+60,right:screen.left+420,bottom:screen.top+340},win::WS_OVERLAPPEDWINDOW,win::WS_EX_APPWINDOW,None);
        let unpinned=dummy(RectI{left:screen.left+470,top:screen.top+60,right:screen.left+790,bottom:screen.top+300},win::WS_OVERLAPPEDWINDOW,win::WS_EX_APPWINDOW,None);
        unsafe{let _=win::ShowWindow(pinned.0,win::SW_SHOWNOACTIVATE);let _=win::ShowWindow(unpinned.0,win::SW_SHOWNOACTIVATE);}
        assert!(visible(pinned.0)&&visible(unpinned.0));
        let raw1=pinned.0.0 as isize;let raw2=unpinned.0.0 as isize;
        mutate(|h|{
            seed_config(h,&holder.current);h.motion=true;
            assert!(h.arcade_theme&&h.bars[0].style.arcade);
            assert_eq!(h.cfg.window_effect,crate::config::WindowEffect::Casino);
            h.tasks.set_pins(vec![
                tasks::PinKeys{aumid:None,exe:Some("qa-morph-twins".into())},
                tasks::PinKeys{aumid:Some("qa-morph-twins".into()),exe:Some("qa-pinned-window.exe".into())},
            ]);
            h.tasks.upsert(tasks::TaskWindow{hwnd:raw1,title:"owned pinned QA".into(),aumid:Some("qa-morph-twins".into()),exe:"qa-pinned-window.exe".into()});
            h.tasks.upsert(tasks::TaskWindow{hwnd:raw2,title:"owned unpinned QA".into(),aumid:None,exe:"qa-unpinned-window.exe".into()});
            h.native_motion=window_motion::Observer::owned_fixture(bar);
            assert!(h.draw_bar(0));h.bars[0].finish_reveal_without_notification().unwrap();
            h.seed_native_window(raw1);h.seed_native_window(raw2);
            assert_eq!(h.tasks.group_of(raw1),Some(1));
            assert_eq!(h.tasks.group_of(raw2),Some(2));
            assert_eq!(h.tasks.groups()[0].key,h.tasks.groups()[1].key);
        });
        inspect(|h|safe_host(h,bar));
        let twin=assert_cell(bar,BarHit::Task(0));
        let cell1=assert_cell(bar,BarHit::Task(1));
        let cell2=assert_cell(bar,BarHit::Task(2));
        let first=window_motion::snapshot(raw1).unwrap();let second=window_motion::snapshot(raw2).unwrap();
        let frame1=first.frame.unwrap().rect;let frame2=second.frame.unwrap().rect;
        let act=|target:HWND,anchor:Option<RectI>|{
            let dispatched=std::rc::Rc::new(std::cell::Cell::new(0u32));
            let counter=dispatched.clone();
            let started=Instant::now();
            mutate(|h|{
                assert!(winwatch::is_minimized(target.0 as isize));
                h.fixture_focus_with_casino(target.0 as isize,0,anchor,move |raw|{
                    assert_eq!(raw,target.0 as isize,"only exact owned fixture HWND receives native restore");
                    assert_eq!(counter.get(),0,"dispatch exactly once");
                    counter.set(1);
                    // Native action does not inspect or borrow the host.
                    unsafe{let _=win::ShowWindow(target,win::SW_RESTORE);}
                });
                assert_eq!(dispatched.get(),1,"native restore has already dispatched on return; no visual prelude");
                assert!(!winwatch::is_minimized(target.0 as isize));
                assert!(h.fixture_live_proxy().is_none());
            });
            eprintln!("Snap native synchronous callback returned in {}us",started.elapsed().as_micros());
            assert!(dock.live_projection().is_none());
            dispatched
        };
        let clean=||{
            assert!(dock.live_proxy().is_none()&&dock.live_projection().is_none());
            assert!(dock.open_decks().is_empty()&&!dock.wave_active());
            dock.morphs().is_empty()
        };
        let local_cue=|anchor:RectI,opening:bool,duration:u64|->HWND{
            wait("exact Snap local lane",||dock.morphs().iter().any(|(_,a,f,o,c,_)|*a==anchor&&f.is_none()&&*o==opening&&*c==3));
            let all=dock.morphs();assert_eq!(all.len(),1,"one local three-card cue, not a duplicate native window");
            let (layer,slot,frame,open,cards,remaining)=all[0];
            assert_eq!((slot,frame,open,cards),(anchor,None,opening,3));
            assert!(visible(layer)&&remaining>0&&remaining<=duration+32,"selected speed + timer guard");
            assert!(remaining+200>=duration,"local cue has not silently used a shorter old duration");
            let ex=unsafe{win::GetWindowLongPtrW(layer,win::GWL_EXSTYLE)} as u32;
            assert_eq!(ex&(win::WS_EX_TRANSPARENT|win::WS_EX_NOACTIVATE|win::WS_EX_LAYERED).0,
                (win::WS_EX_TRANSPARENT|win::WS_EX_NOACTIVATE|win::WS_EX_LAYERED).0);
            let bounds=rect(layer);let scale=inspect(|h|h.bars[0].monitor.scale);
            let max_margin=(anchor.width().min(anchor.height()) as f32*2.0+16.0*scale).ceil() as i32;
            assert!(bounds.left>=screen.left&&bounds.top>=screen.top&&bounds.right<=screen.right&&bounds.bottom<=screen.bottom);
            assert!(bounds.left>=anchor.left-max_margin&&bounds.top>=anchor.top-max_margin
                &&bounds.right<=anchor.right+max_margin&&bounds.bottom<=anchor.bottom+max_margin,"local viewport: {bounds:?} vs {anchor:?}");
            assert!(bounds.contains(anchor.left+anchor.width()/2,anchor.top+anchor.height()/2));
            assert!(dock.open_decks().is_empty()&&!dock.wave_active()&&dock.live_proxy().is_none()&&dock.live_projection().is_none());
            layer
        };
        let finish_cue=|why:&str,layer:HWND,ms:u64|{
            let from=Instant::now();
            wait(why,||clean()&&!visible(layer));
            let elapsed=from.elapsed().as_millis();
            assert!(elapsed+300>=u128::from(ms),"local cue expired far earlier than selected pace: {elapsed}ms vs {ms}ms");
            eprintln!("{why}: observed cleanup after {elapsed}ms (watchdog/poll timing, not compositor FPS)");
        };

        // Wrong same-key pin is still a valid native action, not a cue at
        // the sibling's icon. Explicit anchor mismatch never invents a slot.
        mutate(|h|h.minimize_with_card(raw1,0,Some(twin)));
        wait("wrong twin still minimizes correctly",||winwatch::is_minimized(raw1));
        let until=Instant::now()+Duration::from_millis(600);
        while Instant::now()<until {pump();assert!(clean());std::thread::sleep(Duration::from_millis(8));}
        let wrong=act(pinned.0,Some(twin));
        assert_eq!(wrong.get(),1);assert!(clean());
        assert_eq!(window_motion::snapshot(raw1).unwrap().frame.unwrap().rect,frame1);

        // Validate real native frame + placement before/after, both directions,
        // all speeds, exact pinned twin and unpinned cells, one local lane.
        for (name,speed) in [("calm",BarSpeed::Calm),("normal",BarSpeed::Normal),("quick",BarSpeed::Quick)]{
            change(&mut holder,settings(name),&dev,&tx,bar);
            let min_ms=(530.0*speed.pace()).round() as u64;
            let open_ms=(750.0*speed.pace()).round() as u64;
            for (target,peer,raw,identity,frame,cell) in [
                (pinned.0,unpinned.0,raw1,first.identity,frame1,cell1),
                (unpinned.0,pinned.0,raw2,second.identity,frame2,cell2),
            ]{
                assert_eq!(window_motion::snapshot(raw).unwrap().identity,identity);
                let original_normal=normal_placement(target);
                let count=|kind:&str|dock.effects().iter().filter(|(k,w,r)|k==kind&&*w==raw&&*r==cell).count();
                let observed=count("minimize");
                watch_owned_min(target);
                mutate(|h|h.minimize_with_card(raw,0,Some(cell)));
                wait("native iconic before reverse Snap",||winwatch::is_minimized(raw));
                let min_layer=local_cue(cell,false,min_ms);
                assert_eq!(owned_min_events(),1);
                assert_eq!(normal_placement(target),original_normal);
                assert_eq!(count("minimize"),observed+1);
                assert!(visible(peer)&&!winwatch::is_minimized(peer.0 as isize));
                // Observe the complete reverse cue in alternate windows;
                // elsewhere require a rapid interruption by native restore.
                if raw==raw1 {finish_cue("native reverse Snap settles",min_layer,min_ms);}
                let before_restore=count("restore");
                let dispatch=act(target,Some(cell));
                assert_eq!(dispatch.get(),1);
                let warm=local_cue(cell,true,open_ms);
                assert_eq!(count("restore"),before_restore+1);
                if warm!=min_layer {assert!(!visible(min_layer));}
                let native=window_motion::snapshot(raw).unwrap();
                assert_eq!(native.identity,identity);
                assert_eq!(native.frame.unwrap().rect,frame);
                assert_eq!(normal_placement(target),original_normal);
                assert_eq!(owned_min_events(),1);
                assert!(visible(peer)&&!winwatch::is_minimized(peer.0 as isize));
                // During art, actual native frame stays fixed; no GPU window proxy.
                let opened=Instant::now();
                wait("native full normal frame unaffected throughout local Snap",||{
                    assert_eq!(dispatch.get(),1);
                    assert!(dock.live_proxy().is_none()&&dock.live_projection().is_none());
                    assert_eq!(window_motion::snapshot(raw).unwrap().frame.unwrap().rect,frame);
                    assert_eq!(normal_placement(target),original_normal);
                    assert_eq!(count("restore"),before_restore+1);
                    clean()&&!visible(warm)
                });
                assert!(opened.elapsed().as_millis()+300>=u128::from(open_ms));
                assert_eq!(owned_min_events(),1);
                assert_eq!(assert_cell(bar,BarHit::Task(if raw==raw1{1}else{2})),cell);
                eprintln!("Snap {name}: base durations min={min_ms}ms open={open_ms}ms; native frame {frame:?} unchanged");
            }
        }

        // Both external slot types get one focus dispatch. Only background
        // windows get a reveal, with no minimize or placement change.
        for (raw,cell,frame) in [(raw1,cell1,frame1),(raw2,cell2,frame2)] {
            let background=window_motion::root_foreground()!=Some(raw);
            let n=dock.effects().len();
            let focus=std::rc::Rc::new(std::cell::Cell::new(0u32));let count=focus.clone();
            mutate(|h|{
                assert!(!winwatch::is_minimized(raw));
                h.fixture_focus_with_casino(raw,0,Some(cell),move |w|{assert_eq!(w,raw);count.set(count.get()+1);});
            });
            assert_eq!(focus.get(),1);
            if background {
                let layer=local_cue(cell,true,450);
                finish_cue("background activation",layer,450);
            }
            assert_eq!(window_motion::snapshot(raw).unwrap().frame.unwrap().rect,frame);
            assert!(clean());assert_eq!(dock.effects().len(),n+usize::from(background));
        }

        // Missing real hit target, even with an existing task model:
        // restore immediately with no guessed art.
        mutate(|h|h.minimize_with_card(raw1,0,Some(cell1)));
        wait("source minimized for missing-slot fallback",||winwatch::is_minimized(raw1));
        let local=local_cue(cell1,false,318);
        finish_cue("settle before slot removal",local,318);
        let missing=mutate(|h|{
            let k=h.bars[0].hits.iter().position(|(_,hit)|*hit==BarHit::Task(1)).unwrap();
            let old=h.bars[0].hits.remove(k);
            let n=std::rc::Rc::new(std::cell::Cell::new(0u32));let counter=n.clone();
            h.fixture_focus_with_casino(raw1,0,Some(cell1),move |w|{
                assert_eq!(w,raw1);counter.set(counter.get()+1);
                unsafe{let _=win::ShowWindow(HWND(w as *mut _),win::SW_RESTORE);}
            });
            h.bars[0].hits.insert(k,old);
            n
        });
        assert_eq!(missing.get(),1);assert!(!winwatch::is_minimized(raw1));assert!(clean());

        // True semantic loss after native dispatch: a pinned slot can remain
        // drawn while its now-untracked target is absent. Art must retire.
        mutate(|h|h.minimize_with_card(raw1,0,Some(cell1)));
        wait("native iconic before active-slot loss",||winwatch::is_minimized(raw1));
        let _=local_cue(cell1,false,318);
        let removed=act(pinned.0,Some(cell1));let old=local_cue(cell1,true,450);
        mutate(|h|{
            assert!(h.tasks.remove(raw1));
            h.redraw_all();
            h.validate_local_reveal();
        });
        wait("removed target cancels local art",||clean()&&!visible(old));
        assert_eq!(removed.get(),1);assert!(!winwatch::is_minimized(raw1));
        mutate(|h|{
            h.tasks.upsert(tasks::TaskWindow{hwnd:raw1,title:"owned pinned QA".into(),aumid:Some("qa-morph-twins".into()),exe:"qa-pinned-window.exe".into()});
            h.redraw_all();h.seed_native_window(raw1);
        });
        assert_eq!(assert_cell(bar,BarHit::Task(1)),cell1);
        let quiet=Instant::now()+Duration::from_millis(500);
        while Instant::now()<quiet {pump();assert!(clean());assert_eq!(removed.get(),1);std::thread::sleep(Duration::from_millis(6));}

        // Two deliberate restores of different windows, each once. The
        // second warm cue supersedes the first; both actual windows remain.
        mutate(|h|h.minimize_with_card(raw1,0,Some(cell1)));
        wait("first superseded source iconic",||winwatch::is_minimized(raw1));
        let old=local_cue(cell1,false,318);finish_cue("first reverse finishes",old,318);
        mutate(|h|h.minimize_with_card(raw2,0,Some(cell2)));
        wait("second superseded source iconic",||winwatch::is_minimized(raw2));
        let old=local_cue(cell2,false,318);finish_cue("second reverse finishes",old,318);
        let first_restore=act(pinned.0,Some(cell1));let first_layer=local_cue(cell1,true,450);
        let second_restore=act(unpinned.0,Some(cell2));let second_layer=local_cue(cell2,true,450);
        if first_layer!=second_layer {assert!(!visible(first_layer));}
        wait("superseding warm cue cleans, no native replay",||{
            assert_eq!((first_restore.get(),second_restore.get()),(1,1));
            assert!(!winwatch::is_minimized(raw1)&&!winwatch::is_minimized(raw2));
            clean()&&!visible(second_layer)
        });
        assert_eq!(window_motion::snapshot(raw1).unwrap().frame.unwrap().rect,frame1);
        assert_eq!(window_motion::snapshot(raw2).unwrap().frame.unwrap().rect,frame2);

        // Live pace setting keeps the accepted current cue, whereas changing
        // layout invalidates its anchor and must never replay the native action.
        change(&mut holder,settings("calm"),&dev,&tx,bar);
        mutate(|h|h.minimize_with_card(raw1,0,Some(cell1)));
        wait("native iconic before paced Snap",||winwatch::is_minimized(raw1));
        let _=local_cue(cell1,false,795);
        let paced=act(pinned.0,Some(cell1));
        let layer=local_cue(cell1,true,1125);
        let before=dock.morphs()[0].5;
        std::thread::sleep(Duration::from_millis(75));pump();
        change(&mut holder,settings("quick"),&dev,&tx,bar);
        let during=dock.morphs();assert_eq!(during.len(),1);
        assert_eq!((during[0].0,during[0].1),(layer,cell1));
        assert!(during[0].5<=before+32&&during[0].5>450,"running Calm fan not restarted/accelerated");
        assert_eq!(paced.get(),1);
        let taller=settings("quick").replace("height = 48","height = 56");
        assert_ne!(taller,settings("quick"));
        change(&mut holder,taller,&dev,&tx,bar);
        wait("config invalidates local Snap art",||clean()&&!visible(layer));
        assert_eq!(paced.get(),1);
        assert_eq!(window_motion::snapshot(raw1).unwrap().frame.unwrap().rect,frame1);
        change(&mut holder,settings("quick"),&dev,&tx,bar);
        assert_eq!(assert_cell(bar,BarHit::Task(1)),cell1);
        assert_eq!(assert_cell(bar,BarHit::Task(2)),cell2);

        // Reduced motion immediately removes local feedback, and default
        // native movement remains even with no custom visuals.
        mutate(|h|h.minimize_with_card(raw1,0,Some(cell1)));
        wait("native source iconic before accessibility cancellation",||winwatch::is_minimized(raw1));
        let _=local_cue(cell1,false,318);
        let once=act(pinned.0,Some(cell1));let layer=local_cue(cell1,true,450);
        dock.set_motion(false);
        wait("reduced motion hides current lane",||clean()&&!visible(layer));
        assert_eq!(once.get(),1);
        mutate(|h|h.minimize_with_card(raw1,0,Some(cell1)));
        wait("reduced native minimize",||winwatch::is_minimized(raw1));
        let reduced=act(pinned.0,Some(cell1));
        let until=Instant::now()+Duration::from_millis(800);
        while Instant::now()<until {pump();assert!(clean());assert_eq!(reduced.get(),1);std::thread::sleep(Duration::from_millis(8));}
        assert_eq!(window_motion::snapshot(raw1).unwrap().frame.unwrap().rect,frame1);

        // Simulate the asynchronous native receipt deterministically: the
        // dispatch callback consumes the request without changing HWND state
        // until the test explicitly delivers the native restore. No second tap
        // may redispatch or re-deal a local warm fan during the iconic receipt.
        dock.set_motion(true);
        mutate(|h|h.minimize_with_card(raw1,0,Some(cell1)));
        wait("repeated-click source iconic",||winwatch::is_minimized(raw1));
        let _=local_cue(cell1,false,318);
        let received=std::rc::Rc::new(std::cell::Cell::new(0u32));
        let hit=received.clone();
        let restores=dock.effects().iter().filter(|(k,w,_)|k=="restore"&&*w==raw1).count();
        mutate(|h|{
            h.fixture_focus_with_casino(raw1,0,Some(cell1),move |w|{assert_eq!(w,raw1);hit.set(hit.get()+1);});
            assert_eq!(received.get(),1,"first request dispatches immediately");
            h.fixture_focus_with_casino(raw1,0,Some(cell1),|_|panic!("second click dispatched again"));
            h.fixture_focus_with_casino(raw1,0,Some(cell1),|_|panic!("third click dispatched again"));
            assert!(h.fixture_live_proxy().is_none());
        });
        assert!(winwatch::is_minimized(raw1)&&received.get()==1);
        let warm=local_cue(cell1,true,450);
        assert_eq!(dock.effects().iter().filter(|(k,w,_)|k=="restore"&&*w==raw1).count(),restores+1);
        unsafe{let _=win::ShowWindow(pinned.0,win::SW_RESTORE);}
        wait("delayed real native receipt leaves no duplicate card",||received.get()==1&&!winwatch::is_minimized(raw1)&&clean()&&!visible(warm));
        assert_eq!(window_motion::snapshot(raw1).unwrap().frame.unwrap().rect,frame1);

        // Preserve maximize / restore-to-maximized semantics and normal
        // placement. Native HWND owns all geometry, not a custom proxy.
        unsafe{let _=win::ShowWindow(pinned.0,win::SW_SHOWMAXIMIZED);}
        wait("framed private window maximized",||window_motion::snapshot(raw1).is_some_and(|s|s.identity==first.identity&&s.state==window_motion::State::Maximized));
        let max_frame=window_motion::snapshot(raw1).unwrap().frame.unwrap().rect;
        let max_normal=normal_placement(pinned.0);
        watch_owned_min(pinned.0);mutate(|h|h.minimize_with_card(raw1,0,Some(cell1)));
        wait("maximized becomes iconic",||winwatch::is_minimized(raw1));
        let _=local_cue(cell1,false,318);
        let max_restore=act(pinned.0,Some(cell1));let warm=local_cue(cell1,true,450);
        wait("native maximized with same exact bounds",||max_restore.get()==1&&window_motion::snapshot(raw1).is_some_and(|s|s.state==window_motion::State::Maximized&&s.frame.unwrap().rect==max_frame)&&clean()&&!visible(warm));
        assert_eq!(normal_placement(pinned.0),max_normal);assert_eq!(owned_min_events(),1);

        // Windows/native initiated (not Dock) restore is observation only.
        mutate(|h|h.seed_native_window(raw2));
        unsafe{let _=win::ShowWindow(unpinned.0,win::SW_MINIMIZE);}
        assert!(winwatch::is_minimized(raw2));mutate(|h|h.seed_native_window(raw2));
        unsafe{let _=win::ShowWindow(unpinned.0,win::SW_RESTORE);}
        assert!(!winwatch::is_minimized(raw2));
        let f=window_motion::snapshot(raw2).unwrap().frame.unwrap();assert_eq!(f.rect,frame2);
        let seen=dock.effects().len();
        mutate(|h|{
            h.native_window_changed(raw2,window_motion::Signal::Geometry);
            h.play_confirmed_title_motion(raw2,window_motion::Kind::Restore,f.rect,None,f.screen,f.scale,
                Some(window_motion::Anchor{bar:bar.0 as isize,rect:cell2}));
        });
        let until=Instant::now()+Duration::from_millis(520);
        while Instant::now()<until {pump();assert!(clean());std::thread::sleep(Duration::from_millis(6));}
        assert!(!dock.effects()[seen..].iter().any(|(k,w,_)|k=="restore"&&*w==raw2));

        // Fullscreen over a live local lane hides art; neither native action
        // nor a suppressed minimize/restore can paint over presentation.
        mutate(|h|h.minimize_with_card(raw2,0,Some(cell2)));
        wait("presentation test source iconic",||winwatch::is_minimized(raw2));
        let _=local_cue(cell2,false,318);
        let before=act(unpinned.0,Some(cell2));let art=local_cue(cell2,true,450);
        let cover=dummy(screen,win::WS_POPUP,win::WS_EX_APPWINDOW,None);
        unsafe{win::SetWindowPos(cover.0,Some(win::HWND_TOP),screen.left,screen.top,screen.width(),screen.height(),
            win::SWP_SHOWWINDOW|win::SWP_NOACTIVATE).unwrap();}
        assert_eq!(client_rect(cover.0),screen);
        shell_presentation_check(bar,true);
        wait("fullscreen suppresses Dock and warm cards",||!visible(bar)&&inspect(|h|h.bars[0].hiding.place()==Place::Gone)&&clean()&&!visible(art));
        assert_eq!(before.get(),1);
        let n=dock.effects().len();watch_owned_min(unpinned.0);
        mutate(|h|h.minimize_with_card(raw2,0,Some(cell2)));
        wait("suppressed target still minimized",||winwatch::is_minimized(raw2));
        let restored=act(unpinned.0,Some(cell2));
        let until=Instant::now()+Duration::from_millis(800);
        while Instant::now()<until {pump();assert!(clean());assert_eq!(restored.get(),1);std::thread::sleep(Duration::from_millis(8));}
        assert_eq!(owned_min_events(),1);
        assert!(!dock.effects()[n..].iter().any(|(k,w,_)|(k=="minimize"||k=="restore")&&*w==raw2));
        unsafe{let _=win::ShowWindow(cover.0,win::SW_HIDE);}
        shell_presentation_check(bar,false);
        wait("return from fullscreen without replay",||visible(bar)&&inspect(|h|h.bars[0].hiding.place()==Place::Out)&&clean());
        assert_eq!(window_motion::snapshot(raw2).unwrap().frame.unwrap().rect,frame2);
        assert_eq!(restored.get(),1);
        inspect(|h|safe_host(h,bar));
        eprintln!("native Snap: pinned twin/unpinned, synchronous restore, exact physical frame/placement, local 3-card reverse/forward at three speeds, missing anchor, receipt dedup, live settings/geometry/reduced-motion/presentation cancellation; no DWM content projection or ShellExecute/SendInput");
    });
    let input=unsafe{OpenInputDesktop(0,0,1)};assert_eq!(desktop(input),original);unsafe{CloseDesktop(input);}
}

