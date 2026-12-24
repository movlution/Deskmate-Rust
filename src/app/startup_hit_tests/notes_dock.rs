//! Exercises the shipped Dock  App mailbox  single Notes window/model route.
//! No hooks, global input, real tray, or live Notes store.
use super::*;
use crate::notes::{Note, panel::{NoteAction, NotesPanel}};
use crate::taskbar::notes_dock_fixture;
use crate::window::notes::{Event, Input};
use std::{fs, path::PathBuf, time::{Duration, Instant}};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS,DwmGetWindowAttribute};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging as win;

#[derive(Default)]
struct Seen { opens: usize, ready: usize, close: Option<Event> }

fn pump(app: &mut App, seen: &mut Seen) {
    // Only messages on THIS fixture thread (already verified private desktop).
    // HWND procedures are real; the isolated owner drives the same App event
    // handler without starting desktop watchers or hooking the input desktop.
    let mut m=win::MSG::default();
    for _ in 0..128 { unsafe {
        if !win::PeekMessageW(&mut m,None,0,0,win::PM_REMOVE).as_bool() { break; }
        if m.message != win::WM_QUIT { win::DispatchMessageW(&m); }
    }}
    app.tx.begin_drain();
    for _ in 0..256 {
        let Ok(e)=app.rx.try_recv() else {break};
        match &e {
            AppEvent::ActivateDockNotes {..} => seen.opens+=1,
            AppEvent::NotesReady => seen.ready+=1,
            AppEvent::NotesWindow(ev) if ev.input==Input::Close => seen.close=Some(*ev),
            _ => {}
        }
        app.on_event(e);
    }
}

fn wait(app:&mut App, seen:&mut Seen, why:&str, mut test:impl FnMut(&App,&Seen)->bool) {
    let t=Instant::now();
    loop {
        pump(app,seen);
        if test(app,seen) {break}
        if t.elapsed()>=Duration::from_secs(8) {
            let window=app.notes_window.as_ref().map(|w|{
                let valid=unsafe{win::IsWindow(Some(w.hwnd))}.as_bool();
                let visible=unsafe{win::IsWindowVisible(w.hwnd)}.as_bool();
                let iconic=unsafe{win::IsIconic(w.hwnd)}.as_bool();
                (valid,w.is_open(),visible,iconic,crate::window::notes::open_generation(w.hwnd))
            });
            panic!("native Notes/Dock timeout: {why}; dispatched activations={}, private worker notifications={}, close_seen={}, notes (valid,open,visible,iconic,generation)={window:?}",seen.opens,seen.ready,seen.close.is_some());
        }
        std::thread::sleep(Duration::from_millis(9));
    }
}

fn native_frame(hwnd:HWND)->RectI {
    let mut r=RECT::default();
    if unsafe{DwmGetWindowAttribute(hwnd,DWMWA_EXTENDED_FRAME_BOUNDS,(&raw mut r).cast(),size_of::<RECT>() as u32)}.is_err() ||
        r.right<=r.left || r.bottom<=r.top {
        unsafe{win::GetWindowRect(hwnd,&mut r)}.unwrap();
    }
    RectI{left:r.left,top:r.top,right:r.right,bottom:r.bottom}
}

fn command(hwnd:HWND,code:u32) {
    unsafe { win::SendMessageW(hwnd,win::WM_SYSCOMMAND,Some(WPARAM(code as usize)),None); }
}

