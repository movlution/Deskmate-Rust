//! The music panel: art, title, artist, seek bar and transport buttons, plus
//! the closed island's live activity (art + equaliser) while playing.

use crate::i18n::tr;
use std::collections::VecDeque;
use std::sync::Arc;

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::SystemInformation::GetTickCount64;

use super::lyrics::{LyricLine, TrackQuery, current_line, fetch};
use super::session::MusicService;
use super::timeline::{estimate_position, steady_position};
use super::{MediaSnapshot, MusicAction, empty};
use crate::config::Rgba;
use crate::controls::audio::Audio;
use crate::events::{AppEvent, EventSender};
use crate::layout::RectF;
use crate::log;
use crate::panels::{Ctx, Live, Panel, PanelId};
use crate::render::image::decode_art;
use crate::ui::brand::Brands;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

/// The art without lyrics, and smaller above them: the words come first.
const ART: f32 = 88.0;
const ART_SMALL: f32 = 64.0;
const ART_RADIUS: f32 = 16.0;
/// Decoded art size (px); big enough for the panel at 200 % scaling.
const ART_DECODE_PX: u32 = 192;
const GLYPH_MUSIC: char = '\u{E8D6}';

/// Redraw interval while the wave moves or a button press fades (~30 fps).
const FRAME_MS: u32 = 33;
/// How long a pressed button's glow takes to fade.
const PRESS_MS: u64 = 260;
/// Time for the seek wave to travel one wavelength.
const WAVE_PERIOD_MS: u64 = 1400;
const WAVE_LEN: f32 = 17.0;
const WAVE_AMP: f32 = 3.2;
const BUTTON_R: f32 = 22.0;

/// From the art's bottom to the seek line, without lyrics.
const SEEK_GAP: f32 = 30.0;
/// Between a time and the seek line beside it.
const TIME_GAP: f32 = 12.0;
/// The buttons' column, and their centres from its right edge.
const CONTROLS_W: f32 = 156.0;
const PREV_FROM_RIGHT: f32 = 128.0;
const PLAY_FROM_RIGHT: f32 = 74.0;
const NEXT_FROM_RIGHT: f32 = 22.0;
/// The filled play/pause circle.
const PLAY_R: f32 = 23.0;
/// Clear space between the titles and the first button.
const TEXT_GAP: f32 = 16.0;
/// The badge's bars while paused.
const EQ_REST: f32 = 0.55;
/// The art's glow while playing.
const GLOW_ALPHA: u8 = 0x48;
/// How much the art darkens while paused.
const PAUSED_SHADE: u8 = 0x5C;
/// The play buttons' centre at most this far down the controls column; the
/// volume row sits under them.
const CONTROLS_CY: f32 = 34.0;
const NO_LYRICS: &str = k!("No lyrics for this track");
const LOOKING: &str = k!("Looking for lyrics…");
/// Shown for the intro and for empty lines between verses.
const NOTE: &str = "♪";
/// From one lyric line's centre to the next.
const LYRIC_PITCH: f32 = 30.0;
/// How long the lines take to move up by one.
const LYRIC_SLIDE_MS: u64 = 300;
/// The line being sung, smaller when it doesn't fit, and at least as big as
/// its neighbours, cut with "…".
const LYRIC_BIG: f32 = 19.0;
const LYRIC_FIT: f32 = 16.0;
const LYRIC_SIDE: f32 = 14.0;
/// The accent's light behind the lyrics.
const LYRIC_GLOW: u8 = 0x22;

/// What goes where the lyrics are, while lyrics are on.
#[derive(Clone, Copy, Debug, PartialEq)]
enum LyricState {
    /// Asked LRCLIB, no answer yet.
    Looking,
    /// It has none for this track (or could not be reached).
    Missing,
    /// The line being sung; none yet during the intro.
    Lines(Option<usize>),
}

/// The lyric line `j` places from the start; -1 is the intro.
fn lyric_at(lines: &[LyricLine], j: isize) -> Option<&str> {
    match j {
        -1 => Some(NOTE),
        j if j >= 0 => lines.get(j as usize).map(|l| if l.text.trim().is_empty() { NOTE } else { l.text.as_str() }),
        _ => None,
    }
}

/// The line after `at`; the first one after the intro.
fn next_line(at: Option<usize>) -> Option<usize> {
    Some(at.map_or(0, |i| i + 1))
}

/// How far below their place the lines still are, `age_ms` after moving on
/// by one: a full line at first, easing out to nothing.
fn slide_offset(age_ms: u64) -> f32 {
    if age_ms >= LYRIC_SLIDE_MS {
        return 0.0;
    }
    let t = age_ms as f32 / LYRIC_SLIDE_MS as f32;
    LYRIC_PITCH * (1.0 - t).powi(3)
}

/// Where the parts of a playing track go.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    /// Art, titles and buttons.
    head: RectF,
    lyrics: Option<RectF>,
    /// The seek line's centre.
    seek_y: f32,
}

/// With lyrics, a short head at the top, the seek line at the bottom and
/// the words in between; without, the bigger head and the seek line centred.
fn layout(area: RectF, lyrics: bool) -> Layout {
    if lyrics {
        let head = RectF { x: area.x, y: area.y + 2.0, w: area.w, h: ART_SMALL };
        let seek_y = area.y + area.h - 12.0;
        let top = head.y + head.h + 6.0;
        let words = RectF { x: area.x, y: top, w: area.w, h: (seek_y - 16.0 - top).max(0.0) };
        return Layout { head, lyrics: Some(words), seek_y };
    }
    let block = ART + SEEK_GAP + 12.0;
    let top = (area.y + (area.h - block) / 2.0).max(area.y).round();
    Layout { head: RectF { x: area.x, y: top, w: area.w, h: ART }, lyrics: None, seek_y: top + ART + SEEK_GAP }
}

/// Under the title: who sings, where it plays and whether it is paused.
fn meta_line(artist: &str, app: &str, paused: bool) -> String {
    let mut parts: Vec<&str> = [artist, app].into_iter().filter(|s| !s.is_empty()).collect();
    if paused {
        parts.push(tr("Paused"));
    }
    parts.join("  ·  ")
}
const ON_ACCENT: Rgba = Rgba(0x10, 0x10, 0x12, 0xFF);

fn v(x: f32, y: f32) -> windows::Foundation::Numerics::Vector2 {
    windows::Foundation::Numerics::Vector2 { x, y }
}

/// A filled polygon with softly rounded corners.
fn soft(p: &mut Painter, pts: &[windows::Foundation::Numerics::Vector2], c: Rgba) {
    p.fill_polygon(pts, c);
    let mut ring = pts.to_vec();
    ring.push(pts[0]);
    p.stroke(&ring, 2.5, c);
}

fn play_glyph(p: &mut Painter, cx: f32, cy: f32, s: f32, c: Rgba) {
    soft(p, &[v(cx - s * 0.36, cy - s * 0.5), v(cx + s * 0.5, cy), v(cx - s * 0.36, cy + s * 0.5)], c);
}

fn pause_glyph(p: &mut Painter, cx: f32, cy: f32, s: f32, c: Rgba) {
    let w = s * 0.3;
    for x in [cx - s * 0.12 - w, cx + s * 0.12] {
        p.round_rect(RectF { x, y: cy - s * 0.5, w, h: s }, 2.5, c);
    }
}

