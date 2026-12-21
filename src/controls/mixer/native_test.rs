//! Explicitly guarded integration test on synthetic silent render streams.
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_NOPERSIST, Endpoints::IAudioEndpointVolume, IAudioClient, IAudioRenderClient, WAVEFORMATEX,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoCreateGuid, CoInitializeEx, CoUninitialize};

use super::*;

struct Com;

impl Com {
    fn enter() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct Format(*mut WAVEFORMATEX);

impl Drop for Format {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast())) };
    }
}

struct OwnStream {
    client: IAudioClient,
    render: IAudioRenderClient,
    volume: ISimpleAudioVolume,
    id: String,
    frames: u32,
    bytes_per_frame: usize,
}

impl OwnStream {
    fn start(device: &IMMDevice) -> Result<Self> {
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None)? };
        let format = Format(unsafe { client.GetMixFormat()? });
        let guid = unsafe { CoCreateGuid()? };
        // No saved volume preference, no capture and no sound authored.
        unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_NOPERSIST, 1_000_000, 0, format.0, Some(&guid))? };
        let control: IAudioSessionControl = unsafe { client.GetService()? };
        let control = control.cast::<IAudioSessionControl2>()?;
        assert_eq!(single_pid(&control), Some(std::process::id()), "only a stream owned by this test process is allowed");
        assert_ne!(unsafe { control.IsSystemSoundsSession() }, S_OK);
        let id = session_instance(&control).expect("own stream must have an instance");
        let volume = unsafe { client.GetService()? };
        let render = unsafe { client.GetService()? };
        let frames = unsafe { client.GetBufferSize()? };
        let bytes_per_frame = unsafe { std::ptr::addr_of!((*format.0).nBlockAlign).read_unaligned() as usize };
        let stream = Self { client, volume, render, id, frames, bytes_per_frame };
        stream.silence()?;
        unsafe { stream.client.Start()? };
        Ok(stream)
    }

    fn silence(&self) -> Result<()> {
        unsafe {
            let frames = self.frames.saturating_sub(self.client.GetCurrentPadding()?);
            if frames > 0 {
                let data = self.render.GetBuffer(frames)?;
                std::ptr::write_bytes(data, 0, frames as usize * self.bytes_per_frame);
                self.render.ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
            }
        }
        Ok(())
    }

    fn levels(&self) -> (f32, bool) {
        unsafe { (self.volume.GetMasterVolume().unwrap(), self.volume.GetMute().unwrap().as_bool()) }
    }
}

impl Drop for OwnStream {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

fn approx(actual: f32, want: f32) {
    assert!((actual - want).abs() <= 0.002, "expected {want}; got {actual}");
}

fn master(volume: &IAudioEndpointVolume) -> (f32, bool) {
    unsafe { (volume.GetMasterVolumeLevelScalar().unwrap(), volume.GetMute().unwrap().as_bool()) }
}

#[test]
#[ignore = "requires explicit QA opt-in; creates only nonpersistent and silent owned playback sessions"]
fn native_owned_silent_sessions() {
    assert_eq!(std::env::var("DESKMATE_QA_OWNED_MIXER").as_deref(), Ok("silent-owned-sessions-only"), "no opt-in; no session created");
    let nonce = std::env::var("DESKMATE_QA_OWNED_MIXER_NONCE").expect("a disposable fixture nonce is required");
    assert!(nonce.len() == 32 && nonce.bytes().all(|b| b.is_ascii_hexdigit()));
    let fixture = std::path::PathBuf::from(std::env::var_os("DESKMATE_QA_OWNED_MIXER_DIR").expect("fixture directory is required"));
    let expected = format!("DeskmateMixerQA-{nonce}");
    assert_eq!(fixture.file_name().and_then(|s| s.to_str()), Some(expected.as_str()));
    assert_eq!(fixture.canonicalize().unwrap(), std::env::current_dir().unwrap().canonicalize().unwrap());
    assert!(fixture.canonicalize().unwrap().starts_with(std::env::temp_dir().canonicalize().unwrap()));
    let _com = Com::enter().unwrap();
    let mut mixer = Mixer::new().unwrap();
    let (device, initial_device) = mixer.default().unwrap();
    let read_only_master: IAudioEndpointVolume = unsafe { device.Activate(CLSCTX_ALL, None) }.unwrap();
    let before_master = master(&read_only_master);

    let first = OwnStream::start(&device).unwrap();
    let excluded = OwnStream::start(&device).unwrap();
    assert_ne!(first.id, excluded.id);
    let before_excluded = excluded.levels();
    mixer.allowed = Some(BTreeSet::from([first.id.clone()]));
    let initial = mixer.poll();
    assert!(!initial.unavailable);
    assert_eq!(initial.rows.len(), 1);
    let retired = initial.rows[0].id;

    // The second session is created after Manager registration and initial
    // GetCount. Enumeration and notification both use the production adapter.
    let second = OwnStream::start(&device).unwrap();
    assert_ne!(second.id, first.id);
    assert_ne!(second.id, excluded.id);
    mixer.allowed.as_mut().unwrap().insert(second.id.clone());
    let until = Instant::now() + Duration::from_secs(3);
    let row = loop {
        for stream in [&first, &second, &excluded] {
            stream.silence().unwrap();
        }
        let view = mixer.poll();
        let notified = mixer.bound.as_ref().is_some_and(|b| b.notified.contains(&second.id));
        if !view.unavailable && view.rows.len() == 1 && view.rows[0].id != retired && notified {
            break view.rows[0].clone();
        }
        assert!(Instant::now() < until, "new owned session did not reach an open mixer");
        std::thread::sleep(Duration::from_millis(40));
    };

    let first_before = first.levels();
    let second_before = second.levels();
    assert_eq!(mixer.adjust(retired, Change::Level(0.12)), Err(ApplyError::Stale));
    let actual = std::mem::replace(&mut mixer.bound.as_mut().unwrap().id, "synthetic-retired-endpoint".into());
    assert_eq!(mixer.adjust(row.id, Change::Mute(true)), Err(ApplyError::Stale));
    mixer.bound.as_mut().unwrap().id = actual;
    assert_eq!(first.levels(), first_before);
    assert_eq!(second.levels(), second_before);
    assert_eq!(mixer.default().unwrap().1, initial_device, "default output changed during fixture");

    let volume = mixer.adjust(row.id, Change::Level(0.37)).unwrap();
    approx(volume.level, 0.37);
    for (stream, before) in [(&first, first_before), (&second, second_before)] {
        let (level, muted) = stream.levels();
        approx(level, 0.37);
        assert_eq!(muted, before.1, "level must not alter mute");
    }
    assert!(mixer.adjust(row.id, Change::Mute(true)).unwrap().muted);
    assert!(mixer.adjust(row.id, Change::Level(0.62)).unwrap().muted);
    assert!(!mixer.adjust(row.id, Change::Mute(false)).unwrap().muted);
    for stream in [&first, &second] {
        approx(stream.levels().0, 0.62);
        assert!(!stream.levels().1);
    }
    assert_eq!(excluded.levels(), before_excluded, "another owned but excluded stream changed");
    assert_eq!(master(&read_only_master), before_master, "master level changed");
    println!("owned silent sessions: late notification, exact grouping, independent level/mute, stale guards, and unchanged master/control passed");
}
