//! Popular still-image formats that WIC does not reliably encode on Windows.
use std::{fs::File,io::BufReader,path::Path};
use image_webp::{WebPDecoder,WebPEncoder,ColorType};
use windows::Win32::Graphics::Imaging::IWICImagingFactory;
use crate::render::picture;
use super::convert::{To,cannot};
const LIMIT:u64=64*1024*1024;
const WEBP_NOTICES:&[u8]=include_bytes!("../../res/webp-licenses.zip");
fn webp_notices(){let dir=crate::config::data_dir();let dest=dir.join("WebP-0.2.5-licenses.zip");if !dest.exists(){let _=super::convert::write_new(&dir,"WebP-0.2.5-licenses","zip",WEBP_NOTICES);}}
const MAX_PIXELS:u64=32_000_000;
fn bad(e:impl std::fmt::Display)->String{cannot(k!("Windows can't read that picture"),e)}
fn write_bad(e:impl std::fmt::Display)->String{cannot(k!("That picture couldn't be written"),e)}

// TIFF EXIF orientation: only the one small IFD entry used for display.
fn exif_orientation(data:&[u8])->u16{
    let b=data.strip_prefix(b"Exif\0\0").unwrap_or(data);
    if b.len()<8{return 1}
    let big=match &b[..2]{b"MM"=>true,b"II"=>false,_=>return 1};
    let word=|i:usize|->Option<u16>{let a:[u8;2]=b.get(i..i.checked_add(2)?)?.try_into().ok()?;Some(if big{u16::from_be_bytes(a)}else{u16::from_le_bytes(a)})};
    let long=|i:usize|->Option<u32>{let a:[u8;4]=b.get(i..i.checked_add(4)?)?.try_into().ok()?;Some(if big{u32::from_be_bytes(a)}else{u32::from_le_bytes(a)})};
    if word(2)!=Some(42){return 1}
    let Some(off)=long(4).map(|n|n as usize)else{return 1};
    for i in 0..word(off).unwrap_or(0).min(256) as usize{
        let Some(at)=off.checked_add(2+i*12)else{return 1};
        if word(at)==Some(0x112)&&word(at+2)==Some(3)&&long(at+4)==Some(1){return word(at+8).filter(|x|(1..=8).contains(x)).unwrap_or(1)}
    }
    1
}
pub fn read_webp(wic:&IWICImagingFactory,path:&Path,most:u32)->Result<(u32,u32,Vec<u8>),String>{
    webp_notices();let f=File::open(path).map_err(bad)?;
    if f.metadata().map_err(bad)?.len()>LIMIT{return Err(crate::i18n::tr("This picture is too large").into())}
    let mut decoder=WebPDecoder::new(BufReader::new(f)).map_err(bad)?;
    decoder.set_memory_limit(160*1024*1024);
    let (w,h)=decoder.dimensions();
    if w==0||h==0||u64::from(w)*u64::from(h)>MAX_PIXELS{return Err(crate::i18n::tr("This picture is too large").into())}
    if decoder.is_animated(){return Err(crate::i18n::tr("Only single-frame pictures are supported").into())}
    let orient=decoder.exif_metadata().map_err(bad)?.as_deref().map_or(1,exif_orientation);
    let alpha=decoder.has_alpha();let channels=if alpha{4}else{3};
    let n=decoder.output_buffer_size().ok_or_else(||bad("WebP byte count"))?;
    if n!=w as usize*h as usize*channels{return Err(bad("WebP byte count mismatch"))}
    let mut rgb=vec![0;n];decoder.read_image(&mut rgb).map_err(bad)?;
    let mut px=Vec::with_capacity(w as usize*h as usize*4);
    for v in rgb.chunks_exact(channels){let a=if alpha{v[3]}else{255};let prem=|c:u8|((u16::from(c)*u16::from(a)+127)/255) as u8;px.extend_from_slice(&[prem(v[2]),prem(v[1]),prem(v[0]),a]);}
    drop(rgb);
    if most>=w.max(h)&&orient==1{Ok((w,h,px))}else{picture::scale_bgra(wic,w,h,&px,most,orient).map_err(bad)}
}
fn rgba(px:&[u8])->Vec<u8>{
    px.chunks_exact(4).flat_map(|p|{let a=p[3];let un=|c:u8|if a==0{0}else{((u16::from(c)*255+u16::from(a)/2)/u16::from(a)).min(255) as u8};[un(p[2]),un(p[1]),un(p[0]),a]}).collect()
}
fn webp(w:u32,h:u32,px:&[u8])->Result<Vec<u8>,String>{
    webp_notices();let mut bytes=Vec::new();WebPEncoder::new(&mut bytes).encode(&rgba(px),w,h,ColorType::Rgba8).map_err(write_bad)?;
    Ok(bytes)
}
// Standard Windows ICO: multiple PNG representations, transparent padding
// rather than stretching a non-square source.
fn ico(wic:&IWICImagingFactory,w:u32,h:u32,px:&[u8])->Result<Vec<u8>,String>{
    let sizes=[16u32,32,48,64,128,256];
    let mut frames=Vec::new();
    for side in sizes{
        let (tw,th,small)=picture::fit_bgra(wic,w,h,px,side).map_err(write_bad)?;
        let mut square=vec![0u8;side as usize*side as usize*4];
        let x=(side-tw)/2;let y=(side-th)/2;
        for row in 0..th{let dst=((y+row)*side+x) as usize*4;let src=row as usize*tw as usize*4;square[dst..dst+tw as usize*4].copy_from_slice(&small[src..src+tw as usize*4]);}
        frames.push(picture::encode(wic,side,side,&square,picture::Format::Png).map_err(write_bad)?);
    }
    let mut out=vec![0,0,1,0,sizes.len() as u8,0];let mut at=6+16*sizes.len();
    for (&side,frame) in sizes.iter().zip(&frames){
        out.extend_from_slice(&[side as u8,side as u8,0,0,1,0,32,0]);
        out.extend_from_slice(&(frame.len() as u32).to_le_bytes());out.extend_from_slice(&(at as u32).to_le_bytes());at+=frame.len();
    }
    for frame in frames{out.extend(frame)}
    Ok(out)
}
pub fn encode(wic:&IWICImagingFactory,w:u32,h:u32,px:&[u8],to:To)->Result<Vec<u8>,String>{
    match to{
        To::Webp|To::Webp1080=>webp(w,h,px),
        To::Ico=>ico(wic,w,h,px),
        _=>picture::encode_quality(wic,w,h,px,to.picture_format(),to.jpeg_quality()).map_err(write_bad)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]fn exif_orientation_is_bounded(){
        let exif=[b'I',b'I',42,0,8,0,0,0,1,0,0x12,1,3,0,1,0,0,0,6,0,0,0];
        assert_eq!(exif_orientation(&exif),6);assert_eq!(exif_orientation(&exif[..12]),1);
    }
    #[test]fn rgba_keeps_visible_color_and_alpha(){assert_eq!(rgba(&[0,0,128,128,255,0,0,255]),[255,0,0,128,0,0,255,255]);}
    #[test]fn webp_lossless_round_trip_keeps_alpha(){let px=[0,0,128,128,255,0,0,255];let b=webp(2,1,&px).unwrap();let mut d=WebPDecoder::new(std::io::Cursor::new(b)).unwrap();assert!(d.has_alpha());let mut out=vec![0;d.output_buffer_size().unwrap()];d.read_image(&mut out).unwrap();assert_eq!(out,[255,0,0,128,0,0,255,255]);}
}
