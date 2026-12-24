//! Three miniature cards that fan out from, and return to, a dock app icon.

use windows::Foundation::{
    TimeSpan,
    Numerics::{Vector2, Vector3},
};
use windows::UI::Composition::{CompositionBitmapInterpolationMode, CompositionDrawingSurface, CompositionStretch, CompositionSurfaceBrush, Compositor, ContainerVisual, SpriteVisual, Desktop::DesktopWindowTarget};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, GWLP_USERDATA, HWND_TOPMOST, KillTimer, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
};
use windows::core::{HSTRING, Result};

use crate::{
    config::{Rgba, Theme},
    layout::{RectF, RectI},
    render::device::RenderDevice,
    ui::painter::{Align, Painter, TextCache, TextStyle, draw_on},
};
use super::{Side, make_overlay};

pub(super) const W: f32 = 34.0;
pub(super) const H: f32 = 46.0;
/// The dock thickness the cards' sizes above are made for (DIP).
const MADE_FOR: f32 = 48.0;

/// How much bigger or smaller the cards are drawn on a dock `thick` DIPs
/// thick: in step with it, within reason.
pub(super) fn card_size(thick: f32) -> f32 {
    (thick / MADE_FOR).clamp(0.5, 1.5)
}
const DEAL_MS: u32 = 720;
const GATHER_MS: u32 = 440;
fn motion_ms(opening:bool,pace:f32)->u32 {
    super::visual_ms((if opening{DEAL_MS}else{GATHER_MS}) as f32,pace)
}
/// The part of a deal after which the cards rest in their fan.
const FANNED_AT: f32 = 0.80;
/// One readable 180-degree reveal per card instead of repeated spinning.
const DEAL_TURNS: usize = 1;
/// When each card starts turning (the middle first) and how long its turns
/// take, as parts of the deal.
const DEAL_FROM: [f32; 3] = [0.20, 0.15, 0.10];
const DEAL_SPIN: f32 = 0.40;
/// Where a card is at the start of an animation that takes over: wherever
/// the one before left it.
const FROM_HERE: &str = "this.StartingValue";

#[derive(Clone, Copy)]
struct Pose {
    x: f32,
    y: f32,
    turn: f32,
    scale: f32,
    face: f32,
    opacity: f32,
}

fn vec2(x: f32, y: f32) -> Vector2 {
    Vector2 { x, y }
}

fn vec3(x: f32, y: f32, z: f32) -> Vector3 {
    Vector3 { x, y, z }
}

fn direction(side: Side, lift: f32, fan: f32) -> (f32, f32) {
    match side {
        Side::Bottom => (fan, -lift),
        Side::Top => (fan, lift),
        Side::Left => (lift, fan),
        Side::Right => (-lift, fan),
    }
}

/// When card `card` is edge-on, half way through each of its turns.
fn turns(open: bool, card: usize) -> Vec<f32> {
    if open {
        let step = DEAL_SPIN / DEAL_TURNS as f32;
        (0..DEAL_TURNS).map(|k| DEAL_FROM[card] + (k as f32 + 0.5) * step).collect()
    } else {
        vec![[0.41, 0.50, 0.59][card]]
    }
}

/// Whether a card shows its face after `turned` half turns.
fn face_up(open: bool, turned: usize) -> bool {
    (turned % 2 == 1) == open
}

fn mix(a: Pose, b: Pose, t: f32) -> Pose {
    let m = |x: f32, y: f32| x + (y - x) * t;
    Pose { x: m(a.x, b.x), y: m(a.y, b.y), turn: m(a.turn, b.turn), scale: m(a.scale, b.scale), face: m(a.face, b.face), opacity: m(a.opacity, b.opacity) }
}

