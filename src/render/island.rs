//! The compositor visual tree for the island.
//!
//! ```text
//! root (ContainerVisual, window-sized)
//! └── island (ContainerVisual, rounded geometric clip)
//!     ├── backdrop (SpriteVisual: host-backdrop blur, or solid colour)
//!     ├── tint     (SpriteVisual: theme tint colour over the blur)
//!     ├── hl_layer (ContainerVisual, pinned to the window like content)
//!     │   └── lights (SpriteVisuals: the rounded hover highlight, and the
//!     │               ones it left behind, still fading where they were)
//!     └── content  (ContainerVisual, pinned: what is drawn, fading as one)
//!         ├── top   (SpriteVisual: the D2D drawing surface's top rows, the
//!         │          open island's tabs; none otherwise)
//!         └── panel (SpriteVisual: the same surface below them, which
//!                    fades and slides on its own when tabs switch)
//! └── shoulders (two corner pieces for the hanging notch; see shoulder.rs)
//! ```
//!
//! Size, offset and corner radius are animated by the compositor itself
//! (spring animations), so the app does no per-frame work.

use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::Foundation::{IReference, TimeSpan, TypedEventHandler};
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    AnimationIterationBehavior, CompositionBatchTypes, CompositionBrush, CompositionColorBrush, CompositionDrawingSurface, CompositionPropertySet,
    CompositionRoundedRectangleGeometry, CompositionStretch, Compositor, ContainerVisual, InsetClip, ScalarKeyFrameAnimation, SpriteVisual, Vector2KeyFrameAnimation,
    Vector3KeyFrameAnimation,
};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::{HSTRING, Interface, Result};

use crate::config::{Backdrop, Rgba, Theme};
use crate::events::WM_APP_ANIM_DONE;
use crate::layout::RectF;
use crate::render::device::RenderDevice;
use crate::render::shoulder::{Edge, Shoulders, body_clip};

/// Spring feel: slightly under-damped, quick.
const SPRING_DAMPING: f32 = 0.82;
const SPRING_PERIOD_100NS: i64 = 450_000; // 45 ms

pub struct IslandVisual {
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    island: ContainerVisual,
    geometry: CompositionRoundedRectangleGeometry,
    backdrop: SpriteVisual,
    tint: SpriteVisual,
    content: ContainerVisual,
    /// The surface's rows above `split`, and those below (`panel_clip`).
    /// Together they show it whole, as long as the panel is at rest.
    top: SpriteVisual,
    panel: SpriteVisual,
    panel_clip: InsetClip,
    /// Where the open island's tab row ends (px); 0 shows it all as panel.
    split: f32,
    /// The surface's size (px).
    content_size: Vector2,
    /// The panel has faded or moved since it was last put at rest.
    panel_moved: bool,
    /// The glass highlight under the hovered part (dock icons, menu rows,
    /// previews, the island's tabs) first, then the ones it left behind,
    /// still fading where they were, the oldest last.
    lights: [Light; 3],
    // Lazily created on first discrete notch activation only; other windows never allocate it.
    notch_ack_light: Option<Light>,
    notch_static_highlight: bool,
    // Optional Notch-only style. Shared IslandVisual users never opt in.
    notch_arcade: Option<arcade::Chrome>,
    arcade_hang: Option<Edge>,
    /// Whether the first light is on (or coming on).
    hl_on: bool,
    /// Where and how the first light was last put; kept while it fades out.
    hl_last: Option<(RectF, f32, Rgba)>,
    /// The first light's part is held down (`press`).
    pressed: bool,
    surface: CompositionDrawingSurface,
    /// Equaliser bars shown on the closed island while music plays; animated
    /// by the compositor so the app does no per-frame work.
    bars: ContainerVisual,
    bar_sprites: Vec<SpriteVisual>,
    bars_on: bool,
    bars_motion: bool,
    bars_placement: Option<(f32, f32, f32, f32, Rgba)>,
    hwnd: isize,
    dev_compositor: windows::UI::Composition::Compositor,
    shoulders: Shoulders,
    /// `at`: where the content's corner is in the window. The content stays
    /// there while the island's offset springs.
    anchor: CompositionPropertySet,
    /// The content is drawn from the island's corner (see
    /// `content_from_island`), not the window's.
    content_from_island: bool,
    /// Where the content goes once a shrink has settled (`settle_content`):
    /// it stays put while it fades out.
    content_after: Option<Vector3>,
    /// The island's size as last set.
    shape_size: Vector2,
    /// How long its animations take next to the usual ones.
    pace: f32,
    /// Incremented on each shape/slide animation so stale completions are ignored.
    anim_gen: u64,
    /// Made the first time something done is cheered.
    confetti: Option<confetti::Confetti>,
    arcade_burst: Option<confetti::ArcadeBurst>,
}

fn color(c: Rgba) -> Color {
    Color { A: c.3, R: c.0, G: c.1, B: c.2 }
}

/// The hover highlight coming on from nothing: quick, so it answers the
/// pointer (ms).
const HIGHLIGHT_IN_MS: i64 = 80;
/// The hover highlight going out, where it was: when the pointer leaves, and
/// behind it as it goes from part to part (ms).
const HIGHLIGHT_OUT_MS: i64 = 120;
/// A held part: its light gives way to this scale and darkens, quickly so
/// the press shows on the next frame; let go, it springs back (ms).
const PRESS_SCALE: f32 = 0.94;
const PRESS_IN_MS: i64 = 70;
const PRESS_OUT_MS: i64 = 160;
/// The spring back is livelier than the island's own: a small overshoot.
const PRESS_DAMPING: f32 = 0.5;
/// A popup's entrance: it grows from this scale while fading in, and leaves
/// shrinking back to it while fading out (ms).
const POP_SCALE: f32 = 0.92;
const POP_IN_MS: i64 = 140;
const POP_OUT_MS: i64 = 120;
/// The nod for Caps Lock and the microphone: how far down it stretches,
/// and how long it takes (ms).
const NOD_STRETCH: f32 = 1.09;
const NOD_MS: i64 = 330;
/// The shortest an animation can be.
const AT_ONCE: TimeSpan = TimeSpan { duration: 10_000 };
/// A sliding dock's fade.
const SLIDE_IN_MS: i64 = 160;
const SLIDE_OUT_MS: i64 = 150;

/// Puts a property somewhere at once. Setting it plainly is ignored while a
/// spring still moves it, even after `StopAnimation`: it stays wherever the
/// spring had taken it. An animation that stands still takes over for sure,
/// but a spring started at once after it starts from the plain value: set
/// both.
fn at_once2(c: &Compositor, v: Vector2) -> Result<Vector2KeyFrameAnimation> {
    let a = c.CreateVector2KeyFrameAnimation()?;
    a.InsertKeyFrame(0.0, v)?;
    a.InsertKeyFrame(1.0, v)?;
    a.SetDuration(AT_ONCE)?;
    Ok(a)
}

fn at_once3(c: &Compositor, v: Vector3) -> Result<Vector3KeyFrameAnimation> {
    let a = c.CreateVector3KeyFrameAnimation()?;
    a.InsertKeyFrame(0.0, v)?;
    a.InsertKeyFrame(1.0, v)?;
    a.SetDuration(AT_ONCE)?;
    Ok(a)
}

fn at_once1(c: &Compositor, v: f32) -> Result<ScalarKeyFrameAnimation> {
    let a = c.CreateScalarKeyFrameAnimation()?;
    a.InsertKeyFrame(0.0, v)?;
    a.InsertKeyFrame(1.0, v)?;
    a.SetDuration(AT_ONCE)?;
    Ok(a)
}

/// The shade of a held part: its hover light, about twice as strong.
fn pressed_shade(c: Rgba) -> Rgba {
    Rgba(c.0, c.1, c.2, c.3.saturating_mul(2).saturating_add(0x08))
}

/// The same rounded duration is used by composition and matching UI timers.
fn motion_ms(ms: i64, pace: f32) -> i64 {
    if ms <= 0 { 0 } else { ((ms as f32 * pace).round() as i64).max(1) }
}

#[cfg(test)]
#[test]
fn motion_duration_matches_timer_and_preserves_zero_delay() {
    for (pace, expected) in [(1.5,83),(1.0,55),(0.6,33)] {
        assert_eq!(motion_ms(55, pace), expected);
        assert_eq!(motion_ms(0, pace), 0);
        assert_eq!(motion_ms(1, pace), if pace == 1.5 {2} else {1});
    }
}

fn span(ms: i64) -> TimeSpan {
    TimeSpan { duration: ms * 10_000 }
}

/// A spring's period, `pace` times the usual.
fn period(pace: f32) -> TimeSpan {
    TimeSpan { duration: (SPRING_PERIOD_100NS as f32 * pace) as i64 }
}

