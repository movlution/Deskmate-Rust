//! The casino's colours (`[taskbar] icon_style = "casino"`), shared by the
//! dock's cards, chips and coins and the Start menu's.

use crate::config::{Rgba, Theme};

/// A card's back, as the casino's deck has it.
pub const CARD_BACK: Rgba = Rgba(0x35, 0x4A, 0x63, 0xFF);
pub const CARD_GOLD: Rgba = Rgba(0xC9, 0xAA, 0x60, 0xFF);
/// A card's face, and the colours of its suits.
pub const CARD_FACE: Rgba = Rgba(0xFA, 0xF7, 0xF0, 0xFF);
pub const SUIT_RED: Rgba = Rgba(0xC8, 0x2E, 0x2E, 0xFF);
pub const SUIT_BLACK: Rgba = Rgba(0x22, 0x22, 0x26, 0xFF);
/// Gold for coins, chips and attention.
pub const GOLD: Rgba = Rgba(0xE3, 0xB3, 0x41, 0xFF);
pub const GOLD_LIGHT: Rgba = Rgba(0xFB, 0xE3, 0x9A, 0xFF);
pub const COIN_TEXT: Rgba = Rgba(0x5A, 0x3D, 0x00, 0xFF);
/// Gold deep enough to read on light glass.
const GOLD_DEEP: Rgba = Rgba(0x8F, 0x62, 0x00, 0xFF);

/// Whether the theme writes light text (on dark glass).
pub fn light_text(theme: &Theme) -> bool {
    let t = theme.text;
    0.299 * f32::from(t.0) + 0.587 * f32::from(t.1) + 0.114 * f32::from(t.2) > 128.0
}

/// Gold for marks and lines that sit on the glass itself.
pub fn on_glass(theme: &Theme) -> Rgba {
    if light_text(theme) { GOLD } else { GOLD_DEEP }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gold_on_light_glass_is_deeper_than_on_dark() {
        let dark = Theme::default();
        let light = Theme { text: Rgba(0x10, 0x10, 0x10, 0xFF), ..Theme::default() };
        assert_eq!(on_glass(&dark), GOLD);
        assert_eq!(on_glass(&light), GOLD_DEEP);
    }
}
