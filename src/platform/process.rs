//! Windows process snapshot, executable path, elevation, version description,
//! and System32 lookup primitives shared across system features.

use std::ffi::c_void;

use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, FILETIME, STATUS_INFO_LENGTH_MISMATCH, UNICODE_STRING};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW};
use windows::core::{HSTRING, PWSTR, w};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ProcId {
    pub pid: u32,
    pub create_time: u64,
}

#[derive(Clone, Debug)]
pub struct ProcRaw {
    pub id: ProcId,
    pub image: String,
    /// Verified full image path from the same process creation identity.
    pub path: Option<String>,
    pub cpu_100ns: u64,
    pub private_ws: u64,
}

/// The documented head of SYSTEM_PROCESS_INFORMATION. windows-rs hides the
/// private working set and the times inside `Reserved1`.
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
}
const _: () = assert!(std::mem::offset_of!(SpiHead, image_name) == 56);
const _: () = assert!(std::mem::offset_of!(SpiHead, unique_process_id) == 80);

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
    let mut out = Vec::with_capacity(400);
    let mut off = 0usize;
    loop {
        if off + size_of::<SpiHead>() > len {
            break;
        }
        let e = unsafe { &*(base.add(off) as *const SpiHead) };
        let pid = e.unique_process_id as u32;
        if pid != 0 {
            let name = &e.image_name;
            let image = if name.Buffer.is_null() || name.Length == 0 {
                if pid == 4 { "System".to_string() } else { String::new() }
            } else {
                let s = unsafe { std::slice::from_raw_parts(name.Buffer.0, name.Length as usize / 2) };
                String::from_utf16_lossy(s)
            };
            out.push(ProcRaw {
                id: ProcId { pid, create_time: e.create_time as u64 },
                image,
                path: None,
                cpu_100ns: (e.kernel_time + e.user_time) as u64,
                private_ws: e.working_set_private_size.max(0) as u64,
            });
        }
        if e.next_entry_offset == 0 {
            break;
        }
        off += e.next_entry_offset as usize;
    }
    out
}

pub(crate) fn filetime_u64(f: FILETIME) -> u64 {
    (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64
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
    if let Some(expected) = expected {
        let (mut created, mut a, mut b, mut c) = Default::default();
        if unsafe { GetProcessTimes(h, &mut created, &mut a, &mut b, &mut c) }.is_err() || filetime_u64(created) != expected {
            unsafe {
                let _ = CloseHandle(h);
            }
            return None;
        }
    }
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let r = unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) };
    unsafe {
        let _ = CloseHandle(h);
    }
    r.ok()?;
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
            let (mut created, mut a, mut b, mut c) = Default::default();
            let same = unsafe { GetProcessTimes(h, &mut created, &mut a, &mut b, &mut c) }.is_ok() && filetime_u64(created) == id.create_time;
            unsafe {
                let _ = CloseHandle(h);
            }
            !same
        }
        Err(_) => true,
    }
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
    let sub = HSTRING::from(format!("\\StringFileInfo\\{lang}\\FileDescription"));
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
}