fn spring2(c: &windows::UI::Composition::Compositor, pace: f32, v: Vector2) -> Result<windows::UI::Composition::SpringVector2NaturalMotionAnimation> {
    let a = c.CreateSpringVector2Animation()?;
    a.SetFinalValue(&IReference::from(v))?;
    a.SetDampingRatio(SPRING_DAMPING)?;
    a.SetPeriod(period(pace))?;
    Ok(a)
}

fn spring3(c: &windows::UI::Composition::Compositor, pace: f32, v: Vector3) -> Result<windows::UI::Composition::SpringVector3NaturalMotionAnimation> {
    let a = c.CreateSpringVector3Animation()?;
    a.SetFinalValue(&IReference::from(v))?;
    a.SetDampingRatio(SPRING_DAMPING)?;
    a.SetPeriod(period(pace))?;
    Ok(a)
}

fn fade(c: &windows::UI::Composition::Compositor, pace: f32, to: f32, ms: i64) -> Result<windows::UI::Composition::ScalarKeyFrameAnimation> {
    let a = c.CreateScalarKeyFrameAnimation()?;
    a.InsertKeyFrame(1.0, to)?;
    a.SetDuration(TimeSpan { duration: motion_ms(ms, pace) * 10_000 })?;
    Ok(a)
}

/// One hover highlight: a sprite in one colour, clipped to a rounded
/// rectangle of its own size.
struct Light {
    sprite: SpriteVisual,
    brush: CompositionColorBrush,
    corners: CompositionRoundedRectangleGeometry,
}

impl Light {
    fn new(c: &Compositor, layer: &ContainerVisual) -> Result<Self> {
        let sprite = c.CreateSpriteVisual()?;
        sprite.SetOpacity(0.0)?;
        let brush = c.CreateColorBrush()?;
        sprite.SetBrush(&brush)?;
        let corners = c.CreateRoundedRectangleGeometry()?;
        sprite.SetClip(&c.CreateGeometricClipWithGeometry(&corners)?)?;
        // The clip follows the sprite's size.
        let follow = c.CreateExpressionAnimationWithExpression(&HSTRING::from("hl.Size"))?;
        follow.SetReferenceParameter(&HSTRING::from("hl"), &sprite)?;
        corners.StartAnimation(&HSTRING::from("Size"), &follow)?;
        layer.Children()?.InsertAtTop(&sprite)?;
        Ok(Self { sprite, brush, corners })
    }

    /// Puts it on `r` at once. Nothing ever animates its place or size, so
    /// setting them plainly is enough. Its colour may be fading after a
    /// press, so that is put in place by an animation.
    fn put(&self, c: &Compositor, r: RectF, radius: f32, col: Rgba) -> Result<()> {
        self.color_to(c, 1.0, col, 0)?;
        self.corners.SetCornerRadius(Vector2 { x: radius, y: radius })?;
        self.sprite.SetOffset(Vector3 { x: r.x, y: r.y, z: 0.0 })?;
        self.sprite.SetSize(Vector2 { x: r.w, y: r.h })?;
        // A press shrinks it around its middle.
        self.sprite.SetCenterPoint(Vector3 { x: r.w / 2.0, y: r.h / 2.0, z: 0.0 })
    }

    /// Back to full size at once, as a light coming to a new part must be.
    fn rest(&self, c: &Compositor) -> Result<()> {
        let one = Vector3 { x: 1.0, y: 1.0, z: 1.0 };
        self.sprite.SetScale(one)?;
        self.sprite.StartAnimation(&HSTRING::from("Scale"), &at_once3(c, one)?)
    }

    /// Changes its colour over `ms` (0: at once).
    fn color_to(&self, c: &Compositor, pace: f32, col: Rgba, ms: i64) -> Result<()> {
        self.brush.SetColor(color(col))?;
        let a = c.CreateColorKeyFrameAnimation()?;
        a.InsertKeyFrame(1.0, color(col))?;
        a.SetDuration(if ms == 0 { AT_ONCE } else { span((ms as f32 * pace) as i64) })?;
        self.brush.StartAnimation(&HSTRING::from("Color"), &a)
    }

    /// Shrinks it to `scale` quickly, or springs it back to full size.
    fn give(&self, c: &Compositor, pace: f32, down: bool) -> Result<()> {
        if down {
            let a = c.CreateVector3KeyFrameAnimation()?;
            a.InsertKeyFrame(1.0, Vector3 { x: PRESS_SCALE, y: PRESS_SCALE, z: 1.0 })?;
            a.SetDuration(span((PRESS_IN_MS as f32 * pace) as i64))?;
            return self.sprite.StartAnimation(&HSTRING::from("Scale"), &a);
        }
        let a = c.CreateSpringVector3Animation()?;
        a.SetFinalValue(&IReference::from(Vector3 { x: 1.0, y: 1.0, z: 1.0 }))?;
        a.SetDampingRatio(PRESS_DAMPING)?;
        a.SetPeriod(period(pace))?;
        self.sprite.StartAnimation(&HSTRING::from("Scale"), &a)
    }

    /// Fades it to `to`, from wherever its fade has got to.
    fn fade_to(&self, c: &Compositor, pace: f32, to: f32, ms: i64) -> Result<()> {
        self.sprite.StartAnimation(&HSTRING::from("Opacity"), &fade(c, pace, to, ms)?)
    }

    /// Fades it in from nothing.
    fn fade_in(&self, c: &Compositor, pace: f32) -> Result<()> {
        let a = fade(c, pace, 1.0, HIGHLIGHT_IN_MS)?;
        a.InsertKeyFrame(0.0, 0.0)?;
        self.sprite.StartAnimation(&HSTRING::from("Opacity"), &a)
    }

    /// Fully on at once, whatever fade it was in.
    fn light_up(&self, c: &Compositor) -> Result<()> {
        self.sprite.SetOpacity(1.0)?;
        self.sprite.StartAnimation(&HSTRING::from("Opacity"), &at_once1(c, 1.0)?)
    }
}

impl IslandVisual {
    pub fn new(dev: &RenderDevice, hwnd: HWND) -> Result<Self> {
        Self::build(dev, hwnd, true)
    }

    /// Drawn beneath what Windows itself puts on the window (live previews
    /// of other windows).
    pub fn beneath(dev: &RenderDevice, hwnd: HWND) -> Result<Self> {
        Self::build(dev, hwnd, false)
    }

