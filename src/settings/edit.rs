//! Changes single keys in config.toml text, keeping everything else (the
//! user's comments, order and own themes) exactly as it was.

/// `text` with `key = value` set inside `[table]` ("" = top level).
/// `value` is already TOML (`true`, `250`, `"glass"`, `["a"]`).
pub fn set_value(text: &str, table: &str, key: &str, value: &str) -> String {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let entry = format!("{key} = {value}");
    let is_header = |l: &str| l.trim_start().starts_with('[') && l.contains(']');
    // The table's line range: after its header up to the next header.
    let start = if table.is_empty() {
        Some(0)
    } else {
        lines.iter().position(|l| {
            let head = l.split('#').next().unwrap_or("").trim();
            head.strip_prefix('[').and_then(|s| s.strip_suffix(']')).is_some_and(|s| name(s) == table)
        }).map(|i| i + 1)
    };
    let Some(start) = start else {
        let mut out = text.to_string();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(nl);
        }
        if !out.trim().is_empty() {
            out.push_str(nl);
        }
        out.push_str(&format!("[{table}]{nl}{entry}{nl}"));
        return out;
    };
    let mut end = start;
    let mut found = None;
    while end < lines.len() && !is_header(&lines[end]) {
        if let Some(k) = key_of(&lines[end]) {
            if k == key {
                found = Some(end);
                break;
            }
            end = value_end(&lines, end);
        }
        end += 1;
    }
    match found {
        Some(i) => {
            let last = value_end(&lines, i);
            let indent: String = lines[i].chars().take_while(|c| c.is_whitespace()).collect();
            lines.splice(i..=last, [format!("{indent}{entry}")]);
        }
        None => {
            // After the table's last non-blank line (top level: before the first table).
            let at = if table.is_empty() {
                end
            } else {
                (start..end).rev().find(|&i| !lines[i].trim().is_empty()).map_or(start, |i| i + 1)
            };
            lines.insert(at, entry);
        }
    }
    let mut out = lines.join(nl);
    out.push_str(nl);
    out
}

// Settings writes simple names, which TOML also allows in quotes.
fn name(s: &str) -> &str {
    let s = s.trim();
    ['"', '\''].into_iter().find_map(|q| s.strip_prefix(q)?.strip_suffix(q)).unwrap_or(s)
}

/// The key a `key = value` line sets, if it is one.
fn key_of(line: &str) -> Option<&str> {
    let t = line.trim_start();
    if t.starts_with('#') || t.starts_with('[') {
        return None;
    }
    Some(name(t.split_once('=')?.0))
}

/// The last line of the value starting on line `i` (multi-line arrays).
fn value_end(lines: &[String], i: usize) -> usize {
    let mut depth = 0i32;
    for (j, l) in lines.iter().enumerate().skip(i) {
        let v = if j == i { l.split_once('=').map_or("", |x| x.1) } else { l.as_str() };
        let mut quote = None;
        let mut chars = v.chars();
        while let Some(c) = chars.next() {
            if let Some(q) = quote {
                if q == '"' && c == '\\' {
                    chars.next();
                } else if c == q {
                    quote = None;
                }
                continue;
            }
            match c {
                '"' | '\'' => quote = Some(c),
                '#' => break,
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => {}
            }
        }
        if depth <= 0 {
            return j;
        }
    }
    i
}

// Parsed paths, never a split on periods: a theme may contain quotes, dots,
// brackets, Unicode or '#'. The already-pinned TOML parser provides the
// source span of each existing value, including nested/dotted/inline keys.
// Edits keep the rest of the file byte-identical.
fn segment(name: &str) -> String {
    if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) {
        name.to_owned()
    } else {
        toml_string(name)
    }
}

fn dotted(parts: &[&str]) -> String {
    parts.iter().map(|p| segment(p)).collect::<Vec<_>>().join(".")
}

fn parsed_value(value: &str) -> Result<toml::Value, String> {
    let mut one: toml::Table = toml::from_str(&format!("value = {value}")).map_err(|_| "invalid settings value".to_string())?;
    if one.len() != 1 { return Err("invalid settings value".into()); }
    one.remove("value").ok_or_else(|| "invalid settings value".to_string())
}

fn raw_section<'a>(mut section: &'a mut toml::Table, path: &[&str]) -> Result<&'a mut toml::Table, String> {
    for part in path {
        section = section.entry((*part).to_owned()).or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .as_table_mut().ok_or_else(|| "settings section is not a table".to_string())?;
    }
    Ok(section)
}

fn insert_at_header(text: &str, end: usize, entry: &str, nl: &str) -> Option<String> {
    let tail = text.get(end..)?;
    // After the complete header line, including its inline comment.
    if let Some(newline) = tail.find('\n') {
        let mut out = text.to_owned();
        out.insert_str(end + newline + 1, &format!("{entry}{nl}"));
        Some(out)
    } else {
        Some(format!("{text}{nl}{entry}{nl}"))
    }
}