fn guarded_temp()->(PathBuf,String) {
    let key=std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("isolated desktop required");
    assert!(key.starts_with("DotDeskmateQa-Notes-"));
    let ours=unsafe{GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId())};
    let input=unsafe{OpenInputDesktop(0,0,1)};
    let live=desktop_name(input);
    assert_eq!(desktop_name(ours),key); assert_ne!(live,key); unsafe{CloseDesktop(input);}
    let dir=fs::canonicalize(std::env::var_os("DESKMATE_QA_NOTES_PRIVATE_DIR").expect("owned QA store only")).unwrap();
    let temp=fs::canonicalize(std::env::temp_dir()).unwrap();
    assert_eq!(dir.file_name().unwrap(),"native-final-owned");
    let parent=dir.parent().unwrap();
    assert!(parent.file_name().unwrap().to_string_lossy().starts_with("DeskmateNotesFormatQA-"));
    assert_eq!(parent.parent(),Some(temp.as_path()));
    let file=dir.join(format!("notes-owned-dock-route-{}.json",std::process::id()));
    let mut seed=fs::OpenOptions::new().create_new(true).write(true).open(&file).unwrap();
    std::io::Write::write_all(&mut seed,b"[]").unwrap();
    (file,live)
}

#[test]
#[ignore="private non-input Windows desktop, real owned Notes and isolated rendered Dock only"]
fn owned_dock_notes_clicks_save_and_follow_the_window_effects() {
    let (file,orig_desktop)=guarded_temp();
    let _queue=crate::ui_thread().unwrap();
    let island=overlay::create().unwrap();
    let (tx,rx)=EventSender::new(island);
    let (mut cfg,_)=ConfigHolder::startup(Ok(String::new()));
    cfg.current.general.show_tray_icon=false;
    cfg.current.panels=vec!["ai".into()]; // inert constructor; replace before opening anything
    let mut app=App::hidden(cfg,tx.clone(),rx).unwrap(); // no live source subscriptions
    let notes=NotesPanel::load_window_fixture(file.clone(),tx.clone());
    app.panels=vec![Box::new(notes)];
    let mut seen=Seen::default();
    let dev=app.dev.clone();
    notes_dock_fixture::with(&dev,&tx,|dock|{
        let cell=dock.cell();
        assert!(cell.width()>0 && cell.height()>0);
        assert!(unsafe{win::IsWindow(Some(dock.hwnd()))}.as_bool());
        assert!(app.notes_window.is_none());
        assert!(dock.effects().is_empty());
        let at=seen.opens;
        dock.click_notes();
        wait(&mut app,&mut seen,"cold Dock click dispatch + Notes first paint",|a:&App,s:&Seen|
            s.opens==at+1 && a.notes_window.as_ref().is_some_and(|w|w.is_open() && unsafe{win::IsWindowVisible(w.hwnd)}.as_bool()));
        let hwnd=app.notes_window.as_ref().unwrap().hwnd;
        let key=hwnd.0 as isize;
        assert!(crate::window::notes::owns_custom_motion(hwnd), "custom Notes motion requires confirmed per-HWND DWM ownership");
        let epoch=crate::window::notes::open_generation(hwnd).expect("a presented owned window has a lifecycle generation");
        let get=|label:&str|dock.effects().into_iter().filter(|(l,h,_)|l==label&&*h==key).map(|(_,_,r)|r).collect::<Vec<_>>();
        wait(&mut app,&mut seen,"real launch effect",|_,_|!get("launch").is_empty());
        assert_eq!(get("launch"),vec![cell],"one launch, from this Dock's Notes cell");
        let new=Action::Note(NoteAction::New);
        wait(&mut app,&mut seen,"loaded disposable model painted New",|a,s|s.ready>0 && a.notes_window.as_ref().unwrap().qa_hit_for_dock_route(&new).is_some());
        let r=app.notes_window.as_ref().unwrap().qa_hit_for_dock_route(&new).unwrap();
        let scale=unsafe {GetDpiForWindow(hwnd)}.max(96) as f32/96.0;
        let x=((r.x+r.w*0.5)*scale).round() as i16;
        let y=((r.y+r.h*0.5)*scale).round() as i16;
        let lp=LPARAM((((y as u16 as u32)<<16)|(x as u16 as u32)) as isize);
        unsafe{
            win::SendMessageW(hwnd,win::WM_LBUTTONDOWN,Some(WPARAM(1)),Some(lp));
            win::SendMessageW(hwnd,win::WM_LBUTTONUP,Some(WPARAM(0)),Some(lp));
        }
        pump(&mut app,&mut seen);
        let saved_before=seen.ready;
        const TEXT:&str="owned fixture remains one note";
        for c in TEXT.encode_utf16() {unsafe {win::SendMessageW(hwnd,win::WM_CHAR,Some(WPARAM(c as usize)),None);}}
        unsafe {win::SendMessageW(hwnd,win::WM_CHAR,Some(WPARAM(0x13)),None);}
        let stored=||crate::kept::Snapshot::load::<Vec<Note>>(&file).is_ok_and(|(_,v)|v.len()==1 && v[0].text.as_ref()==TEXT);
        wait(&mut app,&mut seen,"Ctrl+S writer ACK and exact reopened bytes",|_,s|s.ready>saved_before && stored());
        eprintln!("native Dock cold click  first painted Notes  actual New hit  typing  Ctrl+S worker acknowledgment; verified one synthetic note");

        // Private desktops may deny foreground designation even to a real,
        // visible HWND. Exercise the actual OS foreground rule, never spoof it.
        let _=unsafe{win::SetForegroundWindow(hwnd)};
        let us=unsafe{win::GetForegroundWindow()}==hwnd;
        let prior_frame=native_frame(hwnd);
        let activate=seen.opens;
        dock.click_notes();
        wait(&mut app,&mut seen,"second private Dock activation",|_,s|s.opens==activate+1);
        if !us && !unsafe{win::IsIconic(hwnd)}.as_bool() {
            assert!(get("minimize").is_empty(),"focusing a non-foreground editor must not minimize it");
            assert_eq!(get("launch"),vec![cell],"focusing never emits another launch card");
            eprintln!("private desktop didn't grant Notes OS foreground: no-effect Dock focus verified; native caption minimize used next (not a pointer-minimize proof)");
            command(hwnd,win::SC_MINIMIZE);
        }
        wait(&mut app,&mut seen,"native iconic state + minimize effect",|_,_|unsafe{win::IsIconic(hwnd)}.as_bool() && !get("minimize").is_empty());
        assert_eq!(get("minimize"),vec![cell],"only one landing at Notes, not a generic task");
        wait(&mut app,&mut seen,"confirmed local three-card settle at Notes cell",|_,_|dock.morphs().iter().any(|(_,anchor,frame,opening,cards,_)|*anchor==cell&&frame.is_none()&&!*opening&&*cards==3));
        assert!(!dock.wave_active()&&dock.live_proxy().is_none(),"native minimize has only Dock-local feedback, no proxy or old coin wave");
        assert!(app.notes_window.as_ref().unwrap().is_open());
        assert_eq!(crate::window::notes::open_generation(hwnd),Some(epoch));
        dock.click_notes();
        wait(&mut app,&mut seen,"same Notes model restored at native size before Snap art ends",|a,_|{
            assert!(dock.live_proxy().is_none()&&dock.live_projection().is_none());
            a.notes_window.as_ref().unwrap().hwnd==hwnd&&!unsafe{win::IsIconic(hwnd)}.as_bool()&&!get("restore").is_empty()
        });
        let accepted_restores=get("restore");
        assert_eq!(accepted_restores,vec![cell]);
        assert_eq!(native_frame(hwnd),prior_frame);
        let warm=super::detached_parity::local_snap_for(dock,cell,true);
        wait(&mut app,&mut seen,"local Notes Snap settles without ever projecting its contents",|_,_|{
            assert!(dock.live_proxy().is_none()&&dock.live_projection().is_none());
            assert_eq!(get("restore"),accepted_restores);
            assert_eq!(native_frame(hwnd),prior_frame);
            dock.morphs().is_empty()&&!unsafe{win::IsWindowVisible(warm)}.as_bool()
        });
        eprintln!("Notes native frame preserved before, during and after Snap; restored same model/epoch without projection");
        // An ordinary fixture window may be focused without touching the input desktop.
        let other=unsafe{win::CreateWindowExW(win::WS_EX_TOOLWINDOW,windows::core::w!("STATIC"),windows::core::w!("Owned QA peer"),win::WS_OVERLAPPEDWINDOW,8,8,140,100,None,None,None,None)}.unwrap();
        unsafe {let _=win::ShowWindow(other,win::SW_SHOW);let _=win::SetForegroundWindow(other);}
        if unsafe{win::GetForegroundWindow()}!=hwnd {
            let pre=(get("minimize").len(),get("restore").len(),get("launch").len());
            let n=seen.opens;dock.click_notes();
            wait(&mut app,&mut seen,"focus-only Dock activation",|_,s|s.opens==n+1);
            assert!(!unsafe{win::IsIconic(hwnd)}.as_bool());
            assert_eq!((get("minimize").len(),get("restore").len(),get("launch").len()),pre);
        } else {eprintln!("OS did not admit a different foreground HWND; separate inactive-focus phase not observable");}
        unsafe{win::DestroyWindow(other)}.unwrap();

        // A fresh user command after restore must classify resize from the
        // previous native frame, not as a second Dock restore/launch.
        let normal=native_frame(hwnd);
        command(hwnd,win::SC_MAXIMIZE);
        wait(&mut app,&mut seen,"native maximize and shared size effect",|_,_|unsafe{win::IsZoomed(hwnd)}.as_bool() && !get("resize").is_empty());
        assert_eq!(get("resize")[0],normal);
        let maximized=native_frame(hwnd);
        command(hwnd,win::SC_RESTORE);
        wait(&mut app,&mut seen,"native return to windowed + resize",|_,_|!unsafe{win::IsZoomed(hwnd)}.as_bool() && get("resize").len()>=2);
        assert_eq!(get("resize"),vec![normal,maximized]);
        assert_eq!(get("restore"),accepted_restores,"caption unmaximize is not another Dock restore");

        let previous=native_frame(hwnd);
        unsafe {win::SendMessageW(hwnd,win::WM_CLOSE,None,None);}
        wait(&mut app,&mut seen,"native close hides HWND and emits one close",|a,s|s.close.is_some() && !a.notes_window_open() && !unsafe{win::IsWindowVisible(hwnd)}.as_bool() && !get("close").is_empty());
        assert_eq!(get("close"),vec![previous],"close folds locally, not to the Dock");
        let old_overlay=dock.title_overlay().expect("accepted close must identify the confirmed overlay lane");
        let was_visible=unsafe{win::IsWindowVisible(old_overlay)}.as_bool();
        let stale=seen.close.unwrap();
        assert_eq!(crate::window::notes::open_generation(hwnd),None);
        let next=seen.opens;
        dock.click_notes();
        wait(&mut app,&mut seen,"reopen same owned HWND with fresh generation",|a,s|s.opens==next+1&&a.notes_window_open()&&get("launch").len()>=2);
        assert_eq!(app.notes_window.as_ref().unwrap().hwnd,hwnd);
        assert_eq!(get("launch"),vec![cell,cell]);
        assert!(!unsafe{win::IsWindowVisible(old_overlay)}.as_bool(),"retired close cannot cover the newly reopened editor");
        eprintln!("old close overlay visible immediately before rapid reopen: {was_visible}; hidden at second launch");
        let second_epoch=crate::window::notes::open_generation(hwnd).expect("reopened window was presented");
        assert_ne!(second_epoch,epoch);
        assert!(!app.notes_window.as_ref().unwrap().accepts(stale));
        app.on_event(AppEvent::NotesWindow(stale));
        app.on_event(AppEvent::NotesWindow(Event{input:Input::Char('!' as u16,crate::panels::TextInput::default()),..stale}));
        assert!(app.notes_window_open());
        assert_eq!(get("close").len(),1,"stale generation must neither hide nor refold the new window");
        assert!(app.panels[0].prepare_remove() && stored());
        // Closing while iconic is a different Windows placement path. Windows may expose
        // an iconic x/y near -32000: never use those coordinates as the next normal frame.
        let saved_frame=native_frame(hwnd);
        command(hwnd,win::SC_MINIMIZE);
        wait(&mut app,&mut seen,"minimized before hidden close",|_,_|unsafe{win::IsIconic(hwnd)}.as_bool());
        assert_eq!(crate::window::notes::open_generation(hwnd),Some(second_epoch));
        unsafe {win::SendMessageW(hwnd,win::WM_CLOSE,None,None);}
        wait(&mut app,&mut seen,"close while iconic",|a,_|!a.notes_window_open() && !unsafe{win::IsWindowVisible(hwnd)}.as_bool());
        assert_eq!(crate::window::notes::open_generation(hwnd),None);
        let count=seen.opens;
        dock.click_notes();
        wait(&mut app,&mut seen,"reopen to usable non-iconic original placement",|a,s|s.opens==count+1 &&
            a.notes_window_open() && crate::window::notes::open_generation(hwnd).is_some() &&
            !unsafe{win::IsIconic(hwnd)}.as_bool());
        assert_eq!(app.notes_window.as_ref().unwrap().hwnd,hwnd);
        assert_ne!(crate::window::notes::open_generation(hwnd),Some(second_epoch));
        let recovered=native_frame(hwnd);
        assert!(recovered.overlaps(&app.monitor.rect),"iconic placement was not recovered onto the intended display: {recovered:?}");
        assert_eq!(recovered,saved_frame,"restore the saved normal frame, not an iconic HWND rectangle");
        assert!(stored());
        unsafe {win::SendMessageW(hwnd,win::WM_CLOSE,None,None);}
        wait(&mut app,&mut seen,"finish motion-on session",|a,_|!a.notes_window_open());
        // Glide should acknowledge launch/restore only at the actual launcher.
        // The real editor already exists; never show a second full-window outline.
        dock.set_effect(crate::config::WindowEffect::Glide);
        let n=seen.opens;
        dock.click_notes();
        wait(&mut app,&mut seen,"Glide cold open with one local cue",|a,s|
            s.opens==n+1 && a.notes_window_open() && get("glide-open").len()==1);
        let glide=dock.glide_overlay().expect("local Glide overlay");
        let mut r=RECT::default();
        unsafe {win::GetWindowRect(glide,&mut r)}.unwrap();
        let dpi=unsafe {GetDpiForWindow(dock.hwnd())}.max(96) as f32/96.0;
        let pad=(96.0*dpi).ceil() as i32;
        assert!(r.right-r.left <= cell.width()+2*pad && r.bottom-r.top <= cell.height()+2*pad,
            "opening must be confined to the launcher, not a second window-sized flight");
        assert_eq!(get("glide-open"),vec![cell]);
        command(hwnd,win::SC_MINIMIZE);
        wait(&mut app,&mut seen,"Glide confirmed minimize",|_,_|
            unsafe{win::IsIconic(hwnd)}.as_bool() && !get("glide-minimize").is_empty());
        assert_eq!(get("glide-minimize"),vec![cell]);
        wait(&mut app,&mut seen,"Glide return settles",|_,_|!unsafe{win::IsWindowVisible(glide)}.as_bool());
        dock.click_notes();
        wait(&mut app,&mut seen,"Glide warm restore with local confirmation",|_,_|
            !unsafe{win::IsIconic(hwnd)}.as_bool() && get("glide-open").len()==2);
        assert_eq!(get("glide-open"),vec![cell,cell]);
        unsafe {win::GetWindowRect(glide,&mut r)}.unwrap();
        assert!(r.right-r.left <= cell.width()+2*pad && r.bottom-r.top <= cell.height()+2*pad);
        unsafe {win::SendMessageW(hwnd,win::WM_CLOSE,None,None);}
        wait(&mut app,&mut seen,"Glide closed while confirmation active",|a,_|!a.notes_window_open());
        assert!(!unsafe{win::IsWindowVisible(glide)}.as_bool());
        dock.set_effect(crate::config::WindowEffect::Casino);

        // Host-local override: don't change the user's Windows accessibility setting.
        dock.set_motion(false);
        let before=dock.effects();
        let n=seen.opens;
        dock.click_notes();
        wait(&mut app,&mut seen,"reduced motion Dock open",|a,s|s.opens==n+1 && a.notes_window_open() && unsafe{win::IsWindowVisible(hwnd)}.as_bool());
        assert_eq!(dock.effects(),before);
        assert!(!dock.wave_active());
        if unsafe{win::GetForegroundWindow()}==hwnd {
            dock.click_notes();
        } else {
            command(hwnd,win::SC_MINIMIZE);
        }
        wait(&mut app,&mut seen,"reduced motion native minimize",|_,_|unsafe{win::IsIconic(hwnd)}.as_bool());
        assert_eq!(dock.effects(),before);
        assert!(!dock.wave_active());
        dock.click_notes();
        wait(&mut app,&mut seen,"reduced motion Dock native restore",|_,_|!unsafe{win::IsIconic(hwnd)}.as_bool() && unsafe{win::IsWindowVisible(hwnd)}.as_bool());
        unsafe {win::SendMessageW(hwnd,win::WM_CLOSE,None,None);}
        wait(&mut app,&mut seen,"reduced motion close",|a,_|!a.notes_window_open() && !unsafe{win::IsWindowVisible(hwnd)}.as_bool());
        assert_eq!(dock.effects(),before,"reduced motion must not start an extra card, close or resize effect");
        assert!(!dock.wave_active());
        assert!(stored());
        eprintln!("reduced motion fixture: native open/minimize/restore/close, same saved note, zero accepted effects/waves; global setting untouched");
        // Off/no motion leaves Windows in charge of its own native effects.
        dock.set_motion(true);
        dock.set_effect(crate::config::WindowEffect::Off);
        let before=dock.effects();
        let n=seen.opens;
        dock.click_notes();
        wait(&mut app,&mut seen,"Off native open",|a,s|s.opens==n+1 && a.notes_window_open());
        assert!(!crate::window::notes::owns_custom_motion(hwnd));
        assert_eq!(dock.effects(),before);
        // Simulate a refused DWM opt-out while Casino would otherwise be
        // enabled. This exercises fallback dispatch and overlay suppression,
        // not a real DWM API error.
        dock.set_effect(crate::config::WindowEffect::Casino);
        assert!(crate::window::notes::owns_custom_motion(hwnd));
        crate::window::notes::qa_revoke_notes_motion_owner(hwnd);
        assert!(!crate::window::notes::owns_custom_motion(hwnd));
        command(hwnd,win::SC_MINIMIZE);
        wait(&mut app,&mut seen,"native fallback minimize",|_,_|unsafe{win::IsIconic(hwnd)}.as_bool());
        dock.click_notes();
        wait(&mut app,&mut seen,"native fallback restore",|_,_|!unsafe{win::IsIconic(hwnd)}.as_bool());
        unsafe {win::SendMessageW(hwnd,win::WM_CLOSE,None,None);}
        wait(&mut app,&mut seen,"native fallback close",|a,_|!a.notes_window_open());
        assert_eq!(dock.effects(),before);
        assert!(!dock.wave_active());
        assert!(stored());
        drop(app.notes_window.take());
        assert!(!unsafe{win::IsWindow(Some(hwnd))}.as_bool());
        assert!(!crate::window::notes::owns_custom_motion(hwnd), "destroyed HWND cannot retain the Notes motion owner");
        app.on_event(AppEvent::NotesWindow(stale));
        assert!(app.notes_window.is_none());
        eprintln!("shared presentation: launch/restore/minimize anchored to actual Notes cell; maximize/windowed and close anchored to native previous frames; dead+stale events ignored");
    });
    drop(app);
    unsafe{win::DestroyWindow(island)}.unwrap();
    let input=unsafe{OpenInputDesktop(0,0,1)};
    assert_eq!(desktop_name(input),orig_desktop);
    unsafe{CloseDesktop(input);}
    fs::remove_file(&file).unwrap();
}


