//! PDF, Word, Excel and PowerPoint files into other formats. The work is done
//! on a copy in a folder of our own, by the Office on this PC or by Windows.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use super::convert::{Kind, To, cannot, ending_of};
use super::office::Made;
use super::{libre, office, pages};
use crate::config::data_dir;
use crate::log;
use crate::net;

/// How often a running job looks whether it should stop.
const LOOK: Duration = Duration::from_millis(100);
/// An Office that takes longer is stuck.
const LIMIT: Duration = Duration::from_secs(10 * 60);
/// Office doesn't say how far it is: the bar gets slower and waits here.
const NEARLY: f32 = 0.95;
const USUAL_SECS: f32 = 10.0;

/// What on this PC can convert documents.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Engine {
    Office,
    Libre,
}

/// The one to use for `kind`; None: there is none, or it needs none.
pub fn engine(kind: Kind) -> Option<Engine> {
    if office::can(kind) { Some(Engine::Office) } else { libre::can(kind).then_some(Engine::Libre) }
}

/// A folder to work in; it goes when the work is done.
pub struct WorkDir(PathBuf);

impl WorkDir {
    pub fn new() -> std::io::Result<WorkDir> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let all = data_dir().join("work");
        // Each worker owns a distinct directory. Never wipe another job's
        // workspace or a leftover directory from a prior process.
        std::fs::create_dir_all(&all)?;
        for _ in 0..1000 {
            let dir = all.join(format!("{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed)));
            match std::fs::create_dir(&dir) {
                Ok(()) => {
                    let work = WorkDir(dir);
                    for d in ["in", "out", "pages"] { std::fs::create_dir(work.at(d))?; }
                    return Ok(work);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists))
    }

    pub(super) fn at(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        // A closed Office can hold its files for a moment.
        for _ in 0..10 {
            if std::fs::remove_dir_all(&self.0).is_ok() {
                return;
            }
            std::thread::sleep(LOOK);
        }
        log::debug("convert: the work folder is still in use");
    }
}

const BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

/// Plain text in UTF-8 without the mark that says so is read as something
/// else by Office: words that aren't English come out garbled.
fn needs_mark(text: &[u8]) -> bool {
    !text.starts_with(BOM) && !text.is_ascii() && std::str::from_utf8(text).is_ok()
}

/// What our copy is called: like the original, as it may be printed on the
/// pages, unless Office would trip over that.
fn copy_name(file: &Path) -> String {
    const LONGEST: usize = 80;
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    if name.chars().count() <= LONGEST && !name.contains(['[', ']', '%', '#']) { name.into_owned() } else { format!("document.{}", ending_of(&name)) }
}

/// Our copy of `file`: the original is only ever read.
fn copy(file: &Path, dir: &Path) -> std::io::Result<PathBuf> {
    let to = dir.join(copy_name(file));
    // Avoid unbounded reads and allocation on a shell utility.
    if std::fs::metadata(file)?.len() > 128 * 1024 * 1024 { return Err(std::io::Error::from(std::io::ErrorKind::InvalidData)); }
    std::fs::copy(file, &to)?;
    let mut rights = std::fs::metadata(&to)?.permissions();
    if rights.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        rights.set_readonly(false);
        std::fs::set_permissions(&to, rights)?;
    }
    if matches!(ending_of(&to.to_string_lossy()).as_str(), "csv" | "txt") {
        let text = std::fs::read(&to)?;
        if needs_mark(&text) {
            std::fs::write(&to, [BOM, &text].concat())?;
        }
    }
    Ok(to)
}

/// An Office file with a password: not the usual package, but an old-style
/// container with the package locked inside.
fn locked(file: &Path) -> bool {
    const OLD_STYLE: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    if !matches!(ending_of(&file.to_string_lossy()).as_str(), "docx" | "docm" | "dotx" | "xlsx" | "xlsm" | "xlsb" | "pptx" | "pptm" | "ppsx") {
        return false;
    }
    let mut start = [0u8; 8];
    let head = std::fs::File::open(file).and_then(|mut f| f.read_exact(&mut start));
    if head.is_err() || start != OLD_STYLE {
        return false;
    }
    // A modern OOXML file with a compound-file wrapper is not a usable ZIP.
    // Treat it as protected instead of loading the entire wrapper into memory.
    true
}

/// Inspect a bounded ZIP directory. This is a structural gate, not an XML
/// parser or a promise that all document content can be converted.
fn zip_members(path: &Path, wanted: &[&[u8]]) -> std::io::Result<bool> {
    let mut f=std::fs::File::open(path)?;
    let len=f.metadata()?.len();
    let tail_len=len.min(65_557) as usize;
    f.seek(SeekFrom::End(-(tail_len as i64)))?;
    let mut tail=vec![0;tail_len];f.read_exact(&mut tail)?;
    let u16at=|b:&[u8],n:usize|u16::from_le_bytes([b[n],b[n+1]]) as usize;
    let u32at=|b:&[u8],n:usize|u32::from_le_bytes(b[n..n+4].try_into().unwrap()) as u64;
    let Some(pos)=(0..tail_len.saturating_sub(21)).rev().find(|&i| tail[i..].starts_with(b"PK\x05\x06") && i+22+u16at(&tail,i+20)==tail_len) else { return Ok(false) };
    let total=u16at(&tail,pos+10);let size=u32at(&tail,pos+12);let at=u32at(&tail,pos+16);
    if total==0 || total==65535 || u16at(&tail,pos+4)!=0 || u16at(&tail,pos+6)!=0 || u16at(&tail,pos+8)!=total || size>16*1024*1024 || at.saturating_add(size)>len-tail_len as u64+pos as u64 {return Ok(false)}
    f.seek(SeekFrom::Start(at))?;let mut cd=vec![0;size as usize];f.read_exact(&mut cd)?;
    let mut found=vec![false;wanted.len()];let mut i=0usize;
    for _ in 0..total {
        if i+46>cd.len() || !cd[i..].starts_with(b"PK\x01\x02") {return Ok(false)}
        let n=u16at(&cd,i+28);let extra=u16at(&cd,i+30);let comment=u16at(&cd,i+32);let next=i+46+n+extra+comment;
        if next>cd.len() || (u16at(&cd,i+8)&1)!=0 || u32at(&cd,i+42)>=at {return Ok(false)}
        for (j,w) in wanted.iter().enumerate(){if &cd[i+46..i+46+n]==*w {found[j]=true;}}
        i=next;
    }
    Ok(found.into_iter().all(|x|x))
}

pub fn validate_source(file: &Path) -> Result<(), String> {
    let bad=||crate::i18n::tr("That file can't be read").to_string();
    let len=std::fs::metadata(file).map_err(|_|bad())?.len();
    if len==0 || len>128*1024*1024 {return Err(bad())}
    if locked(file) {return Err(crate::i18n::tr(pages::LOCKED).into())}
    let ext=ending_of(&file.to_string_lossy());
    let required: &[&[u8]]=match ext.as_str(){
        "docx"|"docm"|"dotx"=>&[b"[Content_Types].xml",b"word/document.xml"],
        "xlsx"|"xlsm"=>&[b"[Content_Types].xml",b"xl/workbook.xml"],
        "xlsb"=>&[b"[Content_Types].xml",b"xl/workbook.bin"],
        "pptx"|"pptm"|"ppsx"=>&[b"[Content_Types].xml",b"ppt/presentation.xml"],
        "odt"|"ods"|"odp"=>&[b"mimetype",b"content.xml"],
        _=>&[],
    };
    if !required.is_empty(){return if zip_members(file,required).unwrap_or(false){Ok(())}else{Err(bad())}}
    let mut head=[0;8];let count=std::fs::File::open(file).and_then(|mut f|f.read(&mut head)).map_err(|_|bad())?;
    let ok=match ext.as_str(){
        "doc"|"xls"|"ppt"|"pps"=>head==[0xd0,0xcf,0x11,0xe0,0xa1,0xb1,0x1a,0xe1],
        "rtf"=>head[..count].starts_with(b"{\\rtf"),
        "pdf"=>return pages::check(file),
        "csv"|"txt"=>head[..count].starts_with(&[255,254]) || head[..count].starts_with(&[254,255]) || !head[..count].contains(&0),
        _=>false,
    };
    if ok{Ok(())}else{Err(bad())}
}

fn so_far(t: Duration) -> f32 {
    NEARLY * (1.0 - (-t.as_secs_f32() / USUAL_SECS).exp())
}

/// Lets Microsoft Office do it. Cancellation targets only our outbound COM
/// call, never an Office process. Keep the workspace until the worker ACKs.
fn by_office(kind: Kind, file: &Path, to: To, out: &Path, stop: &AtomicBool, progress: &dyn Fn(f32)) -> Result<Vec<Made>, String> {
    let (pid, halt) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)));
    use windows::Win32::System::Com::{CoEnableCallCancellation,CoDisableCallCancellation,CoCancelCall};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    let (tx, rx) = channel();
    let (file, out, at_work, halted) = (file.to_path_buf(), out.to_path_buf(), pid.clone(), halt.clone());
    let caller=Arc::new(Mutex::new(None::<u32>));let who=caller.clone();
    net::spawn("office", move || {
        let enabled=unsafe{CoEnableCallCancellation(None)}.is_ok();
        if enabled { *who.lock().unwrap_or_else(|e|e.into_inner())=Some(unsafe{GetCurrentThreadId()}); }
        let done = office::make(kind, &file, to, &out, &at_work, &halted);
        {let mut slot=who.lock().unwrap_or_else(|e|e.into_inner());*slot=None;if enabled{let _=unsafe{CoDisableCallCancellation(None)};}}
        let _ = tx.send(done.map_err(|e| e.to_string()));
    });
    let since = Instant::now();let mut cancelled=false;let mut timed_out=false;
    loop {
        if !cancelled && (stop.load(Ordering::Acquire) || since.elapsed()>LIMIT) {
            cancelled=true;timed_out=!stop.load(Ordering::Acquire);halt.store(true,Ordering::Release);
            // Guard the thread identity until the cancellation request returns.
            if let Some(tid)=*caller.lock().unwrap_or_else(|e|e.into_inner()){let _=unsafe{CoCancelCall(tid,0)};}
        }
        match rx.recv_timeout(LOOK) {
            Ok(_) if cancelled => return Err(if timed_out {crate::i18n::tr("Office took too long").into()}else{String::new()}),
            Ok(done) => return done.map_err(|e| cannot(k!("Office couldn't convert that file"), e)),
            Err(RecvTimeoutError::Timeout) if !cancelled => progress(so_far(since.elapsed())),
            Err(RecvTimeoutError::Timeout) => {},
            Err(e) => return Err(cannot(k!("Office couldn't be started"), e)),
        }
    }
}

