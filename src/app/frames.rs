//! The closed island's little redrawn animations: the clock turning over
//! (`flap`), a level popup's number rolling (`popup::roll`), and a new cover
//! flipping in like a card (`ui::turn`). Each is a few redraws; one timer runs while any
//! of them does, and none starts with Windows' animation effects off.

use super::*;
use crate::popups::roll::{self, Roll};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;

/// One frame (ms).
const FRAME_MS: u32 = 15;

#[derive(Default)]
pub(super) struct Frames {
    /// The closed clock as last drawn, and when (tick ms).
    clock: (String, u64),
    /// The time the clock is turning over from, and since when.
    flap: Option<(String, u64, f32)>,
    /// A level popup's number and level as last drawn.
    level: Option<(String, f32)>,
    /// What its number rolls from, and since when.
    roll: Option<(String, f32, u64, f32)>,
    /// The closed island's cover as last drawn.
    cover: Option<ID2D1Bitmap1>,
    /// The cover it is turning over from (none: the note), and since when.
    turn: Option<(Option<ID2D1Bitmap1>, u64, f32)>,
    timer: bool,
}

// Snapshot pace at each start so changing Settings cannot jump an existing frame.
fn base_elapsed(elapsed: u64, pace: f32) -> u64 {
    (elapsed as f64 / pace as f64) as u64
}

impl App {
    /// The closed clock's time, and what it turns over from and how far.
    pub(super) fn idle_clock(&mut self) -> (String, Option<(String, f32)>) {
        let time = clock::clock_text().0;
        let now = Self::now_ms();
        let (shown, at) = std::mem::replace(&mut self.frames.clock, (time.clone(), now));
        if windows_animates() && flap::turns(&shown, &time, now.saturating_sub(at)) {
            self.frames.flap = Some((shown, now, self.visual.motion_pace()));
        }
        let turning = self.frames.flap.as_ref().filter(|_| windows_animates()).and_then(|(old, from, pace)| Some((old.clone(), flap::progress(base_elapsed(now.saturating_sub(*from), *pace))?)));
        if turning.is_none() {
            self.frames.flap = None;
        }
        (time, turning)
    }

    /// Where a level popup's number rolls from, while it does.
    pub(super) fn level_roll(&mut self, kind: Option<&PopupKind>) -> Option<Roll> {
        let now = Self::now_ms();
        let shown = kind.and_then(popup::level_of);
        if let (Some((text, _)), Some((was, level))) = (&shown, self.frames.level.take())
            && windows_animates()
            && roll::rolls(&was, text)
        {
            // From what is on screen, even half way through the last roll.
            let level = match &self.frames.roll {
                Some((_, from, at, pace)) => roll::progress(base_elapsed(now.saturating_sub(*at), *pace)).map_or(level, |t| from + (level - from) * roll::ease(t)),
                None => level,
            };
            self.frames.roll = Some((was, level, now, self.visual.motion_pace()));
        }
        self.frames.level = shown;
        let rolling = self.frames.roll.as_ref().filter(|_| windows_animates()).and_then(|(text, level, at, pace)| Some(Roll { text: text.clone(), level: *level, t: roll::progress(base_elapsed(now.saturating_sub(*at), *pace))? }));
        if rolling.is_none() {
            self.frames.roll = None;
        }
        rolling
    }

    /// The cover the closed island turns over from and how far, when a
    /// new one has come.
    pub(super) fn cover_turn(&mut self, art: Option<&ID2D1Bitmap1>) -> Option<(Option<ID2D1Bitmap1>, f32)> {
        let now = Self::now_ms();
        let was = std::mem::replace(&mut self.frames.cover, art.cloned());
        // A new song's cover, not the first one shown nor one going away.
        if windows_animates() && was.is_some() && art.is_some() && was.as_ref() != art {
            self.frames.turn = Some((was, now, self.visual.motion_pace()));
        }
        let turning = self.frames.turn.as_ref().filter(|_| windows_animates()).and_then(|(old, at, pace)| Some((old.clone(), crate::ui::turn::progress(base_elapsed(now.saturating_sub(*at), *pace))?)));
        if turning.is_none() {
            self.frames.turn = None;
        }
        turning
    }

    /// Forgets what the island at `size` doesn't show, so it doesn't play
    /// later; runs the frame timer while something still moves.
    pub(super) fn keep_frames(&mut self, size: SizeClass) {
        let f = &mut self.frames;
        if size != SizeClass::Idle {
            f.flap = None;
        }
        if size != SizeClass::Level {
            (f.roll, f.level) = (None, None);
        }
        if size != SizeClass::Collapsed {
            f.turn = None;
        }
        let running = f.flap.is_some() || f.roll.is_some() || f.turn.is_some();
        if running != f.timer {
            f.timer = running;
            unsafe {
                if running {
                    SetTimer(Some(self.hwnd()), TIMER_FRAMES, FRAME_MS, None);
                } else {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_FRAMES);
                }
            }
        }
    }

    pub(super) fn on_frames_timer(&mut self) {
        if self.content_shown && !self.paused {
            self.redraw();
        } else {
            self.keep_frames(SizeClass::Expanded);
        }
    }
}

#[cfg(test)]
#[test]
fn decorative_frames_use_their_starting_pace() {
    for (pace, roll_end, flap_end, turn_end) in [(1.5,390,510,630),(1.0,260,340,420),(0.6,156,204,252)] {
        assert!(roll::progress(base_elapsed(roll_end-1,pace)).is_some());
        assert!(roll::progress(base_elapsed(roll_end+1,pace)).is_none());
        assert!(flap::progress(base_elapsed(flap_end-1,pace)).is_some());
        assert!(flap::progress(base_elapsed(flap_end+1,pace)).is_none());
        assert!(crate::ui::turn::progress(base_elapsed(turn_end-1,pace)).is_some());
        assert!(crate::ui::turn::progress(base_elapsed(turn_end+1,pace)).is_none());
    }
}

/// The closed island's cover in `r`, turning over from `turn`'s.
pub(super) fn draw_cover(p: &mut Painter, r: RectF, art: Option<&ID2D1Bitmap1>, color: Rgba, turn: Option<&(Option<ID2D1Bitmap1>, f32)>) {
    let one = move |p: &mut Painter, art: Option<&ID2D1Bitmap1>| match art {
        Some(bmp) => p.image(bmp, r, 7.0),
        None => p.icon('\u{E8D6}', r, 13.0, color),
    };
    match turn {
        Some((old, t)) => crate::ui::turn::draw(p, r, *t, |p| one(p, old.as_ref()), |p| one(p, art)),
        None => one(p, art),
    }
}
