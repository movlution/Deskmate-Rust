//! Restore Explorer's taskbar independently if Deskmate exits unexpectedly.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, OpenProcess, PROCESS_SYNCHRONIZE, ReleaseMutex, SYNCHRONIZATION_ACCESS_RIGHTS, SetEvent,
    WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::{HSTRING, w};

use super::explorer;
use crate::log;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Owner {
    pub pid: u32,
    pub generation: u64,
}

impl Owner {
    fn fresh() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self { pid: std::process::id(), generation: NEXT.fetch_add(1, Ordering::Relaxed) }
    }

    fn event(&self, kind: &str) -> HSTRING {
        HSTRING::from(format!(r"Local\Deskmate.Taskbar.{}.{}.{kind}", self.pid, self.generation))
    }
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Serializes tasks that read or mutate Explorer's state across overlapping
/// process lifetimes; a new owner must not race the previous watchdog.
pub(super) struct ShellLock(Handle);

impl ShellLock {
    pub(super) fn acquire(wait_ms: u32) -> Result<Self, String> {
        let guard = Handle(unsafe { CreateMutexW(None, false, w!("Local\\Deskmate.TaskbarRecovery")) }.map_err(|e| e.to_string())?);
        let result = unsafe { WaitForSingleObject(guard.0, wait_ms) };
        if result == WAIT_OBJECT_0 || result == WAIT_ABANDONED { Ok(Self(guard)) } else { Err(format!("taskbar recovery lock unavailable ({:#x})", result.0)) }
    }
}

impl Drop for ShellLock {
    fn drop(&mut self) {
        let _ = unsafe { ReleaseMutex(self.0.0) };
    }
}

pub struct Request {
    owner: Owner,
    path: PathBuf,
}

pub fn watchdog_pid(args: &[String]) -> Option<Request> {
    let [_, flag, pid, generation, path] = args else { return None };
    if flag != "--watchdog" {
        return None;
    }
    let owner = Owner { pid: pid.parse().ok()?, generation: generation.parse().ok()? };
    let path = PathBuf::from(path);
    (owner.pid != 0 && owner.generation != 0 && path.is_absolute() && path.file_name().is_some_and(|n| n == "taskbar-hidden.txt")).then_some(Request { owner, path })
}

/// Held by the only Deskmate dock allowed to hide Explorer. Drop ends the
/// child after a clean restore; retry hands it an incomplete restore.
pub(super) struct Watchdog {
    owner: Owner,
    child: Option<Child>,
    ready: Handle,
    recover: Handle,
    started: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Readiness {
    Waiting,
    Ready,
    Failed,
}

fn readiness(acknowledged: bool, running: bool, age: Duration) -> Readiness {
    if !running {
        Readiness::Failed
    } else if acknowledged {
        Readiness::Ready
    } else if age < Duration::from_millis(1500) {
        Readiness::Waiting
    } else {
        Readiness::Failed
    }
}

impl Watchdog {
    pub(super) fn start(path: &Path) -> Result<Self, String> {
        let owner = Owner::fresh();
        let ready = Handle(unsafe { CreateEventW(None, true, false, &owner.event("Ready")) }.map_err(|e| e.to_string())?);
        let recover = Handle(unsafe { CreateEventW(None, true, false, &owner.event("Recover")) }.map_err(|e| e.to_string())?);
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let child = Command::new(exe)
            .arg("--watchdog")
            .arg(owner.pid.to_string())
            .arg(owner.generation.to_string())
            .arg(path)
            .spawn()
            .map_err(|e| format!("watchdog failed to start: {e}"))?;
        Ok(Self { owner, child: Some(child), ready, recover, started: Instant::now() })
    }

    pub(super) fn readiness(&mut self) -> Readiness {
        let acknowledged = unsafe { WaitForSingleObject(self.ready.0, 0) } == WAIT_OBJECT_0;
        readiness(acknowledged, self.running(), self.started.elapsed())
    }

    pub(super) fn owner(&self) -> Owner {
        self.owner
    }

    pub(super) fn running(&mut self) -> bool {
        self.child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }

    pub(super) fn retry(mut self) {
        // Even if signaling fails, the unowned child still waits for our exit.
        if let Err(e) = unsafe { SetEvent(self.recover.0) } {
            log::debug(&format!("watchdog: failed to request an earlier retry: {e}"));
        }
        self.child.take();
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // The process handle is released on Drop. Don't wait on the UI
            // thread for the terminating process to finish.
            let _ = child.kill();
        }
    }
}

pub fn run(Request { owner, path }: Request) {
    let wait = || unsafe {
        let process = Handle(OpenProcess(PROCESS_SYNCHRONIZE, false, owner.pid)?);
        let recover = Handle(OpenEventW(SYNCHRONIZATION_ACCESS_RIGHTS(PROCESS_SYNCHRONIZE.0), false, &owner.event("Recover"))?);
        let ready = Handle(OpenEventW(EVENT_MODIFY_STATE, false, &owner.event("Ready"))?);
        SetEvent(ready.0)?;
        let result = WaitForMultipleObjects(&[process.0, recover.0], false, INFINITE);
        Ok::<_, windows::core::Error>((result == WAIT_OBJECT_0 || result.0 == WAIT_OBJECT_0.0 + 1).then_some(process))
    };
    match wait() {
        Ok(Some(_process)) => explorer::recover_later(&path, Some(owner)),
        Ok(None) => log::debug("watchdog: waiting for Deskmate failed"),
        Err(e) => log::debug(&format!("watchdog: initialization failed: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_live_watchdog_with_a_real_acknowledgement_is_ready() {
        assert_eq!(readiness(false, true, Duration::from_millis(0)), Readiness::Waiting);
        assert_eq!(readiness(false, true, Duration::from_millis(1500)), Readiness::Failed);
        assert_eq!(readiness(true, false, Duration::from_millis(0)), Readiness::Failed);
        assert_eq!(readiness(true, true, Duration::from_millis(0)), Readiness::Ready);
    }

    #[test]
    fn watchdog_requires_an_owner_generation_and_absolute_marker_path() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let path = r"C:\data\taskbar-hidden.txt";
        let req = watchdog_pid(&a(&["x.exe", "--watchdog", "42", "1", path])).unwrap();
        assert_eq!(req.owner, Owner { pid: 42, generation: 1 });
        assert!(watchdog_pid(&a(&["x.exe", "--watchdog", "42"])).is_none());
        assert!(watchdog_pid(&a(&["x.exe", "--watchdog", "0", "1", path])).is_none());
        assert!(watchdog_pid(&a(&["x.exe", "--watchdog", "42", "1", "taskbar-hidden.txt"])).is_none());
        assert!(watchdog_pid(&a(&["x.exe", "--settings"])).is_none());
    }
}
