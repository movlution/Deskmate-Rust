//! Adapted from PixelPerch (MIT), 21c976a. Deskmate retains its own contrast-aware ink and theme precedence.
//! Windows' accent colour as the island's accent (`general.windows_accent`).
//!
//! Off by default. When it is on, a theme that doesn't say which accent it
//! wants (the built-in glass and light, and your own themes without an
//! `accent` line) gets Windows' colour. A theme that does say wins.
//!
//! Windows' colour is read from `UISettings` and kept here, like the
//! wallpaper's colours: `parse` only looks at what is kept. The app updates
//! it when Windows says the colours changed.

use std::collections::BTreeSet;
use std::sync::Mutex;

use super::theme::ACCENT;
use super::{BALATRO_THEME, Config, Rgba, WALLPAPER_THEME};

/// What Windows' accent was when we last looked.
static WINDOWS: Mutex<Option<Rgba>> = Mutex::new(None);

/// Keeps `now` for every config read from now on; whether it is new.
pub fn set(now: Option<Rgba>) -> bool {
    let mut kept = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    let new = *kept != now;
    *kept = now;
    new
}

/// Windows' accent colour as it is now (`None` where this PC can't say).
pub fn read() -> Option<Rgba> {
    use windows::UI::ViewManagement::{UIColorType, UISettings};
    let c = UISettings::new().ok()?.GetColorValue(UIColorType::Accent).ok()?;
    Some(Rgba(c.R, c.G, c.B, 0xFF))
}

/// What is kept, looking once if nothing is yet.
fn kept() -> Option<Rgba> {
    let mut kept = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    if kept.is_none() {
        *kept = read();
    }
    *kept
}

/// Which themes the config file names, and which of those give an `accent`.
pub fn named_in(text: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let table: toml::Table = toml::from_str(text).unwrap_or_default();
    let Some(themes) = table.get("themes").and_then(|t| t.as_table()) else { return Default::default() };
    let all = themes.keys().cloned().collect();
    let with_accent = themes.iter().filter(|(_, t)| t.get("accent").is_some()).map(|(n, _)| n.clone()).collect();
    (all, with_accent)
}

/// Gives the themes that don't choose an accent Windows' colour, adjusted so
/// it reads on their background. For a mid-tone custom backing there may be no colour
/// that contrasts adequately with both fixed dark glyphs and the backing. The exact
/// colour is kept for fills; Deskmate's accent_ink chooses legible text separately.
pub fn apply(cfg: &mut Config, text: &str) {
    if !cfg.general.windows_accent {
        return;
    }
    let Some(windows) = kept() else { return };
    let (own, own_accent) = named_in(text);
    for (name, theme) in cfg.themes.iter_mut() {
        // The wallpaper's accent comes from the picture. A built-in theme that
        // has its own accent isn't the default cyan, so it is left alone too.
        // Balatro replaces neutral Graphite, whose accent could follow
        // Windows. Its stock matte gold is a default, not an explicit
        // override of that user's opt-in; a custom accent line still wins.
        let chooses = own_accent.contains(name) || name == WALLPAPER_THEME
            || (!own.contains(name) && name != BALATRO_THEME && theme.accent != ACCENT);
        if !chooses {
            theme.accent = readable_on(windows, theme.tint);
        }
    }
}

/// How bright a colour looks to the eye, 0 (black) to 1 (white).
fn luminance(c: Rgba) -> f32 {
    let lin = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(c.0) + 0.7152 * lin(c.1) + 0.0722 * lin(c.2)
}

/// `a` moved `t` (0 to 1) of the way to `b`.
fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let m = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Rgba(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2), 0xFF)
}

/// The least brightness an accent needs for the dark ink drawn on it (badges,
/// the update pill, a switch's knob) to read: a contrast of about 3 to 1.
const MIN_FOR_INK: f32 = 0.136;
/// The contrast words in the accent need against the island.
const TEXT_CONTRAST: f32 = 4.5;

