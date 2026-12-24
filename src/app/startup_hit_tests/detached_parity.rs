//! Native parity: two independent owned app windows, one Dock, exact per-app epochs
//! and cue anchors. Private non-input desktop and disposable model files only.
use super::*;
use crate::{notes::panel::NotesPanel,todo::panel::TodoPanel,config::WindowEffect};
use crate::taskbar::notes_dock_fixture;
use crate::window::notes::{self,DetachedApp,Event,Input};
use std::{fs,path::PathBuf,time::{Duration,Instant}};
use windows::Win32::UI::WindowsAndMessaging as win;
use windows::Win32::Graphics::Gdi::ScreenToClient;

struct OwnedFiles { notes:PathBuf, todo:PathBuf }
impl Drop for OwnedFiles {
    fn drop(&mut self){let _=fs::remove_file(&self.notes);let _=fs::remove_file(&self.todo);}
}
fn guarded_files()->(OwnedFiles,String){
    let key=std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("private desktop required");
    assert!(key.starts_with("DotDeskmateQa-Notes-"));
    let ours=unsafe{GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId())};
    let input=unsafe{OpenInputDesktop(0,0,1)};let original=desktop_name(input);
    assert_eq!(desktop_name(ours),key);assert_ne!(original,key);unsafe{CloseDesktop(input);}
    let dir=fs::canonicalize(std::env::var_os("DESKMATE_QA_NOTES_PRIVATE_DIR").expect("private model directory")).unwrap();
    let temp=fs::canonicalize(std::env::temp_dir()).unwrap();
    assert_eq!(dir.file_name().unwrap(),"native-final-owned");
    let parent=dir.parent().unwrap();
    assert!(parent.file_name().unwrap().to_string_lossy().starts_with("DeskmateNotesFormatQA-"));
    assert_eq!(parent.parent(),Some(temp.as_path()));
    let file=OwnedFiles{
        notes:dir.join(format!("parity-notes-{}.json",std::process::id())),
        todo:dir.join(format!("parity-todo-{}.json",std::process::id()))
    };
    for path in [&file.notes,&file.todo] {
        let mut f=fs::OpenOptions::new().create_new(true).write(true).open(path).unwrap();
        std::io::Write::write_all(&mut f,b"[]").unwrap();
    }
    (file,original)
}