fn keyframes(open: bool, card: usize) -> Vec<(f32, Pose)> {
    let wing = [-1.0, 1.0, 0.0][card];
    let stack = Pose { x: (card as f32 - 1.0) * 1.3, y: 21.0 + card as f32 * 1.5, turn: (card as f32 - 1.0) * 2.5, scale: 0.70, face: 1.0, opacity: 1.0 };
    let fan = Pose { x: 32.0 * wing, y: if card == 2 { 61.0 } else { 51.0 }, turn: wing * 24.0, scale: 1.0, face: 1.0, opacity: 1.0 };
    if open {
        // Off the stack, each original pixel Ace reveals once, rises,
        // gives one restrained pop and settles into the same fan.
        let from = DEAL_FROM[card];
        let step = DEAL_SPIN / DEAL_TURNS as f32;
        let along = |p: f32, face: f32| {
            let lift = 9.0 * (p * std::f32::consts::PI).sin();
            Pose { y: mix(stack, fan, p).y + lift, face, ..mix(stack, fan, p) }
        };
        let mut k = vec![(0.0, Pose { y: stack.y - 5.0, opacity: 0.0, ..stack }), (0.08, stack), (from, along(0.0, 1.0))];
        for turn in 0..DEAL_TURNS {
            let edge = (turn as f32 + 0.5) / DEAL_TURNS as f32;
            k.push((from + (turn as f32 + 0.5) * step, along(edge, 0.055)));
            k.push((from + (turn as f32 + 1.0) * step, along((turn as f32 + 1.0) / DEAL_TURNS as f32, 1.0)));
        }
        // The last turn ends on the fan: pop past it a little, then rest.
        k.pop();
        k.push((from + DEAL_SPIN, Pose { y: fan.y + 4.0, turn: fan.turn * 1.13, scale: 1.10, ..fan }));
        k.push((from + DEAL_SPIN + 0.10, Pose { y: fan.y, turn: fan.turn * 0.98, scale: 0.985, ..fan }));
        k.push((FANNED_AT, fan));
        k.push((1.0, Pose { y: fan.y + 5.0, scale: 0.96, opacity: 0.0, ..fan }));
        k
    } else {
        let flip = turns(false, card)[0];
        let edge = Pose { x: fan.x * 0.54, y: 42.0, turn: fan.turn * 0.65, scale: 0.93, face: 0.055, opacity: 1.0 };
        vec![
            (0.0, Pose { opacity: 0.0, ..fan }),
            (0.12, fan),
            (flip - 0.15, fan),
            (flip, edge),
            (flip + 0.15, stack),
            (0.81, stack),
            (1.0, Pose { y: 5.0, scale: 0.52, opacity: 0.0, ..stack }),
        ]
    }
}

fn viewport(anchor: RectI, mon: RectI, dpi: f32) -> RectI {
    let x = (anchor.left + anchor.right) / 2;
    let y = (anchor.top + anchor.bottom) / 2;
    let extent = (108.0 * dpi).ceil() as i32;
    RectI { left: (x - extent).max(mon.left), top: (y - extent).max(mon.top), right: (x + extent).min(mon.right), bottom: (y + extent).min(mon.bottom) }
}

/// Uniformly fit every card path about the exact clicked center at a
/// corner/edge. The conservative full-radius bound is independent of
/// roll/foreshortening, so every interpolated segment fits; no clipped
/// neighboring wing and no independent drift of any of the three cards.
fn flight_fit(anchor:RectI,view:RectI,dpi:f32,side:Side)->Option<f32>{
    if !dpi.is_finite()||dpi<=0.0||view.width()<=0||view.height()<=0{return None;}
    let (w,h)=((W*dpi).ceil(),(H*dpi).ceil());
    let cx=(anchor.left as f32+anchor.right as f32)*0.5-view.left as f32;
    let cy=(anchor.top as f32+anchor.bottom as f32)*0.5-view.top as f32;
    let mut ext=[0.0_f32;4];
    for opening in [true,false]{for i in 0..3{for (_,p) in keyframes(opening,i){
        let (dx,dy)=direction(side,p.y*dpi,p.x*dpi);
        let radius=w.hypot(h)*0.5*p.scale;
        ext[0]=ext[0].max(radius-dx);
        ext[1]=ext[1].max(radius-dy);
        ext[2]=ext[2].max(radius+dx);
        ext[3]=ext[3].max(radius+dy);
    }}}
    let avail=[cx-1.0,cy-1.0,view.width() as f32-cx-1.0,view.height() as f32-cy-1.0];
    let mut factor=1.0_f32;
    for i in 0..4{if ext[i]>0.001{factor=factor.min(avail[i]/ext[i]);}}
    (factor.is_finite()&&factor>0.05).then_some(factor)
}

// Original, normalized 40x52 print design approved in the Arcade Ace
// preview. These are our own grid masks, not game sprites or fonts.
pub(super) const ART_W:f32=40.0;
pub(super) const ART_H:f32=52.0;
pub(super) const PRINT_GOLD:Rgba=Rgba(188,153,98,255);
pub(super) const PRINT_EDGE:Rgba=Rgba(197,155,94,255);
const PAPER:Rgba=Rgba(240,225,187,255);
const WINE:Rgba=Rgba(119,47,67,255);
const INDIGO:Rgba=Rgba(44,51,85,255);
const RANK_A:[&str;7]=["01110","11011","11011","11111","11011","11011","11011"];
pub(super) const ARCADE_PIPS:[[&str;9];3]=[
    ["000010000","000111000","001111100","011111110","111111111","111111111","011010110","000010000","000111000"],
    ["011000110","111101111","111111111","111111111","011111110","001111100","000111000","000010000","000000000"],
    ["000010000","000111000","001111100","011111110","111111111","011111110","001111100","000111000","000010000"],
];
// Cold deck order is left, right, center; warm hand uses left, center,
// right. The same spatial Ace has the same original face and back.
fn cold_suit(i:usize)->usize{[0,2,1][i]}

