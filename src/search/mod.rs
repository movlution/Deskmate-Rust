//! Quick search: apps, Windows' settings pages and files by name, as you
//! type. Everything is looked up on this PC; only "Search the web" goes
//! out, and only when it is picked.

mod calc;
pub mod index;
pub mod pages;
pub mod panel;
pub mod recent;
pub mod shell;

use std::collections::HashMap;

use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

use crate::i18n::{tr, trf};
use crate::net::url_encode;
use crate::platform::shell as os_shell;
use pages::{PAGES, TOOLS};

const WEB: &str = "https://www.google.com/search?q=";

/// An app from Windows' Applications folder.
#[derive(Clone, Debug, PartialEq)]
pub struct AppItem {
    pub name: String,
    pub id: String,
}

/// What a result opens.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    App(String),
    /// A settings page's address.
    Page(&'static str),
    /// A file's or folder's path.
    File(String),
    /// The words to look for on the web.
    Web(String),
    /// Local calculator result; never an address or a history entry.
    Answer(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// A settings page's in English (see `shown_name`).
    pub name: String,
    /// What it is: "App", "Settings" (in English, see `shown_detail`), or
    /// the folder a file is in.
    pub detail: String,
    pub target: Target,
}

impl Found {
    /// The name as shown: a settings page's in the current language.
    pub fn shown_name(&self) -> &str {
        match self.target {
            Target::Page(_) => tr(&self.name),
            _ => &self.name,
        }
    }

    /// What it is, as shown: a file's folder as it is, "App" and
    /// "Settings" in the current language.
    pub fn shown_detail(&self) -> &str {
        match self.target {
            Target::File(_) => &self.detail,
            _ => tr(&self.detail),
        }
    }
}

/// Plain clipboard text must never appear in Debug/log output.
#[derive(Default)]
pub struct Pasted(pub Option<String>);
impl std::fmt::Debug for Pasted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("Pasted(<private>)") }
}

/// News from the background.
#[derive(Debug)]
pub enum News {
    /// Reply to an explicit paste in the Search field, never a submit.
    Paste { asked: u64, ticket: u64, value: Pasted },
    /// Result of checking the explicitly chosen local path off the UI thread.
    PathChecked { asked: u64, ticket: u64, show: bool, usable: bool },
    Apps(Vec<AppItem>),
    /// Paths for question number `asked`, newest first; `None` when Windows'
    /// search can't be asked.
    Files {
        asked: u64,
        paths: Option<Vec<String>>,
    },
    /// An icon's pixels (premultiplied BGRA), by what it belongs to.
    Icon {
        of: String,
        size: (u32, u32),
        pixels: Vec<u8>,
    },
}

/// Most results kept.
const MOST: usize = 14;
/// Where a file stands against an app that matches as well.
const PAGE_AFTER: u32 = 2;
const FILE_AFTER: u32 = 4;
/// Files of one name shown at most.
const SAME_NAME: usize = 2;

/// How well `name` answers `query`, lower being better; `None`: not at all.
pub fn score(name: &str, query: &str) -> Option<u32> {
    let (name, query) = (name.to_lowercase(), query.trim().to_lowercase());
    if query.is_empty() {
        return None;
    }
    if name == query {
        return Some(0);
    }
    if name.starts_with(&query) {
        return Some(10);
    }
    let words: Vec<&str> = name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let asked: Vec<&str> = query.split_whitespace().collect();
    if asked.iter().all(|q| words.iter().any(|w| w.starts_with(q))) {
        return Some(20);
    }
    let initials: String = words.iter().filter_map(|w| w.chars().next()).collect();
    if query.chars().count() > 1 && initials.starts_with(&query) {
        return Some(30);
    }
    // One or two letters inside a word match nearly everything.
    (query.chars().count() > 2 && asked.iter().all(|q| name.contains(q))).then_some(50)
}

/// The same for an app: its name, or its program's name typed from the start
/// ("regedit", "services.msc"), which counts a little less.
fn app_score(app: &AppItem, query: &str) -> Option<u32> {
    let program = app.id.rsplit_once('\\').map(|(_, file)| file);
    let typed = program.and_then(|file| score(file, query)).filter(|s| *s <= 10).map(|s| s + 5);
    score(&app.name, query).into_iter().chain(typed).min()
}

/// Whose icon a result shows; settings and the web have a glyph.
pub fn icon_source(t: &Target) -> Option<String> {
    match t {
        Target::App(id) => Some(format!("shell:AppsFolder\\{id}")),
        Target::File(path) => Some(path.clone()),
        Target::Page(_) | Target::Web(_) | Target::Answer(_) => None,
    }
}

