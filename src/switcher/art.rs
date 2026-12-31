//! Layout in preview coordinates. DWM can only place axis-aligned pictures,
//! so the paper turns around an upright, independently fitted live picture.
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use crate::{
    config::Rgba,
    layout::RectF,
    ui::painter::{Align, Painter, TextStyle},
};
use super::Card;

const GOLD: Rgba = Rgba(234, 193, 124, 255);
const CREAM: Rgba = Rgba(244, 232, 204, 255);
const INK: Rgba = Rgba(35, 39, 58, 255);
const WINE: Rgba = Rgba(133, 55, 75, 255);
fn rect(x: f32, y: f32, w: f32, h: f32) -> RectF {
    RectF { x, y, w, h }
}

fn label(p: &mut Painter, s: &str, r: RectF, size: f32, color: Rgba) {
    p.text(s, r, &TextStyle { size, color, align: Align::Center, weight: 700, ..Default::default() });
}
fn paper(p: &mut Painter, card: &Card, active: bool) {
    let face = rect(-121., -154.5, 242., 309.);
    p.round_rect(rect(-125., -147., 250., 313.), 17., Rgba(9, 11, 28, 210));
    if active {
        p.round_rect(face.inset(-7.), 22., GOLD);
        p.round_rect(face.inset(-4.), 19., WINE);
    }
    p.round_rect(face, 15., if active { CREAM } else { Rgba(211, 201, 178, 255) });
    p.round_rect_stroke(rect(-111., -144., 222., 289.), 9., 2., if active { WINE } else { Rgba(161, 147, 119, 255) });
    let suit = ['♠', '♥', '♦', '♣'][card.index % 4];
    let color = if matches!(suit, '♥' | '♦') { WINE } else { INK };
    let rank = ["A", "2", "3", "4", "5", "6", "7", "8", "9", "10", "J", "Q", "K"][card.index % 13];
    for angle in [0., 180.] {
        p.rotated(0., 0., angle, |p| {
            label(p, rank, rect(-110., -141., 38., 28.), 23., color);
            label(p, &suit.to_string(), rect(-110., -117., 38., 23.), 22., color);
        });
    }
    if let Some(icon) = &card.icon {
        p.scaled_image(icon, rect(-66., -126., 27., 27.));
    }
    let left = if card.icon.is_some() { -34. } else { -72. };
    label(p, &card.name, rect(left, -131., 95. - left, 36.), 18., INK);
    label(p, &card.title, rect(-98., 57., 196., 30.), 15., INK);
    if active {
        p.round_rect(rect(-42., 96., 84., 25.), 5., WINE);
    }
    label(
        p,
        &format!("{}{:02}{}", if active { "♦  " } else { "" }, card.index + 1, if active { "  ♦" } else { "" }),
        rect(-65., 94., 130., 28.),
        15.,
        if active { CREAM } else { INK },
    );
}

fn reverse(p: &mut Painter) {
    let r = rect(-121., -154.5, 242., 309.);
    p.round_rect(r, 15., CREAM);
    p.round_rect(r.inset(6.), 10., INK);
    p.round_rect_stroke(r.inset(10.), 8., 2., GOLD);
    p.round_rect(r.inset(12.), 7., Rgba(52, 65, 101, 255));
    for row in -5..=5 {
        for col in -4..=4 {
            let x = col as f32 * 24.;
            let y = row as f32 * 24.;
            p.rotated(x, y, 45., |p| p.round_rect(rect(x - 8.5, y - 8.5, 17., 17.), 0., Rgba(67, 82, 120, 255)));
        }
    }
    p.rotated(0., 0., 45., |p| {
        let seal = rect(-66., -66., 132., 132.);
        p.round_rect(seal, 2., GOLD);
        p.round_rect(seal.inset(4.), 2., INK);
        p.round_rect(seal.inset(10.), 2., WINE);
        p.round_rect_stroke(seal.inset(12.), 2., 2., GOLD);
    });
    label(p, "♦", rect(-50., -58., 100., 116.), 78., CREAM);
}

