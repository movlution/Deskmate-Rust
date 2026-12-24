//! A local, OS-managed DWM projection for the explicitly selected window.
 //! No bitmap readback, capture file, source style, placement or resize.
 //! DWM API acceptance is not a proof that every protected/iconic app has
 //! an image; the owner must be able to fall back to the native action.
use windows::Win32::Foundation::{HWND,RECT,E_FAIL};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES,DWM_TNP_OPACITY,DWM_TNP_RECTDESTINATION,DWM_TNP_RECTSOURCE,DWM_TNP_SOURCECLIENTAREAONLY,DWM_TNP_VISIBLE,
    DWMWA_CLOAKED,DwmGetWindowAttribute,DwmQueryThumbnailSourceSize,DwmRegisterThumbnail,DwmUnregisterThumbnail,DwmUpdateThumbnailProperties,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow,GetAncestor,GetWindowRect,GetWindowThreadProcessId,GetWindowDisplayAffinity,IsIconic,IsWindow,IsWindowVisible,
    SetWindowPos,ShowWindow,SetTimer,KillTimer,SetWindowLongPtrW,GA_ROOT,GWLP_USERDATA,SW_HIDE,SWP_NOACTIVATE,SWP_NOZORDER,SWP_SHOWWINDOW,WDA_NONE,
};
use windows::core::{BOOL,Error,Result};
use super::{glide::Rect,title_motion};
use crate::{layout::RectI,render::device::RenderDevice,taskbar::{geometry::Side,window_motion::{self,Frame,Identity,State}}};

// Independent owned-HWND safety timer, never renewed. The Host's
// explicit prelude/native-confirm/fade guards are still the normal owner.
const WATCHDOG_TIMER:usize=1;
// A different timer ID makes a queued prelude WM_TIMER harmless after
// the one allowed handoff extension.
const WATCHDOG_HANDOFF_TIMER:usize=2;
const MAX_WATCHDOG_MS:u64=1120;
const MAX_ENDPOINT_MS:u64=1200;
fn endpoint_deadline(start:u64,old:u64,now:u64)->u64{
    old.max(now.saturating_add(540).min(start.saturating_add(MAX_ENDPOINT_MS)))
}
fn watchdog_ms(opening:bool,handoff:u64)->u64{
    // Opening budgets: handoff + 60 setup grace + 360 native confirm +
    // 140 final fade guard + a 40ms dispatch allowance. Reverse needs
    // only the actual shrinking leg plus enough time for its final tick.
    handoff.saturating_add(if opening{600}else{80}).min(MAX_WATCHDOG_MS)
}

fn fail<T>()->Result<T>{Err(Error::from_hresult(E_FAIL))}
fn r(r:RectI)->RECT{RECT{left:r.left,top:r.top,right:r.right,bottom:r.bottom}}
fn rect(r:RECT)->RectI{RectI{left:r.left,top:r.top,right:r.right,bottom:r.bottom}}
fn contains(outer:RectI,inner:RectI)->bool{
    inner.width()>0&&inner.height()>0&&inner.left>=outer.left&&inner.top>=outer.top&&inner.right<=outer.right&&inner.bottom<=outer.bottom
}
fn affinity(hwnd:HWND)->Option<bool>{
    let mut value=0;
    unsafe{GetWindowDisplayAffinity(hwnd,&mut value)}.ok().map(|_|value==WDA_NONE.0)
}
fn eligible(hwnd:HWND,known_affinity:bool)->bool{
    if hwnd.is_invalid()||!unsafe{IsWindow(Some(hwnd))}.as_bool()||!unsafe{IsWindowVisible(hwnd)}.as_bool()||unsafe{GetAncestor(hwnd,GA_ROOT)}!=hwnd{return false}
    let mut cloaked=0u32;
    if unsafe{DwmGetWindowAttribute(hwnd,DWMWA_CLOAKED,(&mut cloaked as *mut u32).cast(),size_of::<u32>() as u32)}.is_err()||cloaked!=0{return false}
    match affinity(hwnd){
        Some(allowed)=>allowed,
        // DWM thumbnails are OS-managed in the current desktop. Unknown
        // affinity cannot authorize a different capture or pixel readback.
        // Once a known state was read, losing that state aborts this cue.
        None=>!known_affinity,
    }
}
fn dimensions(thumb:isize)->Option<(i32,i32)>{
    let size=unsafe{DwmQueryThumbnailSourceSize(thumb)}.ok()?;
    (size.cx>0&&size.cy>0&&size.cx<=32768&&size.cy<=32768).then_some((size.cx,size.cy))
}

