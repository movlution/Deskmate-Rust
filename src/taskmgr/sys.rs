//! Raw readers for the task manager sampler: processes, CPU, memory, GPU,
//! disk, network, and names. Every reader fails soft (None / empty).

use std::collections::HashMap;
use std::ffi::c_void;

use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, FILETIME, FreeLibrary, HMODULE, STATUS_INFO_LENGTH_MISMATCH, UNICODE_STRING};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
    PdhGetFormattedCounterArrayW, PdhGetFormattedCounterValue, PdhOpenQueryW,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{GetProcessTimes, GetSystemTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW};
use windows::core::{HSTRING, PCWSTR, PWSTR, s, w};

use super::calc::{ProcId, ProcRaw};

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

/// Reusable buffer for the process snapshot (one syscall per tick).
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
                // Processes can start between calls; leave headroom.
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

fn ft(f: FILETIME) -> u64 {
    (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64
}

/// (idle, kernel + user) in 100 ns units; kernel includes idle.
pub fn system_times() -> Option<(u64, u64)> {
    let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
    Some((ft(idle), ft(kernel) + ft(user)))
}

/// Machine CPU % between two `system_times` readings.
pub fn system_cpu(prev: (u64, u64), cur: (u64, u64)) -> f32 {
    let idle = cur.0.saturating_sub(prev.0) as f64;
    let total = cur.1.saturating_sub(prev.1) as f64;
    if total <= 0.0 {
        return 0.0;
    }
    ((1.0 - idle / total) * 100.0).clamp(0.0, 100.0) as f32
}

/// (used, total) physical memory in bytes.
pub fn memory() -> (u64, u64) {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    match unsafe { GlobalMemoryStatusEx(&mut m) } {
        Ok(()) => (m.ullTotalPhys - m.ullAvailPhys, m.ullTotalPhys),
        Err(_) => (0, 0),
    }
}

/// Total octets moved on hardware interfaces that are up. Filter-layer
/// duplicates (QoS, WFP) and loopback are skipped so nothing counts twice.
pub fn net_octets() -> u64 {
    const HARDWARE: u8 = 1;
    const FILTER: u8 = 2;
    const LOOPBACK: u32 = 24;
    let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    if unsafe { GetIfTable2(&mut table) }.is_err() || table.is_null() {
        return 0;
    }
    let total = unsafe {
        let t = &*table;
        std::slice::from_raw_parts(t.Table.as_ptr(), t.NumEntries as usize)
            .iter()
            .filter(|r| {
                let f = r.InterfaceAndOperStatusFlags._bitfield;
                r.Type != LOOPBACK && r.OperStatus == IfOperStatusUp && f & HARDWARE != 0 && f & FILTER == 0
            })
            .map(|r| r.InOctets + r.OutOctets)
            .sum()
    };
    unsafe { FreeMibTable(table as *const c_void) };
    total
}

/// PDH query for GPU engines and total disk throughput.
pub struct Pdh {
    query: PDH_HQUERY,
    gpu: Option<PDH_HCOUNTER>,
    disk: Option<PDH_HCOUNTER>,
}

impl Pdh {
    pub fn open() -> Option<Pdh> {
        let mut query = PDH_HQUERY::default();
        if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) } != 0 {
            return None;
        }
        let add = |path: PCWSTR| {
            let mut c = PDH_HCOUNTER::default();
            (unsafe { PdhAddEnglishCounterW(query, path, 0, &mut c) } == 0).then_some(c)
        };
        let gpu = add(w!("\\GPU Engine(*)\\Utilization Percentage"));
        let disk = add(w!("\\PhysicalDisk(_Total)\\Disk Bytes/sec"));
        Some(Pdh { query, gpu, disk })
    }

    pub fn collect(&self) {
        unsafe { PdhCollectQueryData(self.query) };
    }

    pub fn disk_bps(&self) -> u64 {
        let Some(c) = self.disk else { return 0 };
        let mut v = PDH_FMT_COUNTERVALUE::default();
        if unsafe { PdhGetFormattedCounterValue(c, PDH_FMT_DOUBLE, None, &mut v) } != 0 {
            return 0;
        }
        unsafe { v.Anonymous.doubleValue }.max(0.0) as u64
    }

    /// (instance name, utilisation %) for every GPU engine instance.
    pub fn gpu_instances(&self) -> Vec<(String, f64)> {
        let Some(c) = self.gpu else { return Vec::new() };
        let (mut size, mut count) = (0u32, 0u32);
        let st = unsafe { PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut count, None) };
        if st != PDH_MORE_DATA || size == 0 {
            return Vec::new();
        }
        // u64 storage keeps the item array 8-byte aligned.
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
        if unsafe { PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut count, Some(items)) } != 0 {
            return Vec::new();
        }
        unsafe { std::slice::from_raw_parts(items, count as usize) }
            .iter()
            .filter(|i| matches!(i.FmtValue.CStatus, 0 | 1)) // PDH_CSTATUS_VALID_DATA or NEW_DATA
            .map(|i| {
                let name = unsafe { i.szName.to_string() }.unwrap_or_default();
                (name, unsafe { i.FmtValue.Anonymous.doubleValue })
            })
            .collect()
    }
}

