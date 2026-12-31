//! Putting the app in its folder, taking its place in an update, and
//! removing it. Only for this account: nothing here needs an administrator.

use crate::i18n::{tr, trf};
use std::io::{self, Write};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, SetLastError, HANDLE, HWND, LPARAM, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_DWORD, REG_SZ, RRF_RT_REG_SZ, RegDeleteTreeW, RegGetValueW, RegSetKeyValueW};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, CreateSemaphoreW, EVENT_MODIFY_STATE, OpenEventW, OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_NAME_WIN32, QueryFullProcessImageNameW, ReleaseMutex, SetEvent,
    WaitForMultipleObjects, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_Programs, IShellLinkW, IsUserAnAdmin, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellLink};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowThreadProcessId, SendMessageTimeoutW, SEND_MESSAGE_TIMEOUT_FLAGS, SMTO_BLOCK, SMTO_ABORTIFHUNG};
use windows::core::{GUID, HSTRING, Interface, PCWSTR, PWSTR, w};

use super::former;
use crate::window::notes::DetachedApp;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use super::identity::{self, Outcome};
use crate::events::{WM_APP_SETUP_CLOSE_QUERY, WM_APP_SETUP_CLOSE_REQUEST, SETUP_CLOSE_READY, SETUP_CLOSE_BUSY, SETUP_CLOSE_BLOCKED, SETUP_CLOSE_ACCEPTED, setup_close_gate_name};
use crate::log;
use crate::window::overlay::CLASS_NAME;

pub const EXE: &str = "deskmate.exe";
const NEW: &str = "deskmate.new";
/// What an update took the place of.
const OLD: &str = "deskmate.old";
// A trial's known-good binary belongs to setup, not to the app's ordinary startup cleanup.
const UPDATE_BACKUP: &str = "deskmate.update-backup";
const UPDATE_READY_ENV: &str = "DESKMATE_UPDATE_READY_PID";
const STARTING: Duration = Duration::from_secs(30);
const NAME: &str = "Deskmate";
/// How Windows' list of apps knows it.
const APPS_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Deskmate");
/// The app has this long to end by itself.
const ENDING: Duration = Duration::from_secs(10);

fn known(folder: &GUID) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(folder, KF_FLAG_DEFAULT, None).ok()?;
        let path = p.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(p.0 as *const _));
        path
    }
}

/// Where it was installed before.
/// PixelPerch's place counts too: Deskmate takes it.
fn installed() -> Option<PathBuf> {
    location(APPS_KEY).or_else(|| location(former::APPS_KEY))
}

fn location(key: PCWSTR) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let mut len = size_of_val(&buf) as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, key, w!("InstallLocation"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)) };
    let n = buf.iter().position(|c| *c == 0)?;
    (r.is_ok() && n > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..n])))
}

/// Whether this very copy is the one in Windows' list of apps, so it may
/// offer to remove itself. Asked once.
pub fn is_installed_here() -> bool {
    static HERE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HERE.get_or_init(|| {
        let exe = std::env::current_exe().ok();
        match (exe.as_deref().and_then(Path::parent), installed()) {
            (Some(here), Some(there)) => same_folder(here, &there),
            _ => false,
        }
    })
}

/// Windows' folder names ignore case and a last backslash.
fn same_folder(a: &Path, b: &Path) -> bool {
    let plain = |p: &Path| p.to_string_lossy().trim_end_matches(['\\', '/']).replace('/', "\\").to_lowercase();
    plain(a) == plain(b)
}

pub fn default_dir() -> PathBuf {
    let usual = || known(&FOLDERID_LocalAppData).unwrap_or_else(|| PathBuf::from(r"C:\")).join(r"Programs\Deskmate");
    installed().filter(|d| d.is_absolute()).unwrap_or_else(usual)
}

/// A folder of its own in the one picked.
pub fn folder_in(picked: &Path) -> PathBuf {
    let own = picked.file_name().is_some_and(|n| n.eq_ignore_ascii_case(NAME)) || picked.join(EXE).is_file();
    if own { picked.into() } else { picked.join(NAME) }
}

// Requests that cannot prove both capability and process identity are never
// converted into a quit message, a generic close, or process termination.
const MANUAL: &str = k!("This version cannot be closed safely by Setup. Quit Deskmate from its tray menu, then retry.");
const BUSY: &str = k!("Deskmate is still saving or an editor needs attention. Finish saving or close the draft, then retry.");
const CHANGED: &str = k!("The running Deskmate could not be verified or is restarting. Setup did not replace it.");
const OTHER: &str = k!("Another copy of Deskmate is running from a different folder. Setup did not close it.");
const NATURAL_EXIT_MS: u32 = 1800;

fn running(class: PCWSTR) -> Option<HWND> { unsafe { FindWindowW(class, None) }.ok() }

fn window_pid(w: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(w, Some(&mut pid)) }; pid
}

fn same_program(process: HANDLE, expected: &Path) -> bool {
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    if unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut len) }.is_err() { return false; }
    let Ok(actual) = String::from_utf16(&path[..len as usize]) else { return false; };
    let (Ok(a), Ok(b)) = (std::fs::canonicalize(actual), std::fs::canonicalize(expected)) else { return false; };
    same_folder(&a, &b)
}

