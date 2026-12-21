//! Clipboard history: newest first, pinned items kept, unpinned capped,
//! saved as JSON in the data folder (atomic temp-then-rename).

#[cfg(test)]
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use std::sync::Arc;

use crate::kept;

pub const MAX_TEXT_BYTES: usize = 1 << 20;
pub const MAX_IMAGE_BYTES: usize = 25 << 20;
pub const MAX_IMAGE_DIR_BYTES: u64 = 200 << 20;
/// All kept text together; keeps the history file small.
pub const MAX_TOTAL_TEXT_BYTES: usize = 20 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipKind {
    Text,
    Link,
    Image,
    Files,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipItem {
    pub id: u64,
    pub kind: ClipKind,
    #[serde(default, serialize_with = "write_text", deserialize_with = "read_text")]
    pub text: Option<Arc<str>>,
    pub files: Vec<String>,
    pub image_file: Option<String>,
    pub pinned: bool,
    pub at_ms: i64,
    /// Copied from a password manager or an app that asked to stay out of
    /// history: shown masked, kept encrypted on disk, never searched.
    #[serde(default)]
    pub private: bool,
}

// Keep the JSON shape unchanged while allowing cheap snapshots of long text.
fn write_text<S: serde::Serializer>(text: &Option<Arc<str>>, s: S) -> Result<S::Ok, S::Error> {
    text.as_deref().serialize(s)
}

fn read_text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Arc<str>>, D::Error> {
    Option::<String>::deserialize(d).map(|text| text.map(Arc::from))
}

#[derive(Debug, Default)]
pub struct ClipStore {
    /// Newest first.
    pub items: Vec<ClipItem>,
    max_unpinned: usize,
}

impl ClipStore {
    #[cfg(test)]
    pub fn new(max_unpinned: usize) -> Self {
        ClipStore { items: Vec::new(), max_unpinned }
    }

    /// Adds `item` as the newest. Copying the same thing again bumps the
    /// newest item instead of duplicating it. Returns image files that
    /// pruning dropped, for the caller to delete.
    #[cfg(test)]
    pub fn add(&mut self, item: ClipItem) -> Vec<String> {
        self.record(item)
    }

    /// An image may finish encoding after a later text copy. Preserve the
    /// order in which the clipboard was read rather than worker completion.
    pub fn record(&mut self, item: ClipItem) -> Vec<String> {
        let at = self.items.iter().position(|old| old.at_ms <= item.at_ms).unwrap_or(self.items.len());
        if at == 0
            && let Some(top) = self.items.first_mut()
            && same_content(top, &item)
        {
            top.at_ms = item.at_ms;
            return Vec::new();
        }
        self.items.insert(at, item);
        self.prune()
    }

    fn prune(&mut self) -> Vec<String> {
        let mut unpinned = 0;
        let mut dropped = Vec::new();
        self.items.retain(|i| {
            if i.pinned {
                return true;
            }
            unpinned += 1;
            if unpinned <= self.max_unpinned {
                return true;
            }
            dropped.extend(i.image_file.clone());
            false
        });
        self.cap_text();
        dropped
    }

    /// Drops the oldest unpinned text items until all text fits the budget.
    fn cap_text(&mut self) {
        let len = |i: &ClipItem| i.text.as_ref().map_or(0, |t| t.len());
        let mut total: usize = self.items.iter().map(len).sum();
        while total > MAX_TOTAL_TEXT_BYTES {
            let Some(at) = self.items.iter().skip(1).rposition(|i| !i.pinned && len(i) > 0).map(|p| p + 1) else { break };
            total -= len(&self.items[at]);
            self.items.remove(at);
        }
    }

    /// Changes the cap on unpinned items; returns pruned image files.
    pub fn set_max(&mut self, max_unpinned: usize) -> Vec<String> {
        self.max_unpinned = max_unpinned;
        self.prune()
    }

    pub fn pin(&mut self, id: u64, on: bool) {
        if let Some(i) = self.items.iter_mut().find(|i| i.id == id) {
            i.pinned = on;
        }
    }

    /// Removes an item; returns its image file, if any, for deletion.
    pub fn remove(&mut self, id: u64) -> Option<String> {
        let at = self.items.iter().position(|i| i.id == id)?;
        self.items.remove(at).image_file
    }

    /// Matching row indices, newest first. Called when the query or data changes.
    pub fn matching(&self, q: &str, tab: Option<ClipKind>) -> Vec<usize> {
        let q = q.trim().to_lowercase();
        self.items
            .iter()
            .enumerate()
            .filter(|(_, i)| tab.is_none_or(|t| i.kind == t))
            .filter(|(_, i)| q.is_empty() || !i.private && i.text.as_ref().is_some_and(|t| t.to_lowercase().contains(&q)) || i.files.iter().any(|f| f.to_lowercase().contains(&q)))
            .map(|(at, _)| at)
            .collect()
    }

    #[cfg(test)]
    fn search(&self, q: &str, tab: Option<ClipKind>) -> Vec<&ClipItem> {
        self.matching(q, tab).into_iter().map(|at| &self.items[at]).collect()
    }

    /// Writes `<path>.tmp`, then renames it over `path`.
    /// Private text is sealed (DPAPI) first; if sealing fails the text is
    /// left out rather than written in the clear.
    #[cfg(test)]
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let (mut snapshot, _) = kept::Snapshot::load::<Vec<ClipItem>>(path)?;
        Self::save_items(path, &self.items, &mut snapshot).map_err(|e| match e {
            kept::GuardedSaveError::Changed => io::Error::other("history changed"),
            kept::GuardedSaveError::Io(e) => e,
        })
    }

    pub fn save_items(path: &Path, items: &[ClipItem], snapshot: &mut kept::Snapshot) -> Result<(), kept::GuardedSaveError> {
        let items: Vec<ClipItem> = items
            .iter()
            .map(|i| match (&i.text, i.private) {
                (Some(t), true) => ClipItem { text: super::secret::seal(t).map(Arc::from), ..i.clone() },
                _ => i.clone(),
            })
            .collect();
        snapshot.save(path, &items)
    }

    /// A missing file gives an empty history; a damaged one is put aside
    /// first, so the next save doesn't write over it.
    pub fn load(path: &Path, max: usize) -> ClipStore {
        let items = kept::load::<Vec<ClipItem>>(path)
            .into_iter()
            .filter_map(|i| match (&i.text, i.private) {
                // Unreadable sealed text (another account) is dropped.
                (Some(t), true) => super::secret::unseal(t).map(|t| ClipItem { text: Some(t.into()), ..i }),
                _ => Some(i),
            })
            .collect();
        let mut s = ClipStore { items, max_unpinned: max };
        s.prune();
        s
    }
}

