//! Windows process snapshot, executable path, elevation, version description,
//! process tuning controls, and System32 lookup primitives shared across system features.

use std::ffi::c_void;

use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, ERROR_CANCELLED, FILETIME, NTSTATUS, STATUS_INFO_LENGTH_MISMATCH, UNICODE_STRING, WAIT_OBJECT_0};
use windows::Win32::Security::{
    GetTokenInformation, LookupAccountSidW, SID_NAME_USE, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenUser,
};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::SystemInformation::{
    GetSystemDirectoryW, IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64, IMAGE_FILE_MACHINE_I386, IMAGE_FILE_MACHINE_UNKNOWN,
};
use windows::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetExitCodeProcess, GetPriorityClass, GetProcessAffinityMask, GetProcessInformation,
    GetProcessTimes, HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, IsWow64Process2, NORMAL_PRIORITY_CLASS, OpenProcess, OpenProcessToken,
    PROCESS_ACCESS_RIGHTS, PROCESS_CREATION_FLAGS, PROCESS_NAME_WIN32, PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_STATE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, PROCESS_SUSPEND_RESUME, PROCESS_TERMINATE,
    ProcessPowerThrottling, QueryFullProcessImageNameW, REALTIME_PRIORITY_CLASS, SetPriorityClass, SetProcessAffinityMask, SetProcessInformation, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{SEE_MASK_INVOKEIDLIST, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, SW_HIDE, SW_SHOWNORMAL};
use windows::core::{HSTRING, PCWSTR, PWSTR, s, w};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct ProcId {
    pub pid: u32,
    pub create_time: u64,
}

#[derive(Clone, Debug, Default)]
pub struct ProcRaw {
    pub id: ProcId,
    pub parent_pid: u32,
    pub image: String,
    /// Verified full image path from the same process creation identity.
    pub path: Option<String>,
    pub cpu_100ns: u64,
    pub private_ws: u64,
    pub working_set: u64,
    pub commit_bytes: u64,
    pub threads: u32,
    pub handles: u32,
    pub session_id: u32,
    #[allow(dead_code)]
    pub base_priority: i32,
    pub io_read_bytes: u64,
    pub io_write_bytes: u64,
    pub suspended: bool,
}

/// Full documented x64 head of SYSTEM_PROCESS_INFORMATION (256 bytes).
/// windows-rs hides several fields inside `Reserved*`.
#[repr(C)]
struct SpiHead {
    next_entry_offset: u32,
    number_of_threads: u32,
    working_set_private_size: i64,
    hard_fault_count: u32,
    number_of_threads_high_watermark: u32,
    cycle_time: u64,
    create_time: i64,
    user_time: i64,
    kernel_time: i64,
    image_name: UNICODE_STRING,
    base_priority: i32,
    unique_process_id: usize,
    inherited_from_unique_process_id: usize,
    handle_count: u32,
    session_id: u32,
    unique_process_key: usize,
    peak_virtual_size: usize,
    virtual_size: usize,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_page_count: usize,
    read_operation_count: i64,
    write_operation_count: i64,
    other_operation_count: i64,
    read_transfer_count: i64,
    write_transfer_count: i64,
    other_transfer_count: i64,
}

#[repr(C)]
struct SysThreadInfo {
    kernel_time: i64,
    user_time: i64,
    create_time: i64,
    wait_time: u32,
    start_address: *mut c_void,
    unique_process: usize,
    unique_thread: usize,
    priority: i32,
    base_priority: i32,
    context_switches: u32,
    thread_state: u32,
    wait_reason: u32,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::offset_of!(SpiHead, image_name) == 56);
    assert!(std::mem::offset_of!(SpiHead, unique_process_id) == 80);
    assert!(std::mem::offset_of!(SpiHead, inherited_from_unique_process_id) == 88);
    assert!(std::mem::offset_of!(SpiHead, handle_count) == 96);
    assert!(std::mem::offset_of!(SpiHead, session_id) == 100);
    assert!(std::mem::offset_of!(SpiHead, working_set_size) == 144);
    assert!(std::mem::offset_of!(SpiHead, pagefile_usage) == 184);
    assert!(std::mem::offset_of!(SpiHead, private_page_count) == 200);
    assert!(std::mem::offset_of!(SpiHead, read_transfer_count) == 232);
    assert!(std::mem::offset_of!(SpiHead, write_transfer_count) == 240);
    assert!(size_of::<SpiHead>() == 256);
    assert!(size_of::<SysThreadInfo>() == 80);
};