    fn build(dev: &RenderDevice, hwnd: HWND, topmost: bool) -> Result<Self> {
        let c = &dev.compositor;
        let interop: ICompositorDesktopInterop = c.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, topmost)? };

        let root = c.CreateContainerVisual()?;
        root.SetRelativeSizeAdjustment(Vector2 { x: 1.0, y: 1.0 })?;
        target.SetRoot(&root)?;

        let island = c.CreateContainerVisual()?;
        let geometry = c.CreateRoundedRectangleGeometry()?;
        let clip = c.CreateGeometricClipWithGeometry(&geometry)?;
        island.SetClip(&clip)?;
        root.Children()?.InsertAtTop(&island)?;

        let full = Vector2 { x: 1.0, y: 1.0 };
        let backdrop = c.CreateSpriteVisual()?;
        backdrop.SetRelativeSizeAdjustment(full)?;
        let tint = c.CreateSpriteVisual()?;
        tint.SetRelativeSizeAdjustment(full)?;
        let content = c.CreateContainerVisual()?;
        let top = c.CreateSpriteVisual()?;
        let panel = c.CreateSpriteVisual()?;
        let panel_clip = c.CreateInsetClip()?;
        panel.SetClip(&panel_clip)?;
        let parts = content.Children()?;
        parts.InsertAtTop(&top)?;
        parts.InsertAtTop(&panel)?;
        let hl_layer = c.CreateContainerVisual()?;
        let lights = [Light::new(c, &hl_layer)?, Light::new(c, &hl_layer)?, Light::new(c, &hl_layer)?];
        let kids = island.Children()?;
        kids.InsertAtTop(&backdrop)?;
        kids.InsertAtTop(&tint)?;
        kids.InsertAtTop(&hl_layer)?;
        kids.InsertAtTop(&content)?;
        let bars = c.CreateContainerVisual()?;
        bars.SetIsVisible(false)?;
        kids.InsertAtTop(&bars)?;

        let surface = dev.create_surface(1.0, 1.0)?;
        let brush = c.CreateSurfaceBrushWithSurface(&surface)?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        top.SetBrush(&brush)?;
        panel.SetBrush(&brush)?;

        // Keep the content where the island is going while the island's
        // offset animates, so the clip reveals/hides it instead of sliding it.
        let shoulders = Shoulders::new(c, &dev.d2d_factory, &root, &island, &geometry)?;
        let anchor = c.CreatePropertySet()?;
        anchor.InsertVector3(&HSTRING::from("at"), Vector3::default())?;
        let pin = c.CreateExpressionAnimationWithExpression(&HSTRING::from("anchor.at - island.Offset"))?;
        pin.SetReferenceParameter(&HSTRING::from("island"), &island)?;
        pin.SetReferenceParameter(&HSTRING::from("anchor"), &anchor)?;
        content.StartAnimation(&HSTRING::from("Offset"), &pin)?;
        hl_layer.StartAnimation(&HSTRING::from("Offset"), &pin)?;

        Ok(Self {
            _target: target,
            root,
            island,
            geometry,
            backdrop,
            tint,
            content,
            top,
            panel,
            panel_clip,
            split: 0.0,
            content_size: Vector2 { x: 0.0, y: 0.0 },
            panel_moved: false,
            lights,
            notch_ack_light: None,
            notch_static_highlight: false,
            notch_arcade: None,
            arcade_hang: None,
            hl_on: false,
            hl_last: None,
            pressed: false,
            surface,
            bars,
            bar_sprites: Vec::new(),
            bars_on: false,
            bars_motion: false,
            bars_placement: None,
            hwnd: hwnd.0 as isize,
            dev_compositor: c.clone(),
            shoulders,
            anchor,
            content_from_island: false,
            content_after: None,
            shape_size: Vector2 { x: 0.0, y: 0.0 },
            pace: 1.0,
            anim_gen: 0,
            confetti: None,
            arcade_burst: None,
        })
    }

    /// Makes its animations take `pace` times as long (1 is the usual).
    /// The content is drawn from the island's own corner and goes where the
    /// island goes (the notch, whose window has room for every size). Others
    /// draw from the window's corner.
    pub fn content_from_island(&mut self) {
        self.content_from_island = true;
    }

    /// Captures an individual animation's completion token even if a later
    /// shape update begins while a dock is still revealing.
    pub fn animation_token(&self) -> usize {
        self.anim_gen as usize
    }

    /// Whether `wp` from `WM_APP_ANIM_DONE` matches the latest shape/slide animation.
    pub fn is_current_anim(&self, wp: usize) -> bool {
        self.anim_gen as usize == wp
    }

    /// Moves the content anchor to where the island is heading, without
    /// hiding shoulders that are still retracting.
    pub fn settle_anchor(&mut self) -> Result<()> {
        match self.content_after.take() {
            Some(at) => self.anchor.InsertVector3(&HSTRING::from("at"), at),
            None => Ok(()),
        }
    }

    /// A shrink has settled: the content goes where the island now is, and any
    /// retracting shoulders hide.
    pub fn settle_content(&mut self) -> Result<()> {
        self.shoulders.settle()?;
        self.settle_anchor()
    }

    pub fn set_pace(&mut self, pace: f32) {
        let pace = pace.clamp(0.25, 4.0);
        if self.pace != pace {
            self.pace = pace;
            if let Some(chrome)=&self.notch_arcade {let _=chrome.finish_decorations();}
            let _=self.stop_arcade_celebration();
            // Refresh the indefinite equaliser loop on its next layout update.
            let _ = self.set_bars(None);
        }
    }

    pub fn motion_ms(&self, ms: i64) -> i64 { motion_ms(ms, self.pace) }
    pub fn popup_fade_out_ms(&self) -> i64 { self.motion_ms(80) }
    pub fn motion_pace(&self) -> f32 { self.pace }

    pub fn set_theme(&mut self, t: &Theme) -> Result<()> {
        let c = &self.dev_compositor;
        match t.backdrop {
            // No blur (transparency effects off, or Windows 10): Windows would
            // paint it as a flat colour, so show the desktop through a denser
            // tint instead.
            Backdrop::Glass if !super::blur_available() => {
                let tint: CompositionBrush = c.CreateColorBrushWithColor(color(super::glass_tint(t.tint, false)))?.cast()?;
                self.backdrop.SetBrush(None::<&CompositionBrush>)?;
                self.tint.SetBrush(&tint)?;
                self.shoulders.set_brushes(&tint, None)?;
            }
            Backdrop::Glass => {
                let back: CompositionBrush = c.CreateHostBackdropBrush()?.cast()?;
                let tint: CompositionBrush = c.CreateColorBrushWithColor(color(t.tint))?.cast()?;
                self.backdrop.SetBrush(&back)?;
                self.tint.SetBrush(&tint)?;
                self.shoulders.set_brushes(&back, Some(&tint))?;
            }
            Backdrop::Solid => {
                let back: CompositionBrush = c.CreateColorBrushWithColor(color(t.tint))?.cast()?;
                self.backdrop.SetBrush(&back)?;
                self.tint.SetBrush(None::<&CompositionBrush>)?;
                self.shoulders.set_brushes(&back, None)?;
            }
        }
        Ok(())
    }

    /// Opt in from the actual Notch host only. Retain hidden decoration
    /// resources on disable so theme changes do not allocate on redraw.
    pub fn set_notch_arcade(&mut self,enabled:bool,scale:f32,ink:Rgba)->Result<()>{
        if !enabled{
            let was=self.notch_arcade.as_ref().is_some_and(|c|c.enabled);
            if let Some(chrome)=&mut self.notch_arcade{chrome.disable();}
            // Do not leave the legacy fallback tick behind on a style
            // switch, but repeated disabled updates keep Plain unchanged.
            if was{self.clear_notch_ack()?;self.stop_arcade_celebration()?;}
            return Ok(());
        }
        let style=arcade::Style::new(scale,ink);
        if self.notch_arcade.as_ref().is_some_and(|c|c.enabled&&c.style==style){return Ok(());}
        self.clear_notch_ack()?;
        self.stop_popup_celebrations()?;
        if self.notch_arcade.is_none(){
            self.notch_arcade=Some(arcade::Chrome::new(&self.dev_compositor,&self.island,&self.geometry,&self.content,style)?);
        }
        if let Some(chrome)=&mut self.notch_arcade{
            if let Err(e)=chrome.configure(style,self.shape_size,self.arcade_hang){
                chrome.disable();return Err(e);
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn fixture_notch_arcade(&self)->Option<(bool,f32,Rgba)>{
        self.notch_arcade.as_ref().map(|c|(c.enabled,c.style.scale,c.style.ink))
    }
    #[cfg(test)]
    pub(crate) fn arcade_notch_active(&self)->bool{
        self.notch_arcade.as_ref().is_some_and(arcade::Chrome::active)
    }
    #[cfg(test)]
    pub(crate) fn arcade_notch_ack_visible(&self)->bool{
        self.notch_arcade.as_ref().is_some_and(arcade::Chrome::ack_visible)
    }

    fn refresh_arcade_shape(&mut self,prev:Vector2,size:Vector2,hang:Option<Edge>){
        let changed=prev!=size||self.arcade_hang!=hang;
        self.arcade_hang=hang;
        if !changed{return;}
        let _=self.stop_arcade_celebration();
        let Some(chrome)=self.notch_arcade.as_mut().filter(|c|c.enabled)else{return;};
        let reveal=arcade::opens_panel(prev,size,chrome.style.scale,crate::window::motion::enabled());
        if let Err(e)=chrome.shape(size,hang,reveal,self.pace,Some(&self.dev_compositor)){
            chrome.disable();
            crate::log::debug(&format!("notch Arcade chrome unavailable: {e}"));
        }
    }

    /// Shows or hides the whole island (fullscreen apps, tray "Pause").
    pub fn set_visible(&self, visible: bool) -> Result<()> {
        if !visible{
            if let Some(chrome)=&self.notch_arcade{let _=chrome.finish_decorations();}
            let _=self.stop_popup_celebrations();
        }
        self.root.SetIsVisible(visible)
    }

    /// Sets the island's size, its offset inside the window and its corner
    /// radius (all physical pixels). An island that `hang`s from an edge has
    /// square corners on that edge (flush with the screen) and, with
    /// `shoulder` > 0, curved shoulders at both ends of the body there.
    /// With `animate`, the compositor springs to the new values and
    /// `WM_APP_ANIM_DONE` is posted when it settles.
    pub fn set_shape(&mut self, size: Vector2, offset: Vector2, radius: f32, hang: Option<Edge>, shoulder: f32, animate: bool) -> Result<()> {
        let defer = shrinks_to(animate, self.shape_size, size);
        self.apply_shape(size, offset, radius, hang, shoulder, animate, defer)
    }

    /// Like `set_shape`, except `hold_content` controls whether the content
    /// keeps its previous anchor while an animated transition plays (true while
    /// fading out old content) or moves to `offset` at once (false when new
    /// content is drawn immediately).
    #[allow(clippy::too_many_arguments)]
    pub fn set_shape_holding(&mut self, size: Vector2, offset: Vector2, radius: f32, hang: Option<Edge>, shoulder: f32, animate: bool, hold_content: bool) -> Result<()> {
        self.apply_shape(size, offset, radius, hang, shoulder, animate, should_defer_anchor(animate, hold_content))
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_shape(&mut self, size: Vector2, offset: Vector2, radius: f32, hang: Option<Edge>, shoulder: f32, animate: bool, defer_anchor: bool) -> Result<()> {
        let r = Vector2 { x: radius, y: radius };
        let off3 = Vector3 { x: offset.x, y: offset.y, z: 0.0 };
        let (geo_off, geo_size) = body_clip(hang, size, radius, shoulder);
        let sh = if hang.is_some() { shoulder } else { 0.0 };
        self.shoulders.set_size(hang.unwrap_or(Edge::Top), sh, animate)?;
        if self.content_from_island {
            if defer_anchor {
                self.content_after = Some(off3);
            } else {
                self.content_after = None;
                self.anchor.InsertVector3(&HSTRING::from("at"), off3)?;
            }
        }
        let previous_size=self.shape_size;
        self.shape_size = size;
        self.anim_gen = self.anim_gen.wrapping_add(1);
        let seq = self.anim_gen as usize;
        let c = &self.dev_compositor;
        if !animate {
            self.island.SetSize(size)?;
            self.island.SetOffset(off3)?;
            self.geometry.SetSize(geo_size)?;
            self.geometry.SetOffset(geo_off)?;
            self.geometry.SetCornerRadius(r)?;
            self.island.StartAnimation(&HSTRING::from("Size"), &at_once2(c, size)?)?;
            self.island.StartAnimation(&HSTRING::from("Offset"), &at_once3(c, off3)?)?;
            self.geometry.StartAnimation(&HSTRING::from("Size"), &at_once2(c, geo_size)?)?;
            self.geometry.StartAnimation(&HSTRING::from("Offset"), &at_once2(c, geo_off)?)?;
            self.geometry.StartAnimation(&HSTRING::from("CornerRadius"), &at_once2(c, r)?)?;
            // The optional trim is never part of the native shape contract.
            self.refresh_arcade_shape(previous_size,size,hang);
            return Ok(());
        }

        let batch = c.CreateScopedBatch(CompositionBatchTypes::Animation)?;
        self.island.StartAnimation(&HSTRING::from("Size"), &spring2(c, self.pace, size)?)?;
        self.island.StartAnimation(&HSTRING::from("Offset"), &spring3(c, self.pace, off3)?)?;
        self.geometry.StartAnimation(&HSTRING::from("Size"), &spring2(c, self.pace, geo_size)?)?;
        self.geometry.StartAnimation(&HSTRING::from("Offset"), &spring2(c, self.pace, geo_off)?)?;
        self.geometry.StartAnimation(&HSTRING::from("CornerRadius"), &spring2(c, self.pace, r)?)?;
        // Register before End: a stationary or very short spring may finish synchronously.
        let hwnd = self.hwnd;
        batch.Completed(&TypedEventHandler::new(move |_, _| {
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_APP_ANIM_DONE, WPARAM(seq), LPARAM(0));
            }
            Ok(())
        }))?;
        batch.End()?;
        // Start the decorative opacity track outside the scoped batch:
        // shape settlement/input readiness cannot be delayed by it.
        self.refresh_arcade_shape(previous_size,size,hang);
        Ok(())
    }

    /// Lights up `r` (physical px, window coordinates); `None` fades the
    /// highlight out. It never travels after the pointer: going to another
    /// part, that part is lit at once and the one left fades where it is.
    /// A part that grows or moves a little (the dock swelling under the
    /// pointer) keeps its highlight, which goes along at once.
    pub fn set_highlight(&mut self, r: Option<RectF>, radius: f32, col: Rgba) -> Result<()> {
        let (c, pace) = (&self.dev_compositor, self.pace);
        let Some(r) = r else {
            // Going dark, it is no longer held either.
            self.pressed = false;
            if self.hl_on {
                self.hl_on = false;
                self.lights[0].fade_to(c, pace, 0.0, HIGHLIGHT_OUT_MS)?;
            }
            return Ok(());
        };
        let next = (r, radius, col);
        if self.hl_on && self.hl_last == Some(next) {
            return Ok(());
        }
        let same = self.hl_last.is_some_and(|(at, ..)| same_place(at, r));
        let was_on = std::mem::replace(&mut self.hl_on, true);
        self.hl_last = Some(next);
        if !same {
            if was_on {
                self.lights[0].fade_to(c, pace, 0.0, HIGHLIGHT_OUT_MS)?;
            }
            // The light that has been fading longest comes here.
            self.lights.rotate_right(1);
            self.pressed = false;
            self.lights[0].rest(c)?;
        }
        let light = &self.lights[0];
        light.put(c, r, radius, if self.pressed { pressed_shade(col) } else { col })?;
        match (was_on, same) {
            (true, true) => Ok(()),
            (true, false) => light.light_up(c),
            // Back on the part it was leaving.
            (false, true) => light.fade_to(c, pace, 1.0, HIGHLIGHT_IN_MS),
            (false, false) => light.fade_in(c, pace),
        }
    }

    /// Reduced-motion path: at rest, never drift/fade a previous
    /// hover under a different button.
    pub fn set_notch_highlight(&mut self, r: Option<RectF>, radius: f32, ink:Rgba, motion: bool)->Result<()> {
        if motion {
            self.notch_static_highlight=false;
            return self.set_highlight(r,radius,ink);
        }
        let desired=r.map(|v|(v,radius,ink));
        if self.notch_static_highlight && self.hl_on==desired.is_some()
            && (desired.is_none() || self.hl_last==desired) {return Ok(())}
        self.notch_static_highlight=true;
        let c=&self.dev_compositor;
        self.pressed=false;
        for light in &self.lights {
            light.sprite.StopAnimation(&HSTRING::from("Opacity"))?;
            light.sprite.SetOpacity(0.0)?;
            light.rest(c)?;
        }
        self.hl_on=desired.is_some();
        self.hl_last=desired;
        if let Some((r,radius,col))=desired {
            self.lights[0].put(c,r,radius,col)?;
            self.lights[0].sprite.SetOpacity(1.0)?;
        }
        Ok(())
    }

    /// Snap the current hover and retire every fading predecessor.
    pub fn finish_highlight(&mut self) -> Result<()> {
        let current = self.hl_last.filter(|_| self.hl_on);
        match current {
            Some((r, radius, ink)) => self.set_notch_highlight(Some(r), radius, ink, false),
            None => self.set_notch_highlight(None, 0.0, Rgba(0,0,0,0), false),
        }
    }

    /// A single edge glint above opaque content so an accepted activation is
    /// readable even on a filled tile. Purely visual: never moves a control.
    pub fn notch_ack(&mut self, r:RectF, ink:Rgba, motion:bool)->Result<()> {
        let c=&self.dev_compositor;
        if let Some(chrome)=self.notch_arcade.as_ref().filter(|a|a.enabled){
            if let Some(light)=&self.notch_ack_light{let _=light.sprite.SetIsVisible(false);}
            match chrome.acknowledge(c,r,motion,self.pace){
                Ok(())=>return Ok(()),
                Err(e)=>{
                    let _=chrome.clear_ack();
                    crate::log::debug(&format!("notch Arcade tick unavailable: {e}"));
                    // The pre-existing local acknowledgment is the safe
                    // fallback. Accepted actions never depend on the art.
                }
            }
        }
        if self.notch_ack_light.is_none() {self.notch_ack_light=Some(Light::new(c,&self.content)?);}
        let Some(light)=&self.notch_ack_light else {return Ok(())};
        light.put(c,r,r.h*0.5,ink)?;
        let opacity=c.CreateScalarKeyFrameAnimation()?;
        opacity.InsertKeyFrame(0.0,1.0)?;
        // Reduced motion holds a static contrast mark and clears it in less
        // than one display frame; no translated or scaled pixels, no timer.
        opacity.InsertKeyFrame(if motion {0.32} else {0.999},1.0)?;
        opacity.InsertKeyFrame(1.0,0.0)?;
        opacity.SetDuration(span(if motion {self.motion_ms(180)} else {150}))?;
        let scale=HSTRING::from("Scale");
        light.sprite.StopAnimation(&scale)?;
        light.sprite.SetScale(Vector3{x:1.0,y:1.0,z:1.0})?;
        if motion {
            let widen=c.CreateVector3KeyFrameAnimation()?;
            widen.InsertKeyFrame(0.0,Vector3{x:0.68,y:1.0,z:1.0})?;
            widen.InsertKeyFrame(1.0,Vector3{x:1.0,y:1.0,z:1.0})?;
            widen.SetDuration(span(self.motion_ms(100)))?;
            light.sprite.StartAnimation(&scale,&widen)?;
        }
        light.sprite.SetIsVisible(true)?;
        light.sprite.StartAnimation(&HSTRING::from("Opacity"),&opacity)
    }

    pub fn clear_notch_ack(&self)->Result<()> {
        if let Some(chrome)=&self.notch_arcade{let _=chrome.clear_ack();}
        if let Some(light)=&self.notch_ack_light { light.sprite.SetIsVisible(false)?; }
        Ok(())
    }

    /// Holds down (`down`) or lets go of the lit part: its light darkens and
    /// gives way a little, then springs back and settles to its hover shade.
    /// With Windows' animations off (`motion` false) only the shade changes.
    /// Nothing lit, nothing to press.
    pub fn press(&mut self, down: bool, motion: bool) -> Result<()> {
        if down == self.pressed || (down && !self.hl_on) {
            return Ok(());
        }
        self.pressed = down;
        let Some((_, _, col)) = self.hl_last else { return Ok(()) };
        let (c, pace) = (&self.dev_compositor, self.pace);
        let light = &self.lights[0];
        if down {
            light.color_to(c, pace, pressed_shade(col), if motion {PRESS_IN_MS} else {0})?;
        } else {
            light.color_to(c, pace, col, if motion {PRESS_OUT_MS} else {0})?;
        }
        if motion { light.give(c, pace, down) } else { light.rest(c) }
    }

    /// Reveal the dock as one opacity group at its final physical location.
    /// A translation by its thickness would carry the artwork outside the tight
    /// top-level HWND; DWM then cuts every icon in half even if the brush is correct.
    /// Keep the entire silhouette and hit locations fixed, including on reversal.
    pub fn dock_presence(&mut self, visible: bool, animate: bool) -> Result<()> {
        let opacity = if visible { 1.0 } else { 0.0 };
        self.anim_gen = self.anim_gen.wrapping_add(1);
        let property = HSTRING::from("Opacity");
        let c = &self.dev_compositor;
        if !animate {
            self.root.StopAnimation(&property)?;
            self.root.SetOpacity(opacity)?;
            return self.root.StartAnimation(&property, &at_once1(c, opacity)?);
        }
        let seq = self.anim_gen as usize;
        let batch = c.CreateScopedBatch(CompositionBatchTypes::Animation)?;
        let ms = if visible { SLIDE_IN_MS } else { SLIDE_OUT_MS };
        let anim = fade(c, self.pace, opacity, ms)?;
        self.root.StartAnimation(&property, &anim)?;
        let hwnd = self.hwnd;
        // Subscribe before End: short or interrupted batches may finish immediately.
        let subscribed = batch.Completed(&TypedEventHandler::new(move |_, _| {
            unsafe { let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_APP_ANIM_DONE, WPARAM(seq), LPARAM(0)); }
            Ok(())
        }));
        batch.End()?;
        subscribed?;
        Ok(())
    }

    /// Springs the whole visual in from `origin` (px, from the window's
    /// corner), growing and fading in; with `open` false, shrinks it back
    /// toward `origin` and fades it out.
    pub fn pop(&self, origin: Vector2, open: bool) -> Result<()> {
        let c = &self.dev_compositor;
        self.root.SetCenterPoint(Vector3 { x: origin.x, y: origin.y, z: 0.0 })?;
        let small = Vector3 { x: POP_SCALE, y: POP_SCALE, z: 1.0 };
        if open {
            self.root.SetOpacity(0.0)?;
            self.root.SetScale(small)?;
            self.root.StartAnimation(&HSTRING::from("Scale"), &spring3(c, self.pace, Vector3 { x: 1.0, y: 1.0, z: 1.0 })?)?;
            self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, 1.0, POP_IN_MS)?)
        } else {
            self.root.StartAnimation(&HSTRING::from("Scale"), &spring3(c, self.pace, small)?)?;
            self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, 0.0, POP_OUT_MS)?)
        }
    }

    /// Finishes an active pop at its logical state, including when Windows
    /// turns off motion midway through the compositor animation.
    pub fn snap_pop(&self, open: bool) -> Result<()> {
        let scale = Vector3 { x: 1.0, y: 1.0, z: 1.0 };
        let opacity = if open { 1.0 } else { 0.0 };
        self.root.StopAnimation(&HSTRING::from("Scale"))?;
        self.root.StopAnimation(&HSTRING::from("Opacity"))?;
        self.root.SetScale(scale)?;
        self.root.SetOpacity(opacity)?;
        self.root.StartAnimation(&HSTRING::from("Scale"), &at_once3(&self.dev_compositor, scale)?)?;
        self.root.StartAnimation(&HSTRING::from("Opacity"), &at_once1(&self.dev_compositor, opacity)?)
    }

    /// Fade without scaling, so the painted and clickable areas agree from the first frame.
    pub fn pop_quick(&self) -> Result<()> {
        self.root.SetOpacity(0.88)?;
        self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(&self.dev_compositor, self.pace, 1.0, 100)?)
    }

    pub fn fade_start(&self, open: bool, animate: bool) -> Result<()> {
        self.root.StopAnimation(&HSTRING::from("Scale"))?;
        self.root.SetScale(Vector3 { x: 1.0, y: 1.0, z: 1.0 })?;
        let to = if open { 1.0 } else { 0.0 };
        if !animate {
            self.root.StopAnimation(&HSTRING::from("Opacity"))?;
            return self.root.SetOpacity(to);
        }
        if open {
            self.root.SetOpacity(0.82)?;
        }
        self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(&self.dev_compositor, self.pace, to, if open { 110 } else { 80 })?)
    }

    /// Sets the content layer's opacity at once (stops any running fade).
    /// A tab switch it was in is over: the panel is whole again.
    pub fn set_content_opacity(&mut self, v: f32) -> Result<()> {
        self.panel_at_rest()?;
        self.content.StopAnimation(&HSTRING::from("Opacity"))?;
        self.content.SetOpacity(v)
    }

    /// Fades the content layer to `to` over `duration_ms`, after `delay_ms`.
    /// Coming in, it comes whole: a tab switch it was in is over.
    pub fn fade_content(&mut self, to: f32, duration_ms: i64, delay_ms: i64) -> Result<()> {
        if to > 0.0 {
            self.panel_at_rest()?;
        }
        let a = self.dev_compositor.CreateScalarKeyFrameAnimation()?;
        a.InsertKeyFrame(1.0, to)?;
        a.SetDuration(span(self.motion_ms(duration_ms)))?;
        a.SetDelayTime(span(self.motion_ms(delay_ms)))?;
        self.content.StartAnimation(&HSTRING::from("Opacity"), &a)
    }

    /// A small nod, as a yes to a switch: the island stretches down a little
    /// and back, hanging from the top of the window at `x` (px).
    pub fn nod(&self, x: f32) -> Result<()> {
        let c = &self.dev_compositor;
        let at = |x: f32, y: f32| Vector3 { x, y, z: 1.0 };
        self.root.SetCenterPoint(Vector3 { x, y: 0.0, z: 0.0 })?;
        let a = c.CreateVector3KeyFrameAnimation()?;
        a.InsertKeyFrame(0.0, at(1.0, 1.0))?;
        a.InsertKeyFrame(0.3, at(0.97, NOD_STRETCH))?;
        a.InsertKeyFrame(0.62, at(1.01, 0.97))?;
        a.InsertKeyFrame(1.0, at(1.0, 1.0))?;
        a.SetDuration(TimeSpan { duration: self.motion_ms(NOD_MS) * 10_000 })?;
        self.root.StartAnimation(&HSTRING::from("Scale"), &a)
    }

    /// Stop a decorative nod or burst when accessibility disables motion mid-flight.
    pub fn finish_notch_decorations(&mut self) -> Result<()> {
        self.root.StopAnimation(&HSTRING::from("Scale"))?;
        self.root.SetScale(Vector3 { x: 1.0, y: 1.0, z: 1.0 })?;
        self.stop_popup_celebrations()?;
        if let Some(chrome)=&self.notch_arcade{let _=chrome.finish_decorations();}
        self.clear_notch_ack()?;
        self.finish_highlight()
    }

    /// Throws a little confetti from `at` (px in the window), `scale` px a DIP.
    pub fn confetti(&mut self, at: Vector2, scale: f32, accent: Rgba) -> Result<()> {
        if self.confetti.is_none() {
            self.confetti = Some(confetti::Confetti::new(&self.dev_compositor, &self.root)?);
        }
        match &self.confetti {
            Some(c) => c.burst(&self.dev_compositor, at, scale, accent, self.pace),
            None => Ok(()),
        }
    }

    /// The earned Arcade popup result, inside the existing island/body clip.
    /// The host has already verified a shown, unconsumed success receipt.
    /// No new window/shape/input route and no art under reduced motion.
    pub(crate) fn arcade_celebration(&mut self,body:RectF,scale:f32,motion:bool)->Result<()> {
        self.stop_arcade_celebration()?;
        if !motion || !self.notch_arcade.as_ref().is_some_and(|c|c.enabled)
            || !confetti::arcade_fits(body,scale){return Ok(());}
        if self.arcade_burst.is_none(){
            self.arcade_burst=Some(confetti::ArcadeBurst::new(&self.dev_compositor,&self.island)?);
        }
        if let Some(burst)=&self.arcade_burst {
            if let Err(e)=burst.burst(&self.dev_compositor,body,scale,self.pace,motion){
                let _=burst.stop();return Err(e);
            }
        }
        Ok(())
    }

    pub(crate) fn stop_arcade_celebration(&self)->Result<()> {
        if let Some(burst)=&self.arcade_burst{burst.stop()?;}
        Ok(())
    }
    pub(crate) fn stop_popup_celebrations(&self)->Result<()> {
        let arcade=self.stop_arcade_celebration();
        let plain=self.confetti.as_ref().map_or(Ok(()),|c|c.stop());
        arcade.and(plain)
    }
    #[cfg(test)]
    pub(crate) fn arcade_celebration_visible(&self)->bool {
        self.arcade_burst.as_ref().is_some_and(confetti::ArcadeBurst::visible)
    }

    /// Shows animated equaliser bars at `(x, y)` (physical px, island-relative),
    /// `h` tall, in `color`; `None` hides and stops them.
    pub fn set_bars(&mut self, place: Option<(f32, f32, f32, f32, Rgba)>) -> Result<()> {
        const DURATIONS_MS: [i64; 4] = [820, 640, 960, 720];
        let motion = crate::window::motion::enabled();
        if place == self.bars_placement && motion == self.bars_motion {
            return Ok(());
        }
        let Some((x, y, h, scale, col)) = place else {
            if self.bars_on {
                for b in &self.bar_sprites {
                    b.StopAnimation(&HSTRING::from("Scale.Y"))?;
                }
                self.bars.SetIsVisible(false)?;
                self.bars_on = false;
            }
            self.bars_placement = None;
            return Ok(());
        };
        let c = &self.dev_compositor;
        while self.bar_sprites.len() < DURATIONS_MS.len() {
            let b = c.CreateSpriteVisual()?;
            self.bars.Children()?.InsertAtTop(&b)?;
            self.bar_sprites.push(b);
        }
        let (w, gap) = (3.0 * scale, 2.5 * scale);
        self.bars.SetOffset(Vector3 { x, y, z: 0.0 })?;
        let tint = if self.bars_placement.map(|p| p.4) != Some(col) { Some(c.CreateColorBrushWithColor(color(col))?) } else { None };
        for (i, b) in self.bar_sprites.iter().enumerate() {
            if let Some(tint) = &tint {
                b.SetBrush(tint)?;
            }
            b.SetSize(Vector2 { x: w, y: h })?;
            b.SetOffset(Vector3 { x: i as f32 * (w + gap), y: 0.0, z: 0.0 })?;
            b.SetCenterPoint(Vector3 { x: w / 2.0, y: h / 2.0, z: 0.0 })?;
            if !self.bars_on || motion != self.bars_motion {
                b.StopAnimation(&HSTRING::from("Scale.Y"))?;
                b.SetScale(Vector3 { x: 1.0, y: 0.6, z: 1.0 })?;
                if !motion { continue; }
                let a = c.CreateScalarKeyFrameAnimation()?;
                a.InsertKeyFrame(0.0, 0.3)?;
                a.InsertKeyFrame(0.5, 1.0)?;
                a.InsertKeyFrame(1.0, 0.3)?;
                a.SetDuration(TimeSpan { duration: motion_ms(DURATIONS_MS[i], self.pace) * 10_000 })?;
                a.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
                b.StartAnimation(&HSTRING::from("Scale.Y"), &a)?;
            }
        }
        self.bars.SetIsVisible(true)?;
        self.bars_on = true;
        self.bars_motion = motion;
        self.bars_placement = place;
        Ok(())
    }

    /// Resizes the content drawing surface (physical pixels) and the visual showing it.
    pub fn ensure_content_capacity(&mut self, dev: &RenderDevice, w: f32, h: f32) -> Result<()> {
        if self.content_size.x >= w && self.content_size.y >= h { return Ok(()); }
        self.resize_content(dev, w.max(self.content_size.x), h.max(self.content_size.y))
    }

    pub fn resize_content(&mut self, dev: &RenderDevice, w: f32, h: f32) -> Result<()> {
        self.surface = dev.create_surface(w, h)?;
        let brush = self.dev_compositor.CreateSurfaceBrushWithSurface(&self.surface)?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        self.top.SetBrush(&brush)?;
        self.panel.SetBrush(&brush)?;
        self.content_size = Vector2 { x: w, y: h };
        self.top.SetSize(Vector2 { x: w, y: self.split.min(h) })?;
        self.panel.SetSize(self.content_size)?;
        self.content.SetSize(self.content_size)
    }

    /// The surface's rows above `px` are the open island's tab row, and stay
    /// while what is below switches (`panel_out`, `panel_in`); 0: no tab row.
    /// Where they meet nothing is drawn, so no seam can show.
    pub fn set_split(&mut self, px: f32) -> Result<()> {
        if px == self.split {
            return Ok(());
        }
        self.split = px;
        self.panel_clip.SetTopInset(px)?;
        self.top.SetSize(Vector2 { x: self.content_size.x, y: px.min(self.content_size.y) })
    }

    /// Switching tabs, the part below the tab row leaves at once: it fades
    /// out over `ms`, going `dx` px aside.
    pub fn panel_out(&mut self, dx: f32, ms: i64) -> Result<()> {
        self.panel_moved = true;
        let c = &self.dev_compositor;
        // Off slowly at first, then away.
        let ease = c.CreateCubicBezierEasingFunction(Vector2 { x: 0.4, y: 0.0 }, Vector2 { x: 1.0, y: 1.0 })?;
        let go = c.CreateScalarKeyFrameAnimation()?;
        go.InsertKeyFrameWithEasingFunction(1.0, dx, &ease)?;
        go.SetDuration(span(self.motion_ms(ms)))?;
        let fade = c.CreateScalarKeyFrameAnimation()?;
        fade.InsertKeyFrame(1.0, 0.0)?;
        fade.SetDuration(span(self.motion_ms(ms)))?;
        self.panel.StartAnimation(&HSTRING::from("Offset.X"), &go)?;
        self.panel.StartAnimation(&HSTRING::from("Opacity"), &fade)
    }

    /// The next tab's comes in, from `dx` px aside and from nothing, over `ms`.
    pub fn panel_in(&mut self, dx: f32, ms: i64) -> Result<()> {
        self.panel_home(Some(dx), ms)
    }

    /// A switch called off: the panel comes back from where it had got to.
    pub fn panel_back(&mut self, ms: i64) -> Result<()> {
        self.panel_home(None, ms)
    }

    fn panel_home(&mut self, from: Option<f32>, ms: i64) -> Result<()> {
        self.panel_moved = true;
        let c = &self.dev_compositor;
        // Quick at first, settling gently.
        let ease = c.CreateCubicBezierEasingFunction(Vector2 { x: 0.0, y: 0.0 }, Vector2 { x: 0.2, y: 1.0 })?;
        let go = c.CreateScalarKeyFrameAnimation()?;
        let fade = c.CreateScalarKeyFrameAnimation()?;
        if let Some(dx) = from {
            go.InsertKeyFrame(0.0, dx)?;
            fade.InsertKeyFrame(0.0, 0.0)?;
        }
        go.InsertKeyFrameWithEasingFunction(1.0, 0.0, &ease)?;
        fade.InsertKeyFrameWithEasingFunction(1.0, 1.0, &ease)?;
        go.SetDuration(span(self.motion_ms(ms)))?;
        fade.SetDuration(span(self.motion_ms(ms)))?;
        self.panel.StartAnimation(&HSTRING::from("Offset.X"), &go)?;
        self.panel.StartAnimation(&HSTRING::from("Opacity"), &fade)
    }

    /// The panel whole and in its place, at once.
    pub fn panel_at_rest(&mut self) -> Result<()> {
        if !std::mem::take(&mut self.panel_moved) {
            return Ok(());
        }
        let c = &self.dev_compositor;
        self.panel.SetOpacity(1.0)?;
        self.panel.SetOffset(Vector3::default())?;
        self.panel.StartAnimation(&HSTRING::from("Opacity"), &at_once1(c, 1.0)?)?;
        self.panel.StartAnimation(&HSTRING::from("Offset.X"), &at_once1(c, 0.0)?)
    }

    /// Independently updated, pixel-scaled underlay for transparent content.
    pub(crate) fn pixel_backdrop(&self, surface: &CompositionDrawingSurface) -> Result<()> {
        use windows::UI::Composition::CompositionBitmapInterpolationMode;
        let brush = self.dev_compositor.CreateSurfaceBrushWithSurface(surface)?;
        brush.SetStretch(CompositionStretch::Fill)?;
        brush.SetBitmapInterpolationMode(CompositionBitmapInterpolationMode::NearestNeighbor)?;
        self.backdrop.SetBrush(&brush)
    }

    pub(crate) fn set_backdrop_opacity(&self, opacity: f32) -> Result<()> {
        self.backdrop.SetOpacity(opacity)
    }

    pub fn content_surface(&self) -> &CompositionDrawingSurface {
        &self.surface
    }
}

