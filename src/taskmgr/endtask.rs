//! Ending an app: the confirm -> polite close -> force flow (pure), the
//! Win32 calls that carry it out, and async action dispatch for the full
//! Deskmate Task Manager window.

use std::collections::HashMap;

use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, SW_SHOWNORMAL, WM_CLOSE};
use windows::core::{BOOL, w};

use super::calc::ProcId;
use super::services::{self, ServiceOp};
use super::startup::{self, StartupItem};
use super::users;
use crate::events::{AppEvent, EventSender};
use crate::i18n::{tr, trf};
use crate::platform::process::{self, PriorityClass};

/// How long a polite close may take before Force end is offered.
pub const FORCE_AFTER_MS: u64 = 3000;

#[derive(Clone, Debug, PartialEq)]
pub enum EndState {
    Idle,
    Confirm { key: String },
    Closing { key: String, since_ms: u64 },
    OfferForce { key: String },
    Unavailable { key: String },
    Done,
}

#[derive(Clone, Debug, PartialEq)]
pub enum EndEvent {
    Request(String),
    Confirm,
    Force,
    Cancel,
    Tick,
    AllExited,
    CannotVerify,
}

pub fn end_step(s: &EndState, ev: EndEvent, now_ms: u64) -> EndState {
    use EndState::*;
    match (s, ev) {
        (_, EndEvent::Cancel) => Idle,
        (_, EndEvent::Request(key)) => Confirm { key },
        (Confirm { key }, EndEvent::Confirm) => Closing { key: key.clone(), since_ms: now_ms },
        (Closing { key, since_ms }, EndEvent::Tick) if now_ms.saturating_sub(*since_ms) >= FORCE_AFTER_MS => OfferForce { key: key.clone() },
        (OfferForce { key }, EndEvent::Force) => Closing { key: key.clone(), since_ms: now_ms },
        (Confirm { .. } | Closing { .. } | OfferForce { .. } | Unavailable { .. }, EndEvent::AllExited) => Done,
        (Confirm { key } | Closing { key, .. } | OfferForce { key }, EndEvent::CannotVerify) => Unavailable { key: key.clone() },
        (Done, EndEvent::Tick) => Idle,
        (other, _) => other.clone(),
    }
}

