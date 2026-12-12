//! Pure calculations for the task manager.

use std::collections::HashMap;

use crate::config::SortBy;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ProcId {
    pub pid: u32,
    pub create_time: u64,
}

#[derive(Clone, Debug)]
pub struct ProcRaw {
    pub id: ProcId,
    pub image: String,
    pub cpu_100ns: u64,
    pub private_ws: u64,
}

#[derive(Clone, Debug)]
pub struct AppRow {
    /// Lowercase image name; the grouping key.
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

/// Share of the whole machine (0..100) a process used between two samples.
pub fn cpu_percent(prev: u64, cur: u64, elapsed_100ns: u64, cpus: u32) -> f32 {
    if cur < prev || elapsed_100ns == 0 || cpus == 0 {
        return 0.0;
    }
    let pct = (cur - prev) as f64 * 100.0 / (elapsed_100ns as f64 * cpus as f64);
    pct.min(100.0) as f32
}

/// Groups processes by lowercase image name; CPU from the previous sample's
/// counters (a process absent from `prev` contributes 0 on its first sample).
pub fn group(prev: &HashMap<ProcId, u64>, cur: &[ProcRaw], elapsed_100ns: u64, cpus: u32) -> Vec<AppRow> {
    let mut by_key: HashMap<String, AppRow> = HashMap::new();
    for p in cur {
        let key = p.image.to_lowercase();
        let cpu = prev.get(&p.id).map_or(0.0, |&before| cpu_percent(before, p.cpu_100ns, elapsed_100ns, cpus));
        let protected = is_protected(&key) || p.id.pid == 0 || p.id.pid == 4;
        let row = by_key.entry(key.clone()).or_insert_with(|| AppRow {
            display: display_fallback(&p.image),
            key,
            exe_path: None,
            procs: Vec::new(),
            cpu: 0.0,
            mem: 0,
            protected: false,
            admin: false,
        });
        row.procs.push(p.id);
        row.cpu = (row.cpu + cpu).min(100.0);
        row.mem += p.private_ws;
        row.protected |= protected;
    }
    by_key.into_values().collect()
}

/// The image name without a trailing `.exe`, used until a FileDescription is known.
pub fn display_fallback(image: &str) -> String {
    let lower = image.to_ascii_lowercase();
    match lower.strip_suffix(".exe") {
        Some(_) => image[..image.len() - 4].to_string(),
        None => image.to_string(),
    }
}

pub fn top_n(mut rows: Vec<AppRow>, sort: SortBy, n: usize) -> Vec<AppRow> {
    rows.sort_by(|a, b| {
        let primary = match sort {
            SortBy::Cpu => b.cpu.total_cmp(&a.cpu),
            SortBy::Memory => std::cmp::Ordering::Equal,
        };
        primary.then(b.mem.cmp(&a.mem)).then_with(|| a.key.cmp(&b.key))
    });
    rows.truncate(n);
    rows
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
    instance.rsplit_once("_engtype_").map(|(_, t)| t)
}

/// GPU % as Task Manager shows it: utilisation summed per engine type,
/// then the busiest type. None when there are no engine counters.
pub fn gpu_percent(instances: &[(String, f64)]) -> Option<f32> {
    if instances.is_empty() {
        return None;
    }
    let mut per_type: HashMap<&str, f64> = HashMap::new();
    for (name, v) in instances {
        if let Some(t) = engine_type(name) {
            *per_type.entry(t).or_default() += v;
        }
    }
    let busiest = per_type.values().copied().fold(0.0, f64::max);
    Some(busiest.min(100.0) as f32)
}

/// Whether any engine on the adapter with this LUID low part is doing work.
pub fn luid_busy(instances: &[(String, f64)], luid_low: u32) -> bool {
    let tag = format!("_0x{luid_low:08x}_");
    instances.iter().any(|(name, v)| *v > 0.0 && name.to_ascii_lowercase().contains(&tag))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(pid: u32, ct: u64, image: &str, cpu: u64, mem: u64) -> ProcRaw {
        ProcRaw { id: ProcId { pid, create_time: ct }, image: image.into(), cpu_100ns: cpu, private_ws: mem }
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
        assert_eq!((rows[0].key.as_str(), rows[0].mem, rows[0].procs.len()), ("chrome.exe", 150, 2));
        assert_eq!(rows[0].cpu, 50.0);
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
        let top: Vec<_> = top_n(rows, SortBy::Memory, 2).into_iter().map(|r| r.key).collect();
        assert_eq!(top, ["c", "a"]);
    }

    #[test]
    fn top_n_sorts_by_cpu_then_memory() {
        let rows = vec![row("x", 5.0, 1), row("y", 5.0, 9), row("z", 9.0, 0)];
        let top: Vec<_> = top_n(rows, SortBy::Cpu, 3).into_iter().map(|r| r.key).collect();
        assert_eq!(top, ["z", "y", "x"]);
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
    fn luid_busy_reads_engine_instances_for_that_adapter() {
        let inst = [("pid_1_luid_0x00000000_0x0000D5A1_phys_0_eng_0_engtype_3D".to_string(), 0.0), ("pid_2_luid_0x00000000_0x00011ABC_phys_0_eng_0_engtype_3D".to_string(), 4.0)];
        assert!(!luid_busy(&inst, 0xD5A1));
        assert!(luid_busy(&inst, 0x11ABC));
    }
}
