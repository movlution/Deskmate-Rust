#![windows_subsystem = "windows"]

#[macro_use]
mod i18n;
mod ai;
mod app;
mod autostart;
mod calendar;
mod clipboard;
mod controls;
mod notes;
mod notifications;
mod config;
mod events;
mod hex;
mod kept;
mod layout;
mod log;
mod monitors;
mod music;
mod net;
mod panels;
mod platform;
mod settings;
mod shelf;
mod setup;
mod store;
mod support;
mod switcher;
mod taskbar;
mod time;
mod popups;
mod presence;
mod preview;
mod render;
mod screentime;
mod search;
mod taskmgr;
mod tools;
mod todo;
mod ui;
mod update;
mod wallpaper;
mod widgets;
mod window;
#[cfg(test)]
mod arch_tests;

use windows::Win32::Foundation::{CloseHandle, HANDLE, LPARAM, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::Win32::System::WinRT::{CreateDispatcherQueueController, DQTAT_COM_STA, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, DispatchMessageW, FindWindowW, GetMessageW, MSG, PostMessageW, TranslateMessage};
use windows::System::DispatcherQueueController;
use windows::core::{Result, w};

fn main() {
    if let Err(e) = run() {
        log::debug(&format!("fatal: {e}"));
        std::process::exit(1);
    }
}

/// What windows with glass need on their thread. Keep it while they are there.
pub fn ui_thread() -> Result<DispatcherQueueController> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        // Drag-out of clipboard items needs OLE on the UI thread.
        windows::Win32::System::Ole::OleInitialize(None)?;
        // The compositor needs a DispatcherQueue on this (UI) thread.
        CreateDispatcherQueueController(DispatcherQueueOptions {
            dwSize: size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_STA,
        })
    }
}

const RESTART_AFTER_EXIT: &str = "--restart-after-exit";
const RESTART_WAIT_MS: u32 = 15_000;

/// Keep exclusive ownership through the app's destruction, including Explorer restore.
struct InstanceMutex {
    handle: HANDLE,
    owned: bool,
}

impl Drop for InstanceMutex {
    fn drop(&mut self) {
        unsafe {
            if self.owned {
                let _ = ReleaseMutex(self.handle);
            }
            let _ = CloseHandle(self.handle);
        }
    }
}

/// If the successor cannot start, keep the old instance. If quit cannot be
/// queued, cancel the successor while it is still waiting on our mutex.
fn restart_handoff<T>(
    spawn: impl FnOnce() -> std::result::Result<T, String>,
    quit: impl FnOnce() -> std::result::Result<(), String>,
    cancel: impl FnOnce(&mut T),
) -> std::result::Result<(), String> {
    let mut successor = spawn()?;
    if let Err(error) = quit() {
        cancel(&mut successor);
        return Err(error);
    }
    Ok(())
}

fn restart_process(post_quit: impl FnOnce() -> Result<()>) -> std::result::Result<(), String> {
    restart_handoff(
        || {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            std::process::Command::new(exe).arg(RESTART_AFTER_EXIT).spawn().map_err(|e| e.to_string())
        },
        || post_quit().map_err(|e| e.to_string()),
        |child| {
            let _ = child.kill();
        },
    )
}

fn is_taskmgr_launch(args: &[String]) -> bool {
    args.iter().any(|a| {
        if a == "--taskmgr" {
            return true;
        }
        let lower = a.trim_matches('"').to_ascii_lowercase();
        lower == "taskmgr.exe" || lower.ends_with(r"\taskmgr.exe") || lower.ends_with("/taskmgr.exe")
    })
}

fn show_mode(args: &[String]) -> usize {
    use window::notes::DetachedApp;
    if args.iter().any(|a| a == "--settings") { return 1; }
    if is_taskmgr_launch(args) { return 2; }
    DetachedApp::ALL.into_iter().find(|app| args.iter().skip(1).any(|a| a == app.argument())).map_or(0, DetachedApp::show_code)
}