fn patch(p:&mut Painter,x:f32,y:f32,w:f32,h:f32,c:Rgba){
    p.round_rect(RectF{x,y,w,h},0.0,c);
}
fn print_mask(p:&mut Painter,bits:&[&str],x:f32,y:f32,scale:f32,c:Rgba){
    // Merge adjacent lit squares into row runs; no text shaping/font
    // fallback, and first-use texture preparation stays economical.
    for (row,s) in bits.iter().enumerate(){
        let bytes=s.as_bytes();let mut col=0;
        while col<bytes.len(){
            if bytes[col]!=b'1'{col+=1;continue;}
            let start=col;while col<bytes.len()&&bytes[col]==b'1'{col+=1;}
            patch(p,x+start as f32*scale,y+row as f32*scale,(col-start) as f32*scale,scale,c);
        }
    }
}
fn print_shape(p:&mut Painter,inset:f32,c:Rgba){
    let (l,r,t,b)=(inset,ART_W-inset,inset,ART_H-inset);
    let pts=[(l+2.0,t),(r-2.0,t),(r-2.0,t+1.0),(r,t+2.0),
        (r,b-2.0),(r-2.0,b-2.0),(r-2.0,b),(l+2.0,b),
        (l+2.0,b-1.0),(l,b-2.0),(l,t+2.0),(l+2.0,t+2.0)];
    p.fill_polygon(&pts.map(|(x,y)|vec2(x,y)),c);
}
fn print_rule(p:&mut Painter,c:Rgba){
    for (x,y,w,h) in [(3.0,3.0,34.0,1.0),(3.0,48.0,34.0,1.0),
        (3.0,4.0,1.0,44.0),(36.0,4.0,1.0,44.0)]{
        patch(p,x,y,w,h,c);
    }
}
fn face_print(p:&mut Painter,i:usize){
    print_shape(p,0.0,Rgba(123,103,75,255));
    print_shape(p,1.0,Rgba(213,189,139,255));
    print_shape(p,2.0,PAPER);
    print_rule(p,Rgba(196,170,119,255));
    let (ink,offset)=if i==0{(INDIGO,Rgba(123,130,151,255))}else{(WINE,Rgba(189,125,103,255))};
    print_mask(p,&RANK_A,6.0,5.0,1.0,offset);
    print_mask(p,&RANK_A,5.0,4.0,1.0,ink);
    print_mask(p,&ARCADE_PIPS[i],6.0,12.0,1.0,ink);
    print_mask(p,&ARCADE_PIPS[i],12.0,19.0,2.0,offset);
    print_mask(p,&ARCADE_PIPS[i],11.0,18.0,2.0,ink);
    p.rotated(20.0,26.0,180.0,|p|print_mask(p,&RANK_A,5.0,4.0,1.0,ink));
    patch(p,5.0,37.0,8.0,1.0,Rgba(202,174,128,255));
    patch(p,27.0,14.0,8.0,1.0,Rgba(202,174,128,255));
}
fn back_print(p:&mut Painter,i:usize){
    let (base,tiles)=if i==1{(Rgba(67,43,76,255),Rgba(98,49,72,255))}
        else{(Rgba(37,47,81,255),Rgba(70,51,88,255))};
    print_shape(p,0.0,Rgba(83,66,61,255));
    print_shape(p,1.0,PRINT_EDGE);
    print_shape(p,2.0,base);
    print_rule(p,Rgba(151,115,84,255));
    for y in (6..46).step_by(4){for x in (6..34).step_by(4){
        if ((x-6)/4+(y-6)/4)%2==0{patch(p,x as f32,y as f32,4.0,4.0,tiles);}
    }}
    for y in -10_i32..=10{for x in -10_i32..=10{
        let d=x.abs()+y.abs();
        if d==10||d==7{patch(p,(20+x) as f32,(26+y) as f32,1.0,1.0,PRINT_GOLD);}
        else if d<6&&((x+y)&1)==0{patch(p,(20+x) as f32,(26+y) as f32,1.0,1.0,Rgba(156,103,97,255));}
    }}
    patch(p,19.0,24.0,3.0,5.0,PRINT_GOLD);
    patch(p,17.0,26.0,7.0,1.0,PRINT_GOLD);
    for (x,y) in [(7.0,7.0),(30.0,7.0),(7.0,43.0),(30.0,43.0)]{
        patch(p,x,y,3.0,3.0,PRINT_EDGE);patch(p,x+1.0,y+1.0,1.0,1.0,base);
    }
    patch(p,14.0,6.0,12.0,1.0,Rgba(157,115,86,255));
    patch(p,14.0,45.0,12.0,1.0,Rgba(157,115,86,255));
}