/// Makes `to` out of `file`, into `work`. An empty error means it was stopped.
pub fn make(file: &Path, kind: Kind, to: To, work: &WorkDir, stop: &AtomicBool, progress: &dyn Fn(f32)) -> Result<Vec<Made>, String> {
    validate_source(file)?;
    let own = copy(file, &work.at("in")).map_err(|e| cannot(k!("That file can't be read"), e))?;
    if locked(&own) {
        return Err(crate::i18n::tr(pages::LOCKED).into());
    }
    let pictures = to.pdf_picture();
    let drawn = |pdf: &Path, progress: &dyn Fn(f32)| {
        let made = pages::draw(pdf, to, &work.at("pages"), stop, progress)?;
        Ok(made.into_iter().map(|p| (p, String::new())).collect())
    };
    if kind == Kind::Pdf {
        if pictures {
            return drawn(&own, progress);
        }
        pages::check(&own)?;
    }
    // Pictures of other files are made of the PDF.
    let (first, share) = if pictures { (To::Pdf, 0.7) } else { (to, 1.0) };
    let part = |p: f32| progress(p * share);
    let out = work.at("out");
    let made = match engine(kind).ok_or(crate::i18n::tr("This needs Microsoft Office or LibreOffice"))? {
        Engine::Office => by_office(kind, &own, first, &out, stop, &part)?,
        Engine::Libre => libre::make(kind, &own, first, &out, &work.at("settings"), stop, LIMIT, &|t| part(so_far(t)))?,
    };
    if made.iter().any(|(f, _)| ending_of(&f.to_string_lossy()) != first.ending() || std::fs::metadata(f).map_or(true, |m| !m.is_file() || m.len() == 0)) {
        return Err(cannot(k!("Nothing came out of that file"), "a file is missing or empty"));
    }
    for (f,_) in &made { validate_source(f).map_err(|e| cannot(k!("Nothing came out of that file"), e))?; }
    match made.first() {
        Some((pdf, _)) if pictures => drawn(pdf, &|p| progress(share + p * (1.0 - share))),
        _ => Ok(made),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_text_that_would_be_garbled_gets_the_mark() {
        assert!(needs_mark("চা,10".as_bytes()));
        assert!(!needs_mark(b"tea,10"));
        assert!(!needs_mark(&[BOM, "চা".as_bytes()].concat()));
        // Not UTF-8: left to Office.
        assert!(!needs_mark(&[b'a', 0xE9, b',']));
    }

    #[test]
    fn the_original_stays_as_it_is_and_the_work_folder_goes() {
        let dir = std::env::temp_dir().join(format!("np-doc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.csv");
        std::fs::write(&file, "চা,10").unwrap();
        let mut rights = std::fs::metadata(&file).unwrap().permissions();
        rights.set_readonly(true);
        std::fs::set_permissions(&file, rights.clone()).unwrap();
        let work = WorkDir::new().unwrap();
        let own = copy(&file, &work.at("in")).unwrap();
        assert!(std::fs::read(&own).unwrap().starts_with(BOM));
        assert_eq!(std::fs::read(&file).unwrap(), "চা,10".as_bytes());
        let at = work.0.clone();
        let other = WorkDir::new().unwrap();
        assert!(own.exists() && other.0 != at);
        drop(work);
        assert!(!at.exists() && other.0.exists());
        drop(other);
        #[allow(clippy::permissions_set_readonly_false)]
        rights.set_readonly(false);
        std::fs::set_permissions(&file, rights).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_office_would_trip_over_arent_used() {
        assert_eq!(copy_name(Path::new(r"D:\Budget 2026.xlsx")), "Budget 2026.xlsx");
        assert_eq!(copy_name(Path::new(r"D:\a[1].xlsx")), "document.xlsx");
        assert_eq!(copy_name(Path::new(&format!(r"D:\{}.docx", "x".repeat(200)))), "document.docx");
    }

    #[test]
    fn the_bar_goes_on_but_never_reaches_the_end_by_itself() {
        let at = |s| so_far(Duration::from_secs(s));
        assert!(at(0) < 0.01 && at(5) > 0.3 && at(5) < at(20) && at(600) <= NEARLY);
    }
}
