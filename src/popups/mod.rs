//! Short popups (volume, mic, caps lock, brightness, Bluetooth, errors,
//! notifications), one at a time: levels and single words in a small pill,
//! the rest at `SizeClass::Popup`.

pub mod osd;
pub mod roll;
pub mod sources;
pub mod volume_keys;

use std::collections::VecDeque;
use std::mem::discriminant;

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;

use crate::i18n::{tr, trf};
use crate::config::Rgba;
use crate::layout::{RectF, SizeClass};
use crate::ui::painter::{Align, Painter, TextStyle};

#[derive(Clone, Debug, PartialEq)]
pub enum PopupKind {
    Volume {
        level: f32,
        muted: bool,
    },
    Mic(bool),
    Caps(bool),
    Brightness(u8),
    Bluetooth {
        name: String,
        battery: Option<u8>,
    },
    Error(String),
    /// The Widgets tab's timer ran out.
    Timer {
        /// Its length (s).
        secs: u64,
    },
    /// A reminder from the Calendar tab.
    Reminder {
        what: String,
        when: String,
    },
    Notification {
        id: u32,
        aumid: String,
        app: String,
        title: String,
        body: String,
    },
    /// Something the Tools tab has done (or couldn't do).
    Note {
        glyph: char,
        title: String,
        detail: String,
    },
}

/// The check mark on a popup about work done well.
pub const DONE_GLYPH: char = '\u{E73E}';

const ERROR_MS: u64 = 5000;
const TIMER_MS: u64 = 8000;
const REMINDER_MS: u64 = 12_000;
const LONG_MS: u64 = 3000;

impl PopupKind {
    /// How long this kind shows; `configured` is `popups.duration_ms`.
    fn duration(&self, configured: u64) -> u64 {
        match self {
            PopupKind::Error(_) => ERROR_MS,
            PopupKind::Timer { .. } => TIMER_MS,
            PopupKind::Reminder { .. } => REMINDER_MS,
            PopupKind::Bluetooth { .. } | PopupKind::Notification { .. } | PopupKind::Note { .. } => LONG_MS,
            _ => configured,
        }
    }

    /// The island's size for it.
    pub fn size(&self) -> SizeClass {
        match self {
            PopupKind::Volume { .. } | PopupKind::Brightness(_) | PopupKind::Mic(_) | PopupKind::Caps(_) => SizeClass::Level,
            PopupKind::Bluetooth { .. } | PopupKind::Error(_) | PopupKind::Timer { .. } | PopupKind::Reminder { .. } | PopupKind::Notification { .. } | PopupKind::Note { .. } => {
                SizeClass::Popup
            }
        }
    }

    /// Windows has a popup of its own for it.
    pub fn doubles_windows(&self) -> bool {
        matches!(self, PopupKind::Volume { .. } | PopupKind::Brightness(_))
    }

    /// Something finished well: the island throws a little confetti with it.
    pub fn celebrates(&self) -> bool {
        matches!(self, PopupKind::Timer { .. } | PopupKind::Note { glyph: DONE_GLYPH, .. })
    }

    /// Waits until it can be seen, when the island is hidden or open.
    pub fn can_wait(&self) -> bool {
        matches!(self, PopupKind::Reminder { .. })
    }

    /// `other` takes its place; two reminders both show.
    fn same_variant(&self, other: &PopupKind) -> bool {
        discriminant(self) == discriminant(other) && (!self.can_wait() || self == other)
    }
}

/// One popup at a time. A popup of the same kind replaces the showing one
/// (or a waiting one) and restarts its timer; other kinds wait in order. A
/// waiting popup's time starts when the one before it ends.
#[derive(Default)]
pub struct PopupQueue {
    showing: Option<(PopupKind, u64)>,
    waiting: VecDeque<(PopupKind, u64)>,
}

impl PopupQueue {
    pub fn push(&mut self, k: PopupKind, now_ms: u64, duration_ms: u64) {
        let dur = k.duration(duration_ms);
        if let Some((cur, deadline)) = &mut self.showing {
            if cur.same_variant(&k) {
                *cur = k;
                *deadline = now_ms + dur;
                return;
            }
        } else {
            self.showing = Some((k, now_ms + dur));
            return;
        }
        if let Some(slot) = self.waiting.iter_mut().find(|(w, _)| w.same_variant(&k)) {
            *slot = (k, dur);
        } else {
            self.waiting.push_back((k, dur));
        }
    }

