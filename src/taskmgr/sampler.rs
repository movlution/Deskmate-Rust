//! The sampling thread. Started when the task manager panel opens and
//! stopped when it closes, so it costs nothing the rest of the time.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use super::calc::{AppRow, ProcId, display_fallback, group, top_n};
use super::sys::{self, Names, Nvml, Pdh, ProcReader};
use crate::config::SortBy;
use crate::events::{AppEvent, EventSender};

const SAMPLE_MS: u64 = 1000;
/// The first sample comes sooner so the panel fills almost at once.
const FIRST_SAMPLE_MS: u64 = 300;

#[derive(Clone, Debug, Default)]
pub struct SystemSample {
    pub cpu: f32,
    pub mem_used: u64,
    pub mem_total: u64,
    pub gpu: Option<f32>,
    pub gpu_temp_c: Option<u32>,
    /// Hardware stays present even when an individual sample is missing.
    pub has_npu: bool,
    pub npu: Option<f32>,
    pub disk_bps: u64,
    pub net_bps: u64,
    pub apps: Vec<AppRow>,
}

enum Cmd {
    Sort(SortBy),
    Stop,
}

pub struct Sampler {
    generation: u64,
    cmd: Sender<Cmd>,
}

impl Sampler {
    pub fn start(tx: EventSender, rows: usize, sort: SortBy) -> Sampler {
        static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
        let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let (cmd, rx) = channel();
        let spawned = std::thread::Builder::new().name("taskmgr-sampler".into()).spawn(move || {
            let mut st = State::new(rows, sort);
            st.prime();
            let mut wait = FIRST_SAMPLE_MS;
            loop {
                match rx.recv_timeout(Duration::from_millis(wait)) {
                    Ok(Cmd::Sort(s)) => {
                        st.sort = s;
                        tx.send(AppEvent::TaskSample { generation, sample: st.resend() });
                        continue;
                    }
                    Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {}
                }
                tx.send(AppEvent::TaskSample { generation, sample: st.sample() });
                wait = SAMPLE_MS;
            }
        });
        if let Err(e) = spawned {
            crate::log::debug(&format!("task manager sampler failed to start: {e}"));
        }
        Sampler { generation, cmd }
    }

    pub fn accepts(&self, generation: u64) -> bool {
        self.generation == generation
    }

    pub fn set_sort(&self, s: SortBy) {
        let _ = self.cmd.send(Cmd::Sort(s));
    }

    /// Signals the thread and returns at once; it exits within one wait.
    pub fn stop(self) {
        let _ = self.cmd.send(Cmd::Stop);
    }
}

struct State {
    rows: usize,
    sort: SortBy,
    procs: ProcReader,
    names: Names,
    pdh: Option<Pdh>,
    nvidia: Option<(u32, u32)>,
    npu_luids: Vec<(u32, u32)>,
    nvml: Option<Nvml>,
    nvml_failed: bool,
    prev_cpu: HashMap<ProcId, u64>,
    prev_sys: Option<(u64, u64)>,
    prev_net: u64,
    prev_at: Instant,
    cpus: u32,
    last: SystemSample,
    all_rows: Vec<AppRow>,
}

impl State {
    fn new(rows: usize, sort: SortBy) -> State {
        State {
            rows,
            sort,
            procs: ProcReader::default(),
            names: Names::default(),
            pdh: Pdh::open(),
            nvidia: sys::nvidia_luid(),
            npu_luids: sys::npu_luids(),
            nvml: None,
            nvml_failed: false,
            prev_cpu: HashMap::new(),
            prev_sys: None,
            prev_net: 0,
            prev_at: Instant::now(),
            cpus: std::thread::available_parallelism().map_or(1, |n| n.get() as u32),
            last: SystemSample::default(),
            all_rows: Vec::new(),
        }
    }

