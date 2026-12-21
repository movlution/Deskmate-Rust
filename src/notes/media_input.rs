//! Explicit Notes image paste. Clipboard access and codecs never run on the
//! UI thread or the Notes saver. Only bounded static raster pixels are kept.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, CLSID_WICPngDecoder2, CLSID_WICPngEncoder, GUID_WICPixelFormat32bppBGRA, IWICBitmapDecoder, IWICBitmapEncoder, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapEncoderNoCache, WICBitmapPaletteTypeMedianCut, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::{CreateStreamOnHGlobal, GetHGlobalFromStream};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, STATFLAG_NONAME, STATSTG};
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_UNICODETEXT};
use windows::core::w;

use super::attachments::{MAX_EDGE, MAX_PIXELS, MAX_PNG_BYTES};
const MAX_DIB_BYTES: usize = MAX_PIXELS as usize * 4 + 124;
const PNG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

#[derive(Debug)]
pub(super) struct ImagePayload {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PasteError {
    /// The clipboard changed before acquisition, or text now has priority.
    Changed,
    /// A different paste is being decoded, or Windows refused acquisition.
    Unavailable,
    /// Not a supported static image, invalid, or outside project limits.
    InvalidImage,
}

fn png_format() -> u32 {
    static PNG_FORMAT: OnceLock<u32> = OnceLock::new();
    *PNG_FORMAT.get_or_init(|| unsafe { RegisterClipboardFormatW(w!("PNG")) })
}

fn available(format: u32) -> bool {
    format != 0 && unsafe { IsClipboardFormatAvailable(format) }.is_ok()
}

fn choose(text: bool, png: bool, dib: bool) -> bool {
    !text && (png || dib)
}

/// For an actual edit Ctrl+V only. Does not open or read the clipboard.
pub(super) fn image_sequence() -> Option<u32> {
    let sequence = unsafe { GetClipboardSequenceNumber() };
    let has_image = choose(available(CF_UNICODETEXT.0.into()), available(png_format()), available(CF_DIBV5.0.into()) || available(CF_DIB.0.into()));
    (sequence != 0 && has_image && sequence == unsafe { GetClipboardSequenceNumber() }).then_some(sequence)
}

static READING: AtomicBool = AtomicBool::new(false);

struct Reader;
impl Drop for Reader {
    fn drop(&mut self) {
        READING.store(false, Ordering::Release);
    }
}

/// A delayed-render clipboard owner may stall Windows. Keep one in flight
/// process-wide, never join it from the editor or the note saver. If a stale
/// request loses its editor, the owner must discard the result on receipt.
pub(super) fn start_read(expected: u32, ready: impl FnOnce(Result<ImagePayload, PasteError>) + Send + 'static) -> Result<(), PasteError> {
    if expected == 0 || READING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return Err(PasteError::Unavailable);
    }
    let reader = Reader;
    std::thread::Builder::new()
        .name("notes-image-paste".into())
        .spawn(move || {
            let _reader = reader;
            ready(read_image(expected));
        })
        .map(drop)
        .map_err(|_| PasteError::Unavailable)
}

struct Clipboard;
impl Drop for Clipboard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