/// Win32 process priority classes shown in Task Manager Details.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum PriorityClass {
    Realtime,
    High,
    AboveNormal,
    Normal,
    BelowNormal,
    Idle,
}

impl PriorityClass {
    pub const ALL: [PriorityClass; 6] = [
        PriorityClass::Realtime,
        PriorityClass::High,
        PriorityClass::AboveNormal,
        PriorityClass::Normal,
        PriorityClass::BelowNormal,
        PriorityClass::Idle,
    ];

    pub fn from_win32(v: u32) -> Option<Self> {
        match v {
            x if x == REALTIME_PRIORITY_CLASS.0 => Some(Self::Realtime),
            x if x == HIGH_PRIORITY_CLASS.0 => Some(Self::High),
            x if x == ABOVE_NORMAL_PRIORITY_CLASS.0 => Some(Self::AboveNormal),
            x if x == NORMAL_PRIORITY_CLASS.0 => Some(Self::Normal),
            x if x == BELOW_NORMAL_PRIORITY_CLASS.0 => Some(Self::BelowNormal),
            x if x == IDLE_PRIORITY_CLASS.0 => Some(Self::Idle),
            _ => None,
        }
    }

    pub fn to_win32(self) -> PROCESS_CREATION_FLAGS {
        match self {
            Self::Realtime => REALTIME_PRIORITY_CLASS,
            Self::High => HIGH_PRIORITY_CLASS,
            Self::AboveNormal => ABOVE_NORMAL_PRIORITY_CLASS,
            Self::Normal => NORMAL_PRIORITY_CLASS,
            Self::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS,
            Self::Idle => IDLE_PRIORITY_CLASS,
        }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Realtime => k!("Realtime"),
            Self::High => k!("High"),
            Self::AboveNormal => k!("Above normal"),
            Self::Normal => k!("Normal"),
            Self::BelowNormal => k!("Below normal"),
            Self::Idle => k!("Low"),
        }
    }
}

/// Reusable buffer for a single-syscall process snapshot.
#[derive(Default)]
pub struct ProcReader {
    buf: Vec<u64>,
}

impl ProcReader {
    /// Every process except the System Idle Process (pid 0).
    pub fn read(&mut self) -> Vec<ProcRaw> {
        if self.buf.is_empty() {
            self.buf = vec![0; 64 * 1024];
        }
        loop {
            let bytes = (self.buf.len() * 8) as u32;
            let mut needed = 0u32;
            let st = unsafe { NtQuerySystemInformation(SystemProcessInformation, self.buf.as_mut_ptr().cast(), bytes, &mut needed) };
            if st == STATUS_INFO_LENGTH_MISMATCH {
                self.buf = vec![0; (needed as usize + 64 * 1024) / 8];
                continue;
            }
            if st.is_err() {
                return Vec::new();
            }
            return unsafe { parse_spi(self.buf.as_ptr().cast(), bytes as usize) };
        }
    }
}