/// Where the flat sides of the two skip triangles, each `w` wide, go. A
/// triangle is heavier at its flat side, so it is their weight that is centred
/// on `cx`: with their edges centred they look off in the round light.
fn skip_sides(cx: f32, w: f32, dir: f32) -> [f32; 2] {
    let first = cx - dir * w * 5.0 / 6.0;
    [first, first + dir * w]
}

/// Two triangles pointing right (`dir` = 1) or left (`dir` = -1).
fn skip_glyph(p: &mut Painter, cx: f32, cy: f32, s: f32, dir: f32, c: Rgba) {
    let w = s * 0.5;
    let h = s * 0.62;
    for x0 in skip_sides(cx, w, dir) {
        soft(p, &[v(x0, cy - h / 2.0), v(x0 + dir * w, cy), v(x0, cy + h / 2.0)], c);
    }
}

/// How often the open panel must redraw: every frame while the wave moves
/// or a press glow fades, otherwise never.
fn frame_interval(moving: bool, press_age_ms: Option<u64>) -> Option<u32> {
    let fading = press_age_ms.is_some_and(|a| a <= PRESS_MS);
    (moving || fading).then_some(FRAME_MS)
}

/// The pressed button's glow strength, 1 at the press down to nothing.
fn press_glow(age_ms: u64) -> Option<f32> {
    (age_ms < PRESS_MS).then(|| 1.0 - age_ms as f32 / PRESS_MS as f32)
}

/// Where the travelling wave is at `now_ms`, in radians.
fn visual_age(elapsed: u64, pace: f32) -> u64 { (elapsed as f64 / pace as f64) as u64 }

fn wave_phase(now_ms: u64) -> f32 {
    (now_ms % WAVE_PERIOD_MS) as f32 / WAVE_PERIOD_MS as f32 * std::f32::consts::TAU
}

/// Optimistic local change after a button press, so the panel reacts
/// before the app reports back; the next snapshot replaces it.
fn local_update(s: &mut MediaSnapshot, a: MusicAction, now: u64) {
    match a {
        MusicAction::PlayPause => {
            s.position_ms = estimate_position(s, now);
            s.updated_at_ms = now;
            s.playing = !s.playing;
        }
        MusicAction::Seek(f) => {
            s.position_ms = (f.clamp(0.0, 1.0) as f64 * s.duration_ms as f64) as u64;
            s.updated_at_ms = now;
        }
        MusicAction::Next | MusicAction::Prev => {
            s.position_ms = 0;
            s.updated_at_ms = now;
        }
    }
}

/// Where the art (as tall as `head`), the titles and the buttons go: the
/// titles end `TEXT_GAP` before the first button, however long they are.
fn row_boxes(head: RectF) -> (RectF, RectF, RectF) {
    let art = RectF { x: head.x, y: head.y, w: head.h, h: head.h };
    let ctl = RectF { x: head.x + head.w - CONTROLS_W, y: head.y, w: CONTROLS_W, h: head.h };
    let tx = art.x + art.w + 16.0;
    let first_button = ctl.x + ctl.w - PREV_FROM_RIGHT - BUTTON_R;
    (art, RectF { x: tx, y: head.y, w: first_button - TEXT_GAP - tx, h: head.h }, ctl)
}

/// The three bars on the art's badge (heights, 0.25 to 1): moving with the
/// wave's `phase` while playing, low and still while paused.
fn eq_bars(phase: Option<f32>) -> [f32; 3] {
    let Some(ph) = phase else { return [EQ_REST; 3] };
    // Whole multiples of the phase: each bar is back where it was every round.
    [(1.0, 0.0), (2.0, 1.9), (3.0, 4.1)].map(|(k, off): (f32, f32)| 0.25 + 0.75 * (0.5 + 0.5 * (ph * k + off).sin()))
}

/// Dark on a light colour, white on a dark one: what reads on `c`.
fn ink_on(c: Rgba) -> Rgba {
    let lum = 0.299 * f32::from(c.0) + 0.587 * f32::from(c.1) + 0.114 * f32::from(c.2);
    if lum >= 140.0 { ON_ACCENT } else { Rgba(0xFF, 0xFF, 0xFF, 0xFF) }
}

/// The title, and under it one quiet line: artist, app, "Paused". Both end
/// in "…" within `r`.
fn draw_titles(p: &mut Painter, r: RectF, s: &MediaSnapshot) {
    let theme = p.theme.clone();
    let mid = r.y + r.h / 2.0;
    let size = if r.h >= ART { 18.0 } else { 16.5 };
    let title = TextStyle { size, weight: 700, color: theme.text, ..TextStyle::default() };
    let name = if s.title.is_empty() { tr("Unknown title") } else { s.title.as_str() };
    p.text(name, RectF { y: mid - 25.0, h: 26.0, ..r }, &title);
    let meta = TextStyle { size: 12.5, weight: 600, color: theme.subtext, ..TextStyle::default() };
    p.text(&meta_line(&s.artist, &app_name(&s.app_id), !s.playing), RectF { y: mid + 2.0, h: 20.0, ..r }, &meta);
}

/// The lyric line `d` places from the one being sung: that one big and
/// bright (smaller when it doesn't fit `w`), the next one dimmer, the one
/// before dimmer still.
fn lyric_style(p: &Painter, text: &str, d: isize, w: f32) -> TextStyle {
    let ink = p.theme.text;
    let base = TextStyle { size: LYRIC_SIDE, weight: 600, color: ink, align: Align::Center, ..TextStyle::default() };
    let fade = |a: u8| Rgba(ink.0, ink.1, ink.2, a);
    match d {
        0 => {
            let big = TextStyle { size: LYRIC_BIG, weight: 700, ..base };
            [LYRIC_BIG, LYRIC_FIT].into_iter().map(|size| TextStyle { size, ..big }).find(|st| p.text_width(text, st) <= w).unwrap_or(TextStyle { size: LYRIC_SIDE, ..big })
        }
        1 => TextStyle { color: fade(0x8C), ..base },
        -1 => TextStyle { color: fade(0x52), ..base },
        _ => TextStyle { color: fade(0x26), ..base },
    }
}