struct ComThread;
impl ComThread {
    fn init() -> Result<Self, PasteError> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok().map_err(|_| PasteError::Unavailable)?;
        Ok(Self)
    }
}
impl Drop for ComThread {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

enum Raster {
    Png(Vec<u8>),
    Dib(Vec<u8>),
}

fn clipboard_bytes(format: u32, max: usize) -> Option<Vec<u8>> {
    if !available(format) {
        return None;
    }
    unsafe {
        let global = HGLOBAL(GetClipboardData(format).ok()?.0);
        let size = GlobalSize(global);
        if size == 0 || size > max {
            return None;
        }
        let ptr = GlobalLock(global).cast::<u8>();
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
        let _ = GlobalUnlock(global);
        Some(bytes)
    }
}

fn same_image_snapshot(expected: u32, current: u32, text: bool) -> bool {
    expected != 0 && expected == current && !text
}

fn snapshot(expected: u32, try_png: bool) -> Result<Raster, PasteError> {
    let png = png_format();
    unsafe { OpenClipboard(None) }.map_err(|_| PasteError::Unavailable)?;
    let _clipboard = Clipboard;
    // While open, unrelated applications cannot replace the clipboard.
    // Delayed rendering can legitimately advance the sequence during
    // GetClipboardData, so check before asking the current owner to render.
    if !same_image_snapshot(expected, unsafe { GetClipboardSequenceNumber() }, available(CF_UNICODETEXT.0.into())) {
        return Err(PasteError::Changed);
    }
    if try_png && let Some(bytes) = clipboard_bytes(png, MAX_PNG_BYTES) {
        return Ok(Raster::Png(bytes));
    }
    for format in [CF_DIBV5, CF_DIB] {
        if let Some(bytes) = clipboard_bytes(format.0.into(), MAX_DIB_BYTES) {
            return Ok(Raster::Dib(bytes));
        }
    }
    Err(PasteError::InvalidImage)
}

fn read_image(expected: u32) -> Result<ImagePayload, PasteError> {
    let mut raw = snapshot(expected, true)?;
    let _com = ComThread::init()?;
    if let Raster::Png(png) = &raw {
        match normalize_png(png) {
            Ok(image) => return Ok(image),
            Err(_) => {
                // Only the exact originally requested snapshot may supply a
                // DIB alternative; never retry with a newer copy operation.
                drop(raw);
                raw = snapshot(expected, false)?;
            }
        }
    }
    match raw {
        Raster::Dib(dib) => normalize_dib(&dib),
        Raster::Png(_) => Err(PasteError::InvalidImage),
    }
}

type ImageResult<T> = Result<T, PasteError>;

fn dims(width: u32, height: u32) -> ImageResult<()> {
    if width != 0 && height != 0 && width <= MAX_EDGE && height <= MAX_EDGE && u64::from(width) * u64::from(height) <= MAX_PIXELS { Ok(()) } else { Err(PasteError::InvalidImage) }
}

fn be(bytes: &[u8]) -> u32 {
    u32::from_be_bytes(bytes.try_into().unwrap_or_default())
}

// Keep only the actual static image. Do not give WIC clipboard metadata,
// vendor/private chunks, animation, profiles, or trailing data.
fn png_components(bytes: &[u8]) -> ImageResult<(u32, u32, Vec<u8>)> {
    let invalid = PasteError::InvalidImage;
    if bytes.len() > MAX_PNG_BYTES || !bytes.starts_with(PNG) {
        return Err(invalid);
    }
    let mut end = 8;
    let mut clean = Vec::with_capacity(bytes.len());
    clean.extend_from_slice(PNG);
    let (mut image, mut palette, mut transparency, mut in_data, mut data_done) = (None, 0, false, false, false);
    for _ in 0..4096 {
        let start = end;
        let head = bytes.get(start..start + 8).ok_or(invalid)?;
        let n = be(&head[..4]) as usize;
        end = start.checked_add(12).and_then(|i| i.checked_add(n)).filter(|&i| i <= bytes.len()).ok_or(invalid)?;
        let data = &bytes[start + 8..end - 4];
        let ty = &head[4..];
        if ty != b"IDAT" && in_data {
            data_done = true;
        }
        let supported = match ty {
            b"IHDR" if start == 8 && n == 13 => {
                let (w, h, depth, mode) = (be(&data[..4]), be(&data[4..8]), data[8], data[9]);
                dims(w, h)?;
                if !matches!((mode, depth), (0, 1 | 2 | 4 | 8 | 16) | (2 | 4 | 6, 8 | 16) | (3, 1 | 2 | 4 | 8)) || data[10..12] != [0, 0] || data[12] > 1 {
                    return Err(invalid);
                }
                image = Some((w, h, mode));
                true
            }
            _ if image.is_none() => return Err(invalid),
            b"PLTE" if !in_data && palette == 0 && n > 0 && n <= 768 && n % 3 == 0 => {
                palette = n / 3;
                if matches!(image, Some((_, _, 0 | 4))) {
                    return Err(invalid);
                }
                true
            }
            b"tRNS" if !in_data && !transparency => {
                transparency = true;
                match image {
                    Some((_, _, 0)) if n == 2 => true,
                    Some((_, _, 2)) if n == 6 => true,
                    Some((_, _, 3)) if n > 0 && n <= palette => true,
                    _ => return Err(invalid),
                }
            }
            b"IDAT" if !data_done => {
                if matches!(image, Some((_, _, 3))) && palette == 0 {
                    return Err(invalid);
                }
                in_data = true;
                true
            }
            b"IEND" if in_data && n == 0 => {
                let (w, h, _) = image.ok_or(invalid)?;
                clean.extend_from_slice(&bytes[start..end]);
                return Ok((w, h, clean));
            }
            b"acTL" | b"fcTL" | b"fdAT" | b"tRNS" => return Err(invalid),
            _ if ty[0].is_ascii_lowercase() && ty.iter().all(u8::is_ascii_alphabetic) => false,
            _ => return Err(invalid),
        };
        if supported {
            clean.extend_from_slice(&bytes[start..end]);
        }
    }
    Err(invalid)
}

/// Return straight BGRA without passing an untrusted DIB to a generic codec.
/// 24-bit and BI_RGB have opaque output; only an explicit validated alpha
/// mask establishes transparency. Legacy and top-down row orders are valid.
fn dib_pixels(bytes: &[u8]) -> ImageResult<(u32, u32, Vec<u8>)> {
    let invalid = PasteError::InvalidImage;
    if bytes.len() < 40 || bytes.len() > MAX_DIB_BYTES {
        return Err(invalid);
    }
    let u32_at = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap_or_default());
    let u16_at = |i: usize| u16::from_le_bytes(bytes[i..i + 2].try_into().unwrap_or_default());
    let header = u32_at(0) as usize;
    let signed_h = u32_at(8) as i32;
    let (w, h) = (u32_at(4), signed_h.unsigned_abs());
    dims(w, h)?;
    if !matches!(header, 40 | 108 | 124) || header > bytes.len() || u16_at(12) != 1 || u32_at(32) != 0 {
        return Err(invalid);
    }
    let (bits, compression) = (u16_at(14), u32_at(16));
    let mut offset = header;
    let alpha = match (bits, compression) {
        (24 | 32, 0) => false,
        (32, 3) => {
            if bytes.len() < 52 || [u32_at(40), u32_at(44), u32_at(48)] != [0x00ff0000, 0x0000ff00, 0x000000ff] {
                return Err(invalid);
            }
            if header == 40 {
                offset += 12;
                false
            } else {
                match u32_at(52) {
                    0 => false,
                    0xff000000 => true,
                    _ => return Err(invalid),
                }
            }
        }
        _ => return Err(invalid),
    };
    // A V5 packed DIB can place its color profile before the pixel array.
    // Reject a profile rather than guessing where the first row is.
    if header == 124 && u32_at(116) != 0 {
        return Err(invalid);
    }
    let bpp = usize::from(bits) / 8;
    let (width, height) = (w as usize, h as usize);
    let stride = (width * bpp).next_multiple_of(4);
    let source = bytes.get(offset..offset + stride * height).ok_or(invalid)?;
    let len = u32_at(20) as usize;
    if len != 0 && len != source.len() {
        return Err(invalid);
    }
    let mut pixels = vec![0u8; width * height * 4];
    for (y, row) in pixels.chunks_exact_mut(width * 4).enumerate() {
        let scan = if signed_h < 0 { y } else { height - y - 1 };
        let src = &source[scan * stride..scan * stride + width * bpp];
        for (out, p) in row.chunks_exact_mut(4).zip(src.chunks_exact(bpp)) {
            out[..3].copy_from_slice(&p[..3]);
            out[3] = if alpha { p[3] } else { 255 };
        }
    }
    Ok((w, h, pixels))
}

