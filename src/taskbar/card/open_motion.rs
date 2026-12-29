//! Explicit Dock restore is a native action first. The local three-card
//! acknowledgment owns only a click-through decorative HWND, never the
//! selected application's position, size, pixels or transition policy.

use windows::Win32::Foundation::HWND;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::WindowsAndMessaging::{IsWindowVisible,KillTimer};
use super::{Host,WindowEffect,title_motion::TitleMotion,deck};
use crate::layout::RectI;
use crate::taskbar::{
    bar::BarHit,geometry::Side,hide::Place,tasks::Group,
    window_motion::{self,Anchor,Identity,State},winwatch,
};

// No timer is armed for a restore; consume a stale pre-Snap timer harmlessly.
pub(super) const TIMER:usize=26;
const RECEIPT_MS:u64=360;
const MAX_DISPATCH_AGE_MS:u64=1200;
const MAX_ART_START_MS:u64=160;
const FOCUS_GRACE_MS:u64=160;

type NativeDispatch=Box<dyn FnOnce(isize,Option<u64>)>;

#[derive(Clone,Copy)]
pub(super) struct RestoreReceipt {window:isize,identity:Identity,epoch:Option<u64>,until:u64}
impl RestoreReceipt {
    fn matches(self,w:isize,identity:Identity,epoch:Option<u64>,iconic:bool,at:u64)->bool {
        at<self.until&&self.window==w&&self.identity==identity&&self.epoch==epoch&&iconic
    }
}
#[derive(Clone, Copy)]
struct Launcher {
    anchor: Anchor,
    side: Side,
    screen: RectI,
    scale: f32,
}

impl Launcher {
    fn still_on_output(self, side: Side, screen: RectI, scale: f32) -> bool {
        self.side == side && self.screen == screen && (self.scale - scale).abs() < 0.001
    }
}

#[derive(Clone)]
pub(super) struct LocalReveal {
    pub(super) window:isize,
    identity:Identity,
    epoch:Option<u64>,
    origin:Launcher,
    owner:deck::Owner,
    prior_front:Option<isize>,
    target_seen:bool,
    issued:u64,
    fixture_no_focus:bool,
}

fn private_fixture(explicit:bool)->bool {
    #[cfg(test)] {explicit||std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").is_ok_and(|s|s.starts_with("DotDeskmateQa-"))}
    #[cfg(not(test))] {let _=explicit;false}
}

fn local_focus_allowed(front:Option<isize>,prior:Option<isize>,target:isize,seen:bool,issued:u64,at:u64)->bool {
    if front==Some(target){return true;}
    // During the OS focus handoff the foreground momentarily becomes null.
    // This affects only local art, never authorizes native dispatch/retry.
    if front.is_none(){return at.saturating_sub(issued)<=FOCUS_GRACE_MS;}
    !seen&&front==prior
}

pub(super) fn click_origin(click: Option<RectI>, actual: RectI, screen: RectI) -> Option<RectI> {
    let rect = click.unwrap_or(actual);
    (rect.width() >= 3
        && rect.height() >= 3
        && rect.overlaps(&actual)
        && rect.left >= screen.left
        && rect.top >= screen.top
        && rect.right <= screen.right
        && rect.bottom <= screen.bottom)
        .then_some(rect)
}

// Call only with independently re-resolved visible launcher and owner.
// Keep the accepted click's origin fixed rather than retargeting the pose.
fn same_semantic_launcher(origin:Launcher,expected:&super::deck::Owner,current:Launcher,owner:Option<&super::deck::Owner>)->bool {
    current.anchor.bar==origin.anchor.bar&&origin.still_on_output(current.side,current.screen,current.scale)
        &&owner==Some(expected)
}

fn same_clicked_cell(clicked:RectI,current:RectI)->bool {
    let center=|r:RectI|(r.left+r.width()/2,r.top+r.height()/2);
    let a=center(clicked);let b=center(current);
    clicked.overlaps(&current) && current.contains(a.0,a.1) && clicked.contains(b.0,b.1)
}

