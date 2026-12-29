//! The only media in Notes Preview: explicitly pasted local images and
//! deliberately activated HTTP(S) links. This module never fetches a URL.

use std::net::Ipv6Addr;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{w, HSTRING};

use super::*;
use crate::notes::attachments::{AttachmentId, ImageStore};
use crate::render::device::RenderDevice;
use crate::render::image::{decode_pixels, upload_pbgra};

pub(super) const VISIBLE_IMAGE_LIMIT: usize = 8;
const CACHE_LIMIT: usize = VISIBLE_IMAGE_LIMIT;
const READ_QUEUE: usize = 4;
const PREVIEW_PIXELS: u32 = 512;
const MAX_LINK_BYTES: usize = 2048;
const MAX_LINKS_PER_LINE: usize = 12;
const PHOTO: char = '\u{EB9F}';

pub(super) fn image_id(raw: &str) -> Option<AttachmentId> {
    let id = raw.trim().strip_prefix("![](deskmate-attachment:")?.strip_suffix(')')?;
    AttachmentId::parse(id)
}

// Deliberately conservative authority syntax. Local paths, UNC paths,
// protocol-relative URLs, credentials, other schemes and control characters
// are all ineligible, even if Windows might otherwise open them.
pub(super) fn safe_web_url(raw: &str) -> bool {
    if raw.len() > MAX_LINK_BYTES
        || !raw.is_ascii()
        || raw.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || matches!(b, b'\\' | b'<' | b'>' | b'"' | b'\'' | b'|' | b'\x60'))
    {
        return false;
    }
    let rest = if raw.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://")) {
        &raw[8..]
    } else if raw.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://")) {
        &raw[7..]
    } else {
        return false;
    };
    let host_port = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if host_port.is_empty() || host_port.contains('@') {
        return false;
    }
    let valid_port = |port: &str| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok_and(|p| p > 0);
    if let Some(rest) = host_port.strip_prefix('[') {
        let Some((host, port)) = rest.split_once(']') else { return false };
        return host.parse::<Ipv6Addr>().is_ok() && (port.is_empty() || port.strip_prefix(':').is_some_and(valid_port));
    }
    let (host, port) = host_port.split_once(':').map_or((host_port, None), |(host, p)| (host, Some(p)));
    let host = host.strip_suffix('.').unwrap_or(host);
    !host.is_empty()
        && host.len() <= 253
        && port.is_none_or(valid_port)
        && host.split('.').all(|label| {
            !label.is_empty() && label.len() <= 63 && !label.starts_with('-') && !label.ends_with('-') && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

pub(super) fn web_ranges(line: &str) -> Vec<Range<usize>> {
    let mut hits = Vec::new();
    let mut at = 0;
    for token in line.split_inclusive(char::is_whitespace) {
        let word = token.trim_end();
        let lead = word.trim_start_matches(['(', '[', '"', '<']);
        if lead.len() > MAX_LINK_BYTES + 8 {
            at += token.len();
            continue;
        }
        let mut candidate = lead.trim_end_matches(['.', ',', ';', '!', '"', '>']);
        let extra = candidate.bytes().filter(|&b| b == b')').count().saturating_sub(candidate.bytes().filter(|&b| b == b'(').count());
        let trim = candidate.bytes().rev().take_while(|&b| b == b')').count().min(extra);
        candidate = &candidate[..candidate.len() - trim];
        if candidate.ends_with(']') && candidate.bytes().filter(|&b| b == b']').count() > candidate.bytes().filter(|&b| b == b'[').count() {
            candidate = &candidate[..candidate.len() - 1];
        }
        if safe_web_url(candidate) {
            let start = at + word.len() - lead.len();
            hits.push(start..start + candidate.len());
            if hits.len() == MAX_LINKS_PER_LINE {
                break;
            }
        }
        at += token.len();
    }
    hits
}

/// Validate the exact current note/revision and Preview mode *before*
/// calling the opener. Tests exercise this production seam without a shell.
pub(super) fn activate_link(text: &str, preview: bool, current: (usize, u64), action: &NoteAction, open: impl FnOnce(&str) -> bool) -> bool {
    let NoteAction::OpenWebLink { note, revision, at, link } = action else { return false };
    preview && (*note, *revision) == current && super::format_ui::preview_link_at(text, *at, *link).is_some_and(|url| open(&url))
}

/// Called solely after the user activates a still-valid preview link.
/// No surface draws, edit mode, loading, or attachment lookup can reach this.
pub(super) fn open_web(hwnd: HWND, url: &str) -> bool {
    if !safe_web_url(url) {
        return false;
    }
    let h = unsafe { ShellExecuteW(Some(hwnd), w!("open"), &HSTRING::from(url), None, None, SW_SHOWNORMAL) };
    h.0 as isize > 32
}

type Pixels = (u32, u32, Vec<u8>);

struct Worker {
    send: SyncSender<AttachmentId>,
    replies: Receiver<(AttachmentId, Option<Pixels>)>,
}

impl Worker {
    fn start(path: &Path, notify: EventSender) -> Option<Self> {
        let store = ImageStore::for_notes_file(path).ok()?;
        let (send, requests) = mpsc::sync_channel::<AttachmentId>(READ_QUEUE);
        let (done, replies) = mpsc::channel();
        std::thread::Builder::new()
            .name("notes-image-preview".into())
            .spawn(move || {
                let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                while let Ok(id) = requests.recv() {
                    let image = if com.is_ok() { store.load(id).ok().and_then(|payload| decode_pixels(&payload.data, PREVIEW_PIXELS).ok()) } else { None };
                    if done.send((id, image)).is_err() {
                        break;
                    }
                    notify.send(AppEvent::NotesReady);
                }
                if com.is_ok() {
                    unsafe { CoUninitialize() };
                }
            })
            .ok()?;
        Some(Self { send, replies })
    }
}

#[derive(Clone)]
enum Status {
    Deferred,
    Loading,
    Ready(ID2D1Bitmap1, u32, u32),
    Unavailable,
}

struct Cached {
    id: AttachmentId,
    last_use: u64,
    status: Status,
}

#[derive(Default)]
pub(super) struct MediaView {
    worker: Option<Worker>,
    source: Option<(PathBuf, EventSender)>,
    used: u64,
    cache: Vec<Cached>,
}

impl MediaView {
    pub(super) fn loading(&self) -> bool { self.cache.iter().any(|e| matches!(e.status, Status::Loading)) }

    pub(super) fn bind(&mut self, path: &Path, notify: Option<EventSender>) {
        self.source = notify.map(|tx| (path.to_owned(), tx));
    }

    pub(super) fn finish(&mut self, dev: &RenderDevice) -> bool {
        let Some(worker) = self.worker.as_ref() else { return false };
        let mut updated = false;
        while let Ok((id, data)) = worker.replies.try_recv() {
            if let Some(entry) = self.cache.iter_mut().find(|e| e.id == id) {
                entry.status = data.and_then(|(w, h, bytes)| upload_pbgra(dev, w, h, &bytes).ok().map(|art| Status::Ready(art, w, h))).unwrap_or(Status::Unavailable);
                updated = true;
            }
        }
        updated
    }

    fn status(&mut self, id: AttachmentId, request: bool) -> Status {
        self.used = self.used.wrapping_add(1);
        if let Some(i) = self.cache.iter().position(|e| e.id == id) {
            self.cache[i].last_use = self.used;
            return self.cache[i].status.clone();
        }
        if !request {
            return Status::Deferred;
        }
        if self.worker.is_none()
            && let Some((path, notify)) = self.source.take()
        {
            self.worker = Worker::start(&path, notify);
        }
        let Some(worker) = self.worker.as_ref() else { return Status::Unavailable };
        if self.cache.len() == CACHE_LIMIT {
            let evict = self.cache.iter().enumerate().filter(|(_, row)| !matches!(row.status, Status::Loading)).min_by_key(|(_, row)| row.last_use);
            let Some((i, _)) = evict else { return Status::Loading };
            self.cache.swap_remove(i);
        }
        match worker.send.try_send(id) {
            Ok(()) => {
                self.cache.push(Cached { id, last_use: self.used, status: Status::Loading });
                Status::Loading
            }
            Err(mpsc::TrySendError::Full(_)) => Status::Loading,
            Err(mpsc::TrySendError::Disconnected(_)) => Status::Unavailable,
        }
    }

    pub(super) fn paint(&mut self, p: &mut Painter, id: AttachmentId, area: RectF, request: bool) {
        let message;
        match self.status(id, request) {
            Status::Ready(art, w, h) if w > 0 && h > 0 => {
                let scale = (area.w / w as f32).min(area.h / h as f32);
                let (w, h) = (w as f32 * scale, h as f32 * scale);
                let r = RectF { x: area.x, y: area.y + (area.h - h) / 2.0, w, h };
                p.scaled_image(&art, r);
                return;
            }
            Status::Deferred => message = tr("Scroll to view image"),
            Status::Loading => message = tr("Loading image"),
            _ => message = tr("Image unavailable"),
        }
        let tile = RectF { w: area.w.min(345.0), ..area };
        let ink = p.theme.subtext;
        p.round_rect(tile, 8.0, faint(p.theme.text, 0x12));
        p.icon(PHOTO, RectF { x: tile.x + 10.0, w: 24.0, ..tile }, 15.0, ink);
        p.text(message, RectF { x: tile.x + 40.0, w: (tile.w - 50.0).max(0.0), ..tile }, &TextStyle { size: 12.0, color: ink, ..TextStyle::default() });
    }

    #[cfg(test)]
    pub(super) fn inject_bitmap(&mut self, id: AttachmentId, art: ID2D1Bitmap1, w: u32, h: u32) {
        self.cache.retain(|row| row.id != id);
        self.cache.push(Cached { id, last_use: 0, status: Status::Ready(art, w, h) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_safe_http_and_https_authorities_qualify() {
        for url in ["https://example.test", "HTTP://sub.example.test:8080/a?q=v#section", "https://[::1]/a", "http://localhost"] {
            assert!(safe_web_url(url), "{url}");
        }
        for url in [
            "https:///site",
            "https://",
            "//example.test/path",
            "https://a@evil.test/",
            "https://example.test\\@evil.test",
            "file:///C:/docs/",
            "javascript:alert(1)",
            "data:text/html,foo",
            "ms-settings:",
            "https://a%40b.test",
            "https://a.test:0/",
            "https://a.test:65536/",
            "https://a.test:abc",
            "https://a..test",
            "https://a.test/\u{200b}",
            "https://a.test/\nelse",
            "https://a.test/\0else",
            "C:\\Users\\Public\\file.png",
        ] {
            assert!(!safe_web_url(url), "{url}");
        }
    }

    #[test]
    fn only_current_preview_hit_reaches_the_injected_opener() {
        let text = "First line\n- [ ] Read https://example.test/path";
        let at = text.find('-').unwrap();
        let action = NoteAction::OpenWebLink { note: 4, revision: 11, at, link: 0 };
        let mut opened = Vec::new();
        assert!(activate_link(text, true, (4, 11), &action, |url| {
            opened.push(url.to_owned());
            true
        }));
        for (shown, note, revision) in [(false, 4, 11), (true, 5, 11), (true, 4, 12)] {
            assert!(!activate_link(text, shown, (note, revision), &action, |_| panic!("inactive or stale link")));
        }
        assert_eq!(opened, ["https://example.test/path"]);
    }

    #[test]
    fn links_keep_exact_offsets_and_nonlocal_images_are_not_media() {
        let line = "😀 Read (https://example.test/a), then http://localhost:8080.";
        let links: Vec<_> = web_ranges(line).into_iter().map(|r| &line[r]).collect();
        assert_eq!(links, ["https://example.test/a", "http://localhost:8080"]);
        assert!(image_id("![](deskmate-attachment:0123456789abcdef0123456789abcdef)").is_some());
        for image in ["![](https://example.test/a.png)", "![](file:///a.png)", "![](deskmate-attachment:../a.png)", "![](deskmate-attachment:0123456789ABCDEF0123456789abcdef)"] {
            assert!(image_id(image).is_none(), "{image}");
        }
    }
}
