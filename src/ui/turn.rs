//! A picture turning over like a card when it is replaced (a new song's
//! cover): the old one narrows to its edge, the new one widens from it a
//! little past its size and settles.

use crate::layout::RectF;
use crate::ui::painter::Painter;

/// The whole turn (ms).
const LENGTH_MS: u64 = 420;

/// How far a turn has come `elapsed` ms in; `None` once done.
pub fn progress(elapsed: u64) -> Option<f32> {
    (elapsed < LENGTH_MS).then(|| elapsed as f32 / LENGTH_MS as f32)
}

/// How wide the picture is drawn at `t`.
fn width(t: f32) -> f32 {
    if t < 0.5 {
        let u = t * 2.0;
        1.0 - u * u
    } else {
        let u = (t - 0.5) * 2.0;
        (1.0 - (1.0 - u).powi(2)) * (1.0 + 0.12 * (u * std::f32::consts::PI).sin())
    }
}

/// Draws in `r` what `old` draws, then what `new` draws, turning at `t`.
pub fn draw(p: &mut Painter, r: RectF, t: f32, old: impl FnOnce(&mut Painter), new: impl FnOnce(&mut Painter)) {
    let k = width(t).max(0.001);
    let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
    if t < 0.5 { p.scaled(x, y, k, 1.0, old) } else { p.scaled(x, y, k, 1.0, new) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_old_picture_narrows_to_its_edge_then_the_new_one_widens_past_its_size() {
        assert_eq!(width(0.0), 1.0);
        assert!(width(0.49) < 0.1 && width(0.51) < 0.1);
        let widest = (50..100).map(|i| width(i as f32 / 100.0)).fold(0.0, f32::max);
        assert!((1.02..1.12).contains(&widest), "{widest}");
        assert!((width(0.999) - 1.0).abs() < 0.01);
        assert_eq!(progress(LENGTH_MS), None);
    }
}
