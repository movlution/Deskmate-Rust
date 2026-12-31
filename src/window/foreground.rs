//! Watches the windows so the island can hide (fullscreen) or go slim
//! (maximized window underneath).
//!
//! Out-of-context WinEvent hooks, delivered on the UI thread:
//! - `EVENT_SYSTEM_FOREGROUND`, system-wide;
//! - windows being minimised or brought back, system-wide: a game left with
//!   Alt+Tab goes a moment after another window has come to the front;
//! - `EVENT_OBJECT_LOCATIONCHANGE`, scoped to the foreground window's
//!   process only (a system-wide one would fire on every mouse move).
//!
//! Each relevant event posts `WM_APP_FOREGROUND`; the app re-evaluates then.

use std::cell::Cell;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromRect, MonitorFromWindow};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, EnumWindows, GA_ROOTOWNER, GetAncestor, GetClientRect, GW_HWNDPREV, GetForegroundWindow, GetWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowArranged, IsWindowVisible, IsZoomed, OBJID_WINDOW, PostMessageW, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    GUI_INMOVESIZE, GUITHREADINFO, GWL_STYLE, GetGUIThreadInfo, GetWindowTextLengthW, WS_CAPTION, WS_THICKFRAME, WS_MAXIMIZEBOX, WS_POPUP,
};
use windows::core::BOOL;

use crate::events::WM_APP_FOREGROUND;
use crate::layout::RectI;
use crate::monitors::{is_desktop, is_fullscreen, presents_fullscreen, client_presents_fullscreen};
use crate::platform::explorer::IGNORED_SHELL_CLASSES as IGNORED_CLASSES;
use crate::platform::win_facts::{WinFacts, counts_as_task, window_facts as facts};

thread_local! {
    static TARGET: Cell<isize> = const { Cell::new(0) };
    static POSTED: Cell<bool> = const { Cell::new(false) };
    static FG_HOOK: Cell<isize> = const { Cell::new(0) };
    static MIN_HOOK: Cell<isize> = const { Cell::new(0) };
    static LOC_HOOK: Cell<isize> = const { Cell::new(0) };
    static LOC_PID: Cell<u32> = const { Cell::new(0) };
}

/// Windows looked at above one of ours; all of them are topmost ones.
const ABOVE_MOST: usize = 64;

/// Whether another app's window is in front of `hwnd` and over `ours`
/// (physical px). Some apps keep their main window always on top (BrowserOS
/// does), and among such windows the one put in front last is on top, so
/// it can cover the island or the dock even after they were raised.
pub fn covered(hwnd: HWND, ours: RectI) -> bool {
    covered_by(hwnd, ours, false)
}

/// The notch may also be obscured by a floating editor pane that Windows
/// deliberately omits from the dock. Use only the painted notch's bounds.
pub fn notch_covered(hwnd: HWND, painted: RectI) -> bool {
    covered_by(hwnd, painted, true)
}

fn covered_by(hwnd: HWND, ours: RectI, notch: bool) -> bool {
    let me = unsafe { GetCurrentProcessId() };
    let mut above = unsafe { GetWindow(hwnd, GW_HWNDPREV) };
    for _ in 0..ABOVE_MOST {
        let Ok(w) = above else { break };
        if w.is_invalid() {
            break;
        }
        if covers(w, ours, me, notch) {
            return true;
        }
        above = unsafe { GetWindow(w, GW_HWNDPREV) };
    }
    false
}

