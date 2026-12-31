//! Raw readers for the task manager samplers: processes, CPU (total + per-core),
//! memory (basic + detailed), GPU/NPU (PDH + DXGI VRAM + sleep-safe NVML),
//! per-disk throughput, per-adapter network stats, and cached process metadata.
//! Every reader fails soft (None / empty).

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;

use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessorPerformanceInformation};
use windows::Win32::Foundation::{FILETIME, FreeLibrary, HMODULE, HWND, LPARAM};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIFactory1};
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, GetIfTable2, IP_ADAPTER_ADDRESSES_LH, MIB_IF_TABLE2};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
    PdhGetFormattedCounterArrayW, PdhGetFormattedCounterValue, PdhOpenQueryW,
};
use windows::Win32::System::Power::{CallNtPowerInformation, ProcessorInformation};
use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
use windows::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX, RelationCache, RelationProcessorCore, RelationProcessorPackage,
    SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};
use windows::Win32::System::Threading::{GetSystemTimes, IsProcessorFeaturePresent, PF_VIRT_FIRMWARE_ENABLED};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GWL_EXSTYLE, GetWindowLongW, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible, WS_EX_TOOLWINDOW};
use windows::core::{BOOL, Interface, PCWSTR, s, w};

use super::calc::ProcId;
use crate::platform::dwm;
pub use crate::platform::process::ProcReader;
use crate::platform::process::{
    PriorityClass, exe_path_same, file_company, file_description, filetime_u64 as ft, is_efficiency_mode, needs_admin_same, process_arch, process_priority, process_user,
};
use crate::platform::registry::{self, Hive};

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

#[derive(Clone, Copy, Debug, Default)]
pub struct MemoryDetails {
    pub used_phys: u64,
    pub avail_phys: u64,
    pub total_phys: u64,
    pub commit_total: u64,
    pub commit_limit: u64,
    #[allow(dead_code)]
    pub commit_peak: u64,
    pub cached: u64,
    pub paged_pool: u64,
    pub nonpaged_pool: u64,
    pub processes: u32,
    pub threads: u32,
    pub handles: u32,
}

pub fn memory_details() -> MemoryDetails {
    let (used_phys, total_phys) = memory();
    let avail_phys = total_phys.saturating_sub(used_phys);
    let mut pi = PERFORMANCE_INFORMATION { cb: size_of::<PERFORMANCE_INFORMATION>() as u32, ..Default::default() };
    if unsafe { GetPerformanceInfo(&mut pi, pi.cb) }.is_ok() {
        let ps = pi.PageSize as u64;
        MemoryDetails {
            used_phys,
            avail_phys,
            total_phys,
            commit_total: pi.CommitTotal as u64 * ps,
            commit_limit: pi.CommitLimit as u64 * ps,
            commit_peak: pi.CommitPeak as u64 * ps,
            cached: pi.SystemCache as u64 * ps,
            paged_pool: pi.KernelPaged as u64 * ps,
            nonpaged_pool: pi.KernelNonpaged as u64 * ps,
            processes: pi.ProcessCount,
            threads: pi.ThreadCount,
            handles: pi.HandleCount,
        }
    } else {
        MemoryDetails { used_phys, avail_phys, total_phys, ..Default::default() }
    }
}

pub fn uptime_ms() -> u64 {
    unsafe { GetTickCount64() }
}

/// Static CPU hardware specification queried once on `FullSampler` startup.
#[derive(Clone, Debug, Default)]
pub struct CpuSpec {
    pub name: String,
    pub logical_cores: u32,
    pub physical_cores: u32,
    pub sockets: u32,
    pub base_mhz: u32,
    pub l1_bytes: u64,
    pub l2_bytes: u64,
    pub l3_bytes: u64,
    pub virtualization: bool,
}

#[derive(Clone, Debug, Default)]
pub struct GpuSpec {
    pub luid: (u32, u32),
    pub name: String,
    #[allow(dead_code)]
    pub vendor_id: u32,
    pub dedicated_total: u64,
    pub shared_total: u64,
}

