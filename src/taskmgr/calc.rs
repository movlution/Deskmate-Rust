//! Pure calculations, grouping, sorting, filtering, tree traversal, and
//! formatting helpers for both the compact Notch panel and full Task Manager.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::config::SortBy;
pub use crate::platform::process::{PriorityClass, ProcId, ProcRaw, image_display_name as display_fallback};

#[derive(Clone, Debug)]
pub struct AppRow {
    /// Verified executable path (case-folded), or a unique unverified process key.
    pub key: String,
    pub display: String,
    pub exe_path: Option<String>,
    pub procs: Vec<ProcId>,
    /// 0..100, share of the whole machine.
    pub cpu: f32,
    pub mem: u64,
    pub protected: bool,
    /// At least one process runs elevated (we can't end it without admin).
    pub admin: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Default)]
pub enum ProcessCategory {
    App,
    #[default]
    Background,
    Windows,
}

impl ProcessCategory {
    pub fn label_key(self) -> &'static str {
        match self {
            ProcessCategory::App => k!("Apps"),
            ProcessCategory::Background => k!("Background processes"),
            ProcessCategory::Windows => k!("Windows processes"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Default)]
pub enum ProcessStatus {
    #[default]
    Running,
    Suspended,
    Efficiency,
}

#[derive(Clone, Debug, Default)]
pub struct ProcEntry {
    pub id: ProcId,
    pub parent_pid: u32,
    pub image: String,
    pub display: String,
    pub exe_path: Option<String>,
    pub company: Option<String>,
    pub user: Option<String>,
    pub arch: Option<&'static str>,
    pub priority: Option<PriorityClass>,
    pub session_id: u32,
    pub cpu: f32,
    pub cpu_time_100ns: u64,
    pub mem: u64,
    #[allow(dead_code)]
    pub working_set: u64,
    #[allow(dead_code)]
    pub commit_bytes: u64,
    pub disk_bps: u64,
    pub io_total_bytes: u64,
    pub gpu: f32,
    pub threads: u32,
    pub handles: u32,
    pub status: ProcessStatus,
    pub has_window: bool,
    pub protected: bool,
    pub admin: bool,
}

#[derive(Clone, Debug)]
pub struct ProcessGroup {
    pub key: String,
    pub display: String,
    pub exe_path: Option<String>,
    pub company: Option<String>,
    pub category: ProcessCategory,
    pub status: ProcessStatus,
    pub cpu: f32,
    pub mem: u64,
    pub disk_bps: u64,
    pub gpu: f32,
    pub session_ids: Vec<u32>,
    pub children: Vec<ProcEntry>,
    pub protected: bool,
    pub admin: bool,
}

impl ProcessGroup {
    pub fn procs(&self) -> Vec<ProcId> {
        self.children.iter().map(|c| c.id).collect()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpuEngineUsage {
    pub overall: f32,
    pub d3d: f32,
    pub copy: f32,
    pub video_decode: f32,
    pub video_encode: f32,
    pub compute: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Default)]
pub enum SortCol {
    Name,
    Pid,
    Status,
    User,
    #[default]
    Cpu,
    Memory,
    Disk,
    Gpu,
    Threads,
    Handles,
    Priority,
    Arch,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Default)]
pub enum SortDir {
    Asc,
    #[default]
    Desc,
}

impl SortDir {
    pub fn flipped(self) -> Self {
        match self {
            SortDir::Asc => SortDir::Desc,
            SortDir::Desc => SortDir::Asc,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Default)]
pub enum ProcessFilter {
    #[default]
    All,
    Apps,
    Background,
    Windows,
    HighUsage,
}

/// Share of the whole machine (0..100) a process used between two samples.
pub fn cpu_percent(prev: u64, cur: u64, elapsed_100ns: u64, cpus: u32) -> f32 {
    if cur < prev || elapsed_100ns == 0 || cpus == 0 {
        return 0.0;
    }
    let pct = (cur - prev) as f64 * 100.0 / (elapsed_100ns as f64 * cpus as f64);
    pct.min(100.0) as f32
}

/// Groups by verified executable path, not merely the filename. A process whose
/// path could not be proved remains isolated and never offers End task.
pub fn group(prev: &HashMap<ProcId, u64>, cur: &[ProcRaw], elapsed_100ns: u64, cpus: u32) -> Vec<AppRow> {
    let mut by_key: HashMap<String, AppRow> = HashMap::new();
    for p in cur {
        let key = p.path.as_ref().map(|p| format!("path:{}", p.to_lowercase()))
            .unwrap_or_else(|| format!("unverified:{}:{}", p.id.pid, p.id.create_time));
        let cpu = prev.get(&p.id).map_or(0.0, |&before| cpu_percent(before, p.cpu_100ns, elapsed_100ns, cpus));
        let protected = p.path.is_none() || is_protected(&p.image) || p.id.pid == 0 || p.id.pid == 4
            || p.id.pid == std::process::id();
        let row = by_key.entry(key.clone()).or_insert_with(|| AppRow {
            display: display_fallback(&p.image),
            key,
            exe_path: p.path.clone(),
            procs: Vec::new(),
            cpu: 0.0,
            mem: 0,
            protected: false,
            admin: false,
        });
        row.procs.push(p.id);
        row.cpu = (row.cpu + cpu).min(100.0);
        row.mem = row.mem.saturating_add(p.private_ws);
        row.protected |= protected;
    }
    by_key.into_values().map(|mut row| { row.procs.sort_by_key(|id| (id.pid,id.create_time)); row }).collect()
}

/// Builds grouped process rows for the full Task Manager Processes tab.
pub fn build_process_groups(procs: Vec<ProcEntry>) -> Vec<ProcessGroup> {
    let mut map: HashMap<String, ProcessGroup> = HashMap::new();
    for p in procs {
        let key = p
            .exe_path
            .as_ref()
            .map(|path| format!("path:{}", path.to_lowercase()))
            .unwrap_or_else(|| format!("unverified:{}:{}", p.id.pid, p.id.create_time));
        let g = map.entry(key.clone()).or_insert_with(|| ProcessGroup {
            key,
            display: p.display.clone(),
            exe_path: p.exe_path.clone(),
            company: p.company.clone(),
            category: ProcessCategory::Background,
            status: ProcessStatus::Running,
            cpu: 0.0,
            mem: 0,
            disk_bps: 0,
            gpu: 0.0,
            session_ids: Vec::new(),
            children: Vec::new(),
            protected: false,
            admin: false,
        });
        g.cpu = (g.cpu + p.cpu).min(100.0);
        g.mem = g.mem.saturating_add(p.mem);
        g.disk_bps = g.disk_bps.saturating_add(p.disk_bps);
        g.gpu = g.gpu.max(p.gpu).min(100.0);
        if !g.session_ids.contains(&p.session_id) {
            g.session_ids.push(p.session_id);
        }
        g.protected |= p.protected;
        g.admin |= p.admin;
        if g.company.is_none() && p.company.is_some() {
            g.company = p.company.clone();
        }
        if g.display.is_empty() && !p.display.is_empty() {
            g.display = p.display.clone();
        }
        g.children.push(p);
    }
    let mut groups: Vec<ProcessGroup> = map
        .into_values()
        .map(|mut g| {
            let has_win = g.children.iter().any(|c| c.has_window);
            let is_windows = g.protected
                || g.exe_path.as_deref().is_some_and(|p| p.to_ascii_lowercase().contains(r"\windows\system32\"))
                    && g.children.iter().all(|c| c.user.as_deref().is_some_and(|u| u.eq_ignore_ascii_case("system") || u.eq_ignore_ascii_case("local service") || u.eq_ignore_ascii_case("network service")));
            g.category = if has_win {
                ProcessCategory::App
            } else if is_windows {
                ProcessCategory::Windows
            } else {
                ProcessCategory::Background
            };
            g.status = if g.children.iter().all(|c| c.status == ProcessStatus::Suspended) {
                ProcessStatus::Suspended
            } else if g.children.iter().any(|c| c.status == ProcessStatus::Efficiency) {
                ProcessStatus::Efficiency
            } else {
                ProcessStatus::Running
            };
            g.children.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then(b.mem.cmp(&a.mem)).then(a.id.pid.cmp(&b.id.pid)));
            g
        })
        .collect();
    groups.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then(b.mem.cmp(&a.mem)).then_with(|| a.key.cmp(&b.key)));
    groups
}

/// Collects a process and all its verified descendants (children before parent).
/// Guards against PID reuse by requiring `child.create_time >= parent.create_time`.
pub fn collect_process_tree(root: ProcId, all: &[ProcEntry]) -> Vec<ProcId> {
    let mut by_parent: HashMap<u32, Vec<&ProcEntry>> = HashMap::new();
    for p in all {
        by_parent.entry(p.parent_pid).or_default().push(p);
    }
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    let mut ordered = Vec::new();
    visited.insert(root);
    queue.push_back(root);
    while let Some(parent) = queue.pop_front() {
        ordered.push(parent);
        if let Some(kids) = by_parent.get(&parent.pid) {
            for kid in kids {
                if kid.id.create_time >= parent.create_time && visited.insert(kid.id) {
                    queue.push_back(kid.id);
                }
            }
        }
    }
    ordered.reverse();
    ordered
}

/// Select by reference so changing the sort can reuse the sample. The grouping
/// key is unique, so equal CPU and memory readings have a deterministic order.
pub fn top_n(rows: &[AppRow], sort: SortBy, n: usize) -> Vec<AppRow> {
    if n == 0 {
        return Vec::new();
    }
    let compare = |a: &&AppRow, b: &&AppRow| {
        let primary = match sort {
            SortBy::Cpu => b.cpu.total_cmp(&a.cpu),
            SortBy::Memory => std::cmp::Ordering::Equal,
        };
        primary.then(b.mem.cmp(&a.mem)).then_with(|| a.key.cmp(&b.key))
    };
    let mut best: Vec<_> = rows.iter().collect();
    if n < best.len() {
        best.select_nth_unstable_by(n, compare);
        best.truncate(n);
    }
    best.sort_unstable_by(compare);
    best.into_iter().cloned().collect()
}

const PROTECTED: [&str; 13] = [
    "system",
    "registry",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "lsass.exe",
    "memcompression",
    "memory compression",
    "dwm.exe",
    "fontdrvhost.exe",
    "deskmate.exe",
];

pub fn is_protected(image: &str) -> bool {
    let lower = image.to_lowercase();
    PROTECTED.contains(&lower.as_str())
}

/// Engine instance name -> its engine type (`..._engtype_3D` -> `3D`).
fn engine_type(instance: &str) -> Option<&str> {
    instance.rsplit_once("_engtype_").map(|(_, t)| t).filter(|t| !t.trim().is_empty())
}

fn instance_pid(instance: &str) -> Option<u32> {
    let rest = instance.strip_prefix("pid_")?;
    let digits = rest.split('_').next()?;
    digits.parse::<u32>().ok()
}

/// Sum processes sharing an engine, then take the busiest engine.
/// An idle engine gives zero. No usable counters gives None.
pub fn gpu_percent(instances: &[(String, f64)]) -> Option<f32> {
    engines_percent(instances, |_| true)
}

/// Per-PID GPU utilization: sums engines across the same `(pid, adapter, engine)`,
/// then picks the busiest engine for each PID.
pub fn per_pid_gpu(instances: &[(String, f64)]) -> HashMap<u32, f32> {
    let mut by_eng: HashMap<(u32, Option<(u32, u32)>, &str), f64> = HashMap::new();
    for (name, v) in instances {
        if !v.is_finite() || *v <= 0.0 {
            continue;
        }
        let Some(pid) = instance_pid(name) else { continue };
        let Some(t) = engine_type(name) else { continue };
        let engine = name.split_once("_phys_").map_or(t, |(_, tail)| tail);
        *by_eng.entry((pid, adapter(name), engine)).or_insert(0.0) += *v;
    }
    let mut out: HashMap<u32, f32> = HashMap::new();
    for ((pid, _, _), val) in by_eng {
        let clamped = val.min(100.0) as f32;
        out.entry(pid).and_modify(|cur| *cur = cur.max(clamped)).or_insert(clamped);
    }
    out
}

/// Detailed engine utilization breakdown for one adapter LUID.
pub fn per_adapter_engines(instances: &[(String, f64)], luid: (u32, u32)) -> GpuEngineUsage {
    let mut by_eng: HashMap<(&str, &str), f64> = HashMap::new();
    for (name, v) in instances {
        if !v.is_finite() || *v < 0.0 {
            continue;
        }
        if adapter(name) != Some(luid) {
            continue;
        }
        let Some(t) = engine_type(name) else { continue };
        let engine = name.split_once("_phys_").map_or(t, |(_, tail)| tail);
        *by_eng.entry((t, engine)).or_insert(0.0) += *v;
    }
    let mut usage = GpuEngineUsage::default();
    for ((kind, _), val) in by_eng {
        let pct = val.min(100.0) as f32;
        usage.overall = usage.overall.max(pct);
        match kind.to_ascii_lowercase().as_str() {
            "3d" => usage.d3d = usage.d3d.max(pct),
            "copy" => usage.copy = usage.copy.max(pct),
            "videodecode" | "video decode" => usage.video_decode = usage.video_decode.max(pct),
            "videoencode" | "video encode" | "videoprocessing" => usage.video_encode = usage.video_encode.max(pct),
            "compute" => usage.compute = usage.compute.max(pct),
            _ => {}
        }
    }
    usage
}

/// Computes `(per_core_pct, overall_kernel_pct)` from `(idle, kernel, user)` deltas.
/// `kernel` includes `idle` as returned by `SystemProcessorPerformanceInformation`.
pub fn per_core_cpu(prev: &[(u64, u64, u64)], cur: &[(u64, u64, u64)]) -> (Vec<f32>, f32) {
    let n = prev.len().min(cur.len());
    if n == 0 {
        return (Vec::new(), 0.0);
    }
    let mut cores = Vec::with_capacity(n);
    let mut sum_total = 0.0f64;
    let mut sum_kernel = 0.0f64;
    for i in 0..n {
        let d_idle = cur[i].0.saturating_sub(prev[i].0) as f64;
        let d_kern_raw = cur[i].1.saturating_sub(prev[i].1) as f64;
        let d_user = cur[i].2.saturating_sub(prev[i].2) as f64;
        let d_total = d_kern_raw + d_user;
        if d_total <= 0.0 {
            cores.push(0.0);
            continue;
        }
        let active = (d_total - d_idle).max(0.0);
        let kernel = (d_kern_raw - d_idle).max(0.0);
        cores.push((active * 100.0 / d_total).clamp(0.0, 100.0) as f32);
        sum_total += d_total;
        sum_kernel += kernel;
    }
    let kern_pct = if sum_total > 0.0 { (sum_kernel * 100.0 / sum_total).clamp(0.0, 100.0) as f32 } else { 0.0 };
    (cores, kern_pct)
}

/// Engine percentage over only the instances whose full adapter LUID
/// `keep` accepts (None: the name names no adapter). An NPU's engines say
/// `engtype_Compute`, like a GPU's compute engines — only the LUID tells
/// them apart.
pub fn engines_percent(instances: &[(String, f64)], keep: impl Fn(Option<(u32, u32)>) -> bool) -> Option<f32> {
    let mut engines = HashMap::new();
    for (name, v) in instances {
        if !v.is_finite() || *v < 0.0 {
            continue;
        }
        if let Some(t) = engine_type(name) {
            if !keep(adapter(name)) {
                continue;
            }
            let engine = name.split_once("_phys_").map(|(_, tail)| tail);
            *engines.entry((adapter(name), engine.unwrap_or(t))).or_insert(0.0) += v;
        }
    }
    let busiest = engines.values().copied().reduce(f64::max)?;
    Some(busiest.min(100.0) as f32)
}

/// Only genuine work on this exact adapter may wake its temperature query.
pub fn luid_busy(instances: &[(String, f64)], luid: (u32, u32)) -> bool {
    instances.iter().any(|(name, v)| {
        v.is_finite() && *v > 0.0 && engine_type(name).is_some()
            && adapter(name) == Some(luid)
    })
}

fn adapter(name: &str) -> Option<(u32, u32)> {
    let hex = |s: &str| {
        let digits = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?;
        u32::from_str_radix(digits, 16).ok()
    };
    let mut fields = name.split_once("_luid_")?.1.split('_');
    Some((hex(fields.next()?)?, hex(fields.next()?)?))
}

pub fn fmt_uptime(ms: u64) -> String {
    let secs = ms / 1000;
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    let s = secs % 60;
    format!("{days}:{hours:02}:{mins:02}:{s:02}")
}

pub fn fmt_cpu_time(t100ns: u64) -> String {
    let secs = t100ns / 10_000_000;
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    format!("{h}:{m:02}:{s:02}")
}

pub fn fmt_bits_rate(bytes_per_sec: u64) -> String {
    let bits = bytes_per_sec.saturating_mul(8) as f64;
    if bits < 1_000_000.0 {
        format!("{:.0} Kbps", bits / 1_000.0)
    } else if bits < 1_000_000_000.0 {
        format!("{:.1} Mbps", bits / 1_000_000.0)
    } else {
        format!("{:.2} Gbps", bits / 1_000_000_000.0)
    }
}

pub fn fmt_bytes_short(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b < KIB {
        format!("{bytes} B")
    } else if b < MIB {
        format!("{:.0} KB", b / KIB)
    } else if b < GIB {
        format!("{:.1} MB", b / MIB)
    } else {
        format!("{:.1} GB", b / GIB)
    }
}

pub fn fmt_mhz(mhz: u32) -> String {
    if mhz == 0 {
        "—".into()
    } else if mhz >= 1000 {
        format!("{:.2} GHz", mhz as f64 / 1000.0)
    } else {
        format!("{mhz} MHz")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(pid: u32, ct: u64, image: &str, cpu: u64, mem: u64) -> ProcRaw {
        ProcRaw { id: ProcId { pid, create_time: ct }, image: image.into(), path: Some(format!(r"C:\Fixture\{}", image.to_ascii_lowercase())), cpu_100ns: cpu, private_ws: mem, ..Default::default() }
    }

    #[test]
    fn cpu_percent_normalises_by_cpus() {
        assert_eq!(cpu_percent(0, 10_000_000, 10_000_000, 4), 25.0);
    }

    #[test]
    fn cpu_percent_zero_on_counter_reset() {
        assert_eq!(cpu_percent(500, 100, 10_000_000, 4), 0.0);
        assert_eq!(cpu_percent(0, 100, 0, 4), 0.0);
        assert_eq!(cpu_percent(0, 99_000_000, 10_000_000, 1), 100.0);
    }

    #[test]
    fn group_sums_chrome_processes() {
        let prev = HashMap::from([(ProcId { pid: 1, create_time: 1 }, 0), (ProcId { pid: 2, create_time: 1 }, 0)]);
        let cur = [raw(1, 1, "chrome.exe", 5_000_000, 100), raw(2, 1, "Chrome.exe", 5_000_000, 50)];
        let rows = group(&prev, &cur, 10_000_000, 2);
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].key.as_str(), rows[0].mem, rows[0].procs.len()), (r"path:c:\fixture\chrome.exe", 150, 2));
        assert_eq!(rows[0].cpu, 50.0);
    }