#[derive(Default)]
struct Seen { notes:usize,todo:usize,ready:usize }
fn pump(app:&mut App,seen:&mut Seen){
    let mut m=win::MSG::default();
    for _ in 0..128 {unsafe {
        if !win::PeekMessageW(&mut m,None,0,0,win::PM_REMOVE).as_bool(){break}
        if m.message!=win::WM_QUIT{win::DispatchMessageW(&m);}
    }}
    app.tx.begin_drain();
    for _ in 0..256 {
        let Ok(e)=app.rx.try_recv() else{break};
        match &e{
            AppEvent::ActivateDockNotes{..}=>seen.notes+=1,
            AppEvent::ActivateDockTodo{..}=>seen.todo+=1,
            AppEvent::NotesReady=>seen.ready+=1,
            _=>{}
        }
        app.on_event(e);
    }
}
fn wait(app:&mut App,seen:&mut Seen,why:&str,mut done:impl FnMut(&App,&Seen)->bool){
    let start=Instant::now();
    loop{
        pump(app,seen);
        if done(app,seen){return;}
        assert!(start.elapsed()<Duration::from_secs(8),"detached parity timeout: {why}");
        std::thread::sleep(Duration::from_millis(9));
    }
}
fn visible(h:HWND)->bool{unsafe{win::IsWindowVisible(h)}.as_bool()}
fn iconic(h:HWND)->bool{unsafe{win::IsIconic(h)}.as_bool()}
fn window(app:&App,kind:DetachedApp)->Option<&notes::Window>{
    match kind {DetachedApp::Notes=>app.notes_window.as_ref(),DetachedApp::Todo=>app.todo_window.as_ref()}
}
fn seen(kind:DetachedApp,s:&Seen)->usize {match kind{DetachedApp::Notes=>s.notes,DetachedApp::Todo=>s.todo}}
fn anchor(kind:DetachedApp,d:&notes_dock_fixture::Fixture)->RectI{match kind{DetachedApp::Notes=>d.cell(),DetachedApp::Todo=>d.todo_cell()}}
fn click(kind:DetachedApp,d:&notes_dock_fixture::Fixture){
    match kind{DetachedApp::Notes=>d.click_notes(),DetachedApp::Todo=>d.click_todo()}
}
fn labels(d:&notes_dock_fixture::Fixture,h:HWND,label:&str)->Vec<RectI>{
    d.effects().into_iter().filter(|(l,w,_)|l==label&&*w==h.0 as isize).map(|(_,_,r)|r).collect()
}
fn deck_for(d:&notes_dock_fixture::Fixture,h:HWND,epoch:u64,cell:RectI)->HWND{
    let list=d.open_decks();
    let matched:Vec<_>=list.iter().filter(|(_,anchor,owner,_,_,_)|*anchor==cell&&*owner==Some((h.0 as isize,epoch))).collect();
    assert_eq!(matched.len(),1,"expected one actual Deck lane per clicked detached epoch: {list:?}");
    let &(overlay,_,_,cards,remaining,physical)=matched[0];
    assert_eq!(cards,3,"actual compositor root must contain all three card groups");
    assert!(visible(overlay)&&remaining>0&&remaining<=750);
    let mon=d.monitor_rect();
    assert!(physical.left>=mon.left&&physical.top>=mon.top&&physical.right<=mon.right&&physical.bottom<=mon.bottom);
    let x=cell.left+cell.width()/2;let y=cell.top+cell.height()/2;
    assert!(physical.contains(x,y),"deck visual starts at real icon, not screen center");
    let ex=unsafe{win::GetWindowLongPtrW(overlay,win::GWL_EXSTYLE)} as u32;
    assert_ne!(ex&win::WS_EX_NOACTIVATE.0,0);
    assert_ne!(ex&win::WS_EX_TRANSPARENT.0,0);
    assert!(!d.local_open_active(),"cold fan must not overlap a duplicate old single-ace cue");
    overlay
}
pub(super) fn actual_frame(h:HWND)->RectI{
    let mut r=windows::Win32::Foundation::RECT::default();
    unsafe{win::GetWindowRect(h,&mut r)}.unwrap();
    crate::window::foreground::visible_bounds(h,RectI{left:r.left,top:r.top,right:r.right,bottom:r.bottom})
}
pub(super) fn local_snap_for(d:&notes_dock_fixture::Fixture,cell:RectI,opening:bool)->HWND{
    let list=d.morphs();
    assert_eq!(list.len(),1,"one local Snap lane, no competing source-window art: {list:?}");
    let matched:Vec<_>=list.iter().filter(|(_,anchor,dest,open,_,_)|*anchor==cell&&dest.is_none()&&*open==opening).collect();
    assert_eq!(matched.len(),1,"exact actual Dock cell and no destination window");
    let &(layer,_,_,_,cards,remaining)=matched[0];
    let duration=if opening{750}else{530};
    assert!(visible(layer)&&remaining>0&&remaining<=duration+32&&remaining+230>=duration,
        "normal local Snap duration: opening={opening} remaining={remaining}");
    assert_eq!(cards,3,"morph has all three actual card groups");
    let ex=unsafe{win::GetWindowLongPtrW(layer,win::GWL_EXSTYLE)} as u32;
    assert_ne!(ex&win::WS_EX_NOACTIVATE.0,0);
    assert_ne!(ex&win::WS_EX_TRANSPARENT.0,0);
    assert_ne!(ex&win::WS_EX_LAYERED.0,0);
    let mut r=windows::Win32::Foundation::RECT::default();
    unsafe{win::GetWindowRect(layer,&mut r)}.unwrap();
    let bounds=RectI{left:r.left,top:r.top,right:r.right,bottom:r.bottom};
    let monitor=d.monitor_rect();
    assert!(bounds.left>=monitor.left&&bounds.top>=monitor.top&&bounds.right<=monitor.right&&bounds.bottom<=monitor.bottom);
    let dpi=unsafe{windows::Win32::UI::HiDpi::GetDpiForWindow(d.hwnd())};
    let pad=(cell.width().min(cell.height()) as f32*2.0+16.0*dpi as f32/96.0).ceil() as i32;
    assert!(bounds.left>=cell.left-pad&&bounds.top>=cell.top-pad&&bounds.right<=cell.right+pad&&bounds.bottom<=cell.bottom+pad,"detached settle must stay local: {bounds:?} vs {cell:?}");
    assert!(d.live_proxy().is_none()&&d.live_projection().is_none(),"no window projection in either native direction");
    assert!(bounds.contains(cell.left+cell.width()/2,cell.top+cell.height()/2));
    assert!(d.open_decks().is_empty(),"warm morph must not play a second cold deck");
    assert!(!d.wave_active(),"approved gather does not produce obsolete coin/Pop wave");
    layer
}
fn command(h:HWND,code:u32){
    unsafe{win::SendMessageW(h,win::WM_SYSCOMMAND,Some(WPARAM(code as usize)),None);}
}
fn close(h:HWND){unsafe{win::SendMessageW(h,win::WM_CLOSE,None,None);}}
fn still_owned(app:&App,kind:DetachedApp,h:HWND,epoch:u64,should_be_iconic:bool)->bool{
    window(app,kind).is_some_and(|w|w.hwnd==h&&w.is_open())&&visible(h)&&iconic(h)==should_be_iconic
        &&notes::open_generation(h)==Some(epoch)&&notes::detached_app(h)==Some(kind)
}
fn stale_close(app:&mut App,kind:DetachedApp,h:HWND,epoch:u64){
    let e=Event{hwnd:h.0 as isize,generation:epoch,input:Input::Close};
    let event=match kind{DetachedApp::Notes=>AppEvent::NotesWindow(e),DetachedApp::Todo=>AppEvent::TodoWindow(e)};
    app.on_event(event);
}
fn mismatched_dock_press(d:&notes_dock_fixture::Fixture){
    // Both points come from the actually painted app cells. They cannot
    // activate either model on a release routed to the different cell.
    let at=|r:RectI|{
        let mut p=POINT{x:r.left+r.width()/2,y:r.top+r.height()/2};
        assert!(unsafe{ScreenToClient(d.hwnd(),&mut p)}.as_bool());
        LPARAM(((p.y as u16 as u32)<<16|p.x as u16 as u32) as isize)
    };
    let down=at(d.cell());let up=at(d.todo_cell());
    unsafe{
        win::SendMessageW(d.hwnd(),win::WM_MOUSEMOVE,Some(WPARAM(0)),Some(down));
        win::SendMessageW(d.hwnd(),win::WM_LBUTTONDOWN,Some(WPARAM(1)),Some(down));
        win::SendMessageW(d.hwnd(),win::WM_LBUTTONUP,Some(WPARAM(0)),Some(up));
    }
}