#[derive(Clone, Debug, Default)]
pub struct HardwareSpecs {
    pub cpu: CpuSpec,
    pub gpus: Vec<GpuSpec>,
    pub npu_luids: Vec<(u32, u32)>,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcessorPowerInfo {
    number: u32,
    max_mhz: u32,
    current_mhz: u32,
    mhz_limit: u32,
    max_idle_state: u32,
    current_idle_state: u32,
}

pub fn query_cpu_mhz() -> (u32, u32) {
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get()).min(256);
    let mut infos = vec![ProcessorPowerInfo::default(); cpus];
    let bytes = (infos.len() * size_of::<ProcessorPowerInfo>()) as u32;
    let st = unsafe { CallNtPowerInformation(ProcessorInformation, None, 0, Some(infos.as_mut_ptr().cast()), bytes) };
    if st.0 < 0 || infos.is_empty() {
        return (0, 0);
    }
    let base = infos.iter().map(|i| i.max_mhz).max().unwrap_or(0);
    let sum: u64 = infos.iter().map(|i| u64::from(i.current_mhz)).sum();
    let cur = (sum / infos.len() as u64) as u32;
    (base, cur)
}

pub fn hardware_specs() -> HardwareSpecs {
    let name = registry::read_string(Hive::Hklm, r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "CPU".into());
    let logical_cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
    let (physical_cores, sockets, l1_bytes, l2_bytes, l3_bytes) = topology_and_cache(logical_cores);
    let (base_mhz, _) = query_cpu_mhz();
    let virtualization = unsafe { IsProcessorFeaturePresent(PF_VIRT_FIRMWARE_ENABLED) }.as_bool();
    let cpu = CpuSpec { name, logical_cores, physical_cores, sockets, base_mhz, l1_bytes, l2_bytes, l3_bytes, virtualization };
    let npu_luids = npu_luids();
    let gpus = list_gpu_specs(&npu_luids);
    HardwareSpecs { cpu, gpus, npu_luids }
}

fn topology_and_cache(fallback_cores: u32) -> (u32, u32, u64, u64, u64) {
    let mut cores = 0u32;
    let mut sockets = 0u32;
    let mut l1 = 0u64;
    let mut l2 = 0u64;
    let mut l3 = 0u64;
    let mut len = 0u32;
    let _ = unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len) };
    if len > 0 {
        let mut buf = vec![0u8; len as usize];
        if unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, Some(buf.as_mut_ptr().cast()), &mut len) }.is_ok() {
            let mut off = 0usize;
            while off + size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>() <= len as usize {
                let info = unsafe { &*(buf.as_ptr().add(off) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX) };
                if info.Size == 0 {
                    break;
                }
                cores += 1;
                off += info.Size as usize;
            }
        }
    }
    len = 0;
    let _ = unsafe { GetLogicalProcessorInformationEx(RelationProcessorPackage, None, &mut len) };
    if len > 0 {
        let mut buf = vec![0u8; len as usize];
        if unsafe { GetLogicalProcessorInformationEx(RelationProcessorPackage, Some(buf.as_mut_ptr().cast()), &mut len) }.is_ok() {
            let mut off = 0usize;
            while off + size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>() <= len as usize {
                let info = unsafe { &*(buf.as_ptr().add(off) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX) };
                if info.Size == 0 {
                    break;
                }
                sockets += 1;
                off += info.Size as usize;
            }
        }
    }
    len = 0;
    let _ = unsafe { GetLogicalProcessorInformationEx(RelationCache, None, &mut len) };
    if len > 0 {
        let mut buf = vec![0u8; len as usize];
        if unsafe { GetLogicalProcessorInformationEx(RelationCache, Some(buf.as_mut_ptr().cast()), &mut len) }.is_ok() {
            let mut off = 0usize;
            while off + size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>() <= len as usize {
                let info = unsafe { &*(buf.as_ptr().add(off) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX) };
                if info.Size == 0 {
                    break;
                }
                let cache = unsafe { &info.Anonymous.Cache };
                match cache.Level {
                    1 => l1 += u64::from(cache.CacheSize),
                    2 => l2 += u64::from(cache.CacheSize),
                    3 => l3 += u64::from(cache.CacheSize),
                    _ => {}
                }
                off += info.Size as usize;
            }
        }
    }
    (cores.max(1).min(fallback_cores.max(cores)), sockets.max(1), l1, l2, l3)
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SysProcPerfInfo {
    idle_time: i64,
    kernel_time: i64,
    user_time: i64,
    dpc_time: i64,
    interrupt_time: i64,
    interrupt_count: u32,
    pad: u32,
}