fn run() -> Result<()> {
    // `deskmate.exe --settings` opens the Settings window.
    let args: Vec<String> = std::env::args().collect();
    // `deskmate.exe --watchdog <pid>` restores Windows' taskbar if that
    // process dies while it is hidden. Not a second instance of the app.
    if let Some(pid) = taskbar::watchdog::watchdog_pid(&args) {
        taskbar::watchdog::run(pid);
        return Ok(());
    }
    if platform::keyhook::dispatch_raw_helper(&args) { return Ok(()); }
    if window::cursor::dispatch(&args) { return Ok(()); }
    // Installing, updating, removing.
    let exe = std::env::current_exe().unwrap_or_default();
    if let Some(job) = setup::job(&exe, &args[1.min(args.len())..]) {
        let (cfg, _) = config::ConfigHolder::startup(config::read_text());
        i18n::apply(&cfg.current.general.language);
        std::process::exit(setup::run(job));
    }
    let settings = args.iter().any(|a| a == "--settings");
    let mode = show_mode(&args);
    if taskmgr::ifeo::is_launcher_exe(&exe) {
        let mode = if settings { 1 } else { 2 };
        if let Ok(existing) = unsafe { FindWindowW(window::overlay::CLASS_NAME, None) } {
            unsafe {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = PostMessageW(Some(existing), events::WM_APP_SHOW, WPARAM(mode), LPARAM(0));
            }
            return Ok(());
        }
        let main_exe = exe.with_file_name("deskmate.exe");
        if main_exe.is_file() {
            let arg = if settings { "--settings" } else { "--taskmgr" };
            let _ = std::process::Command::new(&main_exe).arg(arg).spawn();
            return Ok(());
        }
    }
    let restart = args.iter().any(|a| a == RESTART_AFTER_EXIT);
    unsafe {
        let mut instance = InstanceMutex { handle: CreateMutexW(None, false, w!("Local\\Deskmate.Personal.SingleInstance"))?, owned: false };
        match WaitForSingleObject(instance.handle, if restart { RESTART_WAIT_MS } else { 0 }) {
            WAIT_OBJECT_0 | WAIT_ABANDONED => instance.owned = true,
            WAIT_TIMEOUT => {
                if restart {
                    log::debug("restart: the previous instance is still running");
                } else if let Ok(existing) = FindWindowW(window::overlay::CLASS_NAME, None) {
                    let _ = AllowSetForegroundWindow(ASFW_ANY);
                    let _ = PostMessageW(Some(existing), events::WM_APP_SHOW, WPARAM(mode), LPARAM(0));
                }
                return Ok(());
            }
            _ => return Err(windows::core::Error::from_thread()),
        }

        let _queue = ui_thread()?;
        // A run that ended without restoring Windows' taskbar left a marker.
        // The packaged marker's folder needs COM, initialized by ui_thread().
        taskbar::explorer::recover_at_startup();
        store::come_back_after_updates();

        let hwnd = window::overlay::create()?;
        let (tx, rx) = events::EventSender::new(hwnd);
        let (cfg, cfg_err) = config::ConfigHolder::startup(config::read_text());
        i18n::apply(&cfg.current.general.language);
        let app = app::App::new(cfg, cfg_err, tx, rx)?;
        window::overlay::attach(hwnd, Box::new(app));
        update::mark_ready();
        if mode != 0 {
            let _ = PostMessageW(Some(hwnd), events::WM_APP_SHOW, WPARAM(mode), LPARAM(0));
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{is_taskmgr_launch, restart_handoff};
    use std::cell::RefCell;

    #[test]
    fn start_commands_are_distinct_and_exact() {
        for (arg, code) in [("--notes", 3), ("--todo", 4), ("--settings", 1), ("--taskmgr", 2), ("--notes.txt", 0), ("", 0)] {
            assert_eq!(super::show_mode(&["deskmate.exe".into(), arg.into()]), code);
        }
    }

    #[test]
    fn taskmgr_launch_recognizes_flag_and_ifeo_paths() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(is_taskmgr_launch(&a(&["deskmate.exe", "--taskmgr"])));
        assert!(is_taskmgr_launch(&a(&["deskmate.exe", r"C:\Windows\System32\Taskmgr.exe"])));
        assert!(is_taskmgr_launch(&a(&["deskmate.exe", r#""C:/Windows/System32/taskmgr.exe""#])));
        assert!(is_taskmgr_launch(&a(&["deskmate.exe", "taskmgr.exe"])));
        assert!(!is_taskmgr_launch(&a(&["deskmate.exe"])));
        assert!(!is_taskmgr_launch(&a(&["deskmate.exe", "--settings"])));
        assert!(!is_taskmgr_launch(&a(&["deskmate.exe", "mytaskmgr.exe"])));
        assert!(crate::taskmgr::ifeo::is_launcher_exe(std::path::Path::new(r"E:\Apps\Deskmate\deskmate-taskmgr.exe")));
        assert!(!crate::taskmgr::ifeo::is_launcher_exe(std::path::Path::new(r"E:\Apps\Deskmate\deskmate.exe")));
    }

    #[test]
    fn restart_does_not_quit_if_the_replacement_cannot_start() {
        let result = restart_handoff::<()>(|| Err("spawn failed".into()), || panic!("must keep running"), |_| panic!("no child to cancel"));
        assert_eq!(result, Err("spawn failed".into()));
    }

    #[test]
    fn restart_cancels_the_waiting_child_if_quit_cannot_be_queued() {
        let steps = RefCell::new(Vec::new());
        let result = restart_handoff(
            || {
                steps.borrow_mut().push("start");
                Ok(())
            },
            || {
                steps.borrow_mut().push("quit");
                Err("queue failed".into())
            },
            |_| steps.borrow_mut().push("cancel"),
        );
        assert_eq!(result, Err("queue failed".into()));
        assert_eq!(steps.into_inner(), ["start", "quit", "cancel"]);
    }
}
