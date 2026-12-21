//! Views that scroll: how far to go to show a part of them, and the thin
//! marker at their side that says there is more and which part shows. Only
//! the numbers; the views draw.

/// How wide the marker is drawn.
pub const THUMB_W: f32 = 2.5;

/// How far to scroll so that `top..bottom` shows in a view `h` high,
/// moving no more than needed.
pub fn into_view(scroll: f32, top: f32, bottom: f32, h: f32) -> f32 {
    scroll.max(bottom - h).min(top).max(0.0)
}

/// The marker of a view `view` high that shows `content` from `scroll`
/// down: its top within the view and its height. None when all of it shows.
pub fn thumb(view: f32, content: f32, scroll: f32) -> Option<(f32, f32)> {
    let track = (view - 6.0).max(0.0);
    if track < 24.0 || content <= view {
        return None;
    }
    let h = (track * view / content).clamp(24.0, track);
    Some((3.0 + (track - h) * (scroll / (content - view)).clamp(0.0, 1.0), h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrolling_shows_the_part_and_no_more_than_needed() {
        assert_eq!(into_view(0.0, 10.0, 26.0, 60.0), 0.0);
        assert_eq!(into_view(0.0, 80.0, 96.0, 60.0), 36.0);
        assert_eq!(into_view(50.0, 10.0, 26.0, 60.0), 10.0);
    }

    #[test]
    fn scrollbar_marker_exists_only_for_a_long_list() {
        assert!(thumb(220.0, 220.0, 0.0).is_none());
        let a = thumb(220.0, 620.0, 0.0).unwrap();
        let b = thumb(220.0, 620.0, 400.0).unwrap();
        assert!(a.0 < b.0 && a.1 == b.1 && b.0 + b.1 <= 220.0);
    }
}