unsafe fn parse_spi(base: *const u8, len: usize) -> Vec<ProcRaw> {
    const THREAD_STATE_WAIT: u32 = 5;
    const WAIT_REASON_SUSPENDED: u32 = 5;

    let mut out = Vec::with_capacity(400);
    let mut off = 0usize;
    loop {
        if off + size_of::<SpiHead>() > len {
            break;
        }
        let e = unsafe { &*(base.add(off) as *const SpiHead) };
        let entry_end = if e.next_entry_offset == 0 {
            len
        } else {
            off.saturating_add(e.next_entry_offset as usize).min(len)
        };
        let pid = e.unique_process_id as u32;
        if pid != 0 {
            let name = &e.image_name;
            let image = if name.Buffer.is_null() || name.Length == 0 {
                if pid == 4 { "System".to_string() } else { String::new() }
            } else {
                let s = unsafe { std::slice::from_raw_parts(name.Buffer.0, name.Length as usize / 2) };
                String::from_utf16_lossy(s)
            };
            let threads_count = e.number_of_threads as usize;
            let threads_start = off + size_of::<SpiHead>();
            let threads_bytes = threads_count.saturating_mul(size_of::<SysThreadInfo>());
            let suspended = if threads_count > 0 && threads_start.saturating_add(threads_bytes) <= entry_end {
                let slice = unsafe { std::slice::from_raw_parts(base.add(threads_start) as *const SysThreadInfo, threads_count) };
                slice.iter().all(|t| t.thread_state == THREAD_STATE_WAIT && t.wait_reason == WAIT_REASON_SUSPENDED)
            } else {
                false
            };
            out.push(ProcRaw {
                id: ProcId { pid, create_time: e.create_time as u64 },
                parent_pid: e.inherited_from_unique_process_id as u32,
                image,
                path: None,
                cpu_100ns: e.kernel_time.saturating_add(e.user_time).max(0) as u64,
                private_ws: e.working_set_private_size.max(0) as u64,
                working_set: e.working_set_size as u64,
                commit_bytes: e.pagefile_usage.max(e.private_page_count) as u64,
                threads: e.number_of_threads,
                handles: e.handle_count,
                session_id: e.session_id,
                base_priority: e.base_priority,
                io_read_bytes: e.read_transfer_count.max(0) as u64,
                io_write_bytes: e.write_transfer_count.max(0) as u64,
                suspended,
            });
        }
        if e.next_entry_offset == 0 || entry_end <= off {
            break;
        }
        off = entry_end;
    }
    out
}

pub(crate) fn filetime_u64(f: FILETIME) -> u64 {
    (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64
}

struct HandleGuard(windows::Win32::Foundation::HANDLE);
impl Drop for HandleGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Opens a process and verifies its creation time matches `id`.
/// When `protect_self` is true, refuses system/idle PIDs and our own PID.
fn open_verified(id: ProcId, access: PROCESS_ACCESS_RIGHTS, protect_self: bool) -> Result<HandleGuard, String> {
    if protect_self && (id.pid <= 4 || id.pid == std::process::id() || id.create_time == 0) {
        return Err(k!("This process cannot be modified.").into());
    }
    if id.pid == 0 {
        return Err(k!("This process cannot be modified.").into());
    }
    let h = unsafe { OpenProcess(access | PROCESS_QUERY_LIMITED_INFORMATION, false, id.pid) }
        .map_err(|e| if e.code() == ERROR_ACCESS_DENIED.to_hresult() { k!("Access denied. Try running as administrator.").to_string() } else { e.message() })?;
    let guard = HandleGuard(h);
    if id.create_time != 0 {
        let (mut created, mut a, mut b, mut c) = Default::default();
        if unsafe { GetProcessTimes(guard.0, &mut created, &mut a, &mut b, &mut c) }.is_err() || filetime_u64(created) != id.create_time {
            return Err(k!("The process has already exited.").into());
        }
    }
    Ok(guard)
}

/// Full Win32 path of a process's exe (`None` for protected processes).
pub fn exe_path(pid: u32) -> Option<String> {
    exe_path_for(pid, None)
}

/// Process path verified against a snapshot creation time.
pub fn exe_path_same(id: ProcId) -> Option<String> {
    exe_path_for(id.pid, Some(id.create_time))
}

fn exe_path_for(pid: u32, expected: Option<u64>) -> Option<String> {
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let guard = HandleGuard(h);
    if let Some(expected) = expected {
        let (mut created, mut a, mut b, mut c) = Default::default();
        if unsafe { GetProcessTimes(guard.0, &mut created, &mut a, &mut b, &mut c) }.is_err() || filetime_u64(created) != expected {
            return None;
        }
    }
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe { QueryFullProcessImageNameW(guard.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.ok()?;
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

/// True when we are denied `PROCESS_TERMINATE` (elevated or another user).
pub fn needs_admin(pid: u32) -> bool {
    match unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) } {
        Ok(h) => {
            unsafe {
                let _ = CloseHandle(h);
            }
            false
        }
        Err(e) => e.code() == ERROR_ACCESS_DENIED.to_hresult(),
    }
}

/// Fail-closed elevation check verified against a snapshot creation time.
pub fn needs_admin_same(id: ProcId) -> bool {
    match unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, false, id.pid) } {
        Ok(h) => {
            let guard = HandleGuard(h);
            let (mut created, mut a, mut b, mut c) = Default::default();
            let same = unsafe { GetProcessTimes(guard.0, &mut created, &mut a, &mut b, &mut c) }.is_ok() && filetime_u64(created) == id.create_time;
            !same
        }
        Err(_) => true,
    }
}