fn send_control(w: HWND, message: u32, argument: usize, timeout: u32, flags: SEND_MESSAGE_TIMEOUT_FLAGS) -> Option<usize> {
    let mut reply = 0;
    let ok = unsafe { SendMessageTimeoutW(w,message,WPARAM(argument),LPARAM(0), flags,timeout,Some(&mut reply)) };
    (ok.0 != 0).then_some(reply)
}

enum Consent { Ready, Busy, Blocked, Unknown }
fn consent(value: Option<usize>) -> Consent {
    match value {
        Some(SETUP_CLOSE_READY) => Consent::Ready,
        Some(SETUP_CLOSE_BUSY) => Consent::Busy,
        Some(SETUP_CLOSE_BLOCKED) => Consent::Blocked,
        _ => Consent::Unknown,
    }
}

struct CloseTicket(Handle);
impl CloseTicket {
    fn cancel_or_claimed(&self) -> bool {
        unsafe { WaitForSingleObject(self.0.0, 0) == WAIT_TIMEOUT }
    }
}
impl CloseTicket {
    fn new(pid: u32, deadline: usize) -> Result<Self,String> {
        let name = setup_close_gate_name(pid, deadline);
        unsafe { SetLastError(ERROR_SUCCESS); }
        let h = Handle(unsafe { CreateSemaphoreW(None, 1, 1, &name) }.map_err(|_| tr(CHANGED).to_string())?);
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS { return Err(tr(CHANGED).into()); }
        Ok(Self(h))
    }
}
impl Drop for CloseTicket {
    fn drop(&mut self) {
        // If the recipient has not atomically claimed this request, revoke it.
        unsafe { WaitForSingleObject(self.0.0, 0); }
    }
}

fn end(w: HWND, class: PCWSTR, expected: &Path, current: bool) -> Result<(), String> {
    let pid = window_pid(w);
    if pid == 0 || pid == std::process::id() { return Err(tr(CHANGED).into()); }
    let rights = PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
    let process = Handle(unsafe { OpenProcess(rights, false, pid) }.map_err(|_| tr(CHANGED).to_string())?);
    if !same_program(process.0, expected) { return Err(tr(OTHER).into()); }
    let exited = |ms| unsafe { WaitForSingleObject(process.0, ms) == WAIT_OBJECT_0 };
    let verified = || !exited(0) && running(class) == Some(w) && window_pid(w) == pid;
    let until = Instant::now() + ENDING;
    loop {
        if !verified() { return if exited(NATURAL_EXIT_MS) { Ok(()) } else { Err(tr(CHANGED).into()) }; }
        let answer = if !current { None } else {
            send_control(w, WM_APP_SETUP_CLOSE_QUERY, 0, 750, SMTO_BLOCK | SMTO_ABORTIFHUNG)
        };
        match consent(answer) {
            Consent::Ready => break,
            Consent::Busy if Instant::now() < until => std::thread::sleep(Duration::from_millis(100)),
            Consent::Busy | Consent::Blocked => return Err(tr(BUSY).into()),
            // A legacy in-app update may already have initiated its own
            // guarded Quit. Only observe that exact process; never close it.
            Consent::Unknown => return if exited(NATURAL_EXIT_MS) { Ok(()) } else { Err(tr(MANUAL).into()) },
        }
    }
    if !verified() { return if exited(NATURAL_EXIT_MS) { Ok(()) } else { Err(tr(CHANGED).into()) }; }
    let deadline = (unsafe { GetTickCount64() } as usize).wrapping_add(4000);
    let ticket = CloseTicket::new(pid,deadline)?;
    let answer = if verified() { send_control(w,WM_APP_SETUP_CLOSE_REQUEST,deadline,5000,SMTO_BLOCK) } else { None };
    // If the send timed out while the recipient was already destroying its
    // HWND, only its atomic prior claim plus this exact process's EXIT can
    // confirm shutdown. An unclaimed request is revoked before returning.
    let claimed = ticket.cancel_or_claimed();
    drop(ticket);
    if !committed(answer, claimed) {
        return Err(tr(if matches!(answer, Some(SETUP_CLOSE_BLOCKED) | Some(SETUP_CLOSE_BUSY)) { BUSY } else { CHANGED }).into());
    }
    if !exited(ENDING.as_millis() as u32) { return Err(tr(CHANGED).into()); }
    Ok(())
}

fn committed(answer: Option<usize>, claimed: bool) -> bool {
    claimed && (answer == Some(SETUP_CLOSE_ACCEPTED) || answer.is_none())
}