    #[test]
    fn same_basename_different_paths_are_never_grouped_for_end_task() {
        let a=raw(100,1,"helper.exe",0,10);
        let mut b=raw(101,1,"helper.exe",0,20); b.path=Some(r"D:\Other\helper.exe".into());
        let mut c=raw(102,1,"helper.exe",0,30); c.path=None;
        let mut d=raw(103,1,"helper.exe",0,40); d.path=None;
        let rows=group(&HashMap::new(),&[a,b,c,d],1,1);
        assert_eq!(rows.len(),4);
        assert!(rows.iter().filter(|r| r.exe_path.is_none()).all(|r| r.protected && r.procs.len()==1));
        assert_eq!(rows.iter().filter(|r| r.exe_path.is_some()).count(),2);
    }

    #[test]
    fn new_process_contributes_zero_cpu_first_sample() {
        let rows = group(&HashMap::new(), &[raw(9, 1, "new.exe", 9_000_000, 1)], 10_000_000, 1);
        assert_eq!(rows[0].cpu, 0.0);
    }

    #[test]
    fn proc_id_distinguishes_reused_pid() {
        let prev = HashMap::from([(ProcId { pid: 7, create_time: 1 }, 1_000)]);
        let rows = group(&prev, &[raw(7, 2, "a.exe", 9_000_000, 1)], 10_000_000, 1);
        assert_eq!(rows[0].cpu, 0.0, "a new process with a reused pid starts from zero");
    }

