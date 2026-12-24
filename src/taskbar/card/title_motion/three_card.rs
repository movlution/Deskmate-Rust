//! Snap Reveal and its native-confirmed reverse gather. Only three local
//! decorative cards; no window pixels, geometry, or placement changes.
use windows::Foundation::Numerics::Vector3;
use windows::UI::Composition::{CompositionDrawingSurface, Compositor, ContainerVisual, SpriteVisual};
use windows::core::{HSTRING, Result};
use super::{Keys, Rect, Side, color, lerp, inward, v2};
use super::super::deck::{arcade_brush,card_surface,PRINT_GOLD,PRINT_EDGE};
#[cfg(test)]
use super::super::deck::{paint_arcade_card,ARCADE_PIPS};
use crate::{config::{Rgba,Theme}, layout::{RectF,RectI}, render::device::RenderDevice, ui::painter::{Painter,TextCache,draw_on}};

pub(super) const OPEN_MS:f32=750.0;
pub(super) const MIN_SETTLE_MS:f32=530.0;
const W:f32=54.0;
const H:f32=69.66;
const GOLD:Rgba=PRINT_GOLD;
const EDGE:Rgba=PRINT_EDGE;
const ORDER:[usize;3]=[0,2,1]; // wings below middle face

fn smooth(a:f32,b:f32,t:f32)->f32 {
    let u=((t-a)/(b-a)).clamp(0.0,1.0);
    (u*u*u*(10.0+u*(-15.0+6.0*u))).clamp(0.0,1.0)
}
fn pulse(a:f32,b:f32,t:f32)->f32 {
    if t<=a||t>=b{return 0.0}
    (((t-a)/(b-a))*std::f32::consts::PI).sin().max(0.0)
}
fn out(t:f32)->f32{1.0-(1.0-t.clamp(0.0,1.0)).powi(3)}
fn total(opening:bool)->f32{if opening{OPEN_MS}else{MIN_SETTLE_MS}}
fn face_mid(i:usize,opening:bool)->f32 {
    if opening{145.0+i as f32*48.0+50.5}else{55.0+(2-i) as f32*48.0+50.5}
}
fn times(opening:bool)->Vec<f32>{
    let end=total(opening);
    let mut t:Vec<f32>=(0..=(end/10.0) as usize).map(|n|n as f32*10.0).collect();
    // Straight interpolation over 10ms is enough for these smooth curves;
    // preserve the exact visual events while avoiding excess COM work.
    for i in 0..3{
        let start=if opening{145.0+i as f32*48.0}else{55.0+(2-i) as f32*48.0};
        t.extend([start,start+101.0,start+130.0]);
    }
    // Deliberate edge-on keys prevent interpolation between broad faces.
    for i in 0..3{t.push(face_mid(i,opening));}
    if opening{t.push(660.0);}
    t.sort_by(f32::total_cmp);t.dedup();t
}

#[derive(Clone,Copy,Debug)]
struct Pose {
    cx:f32,cy:f32,w:f32,h:f32,tilt:f32,alpha:f32,flip:f32,
    tick_x:f32,tick_y:f32,tick_radius:f32,tick_alpha:f32,
}
impl Pose {
    fn width(self)->f32{(self.w*(self.flip*std::f32::consts::PI).cos().abs()).max(1.1_f32.min(self.w))}
    // One face only. The narrow neutral edge fills the turnover midpoint.
    fn faces(self)->(f32,f32,f32){
        let front=1.0-smooth(0.46,0.50,self.flip);
        let back=smooth(0.50,0.54,self.flip);
        (front,back,(1.0-front-back).clamp(0.0,1.0))
    }
}
fn base_angle(side:Side)->f32{
    match side{Side::Bottom=>0.0,Side::Top=>180.0,Side::Left=>90.0,Side::Right=>-90.0}
}
fn transform(center:(f32,f32),side:Side,x:f32,y:f32,unit:f32)->(f32,f32){
    let (ix,iy)=inward(side);
    (center.0+(-iy*x-ix*y)*unit,center.1+(ix*x-iy*y)*unit)
}

