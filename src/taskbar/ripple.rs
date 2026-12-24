//! Casino card landing. The signal is owned by this exact compositor flight;
//! missing, superseded or stale flights are silent. No timer initiates a landing.
use std::sync::{Weak, atomic::{AtomicU64, Ordering}};
use crate::layout::RectI;
use super::window_motion::Identity;

pub(super) const TAIL: f32 = 414.0;
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Task { key: String, pin: Option<String> },
    /// A specific open lifetime of a built-in app, never a pseudo TaskCell.
    Detached { app: crate::window::notes::DetachedApp, generation: u64 },
}

pub(super) struct Wave {
    pub window: isize,
    pub overlay: windows::Win32::Foundation::HWND,
    pub identity: Identity,
    pub anchor: RectI,
    pub target: Target,
    pub pace: f32,
    pub signal: Weak<AtomicU64>,
    pub expires: u64,
    pub landed: Option<u64>,
}

/// Built-in Notes is the first app cell only when its owner and exact landing cell still match.
pub(super) fn detached_index(app: crate::window::notes::DetachedApp, expected: u64, open: Option<u64>, exact_slot: bool, notes_visible: bool) -> Option<usize> {
    use crate::window::notes::DetachedApp;
    (exact_slot && expected != 0 && open == Some(expected)).then_some(match app {
        DetachedApp::Notes=>0, DetachedApp::Todo=>usize::from(notes_visible),
    })
}

impl Wave {
    pub fn time(&self, now: u64) -> Option<f32> {
        self.landed.map(|t| now.saturating_sub(t) as f32 / self.pace)
    }

    pub fn receipt(&self, now: u64) -> Option<u64> {
        if now > self.expires { return None; }
        let t = self.signal.upgrade()?.load(Ordering::Acquire);
        // A starved UI must not play a whole new impact seconds after the card.
        (t != 0 && now.saturating_sub(t) as f32 <= 100.0 * self.pace).then_some(t)
    }
}

pub(super) fn impulse(distance: usize, ms: f32) -> f32 {
    let Some(&strength) = [1.0, 0.56, 0.29].get(distance) else { return 0.0 };
    let ms = ms - distance as f32 * 52.0;
    if !(0.0..310.0).contains(&ms) { return 0.0 }
    // Load the spring, a clearly legible pop, one soft settle. Adjacent
    // cells receive progressively less energy and never move their hit area.
    const KEYS: [(f32, f32); 5] = [(0.,0.),(24.,-0.055),(96.,0.27),(211.,-0.018),(310.,0.)];
    let k = KEYS.windows(2).find(|k| ms <= k[1].0).unwrap();
    let t = (ms - k[0].0) / (k[1].0 - k[0].0);
    strength * (k[0].1 + (k[1].1-k[0].1) * (t*t*(3.-2.*t)))
}

pub(super) fn zoom(base: f32, ripple: f32) -> f32 {
    // Existing flip/hover scale is never reset. Already magnified art needs
    // very little additional growth, rather than multiplying two peak scales.
    base + ripple * (1.0 - 0.88 * ((base-1.0)/0.90).clamp(0.0,1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_wave_cannot_land_on_a_reopened_or_unrepresented_notes_window() {
        use crate::window::notes::DetachedApp::*;
        assert_eq!(detached_index(Notes,17,Some(17),true,true),Some(0));
        assert_eq!(detached_index(Todo,17,Some(17),true,true),Some(1));
        assert_eq!(detached_index(Todo,17,Some(17),true,false),Some(0));
        for app in [Notes,Todo] {
            for (generation,exact) in [(Some(18),true),(None,true),(Some(17),false)] {
                assert_eq!(detached_index(app,17,generation,exact,true),None);
            }
            assert_eq!(detached_index(app,0,Some(0),true,true),None);
        }
        // From Notes only its first two app neighbors can respond, progressively later.
        assert!(impulse(0, 96.0) > impulse(1, 96.0));
        assert_eq!(impulse(2, 96.0), 0.0);
        assert_eq!(impulse(3, 215.0), 0.0);
    }

    #[test]
    fn real_time_wave_propagates_once_then_settles_without_geometry_drift() {
        for pace in [0.7, 1.0, 1.4] {
            let frames: Vec<_> = (0..=70).map(|i| {
                let t = i as f32 * (1000./60.) / pace;
                std::array::from_fn::<_,7,_>(|c| zoom(1.0,impulse(c.abs_diff(3),t)))
            }).collect();
            assert!(frames[0].iter().all(|z| *z == 1.));
            assert!(frames.last().unwrap().iter().all(|z| *z == 1.));
            let peak = |c:usize| frames.iter().enumerate().max_by(|a,b| a.1[c].total_cmp(&b.1[c])).map(|(n,f)|(n,f[c])).unwrap();
            let a=peak(3); let b=peak(2); let c=peak(1);
            assert!(a.0<b.0 && b.0<c.0 && a.1>1.24 && (1.13..1.17).contains(&b.1) && (1.06..1.10).contains(&c.1));
            for f in &frames { assert!(f[0]==1. && f[6]==1. && f[1]==f[5] && f[2]==f[4]); }
            assert!(frames.iter().filter(|f|f[3]<0.995).count()>0);
        }
    }

    #[test]
    fn respects_hover_and_never_replays_or_amplifies_at_endpoints() {
        for t in [-15., 0., 414., 600.] { for n in 0..8 { assert_eq!(impulse(n,t),0.); } }
        assert_eq!(zoom(1.9,0.),1.9);
        assert!((1.90..1.94).contains(&zoom(1.9,impulse(0,96.))));
        assert!(zoom(1.0,impulse(0,24.))<1.);
    }
}

