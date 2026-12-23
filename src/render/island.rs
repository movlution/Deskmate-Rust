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
    a.SetDuration(TimeSpan { duration: (ms as f32 * pace) as i64 * 10_000 })?;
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
            hl_on: false,
            hl_last: None,
            pressed: false,
            surface,
            bars,
            bar_sprites: Vec::new(),
            bars_on: false,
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
        self.pace = pace.clamp(0.25, 4.0);
    }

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

    /// Shows or hides the whole island (fullscreen apps, tray "Pause").
    pub fn set_visible(&self, visible: bool) -> Result<()> {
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
            return self.geometry.StartAnimation(&HSTRING::from("CornerRadius"), &at_once2(c, r)?);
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
        batch.End()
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

    /// Notch-specific reduced-motion path: at rest, never drift/fade a previous
    /// hover under a different button. Other surfaces keep their existing policy.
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

    /// A single edge glint above opaque content so an accepted activation is
    /// readable even on a filled tile. Purely visual: never moves a control.
    pub fn notch_ack(&mut self, r:RectF, ink:Rgba, motion:bool)->Result<()> {
        let c=&self.dev_compositor;
        if self.notch_ack_light.is_none() {self.notch_ack_light=Some(Light::new(c,&self.content)?);}
        let Some(light)=&self.notch_ack_light else {return Ok(())};
        light.put(c,r,r.h*0.5,ink)?;
        let opacity=c.CreateScalarKeyFrameAnimation()?;
        opacity.InsertKeyFrame(0.0,1.0)?;
        // Reduced motion holds a static contrast mark and clears it in less
        // than one display frame; no translated or scaled pixels, no timer.
        opacity.InsertKeyFrame(if motion {0.32} else {0.999},1.0)?;
        opacity.InsertKeyFrame(1.0,0.0)?;
        opacity.SetDuration(span(if motion {180} else {150}))?;
        let scale=HSTRING::from("Scale");
        light.sprite.StopAnimation(&scale)?;
        light.sprite.SetScale(Vector3{x:1.0,y:1.0,z:1.0})?;
        if motion {
            let widen=c.CreateVector3KeyFrameAnimation()?;
            widen.InsertKeyFrame(0.0,Vector3{x:0.68,y:1.0,z:1.0})?;
            widen.InsertKeyFrame(1.0,Vector3{x:1.0,y:1.0,z:1.0})?;
            widen.SetDuration(span(100))?;
            light.sprite.StartAnimation(&scale,&widen)?;
        }
        light.sprite.SetIsVisible(true)?;
        light.sprite.StartAnimation(&HSTRING::from("Opacity"),&opacity)
    }

    pub fn clear_notch_ack(&self)->Result<()> {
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
        self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(&self.dev_compositor, 1.0, 1.0, 100)?)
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
        self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(&self.dev_compositor, 1.0, to, if open { 110 } else { 80 })?)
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
        a.SetDuration(span(duration_ms))?;
        a.SetDelayTime(span(delay_ms))?;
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
        a.SetDuration(TimeSpan { duration: (NOD_MS as f32 * self.pace) as i64 * 10_000 })?;
        self.root.StartAnimation(&HSTRING::from("Scale"), &a)
    }

    /// Throws a little confetti from `at` (px in the window), `scale` px a DIP.
    pub fn confetti(&mut self, at: Vector2, scale: f32, accent: Rgba) -> Result<()> {
        if self.confetti.is_none() {
            self.confetti = Some(confetti::Confetti::new(&self.dev_compositor, &self.root)?);
        }
        match &self.confetti {
            Some(c) => c.burst(&self.dev_compositor, at, scale, accent),
            None => Ok(()),
        }
    }

    /// Shows animated equaliser bars at `(x, y)` (physical px, island-relative),
    /// `h` tall, in `color`; `None` hides and stops them.
    pub fn set_bars(&mut self, place: Option<(f32, f32, f32, f32, Rgba)>) -> Result<()> {
        const DURATIONS_MS: [i64; 4] = [820, 640, 960, 720];
        if place == self.bars_placement {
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
            if !self.bars_on {
                let a = c.CreateScalarKeyFrameAnimation()?;
                a.InsertKeyFrame(0.0, 0.3)?;
                a.InsertKeyFrame(0.5, 1.0)?;
                a.InsertKeyFrame(1.0, 0.3)?;
                a.SetDuration(TimeSpan { duration: DURATIONS_MS[i] * 10_000 })?;
                a.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
                b.StartAnimation(&HSTRING::from("Scale.Y"), &a)?;
            }
        }
        self.bars.SetIsVisible(true)?;
        self.bars_on = true;
        self.bars_placement = place;
        Ok(())
    }

    /// Resizes the content drawing surface (physical pixels) and the visual showing it.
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
        go.SetDuration(span(ms))?;
        let fade = c.CreateScalarKeyFrameAnimation()?;
        fade.InsertKeyFrame(1.0, 0.0)?;
        fade.SetDuration(span(ms))?;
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
        go.SetDuration(span(ms))?;
        fade.SetDuration(span(ms))?;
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

mod confetti;

#[cfg(test)]
mod tests;
