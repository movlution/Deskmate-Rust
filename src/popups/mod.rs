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
        at_ms: i64,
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
/// Cap waiting notifications so a message burst never stalls the island.
const MAX_WAITING_NOTIFICATIONS: usize = 3;

impl PopupKind {
    pub(crate) fn notification_item(&self) -> Option<crate::notifications::store::NotifItem> {
        match self {
            Self::Notification { id, at_ms, aumid, app, title, body } => Some(crate::notifications::store::NotifItem {
                id: *id, at_ms: *at_ms, aumid: aumid.clone(), app: app.clone(),
                title: title.clone(), body: body.clone(),
            }),
            _ => None,
        }
    }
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

    /// `other` takes its place; two reminders or distinct notifications both show.
    fn same_variant(&self, other: &PopupKind) -> bool {
        match (self, other) {
            (PopupKind::Notification { id: a, .. }, PopupKind::Notification { id: b, .. }) => a == b,
            _ => discriminant(self) == discriminant(other) && (!self.can_wait() || self == other),
        }
    }
}

/// One popup at a time. A popup of the same kind replaces the showing one
/// (or a waiting one) and restarts its timer; other kinds (and distinct
/// notifications) wait in FIFO order. A waiting popup's time starts when the
/// one before it ends.
#[derive(Default)]
pub struct PopupQueue {
    showing: Option<QueuedPopup>,
    waiting: VecDeque<QueuedPopup>,
    generation: u64,
    /// Remaining ms while the pointer hovers a showing notification popup.
    paused_remaining: Option<u64>,
}

/// Receipt belongs to this exact queue generation, not the currently
/// painted size class or a global flag. Before admission `when` is a
/// duration; once showing it is the absolute expiry.
struct QueuedPopup {
    kind: PopupKind,
    when: u64,
    generation: u64,
    earned: bool,
}

impl PopupQueue {
    pub fn push(&mut self, k: PopupKind, now_ms: u64, duration_ms: u64) {
        self.generation = self.generation.wrapping_add(1);
        let mut next=QueuedPopup{earned:k.celebrates(),when:k.duration(duration_ms),kind:k,generation:self.generation};
        if self.showing.as_ref().is_none_or(|cur|cur.kind.same_variant(&next.kind)) {
            next.when=now_ms.saturating_add(next.when);
            self.showing=Some(next);
            self.paused_remaining = None;
            return;
        }
        if let Some(slot) = self.waiting.iter_mut().find(|w|w.kind.same_variant(&next.kind)) {
            *slot=next;
        } else {
            if matches!(next.kind, PopupKind::Notification { .. }) {
                let queued = self.waiting.iter().filter(|w| matches!(w.kind, PopupKind::Notification { .. })).count();
                if queued >= MAX_WAITING_NOTIFICATIONS
                    && let Some(oldest) = self.waiting.iter().position(|w| matches!(w.kind, PopupKind::Notification { .. }))
                {
                    self.waiting.remove(oldest);
                }
            }
            self.waiting.push_back(next);
        }
    }

    /// The popup to show at `now_ms`, advancing past expired ones.
    pub fn current(&mut self, now_ms: u64) -> Option<&PopupKind> {
        if self.paused_remaining.is_some() {
            return self.peek();
        }
        while let Some(deadline) = self.deadline() {
            if now_ms < deadline {
                break;
            }
            self.showing = self.waiting.pop_front().map(|mut next| {
                next.when=deadline.saturating_add(next.when);
                next
            });
        }
        self.peek()
    }

    /// Freezes expiry while the pointer hovers a showing notification popup.
    pub fn pause(&mut self, now_ms: u64) -> bool {
        if self.paused_remaining.is_some() {
            return false;
        }
        let Some(cur) = self.showing.as_ref() else { return false };
        if !matches!(cur.kind, PopupKind::Notification { .. }) {
            return false;
        }
        self.paused_remaining = Some(cur.when.saturating_sub(now_ms).max(1));
        true
    }

