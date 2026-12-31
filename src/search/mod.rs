//! Quick search: apps, Windows' settings pages and files by name, as you
//! type. Everything is looked up on this PC; only "Search the web" goes
//! out, and only when it is picked.

mod calc;
pub mod index;
pub mod pages;
pub mod panel;
mod ranking;
pub mod recent;
pub mod shell;

pub(crate) use ranking::{rank, retain_matching_files};
use ranking::rank_in;

use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

use crate::i18n::tr;
use crate::net::url_encode;
use crate::platform::shell::{self as os_shell, split_path};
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
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pasted(<private>)")
    }
}

/// News from the background.
#[derive(Debug)]
pub enum News {
    /// Reply to an explicit paste in the Search field, never a submit.
    Paste {
        asked: u64,
        ticket: u64,
        value: Pasted,
    },
    /// Result of checking the explicitly chosen local path off the UI thread.
    PathChecked {
        asked: u64,
        ticket: u64,
        show: bool,
        usable: bool,
    },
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
            if !PAGES.iter().any(|p| p.address == *address) {
                return false;
            }
            os_shell::open_target(address);
        }
        Target::Web(words) => os_shell::open_target(&format!("{WEB}{}", url_encode(words))),
    }
    true
}

/// The outer Option identifies path-like text, which must never be offered to
/// web search. Inner None denotes an incomplete/unsupported path. Pure: no
/// index, metadata, URL/shell parsing or icon extraction while typing.
fn direct_path(text: &str) -> Option<Option<String>> {
    let trimmed = text.trim();
    let t = trimmed.strip_prefix('"').unwrap_or(trimmed);
    let b = t.as_bytes();
    if t.starts_with(['\\', '/']) || t.to_ascii_lowercase().starts_with("file:") {
        return Some(None);
    }
    if b.len() < 2 || !b[0].is_ascii_alphabetic() || b[1] != b':' {
        return None;
    }
    // If quoted, both ends must be balanced. Never turn an incomplete paste into another path.
    let path = if trimmed.starts_with('"') {
        let Some(end) = t.strip_suffix('"') else { return Some(None) };
        end
    } else {
        t
    };
    let path = path.replace('/', "\\");
    if !path.as_bytes().get(2).is_some_and(|c| *c == b'\\') || path.encode_utf16().count() > PATH_ROOM {
        return Some(None);
    }
    let rest = path[3..].trim_end_matches('\\');
    let reserved = |part: &str| {
        let stem = part.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
        matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            || ["COM", "LPT"].iter().any(|p| stem.strip_prefix(*p).is_some_and(|d| matches!(d, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")))
    };
    if !rest.is_empty()
        && rest.split('\\').any(|part| part.is_empty() || part.ends_with(['.', ' ']) || reserved(part) || part.chars().any(|c| c.is_control() || "<>:\"|?*".contains(c)))
    {
        return Some(None);
    }
    Some(Some(format!("{}{rest}", &path[..3])))
}
const PATH_ROOM: usize = 2048;

/// Worker-only. Do not probe remote, removable or optical devices.
fn valid_local_target(path: &str) -> bool {
    use windows::{core::HSTRING, Win32::Storage::FileSystem::GetDriveTypeW};
    let Some(Some(checked)) = direct_path(path) else {
        return false;
    };
    if path != checked {
        return false;
    }
    // Only ask metadata after the user explicitly opens a result, on a local
    // volume. Mapped network letters, UNC, shell:, device and extended paths are not supported.
    matches!(unsafe { GetDriveTypeW(&HSTRING::from(&path[..3])) }, 3 | 6) && std::path::Path::new(path).exists()
}

/// Only the Search tab offers a local answer.
fn rank_with_answer(apps: &[AppItem], files: &[String], query: &str) -> Vec<Found> {
    if let Some(path) = direct_path(query) {
        return path
            .into_iter()
            .map(|path| {
                let (last, dir) = split_path(&path);
                Found { name: if last.is_empty() { path.clone() } else { last.into() }, detail: dir.into(), target: Target::File(path) }
            })
            .collect();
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
        for bad in [
            r"C:relative",
            "C:\\test\\NUL.txt",
            r"C:\item:alt",
            r"\\host\share",
            "file://host/item",
            r"\\.\PIPE\x",
            r#" "C:\unfinished "#,
            r"C:\..\other",
            r"C:\a|b",
            r"C:\COM¹.txt",
        ] {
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
}