fn now() -> u64 {
    unsafe { GetTickCount64() }
}

fn detached_epoch(w: isize) -> Option<u64> {
    crate::window::notes::open_generation(HWND(w as *mut _))
}

/// Generic external HWNDs retain their historical focus helper; Notes must never inject
/// input, switch desktops, or re-focus a stale/recycled document when Windows denies activation.
fn activate_expected(w:isize, expected:Option<u64>) {
    let hwnd=HWND(w as *mut _);
    if let Some(epoch)=expected {
        if detached_epoch(w)!=Some(epoch) { return; }
        use windows::Win32::UI::WindowsAndMessaging::{ShowWindow,SetForegroundWindow,SW_RESTORE};
        if winwatch::is_minimized(w) { unsafe { let _=ShowWindow(hwnd,SW_RESTORE); } }
        if detached_epoch(w)==Some(epoch) { unsafe{let _=SetForegroundWindow(hwnd);} }
    } else if crate::window::notes::detached_app(hwnd).is_none() { winwatch::activate(w); }
}

fn relevant_front(_w:isize,_epoch:Option<u64>)->Option<isize>{window_motion::root_foreground()}

fn focus_allowed(front: Option<isize>, original: Option<isize>, target: isize) -> bool {
    front == original || front == Some(target)
}

// A covered window can look closed to the user even when it isn't iconic.
// Only the art is shared. Restore receipts and observer claims stay iconic-only.
fn wants_open_cue(minimized: bool, front: Option<isize>, target: isize) -> bool {
    minimized || front != Some(target)
}

impl Host {
    fn open_effect_enabled(&self) -> bool {
        self.cfg.window_effect == WindowEffect::Casino && self.motion && crate::window::motion::enabled()
    }

    fn launcher(&self, source: usize, group: &Group, click: Option<RectI>) -> Option<Launcher> {
        let b = self.bars.get(source).filter(|b| b.hiding.place() == Place::Out)?;
        let index = self.bar_groups(source).iter().position(|g| g.same_slot(group))?;
        let pin = self.pin_entry(group);
        if b.identity_of(index) != Some((group.key.as_str(), pin.as_deref())) { return None; }
        // Validate the actual group/cell while handling the click. Never
        // substitute "More" or move an origin to another app after redraw.
        let actual = b.part_on_screen(BarHit::Task(index))?;
        let (screen, scale) = (b.monitor.rect, b.monitor.scale);
        let rect = click_origin(click, actual, screen)?;
        Some(Launcher { anchor: Anchor { bar: b.hwnd.0 as isize, rect }, side: b.side, screen, scale })
    }

    fn detached_launcher(&self, window: isize, source: usize, click: Option<RectI>) -> Option<Launcher> {
        let b = self.bars.get(source).filter(|b| b.hiding.place() == Place::Out)?;
        let app=crate::window::notes::detached_app(HWND(window as *mut _))?;
        let actual = b.part_on_screen(crate::taskbar::bar::detached_hit(app))?;
        let screen = b.monitor.rect;
        let rect = click_origin(click, actual, screen)?;
        Some(Launcher { anchor: Anchor { bar: b.hwnd.0 as isize, rect }, side:b.side, screen, scale:b.monitor.scale })
    }

    pub(in crate::taskbar) fn cancel_owned_open(&mut self,w:isize) {
        if self.card.local_reveal.as_ref().is_some_and(|p|p.window==w){self.cancel_open_motion();}
    }

