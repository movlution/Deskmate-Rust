//! Icons growing under the pointer, the nearest most.

/// How much larger the icon right under the pointer gets, unless set
/// otherwise (`[taskbar] zoom_size`).
pub const GROWTH: f32 = 0.25;
/// How far the effect reaches, in buttons.
const REACH: f32 = 2.0;
/// One frame, and how much the effect comes or goes in it.
pub const FRAME_MS: u32 = 15;
const STEP: f32 = 0.125;
/// How much thicker the dock gets with the effect fully in (DIP), so the
/// largest icon keeps its room.
const SWELL: f32 = 7.0;

/// The effect on one dock: the pointer's place along it (DIP), and how far
/// the effect has come in (0 to 1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lens {
    pub at: f32,
    pub strength: f32,
    pub on: bool,
    /// How much larger the icon right under the pointer gets.
    pub growth: f32,
}

impl Default for Lens {
    fn default() -> Self {
        Lens { at: 0.0, strength: 0.0, on: false, growth: GROWTH }
    }
}

impl Lens {
    /// How large the icon centred at `centre` is, buttons being `cell` long.
    pub fn scale(&self, centre: f32, cell: f32) -> f32 {
        let d = ((centre - self.at) / cell).abs() / REACH;
        if d >= 1.0 || self.strength <= 0.0 {
            return 1.0;
        }
        let near = (d * std::f32::consts::FRAC_PI_2).cos();
        1.0 + self.growth * self.eased() * near * near
    }

    /// Starts and ends gently.
    pub fn eased(&self) -> f32 {
        self.strength * self.strength * (3.0 - 2.0 * self.strength)
    }

    /// How much thicker the dock is now (DIP).
    pub fn swell(&self) -> f32 {
        SWELL * self.eased()
    }

    /// The effect fully in, right at `centre`.
    pub fn full(centre: f32) -> Lens {
        Lens { at: centre, strength: 1.0, on: true, ..Lens::default() }
    }

    /// Neither in nor coming.
    pub fn at_rest(&self) -> bool {
        !self.on && self.strength <= 0.0
    }

    /// The next frame; `None` when the effect is fully in or out. A `pace`
    /// over 1 takes longer (see `BarSpeed`).
    pub fn step(self, pace: f32) -> Option<Lens> {
        self.step_elapsed(pace,u64::from(FRAME_MS))
    }

    /// Sample elapsed wall time, rather than assuming every WM_TIMER arrived.
    pub fn step_elapsed(self, pace:f32, elapsed:u64)->Option<Lens>{
        let to = if self.on { 1.0 } else { 0.0 };
        let by = STEP * (elapsed as f32 / FRAME_MS as f32) / pace.max(0.1);
        let strength = if self.on { (self.strength + by).min(1.0) } else { (self.strength - by).max(0.0) };
        (self.strength != to).then_some(Lens { strength, ..self })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_timer_coalescing_preserves_position() {
        for pace in [0.6,1.0,1.5] {
            let start=Lens{on:true,..Lens::default()};
            let a=start.step_elapsed(pace,45).unwrap();
            let b=start.step(pace).unwrap().step(pace).unwrap().step(pace).unwrap();
            assert!((a.strength-b.strength).abs()<1e-5);
            assert_eq!(start.step_elapsed(pace,1000).unwrap().strength,1.0);
        }
    }
    #[test]
    fn the_icon_under_the_pointer_grows_most_and_far_ones_not_at_all() {
        let l = Lens::full(100.0);
        assert!((l.scale(100.0, 36.0) - (1.0 + GROWTH)).abs() < 1e-5);
        let (near, next) = (l.scale(136.0, 36.0), l.scale(160.0, 36.0));
        assert!(near > next && next > 1.0);
        assert_eq!(l.scale(200.0, 36.0), 1.0);
        assert_eq!(Lens { strength: 0.0, ..l }.scale(100.0, 36.0), 1.0);
    }

    #[test]
    fn the_icon_under_the_pointer_grows_as_much_as_set() {
        let big = Lens { growth: 0.5, ..Lens::full(100.0) };
        assert!((big.scale(100.0, 36.0) - 1.5).abs() < 1e-5);
        assert!(big.scale(136.0, 36.0) > Lens::full(100.0).scale(136.0, 36.0), "its neighbours grow more too");
    }

    #[test]
    fn the_dock_swells_with_its_icons() {
        assert_eq!(Lens::default().swell(), 0.0);
        assert_eq!(Lens::full(0.0).swell(), SWELL);
        let half = Lens { strength: 0.5, ..Lens::full(0.0) };
        assert!((half.swell() - SWELL / 2.0).abs() < 1e-4);
        assert!(Lens::default().at_rest() && !half.at_rest());
    }

    fn run(mut l: Lens, pace: f32) -> (f32, i32) {
        let mut n = 0;
        while let Some(next) = l.step(pace) {
            (l, n) = (next, n + 1);
        }
        (l.strength, n)
    }

    #[test]
    fn it_comes_and_goes_in_steps_and_then_rests() {
        assert_eq!(run(Lens { strength: 0.0, ..Lens::full(0.0) }, 1.0), (1.0, 8));
        assert_eq!(run(Lens { on: false, ..Lens::full(0.0) }, 1.0), (0.0, 8));
    }

    #[test]
    fn a_calm_dock_zooms_in_more_steps_and_a_quick_one_in_fewer() {
        let steps = |pace| run(Lens { strength: 0.0, ..Lens::full(0.0) }, pace);
        assert_eq!(steps(1.5).0, 1.0);
        assert!(steps(1.5).1 > 8 && steps(0.6).1 < 8, "{:?} {:?}", steps(1.5), steps(0.6));
    }
}
