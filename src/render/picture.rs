//! Picture files as they are meant to be seen: phone photos turned the
//! right way up.

use std::path::Path;

use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatBmp, GUID_ContainerFormatIco, GUID_ContainerFormatJpeg, GUID_ContainerFormatPng, GUID_ContainerFormatTiff, GUID_WICPixelFormat24bppBGR,
    GUID_WICPixelFormat32bppBGRA, GUID_WICPixelFormat32bppPBGRA, WICBitmapEncoderNoCache, IWICBitmapFrameDecode, IWICBitmapSource, IWICImagingFactory, WICBitmapCacheOnLoad,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeMedianCut, WICBitmapTransformFlipHorizontal, WICBitmapTransformFlipVertical,
    WICBitmapTransformOptions, WICBitmapTransformRotate0, WICBitmapTransformRotate90, WICBitmapTransformRotate180, WICBitmapTransformRotate270, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::{CreateStreamOnHGlobal, PROPBAG2, PROPVARIANT, PropVariantToUInt16};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IStream, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, HSTRING, Interface, PWSTR, Result, w};

/// Endings of files Windows can decode itself (some with an extension from
/// the Store).
pub const ENDINGS: [&str; 14] = ["png", "jpg", "jpeg", "jfif", "bmp", "gif", "ico", "tif", "tiff", "webp", "heic", "heif", "avif", "jxr"];

pub fn factory() -> Result<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

/// How to turn a photo whose camera noted `orientation` (EXIF, 1 to 8).
fn turn(orientation: u16) -> WICBitmapTransformOptions {
    let both = |a: WICBitmapTransformOptions, b: WICBitmapTransformOptions| WICBitmapTransformOptions(a.0 | b.0);
    match orientation {
        2 => WICBitmapTransformFlipHorizontal,
        3 => WICBitmapTransformRotate180,
        4 => WICBitmapTransformFlipVertical,
        5 => both(WICBitmapTransformRotate270, WICBitmapTransformFlipHorizontal),
        6 => WICBitmapTransformRotate90,
        7 => both(WICBitmapTransformRotate90, WICBitmapTransformFlipHorizontal),
        8 => WICBitmapTransformRotate270,
        _ => WICBitmapTransformRotate0,
    }
}

fn orientation(frame: &IWICBitmapFrameDecode) -> u16 {
    let read = || -> Result<u16> {
        unsafe {
            let meta = frame.GetMetadataQueryReader()?;
            let mut v = PROPVARIANT::default();
            meta.GetMetadataByName(w!("System.Photo.Orientation"), &mut v)?;
            PropVariantToUInt16(&v)
        }
    };
    // Most pictures say nothing about it: they are upright.
    read().unwrap_or(1)
}

pub fn resolution(p:&IWICBitmapSource)->Result<(f64,f64)>{let (mut x,mut y)=(0.0,0.0);unsafe{p.GetResolution(&mut x,&mut y)?};Ok((x,y))}

pub fn size(p: &IWICBitmapSource) -> Result<(u32, u32)> {
    let (mut w, mut h) = (0, 0);
    unsafe { p.GetSize(&mut w, &mut h)? };
    Ok((w, h))
}

/// Full-size conversion is deliberately bounded and must not silently drop
/// animation frames or additional TIFF pages. The preview path remains free
/// to show a thumbnail of the first frame.
pub fn conversion_source(wic: &IWICImagingFactory, file: &Path) -> std::result::Result<IWICBitmapSource, String> {
    let invalid = |e: windows::core::Error| { crate::log::debug(&format!("convert picture: {e}")); crate::i18n::tr("Windows can't read that picture").to_string() };
    unsafe {
        let d = wic.CreateDecoderFromFilename(&HSTRING::from(file), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).map_err(invalid)?;
        let count=d.GetFrameCount().map_err(invalid)?;
        if count==0 || count>256 {return Err(crate::i18n::tr("Only single-frame pictures are supported").into())}
        let mut index=0;
        if count!=1 {
            // ICO frames are alternate icon sizes, not time/pages. Use the largest
            // valid square or rectangular representation; all other multi-frame
            // inputs require a real animated/multipage converter and are refused.
            if d.GetContainerFormat().map_err(invalid)? != GUID_ContainerFormatIco {return Err(crate::i18n::tr("Only single-frame pictures are supported").into())}
            let mut best=0u64;
            for i in 0..count {
                let s: IWICBitmapSource=d.GetFrame(i).map_err(invalid)?.cast().map_err(invalid)?;
                let (w,h)=size(&s).map_err(invalid)?;let area=u64::from(w)*u64::from(h);
                if area>best {index=i;best=area;}
            }
        }
        let frame = d.GetFrame(index).map_err(invalid)?;
        let src: IWICBitmapSource = frame.cast().map_err(invalid)?;
        let (w, h) = size(&src).map_err(invalid)?;
        if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 32_000_000 {
            return Err(crate::i18n::tr("This picture is too large").into());
        }
        upright(wic,&frame).map_err(invalid)
    }
}