/// The lyrics: the line being sung in the middle with its neighbours,
/// `shift` below their place while they move up; or why there are none.
fn draw_lyrics(p: &mut Painter, r: RectF, state: LyricState, lines: &[LyricLine], shift: f32) {
    let theme = p.theme.clone();
    let mid = r.y + r.h / 2.0;
    p.push_clip(r);
    match state {
        LyricState::Looking | LyricState::Missing => {
            let label = tr(if state == LyricState::Looking { LOOKING } else { NO_LYRICS });
            let st = TextStyle { size: 13.0, weight: 500, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
            p.text(label, RectF { y: mid - 10.0, h: 20.0, ..r }, &st);
        }
        LyricState::Lines(at) => {
            let c = at.map_or(-1, |i| i as isize);
            for d in -2..=2 {
                let Some(text) = lyric_at(lines, c + d) else { continue };
                let y = mid + d as f32 * LYRIC_PITCH + shift;
                let st = lyric_style(p, text, d, r.w);
                p.text(text, RectF { y: (y - LYRIC_PITCH / 2.0).round(), h: LYRIC_PITCH, ..r }, &st);
            }
        }
    }
    p.pop_clip();
}

/// Previous, play/pause (a filled circle in the accent) and next, at the
/// right of `r`.
fn draw_controls(p: &mut Painter, r: RectF, playing: bool, accent: Rgba, glow: Option<(MusicAction, f32)>, hits: &mut Vec<HitRegion>) {
    let theme = p.theme.clone();
    let c = theme.text;
    // In a short head the buttons go up to leave room for the volume row.
    let cy = r.y + ((r.h - 20.0) / 2.0).min(CONTROLS_CY);
    let right = r.x + r.w;
    let (prev, play, next) = (right - PREV_FROM_RIGHT, right - PLAY_FROM_RIGHT, right - NEXT_FROM_RIGHT);
    if let Some((a, k)) = glow {
        let x = match a {
            MusicAction::Prev => Some(prev),
            MusicAction::PlayPause => Some(play),
            MusicAction::Next => Some(next),
            MusicAction::Seek(_) => None,
        };
        if let Some(x) = x {
            let alpha = (k * 64.0) as u8;
            let grow = BUTTON_R * (0.9 + 0.35 * (1.0 - k));
            p.circle(x, cy, grow, Rgba(theme.text.0, theme.text.1, theme.text.2, alpha));
        }
    }
    skip_glyph(p, prev, cy, 18.0, -1.0, c);
    p.circle(play, cy, PLAY_R, accent);
    let ink = ink_on(accent);
    if playing {
        pause_glyph(p, play, cy, 18.0, ink);
    } else {
        play_glyph(p, play + 2.0, cy, 18.0, ink);
    }
    skip_glyph(p, next, cy, 18.0, 1.0, c);
    for (x, a) in [(prev, MusicAction::Prev), (play, MusicAction::PlayPause), (next, MusicAction::Next)] {
        let rect = RectF { x: x - BUTTON_R, y: cy - BUTTON_R, w: 2.0 * BUTTON_R, h: 2.0 * BUTTON_R };
        hits.push(HitRegion { rect, action: Action::Music(a), drag: false });
    }
}

/// The seek line: a wave for the played part (flat while paused), a pill
/// thumb, and a plain track for the rest. `r.y` is the line's centre.
fn draw_seek(p: &mut Painter, r: RectF, frac: f32, phase: Option<f32>, accent: Rgba) {
    let theme = p.theme.clone();
    let (x0, x1, y) = (r.x + 1.5, r.x + r.w - 1.5, r.y);
    let thumb = x0 + (x1 - x0) * frac.clamp(0.0, 1.0);
    if thumb - 6.0 > x0 {
        let (amp, ph) = phase.map_or((0.0, 0.0), |ph| (WAVE_AMP, ph));
        let pts = crate::ui::curves::wave_points(x0, thumb - 6.0, y, amp, WAVE_LEN, ph, 10.0);
        // Paused, the played part rests a little dimmer.
        let c = if phase.is_some() { accent } else { Rgba(accent.0, accent.1, accent.2, 0xA0) };
        p.stroke(&pts, 3.0, c);
    }
    if thumb + 6.0 < x1 {
        p.stroke(&[v(thumb + 6.0, y), v(x1, y)], 3.0, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x2E));
    }
    p.round_rect(RectF { x: thumb - 2.0, y: y - 8.0, w: 4.0, h: 16.0 }, 2.0, theme.text);
}

/// Lyrics kept for this many recent tracks.
const LYRICS_CACHE: usize = 20;

type TrackKey = (String, String);

/// What is left, counted in whole seconds: it changes together with the time
/// that has passed, not a moment later.
fn left_ms(duration: u64, shown: u64) -> u64 {
    (duration / 1000).saturating_sub(shown / 1000) * 1000
}

pub fn fmt_time(ms: u64) -> String {
    let s = ms / 1000;
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// A short name for the app behind a media session (its AppUserModelID).
pub fn app_name(app_id: &str) -> String {
    let lower = app_id.to_ascii_lowercase();
    let known = [
        ("spotify", "Spotify"),
        ("chrome", "Chrome"),
        ("msedge", "Edge"),
        ("opera", "Opera"),
        ("brave", "Brave"),
        ("vivaldi", "Vivaldi"),
        ("308046b0af4a39cb", "Firefox"),
        ("firefox", "Firefox"),
        ("zunemusic", "Media Player"),
        ("applemusic", "Apple Music"),
        ("youtube", "YouTube"),
    ];
    if let Some((_, name)) = known.iter().find(|(k, _)| lower.contains(k)) {
        return (*name).to_string();
    }
    let last = app_id.rsplit(['!', '\\', '/']).next().unwrap_or(app_id);
    let stem = last.strip_suffix(".exe").or_else(|| last.strip_suffix(".EXE")).unwrap_or(last);
    let mut c = without_hash(stem).chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c.flat_map(|ch| ch.to_lowercase())).collect(),
        None => String::new(),
    }
}

/// "Browseros.4mmqqn3eoumodq4zvqbqxr6xmi" is "Browseros": the part after the
/// dot is an id made up for the app, not a name.
fn without_hash(s: &str) -> &str {
    match s.rsplit_once('.') {
        Some((head, tail)) if !head.is_empty() && tail.len() >= 12 && tail.chars().all(|c| c.is_ascii_alphanumeric()) && tail.chars().any(|c| c.is_ascii_digit()) => head,
        _ => s,
    }
}

fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

fn has_lyric_lines(lines: &[LyricLine]) -> bool {
    lines.iter().any(|l| !l.text.trim().is_empty())
}

fn shows_live_indicator(playing: bool, lyrics_on: bool, has_lyrics: bool) -> bool {
    playing && (!lyrics_on || has_lyrics)
}

pub struct MusicPanel {
    pace: f32,
    wave_clock: (u64, u64), // wall tick, accumulated visual phase (base ms)
    svc: MusicService,
    snap: Option<MediaSnapshot>,
    art_src: Option<Arc<Vec<u8>>>,
    art: Option<ID2D1Bitmap1>,
    art_accent: Option<Rgba>,
    /// The cover a new one turns over from, and since when.
    art_turn: Option<(Option<ID2D1Bitmap1>, u64, f32)>,
    /// Seek fraction while the user drags the bar.
    drag: Option<f32>,
    lyrics_on: bool,
    /// Recent tracks' lyrics (empty = looked up, none found).
    lyrics: VecDeque<(TrackKey, Vec<LyricLine>)>,
    lyrics_pending: Option<TrackKey>,
    /// The lyric line last shown, for its track, and when the lines moved
    /// on to it by one (0: it came by a jump, no sliding).
    lyric_step: Option<(TrackKey, Option<usize>, u64, f32)>,
    /// The last button pressed and when, for its fading glow.
    pressed: Option<(MusicAction, u64, f32)>,
    /// The position last shown, for the track it belongs to.
    shown_pos: Option<(TrackKey, u64)>,
    /// Speaker volume for the volume row, and the device it was read from.
    audio: Option<Audio>,
    volume: Option<(f32, bool)>,
    volume_bar: Option<RectF>,
    over_volume: bool,
    /// For while nothing plays.
    last: Option<empty::Last>,
    places: Vec<empty::Place>,
    brands: Brands,
}