/// Same original art for cold, warm, native-minimize and local close.
/// Include both offset shadows INSIDE the caller's existing card bounds;
/// the visual polish cannot widen any window or require more capture.
pub(super) fn paint_arcade_card(p:&mut Painter,i:usize,front:bool,r:RectF){
    p.moved(r.x,r.y,|p|p.scaled(0.0,0.0,r.w/ART_W,r.h/ART_H,|p|{
        let (sx,sy)=(38.0/ART_W,49.0/ART_H);
        p.moved(1.5,2.8,|p|p.scaled(0.0,0.0,sx,sy,|p|print_shape(p,0.0,Rgba(9,8,18,94))));
        p.moved(0.7,1.0,|p|p.scaled(0.0,0.0,sx,sy,|p|print_shape(p,0.0,Rgba(93,61,61,76))));
        p.scaled(0.0,0.0,sx,sy,|p|if front{face_print(p,i)}else{back_print(p,i)});
    }));
}

/// Legacy manual Casino remains a real card effect, but it does not get
/// the original Balatro family's print masks or stepped wine/indigo art.
fn paint_legacy_card(p:&mut Painter,i:usize,front:bool,r:RectF) {
    use crate::taskbar::gold::{CARD_BACK,CARD_FACE,CARD_GOLD,SUIT_BLACK,SUIT_RED};
    let face=RectF{x:r.x+1.0,y:r.y+1.0,w:r.w-3.0,h:r.h-4.0};
    p.round_rect(RectF{x:face.x+1.0,y:face.y+2.0,..face},3.0,Rgba(0,0,0,80));
    p.round_rect(face,3.0,if front {CARD_FACE} else {CARD_BACK});
    p.round_rect_stroke(face,3.0,1.0,CARD_GOLD);
    if front {
        let (suit,ink)=match i%3 {0=>("\u{2660}",SUIT_BLACK),1=>("\u{2665}",SUIT_RED),_=>("\u{2666}",SUIT_RED)};
        let label=TextStyle{color:ink,size:9.0,weight:600,align:Align::Center,..TextStyle::default()};
        p.text("A",RectF{x:face.x+2.0,y:face.y+1.0,w:10.0,h:12.0},&label);
        p.text(suit,RectF{x:face.x+4.0,y:face.y+11.0,w:face.w-8.0,h:face.h-21.0},
            &TextStyle{size:22.0,..label.clone()});
        p.rotated(face.x+face.w-7.0,face.y+face.h-7.0,180.0,|p|
            p.text("A",RectF{x:face.x+face.w-12.0,y:face.y+face.h-13.0,w:10.0,h:12.0},&label));
    } else {
        let inset=RectF{x:face.x+3.0,y:face.y+3.0,w:face.w-6.0,h:face.h-6.0};
        p.round_rect_stroke(inset,2.0,0.7,CARD_GOLD);
        let (x,y)=(face.x+face.w/2.0,face.y+face.h/2.0);
        p.rotated(x,y,45.0,|p|p.round_rect(RectF{x:x-5.0,y:y-5.0,w:10.0,h:10.0},1.0,CARD_GOLD));
    }
}