    /// The popup to show at `now_ms`, advancing past expired ones.
    pub fn current(&mut self, now_ms: u64) -> Option<&PopupKind> {
        while let Some((_, deadline)) = self.showing {
            if now_ms < deadline {
                break;
            }
            self.showing = self.waiting.pop_front().map(|(k, d)| (k, deadline + d));
        }
        self.showing.as_ref().map(|(k, _)| k)
    }

    /// The currently active popup without advancing or mutating the queue.
    pub fn peek(&self) -> Option<&PopupKind> {
        self.showing.as_ref().map(|(k, _)| k)
    }

    /// When the showing popup ends (for arming a one-shot timer).
    pub fn deadline(&self) -> Option<u64> {
        self.showing.as_ref().map(|(_, d)| *d)
    }

    /// Empties it; those that hadn't shown yet and must be seen come back.
    pub fn clear(&mut self) -> Vec<PopupKind> {
        self.showing = None;
        self.waiting.drain(..).map(|(k, _)| k).filter(PopupKind::can_wait).collect()
    }
}

/// What a popup shows: an icon, a title, a detail line and optionally a level bar.
#[derive(Clone, Debug, PartialEq)]
pub struct PopupContent {
    pub glyph: char,
    pub title: String,
    pub detail: String,
    pub message: Option<String>,
    /// 0..=1 for level popups (volume, brightness).
    pub level: Option<f32>,
    /// Muted: its level bar is dimmed.
    pub muted: bool,
}

/// "Your 5 minute timer", or "Your 1:30 timer" for one set to the second.
fn timer_words(secs: u64) -> String {
    if secs % 60 == 0 { trf("Your {} minute timer", &[&(secs / 60)]) } else { trf("Your {} timer", &[&crate::widgets::timer::left_text(secs * 1000)]) }
}

fn on_off(b: bool) -> String {
    if b { tr("On").into() } else { tr("Off").into() }
}

pub fn popup_content(k: &PopupKind) -> PopupContent {
    let mut message = None;
    let (glyph, title, detail, level) = match k {
        PopupKind::Volume { level, muted } => {
            let glyph = match (*muted, *level) {
                (true, _) => '\u{E74F}',
                (_, l) if l < 0.01 => '\u{E992}',
                (_, l) if l < 0.34 => '\u{E993}',
                (_, l) if l < 0.67 => '\u{E994}',
                _ => '\u{E995}',
            };
            let detail = if *muted { tr("Muted").into() } else { format!("{}%", (level * 100.0).round() as u32) };
            (glyph, tr("Volume").into(), detail, Some(*level))
        }
        PopupKind::Mic(muted) => {
            let glyph = if *muted { '\u{EC54}' } else { '\u{E720}' };
            (glyph, tr("Microphone").into(), if *muted { tr("Muted").into() } else { tr("On").into() }, None)
        }
        PopupKind::Caps(on) => ('\u{E765}', tr("Caps Lock").into(), on_off(*on), None),
        PopupKind::Brightness(b) => ('\u{E706}', tr("Brightness").into(), format!("{b}%"), Some(*b as f32 / 100.0)),
        PopupKind::Bluetooth { name, battery } => {
            let detail = match battery {
                Some(b) => format!("{} · {b}%", tr("Connected")),
                None => tr("Connected").into(),
            };
            ('\u{E702}', name.clone(), detail, None)
        }
        PopupKind::Error(msg) => ('\u{E783}', tr("Settings error").into(), msg.clone(), None),
        PopupKind::Timer { secs } => ('\u{E916}', tr("Time's up").into(), timer_words(*secs), None),
        PopupKind::Reminder { what, when } => ('\u{E787}', what.clone(), when.clone(), None),
        PopupKind::Notification { app, title, body, .. } => {
            let app = app.trim();
            let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
            let body = body.split_whitespace().collect::<Vec<_>>().join(" ");
            let (headline, detail) = if app.is_empty() {
                let detail = if body == title { String::new() } else { body };
                (title, detail)
            } else if title.is_empty() || title.eq_ignore_ascii_case(app) {
                (app.into(), if body.is_empty() { title } else { body })
            } else {
                message = (!body.is_empty() && body != title).then_some(body);
                (app.into(), title)
            };
            ('\u{EA8F}', headline, detail, None)
        }
        PopupKind::Note { glyph, title, detail } => (*glyph, title.clone(), detail.clone(), None),
    };
    let muted = matches!(k, PopupKind::Volume { muted: true, .. });
    PopupContent { glyph, title, detail, message, level, muted }
}