fn upright(wic:&IWICImagingFactory,frame:&IWICBitmapFrameDecode)->Result<IWICBitmapSource>{
    unsafe{
        let t=turn(orientation(frame));
        if t==WICBitmapTransformRotate0 {return frame.cast()}
        let all=wic.CreateBitmapFromSource(frame,WICBitmapCacheOnLoad)?;
        let rotated=wic.CreateBitmapFlipRotator()?;rotated.Initialize(&all,t)?;rotated.cast()
    }
}

/// The (first) picture in a file, upright.
pub fn open(wic: &IWICImagingFactory, file: &Path) -> Result<IWICBitmapSource> {
    unsafe {
        let decoder = wic.CreateDecoderFromFilename(&HSTRING::from(file), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
        let frame = decoder.GetFrame(0)?;
        upright(wic,&frame)
    }
}

/// `p` as premultiplied BGRA, no side longer than `most`: (width, height,
/// pixels).
pub fn pixels(wic: &IWICImagingFactory, p: &IWICBitmapSource, most: u32) -> Result<(u32, u32, Vec<u8>)> {
    unsafe {
        let (w, h) = size(p)?;
        let scale = (most as f32 / w.max(h).max(1) as f32).min(1.0);
        let (tw, th) = (((w as f32 * scale) as u32).max(1), ((h as f32 * scale) as u32).max(1));
        let scaler = wic.CreateBitmapScaler()?;
        scaler.Initialize(p, tw, th, WICBitmapInterpolationModeFant)?;
        let conv = wic.CreateFormatConverter()?;
        conv.Initialize(&scaler, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeMedianCut)?;
        let mut px = vec![0u8; tw as usize * th as usize * 4];
        conv.CopyPixels(std::ptr::null(), tw * 4, &mut px)?;
        Ok((tw, th, px))
    }
}

/// Scale/rotate our own premultiplied pixels using the same native WIC path.
pub fn scale_bgra(wic:&IWICImagingFactory,w:u32,h:u32,px:&[u8],most:u32,exif:u16)->Result<(u32,u32,Vec<u8>)>{
    if !w.checked_mul(h).and_then(|n|n.checked_mul(4)).is_some_and(|n|n as usize==px.len()) {return Err(windows::core::Error::empty())}
    unsafe{
        let b=wic.CreateBitmapFromMemory(w,h,&GUID_WICPixelFormat32bppPBGRA,w*4,px)?;
        let source:IWICBitmapSource=if turn(exif)==WICBitmapTransformRotate0 {b.cast()?}else{let r=wic.CreateBitmapFlipRotator()?;r.Initialize(&b,turn(exif))?;r.cast()?};
        pixels(wic,&source,most)
    }
}

/// Icon creation deliberately fits (including upscale) without stretching.
pub fn fit_bgra(wic:&IWICImagingFactory,w:u32,h:u32,px:&[u8],side:u32)->Result<(u32,u32,Vec<u8>)>{
    if w==0||h==0||side==0||!w.checked_mul(h).and_then(|n|n.checked_mul(4)).is_some_and(|n|n as usize==px.len()){return Err(windows::core::Error::empty())}
    let k=side as f64/w.max(h) as f64;
    let (tw,th)=((w as f64*k).round().max(1.0) as u32,(h as f64*k).round().max(1.0) as u32);
    unsafe{let b=wic.CreateBitmapFromMemory(w,h,&GUID_WICPixelFormat32bppPBGRA,w*4,px)?;let scaler=wic.CreateBitmapScaler()?;scaler.Initialize(&b,tw,th,WICBitmapInterpolationModeFant)?;let src:IWICBitmapSource=scaler.cast()?;pixels(wic,&src,side)}
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Png,
    Jpeg,
    Bmp,
    Tiff,
}

impl Format {
    fn container(self) -> GUID {
        match self {
            Format::Png => GUID_ContainerFormatPng,
            Format::Jpeg => GUID_ContainerFormatJpeg,
            Format::Bmp => GUID_ContainerFormatBmp,
            Format::Tiff => GUID_ContainerFormatTiff,
        }
    }

    /// Whether see-through parts can be kept.
    fn see_through(self) -> bool {
        matches!(self, Format::Png | Format::Tiff)
    }
}

const JPEG_QUALITY: f32 = 0.92;

/// Premultiplied BGRA on white paper, as BGR.
fn on_white(px: &[u8]) -> Vec<u8> {
    px.chunks_exact(4).flat_map(|p| [0, 1, 2].map(|i| p[i].saturating_add(255 - p[3]))).collect()
}

/// A picture file's bytes from premultiplied BGRA pixels.
pub fn encode(wic: &IWICImagingFactory, w: u32, h: u32, px: &[u8], to: Format) -> Result<Vec<u8>> {encode_quality(wic,w,h,px,to,JPEG_QUALITY)}

pub fn encode_quality(wic:&IWICImagingFactory,w:u32,h:u32,px:&[u8],to:Format,quality_value:f32)->Result<Vec<u8>>{encode_quality_dpi(wic,w,h,px,to,quality_value,None)}
pub fn encode_quality_dpi(wic:&IWICImagingFactory,w:u32,h:u32,px:&[u8],to:Format,quality_value:f32,dpi:Option<f64>)->Result<Vec<u8>>{
    unsafe {
        let solid = !to.see_through() || px.chunks_exact(4).all(|p| p[3] == 0xFF);
        let source: IWICBitmapSource = if solid {
            wic.CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat24bppBGR, w * 3, &on_white(px))?.cast()?
        } else {
            let all = wic.CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppPBGRA, w * 4, px)?;
            let conv = wic.CreateFormatConverter()?;
            conv.Initialize(&all, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeMedianCut)?;
            conv.cast()?
        };
        let stream = CreateStreamOnHGlobal(Default::default(), true)?;
        let encoder = wic.CreateEncoder(&to.container(), std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let (mut page, mut options) = (None, None);
        encoder.CreateNewFrame(&mut page, &mut options)?;
        let page = page.ok_or_else(windows::core::Error::empty)?;
        if let (Format::Jpeg, Some(o)) = (to, &options) {
            let mut name: Vec<u16> = w!("ImageQuality").as_wide().iter().copied().chain([0]).collect();
            let quality = PROPBAG2 { pstrName: PWSTR(name.as_mut_ptr()), ..Default::default() };
            o.Write(1, &quality, &VARIANT::from(quality_value))?;
        }
        page.Initialize(options.as_ref())?;
        page.SetSize(w, h)?;
        if let Some(dpi)=dpi{page.SetResolution(dpi,dpi)?;}
        page.WriteSource(&source, std::ptr::null())?;
        page.Commit()?;
        encoder.Commit()?;
        read_all(&stream)
    }
}

