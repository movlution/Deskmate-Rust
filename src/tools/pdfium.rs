//! Fallback for Windows installations without Windows.Data.Pdf.
//! Pinned non-V8/non-XFA PDFium. No network, no registry changes, no PATH DLLs.
use std::{ffi::{c_void,c_char},io::Read,path::{Path,PathBuf},os::windows::fs::OpenOptionsExt,sync::{Mutex,MutexGuard,atomic::{AtomicBool,Ordering}}};
use windows::core::{HSTRING,PCSTR};
use windows::Win32::{Foundation::{HMODULE,FreeLibrary},System::LibraryLoader::{LoadLibraryExW,GetProcAddress,LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,LOAD_LIBRARY_SEARCH_SYSTEM32},Security::Cryptography::{BCryptHash,BCRYPT_ALG_HANDLE,BCRYPT_SHA256_ALG_HANDLE}};
use super::{convert::To,documents::WorkDir};
use crate::render::picture;
type Ptr=*mut c_void;
const DLL:&[u8]=include_bytes!("../../res/pdfium/pdfium.dll");
const NOTICES:&[u8]=include_bytes!("../../res/pdfium/licenses.zip");
const EXPECTED:[u8;32]=[0x11,0xD9,0x84,0x55,0xFB,0x92,0x92,0x24,0xAE,0x00,0x6E,0xE7,0xFF,0x41,0x66,0xAC,0xD8,0xE2,0x51,0xA7,0x6B,0xD2,0x58,0x93,0x8E,0x8B,0xAF,0x8A,0x44,0x58,0xD7,0x10];
const MAX_INPUT:u64=128*1024*1024;
static SERIAL:Mutex<()>=Mutex::new(());
fn unreadable()->String{crate::i18n::tr("That PDF can't be read").into()}
fn supported()->String{crate::i18n::tr("Windows has no support for this file's format").into()}
fn digest(bytes:&[u8])->bool{let mut out=[0u8;32];unsafe{BCryptHash(BCRYPT_ALG_HANDLE(BCRYPT_SHA256_ALG_HANDLE.0),None,bytes,&mut out)}.is_ok()&&out==EXPECTED}
struct Module(HMODULE);
impl Drop for Module{fn drop(&mut self){unsafe{let _=FreeLibrary(self.0);}}}
struct Api {
    _module:Module,
    _dll:std::fs::File,
    _work:WorkDir,
    _serial:MutexGuard<'static,()>,
    destroy:unsafe extern "system" fn(),
    load:unsafe extern "system" fn(*const c_void,usize,*const c_char)->Ptr,
    close:unsafe extern "system" fn(Ptr),
    last:unsafe extern "system" fn()->u32,
    count:unsafe extern "system" fn(Ptr)->i32,
    page:unsafe extern "system" fn(Ptr,i32)->Ptr,
    close_page:unsafe extern "system" fn(Ptr),
    width:unsafe extern "system" fn(Ptr)->f32,
    height:unsafe extern "system" fn(Ptr)->f32,
    bitmap:unsafe extern "system" fn(i32,i32,i32,Ptr,i32)->Ptr,
    bitmap_drop:unsafe extern "system" fn(Ptr),
    render:unsafe extern "system" fn(Ptr,Ptr,i32,i32,i32,i32,i32,i32),
    create:unsafe extern "system" fn()->Ptr,
    import:unsafe extern "system" fn(Ptr,Ptr,*const i32,u32,i32)->i32,
    save:unsafe extern "system" fn(Ptr,*mut FileWrite,u32)->i32,
    security:unsafe extern "system" fn(Ptr)->i32,
    form:unsafe extern "system" fn(Ptr)->i32,
    signatures:unsafe extern "system" fn(Ptr)->i32,
    text_page:unsafe extern "system" fn(Ptr)->Ptr,
    text_close:unsafe extern "system" fn(Ptr),
    text_count:unsafe extern "system" fn(Ptr)->i32,
    text_get:unsafe extern "system" fn(Ptr,i32,i32,*mut u16)->i32,
}
impl Drop for Api{fn drop(&mut self){unsafe{(self.destroy)()}}}
impl Api {
    fn new()->Result<Self,String>{
        if !cfg!(target_arch="x86_64") {return Err(supported())}
        let serial=SERIAL.lock().unwrap_or_else(|e|e.into_inner());
        let work=WorkDir::new().map_err(|_|supported())?;
        let path=work.at("in").join("pdfium.dll");
        if !digest(DLL){return Err(supported())}
        std::fs::write(&path,DLL).map_err(|_|supported())?;
        // Include complete upstream and third-party licenses with the artifact.
        // Also provide a readable archive to the end user; never overwrite.
        let notice=crate::config::data_dir().join("PDFium-161.0.8218.0-licenses.zip");
        if !notice.exists(){let _=super::convert::write_new(&crate::config::data_dir(),"PDFium-161.0.8218.0-licenses","zip",NOTICES);}
        let mut file=std::fs::OpenOptions::new().read(true).share_mode(1).open(&path).map_err(|_|supported())?;
        let mut saved=Vec::new();file.read_to_end(&mut saved).map_err(|_|supported())?;
        if !digest(&saved){return Err(supported())}drop(saved);
        let module=Module(unsafe{LoadLibraryExW(&HSTRING::from(path.as_path()),None,LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR|LOAD_LIBRARY_SEARCH_SYSTEM32)}.map_err(|e|{crate::log::debug(&format!("pdfium load: {e}"));supported()})?);
        macro_rules! entry{($name:literal,$ty:ty)=>{{
            let address=unsafe{GetProcAddress(module.0,PCSTR(concat!($name,"\0").as_ptr()))}.ok_or_else(supported)?;
            unsafe{std::mem::transmute::<unsafe extern "system" fn()->isize,$ty>(address)}
        }};}
        let init=entry!("FPDF_InitLibrary",unsafe extern "system" fn());
        let destroy=entry!("FPDF_DestroyLibrary",unsafe extern "system" fn());
        let load=entry!("FPDF_LoadMemDocument64",unsafe extern "system" fn(*const c_void,usize,*const c_char)->Ptr);
        let close=entry!("FPDF_CloseDocument",unsafe extern "system" fn(Ptr));
        let last=entry!("FPDF_GetLastError",unsafe extern "system" fn()->u32);
        let count=entry!("FPDF_GetPageCount",unsafe extern "system" fn(Ptr)->i32);
        let page=entry!("FPDF_LoadPage",unsafe extern "system" fn(Ptr,i32)->Ptr);
        let close_page=entry!("FPDF_ClosePage",unsafe extern "system" fn(Ptr));
        let width=entry!("FPDF_GetPageWidthF",unsafe extern "system" fn(Ptr)->f32);
        let height=entry!("FPDF_GetPageHeightF",unsafe extern "system" fn(Ptr)->f32);
        let bitmap=entry!("FPDFBitmap_CreateEx",unsafe extern "system" fn(i32,i32,i32,Ptr,i32)->Ptr);
        let bitmap_drop=entry!("FPDFBitmap_Destroy",unsafe extern "system" fn(Ptr));
        let render=entry!("FPDF_RenderPageBitmap",unsafe extern "system" fn(Ptr,Ptr,i32,i32,i32,i32,i32,i32));
        let create=entry!("FPDF_CreateNewDocument",unsafe extern "system" fn()->Ptr);
        let import=entry!("FPDF_ImportPagesByIndex",unsafe extern "system" fn(Ptr,Ptr,*const i32,u32,i32)->i32);
        let save=entry!("FPDF_SaveAsCopy",unsafe extern "system" fn(Ptr,*mut FileWrite,u32)->i32);
        let security=entry!("FPDF_GetSecurityHandlerRevision",unsafe extern "system" fn(Ptr)->i32);
        let form=entry!("FPDF_GetFormType",unsafe extern "system" fn(Ptr)->i32);
        let signatures=entry!("FPDF_GetSignatureCount",unsafe extern "system" fn(Ptr)->i32);
        let text_page=entry!("FPDFText_LoadPage",unsafe extern "system" fn(Ptr)->Ptr);
        let text_close=entry!("FPDFText_ClosePage",unsafe extern "system" fn(Ptr));
        let text_count=entry!("FPDFText_CountChars",unsafe extern "system" fn(Ptr)->i32);
        let text_get=entry!("FPDFText_GetText",unsafe extern "system" fn(Ptr,i32,i32,*mut u16)->i32);
        unsafe{init()}
        Ok(Self{_module:module,_dll:file,_work:work,_serial:serial,destroy,load,close,last,count,page,close_page,width,height,bitmap,bitmap_drop,render,create,import,save,security,form,signatures,text_page,text_close,text_count,text_get})
    }
}
struct Doc<'a>{api:&'a Api,handle:Ptr,_bytes:Vec<u8>}
impl Drop for Doc<'_>{fn drop(&mut self){unsafe{(self.api.close)(self.handle)}}}
impl<'a> Doc<'a>{
    fn open(api:&'a Api,path:&Path,stop:&AtomicBool)->Result<Self,String>{
        if stop.load(Ordering::Acquire){return Err(String::new())}
        let mut f=std::fs::File::open(path).map_err(|_|unreadable())?;
        let mut bytes=Vec::new();
        (&mut f).take(MAX_INPUT+1).read_to_end(&mut bytes).map_err(|_|unreadable())?;
        if bytes.is_empty()||bytes.len() as u64>MAX_INPUT{return Err(unreadable())}
        let handle=unsafe{(api.load)(bytes.as_ptr().cast(),bytes.len(),std::ptr::null())};
        if handle.is_null(){return Err(if unsafe{(api.last)()}==4 {crate::i18n::tr(super::pages::LOCKED).into()}else{unreadable()})}
        Ok(Self{api,handle,_bytes:bytes})
    }
    fn count(&self)->Result<i32,String>{let n=unsafe{(self.api.count)(self.handle)};if n>0&&n<=MAX_PAGES{Ok(n)}else if n>MAX_PAGES{Err(crate::i18n::tr("This batch is too large").into())}else{Err(unreadable())}}
}
struct Owned<'a>{handle:Ptr,drop:unsafe extern "system" fn(Ptr),_api:&'a Api}
impl Drop for Owned<'_>{fn drop(&mut self){unsafe{(self.drop)(self.handle)}}}
pub fn check(path:&Path,stop:&AtomicBool)->Result<(),String>{let api=Api::new()?;let doc=Doc::open(&api,path,stop)?;doc.count().map(|_|())}
pub fn draw(path:&Path,to:To,out:&Path,stop:&AtomicBool,progress:&dyn Fn(f32))->Result<Vec<PathBuf>,String>{
    let api=Api::new()?;let doc=Doc::open(&api,path,stop)?;let n=doc.count()?;
    if n>1000{return Err(crate::i18n::tr("This batch is too large").into())}
    let wic=picture::factory().map_err(|_|supported())?;let mut files=Vec::new();let mut total=0u64;
    if !to.pdf_picture(){return Err(supported())}let format=to.picture_format();
    for i in 0..n{
        if stop.load(Ordering::Acquire){return Err(String::new())}
        let h=unsafe{(api.page)(doc.handle,i)};if h.is_null(){return Err(unreadable())}
        let page=Owned{handle:h,drop:api.close_page,_api:&api};
        let (w,h)=unsafe{((api.width)(page.handle),(api.height)(page.handle))};
        if !w.is_finite()||!h.is_finite()||w<=0.0||h<=0.0{return Err(unreadable())}
        let scale=(to.pdf_dpi()as f32/72.0f32).min(6000.0/w.max(h)).min((24_000_000.0/(w*h)).sqrt());
        let (w,h)=((w*scale).round().max(1.0) as u32,(h*scale).round().max(1.0) as u32);
        let count=(w as usize).checked_mul(h as usize).filter(|n|*n<=24_050_000).ok_or_else(unreadable)?;
        let mut pixels=vec![255u8;count*4];
        let bitmap=unsafe{(api.bitmap)(w as i32,h as i32,3,pixels.as_mut_ptr().cast(),(w*4) as i32)};
        if bitmap.is_null(){return Err(unreadable())}
        {let bitmap=Owned{handle:bitmap,drop:api.bitmap_drop,_api:&api};unsafe{(api.render)(bitmap.handle,page.handle,0,0,w as i32,h as i32,0,1)}}
        for p in pixels.chunks_exact_mut(4){p[3]=255}
        if stop.load(Ordering::Acquire){return Err(String::new())}
        let dpi=f64::from(scale)*72.0;
        let bytes=picture::encode_quality_dpi(&wic,w,h,&pixels,format,to.jpeg_quality(),Some(dpi)).map_err(|e|super::convert::cannot(k!("That picture couldn't be written"),e))?;
        total=total.saturating_add(bytes.len()as u64);if total>MAX_OUTPUT{return Err(crate::i18n::tr("This batch is too large").into())}
        let p=out.join(format!("page{i}.{}",to.ending()));std::fs::write(&p,bytes).map_err(|_|unreadable())?;files.push(p);progress((i+1) as f32/n as f32);
    }
    Ok(files)
}

