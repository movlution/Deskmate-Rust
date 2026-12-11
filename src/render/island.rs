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
    /// Whether the first light is on (or coming on).
    hl_on: bool,
    /// Where and how the first light was last put; kept while it fades out.
    hl_last: Option<(RectF, f32, Rgba)>,
    surface: CompositionDrawingSurface,
    /// Equaliser bars shown on the closed island while music plays; animated
    /// by the compositor so the app does no per-frame work.
    bars: ContainerVisual,
    bar_sprites: Vec<SpriteVisual>,
    bars_on: bool,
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
/// A popup's entrance: it grows from this scale while fading in, and leaves
/// shrinking back to it while fading out (ms).
const POP_SCALE: f32 = 0.92;
const POP_IN_MS: i64 = 140;
const POP_OUT_MS: i64 = 120;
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
    /// setting them plainly is enough.
    fn put(&self, r: RectF, radius: f32, col: Rgba) -> Result<()> {
        self.brush.SetColor(color(col))?;
        self.corners.SetCornerRadius(Vector2 { x: radius, y: radius })?;
        self.sprite.SetOffset(Vector3 { x: r.x, y: r.y, z: 0.0 })?;
        self.sprite.SetSize(Vector2 { x: r.w, y: r.h })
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
            hl_on: false,
            hl_last: None,
            surface,
            bars,
            bar_sprites: Vec::new(),
            bars_on: false,
            hwnd: hwnd.0 as isize,
            dev_compositor: c.clone(),
            shoulders,
            anchor,
            content_from_island: false,
            content_after: None,
            shape_size: Vector2 { x: 0.0, y: 0.0 },
            pace: 1.0,
            anim_gen: 0,
        })
    }

    /// Makes its animations take `pace` times as long (1 is the usual).
    /// The content is drawn from the island's own corner and goes where the
    /// island goes (the notch, whose window has room for every size). Others
    /// draw from the window's corner.
    pub fn content_from_island(&mut self) {
        self.content_from_island = true;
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
            // Transparency effects off: Windows would paint the blur as a flat
            // colour, so show the desktop through a denser tint instead.
            Backdrop::Glass if !super::transparency_enabled() => {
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
        batch.End()?;

        let hwnd = self.hwnd;
        batch.Completed(&TypedEventHandler::new(move |_, _| {
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_APP_ANIM_DONE, WPARAM(seq), LPARAM(0));
            }
            Ok(())
        }))?;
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
        }
        let light = &self.lights[0];
        light.put(r, radius, col)?;
        match (was_on, same) {
            (true, true) => Ok(()),
            (true, false) => light.light_up(c),
            // Back on the part it was leaving.
            (false, true) => light.fade_to(c, pace, 1.0, HIGHLIGHT_IN_MS),
            (false, false) => light.fade_in(c, pace),
        }
    }

    /// Springs the whole visual in, or glides it out quickly to `by` px from
    /// its place while fading to `opacity`. With `notify`, `WM_APP_ANIM_DONE`
    /// is posted when it settles.
    pub fn slide(&mut self, by: Vector2, opacity: f32, notify: bool) -> Result<()> {
        let c = &self.dev_compositor;
        let to = Vector3 { x: by.x, y: by.y, z: 0.0 };
        self.anim_gen = self.anim_gen.wrapping_add(1);
        let seq = self.anim_gen as usize;
        let batch = c.CreateScopedBatch(CompositionBatchTypes::Animation)?;
        if opacity <= 0.0 {
            let ease = c.CreateCubicBezierEasingFunction(Vector2 { x: 0.22, y: 1.0 }, Vector2 { x: 0.36, y: 1.0 })?;
            let move_out = c.CreateVector3KeyFrameAnimation()?;
            move_out.InsertKeyFrameWithEasingFunction(1.0, to, &ease)?;
            move_out.SetDuration(TimeSpan { duration: (SLIDE_OUT_MS as f32 * self.pace) as i64 * 10_000 })?;
            self.root.StartAnimation(&HSTRING::from("Offset"), &move_out)?;
            self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, opacity, SLIDE_OUT_MS)?)?;
        } else {
            self.root.StartAnimation(&HSTRING::from("Offset"), &spring3(c, self.pace, to)?)?;
            self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, opacity, SLIDE_IN_MS)?)?;
        }
        batch.End()?;
        if notify {
            let hwnd = self.hwnd;
            batch.Completed(&TypedEventHandler::new(move |_, _| {
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_APP_ANIM_DONE, WPARAM(seq), LPARAM(0));
                }
                Ok(())
            }))?;
        }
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

    /// Shows animated equaliser bars at `(x, y)` (physical px, island-relative),
    /// `h` tall, in `color`; `None` hides and stops them.
    pub fn set_bars(&mut self, place: Option<(f32, f32, f32, f32, Rgba)>) -> Result<()> {
        const DURATIONS_MS: [i64; 4] = [820, 640, 960, 720];
        let Some((x, y, h, scale, col)) = place else {
            if self.bars_on {
                for b in &self.bar_sprites {
                    b.StopAnimation(&HSTRING::from("Scale.Y"))?;
                }
                self.bars.SetIsVisible(false)?;
                self.bars_on = false;
            }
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
        for (i, b) in self.bar_sprites.iter().enumerate() {
            b.SetBrush(&c.CreateColorBrushWithColor(color(col))?)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::RectI;
    use std::time::{Duration, Instant};
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::w;

    const W: i32 = 420;
    const H: i32 = 60;

    /// Lets the compositor work for `ms`.
    fn wait(ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            unsafe {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The box around everything red in the window.
    fn red(at: RectI) -> Option<(i32, i32, i32, i32)> {
        let shot = crate::tools::capture::grab(at).unwrap();
        let mut b: Option<(i32, i32, i32, i32)> = None;
        for (k, p) in shot.px.chunks_exact(4).enumerate() {
            if p[2] > 200 && p[1] < 60 && p[0] < 60 {
                let (x, y) = (k as i32 % W, k as i32 / W);
                b = Some(b.map_or((x, y, x + 1, y + 1), |b| (b.0.min(x), b.1.min(y), b.2.max(x + 1), b.3.max(y + 1))));
            }
        }
        b
    }

    /// A small black window with nothing in it, in the corner of the screen.
    struct Stage {
        /// Kept alive so the test window's compositor objects stay valid.
        _dev: RenderDevice,
        hwnd: HWND,
        at: RectI,
        _queue: windows::System::DispatcherQueueController,
    }

    impl Stage {
        fn new() -> (Stage, IslandVisual) {
            let _queue = crate::ui_thread().unwrap();
            let dev = RenderDevice::new().unwrap();
            let at = RectI { left: 40, top: 200, right: 40 + W, bottom: 200 + H };
            let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP;
            let hwnd = unsafe { CreateWindowExW(ex, w!("Static"), w!("PixelPerch test"), WS_POPUP, at.left, at.top, W, H, None, None, None, None).unwrap() };
            let mut v = IslandVisual::new(&dev, hwnd).unwrap();
            v.resize_content(&dev, W as f32, H as f32).unwrap();
            unsafe {
                SetWindowPos(hwnd, Some(HWND_TOPMOST), at.left, at.top, W, H, SWP_SHOWWINDOW | SWP_NOACTIVATE).unwrap();
            }
            (Stage { _dev: dev, hwnd, at, _queue }, v)
        }
    }

    impl Drop for Stage {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }

    fn solid(c: Rgba) -> Theme {
        Theme { backdrop: Backdrop::Solid, tint: c, ..Theme::default() }
    }

    const RED: Rgba = Rgba(255, 0, 0, 255);

    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_highlight_is_where_it_was_put() {
        let (stage, mut v) = Stage::new();
        v.set_theme(&solid(Rgba(0, 0, 0, 255))).unwrap();
        v.set_shape(Vector2 { x: W as f32, y: H as f32 }, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
        let mut show = |r: Option<(f32, f32, f32)>, ms: u64| {
            v.set_highlight(r.map(|(x, y, side)| RectF { x, y, w: side, h: side }), 8.0, RED).unwrap();
            wait(ms);
        };
        let mut wrong = Vec::new();
        // On one button, on to the next, off it for a moment, on a third.
        for (rest, gap) in [(0, 0), (0, 30), (0, 125), (130, 0), (130, 30), (130, 125), (400, 0), (400, 125)] {
            show(Some((20.0, 4.0, 48.0)), 300);
            show(Some((100.0, 4.0, 48.0)), rest);
            show(None, gap);
            show(Some((170.0, 12.0, 34.0)), 450);
            let seen = red(stage.at);
            if seen != Some((170, 12, 204, 46)) {
                wrong.push((rest, gap, seen));
            }
            show(None, 150);
        }
        assert!(wrong.is_empty(), "(rested, gap, seen): {wrong:?}");
    }

    /// The pointer going along the dock a hundred times at each speed. Takes
    /// six minutes.
    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_highlight_follows_the_pointer_at_every_speed() {
        let (stage, mut v) = Stage::new();
        v.set_theme(&solid(Rgba(0, 0, 0, 255))).unwrap();
        v.set_shape(Vector2 { x: W as f32, y: H as f32 }, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
        // Xorshift: the same moves every time.
        let mut seed = 0x2545_F491u32;
        let mut pick = |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed % n
        };
        let mut wrong = Vec::new();
        // How long it stays on a button, or between two (ms).
        let speeds = [("fast", 0, 60, 12), ("medium", 60, 190, 6), ("slow", 250, 650, 3)];
        for (speed, least, more, steps) in speeds.iter().flat_map(|s| std::iter::repeat_n(*s, 100)) {
            let mut last = None;
            for _ in 0..2 + pick(steps) {
                last = (pick(4) > 0).then(|| {
                    let (k, side) = (pick(8) as i32, if pick(2) == 0 { 34 } else { 48 });
                    (10 + k * 50, (H - side) / 2, side)
                });
                v.set_highlight(last.map(|(x, y, s)| RectF { x: x as f32, y: y as f32, w: s as f32, h: s as f32 }), 8.0, RED).unwrap();
                wait(u64::from(least + pick(more)));
            }
            wait(500);
            let seen = red(stage.at);
            if seen != last.map(|(x, y, s)| (x, y, x + s, y + s)) {
                wrong.push((speed, last, seen));
            }
        }
        assert!(wrong.is_empty(), "(speed, wanted, seen): {wrong:?}");
    }

    /// From one part to another the highlight doesn't travel: nothing
    /// between them is ever lit, and the next is fully lit at once.
    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_highlight_jumps_from_part_to_part() {
        let (stage, mut v) = Stage::new();
        v.set_theme(&solid(Rgba(0, 0, 0, 255))).unwrap();
        v.set_shape(Vector2 { x: W as f32, y: H as f32 }, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
        const SIDE: i32 = 48;
        let part = |x: i32| Some(RectF { x: x as f32, y: 6.0, w: SIDE as f32, h: SIDE as f32 });
        // The most red in a column of the window.
        let red_in = |shot: &crate::tools::capture::Shot, x: i32| (0..H).map(|y| shot.px[((y * W + x) * 4 + 2) as usize]).max().unwrap_or(0);
        let mut wrong = Vec::new();
        for (from, to) in [(20, 300), (300, 20), (20, 150), (150, 90)] {
            v.set_highlight(part(from), 8.0, RED).unwrap();
            wait(300);
            v.set_highlight(part(to), 8.0, RED).unwrap();
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(300) {
                let ms = start.elapsed().as_millis();
                let shot = crate::tools::capture::grab(stage.at).unwrap();
                let between = from.min(to) + SIDE + 2..from.max(to) - 2;
                if let Some(x) = between.clone().find(|&x| red_in(&shot, x) > 24) {
                    wrong.push((from, to, ms, format!("lit at {x}")));
                }
                // Within three frames, at 60 Hz.
                if ms > 50 && red_in(&shot, to + SIDE / 2) < 230 {
                    wrong.push((from, to, ms, "not lit yet".into()));
                }
                wait(3);
            }
            v.set_highlight(None, 0.0, RED).unwrap();
            wait(300);
        }
        assert!(wrong.is_empty(), "(from, to, ms, what): {wrong:?}");
    }

    /// Put somewhere, then sprung on from there at once (the island opening
    /// from its slim line): it never starts from anywhere else.
    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_a_spring_starts_where_the_shape_was_put() {
        let (stage, mut v) = Stage::new();
        v.set_theme(&solid(RED)).unwrap();
        let mut wrong = Vec::new();
        for settled in [true, false] {
            v.set_shape(Vector2 { x: 60.0, y: 20.0 }, Vector2 { x: 300.0, y: 30.0 }, 0.0, None, 0.0, false).unwrap();
            wait(if settled { 300 } else { 0 });
            v.set_shape(Vector2 { x: 80.0, y: 10.0 }, Vector2 { x: 200.0, y: 40.0 }, 0.0, None, 0.0, false).unwrap();
            v.set_shape(Vector2 { x: 200.0, y: 50.0 }, Vector2 { x: 100.0, y: 5.0 }, 0.0, None, 0.0, true).unwrap();
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(400) {
                // It goes from 200 to 100, overshooting a little. Until the next
                // frame (60 Hz) the screen may still show what was there.
                let before = settled && start.elapsed() < Duration::from_millis(17);
                if let Some(seen) = red(stage.at).filter(|s| (s.0 < 85 || s.0 > 201) && !(before && s.0 == 300)) {
                    wrong.push((settled, start.elapsed().as_millis(), seen));
                }
                wait(4);
            }
            wait(600);
        }
        assert!(wrong.is_empty(), "(settled, ms, seen): {wrong:?}");
    }

    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_shape_is_where_it_was_put() {
        let (stage, mut v) = Stage::new();
        v.set_theme(&solid(RED)).unwrap();
        let mut shape = |x: f32, y: f32, w: f32, h: f32, animate: bool, ms: u64| {
            v.set_shape(Vector2 { x: w, y: h }, Vector2 { x, y }, 0.0, None, 0.0, animate).unwrap();
            wait(ms);
        };
        let mut wrong = Vec::new();
        for gap in [0, 30, 125, 300, 600] {
            shape(20.0, 4.0, 100.0, 40.0, false, 100);
            shape(120.0, 4.0, 140.0, 40.0, true, gap);
            shape(200.0, 14.0, 90.0, 36.0, false, 450);
            let seen = red(stage.at);
            if seen != Some((200, 14, 290, 50)) {
                wrong.push((gap, seen));
            }
            // To the very place a spring is heading for.
            shape(60.0, 8.0, 120.0, 30.0, true, gap);
            shape(60.0, 8.0, 120.0, 30.0, false, 450);
            let seen = red(stage.at);
            if seen != Some((60, 8, 180, 38)) {
                wrong.push((gap, seen));
            }
        }
        assert!(wrong.is_empty(), "(gap, seen): {wrong:?}");
    }

    /// The running app's island, opened by putting the pointer on it for a
    /// moment (it goes back after): it grows where it is, never first moving
    /// aside. Prints edges only.
    #[test]
    #[ignore = "moves the pointer onto the running app's island"]
    fn live_the_running_island_opens_where_it_is() {
        use windows::Win32::Foundation::{POINT, RECT};
        let hwnd = unsafe { FindWindowW(crate::window::overlay::CLASS_NAME, None) }.expect("PixelPerch is running");
        let mut r = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut r).unwrap() };
        let at = RectI { left: r.left - 40, top: r.top, right: r.right + 40, bottom: r.top + 70 };
        // The island against the wallpaper: brighter than black.
        let edges = || {
            let shot = crate::tools::capture::grab(at).unwrap();
            let w = at.width() as usize;
            let mut cols = (0..w).filter(|x| {
                (0..70usize).any(|y| {
                    let p = &shot.px[(y * w + x) * 4..][..4];
                    p[0].max(p[1]).max(p[2]) > 14
                })
            });
            let left = cols.next();
            (left, cols.last().or(left))
        };
        let mut was = POINT::default();
        unsafe { GetCursorPos(&mut was).unwrap() };
        let before = edges();
        let centre = ((r.left + r.right) / 2, r.top + 12);
        unsafe { SetCursorPos(centre.0, centre.1).unwrap() };
        let start = Instant::now();
        let mut seen = Vec::new();
        while start.elapsed() < Duration::from_millis(500) {
            seen.push((start.elapsed().as_millis(), edges()));
        }
        unsafe { SetCursorPos(was.x, was.y).unwrap() };
        println!("closed: {before:?}");
        let (Some(l0), Some(r0)) = before else { panic!("no island seen") };
        let mut jumped = Vec::new();
        for (ms, e) in &seen {
            if let (Some(l), Some(rt)) = e {
                if *rt + 6 < r0 || *l > l0 + 6 {
                    jumped.push((*ms, *l, *rt));
                }
            }
        }
        println!("frames: {}, last: {:?}, aside: {jumped:?}", seen.len(), seen.last());
        assert!(jumped.is_empty(), "moved aside: (ms, left, right) {jumped:?}");
    }

    #[test]
    #[ignore = "uses the Windows compositor"]
    fn live_shoulders_slide_and_anim_gen_work_without_error() {
        let (_stage, mut v) = Stage::new();
        v.content_from_island();
        v.set_theme(&solid(RED)).unwrap();
        // Slim -> Expanded with hanging top shoulders, then back to Slim (retracting).
        v.set_shape(Vector2 { x: 120.0, y: 6.0 }, Vector2 { x: 150.0, y: 0.0 }, 3.0, Some(Edge::Top), 0.0, false).unwrap();
        let g1 = v.anim_gen as usize;
        assert!(v.is_current_anim(g1));
        v.set_shape(Vector2 { x: 300.0, y: 50.0 }, Vector2 { x: 60.0, y: 0.0 }, 16.0, Some(Edge::Top), 12.0, true).unwrap();
        assert!(!v.is_current_anim(g1));
        let g2 = v.anim_gen as usize;
        assert!(v.is_current_anim(g2));
        wait(40);
        v.set_shape(Vector2 { x: 120.0, y: 6.0 }, Vector2 { x: 150.0, y: 0.0 }, 3.0, Some(Edge::Top), 0.0, true).unwrap();
        wait(40);
        v.settle_content().unwrap();
        // Bottom/Left edge shoulders + slide out/in + highlight dedup.
        v.set_shape(Vector2 { x: 240.0, y: 48.0 }, Vector2 { x: 90.0, y: 12.0 }, 14.0, Some(Edge::Bottom), 10.0, false).unwrap();
        v.set_shape(Vector2 { x: 48.0, y: 56.0 }, Vector2 { x: 0.0, y: 2.0 }, 14.0, Some(Edge::Left), 10.0, false).unwrap();
        v.set_highlight(Some(RectF { x: 10.0, y: 4.0, w: 32.0, h: 32.0 }), 8.0, RED).unwrap();
        v.set_highlight(Some(RectF { x: 10.0, y: 4.0, w: 32.0, h: 32.0 }), 8.0, RED).unwrap();
        v.set_highlight(None, 0.0, RED).unwrap();
        v.slide(Vector2 { x: 0.0, y: 50.0 }, 0.0, true).unwrap();
        wait(200);
        v.slide(Vector2 { x: 0.0, y: 0.0 }, 1.0, false).unwrap();
        wait(40);
    }

    /// Switching tabs: the tab row stays as it is while what is below it
    /// fades out and in again, and drawing the row anew keeps the rest.
    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_the_tab_row_stays_while_the_panel_switches() {
        use crate::ui::painter::{TextCache, draw_on, draw_part};
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory};
        const GREEN: Rgba = Rgba(0, 255, 0, 255);
        const BLUE: Rgba = Rgba(0, 0, 255, 255);
        const ROW: i32 = 20;
        let (stage, mut v) = Stage::new();
        let black = solid(Rgba(0, 0, 0, 255));
        v.set_theme(&black).unwrap();
        v.set_shape(Vector2 { x: W as f32, y: H as f32 }, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
        v.set_split(ROW as f32).unwrap();
        let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap() };
        let cache = TextCache::default();
        let band = |y: i32, h: i32| RectF { x: 0.0, y: y as f32, w: W as f32, h: h as f32 };
        draw_on(v.content_surface(), &dw, &cache, &black, 1.0, |p| {
            p.round_rect(band(0, ROW), 0.0, RED);
            p.round_rect(band(ROW, H - ROW), 0.0, GREEN);
        })
        .unwrap();
        wait(300);
        // The colours in the row and below it, by a column: (r, g, b).
        let look = |x: i32| {
            let shot = crate::tools::capture::grab(stage.at).unwrap();
            let at = |y: i32| {
                let p = &shot.px[((y * W + x) * 4) as usize..][..4];
                (p[2], p[1], p[0])
            };
            (at(ROW / 2), at(ROW + 20))
        };
        let row_at = |y: i32| {
            let shot = crate::tools::capture::grab(stage.at).unwrap();
            let p = &shot.px[((y * W + 200) * 4) as usize..][..4];
            (p[2], p[1], p[0])
        };
        // Whole, with no seam where the two parts meet.
        assert_eq!([row_at(ROW - 1), row_at(ROW)], [(255, 0, 0), (0, 255, 0)]);

        // Only the row drawn again: the rest stays.
        draw_part(v.content_surface(), RECT { left: 0, top: 0, right: W, bottom: ROW }, &dw, &cache, &black, 1.0, |p| p.round_rect(band(0, H), 0.0, BLUE)).unwrap();
        wait(150);
        assert_eq!(look(200), ((0, 0, 255), (0, 255, 0)));

        // Out: the row stays lit throughout; below, it fades, not at once.
        let watch = |v: &mut IslandVisual, ms: u64, go: &dyn Fn(&mut IslandVisual)| {
            go(v);
            let start = Instant::now();
            let mut seen = Vec::new();
            while start.elapsed() < Duration::from_millis(ms) {
                seen.push((start.elapsed().as_millis(), look(200)));
                wait(3);
            }
            seen
        };
        let seen = watch(&mut v, 250, &|v| v.panel_out(-12.0, 90).unwrap());
        assert!(seen.iter().all(|s| s.1.0 == (0, 0, 255)), "row: {seen:?}");
        assert!(seen.iter().any(|s| s.1.1.1 > 30 && s.1.1.1 < 225), "no fade seen: {seen:?}");
        assert!(seen.iter().filter(|s| s.0 > 140).all(|s| s.1.1 == (0, 0, 0)), "not gone: {seen:?}");

        // In: from nothing, aside, to whole and in place.
        let seen = watch(&mut v, 400, &|v| v.panel_in(12.0, 180).unwrap());
        assert!(seen.iter().all(|s| s.1.0 == (0, 0, 255)), "row: {seen:?}");
        assert!(seen.first().is_some_and(|s| s.1.1.1 < 128), "came in at once: {seen:?}");
        assert_eq!(look(1), ((0, 0, 255), (0, 255, 0)), "not back in place");

        // Called off halfway: back from there. And shown anew: whole at once.
        let seen = watch(&mut v, 300, &|v| {
            v.panel_out(-12.0, 90).unwrap();
            wait(40);
            v.panel_back(180).unwrap();
        });
        assert!(seen.last().is_some_and(|s| s.1.1 == (0, 255, 0)), "not back: {seen:?}");
        v.panel_out(-12.0, 90).unwrap();
        wait(200);
        v.set_content_opacity(1.0).unwrap();
        wait(60);
        assert_eq!(look(1), ((0, 0, 255), (0, 255, 0)), "not whole again");
    }

    #[test]
    fn anchor_deferral_follows_caller_intent_and_animation_flag() {
        let big = Vector2 { x: 404.0, y: 60.0 };
        let small = Vector2 { x: 254.0, y: 38.0 };
        assert!(shrinks_to(true, big, small));
        assert!(!shrinks_to(false, big, small));
        assert!(!shrinks_to(true, small, big));
        assert!(!should_defer_anchor(true, false));
        assert!(should_defer_anchor(true, true));
        assert!(!should_defer_anchor(false, true));
    }

    #[test]
    fn a_highlight_stays_with_a_growing_part_but_not_with_the_next_one() {
        let icon = RectF { x: 100.0, y: 10.0, w: 28.0, h: 28.0 };
        assert!(same_place(icon, icon));
        // The dock swelling under the pointer, one frame of it and all of it.
        assert!(same_place(icon, RectF { x: 99.0, y: 9.3, w: 29.9, h: 29.9 }));
        assert!(same_place(icon, RectF { x: 95.1, y: 5.1, w: 37.8, h: 37.8 }));
        assert!(same_place(RectF { x: 95.1, y: 5.1, w: 37.8, h: 37.8 }, icon));
        // Moved a little, as when its window grows.
        assert!(same_place(icon, RectF { y: 16.0, ..icon }));
        // The next button, right beside it or further on.
        assert!(!same_place(icon, RectF { x: 128.0, ..icon }));
        assert!(!same_place(icon, RectF { x: 136.0, ..icon }));
        // Moved more than half its width: another part.
        assert!(!same_place(icon, RectF { x: 116.0, ..icon }));
        // A preview and its close button.
        let (card, close) = (RectF { x: 0.0, y: 0.0, w: 200.0, h: 140.0 }, RectF { x: 176.0, y: 4.0, w: 20.0, h: 20.0 });
        assert!(!same_place(card, close) && !same_place(close, card));
    }

    #[test]
    #[ignore = "uses the Windows compositor"]
    fn live_set_shape_holding_controls_content_anchor() {
        let (_stage, mut v) = Stage::new();
        v.content_from_island();
        let anchor_at = |v: &IslandVisual| {
            let mut at = Vector3::default();
            let _ = v.anchor.TryGetVector3(&HSTRING::from("at"), &mut at).unwrap();
            at.x
        };
        // Popup -> Level shrink with immediate redraw (`hold_content = false`):
        // anchor moves to the Level offset at once instead of staying clipped at Popup's offset.
        v.set_shape_holding(Vector2 { x: 404.0, y: 60.0 }, Vector2 { x: 78.0, y: 0.0 }, 20.0, Some(Edge::Top), 12.0, false, false).unwrap();
        assert_eq!(anchor_at(&v), 78.0);
        v.set_shape_holding(Vector2 { x: 254.0, y: 38.0 }, Vector2 { x: 153.0, y: 0.0 }, 19.0, Some(Edge::Top), 12.0, true, false).unwrap();
        assert_eq!(anchor_at(&v), 153.0);

        // Idle -> Collapsed grow during a closing fade (`hold_content = true`):
        // anchor stays at Idle's offset while fading out, then moves on `settle_anchor`.
        v.set_shape_holding(Vector2 { x: 172.0, y: 30.0 }, Vector2 { x: 194.0, y: 0.0 }, 15.0, Some(Edge::Top), 12.0, false, false).unwrap();
        assert_eq!(anchor_at(&v), 194.0);
        v.set_shape_holding(Vector2 { x: 200.0, y: 34.0 }, Vector2 { x: 180.0, y: 0.0 }, 17.0, Some(Edge::Top), 12.0, true, true).unwrap();
        assert_eq!(anchor_at(&v), 194.0);
        v.settle_anchor().unwrap();
        assert_eq!(anchor_at(&v), 180.0);

        // Expanded -> Slim closing transition interrupted by expand (`hold_content = false`):
        // stale `content_after` is cleared and anchor moves back to Expanded's offset at once.
        v.set_shape_holding(Vector2 { x: 560.0, y: 260.0 }, Vector2 { x: 0.0, y: 0.0 }, 28.0, Some(Edge::Top), 12.0, false, false).unwrap();
        assert_eq!(anchor_at(&v), 0.0);
        v.set_shape_holding(Vector2 { x: 120.0, y: 6.0 }, Vector2 { x: 220.0, y: 0.0 }, 3.0, Some(Edge::Top), 0.0, true, true).unwrap();
        assert_eq!(anchor_at(&v), 0.0);
        v.set_shape_holding(Vector2 { x: 560.0, y: 260.0 }, Vector2 { x: 0.0, y: 0.0 }, 28.0, Some(Edge::Top), 12.0, true, false).unwrap();
        assert_eq!(anchor_at(&v), 0.0);
        assert!(v.content_after.is_none());
        v.settle_content().unwrap();
        assert_eq!(anchor_at(&v), 0.0);
    }
}