impl MusicPanel {
    pub fn new(tx: EventSender) -> Self {
        MusicPanel {
            pace: 1.0,
            wave_clock: (0, 0),
            svc: MusicService::start(tx),
            snap: None,
            art_src: None,
            art: None,
            art_accent: None,
            art_turn: None,
            drag: None,
            lyrics_on: false,
            lyrics: VecDeque::new(),
            lyrics_pending: None,
            lyric_step: None,
            pressed: None,
            shown_pos: None,
            audio: None,
            volume: None,
            volume_bar: None,
            over_volume: false,
            last: None,
            places: Vec::new(),
            brands: Brands::default(),
        }
    }

    fn set_pace_at(&mut self, pace: f32, now: u64) {
        if self.pace != pace {
            self.wave_clock = (now, self.wave_ms(now));
            self.pace = pace;
        }
    }

    fn wave_ms(&self, now: u64) -> u64 {
        (self.wave_clock.1 + visual_age(now.saturating_sub(self.wave_clock.0), self.pace)) % WAVE_PERIOD_MS
    }

    /// Re-reads the default speaker (it may have changed) and its volume.
    fn refresh_volume(&mut self) {
        self.audio = Audio::new().ok();
        self.volume = self.audio.as_ref().and_then(Audio::volume);
    }

    /// The volume row under the play buttons: a mute button and a bar.
    fn draw_volume(&mut self, p: &mut Painter, r: RectF, accent: Rgba, hits: &mut Vec<HitRegion>) {
        let Some((level, muted)) = self.volume else { return };
        let theme = p.theme.clone();
        let y = r.y + r.h - 10.0;
        let icon = RectF { x: r.x + 4.0, y: y - 10.0, w: 20.0, h: 20.0 };
        p.icon(crate::controls::tiles::volume_glyph(level, muted), icon, 12.0, theme.subtext);
        hits.push(HitRegion { rect: icon, action: Action::ToggleMute, drag: false });
        let x = icon.x + icon.w + 8.0;
        let bar = RectF { x, y: y - 6.0, w: r.x + r.w - 10.0 - x, h: 12.0 };
        p.slider(bar, level, if muted { theme.subtext } else { accent });
        // A taller grab area than the bar; x and width must match the bar.
        let grab = RectF { y: bar.y - 5.0, h: bar.h + 10.0, ..bar };
        self.volume_bar = Some(grab);
        hits.push(HitRegion { rect: grab, action: Action::VolumeBar, drag: true });
    }

    fn apply_volume(&mut self, level: f32) -> bool {
        let Some(a) = &self.audio else { return false };
        if !level.is_finite() { return false; }
        let f = level.clamp(0.0, 1.0);
        match a.set_volume(f) {
            Ok(()) => { if let Some(v) = &mut self.volume { v.0 = f; } true },
            Err(e) => { log::debug(&format!("music volume: {e}")); false },
        }
    }

    fn lines_for(&self, key: &TrackKey) -> Option<&Vec<LyricLine>> {
        self.lyrics.iter().find(|(k, _)| k == key).map(|(_, l)| l)
    }

    fn lines_for_track(&self, title: &str, artist: &str) -> Option<&[LyricLine]> {
        self.lyrics.iter().find(|(k, _)| k.0 == title && k.1 == artist).map(|(_, l)| l.as_slice())
    }

    /// Asks LRCLIB once per track, only when lyrics are turned on.
    fn maybe_fetch_lyrics(&mut self, ctx: &Ctx) {
        self.lyrics_on = ctx.cfg.music.lyrics;
        let Some(s) = &self.snap else { return };
        if !self.lyrics_on || s.title.is_empty() {
            return;
        }
        let key = (s.title.clone(), s.artist.clone());
        if self.lines_for(&key).is_some() || self.lyrics_pending.as_ref() == Some(&key) {
            return;
        }
        self.lyrics_pending = Some(key.clone());
        fetch(ctx.tx.clone(), TrackQuery { key, album: s.album.clone(), duration_ms: s.duration_ms, backup: ctx.cfg.music.lyrics_backup });
    }

    /// What the lyrics part shows at `pos_ms`; none while lyrics are off or
    /// the track was never looked up (it has no title).
    fn lyric_state(&self, key: &TrackKey, pos_ms: u64) -> Option<LyricState> {
        if !self.lyrics_on {
            return None;
        }
        match self.lines_for(key) {
            Some(l) if l.is_empty() => Some(LyricState::Missing),
            Some(l) => Some(LyricState::Lines(current_line(l, pos_ms))),
            None if self.lyrics_pending.as_ref() == Some(key) => Some(LyricState::Looking),
            None => None,
        }
    }

    /// Notes the line now shown; returns how far the lines are still below
    /// their place. Only moving on by one line slides, and only while
    /// Windows animates; a seek or a new track jumps.
    fn lyric_shift(&mut self, key: &TrackKey, at: Option<Option<usize>>, now: u64) -> f32 {
        let Some(at) = at else {
            self.lyric_step = None;
            return 0.0;
        };
        let (started, pace) = match &self.lyric_step {
            Some((k, i, t, pace)) if k == key && *i == at => (*t, *pace),
            Some((k, i, _, _)) if k == key && next_line(*i) == at => (now, self.pace),
            _ => (0, self.pace),
        };
        self.lyric_step = Some((key.clone(), at, started, pace));
        let age = visual_age(now.saturating_sub(started), pace);
        if age < LYRIC_SLIDE_MS && crate::window::motion::enabled() { slide_offset(age) } else { 0.0 }
    }

    fn accent(&self, theme_accent: Rgba) -> Rgba {
        self.art_accent.unwrap_or(theme_accent)
    }

    fn update_art(&mut self, ctx: &Ctx) {
        let src = self.snap.as_ref().and_then(|s| s.art.clone());
        let same = match (&src, &self.art_src) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        let old = self.art.take();
        self.art_accent = None;
        if let Some(bytes) = &src {
            match decode_art(ctx.dev, bytes, ART_DECODE_PX) {
                Ok(a) => {
                    self.art = Some(a.bitmap);
                    self.art_accent = a.accent;
                }
                Err(e) => log::debug(&format!("album art decode failed: {e}")),
            }
        }
        self.art_src = src;
        // Only one cover replacing another turns over, like a card.
        if old.is_some() && self.art.is_some() && crate::window::motion::enabled() {
            self.art_turn = Some((old, now_ms(), self.pace));
        }
    }

    /// The cover turning over from and how far, while it does.
    fn turning(&self) -> Option<(Option<&ID2D1Bitmap1>, f32)> {
        if !crate::window::motion::enabled() { return None; }
        let (old, at, pace) = self.art_turn.as_ref()?;
        Some((old.as_ref(), crate::ui::turn::progress(visual_age(now_ms().saturating_sub(*at), *pace))?))
    }

