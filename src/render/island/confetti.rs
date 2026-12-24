//! A small burst of confetti from under the island when something is done
//! (a timer ran out, files were converted). Windows animates the pieces;
//! the app only starts them.

use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::Foundation::TimeSpan;
use windows::UI::Composition::{Compositor, ContainerVisual, SpriteVisual};
use windows::core::{HSTRING, Result};

use super::color;
use crate::config::Rgba;

const COUNT: usize = 16;
/// The whole burst (ms).
const LENGTH_MS: i64 = 950;
/// The part of it spent flying out; the rest is falling.
const OUT: f32 = 0.3;
/// How far the spray opens to either side of straight down (degrees).
const SPREAD: f32 = 70.0;
/// Festive colours; the theme's accent is added to them.
const COLOURS: [Rgba; 5] = [Rgba(0xFF, 0xD5, 0x4A, 0xFF), Rgba(0xFF, 0x6F, 0xA8, 0xFF), Rgba(0x5C, 0xE1, 0xE6, 0xFF), Rgba(0x7C, 0xE3, 0x8B, 0xFF), Rgba(0xFF, 0xFF, 0xFF, 0xFF)];

/// Where one piece goes (DIP from where it starts), how it turns, and its look.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Piece {
    out: Vector2,
    fall: f32,
    spin: f32,
    size: Vector2,
    colour: usize,
}

/// The same scatter every time, spread evenly with a little wobble: no
/// random numbers needed.
fn pieces() -> [Piece; COUNT] {
    std::array::from_fn(|i| {
        let wobble = |k: u32| ((i as u32).wrapping_mul(2654435761) ^ k).wrapping_mul(40503) >> 8 & 0xFF;
        let wobble = |k: u32| wobble(k) as f32 / 255.0;
        let even = i as f32 / (COUNT - 1) as f32 * 2.0 - 1.0;
        let angle = (even * SPREAD + (wobble(1) - 0.5) * 12.0).to_radians();
        let reach = 46.0 + wobble(2) * 54.0;
        Piece {
            out: Vector2 { x: angle.sin() * reach, y: angle.cos() * reach * 0.8 },
            fall: 34.0 + wobble(3) * 30.0,
            spin: (wobble(4) - 0.5) * 720.0,
            size: if i % 3 == 0 { Vector2 { x: 5.0, y: 5.0 } } else { Vector2 { x: 3.5, y: 7.0 } },
            colour: i % (COLOURS.len() + 1),
        }
    })
}

pub struct Confetti {
    root: ContainerVisual,
    bits: Vec<SpriteVisual>,
}

impl Confetti {
    pub fn new(c: &Compositor, parent: &ContainerVisual) -> Result<Self> {
        let root = c.CreateContainerVisual()?;
        root.SetIsVisible(false)?;
        parent.Children()?.InsertAtTop(&root)?;
        let bits = (0..COUNT).map(|_| -> Result<SpriteVisual> {
            let b = c.CreateSpriteVisual()?;
            b.SetOpacity(0.0)?;
            root.Children()?.InsertAtTop(&b)?;
            Ok(b)
        });
        Ok(Self { bits: bits.collect::<Result<_>>()?, root })
    }

    pub fn stop(&self) -> Result<()> {
        self.root.SetIsVisible(false)?;
        for bit in &self.bits {
            for property in ["Offset", "RotationAngleInDegrees", "Opacity", "Scale"] {
                bit.StopAnimation(&HSTRING::from(property))?;
            }
        }
        Ok(())
    }

