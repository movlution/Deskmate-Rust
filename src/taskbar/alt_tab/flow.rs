//! The V3 flow field in turns of 16384 units. Only the phases change per
//! frame. Geometry, sine, palette and edge shading are calculated once.
use std::f32::consts::TAU;

pub(super) const W: u32 = 480;
pub(super) const H: u32 = 270;
const UNIT: f32 = 16384. / TAU;
const INK: [u32; 18] = [
    0x101527, 0x182139, 0x254666, 0x298089, 0x46b4ad, 0x328c98, 0x274d6b, 0x182740, 0x13182d, 0x232139, 0x57283e, 0xa13646, 0xdf554e, 0xf18a65, 0xbd4749, 0x682a40, 0x292339,
    0x13182d,
];

pub(super) struct Flow {
    field: Vec<[i16; 6]>,
    sine: Vec<i32>,
    ink: Vec<[u8; 4]>,
    pixels: Vec<u8>,
}
impl Flow {
    pub fn new() -> Self {
        let sine = (0..16384).map(|i| ((i as f32 / UNIT).sin() * 4096.).round() as i32).collect();
        let mut ink = Vec::with_capacity(16 * 4096);
        for shade in 0..16 {
            let light = 0.76 - 0.023 * shade as f32;
            for i in 0..4096 {
                let pos = i as f32 * 17. / 4096.;
                let j = pos as usize;
                let d = pos.fract();
                let b = d * 0.44 + 0.56 * d * d * (3. - 2. * d);
                let channel = |shift: u32, base: f32| {
                    let a = ((INK[j] >> shift) & 255) as f32;
                    let z = ((INK[j + 1] >> shift) & 255) as f32;
                    (base + (a + (z - a) * b - base) * light).round() as u8
                };
                ink.push([channel(0, 40.), channel(8, 20.), channel(16, 16.), 255]);
            }
        }
        let mut field = Vec::with_capacity((W * H) as usize);
        let phase = |x: f32| (x * UNIT).round() as i32 as i16;
        for y in 0..H {
            for x in 0..W {
                let u = (x as f32 - 247.) / 104.;
                let v = (y as f32 - 134.) / 104.;
                let r = (u * u + v * v + 0.00015).sqrt();
                let az = v.atan2(u);
                let twist = az + 3.65 * r + 0.26 * (4.4 * r + v).sin() + 0.13 * (3. * u - 2. * v).cos();
                let shade = ((r * 5.2) as i16 + (y % 2) as i16).min(15);
                field.push([phase(3. * twist), phase(2. * az + 5.3 * r + v), phase(4. * az - 4.2 * r + 1.3 * u), phase(5. * r + az + u * 0.4), phase(7. * twist + 3.1 * r), shade]);
            }
        }
        Self { field, sine, ink, pixels: vec![0; (W * H * 4) as usize] }
    }
    pub fn render(&mut self, seconds: f64) -> &[u8] {
        // All rates are multiples of 0.01 radians/s, so wrap without a phase jump.
        let t = (seconds % (std::f64::consts::TAU * 100.)) * (UNIT as f64);
        let [a, b, c, d, e] = [0.79, 0.41, 0.26, 0.33, 1.54].map(|k| (t * k).round() as i32);
        let sn = |x: i32| self.sine[(x & 16383) as usize];
        for (&[base, w, k, h, z, shade], px) in self.field.iter().zip(self.pixels.chunks_exact_mut(4)) {
            let wave = sn(w as i32 - b);
            let curl = sn(k as i32 + c);
            let eddy = sn(h as i32 - d);
            // Sine amplitudes use 12 fractional bits. Fold the unit conversion
            // into each coefficient so the hot loop only needs integer arithmetic.
            let angle = base as i32 - a + ((2373 * wave + 1017 * curl + 1200 * eddy) >> 12);
            let second = sn(angle * 2 + 4433 + ((wave * 1500) >> 12));
            let detail = sn(z as i32 - e + ((curl * 1200 + wave * 3500) >> 12));
            let p = sn(angle) + ((963 * second + 492 * (detail + eddy)) >> 12);
            let grain = sn((p * 44330 + eddy * 2100) >> 12);
            let tone = 2140 + ((p * 1470 + grain * 76) >> 12);
            px.copy_from_slice(&self.ink[(shade as usize) * 4096 + tone.clamp(0, 4095) as usize]);
        }
        &self.pixels
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn continuous_normal_speed_reuses_the_same_buffer() {
        let mut f = Flow::new();
        let start = f.render(0.).to_vec();
        assert_eq!(start.len(), (W * H * 4) as usize);
        let next = f.render(1. / 60.);
        let delta = next.iter().zip(&start).map(|(a, b)| a.abs_diff(*b) as usize).sum::<usize>() as f32 / start.len() as f32;
        assert!(delta > 0.05 && delta < 4., "{delta}");
        assert_ne!(f.render(1.), start);
        assert_eq!(f.render(std::f64::consts::TAU * 100.), start);
    }
}