/// Returns `(idle, kernel, user)` per logical processor (`kernel` includes `idle`).
pub fn per_core_times() -> Vec<(u64, u64, u64)> {
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get()).min(512);
    let mut buf = vec![SysProcPerfInfo::default(); cpus];
    let bytes = (buf.len() * size_of::<SysProcPerfInfo>()) as u32;
    let mut returned = 0u32;
    let st = unsafe { NtQuerySystemInformation(SystemProcessorPerformanceInformation, buf.as_mut_ptr().cast(), bytes, &mut returned) };
    if st.is_err() {
        return Vec::new();
    }
    let count = (returned as usize / size_of::<SysProcPerfInfo>()).min(buf.len());
    buf[..count].iter().map(|c| (c.idle_time.max(0) as u64, c.kernel_time.max(0) as u64, c.user_time.max(0) as u64)).collect()
}

/// PIDs that currently own at least one visible, uncloaked top-level window.
pub fn visible_window_pids() -> HashSet<u32> {
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        let out = unsafe { &mut *(lp.0 as *mut HashSet<u32>) };
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return BOOL(1);
        }
        let ex = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
        if ex & WS_EX_TOOLWINDOW.0 != 0 {
            return BOOL(1);
        }
        if unsafe { GetWindowTextLengthW(hwnd) } == 0 || dwm::is_cloaked(hwnd) {
            return BOOL(1);
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid != 0 && pid != std::process::id() {
            out.insert(pid);
        }
        BOOL(1)
    }
    let mut out = HashSet::new();
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut out as *mut HashSet<u32> as isize)) };
    out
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

#[derive(Clone, Debug)]
pub struct NetAdapterRaw {
    pub luid: u64,
    pub name: String,
    pub description: String,
    pub is_wifi: bool,
    pub in_octets: u64,
    pub out_octets: u64,
    pub link_speed_bps: u64,
    pub ipv4: String,
    pub ipv6: String,
}

pub fn net_adapters_raw(include_ips: bool) -> Vec<NetAdapterRaw> {
    const HARDWARE: u8 = 1;
    const FILTER: u8 = 2;
    const LOOPBACK: u32 = 24;
    const IF_TYPE_IEEE80211: u32 = 71;

    let ips = if include_ips { adapter_ips() } else { HashMap::new() };
    let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    if unsafe { GetIfTable2(&mut table) }.is_err() || table.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    unsafe {
        let t = &*table;
        for r in std::slice::from_raw_parts(t.Table.as_ptr(), t.NumEntries as usize) {
            let f = r.InterfaceAndOperStatusFlags._bitfield;
            if r.Type == LOOPBACK || r.OperStatus != IfOperStatusUp || f & HARDWARE == 0 || f & FILTER != 0 {
                continue;
            }
            let luid = r.InterfaceLuid.Value;
            let name = utf16_nul(&r.Alias);
            let description = utf16_nul(&r.Description);
            let (ipv4, ipv6) = ips.get(&luid).cloned().unwrap_or_default();
            out.push(NetAdapterRaw {
                luid,
                name: if name.is_empty() { description.clone() } else { name },
                description,
                is_wifi: r.Type == IF_TYPE_IEEE80211,
                in_octets: r.InOctets,
                out_octets: r.OutOctets,
                link_speed_bps: r.ReceiveLinkSpeed.max(r.TransmitLinkSpeed),
                ipv4,
                ipv6,
            });
        }
        FreeMibTable(table as *const c_void);
    }
    out
}

fn utf16_nul(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end])
}