    /// Throws the pieces from `at` (px in the window), `scale` px a DIP.
    pub fn burst(&self, c: &Compositor, at: Vector2, scale: f32, accent: Rgba, pace: f32) -> Result<()> {
        let length = TimeSpan { duration: super::motion_ms(LENGTH_MS, pace) * 10_000 };
        let fly = c.CreateCubicBezierEasingFunction(Vector2 { x: 0.1, y: 0.8 }, Vector2 { x: 0.3, y: 1.0 })?;
        let drop = c.CreateCubicBezierEasingFunction(Vector2 { x: 0.4, y: 0.0 }, Vector2 { x: 0.8, y: 0.6 })?;
        let (offset, turn, opacity, grow) = (HSTRING::from("Offset"), HSTRING::from("RotationAngleInDegrees"), HSTRING::from("Opacity"), HSTRING::from("Scale"));
        for (b, p) in self.bits.iter().zip(pieces()) {
            let size = Vector2 { x: p.size.x * scale, y: p.size.y * scale };
            let ink = if p.colour == COLOURS.len() { accent } else { COLOURS[p.colour] };
            b.SetBrush(&c.CreateColorBrushWithColor(color(ink))?)?;
            b.SetSize(size)?;
            b.SetCenterPoint(Vector3 { x: size.x / 2.0, y: size.y / 2.0, z: 0.0 })?;
            let start = Vector3 { x: at.x - size.x / 2.0, y: at.y - size.y / 2.0, z: 0.0 };
            let out = Vector3 { x: start.x + p.out.x * scale, y: start.y + p.out.y * scale, z: 0.0 };
            let path = c.CreateVector3KeyFrameAnimation()?;
            path.SetDuration(length)?;
            path.InsertKeyFrame(0.0, start)?;
            path.InsertKeyFrameWithEasingFunction(OUT, out, &fly)?;
            path.InsertKeyFrameWithEasingFunction(1.0, Vector3 { x: out.x + p.out.x * 0.15 * scale, y: out.y + p.fall * scale, z: 0.0 }, &drop)?;
            let spin = c.CreateScalarKeyFrameAnimation()?;
            spin.SetDuration(length)?;
            spin.InsertKeyFrame(0.0, 0.0)?;
            spin.InsertKeyFrame(1.0, p.spin)?;
            let fade = c.CreateScalarKeyFrameAnimation()?;
            fade.SetDuration(length)?;
            fade.InsertKeyFrame(0.0, 1.0)?;
            fade.InsertKeyFrame(0.65, 1.0)?;
            fade.InsertKeyFrame(1.0, 0.0)?;
            let pop = c.CreateVector3KeyFrameAnimation()?;
            pop.SetDuration(length)?;
            pop.InsertKeyFrame(0.0, Vector3 { x: 0.3, y: 0.3, z: 1.0 })?;
            pop.InsertKeyFrame(0.12, Vector3 { x: 1.0, y: 1.0, z: 1.0 })?;
            pop.InsertKeyFrame(1.0, Vector3 { x: 0.8, y: 0.8, z: 1.0 })?;
            b.StartAnimation(&offset, &path)?;
            b.StartAnimation(&turn, &spin)?;
            b.StartAnimation(&opacity, &fade)?;
            b.StartAnimation(&grow, &pop)?;
        }
        self.root.SetIsVisible(true)
    }
}


// Arcade Ace earns a contained print effect: an original miniature hand
// of cream/cherry/indigo cards and matte gold suit pixels. Ordinary
// confetti remains unchanged. All pieces stay inside the popup's bottom
// padding, including the native click-mode clipping region.
use windows::UI::Composition::CompositionColorBrush;
use crate::layout::RectF;

const ACE_LENGTH_MS: i64 = 680;
const ACE_CREAM: Rgba = Rgba(240,225,187,236);
const ACE_INK: Rgba = Rgba(45,51,80,244);
const ACE_CHERRY: Rgba = Rgba(135,52,68,244);
const ACE_GOLD: Rgba = Rgba(210,171,106,220);
const ACE_SOFT: Rgba = Rgba(244,232,204,190);

#[derive(Clone, Copy, Debug)]
enum AceArt { Card(u8), Diamond, Spark }

#[derive(Clone, Copy, Debug)]
struct AcePiece {
    art: AceArt,
    size: Vector2,
    out: f32,
    end: f32,
    turn: f32,
    delay: f32,
}