    fn row(key: &str, cpu: f32, mem: u64) -> AppRow {
        AppRow { key: key.into(), display: key.into(), exe_path: None, procs: vec![], cpu, mem, protected: false, admin: false }
    }

    #[test]
    fn top_n_sorts_by_memory_with_ties_by_name() {
        let rows = vec![row("b", 1.0, 10), row("a", 2.0, 10), row("c", 0.0, 99)];
        let top: Vec<_> = top_n(&rows, SortBy::Memory, 2).into_iter().map(|r| r.key).collect();
        assert_eq!(top, ["c", "a"]);
    }

    #[test]
    fn top_n_sorts_by_cpu_then_memory() {
        let rows = vec![row("x", 5.0, 1), row("y", 5.0, 9), row("z", 9.0, 0)];
        let top: Vec<_> = top_n(&rows, SortBy::Cpu, 3).into_iter().map(|r| r.key).collect();
        assert_eq!(top, ["z", "y", "x"]);
    }

    #[test]
    fn compact_limits_preserve_order_and_leave_the_full_sample_available() {
        let rows: Vec<_> = (0..37).rev().map(|i| row(&format!("app-{i:02}"), (i % 5) as f32, i % 3)).collect();
        for sort in [SortBy::Cpu, SortBy::Memory] {
            let mut expected: Vec<_> = rows.iter().collect();
            expected.sort_by(|a, b| {
                let cpu = if sort == SortBy::Cpu { b.cpu.total_cmp(&a.cpu) } else { std::cmp::Ordering::Equal };
                cpu.then(b.mem.cmp(&a.mem)).then_with(|| a.key.cmp(&b.key))
            });
            for limit in [0, 1, 8, 36, 37, 50] {
                let actual = top_n(&rows, sort, limit);
                assert!(actual.iter().map(|r| &r.key).eq(expected.iter().take(limit).map(|r| &r.key)));
            }
        }
        assert_eq!(rows[0].key, "app-36");
        assert!(top_n(&[], SortBy::Cpu, 1).is_empty());
    }