/// Account name owning the verified process (`None` if denied or exited).
pub fn process_user(id: ProcId) -> Option<String> {
    let proc_h = open_verified(id, PROCESS_QUERY_LIMITED_INFORMATION, false).ok()?;
    let mut token = windows::Win32::Foundation::HANDLE::default();
    unsafe { OpenProcessToken(proc_h.0, TOKEN_QUERY, &mut token) }.ok()?;
    let tok_guard = HandleGuard(token);

    let mut needed = 0u32;
    let _ = unsafe { GetTokenInformation(tok_guard.0, TokenUser, None, 0, &mut needed) };
    if needed == 0 || needed > 64 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; needed as usize];
    unsafe { GetTokenInformation(tok_guard.0, TokenUser, Some(buf.as_mut_ptr().cast()), needed, &mut needed) }.ok()?;
    let user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };

    let mut name_len = 128u32;
    let mut dom_len = 128u32;
    let mut name_buf = vec![0u16; name_len as usize];
    let mut dom_buf = vec![0u16; dom_len as usize];
    let mut use_kind = SID_NAME_USE::default();
    unsafe {
        LookupAccountSidW(
            PCWSTR::null(),
            user.User.Sid,
            Some(PWSTR(name_buf.as_mut_ptr())),
            &mut name_len,
            Some(PWSTR(dom_buf.as_mut_ptr())),
            &mut dom_len,
            &mut use_kind,
        )
    }
    .ok()?;
    let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
    (!name.is_empty()).then_some(name)
}

/// Process CPU architecture reported by `IsWow64Process2`.
pub fn process_arch(id: ProcId) -> Option<&'static str> {
    let proc_h = open_verified(id, PROCESS_QUERY_LIMITED_INFORMATION, false).ok()?;
    let mut proc_machine = IMAGE_FILE_MACHINE::default();
    let mut native_machine = IMAGE_FILE_MACHINE::default();
    unsafe { IsWow64Process2(proc_h.0, &mut proc_machine, Some(&mut native_machine)) }.ok()?;
    let effective = if proc_machine == IMAGE_FILE_MACHINE_UNKNOWN { native_machine } else { proc_machine };
    match effective {
        m if m == IMAGE_FILE_MACHINE_I386 => Some("x86"),
        m if m == IMAGE_FILE_MACHINE_AMD64 => Some("x64"),
        m if m == IMAGE_FILE_MACHINE_ARM64 => Some("ARM64"),
        _ => None,
    }
}

/// Current priority class of a verified process.
pub fn process_priority(id: ProcId) -> Option<PriorityClass> {
    let proc_h = open_verified(id, PROCESS_QUERY_LIMITED_INFORMATION, false).ok()?;
    let raw = unsafe { GetPriorityClass(proc_h.0) };
    (raw != 0).then(|| PriorityClass::from_win32(raw)).flatten()
}

/// Changes a verified process's priority class.
pub fn set_priority(id: ProcId, p: PriorityClass) -> Result<(), String> {
    let proc_h = open_verified(id, PROCESS_SET_INFORMATION, true)?;
    unsafe { SetPriorityClass(proc_h.0, p.to_win32()) }
        .map_err(|e| if e.code() == ERROR_ACCESS_DENIED.to_hresult() { k!("Access denied. Try running as administrator.").to_string() } else { e.message() })
}

/// Returns `(process_mask, system_mask)` for a verified process.
pub fn process_affinity(id: ProcId) -> Option<(usize, usize)> {
    let proc_h = open_verified(id, PROCESS_QUERY_LIMITED_INFORMATION, false).ok()?;
    let (mut proc_mask, mut sys_mask) = (0usize, 0usize);
    unsafe { GetProcessAffinityMask(proc_h.0, &mut proc_mask, &mut sys_mask) }.ok()?;
    Some((proc_mask, sys_mask))
}

/// Sets CPU affinity bitmask for a verified process. Refuses an empty mask.
pub fn set_affinity(id: ProcId, mask: usize) -> Result<(), String> {
    if mask == 0 {
        return Err(k!("Select at least one processor.").into());
    }
    let proc_h = open_verified(id, PROCESS_SET_INFORMATION, true)?;
    unsafe { SetProcessAffinityMask(proc_h.0, mask) }
        .map_err(|e| if e.code() == ERROR_ACCESS_DENIED.to_hresult() { k!("Access denied. Try running as administrator.").to_string() } else { e.message() })
}