fn shrinks_to(animate: bool, prev: Vector2, next: Vector2) -> bool {
    animate && next.x * next.y < prev.x * prev.y
}

fn should_defer_anchor(animate: bool, hold_content: bool) -> bool {
    animate && hold_content
}

/// Whether a highlight going from `a` to `b` stays on the same part, grown
/// or moved a little, rather than going to another: the two share at least
/// half of the larger.
fn same_place(a: RectF, b: RectF) -> bool {
    let w = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
    let h = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
    w > 0.0 && h > 0.0 && w * h >= 0.5 * (a.w * a.h).max(b.w * b.h)
}


// Opt-in Arcade Ace chrome for the actual Notch only. Nothing in this
// module owns geometry, input, a native HWND, or an animation completion
// token. The shared island/dock/start path never constructs these visuals
// unless the Notch host explicitly enables them.
mod arcade {
    use super::*;
    use windows::UI::Composition::{CompositionSpriteShape,ShapeVisual};

    const RIM:Rgba=Rgba(126,139,167,84);
    const RAIL_REST:f32=0.42;
    const REVEAL_MS:i64=180;
    const ACK_WIDEN_MS:i64=100;
    const ACK_MS:i64=180;
    const ACK_STATIC_MS:i64=150;
    const FULL:Vector2=Vector2{x:1.0,y:1.0};

