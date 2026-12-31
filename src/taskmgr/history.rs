//! Lightweight in-session resource history tracker for the App History page.

use std::collections::{HashMap, HashSet};

use super::calc::{ProcEntry, ProcessGroup};

#[derive(Clone, Debug)]
pub struct AppHistoryEntry {
    pub key: String,
    pub display: String,
    pub exe_path: Option<String>,
    pub cpu_time_100ns: u64,
    pub peak_mem: u64,
    pub disk_io_bytes: u64,
    pub gpu_active_ms: u64,
    pub running: bool,
}

#[derive(Default)]
struct Baseline {
    cpu: u64,
    io: u64,
}

/// Accumulates deltas since the Task Manager window opened (or since last reset).
#[derive(Default)]
pub struct HistoryTracker {
    entries: HashMap<String, AppHistoryEntry>,
    baselines: HashMap<super::calc::ProcId, Baseline>,
}

impl HistoryTracker {
    pub fn reset(&mut self) {
        self.entries.clear();
        self.baselines.clear();
    }

    pub fn record(&mut self, groups: &[ProcessGroup], procs: &[ProcEntry], elapsed_ms: u64) {
        let mut alive_keys = HashSet::new();
        let mut alive_pids = HashSet::new();
        for p in procs {
            alive_pids.insert(p.id);
        }
        self.baselines.retain(|id, _| alive_pids.contains(id));

        for g in groups {
            alive_keys.insert(g.key.clone());
            let entry = self.entries.entry(g.key.clone()).or_insert_with(|| AppHistoryEntry {
                key: g.key.clone(),
                display: g.display.clone(),
                exe_path: g.exe_path.clone(),
                cpu_time_100ns: 0,
                peak_mem: 0,
                disk_io_bytes: 0,
                gpu_active_ms: 0,
                running: true,
            });
            entry.running = true;
            entry.peak_mem = entry.peak_mem.max(g.mem);
            if g.gpu >= 0.5 {
                entry.gpu_active_ms = entry.gpu_active_ms.saturating_add(elapsed_ms);
            }
            for c in &g.children {
                match self.baselines.get_mut(&c.id) {
                    Some(prev) => {
                        entry.cpu_time_100ns = entry.cpu_time_100ns.saturating_add(c.cpu_time_100ns.saturating_sub(prev.cpu));
                        entry.disk_io_bytes = entry.disk_io_bytes.saturating_add(c.io_total_bytes.saturating_sub(prev.io));
                        prev.cpu = c.cpu_time_100ns;
                        prev.io = c.io_total_bytes;
                    }
                    None => {
                        self.baselines.insert(c.id, Baseline { cpu: c.cpu_time_100ns, io: c.io_total_bytes });
                    }
                }
            }
        }
        for (k, v) in &mut self.entries {
            if !alive_keys.contains(k) {
                v.running = false;
            }
        }
    }

    pub fn snapshot(&self) -> Vec<AppHistoryEntry> {
        let mut out: Vec<AppHistoryEntry> = self.entries.values().cloned().collect();
        out.sort_by(|a, b| b.cpu_time_100ns.cmp(&a.cpu_time_100ns).then(b.disk_io_bytes.cmp(&a.disk_io_bytes)).then_with(|| a.display.cmp(&b.display)));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::taskmgr::calc::{ProcId, ProcessCategory, ProcessStatus};

    fn make_group(key: &str, pid: u32, cpu: u64, io: u64, mem: u64, gpu: f32) -> (ProcessGroup, ProcEntry) {
        let entry = ProcEntry {
            id: ProcId { pid, create_time: 10 },
            display: key.into(),
            cpu_time_100ns: cpu,
            io_total_bytes: io,
            mem,
            gpu,
            ..Default::default()
        };
        let group = ProcessGroup {
            key: key.into(),
            display: key.into(),
            exe_path: None,
            company: None,
            category: ProcessCategory::App,
            status: ProcessStatus::Running,
            cpu: 0.0,
            mem,
            disk_bps: 0,
            gpu,
            session_ids: vec![1],
            children: vec![entry.clone()],
            protected: false,
            admin: false,
        };
        (group, entry)
    }

    #[test]
    fn tracker_accumulates_deltas_and_resets_cleanly() {
        let mut t = HistoryTracker::default();
        let (g1, p1) = make_group("app", 1, 100, 500, 1024, 0.0);
        t.record(&[g1], &[p1], 1000);
        assert_eq!(t.snapshot()[0].cpu_time_100ns, 0);

        let (g2, p2) = make_group("app", 1, 350, 1500, 2048, 2.0);
        t.record(&[g2], &[p2], 1000);
        let snap = t.snapshot();
        assert_eq!(snap[0].cpu_time_100ns, 250);
        assert_eq!(snap[0].disk_io_bytes, 1000);
        assert_eq!(snap[0].peak_mem, 2048);
        assert_eq!(snap[0].gpu_active_ms, 1000);
        assert!(snap[0].running);

        t.record(&[], &[], 1000);
        assert!(!t.snapshot()[0].running);

        t.reset();
        assert!(t.snapshot().is_empty());
    }
}
