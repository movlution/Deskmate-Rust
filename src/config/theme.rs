//! The island's colours: the built-in themes and the one taken from the
//! wallpaper.

use super::*;

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Theme {
    pub backdrop: Backdrop,
    pub tint: Rgba,
    pub text: Rgba,
    pub subtext: Rgba,
    pub accent: Rgba,
}

impl Default for Theme {
    /// A dark glass theme; user themes fill missing fields from this.
    fn default() -> Self {
        Self { backdrop: Backdrop::Glass, tint: Rgba(0x1C, 0x1C, 0x1E, 0x80), text: WHITE, subtext: WHITE_DIM, accent: ACCENT }
    }
}

/// Approved Arcade Ace palette shared by the new stock Balatro theme and
/// the already-shipped local Notch treatment of neutral Casino surfaces.
/// Only Balatro changes the selected/global base palette.
const NOTCH_NAVY: Rgba = Rgba(0x17, 0x1A, 0x29, 0xFF);
const NOTCH_CREAM: Rgba = Rgba(0xF4, 0xE8, 0xCC, 0xFF);
const NOTCH_STEEL: Rgba = Rgba(0xB0, 0xBA, 0xCB, 0xFF);
const NOTCH_GOLD: Rgba = Rgba(0xD2, 0xAB, 0x6A, 0xFF);

/// Canonical built-in key replacing the old stock Graphite slot.
pub const BALATRO_THEME: &str = "balatro";

/// Kept only for an old stock Graphite selection which cannot migrate
/// without stealing a pre-existing, explicitly custom Balatro name.
pub(super) fn legacy_graphite_theme() -> Theme {
    Theme { backdrop: Backdrop::Solid, tint: Rgba(0x2B,0x2B,0x2E,255), ..Theme::default() }
}

pub(super) fn balatro_theme() -> Theme {
    Theme { backdrop: Backdrop::Solid, tint: NOTCH_NAVY, text: NOTCH_CREAM,
        subtext: NOTCH_STEEL, accent: NOTCH_GOLD }
}

impl Theme {
    /// A colour signature for the Balatro/derived palette, **not** an opt-in.
    /// The real scope gate is Config::notch_arcade_ace; a custom theme
    /// could intentionally define the same colours.
    pub(crate) fn is_arcade_notch(&self) -> bool {
        (self.tint.0, self.tint.1, self.tint.2) == (NOTCH_NAVY.0, NOTCH_NAVY.1, NOTCH_NAVY.2)
            && self.text == NOTCH_CREAM && self.subtext == NOTCH_STEEL
    }

    pub(super) fn into_arcade_notch(mut self, keep_accent: bool) -> Self {
        self.tint = Rgba(NOTCH_NAVY.0, NOTCH_NAVY.1, NOTCH_NAVY.2, self.tint.3);
        self.text = NOTCH_CREAM;
        self.subtext = NOTCH_STEEL;
        if !keep_accent { self.accent = NOTCH_GOLD; }
        debug_assert!(self.is_arcade_notch());
        self
    }
    /// Foreground accent for small text and glyphs, not for coloured fills.
    pub(crate) fn accent_ink(&self) -> Rgba {
        readable_ink(self.accent, self.ink_surface())
    }

    /// For light glass, contrast surviving a dark underlay matters more than
    /// the nominal tint alone. Keep translucent fills unchanged.
    pub(crate) fn ink_surface(&self) -> Rgba {
        if self.backdrop == Backdrop::Glass && luminance(self.text) < luminance(self.tint) { over(self.tint, Rgba(0, 0, 0, 255)) } else { self.tint }
    }
}