    /// Optimistic local update so buttons feel instant; the next snapshot
    /// from the session replaces it.
    fn apply_local(&mut self, a: MusicAction) {
        let now = now_ms();
        if !matches!(a, MusicAction::Seek(_)) {
            self.pressed = Some((a, now, self.pace));
        }
        if let Some(s) = &mut self.snap {
            local_update(s, a, now);
        }
        // A seek or track change is a real jump: don't hold the old time.
        self.shown_pos = None;
    }

    /// Album art (or a placeholder): glowing in the accent while playing,
    /// darker while paused, with a badge of bars on its corner that move
    /// with the music (`phase`).
    fn draw_art(&self, p: &mut Painter, art: RectF, accent: Rgba, phase: Option<f32>) {
        let theme = p.theme.clone();
        // Everything scales with the art, from its full size.
        let k = art.w / ART;
        let radius = ART_RADIUS * k;
        if phase.is_some() {
            p.glow(art.x + art.w / 2.0, art.y + art.h / 2.0, art.w * 0.9, Rgba(accent.0, accent.1, accent.2, GLOW_ALPHA));
        }
        let cover = |p: &mut Painter, bmp: Option<&ID2D1Bitmap1>| {
            match bmp {
                Some(bmp) => p.image(bmp, art, radius),
                _ => {
                    p.round_rect(art, radius, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x14));
                    p.icon(GLYPH_MUSIC, art, 28.0 * k, theme.subtext);
                }
            }
            if phase.is_none() {
                p.round_rect(art, radius, Rgba(0, 0, 0, PAUSED_SHADE));
            }
        };
        match self.turning() {
            Some((old, t)) => crate::ui::turn::draw(p, art, t, |p| cover(p, old), |p| cover(p, self.art.as_ref())),
            None => cover(p, self.art.as_ref()),
        }
        let (size, out) = ((30.0 * k).round(), (8.0 * k).round());
        let ring = RectF { x: art.x + art.w - size + out, y: art.y + art.h - size + out, w: size, h: size };
        p.round_rect(ring, 10.0 * k, Rgba(theme.tint.0, theme.tint.1, theme.tint.2, 0xFF));
        let badge = ring.inset(3.0);
        p.round_rect(badge, 8.0 * k, accent);
        let ink = ink_on(accent);
        let (bar_w, gap, tall) = ((2.6 * k).max(2.0), (2.4 * k).max(1.8), badge.h * if k < 1.0 { 0.66 } else { 0.56 });
        let x0 = badge.x + (badge.w - 3.0 * bar_w - 2.0 * gap) / 2.0;
        let bottom = badge.y + (badge.h + tall) / 2.0;
        for (i, h) in eq_bars(phase).into_iter().enumerate() {
            let x = x0 + i as f32 * (bar_w + gap);
            p.round_rect(RectF { x, y: bottom - tall * h, w: bar_w, h: tall * h }, bar_w / 2.0, ink);
        }
    }
}

impl Panel for MusicPanel {
    fn id(&self) -> PanelId {
        PanelId::Music
    }