/// Opens what a result stands for; false when it couldn't be opened.
pub fn open(t: &Target) -> bool {
    // Answers are copied explicitly by the Search panel, never launched.
    if matches!(t, Target::Answer(_)) {
        return false;
    }
    unsafe {
        // What opens may come to the front.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    match t {
        Target::App(id) => return os_shell::launch_app(id),
        Target::File(path) => return os_shell::launch(path),
        Target::Answer(_) => return false,
        Target::Page(address) => {
            if TOOLS.iter().any(|t| t.address == *address) {
                // A tool may disappear after ranking: never fall back to searching PATH or cwd.
                return pages::tool_path(address).is_some_and(|path| os_shell::launch(&path));
            }
            if !PAGES.iter().any(|p| p.address == *address) { return false; }
            os_shell::open_target(address);
        },
        Target::Web(words) => os_shell::open_target(&format!("{WEB}{}", url_encode(words))),
    }
    true
}

/// A path's last part, and the folder it is in.
pub fn split_path(path: &str) -> (&str, &str) {
    path.rsplit_once('\\').map_or((path, ""), |(dir, name)| (name, dir))
}

/// A folder with its middle left out: the drive and the last two names.
fn short_folder(dir: &str) -> String {
    let parts: Vec<&str> = dir.split('\\').collect();
    match parts.as_slice() {
        [drive, _, .., a, b] => format!("{drive}\\…\\{a}\\{b}"),
        _ => dir.to_string(),
    }
}

/// The results for `query`, the best first. `files` are paths that already
/// match, the newest first.
pub fn rank(apps: &[AppItem], files: &[String], query: &str) -> Vec<Found> {
    rank_in(apps, files, query, false)
}

/// Only the Search tab offers extra tools and executable-name aliases. The
/// Start menu shares storage and helpers but keeps its own ranking contract.
fn rank_in(apps: &[AppItem], files: &[String], query: &str, include_tools: bool) -> Vec<Found> {
    let query = query.trim();
    if query.is_empty() {
        return Vec::new();
    }
    let of_apps = apps.iter().filter_map(|a| {
        let s = if include_tools { app_score(a, query) } else { score(&a.name, query) }?;
        Some((s, Found { name: a.name.clone(), detail: k!("App").into(), target: Target::App(a.id.clone()) }))
    });
    let of_pages = PAGES.iter().filter_map(|p| {
        // What it is also called counts a little less than its name.
        // Its name in the language shown, or in English.
        let named = score(tr(p.name), query).into_iter().chain(score(p.name, query)).min();
        let search_only = include_tools && p.address == "ms-settings:appsfeatures";
        let aliases = p.also.split(',').chain(["add or remove programs", "apps and features"].into_iter().filter(|_| search_only));
        let s = named.or_else(|| aliases.filter_map(|w| score(w, query)).min().map(|s| s + 5))?;
        Some((s + PAGE_AFTER, Found { name: p.name.into(), detail: k!("Settings").into(), target: Target::Page(p.address) }))
    });
    let of_tools = TOOLS.iter().filter(|_| include_tools).filter_map(|p| {
        let named = score(tr(p.name), query).into_iter().chain(score(p.name, query)).min();
        let s = named.or_else(|| p.also.split(',').filter_map(|w| score(w, query)).min().map(|s| s + 5))?;
        pages::tool_path(p.address)?;
        Some((s + PAGE_AFTER, Found { name: p.name.into(), detail: k!("Windows tool").into(), target: Target::Page(p.address) }))
    });
    let mut seen: HashMap<String, usize> = HashMap::new();
    let of_files = files.iter().filter_map(|path| {
        let (name, dir) = split_path(path);
        let times = seen.entry(name.to_lowercase()).or_default();
        *times += 1;
        // A file's whole name is no better than the start of an app's.
        let s = score(name, query).unwrap_or(40).max(10);
        (*times <= SAME_NAME).then(|| (s + FILE_AFTER, Found { name: name.into(), detail: short_folder(dir), target: Target::File(path.clone()) }))
    });
    let mut all: Vec<(u32, Found)> = of_apps.chain(of_pages).chain(of_tools).chain(of_files).collect();
    // Equals keep their order (files: the newest first).
    all.sort_by_key(|(s, _)| *s);
    let web = Found { name: trf("Search the web for “{}”", &[&query]), detail: String::new(), target: Target::Web(query.into()) };
    all.into_iter().map(|(_, f)| f).take(MOST).chain([web]).collect()
}