    pub(in crate::taskbar) fn owned_detached_dock(&mut self, hwnd: HWND, generation:u64, source:isize, kind:crate::taskbar::DetachedDockMotion) -> bool {
        use crate::taskbar::DetachedDockMotion as Op;
        let w = hwnd.0 as isize;
        if detached_epoch(w) != Some(generation) { return false }
        if !crate::window::notes::owns_custom_motion(hwnd) {
            self.cancel_owned_open(w);
            self.retire_detached_effects(w);
            return false; // caller falls back to the real native state change
        }
        let index = self.bar_index(HWND(source as *mut _));
        let origin = index.and_then(|i| self.detached_launcher(w,i,None));
        match kind {
            Op::Launched => {
                self.retire_detached_effects(w);
                self.sample_owned_detached(w,generation);
                if self.open_effect_enabled() && let Some(origin) = origin {
                    self.cancel_open_motion();
                    let owner=super::deck::Owner::Detached{bar:origin.anchor.bar,window:w,generation};
                    let _dealt=self.deal_open(origin,owner);
                    #[cfg(test)]
                    if _dealt {
                        crate::taskbar::notes_dock_fixture::record("launch",w,origin.anchor.rect);
                    }
                } else if let (Some(i), Some(o)) = (index, origin) { self.owned_glide(w, i, o.anchor.rect, None, true); }
                false
            }
            Op::Restore => {
                if !winwatch::is_minimized(w) { return false }
                self.retire_detached_effects(w);
                if self.open_effect_enabled() && let (Some(i),Some(_)) = (index,origin) {
                    self.focus_with_casino(w,i,None);
                    true
                } else {
                    // For Glide, wait until the same window has actually restored before acknowledging.
                    if self.cfg.window_effect == WindowEffect::Glide { self.note_detached_restore_source(w,generation,origin.map(|o|o.anchor)); }
                    false
                }
            }
            Op::Minimize => {
                self.cancel_owned_open(w);
                self.retire_restore_receipt(w);
                self.retire_detached_effects(w);
                self.owned_detached_minimize_intent(w,generation,origin.map(|o|o.anchor));
                false
            }
        }
    }

    fn group_launch_owner(&self, origin:Launcher, group:&Group)->super::deck::Owner {
        super::deck::Owner::External { bar:origin.anchor.bar,key:group.key.clone(),pin:self.pin_entry(group) }
    }

    fn window_launch_owner(&self, window:isize, origin:Launcher)->Option<super::deck::Owner> {
        if let Some(generation)=detached_epoch(window) {
            Some(super::deck::Owner::Detached { bar:origin.anchor.bar,window,generation })
        } else {
            self.tasks.group_of(window).map(|i|self.group_launch_owner(origin,&self.tasks.groups()[i]))
        }
    }

    fn deal_open(&mut self, origin:Launcher, owner:super::deck::Owner)->bool {
        if !self.open_effect_enabled() || self.effect_suppressed(origin.screen) { return false; }
        let Some(i)=self.bar_index(HWND(origin.anchor.bar as *mut _)) else {return false};
        if self.bars[i].hiding.place()!=Place::Out || !origin.still_on_output(self.bars[i].side,self.bars[i].monitor.rect,self.bars[i].monitor.scale) {return false;}
        if self.card.local_reveal.as_ref().is_some_and(|p|p.owner==owner) {self.cancel_open_motion();}
        self.play_deck_owned(i,origin.anchor.rect,true,Some(owner))
    }

    fn deal_group_open(&mut self, source:usize, group:&Group, exact:Option<RectI>)->bool {
        let Some(origin)=self.launcher(source,group,exact) else {return false};
        let owner=self.group_launch_owner(origin,group);
        self.deal_open(origin,owner)
    }

    #[cfg(test)]
    pub(in crate::taskbar) fn fixture_deal_group_open(&mut self, source:usize, group:&Group, exact:Option<RectI>)->bool {
        // Exercise the exact production dispatch+cue sequence without
        // executing a real program or asking the shell to activate anything.
        let mut dispatched=0;
        let played=self.launch_from_dock_with(Some(source),group,"owned fixture only".into(),None,exact,|entry,fallback|{
            assert_eq!(entry,"owned fixture only");
            assert!(fallback.is_none());
            dispatched+=1;
        });
        assert_eq!(dispatched,1);
        played
    }

