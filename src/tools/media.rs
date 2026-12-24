//! Sound and video into other formats, with Windows' own transcoder.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration,Instant};
use super::wait;

use windows::Foundation::{AsyncActionProgressHandler, AsyncActionWithProgressCompletedHandler, AsyncStatus};
use windows::Media::MediaProperties::{AudioEncodingQuality, MediaEncodingProfile, VideoEncodingQuality};
use windows::Media::Transcoding::{MediaTranscoder, PrepareTranscodeResult, TranscodeFailureReason};
use windows::Storage::StorageFile;
use windows::core::{HSTRING, Result};

use super::convert::To;
use crate::i18n::tr;
use crate::log;

/// How often a running job looks whether it should stop.
const LOOK: Duration = Duration::from_millis(100);
const SMALL_SIDE: f64 = 720.0;

fn profile(to: To) -> Result<MediaEncodingProfile> {
    let profile=match to {
        To::Mp3|To::Mp3Small|To::Mp3High=>MediaEncodingProfile::CreateMp3(AudioEncodingQuality::High),
        To::M4a|To::M4aSmall=>MediaEncodingProfile::CreateM4a(AudioEncodingQuality::High),
        To::Flac=>MediaEncodingProfile::CreateFlac(AudioEncodingQuality::High),
        To::Mp4=>MediaEncodingProfile::CreateMp4(VideoEncodingQuality::Auto),
        To::Mp4Small|To::Mp4Tiny=>MediaEncodingProfile::CreateMp4(VideoEncodingQuality::HD720p),
        To::Mp4HD|To::Mp4LowRate=>MediaEncodingProfile::CreateMp4(VideoEncodingQuality::HD1080p),
        To::Wav=>MediaEncodingProfile::CreateWav(AudioEncodingQuality::High),
        _=>return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_INVALIDARG)),
    }?;
    if let Some(rate)=audio_rate(to){profile.Audio()?.SetBitrate(rate)?;}
    Ok(profile)
}

/// The size of a film of `w` × `h` with its short side at most 720, upright
/// or not; a smaller one isn't blown up. Encoders want even numbers.
fn small_size(w: u32, h: u32) -> (u32, u32) {size_at(w,h,SMALL_SIDE as u32)}
fn size_at(w:u32,h:u32,cap:u32)->(u32,u32){
    let k=(f64::from(cap)/f64::from(w.min(h).max(1))).min(1.0);
    let even=|v:u32|((f64::from(v)*k/2.0).floor() as u32*2).max(2);
    (even(w),even(h))
}
fn video_cap(to:To)->Option<u32>{match to{To::Mp4Tiny=>Some(480),To::Mp4Small=>Some(720),To::Mp4HD=>Some(1080),_=>None}}
fn audio_rate(to:To)->Option<u32>{match to{To::Mp3Small|To::M4aSmall=>Some(128_000),To::Mp3High=>Some(320_000),_=>None}}

/// Bits a second for a film made from `own` to `new` size: as many for each
/// point as it had, so that it does get smaller.
fn small_rate(rate: u32, own: (u32, u32), new: (u32, u32)) -> u32 {
    let points = |s: (u32, u32)| f64::from(s.0.max(1)) * f64::from(s.1.max(1));
    (f64::from(rate) * (points(new) / points(own)).min(1.0)) as u32
}

/// Keeps a smaller film's shape and spends no more on it than needed.
fn fit_small(profile: &MediaEncodingProfile, source: &MediaEncodingProfile,to:To) -> Result<()> {
    let own = source.Video()?;
    let made = profile.Video()?;
    let (w, h) = (own.Width()?, own.Height()?);
    if w == 0 || h == 0 {
        return Ok(());
    }
    if w<2||h<2{return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_INVALIDARG))}
    let new=size_at(w,h,video_cap(to).unwrap_or(u32::MAX));
    made.SetWidth(new.0)?;made.SetHeight(new.1)?;
    let source_rate=own.Bitrate()?;let mut rate=small_rate(source_rate,(w,h),new);
    if to==To::Mp4LowRate {rate=((rate as u64*60)/100) as u32;if rate==0{return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_INVALIDARG))}}
    let profile_rate=made.Bitrate()?;
    if rate>0{made.SetBitrate(if profile_rate>0{rate.min(profile_rate)}else{rate})?;}
    Ok(())
}