fn adapter_ips() -> HashMap<u64, (String, String)> {
    let mut size = 16 * 1024u32;
    let mut buf = vec![0u8; size as usize];
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut st = unsafe { GetAdaptersAddresses(AF_UNSPEC.0 as u32, flags, None, Some(buf.as_mut_ptr().cast()), &mut size) };
    if st == 111 {
        // ERROR_BUFFER_OVERFLOW
        buf.resize(size as usize, 0);
        st = unsafe { GetAdaptersAddresses(AF_UNSPEC.0 as u32, flags, None, Some(buf.as_mut_ptr().cast()), &mut size) };
    }
    let mut out = HashMap::new();
    if st != 0 {
        return out;
    }
    let mut cur = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    while !cur.is_null() {
        let a = unsafe { &*cur };
        let luid = unsafe { a.Luid.Value };
        let mut ipv4 = String::new();
        let mut ipv6 = String::new();
        let mut u = a.FirstUnicastAddress;
        while !u.is_null() {
            let ua = unsafe { &*u };
            if !ua.Address.lpSockaddr.is_null() {
                let family = unsafe { (*ua.Address.lpSockaddr).sa_family };
                if family == AF_INET && ipv4.is_empty() {
                    let s = unsafe { &*(ua.Address.lpSockaddr as *const SOCKADDR_IN) };
                    let b = unsafe { s.sin_addr.S_un.S_un_b };
                    ipv4 = format!("{}.{}.{}.{}", b.s_b1, b.s_b2, b.s_b3, b.s_b4);
                } else if family == AF_INET6 && ipv6.is_empty() {
                    let s = unsafe { &*(ua.Address.lpSockaddr as *const SOCKADDR_IN6) };
                    let bytes = unsafe { s.sin6_addr.u.Byte };
                    let ip = std::net::Ipv6Addr::from(bytes);
                    ipv6 = ip.to_string();
                }
            }
            u = ua.Next;
        }
        out.insert(luid, (ipv4, ipv6));
        cur = a.Next;
    }
    out
}

/// PDH query for compact Notch Task Manager (GPU engines + total disk throughput).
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

    pub fn gpu_instances(&self) -> Vec<(String, f64)> {
        self.gpu.map(read_pdh_array).unwrap_or_default()
    }
}

impl Drop for Pdh {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.query) };
    }
}

#[derive(Clone, Debug, Default)]
pub struct DiskPerfRaw {
    pub name: String,
    pub active_pct: f32,
    pub read_bps: u64,
    pub write_bps: u64,
    pub avg_response_ms: f32,
}

/// Extended PDH query for the full Task Manager window.
pub struct FullPdh {
    query: PDH_HQUERY,
    gpu: Option<PDH_HCOUNTER>,
    disk_time: Option<PDH_HCOUNTER>,
    disk_read: Option<PDH_HCOUNTER>,
    disk_write: Option<PDH_HCOUNTER>,
    disk_latency: Option<PDH_HCOUNTER>,
}

impl FullPdh {
    pub fn open() -> Option<FullPdh> {
        let mut query = PDH_HQUERY::default();
        if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) } != 0 {
            return None;
        }
        let add = |path: PCWSTR| {
            let mut c = PDH_HCOUNTER::default();
            (unsafe { PdhAddEnglishCounterW(query, path, 0, &mut c) } == 0).then_some(c)
        };
        Some(FullPdh {
            query,
            gpu: add(w!("\\GPU Engine(*)\\Utilization Percentage")),
            disk_time: add(w!("\\PhysicalDisk(*)\\% Disk Time")),
            disk_read: add(w!("\\PhysicalDisk(*)\\Disk Read Bytes/sec")),
            disk_write: add(w!("\\PhysicalDisk(*)\\Disk Write Bytes/sec")),
            disk_latency: add(w!("\\PhysicalDisk(*)\\Avg. Disk sec/Transfer")),
        })
    }

    pub fn collect(&self) {
        unsafe { PdhCollectQueryData(self.query) };
    }

    pub fn gpu_instances(&self) -> Vec<(String, f64)> {
        self.gpu.map(read_pdh_array).unwrap_or_default()
    }

    pub fn disk_instances(&self) -> Vec<DiskPerfRaw> {
        let mut by_name: HashMap<String, DiskPerfRaw> = HashMap::new();
        let skip = |n: &str| n.is_empty() || n.eq_ignore_ascii_case("_Total");
        if let Some(c) = self.disk_time {
            for (name, val) in read_pdh_array(c) {
                if skip(&name) {
                    continue;
                }
                by_name.entry(name.clone()).or_insert_with(|| DiskPerfRaw { name, ..Default::default() }).active_pct = val.clamp(0.0, 100.0) as f32;
            }
        }
        if let Some(c) = self.disk_read {
            for (name, val) in read_pdh_array(c) {
                if skip(&name) {
                    continue;
                }
                by_name.entry(name.clone()).or_insert_with(|| DiskPerfRaw { name, ..Default::default() }).read_bps = val.max(0.0) as u64;
            }
        }
        if let Some(c) = self.disk_write {
            for (name, val) in read_pdh_array(c) {
                if skip(&name) {
                    continue;
                }
                by_name.entry(name.clone()).or_insert_with(|| DiskPerfRaw { name, ..Default::default() }).write_bps = val.max(0.0) as u64;
            }
        }
        if let Some(c) = self.disk_latency {
            for (name, val) in read_pdh_array(c) {
                if skip(&name) {
                    continue;
                }
                by_name.entry(name.clone()).or_insert_with(|| DiskPerfRaw { name, ..Default::default() }).avg_response_ms = (val.max(0.0) * 1000.0) as f32;
            }
        }
        let mut out: Vec<DiskPerfRaw> = by_name.into_values().collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }
}