/// Fixed design raster. The theme identity is supplied by the Host, never
/// guessed from palette bytes or from opting into the legacy Casino engine.
pub(super) fn card_surface(dev:&RenderDevice,text:&TextCache,theme:&Theme,i:usize,front:bool,arcade:bool)->Result<CompositionDrawingSurface>{
    let surface=dev.create_surface(ART_W,ART_H)?;
    draw_on(&surface,&dev.dwrite,text,theme,1.0,|p|{
        let r=RectF{x:0.0,y:0.0,w:ART_W,h:ART_H};
        if arcade {paint_arcade_card(p,i,front,r);} else {paint_legacy_card(p,i,front,r);}
    })?;
    Ok(surface)
}
pub(super) fn arcade_brush(c:&Compositor,surface:&CompositionDrawingSurface)->Result<CompositionSurfaceBrush>{
    let brush=c.CreateSurfaceBrushWithSurface(surface)?;
    brush.SetStretch(CompositionStretch::Fill)?;
    // A platform that declines this optional preference still uses the
    // same bounded original decoration with its standard sampler.
    let _=brush.SetBitmapInterpolationMode(CompositionBitmapInterpolationMode::NearestNeighbor);
    Ok(brush)
}
fn paint(p:&mut Painter,suit:usize,x:f32,y:f32){
    paint_arcade_card(p,cold_suit(suit),true,RectF{x,y,w:W,h:H});
}
fn paint_back_for(p:&mut Painter,suit:usize){
    paint_arcade_card(p,cold_suit(suit),false,RectF{x:0.0,y:0.0,w:W,h:H});
}
// Native-close heart is the same middle Ace that the deck reveals.
pub(super) fn paint_ace(p:&mut Painter,_ink:Rgba){
    paint_arcade_card(p,1,true,RectF{x:0.0,y:0.0,w:W,h:H});
}
pub(super) fn paint_back(p:&mut Painter){
    paint_arcade_card(p,1,false,RectF{x:0.0,y:0.0,w:W,h:H});
}

struct Card {
    group: ContainerVisual,
    front: SpriteVisual,
    back: SpriteVisual,
}

struct Textures {
    fronts: [CompositionDrawingSurface; 3],
    backs: [CompositionDrawingSurface; 3],
}

/// Casino launch ownership is the exact semantic Dock cell, not its
/// current pixels. A closed/reopened detached app has a different epoch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Owner {
    External { bar: isize, key: String, pin: Option<String> },
    Detached { bar: isize, window: isize, generation: u64 },
}

impl Owner {
    pub(super) fn detached(&self) -> Option<(isize, u64)> {
        match *self { Self::Detached { window, generation, .. } => Some((window,generation)), _ => None }
    }
}

pub(super) struct Deck {
    hwnd: HWND,
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    cards: [Card; 3],
    timer: usize,
    textures: Option<Textures>,
    arcade: bool,
    anchor: RectI,
    owner: Option<Owner>,
    /// When its cards are gone (tick ms).
    until: u64,
}

impl Deck {
    pub(super) fn new(dev: &RenderDevice) -> Result<Self> {
        let (hwnd, target, root) = make_overlay(dev)?;
        let made = (|| {
            let c = &dev.compositor;
            let make_card = || -> Result<Card> {
                let group = c.CreateContainerVisual()?;
                let front = c.CreateSpriteVisual()?;
                let back = c.CreateSpriteVisual()?;
                group.Children()?.InsertAtTop(&back)?;
                group.Children()?.InsertAtTop(&front)?;
                root.Children()?.InsertAtTop(&group)?;
                Ok(Card { group, front, back })
            };
            let cards = [make_card()?, make_card()?, make_card()?];
            Ok(Self { hwnd, _target: target, root, cards, timer: 0, textures: None, arcade: true, anchor: RectI::default(), owner: None, until: 0 })
        })();
        if made.is_err() {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        made
    }

    /// Art caches belong to one design identity, not the effect enum.
    pub(super) fn set_arcade(&mut self,arcade:bool) {
        if self.arcade!=arcade {
            self.hide();
            self.textures=None;
            self.arcade=arcade;
        }
    }

    /// Whether its cards are still on screen at `now`.
    pub(super) fn busy(&self, now: u64) -> bool {
        self.until > now
    }

    pub(super) fn until(&self) -> u64 {
        self.until
    }

    /// Whether it is still playing on the icon at `anchor`.
    pub(super) fn busy_on(&self, anchor: RectI, owner: Option<&Owner>, now: u64) -> bool {
        self.busy(now) && self.anchor == anchor && self.owner.as_ref() == owner
    }

    pub(super) fn owner(&self) -> Option<&Owner> { self.owner.as_ref() }

    pub(super) fn obsolete_at(&self, anchor: RectI, owner: &Owner, now:u64) -> bool {
        self.busy(now) && self.anchor == anchor && self.owner.as_ref()!=Some(owner)
    }

    #[cfg(test)]
    pub(super) fn visible_open(&self,now:u64) -> Option<(HWND,RectI,Option<(isize,u64)>,u32,u64,RectI)> {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindowVisible};
        let owner=self.owner.as_ref()?;
        if !self.busy(now)||!unsafe{IsWindowVisible(self.hwnd)}.as_bool(){ return None }
        let mut r=RECT::default();
        unsafe{GetWindowRect(self.hwnd,&mut r)}.ok()?;
        let count=self.root.Children().and_then(|c|c.Count()).ok()? as u32;
        Some((self.hwnd,self.anchor,owner.detached(),count,self.until-now,RectI{left:r.left,top:r.top,right:r.right,bottom:r.bottom}))
    }

