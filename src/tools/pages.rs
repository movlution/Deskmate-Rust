//! A PDF's pages as pictures, drawn by Windows itself.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
use windows::Storage::StorageFile;
use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
use windows::Win32::Foundation::ERROR_WRONG_PASSWORD;
use windows::Win32::Graphics::Imaging::{CLSID_WICBmpEncoder, CLSID_WICJpegEncoder, CLSID_WICPngEncoder};
use windows::core::{Error, HSTRING, Result};

use super::convert::To;
use super::wait;
use crate::log;

/// A page is measured at 96 dots per inch and drawn at 200.
/// The longest side of a picture: posters would fill the memory.
const LONGEST: f32 = 6000.0;

pub const LOCKED: &str = k!("That file has a password");

fn why(e: &Error) -> String {
    log::debug(&format!("pdf: {e}"));
    #[cfg(test)] eprintln!("pdf native HRESULT: {e}");
    crate::i18n::tr(if e.code() == ERROR_WRONG_PASSWORD.to_hresult() { LOCKED } else { k!("That PDF can't be read") }).into()
}

fn open(file: &Path,stop:&AtomicBool) -> Result<PdfDocument> {
    let source=wait::op(StorageFile::GetFileFromPathAsync(&HSTRING::from(file))?,stop)?;
    wait::op(PdfDocument::LoadFromFileAsync(&source)?,stop)
}

fn unavailable(e:&Error)->bool{e.code()==windows::core::HRESULT(0x80040154u32 as i32)}

/// Says why `file` can't be opened, if it can't.
pub fn check(file: &Path) -> std::result::Result<(), String> {
    check_with_stop(file,&AtomicBool::new(false))
}

pub fn check_with_stop(file:&Path,stop:&AtomicBool)->std::result::Result<(),String>{
    let doc=match open(file,stop){
        Ok(doc)=>doc,
        Err(e) if unavailable(&e)=>return super::pdfium::check(file,stop),
        Err(e)=>return Err(if stop.load(Ordering::Acquire){String::new()}else{why(&e)}),
    };
    let count=doc.PageCount().map_err(|e|why(&e))?;
    if count==0 {Err(crate::i18n::tr("That PDF can't be read").into())}else if count>1000{Err(crate::i18n::tr("This batch is too large").into())}else{Ok(())}
}

/// The picture's size for a page of `w` × `h`.
fn size(w: f32, h: f32) -> (u32, u32) {size_at(w,h,200)}
fn size_at(w:f32,h:f32,dpi:u32)->(u32,u32){
    let k=(dpi as f32/96.0).min(LONGEST / w.max(h).max(1.0)).min((24_000_000.0/(w*h).max(1.0)).sqrt());
    let px = |v: f32| (v * k).round().max(1.0) as u32;
    (px(w), px(h))
}

fn page(pdf: &PdfDocument, i: u32, to: To, stop:&AtomicBool) -> Result<Vec<u8>> {
    let page = pdf.GetPage(i)?;
    let s = page.Size()?;
    let (w,h)=size_at(s.Width,s.Height,to.pdf_dpi());
    let how = PdfPageRenderOptions::new()?;
    how.SetDestinationWidth(w)?;
    how.SetDestinationHeight(h)?;
    how.SetBitmapEncoderId(match to.picture_format(){crate::render::picture::Format::Jpeg=>CLSID_WICJpegEncoder,crate::render::picture::Format::Bmp=>CLSID_WICBmpEncoder,_=>CLSID_WICPngEncoder})?;
    let stream = InMemoryRandomAccessStream::new()?;
    wait::action(page.RenderWithOptionsToStreamAsync(&stream, &how)?,stop)?;
    let len = stream.Size()?;
    if len==0 || len>160*1024*1024 {return Err(Error::from_hresult(windows::Win32::Foundation::E_INVALIDARG))}
    let len=len as u32;
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
    if wait::op(reader.LoadAsync(len)?,stop)? != len{return Err(Error::from_hresult(windows::Win32::Foundation::E_FAIL))}
    let mut out = vec![0u8; len as usize];
    reader.ReadBytes(&mut out)?;
    Ok(out)
}

/// Draws every page of `file` into the folder `out`. An empty error means it
/// was stopped.
pub fn draw(file: &Path, to: To, out: &Path, stop: &AtomicBool, progress: &dyn Fn(f32)) -> std::result::Result<Vec<PathBuf>, String> {
    // Explicit print-resolution presets also write physical DPI metadata.
    if matches!(to,To::PdfJpg150|To::PdfPng300){return super::pdfium::draw(file,to,out,stop,progress)}
    let pdf=match open(file,stop){
        Ok(doc)=>doc,
        Err(e) if unavailable(&e)=>return super::pdfium::draw(file,to,out,stop,progress),
        Err(e)=>return Err(if stop.load(Ordering::Acquire){String::new()}else{why(&e)}),
    };
    let n=pdf.PageCount().map_err(|e|why(&e))?;
    if n==0||n>1000{return Err(crate::i18n::tr("This batch is too large").into())}
    let mut total=0usize;
    (0..n)
        .map(|i| {
            if stop.load(Ordering::Relaxed) {
                return Err(String::new());
            }
            let path = out.join(format!("page{i}.{}", to.ending()));
            let bytes = page(&pdf, i, to, stop).map_err(|e| if stop.load(Ordering::Acquire){String::new()}else{why(&e)})?;
            total=total.saturating_add(bytes.len());if total>256*1024*1024{return Err(crate::i18n::tr("This batch is too large").into())}
            std::fs::write(&path, bytes).map_err(|e| {
                log::debug(&format!("pdf page: {e}"));
                crate::i18n::tr("There is no room for the pictures").to_string()
            })?;
            progress((i + 1) as f32 / n as f32);
            Ok(path)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_are_drawn_sharp_but_posters_stay_within_bounds() {
        // A4 at 96 dots per inch.
        assert_eq!(size(793.7, 1122.5), (1654, 2339));
        let (w, h) = size(10_000.0, 5_000.0);
        assert_eq!((w, h), (6000, 3000));
        assert_eq!(size(0.0, 0.0), (1, 1));
    }
}