    fn launcher_for_window(&self, window: isize, source: usize, click: Option<RectI>) -> Option<Launcher> {
        if detached_epoch(window).is_some() { return self.detached_launcher(window,source,click) }
        let group = &self.tasks.groups()[self.tasks.group_of(window)?];
        self.launcher(source, group, click)
    }

    pub(super) fn focus_with_casino(&mut self,window:isize,source:usize,click:Option<RectI>) {
        self.focus_with_casino_using(window,source,click,false,Box::new(activate_expected));
    }

    #[cfg(test)]
    pub(in crate::taskbar) fn fixture_focus_with_casino(&mut self,window:isize,source:usize,click:Option<RectI>,dispatch:impl FnOnce(isize)+'static) {
        self.focus_with_casino_using(window,source,click,true,Box::new(move |w,_|dispatch(w)));
    }

    fn focus_with_casino_using(&mut self,window:isize,source:usize,click:Option<RectI>,_fixture_no_focus:bool,dispatch:NativeDispatch) {
        let clicked=now();
        let Some(identity)=window_motion::window_identity(window)else{return;};
        let epoch=detached_epoch(window);
        if crate::window::notes::detached_app(HWND(window as *mut _)).is_some()&&epoch.is_none(){return;}
        let minimized=winwatch::is_minimized(window);
        self.card.restore_receipts.retain(|r|r.until>clicked);
        if !minimized {self.retire_restore_receipt(window);}
        if self.card.restore_receipts.iter().any(|r|r.matches(window,identity,epoch,minimized,clicked)) {
            // No replay or new flourish while the same explicit native
            // request is still awaiting Windows' asynchronous answer.
            return;
        }
        self.cancel_open_motion();
        let private=private_fixture(_fixture_no_focus);
        let front=relevant_front(window,epoch);
        let candidate=if wants_open_cue(minimized,front,window)&&self.open_effect_enabled()&&!window_motion::owned_foreground(window) {
            self.launcher_for_window(window,source,click).and_then(|origin|{
                let current=self.launcher_for_window(window,source,None)?;
                if !same_clicked_cell(origin.anchor.rect,current.anchor.rect)||self.effect_suppressed(current.screen){return None;}
                let owner=self.window_launch_owner(window,current)?;
                Some((current,owner))
            })
        }else{None};
        if minimized {
            if let Some(s)=window_motion::snapshot(window).filter(|s|s.identity==identity&&s.state==State::Minimized) {
                self.claim_explicit_restore(window,s);
            }
            self.retire_window_flight(window);
        }
        // Only the original selected HWND gets this direct native command.
        // The optional launcher art never participates in dispatch timing.
        if !window_motion::same_identity(window,identity)||epoch!=detached_epoch(window)
            ||now().saturating_sub(clicked)>MAX_DISPATCH_AGE_MS
            ||(minimized&&(!winwatch::is_minimized(window)||(!private&&!focus_allowed(relevant_front(window,epoch),front,window)))) {
            return;
        }
        let issued=now();
        if minimized {self.remember_restore_dispatch(window,identity,epoch);}
        dispatch(window,epoch);

        // Only AFTER the native dispatch returns may a decorative cue be
        // prepared. A rejected/moved slot or renderer failure cannot undo
        // or postpone Windows' already-consumed restore.
        if let Some((origin,owner))=candidate {
            self.retire_open_deck(&owner);
            let live_front=relevant_front(window,epoch);
            let reveal=LocalReveal{window,identity,epoch,origin,owner,prior_front:front,target_seen:live_front==Some(window),issued,fixture_no_focus:private};
            self.play_snap_reveal(reveal);
        }
    }