    #[derive(Clone,Copy,PartialEq,Debug)]
    pub(super) struct Style {pub scale:f32,pub ink:Rgba}
    impl Style {
        pub fn new(scale:f32,ink:Rgba)->Self{
            let scale=if scale.is_finite(){scale.clamp(0.75,5.0)}else{1.0};
            Self{scale,ink:Rgba(ink.0,ink.1,ink.2,255)}
        }
    }
    #[derive(Clone,Copy,Debug)]
    struct Rail {size:Vector2,offset:Vector3,relative:Vector3}
    fn rail(size:Vector2,hang:Option<Edge>,scale:f32)->Option<Rail>{
        if !size.x.is_finite()||!size.y.is_finite()||size.x<=0.0||size.y<=0.0{return None;}
        // Centered relative to the existing island surface, never to the
        // full overlay HWND. A tight segment is visible even on idle.
        let edge=hang.unwrap_or(Edge::Top);
        let horizontal=matches!(edge,Edge::Top|Edge::Bottom);
        let across=if horizontal{size.x}else{size.y};
        let depth=if horizontal{size.y}else{size.x};
        let inset=(1.2*scale).max(1.0);
        let thick=(0.85*scale).clamp(1.0,3.0);
        let length=(26.0*scale).min(across*0.22).min(across-2.0*inset);
        if length<3.0||depth<2.0*inset+thick{return None;}
        let v2=|x,y|Vector2{x,y};
        let v3=|x,y|Vector3{x,y,z:0.0};
        let (size,offset,relative)=match edge{
            Edge::Top=>(v2(length,thick),v3(-length*0.5,inset),v3(0.5,0.0)),
            Edge::Bottom=>(v2(length,thick),v3(-length*0.5,-inset-thick),v3(0.5,1.0)),
            Edge::Left=>(v2(thick,length),v3(inset,-length*0.5),v3(0.0,0.5)),
            Edge::Right=>(v2(thick,length),v3(-inset-thick,-length*0.5),v3(1.0,0.5)),
        };
        Some(Rail{size,offset,relative})
    }

