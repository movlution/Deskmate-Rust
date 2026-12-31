//! Automated architecture and default-Windows non-conflict guard tests.
//!
//! Enforces the 5-layer dependency model and single-owner Windows replacement
//! contracts across `src/` on every `cargo test` (both standalone and Store).
//! If a test fails, fix the architecture boundary rather than widening an
//! allowlist without documenting the seam in `docs/architecture.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use windows::Win32::UI::WindowsAndMessaging::WM_APP;

use crate::events;
use crate::platform::{dwm, explorer};
use crate::support;
use crate::window::{notch_access, overlay};

const LAYER_0_CORE: &[&str] = &["log", "hex", "i18n", "support", "store", "time", "net", "autostart", "layout", "presence", "kept"];

const FEATURES: &[&str] = &[
    "ai",
    "calendar",
    "clipboard",
    "controls",
    "music",
    "notes",
    "notifications",
    "popups",
    "preview",
    "screentime",
    "search",
    "shelf",
    "switcher",
    "taskmgr",
    "todo",
    "tools",
    "wallpaper",
    "widgets",
];

/// Walks `dir` recursively and returns every `.rs` file sorted by relative path
/// using forward slashes (e.g. `src/platform/dwm.rs`).
fn rust_files() -> Vec<(String, PathBuf)> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src = manifest.join("src");
    let mut out = Vec::new();
    collect_rs(manifest, &src, &mut out);
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn collect_rs(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs(root, &path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            if rel != "src/arch_tests.rs" {
                out.push((rel, path));
            }
        }
    }
}

/// Test-only files excluded from runtime-code scans.
fn is_test_only_file(rel: &str) -> bool {
    rel.ends_with("/tests.rs")
        || rel.ends_with("_fixture.rs")
        || rel.ends_with("/native_test.rs")
        || rel.contains("/startup_hit_tests/")
        || rel.contains("/tests/")
}

/// Top-level module name of a file under `src/`.
fn top_module(rel: &str) -> &str {
    let rest = rel.strip_prefix("src/").unwrap_or(rel);
    match rest.split_once('/') {
        Some((dir, _)) => dir,
        None => rest.strip_suffix(".rs").unwrap_or(rest),
    }
}

