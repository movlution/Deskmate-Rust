//! A clicked app icon springing back: it gives a little, grows past its
//! size, and settles. A handful of redraws after the click, nothing else.

/// One frame of the bounce (ms).
pub const FRAME_MS: u32 = 15;
/// The whole bounce (ms).
const LENGTH_MS: u64 = 380;
/// The icon's size along the bounce: (part of it, scale).
const KEYS: [(f32, f32); 5] = [(0.0, 1.0), (0.18, 0.86), (0.5, 1.14), (0.78, 0.97), (1.0, 1.0)];

/// How large the icon is `elapsed` ms after the click; `None` once it rests.
pub fn scale_at(elapsed: u64) -> Option<f32> {
    if elapsed >= LENGTH_MS {
        return None;
    }
    let t = elapsed as f32 / LENGTH_MS as f32;
    let i = KEYS.windows(2).position(|k| t < k[1].0).unwrap_or(KEYS.len() - 2);
    let ((t0, a), (t1, b)) = (KEYS[i], KEYS[i + 1]);
    let u = ((t - t0) / (t1 - t0)).clamp(0.0, 1.0);
    // Each stretch starts and ends gently, as a spring turning round.
    Some(a + (b - a) * u * u * (3.0 - 2.0 * u))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clicked_icon_gives_grows_past_its_size_and_settles() {
        assert_eq!(scale_at(0), Some(1.0));
        let low = (0..LENGTH_MS).filter_map(scale_at).fold(f32::MAX, f32::min);
        let high = (0..LENGTH_MS).filter_map(scale_at).fold(0.0, f32::max);
        assert!((0.85..0.9).contains(&low), "{low}");
        assert!((1.1..1.15).contains(&high), "{high}");
        // The give comes before the growth.
        let at = |s: f32| (0..LENGTH_MS).find(|&ms| (scale_at(ms).unwrap() - s).abs() < 0.005).unwrap();
        assert!(at(low) < at(high));
        assert!((scale_at(LENGTH_MS - 1).unwrap() - 1.0).abs() < 0.01);
        assert_eq!(scale_at(LENGTH_MS), None);
    }
}
