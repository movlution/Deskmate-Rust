//! Match a typed query once per candidate. Start and Search share the order,
//! while executable aliases and Windows tools are exclusive to Search.

use std::collections::HashMap;

use super::pages::{self, PAGES, TOOLS, Page};
use super::{AppItem, Found, Target};
use crate::i18n::{tr, trf};
use crate::platform::shell::split_path;

const MOST: usize = 14;
const PAGE_AFTER: u32 = 2;
const FILE_AFTER: u32 = 4;
const SAME_NAME: usize = 2;

/// The folded text lives for one search, including every app, page and file.
struct Query<'a> {
    text: &'a str,
    parts: Vec<&'a str>,
    letters: usize,
}

impl<'a> Query<'a> {
    fn new(folded: &'a str) -> Self {
        Self { text: folded, parts: folded.split_whitespace().collect(), letters: folded.chars().count() }
    }

    fn score(&self, name: &str) -> Option<u32> {
        self.score_folded(&name.to_lowercase())
    }

    fn score_folded(&self, name: &str) -> Option<u32> {
        if self.text.is_empty() {
            return None;
        }
        if name == self.text {
            return Some(0);
        }
        if name.starts_with(self.text) {
            return Some(10);
        }
        let words = name.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty());
        if self.parts.iter().all(|q| words.clone().any(|w| w.starts_with(q))) {
            return Some(20);
        }
        // Compare only the initials we need, without building another string.
        if self.letters > 1 && words.filter_map(|w| w.chars().next()).take(self.letters).eq(self.text.chars()) {
            return Some(30);
        }
        // One or two letters inside a word match nearly everything.
        (self.letters > 2 && self.parts.iter().all(|q| name.contains(q))).then_some(50)
    }

    fn app_score(&self, app: &AppItem, include_tools: bool) -> Option<u32> {
        let named = self.score(&app.name);
        if !include_tools || named == Some(0) {
            return named;
        }
        // Only an exact match or prefix of the executable name counts.
        let typed = app.id.rsplit_once('\\').and_then(|(_, file)| {
            let file = file.to_lowercase();
            if file == self.text { Some(5) } else { file.starts_with(self.text).then_some(15) }
        });
        named.into_iter().chain(typed).min()
    }

    fn page_score(&self, page: &Page, include_tools: bool) -> Option<u32> {
        let localized = tr(page.name);
        let named = self.score(localized);
        let english = (localized != page.name).then(|| self.score(page.name)).flatten();
        named.into_iter().chain(english).min().or_else(|| {
            let extra = include_tools && page.address == "ms-settings:appsfeatures";
            let aliases = page.also.split(',').chain(["add or remove programs", "apps and features"].into_iter().filter(|_| extra));
            aliases.filter_map(|alias| self.score(alias)).min().map(|s| s + 5)
        })
    }
}

/// While Windows searches, keep only the previous file results that still match.
pub(crate) fn retain_matching_files(files: &mut Vec<String>, text: &str) {
    if files.is_empty() {
        return;
    }
    let folded = text.trim().to_lowercase();
    let query = Query::new(&folded);
    files.retain(|file| query.score(split_path(file).0).is_some());
}

/// Borrow the catalog until the winners are known. Most hits never need
/// an owned display name, shortened path or launch target.
enum Candidate<'a> {
    App(&'a AppItem),
    Page(&'a Page, &'static str),
    File(&'a str),
}

impl Candidate<'_> {
    fn found(self) -> Found {
        match self {
            Self::App(app) => Found { name: app.name.clone(), detail: k!("App").into(), target: Target::App(app.id.clone()) },
            Self::Page(page, detail) => Found { name: page.name.into(), detail: detail.into(), target: Target::Page(page.address) },
            Self::File(path) => {
                let (name, dir) = split_path(path);
                Found { name: name.into(), detail: short_folder(dir), target: Target::File(path.into()) }
            }
        }
    }
}

/// A folder with its middle left out: the drive and the last two names.
fn short_folder(dir: &str) -> String {
    let mut parts = dir.split('\\');
    match (parts.next(), parts.next_back(), parts.next_back(), parts.next()) {
        (Some(drive), Some(b), Some(a), Some(_)) => format!("{drive}\\…\\{a}\\{b}"),
        _ => dir.to_string(),
    }
}

/// Start ranks registered apps, Settings and files. Files arrive newest first.
pub(crate) fn rank(apps: &[AppItem], files: &[String], query: &str) -> Vec<Found> {
    rank_in(apps, files, query, false)
}