    #[test]
    fn protected_is_case_insensitive() {
        assert!(is_protected("CSRSS.EXE"));
        assert!(is_protected("Deskmate.exe"));
        assert!(is_protected("Memory Compression"));
        assert!(!is_protected("chrome.exe"));
    }

    #[test]
    fn gpu_percent_takes_the_busiest_engine_type() {
        let inst = [
            ("pid_1_luid_0x0_0x1_phys_0_eng_0_engtype_3D".to_string(), 20.0),
            ("pid_2_luid_0x0_0x1_phys_0_eng_0_engtype_3D".to_string(), 15.0),
            ("pid_3_luid_0x0_0x1_phys_0_eng_5_engtype_VideoDecode".to_string(), 30.0),
        ];
        assert_eq!(gpu_percent(&inst), Some(35.0));
        assert_eq!(gpu_percent(&[]), None);
    }

    #[test]
    fn per_pid_gpu_and_adapter_engines_aggregate_cleanly() {
        let inst = [
            ("pid_42_luid_0x0_0x1_phys_0_eng_0_engtype_3D".to_string(), 12.0),
            ("pid_42_luid_0x0_0x1_phys_0_eng_0_engtype_3D".to_string(), 8.0),
            ("pid_42_luid_0x0_0x1_phys_0_eng_2_engtype_VideoDecode".to_string(), 15.0),
            ("pid_99_luid_0x0_0x2_phys_0_eng_0_engtype_Copy".to_string(), 40.0),
        ];
        let pids = per_pid_gpu(&inst);
        assert_eq!(pids.get(&42), Some(&20.0));
        assert_eq!(pids.get(&99), Some(&40.0));
        let eng = per_adapter_engines(&inst, (0, 1));
        assert_eq!(eng.d3d, 20.0);
        assert_eq!(eng.video_decode, 15.0);
        assert_eq!(eng.copy, 0.0);
        assert_eq!(eng.overall, 20.0);
    }

