//! Synced lyrics from LRCLIB (opt-in: `[music] lyrics = true`), and from
//! NetEase when it has none (`netease.rs`, `[music] lyrics_backup`).

#[derive(Clone, Debug, PartialEq)]
pub struct LyricLine {
    pub at_ms: u32,
    pub text: String,
}

use crate::events::{AppEvent, EventSender};
use crate::log;
use crate::net::{Net, url_encode};

/// A search hit must be this close to the track length to count.
const DURATION_SLACK_MS: u64 = 3_000;

/// Parses "[mm:ss]" / "[mm:ss.xx]" / "[mm:ss.xxx]" stamps (several per line
/// allowed). Lines without a valid stamp, like "[ar:...]", are ignored.
pub fn parse_lrc(s: &str) -> Vec<LyricLine> {
    let mut out = Vec::new();
    for raw in s.lines() {
        let mut rest = raw.trim_start();
        let mut stamps = Vec::new();
        while let Some(after) = rest.strip_prefix('[') {
            let Some(end) = after.find(']') else { break };
            match parse_stamp(&after[..end]) {
                Some(ms) => stamps.push(ms),
                None => break,
            }
            rest = &after[end + 1..];
        }
        let text = rest.trim();
        out.extend(stamps.into_iter().map(|at_ms| LyricLine { at_ms, text: text.to_string() }));
    }
    out.sort_by_key(|l| l.at_ms);
    out
}

fn parse_stamp(t: &str) -> Option<u32> {
    let (mm, rest) = t.split_once(':')?;
    let mm: u32 = mm.trim().parse().ok()?;
    let (ss, frac) = rest.split_once('.').unwrap_or((rest, ""));
    let ss: u32 = ss.parse().ok()?;
    if ss >= 60 || !frac.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let frac_ms = match frac.len() {
        0 => 0,
        1 => frac.parse::<u32>().ok()? * 100,
        2 => frac.parse::<u32>().ok()? * 10,
        _ => frac[..3].parse::<u32>().ok()?,
    };
    Some((mm * 60 + ss) * 1000 + frac_ms)
}

/// The line being sung at `pos_ms`: the last one that has started.
pub fn current_line(lines: &[LyricLine], pos_ms: u64) -> Option<usize> {
    let n = lines.partition_point(|l| l.at_ms as u64 <= pos_ms);
    n.checked_sub(1)
}

/// What we know about a track when asking for its lyrics.
pub struct TrackQuery {
    pub key: (String, String),
    pub album: String,
    pub duration_ms: u64,
    /// Ask NetEase when LRCLIB has none.
    pub backup: bool,
}

/// Fetches synced lyrics once in the background and sends
/// `AppEvent::Lyrics` (empty lines when there are none or on any error).
pub fn fetch(tx: EventSender, q: TrackQuery) {
    crate::net::spawn("lyrics", move || {
        let lines = lookup(&q).unwrap_or_else(|e| {
            log::debug(&format!("lyrics lookup failed: {e}"));
            Vec::new()
        });
        tx.send(AppEvent::Lyrics { key: q.key, lines });
    });
}

fn synced(v: &serde_json::Value) -> Option<Vec<LyricLine>> {
    let lines = parse_lrc(v.get("syncedLyrics")?.as_str()?);
    (!lines.is_empty()).then_some(lines)
}

/// Words that mark a bracketed part of a video title as noise, as in
/// "(Official Video)" or "[Lyrics]".
const TITLE_NOISE: [&str; 12] = ["official", "video", "audio", "lyric", "visuali", "remaster", "hd", "4k", "mv", "live", "feat", "ft."];

/// Words that mark a part after " - " as a version, not the song, as in
/// "Yesterday - Remastered 2009".
const VERSION_NOISE: [&str; 6] = ["remaster", "live", "version", "mono", "stereo", "edit"];

/// Opening and closing quotes a video title may put around the song.
const QUOTES: [(char, char); 3] = [('"', '"'), ('\u{201C}', '\u{201D}'), ('\u{2018}', '\u{2019}')];