    // A one-time print rail on a real closed/popup -> expanded transition.
    // No pulse on startup, resizing the panel, shrinking, level OSDs, or
    // reduced motion. Click-open is a legal immediate shape change: a
    // decorative pulse does not alter the native target or content fade.
    pub(super) fn opens_panel(prev:Vector2,next:Vector2,scale:f32,motion:bool)->bool{
        motion && prev.x>0.0&&prev.y>0.0&&prev.y<80.0*scale
            &&next.y>=100.0*scale&&next.y>prev.y+16.0*scale
            &&next.x>0.0
    }

    fn ack_parts(size:Vector2,scale:f32)->Option<[Option<RectF>;3]>{
        let (w,h)=(size.x,size.y);
        if !w.is_finite()||!h.is_finite()||w<=0.0||h<=0.0{return None;}
        let dot=h.min((1.5*scale).max(1.0));
        let gap=(0.75*scale).max(0.5);
        // Only use three printed segments where all fit inside an
        // existing acknowledgment underline. For very narrow split
        // controls, a simple stationary mark is still better than overflow.
        if w<4.0*dot+2.0*gap{
            return Some([None,Some(RectF{x:0.0,y:0.0,w,h}),None]);
        }
        let y=(h-dot)*0.5;
        Some([
            Some(RectF{x:0.0,y,w:dot,h:dot}),
            Some(RectF{x:dot+gap,y,w:w-2.0*(dot+gap),h:dot}),
            Some(RectF{x:w-dot,y,w:dot,h:dot}),
        ])
    }
    fn ack_duration(motion:bool,pace:f32)->i64{
        if motion{motion_ms(ACK_MS,pace)}else{ACK_STATIC_MS}
    }