fn checked_path_value(text: &str, path: &[&str], key: &str, value: &str) -> Result<String, String> {
    use toml::de::{DeTable, DeValue};
    use std::ops::Range;

    let mut expected: toml::Table = toml::from_str(text).map_err(|_| "settings are not valid TOML".to_string())?;
    let desired = parsed_value(value)?;
    let target = raw_section(&mut expected, path)?;
    let before = target.get(key).cloned();
    if before.as_ref().is_some_and(|v| same_value(v, &desired)) { return Ok(text.to_owned()); }
    target.insert(key.to_owned(), desired);

    let syntax = DeTable::parse(text).map_err(|_| "can't locate settings in TOML".to_string())?;
    let mut table = syntax.get_ref();
    let mut matched = 0;
    let mut header: Option<(usize, Range<usize>)> = None;
    let mut inline: Option<(usize, Range<usize>, bool)> = None;
    for part in path {
        let Some((_, node)) = table.iter().find(|(k, _)| k.get_ref().as_ref() == *part) else { break };
        let DeValue::Table(next) = node.get_ref() else { return Err("settings section is not a table".into()); };
        table = next;
        matched += 1;
        let span = node.span();
        if let Some(s) = text.get(span.clone()) {
            if s.starts_with('[') && s.ends_with(']') { header = Some((matched, span)); }
            else if s.starts_with('{') && s.ends_with('}') { inline = Some((matched, span, !table.is_empty())); }
        }
    }
    let valid = |candidate: &str| toml::from_str::<toml::Table>(candidate).is_ok_and(|a| same_table(&a, &expected));

    if let Some(old_value) = before {
        // Exact decoded path and parser span. Never guess at a similarly
        // named header or assignment in comments / multiline strings.
        if matched != path.len() { return Err("can't locate settings path".into()); }
        let (_, node) = table.iter().find(|(k, _)| k.get_ref().as_ref() == key)
            .ok_or_else(|| "can't locate settings key".to_string())?;
        let span = node.span();
        let current = text.get(span.clone()).ok_or_else(|| "invalid settings span".to_string())?;
        if !parsed_value(current).is_ok_and(|v| same_value(&v, &old_value)) {
            return Err("ambiguous settings span".into());
        }
        let mut candidate = text.to_owned();
        candidate.replace_range(span, value);
        return valid(&candidate).then_some(candidate).ok_or_else(|| "settings edit would change unrelated values".into());
    }

    // Insertion is tried only at parsed boundaries; even a legal candidate
    // must produce exactly the intended TOML tree. Unrepresentable/ambiguous
    // structures fail closed, rather than rewriting the user's config.
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut parts = path.to_vec();
    parts.push(key);

    if let Some((depth, span, occupied)) = inline {
        let entry = format!("{} = {value}", dotted(&parts[depth..]));
        let end = span.end - 1;
        let previous = text.get(span.start + 1..end).unwrap_or("").trim_end();
        let sep = if occupied && !previous.ends_with(',') { ", " } else { " " };
        let mut candidate = text.to_owned();
        candidate.insert_str(end, &format!("{sep}{entry} "));
        if valid(&candidate) { return Ok(candidate); }
    }
    if let Some((depth, span)) = header {
        let entry = format!("{} = {value}", dotted(&parts[depth..]));
        if let Some(candidate) = insert_at_header(text, span.end, &entry, nl) {
            if valid(&candidate) { return Ok(candidate); }
        }
    }
    if !path.is_empty() {
        // A missing/implicit profile section can normally be declared
        // explicitly. Preserve all existing bytes and append just its leaf.
        let mut candidate = text.to_owned();
        if !candidate.is_empty() && !candidate.ends_with('\n') { candidate.push_str(nl); }
        if !candidate.trim().is_empty() { candidate.push_str(nl); }
        candidate.push_str(&format!("[{}]{nl}{} = {value}{nl}", dotted(path), segment(key)));
        if valid(&candidate) { return Ok(candidate); }
    }
    // A root dotted assignment can also add a leaf to a pre-existing
    // dotted path without converting that user's formatting to a header.
    let mut candidate = text.to_owned();
    let start = if text.starts_with('\u{feff}') { '\u{feff}'.len_utf8() } else { 0 };
    candidate.insert_str(start, &format!("{} = {value}{nl}", dotted(&parts)));
    if valid(&candidate) { return Ok(candidate); }
    Err("settings edit would make an ambiguous TOML change".into())
}

#[cfg(test)]
fn checked_values(old: &str, table: &str, keys: &[(&str, &str)]) -> Result<String, String> {
    let path = if table.is_empty() { vec![] } else { vec![table] };
    keys.iter().try_fold(old.to_owned(), |text, (key, value)| checked_path_value(&text, &path, key, value))
}
fn same_table(a: &toml::Table, b: &toml::Table) -> bool {
    a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| same_value(v, w)))
}