/// Relative geometry/timing of the approved preview. All leaves rotate
/// around the same lower thumb pivot; the hand rotates with the Dock side.
fn pose(center:(f32,f32),side:Side,unit:f32,opening:bool,i:usize,t:f32)->Pose {
    let wing=i as f32-1.0;
    let t=t.clamp(0.0,total(opening));
    let (deck_scale,thumb_y,alpha,angle,fan,flip,pitch,size_pop,tick)=if opening {
        let rise=smooth(20.0,134.0,t);let tuck=smooth(655.0,750.0,t);
        let anticipation=pulse(0.0,95.0,t);
        let deck_scale=lerp(0.34,1.0,rise)*(1.0-0.155*anticipation)*lerp(1.0,0.28,tuck);
        let thumb_y=8.0-19.0*rise*(1.0-tuck);
        let lean=-8.0*pulse(0.0,104.0,t);
        let (fan_open,fan_close)=match i {
            0=>(smooth(92.0,237.0,t),smooth(505.0,630.0,t)),
            2=>(smooth(140.0,281.0,t),smooth(470.0,592.0,t)),
            _=>(0.0,0.0),
        };
        let fan=fan_open*(1.0-fan_close);
        let reveal_start=145.0+i as f32*48.0;let reveal_end=reveal_start+101.0;
        let revealed=smooth(reveal_start,reveal_end,t);
        let pop=pulse(reveal_end-12.0,reveal_end+70.0,t);
        let sway=if i==0{pulse(218.0,330.0,t)}else{pulse(260.0,372.0,t)};
        let wobble=(2.0*std::f32::consts::PI*((t-reveal_end)/98.0).clamp(0.0,1.0)).sin()
            *(1.0-smooth(reveal_end,reveal_end+98.0,t));
        let angle=lean+wing*(lerp(1.7,33.0,fan)+2.05*sway*(1.0-fan_close))
            +(if i==1{-1.0}else{wing})*(4.1*pop+1.8*wobble)*(1.0-fan_close);
        let flip=(1.0-revealed+smooth(630.0,690.0,t)).clamp(0.0,1.0);
        let pitch=lerp(0.74,1.0,rise)*(1.0-0.13*anticipation)*lerp(1.0,0.85,tuck)
            *(1.0-0.16*pulse(reveal_start,reveal_end,t));
        let alpha=0.98*smooth(0.0,37.0,t)*(1.0-smooth(685.0,750.0,t));
        (deck_scale,thumb_y,alpha,angle,fan,flip,pitch,0.17*pop,0.50*pulse(reveal_end-2.0,reveal_end+83.0,t))
    } else {
        // Native minimize is already confirmed: fan begins open, then
        // reverses right/center/left without an outward-first deal.
        let arrive=out(t/58.0);let tuck=smooth(390.0,530.0,t);
        let deck_scale=lerp(0.89,1.0,arrive)*lerp(1.0,0.27,tuck);
        let thumb_y=8.0-19.0*(1.0-tuck);
        let flip_start=55.0+(2-i) as f32*48.0;let flip_end=flip_start+101.0;
        let flip=smooth(flip_start,flip_end,t);
        let pop=pulse(flip_end-12.0,flip_end+70.0,t);
        let close=match i{2=>smooth(171.0,317.0,t),0=>smooth(244.0,390.0,t),_=>0.0};
        let fan=if i==1{0.0}else{1.0-close};
        let angle=wing*(lerp(1.7,33.0,fan)+3.4*pop*(1.0-close));
        let pitch=lerp(0.92,1.0,arrive)*lerp(1.0,0.82,tuck)*(1.0-0.15*pulse(flip_start,flip_end,t));
        let alpha=0.98*smooth(0.0,48.0,t)*(1.0-smooth(455.0,530.0,t));
        (deck_scale,thumb_y,alpha,angle,fan,flip,pitch,0.13*pop,0.36*pulse(flip_end-2.0,flip_end+80.0,t))
    };
    let card_w=(if i==1{39.0}else{37.7})*deck_scale*(1.0+size_pop);
    let card_h=card_w*1.29;
    let offset=wing*lerp(2.5,7.5,fan)*deck_scale;
    let radial=card_h*(if i==1{0.59}else{lerp(0.59,0.66,fan)});
    let (s,c)=angle.to_radians().sin_cos();
    let x=offset*c+radial*s;let y=thumb_y+offset*s-radial*c;
    let (cx,cy)=transform(center,side,x,y,unit);
    let (tick_x,tick_y)=transform(center,side,x+wing*10.0,(-75.0_f32).max(y-card_h*0.54-3.5),unit);
    Pose{cx,cy,w:card_w*unit,h:card_h*pitch*unit,tilt:base_angle(side)+angle,alpha,flip,
        tick_x,tick_y,tick_radius:(2.1+if opening{0.75*size_pop/0.17}else{0.65*size_pop/0.13})*unit,tick_alpha:tick}
}

