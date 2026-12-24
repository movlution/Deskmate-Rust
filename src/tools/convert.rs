//! Files into other formats, next to the originals, which stay as they are.

use std::fs::OpenOptions;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
use windows::core::HSTRING;

use super::documents::{self, Engine, WorkDir};
use super::office::Made;
use super::pdf::{self, Page};
use super::{News, image_codecs, media, pages};
use crate::events::{AppEvent, EventSender};
use crate::log;
use crate::render::picture;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Picture,
    Sound,
    Video,
    Document,
    Pdf,
    Sheet,
    Slides,
}

impl Kind {
    /// Converted by Office, or from a PDF.
    pub fn is_document(self) -> bool {
        !matches!(self, Kind::Picture | Kind::Sound | Kind::Video)
    }
}

pub const SOUND: [&str; 9] = ["mp3", "m4a", "wav", "flac", "wma", "aac", "ogg", "opus", "amr"];
pub const VIDEO: [&str; 10] = ["mp4", "mov", "mkv", "avi", "wmv", "webm", "m4v", "3gp", "mts", "mpg"];

pub const DOCUMENT: [&str; 7] = ["docx", "doc", "docm", "dotx", "rtf", "odt", "txt"];
pub const SHEET: [&str; 6] = ["xlsx", "xls", "xlsm", "xlsb", "ods", "csv"];
pub const SLIDES: [&str; 6] = ["pptx", "ppt", "pptm", "ppsx", "pps", "odp"];

/// Every ending that can be converted.
pub fn endings() -> impl Iterator<Item = &'static str> {
    let of = |l: &'static [&'static str]| l.iter().copied();
    of(&picture::ENDINGS).chain(of(&SOUND)).chain(of(&VIDEO)).chain(of(&DOCUMENT)).chain(of(&SHEET)).chain(of(&SLIDES)).chain(["pdf"])
}

/// What a file can be made into.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum To {
    Png,
    Jpg,
    Pdf,
    Bmp,
    Tiff,
    Webp,
    Ico,
    JpgQ75,
    JpgQ50,
    Jpg1080,
    Png1080,
    Webp1080,
    PdfCompact,
    PdfMerge,
    PdfSplit,
    PdfText,
    PdfJpg150,
    PdfPng300,
    Mp4,
    /// A smaller film: 720 lines.
    Mp4Small,
    Mp4HD,
    Mp4Tiny,
    Mp4LowRate,
    Mp3,
    Mp3Small,
    Mp3High,
    M4a,
    M4aSmall,
    Wav,
    Flac,
    Docx,
    Rtf,
    Txt,
    Xlsx,
    /// A file for each sheet.
    Csv,
    Pptx,
}

impl To {
    pub fn label(self) -> &'static str {
        match self {
            To::Png => "PNG",
            To::Jpg => "JPG",
            To::Pdf => "PDF",
            To::Bmp => "BMP",
            To::Tiff => "TIFF",
            To::Webp => "WebP",
            To::Ico => "ICO",
            To::JpgQ75 => "JPG 75%",
            To::JpgQ50 => "JPG 50%",
            To::Jpg1080 => "JPG 1080px",
            To::Png1080 => "PNG 1080px",
            To::Webp1080 => "WebP 1080px",
            To::PdfCompact => "PDF 1920px",
            To::PdfMerge => crate::i18n::tr("Merge PDFs"),
            To::PdfSplit => crate::i18n::tr("Split PDF"),
            To::PdfText => crate::i18n::tr("Text (no OCR)"),
            To::PdfJpg150 => "JPG 150dpi",
            To::PdfPng300 => "PNG 300dpi",
            To::Mp4 => "MP4",
            To::Mp4Small => "MP4 720p",
            To::Mp4HD => "MP4 1080p",
            To::Mp4Tiny => "MP4 480p",
            To::Mp4LowRate => crate::i18n::tr("MP4 Low bitrate"),
            To::Mp3 => "MP3",
            To::Mp3Small => "MP3 128k",
            To::Mp3High => "MP3 320k",
            To::M4a => "M4A",
            To::M4aSmall => "M4A 128k",
            To::Wav => "WAV",
            To::Flac => "FLAC",
            To::Docx => "Word",
            To::Rtf => "RTF",
            To::Txt => crate::i18n::tr("Text"),
            To::Xlsx => "Excel",
            To::Csv => "CSV",
            To::Pptx => "PowerPoint",
        }
    }

    pub fn ending(self) -> &'static str {
        match self {
            To::Png | To::Png1080 | To::PdfPng300 => "png",
            To::Jpg | To::JpgQ75 | To::JpgQ50 | To::Jpg1080 | To::PdfJpg150 => "jpg",
            To::Pdf | To::PdfCompact | To::PdfMerge | To::PdfSplit => "pdf",
            To::Bmp => "bmp",
            To::Tiff => "tiff",
            To::Webp | To::Webp1080 => "webp",
            To::Ico => "ico",
            To::Mp4 | To::Mp4Small | To::Mp4HD | To::Mp4Tiny | To::Mp4LowRate => "mp4",
            To::Mp3 | To::Mp3Small | To::Mp3High => "mp3",
            To::M4a | To::M4aSmall => "m4a",
            To::Wav => "wav",
            To::Flac => "flac",
            To::Docx => "docx",
            To::Rtf => "rtf",
            To::Txt | To::PdfText => "txt",
            To::Xlsx => "xlsx",
            To::Csv => "csv",
            To::Pptx => "pptx",
        }
    }
    pub fn is_preset(self)->bool{matches!(self,Self::JpgQ75|Self::JpgQ50|Self::Jpg1080|Self::Png1080|Self::Webp1080|Self::PdfCompact|Self::PdfMerge|Self::PdfSplit|Self::PdfText|Self::PdfJpg150|Self::PdfPng300|Self::Mp4Small|Self::Mp4HD|Self::Mp4Tiny|Self::Mp4LowRate|Self::Mp3Small|Self::Mp3High|Self::M4aSmall)}
    pub fn advanced(self)->bool{self.is_preset()&&self!=Self::Mp4Small}
    pub fn suffix(self)->Option<&'static str>{match self{Self::JpgQ75=>Some("q75"),Self::JpgQ50=>Some("q50"),Self::Jpg1080|Self::Png1080|Self::Webp1080=>Some("1080px"),Self::PdfCompact=>Some("1920px"),Self::PdfJpg150=>Some("150dpi"),Self::PdfPng300=>Some("300dpi"),Self::Mp4Small=>Some("720p"),Self::Mp4HD=>Some("1080p"),Self::Mp4Tiny=>Some("480p"),Self::Mp4LowRate=>Some("low-bitrate"),Self::Mp3Small|Self::M4aSmall=>Some("128k"),Self::Mp3High=>Some("320k"),_=>None}}
    pub fn video(self)->bool{matches!(self,Self::Mp4|Self::Mp4Small|Self::Mp4HD|Self::Mp4Tiny|Self::Mp4LowRate)}
    pub fn image_pdf(self)->bool{matches!(self,Self::Pdf|Self::PdfCompact)}
    pub fn pdf_picture(self)->bool{matches!(self,Self::Jpg|Self::Png|Self::Bmp|Self::PdfJpg150|Self::PdfPng300)}
    pub fn pdf_dpi(self)->u32{match self{Self::PdfJpg150=>150,Self::PdfPng300=>300,_=>200}}
    pub fn jpeg_quality(self)->f32{match self{Self::JpgQ75=>0.75,Self::JpgQ50=>0.50,Self::PdfCompact=>0.70,_=>0.92}}
    pub fn image_max(self)->u32{match self{Self::Jpg1080|Self::Png1080|Self::Webp1080=>1080,Self::PdfCompact=>1920,_=>u32::MAX}}
    pub fn picture_format(self)->picture::Format{match self{Self::Jpg|Self::JpgQ75|Self::JpgQ50|Self::Jpg1080|Self::Pdf|Self::PdfCompact|Self::PdfJpg150=>picture::Format::Jpeg,Self::Tiff=>picture::Format::Tiff,Self::Bmp=>picture::Format::Bmp,_=>picture::Format::Png}}
}