    pub(super) fn hide(&mut self) {
        self.until = 0;
        self.owner = None;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), self.timer);
            let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn play(
        &mut self,
        dev: &RenderDevice,
        text: &TextCache,
        theme: &Theme,
        anchor: RectI,
        monitor: RectI,
        dpi: f32,
        size: f32,
        side: Side,
        opening: bool,
        now: u64,
        owner: Option<Owner>,
        pace: f32,
    ) -> Result<()> {
        // Everything about the cards, their paths too, grows with the dock.
        let dpi = dpi * size;
        // Still playing on this icon, the cards turn round from where they
        // are, at once: nothing waits, and nothing jumps back to the start.
        let carry = self.busy_on(anchor, owner.as_ref(), now);
        if carry {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), self.timer);
            }
        } else {
            self.hide();
        }
        let view = viewport(anchor, monitor, dpi);
        let Some(fit)=flight_fit(anchor,view,dpi,side)else{self.hide();return Ok(())};
        let (w, h) = ((W * dpi).ceil(), (H * dpi).ceil());
        if self.textures.is_none() {
            let fronts=[card_surface(dev,text,theme,cold_suit(0),true,self.arcade)?,
                card_surface(dev,text,theme,cold_suit(1),true,self.arcade)?,card_surface(dev,text,theme,cold_suit(2),true,self.arcade)?];
            let backs=[card_surface(dev,text,theme,cold_suit(0),false,self.arcade)?,
                card_surface(dev,text,theme,cold_suit(1),false,self.arcade)?,card_surface(dev,text,theme,cold_suit(2),false,self.arcade)?];
            self.textures=Some(Textures{fronts,backs});
        }
        let textures = self.textures.as_ref().unwrap();

        self.root.SetSize(vec2(view.width() as f32, view.height() as f32))?;
        let cx=(anchor.left as f32+anchor.right as f32)*0.5-view.left as f32;
        let cy=(anchor.top as f32+anchor.bottom as f32)*0.5-view.top as f32;
        let c = &dev.compositor;
        let ms = motion_ms(opening,pace);
        let duration = TimeSpan { duration: i64::from(ms) * 10_000 };
        let here = HSTRING::from(FROM_HERE);
        let ease = c.CreateCubicBezierEasingFunction(vec2(0.22, 0.73), vec2(0.29, 1.0))?;

        let opacity = HSTRING::from("Opacity");
        let offset = HSTRING::from("Offset");
        let rotation = HSTRING::from("RotationAngleInDegrees");
        let scaling = HSTRING::from("Scale");

        for (i, card) in self.cards.iter().enumerate() {
            let group = &card.group;
            if !carry {
                for property in [&opacity, &offset, &rotation, &scaling] {
                    group.StopAnimation(property)?;
                }
                group.SetOpacity(0.0)?;
            }
            group.SetSize(vec2(w, h))?;
            group.SetCenterPoint(vec3(w * 0.5, h * 0.5, 0.0))?;
            let edges = turns(opening, i);
            for (visual, surface, is_front) in [(&card.front, &textures.fronts[i], true), (&card.back, &textures.backs[i], false)] {
                visual.SetBrush(&arcade_brush(c,surface)?)?;
                visual.SetSize(vec2(w, h))?;
                // Shown after `turned` half turns, or not.
                let side = |turned: usize| if face_up(opening, turned) == is_front { 1.0 } else { 0.0 };
                let show_side = c.CreateScalarKeyFrameAnimation()?;
                show_side.SetDuration(duration)?;
                if carry {
                    // The side showing now stays up until this card turns.
                    show_side.InsertExpressionKeyFrame(0.0, &here)?;
                    show_side.InsertExpressionKeyFrame(edges[0] - 0.003, &here)?;
                } else {
                    visual.StopAnimation(&opacity)?;
                    visual.SetOpacity(side(0))?;
                    show_side.InsertKeyFrame(0.0, side(0))?;
                    show_side.InsertKeyFrame(edges[0] - 0.003, side(0))?;
                }
                // Each time the card is edge-on, the other side comes up.
                for (k, edge) in edges.iter().enumerate() {
                    show_side.InsertKeyFrame(edge + 0.003, side(k + 1))?;
                    if let Some(next) = edges.get(k + 1) {
                        show_side.InsertKeyFrame(next - 0.003, side(k + 1))?;
                    }
                }
                show_side.InsertKeyFrame(1.0, side(edges.len()))?;
                visual.StartAnimation(&opacity, &show_side)?;
            }
            let alpha = c.CreateScalarKeyFrameAnimation()?;
            let slide = c.CreateVector3KeyFrameAnimation()?;
            let tilt = c.CreateScalarKeyFrameAnimation()?;
            let scale = c.CreateVector3KeyFrameAnimation()?;
            alpha.SetDuration(duration)?;
            slide.SetDuration(duration)?;
            tilt.SetDuration(duration)?;
            scale.SetDuration(duration)?;
            for (t, pose) in keyframes(opening, i) {
                if carry && t == 0.0 {
                    for a in [&alpha, &tilt] {
                        a.InsertExpressionKeyFrame(0.0, &here)?;
                    }
                    for a in [&slide, &scale] {
                        a.InsertExpressionKeyFrame(0.0, &here)?;
                    }
                    continue;
                }
                let (dx, dy) = direction(side, pose.y * dpi, pose.x * dpi);
                alpha.InsertKeyFrameWithEasingFunction(t, pose.opacity, &ease)?;
                slide.InsertKeyFrameWithEasingFunction(t, vec3(cx + dx*fit - w * 0.5, cy + dy*fit - h * 0.5, 0.0), &ease)?;
                tilt.InsertKeyFrameWithEasingFunction(t, pose.turn, &ease)?;
                scale.InsertKeyFrameWithEasingFunction(t, vec3(pose.scale * pose.face*fit, pose.scale*fit, 1.0), &ease)?;
            }
            group.StartAnimation(&opacity, &alpha)?;
            group.StartAnimation(&offset, &slide)?;
            group.StartAnimation(&rotation, &tilt)?;
            group.StartAnimation(&scaling, &scale)?;
        }

        unsafe {
            self.timer = self.timer.wrapping_add(1).max(1);
            let armed_at=windows::Win32::System::SystemInformation::GetTickCount64();
            if SetTimer(Some(self.hwnd), self.timer, ms + 30, None) != 0 {
                let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, self.timer as isize);
                SetWindowPos(self.hwnd, Some(HWND_TOPMOST), view.left, view.top, view.width(), view.height(), SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
                self.anchor = anchor;
                self.owner = owner;
                self.until = armed_at.saturating_add(u64::from(ms) + 30);
            } else { self.hide(); }
        }
        Ok(())
    }

    pub(super) fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for Deck {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
#[path = "deck_visual_fixture.rs"]
mod visual_fixture;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deck_uses_all_three_speed_presets() {
        use crate::config::BarSpeed;
        let p=[BarSpeed::Calm,BarSpeed::Normal,BarSpeed::Quick].map(BarSpeed::pace);
        assert_eq!(p.map(|p|motion_ms(true,p)),[1080,720,432]);
        assert_eq!(p.map(|p|motion_ms(false,p)),[660,440,264]);
    }

    #[test]
    fn owner_identity_keeps_twins_and_detached_epochs_distinct() {
        let a=Owner::External {bar:11,key:"shared exe".into(),pin:Some("app:A".into())};
        let b=Owner::External {bar:11,key:"shared exe".into(),pin:Some("app:B".into())};
        let unpinned=Owner::External {bar:11,key:"shared exe".into(),pin:None};
        assert_ne!(a,b);assert_ne!(a,unpinned);
        let old=Owner::Detached {bar:11,window:42,generation:1};
        let new=Owner::Detached {bar:11,window:42,generation:2};
        let other=Owner::Detached {bar:11,window:43,generation:1};
        assert_ne!(old,new);assert_ne!(old,other);
        assert_eq!(new.detached(),Some((42,2)));
    }

    #[test]
    fn dealt_cards_spin_into_a_fan_face_up_and_gather_with_one_turn() {
        for i in 0..3 {
            let opened = keyframes(true, i);
            let closed = keyframes(false, i);
            assert!(opened.windows(2).all(|s| s[0].0 < s[1].0), "{i}: {:?}", opened.iter().map(|k| k.0).collect::<Vec<_>>());
            assert!(closed.windows(2).all(|s| s[0].0 < s[1].0));
            // Edge-on exactly when the side shown changes.
            for open in [true, false] {
                let frames = keyframes(open, i);
                for t in turns(open, i) {
                    assert!(frames.iter().any(|(at, pose)| *at == t && pose.face < 0.06), "{open} {i} {t}");
                }
            }
            assert_eq!(turns(true, i).len(), DEAL_TURNS);
            assert!(face_up(true, DEAL_TURNS) && !face_up(true, 0));
            assert!(face_up(false, 0) && !face_up(false, 1));
            // The fan a deal rests in is the one a gather starts from.
            let rest = opened.iter().find(|k| k.0 == FANNED_AT).unwrap().1;
            assert_eq!((rest.x, rest.y, rest.turn), (closed[1].1.x, closed[1].1.y, closed[1].1.turn));
            assert!(closed[6].1.y < closed[1].1.y);
            assert_eq!(opened.last().unwrap().1.opacity, 0.0);
            assert_eq!(closed[6].1.opacity, 0.0);
        }
        // The middle card turns first on the way out, last on the way back.
        assert!(turns(true, 2)[0] < turns(true, 1)[0] && turns(true, 1)[0] < turns(true, 0)[0]);
        assert!(turns(false, 0)[0] < turns(false, 1)[0] && turns(false, 1)[0] < turns(false, 2)[0]);
    }

    #[test]
    fn arcade_grid_masks_and_spatial_suit_identity_are_distinct(){
        assert!(RANK_A.iter().all(|row|row.len()==5&&row.bytes().all(|b|b==b'0'||b==b'1')));
        for pip in ARCADE_PIPS{
            assert!(pip.iter().all(|row|row.len()==9&&row.bytes().all(|b|b==b'0'||b==b'1')));
            assert!(pip.iter().flat_map(|row|row.bytes()).filter(|&b|b==b'1').count()>20);
        }
        assert_ne!(ARCADE_PIPS[0],ARCADE_PIPS[1]);assert_ne!(ARCADE_PIPS[1],ARCADE_PIPS[2]);
        assert_eq!([cold_suit(0),cold_suit(1),cold_suit(2)],[0,2,1]);
        // The shape/shadow canvas is deliberately within the old bounds.
        assert!(38.0+1.5<ART_W&&49.0+2.8<ART_H);
    }

    #[test]
    #[ignore = "renders sample cards without any shell app image"]
    fn picture_dock_suit_cards() {
        crate::ui::painter::shot::take("dock-suit-cards", 136, 68, |p| {
            for i in 0..ARCADE_PIPS.len() {
                paint(p, i, 7.0 + i as f32 * 44.0, 10.0);
            }
        });
    }

    #[test]
    fn legacy_card_art_is_distinct_from_balatro_on_every_face() {
        use crate::ui::painter::shot;
        let dev=shot::device();
        let rect=RectF{x:0.0,y:0.0,w:ART_W,h:ART_H};
        for i in 0..3 {
            for front in [true,false]{
                let art=|arcade|shot::drawn(&dev,(ART_W as u32,ART_H as u32),1.0,(0,0),Rgba(0,0,0,0),|p|{
                    if arcade {paint_arcade_card(p,i,front,rect);} else {paint_legacy_card(p,i,front,rect);}
                });
                let a=art(true);let b=art(false);
                assert_eq!(a.len(),b.len());
                assert_ne!(a,b,"legacy manual Casino must never use Balatro's print");
                assert!(b.chunks_exact(4).filter(|p|p[3]>128).count()>800,"legacy face remains legible");
                assert!(a.chunks_exact(4).filter(|p|p[3]>128).count()>800,"Balatro face remains legible");
            }
        }
    }

    /// Single sheet of both faces/backs for comparison with the actual
    /// production card surfaces. It shows no private app or OS content.
    #[test]
    #[ignore = "serial WARP card identity sample"]
    fn picture_card_theme_identity() {
        crate::ui::painter::shot::take("theme-card-identity",272,132,|p|{
            for (j,arcade) in [false,true].into_iter().enumerate() {
                for i in 0..3 {for (k,front) in [true,false].into_iter().enumerate() {
                    let rect=RectF{x:8.0+(i*2+k) as f32*44.0,y:6.0+j as f32*64.0,w:ART_W,h:ART_H};
                    if arcade {paint_arcade_card(p,i,front,rect);} else {paint_legacy_card(p,i,front,rect);}
                }}
            }
        });
    }

    #[test]
    fn cards_follow_the_dock_thickness_within_reason() {
        assert_eq!(card_size(48.0), 1.0);
        assert_eq!(card_size(32.0), 32.0 / 48.0);
        assert_eq!(card_size(72.0), 1.5);
        assert_eq!(card_size(10.0), 0.5);
    }

    #[test]
    fn lift_moves_inward_for_each_edge() {
        assert_eq!(direction(Side::Bottom, 51.0, 20.0), (20.0, -51.0));
        assert_eq!(direction(Side::Top, 51.0, 20.0), (20.0, 51.0));
        assert_eq!(direction(Side::Left, 51.0, 20.0), (51.0, 20.0));
        assert_eq!(direction(Side::Right, 51.0, 20.0), (-51.0, 20.0));
    }
}