    fn set_motion_pace(&mut self, pace: f32) {
        self.set_pace_at(pace, now_ms());
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        if self.snap.is_none() {
            self.places = empty::places(ctx.dev);
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.drag = None;
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        self.volume_bar = None;
        self.over_volume = false;
        let Some(s) = self.snap.clone() else { return empty::draw(p, area, self.last.as_ref(), &self.places, &mut self.brands, hits) };
        let accent = self.accent(theme.accent);
        let now = now_ms();
        let key = (s.title.clone(), s.artist.clone());
        let last = self.shown_pos.as_ref().filter(|(k, _)| *k == key).map(|(_, p)| *p);
        let pos = steady_position(last, estimate_position(&s, now), s.playing);
        self.shown_pos = Some((key.clone(), pos));
        let lyric = self.lyric_state(&key, pos);
        let at = match lyric {
            Some(LyricState::Lines(at)) => Some(at),
            _ => None,
        };
        let shift = self.lyric_shift(&key, at, now);
        let lay = layout(area, lyric.is_some());
        let motion = crate::window::motion::enabled();
        let phase = s.playing.then(|| if motion { wave_phase(self.wave_ms(now)) } else { 0.0 });
        if let Some(r) = lay.lyrics {
            // A soft light of the art's colour behind the words.
            p.glow(r.x + r.w / 2.0, r.y + r.h / 2.0, r.w * 0.45, Rgba(accent.0, accent.1, accent.2, LYRIC_GLOW));
        }
        let (art, text, ctl) = row_boxes(lay.head);
        self.draw_art(p, art, accent, phase);
        draw_titles(p, text, &s);
        let glow = self.pressed.filter(|_| motion).and_then(|(a, at, pace)| press_glow(visual_age(now.saturating_sub(at),pace)).map(|k| (a, k)));
        draw_controls(p, ctl, s.playing, accent, glow, hits);
        self.draw_volume(p, ctl, accent, hits);
        if let (Some(r), Some(state)) = (lay.lyrics, lyric) {
            let lines = self.lines_for(&key).map_or(&[][..], Vec::as_slice);
            draw_lyrics(p, r, state, lines, shift);
        }

        let duration = s.duration_ms;
        let frac = match (self.drag, duration) {
            (Some(f), _) => f,
            (None, 0) => 0.0,
            (None, d) => pos as f32 / d as f32,
        };
        // The times beside the line, as wide as the longest they get.
        let mono = TextStyle { size: 12.0, weight: 600, color: theme.subtext, mono: true, ..TextStyle::default() };
        let time_w = p.text_width(&format!("-{}", fmt_time(duration)), &mono).ceil();
        let bar = RectF { x: area.x + time_w + TIME_GAP, y: lay.seek_y, w: (area.w - 2.0 * (time_w + TIME_GAP)).max(0.0), h: 0.0 };
        draw_seek(p, bar, frac, phase, accent);
        if duration > 0 && !s.no_seek {
            hits.push(HitRegion { rect: RectF { y: bar.y - 12.0, h: 24.0, ..bar }, action: Action::Music(MusicAction::Seek(0.0)), drag: true });
        }
        let shown_ms = (frac.clamp(0.0, 1.0) as f64 * duration as f64) as u64;
        let times = RectF { x: area.x, y: lay.seek_y - 9.0, w: area.w, h: 18.0 };
        p.text(&if duration > 0 { fmt_time(shown_ms) } else if pos > 0 { fmt_time(pos) } else { "--:--".into() }, times, &mono);
        let rem = if duration > 0 { format!("-{}", fmt_time(left_ms(duration, shown_ms))) } else { "--:--".into() };
        p.text(&rem, times, &TextStyle { align: Align::Right, ..mono });
    }

    fn slider_value(&self, action: &Action) -> Option<f32> {
        match action {
            Action::VolumeBar => self.volume.map(|(value, _)| value),
            Action::Music(MusicAction::Seek(_)) => {
                let snap = self.snap.as_ref()?;
                (!snap.no_seek && snap.duration_ms > 0).then(|| self.drag.unwrap_or_else(|| estimate_position(snap, now_ms()) as f32 / snap.duration_ms as f32))
            }
            _ => None,
        }
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        match a {
            Action::Listen(i) => {
                if let Some(place) = self.places.get(*i) {
                    crate::platform::shell::open_target(place.target);
                    ctx.tx.send(AppEvent::CloseIsland);
                }
                false
            }
            Action::Music(m) => {
                self.drag = None;
                if self.snap.as_ref().is_some_and(|s| (!matches!(m, MusicAction::Seek(_)) || (!s.no_seek && s.duration_ms > 0)) && self.svc.act(s.binding, *m)) {
                    self.apply_local(*m);
                }
                true
            }
            Action::SeekPreview(f) => {
                self.drag = self.snap.as_ref().filter(|s| !s.no_seek && s.duration_ms > 0 && f.is_finite()).map(|_| f.clamp(0.0, 1.0));
                true
            }
            Action::SetVolume(f) => self.apply_volume(*f),
            Action::ToggleMute => {
                if let (Some(a), Some(v)) = (&self.audio, &mut self.volume) {
                    let m = !v.1;
                    match a.set_speaker_mute(m) {
                        Ok(()) => v.1 = m,
                        Err(e) => log::debug(&format!("music mute: {e}")),
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::Media { source, snapshot: snap } if self.svc.accepts(*source) => {
                let before = std::mem::replace(&mut self.snap, snap.clone());
                if let (Some(s), None) = (before, snap) {
                    self.last = Some(empty::Last { title: s.title, artist: s.artist, art: self.art.clone() });
                    self.places = empty::places(ctx.dev);
                }
                self.update_art(ctx);
                self.maybe_fetch_lyrics(ctx);
                self.refresh_volume();
                true
            }
            AppEvent::Volume { level, muted } => {
                self.volume = Some((*level, *muted));
                self.snap.is_some()
            }
            AppEvent::ConfigChanged => {
                let was_on = self.lyrics_on;
                let was_live = self.live().is_some();
                self.maybe_fetch_lyrics(ctx);
                was_on != self.lyrics_on || was_live != self.live().is_some()
            }
            AppEvent::Lyrics { key, lines } => {
                if self.lyrics_pending.as_ref() == Some(key) {
                    self.lyrics_pending = None;
                }
                self.lyrics.retain(|(k, _)| k != key);
                if self.lyrics.len() >= LYRICS_CACHE {
                    self.lyrics.pop_front();
                }
                self.lyrics.push_back((key.clone(), lines.clone()));
                true
            }
            _ => false,
        }
    }

    fn on_hover(&mut self, x: f32, y: f32) {
        self.over_volume = self.volume_bar.is_some_and(|r| r.contains(x, y));
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        if !self.over_volume || delta == 0 {
            return false;
        }
        let Some((cur, _)) = self.volume else { return false };
        let next = step_volume(cur, delta);
        self.apply_volume(next)
    }

    fn tick_ms(&self) -> Option<u32> {
        let now = now_ms();
        let motion = crate::window::motion::enabled();
        let sliding = motion && self.lyric_step.as_ref().is_some_and(|(_, _, t, pace)| visual_age(now.saturating_sub(*t), *pace) < LYRIC_SLIDE_MS);
        let moving = sliding || self.turning().is_some() || self.snap.as_ref().is_some_and(|s| s.playing && s.duration_ms > 0);
        let age = self.pressed.filter(|_| motion).map(|(_, at, pace)| visual_age(now.saturating_sub(at), pace));
        frame_interval(moving, age)
    }

    fn live(&self) -> Option<Live> {
        let s = self.snap.as_ref()?;
        let has_lyrics = self.lines_for_track(&s.title, &s.artist).is_some_and(has_lyric_lines);
        if !shows_live_indicator(s.playing, self.lyrics_on, has_lyrics) {
            return None;
        }
        Some(Live { art: self.art.clone(), color: self.art_accent.unwrap_or(Rgba(0xFF, 0xFF, 0xFF, 0xFF)) })
    }
}

/// One wheel detent (`120`) moves the music volume by 2% (matching `taskbar::VOLUME_PER_NOTCH`).
const VOLUME_WHEEL_STEP: f32 = 0.02;

fn step_volume(current: f32, delta: i32) -> f32 {
    (current + (delta as f32 / 120.0) * VOLUME_WHEEL_STEP).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::painter::shot;

    #[test]
    fn decorative_pace_preserves_wave_phase_and_media_clock() {
        for (pace, press_end, slide_end) in [(1.5,390,450),(1.0,260,300),(0.6,156,180)] {
            assert!(press_glow(visual_age(press_end-1, pace)).is_some());
            assert!(press_glow(visual_age(press_end+1, pace)).is_none());
            assert!(slide_offset(visual_age(slide_end-1, pace)) > 0.0);
            assert_eq!(slide_offset(visual_age(slide_end+1, pace)), 0.0);
        }
        let mut m = playing();
        let before = m.snap.clone();
        let now = now_ms();
        let phase = m.wave_ms(now);
        m.set_pace_at(1.5, now);
        assert_eq!(m.wave_ms(now), phase);
        assert_eq!(m.wave_ms(now+150), (phase+100)%WAVE_PERIOD_MS);
        assert_eq!(m.snap.as_ref().map(|s| (s.position_ms,s.updated_at_ms)), before.as_ref().map(|s| (s.position_ms,s.updated_at_ms)));
    }

    fn key() -> TrackKey {
        ("Evening over the hills".into(), "The Paper Lanterns".into())
    }

    #[test]
    fn live_indicator_requires_lyrics_when_synced_lyrics_are_enabled() {
        for (playing, lyrics_on, has_lyrics, expected) in [
            (false, false, false, false),
            (false, false, true, false),
            (false, true, false, false),
            (false, true, true, false),
            (true, false, false, true),
            (true, false, true, true),
            (true, true, false, false),
            (true, true, true, true),
        ] {
            assert_eq!(shows_live_indicator(playing, lyrics_on, has_lyrics), expected, "{playing} {lyrics_on} {has_lyrics}");
        }
        assert!(!has_lyric_lines(&[]));
        assert!(!has_lyric_lines(&[LyricLine { at_ms: 0, text: "   ".into() }]));
        assert!(has_lyric_lines(&[LyricLine { at_ms: 0, text: "la".into() }]));

        let mut m = playing();
        assert!(m.live().is_some(), "synced lyrics cached while playing");

        m.lyrics.clear();
        m.lyrics.push_back((key(), Vec::new()));
        assert!(m.live().is_none(), "empty cached lyrics keep idle view");

        m.lyrics.clear();
        m.lyrics_pending = Some(key());
        assert!(m.live().is_none(), "pending lookup keeps idle view");

        m.lyrics_pending = None;
        m.lyrics.push_back((key(), vec![LyricLine { at_ms: 0, text: "  \t ".into() }]));
        assert!(m.live().is_none(), "whitespace-only lyrics keep idle view");

        m.lyrics.clear();
        m.lyrics.push_back((("Other".into(), "Artist".into()), vec![LyricLine { at_ms: 0, text: "hi".into() }]));
        assert!(m.live().is_none(), "lyrics for another track do not count");

        m.lyrics_on = false;
        m.lyrics.clear();
        assert!(m.live().is_some(), "with synced lyrics off, media indicator still shows");

        let mut paused = playing();
        if let Some(s) = paused.snap.as_mut() {
            s.playing = false;
        }
        assert!(paused.live().is_none(), "paused track never shows live indicator");
    }

    #[test]
    fn lyrics_event_and_config_toggle_update_live_indicator() {
        let _queue = crate::ui_thread().unwrap();
        let dev = crate::render::device::RenderDevice::new().unwrap();
        let (tx, _rx) = EventSender::new(Default::default());
        let mut m = playing();
        m.lyrics.clear();
        m.lyrics_pending = Some(key());

        let mut cfg = crate::config::Config::default();
        cfg.music.lyrics = true;
        let mut ctx = Ctx { cfg: &cfg, tx: &tx, hwnd: Default::default(), dev: &dev };

        assert!(m.live().is_none());
        assert!(m.on_event(&AppEvent::Lyrics { key: key(), lines: Vec::new() }, &mut ctx));
        assert!(m.live().is_none());

        let lines = vec![LyricLine { at_ms: 1_000, text: "Hello world".into() }];
        assert!(m.on_event(&AppEvent::Lyrics { key: key(), lines }, &mut ctx));
        assert!(m.live().is_some());

        m.lyrics.clear();
        m.lyrics_pending = Some(key());
        assert!(m.live().is_none());

        let mut off_cfg = cfg.clone();
        off_cfg.music.lyrics = false;
        let mut off_ctx = Ctx { cfg: &off_cfg, tx: &tx, hwnd: Default::default(), dev: &dev };
        assert!(m.on_event(&AppEvent::ConfigChanged, &mut off_ctx));
        assert!(m.live().is_some());

        let mut on_ctx = Ctx { cfg: &cfg, tx: &tx, hwnd: Default::default(), dev: &dev };
        assert!(m.on_event(&AppEvent::ConfigChanged, &mut on_ctx));
        assert!(m.live().is_none());
    }

    #[test]
    fn the_lyrics_part_says_what_it_knows() {
        let mut m = playing();
        assert_eq!(m.lyric_state(&key(), 85_000), Some(LyricState::Lines(Some(1))));
        assert_eq!(m.lyric_state(&key(), 1_000), Some(LyricState::Lines(None)));
        let other: TrackKey = ("Another".into(), String::new());
        assert_eq!(m.lyric_state(&other, 0), None);
        m.lyrics_pending = Some(other.clone());
        assert_eq!(m.lyric_state(&other, 0), Some(LyricState::Looking));
        m.lyrics.push_back((other.clone(), Vec::new()));
        assert_eq!(m.lyric_state(&other, 0), Some(LyricState::Missing));
        m.lyrics_on = false;
        assert_eq!(m.lyric_state(&key(), 85_000), None);
    }

    #[test]
    fn the_intro_and_empty_lines_show_a_note() {
        let lines = vec![LyricLine { at_ms: 0, text: "  ".into() }, LyricLine { at_ms: 9, text: "la".into() }];
        assert_eq!((lyric_at(&lines, -1), lyric_at(&lines, 0), lyric_at(&lines, 1)), (Some(NOTE), Some(NOTE), Some("la")));
        assert_eq!((lyric_at(&lines, -2), lyric_at(&lines, 2)), (None, None));
    }

    #[test]
    fn lines_slide_up_only_when_moving_on_by_one() {
        let mut m = playing();
        assert_eq!(m.lyric_shift(&key(), Some(Some(3)), 10_000), 0.0);
        // The next line: it starts a line low and settles.
        m.lyric_shift(&key(), Some(Some(4)), 20_000);
        assert_eq!(m.lyric_step.as_ref().map(|s| s.2), Some(20_000));
        // A seek further on jumps.
        m.lyric_shift(&key(), Some(Some(9)), 21_000);
        assert_eq!(m.lyric_step.as_ref().map(|s| s.2), Some(0));
        // So does another track, even at its next line.
        m.lyric_shift(&("x".into(), "y".into()), Some(Some(10)), 22_000);
        assert_eq!(m.lyric_step.as_ref().map(|s| s.2), Some(0));
        assert_eq!(slide_offset(0), LYRIC_PITCH);
        assert!(slide_offset(LYRIC_SLIDE_MS / 2) < LYRIC_PITCH / 2.0);
        assert_eq!(slide_offset(LYRIC_SLIDE_MS), 0.0);
    }

    #[test]
    fn the_lyrics_fit_between_the_head_and_the_seek_line() {
        for w in [464.0, 504.0, 760.0] {
            let area = RectF { x: 16.0, y: 46.0, w, h: 202.0 };
            let l = layout(area, true);
            let words = l.lyrics.unwrap();
            assert!(words.y >= l.head.y + l.head.h && words.y + words.h + 8.0 <= l.seek_y, "{w}");
            // The line being sung and both neighbours.
            assert!(words.h >= 2.0 * LYRIC_PITCH + 20.0, "{w}");
            assert!(l.seek_y + 9.0 <= area.y + area.h);
            let plain = layout(area, false);
            assert!(plain.lyrics.is_none() && plain.head.h == ART && plain.seek_y + 9.0 <= area.y + area.h);
        }
    }

    #[test]
    fn the_line_under_the_title_leaves_out_what_is_missing() {
        assert_eq!(meta_line("Band", "Spotify", false), "Band  ·  Spotify");
        assert_eq!(meta_line("", "Chrome", true), "Chrome  ·  Paused");
        assert_eq!(meta_line("", "", false), "");
    }

    #[test]
    fn redraws_fast_only_while_playing_or_a_press_fades() {
        assert_eq!(frame_interval(true, None), Some(FRAME_MS));
        assert_eq!(frame_interval(false, None), None);
        assert_eq!(frame_interval(false, Some(50)), Some(FRAME_MS));
        assert_eq!(frame_interval(false, Some(PRESS_MS + 1)), None);
    }

    #[test]
    fn press_glow_fades_out() {
        assert_eq!(press_glow(0), Some(1.0));
        let mid = press_glow(PRESS_MS / 2).unwrap();
        assert!(mid > 0.0 && mid < 1.0);
        assert_eq!(press_glow(PRESS_MS), None);
    }

    #[test]
    fn wave_phase_advances_with_time() {
        assert!(wave_phase(100) != wave_phase(400));
        assert!((0.0..std::f32::consts::TAU).contains(&wave_phase(123_456)));
    }

    #[test]
    fn skipping_restarts_the_bar_at_once() {
        for a in [MusicAction::Next, MusicAction::Prev] {
            let mut s = MediaSnapshot { playing: true, position_ms: 90_000, duration_ms: 200_000, updated_at_ms: 1_000, rate: 1.0, ..Default::default() };
            local_update(&mut s, a, 5_000);
            assert_eq!(estimate_position(&s, 5_000), 0);
        }
    }

    #[test]
    fn time_formats_as_minutes_and_hours() {
        // Both change at the same moment.
        assert_eq!((left_ms(10_700, 2_999), left_ms(10_700, 3_000), left_ms(0, 5)), (8_000, 7_000, 0));
        assert_eq!(fmt_time(0), "0:00");
        assert_eq!(fmt_time(187_400), "3:07");
        assert_eq!(fmt_time(3_725_000), "1:02:05");
    }

    #[test]
    fn app_names_are_friendly() {
        assert_eq!(app_name("Spotify.exe"), "Spotify");
        assert_eq!(app_name("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"), "Spotify");
        assert_eq!(app_name("Chrome"), "Chrome");
        assert_eq!(app_name("Opera.exe"), "Opera");
        assert_eq!(app_name("MSEdge"), "Edge");
        assert_eq!(app_name("308046B0AF4A39CB"), "Firefox");
        assert_eq!(app_name("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"), "Media Player");
        assert_eq!(app_name("vlc.exe"), "Vlc");
        assert_eq!(app_name("Browseros.4mmqqn3eoumodq4zvqbqxr6xmi"), "Browseros");
        assert_eq!(app_name("Some.Player"), "Some.player");
    }

    #[test]
    fn wheel_volume_uses_fractional_notches_and_stops_at_endpoints() {
        assert!((step_volume(0.5, 60)-0.51).abs() < 0.001);
        assert_eq!(step_volume(0.0,-120),0.0);
        assert_eq!(step_volume(1.0,120),1.0);
    }

    #[test]
    fn a_player_that_cant_seek_has_no_bar_to_drag() {
        let seek_bars = |no_seek: bool| {
            let mut m = playing();
            if let Some(s) = m.snap.as_mut() {
                s.no_seek = no_seek;
            }
            assert_eq!(m.slider_value(&Action::Music(MusicAction::Seek(0.0))).is_some(), !no_seek);
            let mut n = 0;
            shot::tab(PanelId::Music, |p, area, hits| {
                m.draw(p, area, hits);
                n = hits.iter().filter(|h| matches!(h.action, Action::Music(MusicAction::Seek(_)))).count();
            });
            n
        };
        assert_eq!(seek_bars(false), 1, "a player that seeks: the bar can be dragged");
        assert_eq!(seek_bars(true), 0, "one that can't (#244): the bar only shows where it is");
    }

    fn playing() -> MusicPanel {
        let (tx, _rx) = EventSender::new(Default::default());
        let mut m = MusicPanel::new(tx);
        m.snap = Some(MediaSnapshot {
            binding: 0,
            app_id: String::new(),
            title: "Evening over the hills".into(),
            artist: "The Paper Lanterns".into(),
            album: "Slow Roads".into(),
            playing: true,
            position_ms: 83_000,
            duration_ms: 214_000,
            updated_at_ms: now_ms(),
            rate: 1.0,
            art: None,
            no_seek: false,
        });
        m.art_accent = Some(Rgba(0xFF, 0xA8, 0x8C, 0xFF));
        m.volume = Some((0.62, false));
        m.lyrics_on = true;
        let line = |at_ms, text: &str| LyricLine { at_ms, text: text.into() };
        m.lyrics.push_back((
            ("Evening over the hills".into(), "The Paper Lanterns".into()),
            vec![
                line(70_000, "Down the road the river bends"),
                line(80_000, "And the lights come on below"),
                line(88_000, "One by one by one"),
                line(95_000, "Till the valley is aglow"),
            ],
        ));
        m
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_music() {
        let mut m = playing();
        shot::tab(PanelId::Music, |p, area, hits| {
            m.art = Some(shot::landscape(p, 320, 320, 0));
            m.draw(p, area, hits);
        });
    }

    #[test]
    fn the_title_ends_well_before_the_buttons_at_any_width() {
        for w in [464.0, 504.0, 640.0, 760.0] {
            for h in [ART_SMALL, ART] {
                let head = RectF { x: 16.0, y: 60.0, w, h };
                let (art, text, ctl) = row_boxes(head);
                let first_button = ctl.x + ctl.w - PREV_FROM_RIGHT - BUTTON_R;
                assert!(text.x + text.w + TEXT_GAP <= first_button, "{w}");
                assert!(text.x >= art.x + art.w + 16.0 && ctl.x + ctl.w <= head.x + head.w, "{w}");
                assert!(text.w >= 120.0, "{w}");
            }
        }
    }

    #[test]
    fn the_play_button_icon_reads_on_light_and_dark_colours() {
        assert_eq!(ink_on(Rgba(0xFF, 0xA8, 0x8C, 0xFF)), ON_ACCENT);
        assert_eq!(ink_on(Rgba(0x2B, 0xE4, 0xEA, 0xFF)), ON_ACCENT);
        assert_eq!(ink_on(Rgba(0x5A, 0x2D, 0x82, 0xFF)), Rgba(0xFF, 0xFF, 0xFF, 0xFF));
    }

    #[test]
    fn the_weight_of_the_skip_icons_is_in_the_middle_of_their_light() {
        for dir in [-1.0, 1.0] {
            // A triangle's weight is a third of the way from its flat side.
            let weight = skip_sides(100.0, 9.0, dir).iter().map(|x| x + dir * 3.0).sum::<f32>() / 2.0;
            assert!((weight - 100.0).abs() < 0.001, "{dir}: {weight}");
        }
    }

    #[test]
    fn the_badge_bars_move_while_playing_and_rest_when_paused() {
        let rest = eq_bars(None);
        assert!(rest.iter().all(|h| *h == rest[0]));
        let (a, b) = (eq_bars(Some(0.4)), eq_bars(Some(2.1)));
        assert_ne!(a, b);
        assert!(a.iter().chain(&b).all(|h| (0.25..=1.0).contains(h)));
    }

    #[test]
    #[ignore = "a picture to look at"]
    fn picture_music_long_title_paused() {
        let mut m = playing();
        if let Some(s) = m.snap.as_mut() {
            s.title = "Evening over the hills (the long version, live)".into();
            s.playing = false;
            s.app_id = "Spotify.exe".into();
        }
        shot::tab_as("tab-music-paused", PanelId::Music, |p, area, hits| {
            m.art = Some(shot::landscape(p, 320, 320, 0));
            m.draw(p, area, hits);
        });
    }

    #[test]
    #[ignore = "a picture to look at"]
    fn picture_music_long_lyric_and_looking() {
        let mut m = playing();
        m.lyrics[0].1[1].text = "And the lights come on below, all along the river, all the way down to the sea".into();
        shot::tab_as("tab-music-long-lyric", PanelId::Music, |p, area, hits| {
            m.art = Some(shot::landscape(p, 320, 320, 0));
            m.draw(p, area, hits);
        });
        m.lyrics.clear();
        m.lyrics_pending = Some(key());
        shot::tab_as("tab-music-looking", PanelId::Music, |p, area, hits| {
            m.art = Some(shot::landscape(p, 320, 320, 0));
            m.draw(p, area, hits);
        });
    }

    /// The wave once round, a picture every 40 ms. It goes by the clock, so
    /// each waits a whole round and those 40 ms.
    #[test]
    #[ignore = "for scripts/film.py; takes a minute"]
    fn film_music() {
        // As in the app: the music service needs COM on the thread that drops it.
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let mut m = playing();
        let start = std::time::Instant::now();
        for i in 0..(WAVE_PERIOD_MS / 40) {
            let at = std::time::Duration::from_millis(i * (WAVE_PERIOD_MS + 40));
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            shot::tab_as(&format!("film-music-{i:03}"), PanelId::Music, |p, area, hits| {
                m.art = Some(shot::landscape(p, 320, 320, 0));
                m.snap.as_mut().unwrap().updated_at_ms = now_ms();
                m.draw(p, area, hits);
            });
        }
    }
}