/// The small pill: an icon, then a bar and its number, or a name and a word.
fn draw_small(p: &mut Painter, r: RectF, c: &PopupContent, roll: Option<&roll::Roll>) {
    let theme = p.theme.clone();
    let icon = RectF { x: r.x + 12.0, y: r.y, w: 20.0, h: r.h };
    p.icon(c.glyph, icon, 15.0, theme.text);
    let word = TextStyle { size: 12.5, weight: 600, color: theme.text, align: Align::Right, ..TextStyle::default() };
    let (left, right) = (icon.x + icon.w + 10.0, r.x + r.w - 16.0);
    // Room for the word, however long it is in this language.
    let word_w = (p.text_width(&c.detail, &word).ceil() + 2.0).clamp(46.0, (right - left) / 2.0);
    let word_r = RectF { x: right - word_w, y: r.y, w: word_w, h: r.h };
    match roll {
        Some(roll) => roll::draw(p, word_r, &c.detail, roll, &word),
        None => p.text(&c.detail, word_r, &word),
    }
    let rest = RectF { x: left, y: r.y, w: right - word_w - 8.0 - left, h: r.h };
    match c.level {
        Some(level) => {
            // The bar glides from where it was along with the number.
            let level = roll.map_or(level, |w| w.level + (level - w.level) * roll::ease(w.t));
            let color = if c.muted { theme.subtext } else { theme.accent };
            p.progress(RectF { y: r.y + (r.h - 5.0) / 2.0, h: 5.0, ..rest }, level, color);
        }
        None => p.text(&c.title, rest, &TextStyle { align: Align::Left, ..word }),
    }
}

/// What a level popup shows: its number and its level.
pub fn level_of(k: &PopupKind) -> Option<(String, f32)> {
    let c = popup_content(k);
    Some((c.detail, c.level?))
}