/// Exact source geometry, never inferred from an iconic HWND's -32000
/// native rectangle. The common case is a DWM thumbnail of the visible
/// frame. If a still-visible source has known invisible frame margins,
/// crop only when the returned source dimensions match its real outer bounds.
fn exact_crop(frame:RectI,outer:Option<RectI>,size:(i32,i32))->Option<RECT>{
    let (w,h)=size;
    if w<=0||h<=0||frame.width()<=0||frame.height()<=0{return None}
    if (frame.width(),frame.height())==size{
        return Some(RECT{left:0,top:0,right:w,bottom:h});
    }
    let outer=outer.filter(|o|contains(*o,frame)&&(o.width(),o.height())==size)?;
    Some(RECT{left:frame.left-outer.left,top:frame.top-outer.top,right:frame.right-outer.left,bottom:frame.bottom-outer.top})
}
fn can_refresh_crop(opening:bool,endpoint:bool,state:State,observed:Option<Frame>,expected:Frame,same_identity:bool)->bool{
    opening&&endpoint&&same_identity&&matches!(state,State::Normal|State::Maximized)&&observed==Some(expected)
}
fn owner(hwnd:HWND)->bool{
    let mut pid=0;
    unsafe{GetWindowThreadProcessId(hwnd,Some(&mut pid))};
    pid!=0&&pid==unsafe{GetCurrentProcessId()}
}

pub(super) struct Growth {
    hwnd:HWND,thumb:isize,source:isize,identity:Identity,known_affinity:bool,
    source_size:(i32,i32),crop:RECT,frame:Frame,anchor:RectI,side:Side,screen:RectI,opening:bool,pace:f32,
    started:Option<u64>,started_instant:Option<std::time::Instant>,deadline:Option<u64>,endpoint_armed:bool,last:Option<(RECT,u8)>,finished:bool,
}