    /// Resumes expiry after the pointer leaves a hovered notification popup,
    /// granting at least `min_ms` so the user can move back or finish reading.
    pub fn resume(&mut self, now_ms: u64, min_ms: u64) -> bool {
        let Some(rem) = self.paused_remaining.take() else { return false };
        if let Some(cur) = self.showing.as_mut() {
            cur.when = now_ms.saturating_add(rem.max(min_ms));
            true
        } else {
            false
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused_remaining.is_some()
    }

    /// Dismisses only the currently showing popup and promotes the next waiting one.
    pub fn dismiss_current(&mut self, now_ms: u64) -> bool {
        if self.showing.take().is_none() {
            return false;
        }
        self.paused_remaining = None;
        self.showing = self.waiting.pop_front().map(|mut next| {
            next.when = now_ms.saturating_add(next.when);
            next
        });
        true
    }

    /// The currently active popup without advancing or mutating the queue.
    pub fn peek(&self) -> Option<&PopupKind> {
        self.showing.as_ref().map(|p|&p.kind)
    }

    /// Exact visual owner, including replacements of the same kind.
    pub fn generation(&self)->Option<u64>{
        self.showing.as_ref().map(|p|p.generation)
    }

    /// Consume once, only after successfully placing the same current
    /// popup. Wrong/stale generations cannot spend a later result's
    /// receipt; redraw/expiry never earns a new one.
    pub fn take_celebration(&mut self,generation:u64)->bool{
        self.showing.as_mut().filter(|p|p.generation==generation&&p.kind.celebrates())
            .is_some_and(|p|std::mem::take(&mut p.earned))
    }

    /// Hide/pause/reduced-motion handling cannot bank an unseen burst for
    /// a later unrelated reveal. Leave real messages and queue order intact.
    pub fn discard_celebrations(&mut self){
        if let Some(p)=&mut self.showing{p.earned=false;}
        for p in &mut self.waiting{p.earned=false;}
    }

    /// When the showing popup ends (for arming a one-shot timer); `None` while paused.
    pub fn deadline(&self) -> Option<u64> {
        if self.paused_remaining.is_some() {
            return None;
        }
        self.showing.as_ref().map(|p|p.when)
    }

    /// Empties it; those that hadn't shown yet and must be seen come back.
    pub fn clear(&mut self) -> Vec<PopupKind> {
        self.showing = None;
        self.paused_remaining = None;
        self.waiting.drain(..).map(|p|p.kind).filter(PopupKind::can_wait).collect()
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
    if p.notch_arcade() && matches!(k, PopupKind::Notification { .. }) {
        use crate::ui::tabs::arcade_notch as ace;
        ace::stock(p, tile, 12.0, ace::INDIGO, ace::EDGE);
        if let Some(icon) = app_icon {
            p.scaled_image(icon, tile.inset(6.0));
        } else {
            p.icon(c.glyph, tile, 18.0, theme.text);
        }
        // This ink stays in the reserved right padding. It does not cover
        // the app's identity or become another action.
        if r.w > 72.0 && r.h > 20.0 {
            p.round_rect(RectF { x: r.x + r.w - 8.0, y: r.y + 10.0, w: 1.5, h: r.h - 20.0 }, 0.5, ace::GOLD);
        }
    } else if let (PopupKind::Notification { .. }, Some(icon)) = (k, app_icon) {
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
        let kind = PopupKind::Notification { id: 1, at_ms: 0, aumid: String::new(), app: "ChatGPT".into(), title: "Primus".into(), body: "Halo\n  Build sudah selesai.".into() };
        let shown = popup_content(&kind);
        assert_eq!(shown.title, "ChatGPT");
        assert_eq!(shown.detail, "Primus");
        assert_eq!(shown.message.as_deref(), Some("Halo Build sudah selesai."));
    }

    #[test]
    fn notification_does_not_repeat_the_title_or_lose_body_only_messages() {
        let render =
            |app: &str, title: &str, body: &str| popup_content(&PopupKind::Notification { id: 2, at_ms: 0, aumid: String::new(), app: app.into(), title: title.into(), body: body.into() });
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
        let kind = PopupKind::Notification { id: 1, at_ms: 0, aumid: "Sample.App".into(), app: "Mail".into(), title: "Ready".into(), body: "Build finished without errors.".into() };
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
            at_ms: 0, aumid: "Sample.App".into(),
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
    fn award_receipt_follows_queued_success_and_is_consumed_once(){
        let mut q=PopupQueue::default();
        q.push(PopupKind::Caps(true),0,1000);
        let caps=q.generation().unwrap();
        q.push(PopupKind::Timer{secs:60},10,1000);
        assert!(!q.take_celebration(caps));
        assert_eq!(q.current(1001),Some(&PopupKind::Timer{secs:60}));
        let timer=q.generation().unwrap();
        assert_ne!(timer,caps);
        assert!(!q.take_celebration(caps));
        assert!(q.take_celebration(timer));
        assert!(!q.take_celebration(timer));
        q.push(PopupKind::Note{glyph:DONE_GLYPH,title:"Converted".into(),detail:"1 file".into()},1002,1000);
        assert!(!q.take_celebration(timer),"new queued result cannot re-award old timer");
        assert!(matches!(q.current(9001),Some(PopupKind::Note{..})));
        let converted=q.generation().unwrap();
        assert!(q.take_celebration(converted));
        assert!(!q.take_celebration(converted));
    }

    #[test]
    fn award_receipt_discards_replaced_expired_hidden_and_dismissed_results(){
        let ok=||PopupKind::Note{glyph:DONE_GLYPH,title:"Converted".into(),detail:"1 file".into()};
        let failed=||PopupKind::Note{glyph:'\u{E7BA}',title:"Not converted".into(),detail:String::new()};
        let mut q=PopupQueue::default();
        q.push(ok(),0,1000);
        let first=q.generation().unwrap();
        q.push(failed(),10,1000);
        assert!(!q.take_celebration(first));
        assert!(!q.take_celebration(q.generation().unwrap()));
        q.push(ok(),20,1000);
        let fresh=q.generation().unwrap();
        assert!(q.take_celebration(fresh));
        q.push(ok(),30,1000);
        let replaced=q.generation().unwrap();
        assert!(!q.take_celebration(fresh));
        assert!(q.take_celebration(replaced),"new successful result is not a redraw");
        q.push(ok(),40,1000);
        q.push(PopupKind::Timer{secs:60},50,1000);
        q.discard_celebrations();
        assert!(!q.take_celebration(q.generation().unwrap()));
        assert_eq!(q.current(3041),Some(&PopupKind::Timer{secs:60}));
        assert!(!q.take_celebration(q.generation().unwrap()));
        q.push(ok(),3042,1000);
        q.clear();
        assert_eq!(q.generation(),None);
        assert!(!q.take_celebration(replaced));
        q.push(ok(),4000,1000);
        let unseen=q.generation().unwrap();
        assert!(q.current(7001).is_none());
        assert!(!q.take_celebration(unseen));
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
        q.push(PopupKind::Notification { id: 7, at_ms: 0, aumid: "Discord".into(), app: "Discord".into(), title: "Hi".into(), body: "Ada pesan baru.".into() }, 0, 1000);
        q.push(PopupKind::Caps(true), 100, 1000);
        assert_eq!(q.peek(), Some(&PopupKind::Notification { id: 7, at_ms: 0, aumid: "Discord".into(), app: "Discord".into(), title: "Hi".into(), body: "Ada pesan baru.".into() }));
        // Calling current() after expiry advances; peek() did not.
        assert_eq!(q.current(LONG_MS + 1), Some(&PopupKind::Caps(true)));
        assert_eq!(q.peek(), Some(&PopupKind::Caps(true)));
    }

    #[test]
    fn distinct_notifications_queue_fifo_with_bounded_burst_cap_while_same_id_replaces() {
        let notif = |id: u32, body: &str| PopupKind::Notification {
            id,
            at_ms: i64::from(id),
            aumid: "App.Id".into(),
            app: "App".into(),
            title: format!("Title {id}"),
            body: body.into(),
        };
        let mut q = PopupQueue::default();
        q.push(notif(1, "first"), 0, 1000);
        q.push(notif(2, "second"), 10, 1000);
        q.push(notif(1, "first updated"), 20, 1000);
        assert_eq!(q.current(50), Some(&notif(1, "first updated")));
        // Burst cap: push 3, 4, 5 — oldest waiting (2) is dropped so 3, 4, 5 stay.
        q.push(notif(3, "third"), 60, 1000);
        q.push(notif(4, "fourth"), 70, 1000);
        q.push(notif(5, "fifth"), 80, 1000);
        assert!(q.dismiss_current(100));
        assert_eq!(q.peek(), Some(&notif(3, "third")));
        assert!(q.dismiss_current(110));
        assert_eq!(q.peek(), Some(&notif(4, "fourth")));
        assert!(q.dismiss_current(120));
        assert_eq!(q.peek(), Some(&notif(5, "fifth")));
        assert!(q.dismiss_current(130));
        assert_eq!(q.peek(), None);
    }

    #[test]
    fn hovered_notification_popup_pauses_expiry_until_pointer_leaves() {
        let notif = PopupKind::Notification {
            id: 7,
            at_ms: 1,
            aumid: "App.Id".into(),
            app: "App".into(),
            title: "Hello".into(),
            body: "Long message".into(),
        };
        let mut q = PopupQueue::default();
        q.push(notif.clone(), 0, 1000);
        assert!(q.pause(2500));
        assert!(q.is_paused());
        assert_eq!(q.deadline(), None);
        // Past the original 3000ms deadline, popup stays visible while hovered.
        assert_eq!(q.current(10_000), Some(&notif));
        // Leaving grants at least the grace period (1500ms).
        assert!(q.resume(10_000, 1500));
        assert!(!q.is_paused());
        assert_eq!(q.deadline(), Some(11_500));
        assert_eq!(q.current(11_499), Some(&notif));
        assert_eq!(q.current(11_500), None);
    }
}