// The same mutex as main::run: an app that is starting or restarting
// cannot silently enter between verification and the actual replacement.
struct Quiet { _fence: SetupLock, stopped: bool }

fn quiet(dir: &Path, stopped: bool) -> Result<Quiet,String> {
    let h = Handle(unsafe { CreateMutexW(None,false,w!("Local\\Deskmate.Personal.SingleInstance")) }.map_err(|_| tr(CHANGED).to_string())?);
    let wait = unsafe { WaitForSingleObject(h.0, NATURAL_EXIT_MS) };
    if wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED { return Err(tr(CHANGED).into()); }
    let fence = SetupLock(h);
    if running(CLASS_NAME).is_some() || running(former::CLASS_NAME).is_some() { return Err(tr(CHANGED).into()); }
    // A watchdog or already-created restart process can still be mapping the
    // original executable while its visible app has gone. Wait, never kill.
    let exe = dir.join(EXE);
    if exe.try_exists().map_err(|_| tr(CHANGED).to_string())? && patiently(|| free(&exe)).is_err() { return Err(tr(CHANGED).into()); }
    Ok(Quiet { _fence:fence, stopped })
}

fn quit_running(dir: &Path) -> Result<Quiet, String> {
    let current = running(CLASS_NAME);
    let former = running(former::CLASS_NAME);
    if current.is_some() && former.is_some() { return Err(tr(CHANGED).into()); }
    if let Some(w) = current { end(w,CLASS_NAME,&dir.join(EXE),true)?; }
    if let Some(w) = former { end(w,former::CLASS_NAME,&dir.join("pixelperch.exe"),false)?; }
    let stopped = current.is_some() || former.is_some();
    quiet(dir,stopped).map_err(|e| quiescence_error(stopped,e))
}

fn quiescence_error(stopped: bool, reason: String) -> String {
    if stopped {
        format!("{} {reason}", tr("The previous Deskmate process closed safely. No replacement was installed."))
    } else { reason }
}

struct Staged { path: Option<PathBuf>, file: Option<std::fs::File> }
impl Drop for Staged {
    fn drop(&mut self) {
        drop(self.file.take());
        if let Some(path) = &self.path { let _ = std::fs::remove_file(path); }
    }
}
impl Staged {
    fn install(mut self, dir: &Path, backup: &str) -> io::Result<()> {
        drop(self.file.take());
        let path = self.path.as_deref().expect("staged");
        let out = swap(dir, path, backup);
        if out.is_ok() { self.path = None; }
        out
    }
}

/// An exclusive file: refusal cleans ONLY bytes created by this setup.
fn stage(program: &[u8], dir: &Path) -> io::Result<Staged> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(NEW);
    use std::os::windows::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new().write(true).create_new(true).share_mode(1).open(&path)?;
    let mut staged = Staged { path:Some(path), file:Some(file) };
    let file = staged.file.as_mut().expect("created");
    file.write_all(program)?;
    file.sync_all()?;
    Ok(staged)
}


/// Makes what `stage` laid there the app. One that is there (or still
/// running) is moved aside first, and comes back if anything goes wrong.
fn swap(dir: &Path, new: &Path, backup: &str) -> io::Result<()> {
    let (exe, old) = (dir.join(EXE), dir.join(backup));
    // A virus scanner or the program's last moments can hold it.
    let had = exe.is_file();
    if had {
        patiently(|| {
            if backup == OLD {
                let _ = std::fs::remove_file(&old);
            } else if old.try_exists()? {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, "a previous update backup is still present"));
            }
            std::fs::rename(&exe, &old)
        })?;
    }
    if let Err(e) = patiently(|| std::fs::rename(&new, &exe)) {
        if had && let Err(restore) = restore_backup(dir, backup) {
            return Err(io::Error::other(format!("{e}; restoring the original failed: {restore}")));
        }
        return Err(e);
    }
    Ok(())
}

fn restore_backup(dir: &Path, backup: &str) -> io::Result<()> {
    patiently(|| std::fs::rename(dir.join(backup), dir.join(EXE)))
}

pub(super) fn patiently(act: impl Fn() -> io::Result<()>) -> io::Result<()> {
    let since = Instant::now();
    loop {
        match act() {
            Err(_) if since.elapsed() < Duration::from_secs(5) => std::thread::sleep(Duration::from_millis(200)),
            done => return done,
        }
    }
}

/// At the app's start: what it took the place of goes.
pub fn tidy(dir: &Path) {
    let old = dir.join(OLD);
    if !old.exists() {
        return;
    }
    crate::net::spawn("setup-tidy", move || {
        // Its watchdog can take a moment to end.
        if let Err(e) = patiently(|| std::fs::remove_file(&old)) {
            log::debug(&format!("setup: the old version is still there: {e}"));
        }
    });
}

