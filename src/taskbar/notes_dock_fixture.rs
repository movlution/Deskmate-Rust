//! Isolated native integration adapter - no shell takeover, discovery, settings, clipboard, or user windows.
use super::*;
use std::cell::RefCell;
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
thread_local! { static EFFECTS:RefCell<Vec<(String,isize,RectI)>> = const { RefCell::new(Vec::new()) }; }
pub(super) fn record(kind: &str, w:isize, rect:RectI) {
    EFFECTS.with_borrow_mut(|v| if v.len()<256 {v.push((kind.to_owned(),w,rect))});
}
pub(crate) struct Fixture { bar:HWND }
impl Fixture {
    pub(crate) fn hwnd(&self)->HWND { self.bar }
    pub(crate) fn set_motion(&self, enabled:bool) {
        // Per-host accessibility input; never toggle the desktop's system animation preference.
        enter(|s| if let Some(h)=s { h.motion=enabled; if !enabled { h.cancel_card(); } h.sync_notes_motion(); }).unwrap();
    }
    pub(crate) fn set_effect(&self,effect:crate::config::WindowEffect) {
        enter(|s| if let Some(h)=s {
            h.cancel_card();
            h.cfg.window_effect=effect;
            h.sync_notes_motion();
        }).unwrap();
    }
    pub(crate) fn glide_overlay(&self)->Option<HWND> {
        HOST.with_borrow(|s| s.as_ref().and_then(Host::fixture_notes_glide))
    }
    pub(crate) fn wave_active(&self)->bool {
        HOST.with_borrow(|s| s.as_ref().is_some_and(|h|h.bars[0].wave_active()))
    }
    pub(crate) fn title_overlay(&self)->Option<HWND> {
        HOST.with_borrow(|s| s.as_ref().and_then(Host::fixture_notes_lane))
    }
    pub(crate) fn cell(&self)->RectI {
        HOST.with_borrow(|s| s.as_ref().unwrap().bars[0].part_on_screen(BarHit::Notes).unwrap())
    }
    pub(crate) fn todo_cell(&self)->RectI {
        HOST.with_borrow(|s| s.as_ref().unwrap().bars[0].part_on_screen(BarHit::Todo).unwrap())
    }
    pub(crate) fn click_todo(&self) {
        let r=self.todo_cell();
        let mut p=POINT{x:r.left+r.width()/2,y:r.top+r.height()/2};
        assert!(unsafe{ScreenToClient(self.bar,&mut p)}.as_bool());
        let hit=HOST.with_borrow(|s|s.as_ref().unwrap().bars[0].hit(p.x,p.y));
        assert_eq!(hit,Some(BarHit::Todo),"published Todo cell is not hittable at its native screen center");
        let l=LPARAM(((p.y as u16 as u32)<<16 | p.x as u16 as u32) as isize);
        unsafe{
            SendMessageW(self.bar,WM_MOUSEMOVE,Some(WPARAM(0)),Some(l));
            SendMessageW(self.bar,WM_LBUTTONDOWN,Some(WPARAM(MK_LBUTTON.0 as usize)),Some(l));
            SendMessageW(self.bar,WM_LBUTTONUP,Some(WPARAM(0)),Some(l));
        }
    }
    pub(crate) fn effects(&self)->Vec<(String,isize,RectI)> { EFFECTS.with_borrow(Clone::clone) }
    pub(crate) fn open_decks(&self)->Vec<(HWND,RectI,Option<(isize,u64)>,u32,u64,RectI)> {
        HOST.with_borrow(|s|s.as_ref().unwrap().fixture_open_decks())
    }
    pub(crate) fn local_open_active(&self)->bool {
        HOST.with_borrow(|s|s.as_ref().unwrap().fixture_local_open_active())
    }
    pub(crate) fn morphs(&self)->Vec<(HWND,RectI,Option<RectI>,bool,u32,u64)> {
        HOST.with_borrow(|s|s.as_ref().unwrap().fixture_morphs())
    }
    pub(crate) fn live_proxy(&self)->Option<(isize,HWND,RectI,bool)> {
        HOST.with_borrow(|s|s.as_ref().unwrap().fixture_live_proxy())
    }
    pub(crate) fn live_projection(&self)->Option<(isize,HWND,RectI,u8,bool)> {
        HOST.with_borrow(|s|s.as_ref().unwrap().fixture_live_projection())
    }
    pub(crate) fn monitor_rect(&self)->RectI {
        HOST.with_borrow(|s|s.as_ref().unwrap().bars[0].monitor.rect)
    }
    /// Build two cold pinned twins plus one actual owned unpinned window.
    /// Invoke the same validated pre-dispatch helper as launch_from_dock,
    /// deliberately no ShellExecute/launch_async call in a test.
    pub(crate) fn external_deals(&self, owned:HWND)->[RectI;3] {
        enter(|s|{
            let h=s.as_mut().unwrap();
            assert!(h.mode==Mode::Preview&&h.takeover.is_none()&&h.watching.is_none());
            assert!(winwatch::facts(owned).visible);
            h.cfg.pinned=Some(vec!["C:\\DeskmatePrivateQa\\TwinA.lnk".into(),"C:\\DeskmatePrivateQa\\TwinB.lnk".into()]);
            h.tasks.set_pins(vec![
                tasks::PinKeys{aumid:None,exe:Some("C:\\DeskmatePrivateQa\\Twin.exe".into())},
                tasks::PinKeys{aumid:None,exe:Some("C:\\DeskmatePrivateQa\\Twin.exe".into())}
            ]);
            h.tasks.upsert(tasks::TaskWindow{hwnd:owned.0 as isize,title:"Owned unpinned QA".into(),aumid:None,
                exe:"C:\\DeskmatePrivateQa\\Unpinned.exe".into()});
            assert!(h.draw_bar(0));
            let groups=h.bar_groups(0).to_vec();
            assert_eq!(groups.len(),3);
            assert_eq!(groups[0].key,groups[1].key);
            assert_ne!(groups[0].pin,groups[1].pin);
            assert!(groups[0].windows.is_empty()&&groups[1].windows.is_empty());
            assert_eq!(groups[2].pin,None);
            assert_eq!(groups[2].windows,[owned.0 as isize]);
            let slots:[RectI;3]=std::array::from_fn(|i|h.bars[0].part_on_screen(BarHit::Task(i)).unwrap());
            for i in 0..slots.len(){
                let mut p=POINT{x:slots[i].left+slots[i].width()/2,y:slots[i].top+slots[i].height()/2};
                assert_eq!(unsafe{windows::Win32::UI::WindowsAndMessaging::WindowFromPoint(p)},self.bar,"external exact native slot recipient");
                assert!(unsafe{ScreenToClient(self.bar,&mut p)}.as_bool());
                assert_eq!(h.bars[0].hit(p.x,p.y),Some(BarHit::Task(i)));
            }
            assert!(!h.fixture_deal_group_open(0,&groups[0],Some(slots[1])),"wrong twin must not get a deck");
            assert!(h.fixture_open_decks().is_empty());
            for i in 0..3 {
                assert!(h.fixture_deal_group_open(0,&groups[i],Some(slots[i])));
            }
            slots
        }).unwrap()
    }
    pub(crate) fn repeat_external_deal(&self,slot:usize)->bool{
        enter(|s|{
            let h=s.as_mut().unwrap();
            let groups=h.bar_groups(0).to_vec();
            let cell=h.bars[0].part_on_screen(BarHit::Task(slot)).unwrap();
            h.fixture_deal_group_open(0,&groups[slot],Some(cell))
        }).unwrap()
    }
    pub(crate) fn click_notes(&self) {
        let r=self.cell();
        let mut p=POINT{x:r.left+r.width()/2,y:r.top+r.height()/2};
        assert!(unsafe{ScreenToClient(self.bar,&mut p)}.as_bool());
        let hit=HOST.with_borrow(|s|s.as_ref().unwrap().bars[0].hit(p.x,p.y));
        eprintln!("private Dock click: slot={r:?} native client=({}, {}) target={hit:?}",p.x,p.y);
        assert_eq!(hit,Some(BarHit::Notes),"published Notes cell is not hittable at its native screen center");
        let l=LPARAM(((p.y as u16 as u32)<<16 | p.x as u16 as u32) as isize);
        unsafe{
            SendMessageW(self.bar,WM_MOUSEMOVE,Some(WPARAM(0)),Some(l));
            SendMessageW(self.bar,WM_LBUTTONDOWN,Some(WPARAM(MK_LBUTTON.0 as usize)),Some(l));
            SendMessageW(self.bar,WM_LBUTTONUP,Some(WPARAM(0)),Some(l));
        }
    }
}
pub(crate) fn with<R>(dev:&RenderDevice,tx:&EventSender,f:impl FnOnce(&Fixture)->R)->R {
    // Caller verifies OS desktop name against *both* thread and interactive desktop before entry.
    assert!(std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").is_ok_and(|x|x.starts_with("DotDeskmateQa-Notes-")));
    let mon=monitors::enumerate().into_iter().next().expect("private desktop monitor");
    let side=Side::Bottom;
    let cfg=TaskbarCfg{window_effect:crate::config::WindowEffect::Casino,autohide:false,..Default::default()};
    let theme=Theme::default();
    let mut b=Bar::new(dev,&mon,&cfg,side).unwrap();b.set_theme(&theme).unwrap();
    let bar=b.hwnd;
    let mut host=Host{
        mode:Mode::Preview,side,cfg,theme_profile:Config::default().theme_profile_id().to_owned(),arcade_theme:true,arcade_start:false,notes_entry:true,todo_entry:true,todo_icon:crate::window::notes::todo_icon(dev).ok(),notes_icon:None,theme,dev:dev.clone(),tx:tx.clone(),text:TextCache::default(),
        bars:vec![b],takeover:None,pending_takeover:None,explorer:None,explorer_looks:0,appbar_timer:None,next_layer_check:0,next_space_verify:0,blur_available:false,dead_looks:0,
        work_guard:Default::default(),held:vec![],hover:None,motion:true,mic:None,audio:None,volume:None,output_name:None,wheel_vol:0,net_watch:None,
        net_status:Default::default(),battery:None,quick_was_open:false,quick_brightness:None,power:vec![],tasks:tasks::TaskList::new(),front:None,
        watching:None,icons:Default::default(),card:Default::default(),native_motion:Default::default(),
        flyout:None,last_close:None,fading:vec![],tray:None,tray_view:Default::default(),tip:Default::default(),peek:None,aim:None,aim_wait:None,badges:Default::default(),
        screens:Default::default(),press:None,armed:Default::default(),middle:Default::default(),over:Default::default(),number_keys:None,pending_start:None,last_handled_start_seq:0,last_start_toggle_ms:0,last_start_dismiss_ms:0,show_desktop:Default::default(),catalog:Default::default()
    };
    assert!(host.draw_bar(0));host.bars[0].finish_reveal_without_notification().unwrap();
    EFFECTS.with_borrow_mut(Vec::clear);
    enter(|s|{assert!(s.is_none());*s=Some(host)}).unwrap();
    struct Clear;
    impl Drop for Clear { fn drop(&mut self){enter(|s|drop(s.take()));} }
    let _clear=Clear;
    f(&Fixture{bar})
}