fn tile(p: &mut Painter, scale: f32, f: impl FnOnce(&mut Painter)) -> Option<ID2D1Bitmap1> {
    let size = ((264. * scale).ceil() as u32, (340. * scale).ceil() as u32);
    p.tile(size, scale, |p| p.moved(132., 170., f)).ok()
}

#[derive(Default)]
pub(super) struct Print {
    back: Option<ID2D1Bitmap1>,
}
impl Print {
    pub fn paint(&mut self, p: &mut Painter, size: (f32, f32), cards: &mut [Card], selected: usize, progress: f32, scale: f32) {
        let (w, h) = size;
        let total = cards.len();
        if self.back.is_none() && progress < 1. {
            self.back = tile(p, 1.5, reverse);
        }
        // Cache the lettering and suit art for the whole gesture. Only two faces
        // normally change per key press. Scale the bitmap budget with the grid.
        let mut preload = 4;
        for c in cards.iter_mut() {
            let active = c.index == selected;
            if c.face.as_ref().is_none_or(|(was, _)| *was != active) {
                if c.pose.back {
                    if preload == 0 {
                        continue;
                    }
                    preload -= 1;
                }
                let density = (c.density * scale * 1.25).clamp(0.25, 2.);
                c.face = tile(p, density, |p| paper(p, c, active)).map(|image| (active, image));
            }
        }
        p.moved(w / 2., h / 2., |p| {
            let reveal = super::deck::smooth((progress - 0.34) * 2.5);
            let fade = |c: Rgba| Rgba(c.0, c.1, c.2, (reveal * 255.) as u8);
            if reveal > 0. {
                label(p, &format!("♦    ALT + TAB     /     {:02}  ·  {total:02}    ♦", selected + 1), rect(-350., -h / 2. + 23., 700., 32.), 19., fade(GOLD));
                if let Some(card) = cards.get(selected) {
                    let heading = if total > 12 && card.name != card.title { format!("{}   ·   {}", card.name, card.title) } else { card.name.clone() };
                    label(p, &heading, rect(-600., -h / 2. + 50., 1200., 55.), 38., fade(CREAM));
                }
            }
            for active in [false, true] {
                for card in cards.iter().filter(|c| (c.index == selected) == active) {
                    let pose = card.pose;
                    let image = if pose.back { self.back.as_ref() } else { card.face.as_ref().map(|(_, bmp)| bmp) };
                    p.moved(pose.x, pose.y, |p| {
                        p.rotated(0., 0., pose.turn, |p| {
                            p.scaled(0., 0., pose.k * pose.width, pose.k, |p| {
                                if let Some(image) = image {
                                    p.scaled_image(image, rect(-132., -170., 264., 340.));
                                } else if pose.back {
                                    reverse(p)
                                } else {
                                    paper(p, card, active)
                                }
                            })
                        })
                    });
                    if !pose.back {
                        // Turn the placeholder with the paper until the face
                        // opens, then align it with the incoming DWM image.
                        p.moved(pose.x, pose.y, |p| {
                            p.rotated(0., 0., pose.matte_turn, |p| {
                                p.scaled(0., 0., pose.k * pose.width, pose.k, |p| {
                                    let area = rect(-92., -71., 184., 108.);
                                    p.round_rect(area, 4., INK);
                                    if card.thumb.is_none() || pose.opacity < 255 {
                                        if let Some(icon) = &card.icon {
                                            p.scaled_image(icon, rect(-22., -39., 44., 44.));
                                            label(p, &card.name, rect(-85., 7., 170., 26.), 16., CREAM);
                                        } else {
                                            label(p, &card.name, area, 17., CREAM);
                                        }
                                    }
                                })
                            })
                        });
                    }
                }
            }
            if reveal > 0. {
                for (i, s) in ["⇧ Tab  ←", "Tab  →", "Enter  ✓", "Esc  ×"].iter().enumerate() {
                    let x = i as f32 * 145. - 217.5;
                    let r = rect(x - 63., h / 2. - 73., 126., 37.);
                    p.round_rect(r, 7., fade(INK));
                    p.round_rect_stroke(r, 7., 1., fade(Rgba(132, 140, 165, 255)));
                    label(p, s, r, 16., fade(CREAM));
                }
            }
        });
    }
}
