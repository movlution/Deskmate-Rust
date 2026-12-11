//! The backup source of synced lyrics: NetEase Cloud Music's public search
//! and lyric pages, asked only when LRCLIB has none (`[music] lyrics_backup`).
//! No key and no account; it gets the song's title and artist.

use super::lyrics::{LyricLine, parse_lrc};
use crate::net::{Net, url_encode};

const BASE: &str = "https://music.163.com/api";
/// Search hits looked at.
const HITS: usize = 10;
/// Fewer timed lines than this is a placeholder, not lyrics.
const FEW_LINES: usize = 3;

/// One song from a search.
#[derive(Debug, PartialEq)]
struct Hit {
    id: u64,
    name: String,
    artists: Vec<String>,
    duration_ms: u64,
}

fn hits(v: &serde_json::Value) -> Vec<Hit> {
    let Some(songs) = v.pointer("/result/songs").and_then(|s| s.as_array()) else { return Vec::new() };
    songs
        .iter()
        .filter_map(|s| {
            let artists = s.get("artists")?.as_array()?.iter().filter_map(|a| a.get("name")?.as_str().map(str::to_string)).collect();
            Some(Hit { id: s.get("id")?.as_u64()?, name: s.get("name")?.as_str()?.to_string(), artists, duration_ms: s.get("duration").and_then(|d| d.as_u64()).unwrap_or(0) })
        })
        .collect()
}

fn same_words(a: &str, b: &str) -> bool {
    let words = |s: &str| s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    let (a, b) = (words(a), words(b));
    !a.is_empty() && !b.is_empty() && (a.contains(&b) || b.contains(&a))
}

/// Whether `h` is the song playing: by one of its artists (when we know the
/// artist), named alike, and as long (when we know how long, give or take
/// `slack_ms`): another version would be out of step.
fn is_the_song(h: &Hit, title: &str, artist: &str, duration_ms: u64, slack_ms: u64) -> bool {
    let by = artist.is_empty() || h.artists.iter().any(|a| same_words(a, artist));
    let long = duration_ms == 0 || h.duration_ms.abs_diff(duration_ms) <= slack_ms;
    by && long && same_words(&h.name, title)
}

/// Credits NetEase puts in front of the words, as "作词 : Someone"
/// (lyrics by), and a short label before a colon in general.
fn is_credit(text: &str) -> bool {
    let Some((label, _)) = text.split_once(" : ").or_else(|| text.split_once('：')) else { return false };
    let label = label.trim();
    label.chars().count() <= 6 && label.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
}

/// The timed lines of a lyric page, without credits; none for an
/// instrumental ("纯音乐": pure music) or a placeholder.
fn lines(v: &serde_json::Value) -> Vec<LyricLine> {
    let Some(lrc) = v.pointer("/lrc/lyric").and_then(|l| l.as_str()) else { return Vec::new() };
    if lrc.contains("纯音乐") {
        return Vec::new();
    }
    let lines: Vec<LyricLine> = parse_lrc(lrc).into_iter().filter(|l| !is_credit(&l.text)).collect();
    if lines.iter().filter(|l| !l.text.is_empty()).count() < FEW_LINES { Vec::new() } else { lines }
}

/// Synced lyrics for the song, or none.
pub fn lookup(net: &Net, title: &str, artist: &str, duration_ms: u64, slack_ms: u64) -> windows::core::Result<Vec<LyricLine>> {
    let terms = format!("{title} {artist}");
    let url = format!("{BASE}/search/get?s={}&type=1&limit={HITS}", url_encode(terms.trim()));
    let Some(found) = net.json(&url)? else { return Ok(Vec::new()) };
    for h in hits(&found).iter().filter(|h| is_the_song(h, title, artist, duration_ms, slack_ms)) {
        let Some(page) = net.json(&format!("{BASE}/song/lyric?id={}&lv=1", h.id))? else { continue };
        let found = lines(&page);
        if !found.is_empty() {
            return Ok(found);
        }
    }
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(name: &str, artist: &str, duration_ms: u64) -> Hit {
        Hit { id: 1, name: name.into(), artists: vec![artist.into()], duration_ms }
    }

    #[test]
    fn search_answers_are_read() {
        let v = serde_json::json!({"result": {"songs": [
            {"id": 7, "name": "Lights", "artists": [{"name": "Band X"}, {"name": "Guest"}], "duration": 237692},
            {"name": "no id"}
        ]}});
        assert_eq!(hits(&v), [Hit { id: 7, name: "Lights".into(), artists: vec!["Band X".into(), "Guest".into()], duration_ms: 237_692 }]);
        assert!(hits(&serde_json::json!({"code": -462})).is_empty());
    }

    #[test]
    fn only_the_same_song_by_the_same_artist_and_length_counts() {
        let song = hit("Lights", "Band X", 237_692);
        assert!(is_the_song(&song, "Lights", "band x", 238_000, 3_000));
        assert!(is_the_song(&hit("Lights (Remastered)", "Band X", 237_692), "Lights", "Band X", 0, 3_000));
        assert!(is_the_song(&song, "Lights", "", 0, 3_000));
        assert!(!is_the_song(&song, "Lights", "Band X", 320_000, 3_000), "a live version");
        assert!(!is_the_song(&song, "Lights", "Someone Else", 237_692, 3_000));
        assert!(!is_the_song(&song, "Darkness", "Band X", 237_692, 3_000));
    }

    #[test]
    fn credits_and_placeholders_are_not_lyrics() {
        let page = |lrc: &str| serde_json::json!({"lrc": {"lyric": lrc}});
        let v = page(
            "[00:00.000] 作词 : Someone\n[00:01.000] 作曲 : Someone\n[00:05.47]Yesterday, all my troubles\n[00:13.23]Now it looks as though\n[00:16.93]Oh, I believe: in yesterday",
        );
        let texts: Vec<String> = lines(&v).into_iter().map(|l| l.text).collect();
        assert_eq!(texts, ["Yesterday, all my troubles", "Now it looks as though", "Oh, I believe: in yesterday"]);
        assert!(lines(&page("[00:00.00]纯音乐，请欣赏")).is_empty());
        assert!(lines(&page("[00:01.00]just one")).is_empty());
        assert!(lines(&serde_json::json!({"lrc": {"lyric": ""}})).is_empty());
    }

    #[test]
    #[ignore = "asks NetEase on the internet"]
    fn live_lookup_finds_a_well_known_song() {
        let net = Net::new().unwrap();
        let found = lookup(&net, "Yesterday", "The Beatles", 125_400, 3_000).unwrap();
        assert!(found.iter().any(|l| l.text.contains("Yesterday")), "{found:?}");
    }
}