unsafe fn read_all(stream: &IStream) -> Result<Vec<u8>> {
    unsafe {
        let mut about = STATSTG::default();
        stream.Stat(&mut about, STATFLAG_NONAME)?;
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut out = vec![0u8; about.cbSize as usize];
        let mut got = 0;
        stream.Read(out.as_mut_ptr().cast(), out.len() as u32, Some(&mut got)).ok()?;
        out.truncate(got as usize);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_format_can_be_read_back_at_its_size() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let wic = factory().unwrap();
        // Half see-through red (premultiplied), beside solid blue.
        let px = [0, 0, 128, 128, 255, 0, 0, 255];
        for f in [Format::Png, Format::Jpeg, Format::Bmp, Format::Tiff] {
            let bytes = encode(&wic, 2, 1, &px, f).unwrap();
            let (w, h, back) = crate::render::image::decode_pixels(&bytes, 100).unwrap();
            assert_eq!((w, h), (2, 1), "{f:?}");
            assert_eq!(back[3] < 0xFF, f.see_through(), "{f:?}");
        }
    }

    #[test]
    fn see_through_parts_turn_white_on_paper() {
        assert_eq!(on_white(&[0, 0, 0, 0, 10, 20, 30, 255]), [255, 255, 255, 10, 20, 30]);
        assert_eq!(on_white(&[0, 0, 128, 128]), [127, 127, 255]);
    }

    #[test]
    fn phone_photos_are_turned_upright() {
        assert_eq!(turn(1), WICBitmapTransformRotate0);
        assert_eq!(turn(6), WICBitmapTransformRotate90);
        assert_eq!(turn(8), WICBitmapTransformRotate270);
        assert_eq!(turn(3), WICBitmapTransformRotate180);
        assert_eq!(turn(99), WICBitmapTransformRotate0);
    }
}
