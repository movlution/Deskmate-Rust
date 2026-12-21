//! Putting the app in its folder, taking its place in an update, and
//! removing it. Only for this account: nothing here needs an administrator.

use crate::i18n::{tr, trf};
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, WAIT_ABANDONED, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_DWORD, REG_SZ, RRF_RT_REG_SZ, RegDeleteTreeW, RegGetValueW, RegSetKeyValueW};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, OpenEventW, OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, ReleaseMutex, SetEvent, TerminateProcess,
    WaitForMultipleObjects, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_Programs, IShellLinkW, IsUserAnAdmin, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowThreadProcessId, PostMessageW};
use windows::core::{GUID, HSTRING, Interface, PCWSTR, w};

use super::former;
use super::identity::{self, Outcome};
use crate::events::WM_APP_QUIT;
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

/// Ends the running app, wherever it was started from.
/// Deskmate, or PixelPerch as it was called before.
fn quit_running() -> Result<(), String> {
    for class in [CLASS_NAME, former::CLASS_NAME] {
        if let Ok(app) = unsafe { FindWindowW(class, None) } {
            end(app, class).map_err(|e| trf("Deskmate is still running and couldn't be closed: {}", &[&e]))?;
        }
    }
    Ok(())
}

fn end(app: HWND, class: PCWSTR) -> windows::core::Result<()> {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(app, Some(&mut pid));
        let process = match OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, pid) {
            Ok(p) => p,
            // It has ended meanwhile.
            Err(_) if FindWindowW(class, None).is_err() => return Ok(()),
            Err(e) => return Err(e),
        };
        let _ = PostMessageW(Some(app), WM_APP_QUIT, WPARAM(0), LPARAM(0));
        let mut done = Ok(());
        if WaitForSingleObject(process, ENDING.as_millis() as u32) != WAIT_OBJECT_0 {
            done = TerminateProcess(process, 1);
            WaitForSingleObject(process, 2000);
        }
        let _ = CloseHandle(process);
        done
    }
}

/// Lays `program` ready in `dir`. Whatever is wrong with the folder shows
/// here, before the running app is closed.
fn stage(program: &[u8], dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(NEW), program)
}

/// Makes what `stage` laid there the app. One that is there (or still
/// running) is moved aside first, and comes back if anything goes wrong.
fn swap(dir: &Path, backup: &str) -> io::Result<()> {
    let (exe, new, old) = (dir.join(EXE), dir.join(NEW), dir.join(backup));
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
        let _ = std::fs::remove_file(&new);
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

pub fn install(dir: &Path, notifications: bool) -> Result<Option<Outcome>, String> {
    let _lock = SetupLock::acquire()?;
    let program = this_as(true)?;
    let unfit = |e: io::Error| trf("It couldn't be put in that folder: {}", &[&e]);
    stage(&program, dir).map_err(unfit)?;
    quit_running()?;
    if let Err(e) = swap(dir, OLD) {
        // The one that was closed goes on.
        if let Some(d) = installed().filter(|d| d.join(EXE).is_file()) {
            let _ = start(&d);
        }
        return Err(unfit(e));
    }
    former::clear(dir, known(&FOLDERID_Programs).as_deref());
    if let Err(e) = list(dir, program.len()) {
        log::debug(&format!("setup: not in the list of apps: {e}"));
    }
    if let Err(e) = shortcut(dir) {
        log::debug(&format!("setup: no shortcut: {e}"));
    }
    let known = notifications.then(|| identity::register(dir, true));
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
    if is_elevated() {
        return Err("updates must run without administrator rights".into());
    }
    if !dir.join(EXE).is_file() {
        return Err(tr("there is no app to update").into());
    }
    let backup = dir.join(UPDATE_BACKUP);
    let done = (|| -> Result<(), String> {
        check_update_backup(dir)?;
        let trial = Trial::new()?;
        let program = this_as(true)?;
        stage(&program, dir).map_err(|e| e.to_string())?;
        quit_running()?;
        swap(dir, UPDATE_BACKUP).map_err(|e| e.to_string())?;
        // An already enabled sparse package must be current before launching the app.
        identity::refresh(dir);
        match trial.start(dir) {
            Ok(()) => {}
            Err(TrialFailure::Stopped(error)) => {
                restore_backup(dir, UPDATE_BACKUP).map_err(|e| format!("{error}; restoring the original failed: {e}"))?;
                return Err(error);
            }
            Err(TrialFailure::StillRunning(error)) => return Err(error),
        }
        former::clear(dir, known(&FOLDERID_Programs).as_deref());
        // Copies that were only unpacked aren't in Windows' list.
        if installed().is_some_and(|d| same_folder(&d, dir)) {
            let _ = list(dir, program.len()).inspect_err(|e| log::debug(&format!("setup: {e}")));
        }
        if let Err(e) = patiently(|| std::fs::remove_file(&backup)) {
            log::debug(&format!("setup: the update backup is still there: {e}"));
        }
        Ok(())
    })();
    if done.is_err() && matches!(backup.try_exists(), Ok(false)) {
        let _ = start(dir).inspect_err(|e| log::debug(&format!("setup: the original app didn't restart: {e}")));
    }
    done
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
        let mut child = Command::new(dir.join(EXE))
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
        if result == WAIT_OBJECT_0 || stop_trial(&mut child, process) {
            Err(TrialFailure::Stopped(error))
        } else {
            Err(TrialFailure::StillRunning(format!("{error}; the app couldn't be stopped, so the backup was retained")))
        }
    }
}