    struct Ack {
        group:ContainerVisual,
        marks:[SpriteVisual;3],
        ink:CompositionColorBrush,
    }
    impl Ack {
        fn new(c:&Compositor)->Result<Self>{
            let group=c.CreateContainerVisual()?;
            group.SetIsVisible(false)?;
            let ink=c.CreateColorBrush()?;
            let mark=||->Result<SpriteVisual>{
                let s=c.CreateSpriteVisual()?;s.SetBrush(&ink)?;
                group.Children()?.InsertAtTop(&s)?;Ok(s)
            };
            let marks=[mark()?,mark()?,mark()?];
            Ok(Self{group,marks,ink})
        }
        fn clear(&self)->Result<()>{
            // Hide first, then retire both tracks. No stale tick can be
            // replayed on the next tab/shape or visibility generation.
            self.group.SetIsVisible(false)?;
            self.group.StopAnimation(&HSTRING::from("Opacity"))?;
            self.group.StopAnimation(&HSTRING::from("Scale"))?;
            self.group.SetOpacity(0.0)?;
            self.group.SetScale(Vector3{x:1.0,y:1.0,z:1.0})
        }
        fn show(&self,c:&Compositor,r:RectF,style:Style,motion:bool,pace:f32)->Result<()>{
            self.clear()?;
            if !r.x.is_finite()||!r.y.is_finite(){return Ok(());}
            let size=Vector2{x:r.w,y:r.h};
            let Some(parts)=ack_parts(size,style.scale)else{return Ok(())};
            self.ink.SetColor(color(Rgba(style.ink.0,style.ink.1,style.ink.2,0xc8)))?;
            self.group.SetSize(size)?;
            self.group.SetOffset(Vector3{x:r.x,y:r.y,z:0.0})?;
            self.group.SetCenterPoint(Vector3{x:r.w*0.5,y:r.h*0.5,z:0.0})?;
            for (mark,part) in self.marks.iter().zip(parts){
                mark.SetIsVisible(part.is_some())?;
                if let Some(p)=part{
                    mark.SetSize(Vector2{x:p.w,y:p.h})?;
                    mark.SetOffset(Vector3{x:p.x,y:p.y,z:0.0})?;
                }
            }
            let opacity=c.CreateScalarKeyFrameAnimation()?;
            opacity.InsertKeyFrame(0.0,1.0)?;
            opacity.InsertKeyFrame(if motion{0.32}else{0.999},1.0)?;
            opacity.InsertKeyFrame(1.0,0.0)?;
            opacity.SetDuration(span(ack_duration(motion,pace)))?;
            // Reduced motion never scales, translates or changes targeting.
            if motion{
                let widen=c.CreateVector3KeyFrameAnimation()?;
                // A short printed squash and recoil, bounded by the
                // original clickable underline (never a success cue).
                widen.InsertKeyFrame(0.0,Vector3{x:0.5,y:0.76,z:1.0})?;
                widen.InsertKeyFrame(0.48,Vector3{x:1.0,y:1.0,z:1.0})?;
                widen.InsertKeyFrame(0.78,Vector3{x:0.91,y:0.90,z:1.0})?;
                widen.InsertKeyFrame(1.0,Vector3{x:1.0,y:1.0,z:1.0})?;
                widen.SetDuration(span(motion_ms(ACK_WIDEN_MS,pace)))?;
                self.group.StartAnimation(&HSTRING::from("Scale"),&widen)?;
            }
            self.group.StartAnimation(&HSTRING::from("Opacity"),&opacity)?;
            self.group.SetIsVisible(true)
        }
    }

