//! Deterministic offscreen WARP QA of the production legacy Deck. Not a
//! compositor replay: exact keyframe times, poses, easing and card painters
//! are sampled into transformed PBGRA layers over the real Dock painter.
use super::*;
use crate::ui::painter::shot;
use windows::Win32::Graphics::Direct2D::ID2D1Device;

fn bezier(t: f32, a: f32, b: f32) -> f32 {
    let u=1.0-t;
    3.0*u*u*t*a + 3.0*u*t*t*b + t*t*t
}

// Same cubic-bezier parameters as Deck::play. Invert the x coordinate.
fn ease(t: f32) -> f32 {
    if t<=0.0 || t>=1.0 {return t.clamp(0.0,1.0);}
    let (mut lo,mut hi)=(0.0,1.0);
    for _ in 0..20 {
        let m=(lo+hi)*0.5;
        if bezier(m,0.22,0.29)<t {lo=m;} else {hi=m;}
    }
    bezier((lo+hi)*0.5,0.73,1.0)
}

fn sampled(open: bool, i: usize, time: f32) -> Pose {
    let keys=keyframes(open,i);
    for pair in keys.windows(2) {
        let [(a,p),(b,q)]=[pair[0],pair[1]];
        if time<=b {
            let t=((time-a)/(b-a)).clamp(0.0,1.0);
            return mix(p,q,ease(t));
        }
    }
    keys.last().unwrap().1
}

fn face_alpha(open: bool, i:usize, t:f32) -> f32 {
    // Away from the very narrow edge-on crossfade this is the exact face.
    // At the edge interpolate the documented +/-0.003 flip band.
    let mut side=if face_up(open,0) {1.0} else {0.0};
    for (k,at) in turns(open,i).into_iter().enumerate(){
        let next=if face_up(open,k+1) {1.0} else {0.0};
        if t<at-0.003 { break; }
        if t<at+0.003 {
            return side+(next-side)*((t-at+0.003)/0.006).clamp(0.0,1.0);
        }
        side=next;
    }
    side
}

fn centre(anchor:RectI,view:RectI,dpi:f32,side:Side,pose:Pose)->(f32,f32) {
    let cx=(anchor.left as f32+anchor.right as f32)*0.5;
    let cy=(anchor.top as f32+anchor.bottom as f32)*0.5;
    let fit=flight_fit(anchor,view,dpi,side).unwrap();
    let (dx,dy)=direction(side,pose.y*dpi,pose.x*dpi);
    (cx+dx*fit,cy+dy*fit)
}

fn rectangle(r:RectI)->RectF {
    RectF{x:r.left as f32,y:r.top as f32,w:r.width() as f32,h:r.height() as f32}
}

fn layer(dev:&ID2D1Device,screen:RectI,view:RectI,anchor:RectI,side:Side,dpi:f32,i:usize,pose:Pose,front:bool)->Vec<u8>{
    let (cx,cy)=centre(anchor,view,dpi,side,pose);
    let (w,h)=((W*dpi).ceil(),(H*dpi).ceil());
    let fit=flight_fit(anchor,view,dpi,side).unwrap();
    shot::drawn(dev,(screen.width() as u32,screen.height() as u32),1.0,(0,0),Rgba(0,0,0,0),|p|{
        p.push_clip(rectangle(view));
        p.rotated(cx,cy,pose.turn,|p|{
            p.scaled(cx,cy,pose.scale*pose.face*fit,pose.scale*fit,|p|{
                p.moved(cx-w*0.5,cy-h*0.5,|p|{
                    p.scaled(0.0,0.0,dpi,dpi,|p|if front {paint(p,i,0.0,0.0)} else {paint_back_for(p,i)});
                });
            });
        });
        p.pop_clip();
    })
}

fn over(dst:&mut [u8],src:&[u8],opacity:f32){
    assert_eq!(dst.len(),src.len());
    for (d,s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)){
        let a=s[3] as f32/255.0*opacity;
        for c in 0..4 {d[c]=(s[c] as f32*opacity+d[c] as f32*(1.0-a)).round().clamp(0.0,255.0) as u8;}
    }
}

fn bounds_inside(anchor:RectI,view:RectI,dpi:f32,side:Side,pose:Pose)->bool {
    let (cx,cy)=centre(anchor,view,dpi,side,pose);
    let fit=flight_fit(anchor,view,dpi,side).unwrap();
    let half_w=(W*dpi).ceil()*pose.scale*pose.face*fit*0.5;
    let half_h=(H*dpi).ceil()*pose.scale*fit*0.5;
    let (s,c)=pose.turn.to_radians().sin_cos();
    let w=half_w*c.abs()+half_h*s.abs();
    let h=half_w*s.abs()+half_h*c.abs();
    cx-w>=view.left as f32-1.0 && cx+w<=view.right as f32+1.0 &&
    cy-h>=view.top as f32-1.0 && cy+h<=view.bottom as f32+1.0
}