    fn reveal_launcher(&self,p:&LocalReveal)->Option<Launcher>{
        if !self.open_effect_enabled()||!window_motion::same_identity(p.window,p.identity)
            ||p.epoch!=detached_epoch(p.window)||window_motion::owned_foreground(p.window)
            ||(!p.fixture_no_focus&&!local_focus_allowed(relevant_front(p.window,p.epoch),p.prior_front,p.window,p.target_seen,p.issued,now())) {
            return None;
        }
        let sample=window_motion::snapshot(p.window)?;
        if sample.identity!=p.identity||matches!(sample.state,State::Fullscreen|State::Hidden){return None;}
        let i=self.bar_index(HWND(p.origin.anchor.bar as *mut _))?;
        let current=self.launcher_for_window(p.window,i,None)?;
        let owner=self.window_launch_owner(p.window,current)?;
        (same_semantic_launcher(p.origin,&p.owner,current,Some(&owner))
            &&same_clicked_cell(p.origin.anchor.rect,current.anchor.rect)&&!self.effect_suppressed(current.screen)).then_some(current)
    }

    fn play_snap_reveal(&mut self,mut p:LocalReveal){
        // UI/HWND discovery cannot be allowed to turn a late native answer
        // into a new animation. Fail closed for an aged gesture.
        if now().saturating_sub(p.issued)>MAX_ART_START_MS{return;}
        let Some(current)=self.reveal_launcher(&p)else{return;};
        p.origin=current;
        // A completed/retired minimize may already have a hidden native
        // renderer with cached card faces. Reuse it ONLY if ownerless and
        // hidden (never steal a peer's active native effect).
        if self.card.local_open.is_none()&&self.card.native_owner.is_none()
            &&self.card.native.as_ref().is_some_and(|v|!unsafe{IsWindowVisible(v.overlay_hwnd())}.as_bool()) {
            let v=self.card.native.take().unwrap();
            let layer=v.overlay_hwnd();
            self.card.detached_lanes.retain(|_,h|*h!=layer);
            self.card.local_open=Some(v);
        }
        if self.card.local_open.is_none(){self.card.local_open=TitleMotion::new(&self.dev).ok();}
        if now().saturating_sub(p.issued)>MAX_ART_START_MS{return;}
        let Some(local)=self.card.local_open.as_mut()else{return;};
        local.set_arcade(self.arcade_theme);
        let result=local.play_local_open(&self.dev,&self.text,&self.theme,current.anchor.rect,current.screen,current.side,current.scale,self.cfg.speed.pace());
        let art_age=now().saturating_sub(p.issued);
        if result.is_err()||art_age>MAX_ART_START_MS||!unsafe{IsWindowVisible(local.overlay_hwnd())}.as_bool(){
            local.hide();crate::log::debug("snap reveal: native already dispatched; local art unavailable");return;
        }
        crate::log::debug(&format!("snap reveal: native dispatched before local submission, age={art_age}ms"));
        self.card.local_reveal=Some(p.clone());
        #[cfg(test)] crate::taskbar::notes_dock_fixture::record("restore",p.window,current.anchor.rect);
    }
    fn remember_restore_dispatch(&mut self,window:isize,identity:Identity,epoch:Option<u64>){
        self.retire_restore_receipt(window);
        let at=now();
        self.card.restore_receipts.retain(|r|r.until>at);
        if self.card.restore_receipts.len()>=8{self.card.restore_receipts.remove(0);}
        self.card.restore_receipts.push(RestoreReceipt{window,identity,epoch,until:at+RECEIPT_MS});
    }

    pub(in crate::taskbar) fn retire_restore_receipt(&mut self,window:isize){self.card.restore_receipts.retain(|r|r.window!=window);}

    pub(in crate::taskbar) fn cancel_open_motion(&mut self) {
        self.card.local_reveal=None;
        if let Some(local)=&self.card.local_open{local.hide();}
    }

