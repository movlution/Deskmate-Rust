//! The clipboard panel: a scrolling strip of cards (text, links, pictures,
//! files) with tabs, search, pin, delete, copy back and drag out. A copy
//! says on its card that it worked, deleting can be undone for a moment,
//! and arrows at the strip's ends show there is more.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::Ole::DROPEFFECT_COPY;
use windows::Win32::System::SystemInformation::GetTickCount64;

use super::dragout::{self, DragPayload};
use super::imaging;
use super::jobs::{self, Content, News, Preview, Request};
use crate::i18n::{tr, trf};
use super::store::{ClipItem, ClipKind, ClipStore, MAX_IMAGE_DIR_BYTES, accept_text, classify_text, prune_images};
use super::watch::{self, Captured, Payload};
use crate::config::Rgba;
use crate::events::{AppEvent, EventSender};
use crate::layout::RectF;
use crate::log;
use crate::panels::{Ctx, Panel, PanelId};
use crate::render::device::RenderDevice;
use crate::render::image::upload_pbgra;
use crate::ui::field::Field;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};
use crate::ui::undo::{self, Undo};

const HEAD_H: f32 = 26.0;
const CARD_W: f32 = 132.0;
const CARD_GAP: f32 = 10.0;
const CARD_R: f32 = 14.0;
const FOOT_H: f32 = 26.0;
const SEARCH_W: f32 = 150.0;
const THUMB_PX: u32 = 256;
const MAX_THUMBS: usize = 24;
/// How long the bin waits for the confirming second click.
const CLEAR_CONFIRM_MS: u64 = 3000;
/// How long a card says it was copied.
const FLASH_MS: u64 = 1200;
/// How often the panel is drawn while one of those runs out.
const TICK_MS: u32 = 100;
const ARROW: f32 = 28.0;
const DANGER: Rgba = Rgba(0xFF, 0x45, 0x3A, 0xFF);
const WHEEL_STEP: f32 = 60.0;

const GLYPH_TEXT: char = '\u{E8A5}';
const GLYPH_LINK: char = '\u{E71B}';
const GLYPH_IMAGE: char = '\u{EB9F}';
const GLYPH_FILES: char = '\u{E8B7}';
const GLYPH_PIN: char = '\u{E718}';
const GLYPH_PINNED: char = '\u{E840}';
const GLYPH_DELETE: char = '\u{E74D}';
const GLYPH_SEARCH: char = '\u{E721}';
const GLYPH_PAUSE: char = '\u{E769}';
const GLYPH_RECORD: char = '\u{E768}';
const GLYPH_EMPTY: char = '\u{E77F}';
const GLYPH_LOCK: char = '\u{E72E}';
const GLYPH_CHECK: char = '\u{E73E}';
const GLYPH_ERROR: char = '\u{E783}';
const GLYPH_LEFT: char = '\u{E76B}';
const GLYPH_RIGHT: char = '\u{E76C}';

const TABS: [(&str, Option<ClipKind>); 5] =
    [(k!("All"), None), (k!("Text"), Some(ClipKind::Text)), (k!("Links"), Some(ClipKind::Link)), (k!("Images"), Some(ClipKind::Image)), (k!("Files"), Some(ClipKind::Files))];

#[derive(Clone, Debug, PartialEq)]
pub enum ClipAction {
    Tab(Option<ClipKind>),
    FocusSearch,
    Copy(u64),
    Pin(u64, bool),
    Delete(u64),
    ClearUnpinned,
    TogglePause,
    DragStart(u64),
    /// One page back (-1) or on (1) along the strip.
    Scroll(i8),
    /// Brings back what was just deleted or cleared.
    Undo,
    RetrySave,
}

/// What a click on a card did, shown on it for a moment.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Outcome {
    Copied,
    PasteRequested,
    PasteFailed,
    Failed,
}

fn clipboard_outcome(copied: bool, paste: impl FnOnce() -> Option<bool>) -> Outcome {
    if !copied {
        return Outcome::Failed;
    }
    match paste() {
        None => Outcome::Copied,
        Some(true) => Outcome::PasteRequested,
        Some(false) => Outcome::PasteFailed,
    }
}

/// Whether something shown since `at` is still shown at `now`.
pub fn still(at: u64, now: u64, for_ms: u64) -> bool {
    now.saturating_sub(at) < for_ms
}

/// How many items each tab has.
pub fn counts(items: &[ClipItem]) -> [usize; 5] {
    let mut n = [0; 5];
    for it in items {
        n[0] += 1;
        if let Some(t) = TABS.iter().position(|(_, k)| *k == Some(it.kind)) {
            n[t] += 1;
        }
    }
    n
}

/// Short "how long ago" for a card footer.
pub fn relative_time(now_ms: i64, at_ms: i64) -> String {
    let s = (now_ms - at_ms).max(0) / 1000;
    match s {
        0..60 => tr("now").into(),
        60..3600 => trf("{}m", &[&(s / 60)]),
        3600..86_400 => trf("{}h", &[&(s / 3600)]),
        _ => trf("{}d", &[&(s / 86_400)]),
    }
}

/// Keeps the strip's scroll offset between the first and last card.
pub fn clamp_scroll(offset: f32, count: usize, card: f32, gap: f32, view: f32) -> f32 {
    let content = count as f32 * (card + gap) - gap;
    offset.clamp(0.0, (content - view).max(0.0))
}

/// The bin clears only on a second click made soon after the first.
pub fn clear_confirmed(armed_at: Option<u64>, now: u64) -> bool {
    armed_at.is_some_and(|t| now.saturating_sub(t) <= CLEAR_CONFIRM_MS)
}

/// The host of a link, for the card's headline.
pub fn link_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    host.strip_prefix("www.").unwrap_or(host)
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub fn tick_ms() -> u64 {
    unsafe { GetTickCount64() }
}