fn strip_noise(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find(['(', '[']) {
        let close = if rest.as_bytes()[i] == b'(' { ')' } else { ']' };
        let Some(j) = rest[i..].find(close) else { break };
        let inner = rest[i + 1..i + j].to_lowercase();
        out.push_str(&rest[..i]);
        if !TITLE_NOISE.iter().any(|w| inner.contains(w)) {
            out.push_str(&rest[i..=i + j]);
        }
        rest = &rest[i + j + 1..];
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Song and artist from a video-style title: "Artist - Song (Official
/// Video)" by channel "ArtistVEVO" becomes ("Song", "Artist"). Used for a
/// second search when the plain title and artist find nothing.
pub fn clean_terms(title: &str, artist: &str) -> (String, String) {
    let mut a = artist.trim().trim_end_matches(" - Topic").to_string();
    if a.to_ascii_lowercase().ends_with("vevo") {
        a.truncate(a.len() - 4);
        a = a.trim().to_string();
    }
    // 'Band performs "Song" LIVE on …': the song is what is quoted.
    if let Some((before, song)) = quoted(title) {
        let lower = before.to_lowercase();
        let by = ["performs", "perform", "sings", "covers"].iter().find_map(|w| lower.find(w).map(|i| before[..i].trim()));
        let by = by.or_else(|| before.trim().strip_suffix(['-', '\u{2013}', ':']).map(str::trim));
        return (song, by.filter(|b| !b.is_empty()).map_or(a, str::to_string));
    }
    let mut t = strip_noise(title);
    if let Some((left, _)) = t.split_once(" | ") {
        t = left.trim().to_string();
    }
    t = without_feature(&t);
    if let Some((left, right)) = t.rsplit_once(" - ")
        && VERSION_NOISE.iter().any(|w| right.to_lowercase().contains(w))
    {
        t = left.trim().to_string();
    }
    for sep in [" - ", " \u{2013} ", " \u{2014} "] {
        if let Some((l, r)) = t.split_once(sep) {
            a = l.trim().to_string();
            t = r.trim().to_string();
            break;
        }
    }
    (t, a)
}

/// The text before a quoted song in `title`, and the song.
fn quoted(title: &str) -> Option<(&str, String)> {
    QUOTES.iter().find_map(|&(open, close)| {
        let i = title.find(open)?;
        let rest = &title[i + open.len_utf8()..];
        let j = rest.find(close)?;
        let song = rest[..j].trim();
        (!song.is_empty()).then(|| (&title[..i], song.to_string()))
    })
}

/// "Song feat. Someone" is "Song": the search knows it by its main artist.
fn without_feature(t: &str) -> String {
    let lower = t.to_lowercase();
    match [" feat. ", " ft. ", " featuring "].iter().filter_map(|w| lower.find(w)).min() {
        Some(i) => t[..i].trim().to_string(),
        None => t.to_string(),
    }
}

fn search(net: &Net, title: &str, artist: &str, duration_ms: u64) -> windows::core::Result<Vec<LyricLine>> {
    let url = format!("https://lrclib.net/api/search?artist_name={}&track_name={}", url_encode(artist), url_encode(title));
    pick(net.json(&url)?, duration_ms)
}

/// The first search hit with synced lyrics as long as the track (give or
/// take `DURATION_SLACK_MS`): another version would be out of step.
fn pick(answer: Option<serde_json::Value>, duration_ms: u64) -> windows::core::Result<Vec<LyricLine>> {
    let Some(serde_json::Value::Array(hits)) = answer else { return Ok(Vec::new()) };
    let close = |h: &&serde_json::Value| {
        let d = h.get("duration").and_then(|d| d.as_f64()).unwrap_or(0.0) * 1000.0;
        duration_ms == 0 || (d - duration_ms as f64).abs() <= DURATION_SLACK_MS as f64
    };
    Ok(hits.iter().filter(close).find_map(synced).unwrap_or_default())
}

/// LRCLIB first; when it has none, or can't be reached, the backup.
fn lookup(q: &TrackQuery) -> windows::core::Result<Vec<LyricLine>> {
    let net = Net::new()?;
    let found = lrclib(&net, q).unwrap_or_else(|e| {
        log::debug(&format!("LRCLIB lookup failed: {e}"));
        Vec::new()
    });
    if !found.is_empty() || !q.backup {
        return Ok(found);
    }
    let (t, a) = clean_terms(&q.key.0, &q.key.1);
    let (t, a) = if t.is_empty() { (q.key.0.clone(), q.key.1.clone()) } else { (t, a) };
    super::netease::lookup(&net, &t, &a, q.duration_ms, DURATION_SLACK_MS)
}

fn lrclib(net: &Net, q: &TrackQuery) -> windows::core::Result<Vec<LyricLine>> {
    let (title, artist) = (&q.key.0, &q.key.1);
    let base = "https://lrclib.net/api";
    let exact = format!("{base}/get?artist_name={}&track_name={}&album_name={}&duration={}", url_encode(artist), url_encode(title), url_encode(&q.album), q.duration_ms / 1000);
    if let Some(lines) = net.json(&exact)?.as_ref().and_then(synced) {
        return Ok(lines);
    }
    let found = search(net, title, artist, q.duration_ms)?;
    if !found.is_empty() {
        return Ok(found);
    }
    let (t, a) = clean_terms(title, artist);
    if t.is_empty() {
        return Ok(found);
    }
    if (t.as_str(), a.as_str()) != (title.as_str(), artist.as_str()) {
        let found = search(net, &t, &a, q.duration_ms)?;
        if !found.is_empty() {
            return Ok(found);
        }
    }
    // Last, the words alone, for an artist written another way.
    let url = format!("{base}/search?q={}", url_encode(&format!("{t} {a}")));
    pick(net.json(&url)?, q.duration_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_titles_are_cleaned_into_song_and_artist() {
        let c = |t: &str, a: &str| clean_terms(t, a);
        assert_eq!(c("Ariana Grande - 7 rings (Official Video)", "ArianaGrandeVevo"), ("7 rings".into(), "Ariana Grande".into()));
        assert_eq!(c("Blinding Lights [Official Audio]", "The Weeknd - Topic"), ("Blinding Lights".into(), "The Weeknd".into()));
        assert_eq!(c("Dark Romance | Playlist", "Beautii"), ("Dark Romance".into(), "Beautii".into()));
        assert_eq!(c("Yesterday", "The Beatles"), ("Yesterday".into(), "The Beatles".into()));
    }

    #[test]
    fn quoted_songs_versions_and_features_are_found_in_titles() {
        let c = |t: &str, a: &str| clean_terms(t, a);
        let s = |t: &str, a: &str| (t.to_string(), a.to_string());
        assert_eq!(c("Band X performs \"Lights\" LIVE on Radio 101.5 Bus", "Radio 101.5"), s("Lights", "Band X"));
        assert_eq!(c("Band X - \u{201C}Lights\u{201D} (Live Session)", "Some Channel"), s("Lights", "Band X"));
        assert_eq!(c("\"Lights\" by the sea", "Band X"), s("Lights", "Band X"));
        assert_eq!(c("Yesterday - Remastered 2009", "The Beatles"), s("Yesterday", "The Beatles"));
        assert_eq!(c("Song One (feat. Someone)", "Band X"), s("Song One", "Band X"));
        assert_eq!(c("Band X - Song One ft. Someone [Official Video]", "BandXVEVO"), s("Song One", "Band X"));
        assert_eq!(c("Song One (Live)", "Band X"), s("Song One", "Band X"));
    }

    fn l(at_ms: u32, text: &str) -> LyricLine {
        LyricLine { at_ms, text: text.into() }
    }

    #[test]
    fn parses_multiple_stamps_per_line() {
        let v = parse_lrc("[00:12.50][01:02]Chorus\n[00:05.1] Verse one ");
        assert_eq!(v, [l(5_100, "Verse one"), l(12_500, "Chorus"), l(62_000, "Chorus")]);
    }

    #[test]
    fn ignores_metadata_tags() {
        let v = parse_lrc("[ar:Someone]\n[ti:Song]\n[length: 03:20]\n[00:01.00]Hi\nno stamp here");
        assert_eq!(v, [l(1_000, "Hi")]);
    }

    #[test]
    fn three_digit_fractions_are_milliseconds() {
        assert_eq!(parse_lrc("[00:01.250]x"), [l(1_250, "x")]);
    }

    #[test]
    fn current_line_before_first_is_none() {
        let v = [l(5_000, "a"), l(9_000, "b")];
        assert_eq!(current_line(&v, 4_999), None);
        assert_eq!(current_line(&[], 10), None);
    }

    #[test]
    fn current_line_picks_last_started() {
        let v = [l(5_000, "a"), l(9_000, "b"), l(12_000, "c")];
        assert_eq!(current_line(&v, 5_000), Some(0));
        assert_eq!(current_line(&v, 11_999), Some(1));
        assert_eq!(current_line(&v, 99_000), Some(2));
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// Network check, run by hand: `cargo test live_lookup -- --ignored`.
    #[test]
    #[ignore]
    fn live_lookup_finds_a_well_known_song() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let q = TrackQuery { key: ("Bohemian Rhapsody".into(), "Queen".into()), album: "A Night at the Opera".into(), duration_ms: 354_000, backup: false };
        let lines = lookup(&q).expect("request works");
        assert!(lines.len() > 20, "got {} lines", lines.len());
    }
}