#[test]
fn legacy_three_card_deal_uses_distinct_suits_and_inward_geometry() {
    for dpi in [1.0,1.25,1.5] {
        let screen=RectI{left:0,top:0,right:(400.0*dpi) as i32,bottom:(400.0*dpi) as i32};
        for side in [Side::Bottom,Side::Top,Side::Left,Side::Right] {
            let s=screen.right; let c=s/2;let half=(22.0*dpi) as i32;
            let a=match side{
                Side::Bottom=>RectI{left:c-half,right:c+half,top:s-2*half,bottom:s},
                Side::Top=>RectI{left:c-half,right:c+half,top:0,bottom:2*half},
                Side::Left=>RectI{left:0,right:2*half,top:c-half,bottom:c+half},
                Side::Right=>RectI{left:s-2*half,right:s,top:c-half,bottom:c+half},
            };
            let view=viewport(a,screen,dpi);
            for i in 0..3 {
                let start=sampled(true,i,0.0);
                assert_eq!(start.opacity,0.0);
                let end=sampled(true,i,1.0);
                assert_eq!(end.opacity,0.0);
                for step in 1..100 {
                    let t=step as f32/100.0;
                    assert!(bounds_inside(a,view,dpi,side,sampled(true,i,t)),"clipped {side:?} dpi={dpi} card={i} t={t}");
                }
                assert_eq!(face_alpha(true,i,FANNED_AT),1.0);
            }
        }
    }
}

#[test]
fn cold_deck_all_corners_fit_both_directions_around_exact_cell(){
    for dpi in [0.75_f32,1.0,1.25,1.5,2.0,3.0,5.0]{
        let screen=RectI{left:-1600,top:-900,right:600,bottom:1000};
        for dip in [22.0_f32,34.0,48.0,70.0]{
            let n=(dip*dpi).ceil() as i32;
            for side in [Side::Bottom,Side::Top,Side::Left,Side::Right]{
                let a=match side{
                    Side::Bottom=>RectI{left:screen.left,top:screen.bottom-n,right:screen.left+n,bottom:screen.bottom},
                    Side::Top=>RectI{left:screen.right-n,top:screen.top,right:screen.right,bottom:screen.top+n},
                    Side::Left=>RectI{left:screen.left,top:screen.top,right:screen.left+n,bottom:screen.top+n},
                    Side::Right=>RectI{left:screen.right-n,top:screen.bottom-n,right:screen.right,bottom:screen.bottom},
                };
                let view=viewport(a,screen,dpi);
                let fit=flight_fit(a,view,dpi,side).unwrap();
                assert!(fit>0.05&&fit<=1.0);
                // Check the same factor on both directions (including
                // interpolation, not just keyframes) to protect reversals.
                for open in [true,false]{for i in 0..3{for step in 0..=100{
                    assert!(bounds_inside(a,view,dpi,side,sampled(open,i,step as f32/100.0)),
                        "clipped {side:?} dpi={dpi} size={dip} open={open} card={i} step={step}");
                }}}
            }
        }
    }
}

#[test]
#[ignore="serial WARP sampled legacy deck over production Dock painter; NP_SHOTS directory required"]
fn picture_legacy_three_card_open_sequence() {
    let out=std::path::PathBuf::from(std::env::var_os("NP_SHOTS").expect("existing isolated QA output directory required"));
    assert!(out.is_dir());
    let dev=shot::device();
    for (side,dpi,label) in [(Side::Bottom,1.0,"bottom-100"),(Side::Left,1.25,"left-125")] {
        let (baseline,screen,anchor)=crate::taskbar::bar::deck_visual_baseline(&dev,side,dpi);
        let view=viewport(anchor,screen,dpi);
        let size=screen.width() as usize*screen.height() as usize;
        let save=|name:&str,px:&[u8]|std::fs::write(out.join(format!("legacy-deck-{label}-{name}-{}x{}.raw",screen.width(),screen.height())),px).unwrap();
        save("dock-baseline",&baseline);
        for (name,time) in [("00-hidden",0.0),("06-origin",0.08),("13-edge-turn",turns(true,2)[0]),("30-mid",0.42),("58-fan",FANNED_AT),("66-fade",0.92),("72-hidden",1.0)]{
            let mut frame=baseline.clone();
            let mut cards=Vec::new();
            for i in 0..3 {
                let pose=sampled(true,i,time);
                let face=face_alpha(true,i,time);
                let mut card=vec![0;size*4];
                if pose.opacity>0.0001 {
                    if face<0.9999 {let back=layer(&dev,screen,view,anchor,side,dpi,i,pose,false);over(&mut card,&back,1.0-face);}
                    if face>0.0001 {let top=layer(&dev,screen,view,anchor,side,dpi,i,pose,true);over(&mut card,&top,face);}
                    over(&mut frame,&card,pose.opacity);
                }
                cards.push(card);
            }
            let changed=frame.chunks_exact(4).zip(baseline.chunks_exact(4)).filter(|(a,b)|a!=b).count();
            if time==0.0||time==1.0 {assert_eq!(changed,0);} else {assert!(changed>20,"missing visible cards in {label} {name}");}
            if time==FANNED_AT {
                let exposed:Vec<_>=(0..3).map(|i|(0..size).filter(|&px|{
                    cards[i][px*4+3]>=180 && (i+1..3).all(|j|cards[j][px*4+3]<100)
                }).count()).collect();
                assert!(exposed.iter().all(|&v|v>100),"three cards not distinguishable: {label} {exposed:?}");
                eprintln!("{label}: exact production fan exposes three individual suited cards: {exposed:?} WARP pixels");
            }
            for (px,(a,b)) in frame.chunks_exact(4).zip(baseline.chunks_exact(4)).enumerate(){
                if a!=b {let x=px as i32%screen.width();let y=px as i32/screen.width();assert!(view.contains(x,y),"effect escaped viewport");}
            }
            save(name,&frame);
            eprintln!("{label} {name} t={time:.3} changed={changed}");
        }
    }
}