    /// Baseline counters so the first real sample has deltas.
    fn prime(&mut self) {
        self.prev_cpu = self.procs.read().into_iter().map(|p| (p.id, p.cpu_100ns)).collect();
        self.prev_sys = sys::system_times();
        self.prev_net = sys::net_octets();
        if let Some(p) = &self.pdh {
            p.collect();
        }
        self.prev_at = Instant::now();
    }

    fn sample(&mut self) -> SystemSample {
        let now = Instant::now();
        let elapsed_100ns = (now - self.prev_at).as_nanos() as u64 / 100;
        let secs = (now - self.prev_at).as_secs_f64().max(0.001);
        self.prev_at = now;

        let mut raw = self.procs.read();
        // Resolve once per PID+creation time on the sampler worker, never by basename.
        for p in &mut raw { p.path=self.names.path(p.id); }
        self.all_rows = group(&self.prev_cpu, &raw, elapsed_100ns, self.cpus);
        self.prev_cpu = raw.iter().map(|p| (p.id, p.cpu_100ns)).collect();
        let alive: HashSet<ProcId> = self.prev_cpu.keys().copied().collect();
        self.names.retain(&alive);

        let sys_now = sys::system_times();
        let cpu = match (self.prev_sys, sys_now) {
            (Some(a), Some(b)) => sys::system_cpu(a, b),
            _ => 0.0,
        };
        self.prev_sys = sys_now;

        let net = sys::net_octets();
        let net_bps = (net.saturating_sub(self.prev_net) as f64 / secs) as u64;
        self.prev_net = net;

        let (gpu, gpu_temp_c, npu, disk_bps) = self.gpu_and_disk();
        let (mem_used, mem_total) = sys::memory();
        self.last = SystemSample { cpu, mem_used, mem_total, gpu, gpu_temp_c, has_npu: !self.npu_luids.is_empty(), npu, disk_bps, net_bps, apps: Vec::new() };
        self.resend()
    }

    /// The last machine totals with the rows re-sorted (after a sort change).
    fn resend(&mut self) -> SystemSample {
        let mut top = top_n(self.all_rows.clone(), self.sort, self.rows);
        for row in &mut top {
            let desc = row.exe_path.as_deref().and_then(|path| self.names.describe(path));
            row.display = desc.unwrap_or_else(|| display_fallback(&row.display));
            row.admin = !row.protected && row.procs.iter().any(|&id| self.names.admin(id));
        }
        SystemSample { apps: top, ..self.last.clone() }
    }

    fn gpu_and_disk(&mut self) -> (Option<f32>, Option<u32>, Option<f32>, u64) {
        let Some(pdh) = &self.pdh else { return (None, None, None, 0) };
        pdh.collect();
        let inst = pdh.gpu_instances();
        let disk = pdh.disk_bps();
        let (gpu, npu) = if self.npu_luids.is_empty() {
            (super::calc::gpu_percent(&inst), None)
        } else {
            let is_npu = |id: Option<(u32, u32)>| id.is_some_and(|id| self.npu_luids.contains(&id));
            (super::calc::engines_percent(&inst, |id| !is_npu(id)), super::calc::engines_percent(&inst, is_npu))
        };
        // Only ask NVML while the NVIDIA GPU is already awake: querying a
        // sleeping laptop dGPU would wake it and cost battery.
        let awake = self.nvidia.is_some_and(|luid| super::calc::luid_busy(&inst, luid));
        if awake && self.nvml.is_none() && !self.nvml_failed {
            self.nvml = Nvml::load();
            self.nvml_failed = self.nvml.is_none();
        }
        let temp = if awake { self.nvml.as_ref().and_then(Nvml::temperature) } else { None };
        (gpu, temp, npu, disk)
    }
}

#[cfg(test)]
mod generation_tests {
    use super::*;

    #[test]
    fn the_reopened_sampler_rejects_prior_generations() {
        let (cmd, _rx) = channel();
        let reopened = Sampler { generation: 43, cmd };
        assert!(!reopened.accepts(42));
        assert!(reopened.accepts(43));
    }
}