const ACE_COUNT: usize = 7;
const ACE_PIECES: [AcePiece;ACE_COUNT] = [
    AcePiece{art:AceArt::Card(0),size:Vector2{x:5.0,y:7.0},out:-16.0,end:-25.0,turn:-12.0,delay:0.0},
    AcePiece{art:AceArt::Card(1),size:Vector2{x:5.0,y:7.0},out:0.0,end:0.0,turn:0.0,delay:0.055},
    AcePiece{art:AceArt::Card(2),size:Vector2{x:5.0,y:7.0},out:16.0,end:25.0,turn:12.0,delay:0.11},
    AcePiece{art:AceArt::Diamond,size:Vector2{x:4.0,y:4.0},out:-31.0,end:-43.0,turn:-12.0,delay:0.12},
    AcePiece{art:AceArt::Diamond,size:Vector2{x:4.0,y:4.0},out:31.0,end:43.0,turn:12.0,delay:0.14},
    AcePiece{art:AceArt::Spark,size:Vector2{x:3.0,y:3.0},out:-47.0,end:-60.0,turn:0.0,delay:0.19},
    AcePiece{art:AceArt::Spark,size:Vector2{x:3.0,y:3.0},out:47.0,end:60.0,turn:0.0,delay:0.22},
];

/// Popup text with a detail line ends at 48 DIP. Use only the bottom
/// belt of a standard 60-DIP popup, never title/glyph, native gutter
/// or arbitrary compact surface.
fn ace_origin(body: RectF, scale: f32) -> Option<Vector2> {
    if !scale.is_finite() || scale<=0.0 ||
        ![body.x,body.y,body.w,body.h].iter().all(|v|v.is_finite()) ||
        body.w<140.0*scale || body.h<59.5*scale { return None; }
    Some(Vector2{x:body.x+body.w*0.5,y:body.y+body.h-6.0*scale})
}

fn stamp(c:&Compositor,parent:&ContainerVisual,ink:&CompositionColorBrush,r:RectF)->Result<()>{
    let sprite=c.CreateSpriteVisual()?;
    sprite.SetBrush(ink)?;
    // The piece's own design coordinates, transformed as one group.
    sprite.SetSize(Vector2{x:r.w,y:r.h})?;
    sprite.SetOffset(Vector3{x:r.x,y:r.y,z:0.0})?;
    parent.Children()?.InsertAtTop(&sprite)
}

fn ace_art(c:&Compositor,p:AcePiece)->Result<ContainerVisual>{
    let group=c.CreateContainerVisual()?;
    let ink=c.CreateColorBrushWithColor(color(ACE_INK))?;
    let cherry=c.CreateColorBrushWithColor(color(ACE_CHERRY))?;
    let cream=c.CreateColorBrushWithColor(color(ACE_CREAM))?;
    let gold=c.CreateColorBrushWithColor(color(ACE_GOLD))?;
    let soft=c.CreateColorBrushWithColor(color(ACE_SOFT))?;
    let rect=|x,y,w,h|RectF{x,y,w,h};
    match p.art{
        AceArt::Card(suit)=>{
            let pip=if suit==1{&cherry}else{&ink};
            // Original printed stepped edge and suit marks.
            stamp(c,&group,pip,rect(0.0,0.5,5.0,6.0))?;
            stamp(c,&group,pip,rect(0.5,0.0,4.0,7.0))?;
            stamp(c,&group,&cream,rect(0.5,0.5,4.0,6.0))?;
            match suit {
                0=>{
                    stamp(c,&group,pip,rect(2.0,2.0,1.0,3.0))?;
                    stamp(c,&group,pip,rect(1.0,3.0,3.0,1.0))?;
                }
                1=>{
                    stamp(c,&group,pip,rect(1.0,2.5,3.0,1.5))?;
                    stamp(c,&group,pip,rect(2.0,4.0,1.0,1.0))?;
                }
                _=>{
                    stamp(c,&group,pip,rect(2.0,2.0,1.0,3.0))?;
                    stamp(c,&group,pip,rect(1.5,3.0,2.0,1.0))?;
                }
            }
        }
        AceArt::Diamond=>{
            stamp(c,&group,&gold,rect(1.0,0.0,2.0,4.0))?;
            stamp(c,&group,&gold,rect(0.0,1.0,4.0,2.0))?;
        }
        AceArt::Spark=>{
            stamp(c,&group,&soft,rect(1.0,0.0,1.0,3.0))?;
            stamp(c,&group,&gold,rect(0.0,1.0,3.0,1.0))?;
        }
    }
    Ok(group)
}