fn same_value(a: &toml::Value, b: &toml::Value) -> bool {
    use toml::Value;
    match (a, b) {
        (Value::Float(x), Value::Float(y)) if x.is_nan() && y.is_nan() => x.is_sign_negative() == y.is_sign_negative(),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same_value(x, y)),
        (Value::Table(x), Value::Table(y)) => same_table(x, y),
        _ => a == b,
    }
}

// Turning off Auto-hide is the ordinary Always Show mode: keep room for
// maximized windows. Overlay remains an explicit, separate opt-in.
pub(crate) fn dock_autohide_keys(on: bool) -> &'static [(&'static str, &'static str)] {
    if on { &[("autohide", "true")] }
    else { &[("autohide", "false"), ("under", "false")] }
}

/// Sets one key in config.toml on disk (the island reloads it by itself).
/// Refuses a change the config would reject; returns the new config.
pub fn save_key(table: &str, key: &str, value: &str) -> Result<crate::config::Config, String> {
    save_keys(table, &[(key, value)])
}

/// Sets several keys of one table at once.
pub fn save_keys(table: &str, keys: &[(&str, &str)]) -> Result<crate::config::Config, String> {
    save_keys_receipt(table, keys).map(|r| r.config)
}

/// The visual acknowledgment follows the actual atomic write, compared
/// against the exact file snapshot used to compute its replacement.
pub(crate) struct SaveReceipt {
    pub(crate) config: crate::config::Config,
    pub(crate) changed: bool,
}

pub(crate) fn save_keys_receipt(table: &str, keys: &[(&str, &str)]) -> Result<SaveReceipt, String> {
    save_keys_checked(table, keys, None, None)
}

/// A Settings gesture is bound to the selected theme displayed when it
/// was made. Global settings don't need this fence; visual writes do.
pub(crate) fn save_keys_for_theme(table: &str, keys: &[(&str, &str)], theme: &str) -> Result<SaveReceipt, String> {
    save_keys_checked(table, keys, Some(theme), None)
}

pub(crate) fn save_metric(table: &str, key: &str, value: &str, metric: super::dock_preview::Metric, base: f32, theme: &str)
    -> Result<SaveReceipt, String> {
    save_keys_checked(table, &[(key, value)], Some(theme), Some((metric, base)))
}

#[cfg(test)]
fn metric_unchanged(text: &str, metric: super::dock_preview::Metric, base: f32) -> Result<(), String> {
    let cfg = crate::config::parse(text).map_err(|e| e.to_string())?;
    if metric.current(&cfg.taskbar) != base { return Err("dock metric changed during drag; ignored stale release".into()); }
    Ok(())
}

struct Prepared {
    text: String,
    config: crate::config::Config,
    changed: bool,
}

fn prepare_values(old: &str, table: &str, keys: &[(&str, &str)], expected_theme: Option<&str>,
    expected_metric: Option<(super::dock_preview::Metric, f32)>) -> Result<Prepared, String> {
    use crate::config::{Config, parse};
    let prior = parse(old).map_err(|e| e.to_string())?;
    let owner = prior.theme_profile_id();
    let scoped = keys.iter().any(|(k, _)| Config::is_theme_visual_key(table, k));
    if (scoped || expected_metric.is_some()) && expected_theme.is_some_and(|theme| theme != owner) {
        return Err("selected theme changed; ignored stale settings action".into());
    }
    if let Some((metric, base)) = expected_metric {
        if metric.current(&prior.taskbar) != base { return Err("dock metric changed during drag; ignored stale release".into()); }
    }
    let global = if table.is_empty() { vec![] } else { vec![table] };
    let profile = ["theme_profiles", owner, table];
    let mut text = old.to_owned();
    let mut effective = prior.clone();
    // A historical hide="off" is valid, but enabling Auto-hide alone
    // would otherwise change no behavior and leave its rule inaccessible.
    // Repair only this explicit enable action, atomically with its pair.
    let mut writes = keys.to_vec();
    if table == "taskbar" && prior.taskbar.hide == crate::config::BarHide::Off
        && keys.iter().any(|(key, value)| *key == "autohide" && parsed_value(value).ok().and_then(|v| v.as_bool()) == Some(true))
        && !keys.iter().any(|(key, _)| *key == "hide")
    {
        writes.push(("hide", "\"maximized\""));
    }
    for (key, value) in &writes {
        let is_scoped = Config::is_theme_visual_key(table, key);
        let path = if is_scoped { &profile[..] } else { &global[..] };
        let candidate = checked_path_value(&text, path, key, value)?;
        if is_scoped {
            // A no-op selection must not create an override that silently
            // freezes an inherited value, nor trigger a success animation.
            let next = parse(&candidate).map_err(|e| format!("refused {table} {key}: {e}"))?;
            if effective.same_effective_settings(&next) { continue; }
            effective = next;
        } else {
            effective = parse(&candidate).map_err(|e| format!("refused {table} {key}: {e}"))?;
        }
        text = candidate;
    }
    let config = parse(&text).map_err(|e| format!("refused {table} {keys:?}: {e}"))?;
    let mut changed = exact_semantic_change(old, &text, &config);
    // Choosing Theme rather than a fixed legacy engine can be a meaningful
    // persistence change, even if today's engine is the same. Save the
    // future-follow token and update its selector, but don't play a visual
    // impact for a window effect that did not change.
    if table == "taskbar" && !keys.is_empty() && keys.iter().all(|(k, _)| *k == "window_effect")
        && prior.taskbar.window_effect == config.taskbar.window_effect { changed = false; }
    Ok(Prepared { text, config, changed })
}