/// This program, as the app or as a setup. Read and written, not copied: the
/// mark of a download would go along.
fn this_as(app: bool) -> Result<Vec<u8>, String> {
    let bytes = std::env::current_exe().and_then(std::fs::read).map_err(|e| trf("This file can't be read: {}", &[&e]))?;
    identity::belonging(&bytes, app)
}

// A reinstall into this app's registered folder is an upgrade, not a first
// install. Under the same setup lock it must verify startup and retain the
// original for rollback; do not re-prompt for optional certificate trust.
fn registered_upgrade(dir: &Path, registered: Option<&Path>) -> bool {
    dir.join(EXE).is_file() && registered.is_some_and(|d| same_folder(dir,d))
}

pub fn install(dir: &Path, notifications: bool) -> Result<Option<Outcome>, String> {
    let _lock = SetupLock::acquire()?;
    if registered_upgrade(dir, location(APPS_KEY).as_deref()) {
        return update_locked(dir).map(|_| None);
    }
    let program = this_as(true)?;
    let unfit = |e: io::Error| trf("It couldn't be put in that folder: {}", &[&e]);
    let staged = stage(&program, dir).map_err(unfit)?;
    let gate = quit_running(dir)?;
    let stopped = gate.stopped;
    if let Err(e) = staged.install(dir, OLD) {
        drop(gate);
        restart_original_if_stopped(dir, stopped);
        return Err(unfit(e));
    }
    former::clear(dir, known(&FOLDERID_Programs).as_deref());
    if let Err(e) = list(dir, program.len()) {
        log::debug(&format!("setup: not in the list of apps: {e}"));
    }
    shortcuts(dir, true);
    let known = notifications.then(|| identity::register(dir, true));
    drop(gate);
    start(dir)?;
    Ok(known)
}

pub(crate) fn check_update_backup(dir: &Path) -> Result<(), String> {
    if dir.join(UPDATE_BACKUP).try_exists().map_err(|e| e.to_string())? {
        return Err(tr("An earlier update backup is still present. Deskmate did not overwrite it.").into());
    }
    Ok(())
}

/// Takes the place of the app only if the replacement confirms startup. Keep
/// the rollback copy separate so neither version's normal startup can remove it.
pub fn update(dir: &Path) -> Result<(), String> {
    let _lock = SetupLock::acquire()?;
    update_locked(dir)
}

fn update_locked(dir: &Path) -> Result<(), String> {
    if is_elevated() {
        return Err("updates must run without administrator rights".into());
    }
    if !dir.join(EXE).is_file() {
        return Err(tr("there is no app to update").into());
    }
    let backup = dir.join(UPDATE_BACKUP);
    let mut stopped = false;
    let done = (|| -> Result<(), String> {
        check_update_backup(dir)?;
        let trial = Trial::new()?;
        let program = this_as(true)?;
        let staged = stage(&program, dir).map_err(|e| e.to_string())?;
        let gate = quit_running(dir)?;
        stopped = gate.stopped;
        staged.install(dir, UPDATE_BACKUP).map_err(|e| e.to_string())?;
        // An already enabled sparse package must be current before launching the app.
        identity::refresh(dir);
        crate::taskmgr::ifeo::refresh_launcher_if_present(dir);
        drop(gate);
        match trial.start(dir) {
            Ok(()) => {}
            Err(TrialFailure::Stopped(error)) => {
                let _fence = quiet(dir,false).map_err(|e| format!("{error}; {e}; backup retained"))?;
                restore_backup(dir, UPDATE_BACKUP).map_err(|e| format!("{error}; restoring the original failed: {e}"))?;
                return Err(error);
            }
            Err(TrialFailure::StillRunning(error)) => return Err(error),
        }
        former::clear(dir, known(&FOLDERID_Programs).as_deref());
        // Copies that were only unpacked aren't in Windows' list.
        if installed().is_some_and(|d| same_folder(&d, dir)) {
            shortcuts(dir, false);
            let _ = list(dir, program.len()).inspect_err(|e| log::debug(&format!("setup: {e}")));
        }
        if let Err(e) = patiently(|| std::fs::remove_file(&backup)) {
            log::debug(&format!("setup: the update backup is still there: {e}"));
        }
        Ok(())
    })();
    if done.is_err() && matches!(backup.try_exists(), Ok(false)) {
        restart_original_if_stopped(dir, stopped);
    }
    done
}

