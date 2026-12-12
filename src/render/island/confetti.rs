//! A small burst of confetti from under the island when something is done
//! (a timer ran out, files were converted). Windows animates the pieces;
//! the app only starts them.

use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::Foundation::TimeSpan;
use windows::UI::Composition::{Compositor, ContainerVisual, SpriteVisual};
use windows::core::{HSTRING, Result};

use super::color;
use crate::config::Rgba;

const COUNT: usize = 16;
/// The whole burst (ms).
const LENGTH_MS: i64 = 950;
/// The part of it spent flying out; the rest is falling.
const OUT: f32 = 0.3;
/// How far the spray opens to either side of straight down (degrees).
const SPREAD: f32 = 70.0;
/// Festive colours; the theme's accent is added to them.
const COLOURS: [Rgba; 5] = [Rgba(0xFF, 0xD5, 0x4A, 0xFF), Rgba(0xFF, 0x6F, 0xA8, 0xFF), Rgba(0x5C, 0xE1, 0xE6, 0xFF), Rgba(0x7C, 0xE3, 0x8B, 0xFF), Rgba(0xFF, 0xFF, 0xFF, 0xFF)];

/// Where one piece goes (DIP from where it starts), how it turns, and its look.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Piece {
    out: Vector2,
    fall: f32,
    spin: f32,
    size: Vector2,
    colour: usize,
}

/// The same scatter every time, spread evenly with a little wobble: no
/// random numbers needed.
fn pieces() -> [Piece; COUNT] {
    std::array::from_fn(|i| {
        let wobble = |k: u32| ((i as u32).wrapping_mul(2654435761) ^ k).wrapping_mul(40503) >> 8 & 0xFF;
        let wobble = |k: u32| wobble(k) as f32 / 255.0;
        let even = i as f32 / (COUNT - 1) as f32 * 2.0 - 1.0;
        let angle = (even * SPREAD + (wobble(1) - 0.5) * 12.0).to_radians();
        let reach = 46.0 + wobble(2) * 54.0;
        Piece {
            out: Vector2 { x: angle.sin() * reach, y: angle.cos() * reach * 0.8 },
            fall: 34.0 + wobble(3) * 30.0,
            spin: (wobble(4) - 0.5) * 720.0,
            size: if i % 3 == 0 { Vector2 { x: 5.0, y: 5.0 } } else { Vector2 { x: 3.5, y: 7.0 } },
            colour: i % (COLOURS.len() + 1),
        }
    })
}

pub struct Confetti {
    root: ContainerVisual,
    bits: Vec<SpriteVisual>,
}

impl Confetti {
    pub fn new(c: &Compositor, parent: &ContainerVisual) -> Result<Self> {
        let root = c.CreateContainerVisual()?;
        root.SetIsVisible(false)?;
        parent.Children()?.InsertAtTop(&root)?;
        let bits = (0..COUNT).map(|_| -> Result<SpriteVisual> {
            let b = c.CreateSpriteVisual()?;
            b.SetOpacity(0.0)?;
            root.Children()?.InsertAtTop(&b)?;
            Ok(b)
        });
        Ok(Self { bits: bits.collect::<Result<_>>()?, root })
    }

    /// Throws the pieces from `at` (px in the window), `scale` px a DIP.
    pub fn burst(&self, c: &Compositor, at: Vector2, scale: f32, accent: Rgba) -> Result<()> {
        let length = TimeSpan { duration: LENGTH_MS * 10_000 };
        let fly = c.CreateCubicBezierEasingFunction(Vector2 { x: 0.1, y: 0.8 }, Vector2 { x: 0.3, y: 1.0 })?;
        let drop = c.CreateCubicBezierEasingFunction(Vector2 { x: 0.4, y: 0.0 }, Vector2 { x: 0.8, y: 0.6 })?;
        let (offset, turn, opacity, grow) = (HSTRING::from("Offset"), HSTRING::from("RotationAngleInDegrees"), HSTRING::from("Opacity"), HSTRING::from("Scale"));
        for (b, p) in self.bits.iter().zip(pieces()) {
            let size = Vector2 { x: p.size.x * scale, y: p.size.y * scale };
            let ink = if p.colour == COLOURS.len() { accent } else { COLOURS[p.colour] };
            b.SetBrush(&c.CreateColorBrushWithColor(color(ink))?)?;
            b.SetSize(size)?;
            b.SetCenterPoint(Vector3 { x: size.x / 2.0, y: size.y / 2.0, z: 0.0 })?;
            let start = Vector3 { x: at.x - size.x / 2.0, y: at.y - size.y / 2.0, z: 0.0 };
            let out = Vector3 { x: start.x + p.out.x * scale, y: start.y + p.out.y * scale, z: 0.0 };
            let path = c.CreateVector3KeyFrameAnimation()?;
            path.SetDuration(length)?;
            path.InsertKeyFrame(0.0, start)?;
            path.InsertKeyFrameWithEasingFunction(OUT, out, &fly)?;
            path.InsertKeyFrameWithEasingFunction(1.0, Vector3 { x: out.x + p.out.x * 0.15 * scale, y: out.y + p.fall * scale, z: 0.0 }, &drop)?;
            let spin = c.CreateScalarKeyFrameAnimation()?;
            spin.SetDuration(length)?;
            spin.InsertKeyFrame(0.0, 0.0)?;
            spin.InsertKeyFrame(1.0, p.spin)?;
            let fade = c.CreateScalarKeyFrameAnimation()?;
            fade.SetDuration(length)?;
            fade.InsertKeyFrame(0.0, 1.0)?;
            fade.InsertKeyFrame(0.65, 1.0)?;
            fade.InsertKeyFrame(1.0, 0.0)?;
            let pop = c.CreateVector3KeyFrameAnimation()?;
            pop.SetDuration(length)?;
            pop.InsertKeyFrame(0.0, Vector3 { x: 0.3, y: 0.3, z: 1.0 })?;
            pop.InsertKeyFrame(0.12, Vector3 { x: 1.0, y: 1.0, z: 1.0 })?;
            pop.InsertKeyFrame(1.0, Vector3 { x: 0.8, y: 0.8, z: 1.0 })?;
            b.StartAnimation(&offset, &path)?;
            b.StartAnimation(&turn, &spin)?;
            b.StartAnimation(&opacity, &fade)?;
            b.StartAnimation(&grow, &pop)?;
        }
        self.root.SetIsVisible(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confetti_sprays_down_and_out_to_both_sides() {
        let all = pieces();
        assert!(all.iter().all(|p| p.out.y > 0.0 && p.fall > 0.0), "everything goes down, away from the screen's edge");
        let left = all.iter().filter(|p| p.out.x < -10.0).count();
        let right = all.iter().filter(|p| p.out.x > 10.0).count();
        assert!(left >= 5 && right >= 5, "{left} {right}");
        assert!(all.iter().all(|p| p.out.x.abs() < 110.0 && p.out.y + p.fall < 160.0), "it stays near the island");
        assert!((0..=COLOURS.len()).all(|c| all.iter().any(|p| p.colour == c)));
        assert_eq!(pieces(), all);
    }
}