/// The key of the row the flow is about, if any.
pub fn target(s: &EndState) -> Option<&str> {
    match s {
        EndState::Confirm { key } | EndState::Closing { key, .. } | EndState::OfferForce { key } | EndState::Unavailable { key } => Some(key),
        EndState::Idle | EndState::Done => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Liveness {
    Alive,
    Exited,
    Unknown,
}

/// Feedback returned by async full Task Manager actions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionFeedback {
    Success(String),
    Error(String),
    NeedsElevation { message: String, tool: String, args: String },
}

/// Async commands executed off the UI thread for the full Task Manager window.
#[derive(Clone, Debug)]
pub enum ProcessCmd {
    EndTask { name: String, procs: Vec<ProcId>, force: bool },
    EndTree { name: String, procs: Vec<ProcId> },
    Restart { name: String, procs: Vec<ProcId>, exe_path: String },
    Suspend { name: String, procs: Vec<ProcId>, suspend: bool },
    SetPriority { name: String, procs: Vec<ProcId>, priority: PriorityClass },
    SetAffinity { name: String, id: ProcId, mask: usize },
    SetEfficiency { name: String, procs: Vec<ProcId>, enable: bool },
    OpenLocation(String),
    Properties(String),
    SearchOnline(String),
    RunNewTask { cmdline: String, elevated: bool },
    Elevate { tool: String, args: String },
    StartupToggle { item: StartupItem, enable: bool },
    ServiceControl { name: String, op: ServiceOp },
    SessionControl { session_id: u32, logoff: bool },
    SetSystemReplace(bool),
}

/// Encodes a query string into a safe HTTPS search URL for "Search online".
pub fn search_online_url(query: &str) -> String {
    let mut encoded = String::with_capacity(query.len() + 16);
    for b in query.trim().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => encoded.push(b as char),
            b' ' => encoded.push('+'),
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    format!("https://www.bing.com/search?q={encoded}")
}

/// Runs a Task Manager command on a background thread and posts its feedback.
pub fn dispatch_action(cmd: ProcessCmd, tx: EventSender, generation: u64) {
    crate::net::spawn("taskmgr-action", move || {
        let feedback = execute_cmd(cmd);
        tx.send(AppEvent::FullTaskActionResult { generation, feedback });
    });
}

fn execute_cmd(cmd: ProcessCmd) -> ActionFeedback {
    match cmd {
        ProcessCmd::EndTask { name, procs, force } => {
            if force {
                match force_end(&procs) {
                    Ok(()) => ActionFeedback::Success(trf("Ended {}", &[&name])),
                    Err(Liveness::Unknown) => ActionFeedback::Error(trf("Couldn't end {}. Try running as administrator.", &[&name])),
                    Err(_) => ActionFeedback::Error(trf("{} has already exited.", &[&name])),
                }
            } else {
                match polite_close(&procs) {
                    Ok(n) if n > 0 => ActionFeedback::Success(trf("Asked {} to close.", &[&name])),
                    Ok(_) => match force_end(&procs) {
                        Ok(()) => ActionFeedback::Success(trf("Ended {}", &[&name])),
                        Err(_) => ActionFeedback::Error(trf("Couldn't end {}. Try running as administrator.", &[&name])),
                    },
                    Err(_) => ActionFeedback::Error(trf("Couldn't end {}. Try running as administrator.", &[&name])),
                }
            }
        }
        ProcessCmd::EndTree { name, procs } => match force_end(&procs) {
            Ok(()) => ActionFeedback::Success(trf("Ended process tree for {}", &[&name])),
            Err(_) => ActionFeedback::Error(trf("Couldn't end {}. Try running as administrator.", &[&name])),
        },
        ProcessCmd::Restart { name, procs, exe_path } => {
            if exe_path.trim().is_empty() {
                return ActionFeedback::Error(tr("Windows couldn't start that program.").into());
            }
            if let Err(err) = force_end(&procs) {
                return restart_end_failure(&name, err);
            }
            // Wait briefly for single-instance apps to release locks/mutexes before relaunching.
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(2_000);
            while std::time::Instant::now() < deadline {
                if liveness(&procs) == Liveness::Exited {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            if liveness(&procs) == Liveness::Alive {
                return ActionFeedback::Error(trf("Couldn't end {}. Try running as administrator.", &[&name]));
            }
            let cmdline = process::quote_windows_arg(&exe_path);
            match process::run_command(&cmdline, false) {
                Ok(()) => ActionFeedback::Success(trf("Restarted {}", &[&name])),
                Err(e) => ActionFeedback::Error(tr(e.as_str()).to_string()),
            }
        }
        ProcessCmd::Suspend { name, procs, suspend } => {
            let mut ok = 0usize;
            let mut last_err = String::new();
            for id in procs {
                match process::set_suspended(id, suspend) {
                    Ok(()) => ok += 1,
                    Err(e) => last_err = e,
                }
            }
            if ok > 0 {
                let msg = if suspend { trf("Suspended {}", &[&name]) } else { trf("Resumed {}", &[&name]) };
                ActionFeedback::Success(msg)
            } else {
                ActionFeedback::Error(tr(&last_err).to_string())
            }
        }
        ProcessCmd::SetPriority { name, procs, priority } => {
            let mut ok = 0usize;
            let mut last_err = String::new();
            for id in procs {
                match process::set_priority(id, priority) {
                    Ok(()) => ok += 1,
                    Err(e) => last_err = e,
                }
            }
            if ok > 0 {
                ActionFeedback::Success(trf("Set priority of {} to {}", &[&name, &tr(priority.label_key())]))
            } else {
                ActionFeedback::Error(tr(&last_err).to_string())
            }
        }
        ProcessCmd::SetAffinity { name, id, mask } => match process::set_affinity(id, mask) {
            Ok(()) => ActionFeedback::Success(trf("Updated processor affinity for {}", &[&name])),
            Err(e) => ActionFeedback::Error(tr(&e).to_string()),
        },
        ProcessCmd::SetEfficiency { name, procs, enable } => {
            let mut ok = 0usize;
            let mut last_err = String::new();
            for id in procs {
                match process::set_efficiency_mode(id, enable) {
                    Ok(()) => ok += 1,
                    Err(e) => last_err = e,
                }
            }
            if ok > 0 {
                let msg = if enable { trf("Turned Efficiency mode on for {}", &[&name]) } else { trf("Turned Efficiency mode off for {}", &[&name]) };
                ActionFeedback::Success(msg)
            } else {
                ActionFeedback::Error(tr(&last_err).to_string())
            }
        }
        ProcessCmd::OpenLocation(path) => {
            if crate::platform::shell::show_in_folder(&path) {
                ActionFeedback::Success(tr("Opened file location.").into())
            } else {
                ActionFeedback::Error(tr("Couldn't open that file location.").into())
            }
        }
        ProcessCmd::Properties(path) => {
            if process::open_file_properties(&path) {
                ActionFeedback::Success(tr("Opened file properties.").into())
            } else {
                ActionFeedback::Error(tr("Couldn't open file properties.").into())
            }
        }
        ProcessCmd::SearchOnline(query) => {
            crate::platform::shell::open_target(&search_online_url(&query));
            ActionFeedback::Success(tr("Opened search in browser.").into())
        }
        ProcessCmd::RunNewTask { cmdline, elevated } => match process::run_command(&cmdline, elevated) {
            Ok(()) => ActionFeedback::Success(tr("Task started.").into()),
            Err(e) => ActionFeedback::Error(tr(&e).to_string()),
        },
        ProcessCmd::Elevate { tool, args } => match process::launch_elevated_system_tool_wait(&tool, &args) {
            Ok(()) => ActionFeedback::Success(tr("Command sent with administrator permission.").into()),
            Err(e) => ActionFeedback::Error(tr(&e).to_string()),
        },
        ProcessCmd::StartupToggle { item, enable } => startup::set_startup_enabled(&item, enable),
        ProcessCmd::ServiceControl { name, op } => services::control_service(&name, op),
        ProcessCmd::SessionControl { session_id, logoff } => users::control_session(session_id, logoff),
        ProcessCmd::SetSystemReplace(enable) => match super::ifeo::request_system_replace(enable) {
            Ok(()) => ActionFeedback::Success(if enable {
                tr("Deskmate now replaces Windows Task Manager on Ctrl+Shift+Esc.").into()
            } else {
                tr("Restored default Windows Task Manager.").into()
            }),
            Err(e) => ActionFeedback::Error(tr(&e).to_string()),
        },
    }
}

fn restart_end_failure(name: &str, err: Liveness) -> ActionFeedback {
    match err {
        Liveness::Exited => ActionFeedback::Error(trf("{} has already exited.", &[&name])),
        Liveness::Alive | Liveness::Unknown => ActionFeedback::Error(trf("Couldn't end {}. Try running as administrator.", &[&name])),
    }
}

/// A handle stays held across validation and action, not just the numeric PID.
struct Process(HANDLE);
impl Drop for Process {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn open_same(id: ProcId, access: windows::Win32::System::Threading::PROCESS_ACCESS_RIGHTS) -> Result<Process, Liveness> {
    // Never target our own process or the system/idle IDs, even if called with stale UI data.
    if id.pid <= 4 || id.pid == std::process::id() || id.create_time == 0 {
        return Err(Liveness::Unknown);
    }
    let handle = match unsafe { OpenProcess(access | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, id.pid) } {
        Ok(h) => Process(h),
        Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Err(Liveness::Exited),
        Err(_) => return Err(Liveness::Unknown),
    };
    let (mut created, mut a, mut b, mut c) = Default::default();
    if unsafe { GetProcessTimes(handle.0, &mut created, &mut a, &mut b, &mut c) }.is_err() {
        return Err(Liveness::Unknown);
    }
    if filetime(created) != id.create_time {
        return Err(Liveness::Exited);
    }
    match unsafe { WaitForSingleObject(handle.0, 0) } {
        WAIT_TIMEOUT => Ok(handle),
        WAIT_OBJECT_0 => Err(Liveness::Exited),
        _ => Err(Liveness::Unknown),
    }
}

/// Refuse the entire destructive group if any exact member cannot be verified.
/// An exited member is harmless and skipped, never substituted by a new PID owner.
fn verified(procs: &[ProcId], access: windows::Win32::System::Threading::PROCESS_ACCESS_RIGHTS) -> Result<HashMap<u32, Process>, Liveness> {
    let mut out = HashMap::new();
    for &id in procs {
        match open_same(id, access) {
            Ok(p) => {
                out.insert(id.pid, p);
            }
            Err(Liveness::Exited) => {}
            Err(_) => return Err(Liveness::Unknown),
        }
    }
    Ok(out)
}

fn combine_liveness(states: impl IntoIterator<Item = Liveness>) -> Liveness {
    let mut found_alive = false;
    for state in states {
        if state == Liveness::Unknown {
            return Liveness::Unknown;
        }
        found_alive |= state == Liveness::Alive;
    }
    if found_alive { Liveness::Alive } else { Liveness::Exited }
}

pub fn liveness(procs: &[ProcId]) -> Liveness {
    combine_liveness(procs.iter().map(|&id| match open_same(id, PROCESS_QUERY_LIMITED_INFORMATION) {
        Ok(_) => Liveness::Alive,
        Err(state) => state,
    }))
}

fn filetime(f: FILETIME) -> u64 {
    (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64
}

/// Asks every visible top-level window of these processes to close (the app
/// can still show its own "save changes?" prompt). Returns how many were asked.
pub fn polite_close(procs: &[ProcId]) -> Result<usize, Liveness> {
    let members = verified(procs, PROCESS_QUERY_LIMITED_INFORMATION)?;
    struct Search {
        pids: std::collections::HashSet<u32>,
        found: Vec<(HWND, u32, u32)>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        let s = unsafe { &mut *(lp.0 as *mut Search) };
        let mut pid = 0u32;
        let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if tid != 0 && s.pids.contains(&pid) && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            s.found.push((hwnd, pid, tid));
        }
        BOOL(1)
    }
    let mut s = Search { pids: members.keys().copied().collect(), found: Vec::new() };
    let mut asked = 0;
    unsafe {
        if EnumWindows(Some(each), LPARAM(&mut s as *mut Search as isize)).is_err() {
            return Err(Liveness::Unknown);
        }
        for &(h, pid, tid) in &s.found {
            let mut actual_pid = 0;
            let actual_tid = GetWindowThreadProcessId(h, Some(&mut actual_pid));
            if actual_pid == pid
                && actual_tid == tid
                && IsWindowVisible(h).as_bool()
                && members.get(&pid).is_some_and(|p| WaitForSingleObject(p.0, 0) == WAIT_TIMEOUT)
            {
                PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)).map_err(|_| Liveness::Unknown)?;
                asked += 1;
            }
        }
    }
    Ok(asked)
}

/// Terminates the processes that are still the ones we sampled.
pub fn force_end(procs: &[ProcId]) -> Result<(), Liveness> {
    let members = verified(procs, PROCESS_TERMINATE)?;
    for process in members.values() {
        match unsafe { WaitForSingleObject(process.0, 0) } {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => unsafe { TerminateProcess(process.0, 1) }.map_err(|_| Liveness::Unknown)?,
            _ => return Err(Liveness::Unknown),
        }
    }
    Ok(())
}

/// The ProcId of a running process (pid + creation time).
#[cfg(test)]
fn proc_id(pid: u32) -> Option<ProcId> {
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let (mut created, mut a, mut b, mut c) = Default::default();
    let ok = unsafe { GetProcessTimes(h, &mut created, &mut a, &mut b, &mut c) }.is_ok();
    unsafe {
        let _ = CloseHandle(h);
    }
    ok.then(|| ProcId { pid, create_time: filetime(created) })
}

pub fn open_task_manager() {
    unsafe { ShellExecuteW(None, w!("open"), w!("taskmgr.exe"), None, None, SW_SHOWNORMAL) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn closing(at: u64) -> EndState {
        EndState::Closing { key: "notepad.exe".into(), since_ms: at }
    }

    #[test]
    fn search_online_url_escapes_special_characters() {
        assert_eq!(search_online_url("my app.exe & more"), "https://www.bing.com/search?q=my+app.exe+%26+more");
    }

    #[test]
    fn restart_end_failure_never_reports_success() {
        assert_eq!(
            restart_end_failure("App", Liveness::Unknown),
            ActionFeedback::Error("Couldn't end App. Try running as administrator.".into())
        );
        assert_eq!(
            restart_end_failure("App", Liveness::Alive),
            ActionFeedback::Error("Couldn't end App. Try running as administrator.".into())
        );
        assert_eq!(restart_end_failure("App", Liveness::Exited), ActionFeedback::Error("App has already exited.".into()));
    }

    #[test]
    fn access_unknown_is_not_exited_even_with_other_live_or_gone_members() {
        use Liveness::*;
        assert_eq!(combine_liveness([Exited, Exited]), Exited);
        assert_eq!(combine_liveness([Exited, Alive]), Alive);
        assert_eq!(combine_liveness([Alive, Unknown]), Unknown);
        assert_eq!(combine_liveness([Exited, Unknown]), Unknown);
        let s = end_step(&EndState::Confirm { key: "qa".into() }, EndEvent::CannotVerify, 0);
        assert_eq!(s, EndState::Unavailable { key: "qa".into() });
        assert_eq!(end_step(&s, EndEvent::Confirm, 0), s);
        assert_eq!(end_step(&s, EndEvent::Force, 0), s);
    }

    #[test]
    fn request_then_confirm_enters_closing() {
        let s = end_step(&EndState::Idle, EndEvent::Request("notepad.exe".into()), 0);
        assert_eq!(s, EndState::Confirm { key: "notepad.exe".into() });
        assert_eq!(end_step(&s, EndEvent::Confirm, 500), closing(500));
    }

    #[test]
    fn closing_offers_force_after_3s() {
        assert_eq!(end_step(&closing(1000), EndEvent::Tick, 3999), closing(1000));
        assert_eq!(end_step(&closing(1000), EndEvent::Tick, 4000), EndState::OfferForce { key: "notepad.exe".into() });
    }

    #[test]
    fn force_restarts_the_wait() {
        let offer = EndState::OfferForce { key: "notepad.exe".into() };
        assert_eq!(end_step(&offer, EndEvent::Force, 9000), closing(9000));
    }

    #[test]
    fn all_exited_finishes() {
        assert_eq!(end_step(&closing(0), EndEvent::AllExited, 10), EndState::Done);
        let offer = EndState::OfferForce { key: "notepad.exe".into() };
        assert_eq!(end_step(&offer, EndEvent::AllExited, 10), EndState::Done);
        assert_eq!(end_step(&EndState::Done, EndEvent::Tick, 20), EndState::Idle);
    }

    #[test]
    fn cancel_returns_idle_from_any_state() {
        let states = [EndState::Idle, EndState::Confirm { key: "a".into() }, closing(0), EndState::OfferForce { key: "a".into() }, EndState::Done];
        for s in states {
            assert_eq!(end_step(&s, EndEvent::Cancel, 1), EndState::Idle, "{s:?}");
        }
    }

    #[test]
    fn request_for_other_row_resets() {
        let s = end_step(&closing(0), EndEvent::Request("chrome.exe".into()), 5);
        assert_eq!(s, EndState::Confirm { key: "chrome.exe".into() });
    }

    #[test]
    fn stray_events_leave_state_alone() {
        assert_eq!(end_step(&EndState::Idle, EndEvent::Confirm, 0), EndState::Idle);
        assert_eq!(end_step(&EndState::Idle, EndEvent::AllExited, 0), EndState::Idle);
        let c = EndState::Confirm { key: "a".into() };
        assert_eq!(end_step(&c, EndEvent::Force, 0), c);
    }

    #[test]
    #[ignore]
    fn live_polite_and_forced_end() {
        use std::process::Command;
        use std::time::Duration;
        let id = |child: &std::process::Child| proc_id(child.id()).expect("process times");

        let mut np = Command::new("notepad.exe").spawn().unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        let n = polite_close(&[id(&np)]);
        let _ = np.wait();
        println!("asked {n:?} notepad window(s)");

        let mut ping = Command::new("ping.exe").args(["-n", "60", "127.0.0.1"]).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let pid = id(&ping);
        assert_eq!(polite_close(&[pid]), Ok(0), "a console child has no window of its own");
        assert_eq!(liveness(&[pid]), Liveness::Alive);
        force_end(&[pid]).unwrap();
        let _ = ping.wait();
        assert_eq!(liveness(&[pid]), Liveness::Exited);
        assert_eq!(liveness(&[ProcId { pid: pid.pid, create_time: 1 }]), Liveness::Exited);
    }
}