impl Growth {
    /// Establish the relationship hidden, with source metadata verified and
    /// protection checks before any pixels could be presented.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare(_dev:&RenderDevice,source:isize,frame:Frame,anchor:RectI,side:Side,screen:RectI,opening:bool,pace:f32)->Option<Self>{
        if !pace.is_finite()||pace<=0.0||!frame.scale.is_finite()||frame.scale<=0.0
            ||frame.screen!=screen||!contains(screen,frame.rect)||!contains(screen,anchor){return None}
        let src=HWND(source as *mut _);
        let known_affinity=affinity(src).is_some();
        if !eligible(src,known_affinity){return None}
        let sample=window_motion::snapshot(source)?;
        if opening {
            if sample.state!=State::Minimized{return None}
        }else if !matches!(sample.state,State::Normal|State::Maximized)||sample.frame!=Some(frame){return None}
        // An iconic source may report unusable off-screen bounds; use only
        // the caller's already verified visible frame. Visible sources may
        // supply a complete, independently matching native outer rectangle.
        let outer=if !unsafe{IsIconic(src)}.as_bool(){
            let mut q=RECT::default();
            unsafe{GetWindowRect(src,&mut q)}.ok().map(|_|rect(q))
        }else{None};
        if screen.width()>32768||screen.height()>32768{return None;}
        let hwnd=super::overlay_window().ok()?;
        // Allocate the native destination geometry while hidden; DWM's
        // destination RECT is expressed in those actual client pixels.
        if unsafe{SetWindowPos(hwnd,None,screen.left,screen.top,screen.width(),screen.height(),SWP_NOACTIVATE|SWP_NOZORDER)}.is_err(){
            unsafe{let _=DestroyWindow(hwnd);}
            return None;
        }
        let thumb=match unsafe{DwmRegisterThumbnail(hwnd,src)}{
            Ok(t)=>t,
            Err(_)=>{unsafe{let _=DestroyWindow(hwnd);}return None}
        };
        // From registration on, all early exits run Drop on the owned host.
        let mut growth=Self{hwnd,thumb,source,identity:sample.identity,known_affinity,
            source_size:(0,0),crop:RECT::default(),frame,anchor,side,screen,opening,
            pace:pace.clamp(0.25,1.5),started:None,started_instant:None,deadline:None,endpoint_armed:false,last:None,finished:false};
        growth.source_size=dimensions(thumb)?;
        growth.crop=exact_crop(frame.rect,outer,growth.source_size)?;
        // Fail before showing when the middle-card origin would be clipped
        // on a different monitor or in a very cramped/custom Dock layout.
        let start=if opening{0.0}else{title_motion::projection_end(false)};
        let (dest,_)=growth.pose(start);
        if !growth.valid_dest(dest)||!growth.source_still_valid(){return None}
        growth.update(dest,0,false).ok()?;
        Some(growth)
    }

    pub(super) fn hwnd(&self)->HWND{self.hwnd}
    pub(super) fn handoff_ms(&self)->u64{title_motion::projection_handoff_ms(self.opening,self.pace)}
    /// Most recent successful visible DWM submission; not a displayed frame.
    pub(super) fn sample_stamp(&self)->Option<(RECT,u8)>{self.last}
    fn pose(&self,ms:f32)->(RECT,u8){
        let (p,a)=title_motion::projection_pose(Rect::of(self.frame.rect,self.screen),Rect::of(self.anchor,self.screen),self.side,self.frame.scale,self.opening,ms);
        let r=RECT{left:p.x.round() as i32,top:p.y.round() as i32,right:(p.x+p.w).round() as i32,bottom:(p.y+p.h).round() as i32};
        (r,(a.clamp(0.0,1.0)*255.0).round() as u8)
    }
    fn valid_dest(&self,dest:RECT)->bool{
        contains(RectI{left:0,top:0,right:self.screen.width(),bottom:self.screen.height()},rect(dest))
    }
    fn source_still_valid(&self)->bool{
        window_motion::same_identity(self.source,self.identity)&&eligible(HWND(self.source as *mut _),self.known_affinity)
            &&dimensions(self.thumb)==Some(self.source_size)
    }

    /// DWM can switch from an iconic source texture to the real native
    /// redirection surface during restore. Its dimensions may legitimately
    /// change by the invisible frame margins. Accept a different source
    /// crop only at the opening endpoint and only when current independent
    /// native metadata proves the exact same window and physical frame.
    /// Unknown/iconic/hidden or changed geometry cannot authorize a crop.
    fn revalidate_source(&mut self)->Result<bool>{
        let src=HWND(self.source as *mut _);
        if !window_motion::same_identity(self.source,self.identity)||!eligible(src,self.known_affinity){return fail()}
        let Some(size)=dimensions(self.thumb)else{return fail()};
        if size==self.source_size{return Ok(false)}
        let (end,_)=self.pose(title_motion::projection_end(true));
        let endpoint=self.last.is_some_and(|(dest,_)|dest==end);
        if !self.opening||!endpoint{return fail()}
        let Some(sample)=window_motion::snapshot(self.source)else{return fail()};
        if !can_refresh_crop(self.opening,endpoint,sample.state,sample.frame,self.frame,sample.identity==self.identity){return fail()}
        let mut raw=RECT::default();
        let outer=unsafe{GetWindowRect(src,&mut raw)}.ok().map(|_|rect(raw));
        let Some(crop)=exact_crop(self.frame.rect,outer,size)else{return fail()};
        // Re-observe exact state/frame/identity after the bounds query;
        // the same HWND could otherwise have moved on another thread.
        if !eligible(src,self.known_affinity)||window_motion::snapshot(self.source)!=Some(sample)||dimensions(self.thumb)!=Some(size){return fail()}
        self.source_size=size;
        self.crop=crop;
        Ok(true)
    }
    fn hide(&mut self){
        unsafe {
            let _=KillTimer(Some(self.hwnd),WATCHDOG_TIMER);
            let _=KillTimer(Some(self.hwnd),WATCHDOG_HANDOFF_TIMER);
            let _=SetWindowLongPtrW(self.hwnd,GWLP_USERDATA,0);
            let _=ShowWindow(self.hwnd,SW_HIDE);
        }
        self.last=None;
        self.finished=true;
    }

    fn watchdog_visible(&mut self)->Result<()> {
        let Some(deadline)=self.deadline else{return fail()};
        let now=unsafe{windows::Win32::System::SystemInformation::GetTickCount64()};
        if now>=deadline || !unsafe{IsWindowVisible(self.hwnd)}.as_bool() {
            crate::log::debug("dock proxy: watchdog expired or native destination hidden");
            self.hide();
            return fail();
        }
        Ok(())
    }

    /// Allow one bounded native-handoff interval when a late, valid
    /// endpoint tick consumed some of the original prelude budget. Never
    /// revive a hidden proxy or turn later polling into renewal.
    fn arm_endpoint_once(&mut self)->Result<()>{
        if self.endpoint_armed{return Ok(())}
        self.watchdog_visible()?;
        let src=HWND(self.source as *mut _);
        if !self.opening||!unsafe{IsIconic(src)}.as_bool(){self.hide();return fail();}
        let (Some(start),Some(old))=(self.started,self.deadline)else{self.hide();return fail()};
        self.endpoint_armed=true;
        let now=unsafe{windows::Win32::System::SystemInformation::GetTickCount64()};
        let deadline=endpoint_deadline(start,old,now);
        if deadline<=old{return Ok(())}
        let remaining=deadline.saturating_sub(now);
        if remaining==0||unsafe{SetTimer(Some(self.hwnd),WATCHDOG_HANDOFF_TIMER,remaining as u32,None)}==0{
            self.hide();return fail();
        }
        unsafe {
            let _=SetWindowLongPtrW(self.hwnd,GWLP_USERDATA,WATCHDOG_HANDOFF_TIMER as isize);
            let _=KillTimer(Some(self.hwnd),WATCHDOG_TIMER);
        }
        self.deadline=Some(deadline);
        Ok(())
    }
    fn update(&mut self,dest:RECT,opacity:u8,visible:bool)->Result<()>{
        if !self.valid_dest(dest){self.hide();return fail()}
        let crop_changed=match self.revalidate_source(){
            Ok(changed)=>changed,
            Err(e)=>{self.hide();return Err(e)}
        };
        // Keep the live DWM relationship stationary during the confirmed
        // handoff. Reissuing unchanged properties is unnecessary and can
        // race the iconic-to-visible texture replacement.
        if visible&&!crop_changed&&self.last==Some((dest,opacity)){return Ok(())}
        let p=DWM_THUMBNAIL_PROPERTIES{
            dwFlags:DWM_TNP_RECTDESTINATION|DWM_TNP_RECTSOURCE|DWM_TNP_VISIBLE|DWM_TNP_OPACITY|DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination:dest,rcSource:self.crop,opacity,fVisible:BOOL(visible as i32),fSourceClientAreaOnly:BOOL(0),
        };
        if let Err(e)=unsafe{DwmUpdateThumbnailProperties(self.thumb,&p)}{self.hide();return Err(e)}
        self.last=visible.then_some((dest,opacity));
        Ok(())
    }
    /// Start with the same monotonic tick as the already prepared card cue.
    /// The destination is placed under that exact owned, click-through cue;
    /// its entire surface is otherwise transparent.
    pub(super) fn begin(&mut self,above:HWND,at:u64,instant:std::time::Instant)->Result<()>{
        if self.started.is_some()||self.finished||above==self.hwnd||!owner(above)||!unsafe{IsWindowVisible(above)}.as_bool(){self.hide();return fail()}
        let elapsed=(unsafe{windows::Win32::System::SystemInformation::GetTickCount64()}).saturating_sub(at);
        let remaining=watchdog_ms(self.opening,self.handoff_ms()).saturating_sub(elapsed);
        if remaining==0{self.hide();return fail();}
        let visual_ms=instant.elapsed().as_secs_f32()*1000.0/self.pace;
        let (dest,opacity)=self.pose(visual_ms);
        self.update(dest,opacity,true)?;
        // Arm the proxy's own window before publishing any pixels. Its
        // existing shared overlay wndproc hides it on a matching timer,
        // even if the Dock host's animation timer is subsequently lost.
        if unsafe{SetTimer(Some(self.hwnd),WATCHDOG_TIMER,remaining as u32,None)}==0{
            self.hide();return fail();
        }
        unsafe{let _=SetWindowLongPtrW(self.hwnd,GWLP_USERDATA,WATCHDOG_TIMER as isize);}
        let result=unsafe{SetWindowPos(self.hwnd,Some(above),self.screen.left,self.screen.top,self.screen.width(),self.screen.height(),SWP_NOACTIVATE|SWP_SHOWWINDOW)};
        if let Err(e)=result{self.hide();return Err(e)}
        self.started=Some(at);
        self.started_instant=Some(instant);
        self.deadline=Some(at.saturating_add(watchdog_ms(self.opening,self.handoff_ms())));
        Ok(())
    }
    /// true until projection reaches the precise endpoint. Opening keeps
    /// its last full-size image for the bounded native handoff; minimizing
    /// hides at the card. No new activation or source changes are issued here.
    pub(super) fn step(&mut self,at:u64,force_endpoint:bool)->Result<bool>{
        let (Some(start),Some(instant))=(self.started,self.started_instant)else{return fail()};
        if at<start{return fail();}
        if self.finished{ return if self.opening{fail()}else{Ok(false)}; }
        self.watchdog_visible()?;
        // The high-resolution visual time prevents repeats/jumps due solely
        // to GetTickCount64 quantization. Ownership watchdogs stay coarse
        // and unchanged; only a validated forced endpoint can fast-forward.
        let phase=instant.elapsed().as_secs_f32()*1000.0/self.pace;
        let end=title_motion::projection_end(self.opening);
        let ending=force_endpoint||phase>=end;
        let ms=if ending{end}else{phase};
        let (dest,opacity)=self.pose(ms);
        self.update(dest,opacity,true)?;
        if ending {
            if self.opening{self.arm_endpoint_once()?;}else{self.hide();}
        }
        Ok(!ending)
    }
    /// Caller uses this only after independently confirming the native
    /// window has actually restored at the same frame. The last projection
    /// never moves during fade-out.
    pub(super) fn fade(&mut self,opacity:u8)->Result<()>{
        self.watchdog_visible()?;
        let Some((dest,_))=self.last else{return fail()};
        let (exact,_)=self.pose(title_motion::projection_end(true));
        if !self.opening||self.finished||dest!=exact {self.hide();return fail()}
        self.update(dest,opacity,true)?;
        if opacity==0{self.hide();}
        Ok(())
    }
    #[cfg(test)]
    pub(super) fn fixture_projection(&self)->Option<(HWND,RectI,u8)>{
        let (q,a)=self.last?;
        if self.finished||!unsafe{IsWindowVisible(self.hwnd)}.as_bool(){return None}
        Some((self.hwnd,RectI{left:q.left+self.screen.left,top:q.top+self.screen.top,right:q.right+self.screen.left,bottom:q.bottom+self.screen.top},a))
    }
}
impl Drop for Growth {
    fn drop(&mut self){
        self.hide();
        unsafe{let _=DwmUnregisterThumbnail(self.thumb);let _=DestroyWindow(self.hwnd);}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_proxy_watchdog_never_outlives_native_guard() {
        assert_eq!(title_motion::projection_handoff_ms(true,0.36),180);
        assert_eq!(title_motion::projection_handoff_ms(true,0.6),300);
        assert_eq!(title_motion::projection_handoff_ms(true,0.9),450);
        assert_eq!(watchdog_ms(true,180),780);
        assert_eq!(watchdog_ms(true,300),900);
        assert_eq!(watchdog_ms(true,450),1050);
        assert_eq!(watchdog_ms(false,555),635);
        assert_eq!(watchdog_ms(true,u64::MAX),MAX_WATCHDOG_MS);
        assert!(MAX_WATCHDOG_MS<=MAX_ENDPOINT_MS);
        assert_eq!(endpoint_deadline(1000,2086,1486),2086,"on-time endpoint does not renew or shorten");
        assert_eq!(endpoint_deadline(1000,2086,1640),2180,"late endpoint gets one bounded interval");
        assert_eq!(endpoint_deadline(1000,2086,1770),2200,"hard original-start cap");
        assert_ne!(WATCHDOG_TIMER,WATCHDOG_HANDOFF_TIMER,"queued prelude timer cannot hide the handoff");
    }

    #[test]
    fn new_crop_requires_same_exact_visible_native_frame_at_open_endpoint(){
        let expected=Frame{rect:RectI{left:100,top:40,right:700,bottom:440},screen:RectI{right:1920,bottom:1080,..Default::default()},scale:1.0};
        let moved=Frame{rect:RectI{left:101,..expected.rect},..expected};
        assert!(can_refresh_crop(true,true,State::Normal,Some(expected),expected,true));
        assert!(can_refresh_crop(true,true,State::Maximized,Some(expected),expected,true));
        for state in [State::Minimized,State::Hidden,State::Fullscreen]{
            assert!(!can_refresh_crop(true,true,state,Some(expected),expected,true));
        }
        assert!(!can_refresh_crop(false,true,State::Normal,Some(expected),expected,true));
        assert!(!can_refresh_crop(true,false,State::Normal,Some(expected),expected,true));
        assert!(!can_refresh_crop(true,true,State::Normal,Some(expected),expected,false));
        assert!(!can_refresh_crop(true,true,State::Normal,Some(moved),expected,true));
        assert!(!can_refresh_crop(true,true,State::Normal,None,expected,true));
    }

    #[test]
    fn crop_only_uses_measured_visible_frame_or_confirmed_native_margins(){
        let f=RectI{left:-900,top:80,right:-300,bottom:480};
        assert_eq!(exact_crop(f,None,(600,400)),Some(RECT{left:0,top:0,right:600,bottom:400}));
        let outer=RectI{left:-908,top:80,right:-292,bottom:488};
        assert_eq!(exact_crop(f,Some(outer),(616,408)),Some(RECT{left:8,top:0,right:608,bottom:400}));
        assert_eq!(exact_crop(f,None,(616,408)),None,"never guess iconic borders");
        assert_eq!(exact_crop(f,Some(outer),(615,408)),None);
        // The same exact native frame may change from the visible-frame
        // iconic texture to the larger, observed outer redirection surface.
        let first=exact_crop(f,None,(600,400)).unwrap();
        let restored=exact_crop(f,Some(outer),(616,408)).unwrap();
        assert_ne!(first,restored);
        assert_eq!(first.right-first.left,restored.right-restored.left);
        assert_eq!(first.bottom-first.top,restored.bottom-restored.top);
        assert_eq!(exact_crop(f,None,(0,0)),None);
        assert_eq!(exact_crop(f,Some(RectI{left:-32000,top:-32000,right:-31840,bottom:-31972}),(160,28)),None);
    }
}