pub(super) struct ArcadeBurst{
    root:ContainerVisual,
    bits:Vec<ContainerVisual>,
}
impl ArcadeBurst{
    pub fn new(c:&Compositor,parent:&ContainerVisual)->Result<Self>{
        let root=c.CreateContainerVisual()?;
        root.SetIsVisible(false)?;
        let mut bits=Vec::with_capacity(ACE_COUNT);
        for piece in ACE_PIECES{
            let bit=ace_art(c,piece)?;
            bit.SetOpacity(0.0)?;
            root.Children()?.InsertAtTop(&bit)?;
            bits.push(bit);
        }
        // Attach only a completely constructed and hidden visual tree.
        parent.Children()?.InsertAtTop(&root)?;
        Ok(Self{root,bits})
    }

    pub fn stop(&self)->Result<()>{
        self.root.SetIsVisible(false)?;
        for bit in &self.bits{
            for track in ["Offset","RotationAngleInDegrees","Opacity","Scale"]{
                bit.StopAnimation(&HSTRING::from(track))?;
            }
            bit.SetOpacity(0.0)?;
        }
        Ok(())
    }

    pub fn burst(&self,c:&Compositor,body:RectF,scale:f32,pace:f32,motion:bool)->Result<()>{
        self.stop()?;
        let Some(at)=ace_origin(body,scale).filter(|_|motion)else{return Ok(())};
        let duration=TimeSpan{duration:super::motion_ms(ACE_LENGTH_MS,pace)*10_000};
        // Deterministic fan, short recoil and soft drift. Everything is
        // compositor-keyframed, with no new timer or input/shape owner.
        let quick=c.CreateCubicBezierEasingFunction(Vector2{x:0.15,y:0.75},Vector2{x:0.28,y:1.0})?;
        let smooth=c.CreateCubicBezierEasingFunction(Vector2{x:0.25,y:0.0},Vector2{x:0.55,y:1.0})?;
        for (bit,p) in self.bits.iter().zip(ACE_PIECES){
            let center=Vector3{x:p.size.x*0.5,y:p.size.y*0.5,z:0.0};
            bit.SetSize(p.size)?;
            bit.SetCenterPoint(center)?;
            let location=|x:f32|Vector3{x:at.x+x*scale-center.x,y:at.y-center.y,z:0.0};
            let size=|x:f32,y:f32|Vector3{x:x*scale,y:y*scale,z:1.0};
            let launch=p.delay+0.26;
            let recoil=p.delay+0.40;
            let hold=p.delay+0.51;
            let offset=c.CreateVector3KeyFrameAnimation()?;
            offset.SetDuration(duration)?;
            offset.InsertKeyFrame(0.0,location(0.0))?;
            offset.InsertKeyFrame(p.delay+0.01,location(0.0))?;
            offset.InsertKeyFrameWithEasingFunction(launch,location(p.out),&quick)?;
            offset.InsertKeyFrameWithEasingFunction(recoil,location(p.out*0.9),&smooth)?;
            offset.InsertKeyFrameWithEasingFunction(1.0,location(p.end),&smooth)?;
            let rotate=c.CreateScalarKeyFrameAnimation()?;
            rotate.SetDuration(duration)?;
            rotate.InsertKeyFrame(0.0,0.0)?;
            rotate.InsertKeyFrame(p.delay+0.01,0.0)?;
            rotate.InsertKeyFrame(launch,p.turn)?;
            rotate.InsertKeyFrame(recoil,p.turn*0.55)?;
            rotate.InsertKeyFrame(1.0,p.turn*0.8)?;
            let opacity=c.CreateScalarKeyFrameAnimation()?;
            opacity.SetDuration(duration)?;
            opacity.InsertKeyFrame(0.0,0.0)?;
            opacity.InsertKeyFrame(p.delay+0.01,0.0)?;
            opacity.InsertKeyFrame(p.delay+0.10,0.96)?;
            opacity.InsertKeyFrame(hold,0.96)?;
            opacity.InsertKeyFrame(1.0,0.0)?;
            let pop=c.CreateVector3KeyFrameAnimation()?;
            pop.SetDuration(duration)?;
            pop.InsertKeyFrame(0.0,size(0.42,0.62))?;
            pop.InsertKeyFrame(p.delay+0.01,size(0.42,0.62))?;
            pop.InsertKeyFrameWithEasingFunction(launch,size(1.10,1.0),&quick)?;
            pop.InsertKeyFrame(recoil,size(0.94,1.0))?;
            pop.InsertKeyFrame(hold,size(1.0,1.0))?;
            pop.InsertKeyFrame(1.0,size(0.72,0.72))?;
            bit.StartAnimation(&HSTRING::from("Offset"),&offset)?;
            bit.StartAnimation(&HSTRING::from("RotationAngleInDegrees"),&rotate)?;
            bit.StartAnimation(&HSTRING::from("Opacity"),&opacity)?;
            bit.StartAnimation(&HSTRING::from("Scale"),&pop)?;
        }
        self.root.SetIsVisible(true)
    }