const MAX_PAGES:i32=1000;
const MAX_OUTPUT:u64=256*1024*1024;
const MAX_TEXT:usize=16*1024*1024;
#[repr(C)]
struct FileWrite{version:i32,write_block:unsafe extern "C" fn(*mut FileWrite,*const c_void,u32)->i32}
#[repr(C)]
struct Sink<'a>{first:FileWrite,file:std::fs::File,stop:&'a AtomicBool,written:u64,failed:bool}
unsafe extern "C" fn write_block(this:*mut FileWrite,data:*const c_void,size:u32)->i32{
    use std::io::Write;
    if this.is_null(){return 0}
    let s=unsafe{&mut *this.cast::<Sink>()};
    if s.stop.load(Ordering::Acquire)||s.failed||s.written.saturating_add(size as u64)>MAX_OUTPUT{s.failed=true;return 0}
    if size==0{return 1}
    if data.is_null(){s.failed=true;return 0}
    let bytes=unsafe{std::slice::from_raw_parts(data.cast::<u8>(),size as usize)};
    if s.file.write_all(bytes).is_err(){s.failed=true;return 0}
    s.written+=size as u64;1
}
impl<'a> Doc<'a>{
    fn empty(api:&'a Api)->Result<Self,String>{let h=unsafe{(api.create)()};if h.is_null(){Err(unreadable())}else{Ok(Self{api,handle:h,_bytes:Vec::new()})}}
    fn unsecured(&self)->bool{unsafe{(self.api.security)(self.handle)==-1}}
    // Page-import operations cannot preserve source signatures or live forms.
    fn rewrite_ok(&self)->bool{self.unsecured()&&unsafe{(self.api.form)(self.handle)==0&&(self.api.signatures)(self.handle)==0}}
    fn import(&self,src:&Doc,indices:&[i32],at:i32)->Result<(),String>{
        if !src.rewrite_ok(){return Err(crate::i18n::tr("Protected or signed PDF cannot be rewritten").into())}
        if indices.is_empty()||indices.len()>MAX_PAGES as usize{return Err(unreadable())}
        if unsafe{(self.api.import)(self.handle,src.handle,indices.as_ptr(),indices.len()as u32,at)}==0{Err(unreadable())}else{Ok(())}
    }
    fn save(&self,path:&Path,expected:i32,stop:&AtomicBool)->Result<u64,String>{
        use std::io::Write;
        if stop.load(Ordering::Acquire){return Err(String::new())}
        let file=std::fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(|_|unreadable())?;
        let mut s=Sink{first:FileWrite{version:1,write_block},file,stop,written:0,failed:false};
        let ok=unsafe{(self.api.save)(self.handle,&mut s.first,2)}!=0;
        if stop.load(Ordering::Acquire){return Err(String::new())}
        if !ok||s.failed||s.written==0{return Err(unreadable())}
        s.file.flush().map_err(|_|unreadable())?;let written=s.written;drop(s);
        let verified=Doc::open(self.api,path,stop)?;if verified.count()?!=expected{return Err(unreadable())}
        Ok(written)
    }
    fn page_text(&self,i:i32,stop:&AtomicBool)->Result<String,String>{
        if stop.load(Ordering::Acquire){return Err(String::new())}
        if !self.unsecured(){return Err(crate::i18n::tr(super::pages::LOCKED).into())}
        let h=unsafe{(self.api.page)(self.handle,i)};if h.is_null(){return Err(unreadable())}
        let page=Owned{handle:h,drop:self.api.close_page,_api:self.api};
        let h=unsafe{(self.api.text_page)(page.handle)};if h.is_null(){return Err(unreadable())}
        let tp=Owned{handle:h,drop:self.api.text_close,_api:self.api};
        let count=unsafe{(self.api.text_count)(tp.handle)};
        if count<0||count>2_000_000{return Err(unreadable())}
        if count==0{return Ok(String::new())}
        let mut units=vec![0u16;count as usize*2+2];
        let wrote=unsafe{(self.api.text_get)(tp.handle,0,count,units.as_mut_ptr())};
        if wrote<1||wrote as usize>units.len(){return Err(unreadable())}
        units.truncate(wrote as usize);while units.last()==Some(&0){units.pop();}
        Ok(String::from_utf16_lossy(&units).replace('\0',""))
    }
    fn has_text(&self,stop:&AtomicBool)->Result<bool,String>{
        if !self.unsecured(){return Ok(false)}
        for i in 0..self.count()?{if !self.page_text(i,stop)?.trim().is_empty(){return Ok(true)}}
        Ok(false)
    }
}
/// Only advertise operations the selected files genuinely allow.
pub fn options(files:&[String],stop:&AtomicBool)->Result<(bool,bool,bool,bool),String>{
    let api=Api::new()?;let mut split=true;let mut merge=files.len()>1;let mut text=true;let mut rewrite=true;let mut pages=0i32;let mut total=0u64;
    for file in files{
        let path=Path::new(file);total=total.saturating_add(std::fs::metadata(path).map_err(|_|unreadable())?.len());
        let doc=Doc::open(&api,path,stop)?;let n=doc.count()?;pages=pages.saturating_add(n);
        rewrite &=doc.rewrite_ok();split &= doc.rewrite_ok()&&n>1;merge &=doc.rewrite_ok()&&pages<=MAX_PAGES&&total<=MAX_INPUT;
        if text{text=doc.has_text(stop).unwrap_or(false);}if stop.load(Ordering::Acquire){return Err(String::new())}
    }
    Ok((merge,split,text,rewrite))
}
pub fn rewrite_check(file:&Path,stop:&AtomicBool)->Result<(),String>{let api=Api::new()?;let doc=Doc::open(&api,file,stop)?;if doc.rewrite_ok(){Ok(())}else{Err(crate::i18n::tr("Protected or signed PDF cannot be rewritten").into())}}
pub fn merge(files:&[String],out:&Path,stop:&AtomicBool,progress:&dyn Fn(f32))->Result<Vec<(PathBuf,String)>,String>{
    if files.len()<2{return Err(unreadable())}
    let api=Api::new()?;let dest=Doc::empty(&api)?;let mut total=0i32;let mut bytes=0u64;
    for (i,file) in files.iter().enumerate(){
        if stop.load(Ordering::Acquire){return Err(String::new())}
        let path=Path::new(file);
        bytes=bytes.saturating_add(std::fs::metadata(path).map_err(|_|unreadable())?.len());
        if bytes>MAX_INPUT{return Err(crate::i18n::tr("This batch is too large").into())}
        let doc=Doc::open(&api,path,stop)?;let n=doc.count()?;
        if total+n>MAX_PAGES{return Err(crate::i18n::tr("This batch is too large").into())}
        let indices:Vec<i32>=(0..n).collect();dest.import(&doc,&indices,total)?;total+=n;
        progress(0.9*(i+1) as f32/files.len() as f32);
    }
    if dest.count()?!=total{return Err(unreadable())}
    let path=out.join("merged.pdf");dest.save(&path,total,stop)?;progress(1.0);
    Ok(vec![(path,String::new())])
}
pub fn split(file:&Path,out:&Path,stop:&AtomicBool,progress:&dyn Fn(f32))->Result<Vec<(PathBuf,String)>,String>{
    let api=Api::new()?;let doc=Doc::open(&api,file,stop)?;let n=doc.count()?;
    if !doc.rewrite_ok(){return Err(crate::i18n::tr("Protected or signed PDF cannot be rewritten").into())}
    if n<2{return Err(unreadable())}
    let mut total=0u64;let mut made=Vec::new();
    for i in 0..n{
        if stop.load(Ordering::Acquire){return Err(String::new())}
        let dest=Doc::empty(&api)?;dest.import(&doc,&[i],0)?;
        let p=out.join(format!("page-{:04}.pdf",i+1));total=total.saturating_add(dest.save(&p,1,stop)?);
        if total>MAX_OUTPUT{return Err(crate::i18n::tr("This batch is too large").into())}
        made.push((p,String::new()));progress((i+1) as f32/n as f32);
    }
    Ok(made)
}
pub fn text(file:&Path,out:&Path,stop:&AtomicBool,progress:&dyn Fn(f32))->Result<Vec<(PathBuf,String)>,String>{
    let api=Api::new()?;let doc=Doc::open(&api,file,stop)?;let n=doc.count()?;let mut result=String::new();
    for i in 0..n{
        let page=doc.page_text(i,stop)?;
        if !page.trim().is_empty(){if !result.is_empty(){result.push_str("\n\n")}result.push_str(page.trim_end());}
        if result.len()>MAX_TEXT{return Err(crate::i18n::tr("This batch is too large").into())}
        progress((i+1) as f32/n as f32);
    }
    if result.trim().is_empty(){return Err(crate::i18n::tr("No embedded text found").into())}
    if stop.load(Ordering::Acquire){return Err(String::new())}
    let path=out.join("text.txt");std::fs::write(&path,result).map_err(|_|unreadable())?;Ok(vec![(path,String::new())])
}