fn stop_trial(child: &mut Child, process: HANDLE) -> bool {
    if unsafe { WaitForSingleObject(process, 0) } == WAIT_OBJECT_0 {
        return true;
    }
    let _ = child.kill();
    unsafe { WaitForSingleObject(process, 2000) == WAIT_OBJECT_0 }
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

fn shortcut_file() -> Option<PathBuf> {
    known(&FOLDERID_Programs).map(|d| d.join("Deskmate.lnk"))
}

/// In the Start menu. The app has no window to show, so it opens Settings.
fn shortcut(dir: &Path) -> windows::core::Result<()> {
    let Some(file) = shortcut_file() else { return Ok(()) };
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(dir.join(EXE).as_path()))?;
        link.SetArguments(w!("--settings"))?;
        link.SetWorkingDirectory(&HSTRING::from(dir))?;
        link.SetDescription(&HSTRING::from(tr("Dynamic Island and dock")))?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(file.as_path()), true)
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
    quit_running()?;
    // All or nothing: its watchdog, or a scanner, can still hold it.
    if let Err(e) = patiently(|| free(&dir.join(EXE))) {
        let _ = start(dir);
        return Err(trf("Deskmate is still in use: {}", &[&e]));
    }
    identity::unregister();
    if let Err(e) = crate::autostart::remove() {
        log::debug(&format!("setup: {e}"));
    }
    if let Some(link) = shortcut_file() {
        let _ = std::fs::remove_file(link);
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
    for left in [OLD, NEW, UPDATE_BACKUP] {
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
        stage(program, dir).and_then(|_| swap(dir, OLD))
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
        stage(b"replacement", &d).unwrap();
        swap(&d, UPDATE_BACKUP).unwrap();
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
    fn a_running_program_can_be_replaced() {
        let d = folder("running");
        std::fs::copy(r"C:\Windows\System32\PING.EXE", d.join(EXE)).unwrap();
        let mut child = Command::new(d.join(EXE)).args(["-n", "30", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        let busy = free(&d.join(EXE)).is_err();
        let done = put(b"new", &d);
        let _ = child.kill();
        let _ = child.wait();
        done.unwrap();
        assert!(busy && free(&d.join(EXE)).is_ok());
        assert_eq!(std::fs::read(d.join(EXE)).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&d);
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
        remove_files(&d, false).unwrap();
        assert!(d.join("data").join("a").exists() && !d.join(EXE).exists());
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
