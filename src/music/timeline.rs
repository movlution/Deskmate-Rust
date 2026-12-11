//! Position estimation and choosing which media session to show.

use super::MediaSnapshot;

/// One media session as seen by the picker.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionState {
    pub id: String,
    pub playing: bool,
    /// When it last started playing or changed track (tick ms).
    pub last_active_ms: u64,
}

/// Where playback is at `now_ms`: frozen while paused, advancing by
/// elapsed time x rate while playing, never past the end or before the
/// last reported position.
pub fn estimate_position(s: &MediaSnapshot, now_ms: u64) -> u64 {
    let mut pos = s.position_ms as f64;
    if s.playing {
        let elapsed = now_ms.saturating_sub(s.updated_at_ms) as f64;
        pos += elapsed * s.rate.max(0.0);
    }
    let pos = pos as u64;
    if s.duration_ms > 0 { pos.min(s.duration_ms) } else { pos }
}

/// From when a reported position counts on while playing: not before the
/// report, and not before playback started again. Many players don't report
/// anew when they resume, and counting from the old report would add the
/// whole pause and put the lyrics ahead.
pub fn counting_from(reported_ms: u64, resumed_ms: u64) -> u64 {
    reported_ms.max(resumed_ms)
}

/// How far back a late position report may pull the shown time before it
/// counts as a real seek.
pub const BACK_JITTER_MS: u64 = 1_500;

/// The position to show: while playing, a small step back (a player's
/// report arriving late) is held until the estimate catches up, so the
/// time never ticks back and forth over a second; a real seek moves at once.
pub fn steady_position(last_shown: Option<u64>, estimate: u64, playing: bool) -> u64 {
    match last_shown {
        Some(p) if playing && estimate < p && p - estimate <= BACK_JITTER_MS => p,
        _ => estimate,
    }
}

/// Which session to show: a playing one (the most recently started), else
/// the one Windows calls current, else the most recently active.
pub fn pick_session(list: &[SessionState], current: Option<&str>) -> Option<usize> {
    let most_recent = |playing_only: bool| list.iter().enumerate().filter(|(_, s)| !playing_only || s.playing).max_by_key(|(_, s)| s.last_active_ms).map(|(i, _)| i);
    most_recent(true).or_else(|| current.and_then(|c| list.iter().position(|s| s.id == c))).or_else(|| most_recent(false))
}

/// How many times to look again for art that a player sends late.
pub const ART_RETRIES: u8 = 4;

/// Whether to read the track again for album art: browsers often send the
/// title first and the thumbnail a moment later, without another event (and
/// until then still the last track's).
pub fn art_retry_due(tries: u8) -> bool {
    tries < ART_RETRIES
}

/// The picture to show once the thumbnail was `read` again: not the last
/// track's (`before`) until the last look (`settled`), and what is shown
/// (`current`) stays when nothing was read.
pub fn choose_art<T: PartialEq>(read: Option<T>, current: Option<T>, before: Option<&T>, settled: bool) -> Option<T> {
    match read {
        None => current,
        Some(a) if !settled && before == Some(&a) => current,
        Some(a) => Some(a),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn art_is_looked_at_a_few_times_after_each_new_track() {
        assert!(art_retry_due(0));
        assert!(art_retry_due(ART_RETRIES - 1));
        assert!(!art_retry_due(ART_RETRIES));
    }

    #[test]
    fn the_last_tracks_picture_is_not_taken_for_the_new_ones() {
        let (old, new) = ("old", "new");
        // The browser still gives the old picture: none for now.
        assert_eq!(choose_art(Some(old), None, Some(&old), false), None);
        // Then the new one.
        assert_eq!(choose_art(Some(new), None, Some(&old), false), Some(new));
        // Still the same at the last look: the new track has the same picture.
        assert_eq!(choose_art(Some(old), None, Some(&old), true), Some(old));
        // Nothing read this time: what is shown stays.
        assert_eq!(choose_art(None, Some(new), Some(&old), false), Some(new));
        assert_eq!(choose_art(Some(new), None, None, false), Some(new));
    }

    fn snap(playing: bool, pos: u64, dur: u64, at: u64, rate: f64) -> MediaSnapshot {
        MediaSnapshot { playing, position_ms: pos, duration_ms: dur, updated_at_ms: at, rate, ..Default::default() }
    }

    #[test]
    fn small_late_corrections_never_tick_the_time_backwards() {
        // A report arriving late pulls the estimate back 300 ms: hold.
        assert_eq!(steady_position(Some(69_100), 68_800, true), 69_100);
        // Caught up again: follow the estimate.
        assert_eq!(steady_position(Some(69_100), 69_400, true), 69_400);
        // A real seek back moves at once.
        assert_eq!(steady_position(Some(69_100), 30_000, true), 30_000);
        // Paused, or nothing shown yet: the estimate as is.
        assert_eq!(steady_position(Some(69_100), 68_800, false), 68_800);
        assert_eq!(steady_position(None, 68_800, true), 68_800);
    }

    #[test]
    fn a_pause_does_not_count_as_played_time() {
        // Reported 10 s in at tick 1 000; paused, then playing again at tick
        // 31 000 with no new report: at tick 32 000 it is 11 s in, not 41 s.
        let s = snap(true, 10_000, 200_000, counting_from(1_000, 31_000), 1.0);
        assert_eq!(estimate_position(&s, 32_000), 11_000);
        // A fresh report after resuming counts from itself.
        assert_eq!(counting_from(31_500, 31_000), 31_500);
        // A session already playing when first seen keeps its report.
        assert_eq!(counting_from(1_000, 0), 1_000);
    }

    #[test]
    fn paused_position_does_not_advance() {
        assert_eq!(estimate_position(&snap(false, 30_000, 200_000, 1_000, 1.0), 61_000), 30_000);
    }

    #[test]
    fn playing_advances_by_elapsed_times_rate() {
        assert_eq!(estimate_position(&snap(true, 30_000, 200_000, 1_000, 1.0), 11_000), 40_000);
        assert_eq!(estimate_position(&snap(true, 30_000, 200_000, 1_000, 2.0), 11_000), 50_000);
    }

    #[test]
    fn position_clamps_to_duration() {
        assert_eq!(estimate_position(&snap(true, 190_000, 200_000, 0, 1.0), 60_000), 200_000);
    }

    #[test]
    fn clock_before_update_does_not_go_backwards() {
        assert_eq!(estimate_position(&snap(true, 5_000, 200_000, 10_000, 1.0), 9_000), 5_000);
    }

    fn s(id: &str, playing: bool, at: u64) -> SessionState {
        SessionState { id: id.into(), playing, last_active_ms: at }
    }

    #[test]
    fn picker_prefers_playing_session_over_windows_current() {
        let list = [s("spotify", false, 50), s("chrome", true, 10)];
        assert_eq!(pick_session(&list, Some("spotify")), Some(1));
    }

    #[test]
    fn picker_takes_most_recently_started_of_several_playing() {
        let list = [s("a", true, 10), s("b", true, 90), s("c", true, 40)];
        assert_eq!(pick_session(&list, None), Some(1));
    }

    #[test]
    fn picker_falls_back_to_current_then_most_recent() {
        let list = [s("a", false, 10), s("b", false, 90)];
        assert_eq!(pick_session(&list, Some("a")), Some(0));
        assert_eq!(pick_session(&list, None), Some(1));
        assert_eq!(pick_session(&[], None), None);
    }
}