impl Drop for Pdh {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.query) };
    }
}

/// Both halves of the first NVIDIA adapter LUID (if present).
pub fn nvidia_luid() -> Option<(u32, u32)> {
    const NVIDIA: u32 = 0x10DE;
    let f: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
    (0..8).find_map(|i| {
        let d = unsafe { f.EnumAdapters1(i).ok()?.GetDesc1().ok()? };
        (d.VendorId == NVIDIA).then_some((d.AdapterLuid.HighPart as u32, d.AdapterLuid.LowPart))
    })
}


/// Read accelerator identities when the Task Manager sampler starts. Delay-load
/// from System32 so older Windows without DXCore retain the usual five tiles.
pub fn npu_luids() -> Vec<(u32, u32)> {
    use windows::core::{GUID, HRESULT, Interface};
    use windows::Win32::Foundation::LUID;
    use windows::Win32::Graphics::DXCore::{IDXCoreAdapter, IDXCoreAdapterFactory, IDXCoreAdapterList, InstanceLuid};
    use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};

    const NPU: GUID = GUID::from_values(0xd46140c4, 0xadd7, 0x451b, [0x9e, 0x56, 0x06, 0xfe, 0x8c, 0x3b, 0x58, 0xed]);
    type Create = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> HRESULT;
    struct Module(HMODULE);
    impl Drop for Module {
        fn drop(&mut self) { unsafe { let _ = FreeLibrary(self.0); } }
    }
    unsafe {
        let Ok(h) = LoadLibraryExW(w!("dxcore.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return Vec::new() };
        let module = Module(h);
        let Some(symbol) = GetProcAddress(module.0, s!("DXCoreCreateAdapterFactory")) else { return Vec::new() };
        let create: Create = std::mem::transmute(symbol);
        let mut raw = std::ptr::null_mut();
        if create(&IDXCoreAdapterFactory::IID, &mut raw).is_err() || raw.is_null() { return Vec::new() }
        // Owned COM objects drop before the module (reverse declaration order).
        let factory = IDXCoreAdapterFactory::from_raw(raw);
        let Ok(list) = factory.CreateAdapterList::<IDXCoreAdapterList>(&[NPU]) else { return Vec::new() };
        (0..list.GetAdapterCount()).filter_map(|i| {
            let a = list.GetAdapter::<IDXCoreAdapter>(i).ok()?;
            if !a.IsPropertySupported(InstanceLuid) {return None}
            let mut luid = LUID::default();
            a.GetProperty(InstanceLuid, size_of_val(&luid), (&raw mut luid).cast()).ok()?;
            Some((luid.HighPart as u32, luid.LowPart))
        }).collect()
    }
}

type NvmlFn0 = unsafe extern "C" fn() -> i32;
type NvmlHandle = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
type NvmlTemp = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;

/// NVIDIA temperature through nvml.dll, loaded at runtime.
pub struct Nvml {
    lib: HMODULE,
    device: *mut c_void,
    temp: NvmlTemp,
    shutdown: NvmlFn0,
}

impl Nvml {
    pub fn load() -> Option<Nvml> {
        let lib = unsafe { LoadLibraryW(w!("nvml.dll")) }.ok()?;
        let n = unsafe { Self::bind(lib) };
        if n.is_none() {
            unsafe {
                let _ = FreeLibrary(lib);
            }
        }
        n
    }

    unsafe fn bind(lib: HMODULE) -> Option<Nvml> {
        unsafe {
            let init: NvmlFn0 = std::mem::transmute(GetProcAddress(lib, s!("nvmlInit_v2"))?);
            let handle: NvmlHandle = std::mem::transmute(GetProcAddress(lib, s!("nvmlDeviceGetHandleByIndex_v2"))?);
            let temp: NvmlTemp = std::mem::transmute(GetProcAddress(lib, s!("nvmlDeviceGetTemperature"))?);
            let shutdown: NvmlFn0 = std::mem::transmute(GetProcAddress(lib, s!("nvmlShutdown"))?);
            if init() != 0 {
                return None;
            }
            let mut device = std::ptr::null_mut();
            if handle(0, &mut device) != 0 {
                shutdown();
                return None;
            }
            Some(Nvml { lib, device, temp, shutdown })
        }
    }

    pub fn temperature(&self) -> Option<u32> {
        const NVML_TEMPERATURE_GPU: u32 = 0;
        let mut t = 0u32;
        (unsafe { (self.temp)(self.device, NVML_TEMPERATURE_GPU, &mut t) } == 0).then_some(t)
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        unsafe {
            (self.shutdown)();
            let _ = FreeLibrary(self.lib);
        }
    }
}

/// Full Win32 path of a process's exe (None for protected processes).
pub fn exe_path(pid: u32) -> Option<String> {
    exe_path_for(pid,None)
}

/// Task Manager's grouping and End authorization require an exact snapshot identity.
fn exe_path_same(id: ProcId) -> Option<String> { exe_path_for(id.pid,Some(id.create_time)) }

fn exe_path_for(pid:u32,expected:Option<u64>)->Option<String> {
    let h=unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION,false,pid) }.ok()?;
    if let Some(expected)=expected {
        let (mut created,mut a,mut b,mut c)=Default::default();
        if unsafe { GetProcessTimes(h,&mut created,&mut a,&mut b,&mut c) }.is_err() || ft(created)!=expected {
            unsafe { let _=CloseHandle(h); }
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

/// True when we are denied PROCESS_TERMINATE (the process runs elevated or
/// belongs to another user).
pub fn needs_admin(pid:u32)->bool {
    match unsafe { OpenProcess(PROCESS_TERMINATE,false,pid) } {
        Ok(h)=>{ unsafe { let _=CloseHandle(h); } false },
        Err(e)=>e.code()==ERROR_ACCESS_DENIED.to_hresult(),
    }
}

/// Fail closed for Task Manager: uncertainty is not permission to end a process.
fn needs_admin_same(id: ProcId) -> bool {
    match unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, false, id.pid) } {
        Ok(h) => {
            let (mut created,mut a,mut b,mut c)=Default::default();
            let same=unsafe { GetProcessTimes(h,&mut created,&mut a,&mut b,&mut c) }.is_ok() && ft(created)==id.create_time;
            unsafe { let _=CloseHandle(h); }
            !same
        }
        Err(_) => true,
    }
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

/// `n` UTF-16 units at `at`, which `VerQueryValueW` found in `data`, but never
/// past its end: a program's version resource may give a wrong length.
fn within(data: &[u8], at: *const c_void, n: usize) -> Option<&[u16]> {
    let start = (at as usize).checked_sub(data.as_ptr() as usize)?;
    let room = data.len().checked_sub(start)? / 2;
    // Resources keep their text at even places; anything else isn't text.
    if !start.is_multiple_of(2) || !(data.as_ptr() as usize).is_multiple_of(2) {
        return None;
    }
    // SAFETY: `start..start + 2 * n.min(room)` lies inside `data`, and is aligned for u16.
    Some(unsafe { std::slice::from_raw_parts(at as *const u16, n.min(room)) })
}

/// Up to the first zero: some programs give a wrong length, and what follows
/// in their resources comes along.
fn first_string(text: &[u16]) -> Option<String> {
    let s = String::from_utf16_lossy(text.split(|c| *c == 0).next()?).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Path cache keyed by process creation identity; display descriptions keyed by verified path.
#[derive(Default)]
pub struct Names {
    paths: HashMap<ProcId, Option<String>>,
    descriptions: HashMap<String, Option<String>>,
    admin: HashMap<ProcId, bool>,
}

impl Names {
    pub fn path(&mut self,id:ProcId)->Option<String> {
        self.paths.entry(id).or_insert_with(|| exe_path_same(id)).clone()
    }

    pub fn describe(&mut self,path:&str)->Option<String> {
        self.descriptions.entry(path.to_lowercase()).or_insert_with(|| file_description(path)).clone()
    }

    pub fn admin(&mut self, id: ProcId) -> bool {
        *self.admin.entry(id).or_insert_with(|| needs_admin_same(id))
    }

    /// Drop cached admin results for processes that are gone.
    pub fn retain(&mut self, alive: &std::collections::HashSet<ProcId>) {
        self.admin.retain(|id, _| alive.contains(id));
        self.paths.retain(|id,_| alive.contains(id));
        if self.descriptions.len()>512 {
            let paths: std::collections::HashSet<_>=self.paths.values().filter_map(|p| p.as_ref().map(|s|s.to_lowercase())).collect();
            self.descriptions.retain(|path,_| paths.contains(path));
        }
    }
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
        // u16s keep the buffer aligned, as GetFileVersionInfoW's would be.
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
}
