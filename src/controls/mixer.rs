//! The default multimedia render endpoint's shared-mode application mixer.
//! Lives entirely on the Controls MTA worker; the view receives no COM pointers.

use std::collections::BTreeMap;
#[cfg(test)]
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc::{self, Receiver, SyncSender},
};

use windows::ApplicationModel::AppInfo;
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, S_OK};
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, AudioSessionStateExpired, IAudioSessionControl, IAudioSessionControl2, IAudioSessionManager2, IAudioSessionNotification,
    IAudioSessionNotification_Impl, IMMDevice, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::core::{AgileReference, HSTRING, Interface, PWSTR, Ref, Result, implement};

const MAX_SESSIONS: usize = 512;
const NEW_SESSIONS: usize = 64;

/// An opaque handle to exactly the endpoint and member instances shown on
/// one row. Sequence numbers are never allocated from a display name or PID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MixerId(u64);

impl MixerId {
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    #[cfg(test)]
    pub fn synthetic(value: u64) -> Self {
        Self(value)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MixerRow {
    pub id: MixerId,
    pub name: String,
    pub level: f32,
    /// True when every current member is muted.
    pub muted: bool,
    pub mixed_mute: bool,
    pub mixed_level: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MixerState {
    pub rows: Vec<MixerRow>,
    pub unavailable: bool,
}

impl MixerState {
    pub(super) fn unavailable() -> Self {
        Self { rows: Vec::new(), unavailable: true }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Change {
    Level(f32),
    Mute(bool),
}

impl Change {
    fn checked(self) -> Option<Self> {
        match self {
            Self::Level(v) if !v.is_finite() => None,
            Self::Level(v) => Some(Self::Level(v.clamp(0.0, 1.0))),
            mute => Some(mute),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ApplyError {
    Stale,
    Unavailable,
    Write,
}

impl ApplyError {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Stale => k!("That audio session changed. Select the app again."),
            Self::Unavailable => k!("The app volume mixer is unavailable."),
            Self::Write => k!("Windows could not change this app's audio."),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum App {
    System,
    Packaged(String),
    Executable(String),
    // Ambiguous and multi-process sessions must not join another row based
    // on a guessed name, shared host path or the first process reported.
    SingleSession(String),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Cohort {
    app: App,
    members: Vec<String>,
}

#[derive(Clone)]
struct Label {
    app: App,
    name: String,
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn owned(p: PWSTR) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let text = unsafe { p.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(p.0.cast())) };
    text.filter(|s| !s.is_empty())
}

fn clean_name(raw: &str) -> Option<String> {
    let raw = raw.trim();
    // Indirect executable resources are not user-facing names. Do not resolve
    // paths supplied by a session into arbitrary code/resource locations.
    if raw.is_empty() || raw.starts_with('@') {
        return None;
    }
    let name: String = raw.chars().filter(|c| !c.is_control()).take(120).collect();
    (!name.trim().is_empty()).then_some(name)
}

fn session_instance(s: &IAudioSessionControl2) -> Option<String> {
    unsafe { s.GetSessionInstanceIdentifier().ok().and_then(owned) }
}

fn single_pid(s: &IAudioSessionControl2) -> Option<u32> {
    let mut pid = 0;
    // The convenience wrapper erases AUDCLNT_S_NO_SINGLE_PROCESS. That
    // success code returns only the creator PID, not a trustworthy app key.
    let hr = unsafe { (s.vtable().GetProcessId)(s.as_raw(), &mut pid) };
    (hr == S_OK && pid != 0).then_some(pid)
}

fn process_identity(pid: u32) -> Option<(Option<String>, Option<String>)> {
    let h = OwnedHandle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?);
    let mut aumid = [0u16; 256];
    let mut len = aumid.len() as u32;
    let app = unsafe { GetApplicationUserModelId(h.0, &mut len, Some(PWSTR(aumid.as_mut_ptr()))) };
    let app = (app == ERROR_SUCCESS && (2..=aumid.len() as u32).contains(&len))
        .then(|| String::from_utf16_lossy(&aumid[..len as usize - 1]))
        .filter(|s| s.contains('!') && crate::platform::shell::valid_app_id(s));
    let mut path = vec![0u16; 1024];
    let mut len = path.len() as u32;
    let exe = unsafe { QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut len) }
        .ok()
        .and_then(|_| path.get(..len as usize))
        .map(String::from_utf16_lossy);
    Some((app, exe))
}

fn shared_host(exe: &str) -> bool {
    matches!(
        exe.to_ascii_lowercase().as_str(),
        "svchost"
            | "dllhost"
            | "rundll32"
            | "runtimebroker"
            | "applicationframehost"
            | "backgroundtaskhost"
            | "audiodg"
            | "cmd"
            | "pwsh"
            | "powershell"
            | "wscript"
            | "cscript"
            | "python"
            | "pythonw"
            | "dotnet"
            | "java"
            | "javaw"
            | "node"
            | "msedgewebview2"
    )
}

fn app_key(instance: &str, aumid: Option<&str>, executable: Option<&str>) -> App {
    if let Some(aumid) = aumid {
        return App::Packaged(aumid.into());
    }
    if let Some(exe) = executable
        && Path::new(exe).is_absolute()
        && Path::new(exe).file_stem().and_then(|s| s.to_str()).is_some_and(|s| !shared_host(s))
    {
        // Keep exact canonical Win32 paths. Do not merge names on a
        // case-sensitive Windows directory or across installed copies.
        return App::Executable(exe.into());
    }
    App::SingleSession(instance.into())
}

fn label(control: &IAudioSessionControl2, instance: &str, active: bool) -> Label {
    if unsafe { control.IsSystemSoundsSession() } == S_OK {
        return Label { app: App::System, name: crate::i18n::tr("System Sounds").into() };
    }
    let display = unsafe { control.GetDisplayName().ok().and_then(owned) }.as_deref().and_then(clean_name);
    let (aumid, executable) = single_pid(control).and_then(process_identity).unwrap_or_default();
    // A stale inactive Windows entry can have a PID that was reused. It may
    // be shown separately, but never join a live app until it plays again.
    let app = if active { app_key(instance, aumid.as_deref(), executable.as_deref()) } else { App::SingleSession(instance.into()) };
    let packaged = || {
        let info = AppInfo::GetFromAppUserModelId(&HSTRING::from(aumid.as_deref()?)).ok()?;
        let name = info.DisplayInfo().ok()?.DisplayName().ok()?;
        clean_name(&name.to_string_lossy())
    };
    let described = || crate::platform::process::file_description(executable.as_deref()?).as_deref().and_then(clean_name);
    let stem = || Path::new(executable.as_deref()?).file_stem()?.to_str().and_then(clean_name);
    let name = packaged().or_else(described).or(display).or_else(stem).unwrap_or_else(|| crate::i18n::tr("Audio session").into());
    Label { app, name }
}

struct Session {
    control: IAudioSessionControl2,
    volume: ISimpleAudioVolume,
    label: Label,
    was_active: bool,
}

impl Session {
    fn levels(&self) -> Option<(f32, bool)> {
        let level = unsafe { self.volume.GetMasterVolume().ok()? };
        let muted = unsafe { self.volume.GetMute().ok()?.as_bool() };
        level.is_finite().then_some((level.clamp(0.0, 1.0), muted))
    }

    fn still(&self, instance: &str) -> bool {
        unsafe { self.control.GetState() }.is_ok_and(|s| s != AudioSessionStateExpired) && session_instance(&self.control).as_deref() == Some(instance)
    }
}

#[implement(IAudioSessionNotification)]
struct Notice(SyncSender<AgileReference<IAudioSessionControl>>);

impl IAudioSessionNotification_Impl for Notice_Impl {
    fn OnSessionCreated(&self, session: Ref<IAudioSessionControl>) -> Result<()> {
        if let Some(session) = session.as_ref()
            && let Ok(reference) = AgileReference::new(session)
        {
            // Never wait for enumeration, the UI, or a full queue in a COM
            // callback. The regular enumeration also picks up new sessions.
            let _ = self.0.try_send(reference);
        }
        Ok(())
    }
}

struct Endpoint {
    id: String,
    manager: IAudioSessionManager2,
    notice: IAudioSessionNotification,
    news: Receiver<AgileReference<IAudioSessionControl>>,
    sessions: BTreeMap<String, Session>,
    by_cohort: BTreeMap<Cohort, MixerId>,
    #[cfg(test)]
    allowed: Option<BTreeSet<String>>,
    #[cfg(test)]
    notified: BTreeSet<String>,
}

impl Endpoint {
    fn new(device: &IMMDevice, id: String) -> Result<Self> {
        let manager: IAudioSessionManager2 = unsafe { device.Activate(CLSCTX_ALL, None)? };
        let (out, news) = mpsc::sync_channel(NEW_SESSIONS);
        let notice: IAudioSessionNotification = Notice(out).into();
        unsafe { manager.RegisterSessionNotification(&notice)? };
        Ok(Self {
            id,
            manager,
            notice,
            news,
            sessions: BTreeMap::new(),
            by_cohort: BTreeMap::new(),
            #[cfg(test)]
            allowed: None,
            #[cfg(test)]
            notified: BTreeSet::new(),
        })
    }

    fn include(&mut self, control: IAudioSessionControl) {
        let Ok(control) = control.cast::<IAudioSessionControl2>() else { return };
        let Some(instance) = session_instance(&control) else { return };
        #[cfg(test)]
        if self.allowed.as_ref().is_some_and(|ids| !ids.contains(&instance)) {
            return;
        }
        let Ok(state) = (unsafe { control.GetState() }) else { return };
        if state == AudioSessionStateExpired {
            return;
        }
        let active = state == AudioSessionStateActive;
        if let Some(known) = self.sessions.get_mut(&instance) {
            if active && !known.was_active {
                known.label = label(&control, &instance, true);
                known.was_active = true;
            }
            return;
        }
        if self.sessions.len() >= MAX_SESSIONS {
            return;
        }
        if let Ok(volume) = control.cast::<ISimpleAudioVolume>() {
            let label = label(&control, &instance, active);
            self.sessions.insert(instance, Session { control, volume, label, was_active: active });
        }
    }

    fn poll(&mut self) -> Result<MixerState> {
        self.sessions.retain(|id, session| session.still(id));
        #[cfg(test)]
        if let Some(allowed) = &self.allowed {
            self.sessions.retain(|id, _| allowed.contains(id));
        }
        // GetCount also enables notifications after registration. Keep
        // notified controls as the enumerator alone can miss a new session.
        let enumeration = unsafe { self.manager.GetSessionEnumerator()? };
        for n in 0..unsafe { enumeration.GetCount()? }.min(MAX_SESSIONS as i32) {
            if let Ok(session) = unsafe { enumeration.GetSession(n) } {
                self.include(session);
            }
        }
        for _ in 0..NEW_SESSIONS {
            let Ok(referral) = self.news.try_recv() else { break };
            if let Ok(session) = referral.resolve() {
                #[cfg(test)]
                if let Some(id) = session.cast::<IAudioSessionControl2>().ok().as_ref().and_then(session_instance)
                    && self.allowed.as_ref().is_some_and(|allowed| allowed.contains(&id))
                {
                    self.notified.insert(id);
                }
                self.include(session);
            }
        }

        let mut grouped: BTreeMap<App, Vec<(&str, &Session)>> = BTreeMap::new();
        for (instance, session) in &self.sessions {
            grouped.entry(session.label.app.clone()).or_default().push((instance, session));
        }
        let previous = std::mem::take(&mut self.by_cohort);
        let mut rows = Vec::with_capacity(grouped.len());
        for (app, sessions) in grouped {
            // Inaccessible members do not silently disappear from a group.
            let Some(levels) = sessions.iter().map(|(_, s)| s.levels()).collect::<Option<Vec<_>>>() else { continue };
            let cohort = Cohort { app, members: sessions.iter().map(|(s, _)| (*s).into()).collect() };
            let id = previous.get(&cohort).copied().unwrap_or_else(MixerId::next);
            let name = sessions[0].1.label.name.clone();
            rows.push(aggregate(id, name, &levels));
            self.by_cohort.insert(cohort, id);
        }
        rows.sort_by_cached_key(|r| (r.name.to_lowercase(), r.id));
        Ok(MixerState { rows, unavailable: false })
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = unsafe { self.manager.UnregisterSessionNotification(&self.notice) };
    }
}

fn aggregate(id: MixerId, name: String, levels: &[(f32, bool)]) -> MixerRow {
    let level = levels.iter().map(|(s, _)| *s).fold(0.0, f32::max);
    let mixed_level = levels.iter().any(|(s, _)| level - s > 0.005);
    let muted = levels.iter().all(|(_, muted)| *muted);
    let mixed_mute = !muted && levels.iter().any(|(_, muted)| *muted);
    MixerRow { id, name, level, muted, mixed_mute, mixed_level }
}

pub(super) struct Mixer {
    enumerator: IMMDeviceEnumerator,
    bound: Option<Endpoint>,
    #[cfg(test)]
    allowed: Option<BTreeSet<String>>,
}

impl Mixer {
    pub(super) fn new() -> Result<Self> {
        let enumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        Ok(Self {
            enumerator,
            bound: None,
            #[cfg(test)]
            allowed: None,
        })
    }

    // Match the endpoint used by Quick Controls' Master and Output picker,
    // even on a computer with different Console and Multimedia devices.
    fn default(&self) -> Result<(IMMDevice, String)> {
        let device = unsafe { self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole)? };
        let id = owned(unsafe { device.GetId()? }).ok_or_else(windows::core::Error::empty)?;
        Ok((device, id))
    }

    pub(super) fn bound_id(&self) -> Option<&str> {
        self.bound.as_ref().map(|endpoint| endpoint.id.as_str())
    }

    pub(super) fn default_is_current(&self) -> bool {
        self.bound_id().is_some_and(|bound| self.default().is_ok_and(|(_, id)| bound == id))
    }

    pub(super) fn poll(&mut self) -> MixerState {
        let snapshot = (|| -> Result<_> {
            let (device, id) = self.default()?;
            if self.bound.as_ref().is_none_or(|b| b.id != id) {
                self.bound = None;
                self.bound = Some(Endpoint::new(&device, id)?);
            }
            let bound = self.bound.as_mut().expect("default output established");
            #[cfg(test)]
            {
                bound.allowed = self.allowed.clone();
            }
            bound.poll()
        })();
        match snapshot {
            Ok(snapshot) => snapshot,
            Err(_) => {
                self.bound = None;
                MixerState::unavailable()
            }
        }
    }

    #[cfg(test)]
    pub(super) fn adjust(&self, id: MixerId, change: Change) -> std::result::Result<MixerRow, ApplyError> {
        self.adjust_while(id, change, || true)
    }

    pub(super) fn adjust_while(&self, id: MixerId, change: Change, live: impl Fn() -> bool) -> std::result::Result<MixerRow, ApplyError> {
        if !live() {
            return Err(ApplyError::Stale);
        }
        let change = change.checked().ok_or(ApplyError::Write)?;
        let Some(bound) = &self.bound else { return Err(ApplyError::Unavailable) };
        let Some((cohort, _)) = bound.by_cohort.iter().find(|(_, shown)| **shown == id) else { return Err(ApplyError::Stale) };
        let (_, default_id) = self.default().map_err(|_| ApplyError::Unavailable)?;
        if default_id != bound.id {
            return Err(ApplyError::Stale);
        }

        // Validate all known members before changing any. Initial enumeration
        // and property reads never call an audio setter.
        let sessions: Vec<_> =
            cohort.members.iter().map(|instance| bound.sessions.get(instance).filter(|s| s.still(instance)).ok_or(ApplyError::Stale)).collect::<std::result::Result<_, _>>()?;
        for (session, instance) in sessions.iter().zip(&cohort.members) {
            if !session.still(instance) || self.default().map_err(|_| ApplyError::Unavailable)?.1 != bound.id || !live() {
                return Err(ApplyError::Stale);
            }
            // The endpoint's master, stream routing, and other sessions
            // are deliberately untouched. Changing the level preserves mute.
            unsafe {
                match change {
                    Change::Level(level) => session.volume.SetMasterVolume(level, std::ptr::null()),
                    Change::Mute(muted) => session.volume.SetMute(muted, std::ptr::null()),
                }
            }
            .map_err(|_| ApplyError::Write)?;
        }
        let levels = sessions.iter().map(|s| s.levels()).collect::<Option<Vec<_>>>().ok_or(ApplyError::Write)?;
        Ok(aggregate(id, sessions[0].label.name.clone(), &levels))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_executable_groups_but_generic_hosts_and_identical_names_do_not() {
        assert_eq!(app_key("a", None, Some(r"C:\Apps\Example\player.exe")), app_key("b", None, Some(r"C:\Apps\Example\player.exe")));
        assert_ne!(app_key("a", None, Some(r"C:\App1\player.exe")), app_key("b", None, Some(r"C:\App2\player.exe")));
        assert_ne!(app_key("a", None, Some(r"C:\Shared\msedgewebview2.exe")), app_key("b", None, Some(r"C:\Shared\msedgewebview2.exe")));
        assert_ne!(app_key("a", Some("Package!One"), None), app_key("b", Some("Package!Two"), None));
    }

    #[test]
    fn mixed_group_levels_and_mutes_are_kept_distinct() {
        let row = aggregate(MixerId::synthetic(1), "fixture".into(), &[(0.25, false), (0.75, true)]);
        assert_eq!(row.level, 0.75);
        assert!(row.mixed_level && row.mixed_mute && !row.muted);
        assert_eq!(Change::Level(1.5).checked(), Some(Change::Level(1.0)));
        assert_eq!(Change::Level(f32::NAN).checked(), None);
        assert_eq!(Change::Mute(true).checked(), Some(Change::Mute(true)));
    }

    #[test]
    fn row_identity_does_not_depend_on_display_order_or_volume() {
        let a = Cohort { app: App::Executable("recording app".into()), members: vec!["instance A".into()] };
        let b = Cohort { app: a.app.clone(), members: vec!["instance B".into()] };
        let known = BTreeMap::from([(a.clone(), MixerId::synthetic(10))]);
        assert_eq!(known.get(&a), Some(&MixerId::synthetic(10)));
        assert_eq!(known.get(&b), None);
    }
}

#[cfg(test)]
mod native_test;