/// The outer Option identifies path-like text, which must never be offered to
/// web search. Inner None denotes an incomplete/unsupported path. Pure: no
/// index, metadata, URL/shell parsing or icon extraction while typing.
fn direct_path(text: &str) -> Option<Option<String>> {
    let trimmed = text.trim();
    let t = trimmed.strip_prefix('"').unwrap_or(trimmed);
    let b = t.as_bytes();
    if t.starts_with([ '\\', '/' ]) || t.to_ascii_lowercase().starts_with("file:") { return Some(None); }
    if b.len() < 2 || !b[0].is_ascii_alphabetic() || b[1] != b':' { return None; }
    // If quoted, both ends must be balanced. Never turn an incomplete paste into another path.
    let path = if trimmed.starts_with('"') { let Some(end) = t.strip_suffix('"') else { return Some(None) }; end } else { t };
    let path = path.replace('/', "\\");
    if !path.as_bytes().get(2).is_some_and(|c| *c == b'\\') || path.encode_utf16().count() > PATH_ROOM {
        return Some(None);
    }
    let rest = path[3..].trim_end_matches('\\');
    let reserved = |part: &str| {
        let stem = part.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
        matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            || ["COM", "LPT"].iter().any(|p| stem.strip_prefix(*p).is_some_and(|d| matches!(d, "0"|"1"|"2"|"3"|"4"|"5"|"6"|"7"|"8"|"9"|"¹"|"²"|"³")))
    };
    if !rest.is_empty() && rest.split('\\').any(|part| part.is_empty() || part.ends_with(['.', ' ']) || reserved(part)
        || part.chars().any(|c| c.is_control() || "<>:\"|?*".contains(c))) { return Some(None); }
    Some(Some(format!("{}{rest}", &path[..3])))
}
const PATH_ROOM: usize = 2048;

/// Worker-only. Do not probe remote, removable or optical devices.
fn valid_local_target(path: &str) -> bool {
    use windows::{core::HSTRING, Win32::Storage::FileSystem::GetDriveTypeW};
    let Some(Some(checked)) = direct_path(path) else { return false; };
    if path != checked { return false; }
    // Only ask metadata after the user explicitly opens a result, on a local
    // volume. Mapped network letters, UNC, shell:, device and extended paths are not supported.
    matches!(unsafe { GetDriveTypeW(&HSTRING::from(&path[..3])) }, 3|6) && std::path::Path::new(path).exists()
}

/// The Search tab offers a local answer. Start uses ordinary `rank` unchanged.
fn rank_with_answer(apps: &[AppItem], files: &[String], query: &str) -> Vec<Found> {
    if let Some(path) = direct_path(query) {
        return path.into_iter().map(|path| {
            let (last, dir) = split_path(&path);
            Found { name: if last.is_empty() { path.clone() } else { last.into() }, detail: dir.into(), target: Target::File(path) }
        }).collect();
    }
    let mut found = rank_in(apps, files, query, true);
    if let Some(value) = calc::eval(query) {
        let answer = calc::shown(value);
        found.insert(0, Found { name: format!("= {answer}"), detail: k!("Copy").into(), target: Target::Answer(answer) });
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str) -> AppItem {
        AppItem { name: name.into(), id: format!("id-{name}") }
    }

    #[test]
    fn pasted_path_returns_one_literal_local_choice_and_never_a_web_or_calc_action() {
        let f = rank_with_answer(&[], &[], r#""C:/Test/A B.txt""#);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].target, Target::File(r"C:\Test\A B.txt".into()));
        assert_eq!(rank_with_answer(&[], &[], "D:\\")[0].name, "D:\\");
        for bad in [r"C:relative", "C:\\test\\NUL.txt", r"C:\item:alt", r"\\host\share", "file://host/item", r"\\.\PIPE\x", r#" "C:\unfinished "#, r"C:\..\other", r"C:\a|b", r"C:\COM¹.txt"] {
            assert!(rank_with_answer(&[], &[], bad).is_empty(), "{bad}");
        }
        assert!(matches!(rank_with_answer(&[], &[], "6*7")[0].target, Target::Answer(_)));
    }

    #[test]
    fn search_tools_do_not_change_start_or_execute_queries() {
        let apps = [AppItem { name: "Registry Editor".into(), id: r"{F38BF404}\regedit.exe".into() }];
        assert_eq!(rank_with_answer(&apps, &[], "regedit")[0].name, "Registry Editor");
        assert!(!matches!(rank(&apps, &[], "regedit")[0].target, Target::App(_)));
        if pages::tool_path("devmgmt.msc").is_some() {
            assert_eq!(rank_with_answer(&[], &[], "devmgmt")[0].target, Target::Page("devmgmt.msc"));
        }
        assert!(!rank_with_answer(&[], &[], "cmd.exe").iter().any(|r| matches!(r.target, Target::Page(_))));
    }

    #[test]
    fn arithmetic_is_exclusive_to_search_and_never_a_shell_target() {
        let apps = [app("6x7 tool")];
        let plain = rank(&apps, &[], "6x7");
        let found = rank_with_answer(&apps, &[], "6x7");
        assert!(matches!(&found[0].target, Target::Answer(v) if v == "42"));
        assert_eq!(&found[1..], plain.as_slice());
        assert!(!plain.iter().any(|r| matches!(r.target, Target::Answer(_))));
        assert!(icon_source(&found[0].target).is_none());
        assert!(!open(&found[0].target));
        for query in ["", "notepad", "2024-12-12", "1÷0", "⌘", "+12345"] {
            assert_eq!(rank_with_answer(&apps, &[], query), rank(&apps, &[], query), "{query}");
        }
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
    fn a_path_splits_into_name_and_folder() {
        assert_eq!(split_path("C:\\a\\b.txt"), ("b.txt", "C:\\a"));
        assert_eq!(split_path("b.txt"), ("b.txt", ""));
    }
}