fn luminance(Rgba(r, g, b, _): Rgba) -> f64 {
    let linear = |u: u8| {
        let u = f64::from(u) / 255.0;
        if u <= 0.04045 { u / 12.92 } else { ((u + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

/// Foreground colour composited on a representative opaque backing.
pub(crate) fn over(Rgba(r, g, b, a): Rgba, Rgba(br, bg, bb, _): Rgba) -> Rgba {
    let a = u16::from(a);
    let blend = |s, d| ((u16::from(s) * a + u16::from(d) * (255 - a) + 127) / 255) as u8;
    Rgba(blend(r, br), blend(g, bg), blend(b, bb), 255)
}

pub(crate) fn contrast_ratio(a: Rgba, b: Rgba) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Keep the intended hue where possible; move it toward contrasting ink
/// only for foreground use. Surfaces are representative opaque RGB tokens.
pub(crate) fn readable_ink(Rgba(r, g, b, _): Rgba, surface: Rgba) -> Rgba {
    let start = Rgba(r, g, b, 255);
    if contrast_ratio(start, surface) >= 4.5 {
        return start;
    }
    let white = Rgba(255, 255, 255, 255);
    let black = Rgba(0, 0, 0, 255);
    let end = if contrast_ratio(white, surface) > contrast_ratio(black, surface) { 255 } else { 0 };
    let mix = |c: u8, step: u16| ((u16::from(c) * (32 - step) + end * step + 16) / 32) as u8;
    (1..=32).map(|step| Rgba(mix(r, step), mix(g, step), mix(b, step), 255)).find(|&ink| contrast_ratio(ink, surface) >= 4.5).unwrap_or(Rgba(end as u8, end as u8, end as u8, 255))
}

#[cfg(test)]
mod contrast_tests {
    use super::*;

    #[test]
    fn small_semantic_inks_are_readable_on_light_and_dark_surfaces() {
        let themes = builtin_themes();
        for name in ["light", "glass", BALATRO_THEME, "black"] {
            let (_, theme) = themes.iter().find(|(key, _)| *key == name).expect("theme");
            let surface = theme.ink_surface();
            assert!(contrast_ratio(theme.accent_ink(), surface) >= 4.5, "{name}");
            assert!(contrast_ratio(theme.accent_ink(), theme.tint) >= 4.5, "{name}");
            assert!(contrast_ratio(readable_ink(Rgba(255, 184, 77, 255), surface), surface) >= 4.5, "{name}");
            let selected = over(Rgba(theme.accent.0, theme.accent.1, theme.accent.2, 0x33), surface);
            assert!(contrast_ratio(readable_ink(theme.accent, selected), selected) >= 4.5, "{name}");
        }
        let danger = Rgba(255, 69, 58, 255);
        assert!(contrast_ratio(readable_ink(WHITE, danger), danger) >= 4.5);
        assert_eq!(Theme::default().accent_ink(), ACCENT);
    }
}

pub(super) const ACCENT: Rgba = Rgba(0x2B, 0xE4, 0xEA, 0xFF);

const WHITE: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0xFF);

const WHITE_DIM: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0x99);

pub(super) const INK: Rgba = Rgba(0x1C, 0x1C, 0x1E, 0xFF);

const INK_DIM: Rgba = Rgba(0x1C, 0x1C, 0x1E, 0x99);

/// The theme whose colours come from the desktop's picture.
pub const WALLPAPER_THEME: &str = "wallpaper";

/// Those colours, once the picture has been looked at.
static FROM_WALLPAPER: Mutex<Option<Theme>> = Mutex::new(None);

/// Keeps them for every config read from now on; whether they are new.
pub fn set_wallpaper_theme(t: Theme) -> bool {
    let mut kept = FROM_WALLPAPER.lock().unwrap_or_else(|e| e.into_inner());
    let new = kept.as_ref() != Some(&t);
    *kept = Some(t);
    new
}

fn wallpaper_theme() -> Theme {
    FROM_WALLPAPER.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default()
}

/// In the order Settings shows them.
pub(super) fn builtin_themes() -> [(&'static str, Theme); 10] {
    let solid = |tint| Theme { backdrop: Backdrop::Solid, tint, ..Theme::default() };
    let glass = |(r, g, b), accent| Theme { tint: Rgba(r, g, b, 0xB8), accent, ..Theme::default() };
    [
        (WALLPAPER_THEME, wallpaper_theme()),
        ("glass", Theme::default()),
        ("black", solid(Rgba(0x00, 0x00, 0x00, 0xFF))),
        (BALATRO_THEME, balatro_theme()),
        ("light", Theme { backdrop: Backdrop::Glass, tint: Rgba(0xF2, 0xF2, 0xF7, 0xB3), text: INK, subtext: INK_DIM, accent: ACCENT }),
        ("ocean", glass((0x0B, 0x25, 0x3B), Rgba(0x66, 0xCC, 0xFF, 0xFF))),
        ("forest", glass((0x0F, 0x29, 0x1C), Rgba(0x83, 0xE3, 0xA2, 0xFF))),
        ("sunset", glass((0x35, 0x18, 0x14), Rgba(0xFF, 0xA5, 0x6E, 0xFF))),
        ("rose", glass((0x34, 0x13, 0x28), Rgba(0xFF, 0x98, 0xC8, 0xFF))),
        ("violet", glass((0x22, 0x18, 0x3A), Rgba(0xBE, 0xA6, 0xFF, 0xFF))),
    ]
}