fn extent(opening:bool,side:Side,unit:f32)->[f32;4]{
    let mut e=[0.0_f32;4];
    for t in times(opening){for i in 0..3{
        let p=pose((0.0,0.0),side,unit,opening,i,t);
        let (s,c)=p.tilt.to_radians().sin_cos();
        // Full unforeshortened width is conservative for interpolated keys.
        let rx=(p.w*c.abs()+p.h*s.abs())*0.5;let ry=(p.w*s.abs()+p.h*c.abs())*0.5;
        e[0]=e[0].min(p.cx-rx);e[1]=e[1].min(p.cy-ry);
        e[2]=e[2].max(p.cx+rx);e[3]=e[3].max(p.cy+ry);
        if p.tick_alpha>0.0{
            e[0]=e[0].min(p.tick_x-p.tick_radius);e[1]=e[1].min(p.tick_y-p.tick_radius);
            e[2]=e[2].max(p.tick_x+p.tick_radius);e[3]=e[3].max(p.tick_y+p.tick_radius);
        }
    }}
    e
}

/// Exact cell-local viewport, bounded by the rotated hand and tiny ticks.
/// At an edge uniformly reduce the hand around its fixed launcher center;
/// never independently clamp cards or spill onto another display.
pub(super) fn local_layout(dock:RectI,screen:RectI,side:Side,dpi:f32,opening:bool)->Option<(RectI,f32)> {
    if !dpi.is_finite()||dpi<=0.0||dock.width()<3||dock.height()<3
        ||dock.left<screen.left||dock.top<screen.top||dock.right>screen.right||dock.bottom>screen.bottom{return None;}
    let dpi=dpi.clamp(0.75,5.0);
    let unit=(dock.width().min(dock.height()) as f32).min(48.0*dpi)/34.0;
    let cx=dock.left as f32+dock.width() as f32*0.5;
    let cy=dock.top as f32+dock.height() as f32*0.5;
    let e=extent(opening,side,unit);
    let guard=(2.0*dpi).max(2.0);
    let available=[cx-screen.left as f32-guard,cy-screen.top as f32-guard,
        screen.right as f32-cx-guard,screen.bottom as f32-cy-guard];
    let needed=[-e[0],-e[1],e[2],e[3]];
    let mut factor=1.0_f32;
    for i in 0..4{if needed[i]>0.001{factor=factor.min(available[i]/needed[i]);}}
    // Stronger approved pop slightly widens the envelope. Keep the
    // previously accepted smallest corner cell (about a 4px card) while
    // still refusing any effectively invisible new presentation.
    if !factor.is_finite()||factor<=0.0||unit*factor<0.09{return None;}
    let unit=unit*factor;
    let view=RectI{
        left:((cx+e[0]*factor-guard).floor() as i32).min(dock.left).max(screen.left),
        top:((cy+e[1]*factor-guard).floor() as i32).min(dock.top).max(screen.top),
        right:((cx+e[2]*factor+guard).ceil() as i32).max(dock.right).min(screen.right),
        bottom:((cy+e[3]*factor+guard).ceil() as i32).max(dock.bottom).min(screen.bottom),
    };
    (view.width()>0&&view.height()>0).then_some((view,unit))
}