/// True when the verified process has execution-speed throttling or Idle priority.
pub fn is_efficiency_mode(id: ProcId) -> bool {
    let Ok(proc_h) = open_verified(id, PROCESS_QUERY_LIMITED_INFORMATION, false) else {
        return false;
    };
    let mut state = PROCESS_POWER_THROTTLING_STATE { Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION, ..Default::default() };
    let throttled = unsafe {
        GetProcessInformation(
            proc_h.0,
            ProcessPowerThrottling,
            (&raw mut state).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    }
    .is_ok()
        && (state.ControlMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED != 0)
        && (state.StateMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED != 0);
    throttled
}

fn next_priority_for_efficiency(enable: bool, current: Option<PriorityClass>) -> Option<PriorityClass> {
    if enable {
        Some(PriorityClass::Idle)
    } else if current == Some(PriorityClass::Idle) {
        Some(PriorityClass::Normal)
    } else {
        None
    }
}

/// Turns Windows Efficiency mode (power throttling + Idle priority) on or off.
/// Disabling only restores `Normal` when the process is still at `Idle`, so
/// user-configured priorities (e.g. `High` or `AboveNormal`) are preserved.
pub fn set_efficiency_mode(id: ProcId, enable: bool) -> Result<(), String> {
    let proc_h = open_verified(id, PROCESS_SET_INFORMATION, true)?;
    let current = if enable {
        None
    } else {
        let raw = unsafe { GetPriorityClass(proc_h.0) };
        (raw != 0).then(|| PriorityClass::from_win32(raw)).flatten()
    };
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: if enable { PROCESS_POWER_THROTTLING_EXECUTION_SPEED } else { 0 },
    };
    unsafe {
        SetProcessInformation(
            proc_h.0,
            ProcessPowerThrottling,
            (&raw const state).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    }
    .map_err(|e| if e.code() == ERROR_ACCESS_DENIED.to_hresult() { k!("Access denied. Try running as administrator.").to_string() } else { e.message() })?;
    if let Some(priority) = next_priority_for_efficiency(enable, current) {
        unsafe { SetPriorityClass(proc_h.0, priority.to_win32()) }
            .map_err(|e| if e.code() == ERROR_ACCESS_DENIED.to_hresult() { k!("Access denied. Try running as administrator.").to_string() } else { e.message() })?;
    }
    Ok(())
}

/// Suspends or resumes a verified process via `ntdll!NtSuspendProcess` / `NtResumeProcess`.
pub fn set_suspended(id: ProcId, suspend: bool) -> Result<(), String> {
    let proc_h = open_verified(id, PROCESS_SUSPEND_RESUME, true)?;
    type NtProcFn = unsafe extern "system" fn(windows::Win32::Foundation::HANDLE) -> NTSTATUS;
    let symbol = if suspend { s!("NtSuspendProcess") } else { s!("NtResumeProcess") };
    let ntdll = unsafe { GetModuleHandleW(w!("ntdll.dll")) }.map_err(|e| e.message())?;
    let addr = unsafe { GetProcAddress(ntdll, symbol) }.ok_or_else(|| k!("Not supported on this Windows build").to_string())?;
    let func: NtProcFn = unsafe { std::mem::transmute(addr) };
    let st = unsafe { func(proc_h.0) };
    if st.0 >= 0 {
        Ok(())
    } else {
        Err(k!("Access denied. Try running as administrator.").into())
    }
}

/// True when the current Deskmate process runs elevated (administrator token).
pub fn is_current_elevated() -> bool {
    let mut token = windows::Win32::Foundation::HANDLE::default();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let guard = HandleGuard(token);
    let mut elev = TOKEN_ELEVATION::default();
    let mut len = 0u32;
    unsafe { GetTokenInformation(guard.0, TokenElevation, Some((&raw mut elev).cast()), size_of::<TOKEN_ELEVATION>() as u32, &mut len) }.is_ok()
        && elev.TokenIsElevated != 0
}

/// True when `pid` runs elevated (or denies limited query / token inspection
/// due to higher integrity / UIPI isolation).
pub fn is_pid_elevated(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let proc_h = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(h) => HandleGuard(h),
        Err(e) => return e.code() == ERROR_ACCESS_DENIED.to_hresult(),
    };
    let mut token = windows::Win32::Foundation::HANDLE::default();
    if let Err(e) = unsafe { OpenProcessToken(proc_h.0, TOKEN_QUERY, &mut token) } {
        return e.code() == ERROR_ACCESS_DENIED.to_hresult();
    }
    let guard = HandleGuard(token);
    let mut elev = TOKEN_ELEVATION::default();
    let mut len = 0u32;
    unsafe { GetTokenInformation(guard.0, TokenElevation, Some((&raw mut elev).cast()), size_of::<TOKEN_ELEVATION>() as u32, &mut len) }.is_ok()
        && elev.TokenIsElevated != 0
}

