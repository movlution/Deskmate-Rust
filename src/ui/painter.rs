//! Painter: a small drawing toolkit over Direct2D + DirectWrite.
//!
//! All coordinates are DIPs relative to the island content's top-left corner;
//! they are scaled to the monitor's DPI so text stays crisp.

use std::cell::RefCell;
use std::collections::HashMap;

use windows::Foundation::Numerics::{Matrix3x2, Vector2};
use windows::UI::Composition::CompositionDrawingSurface;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D_SIZE_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_CAP_STYLE_ROUND, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
    D2D1_ELLIPSE, D2D1_LINE_JOIN_ROUND, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES, ID2D1Bitmap1, ID2D1DeviceContext, ID2D1DeviceContext5, ID2D1SvgDocument,
    ID2D1LinearGradientBrush, ID2D1PathGeometry, ID2D1RenderTarget, ID2D1SolidColorBrush, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES, D2D1_ANTIALIAS_MODE_ALIASED,
};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::System::WinRT::Composition::ICompositionDrawingSurfaceInterop;
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{HSTRING, Interface, Result};

use crate::config::{Rgba, Theme};
use crate::i18n::Lang;
use crate::layout::RectF;

/// Drawings are this many units wide and high.
const SVG_SIDE: f32 = 24.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Default)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    pub size: f32,
    pub weight: u16,
    pub color: Rgba,
    pub align: Align,
    /// Single line with "…" when too long; otherwise wraps.
    pub ellipsis: bool,
    /// Monospaced digits (times, counters).
    pub mono: bool,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self { size: 13.0, weight: 400, color: Rgba(0xFF, 0xFF, 0xFF, 0xFF), align: Align::Left, ellipsis: true, mono: false }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
enum Family {
    Text,
    Icon,
    Mono,
}

/// Text formats are cached by (size, weight, family, align, single line,
/// language): the language's locale picks the glyphs DirectWrite falls back to.
#[derive(Default)]
pub struct TextCache {
    formats: RefCell<HashMap<(u32, u16, Family, Align, bool, Lang), IDWriteTextFormat>>,
}

fn d2d_color(c: Rgba) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: c.0 as f32 / 255.0, g: c.1 as f32 / 255.0, b: c.2 as f32 / 255.0, a: c.3 as f32 / 255.0 }
}

fn d2d_rect(r: RectF) -> D2D_RECT_F {
    D2D_RECT_F { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h }
}

pub struct Painter<'a> {
    pub ctx: ID2D1DeviceContext,
    pub theme: &'a Theme,
    dwrite: &'a IDWriteFactory,
    cache: &'a TextCache,
    brush: ID2D1SolidColorBrush,
    notch_arcade: bool,
}

/// Sets `ctx` up for DIPs at `scale`. The surface may be an atlas: `offset`
/// (pixels) is where ours starts, another place each time. The scale is in the
/// transform, not the DPI: there Direct2D rounds text to whole DIPs of the
/// atlas, and it would shake from one frame to the next.
fn place(ctx: &ID2D1DeviceContext, scale: f32, offset: POINT) {
    unsafe {
        ctx.SetDpi(96.0, 96.0);
        ctx.SetTransform(&Matrix3x2 { m11: scale, m12: 0.0, m21: 0.0, m22: scale, m31: offset.x as f32, m32: offset.y as f32 });
    }
}

/// Begins drawing on a composition surface, runs `f`, ends drawing.
/// The surface is cleared to transparent first.
pub fn draw_on<F: FnOnce(&mut Painter)>(surface: &CompositionDrawingSurface, dwrite: &IDWriteFactory, cache: &TextCache, theme: &Theme, scale: f32, f: F) -> Result<()> {
    draw(surface, None, dwrite, cache, theme, scale, f)
}

/// The same for the pixels in `part` only: the rest of the surface keeps
/// what it shows.
pub fn draw_part<F: FnOnce(&mut Painter)>(
    surface: &CompositionDrawingSurface,
    part: RECT,
    dwrite: &IDWriteFactory,
    cache: &TextCache,
    theme: &Theme,
    scale: f32,
    f: F,
) -> Result<()> {
    draw(surface, Some(part), dwrite, cache, theme, scale, f)
}

fn draw<F: FnOnce(&mut Painter)>(
    surface: &CompositionDrawingSurface,
    part: Option<RECT>,
    dwrite: &IDWriteFactory,
    cache: &TextCache,
    theme: &Theme,
    scale: f32,
    f: F,
) -> Result<()> {
    unsafe {
        let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
        let mut offset = POINT::default();
        let ctx: ID2D1DeviceContext = interop.BeginDraw(part.as_ref().map(std::ptr::from_ref), &mut offset)?;
        if let Some(r) = part {
            // `offset` is where the part begins. Clearing stays inside it:
            // around it may be another surface's pixels.
            let (x, y) = (offset.x as f32, offset.y as f32);
            let at = D2D_RECT_F { left: x, top: y, right: x + (r.right - r.left) as f32, bottom: y + (r.bottom - r.top) as f32 };
            ctx.SetDpi(96.0, 96.0);
            ctx.SetTransform(&Matrix3x2 { m11: 1.0, m22: 1.0, ..Default::default() });
            ctx.PushAxisAlignedClip(&at, D2D1_ANTIALIAS_MODE_ALIASED);
            offset = POINT { x: offset.x - r.left, y: offset.y - r.top };
        }
        place(&ctx, scale, offset);
        ctx.Clear(Some(&D2D1_COLOR_F::default()));
        let painted = ctx.CreateSolidColorBrush(&d2d_color(theme.text), None).map(|brush| {
            let mut p = Painter { ctx: ctx.clone(), theme, dwrite, cache, brush, notch_arcade: false };
            f(&mut p);
        });
        if part.is_some() {
            ctx.PopAxisAlignedClip();
        }
        // Even a failed brush allocation must finish the successful BeginDraw.
        painted.and(interop.EndDraw())
    }
}