    #[test]
    fn per_core_cpu_computes_utilization_and_kernel_share() {
        let prev = [(100, 200, 100), (0, 100, 100)];
        let cur = [(150, 280, 120), (0, 150, 150)];
        let (cores, kern) = per_core_cpu(&prev, &cur);
        assert_eq!(cores.len(), 2);
        assert!((cores[0] - 50.0).abs() < 0.1);
        assert!((cores[1] - 100.0).abs() < 0.1);
        assert!(kern > 0.0 && kern <= 100.0);
    }

    #[test]
    fn process_tree_returns_descendants_first_and_skips_reused_pids() {
        let entry = |pid, ppid, ct| ProcEntry { id: ProcId { pid, create_time: ct }, parent_pid: ppid, ..Default::default() };
        let all = [
            entry(10, 1, 100),
            entry(20, 10, 200),
            entry(30, 20, 300),
            entry(40, 10, 50), // older than parent => reused PID, excluded
        ];
        let tree = collect_process_tree(ProcId { pid: 10, create_time: 100 }, &all);
        assert_eq!(tree.iter().map(|p| p.pid).collect::<Vec<_>>(), [30, 20, 10]);
    }

    #[test]
    fn formatters_produce_windows_task_manager_units() {
        assert_eq!(fmt_uptime(90_061_000), "1:01:01:01");
        assert_eq!(fmt_cpu_time(36_610_000_000), "1:01:01");
        assert_eq!(fmt_bits_rate(125_000), "1.0 Mbps");
        assert_eq!(fmt_bytes_short(1536 * 1024 * 1024), "1.5 GB");
        assert_eq!(fmt_mhz(3400), "3.40 GHz");
        assert_eq!(fmt_mhz(0), "—");
    }