fn normalize_png(bytes: &[u8]) -> ImageResult<ImagePayload> {
    fn pixels(width: u32, height: u32, compressed: &[u8]) -> windows::core::Result<Vec<u8>> {
        unsafe {
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let stream = wic.CreateStream()?;
            stream.InitializeFromMemory(compressed)?;
            let decoder: IWICBitmapDecoder = CoCreateInstance(&CLSID_WICPngDecoder2, None, CLSCTX_INPROC_SERVER)?;
            decoder.Initialize(&stream, WICDecodeMetadataCacheOnDemand)?;
            if decoder.GetFrameCount()? != 1 {
                return Err(windows::core::Error::empty());
            }
            let frame = decoder.GetFrame(0)?;
            let (mut w, mut h) = (0, 0);
            frame.GetSize(&mut w, &mut h)?;
            if (w, h) != (width, height) {
                return Err(windows::core::Error::empty());
            }
            let conv = wic.CreateFormatConverter()?;
            conv.Initialize(&frame, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeMedianCut)?;
            let mut bgra = vec![0; (w * h * 4) as usize];
            conv.CopyPixels(std::ptr::null(), w * 4, &mut bgra)?;
            Ok(bgra)
        }
    }
    let (width, height, clean) = png_components(bytes)?;
    let bgra = pixels(width, height, &clean).map_err(|_| PasteError::InvalidImage)?;
    encode(width, height, &bgra)
}

fn normalize_dib(bytes: &[u8]) -> ImageResult<ImagePayload> {
    let (w, h, pixels) = dib_pixels(bytes)?;
    encode(w, h, &pixels)
}

