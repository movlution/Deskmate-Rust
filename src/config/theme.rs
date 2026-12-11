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

const ACCENT: Rgba = Rgba(0x2B, 0xE4, 0xEA, 0xFF);

const WHITE: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0xFF);

const WHITE_DIM: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0x99);

const INK: Rgba = Rgba(0x1C, 0x1C, 0x1E, 0xFF);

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
        ("graphite", solid(Rgba(0x2B, 0x2B, 0x2E, 0xFF))),
        ("light", Theme { backdrop: Backdrop::Glass, tint: Rgba(0xF2, 0xF2, 0xF7, 0xB3), text: INK, subtext: INK_DIM, accent: ACCENT }),
        ("ocean", glass((0x0B, 0x25, 0x3B), Rgba(0x66, 0xCC, 0xFF, 0xFF))),
        ("forest", glass((0x0F, 0x29, 0x1C), Rgba(0x83, 0xE3, 0xA2, 0xFF))),
        ("sunset", glass((0x35, 0x18, 0x14), Rgba(0xFF, 0xA5, 0x6E, 0xFF))),
        ("rose", glass((0x34, 0x13, 0x28), Rgba(0xFF, 0x98, 0xC8, 0xFF))),
        ("violet", glass((0x22, 0x18, 0x3A), Rgba(0xBE, 0xA6, 0xFF, 0xFF))),
    ]
}