    #[cfg(test)]
    pub fn visible(&self)->bool {self.root.IsVisible().unwrap_or(false)}
}

// A purely geometric guard exposed to the host before lazy allocation.
pub(super) fn arcade_fits(body:RectF,scale:f32)->bool{ace_origin(body,scale).is_some()}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arcade_print_fits_reserved_popup_belt_at_every_dpi(){
        // Analytic largest rotated/scaled envelope: use circumradius, not
        // just the unrotated bounds. Easing control points also stay in
        // [0,1]; every interpolated offset and scale is inside this bound.
        for scale in [0.75_f32,1.0,1.25,1.5,2.0,3.0,5.0]{
            for w in [140.0,200.0,380.0]{
                let body=RectF{x:12.0*scale,y:0.0,w:w*scale,h:60.0*scale};
                let at=ace_origin(body,scale).unwrap();
                for p in ACE_PIECES{
                    let radius=(p.size.x*p.size.x+p.size.y*p.size.y).sqrt()*0.5*1.10*scale;
                    let reach=p.end.abs().max(p.out.abs())*scale;
                    assert!(at.x-reach-radius>body.x);
                    assert!(at.x+reach+radius<body.x+body.w);
                    assert!(at.y-radius>=body.y+48.0*scale);
                    assert!(at.y+radius<body.y+body.h);
                    assert!(p.delay+0.01<p.delay+0.10&&p.delay+0.26<p.delay+0.40
                        &&p.delay+0.40<p.delay+0.51&&p.delay+0.51<1.0);
                }
                assert!(!arcade_fits(RectF{h:38.0*scale,..body},scale));
                assert!(!arcade_fits(RectF{w:130.0*scale,..body},scale));
            }
        }
        assert!(!arcade_fits(RectF{x:0.0,y:0.0,w:380.0,h:60.0},f32::NAN));
        assert_eq!(ACE_PIECES.iter().filter(|p|matches!(p.art,AceArt::Card(_))).count(),3);
        assert_eq!(ACE_PIECES.iter().filter(|p|matches!(p.art,AceArt::Diamond)).count(),2);
        assert_eq!(ACE_PIECES.iter().filter(|p|matches!(p.art,AceArt::Spark)).count(),2);
        for (pace,ms) in [(0.6,408),(1.0,680),(1.5,1020)]{
            assert_eq!(super::super::motion_ms(ACE_LENGTH_MS,pace),ms);
        }
    }

    #[test]
    fn confetti_sprays_down_and_out_to_both_sides() {
        let all = pieces();
        assert!(all.iter().all(|p| p.out.y > 0.0 && p.fall > 0.0), "everything goes down, away from the screen's edge");
        let left = all.iter().filter(|p| p.out.x < -10.0).count();
        let right = all.iter().filter(|p| p.out.x > 10.0).count();
        assert!(left >= 5 && right >= 5, "{left} {right}");
        assert!(all.iter().all(|p| p.out.x.abs() < 110.0 && p.out.y + p.fall < 160.0), "it stays near the island");
        assert!((0..=COLOURS.len()).all(|c| all.iter().any(|p| p.colour == c)));
        assert_eq!(pieces(), all);
    }
}