fn encode(width: u32, height: u32, bgra: &[u8]) -> ImageResult<ImagePayload> {
    fn png(width: u32, height: u32, bgra: &[u8]) -> windows::core::Result<Vec<u8>> {
        unsafe {
            let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true)?;
            let codec: IWICBitmapEncoder = CoCreateInstance(&CLSID_WICPngEncoder, None, CLSCTX_INPROC_SERVER)?;
            codec.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let mut frame = None;
            codec.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
            let frame = frame.ok_or_else(windows::core::Error::empty)?;
            frame.Initialize(None)?;
            frame.SetSize(width, height)?;
            let mut format = GUID_WICPixelFormat32bppBGRA;
            frame.SetPixelFormat(&mut format)?;
            if format != GUID_WICPixelFormat32bppBGRA {
                return Err(windows::core::Error::empty());
            }
            frame.WritePixels(height, width * 4, bgra)?;
            frame.Commit()?;
            codec.Commit()?;
            let mut stat = STATSTG::default();
            stream.Stat(&mut stat, STATFLAG_NONAME)?;
            let global = GetHGlobalFromStream(&stream)?;
            if stat.cbSize == 0 || stat.cbSize > MAX_PNG_BYTES as u64 || stat.cbSize > GlobalSize(global) as u64 {
                return Err(windows::core::Error::empty());
            }
            let ptr = GlobalLock(global).cast::<u8>();
            if ptr.is_null() {
                return Err(windows::core::Error::empty());
            }
            let bytes = std::slice::from_raw_parts(ptr, stat.cbSize as usize).to_vec();
            let _ = GlobalUnlock(global);
            Ok(bytes)
        }
    }
    let data = png(width, height, bgra).map_err(|_| PasteError::InvalidImage)?;
    Ok(ImagePayload { data, width, height })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_text_precedes_optional_image_formats() {
        assert!(!choose(true, true, true));
        assert!(!choose(true, false, false));
        assert!(!choose(false, false, false));
        assert!(choose(false, false, true));
        assert!(choose(false, true, false));
        assert!(same_image_snapshot(77, 77, false));
        assert!(!same_image_snapshot(77, 77, true));
        assert!(!same_image_snapshot(77, 78, false));
        assert!(!same_image_snapshot(0, 0, false));
    }

    #[test]
    fn dib_validates_layout_limits_and_repairs_unspecified_alpha() {
        let mut dib = crate::clipboard::watch::dib_from_bgra(1, 2, &[7, 8, 9, 10, 1, 2, 3, 4]);
        assert_eq!(dib_pixels(&dib).unwrap(), (1, 2, vec![7, 8, 9, 255, 1, 2, 3, 255]));
        dib[8..12].copy_from_slice(&(-2i32).to_le_bytes());
        assert_eq!(dib_pixels(&dib).unwrap().2, [1, 2, 3, 255, 7, 8, 9, 255]);
        assert_eq!(dib_pixels(&dib[..47]), Err(PasteError::InvalidImage));
        dib[4..8].copy_from_slice(&4097u32.to_le_bytes());
        assert_eq!(dib_pixels(&dib), Err(PasteError::InvalidImage));
    }

    #[test]
    fn synthetic_dib_wic_round_trip_retains_exact_pixels_without_metadata() {
        let _com = ComThread::init().unwrap();
        let dib = crate::clipboard::watch::dib_from_bgra(2, 1, &[9, 8, 7, 255, 1, 2, 3, 255]);
        let image = normalize_dib(&dib).unwrap();
        assert_eq!((image.width, image.height), (2, 1));
        assert_eq!(png_components(&image.data).unwrap().0, 2);
        let pixels = crate::render::image::decode_pixels(&image.data, 2).unwrap();
        assert_eq!(pixels, (2, 1, vec![9, 8, 7, 255, 1, 2, 3, 255]));
        let again = normalize_png(&image.data).unwrap();
        assert_eq!(again.data, image.data);
    }

    #[test]
    fn png_gates_oversize_and_animation_before_any_codec_and_strips_ancillary_chunks() {
        let _com = ComThread::init().unwrap();
        let dib = crate::clipboard::watch::dib_from_bgra(1, 1, &[9, 8, 7, 255]);
        let image = normalize_dib(&dib).unwrap();
        let (_, _, baseline) = png_components(&image.data).unwrap();
        let chunk = |name: &[u8; 4]| [0u8; 4].into_iter().chain(name.iter().copied()).chain([0; 4]).collect::<Vec<_>>();
        let mut metadata = image.data.clone();
        metadata.splice(33..33, chunk(b"tEXt"));
        assert_eq!(png_components(&metadata).unwrap().2, baseline);
        metadata[37..41].copy_from_slice(b"acTL");
        assert_eq!(png_components(&metadata), Err(PasteError::InvalidImage));
        let mut invalid = image.data;
        invalid[16..20].copy_from_slice(&4097u32.to_be_bytes());
        assert_eq!(png_components(&invalid), Err(PasteError::InvalidImage));
        assert_eq!(png_components(&invalid[..19]), Err(PasteError::InvalidImage));
    }
}