fn faint(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

fn dir() -> PathBuf {
    crate::config::data_dir().join("clipboard")
}

fn preview_text(text: &str) -> &str {
    let end = text.char_indices().nth(400).map_or(text.len(), |(i, _)| i);
    text[..end].trim()
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

#[derive(Default)]
struct Matches {
    query: Option<(Option<ClipKind>, String)>,
    indices: Vec<usize>,
}

impl Matches {
    fn refresh(&mut self, store: &ClipStore, tab: Option<ClipKind>, query: &str) {
        if !self.query.as_ref().is_some_and(|(k, q)| *k == tab && q == query) {
            self.indices = store.matching(query, tab);
            self.query = Some((tab, query.to_owned()));
        }
    }
}

pub struct ClipPanel {
    store: ClipStore,
    next_id: u64,
    tab: Option<ClipKind>,
    search: Field,
    paused: bool,
    scroll: f32,
    thumbs: HashMap<u64, ID2D1Bitmap1>,
    bad_thumbs: HashSet<u64>,
    thumbs_active: bool,
    thumbs_busy: bool,
    matches: Matches,
    image_sizes: HashMap<String, u64>,
    obsolete: Vec<String>,
    history: Option<jobs::History>,
    notify: Option<EventSender>,
    next_history_ticket: u64,
    history_pending: Option<u64>,
    history_problem: bool,
    dirty: bool,
    capture: Option<jobs::Capture>,
    capture_busy: bool,
    capture_generation: u64,
    last_sequence: Option<u32>,
    // At most one read/encode runs and one newer revision waits. Windows
    // only exposes the current clipboard, not the intervening revisions.
    next_capture: Option<Request>,
    max_items: usize,
    /// When the bin was clicked once; a second click soon after clears.
    clear_armed: Option<u64>,
    /// The card last clicked, what came of it, and when.
    flash: Option<(u64, Outcome, u64)>,
    /// What was just deleted or cleared, where it was, and when; its
    /// pictures stay on disk until it can no longer come back.
    undo: Undo<ClipItem>,
    /// The strip's width when last drawn, for paging with the arrows.
    strip_w: f32,
}

impl ClipPanel {
    pub fn new() -> Self {
        let max = crate::config::ClipboardCfg::default().max_items;
        let dir = dir();
        let images = dir.join("images");
        let _ = std::fs::create_dir_all(&images);
        let store = ClipStore::load(&dir.join("history.json"), max);
        let image_sizes = store
            .items
            .iter()
            .filter_map(|i| i.image_file.as_ref())
            .filter_map(|f| jobs::image_path(&dir, f).map(|p| (f.clone(), std::fs::metadata(p).map_or(0, |m| m.len()))))
            .collect();
        let next_id = store.items.iter().map(|i| i.id).max().unwrap_or(0) + 1;
        ClipPanel {
            store,
            next_id,
            tab: None,
            search: Field::default(),
            paused: false,
            scroll: 0.0,
            thumbs: HashMap::new(),
            bad_thumbs: HashSet::new(),
            thumbs_active: false,
            thumbs_busy: false,
            matches: Matches::default(),
            image_sizes,
            obsolete: Vec::new(),
            history: None,
            notify: None,
            next_history_ticket: 0,
            history_pending: None,
            history_problem: false,
            dirty: false,
            capture: None,
            capture_busy: false,
            capture_generation: 0,
            last_sequence: None,
            next_capture: None,
            max_items: max,
            clear_armed: None,
            flash: None,
            undo: Undo::default(),
            strip_w: 0.0,
        }
    }

    /// Takes `ids` out, to be undone for a moment.
    fn take_out(&mut self, ids: &[u64]) {
        let (kept, removed) = undo::take_out(&self.store.items, |i| ids.contains(&i.id));
        if removed.is_empty() {
            return;
        }
        self.store.items = kept;
        for id in ids {
            self.thumbs.remove(id);
        }
        if let Some(before) = self.undo.hold(removed, tick_ms()) {
            self.forget(before);
        }
        self.dirty = true;
        self.save();
    }

    /// What was taken out can't come back any more: its pictures go.
    fn forget_undo(&mut self) {
        if let Some(removed) = self.undo.take() {
            self.forget(removed);
        }
    }

    fn forget(&mut self, removed: Vec<(usize, ClipItem)>) {
        let files = removed.into_iter().filter_map(|(_, i)| i.image_file).collect();
        self.delete_files(files);
        self.save();
    }

    /// Copies item `id` back (and pastes it where asked); its card says how it went.
    fn copy(&mut self, id: u64, ctx: &mut Ctx) {
        self.search.release();
        let outcome = clipboard_outcome(self.copy_back(id, ctx.hwnd), || {
            let (fg, class) = watch::foreground();
            watch::should_paste(ctx.cfg.clipboard.paste_on_click, class.as_deref(), fg == ctx.hwnd).then(|| watch::send_paste(fg))
        });
        // It went to the front of the strip: show it there.
        self.scroll = 0.0;
        self.flash = Some((id, outcome, tick_ms()));
    }

    fn save(&mut self) {
        if !self.dirty && self.obsolete.is_empty() {
            return;
        }
        self.matches.query = None;
        if self.history.is_none() {
            self.history = jobs::History::start(dir(), self.notify.clone()).inspect_err(|e| log::debug(&format!("clipboard history worker failed: {e}"))).ok();
        }
        if let Some(writer) = &self.history {
            self.next_history_ticket = self.next_history_ticket.wrapping_add(1);
            self.history_pending = Some(self.next_history_ticket);
            writer.submit(self.next_history_ticket, self.store.items.clone(), std::mem::take(&mut self.obsolete));
        } else {
            self.history_problem = true;
        }
    }

    fn own_commit(&mut self, result: jobs::Committed) -> bool {
        if self.history_pending != Some(result.ticket) {
            return false;
        }
        self.history_pending = None;
        self.history_problem = !result.saved;
        self.dirty = !result.saved;
        true
    }

    fn delete_files(&mut self, files: Vec<String>) {
        for f in &files {
            self.image_sizes.remove(f);
        }
        self.obsolete.extend(files);
    }

    /// Keeps the picture folder under its size cap.
    fn prune_image_dir(&mut self) {
        let sizes: Vec<(String, u64, bool, i64)> = self
            .store
            .items
            .iter()
            .filter_map(|i| {
                let f = i.image_file.clone()?;
                let len = self.image_sizes.get(&f).copied().unwrap_or(0);
                Some((f, len, i.pinned, i.at_ms))
            })
            .collect();
        for f in prune_images(&sizes, MAX_IMAGE_DIR_BYTES) {
            if let Some(i) = self.store.items.iter().find(|i| i.image_file.as_deref() == Some(f.as_str())) {
                let id = i.id;
                self.store.remove(id);
            }
            self.delete_files(vec![f]);
        }
    }

    fn item(&self, id: u64, kind: ClipKind) -> ClipItem {
        ClipItem { id, kind, text: None, files: vec![], image_file: None, pinned: false, at_ms: now_unix_ms(), private: false }
    }

    fn capture(&mut self, content: Content, private: bool, at: i64, dev: &RenderDevice) -> bool {
        let id = self.next_id;
        let mut pixels = None;
        let item = match content {
            Content::Files(files) => ClipItem { files, ..self.item(id, ClipKind::Files) },
            Content::Text(t) if accept_text(&t) => ClipItem { kind: classify_text(&t), text: Some(t.into()), ..self.item(id, ClipKind::Text) },
            Content::Text(_) => return false,
            Content::Image(image) => {
                let (name, len, preview) = image.accept();
                self.image_sizes.insert(name.clone(), len);
                pixels = preview;
                ClipItem { image_file: Some(name), ..self.item(id, ClipKind::Image) }
            }
        };
        let picture = item.kind == ClipKind::Image;
        self.next_id += 1;
        let dropped = self.store.record(ClipItem { private, at_ms: at, ..item });
        self.delete_files(dropped);
        if picture {
            self.prune_image_dir();
        }
        if let Some((w, h, px)) = pixels
            && self.store.items.iter().any(|i| i.id == id)
            && let Ok(bitmap) = upload_pbgra(dev, w, h, &px)
        {
            self.keep_thumb(id, bitmap);
        }
        self.scroll = 0.0;
        self.dirty = true;
        self.save();
        true
    }

    fn prepare_worker(&mut self, tx: &EventSender) {
        if self.capture.is_none() {
            self.capture = jobs::Capture::start(tx.clone(), dir(), THUMB_PX).inspect_err(|e| log::debug(&format!("clipboard capture worker failed: {e}"))).ok();
        }
    }

    fn start_capture(&mut self, ctx: &Ctx, request: Request) {
        self.prepare_worker(ctx.tx);
        self.capture_busy = self.capture.as_ref().is_some_and(|worker| worker.request(request));
        if !self.capture_busy {
            self.capture = None;
            self.thumbs_busy = false;
        }
    }

    fn stop_pending_capture(&mut self) {
        self.capture_generation = self.capture_generation.wrapping_add(1);
        self.next_capture = None;
    }

    fn keep_thumb(&mut self, id: u64, b: ID2D1Bitmap1) {
        if self.thumbs.len() >= MAX_THUMBS {
            let keep: Vec<u64> = self.store.items.iter().take(MAX_THUMBS / 2).map(|i| i.id).collect();
            self.thumbs.retain(|k, _| keep.contains(k));
        }
        self.thumbs.insert(id, b);
    }

    /// Puts an item back on the clipboard; true when it worked.
    fn copy_back(&mut self, id: u64, hwnd: HWND) -> bool {
        let Some(item) = self.store.items.iter().find(|i| i.id == id).cloned() else { return false };
        let res = match item.kind {
            ClipKind::Text | ClipKind::Link => watch::write(hwnd, Payload::Text(item.text.as_deref().unwrap_or(""))),
            ClipKind::Files => watch::write(hwnd, Payload::Files(&item.files)),
            ClipKind::Image => {
                let Some(path) = item.image_file.as_ref().and_then(|f| jobs::image_path(&dir(), f)) else { return false };
                match std::fs::read(path) {
                    Ok(png) => match imaging::png_to_dib(&png) {
                        Ok(dib) => watch::write(hwnd, Payload::Image { png: &png, dib: &dib }),
                        Err(e) => Err(e),
                    },
                    Err(e) => {
                        log::debug(&format!("clipboard image missing: {e}"));
                        return false;
                    }
                }
            }
        };
        if let Err(e) = res {
            log::debug(&format!("copy back failed: {e}"));
            return false;
        }
        // Bump to the top.
        if let Some(pos) = self.store.items.iter().position(|i| i.id == id) {
            let mut it = self.store.items.remove(pos);
            it.at_ms = now_unix_ms();
            self.store.items.insert(0, it);
            self.dirty = true;
            self.save();
        }
        true
    }

    fn drag_out(&mut self, id: u64) {
        let Some(item) = self.store.items.iter().find(|i| i.id == id).cloned() else { return };
        let image_path: Vec<String> = item.image_file.iter().filter_map(|f| jobs::image_path(&dir(), f)).map(|p| p.to_string_lossy().into_owned()).collect();
        let res = match item.kind {
            ClipKind::Text | ClipKind::Link => dragout::drag(DragPayload::Text(item.text.as_deref().unwrap_or("")), DROPEFFECT_COPY),
            ClipKind::Files => dragout::drag(DragPayload::Files(&item.files), DROPEFFECT_COPY),
            ClipKind::Image => dragout::drag(DragPayload::Files(&image_path), DROPEFFECT_COPY),
        };
        if let Err(e) = res {
            log::debug(&format!("drag out failed: {e}"));
        }
    }

    fn draw_head(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let mut x = r.x;
        let n = counts(&self.store.items);
        for (t, (label, kind)) in TABS.into_iter().enumerate() {
            let label = tr(label);
            let on = self.tab == kind;
            // A tab with nothing in it is fainter, still there to click.
            let color = if on {
                theme.text
            } else if n[t] == 0 {
                faint(theme.subtext, 0x70)
            } else {
                theme.subtext
            };
            let st = TextStyle { size: 11.5, weight: 600, color, ..TextStyle::default() };
            let count = (n[t] > 0).then(|| n[t].to_string());
            let cst = TextStyle { size: 10.0, weight: 600, color: faint(color, (color.3 as f32 * 0.7) as u8), ..TextStyle::default() };
            let (lw, cw) = (p.text_width(label, &st).ceil(), count.as_ref().map_or(0.0, |c| p.text_width(c, &cst).ceil() + 4.0));
            let w = 14.0 + lw + cw;
            let pill = RectF { x, y: r.y, w, h: r.h };
            if on {
                p.round_rect(pill, r.h / 2.0, faint(theme.text, 0x1F));
            }
            p.text(label, RectF { x: x + 7.0, w: lw + 1.0, ..pill }, &st);
            if let Some(c) = &count {
                p.text(c, RectF { x: x + 7.0 + lw + 4.0, w: cw, ..pill }, &cst);
            }
            hits.push(HitRegion { rect: pill, action: Action::Clip(ClipAction::Tab(kind)), drag: false });
            x += w + 2.0;
        }
        // Right side: clear (only when there is something to clear), pause, search.
        let right = r.x + r.w;
        let armed = clear_confirmed(self.clear_armed, tick_ms());
        let any_unpinned = self.store.items.iter().any(|i| !i.pinned);
        let clear = if !any_unpinned {
            RectF { x: right, y: r.y, w: 0.0, h: r.h }
        } else if armed {
            let st = TextStyle { size: 11.0, weight: 600, color: DANGER, align: Align::Center, ..TextStyle::default() };
            let words = tr("Clear unpinned?");
            let w = (p.text_width(words, &st).ceil() + 20.0).max(104.0);
            let c = RectF { x: right - w, y: r.y, w, h: r.h };
            p.round_rect(c, r.h / 2.0, faint(DANGER, 0x33));
            p.text(words, c, &st);
            c
        } else {
            let c = RectF { x: right - 24.0, y: r.y, w: 24.0, h: r.h };
            p.icon(GLYPH_DELETE, c, 12.0, theme.subtext);
            c
        };
        if any_unpinned {
            hits.push(HitRegion { rect: clear, action: Action::Clip(ClipAction::ClearUnpinned), drag: false });
        }
        // Paused, the button says so in words, and a click goes on recording.
        let pause = if self.paused {
            let st = TextStyle { size: 11.0, weight: 600, color: theme.accent_ink(), ..TextStyle::default() };
            let words = tr("Paused");
            let w = p.text_width(words, &st).ceil() + 34.0;
            let b = RectF { x: clear.x - 2.0 - w, w, ..clear };
            p.round_rect(b, r.h / 2.0, faint(theme.accent, 0x26));
            p.icon(GLYPH_RECORD, RectF { x: b.x + 6.0, w: 16.0, ..b }, 11.0, theme.accent_ink());
            p.text(words, RectF { x: b.x + 24.0, w: w - 28.0, ..b }, &st);
            b
        } else {
            let b = RectF { x: clear.x - 26.0, w: 24.0, ..clear };
            p.icon(GLYPH_PAUSE, b, 12.0, theme.subtext);
            b
        };
        hits.push(HitRegion { rect: pause, action: Action::Clip(ClipAction::TogglePause), drag: false });
        let search = RectF { x: pause.x - 6.0 - SEARCH_W, y: r.y, w: SEARCH_W, h: r.h };
        p.round_rect(search, r.h / 2.0, faint(theme.text, if self.search.active() { 0x24 } else { 0x14 }));
        p.icon(GLYPH_SEARCH, RectF { x: search.x + 6.0, w: 18.0, ..search }, 11.0, theme.subtext);
        let field = RectF { x: search.x + 26.0, w: search.w - 32.0, ..search };
        self.search.draw(p, field, tr("Search"), 12.0);
        hits.push(HitRegion { rect: search, action: Action::Clip(ClipAction::FocusSearch), drag: false });
    }

    fn draw_card(&self, p: &mut Painter, r: RectF, it: &ClipItem, now: i64, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        p.round_rect(r, CARD_R, faint(theme.text, 0x12));
        // A pinned card is edged in the accent, to be found at a glance.
        if it.pinned {
            p.round_rect_stroke(RectF { x: r.x + 0.75, y: r.y + 0.75, w: r.w - 1.5, h: r.h - 1.5 }, CARD_R - 0.75, 1.5, faint(theme.accent, 0x90));
        }
        let body = RectF { x: r.x + 10.0, y: r.y + 10.0, w: r.w - 20.0, h: r.h - FOOT_H - 12.0 };
        hits.push(HitRegion { rect: RectF { h: r.h - FOOT_H, ..r }, action: Action::Clip(ClipAction::Copy(it.id)), drag: false });
        match it.kind {
            ClipKind::Image => match self.thumbs.get(&it.id) {
                Some(b) => p.image(b, RectF { x: r.x + 4.0, y: r.y + 4.0, w: r.w - 8.0, h: r.h - FOOT_H - 6.0 }, CARD_R - 4.0),
                None => p.icon(GLYPH_IMAGE, body, 22.0, theme.subtext),
            },
            ClipKind::Text | ClipKind::Link if it.private => {
                p.icon(GLYPH_LOCK, RectF { w: 20.0, h: 20.0, ..body }, 14.0, theme.accent_ink());
                let dots = TextStyle { size: 16.0, weight: 700, color: theme.text, ..TextStyle::default() };
                p.text(&"\u{2022}".repeat(8), RectF { y: body.y + 28.0, h: 22.0, ..body }, &dots);
                let st = TextStyle { size: 11.0, color: theme.subtext, ellipsis: false, ..TextStyle::default() };
                p.text(tr("Hidden (password). Click to copy it again."), RectF { y: body.y + 54.0, h: body.h - 54.0, ..body }, &st);
            }
            ClipKind::Text => {
                let st = TextStyle { size: 12.0, color: theme.text, ellipsis: false, ..TextStyle::default() };
                from_top(p, preview_text(it.text.as_deref().unwrap_or("")), body, &st);
            }
            ClipKind::Link => {
                let url = preview_text(it.text.as_deref().unwrap_or(""));
                p.icon(GLYPH_LINK, RectF { w: 20.0, h: 20.0, ..body }, 14.0, theme.accent_ink());
                let host = TextStyle { size: 13.0, weight: 700, color: theme.text, ..TextStyle::default() };
                p.text(link_host(url), RectF { y: body.y + 24.0, h: 20.0, ..body }, &host);
                let st = TextStyle { size: 11.0, color: theme.accent_ink(), ellipsis: false, ..TextStyle::default() };
                from_top(p, url, RectF { y: body.y + 48.0, h: body.h - 48.0, ..body }, &st);
            }
            ClipKind::Files => {
                let icon = RectF { x: body.x, y: body.y, w: 32.0, h: 32.0 };
                match self.thumbs.get(&it.id) {
                    Some(b) => p.image(b, icon, 0.0),
                    None => p.icon(GLYPH_FILES, icon, 22.0, theme.accent_ink()),
                }
                let first = it.files.first().map_or("", |f| file_name(f));
                let name = TextStyle { size: 12.0, weight: 600, color: theme.text, ellipsis: false, ..TextStyle::default() };
                let more = it.files.len() > 1;
                from_top(p, first, RectF { y: body.y + 40.0, h: body.h - 40.0 - if more { 18.0 } else { 0.0 }, ..body }, &name);
                if more {
                    let more = trf("+{} more", &[&(it.files.len() - 1)]);
                    let st = TextStyle { size: 11.0, color: theme.subtext, ..TextStyle::default() };
                    p.text(&more, RectF { y: body.y + body.h - 16.0, h: 16.0, ..body }, &st);
                }
            }
        }
        // Footer: kind + age, pin and delete.
        let foot = RectF { x: r.x + 10.0, y: r.y + r.h - FOOT_H, w: r.w - 14.0, h: FOOT_H - 4.0 };
        let glyph = match it.kind {
            ClipKind::Text => GLYPH_TEXT,
            ClipKind::Link => GLYPH_LINK,
            ClipKind::Image => GLYPH_IMAGE,
            ClipKind::Files => GLYPH_FILES,
        };
        p.icon(glyph, RectF { w: 14.0, ..foot }, 10.0, theme.subtext);
        let age = TextStyle { size: 10.5, weight: 600, color: theme.subtext, ..TextStyle::default() };
        p.text(&relative_time(now, it.at_ms), RectF { x: foot.x + 18.0, w: 40.0, ..foot }, &age);
        let del = RectF { x: foot.x + foot.w - 22.0, w: 22.0, ..foot };
        p.icon(GLYPH_DELETE, del, 11.0, theme.subtext);
        hits.push(HitRegion { rect: del, action: Action::Clip(ClipAction::Delete(it.id)), drag: false });
        let pin = RectF { x: del.x - 24.0, ..del };
        let (g, c) = if it.pinned { (GLYPH_PINNED, theme.accent_ink()) } else { (GLYPH_PIN, theme.subtext) };
        p.icon(g, pin, 11.0, c);
        hits.push(HitRegion { rect: pin, action: Action::Clip(ClipAction::Pin(it.id, !it.pinned)), drag: false });
        if let Some((_, outcome, _)) = self.flash.filter(|(id, _, at)| *id == it.id && still(*at, tick_ms(), FLASH_MS)) {
            self.draw_outcome(p, r, outcome);
        }
    }

    /// Over a card just clicked: whether it was copied, pasted, or not.
    fn draw_outcome(&self, p: &mut Painter, r: RectF, outcome: Outcome) {
        let theme = p.theme.clone();
        let (glyph, words, color) = match outcome {
            Outcome::Copied => (GLYPH_CHECK, tr("Copied"), theme.accent),
            Outcome::PasteRequested => (GLYPH_CHECK, tr("Paste shortcut sent"), theme.accent),
            Outcome::PasteFailed => (GLYPH_ERROR, tr("Copied; paste failed"), DANGER),
            Outcome::Failed => (GLYPH_ERROR, tr("Couldn't copy"), DANGER),
        };
        p.round_rect(r, CARD_R, Rgba(theme.tint.0, theme.tint.1, theme.tint.2, 0xE6));
        p.round_rect(r, CARD_R, faint(color, 0x22));
        let mid = r.y + r.h / 2.0;
        p.icon(glyph, RectF { y: mid - 30.0, h: 28.0, ..r }, 22.0, color);
        let st = TextStyle { size: 12.5, weight: 700, color, align: Align::Center, ..TextStyle::default() };
        p.text(words, RectF { x: r.x + 6.0, y: mid + 2.0, w: r.w - 12.0, h: 18.0 }, &st);
    }

    /// A round arrow over the strip's end, `dir` -1 or 1, paging along it.
    fn draw_arrow(&self, p: &mut Painter, strip: RectF, dir: i8, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let x = if dir < 0 { strip.x + 4.0 } else { strip.x + strip.w - ARROW - 4.0 };
        let b = RectF { x, y: strip.y + (strip.h - FOOT_H - ARROW) / 2.0, w: ARROW, h: ARROW };
        p.round_rect(b, ARROW / 2.0, Rgba(theme.tint.0, theme.tint.1, theme.tint.2, 0xF0));
        p.round_rect_stroke(b, ARROW / 2.0, 1.0, faint(theme.text, 0x30));
        p.icon(if dir < 0 { GLYPH_LEFT } else { GLYPH_RIGHT }, b, 11.0, theme.text);
        hits.push(HitRegion { rect: b, action: Action::Clip(ClipAction::Scroll(dir)), drag: false });
    }

    /// What was just deleted or cleared, and a way to bring it back.
    fn draw_undo(&self, p: &mut Painter, strip: RectF, n: usize, hits: &mut Vec<HitRegion>) {
        let words = if n == 1 { tr("Deleted").to_string() } else { trf("{} cleared", &[&n]) };
        undo::pill(p, strip, &words, Action::Clip(ClipAction::Undo), hits);
    }

    fn draw_empty(&self, p: &mut Painter, r: RectF) {
        let theme = p.theme.clone();
        let mid = r.y + r.h / 2.0;
        p.icon(GLYPH_EMPTY, RectF { y: mid - 46.0, h: 30.0, ..r }, 22.0, theme.subtext);
        let (title, sub) = if self.search.text.is_empty() {
            (tr("Nothing copied yet"), tr("Copy text, links, pictures or files and they show up here"))
        } else {
            (tr("No matches"), tr("Try another word, or another tab"))
        };
        let t = TextStyle { size: 14.0, weight: 700, color: theme.text, align: Align::Center, ..TextStyle::default() };
        p.text(title, RectF { y: mid - 10.0, h: 20.0, ..r }, &t);
        let s = TextStyle { size: 12.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
        p.text(sub, RectF { y: mid + 12.0, h: 18.0, ..r }, &s);
    }
}

impl Panel for ClipPanel {
    fn id(&self) -> PanelId {
        PanelId::Clipboard
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        self.thumbs_active = true;
        self.notify = Some(ctx.tx.clone());
        self.prepare_worker(ctx.tx);
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.thumbs_active = false;
        self.bad_thumbs.clear();
        self.search.release();
        self.clear_armed = None;
        self.flash = None;
        self.forget_undo();
        self.save();
    }

    fn tick_ms(&self) -> Option<u32> {
        // Drawn until each has run out and gone from the panel (see `draw`).
        (self.flash.is_some() || self.undo.is_held() || self.clear_armed.is_some()).then_some(TICK_MS)
    }

    fn draw(&mut self, p: &mut Painter, mut area: RectF, hits: &mut Vec<HitRegion>) {
        if self.history_problem {
            let button = RectF { x: area.x + area.w - 74.0, w: 74.0, h: 22.0, ..area };
            let caption = if self.history_pending.is_none() { k!("Clipboard history could not be saved.") } else { k!("Retrying Clipboard history…") };
            p.text(tr(caption), RectF { w: (area.w - 82.0).max(0.0), h: 22.0, ..area }, &TextStyle { size: 11.0, color: p.theme.text, ..TextStyle::default() });
            if self.history_pending.is_none() {
                p.round_rect(button, 8.0, faint(p.theme.accent, 0x32));
                p.text(tr("Retry"), button, &TextStyle { size: 11.0, color: p.theme.text, align: Align::Center, ..TextStyle::default() });
                hits.push(HitRegion { rect: button, action: Action::Clip(ClipAction::RetrySave), drag: false });
            }
            area.y += 26.0;
            area.h = (area.h - 26.0).max(0.0);
        }
        // What has run out goes.
        let now_tick = tick_ms();
        if self.clear_armed.is_some_and(|t| !still(t, now_tick, CLEAR_CONFIRM_MS + 1)) {
            self.clear_armed = None;
        }
        if self.flash.is_some_and(|(_, _, at)| !still(at, now_tick, FLASH_MS)) {
            self.flash = None;
        }
        if let Some(removed) = self.undo.expire(now_tick) {
            self.forget(removed);
        }
        let head = RectF { h: HEAD_H, ..area };
        self.draw_head(p, head, hits);
        let strip = RectF { y: area.y + HEAD_H + 10.0, h: area.h - HEAD_H - 12.0, ..area };
        self.strip_w = strip.w;
        self.matches.refresh(&self.store, self.tab, &self.search.text);
        let shown = &self.matches.indices;
        let undo = self.undo.count();
        if shown.is_empty() {
            self.draw_empty(p, strip);
            if let Some(n) = undo {
                self.draw_undo(p, strip, n, hits);
            }
            return;
        }
        self.scroll = clamp_scroll(self.scroll, shown.len(), CARD_W, CARD_GAP, strip.w);
        let most = clamp_scroll(f32::MAX, shown.len(), CARD_W, CARD_GAP, strip.w);
        let now = now_unix_ms();
        p.push_clip(strip);
        let mut previews = Vec::new();
        let demand = self.thumbs_active && !self.thumbs_busy;
        for (i, at) in shown.iter().enumerate() {
            let x = strip.x + i as f32 * (CARD_W + CARD_GAP) - self.scroll;
            if x + CARD_W < strip.x || x > strip.x + strip.w {
                continue;
            }
            let item = &self.store.items[*at];
            if demand && previews.len() < MAX_THUMBS && !self.thumbs.contains_key(&item.id) && !self.bad_thumbs.contains(&item.id) {
                let source = match item.kind {
                    ClipKind::Image => item.image_file.clone().map(Preview::Image),
                    ClipKind::Files => item.files.first().cloned().map(Preview::File),
                    _ => None,
                };
                if let Some(source) = source {
                    previews.push((item.id, source));
                }
            }
            let start = hits.len();
            self.draw_card(p, RectF { x, w: CARD_W, ..strip }, item, now, hits);
            let card_hits: Vec<_> = hits
                .drain(start..)
                .filter_map(|mut hit| {
                    hit.rect = clip_to_strip(hit.rect, strip)?;
                    Some(hit)
                })
                .collect();
            hits.extend(card_hits);
        }
        if !previews.is_empty() {
            self.thumbs_busy = self.capture.as_mut().is_some_and(|worker| worker.thumbnails(previews));
        }
        p.pop_clip();
        // More cards either way: an arrow says so, and pages there.
        if self.scroll > 0.5 {
            self.draw_arrow(p, strip, -1, hits);
        }
        if self.scroll < most - 0.5 {
            self.draw_arrow(p, strip, 1, hits);
        }
        if let Some(n) = undo {
            self.draw_undo(p, strip, n, hits);
        }
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Clip(a) = a else { return false };
        match a {
            ClipAction::Tab(k) => {
                self.tab = *k;
                self.scroll = 0.0;
            }
            ClipAction::FocusSearch => self.search.focus(ctx.hwnd),
            ClipAction::Copy(id) => self.copy(*id, ctx),
            ClipAction::Pin(id, on) => {
                self.store.pin(*id, *on);
                self.dirty = true;
                self.save();
            }
            ClipAction::Delete(id) => self.take_out(&[*id]),
            ClipAction::ClearUnpinned => {
                if !clear_confirmed(self.clear_armed, tick_ms()) {
                    self.clear_armed = Some(tick_ms());
                    return true;
                }
                self.clear_armed = None;
                self.stop_pending_capture();
                let ids: Vec<u64> = self.store.items.iter().filter(|i| !i.pinned).map(|i| i.id).collect();
                self.take_out(&ids);
                self.save();
            }
            ClipAction::TogglePause => {
                self.stop_pending_capture();
                self.paused = !self.paused;
            }
            ClipAction::DragStart(id) => self.drag_out(*id),
            ClipAction::Scroll(dir) => {
                // A page, less half a card so the one cut off shows whole.
                self.scroll += *dir as f32 * (self.strip_w - CARD_W / 2.0).max(CARD_W);
            }
            ClipAction::RetrySave => self.save(),
            ClipAction::Undo => {
                if let Some(removed) = self.undo.take() {
                    undo::put_back(&mut self.store.items, removed, |a, b| a.id == b.id);
                    self.dirty = true;
                    self.save();
                }
            }
        }
        true
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        let watch = ctx.cfg.clipboard.enabled && !self.paused;
        match e {
            AppEvent::ClipboardReady => {
                if let Some(commit) = self.history.as_ref().and_then(jobs::History::take) {
                    return self.own_commit(commit);
                }
                match self.capture.as_ref().and_then(jobs::Capture::take) {
                    Some(News::Read(request, raw)) => {
                        self.capture_busy = false;
                        if let Some(next) = self.next_capture.take().filter(|_| watch) {
                            self.start_capture(ctx, next);
                        }
                        if !watch || request.generation != self.capture_generation {
                            return false;
                        }
                        let Some((captured, private)) = raw.filter(|(_, private)| !private || ctx.cfg.clipboard.capture_private) else { return false };
                        match captured {
                            Captured::Files(files) => self.capture(Content::Files(files), private, request.at_ms, ctx.dev),
                            Captured::Text(text) => self.capture(Content::Text(text), private, request.at_ms, ctx.dev),
                            Captured::Image(bytes) => {
                                if let Some(worker) = &mut self.capture {
                                    worker.image(request, bytes, private);
                                }
                                false
                            }
                        }
                    }
                    Some(News::Image(ready)) if watch && ready.request.generation == self.capture_generation => match ready.captured {
                        Some((result, private)) if !private || ctx.cfg.clipboard.capture_private => self.capture(result, private, ready.request.at_ms, ctx.dev),
                        _ => false,
                    },
                    Some(News::Thumbs(rows)) => {
                        self.thumbs_busy = false;
                        if !self.thumbs_active {
                            return false;
                        }
                        for (id, pixels) in rows {
                            if !self.store.items.iter().any(|i| i.id == id) || self.thumbs.contains_key(&id) {
                                continue;
                            }
                            match pixels.and_then(|(w, h, px)| upload_pbgra(ctx.dev, w, h, &px).ok()) {
                                Some(bmp) => self.keep_thumb(id, bmp),
                                None => {
                                    self.bad_thumbs.insert(id);
                                }
                            }
                        }
                        true
                    }
                    _ => false,
                }
            }
            AppEvent::ClipboardChanged if watch => {
                self.notify = Some(ctx.tx.clone());
                if self.max_items != ctx.cfg.clipboard.max_items {
                    self.max_items = ctx.cfg.clipboard.max_items;
                    let obsolete = self.store.set_max(self.max_items);
                    self.delete_files(obsolete);
                    self.dirty = true;
                    self.save();
                }
                let sequence = watch::sequence();
                if self.last_sequence == Some(sequence) {
                    return false;
                }
                self.last_sequence = Some(sequence);
                let request = Request { generation: self.capture_generation, sequence, private: ctx.cfg.clipboard.capture_private, at_ms: now_unix_ms() };
                if self.capture_busy {
                    self.next_capture = Some(request);
                } else {
                    self.start_capture(ctx, request);
                }
                false
            }
            _ => false,
        }
    }

    fn on_char(&mut self, c: char, ctx: &mut Ctx) -> bool {
        if !self.search.active() {
            return false;
        }
        if c == '\u{1b}' && self.search.text.is_empty() {
            self.search.release();
            return true;
        }
        // Enter copies the first card found.
        if c == '\r' {
            self.matches.refresh(&self.store, self.tab, &self.search.text);
            if let Some(id) = self.matches.indices.first().map(|&at| self.store.items[at].id) {
                self.copy(id, ctx);
            }
            return true;
        }
        self.search.type_char(c);
        self.scroll = 0.0;
        true
    }

    fn holds_open(&self) -> bool {
        self.search.has_keyboard()
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        self.scroll -= delta as f32 / 120.0 * WHEEL_STEP;
        true
    }
}

impl Drop for ClipPanel {
    fn drop(&mut self) {
        self.forget_undo();
        self.save();
    }
}

// A04: hit geometry matches the same viewport used by the renderer.
fn clip_to_strip(rect: RectF, strip: RectF) -> Option<RectF> {
    let (x, y) = (rect.x.max(strip.x), rect.y.max(strip.y));
    let (right, bottom) = ((rect.x + rect.w).min(strip.x + strip.w), (rect.y + rect.h).min(strip.y + strip.h));
    (right > x && bottom > y).then_some(RectF { x, y, w: right - x, h: bottom - y })
}

/// Text from the top of `r` down, as many whole lines as fit.
fn from_top(p: &mut Painter, s: &str, r: RectF, st: &TextStyle) {
    let line = (st.size * 1.34).ceil();
    let fit = (r.h / line).floor() * line;
    if fit <= 0.0 {
        return;
    }
    let Some(lines) = p.lines(s, r.w, st) else { return };
    p.push_clip(RectF { h: fit, ..r });
    p.draw_lines(&lines, r.x, r.y, st.color);
    p.pop_clip();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b02_reports_request_delivery_and_never_paste_completion() {
        assert_eq!(clipboard_outcome(false, || panic!("a failed copy may not paste")), Outcome::Failed);
        assert_eq!(clipboard_outcome(true, || None), Outcome::Copied);
        assert_eq!(clipboard_outcome(true, || Some(false)), Outcome::PasteFailed);
        assert_eq!(clipboard_outcome(true, || Some(true)), Outcome::PasteRequested);
    }

    #[test]
    fn a04_scrolled_card_controls_cannot_activate_from_either_gutter() {
        let strip = RectF { x: 28.0, y: 82.0, w: 504.0, h: 164.0 };
        let left = clip_to_strip(RectF { x: 14.0, y: 220.0, w: 22.0, h: 22.0 }, strip).unwrap();
        assert!(!left.contains(22.0, 230.0));
        assert!(left.contains(30.0, 230.0));
        let right = clip_to_strip(RectF { x: 526.0, y: 220.0, w: 22.0, h: 22.0 }, strip).unwrap();
        assert!(right.contains(530.0, 230.0));
        assert!(!right.contains(535.0, 230.0));
        assert!(clip_to_strip(RectF { x: 0.0, y: 50.0, w: 20.0, h: 20.0 }, strip).is_none());
    }

    #[test]
    fn relative_times_read_naturally() {
        let now = 10_000_000;
        assert_eq!(relative_time(now, now - 5_000), "now");
        assert_eq!(relative_time(now, now - 3 * 60_000), "3m");
        assert_eq!(relative_time(now, now - 5 * 3_600_000), "5h");
        assert_eq!(relative_time(now + 3 * 86_400_000, now), "3d");
        assert_eq!(relative_time(now, now + 1_000), "now", "clock skew");
    }

    #[test]
    fn scroll_stays_within_the_strip() {
        // 5 cards of 100 + 10 gap = 540 wide content; 300 view.
        assert_eq!(clamp_scroll(-50.0, 5, 100.0, 10.0, 300.0), 0.0);
        assert_eq!(clamp_scroll(1000.0, 5, 100.0, 10.0, 300.0), 240.0);
        assert_eq!(clamp_scroll(100.0, 5, 100.0, 10.0, 300.0), 100.0);
        assert_eq!(clamp_scroll(100.0, 2, 100.0, 10.0, 300.0), 0.0, "fits: no scroll");
    }

    #[test]
    fn clear_needs_a_second_click_soon_after_the_first() {
        assert!(!clear_confirmed(None, 5_000));
        assert!(clear_confirmed(Some(5_000), 6_000));
        assert!(!clear_confirmed(Some(5_000), 5_000 + CLEAR_CONFIRM_MS + 1));
    }

    #[test]
    fn each_tab_counts_its_own() {
        let it = |kind| ClipItem { id: 0, kind, text: None, files: vec![], image_file: None, pinned: false, at_ms: 0, private: false };
        assert_eq!(counts(&[it(ClipKind::Text), it(ClipKind::Link), it(ClipKind::Text), it(ClipKind::Files)]), [4, 2, 1, 0, 1]);
        assert!(still(1_000, 2_000, FLASH_MS) && !still(1_000, 1_000 + FLASH_MS, FLASH_MS));
    }

    #[test]
    fn card_preview_is_bounded_without_breaking_utf8() {
        let text = "🦀".repeat(450);
        assert_eq!(preview_text(&text).chars().count(), 400);
        assert_eq!(preview_text("  short  "), "short");
    }

    #[test]
    fn link_host_strips_scheme_path_and_www() {
        assert_eq!(link_host("https://www.example.com/a/b?c"), "example.com");
        assert_eq!(link_host("http://x.y:8080"), "x.y:8080");
        assert_eq!(link_host("https://sub.site.io"), "sub.site.io");
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_clipboard() {
        use crate::ui::painter::shot;
        let now = now_unix_ms();
        let item = |id: u64, kind, text: &str, ago: i64, pinned| ClipItem {
            id,
            kind,
            text: Some(text.into()),
            files: Vec::new(),
            image_file: None,
            pinned,
            at_ms: now - ago * 60_000,
            private: false,
        };
        let mut c = ClipPanel::new();
        c.store = ClipStore::new(50);
        c.store.items = vec![
            item(1, ClipKind::Text, "Bread, olive oil, tomatoes and two lemons for Friday", 1, false),
            ClipItem { text: None, image_file: Some("x".into()), ..item(2, ClipKind::Image, "", 6, false) },
            item(3, ClipKind::Link, "https://github.com/movlution/Deskmate-Rust", 14, true),
            ClipItem { text: None, files: vec!["D:\\Trip\\Plan.pdf".into()], ..item(4, ClipKind::Files, "", 50, false) },
            item(5, ClipKind::Text, "The train leaves at 9:42 from platform 3", 200, false),
        ];
        shot::tab(PanelId::Clipboard, |p, area, hits| {
            c.thumbs.insert(2, shot::landscape(p, 320, 200, 1));
            c.draw(p, area, hits);
        });
        let cfg = crate::config::Config::default();
        shot::themed("clipboard-light-semantics", 560, 260, &cfg.themes["light"], |p| {
            c.thumbs.insert(2, shot::landscape(p, 320, 200, 1));
            c.draw(p, RectF { x: 16.0, y: 20.0, w: 528.0, h: 220.0 }, &mut Vec::new());
        });
    }

    /// A card just copied, one that couldn't be, the undo after a delete,
    /// recording paused and the strip scrolled along: arrows both ways.
    #[test]
    #[ignore = "a picture to look at"]
    fn picture_clipboard_feedback() {
        use crate::ui::painter::shot;
        let now = now_unix_ms();
        let item = |id: u64, text: &str, pinned| ClipItem {
            id,
            kind: ClipKind::Text,
            text: Some(text.into()),
            files: Vec::new(),
            image_file: None,
            pinned,
            at_ms: now - id as i64 * 60_000,
            private: false,
        };
        let mut c = ClipPanel::new();
        c.store = ClipStore::new(50);
        c.store.items = (1..=9).map(|i| item(i, "Meeting notes: send the slides to the team before lunch on Thursday, please", i == 3)).collect();
        c.paused = true;
        c.scroll = 150.0;
        c.flash = Some((3, Outcome::Copied, tick_ms()));
        c.undo.hold(vec![(0, item(10, "gone", false))], tick_ms());
        shot::tab_as("clipboard-feedback", PanelId::Clipboard, |p, area, hits| c.draw(p, area, hits));
        c.scroll = 0.0;
        c.flash = Some((2, Outcome::Failed, tick_ms()));
        c.undo.take();
        c.paused = false;
        shot::tab_as("clipboard-failed", PanelId::Clipboard, |p, area, hits| c.draw(p, area, hits));
    }
}