fn why(reason: TranscodeFailureReason) -> &'static str {
    match reason {
        TranscodeFailureReason::CodecNotFound => tr("Windows has no support for this file's format"),
        TranscodeFailureReason::InvalidProfile => tr("This file can't be made into that format"),
        _ => tr("This file couldn't be converted"),
    }
}

/// Fills `to_file` (there already, and empty) from `from`. An empty error
/// means it was stopped.
pub fn convert(from: &Path, to_file: &Path, to: To, stop: &AtomicBool, progress: &(dyn Fn(f32) + Sync)) -> std::result::Result<(), String> {
    let done = run(from, to_file, to, stop, progress);
    done.unwrap_or_else(|e| {
        log::debug(&format!("convert: {e}"));
        if stop.load(Ordering::Acquire) { Err(String::new()) } else { Err(tr("This file couldn't be converted").into()) }
    })
}

type Outcome = std::result::Result<(), String>;

fn prepare(from: &Path, to_file: &Path, to: To, stop:&AtomicBool) -> Result<PrepareTranscodeResult> {
    let source = wait::op(StorageFile::GetFileFromPathAsync(&HSTRING::from(from))?,stop)?;
    let made = wait::op(StorageFile::GetFileFromPathAsync(&HSTRING::from(to_file))?,stop)?;
    let own = wait::op(MediaEncodingProfile::CreateFromFileAsync(&source)?,stop)?;
    let has_stream = if to.video() {
        own.Video().is_ok_and(|v| v.Width().is_ok_and(|w| w > 0) && v.Height().is_ok_and(|h| h > 0))
    } else { own.Audio().is_ok_and(|a| a.SampleRate().is_ok_and(|r| r > 0)) };
    if !has_stream { return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_INVALIDARG)); }
    let profile = profile(to)?;
    if video_cap(to).is_some()||to==To::Mp4LowRate { fit_small(&profile,&own,to)?; }
    wait::op(MediaTranscoder::new()?.PrepareFileTranscodeAsync(&source, &made, &profile)?, stop)
}

/// Asks Windows to prepare the actual input/profile, not just guess from its
/// extension. The caller owns a disposable output file with the true suffix.
pub fn supports(from: &Path, to_file: &Path, to: To, stop:&AtomicBool) -> bool {
    prepare(from, to_file, to,stop).and_then(|p| p.CanTranscode()).unwrap_or(false)
}

fn read_profile(path:&Path,stop:&AtomicBool)->Result<MediaEncodingProfile>{StorageFile::GetFileFromPathAsync(&HSTRING::from(path)).and_then(|op|wait::op(op,stop)).and_then(|f|MediaEncodingProfile::CreateFromFileAsync(&f)).and_then(|op|wait::op(op,stop))}
fn valid_output(path: &Path, from:&Path, to: To, stop:&AtomicBool) -> bool {
    use std::io::Read;
    let mut head = [0u8; 12];
    if std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut head)).is_err() { return false; }
    let signature=match to.ending(){
        "mp3"=>head.starts_with(b"ID3") || (head[0] == 0xff && head[1] & 0xe0 == 0xe0),
        "m4a"|"mp4"=>&head[4..8]==b"ftyp",
        "wav"=>head.starts_with(b"RIFF") && &head[8..12]==b"WAVE",
        "flac"=>head.starts_with(b"fLaC"),
        _ => false,
    };
    if !signature { return false; }
    let Ok(p)=read_profile(path,stop)else{return false};
    if to.video(){
        let Ok(v)=p.Video()else{return false};let (Ok(w),Ok(h))=(v.Width(),v.Height())else{return false};
        if w==0||h==0||video_cap(to).is_some_and(|cap|w.min(h)>cap){return false}
        if video_cap(to).is_some()||to==To::Mp4LowRate{
            let Ok(src)=read_profile(from,stop).and_then(|p|p.Video())else{return false};let (Ok(sw),Ok(sh))=(src.Width(),src.Height())else{return false};
            if sw==0||sh==0||w.max(h)>sw.max(sh)||w.min(h)>sw.min(sh){return false}
            let a=w.max(h)as f64/w.min(h)as f64;let b=sw.max(sh)as f64/sw.min(sh)as f64;
            if (a/b-1.0).abs()>0.025{return false}
            if to==To::Mp4LowRate{
                let (Ok(before),Ok(after))=(src.Bitrate(),v.Bitrate())else{return false};
                if before==0||after==0||after as u64*100>before as u64*80{return false}
            }
        }
        true
    }else{
        let Ok(a)=p.Audio()else{return false};if !a.SampleRate().is_ok_and(|r|r>0){return false}
        if let Some(target)=audio_rate(to){let tolerance=if to==To::M4aSmall{target/3}else{target/8};if !a.Bitrate().is_ok_and(|rate|rate.abs_diff(target)<=tolerance){return false}}
        true
    }
}