    pub(super) struct Chrome{
        body:ContainerVisual,
        rim:CompositionSpriteShape,
        rail:SpriteVisual,
        rail_ink:CompositionColorBrush,
        ack:Ack,
        pub style:Style,
        pub enabled:bool,
    }
    impl Chrome{
        pub fn new(c:&Compositor,island:&ContainerVisual,geometry:&CompositionRoundedRectangleGeometry,
            content:&ContainerVisual,style:Style)->Result<Self>{
            let body=c.CreateContainerVisual()?;
            body.SetRelativeSizeAdjustment(FULL)?;
            body.SetIsVisible(false)?;

            // The stroke shares the already animated clip geometry. No
            // duplicate size/offset/radius tracks that can run out of sync.
            // The island's own clip trims half the quiet hairline inside it.
            let rim_layer:ShapeVisual=c.CreateShapeVisual()?;
            rim_layer.SetRelativeSizeAdjustment(FULL)?;
            let rim=c.CreateSpriteShapeWithGeometry(geometry)?;
            rim.SetStrokeBrush(&c.CreateColorBrushWithColor(color(RIM))?)?;
            rim.SetStrokeThickness(1.8*style.scale)?;
            rim_layer.Shapes()?.Append(&rim)?;
            body.Children()?.InsertAtTop(&rim_layer)?;

            let rail=c.CreateSpriteVisual()?;
            let rail_ink=c.CreateColorBrush()?;
            rail.SetBrush(&rail_ink)?;
            rail.SetOpacity(RAIL_REST)?;
            body.Children()?.InsertAtTop(&rail)?;
            let ack=Ack::new(c)?;
            let mut chrome=Self{body,rim,rail,rail_ink,ack,style,enabled:false};
            chrome.configure(style,Vector2::default(),None)?;
            // Publish both completely built groups hidden, and remove
            // the first if attaching the second is refused. A decoration
            // must not leak extra layers on a failed theme reconfiguration.
            let body_children=island.Children()?;
            let content_children=content.Children()?;
            body_children.InsertAtTop(&chrome.body)?;
            if let Err(e)=content_children.InsertAtTop(&chrome.ack.group){
                let _=body_children.Remove(&chrome.body);
                return Err(e);
            }
            Ok(chrome)
        }
        pub fn configure(&mut self,style:Style,size:Vector2,hang:Option<Edge>)->Result<()>{
            self.style=style;
            self.rim.SetStrokeThickness(1.8*style.scale)?;
            self.rail_ink.SetColor(color(Rgba(style.ink.0,style.ink.1,style.ink.2,0x78)))?;
            self.enabled=true;
            self.clear_ack()?;
            self.shape(size,hang,false,1.0,None)
        }
        pub fn disable(&mut self){
            self.enabled=false;
            let _=self.body.SetIsVisible(false);
            let _=self.clear_ack();
            let _=self.finish_rail();
        }
        fn finish_rail(&self)->Result<()>{
            self.rail.StopAnimation(&HSTRING::from("Opacity"))?;
            self.rail.SetOpacity(RAIL_REST)
        }
        pub fn finish_decorations(&self)->Result<()>{
            let a=self.clear_ack();
            let b=self.finish_rail();
            a.and(b)
        }
        pub fn shape(&self,size:Vector2,hang:Option<Edge>,reveal:bool,pace:f32,c:Option<&Compositor>)->Result<()>{
            self.finish_decorations()?;
            let Some(p)=rail(size,hang,self.style.scale)else{
                self.body.SetIsVisible(false)?;return Ok(());
            };
            self.rail.SetSize(p.size)?;
            self.rail.SetRelativeOffsetAdjustment(p.relative)?;
            self.rail.SetOffset(p.offset)?;
            self.body.SetIsVisible(self.enabled)?;
            if reveal&&self.enabled&&let Some(c)=c{
                let flash=c.CreateScalarKeyFrameAnimation()?;
                flash.InsertKeyFrame(0.0,RAIL_REST)?;
                flash.InsertKeyFrame(0.24,0.88)?;
                flash.InsertKeyFrame(0.52,0.68)?;
                flash.InsertKeyFrame(1.0,RAIL_REST)?;
                flash.SetDuration(span(motion_ms(REVEAL_MS,pace)))?;
                // Caller deliberately submits this after the core shape
                // scoped batch. It cannot keep hit-region settlement open.
                self.rail.StartAnimation(&HSTRING::from("Opacity"),&flash)?;
            }
            Ok(())
        }
        pub fn acknowledge(&self,c:&Compositor,r:RectF,motion:bool,pace:f32)->Result<()>{
            self.ack.show(c,r,self.style,motion,pace)
        }
        pub fn clear_ack(&self)->Result<()> {self.ack.clear()}
        #[cfg(test)]
        pub fn active(&self)->bool{self.enabled&&self.body.IsVisible().unwrap_or(false)}
        #[cfg(test)]
        pub fn ack_visible(&self)->bool{self.enabled&&self.ack.group.IsVisible().unwrap_or(false)}
    }

    #[cfg(test)]
    mod tests{
        use super::*;
        #[test]
        fn print_rail_stays_inside_each_notch_edge_at_all_scales(){
            for scale in [0.75_f32,1.0,1.25,1.5,2.0,3.0,5.0]{
                for (w,h) in [(148.0,30.0),(200.0,34.0),(380.0,60.0),(560.0,260.0)]{
                    let size=Vector2{x:w*scale,y:h*scale};
                    for edge in [None,Some(Edge::Top),Some(Edge::Bottom),Some(Edge::Left),Some(Edge::Right)]{
                        let p=rail(size,edge,scale).unwrap();
                        let x=p.offset.x+p.relative.x*size.x;
                        let y=p.offset.y+p.relative.y*size.y;
                        assert!(x>=0.0&&y>=0.0&&x+p.size.x<=size.x&&y+p.size.y<=size.y);
                        assert!(p.size.x.min(p.size.y)<=3.0&&p.size.x.max(p.size.y)<=26.0*scale);
                    }
                }
            }
            assert!(rail(Vector2::default(),None,1.0).is_none());
        }
        #[test]
        fn acknowledgment_print_segments_never_exceed_original_mark(){
            for scale in [0.75_f32,1.0,1.25,1.5,2.0,5.0]{
                for w in [1.0,4.0,6.0,18.0,32.0]{
                    for h in [0.5,2.0,2.5]{
                        let size=Vector2{x:w*scale,y:h*scale};
                        let marks=ack_parts(size,scale).unwrap();
                        for p in marks.iter().flatten(){
                            assert!(p.x>=0.0&&p.y>=0.0&&p.w>0.0&&p.h>0.0
                                &&p.x+p.w<=size.x+0.001&&p.y+p.h<=size.y+0.001);
                        }
                        assert!(marks[1].is_some());
                    }
                }
            }
            assert!(ack_parts(Vector2::default(),1.0).is_none());
            assert!(ack_parts(Vector2{x:f32::NAN,y:2.0},1.0).is_none());
        }
        #[test]
        fn print_reveal_only_on_genuine_panel_open_and_no_reduced_motion(){
            let size=|x,y|Vector2{x,y};
            for scale in [0.75_f32,1.0,1.25,1.5,2.0,5.0]{
                let closed=size(200.0*scale,34.0*scale);
                let popup=size(380.0*scale,60.0*scale);
                let expanded=size(560.0*scale,260.0*scale);
                assert!(opens_panel(closed,expanded,scale,true)&&opens_panel(popup,expanded,scale,true));
                for (a,b) in [(Vector2::default(),expanded),(closed,popup),(expanded,expanded),(expanded,closed)]{
                    assert!(!opens_panel(a,b,scale,true));
                }
                assert!(!opens_panel(closed,expanded,scale,false));
            }
            for (pace,ms) in [(0.6,108),(1.0,180),(1.5,270)]{
                assert_eq!(motion_ms(REVEAL_MS,pace),ms);
                assert_eq!(ack_duration(true,pace),ms);
                assert_eq!(ack_duration(false,pace),150);
            }
        }
    }
}

mod confetti;

#[cfg(test)]
mod tests;
