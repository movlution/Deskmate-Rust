//! Dock-owned cache for icons selected from each app group's candidates.

use std::collections::HashMap;

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;

use crate::config::Rgba;
use crate::platform::shell::icons::icon_pixels;
use crate::render::{
    device::RenderDevice,
    image::{accent_from_pixels, upload_pbgra},
};

/// Icons by app (group key) and size; a failed lookup is remembered too.
#[derive(Default)]
pub struct IconCache {
    map: HashMap<(String, i32), Option<ID2D1Bitmap1>>,
    /// Each app's colour, from its icon; `None` for grey ones.
    accents: HashMap<String, Option<Rgba>>,
}

impl IconCache {
    /// The icon for `key`, from the first of `sources` that has one.
    pub fn get(&mut self, dev: &RenderDevice, key: &str, sources: &[String], px: i32) -> Option<ID2D1Bitmap1> {
        if let Some(v) = self.map.get(&(key.to_string(), px)) {
            return v.clone();
        }
        let found = sources.iter().filter(|s| !s.is_empty()).find_map(|s| icon_pixels(s, px).ok());
        let bmp = found.as_ref().and_then(|(w, h, buf)| upload_pbgra(dev, *w, *h, buf).ok());
        if let Some((_, _, buf)) = &found {
            self.accents.entry(key.to_string()).or_insert_with(|| accent_from_pixels(buf));
        }
        self.map.insert((key.to_string(), px), bmp.clone());
        bmp
    }

    /// The colour of `key`'s icon, once it has been drawn.
    pub fn accent(&self, key: &str) -> Option<Rgba> {
        self.accents.get(key).copied().flatten()
    }

    /// Forgets every icon (the device or the pins changed).
    pub fn clear(&mut self) {
        self.map.clear();
        self.accents.clear();
    }
}

#[cfg(test)]
mod tests {
    use crate::platform::shell::icons::icon_pixels;

    /// Live check (run with --ignored): icons come back exactly the size
    /// asked for, after our downscale.
    #[test]
    #[ignore]
    fn live_pin_icons_are_the_slot_size() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        for e in super::super::pins::import_windows_pins() {
            let (w, h, px) = icon_pixels(&e, 24).expect("icon");
            assert_eq!((w, h, px.len()), (24, 24, 24 * 24 * 4));
        }
    }

    /// Live check (run with --ignored): no pin's icon has a pixel brighter
    /// than its alpha (those show as a hard, jagged outline).
    #[test]
    #[ignore]
    fn live_pin_icons_have_soft_edges() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        for (i, e) in super::super::pins::import_windows_pins().iter().enumerate() {
            let (_, _, b) = icon_pixels(e, 24).expect("icon");
            let over = b.chunks_exact(4).filter(|p| p[0].max(p[1]).max(p[2]) > p[3]).count();
            assert_eq!(over, 0, "pin {i}");
        }
    }

    /// Live check on this PC (run with --ignored): how many of the pins'
    /// icons load, and how colourful they are. Counts only.
    #[test]
    #[ignore]
    fn live_pin_icons_load() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let pins = super::super::pins::import_windows_pins();
        for (i, e) in pins.iter().enumerate() {
            match icon_pixels(e, 30) {
                Ok((w, h, px)) => {
                    let opaque = px.chunks_exact(4).filter(|p| p[3] > 0x80).count();
                    let grey = px.chunks_exact(4).filter(|p| p[3] > 0x80 && p[0].abs_diff(p[1]) < 12 && p[1].abs_diff(p[2]) < 12).count();
                    println!("pin {i}: {w}x{h}, opaque {opaque}, grey {grey}");
                }
                Err(err) => println!("pin {i}: failed {:?}", err.code()),
            }
        }
    }
}