/// Windows 11's fonts first; Windows 10 has the older ones, whose icons sit
/// at the same code points.
const TEXT_FONTS: [&str; 2] = ["Segoe UI Variable Text", "Segoe UI"];
const ICON_FONTS: [&str; 2] = ["Segoe Fluent Icons", "Segoe MDL2 Assets"];

/// The first of `names` this PC has, looked up once for each list; the last
/// when it has none (DirectWrite then falls back on its own).
fn installed(dwrite: &IDWriteFactory, names: &'static [&'static str; 2]) -> &'static str {
    static FOUND: std::sync::Mutex<Vec<(usize, &'static str)>> = std::sync::Mutex::new(Vec::new());
    let key = names.as_ptr() as usize;
    let mut found = FOUND.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, name)) = found.iter().find(|(k, _)| *k == key) {
        return name;
    }
    let mut fonts = None;
    let _ = unsafe { dwrite.GetSystemFontCollection(&mut fonts, false) };
    let has = |name: &str| {
        let (mut at, mut yes) = (0u32, windows::core::BOOL(0));
        fonts.as_ref().is_some_and(|c| unsafe { c.FindFamilyName(&HSTRING::from(name), &mut at, &mut yes) }.is_ok() && yes.as_bool())
    };
    let name = names.iter().copied().find(|n| has(n)).unwrap_or(names[names.len() - 1]);
    found.push((key, name));
    name
}