    /// Redraw and foreground callbacks check only the short-lived local
    /// acknowledgment. No timer, pending native action or capture exists.
    pub(in crate::taskbar) fn validate_local_reveal(&mut self){
        let Some(p)=self.card.local_reveal.as_ref()else{return;};
        let visible=self.card.local_open.as_ref().is_some_and(|v|unsafe{IsWindowVisible(v.overlay_hwnd())}.as_bool());
        if !visible||self.reveal_launcher(p).is_none(){self.cancel_open_motion();return;}
        if let Some(p)=self.card.local_reveal.as_mut(){
            if relevant_front(p.window,p.epoch)==Some(p.window){p.target_seen=true;}
        }
    }

    pub(in crate::taskbar) fn owns_open_observation(&self,w:isize)->bool {
        self.card.local_reveal.as_ref().is_some_and(|p|p.window==w&&window_motion::same_identity(w,p.identity)&&p.epoch==detached_epoch(w))
            &&self.card.local_open.as_ref().is_some_and(|v|unsafe{IsWindowVisible(v.overlay_hwnd())}.as_bool())
    }
    pub(in crate::taskbar) fn open_foreground_changed(&mut self){self.validate_local_reveal();}
    pub(super) fn suppress_open_on(&mut self,screen:RectI){
        if self.card.local_reveal.as_ref().is_some_and(|p|p.origin.screen.overlaps(&screen)){self.cancel_open_motion();}
    }
    pub(in crate::taskbar) fn release_open_motion(&mut self){self.cancel_open_motion();}

    #[cfg(test)]
    pub(in crate::taskbar) fn fixture_live_proxy(&self)->Option<(isize,HWND,RectI,bool)>{None}
    #[cfg(test)]
    pub(in crate::taskbar) fn fixture_live_projection(&self)->Option<(isize,HWND,RectI,u8,bool)>{None}
    pub(in crate::taskbar) fn launch_from_dock(&mut self, bar: Option<usize>, group: &Group, entry: String, fallback: Option<String>, click: Option<RectI>) {
        self.launch_from_dock_with(bar,group,entry,fallback,click,crate::taskbar::pins::launch_async);
    }

    fn launch_from_dock_with(&mut self, bar: Option<usize>, group: &Group, entry: String, fallback: Option<String>, click: Option<RectI>, launch:impl FnOnce(String,Option<String>))->bool {
        self.cancel_open_motion();
        if self.cfg.window_effect != WindowEffect::Casino
            && let Some(i) = bar
        {
            self.start_card_at(i, group, super::Action::Launch, Vec::new(), click);
        }
        // Cold launch has no destination yet. Dispatch it normally; the
        // optional cue acknowledges only the launcher click, not success.
        launch(entry,fallback);
        if self.open_effect_enabled() && let Some(i)=bar {
            return self.deal_group_open(i,group,click);
        }
        false
    }