#[cfg(test)]
fn paint_card(p:&mut Painter,i:usize,front:bool){
    paint_arcade_card(p,i,front,RectF{x:0.0,y:0.0,w:W,h:H});
}
// Original stepped 4x4 pixel-star. No blur, spark shower or window-size
// flash; both dimensions are already included in the local extent.
fn paint_tick(p:&mut Painter,r:RectF){
    p.round_rect(RectF{x:r.x+r.w*0.25,y:r.y,w:r.w*0.5,h:r.h},0.0,GOLD);
    p.round_rect(RectF{x:r.x,y:r.y+r.h*0.25,w:r.w,h:r.h*0.5},0.0,GOLD);
}

struct Card { group:ContainerVisual,front:SpriteVisual,back:SpriteVisual,edge:SpriteVisual,tick:SpriteVisual }
struct Textures { fronts:[CompositionDrawingSurface;3],backs:[CompositionDrawingSurface;3],tick:CompositionDrawingSurface }
pub(super) struct Morph {
    root:ContainerVisual,cards:ContainerVisual,ticks:ContainerVisual,leaves:[Card;3],textures:Option<Textures>,arcade:bool,
}
impl Morph {
    pub(super) fn new(c:&Compositor,parent:&ContainerVisual)->Result<Self>{
        let root=c.CreateContainerVisual()?;let cards=c.CreateContainerVisual()?;let ticks=c.CreateContainerVisual()?;
        let leaf=||->Result<Card>{
            let group=c.CreateContainerVisual()?;let front=c.CreateSpriteVisual()?;
            let back=c.CreateSpriteVisual()?;let edge=c.CreateSpriteVisual()?;let tick=c.CreateSpriteVisual()?;
            edge.SetBrush(&c.CreateColorBrushWithColor(color(EDGE,255))?)?;
            tick.SetSize(v2(1.0,1.0))?;tick.SetCenterPoint(Vector3{x:0.5,y:0.5,z:0.0})?;
            group.Children()?.InsertAtTop(&edge)?;group.Children()?.InsertAtTop(&back)?;group.Children()?.InsertAtTop(&front)?;
            Ok(Card{group,front,back,edge,tick})
        };
        let leaves=[leaf()?,leaf()?,leaf()?];
        for i in ORDER{cards.Children()?.InsertAtTop(&leaves[i].group)?;ticks.Children()?.InsertAtTop(&leaves[i].tick)?;}
        root.Children()?.InsertAtTop(&cards)?;root.Children()?.InsertAtTop(&ticks)?;
        root.SetIsVisible(false)?;parent.Children()?.InsertAtTop(&root)?;
        Ok(Self{root,cards,ticks,leaves,textures:None,arcade:true})
    }
    pub(super) fn hide(&self){let _=self.root.SetIsVisible(false);}
    pub(super) fn count(&self)->Option<u32>{self.cards.Children().and_then(|c|c.Count()).ok().map(|n|n as u32)}
    #[allow(clippy::too_many_arguments)]
    pub(super) fn set_arcade(&mut self,arcade:bool){
        if self.arcade!=arcade {self.hide();self.textures=None;self.arcade=arcade;}
    }