/// Splits a raw command line into `(program, optional_args)`, respecting quotes.
pub fn split_command_line(raw: &str) -> Option<(String, Option<String>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let exe = rest[..end].trim();
        if exe.is_empty() {
            return None;
        }
        let args = rest[end + 1..].trim();
        Some((exe.to_string(), (!args.is_empty()).then(|| args.to_string())))
    } else {
        match trimmed.split_once(char::is_whitespace) {
            Some((exe, rest)) => {
                let args = rest.trim();
                Some((exe.to_string(), (!args.is_empty()).then(|| args.to_string())))
            }
            None => Some((trimmed.to_string(), None)),
        }
    }
}

/// Launches a command line via `ShellExecuteW`, optionally elevated (`"runas"`).
pub fn run_command(cmdline: &str, elevated: bool) -> Result<(), String> {
    let (exe, args) = split_command_line(cmdline).ok_or_else(|| k!("Enter a valid program or command.").to_string())?;
    let verb = if elevated { w!("runas") } else { w!("open") };
    let exe_h = HSTRING::from(exe);
    let args_h = args.map(HSTRING::from);
    let args_ptr = args_h.as_ref().map_or(PCWSTR::null(), |s| PCWSTR(s.as_ptr()));
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let h = ShellExecuteW(None, verb, &exe_h, args_ptr, PCWSTR::null(), SW_SHOWNORMAL);
        if (h.0 as isize) > 32 {
            Ok(())
        } else {
            Err(k!("Windows couldn't start that program.").into())
        }
    }
}

/// Opens Explorer's standard Properties dialog for `path`.
pub fn open_file_properties(path: &str) -> bool {
    if path.is_empty() || path.chars().any(char::is_control) {
        return false;
    }
    let path_h = HSTRING::from(path);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        lpVerb: w!("properties"),
        lpFile: PCWSTR(path_h.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info).is_ok() }
}

/// Quotes one argument for standard Win32 `CommandLineToArgvW` parsing
/// (preserving spaces, embedded quotes, and backslashes accurately).
pub fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| matches!(c, ' ' | '\t' | '"')) {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(ch);
                backslashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

fn shell_exec_elevated_wait(exe: &HSTRING, arg: Option<&str>) -> Result<(), String> {
    let arg_h = arg.filter(|s| !s.is_empty()).map(HSTRING::from);
    let args_ptr = arg_h.as_ref().map_or(PCWSTR::null(), |s| PCWSTR(s.as_ptr()));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: args_ptr,
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        if let Err(e) = ShellExecuteExW(&mut info) {
            return if e.code() == ERROR_CANCELLED.to_hresult() {
                Err(k!("Elevation was canceled or denied.").into())
            } else {
                Err(e.message())
            };
        }
        if info.hProcess.is_invalid() {
            return Err(k!("Windows refused the change").into());
        }
        let guard = HandleGuard(info.hProcess);
        if WaitForSingleObject(guard.0, 60_000) != WAIT_OBJECT_0 {
            return Err(k!("Elevation was canceled or denied.").into());
        }
        let mut code = 1u32;
        if GetExitCodeProcess(guard.0, &mut code).is_ok() && code == 0 {
            Ok(())
        } else {
            Err(k!("Windows refused the change").into())
        }
    }
}

