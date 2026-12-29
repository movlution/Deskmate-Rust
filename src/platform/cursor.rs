//! Owned Win32 color cursors. The caller supplies square, top-down BGRA artwork.
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, WindowFromPoint, CreateIconFromResourceEx, DestroyCursor, GetCursor, HCURSOR, IDC_ARROW, LR_DEFAULTCOLOR, LoadCursorW, SetCursor,
};

pub(crate) struct Cursor(HCURSOR);

impl Cursor {
    pub(crate) fn new(size: usize, hotspot: (usize, usize), pixel: impl Fn(usize, usize) -> u32) -> Option<Self> {
        if !(1..=256).contains(&size) || hotspot.0 >= size || hotspot.1 >= size {
            return None;
        }
        Self::decode(size, &Self::resource(size, hotspot, pixel))
    }

    fn resource(size: usize, hotspot: (usize, usize), pixel: impl Fn(usize, usize) -> u32) -> Vec<u8> {
        // RT_CURSOR has a packed x/y hotspot, BITMAPINFOHEADER, bottom-up
        // XOR pixels and a DWORD-aligned monochrome AND transparency mask.
        let n = size as u32;
        let mut data = Vec::new();
        for word in [hotspot.0 as u32 | ((hotspot.1 as u32) << 16), 40, n, n * 2, (32 << 16) | 1, 0, 0, 0, 0, 0, 0] {
            data.extend_from_slice(&word.to_le_bytes());
        }
        let mask = data.len() + size * size * 4;
        let stride = size.div_ceil(32) * 4;
        data.resize(mask + stride * size, 0);
        for row in 0..size {
            for x in 0..size {
                let color = pixel(x, size - 1 - row);
                let offset = 44 + 4 * (row * size + x);
                data[offset..offset + 4].copy_from_slice(&color.to_le_bytes());
                if color == 0 {
                    data[mask + row * stride + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        data
    }

    /// Windows plays the RIFF ACON resource itself, even over other processes.
    pub(crate) fn animated(size: usize, tip: usize, pixel: impl Fn(u8, usize, usize) -> u32) -> Option<Self> {
        if size == 0 || size > 255 || tip >= size {
            return None;
        }
        let mut frames = b"fram".to_vec();
        for phase in 0..4 {
            let data = Self::resource(size, (tip, tip), |x, y| pixel(phase, x, y));
            let dib = &data[4..];
            // An ANI frame is a complete one-entry .cur file.
            frames.extend_from_slice(b"icon");
            frames.extend_from_slice(&(22 + dib.len() as u32).to_le_bytes());
            frames.extend_from_slice(&[0, 0, 2, 0, 1, 0, size as u8, size as u8, 0, 0]);
            frames.extend_from_slice(&data[..4]);
            frames.extend_from_slice(&(dib.len() as u32).to_le_bytes());
            frames.extend_from_slice(&22u32.to_le_bytes());
            frames.extend_from_slice(dib);
        }
        let mut ani = b"RIFF".to_vec();
        ani.extend_from_slice(&(56 + frames.len() as u32).to_le_bytes());
        ani.extend_from_slice(b"ACONanih");
        // Four steps, seven 1/60 s ticks each. Frame headers supply dimensions.
        for value in [36u32, 36, 4, 4, 0, 0, 0, 0, 7, 1] {
            ani.extend_from_slice(&value.to_le_bytes());
        }
        ani.extend_from_slice(b"LIST");
        ani.extend_from_slice(&(frames.len() as u32).to_le_bytes());
        ani.extend_from_slice(&frames);
        Self::decode(size, &ani)
    }

    fn decode(size: usize, data: &[u8]) -> Option<Self> {
        let handle = unsafe { CreateIconFromResourceEx(data, false, 0x0003_0000, size as i32, size as i32, LR_DEFAULTCOLOR) }.ok()?;
        Some(Self(HCURSOR(handle.0)))
    }

    pub(crate) fn current(&self) -> bool {
        unsafe { GetCursor() == self.0 }
    }

    pub(crate) fn show(&self) {
        unsafe {
            SetCursor(Some(self.0));
        }
    }
}

impl Drop for Cursor {
    fn drop(&mut self) {
        unsafe {
            if GetCursor() == self.0 {
                SetCursor(LoadCursorW(None, IDC_ARROW).ok());
            }
            let _ = DestroyCursor(self.0);
        }
    }
}

pub(crate) fn over(hwnd: HWND) -> bool {
    let mut pt = POINT::default();
    unsafe { GetCursorPos(&mut pt).is_ok() && WindowFromPoint(pt) == hwnd }
}

/// Only the session helper holds this guard. Never change the user's saved scheme.
pub(crate) struct Scheme;

impl Scheme {
    pub(crate) fn install(cursors: Vec<(windows::Win32::UI::WindowsAndMessaging::SYSTEM_CURSOR_ID, Cursor)>) -> windows::core::Result<Self> {
        use windows::Win32::UI::WindowsAndMessaging::SetSystemCursor;
        // Dropping the guard also rolls back a partial installation.
        let guard = Self;
        for (role, cursor) in cursors {
            // SetSystemCursor consumes a private cursor, never a shared LoadCursor handle.
            let handle = std::mem::ManuallyDrop::new(cursor);
            unsafe {
                SetSystemCursor(handle.0, role)?;
            }
        }
        Ok(guard)
    }
}

impl Drop for Scheme {
    fn drop(&mut self) {
        use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_SETCURSORS};
        if let Err(e) = unsafe { SystemParametersInfoW(SPI_SETCURSORS, 0, None, Default::default()) } {
            crate::log::debug(&format!("restore pointer scheme: {e}"));
        }
    }
}