impl Drop for FullPdh {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.query) };
    }
}

fn read_pdh_array(counter: PDH_HCOUNTER) -> Vec<(String, f64)> {
    let (mut size, mut count) = (0u32, 0u32);
    let st = unsafe { PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, None) };
    if st != PDH_MORE_DATA || size == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u64; (size as usize).div_ceil(8)];
    let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
    if unsafe { PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, Some(items)) } != 0 {
        return Vec::new();
    }
    unsafe { std::slice::from_raw_parts(items, count as usize) }
        .iter()
        .filter(|i| matches!(i.FmtValue.CStatus, 0 | 1))
        .map(|i| {
            let name = unsafe { i.szName.to_string() }.unwrap_or_default();
            (name, unsafe { i.FmtValue.Anonymous.doubleValue })
        })
        .collect()
}

fn list_gpu_specs(npu_luids: &[(u32, u32)]) -> Vec<GpuSpec> {
    let Ok(f): Result<IDXGIFactory1, _> = (unsafe { CreateDXGIFactory1() }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for i in 0..8 {
        let Ok(adapter) = (unsafe { f.EnumAdapters1(i) }) else { break };
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else { continue };
        if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
            continue;
        }
        let luid = (desc.AdapterLuid.HighPart as u32, desc.AdapterLuid.LowPart);
        if npu_luids.contains(&luid) {
            continue;
        }
        out.push(GpuSpec {
            luid,
            name: utf16_nul(&desc.Description),
            vendor_id: desc.VendorId,
            dedicated_total: desc.DedicatedVideoMemory as u64,
            shared_total: desc.SharedSystemMemory as u64,
        });
    }
    out
}