pub(super) fn rank_in(apps: &[AppItem], files: &[String], text: &str, include_tools: bool) -> Vec<Found> {
    let text = text.trim();
    if text.is_empty() {
        return Vec::new();
    }
    let folded = text.to_lowercase();
    let query = Query::new(&folded);
    let mut best = Vec::with_capacity(MOST);
    let mut offer = |score, candidate| {
        // Insert after equal scores so ties keep catalog and file order.
        let pos = best.partition_point(|(s, _)| *s <= score);
        if pos < MOST {
            if best.len() == MOST {
                best.pop();
            }
            best.insert(pos, (score, candidate));
        }
    };
    for app in apps {
        if let Some(s) = query.app_score(app, include_tools) {
            offer(s, Candidate::App(app));
        }
    }
    for page in PAGES {
        if let Some(s) = query.page_score(page, include_tools) {
            offer(s + PAGE_AFTER, Candidate::Page(page, k!("Settings")));
        }
    }
    if include_tools {
        for tool in TOOLS {
            if let Some(s) = query.page_score(tool, true)
                && pages::tool_path(tool.address).is_some()
            {
                offer(s + PAGE_AFTER, Candidate::Page(tool, k!("Windows tool")));
            }
        }
    }
    let mut seen: HashMap<String, (u32, usize)> = HashMap::new();
    for path in files {
        // A file's whole name is no better than the start of an app's.
        let name = split_path(path).0.to_lowercase();
        let (score, times) = seen.entry(name).or_insert_with_key(|key| (query.score_folded(key).unwrap_or(40).max(10), 0));
        *times += 1;
        if *times <= SAME_NAME {
            offer(*score + FILE_AFTER, Candidate::File(path));
        }
    }
    let web = Found { name: trf("Search the web for “{}”", &[&text]), detail: String::new(), target: Target::Web(text.into()) };
    best.into_iter().map(|(_, row)| row.found()).chain([web]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str) -> AppItem {
        AppItem { name: name.into(), id: format!("id-{name}") }
    }

    fn score(name: &str, query: &str) -> Option<u32> {
        Query::new(&query.trim().to_lowercase()).score(name)
    }

    #[test]
    fn the_closer_the_name_the_better_the_score() {
        let s = |q| score("Visual Studio Code", q);
        assert_eq!(s("visual studio code"), Some(0));
        assert!(s("vis") < s("code") && s("code") < s("vsc") && s("vsc") < s("udio"));
        assert!(s("stu co").is_some());
        assert_eq!((s("xyz"), s(""), s("  ")), (None, None, None));
        // Two letters somewhere inside are no match.
        assert_eq!(s("di"), None);
    }

    #[test]
    fn letters_beyond_english_match_too() {
        assert_eq!(score("Éditeur", "éd"), Some(10));
        assert_eq!(score("ক্যালকুলেটর", "ক্যাল"), Some(10));
    }

    #[test]
    fn an_app_stands_before_a_file_of_the_same_name_and_the_web_is_last() {
        let files = ["D:\\a\\notes.txt".to_string(), "D:\\b\\Notepad guide.pdf".to_string()];
        let r = rank(&[app("Paint"), app("Notepad")], &files, "note");
        let kinds: Vec<&str> = r.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(kinds, ["Notepad", "notes.txt", "Notepad guide.pdf", "Search the web for “note”"]);
        assert_eq!(r[1].detail, "D:\\a");
    }

    #[test]
    fn files_of_one_name_dont_push_out_the_settings_page() {
        let files: Vec<String> = (0..20).map(|i| format!("D:\\{i}\\Bluetooth")).collect();
        let r = rank(&[], &files, "bluetooth");
        assert_eq!(r[0].target, Target::Page("ms-settings:bluetooth"));
        assert_eq!(r.iter().filter(|f| f.name == "Bluetooth").count(), 2);
    }

    #[test]
    fn long_folders_keep_their_ends() {
        assert_eq!(short_folder("D:\\a"), "D:\\a");
        assert_eq!(short_folder("D:\\a\\b"), "D:\\a\\b");
        assert_eq!(short_folder("D:\\a\\b\\c\\d"), "D:\\…\\c\\d");
    }

    #[test]
    fn settings_pages_are_found_by_what_people_call_them() {
        let first = |q: &str| rank(&[], &[], q)[0].target.clone();
        assert_eq!(first("bluetooth"), Target::Page("ms-settings:bluetooth"));
        assert_eq!(first("wifi"), Target::Page("ms-settings:network-wifi"));
        assert_eq!(first("uninstall"), Target::Page("ms-settings:appsfeatures"));
        assert_eq!(first("microphone"), Target::Page(crate::taskbar::tray::MIC_SETTINGS));
    }

    #[test]
    fn nothing_typed_finds_nothing_and_long_lists_are_cut() {
        assert!(rank(&[app("Paint")], &[], " ").is_empty());
        let many: Vec<AppItem> = (0..40).map(|i| app(&format!("Paint {i}"))).collect();
        assert_eq!(rank(&many, &[], "paint").len(), MOST + 1);
    }

    #[test]
    fn equal_scores_keep_input_order_even_when_a_better_hit_arrives_last() {
        let mut apps: Vec<_> = (0..40).map(|i| app(&format!("Zedtool {i}"))).collect();
        apps.push(app("Zedtool"));
        let hits = rank(&apps, &[], "  zEdTool  ");
        assert_eq!(hits.len(), MOST + 1);
        assert_eq!(hits[0].name, "Zedtool");
        for (i, hit) in hits[1..MOST].iter().enumerate() {
            assert_eq!(hit.name, format!("Zedtool {i}"));
        }
        assert_eq!(hits[MOST].target, Target::Web("zEdTool".into()));
    }

    #[test]
    fn waiting_for_the_index_preserves_only_matching_file_names() {
        let mut files: Vec<_> = [r"D:\VS\Other", r"D:\Visual Studio", r"D:\Very Simple Tool"].map(String::from).into();
        retain_matching_files(&mut files, " VS ");
        assert_eq!(files, [r"D:\Visual Studio", r"D:\Very Simple Tool"]);
        retain_matching_files(&mut files, "   ");
        assert!(files.is_empty());
    }

    #[test]
    fn initials_and_substrings_count_characters_and_preserve_word_boundaries() {
        assert_eq!(score("北-京 工具", "北京"), Some(30));
        assert_eq!(score("北-京 工具", "北京工具箱"), None);
        assert_eq!(score("One-Two", "one   tw"), Some(20));
        assert_eq!(score("Ångström", "öm"), None);
        assert_eq!(score("Ångström", "röm"), Some(50));
    }
}
