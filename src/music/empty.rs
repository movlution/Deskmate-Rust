//! The Music tab while nothing plays: a record at rest, what played last,
//! and where to start something.

use crate::i18n::{tr, trf};
use windows::Foundation::Numerics::Vector2;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;

use crate::config::Rgba;
use crate::layout::RectF;
use crate::render::device::RenderDevice;
use crate::platform::shell::opens;
use crate::render::image::shell_icon;
use crate::ui::brand::{Brand, Brands};
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Painter, TextStyle};

const DISC_R: f32 = 73.0;
const LABEL_R: f32 = 27.0;
const HOLE_R: f32 = 3.5;
/// Grooves, as parts of the record's radius.
const GROOVES: [f32; 6] = [0.46, 0.55, 0.64, 0.73, 0.83, 0.93];
const VINYL: Rgba = Rgba(0x10, 0x10, 0x13, 0xF2);
/// From the record's middle to the arm beside it.
const ARM_X: f32 = DISC_R + 17.0;
const TEXT_GAP: f32 = 22.0;

const PILL_H: f32 = 32.0;
const PILL_PAD: f32 = 11.0;
const PILL_ICON: f32 = 16.0;
const PILL_GAP: f32 = 8.0;
const PILL_ALPHA: u8 = 0x1C;
const PILLS: usize = 3;
const ICON_PX: i32 = 32;
const GLYPH_APP: char = '\u{E8D6}';

/// Music apps, by the names Windows gives them.
const APPS: [(&str, &str); 4] = [
    ("Spotify", r"shell:AppsFolder\SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"),
    ("Spotify", r"shell:AppsFolder\Spotify"),
    ("Apple Music", r"shell:AppsFolder\AppleInc.AppleMusicWin_nzyj5cx40ttqa!App"),
    ("Media Player", r"shell:AppsFolder\Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"),
];
const YOUTUBE_MUSIC: &str = "https://music.youtube.com/";
const YOUTUBE: &str = "https://www.youtube.com/";
const SITES: [(&str, &str); 2] = [("YouTube Music", YOUTUBE_MUSIC), ("YouTube", YOUTUBE)];

/// Somewhere to start something.
pub struct Place {
    name: &'static str,
    pub target: &'static str,
    icon: Option<ID2D1Bitmap1>,
}

/// What to offer: one music app that is on this PC, then websites, which
/// work on every PC.
fn choose(there: impl Fn(&str) -> bool) -> Vec<(&'static str, &'static str)> {
    let app = APPS.into_iter().find(|(_, t)| there(t));
    app.into_iter().chain(SITES).take(PILLS).collect()
}

pub fn places(dev: &RenderDevice) -> Vec<Place> {
    choose(opens).into_iter().map(|(name, target)| Place { name, target, icon: if logo(target).is_some() { None } else { shell_icon(dev, target, ICON_PX).ok() } }).collect()
}

/// A website's logo; apps bring their own icon.
fn logo(target: &str) -> Option<Brand> {
    match target {
        YOUTUBE_MUSIC => Some(Brand::YouTubeMusic),
        YOUTUBE => Some(Brand::YouTube),
        _ => None,
    }
}

/// What played last, until the app is closed.
#[derive(Clone)]
pub struct Last {
    pub title: String,
    pub artist: String,
    pub art: Option<ID2D1Bitmap1>,
}

fn second_line(last: Option<&Last>) -> String {
    match last {
        Some(l) if !l.title.is_empty() && !l.artist.is_empty() => trf("Last: {} · {}", &[&l.title, &l.artist]),
        Some(l) if !l.title.is_empty() => trf("Last: {}", &[&l.title]),
        _ => tr("Whatever you start shows up here").into(),
    }
}

fn at(cx: f32, cy: f32, r: f32, turn: f32) -> Vector2 {
    let a = turn * std::f32::consts::TAU;
    Vector2 { x: cx + r * a.cos(), y: cy + r * a.sin() }
}

fn arc(cx: f32, cy: f32, r: f32, from: f32, to: f32) -> Vec<Vector2> {
    const STEPS: usize = 72;
    (0..=STEPS).map(|i| at(cx, cy, r, from + (to - from) * i as f32 / STEPS as f32)).collect()
}

/// A record, its label the last track's picture.
fn draw_record(p: &mut Painter, cx: f32, cy: f32, art: Option<&ID2D1Bitmap1>) {
    let theme = p.theme.clone();
    let light = |a: u8| Rgba(theme.text.0, theme.text.1, theme.text.2, a);
    p.circle(cx, cy, DISC_R, VINYL);
    // Light falling across it, from two sides.
    for (from, to, a) in [(0.60, 0.70, 0x10), (0.62, 0.68, 0x10), (0.10, 0.20, 0x0C), (0.12, 0.18, 0x0C)] {
        let mut wedge = arc(cx, cy, DISC_R - 1.0, from, to);
        wedge.push(Vector2 { x: cx, y: cy });
        p.fill_polygon(&wedge, light(a));
    }
    for g in GROOVES {
        p.stroke(&arc(cx, cy, DISC_R * g, 0.0, 1.0), 1.0, light(0x12));
    }
    p.stroke(&arc(cx, cy, DISC_R - 0.5, 0.0, 1.0), 1.0, light(0x2A));
    let label = RectF { x: cx - LABEL_R, y: cy - LABEL_R, w: 2.0 * LABEL_R, h: 2.0 * LABEL_R };
    match art {
        Some(bmp) => p.image(bmp, label, LABEL_R),
        None => {
            p.circle(cx, cy, LABEL_R, theme.accent);
            p.stroke(&arc(cx, cy, LABEL_R * 0.66, 0.0, 1.0), 1.0, Rgba(0, 0, 0, 0x38));
        }
    }
    p.circle(cx, cy, HOLE_R, VINYL);
}