fn restart_original_if_stopped(dir: &Path, stopped: bool) {
    if stopped && dir.join(EXE).is_file() && let Ok(gate) = quiet(dir,false) {
        drop(gate);
        let _ = start(dir).inspect_err(|e| log::debug(&format!("setup: the original app didn't restart: {e}")));
    }
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// All setup modes share one app and its staging files. Keep other helpers
/// out until launch verification, rollback, or removal has finished.
struct SetupLock(Handle);

impl SetupLock {
    fn acquire() -> Result<Self, String> {
        let handle = Handle(unsafe { CreateMutexW(None, false, w!("Local\\Deskmate.Setup")) }.map_err(|e| e.to_string())?);
        let got = unsafe { WaitForSingleObject(handle.0, 0) };
        if got == WAIT_OBJECT_0 || got == WAIT_ABANDONED { Ok(Self(handle)) } else { Err(tr("Deskmate Setup is already running").into()) }
    }
}

impl Drop for SetupLock {
    fn drop(&mut self) {
        let _ = unsafe { ReleaseMutex(self.0.0) };
    }
}

fn ready_name(pid: u32) -> HSTRING {
    HSTRING::from(format!(r"Local\Deskmate.Update.Ready.{pid}"))
}

fn open_ready(pid: u32) -> windows::core::Result<Handle> {
    unsafe { OpenEventW(EVENT_MODIFY_STATE, false, &ready_name(pid)) }.map(Handle)
}

fn trial_pid() -> Option<u32> {
    std::env::var(UPDATE_READY_ENV).ok().and_then(|s| s.parse().ok()).filter(|&pid| pid != 0)
}

pub(crate) fn in_update_trial() -> bool {
    trial_pid().is_some()
}

pub(crate) fn signal_ready() -> bool {
    let Some(pid) = trial_pid() else { return false };
    open_ready(pid).and_then(|ready| unsafe { SetEvent(ready.0) }).inspect_err(|e| log::debug(&format!("setup: couldn't signal update readiness: {e}"))).is_ok()
}

struct Trial {
    pid: u32,
    ready: Handle,
}

enum TrialFailure {
    Stopped(String),
    StillRunning(String),
}

impl Trial {
    fn new() -> Result<Self, String> {
        let pid = std::process::id();
        let ready = Handle(unsafe { CreateEventW(None, true, false, &ready_name(pid)) }.map_err(|e| e.to_string())?);
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            return Err("an update readiness event is already in use".into());
        }
        Ok(Self { pid, ready })
    }

    fn start(&self, dir: &Path) -> Result<(), TrialFailure> {
        let child = Command::new(dir.join(EXE))
            .current_dir(dir)
            .env(UPDATE_READY_ENV, self.pid.to_string())
            .spawn()
            .map_err(|e| TrialFailure::Stopped(format!("the updated app could not start: {e}")))?;
        let process = HANDLE(child.as_raw_handle());
        // If both handles are signaled, Windows returns the first. An already
        // exited app is a failure even if it briefly reported itself ready.
        let result = unsafe { WaitForMultipleObjects(&[process, self.ready.0], false, STARTING.as_millis() as u32) };
        if result.0 == WAIT_OBJECT_0.0 + 1 {
            return Ok(());
        }
        let error = format!("the updated app did not finish starting (wait result {:#x})", result.0);
        if result == WAIT_OBJECT_0 || unsafe { WaitForSingleObject(process, 0) } == WAIT_OBJECT_0 {
            Err(TrialFailure::Stopped(error))
        } else {
            Err(TrialFailure::StillRunning(format!("{error}; the process may still be active. Setup retained the backup and did not terminate it.")))
        }
    }
}

pub(crate) fn is_elevated() -> bool {
    unsafe { IsUserAnAdmin() }.as_bool()
}

/// Starts the app, as the user and not as an administrator.
fn start(dir: &Path) -> Result<(), String> {
    let exe = dir.join(EXE);
    let mut run = if is_elevated() {
        let mut shell = Command::new("explorer.exe");
        shell.arg(&exe);
        shell
    } else {
        Command::new(&exe)
    };
    run.current_dir(dir).spawn().map(|_| ()).map_err(|e| trf("It couldn't be started: {}", &[&e]))
}

fn write(name: &str, text: &str) -> windows::core::Result<()> {
    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, APPS_KEY, &HSTRING::from(name), REG_SZ.0, Some(wide.as_ptr().cast()), size_of_val(&wide[..]) as u32) }.ok()
}

fn write_number(name: &str, n: u32) -> windows::core::Result<()> {
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, APPS_KEY, &HSTRING::from(name), REG_DWORD.0, Some((&raw const n).cast()), 4) }.ok()
}

/// Into Windows' list of installed apps.
fn list(dir: &Path, size: usize) -> windows::core::Result<()> {
    let exe = dir.join(EXE);
    write("DisplayName", NAME)?;
    write("DisplayVersion", env!("CARGO_PKG_VERSION"))?;
    write("Publisher", env!("CARGO_PKG_AUTHORS"))?;
    write("DisplayIcon", &exe.to_string_lossy())?;
    write("InstallLocation", &dir.to_string_lossy())?;
    write("UninstallString", &format!("\"{}\" {}", exe.display(), super::UNINSTALL))?;
    write("URLInfoAbout", crate::update::PAGE)?;
    write_number("EstimatedSize", (size / 1024) as u32)?;
    write_number("NoModify", 1)?;
    write_number("NoRepair", 1)
}