    #[test]
    fn luid_busy_reads_engine_instances_for_that_adapter() {
        let inst = [
            ("pid_1_luid_0x00000000_0x0000D5A1_phys_0_eng_0_engtype_3D".to_string(), 0.0),
            ("pid_2_luid_0x00000000_0x00011ABC_phys_0_eng_0_engtype_3D".to_string(), 4.0),
        ];
        assert!(!luid_busy(&inst, (0, 0xD5A1)));
        assert!(luid_busy(&inst, (0, 0x11ABC)));
    }

    #[test]
    fn missing_engine_names_do_not_report_zero_usage() {
        assert_eq!(gpu_percent(&[("_Total".into(), 18.0), ("x_engtype_".into(), 5.0)]), None);
        assert_eq!(gpu_percent(&[("x_engtype_3D".into(), 0.0)]), Some(0.0));
    }

    #[test]
    fn one_bad_reading_does_not_hide_the_other_processes() {
        let name = "x_engtype_3D".to_string();
        for bad in [-10.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(gpu_percent(&[(name.clone(), bad)]), None);
            assert_eq!(gpu_percent(&[(name.clone(), bad), (name.clone(), 24.0)]), Some(24.0));
        }
    }

    #[test]
    fn the_high_half_of_an_adapter_id_is_not_its_low_half() {
        let inst = [("pid_1_luid_0x000000AB_0x00000012_phys_0_eng_0_engtype_3D".into(), 5.0)];
        assert!(!luid_busy(&inst, (0, 0xab)));
        assert!(!luid_busy(&inst, (0, 0x12)));
        assert!(luid_busy(&inst, (0xab, 0x12)));
        assert!(luid_busy(&[("pid_1_luid_0x0_0Xab_phys_0_eng_0_engtype_3D".into(), 1.0)], (0, 0xab)));
    }

