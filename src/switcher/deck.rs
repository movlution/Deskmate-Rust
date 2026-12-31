//! A single reversible timeline. Stagger is a fraction of the duration,
//! independent of the window count. Coordinates are relative to screen centre.
use crate::layout::RectF;
use std::f32::consts::PI;

pub(super) fn progress(from: f32, closing: bool, seconds: f32, pace: f32, motion: bool) -> f32 {
    if !motion {
        return if closing { 0. } else { 1. };
    }
    let duration = if closing { -0.390 } else { 0.520 };
    (from + seconds / (duration * pace)).clamp(0., 1.)
}
pub(super) fn smooth(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    t * t * (3. - 2. * t)
}
#[derive(Clone, Copy)]
pub(super) struct Slot {
    x: f32,
    y: f32,
    turn: f32,
    pub scale: f32,
    row: usize,
    order: f32,
    stack: f32,
    compact: bool,
}
pub(super) fn layout(n: usize, (w, h): (f32, f32)) -> Vec<Slot> {
    if n == 0 {
        return Vec::new();
    }
    let mut scale = 0.;
    let mut rows = 1;
    for r in 1..=n {
        let cols = n.div_ceil(r);
        let k = ((w - 108.) / (cols as f32 * 251. + 54.)).min((h - 247.) / (r as f32 * 366. + 36.)).min(1.);
        if k > scale + 0.0001 {
            scale = k;
            rows = r;
        }
    }
    let mut slots = Vec::with_capacity(n);
    for row in 0..rows {
        let cols = n / rows + usize::from(row < n % rows);
        for col in 0..cols {
            let d = col as f32 - (cols - 1) as f32 * 0.5;
            let a = d / (((cols - 1) as f32 * 0.5).max(2.));
            let index = slots.len() as f32;
            slots.push(Slot {
                x: d * if rows == 1 { 235. } else { 251. } * scale,
                y: 8. + ((row as f32 - (rows - 1) as f32 * 0.5) * 366. + if rows == 1 { 48. } else { 19. } * (a * a - 0.35)) * scale,
                turn: a * if rows == 1 { 8. } else { 4.3 },
                scale,
                row,
                order: index / (n - 1).max(1) as f32,
                stack: (index - (n - 1) as f32 * 0.5) / n as f32,
                compact: n > 6,
            });
        }
    }
    slots
}

pub(super) fn vertical(slots: &[Slot], selected: usize, up: bool) -> usize {
    let Some(&current) = slots.get(selected) else {
        return 0;
    };
    let rows = slots.last().map_or(1, |s| s.row + 1);
    let row = (current.row + if up { rows - 1 } else { 1 }) % rows;
    slots
        .iter()
        .enumerate()
        .filter(|(_, s)| s.row == row)
        .min_by(|(_, a), (_, b)| (a.x - current.x).abs().total_cmp(&(b.x - current.x).abs()))
        .map_or(selected, |(i, _)| i)
}

#[derive(Clone, Copy, Default)]
pub(super) struct Pose {
    pub x: f32,
    pub y: f32,
    pub k: f32,
    pub turn: f32,
    pub matte_turn: f32,
    pub width: f32,
    pub back: bool,
    pub opacity: u8,
}
impl Slot {
    pub fn pose(self, p: f32, lift: f32) -> Pose {
        let u = ((p - 0.29 * self.order) / 0.71).clamp(0., 1.);
        let fly = 1. - (1. - u).powi(3);
        let arc = (PI * u).sin();
        let flip = smooth((u - 0.07) / 0.57);
        let rise = if self.compact { 13. } else { 28. };
        let zoom = if self.compact { 0.064 } else { 0.105 };
        let turn = (-13. + self.stack * 12.) * (1. - fly) + self.turn * (1. - lift) * fly + (self.order - 0.5) * arc * 30.;
        Pose {
            x: self.x * fly + self.stack * 15. * (1. - fly) + arc * (self.order - 0.5) * 55.,
            y: (202. + self.stack * 16. + 105. * (1. - smooth(p * 5.))) * (1. - fly) + (self.y - lift * rise * self.scale) * fly - arc * 64. + (2. * PI * u).sin() * 5.,
            turn,
            matte_turn: turn * (1. - smooth((u - 0.4) / 0.24)),
            k: (0.47 * (1. - fly) + self.scale * (1. + lift * zoom) * fly) * (1. + 0.026 * arc),
            width: (PI * flip).cos().abs().max(0.012),
            back: flip < 0.5,
            // Live pictures are above the entire surface. Fade them in after the flip.
            opacity: (255. * smooth((u - 0.65) / 0.24)) as u8,
        }
    }
}
impl Pose {
    pub fn picture(self) -> RectF {
        RectF { x: self.x - 92. * self.k, y: self.y - 71. * self.k, w: 184. * self.k, h: 108. * self.k }
    }
    pub fn contains(self, x: f32, y: f32) -> bool {
        let (s, c) = self.turn.to_radians().sin_cos();
        let (dx, dy) = (x - self.x, y - self.y);
        !self.back && (dx * c + dy * s).abs() <= 121. * self.k * self.width && (dy * c - dx * s).abs() <= 154.5 * self.k
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_cards_fit_even_when_selected() {
        for (w, h) in [(1400., 788.), (1400., 740.), (1900., 788.), (1400., 2400.)] {
            for n in 1..=128 {
                let slots = layout(n, (w, h));
                assert_eq!(slots.len(), n);
                for slot in slots {
                    for lift in [0., 1.] {
                        let p = slot.pose(1., lift);
                        let (s, c) = p.turn.to_radians().sin_cos();
                        let dx = (128. * c.abs() + 166. * s.abs()) * p.k;
                        let dy = (166. * c.abs() + 128. * s.abs()) * p.k;
                        assert!(p.x.abs() + dx <= w / 2. && p.y.abs() + dy < h / 2. - 78., "{n} on {w}x{h}");
                        assert!(p.contains(p.x, p.y));
                        assert_eq!(p.opacity, 255);
                    }
                }
            }
        }
    }
    #[test]
    fn balanced_rows_wrap_to_nearest_column() {
        let s = layout(12, (1400., 788.));
        assert_eq!(vertical(&s, 2, false), 8);
        assert_eq!(vertical(&s, 8, false), 2);
        assert_eq!(vertical(&s, 2, true), 8);
        assert_eq!(vertical(&layout(5, (1400., 788.)), 3, true), 3);
        assert_eq!(vertical(&[], 0, false), 0);
    }
    #[test]
    fn reverse_without_a_jump_and_snap_when_disabled() {
        let p = progress(0., false, 0.26, 1., true);
        assert_eq!(p, 0.5);
        assert_eq!(progress(p, true, 0., 1., true), p);
        assert_eq!(progress(p, true, 0.195, 1., true), 0.);
        assert_eq!(progress(0., false, 0., 1., false), 1.);
        assert_eq!(progress(1., true, 0., 1., false), 0.);
        for n in [5, 12, 32, 128] {
            let slots = layout(n, (1400., 788.));
            assert!(!slots[0].pose(p, 0.).back && slots[n - 1].pose(p, 0.).back);
            for s in slots {
                assert_eq!(s.pose(0., 0.).opacity, 0);
                assert_eq!(s.pose(1., 0.).opacity, 255);
            }
        }
    }
}