fn link_name(app: Option<DetachedApp>) -> &'static str {
    match app {
        None => "Deskmate.lnk",
        Some(DetachedApp::Notes) => "Deskmate Notes.lnk",
        Some(DetachedApp::Todo) => "Deskmate Todo.lnk",
    }
}

/// Never replace or remove a different shortcut that happens to have our name.
fn owns_shortcut(file: &Path, app: DetachedApp) -> bool {
    let read = || -> windows::core::Result<String> {
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.cast::<IPersistFile>()?.Load(&HSTRING::from(file), windows::Win32::System::Com::STGM_READ)?;
            let store = link.cast::<IPropertyStore>()?;
            Ok(store.GetValue(&crate::platform::win_facts::PKEY_APP_USER_MODEL_ID)?.to_string())
        }
    };
    read().is_ok_and(|id| id == app.app_id())
}

fn shortcuts(dir: &Path, first_install: bool) {
    let Some(programs) = known(&FOLDERID_Programs) else { return };
    for app in DetachedApp::ALL.map(Some).into_iter().chain(first_install.then_some(None)) {
        let name = link_name(app);
        let file = programs.join(name);
        if let Some(kind) = app && file.try_exists().unwrap_or(true) && !owns_shortcut(&file, kind) {
            log::debug(&format!("setup: kept an unrelated {name}"));
            continue;
        }
        if let Err(e) = shortcut(dir, &file, app) {
            log::debug(&format!("setup: {name}: {e}"));
        }
    }
}

fn shortcut(dir: &Path, file: &Path, app: Option<DetachedApp>) -> windows::core::Result<()> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(dir.join(EXE).as_path()))?;
        link.SetWorkingDirectory(&HSTRING::from(dir))?;
        if let Some(app) = app {
            link.SetArguments(&HSTRING::from(app.argument()))?;
            link.SetIconLocation(&HSTRING::from(dir.join(EXE).as_path()), -app.icon_resource())?;
            let label = match app { DetachedApp::Notes => tr("Open full Notes window"), DetachedApp::Todo => tr("Open full Todo window") };
            link.SetDescription(&HSTRING::from(label))?;
            let store: IPropertyStore = link.cast()?;
            store.SetValue(&crate::platform::win_facts::PKEY_APP_USER_MODEL_ID, &app.app_id().into())?;
            store.Commit()?;
        } else {
            link.SetArguments(w!("--settings"))?;
            link.SetDescription(&HSTRING::from(tr("Dynamic Island and dock")))?;
        }
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(file), true)
    }
}

/// Started in the folder that is to go: a copy outside of it does the rest.
/// It stays in the folder for temporary files, which Windows clears.
pub fn leave_and_uninstall() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = exe.parent().ok_or("no folder")?;
    let copy = std::env::temp_dir().join("Deskmate-Uninstall.exe");
    std::fs::write(&copy, this_as(false)?).map_err(|e| e.to_string())?;
    start_setup(&copy, super::UNINSTALL_FROM, dir)
}

/// Starts the setup `exe` from its own folder, to do `what` with `dir`.
pub fn start_setup(exe: &Path, what: &str, dir: &Path) -> Result<(), String> {
    let home = exe.parent().ok_or("no folder")?;
    Command::new(exe).arg(what).arg(dir).current_dir(home).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Takes everything back; settings and history only if `data`.
pub fn uninstall(dir: &Path, data: bool) -> Result<(), String> {
    let _lock = SetupLock::acquire()?;
    if !dir.join(EXE).is_file() {
        return Err(tr("Deskmate isn't in that folder any more").into());
    }
    let _gate = quit_running(dir)?;
    identity::unregister();
    if crate::taskmgr::ifeo::is_installed_for_deskmate() {
        let _ = crate::taskmgr::ifeo::request_system_replace(false);
    }
    if let Err(e) = crate::autostart::remove() {
        log::debug(&format!("setup: {e}"));
    }
    if let Some(programs) = known(&FOLDERID_Programs) {
        for app in DetachedApp::ALL.map(Some).into_iter().chain([None]) {
            let file = programs.join(link_name(app));
            if app.is_none_or(|kind| owns_shortcut(&file, kind)) {
                let _ = std::fs::remove_file(file);
            }
        }
    }
    former::clear(dir, known(&FOLDERID_Programs).as_deref());
    remove_files(dir, data).map_err(|e| trf("Some files are still in use: {}", &[&e]))?;
    let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, APPS_KEY) };
    Ok(())
}

/// Whether nothing runs or holds it.
fn free(exe: &Path) -> io::Result<()> {
    std::fs::OpenOptions::new().write(true).open(exe).map(|_| ())
}

