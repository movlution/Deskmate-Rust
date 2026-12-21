//! Clipboard workers send only owned data to the window. The UI never waits
//! for a clipboard owner/WIC during capture or serializes history on a paint.
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

use super::imaging;
use super::store::{ClipItem, ClipStore, MAX_IMAGE_BYTES};
use super::watch::{self, Captured};
use crate::events::{AppEvent, EventSender};
use crate::kept;
use crate::platform::shell::icons::icon_pixels;
use crate::{log, render::image::decode_pixels};

pub(super) type Pixels = (u32, u32, Vec<u8>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Request {
    pub generation: u64,
    pub sequence: u32,
    pub private: bool,
    pub at_ms: i64,
}

pub(super) enum Content {
    Files(Vec<String>),
    Text(String),
    Image(Image),
}

/// A prepared image not yet accepted by the panel. A late or opted-out
/// result must not leave a picture on disk or enter history.
pub(super) struct Image {
    path: Option<PathBuf>,
    name: String,
    len: u64,
    pixels: Option<Pixels>,
}

impl Image {
    pub fn accept(mut self) -> (String, u64, Option<Pixels>) {
        let _ = self.path.take();
        (std::mem::take(&mut self.name), self.len, self.pixels.take())
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub(super) struct Ready {
    pub request: Request,
    pub captured: Option<(Content, bool)>,
}

pub(super) enum Preview {
    Image(String),
    File(String),
}

pub(super) enum News {
    Read(Request, Option<(Captured, bool)>),
    Image(Ready),
    Thumbs(Vec<(u64, Option<Pixels>)>),
}

/// One running job, one waiting request, and at most two results. The small
/// clipboard snapshot, image conversion and potentially slow Shell lookups
/// never wait for one another.
struct Lane<I, O> {
    ask: SyncSender<I>,
    ready: Receiver<O>,
}

impl<I: Send + 'static, O: Send + 'static> Lane<I, O> {
    fn start(name: &str, notify: impl Fn() + Send + 'static, run: impl Fn(I) -> O + Send + 'static) -> io::Result<Self> {
        let (ask, rx) = mpsc::sync_channel(1);
        let (out, ready) = mpsc::sync_channel(2);
        thread::Builder::new().name(name.into()).spawn(move || {
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            while let Ok(input) = rx.recv() {
                if out.send(run(input)).is_err() {
                    break;
                }
                notify();
            }
            if com {
                unsafe { CoUninitialize() };
            }
        })?;
        Ok(Self { ask, ready })
    }

    fn request(&self, input: I) -> bool {
        self.ask.try_send(input).is_ok()
    }

    fn take(&self) -> Option<O> {
        self.ready.try_recv().ok()
    }
}

type ImageRequest = (Request, Vec<u8>, bool);
type ThumbRequest = Vec<(u64, Preview)>;

pub(super) struct Capture {
    tx: EventSender,
    root: PathBuf,
    thumb_px: u32,
    read: Lane<Request, News>,
    images: Option<Lane<ImageRequest, News>>,
    thumbs: Option<Lane<ThumbRequest, News>>,
}

fn wake(tx: EventSender) -> impl Fn() {
    move || tx.send(AppEvent::ClipboardReady)
}

impl Capture {
    pub fn start(tx: EventSender, root: PathBuf, thumb_px: u32) -> io::Result<Self> {
        let hwnd = tx.clone();
        let read = Lane::start("clipboard-read", wake(tx.clone()), move |request: Request| News::Read(request, watch::read(hwnd.hwnd(), request.sequence, request.private)))?;
        Ok(Self { tx, root, thumb_px, read, images: None, thumbs: None })
    }

    pub fn request(&self, request: Request) -> bool {
        self.read.request(request)
    }

    pub fn image(&mut self, request: Request, bytes: Vec<u8>, private: bool) {
        if self.images.is_none() {
            let (root, thumb_px) = (self.root.clone(), self.thumb_px);
            self.images = Lane::start("clipboard-images", wake(self.tx.clone()), move |(request, bytes, private): ImageRequest| {
                let captured = prepare_image(&root, &bytes, request, thumb_px).map(|image| (Content::Image(image), private));
                News::Image(Ready { request, captured })
            })
            .inspect_err(|e| log::debug(&format!("clipboard image worker failed: {e}")))
            .ok();
        }
        if let Some(images) = &self.images
            && !images.request((request, bytes, private))
        {
            log::debug("clipboard image skipped: processing queue full");
        }
    }

    pub fn thumbnails(&mut self, rows: ThumbRequest) -> bool {
        if self.thumbs.is_none() {
            let (root, thumb_px) = (self.root.clone(), self.thumb_px);
            self.thumbs = Lane::start("clipboard-thumbs", wake(self.tx.clone()), move |rows: ThumbRequest| {
                News::Thumbs(
                    rows.into_iter()
                        .map(|(id, source)| {
                            let pixels = match source {
                                Preview::Image(name) => image_path(&root, &name).and_then(|path| std::fs::read(path).ok()).and_then(|bytes| decode_pixels(&bytes, thumb_px).ok()),
                                Preview::File(path) => icon_pixels(&path, 32).ok(),
                            };
                            (id, pixels)
                        })
                        .collect(),
                )
            })
            .inspect_err(|e| log::debug(&format!("clipboard preview worker failed: {e}")))
            .ok();
        }
        self.thumbs.as_ref().is_some_and(|thumbs| thumbs.request(rows))
    }

    pub fn take(&self) -> Option<News> {
        self.read.take().or_else(|| self.images.as_ref().and_then(Lane::take)).or_else(|| self.thumbs.as_ref().and_then(Lane::take))
    }
}

/// Only filenames generated in the clipboard image directory, not paths
/// embedded in a damaged or otherwise unexpected history file.
pub(super) fn image_path(root: &Path, name: &str) -> Option<PathBuf> {
    let stem = name.strip_suffix(".png")?;
    (!stem.is_empty() && stem.bytes().all(|b| b.is_ascii_digit() || b == b'-')).then(|| root.join("images").join(name))
}

fn prepare_image(root: &Path, bytes: &[u8], request: Request, thumb_px: u32) -> Option<Image> {
    let png = imaging::to_png(bytes).inspect_err(|e| log::debug(&format!("clipboard image skipped: {e}"))).ok()?;
    if png.len() > MAX_IMAGE_BYTES {
        return None;
    }
    // Discarded work can outlive a replacement panel. A unique file name and
    // create_new prevent it from touching any file accepted by that panel.
    let name = format!("{}-{}-{}.png", std::process::id(), request.at_ms, request.sequence);
    let path = image_path(root, &name)?;
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).inspect_err(|e| log::debug(&format!("clipboard image save failed: {e}"))).ok()?;
    let mut image = Image { path: Some(path), name, len: png.len() as u64, pixels: None };
    let written = f.write_all(&png).and_then(|_| f.sync_all());
    drop(f);
    written.inspect_err(|e| log::debug(&format!("clipboard image save failed: {e}"))).ok()?;
    image.pixels = decode_pixels(&png, thumb_px).ok();
    Some(image)
}

struct Snapshot {
    ticket: u64,
    items: Vec<ClipItem>,
}

#[derive(Default)]
struct Queue {
    latest: Option<Snapshot>,
    obsolete: HashSet<String>,
    requested: bool,
    closing: bool,
}

impl Queue {
    fn submit(&mut self, ticket: u64, items: Vec<ClipItem>, obsolete: Vec<String>) {
        self.latest = Some(Snapshot { ticket, items });
        self.obsolete.extend(obsolete);
        self.requested = true;
    }

    fn retain_after_failure(&mut self, attempt: Snapshot, obsolete: HashSet<String>) {
        // A newer submitted snapshot supersedes the failed one. Deletions
        // from either attempt still wait for a successful commit.
        if self.latest.is_none() {
            self.latest = Some(attempt);
        }
        self.obsolete.extend(obsolete);
    }
}

pub(super) struct Committed {
    pub ticket: u64,
    pub saved: bool,
}

/// History serialization, atomic commit and obsolete image removal always
/// run in order on a separate writer. A failed attempt waits for Retry, a
/// newer submission, or a final shutdown attempt; it cannot busy-loop.
pub(super) struct History {
    state: Arc<(Mutex<Queue>, Condvar)>,
    replies: Receiver<Committed>,
    thread: Option<JoinHandle<()>>,
}

impl History {
    pub fn start(root: PathBuf, tx: Option<EventSender>) -> io::Result<Self> {
        let state = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
        let read = state.clone();
        let (out, replies) = mpsc::channel();
        let thread = thread::Builder::new().name("clipboard-history".into()).spawn(move || {
            write_history(&root, &read, |result| {
                if out.send(result).is_ok()
                    && let Some(tx) = &tx
                {
                    tx.send(AppEvent::ClipboardReady);
                }
            })
        })?;
        Ok(Self { state, replies, thread: Some(thread) })
    }

    pub fn submit(&self, ticket: u64, items: Vec<ClipItem>, obsolete: Vec<String>) {
        let (queue, wake) = &*self.state;
        queue.lock().unwrap_or_else(|e| e.into_inner()).submit(ticket, items, obsolete);
        wake.notify_one();
    }

    pub fn take(&self) -> Option<Committed> {
        self.replies.try_recv().ok()
    }
}

impl Drop for History {
    fn drop(&mut self) {
        let (queue, wake) = &*self.state;
        queue.lock().unwrap_or_else(|e| e.into_inner()).closing = true;
        wake.notify_one();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn write_history(root: &Path, state: &(Mutex<Queue>, Condvar), mut reply: impl FnMut(Committed)) {
    let (queue, wake) = state;
    let history = root.join("history.json");
    let mut base = None;
    loop {
        let mut pending = wake.wait_while(queue.lock().unwrap_or_else(|e| e.into_inner()), |q| !q.requested && !q.closing).unwrap_or_else(|e| e.into_inner());
        let Some(snapshot) = pending.latest.take() else { return };
        let obsolete = std::mem::take(&mut pending.obsolete);
        let final_try = pending.closing;
        pending.requested = false;
        drop(pending);
        let ticket = snapshot.ticket;
        let result = (|| {
            if base.is_none() {
                base = Some(kept::Snapshot::load::<Vec<ClipItem>>(&history)?.0);
            }
            ClipStore::save_items(&history, &snapshot.items, base.as_mut().expect("loaded history snapshot"))
        })();
        let saved = match result {
            Ok(()) => {
                for f in obsolete {
                    if !snapshot.items.iter().any(|i| i.image_file.as_ref() == Some(&f))
                        && let Some(path) = image_path(root, &f)
                    {
                        let _ = std::fs::remove_file(path);
                    }
                }
                true
            }
            Err(e) => {
                // Conflicts keep the baseline, including on explicit Retry.
                log::debug(&format!("clipboard save failed: {e:?}"));
                queue.lock().unwrap_or_else(|e| e.into_inner()).retain_after_failure(snapshot, obsolete);
                false
            }
        };
        reply(Committed { ticket, saved });
        if final_try {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_paths_accept_old_and_new_filenames_but_only_inside_images() {
        let root = Path::new("clipboard");
        assert_eq!(image_path(root, "13.png"), Some(root.join("images").join("13.png")));
        assert!(image_path(root, "3904-1723390033-16.png").is_some());
        for name in ["../1.png", r"..\1.png", r"C:\1.png", "13.png:stream", "notes.json"] {
            assert!(image_path(root, name).is_none());
        }
    }

    #[test]
    fn failed_history_write_keeps_image_until_latest_retry_commits() {
        use std::time::Duration;
        let dir = kept::test_file("clip-history-commit");
        let images = dir.join("images");
        std::fs::create_dir_all(&images).unwrap();
        let image = images.join("1.png");
        std::fs::write(&image, b"fixture").unwrap();
        let blocked = dir.join("history.json");
        std::fs::create_dir(&blocked).unwrap(); // fail without touching user files
        let history = History::start(dir.clone(), None).unwrap();
        history.submit(1, vec![], vec!["1.png".into()]);
        let failed = history.replies.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!((failed.ticket, failed.saved), (1, false));
        assert!(image.exists(), "image still referenced by potentially old history");
        std::fs::remove_dir(&blocked).unwrap();
        history.submit(2, vec![], vec![]);
        let saved = history.replies.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!((saved.ticket, saved.saved), (2, true));
        assert!(blocked.exists());
        assert!(!image.exists());
        drop(history);
        std::fs::remove_file(&blocked).unwrap();
        std::fs::remove_dir(&images).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn three_new_requests_finish_while_another_lane_is_blocked() {
        use std::time::Duration;
        let (started, entered) = mpsc::channel();
        let (release, hold) = mpsc::channel();
        let thumbs = Lane::start(
            "fake-thumbs",
            || {},
            move |n| {
                started.send(()).unwrap();
                hold.recv().unwrap();
                n
            },
        )
        .unwrap();
        assert!(thumbs.request(7));
        entered.recv_timeout(Duration::from_secs(3)).unwrap();
        let reads = Lane::start("fake-clipboard", || {}, |n| n).unwrap();
        for id in [1, 2, 3] {
            assert!(reads.request(id));
            assert_eq!(reads.ready.recv_timeout(Duration::from_secs(3)).unwrap(), id);
        }
        assert!(thumbs.take().is_none());
        release.send(()).unwrap();
        assert_eq!(thumbs.ready.recv_timeout(Duration::from_secs(3)).unwrap(), 7);
    }

    #[test]
    fn history_keeps_the_latest_snapshot_without_losing_older_cleanup() {
        let mut queue = Queue::default();
        let item = |id| ClipItem {
            id,
            kind: super::super::store::ClipKind::Text,
            text: Some("sample".into()),
            files: Vec::new(),
            image_file: None,
            pinned: false,
            at_ms: 0,
            private: false,
        };
        queue.submit(1, vec![item(1)], vec!["older.png".into()]);
        queue.submit(2, vec![item(2)], vec!["newer.png".into()]);
        assert_eq!(queue.latest.take().unwrap().items[0].id, 2);
        assert!(queue.obsolete.contains("older.png"));
        assert!(queue.obsolete.contains("newer.png"));
    }
}