fn read_snapshot(path: &std::path::Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        // Locked or damaged: writing now would lose every other setting.
        Err(e) => Err(format!("can't read the settings: {e}")),
    }
}

fn save_keys_checked(table: &str, keys: &[(&str, &str)], expected_theme: Option<&str>,
    expected_metric: Option<(super::dock_preview::Metric, f32)>) -> Result<SaveReceipt, String> {
    use std::io::Write;
    use std::sync::{Mutex, atomic::{AtomicU64, Ordering}};
    // Serialize all in-process settings writers, including Dock menus and
    // background callbacks. The exact raw reread also catches outside edits.
    static WRITER: Mutex<()> = Mutex::new(());
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let _guard = WRITER.lock().map_err(|_| "settings writer unavailable".to_string())?;
    let path = crate::config::config_path();
    let old = read_snapshot(&path)?;
    let base = old.as_deref().unwrap_or("");
    let Prepared { text, config, changed } = prepare_values(base, table, keys, expected_theme, expected_metric)?;
    if text == base {
        if read_snapshot(&path)? != old { return Err("settings changed; retry".into()); }
        return Ok(SaveReceipt { config, changed: false });
    }

    // Unique sibling temp keeps separate processes from reusing one pending
    // filename. Only an owned, newly created file is ever removed on failure.
    let tmp = path.with_extension(format!("toml.tmp-{}-{}", std::process::id(), NEXT_TMP.fetch_add(1, Ordering::Relaxed)));
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)
        .map_err(|e| format!("save failed: {e}"))?;
    let written = file.write_all(text.as_bytes()).and_then(|_| file.sync_all());
    drop(file);
    let result = (|| {
        written.map_err(|e| format!("save failed: {e}"))?;
        // Compare the actual raw snapshot, including file absence, just
        // before atomic replacement. Never claim a stale action succeeded.
        if read_snapshot(&path)? != old { return Err("settings changed; retry".into()); }
        std::fs::rename(&tmp, &path).map_err(|e| format!("save failed: {e}"))
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    crate::config::watch::saved();
    Ok(SaveReceipt { config, changed })
}

/// Formatting and inactive sparse overrides do not represent a new visual
/// state. Compare the effective typed values from that exact file snapshot.
fn exact_semantic_change(old: &str, new: &str, config: &crate::config::Config) -> bool {
    let old_table = toml::from_str::<toml::Table>(old);
    let new_table = toml::from_str::<toml::Table>(new);
    if !matches!((old_table,new_table),(Ok(a),Ok(b)) if !same_table(&a,&b)) { return false; }
    crate::config::parse(old).is_ok_and(|prior| !prior.same_effective_settings(config))
}
/// A TOML basic string.
pub fn toml_string(s: &str) -> String {
    use std::fmt::Write;
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_ascii_control() => write!(out, "\\u{:04X}", c as u32).unwrap(),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A one-line TOML array of strings.
pub fn toml_array(items: &[String]) -> String {
    format!("[{}]", items.iter().map(|s| toml_string(s)).collect::<Vec<_>>().join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme_switch(text: &str, theme: &str) -> Prepared {
        prepare_values(text, "", &[("theme", &toml_string(theme))], None, None).unwrap()
    }

    #[test]
    fn profile_edits_survive_theme_switches_and_keep_globals_and_comments() {
        use crate::config::{BALATRO_THEME, BarSpeed};
        let old = "theme = \"graphite\" # previous stock name\r\n[taskbar]\r\nheight = 34 # inherited size\r\nspeed = \"calm\"\r\nunder = true # overlay mode\r\nautohide = false\r\npinned = [] # user's pins\r\n[island]\r\nopacity = 70\r\n[ music ]\r\ntint = true\r\nlyrics = true # global lyrics\r\n";
        let next = prepare_values(old, "taskbar", &[("height", "54"), ("speed", "\"quick\""), ("under", "false")], Some(BALATRO_THEME), None).unwrap();
        assert!(next.changed);
        assert_eq!(next.config.theme_profile_id(), BALATRO_THEME);
        assert_eq!(next.config.taskbar.height, 54.0);
        assert_eq!(next.config.taskbar.speed, BarSpeed::Quick);
        assert!(!next.config.taskbar.under);
        assert!(next.text.contains("height = 34 # inherited size\r\n"));
        assert!(next.text.contains("under = false # overlay mode\r\n"));
        assert!(next.text.contains("pinned = [] # user's pins\r\n"));
        assert!(next.text.contains("[theme_profiles.balatro.taskbar]\r\n"));
        let next = prepare_values(&next.text, "island", &[("opacity", "82")], Some(BALATRO_THEME), None).unwrap();
        let next = prepare_values(&next.text, "music", &[("tint", "false")], Some(BALATRO_THEME), None).unwrap();
        assert_eq!(next.config.island.opacity, Some(82.0));
        assert!(!next.config.music.tint);
        assert!(next.config.music.lyrics);
        assert!(next.text.contains("lyrics = true # global lyrics\r\n"));

        let light = theme_switch(&next.text, "light");
        assert_eq!(light.config.taskbar.height, 34.0);
        assert_eq!(light.config.taskbar.speed, BarSpeed::Calm);
        assert_eq!(light.config.island.opacity, Some(70.0));
        assert!(light.config.music.tint);
        assert!(!light.config.taskbar.under);
        let light = prepare_values(&light.text, "taskbar", &[("height", "42"), ("speed", "\"normal\"")], Some("light"), None).unwrap();
        let light = prepare_values(&light.text, "island", &[("opacity", "90")], Some("light"), None).unwrap();
        assert_eq!(light.config.island.opacity, Some(90.0));

        let back = theme_switch(&light.text, BALATRO_THEME);
        assert_eq!(back.config.taskbar.height, 54.0);
        assert_eq!(back.config.taskbar.speed, BarSpeed::Quick);
        assert_eq!(back.config.island.opacity, Some(82.0));
        assert!(!back.config.music.tint);
        assert!(back.config.music.lyrics);
        let raw: toml::Table = toml::from_str(&back.text).unwrap();
        assert_eq!(raw["taskbar"]["height"].as_integer(), Some(34));
        assert_eq!(raw["taskbar"]["speed"].as_str(), Some("calm"));
        assert_eq!(raw["taskbar"]["under"].as_bool(), Some(false));
        assert_eq!(raw["theme_profiles"]["light"]["taskbar"]["height"].as_integer(), Some(42));
        assert_eq!(raw["theme_profiles"][BALATRO_THEME]["taskbar"]["height"].as_integer(), Some(54));
        assert_eq!(raw["music"]["tint"].as_bool(), Some(true));
    }

    #[test]
    fn profile_names_are_exact_decoded_toml_segments_and_existing_spans_are_preserved() {
        use crate::config::BarSpeed;
        let name = "Studio. \"A\" # ] 日本";
        let quoted = toml_string(name);
        let old = format!("theme = {quoted}\n[themes.{quoted}]\ntint = \"#334455\"\n[theme_profiles.{quoted}.taskbar] # header comment\n\"hei\\u0067ht\" = 44 # exact old leaf\n[theme_profiles.other.taskbar]\nheight = 30\n");
        let updated = prepare_values(&old, "taskbar", &[("height", "48"), ("speed", "\"quick\"")], Some(name), None).unwrap();
        assert!(updated.text.contains("\"hei\\u0067ht\" = 48 # exact old leaf"));
        assert!(updated.text.contains("[theme_profiles.other.taskbar]\nheight = 30\n"));
        assert_eq!(updated.config.theme_profile_id(), name);
        assert_eq!(updated.config.taskbar.height, 48.0);
        assert_eq!(updated.config.taskbar.speed, BarSpeed::Quick);
        let raw: toml::Table = toml::from_str(&updated.text).unwrap();
        assert_eq!(raw["theme_profiles"][name]["taskbar"]["height"].as_integer(), Some(48));

        // Existing dotted assignments and inline profile tables use the
        // same decoded path and retain their formatting/other values.
        let dotted = format!("theme = {quoted}\ntheme_profiles.{quoted}.taskbar.height = 44 # dotted\n");
        let edited = prepare_values(&dotted, "taskbar", &[("height", "46"), ("speed", "\"calm\"")], Some(name), None).unwrap();
        assert!(edited.text.contains("height = 46 # dotted"));
        assert_eq!(edited.config.taskbar.speed, BarSpeed::Calm);
        let inline = format!("theme = {quoted}\ntheme_profiles = {{ {quoted} = {{ taskbar = {{ height = 44 }} }} }} # inline\n");
        let edited = prepare_values(&inline, "taskbar", &[("height", "46"), ("gap", "14")], Some(name), None).unwrap();
        assert!(edited.text.contains("height = 46"));
        assert!(edited.text.ends_with(" # inline\n"));
        assert_eq!(edited.config.taskbar.height, 46.0);
        assert_eq!(edited.config.taskbar.gap, 14.0);
    }

    #[test]
    fn legacy_profile_fallback_writes_canonical_but_real_custom_graphite_stays_separate() {
        use crate::config::BALATRO_THEME;
        let old = "theme = \"graphite\"\n[theme_profiles.graphite.taskbar]\nheight = 44 # old alias\n";
        let next = prepare_values(old, "taskbar", &[("height", "52")], Some(BALATRO_THEME), None).unwrap();
        assert!(next.text.contains("height = 44 # old alias\n"));
        assert!(next.text.contains("[theme_profiles.balatro.taskbar]\nheight = 52"));
        assert_eq!(next.config.taskbar.height, 52.0);
        let custom = format!("{old}\n[themes.graphite]\ntint = \"#334455\"\n");
        let next = prepare_values(&custom, "taskbar", &[("height", "52")], Some("graphite"), None).unwrap();
        assert_eq!(next.config.theme_profile_id(), "graphite");
        assert!(!next.text.contains("theme_profiles.balatro"));
        assert!(next.text.contains("height = 52 # old alias\n"));
    }

    #[test]
    fn equal_visual_edits_and_stale_same_metric_theme_actions_do_not_write_a_profile() {
        use crate::config::BALATRO_THEME;
        use super::super::dock_preview::Metric;
        let source = "theme = \"graphite\"\n[taskbar]\nheight = 44\nspeed = \"quick\"\n";
        let equal = prepare_values(source, "taskbar", &[("height", "44"), ("speed", "\"quick\"")], Some(BALATRO_THEME), None).unwrap();
        assert!(!equal.changed);
        assert_eq!(equal.text, source);
        let switched = theme_switch(source, "light");
        assert_eq!(switched.config.taskbar.height_set(), 44.0);
        assert!(prepare_values(&switched.text, "taskbar", &[("height", "56")], Some(BALATRO_THEME), Some((Metric::Height, 44.0))).is_err());
        assert!(prepare_values(&switched.text, "taskbar", &[("height", "56")], Some("light"), Some((Metric::Height, 42.0))).is_err());
        assert!(prepare_values(&switched.text, "island", &[("opacity", "80")], Some(BALATRO_THEME), None).is_err());
        assert!(prepare_values(&switched.text, "music", &[("tint", "true")], Some(BALATRO_THEME), None).is_err());
        // Genuine global actions and their paired values still act globally.
        let global = prepare_values(&switched.text, "taskbar", dock_autohide_keys(false), Some(BALATRO_THEME), None).unwrap();
        assert!(!global.config.taskbar.autohide && !global.config.taskbar.under);
        assert!(!global.text.contains("theme_profiles"));
        // Refused typed values and injected sibling keys cannot be committed.
        assert!(prepare_values(source, "taskbar", &[("speed", "\"impossible\"")], Some(BALATRO_THEME), None).is_err());
        assert!(prepare_values(source, "taskbar", &[("height", "56\ngap = 0")], Some(BALATRO_THEME), None).is_err());
    }

    #[test]
    fn legacy_hide_off_can_be_enabled_without_erasing_an_explicit_always_rule() {
        use crate::config::BarHide;
        let old = "[taskbar]\nautohide = false\nhide = \"off\" # legacy\n";
        let next = prepare_values(old, "taskbar", dock_autohide_keys(true), None, None).unwrap();
        assert!(next.changed);
        assert_eq!(next.config.taskbar.hiding(), BarHide::Maximized);
        assert!(next.text.contains("hide = \"maximized\" # legacy"));
        let always = prepare_values("[taskbar]\nautohide = false\nhide = \"always\"\n", "taskbar", dock_autohide_keys(true), None, None).unwrap();
        assert_eq!(always.config.taskbar.hiding(), BarHide::Always);
    }

    #[test]
    fn choosing_theme_from_fixed_same_engine_persists_mode_without_false_impact() {
        use crate::config::{ProfileWindowEffect, WindowEffect, BALATRO_THEME};
        let old = "theme = \"balatro\"\n[theme_profiles.balatro.taskbar]\nwindow_effect = \"casino\"\n";
        let next = prepare_values(old, "taskbar", &[("window_effect", "\"theme\"")], Some(BALATRO_THEME), None).unwrap();
        assert_eq!(next.config.profile_window_effect_mode(), ProfileWindowEffect::Theme);
        assert_eq!(next.config.taskbar.window_effect, WindowEffect::Casino);
        assert!(next.text.contains("window_effect = \"theme\""));
        assert!(!next.changed);
        let repeated = prepare_values(&next.text, "taskbar", &[("window_effect", "\"theme\"")], Some(BALATRO_THEME), None).unwrap();
        assert_eq!(repeated.text, next.text);
        assert!(!repeated.changed);
    }

    #[test]
    fn feedback_receipt_compares_exact_file_used_for_write() {
        // An unrelated edit is already in the current file. Choosing the
        // current theme again changes neither outcome nor visual receipt.
        let old = "theme = \"graphite\"\n[taskbar]\nheight = 60\n";
        let no_op = checked_values(old, "", &[("theme", "\"graphite\"")]).unwrap();
        assert!(!exact_semantic_change(old,&no_op,&crate::config::parse(&no_op).unwrap()));
        let change = checked_values(old, "", &[("theme", "\"glass\"")]).unwrap();
        assert!(exact_semantic_change(old,&change,&crate::config::parse(&change).unwrap()));
        let default = checked_values("", "", &[("theme", "\"glass\"")]).unwrap();
        assert!(!exact_semantic_change("",&default,&crate::config::parse(&default).unwrap()));
    }

    #[test]
    fn stale_metric_drag_cannot_overwrite_external_size() {
        use super::super::dock_preview::Metric;
        assert!(metric_unchanged("[taskbar]\nheight = 48\n", Metric::Height, 48.0).is_ok());
        assert!(metric_unchanged("[taskbar]\nheight = 60\n", Metric::Height, 48.0).is_err());
        assert!(metric_unchanged("[taskbar]\ngap = 12\n", Metric::Gap, 8.0).is_err());
    }

    #[test]
    fn always_show_clears_stale_overlay_atomically_but_explicit_overlay_remains_available() {
        let old = "[taskbar]\nautohide = true\nunder = true\nheight = 34\n";
        let text = checked_values(old, "taskbar", dock_autohide_keys(false)).unwrap();
        let cfg = crate::config::parse(&text).unwrap();
        assert!(cfg.taskbar.keeps_room());
        assert!(!cfg.taskbar.autohide && !cfg.taskbar.under);
        assert_eq!(cfg.taskbar.height, 34.0);
        let explicit = checked_values(&text, "taskbar", &[("under", "true")]).unwrap();
        assert!(!crate::config::parse(&explicit).unwrap().taskbar.keeps_room());
        let hidden = checked_values(&explicit, "taskbar", dock_autohide_keys(true)).unwrap();
        let shown = checked_values(&hidden, "taskbar", dock_autohide_keys(false)).unwrap();
        assert!(crate::config::parse(&shown).unwrap().taskbar.keeps_room());
    }

    #[test]
    fn replaces_a_key_in_its_table_and_keeps_comments() {
        let t = "# mine\n[island]\n# delay\nhover_delay_ms = 250 # fast\nshape = \"hanging\"\n";
        assert_eq!(
            set_value(t, "island", "hover_delay_ms", "400"),
            "# mine\n[island]\n# delay\nhover_delay_ms = 400\nshape = \"hanging\"\n"
        );
    }

    #[test]
    fn key_names_must_match_exactly() {
        let t = "[island]\nhover_delay_ms_x = 1\n";
        assert_eq!(set_value(t, "island", "hover_delay_ms", "2"), "[island]\nhover_delay_ms_x = 1\nhover_delay_ms = 2\n");
    }

    #[test]
    fn inserts_into_an_existing_table_before_the_next_one() {
        let t = "[island]\nshape = \"hanging\"\n\n[popups]\nmic = true\n";
        assert_eq!(
            set_value(t, "island", "dodge", "\"off\""),
            "[island]\nshape = \"hanging\"\ndodge = \"off\"\n\n[popups]\nmic = true\n"
        );
    }

    #[test]
    fn appends_a_missing_table() {
        assert_eq!(set_value("theme = \"glass\"\n", "music", "lyrics", "true"), "theme = \"glass\"\n\n[music]\nlyrics = true\n");
        assert_eq!(set_value("", "music", "lyrics", "true"), "[music]\nlyrics = true\n");
    }

    #[test]
    fn top_level_keys_go_before_the_first_table() {
        let t = "# hi\n[island]\nshape = \"hanging\"\n";
        assert_eq!(set_value(t, "", "theme", "\"black\""), "# hi\ntheme = \"black\"\n[island]\nshape = \"hanging\"\n");
        let t2 = "theme = \"glass\"\n[island]\n";
        assert_eq!(set_value(t2, "", "theme", "\"light\""), "theme = \"light\"\n[island]\n");
    }

    #[test]
    fn a_multi_line_array_is_replaced_whole() {
        let t = "panels = [\n  \"music\",\n  \"clipboard\",\n]\n[island]\n";
        assert_eq!(set_value(t, "", "panels", "[\"music\"]"), "panels = [\"music\"]\n[island]\n");
    }

    #[test]
    fn windows_line_endings_are_kept() {
        let t = "[island]\r\nshape = \"hanging\"\r\n";
        assert_eq!(set_value(t, "island", "shape", "\"floating\""), "[island]\r\nshape = \"floating\"\r\n");
    }

    #[test]
    fn toml_strings_are_escaped() {
        assert_eq!(toml_string(r#"a"b\c"#), r#""a\"b\\c""#);
        assert_eq!(toml_array(&["music".into(), "taskmgr".into()]), "[\"music\", \"taskmgr\"]");
    }

    #[test]
    fn a_comment_does_not_cause_a_duplicate_table() {
        let t = "[music] # player = auto\nlyrics = false\n";
        assert_eq!(set_value(t, "music", "lyrics", "true"), "[music] # player = auto\nlyrics = true\n");
    }

    #[test]
    fn matching_keys_in_a_neighbouring_table_are_left_alone() {
        let t = "[a]\n[b] # x = 2\nx = 2\n";
        assert_eq!(set_value(t, "a", "x", "1"), "[a]\nx = 1\n[b] # x = 2\nx = 2\n");
    }

    #[test]
    fn a_spaced_header_stays_as_written() {
        let t = "[  island\t]  # layout\r\n  dodge = true\r\n";
        assert_eq!(set_value(t, "island", "dodge", "false"), "[  island\t]  # layout\r\n  dodge = false\r\n");
    }

    #[test]
    fn quoted_keys_and_table_names_can_be_changed() {
        let t = "['music']\n\"lyrics\" = false\n'player' = 'auto'\n";
        let t = set_value(t, "music", "lyrics", "true");
        assert_eq!(set_value(&t, "music", "player", "'new'"), "['music']\nlyrics = true\nplayer = 'new'\n");
    }

    #[test]
    fn literal_paths_do_not_end_an_array_early() {
        let t = "paths = [\n  'D:\\music]#demo',\n  'other',\n]\nkeep = true\n";
        assert_eq!(set_value(t, "", "paths", "[]"), "paths = []\nkeep = true\n");
    }

    #[test]
    fn escaped_quotes_and_backslashes_do_not_change_bracket_depth() {
        let t = "items = [\n  \"a\\\"]\",\n  \"tail\\\\\", # ]\n]\nkeep = 1\n";
        assert_eq!(set_value(t, "", "items", "[]"), "items = []\nkeep = 1\n");
    }

    #[test]
    fn nested_array_rows_are_not_table_headers() {
        let t = "[a]\nrows = [\n  [1, 2],\n  [3, 4],\n]\nx = 2\n[b]\nx = 7\n";
        assert_eq!(set_value(t, "a", "x", "5"), t.replacen("x = 2", "x = 5", 1));
    }

    #[test]
    fn pasted_line_breaks_and_control_bytes_round_trip_as_escapes() {
        assert_eq!(toml_string("a\r\nb\tc"), r#""a\r\nb\tc""#);
        assert_eq!(toml_string("caf├⌐\u{0}\u{7f}"), r#""caf├⌐\u0000\u007F""#);
        assert_eq!(toml_array(&["a\nb".into()]), r#"["a\nb"]"#);
    }
    #[test]
    fn checked_edit_only_touches_requested_values_and_keeps_comments() {
        let old = "[island] # look = here\nshape = 'hanging'\n[popups]\nmic = true\n";
        let new = checked_values(old, "island", &[("shape", "\"floating\""), ("dodge", "\"off\"")]).unwrap();
        assert!(new.contains("[island] # look = here"));
        assert!(new.contains("[popups]\nmic = true"));
        assert!(crate::config::parse(&new).is_ok());
    }

    #[test]
    fn multiline_header_text_is_left_alone_and_value_injection_refused() {
        let old = "example = '''\n[music]\nlyrics = false\n'''\n[music]\nlyrics = false\n";
        let actual = checked_values(old, "music", &[("lyrics", "true")]).unwrap();
        assert_eq!(actual, "example = '''\n[music]\nlyrics = false\n'''\n[music]\nlyrics = true\n");
        assert!(checked_values("", "music", &[("lyrics", "true\nplayer = 'other'")]).is_err());
        assert!(checked_values("music = true", "music", &[("lyrics", "true")]).is_err());
    }

    #[test]
    fn unrelated_nan_values_do_not_prevent_saving_a_setting() {
        let old = "[taskbar]\nicons = nan\n[island]\nshape = 'hanging'\n";
        let new = checked_values(old, "island", &[("shape", "\"floating\"")]).unwrap();
        assert!(new.contains("icons = nan"));
        assert!(new.contains("shape = \"floating\""));
    }

}