/// The arm, put aside: the record isn't playing.
fn draw_arm(p: &mut Painter, x: f32, cy: f32) {
    let theme = p.theme.clone();
    let metal = Rgba(theme.text.0, theme.text.1, theme.text.2, 0xB0);
    let (top, bottom) = (cy - DISC_R + 12.0, cy + DISC_R - 34.0);
    p.circle(x, top, 8.0, Rgba(metal.0, metal.1, metal.2, 0x30));
    p.stroke(&[Vector2 { x, y: top }, Vector2 { x, y: bottom }, Vector2 { x: x - 5.0, y: bottom + 14.0 }], 2.5, metal);
    p.circle(x, top, 3.5, metal);
    p.stroke(&[Vector2 { x: x - 5.0, y: bottom + 14.0 }, Vector2 { x: x - 8.5, y: bottom + 24.0 }], 6.0, metal);
}

fn draw_pills(p: &mut Painter, r: RectF, places: &[Place], brands: &mut Brands, hits: &mut Vec<HitRegion>) {
    let theme = p.theme.clone();
    let st = TextStyle { size: 12.5, weight: 600, color: theme.text, ..TextStyle::default() };
    let mut x = r.x;
    for (i, place) in places.iter().enumerate() {
        let tw = p.text_width(place.name, &st).ceil() + 1.0;
        let pill = RectF { x, y: r.y, w: PILL_PAD + PILL_ICON + 7.0 + tw + PILL_PAD, h: PILL_H };
        if pill.x + pill.w > r.x + r.w {
            break;
        }
        p.round_rect(pill, PILL_H / 2.0, Rgba(theme.text.0, theme.text.1, theme.text.2, PILL_ALPHA));
        let icon = RectF { x: x + PILL_PAD, y: r.y + (PILL_H - PILL_ICON) / 2.0, w: PILL_ICON, h: PILL_ICON };
        match (&place.icon, logo(place.target)) {
            (Some(bmp), _) => p.scaled_image(bmp, icon),
            (None, Some(b)) => brands.draw(p, b, icon),
            (None, None) => p.icon(GLYPH_APP, icon, 13.0, theme.subtext),
        }
        p.text(place.name, RectF { x: icon.x + PILL_ICON + 7.0, w: tw, ..pill }, &st);
        hits.push(HitRegion { rect: pill, action: Action::Listen(i), drag: false });
        x += pill.w + PILL_GAP;
    }
}

pub fn draw(p: &mut Painter, area: RectF, last: Option<&Last>, places: &[Place], brands: &mut Brands, hits: &mut Vec<HitRegion>) {
    let theme = p.theme.clone();
    let (cx, cy) = ((area.x + 8.0 + DISC_R).round(), (area.y + area.h / 2.0).round());
    draw_record(p, cx, cy, last.and_then(|l| l.art.as_ref()));
    draw_arm(p, cx + ARM_X, cy);
    let x = cx + ARM_X + TEXT_GAP;
    let text = RectF { x, y: cy, w: area.x + area.w - x, h: 0.0 };
    let title = TextStyle { size: 20.0, weight: 700, color: theme.text, ..TextStyle::default() };
    p.text(tr("Nothing playing"), RectF { y: cy - 52.0, h: 28.0, ..text }, &title);
    let sub = TextStyle { size: 12.5, color: theme.subtext, ..TextStyle::default() };
    p.text(&second_line(last), RectF { y: cy - 23.0, h: 18.0, ..text }, &sub);
    draw_pills(p, RectF { y: cy + 13.0, h: PILL_H, ..text }, places, brands, hits);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_installed_app_then_websites() {
        let names = |there: fn(&str) -> bool| choose(there).into_iter().map(|p| p.0).collect::<Vec<_>>();
        assert_eq!(names(|_| true), ["Spotify", "YouTube Music", "YouTube"]);
        assert_eq!(names(|t| t.contains("Zune")), ["Media Player", "YouTube Music", "YouTube"]);
        assert_eq!(names(|_| false), ["YouTube Music", "YouTube"]);
    }

    #[test]
    fn says_what_played_last() {
        let last = |title: &str, artist: &str| Last { title: title.into(), artist: artist.into(), art: None };
        assert_eq!(second_line(Some(&last("Song", "Band"))), "Last: Song · Band");
        assert_eq!(second_line(Some(&last("Video", ""))), "Last: Video");
        assert_eq!(second_line(None), "Whatever you start shows up here");
    }

    #[test]
    fn every_place_can_be_clicked() {
        let places: Vec<Place> = choose(|_| true).into_iter().map(|(name, target)| Place { name, target, icon: None }).collect();
        let mut hits = Vec::new();
        crate::ui::painter::shot::take("music-empty", 528, 202, |p| draw(p, RectF { x: 0.0, y: 0.0, w: 528.0, h: 202.0 }, None, &places, &mut Brands::default(), &mut hits));
        assert_eq!(hits.iter().map(|h| h.action.clone()).collect::<Vec<_>>(), [Action::Listen(0), Action::Listen(1), Action::Listen(2)]);
    }
}