/// Re-launches the current executable elevated (`"runas"`) with a single
/// command-line argument and waits up to 60 seconds for it to exit with 0.
pub fn run_self_elevated_wait(arg: &str) -> Result<(), String> {
    if arg.is_empty() || arg.contains('\0') {
        return Err(k!("Invalid system tool.").into());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    shell_exec_elevated_wait(&HSTRING::from(exe.as_path()), Some(arg))
}

/// Runs a System32 executable with UAC elevation (`"runas"`) off the UI thread
/// and waits up to 60 seconds for exit code 0.
/// Safe for both standalone and Microsoft Store builds.
pub fn launch_elevated_system_tool_wait(tool: &str, args: &str) -> Result<(), String> {
    if tool.is_empty() || tool.contains(['\\', '/', '\0']) || args.contains('\0') {
        return Err(k!("Invalid system tool.").into());
    }
    let exe = system32(tool).ok_or_else(|| k!("Windows' folder wasn't found").to_string())?;
    shell_exec_elevated_wait(&HSTRING::from(exe), Some(args))
}

/// Fallback display name for a process image (`"chrome.exe"` -> `"chrome"`).
pub fn image_display_name(image: &str) -> String {
    let lower = image.to_ascii_lowercase();
    match lower.strip_suffix(".exe") {
        Some(_) => image[..image.len() - 4].to_string(),
        None => image.to_string(),
    }
}

/// `name` inside the Windows System32 folder as a full path, so a file of the
/// same name next to our exe or on PATH is never started by mistake.
pub fn system32(name: &str) -> Option<String> {
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    (n > 0 && n < buf.len()).then(|| format!("{}\\{name}", String::from_utf16_lossy(&buf[..n])))
}

/// The exe's FileDescription ("Google Chrome"), if it has one.
pub fn file_description(path: &str) -> Option<String> {
    file_version_string(path, "FileDescription")
}

/// The exe's CompanyName ("Google LLC"), if it has one.
pub fn file_company(path: &str) -> Option<String> {
    file_version_string(path, "CompanyName")
}

fn file_version_string(path: &str, field: &str) -> Option<String> {
    let p = HSTRING::from(path);
    let size = unsafe { GetFileVersionInfoSizeW(&p, None) };
    if size == 0 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    unsafe { GetFileVersionInfoW(&p, None, size, data.as_mut_ptr().cast()) }.ok()?;
    let block = data.as_ptr() as *const c_void;
    let mut ptr: *mut c_void = std::ptr::null_mut();
    let mut len = 0u32;
    let found = unsafe { VerQueryValueW(block, w!("\\VarFileInfo\\Translation"), &mut ptr, &mut len) }.as_bool() && len >= 4;
    let lang = match found.then(|| within(&data, ptr, 2)).flatten() {
        Some(&[a, b]) => format!("{a:04x}{b:04x}"),
        _ => "040904b0".to_string(),
    };
    let sub = HSTRING::from(format!("\\StringFileInfo\\{lang}\\{field}"));
    if !unsafe { VerQueryValueW(block, &sub, &mut ptr, &mut len) }.as_bool() || len == 0 {
        return None;
    }
    first_string(within(&data, ptr, len as usize)?)
}

/// `n` UTF-16 units at `at` inside `data`, bounded safely against bad resource lengths.
fn within(data: &[u8], at: *const c_void, n: usize) -> Option<&[u16]> {
    let start = (at as usize).checked_sub(data.as_ptr() as usize)?;
    let room = data.len().checked_sub(start)? / 2;
    if !start.is_multiple_of(2) || !(data.as_ptr() as usize).is_multiple_of(2) {
        return None;
    }
    // SAFETY: `start..start + 2 * n.min(room)` lies inside `data`, and is aligned for u16.
    Some(unsafe { std::slice::from_raw_parts(at as *const u16, n.min(room)) })
}

/// Up to the first NUL unit: some version resources report an oversized length.
fn first_string(text: &[u16]) -> Option<String> {
    let s = String::from_utf16_lossy(text.split(|c| *c == 0).next()?).trim().to_string();
    (!s.is_empty()).then_some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_ends_at_its_first_zero() {
        let name = |t: &str| first_string(&t.encode_utf16().collect::<Vec<u16>>());
        assert_eq!(name("Some App\0\08\u{18}\u{1}FileVer").as_deref(), Some("Some App"));
        assert_eq!((name("Other").as_deref(), name("\0x"), name("")), (Some("Other"), None, None));
    }

    #[test]
    fn a_wrong_length_never_reads_past_the_resource() {
        let words: Vec<u16> = "Some App".encode_utf16().collect();
        let data: &[u8] = unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), words.len() * 2) };
        let at = |i: usize| data[i..].as_ptr() as *const c_void;
        assert_eq!(within(data, at(10), 1000).map(String::from_utf16_lossy).as_deref(), Some("App"));
        assert_eq!(within(data, at(0), 4).map(String::from_utf16_lossy).as_deref(), Some("Some"));
        assert_eq!(within(data, data[data.len()..].as_ptr() as *const c_void, 5), Some(&[][..]));
        assert_eq!(within(data, at(3), 2), None, "not at an even place");
        assert_eq!(within(data, std::ptr::null(), 2), None, "outside");
        assert_eq!(within(data, data.as_ptr().wrapping_add(64) as *const c_void, 2), None, "past the end");
    }

    #[test]
    fn system32_resolves_an_absolute_system32_path() {
        let p = system32("reg.exe").expect("system folder");
        assert!(p.to_ascii_lowercase().ends_with(r"\system32\reg.exe"), "{p}");
        assert_eq!(&p[1..3], r":\");
    }

    #[test]
    fn command_line_splitter_handles_quotes_and_arguments() {
        assert_eq!(split_command_line(""), None);
        assert_eq!(split_command_line("   "), None);
        assert_eq!(split_command_line("notepad.exe"), Some(("notepad.exe".into(), None)));
        assert_eq!(split_command_line("cmd.exe /k dir"), Some(("cmd.exe".into(), Some("/k dir".into()))));
        assert_eq!(split_command_line(r#""C:\Program Files\App\app.exe" --flag 1"#), Some((r"C:\Program Files\App\app.exe".into(), Some("--flag 1".into()))));
        assert_eq!(split_command_line(r#""C:\unclosed"#), None);
    }

    #[test]
    fn priority_class_round_trips() {
        for p in PriorityClass::ALL {
            assert_eq!(PriorityClass::from_win32(p.to_win32().0), Some(p));
        }
        assert_eq!(PriorityClass::from_win32(0), None);
    }

    #[test]
    fn unsafe_process_mutations_refuse_system_self_and_empty_affinity() {
        let me = ProcId { pid: std::process::id(), create_time: 1 };
        let sys = ProcId { pid: 4, create_time: 1 };
        assert!(set_affinity(me, 0).is_err());
        assert!(set_affinity(sys, 1).is_err());
        assert!(set_suspended(me, true).is_err());
        assert!(set_suspended(sys, true).is_err());
        assert!(set_priority(me, PriorityClass::Idle).is_err());
    }

    #[test]
    fn current_process_architecture_is_reported() {
        let me = ProcId { pid: std::process::id(), create_time: 0 };
        assert!(matches!(process_arch(me), Some("x64" | "ARM64" | "x86")));
    }

    #[test]
    fn quote_windows_arg_preserves_spaces_quotes_and_trailing_backslashes() {
        assert_eq!(quote_windows_arg("Spooler"), "Spooler");
        assert_eq!(quote_windows_arg(""), "\"\"");
        assert_eq!(quote_windows_arg("Intel(R) TPM"), "\"Intel(R) TPM\"");
        assert_eq!(quote_windows_arg(r#"foo"bar\"#), r#""foo\"bar\\""#);
        assert_eq!(quote_windows_arg(r#"a\"b"#), r#""a\\\"b""#);
        assert_eq!(quote_windows_arg(r"plain\trail\"), r"plain\trail\");
        assert_eq!(quote_windows_arg(r"has space\"), r#""has space\\""#);
    }

    #[test]
    fn efficiency_mode_toggle_preserves_non_idle_priorities() {
        assert_eq!(next_priority_for_efficiency(true, None), Some(PriorityClass::Idle));
        assert_eq!(next_priority_for_efficiency(true, Some(PriorityClass::High)), Some(PriorityClass::Idle));
        assert_eq!(next_priority_for_efficiency(false, Some(PriorityClass::Idle)), Some(PriorityClass::Normal));
        assert_eq!(next_priority_for_efficiency(false, Some(PriorityClass::High)), None);
        assert_eq!(next_priority_for_efficiency(false, Some(PriorityClass::AboveNormal)), None);
        assert_eq!(next_priority_for_efficiency(false, Some(PriorityClass::BelowNormal)), None);
        assert_eq!(next_priority_for_efficiency(false, None), None);
    }
}