    #[test]
    fn full_luid_prevents_a_wake_on_a_different_adapter_with_the_same_low_half() {
        let inst = [("pid_1_luid_0x1_0x9_phys_0_eng_0_engtype_Compute".to_owned(), 40.0)];
        assert!(!luid_busy(&inst, (0, 9)));
        assert!(luid_busy(&inst, (1, 9)));
    }

    #[test]
    fn only_a_live_engine_can_mark_an_adapter_busy() {
        let name = "pid_2_luid_0x0_0x1_phys_0_eng_0_engtype_3D";
        for value in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(!luid_busy(&[(name.into(), value)], (0, 1)));
        }
        assert!(!luid_busy(&[("pid_2_luid_0x0_0x1_phys_0".into(), 12.0)], (0, 1)));
    }

    #[test]
    fn two_graphics_cards_do_not_share_a_three_d_counter() {
        let samples = [
            ("pid_1_luid_0x0_0x1_phys_0_eng_0_engtype_3D".into(), 40.0),
            ("pid_2_luid_0x0_0x2_phys_0_eng_0_engtype_3D".into(), 35.0),
            ("pid_3_luid_0x0_0x1_phys_0_eng_0_engtype_3D".into(), 10.0),
        ];
        assert_eq!(gpu_percent(&samples), Some(50.0));
    }

    #[test]
    fn separate_engines_of_the_same_kind_can_work_in_parallel() {
        let samples = [
            ("pid_1_luid_0x0_0x1_phys_0_eng_0_engtype_Copy".into(), 30.0),
            ("pid_2_luid_0x0_0x1_phys_0_eng_1_engtype_Copy".into(), 50.0),
            ("pid_3_luid_0x0_0x1_phys_1_eng_1_engtype_Copy".into(), 40.0),
        ];
        assert_eq!(gpu_percent(&samples), Some(50.0));
    }

    #[test]
    fn engines_of_other_adapters_can_be_left_out() {
        let inst = [
            ("pid_1_luid_0x0_0x1_phys_0_eng_0_engtype_3D".to_string(), 40.0),
            ("pid_2_luid_0x0_0x9_phys_0_eng_0_engtype_Compute".to_string(), 70.0),
        ];
        let on_npu = |id: Option<(u32, u32)>| id == Some((0, 9));
        let not_npu = |id: Option<(u32, u32)>| id != Some((0, 9));
        assert_eq!(engines_percent(&inst, on_npu), Some(70.0));
        assert_eq!(engines_percent(&inst, |id| id == Some((1, 9))), None);
        assert_eq!(engines_percent(&inst, not_npu), Some(40.0));
        assert_eq!(engines_percent(&inst, |id| id == Some((0, 0x55))), None);
        assert_eq!(engines_percent(&inst, |_| true), gpu_percent(&inst));
        assert_eq!(engines_percent(&[("x_engtype_3D".into(), 30.0)], on_npu), None);
        assert_eq!(engines_percent(&[("x_engtype_3D".into(), 30.0)], not_npu), Some(30.0));
    }

    #[test]
    fn a_busy_sample_cannot_leak_into_the_next_reading() {
        let name = |pid| format!("pid_{pid}_luid_0x0_0x1_phys_0_eng_2_engtype_3D");
        assert_eq!(gpu_percent(&[(name(1), 70.0), (name(2), 45.0)]), Some(100.0));
        assert_eq!(gpu_percent(&[(name(1), 0.0)]), Some(0.0));
        assert_eq!(gpu_percent(&[]), None);
    }
}