/// Draws a popup filling `r` (the island at the popup's size).
pub fn draw(p: &mut Painter, r: RectF, k: &PopupKind, app_icon: Option<&ID2D1Bitmap1>, roll: Option<&roll::Roll>) {
    let c = popup_content(k);
    if k.size() == SizeClass::Level {
        return draw_small(p, r, &c, roll);
    }
    let theme = p.theme.clone();
    let accent = if matches!(k, PopupKind::Error(_)) { Rgba(0xFF, 0x6B, 0x6B, 0xFF) } else { theme.accent };
    let tile = RectF { x: r.x + 12.0, y: r.y + (r.h - 40.0) / 2.0, w: 40.0, h: 40.0 };
    if let (PopupKind::Notification { .. }, Some(icon)) = (k, app_icon) {
        p.round_rect(tile, 12.0, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x14));
        p.scaled_image(icon, tile.inset(6.0));
    } else {
        p.round_rect(tile, 12.0, Rgba(accent.0, accent.1, accent.2, 0x2E));
        p.icon(c.glyph, tile, 18.0, accent);
    }

    let text_x = tile.x + tile.w + 12.0;
    let text_w = r.x + r.w - 16.0 - text_x;
    let title = TextStyle { size: 13.0, weight: 600, color: theme.text, ..TextStyle::default() };
    let sub = TextStyle { size: 12.0, weight: 400, color: theme.subtext, ..TextStyle::default() };
    if let Some(message) = &c.message {
        let source = TextStyle { size: 11.5, ..sub };
        p.text(&c.title, RectF { x: text_x, y: r.y + 4.0, w: text_w, h: 16.0 }, &source);
        p.text(&c.detail, RectF { x: text_x, y: r.y + 20.0, w: text_w, h: 18.0 }, &title);
        p.text(message, RectF { x: text_x, y: r.y + 38.0, w: text_w, h: 18.0 }, &sub);
    } else if c.detail.is_empty() {
        p.text(&c.title, RectF { x: text_x, y: r.y, w: text_w, h: r.h }, &title);
    } else {
        p.text(&c.title, RectF { x: text_x, y: r.y + 10.0, w: text_w, h: 20.0 }, &title);
        p.text(&c.detail, RectF { x: text_x, y: r.y + 30.0, w: text_w, h: 18.0 }, &sub);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_work_done_well_is_cheered() {
        let note = |glyph| PopupKind::Note { glyph, title: "Converted".into(), detail: String::new() };
        assert!(PopupKind::Timer { secs: 300 }.celebrates());
        assert!(note(DONE_GLYPH).celebrates());
        assert!(!note('\u{E7BA}').celebrates());
        assert!(!PopupKind::Error("No".into()).celebrates());
        assert!(!PopupKind::Caps(true).celebrates());
    }

    #[test]
    fn notification_keeps_the_sender_and_normalizes_the_message() {
        let kind = PopupKind::Notification { id: 1, aumid: String::new(), app: "ChatGPT".into(), title: "Primus".into(), body: "Halo\n  Build sudah selesai.".into() };
        let shown = popup_content(&kind);
        assert_eq!(shown.title, "ChatGPT");
        assert_eq!(shown.detail, "Primus");
        assert_eq!(shown.message.as_deref(), Some("Halo Build sudah selesai."));
    }

    #[test]
    fn notification_does_not_repeat_the_title_or_lose_body_only_messages() {
        let render =
            |app: &str, title: &str, body: &str| popup_content(&PopupKind::Notification { id: 2, aumid: String::new(), app: app.into(), title: title.into(), body: body.into() });
        for (app, title, body) in [("Mail", "", "Hi"), ("Mail", "Mail", "Hi"), ("Mail", "Hi", ""), ("Mail", "Hi", "Hi")] {
            let shown = render(app, title, body);
            assert_eq!((shown.title.as_str(), shown.detail.as_str(), shown.message), ("Mail", "Hi", None));
        }
        let shown = render("", "Primus", "Ready");
        assert_eq!((shown.title.as_str(), shown.detail.as_str(), shown.message), ("Primus", "Ready", None));
    }

    #[test]
    fn notification_icon_changes_only_the_popup_tile() {
        use crate::ui::painter::shot;
        let dev = shot::device();
        let area = RectF { x: 0.0, y: 0.0, w: 340.0, h: 60.0 };
        let kind = PopupKind::Notification { id: 1, aumid: "Sample.App".into(), app: "Mail".into(), title: "Ready".into(), body: "Build finished without errors.".into() };
        let render = |with_icon: bool| {
            shot::drawn(&dev, (340, 60), 1.0, (0, 0), Rgba(32, 32, 34, 255), |p| {
                let icon = with_icon.then(|| shot::app_icon(p, 32, '\u{E715}', Rgba(30, 110, 210, 255)));
                draw(p, area, &kind, icon.as_ref(), None);
            })
        };
        let fallback = render(false);
        let known = render(true);
        assert_ne!(fallback, known);
        for (y, (before, after)) in fallback.chunks_exact(340 * 4).zip(known.chunks_exact(340 * 4)).enumerate() {
            assert_eq!(&before[52 * 4..], &after[52 * 4..], "text area changed on row {y}");
        }
    }

    #[test]
    #[ignore = "draws the notch popup with fixture data"]
    fn picture_notification_popup() {
        let area = RectF { x: 0.0, y: 0.0, w: 340.0, h: 60.0 };
        let kind = PopupKind::Notification {
            id: 1,
            aumid: "Sample.App".into(),
            app: "ChatGPT".into(),
            title: "Primus".into(),
            body: "Ikon notifikasi sudah dipasang. Pengaturan lama tetap utuh.".into(),
        };
        crate::ui::painter::shot::take("notification-popup", 340, 60, |p| {
            let icon = crate::ui::painter::shot::app_icon(p, 32, '\u{E715}', Rgba(30, 110, 210, 255));
            draw(p, area, &kind, Some(&icon), None);
        });
    }

    #[test]
    fn volume_content_shows_percent_and_mute_glyph() {
        let c = popup_content(&PopupKind::Volume { level: 0.42, muted: false });
        assert_eq!((c.title.as_str(), c.detail.as_str(), c.level), ("Volume", "42%", Some(0.42)));
        let m = popup_content(&PopupKind::Volume { level: 0.42, muted: true });
        assert_eq!((m.glyph, m.detail.as_str()), ('\u{E74F}', "Muted"));
    }

    #[test]
    fn bluetooth_content_shows_battery_when_known() {
        let c = popup_content(&PopupKind::Bluetooth { name: "Buds".into(), battery: Some(80) });
        assert_eq!((c.title.as_str(), c.detail.as_str(), c.level), ("Buds", "Connected · 80%", None));
        let n = popup_content(&PopupKind::Bluetooth { name: "Mouse".into(), battery: None });
        assert_eq!(n.detail, "Connected");
    }

    #[test]
    fn caps_and_mic_content() {
        assert_eq!(popup_content(&PopupKind::Caps(true)).detail, "On");
        assert_eq!(popup_content(&PopupKind::Mic(true)).glyph, '\u{EC54}');
        assert_eq!(popup_content(&PopupKind::Brightness(70)).level, Some(0.7));
    }

    #[test]
    fn same_kind_replaces_and_extends() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Volume { level: 0.2, muted: false }, 0, 1500);
        q.push(PopupKind::Volume { level: 0.4, muted: false }, 1000, 1500);
        assert_eq!(q.current(2400), Some(&PopupKind::Volume { level: 0.4, muted: false }));
        assert_eq!(q.current(2600), None);
    }

    #[test]
    fn different_kind_queues_fifo() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Caps(true), 0, 1500);
        q.push(PopupKind::Mic(true), 100, 1500);
        assert_eq!(q.current(200), Some(&PopupKind::Caps(true)));
        assert_eq!(q.current(1600), Some(&PopupKind::Mic(true)));
        assert_eq!(q.current(3200), None);
    }

    #[test]
    fn two_reminders_for_the_same_time_both_show() {
        let r = |what: &str| PopupKind::Reminder { what: what.into(), when: "Today, 18:00".into() };
        let mut q = PopupQueue::default();
        q.push(r("a"), 0, 1000);
        q.push(r("b"), 0, 1000);
        q.push(r("c"), 0, 1000);
        assert_eq!(q.current(REMINDER_MS - 1), Some(&r("a")));
        assert_eq!(q.current(REMINDER_MS + 1), Some(&r("b")));
        assert_eq!(q.current(2 * REMINDER_MS + 1), Some(&r("c")));
    }

    #[test]
    fn opening_the_island_keeps_the_reminders_not_shown_yet() {
        let r = |what: &str| PopupKind::Reminder { what: what.into(), when: "Today, 18:00".into() };
        let mut q = PopupQueue::default();
        q.push(r("seen"), 0, 1000);
        q.push(PopupKind::Timer { secs: 300 }, 0, 1000);
        q.push(r("next"), 0, 1000);
        assert_eq!(q.clear(), [r("next")]);
        assert_eq!(q.current(0), None);
    }

    #[test]
    fn expired_popup_advances() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Brightness(50), 0, 1000);
        q.push(PopupKind::Caps(false), 0, 1000);
        assert_eq!(q.current(1001), Some(&PopupKind::Caps(false)));
        assert!(q.deadline().is_some());
    }

    #[test]
    fn error_uses_5000ms() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Error("bad".into()), 0, 1500);
        assert!(q.current(4999).is_some());
        assert!(q.current(5001).is_none());
    }

    #[test]
    fn bluetooth_and_notification_use_3000ms() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Bluetooth { name: "Buds".into(), battery: Some(80) }, 0, 1500);
        assert!(q.current(2999).is_some());
        assert!(q.current(3001).is_none());
    }

    #[test]
    fn same_kind_waiting_in_queue_is_updated_in_place() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Caps(true), 0, 1000);
        q.push(PopupKind::Volume { level: 0.1, muted: false }, 0, 1000);
        q.push(PopupKind::Volume { level: 0.9, muted: false }, 10, 1000);
        assert_eq!(q.current(1001), Some(&PopupKind::Volume { level: 0.9, muted: false }));
    }

    #[test]
    fn peek_reads_showing_popup_without_advancing_expired_queue() {
        let mut q = PopupQueue::default();
        assert_eq!(q.peek(), None);
        q.push(PopupKind::Notification { id: 7, aumid: "Discord".into(), app: "Discord".into(), title: "Hi".into(), body: "Ada pesan baru.".into() }, 0, 1000);
        q.push(PopupKind::Caps(true), 100, 1000);
        assert_eq!(q.peek(), Some(&PopupKind::Notification { id: 7, aumid: "Discord".into(), app: "Discord".into(), title: "Hi".into(), body: "Ada pesan baru.".into() }));
        // Calling current() after expiry advances; peek() did not.
        assert_eq!(q.current(LONG_MS + 1), Some(&PopupKind::Caps(true)));
        assert_eq!(q.peek(), Some(&PopupKind::Caps(true)));
    }
}
