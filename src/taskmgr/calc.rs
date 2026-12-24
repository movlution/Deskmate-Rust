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
    /// Verified full image path from the same process creation identity.
    pub path: Option<String>,
    pub cpu_100ns: u64,
    pub private_ws: u64,
}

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
    instance.rsplit_once("_engtype_").map(|(_, t)| t).filter(|t| !t.trim().is_empty())
}

/// Sum processes sharing an engine, then take the busiest engine.
/// An idle engine gives zero. No usable counters gives None.
pub fn gpu_percent(instances: &[(String, f64)]) -> Option<f32> {
    engines_percent(instances, |_| true)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(pid: u32, ct: u64, image: &str, cpu: u64, mem: u64) -> ProcRaw {
        ProcRaw { id: ProcId { pid, create_time: ct }, image: image.into(), path: Some(format!(r"C:\Fixture\{}", image.to_ascii_lowercase())), cpu_100ns: cpu, private_ws: mem }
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
        // No adapter of that kind: no figure at all, and the GPU figure is untouched.
        assert_eq!(engines_percent(&inst, |id| id == Some((0, 0x55))), None);
        assert_eq!(engines_percent(&inst, |_| true), gpu_percent(&inst));
        // A name that names no adapter is never an NPU engine, but stays in the GPU figure.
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