/// Whether `w` is an app's window, not ours, shown over `ours`. Menus,
/// tooltips and the like are no app's window and are left on top.
fn covers(w: HWND, ours: RectI, me: u32, notch: bool) -> bool {
    unsafe {
        if !IsWindowVisible(w).as_bool() || IsIconic(w).as_bool() {
            return false;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(w, Some(&mut pid));
        let mut r = RECT::default();
        if pid == me || GetWindowRect(w, &mut r).is_err() {
            return false;
        }
        let outer = RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
        if !outer.overlaps(&ours) || (notch && !visible_bounds(w, outer).overlaps(&ours)) {
            return false;
        }
        let f = facts(w);
        counts_as_task(&f) || (notch && floating_editor_window(&f, has_caption(window_style(w)), GetWindowTextLengthW(w) > 0))
    }
}

fn window_style(w: HWND) -> u32 {
    unsafe { GetWindowLongPtrW(w, GWL_STYLE) as u32 }
}

fn has_caption(style: u32) -> bool {
    style & WS_CAPTION.0 == WS_CAPTION.0
}

fn normal_frame(style: u32) -> bool {
    has_caption(style) || style & WS_THICKFRAME.0 != 0
}

pub(crate) fn frame_flags(hwnd: HWND) -> (bool, bool) {
    let style = window_style(hwnd);
    (normal_frame(style), style & WS_POPUP.0 != 0 && style & WS_MAXIMIZEBOX.0 == 0)
}

fn floating_editor_window(f: &WinFacts, caption: bool, titled: bool) -> bool {
    f.visible && !f.cloaked && !f.deleted && (f.owned || f.tool) && caption && titled
}

/// Physical pixels, excluding invisible resize borders. Some windows don't
/// expose this DWM attribute; the frame-style guard still applies to them.
pub(crate) fn visible_bounds(w: HWND, outer: RectI) -> RectI {
    crate::platform::dwm::extended_frame_bounds(w).unwrap_or(outer)
}

/// A native move/size gesture already belongs to the app under the notch.
/// Do not open the notch when a title bar is dragged through its hover zone.
pub fn moving_or_sizing() -> bool {
    let mut info = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    unsafe { GetGUIThreadInfo(0, &mut info) }.is_ok() && info.flags.0 & GUI_INMOVESIZE.0 != 0
}

/// An app's window on the island's screen.
#[derive(Clone, Debug, PartialEq)]
pub struct AppWindow {
    pub rect: RectI,
    pub class: String,
    pub zoomed: bool,
    /// An ordinary resizable frame or title bar, even on an oversized window.
    pub framed: bool,
    pub game_popup: bool,
}

/// (fullscreen, maximized) for a screen showing `windows`, front one first.
/// Only apps count: Start, Windows' key popups, menus and our own windows
/// come and go over a maximised window without uncovering it.
pub fn screen_state(windows: &[AppWindow], screen: RectI) -> (bool, bool) {
    let fills = |w: &AppWindow| presents_fullscreen(w.rect, screen, &w.class, w.zoomed, w.framed, w.game_popup);
    // What is behind the desktop can't be seen.
    let windows = windows.split(|w| is_desktop(&w.class)).next().unwrap_or_default();
    (windows.first().is_some_and(fills), windows.iter().any(|w| w.zoomed || fills(w)))
}

/// Actual client coverage in physical screen coordinates (our process is
/// per-monitor DPI-aware). ClientToScreen returns BOOL even at screen origin.
pub(crate) fn physical_client_bounds(hwnd: HWND) -> Option<RectI> {
    let mut r=RECT::default();
    unsafe { GetClientRect(hwnd,&mut r).ok()?; }
    let mut a=POINT{x:r.left,y:r.top};
    let mut b=POINT{x:r.right,y:r.bottom};
    if !unsafe{ClientToScreen(hwnd,&mut a)}.as_bool() || !unsafe{ClientToScreen(hwnd,&mut b)}.as_bool() {return None;}
    (b.x>a.x&&b.y>a.y).then_some(RectI{left:a.x,top:a.y,right:b.x,bottom:b.y})
}

#[derive(Clone)]
pub(crate) struct WindowSample {
    pub hwnd: HWND,
    monitor:HMONITOR,
    pub monitor_id:String,
    pub app:AppWindow,
    pub snapped:bool,
    outer:RectI,
    client:Option<RectI>,
    task:bool,
    presentation_candidate:bool,
    focused:bool,
}

fn pid(hwnd:HWND)->u32 {
    let mut p=0;unsafe{GetWindowThreadProcessId(hwnd,Some(&mut p));}p
}

/// Owned/tool/noactivate presentation surface may not have its own Dock
/// button. It still belongs to a real visible root-owner app of the same
/// process. Never broaden this exception to arbitrary shell/overlay windows.
fn real_owner(hwnd:HWND)->bool {
    let root=unsafe{GetAncestor(hwnd,GA_ROOTOWNER)};
    if root.is_invalid()||root==hwnd||pid(root)!=pid(hwnd)||unsafe{IsIconic(root)}.as_bool(){return false}
    counts_as_task(&facts(root))
}

/// Notch and Dock both look at the windows in the same turn of the message
/// loop; one `EnumWindows` pass serves both. Never reused for longer, so a
/// later event always sees fresh windows.
#[cfg(not(test))]
const SCAN_SHARE_MS: u128 = 12;

#[cfg(not(test))]
thread_local! {
    static LAST_SCAN: std::cell::RefCell<Option<(std::time::Instant, Vec<WindowSample>)>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn scan_windows()->Vec<WindowSample>{
    #[cfg(not(test))]
    {
        let shared=LAST_SCAN.with_borrow(|c|c.as_ref().filter(|(at,_)|at.elapsed().as_millis()<SCAN_SHARE_MS).map(|(_,s)|s.clone()));
        if let Some(s)=shared{return s}
        let fresh=scan_windows_now();
        LAST_SCAN.with_borrow_mut(|c|*c=Some((std::time::Instant::now(),fresh.clone())));
        fresh
    }
    #[cfg(test)]
    scan_windows_now()
}

fn scan_windows_now()->Vec<WindowSample>{
    struct Walk { focused:HWND, root:HWND, me:u32, monitors:std::collections::HashMap<isize,String>, screens:Vec<RectI>, found:Vec<WindowSample> }
    unsafe extern "system" fn each(hwnd:HWND, lp:LPARAM)->BOOL{
        let walk=unsafe{&mut *(lp.0 as *mut Walk)};
        if !unsafe{IsWindowVisible(hwnd)}.as_bool()||unsafe{IsIconic(hwnd)}.as_bool(){return BOOL(1)}
        let f=facts(hwnd);
        if !f.visible||f.cloaked{return BOOL(1)}
        // Do not mistake our own full-monitor picker, drag/card animation, glow or preview windows for applications.
        let editor=matches!(f.class.as_str(),"DeskmateNotes"|"DeskmateTodo"|"DeskmateSettings");
        if pid(hwnd)==walk.me && !editor && (!cfg!(test)||f.class.starts_with("Deskmate")) {return BOOL(1)}
        let desktop=is_desktop(&f.class);
        let task=counts_as_task(&f);
        let excluded=IGNORED_CLASSES.contains(&f.class.as_str());
        let focused=hwnd==walk.focused||hwnd==walk.root;
        let candidate=!excluded && (task||focused||real_owner(hwnd));
        if !desktop&&!task&&!candidate{return BOOL(1)}
        let mut r=RECT::default();
        if unsafe{GetWindowRect(hwnd,&mut r)}.is_err(){return BOOL(1)}
        let outer=RectI{left:r.left,top:r.top,right:r.right,bottom:r.bottom};
        if outer.width()<=0||outer.height()<=0{return BOOL(1)}
        let rect=if desktop{outer}else{visible_bounds(hwnd,outer)};
        let monitor=unsafe{MonitorFromWindow(hwnd,MONITOR_DEFAULTTONEAREST)};
        let monitor_id=if let Some(id)=walk.monitors.get(&(monitor.0 as isize)){id.clone()}else{
            let Some(info)=crate::monitors::info_for(monitor) else{return BOOL(1)};
            walk.monitors.insert(monitor.0 as isize,info.id.clone());info.id
        };
        let (framed,game_popup)=frame_flags(hwnd);
        let client=if candidate && walk.screens.iter().any(|&screen|is_fullscreen(rect,screen,"")) {physical_client_bounds(hwnd)} else{None};
        walk.found.push(WindowSample{hwnd,monitor,monitor_id,
            app:AppWindow{rect,class:f.class,zoomed:unsafe{IsZoomed(hwnd)}.as_bool(),framed,game_popup},
            snapped:unsafe{IsWindowArranged(hwnd)}.as_bool(),outer,client,task,presentation_candidate:candidate,focused});
        BOOL(1)
    }
    let focused=unsafe{GetForegroundWindow()};
    let root=if focused.is_invalid(){focused}else{unsafe{GetAncestor(focused,GA_ROOTOWNER)}};
    let mut walk=Walk{focused,root,me:unsafe{GetCurrentProcessId()},monitors:Default::default(),screens:crate::monitors::enumerate().into_iter().map(|m|m.rect).collect(),found:Vec::new()};
    unsafe{let _=EnumWindows(Some(each),LPARAM(&mut walk as *mut Walk as isize));}
    walk.found
}

pub(crate) struct ProjectedWindow { pub app:AppWindow, pub snapped:bool }

/// Project one native snapshot onto a particular monitor. A full presentation
/// can span monitors or be absent from the Alt+Tab/Dock list. Focus of a true
/// covering app outranks a small topmost task overlay on that same monitor;
/// a raised desktop still stops the scan and a foreground app on another
/// monitor never makes a local background window foreground.
pub(crate) fn screen_windows(samples:&[WindowSample],screen:RectI)->Vec<ProjectedWindow>{
    let r=RECT{left:screen.left,top:screen.top,right:screen.right,bottom:screen.bottom};
    let monitor=unsafe{MonitorFromRect(&r,MONITOR_DEFAULTTONEAREST)};
    project_samples(samples,screen,monitor,crate::monitors::physical_workarea(monitor))
}
fn project_samples(samples:&[WindowSample],screen:RectI,monitor:HMONITOR,work:Option<RectI>)->Vec<ProjectedWindow>{
    let mut projected=Vec::new();
    let mut front_full=None;
    let mut desktop_seen=false;
    for s in samples {
        let raw=&s.app;
        if is_desktop(&raw.class){
            if is_fullscreen(raw.rect,screen,""){
                desktop_seen=true;
                projected.push(ProjectedWindow{app:raw.clone(),snapped:false});
            }
            continue
        }
        let full=s.presentation_candidate&&client_presents_fullscreen(raw.rect,Some(s.outer),s.client,screen,work,&raw.class,raw.zoomed,raw.framed,raw.game_popup);
        if !(full||(s.task&&s.monitor==monitor)){continue}
        let mut app=raw.clone();
        if full {
            // Downstream policy operates on proven presentation facts, not
            // an OEM/game class allowlist or the raw maximize flag.
            app.zoomed=false;app.framed=false;
            if s.focused&&!desktop_seen&&front_full.is_none(){front_full=Some(projected.len());}
        } else if presents_fullscreen(raw.rect,screen,&raw.class,raw.zoomed,raw.framed,raw.game_popup){
            // Do not let legacy flags override the failed physical-client test.
            app.framed=true;
        }
        projected.push(ProjectedWindow{app,snapped:s.snapped});
    }
    if let Some(i)=front_full.filter(|i|*i>0){let item=projected.remove(i);projected.insert(0,item);}
    projected
}

/// Shared native observation used by the Notch and Dock.
pub fn app_windows(screen:RectI)->Vec<AppWindow>{
    screen_windows(&scan_windows(),screen).into_iter().map(|s|s.app).collect()
}
fn post() {
    let h = TARGET.with(|t| t.get());
    if h != 0 && !POSTED.replace(true) {
        if unsafe { PostMessageW(Some(HWND(h as *mut _)), WM_APP_FOREGROUND, WPARAM(0), LPARAM(0)) }.is_err() {
            POSTED.set(false);
        }
    }
}

/// A shell fullscreen notification can wake the same coalesced observer.
pub(crate) fn request_recheck() { post(); }

pub(crate) fn received() { POSTED.set(false); }

#[cfg(test)]
pub(crate) fn qa_post(hwnd: HWND) -> bool {
    TARGET.set(hwnd.0 as isize);
    post();
    POSTED.get()
}

#[cfg(test)]
pub(crate) fn qa_pending() -> bool { POSTED.get() }

/// A nested native loop deferred a state-only foreground message.
pub(crate) fn repost() { received(); post(); }

/// Re-scopes the location hook to the current foreground window's process.
fn rehook_location() {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
        if pid == LOC_PID.with(|p| p.get()) && LOC_HOOK.with(|h| h.get()) != 0 {
            return;
        }
        let old = LOC_HOOK.with(|h| h.replace(0));
        if old != 0 {
            let _ = UnhookWinEvent(HWINEVENTHOOK(old as *mut _));
        }
        LOC_PID.with(|p| p.set(pid));
        if pid == 0 {
            return;
        }
        let h = SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, None, Some(on_event), pid, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        LOC_HOOK.with(|c| c.set(h.0 as isize));
    }
}

unsafe extern "system" fn on_event(_hook: HWINEVENTHOOK, event: u32, hwnd: HWND, id_object: i32, id_child: i32, _thread: u32, _time: u32) {
    if event == EVENT_SYSTEM_FOREGROUND {
        rehook_location();
        post();
        return;
    }
    if event == EVENT_SYSTEM_MINIMIZESTART || event == EVENT_SYSTEM_MINIMIZEEND {
        post();
        return;
    }
    // Location: only the foreground window itself, not carets/cursors/children.
    if id_object == OBJID_WINDOW.0 && id_child == 0 && hwnd == unsafe { GetForegroundWindow() } {
        post();
    }
}

/// Starts watching; events go to `hwnd` as `WM_APP_FOREGROUND`.
pub fn start(hwnd: HWND) {
    if TARGET.replace(hwnd.0 as isize) != hwnd.0 as isize { POSTED.set(false); }
    if FG_HOOK.with(|h| h.get()) != 0 {
        return;
    }
    unsafe {
        let h = SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        FG_HOOK.with(|c| c.set(h.0 as isize));
        let h = SetWinEventHook(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        MIN_HOOK.with(|c| c.set(h.0 as isize));
    }
    rehook_location();
}

/// Stops watching (hide_in_fullscreen and dodge both off, or shutdown).
pub fn stop() {
    TARGET.set(0);
    POSTED.set(false);
    for hook in [&FG_HOOK, &MIN_HOOK, &LOC_HOOK] {
        let old = hook.with(|h| h.replace(0));
        if old != 0 {
            unsafe {
                let _ = UnhookWinEvent(HWINEVENTHOOK(old as *mut _));
            }
        }
    }
    LOC_PID.with(|p| p.set(0));
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: RectI = RectI { left: 0, top: 0, right: 1920, bottom: 1080 };

    fn app(rect: RectI, zoomed: bool) -> AppWindow {
        AppWindow { rect, class: "App".into(), zoomed, framed: zoomed, game_popup: false }
    }

    #[test]
    fn a_small_window_in_front_does_not_uncover_a_maximised_one() {
        let max = app(RectI { left: -8, top: -8, right: 1928, bottom: 1088 }, true);
        let small = app(RectI { left: 400, top: 200, right: 900, bottom: 600 }, false);
        assert_eq!(screen_state(&[max.clone()], SCREEN), (false, true));
        assert_eq!(screen_state(&[small.clone(), max], SCREEN), (false, true));
        assert_eq!(screen_state(&[small], SCREEN), (false, false));
        assert_eq!(screen_state(&[], SCREEN), (false, false));
    }

    #[test]
    fn only_the_app_in_front_is_fullscreen() {
        let full = app(SCREEN, false);
        let small = app(RectI { left: 400, top: 200, right: 900, bottom: 600 }, false);
        assert_eq!(screen_state(&[full.clone(), small.clone()], SCREEN), (true, true));
        assert_eq!(screen_state(&[small, full], SCREEN), (false, true));
    }

    #[test]
    fn a_restored_captioned_editor_never_counts_as_fullscreen() {
        // An ordinary Unity-like title bar overlaps the notch and the
        // editor happens to be slightly bigger than its monitor.
        let small = RectI { left: 400, top: 0, right: 1550, bottom: 820 };
        let oversized = RectI { left: -8, top: -8, right: 1928, bottom: 1088 };
        for r in [small, SCREEN, oversized] {
            assert_eq!(screen_state(&[AppWindow { framed: true, ..app(r, false) }], SCREEN), (false, false));
        }
        assert_eq!(screen_state(&[app(SCREEN, false)], SCREEN), (true, true));
        assert_eq!(screen_state(&[app(SCREEN, true)], SCREEN), (false, true));
        assert_eq!(screen_state(&[app(small, false)], SCREEN), (false, false));
    }

    #[test]
    fn a_frameless_native_maximize_is_not_a_game_presentation() {
        let plain_max = AppWindow { framed: false, ..app(SCREEN, true) };
        let game = AppWindow { game_popup: true, class: "UnityWndClass".into(), ..plain_max.clone() };
        assert_eq!(screen_state(&[plain_max], SCREEN), (false, true));
        assert_eq!(screen_state(&[game], SCREEN), (true, true));
    }

    #[test]
    fn fullscreen_bounds_are_local_to_the_selected_physical_monitor() {
        let secondary = RectI { left: -2560, top: -320, right: 0, bottom: 1120 };
        let almost = RectI { bottom: secondary.bottom - 1, ..secondary };
        assert_eq!(screen_state(&[app(secondary, false)], secondary), (true, true));
        assert_eq!(screen_state(&[app(almost, false)], secondary), (false, false));
        assert_eq!(screen_state(&[app(secondary, false)], SCREEN), (false, false));
    }

    #[test]
    fn physical_projection_uses_local_focus_owner_surface_and_desktop_barrier(){
        let mon=HMONITOR(1isize as *mut _);
        let other=HMONITOR(2isize as *mut _);
        let make=|r,monitor,task,focused,class:&str|WindowSample{
            hwnd:HWND::default(),monitor,monitor_id:String::new(),
            app:AppWindow{rect:r,class:class.into(),zoomed:false,framed:false,game_popup:false},
            snapped:false,outer:r,client:Some(r),task,presentation_candidate:!is_desktop(class),focused
        };
        let state=|s:&[WindowSample],m|screen_state(&project_samples(s,SCREEN,m,None).into_iter().map(|w|w.app).collect::<Vec<_>>(),SCREEN);
        let small=RectI{right:SCREEN.right/2,bottom:SCREEN.bottom/2,..SCREEN};
        assert_eq!(state(&[make(small,mon,true,false,"App"),make(SCREEN,mon,false,true,"OwnedPopup")],mon),(true,true));
        assert_eq!(state(&[make(small,mon,true,true,"App"),make(SCREEN,mon,false,false,"OwnedPopup")],mon),(false,true));
        assert_eq!(state(&[make(SCREEN,mon,false,false,"WorkerW"),make(SCREEN,mon,true,true,"Game")],mon),(false,false));
        let far=RectI{left:SCREEN.right,right:SCREEN.right+SCREEN.width(),..SCREEN};
        assert_eq!(state(&[make(far,other,false,true,"OwnedPopup")],mon),(false,false));
    }
    #[test]
    fn framed_editor_panes_can_cover_the_notch_but_untitled_menus_cannot() {
        assert!(normal_frame(WS_CAPTION.0));
        assert!(normal_frame(WS_THICKFRAME.0));
        assert!(!normal_frame(0));
        let pane = WinFacts { visible: true, owned: true, tool: true, ..Default::default() };
        assert!(!counts_as_task(&pane));
        assert!(floating_editor_window(&pane, true, true));
        assert!(!floating_editor_window(&pane, false, true));
        assert!(!floating_editor_window(&pane, true, false));
        assert!(!floating_editor_window(&WinFacts { cloaked: true, ..pane }, true, true));
    }

    #[test]
    fn nothing_behind_the_lifted_desktop_counts() {
        // "Show desktop": a game isn't minimised, the desktop comes before it.
        let desktop = AppWindow { class: "Progman".into(), ..app(SCREEN, false) };
        let full = app(SCREEN, false);
        let max = app(SCREEN, true);
        assert_eq!(screen_state(&[desktop.clone(), full.clone(), max.clone()], SCREEN), (false, false));
        assert_eq!(screen_state(&[full, desktop.clone()], SCREEN), (true, true));
        assert_eq!(screen_state(&[max, desktop], SCREEN), (false, true));
    }
}