#[test]
#[ignore="private non-input Windows desktop, simultaneous owned Notes/Todo and exact Dock cues"]
fn owned_detached_dock_parity_two_windows(){
    let (files,original)=guarded_files();
    let _queue=crate::ui_thread().unwrap();
    let island=overlay::create().unwrap();
    let (tx,rx)=EventSender::new(island);
    let (mut cfg,_)=ConfigHolder::startup(Ok("panels = [\"notes\", \"todo\"]\npanels_version = 1".into()));
    cfg.current.general.show_tray_icon=false;cfg.current.general.updates=false;cfg.current.general.start_with_windows=false;
    cfg.current.taskbar.enabled=false;cfg.current.popups.volume=false;
    // Construct no live panel sources; replace both panels with guarded stores.
    let mut app=App::hidden(cfg,tx.clone(),rx).unwrap();
    app.panels=vec![Box::new(NotesPanel::load_window_fixture(files.notes.clone(),tx.clone())),Box::new(TodoPanel::for_fixture(files.todo.clone()))];
    let dev=app.dev.clone();let mut events=Seen::default();
    notes_dock_fixture::with(&dev,&tx,|dock|{
        assert_ne!(dock.cell(),dock.todo_cell());
        mismatched_dock_press(dock);pump(&mut app,&mut events);
        assert_eq!((events.notes,events.todo),(0,0));
        assert!(app.notes_window.is_none()&&app.todo_window.is_none(),"mismatched Down/Up opened an app");
        for (effect,motion,custom,opening,minimize,restore) in [
            (WindowEffect::Casino,true,true,"launch","minimize","restore"),
            (WindowEffect::Glide,true,true,"glide-open","glide-minimize","glide-open"),
            (WindowEffect::Off,true,false,"launch","minimize","restore"),
            (WindowEffect::Casino,false,false,"launch","minimize","restore"),
        ]{
            dock.set_effect(effect);dock.set_motion(motion);
            assert!(notes::open_generation(app.notes_window.as_ref().map_or(HWND::default(),|w|w.hwnd)).is_none());
            let before=dock.effects();
            let mut owned=Vec::new();
            let mut cold_decks=Vec::new();
            for kind in [DetachedApp::Notes,DetachedApp::Todo]{
                let count=seen(kind,&events);
                let cell=anchor(kind,dock);
                click(kind,dock);
                wait(&mut app,&mut events,"cold Dock launch",|app,s|
                    seen(kind,s)==count+1&&window(app,kind).is_some_and(|w|w.is_open()&&visible(w.hwnd)));
                let h=window(&app,kind).unwrap().hwnd;
                let epoch=notes::open_generation(h).expect("visible owned window has epoch");
                assert_eq!(notes::detached_app(h),Some(kind));
                assert_eq!(notes::owns_custom_motion(h),custom,"only a confirmed per-window animation policy enables custom feedback");
                let n=before.iter().filter(|(l,w,_)|l==opening&&*w==h.0 as isize).count();
                if custom {
                    wait(&mut app,&mut events,"one cold cue",|_,_|labels(dock,h,opening).len()>n);
                    assert_eq!(&labels(dock,h,opening)[n..],&[cell]);
                }else{
                    assert_eq!(labels(dock,h,opening).len(),n);
                }
                if effect==WindowEffect::Casino&&custom {
                    cold_decks.push(deck_for(dock,h,epoch,cell));
                }else{assert!(dock.open_decks().is_empty(),"wrong effect or reduced motion produced a cold fan");}
                owned.push((kind,h,epoch));
            }
            if effect==WindowEffect::Casino&&custom {
                assert_eq!(cold_decks.len(),2);
                assert_ne!(cold_decks[0],cold_decks[1],"quick independent app launches need distinct Deck HWNDs");
                assert!(cold_decks.iter().all(|&h|visible(h)),"second cold launch must not cancel first fan");
                wait(&mut app,&mut events,"three-card fan finishes and both owned overlay HWNDs hide",|_,_|dock.open_decks().is_empty()&&cold_decks.iter().all(|&h|!visible(h)));
            }
            assert_ne!(owned[0].1,owned[1].1);
            assert_ne!(owned[0].2,owned[1].2);
            assert!(owned.iter().all(|&(k,h,e)|still_owned(&app,k,h,e,false)));
            wait(&mut app,&mut events,"disposable Notes store loaded",|_,s|s.ready>0);
            // Interleave two independent windows through the same Dock. One
            // app's minimize/restore must never mutate the peer's state/epoch.
            for i in [0usize,1usize] {
                let (kind,h,epoch)=owned[i];let (peer,ph,pe)=owned[1-i];
                let cell=anchor(kind,dock);
                let n=labels(dock,h,minimize).len();
                let prior_frame=actual_frame(h);
                let before_peer=dock.effects().iter().filter(|(_,w,_)|*w==ph.0 as isize).count();
                // A private desktop can deny OS foreground. First test that
                // an inactive native surface's Dock click doesn't minimize;
                // use caption fallback only when the OS still denies focus.
                if unsafe{win::GetForegroundWindow()}!=h{
                    let c=seen(kind,&events);click(kind,dock);
                    wait(&mut app,&mut events,"inactive focus click",|_,s|seen(kind,s)==c+1);
                    assert!(!iconic(h),"background app click minimized instead of focused");
                    assert!(dock.open_decks().is_empty(),"already-visible focus cannot deal launch cards");
                    assert!(dock.morphs().is_empty(),"already-visible focus cannot create warm morph");
                }
                if unsafe{win::GetForegroundWindow()}==h {click(kind,dock);}
                else {
                    command(h,win::SC_MINIMIZE);
                    eprintln!("{kind:?}: private desktop denied foreground; native caption minimize fallback only");
                }
                wait(&mut app,&mut events,"minimized native state and exact cue",|_,_|
                    iconic(h)&&(!custom||labels(dock,h,minimize).len()>n));
                if custom {assert_eq!(&labels(dock,h,minimize)[n..],&[cell]);}
                else {assert_eq!(labels(dock,h,minimize).len(),n);}
                assert!(dock.open_decks().is_empty(),"native minimize is not a cold fan");
                let minimize_layer=if effect==WindowEffect::Casino&&custom{Some(local_snap_for(dock,cell,false))}else{assert!(dock.morphs().is_empty());None};
                assert!(still_owned(&app,kind,h,epoch,true));
                assert!(still_owned(&app,peer,ph,pe,false));
                assert_eq!(dock.effects().iter().filter(|(_,w,_)|*w==ph.0 as isize).count(),before_peer);
                let n=labels(dock,h,restore).len();
                let cell=anchor(kind,dock);
                click(kind,dock);
                wait(&mut app,&mut events,"same-HWND native restore independent of local Snap art",|_,_|{
                    assert!(dock.live_projection().is_none()&&dock.live_proxy().is_none());
                    visible(h)&&!iconic(h)&&(!custom||labels(dock,h,restore).len()>n)
                });
                if custom {assert_eq!(&labels(dock,h,restore)[n..],&[cell]);}
                else {assert_eq!(labels(dock,h,restore).len(),n);}
                assert!(still_owned(&app,kind,h,epoch,false)&&still_owned(&app,peer,ph,pe,false));
                assert!(dock.open_decks().is_empty(),"warm restore may not replay the cold fan");
                if effect==WindowEffect::Casino&&custom{
                    assert_eq!(actual_frame(h),prior_frame,"native warm restore keeps exact prior frame");
                    let lane=local_snap_for(dock,cell,true);
                    if let Some(old)=minimize_layer{if old!=lane{assert!(!visible(old));}}
                    wait(&mut app,&mut events,"native frame remains exact through warm Snap cleanup",|_,_|{
                        assert!(dock.live_projection().is_none()&&dock.live_proxy().is_none());
                        assert_eq!(actual_frame(h),prior_frame);
                        assert_eq!(&labels(dock,h,restore)[n..],&[cell]);
                        dock.morphs().is_empty()&&!visible(lane)
                    });
                    assert!(still_owned(&app,kind,h,epoch,false));
                    assert_eq!(actual_frame(h),prior_frame);

                    // Native/caption restore, unlike a Dock click, has no
                    // warm local cue. Exercise real HWND and the same epoch.
                    command(h,win::SC_MINIMIZE);
                    wait(&mut app,&mut events,"native iconic before passive restore",|_,_|iconic(h)&&dock.morphs().iter().any(|(_,a,f,o,_,_)|*a==cell&&f.is_none()&&!*o));
                    command(h,win::SC_RESTORE);
                    wait(&mut app,&mut events,"native passive restore clears reverse cue",|_,_|{
                        assert!(dock.live_proxy().is_none()&&dock.live_projection().is_none());
                        assert!(!dock.morphs().iter().any(|(_,_,_,open,_,_)|*open),"caption restore may not replay Dock warm art");
                        !iconic(h)&&visible(h)&&dock.morphs().is_empty()
                    });
                    assert_eq!(&labels(dock,h,restore)[n..],&[cell]);
                    assert_eq!(notes::open_generation(h),Some(epoch));
                    assert_eq!(actual_frame(h),prior_frame);
                    eprintln!("{kind:?}: exact native frame and distinct local three-card Snap; passive restore no custom warm fan");
                }else{assert!(dock.morphs().is_empty());}
            }
             // Close and immediately re-open each app, while its peer is
            // still visible. A stale previous-generation close or effect may
            // not act on either the reopened model or the other kind.
            for i in [0usize,1usize] {
                let (kind,h,old)=owned[i];
                let (peer,ph,pe)=owned[1-i];
                close(h);
                wait(&mut app,&mut events,"native close hides only target",|a,_|
                    !visible(h)&&window(a,kind).is_some_and(|w|!w.is_open()));
                assert!(notes::open_generation(h).is_none());
                assert!(still_owned(&app,peer,ph,pe,false));
                let cell=anchor(kind,dock);
                let n=labels(dock,h,opening).len();
                click(kind,dock);
                wait(&mut app,&mut events,"reopen unique new epoch",|a,_|
                    window(a,kind).is_some_and(|w|w.hwnd==h&&w.is_open())&&visible(h)
                    &&notes::open_generation(h).is_some_and(|g|g!=old)
                    &&(!custom||labels(dock,h,opening).len()>n));
                if custom{assert_eq!(&labels(dock,h,opening)[n..],&[cell]);}
                else{assert_eq!(labels(dock,h,opening).len(),n);}
                let new=notes::open_generation(h).unwrap();
                if effect==WindowEffect::Casino&&custom {let _=deck_for(dock,h,new,cell);}
                else {assert!(dock.open_decks().is_empty());}
                stale_close(&mut app,kind,h,old);pump(&mut app,&mut events);
                assert!(still_owned(&app,kind,h,new,false)&&still_owned(&app,peer,ph,pe,false));
                owned[i].2=new;
            }
            for (kind,h,_) in owned{
                close(h);wait(&mut app,&mut events,"final close",|a,_|!visible(h)&&window(a,kind).is_some_and(|w|!w.is_open()));
            }
            if !custom{assert_eq!(dock.effects(),before,"Off/reduced motion must not manufacture custom transitions");}
            assert!(dock.open_decks().is_empty(),"closed app epochs cannot retain cold overlays");
            assert!(dock.morphs().is_empty(),"closed epochs cannot retain warm morphs");
            // No edits were made in this parity fixture. Closing, minimizing,
            // switching and showing both models must not write a fake task/note.
            assert_eq!(fs::read(&files.notes).unwrap(),b"[]");
            assert_eq!(fs::read(&files.todo).unwrap(),b"[]");
        }
        // A legitimate fullscreen presentation hides the real Dock. Stale
        // private HWND click messages must not deal a card or open a model.
        dock.set_effect(WindowEffect::Casino);dock.set_motion(true);
        let cell=dock.cell();let mut p=POINT{x:cell.left+cell.width()/2,y:cell.top+cell.height()/2};
        assert!(unsafe{ScreenToClient(dock.hwnd(),&mut p)}.as_bool());
        let lp=LPARAM((((p.y as i16 as u16 as usize)<<16)|(p.x as i16 as u16 as usize)) as isize);
        let screen=dock.monitor_rect();
        let full=unsafe{win::CreateWindowExW(win::WS_EX_APPWINDOW,windows::core::w!("STATIC"),windows::core::w!("Private fullscreen card suppression"),
            win::WS_POPUP,screen.left,screen.top,screen.width(),screen.height(),None,None,None,None)}.unwrap();
        struct Full(HWND);impl Drop for Full{fn drop(&mut self){unsafe{let _=win::DestroyWindow(self.0);}}}
        let _full=Full(full);
        unsafe{win::SetWindowPos(full,Some(win::HWND_TOP),screen.left,screen.top,screen.width(),screen.height(),win::SWP_SHOWWINDOW|win::SWP_NOACTIVATE).unwrap();}
        crate::taskbar::on_foreground();
        wait(&mut app,&mut events,"fullscreen suppresses Dock",|_,_|!visible(dock.hwnd()));
        let before=dock.effects();let count=events.notes;
        unsafe{win::SendMessageW(dock.hwnd(),win::WM_LBUTTONDOWN,Some(WPARAM(1)),Some(lp));win::SendMessageW(dock.hwnd(),win::WM_LBUTTONUP,Some(WPARAM(0)),Some(lp));}
        pump(&mut app,&mut events);
        assert_eq!(events.notes,count);assert_eq!(dock.effects(),before);assert!(dock.open_decks().is_empty()&&dock.morphs().is_empty());
        unsafe{let _=win::ShowWindow(full,win::SW_HIDE);}
        crate::taskbar::on_foreground();
        wait(&mut app,&mut events,"fullscreen ends and Dock returns",|_,_|visible(dock.hwnd()));
        // External cold pinned twins and an unpinned new-instance request:
        // exact native slots, shared production cue helper, no shell launch.
        let external=unsafe{win::CreateWindowExW(win::WS_EX_APPWINDOW,windows::core::w!("STATIC"),windows::core::w!("Private unpinned external fixture"),
            win::WS_OVERLAPPEDWINDOW,screen.left+60,screen.top+60,320,240,None,None,None,None)}.unwrap();
        let _external=Full(external);
        unsafe{let _=win::ShowWindow(external,win::SW_SHOWNOACTIVATE);}
        let slots=dock.external_deals(external);
        let active=dock.open_decks();
        assert_eq!(active.len(),3);
        for slot in slots {
            let matched:Vec<_>=active.iter().filter(|(_,anchor,owner,cards,remaining,_)|*anchor==slot&&owner.is_none()&&*cards==3&&*remaining>0).collect();
            assert_eq!(matched.len(),1,"external new-window cue must use its exact slot");
            assert!(visible(matched[0].0));
        }
        assert!(!dock.local_open_active());
        dock.set_motion(false);
        assert!(dock.open_decks().is_empty());
        for (overlay,_,_,_,_,_) in active {assert!(!visible(overlay),"reduced motion removes live owned Deck overlays");}
        assert!(!dock.repeat_external_deal(0));
        dock.set_motion(true);dock.set_effect(WindowEffect::Off);
        assert!(!dock.repeat_external_deal(0)&&dock.open_decks().is_empty());
        eprintln!("native Notes/Todo parity: distinct HWND+generation, independent focus/open/minimize/restore/close, actual per-app anchor, two concurrent cold Decks, immediate native restore with local Snap, no projection, no cold duplicate/obsolete coin wave, fullscreen suppression; external pinned twins and unpinned new-instance exact anchor (shared helper only, no ShellExecute); Casino+Glide+Off+host reduced motion; stale generation and mismatched Dock click refused");
    });
    drop(app);unsafe{win::DestroyWindow(island)}.unwrap();
    let input=unsafe{OpenInputDesktop(0,0,1)};assert_eq!(desktop_name(input),original);unsafe{CloseDesktop(input);}
}




