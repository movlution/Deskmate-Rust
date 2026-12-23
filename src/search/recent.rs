//! What was opened from Search, the last first: shown while nothing is typed.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::pages;
use super::{Found, Target};
use crate::kept;
use crate::log;

pub const MOST: usize = 10;

/// A result as it is in the file.
#[derive(Serialize, Deserialize)]
struct Entry {
    kind: Kind,
    name: String,
    detail: String,
    /// The app's id, the page's address, the path or the words.
    what: String,
}

#[derive(Serialize, Deserialize)]
enum Kind {
    App,
    Page,
    File,
    Web,
}

impl Entry {
    fn of(f: &Found) -> Option<Entry> {
        let (kind, what) = match &f.target {
            Target::App(id) => (Kind::App, id.as_str()),
            Target::Page(address) => (Kind::Page, *address),
            Target::File(path) => (Kind::File, path.as_str()),
            Target::Web(words) => (Kind::Web, words.as_str()),
            Target::Answer(_) => return None,
        };
        Some(Entry { kind, name: f.name.clone(), detail: f.detail.clone(), what: what.into() })
    }

    /// None: a settings page this version doesn't have.
    fn found(self) -> Option<Found> {
        let target = match self.kind {
            Kind::App => Target::App(self.what),
            Kind::Page => Target::Page(pages::at(&self.what)?.address),
            Kind::File => Target::File(self.what),
            Kind::Web => Target::Web(self.what),
        };
        Some(Found { name: self.name, detail: self.detail, target })
    }
}

/// `list` with `f` as its first.
fn with(list: &[Found], f: &Found) -> Vec<Found> {
    let name = match &f.target {
        Target::Web(words) => words.clone(),
        _ => f.name.clone(),
    };
    let first = Found { name, ..f.clone() };
    std::iter::once(first).chain(list.iter().filter(|o| o.target != f.target).cloned()).take(MOST).collect()
}

#[derive(Default)]
pub struct Recent {
    list: Vec<Found>,
    /// Where it is kept.
    file: Option<PathBuf>,
}

impl Recent {
    /// A missing file is an empty list; a damaged one is put aside first.
    pub fn load(file: PathBuf) -> Recent {
        let read: Vec<Entry> = kept::load(&file);
        Recent { list: read.into_iter().filter_map(Entry::found).take(MOST).collect(), file: Some(file) }
    }

    pub fn is_loaded(&self) -> bool {
        self.file.is_some()
    }

    pub fn list(&self) -> &[Found] {
        &self.list
    }

    pub fn add(&mut self, f: &Found) {
        if matches!(f.target, Target::Answer(_)) { return; }
        self.set(with(&self.list, f));
    }

    pub fn forget(&mut self, t: &Target) {
        self.set(self.list.iter().filter(|f| f.target != *t).cloned().collect());
    }

    pub fn clear(&mut self) {
        self.set(Vec::new());
    }

    /// Puts back what was taken off, where it was.
    pub fn put_back(&mut self, removed: Vec<(usize, Found)>) {
        let mut list = self.list.clone();
        crate::ui::undo::put_back(&mut list, removed, |a, b| a.target == b.target);
        list.truncate(MOST);
        self.set(list);
    }

    fn set(&mut self, list: Vec<Found>) {
        self.list = list;
        let Some(file) = &self.file else { return };
        if let Err(e) = save(&self.list, file) {
            log::debug(&format!("keeping what was searched failed: {e}"));
        }
    }
}

fn save(list: &[Found], file: &Path) -> io::Result<()> {
    let json = serde_json::to_vec(&list.iter().filter_map(Entry::of).collect::<Vec<_>>()).map_err(io::Error::other)?;
    kept::write(file, json)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(n: usize) -> Found {
        Found { name: format!("App {n}"), detail: "App".into(), target: Target::App(format!("id{n}")) }
    }

    #[test]
    fn the_last_opened_is_first_once_and_ten_are_kept() {
        let mut r = Recent::default();
        for n in (0..14).chain([9]) {
            r.add(&app(n));
        }
        assert_eq!(r.list().len(), MOST);
        assert_eq!(r.list()[..3], [app(9), app(13), app(12)]);
        assert_eq!(r.list().iter().filter(|f| **f == app(9)).count(), 1);
    }

    #[test]
    fn math_is_not_stored_in_the_existing_history_format() {
        let mut r = Recent::default();
        let f = Found { name: "= 42".into(), detail: "Copy".into(), target: Target::Answer("42".into()) };
        r.add(&app(0));
        r.add(&f);
        assert_eq!(r.list(), [app(0)]);
        assert!(Entry::of(&f).is_none());
    }

    #[test]
    fn a_web_search_is_listed_by_its_words() {
        let mut r = Recent::default();
        r.add(&Found { name: "Search the web for “tea”".into(), detail: String::new(), target: Target::Web("tea".into()) });
        assert_eq!(r.list()[0].name, "tea");
    }

    #[test]
    fn it_is_still_there_after_a_restart_until_cleared() {
        let dir = std::env::temp_dir().join(format!("np-recent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("search.json");
        let mut r = Recent::load(file.clone());
        let page = Found { name: "Display".into(), detail: "Settings".into(), target: Target::Page("ms-settings:display") };
        let doc = Found { name: "চা.txt".into(), detail: "D:\\a".into(), target: Target::File("D:\\a\\চা.txt".into()) };
        for f in [&page, &doc, &app(1)] {
            r.add(f);
        }
        assert_eq!(Recent::load(file.clone()).list(), [app(1), doc.clone(), page.clone()]);
        r.forget(&doc.target);
        assert_eq!(Recent::load(file.clone()).list(), [app(1), page]);
        r.clear();
        assert!(Recent::load(file.clone()).list().is_empty());
        std::fs::write(&file, "{").unwrap();
        assert!(Recent::load(file).list().is_empty());
        assert_eq!(std::fs::read_to_string(dir.join("search.bad")).unwrap(), "{", "a damaged file is put aside, not written over");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