    pub(in crate::taskbar) fn open_motion_timer(&mut self,hwnd:HWND){
        let _=unsafe{KillTimer(Some(hwnd),TIMER)};
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_open_covers_background_and_minimized_windows_but_skips_refocus() {
        assert!(wants_open_cue(false, Some(4), 8));
        assert!(wants_open_cue(false, None, 8));
        assert!(!wants_open_cue(false, Some(8), 8));
        assert!(wants_open_cue(true, Some(8), 8));
        assert!(wants_open_cue(true, Some(4), 8));
    }

    #[test]
    fn click_anchor_is_exact_but_only_output_identity_is_required_after_acceptance() {
        let screen=RectI{left:-1600,top:0,right:0,bottom:1000};
        let clicked=RectI{left:-402,top:948,right:-356,bottom:991};
        let nudged=RectI{left:-398,right:-351,..clicked};
        assert_eq!(click_origin(Some(clicked),nudged,screen),Some(clicked));
        assert_eq!(click_origin(None,nudged,screen),Some(nudged));
        assert!(same_clicked_cell(clicked,nudged));
        assert!(!same_clicked_cell(clicked,RectI{left:-360,right:-314,..clicked}));
        assert_eq!(click_origin(Some(RectI{left:-505,right:-460,..clicked}),nudged,screen),None);
        assert_eq!(click_origin(Some(RectI{bottom:1001,..clicked}),nudged,screen),None);
        let l=Launcher{anchor:Anchor{bar:5,rect:clicked},side:Side::Bottom,screen,scale:1.25};
        assert!(l.still_on_output(Side::Bottom,screen,1.25));
        assert!(!l.still_on_output(Side::Left,screen,1.25));
        assert!(!l.still_on_output(Side::Bottom,screen,1.5));
    }

    #[test]
    fn same_semantic_launcher_only_allows_current_exact_local_cell(){
        use super::super::deck::Owner;
        let screen=RectI{left:-1600,top:0,right:0,bottom:1000};
        let origin=Launcher{anchor:Anchor{bar:5,rect:RectI{left:-402,top:948,right:-356,bottom:991}},side:Side::Bottom,screen,scale:1.25};
        let shifted=Launcher{anchor:Anchor{rect:RectI{left:-330,top:948,right:-284,bottom:991},..origin.anchor},..origin};
        let pinned=Owner::External{bar:5,key:"twins".into(),pin:Some("a.lnk".into())};
        let wrong_pin=Owner::External{bar:5,key:"twins".into(),pin:Some("b.lnk".into())};
        assert!(!same_clicked_cell(origin.anchor.rect,shifted.anchor.rect));
        // No new visual origin: just confirm the already accepted click.
        assert!(same_semantic_launcher(origin,&pinned,shifted,Some(&pinned)));
        assert!(!same_semantic_launcher(origin,&pinned,shifted,Some(&wrong_pin)));
        assert!(!same_semantic_launcher(origin,&pinned,shifted,None));
        assert!(!same_semantic_launcher(origin,&pinned,Launcher{scale:1.5,..shifted},Some(&pinned)));
        assert!(!same_semantic_launcher(origin,&pinned,Launcher{anchor:Anchor{bar:9,..shifted.anchor},..shifted},Some(&pinned)));
        let detached=Owner::Detached{bar:5,window:31,generation:4};
        let stale_epoch=Owner::Detached{bar:5,window:31,generation:5};
        assert!(same_semantic_launcher(origin,&detached,shifted,Some(&detached)));
        assert!(!same_semantic_launcher(origin,&detached,shifted,Some(&stale_epoch)));
    }

    #[test]
    fn dispatch_receipt_rejects_repeat_while_iconic_but_not_new_generation_or_visible(){
        let identity=window_motion::fixture_identity(4,8);
        let r=RestoreReceipt{window:11,identity,epoch:Some(9),until:360};
        assert!(r.matches(11,identity,Some(9),true,100));
        assert!(!r.matches(11,identity,Some(9),true,360));
        assert!(!r.matches(11,identity,Some(10),true,100));
        assert!(!r.matches(12,identity,Some(9),true,100));
        assert!(!r.matches(11,window_motion::fixture_identity(4,9),Some(9),true,100));
        assert!(!r.matches(11,identity,Some(9),false,100));
    }

    #[test]
    fn local_feedback_is_short_ack_only_and_not_unrelated_focus(){
        let (prior,target,issued)=(Some(4),8,500);
        assert!(local_focus_allowed(prior,prior,target,false,issued,510));
        assert!(local_focus_allowed(Some(target),prior,target,true,issued,520));
        assert!(local_focus_allowed(None,prior,target,false,issued,660));
        assert!(!local_focus_allowed(None,prior,target,false,issued,661));
        assert!(!local_focus_allowed(prior,prior,target,true,issued,530));
        assert!(!local_focus_allowed(Some(9),prior,target,false,issued,530));
        assert!(local_focus_allowed(None,prior,target,true,issued,530));
        assert!(!local_focus_allowed(None,prior,target,true,issued,661));
        assert!(focus_allowed(None,None,target));
        assert!(!focus_allowed(Some(9),prior,target));
    }
}