fn run(from: &Path, to_file: &Path, to: To, stop: &AtomicBool, progress: &(dyn Fn(f32) + Sync)) -> Result<Outcome> {
    if stop.load(Ordering::Acquire) { return Ok(Err(String::new())); }
    let ready = prepare(from, to_file, to,stop)?;
    if stop.load(Ordering::Acquire) { return Ok(Err(String::new())); }
    if !ready.CanTranscode()? {
        return Ok(Err(why(ready.FailureReason()?).into()));
    }
    let job = ready.TranscodeAsync()?;
    enum Word {
        Part(f64),
        Over(AsyncStatus),
    }
    let (say, hear) = channel();
    let over = say.clone();
    job.SetProgress(&AsyncActionProgressHandler::<f64>::new(move |_, p| {
        let _ = say.send(Word::Part(p));
        Ok(())
    }))?;
    job.SetCompleted(&AsyncActionWithProgressCompletedHandler::new(move |_, s| {
        let _ = over.send(Word::Over(s));
        Ok(())
    }))?;
    let mut stopping = false;
    let mut last=Instant::now();let mut requested=None;let mut timed_out=false;
    loop {
        match hear.recv_timeout(LOOK) {
            Ok(Word::Part(p)) => {last=Instant::now();if !stopping {progress((p / 100.0).clamp(0.0, 1.0) as f32);}}, 
            Ok(Word::Over(AsyncStatus::Completed)) => {
                job.GetResults()?;
                if stopping || stop.load(Ordering::Acquire) { return Ok(Err(if timed_out {tr("This file couldn't be converted").into()}else{String::new()})); }
                return Ok(if valid_output(to_file,from,to,stop) { Ok(()) } else if stop.load(Ordering::Acquire){Err(String::new())}else{Err(tr("Nothing came out of that file").into())});
            }
            Ok(Word::Over(_)) if stopping => return Ok(Err(if timed_out {tr("This file couldn't be converted").into()}else{String::new()})), 
            Ok(Word::Over(_)) | Err(RecvTimeoutError::Disconnected) => {
                job.GetResults()?;
                return Ok(Err(tr("This file couldn't be converted").into()));
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        if !stopping && (stop.load(Ordering::Acquire)||last.elapsed()>Duration::from_secs(120)) {
            stopping=true;timed_out=!stop.load(Ordering::Acquire);requested=Some(Instant::now());let _=job.Cancel();
        }
        if requested.is_some_and(|t|t.elapsed()>Duration::from_secs(5)){return Ok(Err(if timed_out{tr("This file couldn't be converted").into()}else{String::new()}));}
    }
}

#[cfg(test)]
mod tests {
    use super::super::convert::{Kind, Outcome, convert as convert_files};
    use super::*;

    /// Half a second of a tone: a sound file to convert.
    fn wav() -> Vec<u8> {
        let data: Vec<u8> = (0..22_050u32).flat_map(|i| ((f64::from(i) * 0.06).sin() * 8_000.0).to_le_bytes16()).collect();
        let mut b = b"RIFF".to_vec();
        b.extend((36 + data.len() as u32).to_le_bytes());
        b.extend(b"WAVEfmt ");
        b.extend(16u32.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(44_100u32.to_le_bytes());
        b.extend(88_200u32.to_le_bytes());
        b.extend(2u16.to_le_bytes());
        b.extend(16u16.to_le_bytes());
        b.extend(b"data");
        b.extend((data.len() as u32).to_le_bytes());
        b.extend(data);
        b
    }

    trait Bytes16 {
        fn to_le_bytes16(self) -> [u8; 2];
    }
    impl Bytes16 for f64 {
        fn to_le_bytes16(self) -> [u8; 2] {
            (self as i16).to_le_bytes()
        }
    }

    #[test]
    fn a_sound_becomes_every_format_offered_for_sounds() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let dir = std::env::temp_dir().join(format!("np-media-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let from = dir.join("tone.wav");
        std::fs::write(&from, wav()).unwrap();
        let go = AtomicBool::new(false);
        let one = |p: &Path| vec![p.to_string_lossy().into_owned()];
        for to in [To::Mp3, To::M4a, To::Flac, To::Wav,To::Mp3Small,To::Mp3High,To::M4aSmall] {
            let o = convert_files(&one(&from), Kind::Sound, to, &go, &|_| {});
            assert_eq!((o.made.len(), o.why.as_str()), (1, ""), "{to:?}");
            assert!(o.made[0].ends_with(to.ending()) && std::fs::metadata(&o.made[0]).unwrap().len() > 1_000, "{to:?}");
        }
        // Not a sound at all: said plainly, and nothing is left behind.
        let bad = dir.join("bad.mp3");
        std::fs::write(&bad, b"no sound here").unwrap();
        let o = convert_files(&one(&bad), Kind::Sound, To::Wav, &go, &|_| {});
        assert!(o.made.is_empty() && o.failed == one(&bad) && !o.why.is_empty());
        // The five sounds and the bad one, as they were.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 9);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_smaller_film_keeps_its_shape() {
        assert_eq!(small_size(1920, 1080), (1280, 720));
        assert_eq!(size_at(1920,1080,480),(852,480));
        assert_eq!(size_at(3840,2160,1080),(1920,1080));
        assert_eq!(size_at(641,361,1080),(640,360));
        assert_eq!(small_size(1080, 1920), (720, 1280));
        assert_eq!(small_size(2560, 1080), (1706, 720));
        // Already small: as it is, but even.
        assert_eq!(small_size(640, 360), (640, 360));
        assert_eq!(small_size(641, 361).0 % 2, 0);
        assert_eq!(small_rate(9_000_000, (1920, 1080), (1280, 720)), 4_000_000);
        assert_eq!(small_rate(1_000_000, (640, 360), (640, 360)), 1_000_000);
    }

    /// Live check (run with --ignored): the film at NP_FILM becomes every
    /// format offered for films, next to it, and stopping leaves nothing.
    #[test]
    #[ignore]
    fn a_film_is_converted_and_can_be_stopped() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let from = std::path::PathBuf::from(std::env::var("NP_FILM").expect("NP_FILM"));
        let files = vec![from.to_string_lossy().into_owned()];
        let there = || std::fs::read_dir(from.parent().unwrap()).unwrap().count();
        let before = there();
        let go = std::sync::Arc::new(AtomicBool::new(false));
        let cap=super::super::convert::inspect(&files,Kind::Video,&go);
        assert!(cap.choices.contains(&To::Mp4Small) && cap.choices.contains(&To::Mp3),"{:?}",cap);
        let mut targets=cap.choices.clone();targets.push(To::Mp4);
        println!("Verified profile offers: {:?}",targets);
        for to in targets {
            let steps = std::sync::atomic::AtomicU32::new(0);
            let t = std::time::Instant::now();
            let o = convert_files(&files, Kind::Video, to, &go, &|_| {
                steps.fetch_add(1, Ordering::Relaxed);
            });
            assert_eq!((o.made.len(), o.why.as_str()), (1, ""), "{to:?}");
            println!("{to:?}: {} steps, {:?}, {} bytes", steps.load(Ordering::Relaxed), t.elapsed(), std::fs::metadata(&o.made[0]).unwrap().len());
            std::fs::remove_file(&o.made[0]).unwrap();
        }
        let later = go.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            later.store(true, Ordering::Relaxed);
        });
        assert_eq!(convert_files(&files, Kind::Video, To::Mp4Small, &go, &|_| {}), Outcome { stopped: true, ..Default::default() });
        assert_eq!(there(), before);
    }
}