pub fn ending_of(path: &str) -> String {
    Path::new(path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

pub fn kind_of(path: &str) -> Option<Kind> {
    let e = ending_of(path);
    let e = e.as_str();
    let kinds: [(&[&str], Kind); 7] = [
        (&picture::ENDINGS, Kind::Picture),
        (&SOUND, Kind::Sound),
        (&VIDEO, Kind::Video),
        (&DOCUMENT, Kind::Document),
        (&["pdf"], Kind::Pdf),
        (&SHEET, Kind::Sheet),
        (&SLIDES, Kind::Slides),
    ];
    kinds.into_iter().find(|(all, _)| all.contains(&e)).map(|(_, k)| k)
}

/// A batch must be homogeneous. Never silently discard a selected file.
pub fn together(files: &[String]) -> Option<(Kind, Vec<String>)> {
    let kind = kind_of(files.first()?)?;
    (files.iter().all(|f| kind_of(f) == Some(kind))).then(|| (kind, files.to_vec()))
}

/// What to offer for `files`, with what is on this PC: not the format they
/// already have.
pub fn offers(kind: Kind, files: &[String], engine: Option<Engine>) -> Vec<To> {
    let mut all = formats(kind, engine).to_vec();
    if native_text(kind, files, To::Rtf) && !all.contains(&To::Rtf) { all.push(To::Rtf); }
    let same = |to: To, file: &str| !to.is_preset() && match ending_of(file).as_str() {
        "jpeg" | "jfif" => to == To::Jpg,
        "tif" => to == To::Tiff,
        e => e == to.ending(),
    };
    all.iter().copied().filter(|to| (*to!=To::PdfMerge||files.len()>1)&&!(kind==Kind::Pdf&&*to==To::Txt)&&!files.iter().all(|f| same(*to, f))).collect()
}

fn native_text(kind: Kind, files: &[String], to: To) -> bool {
    kind == Kind::Document && to == To::Rtf && !files.is_empty() && files.iter().all(|f| ending_of(f) == "txt")
}

/// Plain Unicode text to valid RTF, without Office or any third-party engine.
/// BOM-marked UTF-16 and UTF-8 are unambiguous; do not guess an ANSI code page.
fn plain_text(file: &Path) -> Result<String, String> {
    let bad = || crate::i18n::tr("That file can't be read").to_string();
    if std::fs::metadata(file).map_err(|_| bad())?.len() > 4 * 1024 * 1024 { return Err(crate::i18n::tr("This batch is too large").into()); }
    let b = std::fs::read(file).map_err(|_| bad())?;
    let text = if b.starts_with(&[255,254]) || b.starts_with(&[254,255]) {
        if (b.len()-2) % 2 != 0 { return Err(bad()); }
        let big = b[0] == 254;
        let words: Vec<u16> = b[2..].chunks_exact(2).map(|x| if big { u16::from_be_bytes([x[0],x[1]]) } else { u16::from_le_bytes([x[0],x[1]]) }).collect();
        String::from_utf16(&words).map_err(|_| bad())
    } else { String::from_utf8(b.strip_prefix(&[239,187,191]).unwrap_or(&b).to_vec()).map_err(|_| bad()) }?;
    if text.contains('\0') { return Err(bad()); }
    Ok(text)
}

fn text_rtf(text: &str) -> Vec<u8> {
    use std::fmt::Write as _;
    let mut out = String::from(r"{\rtf1\ansi\ansicpg1252\uc1\deff0{\fonttbl{\f0 Segoe UI;}}\f0\fs22 ");
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    for c in normalized.chars() {
        match c {
            '\\' | '{' | '}' => { out.push('\\'); out.push(c); }
            '\n' => out.push_str(r"\par "),
            '\t' => out.push_str(r"\tab "),
            c if c.is_ascii_graphic() || c == ' ' => out.push(c),
            c => for x in c.encode_utf16(&mut [0u16; 2]).iter() { let _ = write!(out, "\\u{}?", *x as i16); },
        }
    }
    out.push('}');
    out.into_bytes()
}

fn formats(kind: Kind, engine: Option<Engine>) -> &'static [To] {
    match kind {
        Kind::Picture => &[To::Png, To::Jpg, To::Webp, To::Pdf, To::Ico, To::Bmp, To::Tiff, To::JpgQ75, To::JpgQ50, To::Jpg1080,To::Png1080,To::Webp1080,To::PdfCompact],
        Kind::Sound => &[To::Mp3, To::M4a, To::Wav, To::Flac,To::Mp3Small,To::Mp3High,To::M4aSmall],
        Kind::Video => &[To::Mp4, To::Mp4Small, To::Mp3, To::M4a, To::Wav, To::Flac,To::Mp4HD,To::Mp4Tiny,To::Mp4LowRate,To::Mp3Small,To::Mp3High,To::M4aSmall],
        // PDF reflow is a separate capability of desktop Word, not a general
        // lossless conversion. LibreOffice's Draw import is not Word reflow.
        Kind::Pdf if engine == Some(Engine::Office) => &[To::Docx, To::Txt, To::Jpg, To::Png,To::PdfText, To::PdfMerge,To::PdfSplit,To::Bmp,To::PdfJpg150,To::PdfPng300],
        Kind::Pdf => &[To::Jpg, To::Png, To::PdfText,To::PdfMerge,To::PdfSplit,To::Bmp,To::PdfJpg150,To::PdfPng300],
        _ if engine.is_none() => &[],
        Kind::Document => &[To::Pdf, To::Docx, To::Txt, To::Rtf, To::Jpg, To::Png],
        Kind::Sheet => &[To::Pdf, To::Xlsx, To::Csv],
        Kind::Slides => &[To::Pdf, To::Pptx, To::Jpg, To::Png],
    }
}

/// A name in `dir` nothing has yet: "a.png", "a (2).png", …
pub fn free_name(dir: &Path, stem: &str, ending: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let first = dir.join(format!("{stem}.{ending}"));
    if !taken(&first) {
        return first;
    }
    (2..).map(|n| dir.join(format!("{stem} ({n}).{ending}"))).find(|p| !taken(p)).unwrap_or(first)
}

/// Goes on with the next free name while others take them in between.
fn until_free<T>(dir: &Path, stem: &str, ending: &str, make: impl Fn(&Path) -> io::Result<T>) -> io::Result<(PathBuf, T)> {
    const TRIES: usize = 50;
    let mut last = io::Error::from(ErrorKind::AlreadyExists);
    for _ in 0..TRIES {
        let path = free_name(dir, stem, ending, Path::exists);
        match make(&path) {
            Ok(t) => return Ok((path, t)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => last = e,
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

/// Writes `bytes` to a file that wasn't there before.
pub fn write_new(dir: &Path, stem: &str, ending: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    let (path, mut file) = until_free(dir, stem, ending, |p| OpenOptions::new().write(true).create_new(true).open(p))?;
    let wrote = file.write_all(bytes);
    drop(file);
    wrote.inspect_err(|_| { let _ = std::fs::remove_file(&path); })?;
    Ok(path)
}

/// A file being made, under a name that says so; it goes away unless it is
/// finished.
struct Unfinished(PathBuf, Option<PathBuf>);

impl Unfinished {
    fn begin(dir: &Path, name: &str) -> io::Result<Unfinished> {
        write_new(dir, name, "part", &[]).map(|p| Unfinished(p, None))
    }

    /// Native multimedia APIs see the true output extension, but the file
    /// is not published until the encoder has completed and it was checked.
    fn typed(dir: &Path, stem: &str, ending: &str) -> io::Result<Self> {
        let folder = new_folder(dir, &format!("{stem}.part"))?;
        match write_new(&folder, "output", ending, &[]) {
            Ok(p) => Ok(Self(p, Some(folder))),
            Err(e) => { let _ = std::fs::remove_dir(&folder); Err(e) }
        }
    }

    /// Gives it its name; a file that has it already stays as it is.
    fn finish(self, dir: &Path, stem: &str, ending: &str) -> io::Result<PathBuf> {
        if std::fs::metadata(&self.0)?.len() == 0 {
            return Err(io::Error::from(ErrorKind::InvalidData));
        }
        let from = HSTRING::from(self.0.as_path());
        let moved = |to: &Path| unsafe { MoveFileExW(&from, &HSTRING::from(to), MOVE_FILE_FLAGS(0)) }.map_err(io::Error::from);
        until_free(dir, stem, ending, moved).map(|(path, _)| path)
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        // Finished, it is no longer under this name.
        let _ = std::fs::remove_file(&self.0);
        if let Some(folder) = &self.1 { let _ = std::fs::remove_dir(folder); }
    }
}

/// Says `what`, and notes why.
/// Logs why, in English; gives `what` (a key) in the current language.
pub fn cannot(what: &str, e: impl std::fmt::Display) -> String {
    log::debug(&format!("convert: {what}: {e}"));
    crate::i18n::tr(what).to_string()
}

const UNREADABLE: &str = k!("Windows can't read that picture");

/// The picture upright, at full size.
fn read(wic: &windows::Win32::Graphics::Imaging::IWICImagingFactory, file: &str) -> Result<(u32, u32, Vec<u8>), String> {
    read_at(wic,file,u32::MAX)
}
fn read_at(wic:&windows::Win32::Graphics::Imaging::IWICImagingFactory,file:&str,most:u32)->Result<(u32,u32,Vec<u8>),String>{
    if ending_of(file)=="webp" {return image_codecs::read_webp(wic,Path::new(file),most)}
    let source=picture::conversion_source(wic,Path::new(file))?;
    picture::pixels(wic,&source,most).map_err(|e|cannot(UNREADABLE,e))
}

/// A picture file's new bytes.
fn picture_bytes(files: &[String], to: To, stop: &AtomicBool, progress: &dyn Fn(f32)) -> Result<Vec<u8>, String> {
    let wic = picture::factory().map_err(|e| cannot(k!("Windows' picture support is missing"), e))?;
    let encode = |file: &String| -> Result<Page, String> {
        let (w,h,px)=read_at(&wic,file,to.image_max())?;
        let jpeg=image_codecs::encode(&wic,w,h,&px,to)?;
        Ok(Page { jpeg, size: (w,h) })
    };
    if !to.image_pdf() {
        return files.first().ok_or_else(|| crate::i18n::tr(UNREADABLE).to_string()).and_then(encode).map(|p| p.jpeg);
    }
    let mut pages = Vec::new();
    let mut total = 0usize;
    for (i, f) in files.iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            return Err(String::new());
        }
        // Which one it is matters among many.
        let named = |why: String| format!("{why}: {}", Path::new(f).file_name().unwrap_or_default().to_string_lossy());
        let page = encode(f).map_err(|e| if files.len() > 1 { named(e) } else { e })?;
        total = total.saturating_add(page.jpeg.len());
        if total > 96 * 1024 * 1024 { return Err(crate::i18n::tr("This batch is too large").into()); }
        pages.push(page);
        progress((i + 1) as f32 / files.len() as f32);
    }
    Ok(pdf::write(&pages))
}

const NO_ROOM: &str = k!("That folder can't be written to");

/// A name Windows takes: sheets may be called things files may not.
fn cleaned(name: &str) -> String {
    let ok = |c: char| !c.is_control() && !"<>:\"/\\|?*".contains(c);
    let name: String = name.chars().map(|c| if ok(c) { c } else { '_' }).collect();
    name.trim().trim_end_matches('.').to_string()
}

/// A folder called `name` that wasn't there before.
fn new_folder(dir: &Path, name: &str) -> io::Result<PathBuf> {
    free_folder(dir, name, |p| std::fs::create_dir(p))
}

/// Does `make` with the first free name for a folder: "a", "a (2)", …
fn free_folder(dir: &Path, name: &str, make: impl Fn(&Path) -> io::Result<()>) -> io::Result<PathBuf> {
    let names = std::iter::once(name.to_string()).chain((2..).map(|n| format!("{name} ({n})")));
    for path in names.map(|n| dir.join(n)).take(1000) {
        match make(&path) {
            // (Moving onto a folder is "access denied".)
            Err(_) if path.exists() => {}
            done => return done.map(|()| path),
        }
    }
    Err(io::Error::from(ErrorKind::AlreadyExists))
}

/// Puts what was made next to the original: one file, or a folder of them
/// ("report 01.png", "prices - May.csv").
fn place(made: &[Made], dir: &Path, stem: &str, ending: &str, stop: &AtomicBool) -> io::Result<PathBuf> {
    if let [(one, _)] = made {
        let part = Unfinished::begin(dir, &format!("{stem}.{ending}"))?;
        std::fs::copy(one, &part.0)?;
        if stop.load(Ordering::Relaxed) { return Err(io::Error::from(ErrorKind::Interrupted)); }
        return part.finish(dir, stem, ending);
    }
    // Under a name that says it isn't finished, until it is.
    let folder = new_folder(dir, &format!("{stem}.part"))?;
    let digits = made.len().to_string().len();
    let fill = || {
        for (i, (file, name)) in made.iter().enumerate() {
            if stop.load(Ordering::Relaxed) {
                return Err(io::Error::from(ErrorKind::Interrupted));
            }
            let own = if name.is_empty() { format!("{stem} {:0digits$}", i + 1) } else { format!("{stem} - {}", cleaned(name)) };
            std::fs::copy(file, free_name(&folder, &own, ending, Path::exists))?;
        }
        if stop.load(Ordering::Relaxed) { return Err(io::Error::from(ErrorKind::Interrupted)); }
        let from = HSTRING::from(folder.as_path());
        free_folder(dir, stem, |to| unsafe { MoveFileExW(&from, &HSTRING::from(to), MOVE_FILE_FLAGS(0)) }.map_err(io::Error::from))
    };
    fill().inspect_err(|_| {
        let _ = std::fs::remove_dir_all(&folder);
    })
}

/// One new file from `files` (several pictures become one PDF).
fn make(files: &[String], kind: Kind, to: To, stop: &AtomicBool, progress: &(dyn Fn(f32) + Sync)) -> Result<String, String> {
    let first = Path::new(&files[0]);
    let (dir, stem) = first.parent().zip(first.file_stem()).ok_or(crate::i18n::tr("That file has no name"))?;
    let raw_stem=stem.to_string_lossy();
    let named=to.suffix().map(|suffix|format!("{raw_stem} - {suffix}"));
    let stem=named.as_deref().unwrap_or(&raw_stem);
    if native_text(kind, files, to) {
        let content = text_rtf(&plain_text(first)?);
        let part = Unfinished::typed(dir, &stem, to.ending()).map_err(|e| cannot(NO_ROOM, e))?;
        std::fs::write(&part.0, content).map_err(|e| cannot(NO_ROOM, e))?;
        if stop.load(Ordering::Acquire) { return Err(String::new()); }
        return part.finish(dir, &stem, to.ending()).map(|p| p.to_string_lossy().into_owned()).map_err(|e| cannot(NO_ROOM, e));
    }
    if kind==Kind::Pdf && matches!(to,To::PdfMerge|To::PdfSplit|To::PdfText){
        let work=WorkDir::new().map_err(|e|cannot(k!("There is no room to work in"),e))?;
        let made=match to {
            To::PdfMerge=>super::pdfium::merge(files,&work.at("out"),stop,progress)?,
            To::PdfSplit=>super::pdfium::split(first,&work.at("out"),stop,progress)?,
            To::PdfText=>super::pdfium::text(first,&work.at("out"),stop,progress)?,
            _=>unreachable!()
        };
        if made.is_empty()||stop.load(Ordering::Acquire){return Err(String::new())}
        let named=match to{To::PdfMerge=>format!("{stem} - merged"),To::PdfSplit=>format!("{stem} - pages"),_=>stem.to_string()};
        return place(&made,dir,&named,to.ending(),stop).map(|p|p.to_string_lossy().into_owned()).map_err(|e|if e.kind()==ErrorKind::Interrupted{String::new()}else{cannot(NO_ROOM,e)});
    }
    if kind==Kind::Pdf&&matches!(to,To::Docx|To::Txt){super::pdfium::rewrite_check(first,stop)?;}
    if kind.is_document() {
        let work = WorkDir::new().map_err(|e| cannot(k!("There is no room to work in"), e))?;
        let made = documents::make(first, kind, to, &work, stop, progress)?;
        if stop.load(Ordering::Relaxed) || made.is_empty() {
            return Err(if made.is_empty() { crate::i18n::tr("Nothing came out of that file").into() } else { String::new() });
        }
        let placed = place(&made, dir, &stem, to.ending(), stop).map(|p| p.to_string_lossy().into_owned());
        return placed.map_err(|e| if e.kind() == ErrorKind::Interrupted { String::new() } else { cannot(NO_ROOM, e) });
    }
    let part = Unfinished::typed(dir, &stem, to.ending()).map_err(|e| cannot(NO_ROOM, e))?;
    match kind {
        Kind::Picture => {
            std::fs::write(&part.0, picture_bytes(files, to, stop, progress)?).map_err(|e| cannot(NO_ROOM, e))?;
            if to.image_pdf() { pages::check_with_stop(&part.0,stop)?; }
            else {
                let wic=picture::factory().map_err(|e|cannot(UNREADABLE,e))?;
                if matches!(to,To::Webp|To::Webp1080){image_codecs::read_webp(&wic,&part.0,32)?;}
                else {let _=picture::conversion_source(&wic,&part.0)?;}
            }
        }
        _ => media::convert(first, &part.0, to, stop, progress)?,
    }
    if stop.load(Ordering::Acquire) { return Err(String::new()); }
    let done = part.finish(dir, &stem, to.ending()).map_err(|e| cannot(NO_ROOM, e))?;
    Ok(done.to_string_lossy().into_owned())
}

/// How a job went.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    pub made: Vec<String>,
    /// The files that couldn't be converted, and why the first one couldn't.
    pub failed: Vec<String>,
    pub why: String,
    pub stopped: bool,
}

/// Converts `files` one after another (pictures into one PDF together). One
/// that can't be converted doesn't keep the others from it.
pub fn convert(files: &[String], kind: Kind, to: To, stop: &AtomicBool, progress: &(dyn Fn(f32) + Sync)) -> Outcome {
    let mut out = Outcome::default();
    if files.is_empty() { return out; }
    if (!native_text(kind, files, to) && !formats(kind, documents::engine(kind)).contains(&to)) || files.iter().any(|f| kind_of(f) != Some(kind)) {
        out.failed = files.to_vec();
        out.why = crate::i18n::tr("This file can't be made into that format").into();
        return out;
    }
    let jobs: Vec<&[String]> = if (to.image_pdf() && kind == Kind::Picture)|| (to==To::PdfMerge&&kind==Kind::Pdf) { vec![files] } else { files.chunks(1).collect() };
    for (i, job) in jobs.iter().enumerate() {
        let part = |p: f32| progress((i as f32 + p) / jobs.len() as f32);
        let done = if stop.load(Ordering::Relaxed) { Err(String::new()) } else { make(job, kind, to, stop, &part) };
        match done {
            Ok(file) => out.made.push(file),
            // Stopped.
            Err(why) if why.is_empty() || stop.load(Ordering::Acquire) => {
                out.stopped = true;
                break;
            }
            Err(why) => {
                if out.failed.is_empty() {
                    out.why = why;
                }
                out.failed.extend(job.iter().cloned());
            }
        }
        part(1.0);
    }
    out
}

/// Results of examining the selected local files on a background worker.
#[derive(Clone, Debug, Default)]
pub struct Capability {
    pub choices: Vec<To>,
    pub engine: Option<Engine>,
    pub why: Option<String>,
}

pub(super) fn inspect(files: &[String], kind: Kind, stop: &AtomicBool) -> Capability {
    let engine = documents::engine(kind);
    let mut choices = offers(kind, files, engine);
    let failure = |why: String| Capability { choices: vec![], engine, why: Some(why) };
    if files.is_empty() || files.iter().any(|f| kind_of(f) != Some(kind)) {
        return failure(crate::i18n::tr("Choose files of the same type").into());
    }
    let refused = |f: &str, why: String| failure(format!("{why}: {}", Path::new(f).file_name().unwrap_or_default().to_string_lossy()));
    for f in files {
        if stop.load(Ordering::Acquire) { return Capability::default(); }
        if !std::fs::metadata(f).is_ok_and(|m| m.is_file() && m.len() > 0) {
            return refused(f, crate::i18n::tr("That file can't be read").into());
        }
    }
    match kind {
        Kind::Picture => {
            let Ok(wic) = picture::factory() else { return failure(crate::i18n::tr("Windows' picture support is missing").into()); };
            for f in files {
                if stop.load(Ordering::Acquire) { return Capability::default(); }
                if let Err(why) = read(&wic, f) { return refused(f, why); }
            }
            choices.retain(|to|image_codecs::encode(&wic,1,1,&[0,0,0,255],*to).is_ok());
        }
        Kind::Pdf => {
            for f in files {
                if stop.load(Ordering::Acquire){return Capability::default()}
                if let Err(why)=pages::check_with_stop(Path::new(f),stop){return refused(f,why)}
            }
            let (merge,split,text,rewrite)=super::pdfium::options(files,stop).unwrap_or((false,false,false,false));
            choices.retain(|to|match to{To::PdfMerge=>merge,To::PdfSplit=>split,To::PdfText=>text,To::Docx|To::Txt=>rewrite,_=>true});
        },
        Kind::Sound | Kind::Video => {
            let Ok(work) = WorkDir::new() else { return failure(crate::i18n::tr("There is no room to work in").into()); };
            // Never create trial output beside the user's source.
            for f in files {
                let mut valid = Vec::new();
                for to in choices {
                    if stop.load(Ordering::Acquire) { return Capability::default(); }
                    let Ok(part) = Unfinished::typed(&work.at("out"), "probe", to.ending()) else { return failure(crate::i18n::tr("There is no room to work in").into()); };
                    if media::supports(Path::new(f), &part.0, to, stop) { valid.push(to); }
                }
                choices = valid;
                if choices.is_empty() { return refused(f, crate::i18n::tr("No compatible output format").into()); }
            }
        }
        Kind::Document | Kind::Sheet | Kind::Slides => {
            if engine.is_some() { for f in files { if let Err(why)=documents::validate_source(Path::new(f)){ return refused(f,why); } } }
            if !native_text(kind, files, To::Rtf) { return Capability { choices, engine, why: None }; }
            if let Some((f, why)) = files.iter().find_map(|f| plain_text(Path::new(f)).err().map(|why| (f, why))) {
                choices.retain(|t| *t != To::Rtf);
                if choices.is_empty() { return refused(f, why); }
            }
        }
    }
    Capability { choices, engine, why: None }
}

/// Start a single probe on a COM MTA, preserving a generation so an obsolete
/// completion can never re-enable actions for another selection.
pub fn probe(job: u64, files: Vec<String>, kind: Kind, tx: EventSender) -> Arc<AtomicBool> {
    static PROBING: AtomicBool = AtomicBool::new(false);
    let stop = Arc::new(AtomicBool::new(false));
    if PROBING.swap(true, Ordering::AcqRel) {
        tx.send(AppEvent::Tool(News::Inspected { job, capability: Capability { why: Some(crate::i18n::tr("Wait for this one first").into()), ..Capability::default() } }));
        return stop;
    }
    let flag = stop.clone();
    let fallback = tx.clone();
    let launched = std::thread::Builder::new().name("convert-probe".into()).spawn(move || {
        unsafe { let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED); }
        let capability = inspect(&files, kind, &flag);
        PROBING.store(false, Ordering::Release);
        tx.send(AppEvent::Tool(News::Inspected { job, capability }));
    });
    if launched.is_err() {
        PROBING.store(false, Ordering::Release);
        fallback.send(AppEvent::Tool(News::Inspected { job, capability: Capability { why: Some(crate::i18n::tr("This file couldn't be converted").into()), ..Capability::default() } }));
    }
    stop
}

/// The job going on, to stop it when the app ends.
static RUNNING: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

fn running() -> std::sync::MutexGuard<'static, Option<Arc<AtomicBool>>> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

/// An installer may wait for a conversion; unlike end(), this must never cancel one.
pub(crate) fn setup_busy() -> bool { setup_has_job(&RUNNING) }
fn setup_has_job<T>(jobs: &Mutex<Option<T>>) -> bool {
    jobs.try_lock().map_or(true, |slot| slot.is_some())
}

#[cfg(test)]
#[test]
fn setup_observes_converter_without_cancelling_or_waiting_for_lock() {
    let jobs = Mutex::new(None);
    assert!(!setup_has_job(&jobs));
    let stop = Arc::new(AtomicBool::new(false));
    let mut held = jobs.lock().unwrap();
    assert!(setup_has_job(&jobs)); // updating state, never block the window
    *held = Some(stop.clone()); drop(held);
    assert!(setup_has_job(&jobs)); assert!(!stop.load(Ordering::Acquire));
    *jobs.lock().unwrap() = None;
    assert!(!setup_has_job(&jobs));
}

/// Stops what is running and waits (not for long) until its unfinished file
/// is gone.
pub fn end() {
    const WAIT: Duration = Duration::from_secs(3);
    let since = Instant::now();
    if let Some(stop) = running().as_ref() {
        stop.store(true, Ordering::Relaxed);
    }
    while running().is_some() && since.elapsed() < WAIT {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Runs a job in the background, telling `tx` how it goes. The flag stops it.
pub fn start(job: u64, files: Vec<String>, kind: Kind, to: To, tx: EventSender) -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    {
        let mut slot = running();
        if slot.is_some() {
            tx.send(AppEvent::Tool(News::Converted { job, outcome: Outcome { failed: files, why: crate::i18n::tr("Wait for this one first").into(), ..Default::default() } }));
            return stop;
        }
        *slot = Some(stop.clone());
    }
    let fallback = tx.clone();
    let failed = files.clone();
    let launched = std::thread::Builder::new().name("convert".into()).spawn(move || {
        unsafe { let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED); }
        let tell = std::sync::Mutex::new((tx.clone(), 0.0f32));
        let progress = |part: f32| {
            // A hundred steps are plenty.
            if let Ok(mut t) = tell.lock() {
                if part - t.1 >= 0.01 {
                    t.1 = part;
                    t.0.send(AppEvent::Tool(News::Progress { job, part }));
                }
            }
        };
        let outcome = convert(&files, kind, to, &flag, &progress);
        *running() = None;
        tx.send(AppEvent::Tool(News::Converted { job, outcome }));
    });
    if launched.is_err() {
        *running() = None;
        fallback.send(AppEvent::Tool(News::Converted { job, outcome: Outcome { failed, why: crate::i18n::tr("This file couldn't be converted").into(), ..Default::default() } }));
    }
    stop
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn files_are_told_apart_by_their_endings() {
        assert_eq!(kind_of("D:\\a.JPG"), Some(Kind::Picture));
        assert_eq!(kind_of("D:\\a.flac"), Some(Kind::Sound));
        assert_eq!(kind_of("D:\\a.mkv"), Some(Kind::Video));
        assert_eq!(kind_of("D:\\a.DOCX"), Some(Kind::Document));
        assert_eq!(kind_of("D:\\a.pdf"), Some(Kind::Pdf));
        assert_eq!(kind_of("D:\\a.csv"), Some(Kind::Sheet));
        assert_eq!(kind_of("D:\\a.ppt"), Some(Kind::Slides));
        assert_eq!(kind_of("D:\\a.exe"), None);
        assert!(endings().all(|e| kind_of(&format!("a.{e}")).is_some()));
        assert_eq!(kind_of("D:\\folder"), None);
    }

    #[test]
    fn a_mixed_lot_is_rejected_without_silently_dropping_anything() {
        assert!(together(&s(&["x.zip", "a.png", "b.mp3", "c.jpg"])).is_none());
        assert!(together(&s(&["a.png", "b.mp3"])).is_none());
        assert_eq!(together(&s(&["a.png", "c.jpg"])), Some((Kind::Picture, s(&["a.png", "c.jpg"]))));
        assert!(together(&s(&["x.zip"])).is_none());
    }

    #[test]
    fn the_format_it_already_has_is_not_offered() {
        let offers = |k, f: &[&str]| offers(k, &s(f), Some(Engine::Office));
        assert!(!offers(Kind::Picture, &["a.jpeg"]).contains(&To::Jpg));
        assert!(offers(Kind::Picture, &["a.jpeg", "b.png"]).contains(&To::Jpg));
        assert_eq!(offers(Kind::Document, &["a.docx"]), [To::Pdf, To::Txt, To::Rtf, To::Jpg, To::Png]);
        assert!(offers(Kind::Document, &["a.doc"]).contains(&To::Docx));
        let film = offers(Kind::Video, &["a.mp4"]);
        assert!(!film.contains(&To::Mp4) && film.contains(&To::Mp4Small) && film.contains(&To::Mp3));
    }

    #[test]
    fn without_an_office_only_what_windows_can_do_is_offered() {
        assert!(offers(Kind::Pdf, &s(&["a.pdf"]), None).contains(&To::PdfText));
        assert!(!offers(Kind::Pdf,&s(&["a.pdf"]),None).contains(&To::PdfMerge));
        assert!(offers(Kind::Pdf,&s(&["a.pdf","b.pdf"]),None).contains(&To::PdfMerge));
        assert!(offers(Kind::Document, &s(&["a.docx"]), None).is_empty());
        assert_eq!(offers(Kind::Document, &s(&["a.txt"]), None), [To::Rtf]);
        assert!(!offers(Kind::Picture, &s(&["a.webp"]), None).is_empty());
        assert!(!offers(Kind::Pdf, &s(&["a.pdf"]), Some(Engine::Libre)).contains(&To::Docx));
    }

    #[test]
    fn popular_image_presets_have_real_dimensions_quality_and_alpha() {
        unsafe{let _=windows::Win32::System::Com::CoInitializeEx(None,windows::Win32::System::Com::COINIT_MULTITHREADED);}
        let dir=std::env::temp_dir().join(format!("np-advanced-image-{}",std::process::id()));std::fs::create_dir(&dir).unwrap();
        let wic=picture::factory().unwrap();let input=dir.join("source.png");let (w,h)=(1200u32,600u32);
        let mut px=Vec::with_capacity((w*h*4)as usize);let mut v=9u32;
        for _ in 0..w*h{v=v.wrapping_mul(1664525).wrapping_add(1013904223);px.extend_from_slice(&[(v>>16)as u8,(v>>8)as u8,v as u8,255]);}
        std::fs::write(&input,picture::encode(&wic,w,h,&px,picture::Format::Png).unwrap()).unwrap();let original=std::fs::read(&input).unwrap();
        let files=vec![input.to_string_lossy().into_owned()];let go=AtomicBool::new(false);
        let cap=inspect(&files,Kind::Picture,&go);for to in [To::JpgQ75,To::JpgQ50,To::Jpg1080,To::Png1080,To::Webp,To::Webp1080,To::Ico,To::PdfCompact]{assert!(cap.choices.contains(&to),"{to:?}");}
        let result=|to|{let o=convert(&files,Kind::Picture,to,&go,&|_|{});assert_eq!(o.made.len(),1,"{to:?}: {}",o.why);PathBuf::from(&o.made[0])};
        let high=result(To::JpgQ75);let low=result(To::JpgQ50);assert!(std::fs::metadata(low).unwrap().len()<std::fs::metadata(high).unwrap().len());
        for to in [To::Jpg1080,To::Png1080,To::Webp1080]{let p=result(to);let (x,y,_)=read(&wic,&p.to_string_lossy()).unwrap();assert_eq!((x,y),(1080,540));}
        let web=result(To::Webp);let (x,y,_)=read(&wic,&web.to_string_lossy()).unwrap();assert_eq!((x,y),(w,h));
        let ico=result(To::Ico);let (x,y,pixels)=read(&wic,&ico.to_string_lossy()).unwrap();assert_eq!((x,y),(256,256));assert_eq!(pixels[3],0);assert_eq!(pixels[(128*256+128)*4+3],255);
        let pdf=result(To::PdfCompact);pages::check(&pdf).unwrap();assert_eq!(std::fs::read(input).unwrap(),original);
        let _=std::fs::remove_dir_all(dir);
    }

    fn tiny_text_pdf(texts:&[&str])->Vec<u8>{
        let mut objects=vec![b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),format!("<< /Type /Pages /Count {} /Kids [{}] >>",texts.len(),(0..texts.len()).map(|i|format!("{} 0 R",4+i*2)).collect::<Vec<_>>().join(" ")).into_bytes(),b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec()];
        for (i,text) in texts.iter().enumerate(){let text=text.replace('\\',"\\\\").replace('(',"\\(").replace(')',"\\)");let content=format!("BT /F1 20 Tf 70 700 Td ({text}) Tj ET");objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {} 0 R /Resources << /Font << /F1 3 0 R >> >> >>",5+i*2).into_bytes());objects.push(format!("<< /Length {} >>\nstream\n{content}\nendstream",content.len()).into_bytes());}
        let mut out=b"%PDF-1.4\n".to_vec();let mut offsets=Vec::new();for (i,o) in objects.iter().enumerate(){offsets.push(out.len());out.extend_from_slice(format!("{} 0 obj\n",i+1).as_bytes());out.extend(o);out.extend_from_slice(b"\nendobj\n");}let table=out.len();out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n",objects.len()+1).as_bytes());for x in offsets{out.extend_from_slice(format!("{x:010} 00000 n \n").as_bytes());}out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{table}\n%%EOF\n",objects.len()+1).as_bytes());out
    }
    #[test]
    fn advanced_pdf_merge_split_text_and_resolution_preserve_real_pages(){
        unsafe{let _=windows::Win32::System::Com::CoInitializeEx(None,windows::Win32::System::Com::COINIT_MULTITHREADED);}
        let dir=std::env::temp_dir().join(format!("np-advanced-pdf-{}",std::process::id()));std::fs::create_dir(&dir).unwrap();
        let a=dir.join("a.pdf");let b=dir.join("b.pdf");let ba=tiny_text_pdf(&["First A","Second A"]);let bb=tiny_text_pdf(&["First B","Second B"]);std::fs::write(&a,&ba).unwrap();std::fs::write(&b,&bb).unwrap();
        let go=AtomicBool::new(false);let files=vec![b.to_string_lossy().into_owned(),a.to_string_lossy().into_owned()];let cap=inspect(&files,Kind::Pdf,&go);for to in [To::PdfMerge,To::PdfSplit,To::PdfText,To::PdfJpg150,To::PdfPng300]{assert!(cap.choices.contains(&to),"{to:?}: {:?}",cap);}
        let run=|f:&[String],to|{let o=convert(f,Kind::Pdf,to,&go,&|_|{});assert_eq!(o.made.len(),1,"{to:?}: {}",o.why);o.made[0].clone()};
        let merged=run(&files,To::PdfMerge);let text=run(&[merged],To::PdfText);let s=std::fs::read_to_string(text).unwrap();assert!(s.find("First B").unwrap()<s.find("Second B").unwrap()&&s.find("Second B").unwrap()<s.find("First A").unwrap()&&s.find("First A").unwrap()<s.find("Second A").unwrap());
        let split=run(&files[1..2],To::PdfSplit);let mut parts:Vec<_>=std::fs::read_dir(split).unwrap().flatten().map(|x|x.path()).collect();parts.sort();assert_eq!(parts.len(),2);for (i,p) in parts.iter().enumerate(){let f=run(&[p.to_string_lossy().into_owned()],To::PdfText);let txt=std::fs::read_to_string(f).unwrap();assert_eq!(txt.trim(),if i==0{"First A"}else{"Second A"});}
        let one=dir.join("single.pdf");let bytes=tiny_text_pdf(&["one page"]);std::fs::write(&one,&bytes).unwrap();let one_file=vec![one.to_string_lossy().into_owned()];let c=inspect(&one_file,Kind::Pdf,&go);assert!(!c.choices.contains(&To::PdfMerge)&&!c.choices.contains(&To::PdfSplit));
        let wic=picture::factory().unwrap();for (to,expected) in [(To::PdfJpg150,(1275,1650)),(To::PdfPng300,(2550,3300))]{let f=run(&one_file,to);let x=picture::open(&wic,Path::new(&f)).unwrap();assert_eq!(picture::size(&x).unwrap(),expected);let(dx,dy)=picture::resolution(&x).unwrap();assert!((dx-to.pdf_dpi()as f64).abs()<1.0&&(dy-to.pdf_dpi()as f64).abs()<1.0,"DPI {dx},{dy}");}
        assert_eq!(std::fs::read(a).unwrap(),ba);assert_eq!(std::fs::read(b).unwrap(),bb);assert_eq!(std::fs::read(one).unwrap(),bytes);let _=std::fs::remove_dir_all(dir);
    }

    #[test]
    fn native_unicode_text_is_escaped_without_office() {
        let dir = std::env::temp_dir().join(format!("np-rtf-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let input = dir.join("n.txt");
        let original = "Café {test} \\ path\r\n日本語\t🍀";
        std::fs::write(&input, original.as_bytes()).unwrap();
        let files = vec![input.to_string_lossy().into_owned()];
        let go = AtomicBool::new(false);
        let cap = inspect(&files, Kind::Document, &go);
        assert!(cap.choices.contains(&To::Rtf));
        let result = convert(&files, Kind::Document, To::Rtf, &go, &|_| {});
        assert_eq!(result.made.len(),1,"{}",result.why);
        let out = std::fs::read_to_string(&result.made[0]).unwrap();
        assert!(out.starts_with(r"{\rtf1\ansi") && out.ends_with('}'));
        assert!(out.contains(r"Caf\u233? \{test\} \\ path\par ") && out.contains(r"\tab \u-10180?\u-8384?"));
        assert_eq!(std::fs::read(&input).unwrap(), original.as_bytes());
        let b = dir.join("utf16.txt");
        let mut utf = vec![255,254]; utf.extend(original.encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(&b,&utf).unwrap(); assert_eq!(plain_text(&b).unwrap(),original);
        let bad = dir.join("bad.txt"); std::fs::write(&bad,b"\0not text").unwrap();
        assert!(!inspect(&[bad.to_string_lossy().into_owned()],Kind::Document,&go).choices.contains(&To::Rtf));
        assert!(convert(&[],Kind::Picture,To::Pdf,&go,&|_|{}).made.is_empty());
        let rejected=convert(&files,Kind::Document,To::Mp3,&go,&|_|{});assert!(rejected.made.is_empty() && rejected.failed == files);
        let _=std::fs::remove_dir_all(dir);
    }

    #[test]
    fn several_results_get_a_folder_of_their_own() {
        let dir = std::env::temp_dir().join(format!("np-place-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("in")).unwrap();
        let go = AtomicBool::new(false);
        let made = |names: &[&str]| -> Vec<Made> {
            let file = |(i, n): (usize, &&str)| {
                let p = dir.join("in").join(format!("{i}"));
                std::fs::write(&p, [i as u8]).unwrap();
                (p, n.to_string())
            };
            names.iter().enumerate().map(file).collect()
        };
        assert_eq!(place(&made(&["Only"]), &dir, "a", "csv", &go).unwrap(), dir.join("a.csv"));
        let pages = place(&made(&[""; 10]), &dir, "a", "png", &go).unwrap();
        assert!(pages == dir.join("a") && pages.join("a 01.png").exists() && pages.join("a 10.png").exists());
        // Names files can't have, and two that end up the same.
        let sheets = place(&made(&["In|Out", "In\"Out"]), &dir, "a", "csv", &go).unwrap();
        assert_eq!(sheets, dir.join("a (2)"));
        assert!(sheets.join("a - In_Out.csv").exists() && sheets.join("a - In_Out (2).csv").exists());
        // Stopped: no half-filled folder stays.
        go.store(true, Ordering::Relaxed);
        assert!(place(&made(&["", ""]), &dir, "b", "png", &go).is_err());
        assert!(std::fs::read_dir(&dir).unwrap().flatten().all(|f| !f.file_name().to_string_lossy().starts_with('b')));
        assert!(std::fs::read_dir(&dir).unwrap().flatten().all(|f| !f.file_name().to_string_lossy().contains(".part")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nothing_is_ever_written_over() {
        let d = Path::new("D:\\x");
        assert_eq!(free_name(d, "a", "png", |_| false), d.join("a.png"));
        let taken = [d.join("a.png"), d.join("a (2).png")];
        assert_eq!(free_name(d, "a", "png", |p| taken.contains(&p.to_path_buf())), d.join("a (3).png"));
    }

    #[test]
    fn a_name_taken_meanwhile_is_left_alone() {
        let dir = std::env::temp_dir().join(format!("np-taken-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let part = Unfinished::begin(&dir, "a.png").unwrap();
        std::fs::write(&part.0, b"new").unwrap();
        // Someone else saves under the name while it is being made.
        let taken = dir.join("a.png");
        let raced = std::cell::Cell::new(false);
        let (path, ()) = until_free(&dir, "a", "png", |p| {
            if !raced.replace(true) {
                std::fs::write(&taken, b"theirs").unwrap();
            }
            unsafe { MoveFileExW(&HSTRING::from(part.0.as_path()), &HSTRING::from(p), MOVE_FILE_FLAGS(0)) }.map_err(io::Error::from)
        })
        .unwrap();
        assert_eq!((std::fs::read(&taken).unwrap(), std::fs::read(&path).unwrap()), (b"theirs".to_vec(), b"new".to_vec()));
        let again = Unfinished::begin(&dir, "a.png").unwrap();
        std::fs::write(&again.0, b"new").unwrap();
        let again = again.finish(&dir, "a", "png").unwrap();
        assert!(again.ends_with("a (3).png"));
        // Never finished: gone.
        let p = Unfinished::begin(&dir, "b.png").unwrap();
        let name = p.0.clone();
        drop(p);
        assert!(!name.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pictures_are_converted_beside_the_originals() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let dir = std::env::temp_dir().join(format!("np-convert-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wic = picture::factory().unwrap();
        let files: Vec<String> = ["a.png", "b.png"]
            .map(|n| {
                let p = dir.join(n);
                std::fs::write(&p, picture::encode(&wic, 2, 1, &[9, 9, 9, 255, 0, 0, 0, 0], picture::Format::Png).unwrap()).unwrap();
                p.to_string_lossy().into_owned()
            })
            .to_vec();
        let go = AtomicBool::new(false);
        let made = convert(&files, Kind::Picture, To::Jpg, &go, &|_| {}).made;
        assert_eq!(made.len(), 2);
        assert!(std::fs::read(&made[0]).unwrap().starts_with(&[0xFF, 0xD8]));
        let pdf_outcome = convert(&files, Kind::Picture, To::Pdf, &go, &|_| {});
        assert_eq!(pdf_outcome.made.len(),1,"PDF: {}",pdf_outcome.why);
        let one=pdf_outcome.made;
        assert!(std::fs::read(&one[0]).unwrap().windows(8).any(|w| w == b"/Count 2"));
        let scanned=inspect(&one,Kind::Pdf,&go);assert!(!scanned.choices.contains(&To::PdfText));let text=convert(&one,Kind::Pdf,To::PdfText,&go,&|_|{});assert!(text.made.is_empty()&&!text.failed.is_empty());
        pages::check(Path::new(&one[0])).unwrap();
        for to in [To::Png,To::Jpg,To::Bmp] {
            let result = convert(&one, Kind::Pdf, to, &go, &|_| {});
            assert_eq!(result.made.len(),1,"{to:?}: {}",result.why);
            let folder=Path::new(&result.made[0]);
            let output: Vec<_>=std::fs::read_dir(folder).unwrap().flatten().collect();
            assert_eq!(output.len(),2);
            for f in output { assert_eq!(f.path().extension().unwrap(),to.ending()); let pic=picture::open(&wic,&f.path()).unwrap(); let (w,h)=picture::size(&pic).unwrap(); assert!(w>0 && h>0); }
        }
        // Stopped: nothing new, and no message.
        // A bad one in the middle: the others are made, and it is named.
        let bad = dir.join("bad.png");
        std::fs::write(&bad, b"no picture").unwrap();
        assert!(inspect(&[bad.to_string_lossy().into_owned()], Kind::Picture, &go).choices.is_empty());
        let animated=dir.join("animated.gif");
        let mut gif=b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff".to_vec();
        for _ in 0..2{gif.extend_from_slice(b"\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00");}gif.push(0x3b);
        std::fs::write(&animated,&gif).unwrap();
        let cap=inspect(&[animated.to_string_lossy().into_owned()],Kind::Picture,&go);
        assert!(cap.choices.is_empty() && cap.why.as_deref().is_some_and(|why| why.contains("single-frame")),"{:?}",cap);
        let mixed = [files[0].clone(), bad.to_string_lossy().into_owned(), files[1].clone()];
        let o = convert(&mixed, Kind::Picture, To::Bmp, &go, &|_| {});
        assert_eq!((o.made.len(), o.failed.as_slice(), o.why.as_str()), (2, &mixed[1..2], UNREADABLE));
        let o = convert(&mixed, Kind::Picture, To::Pdf, &go, &|_| {});
        assert!(o.made.is_empty() && o.why.ends_with("bad.png") && o.failed == mixed);
        go.store(true, Ordering::Relaxed);
        assert_eq!(convert(&files, Kind::Picture, To::Jpg, &go, &|_| {}), Outcome { stopped: true, ..Default::default() });
        assert!(files.iter().all(|f| Path::new(f).exists()));
        let left = std::fs::read_dir(&dir).unwrap().flatten().any(|f| f.path().extension().is_some_and(|e| e == "part"));
        assert!(!left, "an unfinished file stayed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Needs Microsoft Office; NP_DOCS is a folder with a.docx, a.pdf, b.xlsx,
    /// c.pptx, lockeda.docx, locked.xlsx and lockedc.pptx.
    #[test]
    #[ignore]
    fn office_converts_documents() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let dir = PathBuf::from(std::env::var("NP_DOCS").expect("NP_DOCS"));
        std::fs::write(dir.join("n.csv"), "চা,10\nকফি,20\n").unwrap();
        std::fs::write(dir.join("n.txt"), "চা and coffee\n").unwrap();
        let go = AtomicBool::new(false);
        let run = |file: &str, to: To| {
            let since = Instant::now();
            let path = dir.join(file).to_string_lossy().into_owned();
            let before = std::fs::read(&path).unwrap();
            let kind = kind_of(&path).unwrap();
            let o = convert(&[path.clone()], kind, to, &go, &|_| {});
            assert_eq!(std::fs::read(&path).unwrap(), before, "{file} was changed");
            let name = |p: &String| Path::new(p).file_name().unwrap().to_string_lossy().into_owned();
            println!("{file} -> {}: {:?} {} ({} ms)", to.label(), o.made.iter().map(name).collect::<Vec<_>>(), o.why, since.elapsed().as_millis());
            o
        };
        let pairs = [
            ("a.docx", To::Pdf),
            ("a.docx", To::Txt),
            ("a.docx", To::Rtf),
            ("a.docx", To::Jpg),
            ("n.txt", To::Docx),
            ("a.pdf", To::Docx),
            ("a.pdf", To::Txt),
            ("a.pdf", To::Png),
            ("b.xlsx", To::Pdf),
            ("b.xlsx", To::Csv),
            ("n.csv", To::Xlsx),
            ("c.pptx", To::Pdf),
            ("c.pptx", To::Png),
            ("b.pdf", To::Jpg),
        ];
        for (file, to) in pairs {
            assert_eq!(run(file, to).made.len(), 1, "{file}");
        }
        for file in ["lockeda.docx", "locked.xlsx", "lockedc.pptx"] {
            assert_eq!(run(file, To::Pdf).why, super::super::pages::LOCKED);
        }
        // Stopped while Word is at it.
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(700));
                go.store(true, Ordering::Relaxed);
            });
            let o = run("a.pdf", To::Docx);
            assert!(o.stopped && o.made.is_empty());
        });
    }
}