impl Painter<'_> {
    /// Explicit scope, set only by the compact Notch's draw entry points.
    /// Shared panels use the default false in detached apps and Dock flyouts.
    pub(crate) fn set_notch_arcade(&mut self, enabled: bool) { self.notch_arcade = enabled; }

    pub(crate) fn notch_arcade(&self) -> bool { self.notch_arcade }
    fn set(&self, c: Rgba) {
        unsafe { self.brush.SetColor(&d2d_color(c)) }
    }

    fn format(&self, size: f32, weight: u16, fam: Family, align: Align, single: bool) -> Option<IDWriteTextFormat> {
        let lang = crate::i18n::current();
        let key = ((size * 10.0) as u32, weight, fam, align, single, lang);
        if let Some(f) = self.cache.formats.borrow().get(&key) {
            return Some(f.clone());
        }
        let family = match fam {
            Family::Text => HSTRING::from(installed(self.dwrite, &TEXT_FONTS)),
            Family::Icon => HSTRING::from(installed(self.dwrite, &ICON_FONTS)),
            Family::Mono => HSTRING::from("Consolas"),
        };
        unsafe {
            let f = self
                .dwrite
                .CreateTextFormat(&family, None, DWRITE_FONT_WEIGHT(weight as i32), DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, &HSTRING::from(lang.locale()))
                .ok()?;
            let _ = f.SetTextAlignment(match align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            if single {
                let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
                if let Ok(sign) = self.dwrite.CreateEllipsisTrimmingSign(&f) {
                    let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
                    let _ = f.SetTrimming(&trim, &sign);
                }
            } else {
                let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
            }
            self.cache.formats.borrow_mut().insert(key, f.clone());
            Some(f)
        }
    }

    pub fn round_rect(&mut self, r: RectF, radius: f32, c: Rgba) {
        self.set(c);
        let rr = D2D1_ROUNDED_RECT { rect: d2d_rect(r), radiusX: radius, radiusY: radius };
        unsafe { self.ctx.FillRoundedRectangle(&rr, &self.brush) }
    }

    /// The outline of a rounded rectangle, `width` thick, just inside `r`.
    pub fn round_rect_stroke(&mut self, r: RectF, radius: f32, width: f32, c: Rgba) {
        self.set(c);
        let half = width / 2.0;
        let rr = D2D1_ROUNDED_RECT { rect: d2d_rect(r.inset(half)), radiusX: (radius - half).max(0.0), radiusY: (radius - half).max(0.0) };
        unsafe { self.ctx.DrawRoundedRectangle(&rr, &self.brush, width, None) }
    }

    /// A rounded rectangle lit from above: `c` at `alpha` at the top fading
    /// to clear at the bottom, as light on glass.
    pub fn sheen(&mut self, r: RectF, radius: f32, c: Rgba, alpha: u8) {
        let Some(brush) = self.gradient(c, alpha, Vector2 { x: r.x, y: r.y }, Vector2 { x: r.x, y: r.y + r.h }) else { return };
        let rr = D2D1_ROUNDED_RECT { rect: d2d_rect(r), radiusX: radius, radiusY: radius };
        unsafe { self.ctx.FillRoundedRectangle(&rr, &brush) }
    }

    /// Draws what `f` draws squashed to `k` of its height about the line
    /// at `y`, as a flap seen turning.
    pub fn squashed(&mut self, y: f32, k: f32, f: impl FnOnce(&mut Self)) {
        self.scaled(0.0, y, 1.0, k, f);
    }

    /// Draws what `f` draws scaled by (`kx`, `ky`) about (`x`, `y`).
    pub fn scaled(&mut self, x: f32, y: f32, kx: f32, ky: f32, f: impl FnOnce(&mut Self)) {
        let mut was = Matrix3x2::default();
        unsafe { self.ctx.GetTransform(&mut was) };
        let scale = Matrix3x2 { m11: kx, m12: 0.0, m21: 0.0, m22: ky, m31: x * (1.0 - kx), m32: y * (1.0 - ky) };
        unsafe { self.ctx.SetTransform(&(scale * was)) };
        f(self);
        unsafe { self.ctx.SetTransform(&was) };
    }

    /// Draws what `f` draws moved by (`dx`, `dy`).
    pub fn moved(&mut self, dx: f32, dy: f32, f: impl FnOnce(&mut Self)) {
        let mut was = Matrix3x2::default();
        unsafe { self.ctx.GetTransform(&mut was) };
        let by = Matrix3x2 { m11: 1.0, m12: 0.0, m21: 0.0, m22: 1.0, m31: dx, m32: dy };
        unsafe { self.ctx.SetTransform(&(by * was)) };
        f(self);
        unsafe { self.ctx.SetTransform(&was) };
    }

    /// Draws what `f` draws turned `degrees` clockwise about (`x`, `y`).
    pub fn rotated(&mut self, x: f32, y: f32, degrees: f32, f: impl FnOnce(&mut Self)) {
        if degrees == 0.0 {
            return f(self);
        }
        let (sin, cos) = degrees.to_radians().sin_cos();
        let mut was = Matrix3x2::default();
        unsafe { self.ctx.GetTransform(&mut was) };
        let turn = Matrix3x2 { m11: cos, m12: sin, m21: -sin, m22: cos, m31: x - x * cos + y * sin, m32: y - x * sin - y * cos };
        unsafe { self.ctx.SetTransform(&(turn * was)) };
        f(self);
        unsafe { self.ctx.SetTransform(&was) };
    }

    /// Draws `f` narrowed to `k` of its width about the line `x`, as a card
    /// turning over looks.
    pub fn squeezed(&mut self, x: f32, k: f32, f: impl FnOnce(&mut Self)) {
        if k >= 1.0 {
            return f(self);
        }
        let mut was = Matrix3x2::default();
        unsafe { self.ctx.GetTransform(&mut was) };
        let narrow = Matrix3x2 { m11: k.max(0.0), m12: 0.0, m21: 0.0, m22: 1.0, m31: x - x * k.max(0.0), m32: 0.0 };
        unsafe { self.ctx.SetTransform(&(narrow * was)) };
        f(self);
        unsafe { self.ctx.SetTransform(&was) };
    }

    /// Clips drawing to `r` until `pop_clip`.
    pub fn push_clip(&mut self, r: RectF) {
        unsafe { self.ctx.PushAxisAlignedClip(&d2d_rect(r), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) }
    }

    pub fn pop_clip(&mut self) {
        unsafe { self.ctx.PopAxisAlignedClip() }
    }

    pub fn circle(&mut self, cx: f32, cy: f32, radius: f32, c: Rgba) {
        self.set(c);
        let e = D2D1_ELLIPSE { point: Vector2 { x: cx, y: cy }, radiusX: radius, radiusY: radius };
        unsafe { self.ctx.FillEllipse(&e, &self.brush) }
    }

    pub fn text(&mut self, s: &str, r: RectF, st: &TextStyle) {
        let fam = if st.mono { Family::Mono } else { Family::Text };
        self.draw_string(s, r, st.size, st.weight, fam, st.align, st.ellipsis, st.color);
    }

    /// The width `s` takes in style `st` (DIPs), on one line.
    pub fn text_width(&self, s: &str, st: &TextStyle) -> f32 {
        if s.is_empty() {
            return 0.0;
        }
        let fam = if st.mono { Family::Mono } else { Family::Text };
        let Some(f) = self.format(st.size, st.weight, fam, Align::Left, true) else { return 0.0 };
        let wide: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            let Ok(layout) = self.dwrite.CreateTextLayout(&wide, &f, f32::MAX, st.size * 2.0) else { return 0.0 };
            let mut m = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
            match layout.GetMetrics(&mut m) {
                Ok(()) => m.widthIncludingTrailingWhitespace,
                Err(_) => 0.0,
            }
        }
    }

    /// Text of several lines, `w` wide, from the top down.
    pub fn lines(&self, s: &str, w: f32, st: &TextStyle) -> Option<IDWriteTextLayout> {
        let f = self.format(st.size, st.weight, Family::Text, Align::Left, false)?;
        let wide: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            let layout = self.dwrite.CreateTextLayout(&wide, &f, w, 0.0).ok()?;
            layout.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR).ok()?;
            Some(layout)
        }
    }

    pub fn draw_lines(&mut self, lines: &IDWriteTextLayout, x: f32, y: f32, c: Rgba) {
        self.set(c);
        unsafe { self.ctx.DrawTextLayout(Vector2 { x, y }, lines, &self.brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT) }
    }

    /// A Segoe Fluent Icons glyph centred in `r`.
    pub fn icon(&mut self, glyph: char, r: RectF, size: f32, c: Rgba) {
        let mut buf = [0u8; 4];
        self.draw_string(glyph.encode_utf8(&mut buf), r, size, 400, Family::Icon, Align::Center, true, c);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_string(&mut self, s: &str, r: RectF, size: f32, weight: u16, fam: Family, align: Align, single: bool, c: Rgba) {
        let Some(f) = self.format(size, weight, fam, align, single) else { return };
        self.set(c);
        let wide = HSTRING::from(s);
        unsafe {
            self.ctx.DrawText(&wide, &f, &d2d_rect(r), &self.brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    /// Draws an icon bitmap at its own pixel size, centred in `r` and on
    /// whole device pixels, so its pixels land 1:1 (fetch it at the size
    /// it will show; see `icons::native_icon_px`).
    pub fn crisp_image(&mut self, bmp: &ID2D1Bitmap1, r: RectF) {
        unsafe {
            let mut t = Matrix3x2::default();
            self.ctx.GetTransform(&mut t);
            let px = bmp.GetPixelSize();
            let r = r.centred_pixels(px.width, px.height, t.m11);
            let _ = self.ctx.DrawBitmap(bmp, Some(&d2d_rect(r)), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
        }
    }

    /// Rasterize reusable artwork on this device. Only use on a full
    /// surface outside of clips, before transforming individual items.
    pub(crate) fn tile(&mut self, size: (u32, u32), scale: f32, paint: impl FnOnce(&mut Self)) -> Result<ID2D1Bitmap1> {
        use windows::Win32::Graphics::Direct2D::{D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1};
        use windows::Win32::Graphics::Direct2D::Common::{D2D_SIZE_U, D2D1_PIXEL_FORMAT, D2D1_ALPHA_MODE_PREMULTIPLIED};
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED},
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            ..Default::default()
        };
        unsafe {
            let image = self.ctx.CreateBitmap(D2D_SIZE_U {width:size.0, height:size.1}, None, 0, &props)?;
            let original = self.ctx.GetTarget()?;
            let mut transform = Matrix3x2::default();
            self.ctx.GetTransform(&mut transform);
            self.ctx.SetTarget(&image);
            place(&self.ctx, scale, POINT::default());
            self.ctx.Clear(None);
            paint(self);
            self.ctx.SetTarget(&original);
            self.ctx.SetTransform(&transform);
            Ok(image)
        }
    }

    /// Scale pixel art without smoothing the printed edges.
    pub(crate) fn pixel_image(&mut self, bmp: &ID2D1Bitmap1, r: RectF) {
        use windows::Win32::Graphics::Direct2D::D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR;
        unsafe {
            let _ = self.ctx.DrawBitmap(bmp, Some(&d2d_rect(r)), 1.0, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None, None);
        }
    }

    /// Draws a bitmap scaled to exactly `r`.
    pub fn scaled_image(&mut self, bmp: &ID2D1Bitmap1, r: RectF) {
        self.scaled_image_alpha(bmp, r, 1.0);
    }

    pub(crate) fn scaled_image_alpha(&mut self, bmp: &ID2D1Bitmap1, r: RectF, opacity: f32) {
        unsafe {
            let _ = self.ctx.DrawBitmap(bmp, Some(&d2d_rect(r)), opacity.clamp(0.0, 1.0), D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
        }
    }

    /// Draws a bitmap scaled to fill `r`, with rounded corners.
    pub fn image(&mut self, bmp: &ID2D1Bitmap1, r: RectF, radius: f32) {
        unsafe {
            let size = bmp.GetSize();
            if size.width <= 0.0 || size.height <= 0.0 {
                return;
            }
            let Ok(brush) = self.ctx.CreateBitmapBrush(bmp, None, None) else { return };
            // Cover: scale evenly to fill `r`, centred, cropping the overflow.
            let s = (r.w / size.width).max(r.h / size.height);
            let (dx, dy) = ((r.w - size.width * s) / 2.0, (r.h - size.height * s) / 2.0);
            brush.SetTransform(&(Matrix3x2 { m11: s, m12: 0.0, m21: 0.0, m22: s, m31: r.x + dx, m32: r.y + dy }));
            let rr = D2D1_ROUNDED_RECT { rect: d2d_rect(r), radiusX: radius, radiusY: radius };
            self.ctx.FillRoundedRectangle(&rr, &brush);
        }
    }

    /// A path through `pts`: filled and closed, or stroked open with round
    /// caps and joins.
    fn geometry(&self, pts: &[Vector2], fill: bool) -> Option<ID2D1PathGeometry> {
        if pts.len() < 2 {
            return None;
        }
        unsafe {
            let geo = self.ctx.GetFactory().ok()?.CreatePathGeometry().ok()?;
            let sink = geo.Open().ok()?;
            let begin = if fill { D2D1_FIGURE_BEGIN_FILLED } else { D2D1_FIGURE_BEGIN_HOLLOW };
            sink.BeginFigure(pts[0], begin);
            sink.AddLines(&pts[1..]);
            sink.EndFigure(if fill { D2D1_FIGURE_END_CLOSED } else { D2D1_FIGURE_END_OPEN });
            sink.Close().ok()?;
            Some(geo)
        }
    }

    fn path(&mut self, pts: &[Vector2], fill: bool, width: f32, c: Rgba) {
        let Some(geo) = self.geometry(pts, fill) else { return };
        self.set(c);
        unsafe {
            let Ok(factory) = self.ctx.GetFactory() else { return };
            if fill {
                self.ctx.FillGeometry(&geo, &self.brush, None);
                return;
            }
            let props = D2D1_STROKE_STYLE_PROPERTIES { startCap: D2D1_CAP_STYLE_ROUND, endCap: D2D1_CAP_STYLE_ROUND, lineJoin: D2D1_LINE_JOIN_ROUND, ..Default::default() };
            let style = factory.CreateStrokeStyle(&props, None).ok();
            self.ctx.DrawGeometry(&geo, &self.brush, width, style.as_ref());
        }
    }

    pub fn fill_polygon(&mut self, pts: &[Vector2], c: Rgba) {
        self.path(pts, true, 0.0, c);
    }

    /// A round-capped line (or polyline).
    pub fn stroke(&mut self, pts: &[Vector2], width: f32, c: Rgba) {
        self.path(pts, false, width, c);
    }

    /// A smooth area chart of values in 0..=1, oldest first. The newest value
    /// sits at the right edge; `capacity` readings span the full width, so a
    /// short history fills only the right-hand part.
    pub fn area_chart(&mut self, values: &[f32], capacity: usize, r: RectF, c: Rgba) {
        const PER_SEG: usize = 4;
        if values.len() < 2 || capacity < 2 {
            return;
        }
        let curve = crate::ui::curves::smooth(values, PER_SEG);
        let step = r.w / ((capacity - 1) * PER_SEG) as f32;
        let right = r.x + r.w;
        let last = curve.len() - 1;
        let pts: Vec<Vector2> = curve.iter().enumerate().map(|(i, v)| Vector2 { x: right - (last - i) as f32 * step, y: r.y + r.h - v * r.h }).collect();
        let bottom = r.y + r.h;
        let mut area = pts.clone();
        area.push(Vector2 { x: right, y: bottom });
        area.push(Vector2 { x: pts[0].x, y: bottom });
        if let Some(fill) = self.fade_brush(r, c) {
            if let Some(geo) = self.geometry(&area, true) {
                unsafe { self.ctx.FillGeometry(&geo, &fill, None) }
            }
        }
        self.stroke(&pts, 1.6, c);
        let end = pts[last];
        self.circle(end.x, end.y, 2.4, c);
    }

    /// A line whose colour fades from `c` at `from` to clear at `to`.
    pub fn fading_stroke(&mut self, pts: &[Vector2], width: f32, c: Rgba, from: Vector2, to: Vector2) {
        if let (Some(geo), Some(brush)) = (self.geometry(pts, false), self.gradient(c, c.3, from, to)) {
            unsafe { self.ctx.DrawGeometry(&geo, &brush, width, None) }
        }
    }

    /// A vertical gradient from `c` (faint) at the top of `r` to clear.
    fn fade_brush(&self, r: RectF, c: Rgba) -> Option<ID2D1LinearGradientBrush> {
        self.gradient(c, 0x55, Vector2 { x: r.x, y: r.y }, Vector2 { x: r.x, y: r.y + r.h })
    }

    /// `c` at `alpha` by `from`, clear by `to`.
    fn gradient(&self, c: Rgba, alpha: u8, from: Vector2, to: Vector2) -> Option<ID2D1LinearGradientBrush> {
        let stop = |position: f32, a: u8| D2D1_GRADIENT_STOP { position, color: d2d_color(Rgba(c.0, c.1, c.2, a)) };
        // The render-target overload (the device context's has more knobs).
        let rt: &ID2D1RenderTarget = &self.ctx;
        unsafe {
            let stops = rt.CreateGradientStopCollection(&[stop(0.0, alpha), stop(1.0, 0x00)], D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).ok()?;
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: from, endPoint: to };
            self.ctx.CreateLinearGradientBrush(&props, None, &stops).ok()
        }
    }

    /// A soft round glow: `c` at the centre fading to clear at `radius`.
    pub fn glow(&mut self, cx: f32, cy: f32, radius: f32, c: Rgba) {
        let stop = |position: f32, a: u8| D2D1_GRADIENT_STOP { position, color: d2d_color(Rgba(c.0, c.1, c.2, a)) };
        let rt: &ID2D1RenderTarget = &self.ctx;
        unsafe {
            let Ok(stops) = rt.CreateGradientStopCollection(&[stop(0.0, c.3), stop(0.55, c.3 / 3), stop(1.0, 0)], D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) else {
                return;
            };
            let props =
                D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES { center: Vector2 { x: cx, y: cy }, gradientOriginOffset: Vector2 { x: 0.0, y: 0.0 }, radiusX: radius, radiusY: radius };
            if let Ok(b) = self.ctx.CreateRadialGradientBrush(&props, None, &stops) {
                let e = D2D1_ELLIPSE { point: Vector2 { x: cx, y: cy }, radiusX: radius, radiusY: radius };
                self.ctx.FillEllipse(&e, &b);
            }
        }
    }

    /// A drawing in SVG, 24 by 24 as icons are.
    pub fn load_svg(&self, xml: &str) -> Result<ID2D1SvgDocument> {
        unsafe {
            let data = SHCreateMemStream(Some(xml.as_bytes())).ok_or(windows::Win32::Foundation::E_OUTOFMEMORY)?;
            self.ctx.cast::<ID2D1DeviceContext5>()?.CreateSvgDocument(&data, D2D_SIZE_F { width: SVG_SIDE, height: SVG_SIDE })
        }
    }

    pub fn svg(&mut self, doc: &ID2D1SvgDocument, r: RectF) {
        let Ok(ctx) = self.ctx.cast::<ID2D1DeviceContext5>() else { return };
        unsafe {
            let mut was = Matrix3x2::default();
            ctx.GetTransform(&mut was);
            let k = r.w.min(r.h) / SVG_SIDE;
            ctx.SetTransform(&(Matrix3x2 { m11: k, m12: 0.0, m21: 0.0, m22: k, m31: r.x, m32: r.y } * was));
            ctx.DrawSvgDocument(doc);
            ctx.SetTransform(&was);
        }
    }

    /// A horizontal bar filled to `value` (0..=1).
    pub fn progress(&mut self, r: RectF, value: f32, c: Rgba) {
        let track = Rgba(c.0, c.1, c.2, c.3 / 4);
        self.round_rect(r, r.h / 2.0, track);
        let w = (r.w * value.clamp(0.0, 1.0)).max(r.h.min(r.w));
        if value > 0.0 {
            self.round_rect(RectF { w, ..r }, r.h / 2.0, c);
        }
    }

    /// A slider: progress bar plus a round thumb.
    pub fn slider(&mut self, r: RectF, value: f32, c: Rgba) {
        let bar = RectF { y: r.y + r.h / 2.0 - 2.0, h: 4.0, ..r };
        self.progress(bar, value, c);
        let x = r.x + r.w * value.clamp(0.0, 1.0);
        self.circle(x, r.y + r.h / 2.0, (r.h / 2.0).min(8.0), self.theme.text);
    }
}

/// Draws without a window, for tests; a picture of it is kept in the folder
/// NP_SHOTS names (as BGRA, "name-WxH.raw").
#[cfg(test)]
pub mod shot {
    use super::*;
    use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_SIZE_U};
    use windows::Win32::Graphics::Direct2D::{
        D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_CPU_READ, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
        D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_MAP_OPTIONS_READ, D2D1CreateFactory, ID2D1Device, ID2D1Factory1,
    };
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
    use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice};
    use windows::Win32::Graphics::DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    use windows::core::Interface;
    use crate::panels::PanelId;
    use crate::ui::hit::HitRegion;

    pub fn device() -> ID2D1Device {
        unsafe {
            let mut d3d = None;
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, Default::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut d3d), None, None).unwrap();
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
            factory.CreateDevice(&d3d.unwrap().cast::<IDXGIDevice>().unwrap()).unwrap()
        }
    }

    /// The `w` by `h` pixels `f` draws, when Windows puts the surface at `offset`.
    pub fn drawn(dev: &ID2D1Device, size: (u32, u32), scale: f32, offset: (i32, i32), back: Rgba, f: impl FnOnce(&mut Painter)) -> Vec<u8> {
        drawn_in(dev, size, scale, offset, back, &Theme::default(), f)
    }

    fn drawn_in(dev: &ID2D1Device, (w, h): (u32, u32), scale: f32, offset: (i32, i32), back: Rgba, theme: &Theme, f: impl FnOnce(&mut Painter)) -> Vec<u8> {
        unsafe {
            let ctx = dev.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE).unwrap();
            let size = D2D_SIZE_U { width: w + 64, height: h + 64 };
            let mut how = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                ..Default::default()
            };
            let target = ctx.CreateBitmap(size, None, 0, &how).unwrap();
            how.bitmapOptions = D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
            let read = ctx.CreateBitmap(size, None, 0, &how).unwrap();
            ctx.SetTarget(&target);
            ctx.BeginDraw();
            place(&ctx, scale, POINT { x: offset.0, y: offset.1 });
            ctx.Clear(Some(&d2d_color(back)));
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap();
            let cache = TextCache::default();
            let brush = ctx.CreateSolidColorBrush(&d2d_color(theme.text), None).unwrap();
            f(&mut Painter { ctx: ctx.clone(), theme, dwrite: &dwrite, cache: &cache, brush, notch_arcade: false });
            ctx.EndDraw(None, None).unwrap();
            read.CopyFromBitmap(None, &target, None).unwrap();
            let map = read.Map(D2D1_MAP_OPTIONS_READ).unwrap();
            let row = |y: u32| std::slice::from_raw_parts(map.bits.add(((y as i32 + offset.1) as u32 * map.pitch) as usize + offset.0 as usize * 4), w as usize * 4);
            let out = (0..h).flat_map(|y| row(y).iter().copied()).collect();
            read.Unmap().unwrap();
            out
        }
    }

    const SCALE: u32 = 2;

    /// Draws `w` by `h` DIP.
    pub fn take(name: &str, w: u32, h: u32, f: impl FnOnce(&mut Painter)) {
        keep(name, w, h, Rgba(0x26, 0x2A, 0x2E, 0xFF), f);
    }

    /// The same without a background: for the README's pictures, which
    /// scripts\\pictures.py puts on glass.
    pub fn clear(name: &str, w: u32, h: u32, f: impl FnOnce(&mut Painter)) {
        keep(name, w, h, Rgba(0, 0, 0, 0), f);
    }

    /// A tab in the open island. Test-only NP_WIDTH/NP_HEIGHT set its outer DIP dimensions;
    /// NP_THEME uses production paint over an opaque tint and NP_LANG selects localized labels.
    pub fn tab(id: PanelId, f: impl FnOnce(&mut Painter, RectF, &mut Vec<HitRegion>)) {
        tab_as(&format!("tab-{}", id.config_name()), id, f);
    }

    /// One of several of the same tab, for scripts/film.py.
    pub fn tab_as(name: &str, id: PanelId, f: impl FnOnce(&mut Painter, RectF, &mut Vec<HitRegion>)) {
        use crate::i18n::{Lang, current, set};
        struct Locale(Lang);
        impl Drop for Locale {
            fn drop(&mut self) {
                set(self.0);
            }
        }
        let _locale = std::env::var("NP_LANG").ok().and_then(|code| Lang::from_code(&code)).map(|lang| {
            let previous = Locale(current());
            set(lang);
            previous
        });
        let cfg = crate::config::Config::default();
        let order = crate::panels::panel_order(&cfg.panels);
        let island = &cfg.island;
        let shoulders = 2.0 * crate::layout::shoulder_dip(island, crate::layout::SizeClass::Expanded);
        let w = std::env::var("NP_WIDTH").ok().and_then(|w| w.parse().ok()).unwrap_or(island.expanded_w) - shoulders;
        let h = std::env::var("NP_HEIGHT").ok().and_then(|h| h.parse().ok()).unwrap_or(island.expanded_h);
        let draw = |p: &mut Painter| {
            let mut hits = Vec::new();
            let full = RectF { x: 0.0, y: 0.0, w, h };
            let area = crate::ui::tabs::draw_tabs(p, full, &order, id, &mut hits);
            f(p, area, &mut hits);
        };
        if let Some(theme) = std::env::var("NP_THEME").ok().and_then(|name| cfg.themes.get(&name)) {
            themed(name, w as u32, h as u32, theme, draw);
        } else {
            clear(name, w as u32, h as u32, draw);
        }
    }

    /// A made-up app's icon, `px` large: `glyph` on a colour.
    pub fn synthetic_pbgra(p: &Painter, w: u32, h: u32, pixels: &[u8]) -> ID2D1Bitmap1 {
        assert_eq!(pixels.len(), w as usize * h as usize * 4);
        let how = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            bitmapOptions: windows::Win32::Graphics::Direct2D::D2D1_BITMAP_OPTIONS_NONE,
            ..Default::default()
        };
        unsafe { p.ctx.CreateBitmap(D2D_SIZE_U { width: w, height: h }, Some(pixels.as_ptr().cast()), w * 4, &how).unwrap() }
    }

    pub fn app_icon(p: &mut Painter, px: u32, glyph: char, c: Rgba) -> ID2D1Bitmap1 {
        unsafe {
            let how = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                ..Default::default()
            };
            let icon = p.ctx.CreateBitmap(D2D_SIZE_U { width: px, height: px }, None, 0, &how).unwrap();
            let (before, mut at) = (p.ctx.GetTarget().unwrap(), Matrix3x2::default());
            p.ctx.GetTransform(&mut at);
            p.ctx.SetTarget(&icon);
            p.ctx.SetTransform(&Matrix3x2 { m11: 1.0, m22: 1.0, ..Default::default() });
            p.ctx.Clear(None);
            let all = RectF { x: 0.0, y: 0.0, w: px as f32, h: px as f32 };
            p.round_rect(all, all.w * 0.24, c);
            p.icon(glyph, all, all.w * 0.56, Rgba(0xFF, 0xFF, 0xFF, 0xFF));
            p.ctx.SetTarget(&before);
            p.ctx.SetTransform(&at);
            icon
        }
    }

    /// A made-up landscape in the evening; every `kind` looks different.
    pub fn landscape(p: &mut Painter, w: u32, h: u32, kind: usize) -> ID2D1Bitmap1 {
        // Sky above, sky below, sun, hills.
        const LOOKS: [[[f32; 3]; 4]; 6] = [
            [[38.0, 30.0, 92.0], [250.0, 140.0, 120.0], [255.0, 226.0, 170.0], [30.0, 22.0, 60.0]],
            [[20.0, 70.0, 120.0], [160.0, 220.0, 220.0], [255.0, 255.0, 235.0], [16.0, 60.0, 70.0]],
            [[10.0, 12.0, 40.0], [70.0, 50.0, 130.0], [230.0, 230.0, 255.0], [8.0, 8.0, 26.0]],
            [[230.0, 120.0, 90.0], [255.0, 214.0, 150.0], [255.0, 250.0, 220.0], [110.0, 40.0, 50.0]],
            [[90.0, 160.0, 150.0], [226.0, 240.0, 210.0], [255.0, 255.0, 255.0], [30.0, 80.0, 60.0]],
            [[150.0, 90.0, 160.0], [250.0, 190.0, 210.0], [255.0, 240.0, 240.0], [60.0, 30.0, 80.0]],
        ];
        let [top, low, sun, hill] = LOOKS[kind % LOOKS.len()];
        let mix = |a: [f32; 3], b: [f32; 3], t: f32| [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t.clamp(0.0, 1.0));
        let turn = kind as f32 * 1.7;
        let mut px = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let (u, v) = (x as f32 / h as f32, y as f32 / h as f32);
                let mut c = mix(top, low, v * 1.4);
                let d = ((u - 0.35 - 0.12 * turn.sin().abs()).powi(2) + (v - 0.42).powi(2)).sqrt();
                c = mix(c, sun, (0.13 - d) * h as f32 * 0.7);
                c = mix(c, sun, (0.5 - d).max(0.0) * 0.5);
                for row in 0..3 {
                    let r = row as f32;
                    let edge = 0.58 + 0.13 * r + 0.07 * (u * (3.0 + 1.3 * r) + turn + r * 2.0).sin() + 0.02 * (u * 11.0 + r).sin();
                    let tone = mix(low, hill, 0.45 + 0.27 * r);
                    c = mix(c, tone, (v - edge) * h as f32);
                }
                px.extend([c[2] as u8, c[1] as u8, c[0] as u8, 0xFF]);
            }
        }
        let how = D2D1_BITMAP_PROPERTIES1 { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, ..Default::default() };
        unsafe { p.ctx.CreateBitmap(D2D_SIZE_U { width: w, height: h }, Some(px.as_ptr().cast()), w * 4, &how).unwrap() }
    }

    /// Uses production paint tokens over their representative opaque backing. Not a DWM capture.
    pub fn themed(name: &str, w: u32, h: u32, theme: &Theme, f: impl FnOnce(&mut Painter)) {
        let Rgba(r, g, b, _) = theme.tint;
        let px = drawn_in(&device(), (w * SCALE, h * SCALE), SCALE as f32, (0, 0), Rgba(r, g, b, 255), theme, f);
        save(name, w, h, px);
    }

    /// Theme-accurate offscreen pixels at a specific physical/DIP scale; no desktop capture.
    pub fn themed_at(name: &str, w: u32, h: u32, scale: f32, theme: &Theme, f: impl FnOnce(&mut Painter)) -> Vec<u8> {
        let Rgba(r, g, b, _) = theme.tint;
        let (pw, ph) = ((w as f32 * scale).round() as u32, (h as f32 * scale).round() as u32);
        let px = drawn_in(&device(), (pw, ph), scale, (0, 0), Rgba(r, g, b, 255), theme, f);
        if let Some(dir) = std::env::var_os("NP_SHOTS") {
            std::fs::write(std::path::Path::new(&dir).join(format!("{name}-{pw}x{ph}.raw")), &px).unwrap();
        }
        px
    }

    fn keep(name: &str, w: u32, h: u32, back: Rgba, f: impl FnOnce(&mut Painter)) {
        let px = drawn(&device(), (w * SCALE, h * SCALE), SCALE as f32, (0, 0), back, f);
        save(name, w, h, px);
    }

    fn save(name: &str, w: u32, h: u32, px: Vec<u8>) {
        if let Some(dir) = std::env::var_os("NP_SHOTS") {
            std::fs::write(std::path::Path::new(&dir).join(format!("{name}-{}x{}.raw", w * SCALE, h * SCALE)), px).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct2D::ID2D1Device;

    const W: u32 = 700;
    const H: u32 = 40;

    fn drawn(dev: &ID2D1Device, scale: f32, offset: (i32, i32), f: &dyn Fn(&mut Painter)) -> Vec<u8> {
        shot::drawn(dev, (W, H), scale, offset, Rgba(0, 0, 0, 0), f)
    }

    #[test]
    fn text_looks_the_same_wherever_windows_puts_the_surface() {
        let dev = shot::device();
        let mut moved = Vec::new();
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            for tenth in 0..10 {
                let line = RectF { x: 16.0, y: 4.0 + tenth as f32 / 10.0, w: 300.0, h: 18.0 };
                let f = |p: &mut Painter| {
                    let st = TextStyle { size: 12.5, weight: 600, mono: true, ..TextStyle::default() };
                    p.text("0:13", line, &st);
                    p.text("-1:15:48", line, &TextStyle { align: Align::Right, ..st });
                };
                let first = drawn(&dev, scale, (0, 0), &f);
                assert!(first.iter().any(|b| *b != 0));
                for o in [(1, 1), (2, 3), (3, 2), (7, 5), (13, 11), (31, 29), (58, 61)] {
                    if drawn(&dev, scale, o, &f) != first {
                        moved.push((scale, tenth, o));
                    }
                }
            }
        }
        for scale in [1.0, 1.25, 1.5] {
            let at = |tenth: i32| {
                drawn(&dev, scale, (0, 0), &|p: &mut Painter| {
                    p.text("0:13", RectF { x: 16.0, y: 4.0 + tenth as f32 / 10.0, w: 300.0, h: 18.0 }, &TextStyle { size: 12.5, ..TextStyle::default() })
                })
            };
            let mut all: Vec<Vec<u8>> = (0..10).map(at).collect();
            all.dedup();
            // Sharp: on whole pixels, not anywhere between them.
            assert!(all.len() <= 3, "{scale}");
        }
        assert!(moved.is_empty(), "{} of 350 differ: {:?}", moved.len(), &moved[..moved.len().min(12)]);
    }
}
