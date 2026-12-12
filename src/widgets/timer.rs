//! A countdown: runs, pauses, ends. Times are in ms on Windows' uptime
//! clock, which also runs while the PC sleeps.

use std::time::Duration;

use windows::Win32::System::SystemInformation::GetTickCount64;

use crate::events::{AppEvent, EventSender};

/// The longest timer that can be set (s): a day.
pub const LONGEST: u64 = 24 * 3600;
/// The waiting thread looks at the clock at least this often, so a timer
/// that ran out while the PC slept is noticed soon after it wakes.
const LOOK_MS: u64 = 20_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum State {
    #[default]
    Idle,
    Running {
        end: u64,
    },
    Paused {
        left: u64,
    },
    /// Ran out, not yet dismissed.
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Timer {
    pub state: State,
    /// Its whole length (s).
    pub secs: u64,
    /// Counts starts, so an end set before a pause or a stop is ignored.
    pub run: u64,
}

impl Timer {
    pub fn start(self, secs: u64, now: u64) -> Timer {
        Timer { state: State::Running { end: now + secs * 1000 }, secs, run: self.run + 1 }
    }

    pub fn pause_or_go_on(self, now: u64) -> Timer {
        match self.state {
            State::Running { end } => Timer { state: State::Paused { left: end.saturating_sub(now) }, ..self },
            State::Paused { left } => Timer { state: State::Running { end: now + left }, run: self.run + 1, ..self },
            _ => self,
        }
    }

    pub fn stop(self) -> Timer {
        Timer { state: State::Idle, ..self }
    }

    /// The wait begun as `run` is over: the timer's end, unless it was
    /// paused, stopped or started again since.
    pub fn ended(self, run: u64) -> Option<Timer> {
        (run == self.run && matches!(self.state, State::Running { .. })).then_some(Timer { state: State::Done, ..self })
    }

    /// What is left, while there is a countdown.
    pub fn left(self, now: u64) -> Option<u64> {
        match self.state {
            State::Running { end } => Some(end.saturating_sub(now)),
            State::Paused { left } => Some(left),
            State::Idle | State::Done => None,
        }
    }

    /// How much is left, 1 to 0.
    pub fn fraction(self, now: u64) -> f32 {
        let total = self.secs.max(1) * 1000;
        self.left(now).map_or(0.0, |l| l as f32 / total as f32).clamp(0.0, 1.0)
    }
}

/// "24:59", "1:00:00"; a started second counts whole.
pub fn left_text(ms: u64) -> String {
    let s = ms.div_ceil(1000);
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// A typed length in seconds: "25" (minutes), "1:30" (minutes and
/// seconds), "1:00:00", or with units: "90s", "1h30m", "1h 30", "2 h".
/// None when it isn't one, is zero, or is longer than a day.
pub fn parse_length(text: &str) -> Option<u64> {
    let t: String = text.trim().to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
    if t.is_empty() {
        return None;
    }
    let secs = if t.contains(':') {
        let parts: Vec<u64> =
            t.split(':').map(|p| if !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()) { p.parse().ok() } else { None }).collect::<Option<_>>()?;
        match parts[..] {
            [m, s] if s < 60 => m * 60 + s,
            [h, m, s] if m < 60 && s < 60 => h * 3600 + m * 60 + s,
            _ => return None,
        }
    } else {
        let (mut secs, mut last, mut rest) = (0u64, 0u64, t.as_str());
        while !rest.is_empty() {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 || digits > 5 {
                return None;
            }
            let n: u64 = rest[..digits].parse().ok()?;
            rest = &rest[digits..];
            let letters = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
            let unit = match &rest[..letters] {
                "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
                "m" | "min" | "mins" | "minute" | "minutes" => 60,
                "s" | "sec" | "secs" | "second" | "seconds" => 1,
                // A bare number: minutes, or the next unit down.
                "" => match last {
                    0 | 3600 => 60,
                    60 => 1,
                    _ => return None,
                },
                _ => return None,
            };
            // Each unit once, from large to small.
            if last != 0 && unit >= last {
                return None;
            }
            rest = &rest[letters..];
            secs += n * unit;
            last = unit;
        }
        secs
    };
    (1..=LONGEST).contains(&secs).then_some(secs)
}

pub fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

/// Sends `TimerEnded` when the running `t` runs out.
pub fn wait(t: Timer, tx: EventSender) {
    let State::Running { end } = t.state else { return };
    crate::net::spawn("timer", move || {
        loop {
            let left = end.saturating_sub(now_ms());
            if left == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(left.min(LOOK_MS)));
        }
        tx.send(AppEvent::TimerEnded(t.run));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pausing_keeps_what_is_left() {
        let t = Timer::default().start(300, 1_000);
        assert_eq!(t.left(61_000), Some(240_000));
        let p = t.pause_or_go_on(61_000);
        assert_eq!(p.left(900_000), Some(240_000));
        let on = p.pause_or_go_on(900_000);
        assert_eq!((on.left(900_000), on.left(1_020_000)), (Some(240_000), Some(120_000)));
        assert!((on.fraction(900_000) - 0.8).abs() < 0.001);
    }

    #[test]
    fn only_the_current_runs_end_counts() {
        let t = Timer::default().start(300, 0);
        assert_eq!(t.ended(t.run).map(|t| t.state), Some(State::Done));
        assert_eq!(t.pause_or_go_on(10).ended(t.run), None);
        let resumed = t.pause_or_go_on(10).pause_or_go_on(20);
        assert_eq!(resumed.ended(t.run), None);
        assert_eq!(t.stop().ended(t.run), None);
        assert_eq!(t.start(15, 50).ended(t.run), None);
    }

    #[test]
    fn a_typed_length_is_read_as_people_write_it() {
        assert_eq!(parse_length("25"), Some(1500));
        assert_eq!(parse_length(" 1:30 "), Some(90));
        assert_eq!(parse_length("1:00:00"), Some(3600));
        assert_eq!(parse_length("90s"), Some(90));
        assert_eq!(parse_length("1h30m"), Some(5400));
        assert_eq!(parse_length("1h 30"), Some(5400));
        assert_eq!(parse_length("2 H"), Some(7200));
        assert_eq!(parse_length("3m20"), Some(200));
        assert_eq!(parse_length("10 min"), Some(600));
        for bad in ["", "0", "abc", "1:75", "5x", "30m1h", "1h1h", "1:", "25:00:00", "-5", "1.5"] {
            assert_eq!(parse_length(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_countdown_reads_like_a_clock() {
        assert_eq!(left_text(25 * 60_000), "25:00");
        assert_eq!(left_text(59_001), "1:00");
        assert_eq!(left_text(9_000), "0:09");
        assert_eq!(left_text(60 * 60_000), "1:00:00");
        assert_eq!(left_text(0), "0:00");
    }
}