    pub(super) fn play(&mut self,k:&Keys,dev:&RenderDevice,text:&TextCache,theme:&Theme,cell:Rect,
        side:Side,dpi:f32,unit:f32,opening:bool,view:Rect)->Result<()> {
        self.hide();
        // Physical group sizes are unchanged; the fixed original raster
        // is scaled by the same composition transforms at every DPI.
        let tex_dpi=dpi.clamp(0.75,3.0);
        let tw=(W*tex_dpi).ceil();let th=(H*tex_dpi).ceil();
        if self.textures.is_none(){
            let fronts=[card_surface(dev,text,theme,0,true,self.arcade)?,card_surface(dev,text,theme,1,true,self.arcade)?,card_surface(dev,text,theme,2,true,self.arcade)?];
            let backs=[card_surface(dev,text,theme,0,false,self.arcade)?,card_surface(dev,text,theme,1,false,self.arcade)?,card_surface(dev,text,theme,2,false,self.arcade)?];
            let tick=dev.create_surface(4.0,4.0)?;
            draw_on(&tick,&dev.dwrite,text,theme,1.0,|p|{
                if self.arcade {paint_tick(p,RectF{x:0.0,y:0.0,w:4.0,h:4.0});}
            })?;
            self.textures=Some(Textures{fronts,backs,tick});
        }
        let tex=self.textures.as_ref().unwrap();let size=v2(view.w,view.h);
        self.root.SetSize(size)?;self.cards.SetSize(size)?;self.ticks.SetSize(size)?;
        let times=times(opening);let v3=|x,y,z|Vector3{x,y,z};
        for (i,leaf) in self.leaves.iter().enumerate(){
            for prop in ["Offset","Scale","Opacity","RotationAngleInDegrees"]{leaf.group.StopAnimation(&HSTRING::from(prop))?;}
            for prop in ["Offset","Scale","Opacity"]{leaf.tick.StopAnimation(&HSTRING::from(prop))?;}
            leaf.group.SetOpacity(0.0)?;leaf.tick.SetOpacity(0.0)?;
            leaf.tick.SetBrush(&arcade_brush(k.c,&tex.tick)?)?;
            for (sprite,surface) in [(&leaf.front,&tex.fronts[i]),(&leaf.back,&tex.backs[i])]{
                sprite.StopAnimation(&HSTRING::from("Opacity"))?;sprite.SetOpacity(0.0)?;
                sprite.SetBrush(&arcade_brush(k.c,surface)?)?;sprite.SetSize(v2(tw,th))?;
            }
            leaf.edge.StopAnimation(&HSTRING::from("Opacity"))?;leaf.edge.SetOpacity(0.0)?;leaf.edge.SetSize(v2(tw,th))?;
            leaf.group.SetSize(v2(tw,th))?;leaf.group.SetCenterPoint(v3(tw*0.5,th*0.5,0.0))?;
            let poses:Vec<_>=times.iter().map(|&t|(t,pose(cell.centre(),side,unit,opening,i,t))).collect();
            let pos=k.c.CreateVector3KeyFrameAnimation()?;let scale=k.c.CreateVector3KeyFrameAnimation()?;
            let tick_pos=k.c.CreateVector3KeyFrameAnimation()?;let tick_scale=k.c.CreateVector3KeyFrameAnimation()?;
            for a in [&pos,&scale,&tick_pos,&tick_scale]{a.SetDuration(k.duration())?;}
            for (t,p) in &poses{
                pos.InsertKeyFrameWithEasingFunction(k.at(*t),v3(p.cx-tw*0.5,p.cy-th*0.5,0.0),&k.linear)?;
                scale.InsertKeyFrameWithEasingFunction(k.at(*t),v3(p.width()/tw,p.h/th,1.0),&k.linear)?;
                tick_pos.InsertKeyFrameWithEasingFunction(k.at(*t),v3(p.tick_x-0.5,p.tick_y-0.5,0.0),&k.linear)?;
                let edge=p.tick_radius*2.0;
                tick_scale.InsertKeyFrameWithEasingFunction(k.at(*t),v3(edge,edge,1.0),&k.linear)?;
            }
            leaf.group.StartAnimation(&HSTRING::from("Offset"),&pos)?;leaf.group.StartAnimation(&HSTRING::from("Scale"),&scale)?;
            leaf.tick.StartAnimation(&HSTRING::from("Offset"),&tick_pos)?;leaf.tick.StartAnimation(&HSTRING::from("Scale"),&tick_scale)?;
            k.scalar(&leaf.group,"RotationAngleInDegrees",&poses.iter().map(|(t,p)|(*t,p.tilt)).collect::<Vec<_>>())?;
            k.scalar(&leaf.group,"Opacity",&poses.iter().map(|(t,p)|(*t,p.alpha)).collect::<Vec<_>>())?;
            k.scalar(&leaf.front,"Opacity",&poses.iter().map(|(t,p)|(*t,p.faces().0)).collect::<Vec<_>>())?;
            k.scalar(&leaf.back,"Opacity",&poses.iter().map(|(t,p)|(*t,p.faces().1)).collect::<Vec<_>>())?;
            k.scalar(&leaf.edge,"Opacity",&poses.iter().map(|(t,p)|(*t,p.faces().2)).collect::<Vec<_>>())?;
            k.scalar(&leaf.tick,"Opacity",&poses.iter().map(|(t,p)|(*t,p.tick_alpha)).collect::<Vec<_>>())?;
        }
        self.root.SetIsVisible(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn approved_flip_order_exact_edge_keys_and_face_exclusivity() {
        for opening in [true,false]{
            let ts=times(opening);
            assert_eq!(ts.first().copied(),Some(0.0));assert_eq!(ts.last().copied(),Some(total(opening)));
            for i in 0..3{
                let mid=face_mid(i,opening);assert!(ts.contains(&mid));
                let start=pose((0.0,0.0),Side::Bottom,1.0,opening,i,0.0);
                let end=pose((0.0,0.0),Side::Bottom,1.0,opening,i,total(opening));
                assert_eq!(start.flip,if opening{1.0}else{0.0});assert_eq!(end.flip,1.0);
                assert_eq!(start.alpha,0.0);assert_eq!(end.alpha,0.0);assert_eq!(end.tick_alpha,0.0);
                let midpose=pose((0.0,0.0),Side::Bottom,1.0,opening,i,mid);
                assert_eq!(midpose.flip,0.5);assert_eq!(midpose.faces(),(0.0,0.0,1.0));
                let a=pose((0.0,0.0),Side::Bottom,1.0,opening,i,mid-51.0);
                let b=pose((0.0,0.0),Side::Bottom,1.0,opening,i,mid+51.0);
                assert_eq!(a.flip,if opening{1.0}else{0.0});assert_eq!(b.flip,if opening{0.0}else{1.0});
                for pair in ts.windows(2){
                    let a=pose((0.0,0.0),Side::Bottom,1.0,opening,i,pair[0]).faces();
                    let b=pose((0.0,0.0),Side::Bottom,1.0,opening,i,pair[1]).faces();
                    assert!(a.0*a.1==0.0&&b.0*b.1==0.0);
                    assert!(a.0*b.1==0.0&&a.1*b.0==0.0,"linear interpolation cannot cross two faces");
                    assert!((a.0+a.1+a.2-1.0).abs()<0.001);
                }
                assert!((midpose.width()-1.1).abs()<0.001);
            }
        }
        assert_eq!(face_mid(1,true)-face_mid(0,true),48.0);
        assert_eq!(face_mid(2,true)-face_mid(1,true),48.0);
        assert_eq!(face_mid(1,false)-face_mid(2,false),48.0);
        assert_eq!(face_mid(0,false)-face_mid(1,false),48.0);
    }

    #[test]
    fn local_layout_fits_rotated_full_cards_and_ticks_on_each_output_side() {
        for dpi in [0.75_f32,1.0,1.25,1.5,2.0,3.0,5.0]{
            let screen=RectI{left:-1500,top:-800,right:1100,bottom:1200};
            for dip in [22.0_f32,34.0,48.0,70.0]{
                let n=(dip*dpi).ceil() as i32;
                for side in [Side::Bottom,Side::Top,Side::Left,Side::Right]{
                    let dock=match side{
                        Side::Bottom=>RectI{left:screen.left,top:screen.bottom-n,right:screen.left+n,bottom:screen.bottom},
                        Side::Top=>RectI{left:screen.right-n,top:screen.top,right:screen.right,bottom:screen.top+n},
                        Side::Left=>RectI{left:screen.left,top:screen.top,right:screen.left+n,bottom:screen.top+n},
                        Side::Right=>RectI{left:screen.right-n,top:screen.bottom-n,right:screen.right,bottom:screen.bottom},
                    };
                    for opening in [true,false]{
                        let (view,unit)=local_layout(dock,screen,side,dpi,opening).unwrap();
                        assert!(view.left>=screen.left&&view.right<=screen.right&&view.top>=screen.top&&view.bottom<=screen.bottom);
                        assert!(view.left<=dock.left&&view.top<=dock.top&&view.right>=dock.right&&view.bottom>=dock.bottom);
                        let pad=2*n+(2.0*dpi).ceil() as i32+2;
                        assert!(view.width()<=dock.width()+2*pad&&view.height()<=dock.height()+2*pad);
                        let center=(dock.left as f32+n as f32/2.0,dock.top as f32+n as f32/2.0);
                        for t in 0..=total(opening) as u32{for i in 0..3{
                            let p=pose(center,side,unit,opening,i,t as f32);
                            let (s,c)=p.tilt.to_radians().sin_cos();
                            let rx=(p.w*c.abs()+p.h*s.abs())*0.5;let ry=(p.w*s.abs()+p.h*c.abs())*0.5;
                            assert!(p.cx-rx>=view.left as f32&&p.cx+rx<=view.right as f32);
                            assert!(p.cy-ry>=view.top as f32&&p.cy+ry<=view.bottom as f32);
                            if p.tick_alpha>0.0{
                                assert!(p.tick_x-p.tick_radius>=view.left as f32&&p.tick_x+p.tick_radius<=view.right as f32);
                                assert!(p.tick_y-p.tick_radius>=view.top as f32&&p.tick_y+p.tick_radius<=view.bottom as f32);
                            }
                            assert!((0.0..=0.98).contains(&p.alpha)&&p.w>0.0&&p.h>0.0);
                        }}
                    }
                }
            }
        }
    }

    #[test]
    fn arcade_pop_and_edge_squash_match_approved_preview_without_flash(){
        for opening in [true,false]{for i in 0..3{
            let start=if opening{145.0+i as f32*48.0}else{55.0+(2-i) as f32*48.0};
            let end=start+101.0;
            let nominal=if i==1{39.0}else{37.7};
            let pop=pose((0.0,0.0),Side::Bottom,1.0,opening,i,end+29.0);
            let expected=if opening{1.17}else{1.13};
            assert!((pop.w/nominal-expected).abs()<0.001);
            let edge=pose((0.0,0.0),Side::Bottom,1.0,opening,i,start+50.5);
            let expected_pitch=if opening{0.84}else{0.85};
            assert!((edge.h/(nominal*1.29)-expected_pitch).abs()<0.001);
            assert_eq!(edge.faces(),(0.0,0.0,1.0));
            for t in 0..=total(opening) as u32{
                let p=pose((0.0,0.0),Side::Bottom,1.0,opening,i,t as f32);
                assert!(p.tick_alpha<=if opening{0.5}else{0.36});
                assert!(p.tick_radius<=2.85+0.001&&p.alpha<=0.98);
            }
        }}
    }

    #[test]
    fn reverse_enters_face_up_then_folds_not_an_outward_deal(){
        let start=pose((0.0,0.0),Side::Bottom,1.0,false,0,0.0);
        let early=pose((0.0,0.0),Side::Bottom,1.0,false,0,48.0);
        let faceup=pose((0.0,0.0),Side::Bottom,1.0,true,0,400.0);
        assert!(start.tilt< -30.0&&early.tilt< -30.0&&faceup.flip==0.0);
        let folded=pose((0.0,0.0),Side::Bottom,1.0,false,0,390.0);
        assert!(folded.tilt.abs()<2.0&&folded.flip==1.0);
        let tucked=pose((0.0,0.0),Side::Bottom,1.0,false,0,530.0);
        assert!(tucked.w<folded.w*0.29&&tucked.alpha==0.0);
        assert_ne!(ARCADE_PIPS[0],ARCADE_PIPS[1]);assert_ne!(ARCADE_PIPS[1],ARCADE_PIPS[2]);
    }

    fn blend(dst:&mut [u8],src:&[u8],opacity:f32){
        for (d,s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)){
            let a=s[3] as f32/255.0*opacity;
            for c in 0..4{d[c]=(s[c] as f32*opacity+d[c] as f32*(1.0-a)).round().clamp(0.0,255.0) as u8;}
        }
    }

    // WARP samples the same poses, art and local layout, not OS scanout.
    #[test]
    #[ignore="serial WARP fixture; NP_SHOTS isolated output directory"]
    fn picture_three_card_morph_production_poses() {
        use crate::ui::painter::shot;
        let out=std::path::PathBuf::from(std::env::var_os("NP_SHOTS").expect("isolated output directory"));
        assert!(out.is_dir());let dev=shot::device();
        for (side,dpi,label) in [(Side::Bottom,1.0,"bottom100"),(Side::Left,1.25,"left125")]{
            let (baseline,screen,anchor)=crate::taskbar::bar::deck_visual_baseline(&dev,side,dpi);
            let (w,h)=(screen.width() as u32,screen.height() as u32);let size=w as usize*h as usize*4;
            for opening in [true,false]{
                let (view,unit)=local_layout(anchor,screen,side,dpi,opening).unwrap();
                let local=Rect::of(view,screen);let cell=Rect::of(anchor,screen);
                // Include every exact edge turnover and the final tuck,
                // keeping the established 52-image fixture contract.
                let pictures=if opening{[0.0,37.0,134.0,195.5,243.5,291.5,342.0,400.0,505.0,592.0,660.0,705.0,750.0]}
                    else{[0.0,48.0,105.5,153.5,201.5,246.0,317.0,350.0,390.0,430.0,455.0,500.0,530.0]};
                for (idx,t) in pictures.into_iter().enumerate(){
                    let mut overlay=vec![0;size];
                    for i in ORDER{
                        let q=pose(cell.centre(),side,unit,opening,i,t);
                        if q.alpha<=0.0{continue;}
                        let (f,b,e)=q.faces();let mut card=vec![0;size];
                        for (front,face,edge) in [(false,e,true),(false,b,false),(true,f,false)]{
                            if face<=0.0{continue;}
                            let layer=shot::drawn(&dev,(w,h),1.0,(0,0),Rgba(0,0,0,0),|p|{
                                p.rotated(q.cx,q.cy,q.tilt,|p|p.scaled(q.cx,q.cy,q.width()/W,q.h/H,|p|{
                                    p.moved(q.cx-W/2.0,q.cy-H/2.0,|p|{
                                        if edge{p.round_rect(RectF{x:0.0,y:0.0,w:W,h:H},0.0,EDGE);}
                                        else{paint_card(p,i,front);}
                                    });
                                }));
                            });
                            blend(&mut card,&layer,face);
                        }
                        blend(&mut overlay,&card,q.alpha);
                    }
                    for i in ORDER{
                        let q=pose(cell.centre(),side,unit,opening,i,t);
                        if q.tick_alpha<=0.0{continue;}
                        let r=q.tick_radius;
                        let layer=shot::drawn(&dev,(w,h),1.0,(0,0),Rgba(0,0,0,0),|p|{
                            paint_tick(p,RectF{x:q.tick_x-r,y:q.tick_y-r,w:r*2.0,h:r*2.0});
                        });
                        blend(&mut overlay,&layer,q.tick_alpha);
                    }
                    if idx==0||idx==12{assert!(overlay.chunks_exact(4).all(|p|p[3]==0),"no residual pixels");}
                    for (px,p) in overlay.chunks_exact(4).enumerate().filter(|(_,p)|p[3]>0){
                        let (x,y)=((px%w as usize) as f32,(px/w as usize) as f32);
                        assert!(x>=local.x&&x<local.x+local.w&&y>=local.y&&y<local.y+local.h,
                            "local art escaped actual native viewport ({x},{y}) alpha={}",p[3]);
                    }
                    let mut composed=baseline.clone();blend(&mut composed,&overlay,1.0);
                    std::fs::write(out.join(format!("three-card-morph-{label}-{}-{idx:02}-{w}x{h}.raw",if opening{"open"}else{"min"})),composed).unwrap();
                }
            }
        }
    }
}