fn same_content(a: &ClipItem, b: &ClipItem) -> bool {
    a.kind == b.kind && a.private == b.private && a.text == b.text && a.files == b.files && a.kind != ClipKind::Image
}

/// `Link` for a lone http(s) URL, otherwise `Text`.
pub fn classify_text(s: &str) -> ClipKind {
    let t = s.trim();
    let url = (t.starts_with("https://") || t.starts_with("http://")) && !t.contains(char::is_whitespace);
    if url { ClipKind::Link } else { ClipKind::Text }
}

pub fn accept_text(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= MAX_TEXT_BYTES
}

/// Image files to delete, oldest unpinned first, until the rest fit `cap`.
/// Each entry is (file, bytes, pinned, copied at).
pub fn prune_images(sizes: &[(String, u64, bool, i64)], cap: u64) -> Vec<String> {
    let mut total: u64 = sizes.iter().map(|s| s.1).sum();
    let mut old: Vec<_> = sizes.iter().filter(|s| !s.2).collect();
    old.sort_by_key(|s| s.3);
    let mut out = Vec::new();
    for (file, bytes, _, _) in old {
        if total <= cap {
            break;
        }
        total -= bytes;
        out.push(file.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(id: u64, s: &str) -> ClipItem {
        ClipItem { id, kind: classify_text(s), text: Some(s.into()), files: vec![], image_file: None, pinned: false, at_ms: id as i64, private: false }
    }

    fn image(id: u64, file: &str) -> ClipItem {
        ClipItem { id, kind: ClipKind::Image, text: None, files: vec![], image_file: Some(file.into()), pinned: false, at_ms: id as i64, private: false }
    }

    fn secret(id: u64, s: &str) -> ClipItem {
        ClipItem { private: true, ..text(id, s) }
    }

    #[test]
    fn private_text_is_never_saved_as_plain_text() {
        let d = temp_dir("private");
        let path = d.join("clipboard.json");
        let mut s = ClipStore::new(10);
        s.add(secret(1, "hunter2-secret"));
        s.save(&path).unwrap();
        let raw = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
        assert!(!raw.contains("hunter2"), "{raw}");
        let back = ClipStore::load(&path, 10);
        assert_eq!(back.items[0].text.as_deref(), Some("hunter2-secret"));
        assert!(back.items[0].private);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn search_never_matches_private_text() {
        let mut s = ClipStore::new(10);
        s.add(secret(1, "hunter2"));
        assert!(s.search("hunter", None).is_empty());
        assert_eq!(s.search("", None).len(), 1, "still listed");
    }

    #[test]
    fn capture_deduplication_does_not_cross_privacy_boundaries() {
        let mut s = ClipStore::new(10);
        s.add(secret(1, "same"));
        s.add(text(2, "same"));
        assert_eq!(s.items.len(), 2);
        assert_eq!(s.search("same", None)[0].id, 2);
    }

    #[test]
    fn total_text_is_capped_oldest_unpinned_first() {
        let mut s = ClipStore::new(100);
        let big = "a".repeat(MAX_TEXT_BYTES);
        let n = (MAX_TOTAL_TEXT_BYTES / MAX_TEXT_BYTES) + 3;
        s.add(text(0, &format!("pinned{big}")));
        s.pin(0, true);
        for i in 1..=n {
            s.add(text(i as u64, &format!("{i}{big}")));
        }
        let total: usize = s.items.iter().filter_map(|i| i.text.as_ref()).map(|t| t.len()).sum();
        assert!(total <= MAX_TOTAL_TEXT_BYTES + MAX_TEXT_BYTES + 8, "{total}");
        assert!(s.items.iter().any(|i| i.id == 0), "pinned kept");
        assert!(!s.items.iter().any(|i| i.id == 1), "oldest unpinned dropped");
        assert!(s.items.iter().any(|i| i.id == n as u64), "newest kept");
    }

    #[test]
    fn lowering_the_cap_prunes_and_returns_images() {
        let mut s = ClipStore::new(5);
        s.add(image(1, "a.png"));
        s.add(text(2, "b"));
        s.add(text(3, "c"));
        assert_eq!(s.set_max(2), vec!["a.png".to_string()]);
        assert_eq!(s.items.len(), 2);
    }

    #[test]
    fn delayed_image_keeps_its_order_among_newer_text() {
        let mut s = ClipStore::new(10);
        s.record(text(3, "later"));
        s.record(image(2, "2.png"));
        s.record(text(1, "earlier"));
        assert_eq!(s.items.iter().map(|i| i.id).collect::<Vec<_>>(), [3, 2, 1]);
    }

    #[test]
    fn add_dedupes_against_newest() {
        let mut s = ClipStore::new(10);
        s.add(text(1, "a"));
        s.add(text(2, "b"));
        s.add(text(3, "b"));
        assert_eq!(s.items.len(), 2);
        assert_eq!(s.items[0].text.as_deref(), Some("b"));
        assert_eq!(s.items[0].at_ms, 3, "bumped to the newest time");
        s.add(text(4, "a"));
        assert_eq!(s.items.len(), 3, "only the newest item is compared");
    }

    #[test]
    fn prune_keeps_pinned_and_caps_unpinned_at_max() {
        let mut s = ClipStore::new(3);
        s.add(text(1, "one"));
        s.pin(1, true);
        for (i, t) in ["two", "three", "four", "five"].iter().enumerate() {
            s.add(text(i as u64 + 2, t));
        }
        assert_eq!(s.items.len(), 4);
        assert!(s.items.iter().any(|i| i.id == 1 && i.pinned));
        assert!(!s.items.iter().any(|i| i.id == 2), "oldest unpinned pruned");
    }

    #[test]
    fn pruned_images_are_returned_for_deletion() {
        let mut s = ClipStore::new(1);
        s.add(image(1, "a.png"));
        assert_eq!(s.add(text(2, "x")), vec!["a.png".to_string()]);
    }

    #[test]
    fn remove_returns_its_image_file() {
        let mut s = ClipStore::new(10);
        s.add(image(1, "a.png"));
        s.add(text(2, "keep"));
        assert_eq!(s.remove(1), Some("a.png".into()));
        assert_eq!(s.items.len(), 1);
    }

    #[test]
    fn classify_link_vs_text() {
        assert_eq!(classify_text("https://x.y/z"), ClipKind::Link);
        assert_eq!(classify_text("  http://x.y  "), ClipKind::Link);
        assert_eq!(classify_text("see https://x.y"), ClipKind::Text);
        assert_eq!(classify_text("ftp://x.y"), ClipKind::Text);
    }

    #[test]
    fn rejects_text_over_1mib() {
        assert!(accept_text("hi"));
        assert!(!accept_text(""));
        assert!(!accept_text(" \n\t "));
        assert!(!accept_text(&"a".repeat(MAX_TEXT_BYTES + 1)));
        assert!(accept_text(&"a".repeat(MAX_TEXT_BYTES)));
    }

    #[test]
    fn search_is_case_insensitive_and_filters_tab() {
        let mut s = ClipStore::new(10);
        s.add(text(1, "Hello World"));
        s.add(text(2, "https://hello.example"));
        s.add(ClipItem { id: 3, kind: ClipKind::Files, text: None, files: vec![r"C:\x\HELLO.txt".into()], image_file: None, pinned: false, at_ms: 3, private: false });
        assert_eq!(s.search("hello", None).len(), 3);
        let links = s.search("HELLO", Some(ClipKind::Link));
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].id, 2);
        assert_eq!(s.search("", Some(ClipKind::Text)).len(), 1);
    }

    #[test]
    fn prune_images_removes_oldest_unpinned_until_under_cap() {
        let sizes =
            vec![("old.png".to_string(), 50, false, 1), ("pinned.png".to_string(), 50, true, 0), ("mid.png".to_string(), 50, false, 2), ("new.png".to_string(), 50, false, 3)];
        assert_eq!(prune_images(&sizes, 120), vec!["old.png".to_string(), "mid.png".to_string()]);
        assert!(prune_images(&sizes, 500).is_empty());
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("np-clip-{name}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&d);
        d
    }

    #[test]
    fn save_is_atomic_temp_then_rename() {
        let d = temp_dir("save");
        let path = d.join("clipboard.json");
        let mut s = ClipStore::new(10);
        s.add(text(1, "a"));
        s.add(image(2, "b.png"));
        s.save(&path).unwrap();
        assert!(!d.join("clipboard.json.tmp").exists());
        let back = ClipStore::load(&path, 10);
        assert_eq!(back.items, s.items);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn corrupt_file_loads_empty_and_is_put_aside() {
        let d = temp_dir("corrupt");
        let path = d.join("clipboard.json");
        std::fs::write(&path, "{not json").unwrap();
        assert!(ClipStore::load(&path, 10).items.is_empty());
        assert_eq!(std::fs::read_to_string(d.join("clipboard.bad")).unwrap(), "{not json");
        assert!(ClipStore::load(&d.join("missing.json"), 10).items.is_empty());
        assert!(!d.join("missing.bad").exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