/// `accent`, made lighter or darker until it reads on `bg` (the theme's
/// tint) and still carries dark ink: a very dark accent on dark glass, or a
/// very light one on the light theme, would vanish. The hue stays.
pub fn readable_on(accent: Rgba, bg: Rgba) -> Rgba {
    let bg_l = luminance(bg);
    let light_min = TEXT_CONTRAST * (bg_l + 0.05) - 0.05;
    let dark_max = (bg_l + 0.05) / TEXT_CONTRAST - 0.05;
    let (lo, hi) = if light_min <= 1.0 {
        (light_min.max(MIN_FOR_INK), 1.0)
    } else if dark_max >= MIN_FOR_INK {
        (MIN_FOR_INK, dark_max)
    } else {
        // No accent can simultaneously satisfy the dark badge-ink preference and
        // text-on-surface contrast here. Choose attainable surface contrast;
        // text on composited translucent surfaces still uses Theme::accent_ink.
        return super::theme::readable_ink(accent, bg);
    };
    let white = Rgba(0xFF, 0xFF, 0xFF, 0xFF);
    let black = Rgba(0, 0, 0, 0xFF);
    let l = luminance(accent);
    let (toward, ok): (Rgba, fn(f32, f32, f32) -> bool) = if l < lo {
        (white, |now, lo, _| now >= lo)
    } else if l > hi {
        (black, |now, _, hi| now <= hi)
    } else {
        return Rgba(accent.0, accent.1, accent.2, 0xFF);
    };
    let out = (1..=50).map(|i| mix(accent, toward, i as f32 / 50.0)).find(|c| ok(luminance(*c), lo, hi)).unwrap_or(toward);
    // Quantized interpolation can jump across a very narrow feasible interval.
    // Retain the chosen colour whenever it passes; otherwise reach an actual
    // contrast endpoint rather than treating a one-sided bound as sufficient.
    super::theme::readable_ink(out, bg)
}

#[cfg(test)]
mod tests {
    use super::super::theme::INK;
    use super::*;
    use crate::config::parse;

    fn contrast(a: Rgba, b: Rgba) -> f32 {
        let (x, y) = (luminance(a) + 0.05, luminance(b) + 0.05);
        x.max(y) / x.min(y)
    }

    /// The kept colour is shared by the whole test run.
    static LOCK: Mutex<()> = Mutex::new(());

    const DARK: Rgba = Rgba(0x1C, 0x1C, 0x1E, 0xB8);
    const LIGHT: Rgba = Rgba(0xF2, 0xF2, 0xF7, 0xB3);

    #[test]
    fn mid_tone_custom_fill_uses_separate_legible_text_ink() {
        let mut theme = crate::config::Theme::default();
        theme.tint = Rgba(0x78,0x78,0x78,255);
        theme.accent = readable_on(Rgba(0x62,0x68,0x72,255), theme.tint);
        assert!(crate::config::theme::contrast_ratio(theme.accent_ink(),theme.ink_surface()) >= 4.5);
    }

    #[test]
    fn medium_grey_picks_the_attainable_dark_branch_instead_of_white() {
        let bg = Rgba(0x99, 0x99, 0x99, 255);
        let out = readable_on(Rgba(0x88, 0x88, 0x88, 255), bg);
        assert!(contrast(out, bg) >= TEXT_CONTRAST && luminance(out) < luminance(bg));
        for value in 0u8..=255 {
            let bg = Rgba(value, value, value, 255);
            for accent in [Rgba(0, 0, 0, 255), Rgba(0x88, 0x88, 0x88, 255), Rgba(255, 255, 255, 255)] {
                assert!(contrast(readable_on(accent, bg), bg) >= TEXT_CONTRAST - 0.001, "grey {value} accent {accent:?}");
            }
        }
    }

    #[test]
    fn a_colour_that_already_reads_is_left_alone() {
        assert_eq!(readable_on(Rgba(0x4C, 0xC2, 0xFF, 0xFF), DARK), Rgba(0x4C, 0xC2, 0xFF, 0xFF));
    }

    #[test]
    fn a_very_dark_accent_is_lightened_on_dark_glass() {
        let navy = Rgba(0x00, 0x18, 0x40, 0xFF);
        let out = readable_on(navy, DARK);
        assert!(contrast(out, DARK) >= TEXT_CONTRAST - 0.05, "{out:?}");
        // Still bluish.
        assert!(out.2 > out.0);
    }

    #[test]
    fn a_very_light_accent_is_darkened_on_the_light_theme() {
        let yellow = Rgba(0xFF, 0xF2, 0x7A, 0xFF);
        let out = readable_on(yellow, LIGHT);
        assert!(contrast(out, LIGHT) >= TEXT_CONTRAST - 0.05, "{out:?}");
        // The dark ink drawn on the accent still reads.
        assert!(contrast(out, INK) >= 2.9, "{out:?}");
    }