/// Only what is ours; the folder too, if nothing else is in it.
fn remove_files(dir: &Path, data: bool) -> io::Result<()> {
    patiently(|| std::fs::remove_file(dir.join(EXE)))?;
    for left in [OLD, NEW, UPDATE_BACKUP, crate::taskmgr::ifeo::LAUNCHER_EXE] {
        let _ = std::fs::remove_file(dir.join(left));
    }
    let kept = dir.join("data");
    if data && kept.is_dir() {
        patiently(|| std::fs::remove_dir_all(&kept))?;
    }
    let _ = std::fs::remove_dir(dir);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("np-setup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn productivity_shortcuts_round_trip_through_the_shell() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize, STGM_READ};
        let dir = folder("start-links");
        let manifest = include_str!("../../package/store/AppxManifest.xml");
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            for app in DetachedApp::ALL {
                let path = dir.join(link_name(Some(app)));
                shortcut(&dir, &path, None).unwrap();
                assert!(!owns_shortcut(&path, app));
                shortcut(&dir, &path, Some(app)).unwrap();
                assert!(owns_shortcut(&path, app));
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
                link.cast::<IPersistFile>().unwrap().Load(&HSTRING::from(path.as_path()), STGM_READ).unwrap();
                let mut arg = [0u16; 64];
                link.GetArguments(&mut arg).unwrap();
                assert_eq!(String::from_utf16_lossy(&arg).trim_end_matches(char::from(0)), app.argument());
                let mut icon = [0u16; 1024];
                let mut index = 0;
                link.GetIconLocation(&mut icon, &mut index).unwrap();
                assert_eq!(index, -app.icon_resource());
                let id = link.cast::<IPropertyStore>().unwrap().GetValue(&crate::platform::win_facts::PKEY_APP_USER_MODEL_ID).unwrap();
                assert_eq!(id.to_string(), app.app_id());
                assert!(manifest.contains(&format!("uap10:Parameters=\"{}\"", app.argument())));
            }
            CoUninitialize();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_folder_is_the_same_whatever_its_case_or_last_backslash() {
        assert!(same_folder(Path::new(r"C:\Users\A\AppData\Local\Programs\Deskmate"), Path::new(r"c:\users\a\appdata\local\programs\deskmate\")));
        assert!(!same_folder(Path::new(r"D:\Code\target\release"), Path::new(r"D:\Apps\Deskmate")));
    }

    #[test]
    fn it_gets_a_folder_of_its_own() {
        assert_eq!(folder_in(Path::new(r"D:\Apps")), Path::new(r"D:\Apps\Deskmate"));
        assert_eq!(folder_in(Path::new(r"D:\")), Path::new(r"D:\Deskmate"));
        assert_eq!(folder_in(Path::new(r"D:\Apps\deskmate")), Path::new(r"D:\Apps\deskmate"));
        let d = folder("own");
        std::fs::write(d.join(EXE), "x").unwrap();
        assert_eq!(folder_in(&d), d);
        let _ = std::fs::remove_dir_all(&d);
    }

    fn put(program: &[u8], dir: &Path) -> io::Result<()> {
        stage(program, dir).and_then(|staged| staged.install(dir, OLD))
    }

    #[test]
    fn a_folder_it_cant_be_in_shows_before_anything_is_closed() {
        let d = folder("unfit");
        std::fs::write(d.join("file"), "x").unwrap();
        assert!(stage(b"one", &d.join("file").join("Deskmate")).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_new_version_takes_the_place_and_settings_stay() {
        let d = folder("put").join("Deskmate");
        put(b"one", &d).unwrap();
        std::fs::create_dir_all(d.join("data")).unwrap();
        std::fs::write(d.join("data").join("config.toml"), "theme").unwrap();
        put(b"two", &d).unwrap();
        assert_eq!(std::fs::read(d.join(EXE)).unwrap(), b"two");
        assert_eq!(std::fs::read(d.join("data").join("config.toml")).unwrap(), b"theme");
        tidy(&d);
        patiently(|| if d.join(OLD).exists() { Err(io::ErrorKind::ResourceBusy.into()) } else { Ok(()) }).unwrap();
        assert!(!d.join(NEW).exists());
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }

    #[test]
    fn a_failed_trial_can_restore_the_backup_without_changing_settings() {
        let d = folder("trial");
        std::fs::write(d.join(EXE), "working").unwrap();
        std::fs::write(d.join("settings"), "keep").unwrap();
        stage(b"replacement", &d).unwrap().install(&d, UPDATE_BACKUP).unwrap();
        assert_eq!(std::fs::read(d.join(UPDATE_BACKUP)).unwrap(), b"working");
        assert_eq!(std::fs::read(d.join(EXE)).unwrap(), b"replacement");
        assert!(check_update_backup(&d).is_err());
        restore_backup(&d, UPDATE_BACKUP).unwrap();
        assert_eq!(std::fs::read(d.join(EXE)).unwrap(), b"working");
        assert_eq!(std::fs::read(d.join("settings")).unwrap(), b"keep");
        assert!(!d.join(UPDATE_BACKUP).exists());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn only_a_readiness_signal_releases_the_startup_wait() {
        let trial = Trial::new().unwrap();
        assert_ne!(unsafe { WaitForSingleObject(trial.ready.0, 0) }, WAIT_OBJECT_0);
        let child_event = open_ready(trial.pid).unwrap();
        unsafe { SetEvent(child_event.0) }.unwrap();
        assert_eq!(unsafe { WaitForSingleObject(trial.ready.0, 0) }, WAIT_OBJECT_0);
    }

    #[test]
    fn only_existing_registered_install_uses_the_verified_upgrade_path() {
        let d = folder("setup-route");
        assert!(!registered_upgrade(&d,Some(&d)), "missing app: ordinary first install");
        std::fs::write(d.join(EXE), b"installed").unwrap();
        assert!(registered_upgrade(&d,Some(&d)));
        assert!(!registered_upgrade(&d,None), "unregistered portable copy not silently promoted to update");
        assert!(!registered_upgrade(&d,Some(&d.join("other"))), "different install location");
        assert_eq!(quiescence_error(false,"busy".into()), "busy");
        assert!(quiescence_error(true,"busy".into()).contains(tr("The previous Deskmate process closed safely. No replacement was installed.")));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn refusal_cleans_only_our_stage_and_preserves_foreign_stage_live_binary_and_data() {
        let d = folder("cleanup-refusal");
        std::fs::write(d.join(EXE), b"original").unwrap();
        std::fs::write(d.join("draft"), b"keep").unwrap();
        std::fs::write(d.join(NEW), b"unrelated stage").unwrap();
        assert!(stage(b"new", &d).is_err());
        assert_eq!(std::fs::read(d.join(NEW)).unwrap(), b"unrelated stage");
        std::fs::remove_file(d.join(NEW)).unwrap();
        let ours = stage(b"candidate",&d).unwrap();
        assert!(d.join(NEW).is_file());
        drop(ours); // legacy/cancel/save refusal before swap
        assert!(!d.join(NEW).exists() && !d.join(OLD).exists());
        assert_eq!(std::fs::read(d.join(EXE)).unwrap(),b"original");
        assert_eq!(std::fs::read(d.join("draft")).unwrap(),b"keep");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn only_receiver_claim_with_ack_or_uncertain_send_may_wait_for_exit() {
        assert!(matches!(consent(None), Consent::Unknown));
        assert!(matches!(consent(Some(0)), Consent::Unknown));
        assert!(matches!(consent(Some(SETUP_CLOSE_BUSY)), Consent::Busy));
        assert!(matches!(consent(Some(SETUP_CLOSE_BLOCKED)), Consent::Blocked));
        assert!(matches!(consent(Some(SETUP_CLOSE_READY)), Consent::Ready));
        for claimed in [true,false] {
            for denied in [0,SETUP_CLOSE_READY,SETUP_CLOSE_BUSY,SETUP_CLOSE_BLOCKED] {
                assert!(!committed(Some(denied), claimed));
            }
        }
        assert!(!committed(None,false) && !committed(Some(SETUP_CLOSE_ACCEPTED),false));
        assert!(committed(Some(SETUP_CLOSE_ACCEPTED),true) && committed(None,true));
    }

    #[test]
    fn stalled_or_restarting_image_is_not_writable_and_no_replacement_is_installed() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = folder("in-use");
        let path = d.join(EXE);
        std::fs::write(&path,b"stable").unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
        let pending = stage(b"replacement",&d).unwrap();
        assert!(free(&path).is_err());
        drop(pending);
        drop(held);
        assert_eq!(std::fs::read(&path).unwrap(),b"stable");
        assert!(!d.join(NEW).exists());
        std::fs::remove_dir_all(d).unwrap();
    }


    #[test]
    fn removing_leaves_what_isnt_ours() {
        let fill = |d: &Path| {
            std::fs::create_dir_all(d.join("data")).unwrap();
            std::fs::write(d.join(EXE), "x").unwrap();
            std::fs::write(d.join("data").join("a"), "x").unwrap();
        };
        let d = folder("remove");
        fill(&d);
        std::fs::write(d.join(crate::taskmgr::ifeo::LAUNCHER_EXE), "x").unwrap();
        remove_files(&d, false).unwrap();
        assert!(d.join("data").join("a").exists() && !d.join(EXE).exists() && !d.join(crate::taskmgr::ifeo::LAUNCHER_EXE).exists());
        fill(&d);
        std::fs::write(d.join("mine.txt"), "x").unwrap();
        remove_files(&d, true).unwrap();
        assert!(d.join("mine.txt").exists() && !d.join("data").exists());
        std::fs::remove_file(d.join("mine.txt")).unwrap();
        fill(&d);
        remove_files(&d, true).unwrap();
        assert!(!d.exists());
    }
}

#[cfg(test)]
#[path = "install_native_fixture.rs"]
mod install_native_fixture;