/// Returns `(dedicated_used, shared_used)` in bytes for the adapter matching `luid`.
pub fn gpu_memory_usage(luid: (u32, u32)) -> Option<(u64, u64)> {
    let f: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
    for i in 0..8 {
        let adapter = unsafe { f.EnumAdapters1(i) }.ok()?;
        let desc = unsafe { adapter.GetDesc1() }.ok()?;
        let cur = (desc.AdapterLuid.HighPart as u32, desc.AdapterLuid.LowPart);
        if cur != luid {
            continue;
        }
        let a3: IDXGIAdapter3 = adapter.cast().ok()?;
        let mut local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let mut non_local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let _ = unsafe { a3.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local) };
        let _ = unsafe { a3.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut non_local) };
        return Some((local.CurrentUsage, non_local.CurrentUsage));
    }
    None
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
    use windows::Win32::Foundation::LUID;
    use windows::Win32::Graphics::DXCore::{IDXCoreAdapter, IDXCoreAdapterFactory, IDXCoreAdapterList, InstanceLuid};
    use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    use windows::core::{GUID, HRESULT};

    const NPU: GUID = GUID::from_values(0xd46140c4, 0xadd7, 0x451b, [0x9e, 0x56, 0x06, 0xfe, 0x8c, 0x3b, 0x58, 0xed]);
    type Create = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> HRESULT;
    struct Module(HMODULE);
    impl Drop for Module {
        fn drop(&mut self) {
            unsafe {
                let _ = FreeLibrary(self.0);
            }
        }
    }
    unsafe {
        let Ok(h) = LoadLibraryExW(w!("dxcore.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return Vec::new() };
        let module = Module(h);
        let Some(symbol) = GetProcAddress(module.0, s!("DXCoreCreateAdapterFactory")) else { return Vec::new() };
        let create: Create = std::mem::transmute(symbol);
        let mut raw = std::ptr::null_mut();
        if create(&IDXCoreAdapterFactory::IID, &mut raw).is_err() || raw.is_null() {
            return Vec::new();
        }
        let factory = IDXCoreAdapterFactory::from_raw(raw);
        let Ok(list) = factory.CreateAdapterList::<IDXCoreAdapterList>(&[NPU]) else { return Vec::new() };
        (0..list.GetAdapterCount())
            .filter_map(|i| {
                let a = list.GetAdapter::<IDXCoreAdapter>(i).ok()?;
                if !a.IsPropertySupported(InstanceLuid) {
                    return None;
                }
                let mut luid = LUID::default();
                a.GetProperty(InstanceLuid, size_of_val(&luid), (&raw mut luid).cast()).ok()?;
                Some((luid.HighPart as u32, luid.LowPart))
            })
            .collect()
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

/// Metadata cache keyed by process creation identity and lowercased executable path.
#[derive(Default)]
pub struct Names {
    paths: HashMap<ProcId, Option<String>>,
    descriptions: HashMap<String, Option<String>>,
    companies: HashMap<String, Option<String>>,
    admin: HashMap<ProcId, bool>,
    users: HashMap<ProcId, Option<String>>,
    arches: HashMap<ProcId, Option<&'static str>>,
    priorities: HashMap<ProcId, Option<PriorityClass>>,
    efficiency: HashMap<ProcId, bool>,
}

impl Names {
    pub fn path(&mut self, id: ProcId) -> Option<String> {
        self.paths.entry(id).or_insert_with(|| exe_path_same(id)).clone()
    }

    pub fn describe(&mut self, path: &str) -> Option<String> {
        self.descriptions.entry(path.to_lowercase()).or_insert_with(|| file_description(path)).clone()
    }

    pub fn company(&mut self, path: &str) -> Option<String> {
        self.companies.entry(path.to_lowercase()).or_insert_with(|| file_company(path)).clone()
    }

    pub fn admin(&mut self, id: ProcId) -> bool {
        *self.admin.entry(id).or_insert_with(|| needs_admin_same(id))
    }

    pub fn user(&mut self, id: ProcId) -> Option<String> {
        self.users.entry(id).or_insert_with(|| process_user(id)).clone()
    }

    pub fn arch(&mut self, id: ProcId) -> Option<&'static str> {
        *self.arches.entry(id).or_insert_with(|| process_arch(id))
    }

    pub fn priority(&mut self, id: ProcId) -> Option<PriorityClass> {
        *self.priorities.entry(id).or_insert_with(|| process_priority(id))
    }

    pub fn efficiency(&mut self, id: ProcId) -> bool {
        *self.efficiency.entry(id).or_insert_with(|| is_efficiency_mode(id))
    }

    pub fn invalidate_mutable(&mut self) {
        self.priorities.clear();
        self.efficiency.clear();
    }

    /// Drop cached results for processes that are gone.
    pub fn retain(&mut self, alive: &HashSet<ProcId>) {
        self.admin.retain(|id, _| alive.contains(id));
        self.paths.retain(|id, _| alive.contains(id));
        self.users.retain(|id, _| alive.contains(id));
        self.arches.retain(|id, _| alive.contains(id));
        self.priorities.retain(|id, _| alive.contains(id));
        self.efficiency.retain(|id, _| alive.contains(id));
        if self.descriptions.len() > 512 || self.companies.len() > 512 {
            let paths: HashSet<_> = self.paths.values().filter_map(|p| p.as_ref().map(|s| s.to_lowercase())).collect();
            self.descriptions.retain(|path, _| paths.contains(path));
            self.companies.retain(|path, _| paths.contains(path));
        }
    }
}