    #[test]
    fn a_black_accent_gets_light_enough_for_ink_on_the_light_theme() {
        let out = readable_on(Rgba(0, 0, 0, 0xFF), LIGHT);
        assert!(contrast(out, INK) >= 2.9 && contrast(out, LIGHT) >= 4.0, "{out:?}");
    }

    #[test]
    fn every_extreme_reads_on_every_built_in_background() {
        let backgrounds = [DARK, LIGHT, Rgba(0, 0, 0, 0xFF), Rgba(0x2B, 0x2B, 0x2E, 0xFF), Rgba(0x0B, 0x25, 0x3B, 0xB8)];
        for bg in backgrounds {
            for c in [Rgba(0, 0, 0, 0xFF), Rgba(0xFF, 0xFF, 0xFF, 0xFF), Rgba(0xFF, 0xFF, 0, 0xFF), Rgba(0, 0, 0xA0, 0xFF), Rgba(0x80, 0x80, 0x80, 0xFF)] {
                let out = readable_on(c, bg);
                assert!(contrast(out, bg) >= 3.9, "{c:?} on {bg:?} gave {out:?}");
            }
        }
    }

    #[test]
    fn windows_colour_goes_to_themes_that_do_not_choose_one() {
        let _held = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let win = Rgba(0xD8, 0x3B, 0x01, 0xFF);
        set(Some(win));
        let text = "[general]\nwindows_accent = true\n[themes.mine]\ntint = \"#101010\"\n[themes.picked]\naccent = \"#112233\"\n";
        let cfg = parse(text).unwrap();
        let accent = |n: &str| cfg.themes[n].accent;
        // The ones that don't choose follow Windows (made readable on their tint).
        for n in ["glass", "light", BALATRO_THEME, "mine"] {
            assert_eq!(accent(n), readable_on(win, cfg.themes[n].tint), "{n}");
        }
        // A theme's own colour wins, in the file or built in.
        assert_eq!(accent("picked"), Rgba(0x11, 0x22, 0x33, 0xFF));
        for n in ["ocean", "forest", "sunset", "rose", "violet"] {
            assert_ne!(accent(n), readable_on(win, cfg.themes[n].tint), "{n}");
        }
        // Off, nothing changes.
        let off = parse("[themes.mine]\ntint = \"#101010\"\n").unwrap();
        assert_eq!(off.themes["mine"].accent, ACCENT);
        assert_eq!(off.themes["glass"].accent, ACCENT);
        assert_eq!(off.themes[BALATRO_THEME].accent,Rgba(0xD2,0xAB,0x6A,255));
        let legacy=parse("theme = \"graphite\"\n[general]\nwindows_accent = true").unwrap();
        assert_eq!(legacy.theme,BALATRO_THEME);
        assert_eq!(legacy.active_theme().accent,readable_on(win,legacy.active_theme().tint));
        let explicit=parse("theme = \"balatro\"\n[general]\nwindows_accent = true\n[themes.balatro]\naccent = \"#ACCABB\"").unwrap();
        assert_eq!(explicit.active_theme().accent,Rgba(0xAC,0xCA,0xBB,255));
        assert!(!explicit.notch_arcade_ace());
        // It follows a change made in Windows.
        assert!(set(Some(Rgba(0, 0x78, 0xD4, 0xFF))));
        assert!(!set(Some(Rgba(0, 0x78, 0xD4, 0xFF))));
        let cfg = parse(text).unwrap();
        assert_eq!(cfg.themes["glass"].accent, readable_on(Rgba(0, 0x78, 0xD4, 0xFF), cfg.themes["glass"].tint));
    }

    #[test]
    fn the_wallpaper_theme_keeps_the_pictures_colour() {
        let _held = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set(Some(Rgba(0xD8, 0x3B, 0x01, 0xFF)));
        let cfg = parse("[general]\nwindows_accent = true\n").unwrap();
        assert_ne!(cfg.themes[WALLPAPER_THEME].accent, readable_on(Rgba(0xD8, 0x3B, 0x01, 0xFF), cfg.themes[WALLPAPER_THEME].tint));
    }

    /// Reads this PC's accent: it must be an opaque colour.
    #[test]
    #[ignore = "asks Windows for its accent colour"]
    fn this_pc_has_an_accent() {
        let c = read().expect("Windows says its accent");
        assert_eq!(c.3, 0xFF);
    }
}