/// Strips `//` line comments and nested `/* ... */` block comments while
/// keeping string literals intact so API/class-name string checks still work.
fn strip_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    while i < len {
        // Raw string literal: r"...", r#"..."#, br#"..."#
        if (bytes[i] == b'r' || (bytes[i] == b'b' && i + 1 < len && bytes[i + 1] == b'r'))
            && let Some(end) = raw_string_end(bytes, i)
        {
            out.push_str(&src[i..end]);
            i = end;
            continue;
        }
        // Normal string literal
        if bytes[i] == b'"' {
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push_str(&src[start..i]);
            continue;
        }
        // Character literal (not a lifetime like `'a` or `'static`)
        if bytes[i] == b'\'' && let Some(end) = char_lit_end(bytes, i) {
            out.push_str(&src[i..end]);
            i = end;
            continue;
        }
        // Line comment
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment (Rust supports nesting)
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            let mut depth = 1usize;
            i += 2;
            while i < len && depth > 0 {
                if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            out.push(' ');
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn raw_string_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    if bytes[i] == b'b' {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'r' {
        return None;
    }
    // Avoid matching identifier tails like `str"..."` or `bar#`.
    if start > 0 && is_ident_continue(bytes[start - 1]) {
        return None;
    }
    i += 1;
    let mut hashes = 0usize;
    while i < bytes.len() && bytes[i] == b'#' {
        hashes += 1;
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'"' {
        return None;
    }
    i += 1;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let mut matched = 0usize;
            while matched < hashes && i + 1 + matched < bytes.len() && bytes[i + 1 + matched] == b'#' {
                matched += 1;
            }
            if matched == hashes {
                return Some(i + 1 + hashes);
            }
        }
        i += 1;
    }
    Some(bytes.len())
}

fn char_lit_end(bytes: &[u8], start: usize) -> Option<usize> {
    if start + 2 >= bytes.len() {
        return None;
    }
    if bytes[start + 1] == b'\\' {
        let mut i = start + 2;
        while i < bytes.len() && i < start + 12 {
            if bytes[i] == b'\'' {
                return Some(i + 1);
            }
            i += 1;
        }
        return None;
    }
    // Single UTF-8 char followed by closing `'`
    let s = std::str::from_utf8(&bytes[start + 1..]).ok()?;
    let ch = s.chars().next()?;
    let end = start + 1 + ch.len_utf8();
    (end < bytes.len() && bytes[end] == b'\'').then_some(end + 1)
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Removes items guarded by `#[cfg(test)]` (including blocks in the middle of a
/// file) from comment-stripped source so runtime scans see only production code.
fn strip_cfg_test(code: &str) -> String {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    while i < len {
        // Copy string literals verbatim so `#[cfg(test)]` inside a string is untouched.
        if (bytes[i] == b'r' || (bytes[i] == b'b' && i + 1 < len && bytes[i + 1] == b'r'))
            && let Some(end) = raw_string_end(bytes, i)
        {
            out.push_str(&code[i..end]);
            i = end;
            continue;
        }
        if bytes[i] == b'"' {
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push_str(&code[start..i]);
            continue;
        }
        if bytes[i] == b'\'' && let Some(end) = char_lit_end(bytes, i) {
            out.push_str(&code[i..end]);
            i = end;
            continue;
        }
        if bytes[i] == b'#' && let Some(after_attr) = match_cfg_test_attr(code, i) {
            i = skip_annotated_item(code, after_attr);
            continue;
        }
        let ch = code[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn match_cfg_test_attr(code: &str, start: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'[' {
        return None;
    }
    let mut depth = 1usize;
    let content_start = i + 1;
    i += 1;
    while i < bytes.len() && depth > 0 {
        match bytes[i] {
            b'[' => depth += 1,
            b']' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    let inner: String = code[content_start..i - 1].chars().filter(|c| !c.is_whitespace()).collect();
    (inner == "cfg(test)").then_some(i)
}

fn skip_annotated_item(code: &str, mut i: usize) -> usize {
    let bytes = code.as_bytes();
    let len = bytes.len();
    loop {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        // Skip stacked outer attributes like `#[allow(...)]` before the item.
        if i < len && bytes[i] == b'#' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < len && bytes[i] == b'[' {
                let mut depth = 1usize;
                i += 1;
                while i < len && depth > 0 {
                    match bytes[i] {
                        b'[' => depth += 1,
                        b']' => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
                continue;
            }
        }
        break;
    }
    let mut brace_depth = 0usize;
    let mut saw_brace = false;
    while i < len {
        if (bytes[i] == b'r' || (bytes[i] == b'b' && i + 1 < len && bytes[i + 1] == b'r'))
            && let Some(end) = raw_string_end(bytes, i)
        {
            i = end;
            continue;
        }
        if bytes[i] == b'"' {
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if bytes[i] == b'\'' && let Some(end) = char_lit_end(bytes, i) {
            i = end;
            continue;
        }
        match bytes[i] {
            b'{' => {
                saw_brace = true;
                brace_depth += 1;
                i += 1;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
                if saw_brace && brace_depth == 0 {
                    // `use crate::{...};` has a trailing semicolon after `}`.
                    let mut j = i;
                    while j < len && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < len && bytes[j] == b';' {
                        return j + 1;
                    }
                    return i;
                }
            }
            b';' if !saw_brace => return i + 1,
            _ => i += 1,
        }
    }
    len
}

/// Replaces string literal contents with empty quotes so identifier/path scans
/// never misread text inside strings.
fn blank_strings(code: &str) -> String {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    while i < len {
        if (bytes[i] == b'r' || (bytes[i] == b'b' && i + 1 < len && bytes[i + 1] == b'r'))
            && let Some(end) = raw_string_end(bytes, i)
        {
            out.push_str("\"\"");
            i = end;
            continue;
        }
        if bytes[i] == b'"' {
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push_str("\"\"");
            continue;
        }
        let ch = code[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Extracts every referenced top-level `crate::<module>` name from runtime code,
/// supporting both `crate::foo` and grouped `use crate::{foo, bar::baz}` syntax.
fn crate_deps(runtime_code: &str) -> BTreeSet<String> {
    let code = blank_strings(runtime_code);
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut deps = BTreeSet::new();
    let mut i = 0;
    while i + 7 <= len {
        if &bytes[i..i + 7] == b"crate::" && (i == 0 || !is_ident_continue(bytes[i - 1])) {
            let mut j = i + 7;
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < len && bytes[j] == b'{' {
                let mut depth = 1usize;
                let group_start = j + 1;
                j += 1;
                while j < len && depth > 0 {
                    match bytes[j] {
                        b'{' => depth += 1,
                        b'}' => depth -= 1,
                        _ => {}
                    }
                    j += 1;
                }
                for item in split_top_level_commas(&code[group_start..j - 1]) {
                    let first = item.trim();
                    let name: String = first.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
                    if !name.is_empty() && name != "self" {
                        deps.insert(name);
                    }
                }
                i = j;
                continue;
            }
            if j < len && is_ident_start(bytes[j]) {
                let start = j;
                while j < len && is_ident_continue(bytes[j]) {
                    j += 1;
                }
                let name = &code[start..j];
                if name != "self" {
                    deps.insert(name.to_string());
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
    deps
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, b) in s.bytes().enumerate() {
        match b {
            b'{' => depth += 1,
            b'}' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                out.push(&s[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start <= s.len() {
        out.push(&s[start..]);
    }
    out
}

fn runtime_source(path: &Path) -> String {
    let raw = fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    strip_cfg_test(&strip_comments(&raw))
}

fn has_ident(code_without_strings: &str, ident: &str) -> bool {
    let bytes = code_without_strings.as_bytes();
    let needle = ident.as_bytes();
    let mut from = 0;
    while let Some(pos) = code_without_strings[from..].find(ident) {
        let start = from + pos;
        let end = start + needle.len();
        let before_ok = start == 0 || !is_ident_continue(bytes[start - 1]);
        let after_ok = end == bytes.len() || !is_ident_continue(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

#[test]
fn scanner_handles_comments_strings_grouped_imports_and_middle_cfg_test() {
    let sample = r#"
        // crate::taskbar::bad
        /* crate::app::bad /* nested crate::update */ */
        use crate::{log, platform::dwm, config::Theme};
        const S: &str = "crate::taskbar";
        #[cfg(test)]
        mod tests {
            use crate::app::App;
            fn f() { let _ = "Shell_TrayWnd"; }
        }
        fn after_tests() {
            let _ = crate::support::is_windows_11();
        }
    "#;
    let runtime = strip_cfg_test(&strip_comments(sample));
    let deps = crate_deps(&runtime);
    assert_eq!(deps, BTreeSet::from(["config".into(), "log".into(), "platform".into(), "support".into()]));
    assert!(!runtime.contains("Shell_TrayWnd"));
}

#[test]
fn layer_0_core_modules_never_depend_on_upper_layers() {
    let allowed_extra: BTreeMap<&str, &[&str]> = BTreeMap::from([
        ("layout", &["config"][..]),
        ("presence", &["config"][..]),
        ("kept", &["platform"][..]),
    ]);
    let mut violations = Vec::new();
    for (rel, path) in rust_files() {
        if is_test_only_file(&rel) {
            continue;
        }
        let owner = top_module(&rel);
        if !LAYER_0_CORE.contains(&owner) {
            continue;
        }
        let extra = allowed_extra.get(owner).copied().unwrap_or(&[]);
        for dep in crate_deps(&runtime_source(&path)) {
            if dep == owner || LAYER_0_CORE.contains(&dep.as_str()) || extra.contains(&dep.as_str()) {
                continue;
            }
            violations.push(format!("{rel} (Layer 0 `{owner}`) -> `{dep}`"));
        }
    }
    assert!(violations.is_empty(), "Layer 0 core modules must not depend on upper layers:\n{}", violations.join("\n"));
}

#[test]
fn layer_1_platform_adapters_never_depend_on_ui_hosts_or_features() {
    let allowed: &[&str] = &["platform", "log", "hex", "i18n", "layout", "support", "store", "time"];
    let mut violations = Vec::new();
    for (rel, path) in rust_files() {
        if is_test_only_file(&rel) || top_module(&rel) != "platform" {
            continue;
        }
        for dep in crate_deps(&runtime_source(&path)) {
            if !allowed.contains(&dep.as_str()) {
                violations.push(format!("{rel} -> `{dep}`"));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "Layer 1 `platform/` adapters must depend only on Layer 0 primitives (never UI, config, hosts, or features):\n{}",
        violations.join("\n")
    );
}

#[test]
fn layer_2_display_render_window_and_ui_have_no_unapproved_reverse_dependencies() {
    let forbidden_hosts: &[&str] = &["app", "taskbar", "settings", "setup", "update"];
    let mut violations = Vec::new();
    for (rel, path) in rust_files() {
        if is_test_only_file(&rel) {
            continue;
        }
        let owner = top_module(&rel);
        if !matches!(owner, "monitors" | "render" | "window" | "ui") {
            continue;
        }
        for dep in crate_deps(&runtime_source(&path)) {
            if dep == owner {
                continue;
            }
            let allowed = match owner {
                "monitors" => LAYER_0_CORE.contains(&dep.as_str()) || matches!(dep.as_str(), "config" | "platform"),
                "render" => !forbidden_hosts.contains(&dep.as_str()) && !FEATURES.contains(&dep.as_str()),
                "window" => {
                    if rel == "src/window/overlay.rs" && dep == "app" {
                        true
                    } else if rel == "src/window/notes.rs" && matches!(dep.as_str(), "notes" | "todo") {
                        true
                    } else {
                        !forbidden_hosts.contains(&dep.as_str()) && !FEATURES.contains(&dep.as_str())
                    }
                }
                "ui" => {
                    if rel == "src/ui/hit.rs" && FEATURES.contains(&dep.as_str()) {
                        true
                    } else if rel == "src/ui/textbox.rs" && dep == "clipboard" {
                        true
                    } else {
                        !forbidden_hosts.contains(&dep.as_str()) && !FEATURES.contains(&dep.as_str())
                    }
                }
                _ => true,
            };
            if !allowed {
                violations.push(format!("{rel} (Layer 2 `{owner}`) -> `{dep}`"));
            }
        }
    }
    assert!(violations.is_empty(), "Layer 2 reverse dependency violation:\n{}", violations.join("\n"));
}

#[test]
fn layer_3_features_never_depend_on_hosts_or_unapproved_siblings() {
    // Ratcheted allowlist of documented legacy/shared cross-feature seams.
    // Do NOT expand this table; extract shared OS primitives to `platform/` or
    // pure helpers to Layer 0 instead.
    let allowed_cross: BTreeMap<&str, &[&str]> = BTreeMap::from([
        ("ai", &["notes", "settings"][..]),
        ("calendar", &["popups"][..]),
        ("clipboard", &[][..]),
        ("controls", &[][..]),
        ("music", &["controls"][..]),
        ("notes", &[][..]),
        ("notifications", &["popups", "search", "settings", "setup"][..]),
        ("popups", &["controls", "notifications", "widgets"][..]),
        ("preview", &[][..]),
        ("screentime", &[][..]),
        ("search", &["clipboard"][..]),
        ("shelf", &["clipboard", "tools"][..]),
        ("taskmgr", &["search"][..]),
        ("todo", &["calendar"][..]),
        ("tools", &["clipboard", "popups"][..]),
        ("wallpaper", &["settings"][..]),
        ("widgets", &["popups", "settings"][..]),
    ]);
    let shared_lower: &[&str] = &["config", "events", "monitors", "panels", "platform", "render", "ui", "window"];

    let mut violations = Vec::new();
    for (rel, path) in rust_files() {
        if is_test_only_file(&rel) {
            continue;
        }
        let owner = top_module(&rel);
        if !FEATURES.contains(&owner) {
            continue;
        }
        let allowed_siblings = allowed_cross.get(owner).copied().unwrap_or(&[]);
        for dep in crate_deps(&runtime_source(&path)) {
            if dep == owner || LAYER_0_CORE.contains(&dep.as_str()) || shared_lower.contains(&dep.as_str()) {
                continue;
            }
            if matches!(dep.as_str(), "app" | "taskbar" | "update") {
                violations.push(format!("{rel}: feature `{owner}` must NEVER depend on shell/app host `{dep}`"));
                continue;
            }
            if !allowed_siblings.contains(&dep.as_str()) {
                violations.push(format!(
                    "{rel}: unapproved cross-feature dependency `{owner}` -> `{dep}` (move shared capability to `platform/` or Layer 0)"
                ));
            }
        }
    }
    assert!(violations.is_empty(), "Layer 3 feature boundary violations:\n{}", violations.join("\n"));
}

#[test]
fn windows_shell_replacement_seams_have_single_owners() {
    let mut violations = Vec::new();

    for (rel, path) in rust_files() {
        if is_test_only_file(&rel) {
            continue;
        }
        let runtime = runtime_source(&path);
        let code_no_strings = blank_strings(&runtime);

        // 1. Explorer taskbar class lookup / creation: never let arbitrary code
        //    run raw FindWindowW("Shell_TrayWnd", ..) and hit Deskmate's TrayHost.
        if (runtime.contains("\"Shell_TrayWnd\"") || runtime.contains("\"Shell_SecondaryTrayWnd\""))
            && !matches!(rel.as_str(), "src/platform/explorer.rs" | "src/taskbar/tray/host.rs")
        {
            violations.push(format!("{rel}: raw Shell_TrayWnd/Shell_SecondaryTrayWnd literal outside `platform/explorer.rs` or `taskbar/tray/host.rs`"));
        }

        if ["SetSystemCursor", "SetCursor", "SPI_SETCURSORS"].iter().any(|name| has_ident(&code_no_strings, name)) && rel != "src/platform/cursor.rs" {
            violations.push(format!("{rel}: route client and session cursor changes through platform::cursor"));
        }

        // 2. Low-level keyboard hooks: single dedicated-thread owner in `platform/keyhook.rs`.
        if (has_ident(&code_no_strings, "SetWindowsHookExW") || has_ident(&code_no_strings, "WH_KEYBOARD_LL"))
            && rel != "src/platform/keyhook.rs"
        {
            violations.push(format!("{rel}: direct WH_KEYBOARD_LL / SetWindowsHookExW outside `platform/keyhook.rs`"));
        }

        // 3. DWM attributes, frame extension & thumbnails: single owner in `platform/dwm.rs`.
        if (has_ident(&code_no_strings, "DwmSetWindowAttribute")
            || has_ident(&code_no_strings, "DwmGetWindowAttribute")
            || has_ident(&code_no_strings, "DwmExtendFrameIntoClientArea")
            || has_ident(&code_no_strings, "DwmRegisterThumbnail")
            || has_ident(&code_no_strings, "DwmUnregisterThumbnail")
            || has_ident(&code_no_strings, "DwmUpdateThumbnailProperties")
            || has_ident(&code_no_strings, "DwmQueryThumbnailSourceSize")
            || has_ident(&code_no_strings, "DWMWA_USE_HOSTBACKDROPBRUSH")
            || has_ident(&code_no_strings, "DWMWA_SYSTEMBACKDROP_TYPE"))
            && rel != "src/platform/dwm.rs"
        {
            violations.push(format!("{rel}: direct DWM attribute/backdrop/thumbnail call outside `platform/dwm.rs`"));
        }

        // 4. AppBar registration & Explorer auto-hide: only `taskbar/appbar.rs` and `taskbar/explorer.rs`.
        if has_ident(&code_no_strings, "SHAppBarMessage") && !matches!(rel.as_str(), "src/taskbar/appbar.rs" | "src/taskbar/explorer.rs") {
            violations.push(format!("{rel}: SHAppBarMessage outside `taskbar/appbar.rs` or `taskbar/explorer.rs`"));
        }

        // 5. Work-area writes (`SystemParametersInfoW` + `SPI_SETWORKAREA`): only `taskbar/workarea.rs`.
        if has_ident(&code_no_strings, "SPI_SETWORKAREA")
            && has_ident(&code_no_strings, "SystemParametersInfoW")
            && rel != "src/taskbar/workarea.rs"
        {
            violations.push(format!("{rel}: SPI_SETWORKAREA write outside `taskbar/workarea.rs`"));
        }

        // 6. Explorer recovery marker: only `taskbar/explorer.rs` and `taskbar/watchdog.rs`.
        if runtime.contains("\"taskbar-hidden.txt\"") && !matches!(rel.as_str(), "src/taskbar/explorer.rs" | "src/taskbar/watchdog.rs") {
            violations.push(format!("{rel}: taskbar-hidden.txt marker outside `taskbar/explorer.rs` or `taskbar/watchdog.rs`"));
        }

        // 7. OS version probe: only `support.rs`.
        if has_ident(&code_no_strings, "RtlGetVersion") && rel != "src/support.rs" {
            violations.push(format!("{rel}: RtlGetVersion outside `src/support.rs`"));
        }
    }

    assert!(violations.is_empty(), "Windows shell replacement single-owner contract violations:\n{}", violations.join("\n"));
}

#[test]
fn overlay_wm_app_messages_are_distinct() {
    let msgs = [
        ("WM_APP_EVENT", events::WM_APP_EVENT),
        ("WM_APP_SHOW", events::WM_APP_SHOW),
        ("WM_APP_TRAY", events::WM_APP_TRAY),
        ("WM_APP_ANIM_DONE", events::WM_APP_ANIM_DONE),
        ("WM_APP_FOREGROUND", events::WM_APP_FOREGROUND),
        ("WM_APP_TASKS", events::WM_APP_TASKS),
        ("WM_APP_NUMBER", events::WM_APP_NUMBER),
        ("WM_APP_PREVIEW", events::WM_APP_PREVIEW),
        ("WM_APP_PICKER", events::WM_APP_PICKER),
        ("WM_APP_QUIT", events::WM_APP_QUIT),
        ("WM_APP_APPBAR", events::WM_APP_APPBAR),
        ("WM_APP_START", events::WM_APP_START),
        ("WM_APP_DOCK_WINDOW", events::WM_APP_DOCK_WINDOW),
        ("WM_APP_SETUP_CLOSE_QUERY", events::WM_APP_SETUP_CLOSE_QUERY),
        ("WM_APP_SETUP_CLOSE_REQUEST", events::WM_APP_SETUP_CLOSE_REQUEST),
        ("WM_APP_ALT_TAB", events::WM_APP_ALT_TAB),
        ("WM_APP_TASKMGR", events::WM_APP_TASKMGR),
        ("WM_APP_SHOW_DESKTOP", events::WM_APP_SHOW_DESKTOP),
        ("WM_APP_CAPS_LOCK", events::WM_APP_CAPS_LOCK),
        ("overlay::PRESENT", overlay::PRESENT),
        ("notch_access::ACT", notch_access::ACT),
        ("notch_access::NOTIFY", notch_access::NOTIFY),
    ];
    let mut seen: BTreeMap<u32, &str> = BTreeMap::new();
    for (name, id) in msgs {
        assert!(id >= WM_APP, "{name} ({id:#x}) must be >= WM_APP ({WM_APP:#x})");
        if let Some(prev) = seen.insert(id, name) {
            panic!("WM_APP collision: {name} and {prev} both use {id:#x}");
        }
    }
}

#[test]
fn windows_10_and_11_compatibility_contract_holds() {
    assert_eq!(support::OLDEST_BUILD, 19041);
    assert!(!dwm::wants_host_backdrop(false));
    assert!(dwm::wants_host_backdrop(true));
    assert!(!dwm::wants_window_backdrop(false));
    assert!(dwm::wants_window_backdrop(true));
    for class in ["Shell_TrayWnd", "Shell_SecondaryTrayWnd"] {
        assert!(explorer::is_explorer_tray_class(class), "{class}");
        assert!(explorer::is_never_fullscreen_class(class), "{class}");
        assert!(explorer::is_no_paste_class(class), "{class}");
        assert!(explorer::IGNORED_SHELL_CLASSES.contains(&class), "{class}");
    }
}
