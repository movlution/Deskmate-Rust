//! Sampling threads for both the compact Notch panel (`Sampler`) and the full
//! Deskmate Task Manager window (`FullSampler`). Neither runs when closed.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use super::calc::{AppRow, GpuEngineUsage, ProcEntry, ProcId, ProcessGroup, ProcessStatus, build_process_groups, cpu_percent, display_fallback, group, per_adapter_engines, per_core_cpu, per_pid_gpu, top_n};
use super::history::{AppHistoryEntry, HistoryTracker};
use super::services;
use super::startup;
use super::sys::{self, FullPdh, HardwareSpecs, MemoryDetails, Names, Nvml, Pdh, ProcReader};
use super::users::{self, SessionInfo, UserRow};
use crate::config::{SortBy, TaskUpdateSpeed};
use crate::events::{AppEvent, EventSender};
use crate::platform::process::is_current_elevated;

const SAMPLE_MS: u64 = 1000;
/// The first sample comes sooner so the panel fills almost at once.
const FIRST_SAMPLE_MS: u64 = 300;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Default)]
pub enum FullPage {
    #[default]
    Processes,
    Performance,
    AppHistory,
    Startup,
    Users,
    Details,
    Services,
}

impl FullPage {
    pub const ALL: [FullPage; 7] = [
        FullPage::Processes,
        FullPage::Performance,
        FullPage::AppHistory,
        FullPage::Startup,
        FullPage::Users,
        FullPage::Details,
        FullPage::Services,
    ];

    pub fn title_key(self) -> &'static str {
        match self {
            FullPage::Processes => k!("Processes"),
            FullPage::Performance => k!("Performance"),
            FullPage::AppHistory => k!("App history"),
            FullPage::Startup => k!("Startup apps"),
            FullPage::Users => k!("Users"),
            FullPage::Details => k!("Details"),
            FullPage::Services => k!("Services"),
        }
    }

    pub fn glyph(self) -> char {
        match self {
            FullPage::Processes => '\u{E9D9}',
            FullPage::Performance => '\u{E9D2}',
            FullPage::AppHistory => '\u{E81C}',
            FullPage::Startup => '\u{E7E8}',
            FullPage::Users => '\u{E716}',
            FullPage::Details => '\u{E8FD}',
            FullPage::Services => '\u{E713}',
        }
    }
}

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

#[derive(Clone, Debug, Default)]
pub struct DiskSample {
    pub name: String,
    pub active_pct: f32,
    pub read_bps: u64,
    pub write_bps: u64,
    pub avg_response_ms: f32,
}

#[derive(Clone, Debug, Default)]
pub struct NetSample {
    pub luid: u64,
    pub name: String,
    pub description: String,
    pub is_wifi: bool,
    pub recv_bps: u64,
    pub send_bps: u64,
    pub link_speed_bps: u64,
    pub ipv4: String,
    pub ipv6: String,
}

#[derive(Clone, Debug, Default)]
pub struct GpuSample {
    pub luid: (u32, u32),
    pub name: String,
    pub engines: GpuEngineUsage,
    pub dedicated_used: u64,
    pub dedicated_total: u64,
    pub shared_used: u64,
    pub shared_total: u64,
    pub temp_c: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct FullSample {
    pub cpu: f32,
    pub cpu_kernel: f32,
    pub per_core: Vec<f32>,
    pub cpu_mhz: u32,
    pub uptime_ms: u64,
    pub mem: MemoryDetails,
    pub disks: Vec<DiskSample>,
    pub nets: Vec<NetSample>,
    pub gpus: Vec<GpuSample>,
    pub has_npu: bool,
    pub npu: Option<f32>,
    pub disk_total_bps: u64,
    pub net_total_bps: u64,
    pub gpu_total_pct: f32,
    pub specs: HardwareSpecs,
    #[allow(dead_code)]
    pub elevated: bool,
    pub groups: Vec<ProcessGroup>,
    pub details: Vec<ProcEntry>,
    pub users: Vec<UserRow>,
    pub history: Vec<AppHistoryEntry>,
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
        for p in &mut raw {
            p.path = self.names.path(p.id);
        }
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

    fn resend(&mut self) -> SystemSample {
        let mut top = top_n(&self.all_rows, self.sort, self.rows);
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
        let awake = self.nvidia.is_some_and(|luid| super::calc::luid_busy(&inst, luid));
        if awake && self.nvml.is_none() && !self.nvml_failed {
            self.nvml = Nvml::load();
            self.nvml_failed = self.nvml.is_none();
        }
        let temp = if awake { self.nvml.as_ref().and_then(Nvml::temperature) } else { None };
        (gpu, temp, npu, disk)
    }
}

enum FullCmd {
    SetPage(FullPage),
    SetSpeed(TaskUpdateSpeed),
    SetMinimized(bool),
    RefreshNow,
    ResetHistory,
    ReloadStartup,
    ReloadServices,
    Stop,
}

/// Adaptive background sampler owned exclusively by the open full Task Manager window.
pub struct FullSampler {
    generation: u64,
    cmd: Sender<FullCmd>,
}

impl FullSampler {
    pub fn start(tx: EventSender, page: FullPage, speed: TaskUpdateSpeed) -> FullSampler {
        static NEXT_GEN: AtomicU64 = AtomicU64::new(1);
        let generation = NEXT_GEN.fetch_add(1, Ordering::Relaxed);
        let (cmd, rx) = channel();
        let spawned = std::thread::Builder::new().name("taskmgr-full-sampler".into()).spawn(move || {
            let mut st = FullState::new(page, speed);
            st.prime();
            let mut first = true;
            loop {
                let interval = if st.minimized { None } else { st.speed.interval_ms() };
                let wait = if first { Some(FIRST_SAMPLE_MS) } else { interval };
                let msg = match wait {
                    Some(ms) => rx.recv_timeout(Duration::from_millis(ms)),
                    None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                };
                let mut force_sample = false;
                match msg {
                    Ok(FullCmd::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                    Ok(FullCmd::SetPage(p)) => {
                        st.page = p;
                        match p {
                            FullPage::Startup => tx.send(AppEvent::FullTaskStartup { generation, items: startup::scan_startup_apps() }),
                            FullPage::Services => tx.send(AppEvent::FullTaskServices { generation, items: services::list_services() }),
                            _ => force_sample = true,
                        }
                    }
                    Ok(FullCmd::SetSpeed(s)) => {
                        st.speed = s;
                        continue;
                    }
                    Ok(FullCmd::SetMinimized(m)) => {
                        st.minimized = m;
                        if !m {
                            force_sample = true;
                        } else {
                            continue;
                        }
                    }
                    Ok(FullCmd::RefreshNow) => {
                        st.names.invalidate_mutable();
                        match st.page {
                            FullPage::Startup => tx.send(AppEvent::FullTaskStartup { generation, items: startup::scan_startup_apps() }),
                            FullPage::Services => tx.send(AppEvent::FullTaskServices { generation, items: services::list_services() }),
                            _ => force_sample = true,
                        }
                    }
                    Ok(FullCmd::ResetHistory) => {
                        st.history.reset();
                        force_sample = true;
                    }
                    Ok(FullCmd::ReloadStartup) => {
                        tx.send(AppEvent::FullTaskStartup { generation, items: startup::scan_startup_apps() });
                        continue;
                    }
                    Ok(FullCmd::ReloadServices) => {
                        tx.send(AppEvent::FullTaskServices { generation, items: services::list_services() });
                        continue;
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                }
                if force_sample || (!st.minimized && st.speed.interval_ms().is_some()) {
                    let sample = st.sample();
                    tx.send(AppEvent::FullTaskSample { generation, sample: Arc::new(sample) });
                    first = false;
                }
            }
        });
        if let Err(e) = spawned {
            crate::log::debug(&format!("full task manager sampler failed to start: {e}"));
        }
        FullSampler { generation, cmd }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn accepts(&self, generation: u64) -> bool {
        self.generation == generation
    }

    pub fn set_page(&self, page: FullPage) {
        let _ = self.cmd.send(FullCmd::SetPage(page));
    }

    pub fn set_speed(&self, speed: TaskUpdateSpeed) {
        let _ = self.cmd.send(FullCmd::SetSpeed(speed));
    }

    pub fn set_minimized(&self, minimized: bool) {
        let _ = self.cmd.send(FullCmd::SetMinimized(minimized));
    }

    pub fn refresh_now(&self) {
        let _ = self.cmd.send(FullCmd::RefreshNow);
    }

    pub fn reset_history(&self) {
        let _ = self.cmd.send(FullCmd::ResetHistory);
    }

    pub fn reload_startup(&self) {
        let _ = self.cmd.send(FullCmd::ReloadStartup);
    }

    pub fn reload_services(&self) {
        let _ = self.cmd.send(FullCmd::ReloadServices);
    }

    pub fn stop(self) {
        let _ = self.cmd.send(FullCmd::Stop);
    }
}

struct FullState {
    page: FullPage,
    speed: TaskUpdateSpeed,
    minimized: bool,
    elevated: bool,
    specs: HardwareSpecs,
    procs: ProcReader,
    names: Names,
    pdh: Option<FullPdh>,
    nvidia: Option<(u32, u32)>,
    nvml: Option<Nvml>,
    nvml_failed: bool,
    prev_proc: HashMap<ProcId, (u64, u64)>, // (cpu_100ns, io_bytes)
    prev_sys: Option<(u64, u64)>,
    prev_cores: Vec<(u64, u64, u64)>,
    prev_nets: HashMap<u64, (u64, u64)>, // luid -> (in, out)
    sessions: Vec<SessionInfo>,
    sessions_at: Instant,
    prev_at: Instant,
    history: HistoryTracker,
}

impl FullState {
    fn new(page: FullPage, speed: TaskUpdateSpeed) -> FullState {
        let specs = sys::hardware_specs();
        FullState {
            page,
            speed,
            minimized: false,
            elevated: is_current_elevated(),
            specs,
            procs: ProcReader::default(),
            names: Names::default(),
            pdh: FullPdh::open(),
            nvidia: sys::nvidia_luid(),
            nvml: None,
            nvml_failed: false,
            prev_proc: HashMap::new(),
            prev_sys: None,
            prev_cores: Vec::new(),
            prev_nets: HashMap::new(),
            sessions: users::list_sessions(),
            sessions_at: Instant::now(),
            prev_at: Instant::now(),
            history: HistoryTracker::default(),
        }
    }

    fn prime(&mut self) {
        self.prev_proc = self
            .procs
            .read()
            .into_iter()
            .map(|p| (p.id, (p.cpu_100ns, p.io_read_bytes.saturating_add(p.io_write_bytes))))
            .collect();
        self.prev_sys = sys::system_times();
        self.prev_cores = sys::per_core_times();
        for n in sys::net_adapters_raw(false) {
            self.prev_nets.insert(n.luid, (n.in_octets, n.out_octets));
        }
        if let Some(pdh) = &self.pdh {
            pdh.collect();
        }
        self.prev_at = Instant::now();
    }

    fn sample(&mut self) -> FullSample {
        let now = Instant::now();
        let elapsed = now - self.prev_at;
        let elapsed_100ns = (elapsed.as_nanos() as u64 / 100).max(1);
        let elapsed_ms = elapsed.as_millis() as u64;
        let secs = elapsed.as_secs_f64().max(0.001);
        self.prev_at = now;

        let need_perf = self.page == FullPage::Performance;
        let need_hw_counters = matches!(self.page, FullPage::Performance | FullPage::Processes | FullPage::Users);
        let need_user_meta = matches!(self.page, FullPage::Details | FullPage::Processes);
        let need_sessions = self.page == FullPage::Users;

        let sys_now = sys::system_times();
        let cpu = match (self.prev_sys, sys_now) {
            (Some(a), Some(b)) => sys::system_cpu(a, b),
            _ => 0.0,
        };
        self.prev_sys = sys_now;

        let (per_core, cpu_kernel, cpu_mhz) = if need_perf {
            let cur_cores = sys::per_core_times();
            let (pc, kern) = per_core_cpu(&self.prev_cores, &cur_cores);
            self.prev_cores = cur_cores;
            let (_, mhz) = sys::query_cpu_mhz();
            (pc, kern, mhz)
        } else {
            (Vec::new(), 0.0, self.specs.cpu.base_mhz)
        };

        let mut disks = Vec::new();
        let mut gpus = Vec::new();
        let mut npu = None;
        let mut disk_total_bps = 0u64;
        let mut gpu_total_pct = 0.0f32;
        let mut pid_gpu: HashMap<u32, f32> = HashMap::new();

        if need_hw_counters
            && let Some(pdh) = &self.pdh
        {
            pdh.collect();
            let inst = pdh.gpu_instances();
            pid_gpu = per_pid_gpu(&inst);
            if !self.specs.npu_luids.is_empty() {
                let npu_luids = &self.specs.npu_luids;
                npu = super::calc::engines_percent(&inst, |id| id.is_some_and(|l| npu_luids.contains(&l)));
            }
            let awake = self.nvidia.is_some_and(|luid| super::calc::luid_busy(&inst, luid));
            if awake && self.nvml.is_none() && !self.nvml_failed {
                self.nvml = Nvml::load();
                self.nvml_failed = self.nvml.is_none();
            }
            let nv_temp = if awake { self.nvml.as_ref().and_then(Nvml::temperature) } else { None };
            for spec in &self.specs.gpus {
                let engines = per_adapter_engines(&inst, spec.luid);
                gpu_total_pct = gpu_total_pct.max(engines.overall);
                let (dedicated_used, shared_used) = if need_perf { sys::gpu_memory_usage(spec.luid).unwrap_or((0, 0)) } else { (0, 0) };
                let temp_c = if Some(spec.luid) == self.nvidia { nv_temp } else { None };
                gpus.push(GpuSample {
                    luid: spec.luid,
                    name: spec.name.clone(),
                    engines,
                    dedicated_used,
                    dedicated_total: spec.dedicated_total,
                    shared_used,
                    shared_total: spec.shared_total,
                    temp_c,
                });
            }
            for d in pdh.disk_instances() {
                disk_total_bps = disk_total_bps.saturating_add(d.read_bps.saturating_add(d.write_bps));
                disks.push(DiskSample {
                    name: d.name,
                    active_pct: d.active_pct,
                    read_bps: d.read_bps,
                    write_bps: d.write_bps,
                    avg_response_ms: d.avg_response_ms,
                });
            }
        }

        let mut nets = Vec::new();
        let mut net_total_bps = 0u64;
        if need_hw_counters {
            let mut next_prev = HashMap::new();
            for n in sys::net_adapters_raw(need_perf) {
                let (recv_bps, send_bps) = match self.prev_nets.get(&n.luid) {
                    Some(&(pi, po)) => (
                        (n.in_octets.saturating_sub(pi) as f64 / secs) as u64,
                        (n.out_octets.saturating_sub(po) as f64 / secs) as u64,
                    ),
                    None => (0, 0),
                };
                next_prev.insert(n.luid, (n.in_octets, n.out_octets));
                net_total_bps = net_total_bps.saturating_add(recv_bps.saturating_add(send_bps));
                nets.push(NetSample {
                    luid: n.luid,
                    name: n.name,
                    description: n.description,
                    is_wifi: n.is_wifi,
                    recv_bps,
                    send_bps,
                    link_speed_bps: n.link_speed_bps,
                    ipv4: n.ipv4,
                    ipv6: n.ipv6,
                });
            }
            self.prev_nets = next_prev;
        }

        let raw = self.procs.read();
        let win_pids = sys::visible_window_pids();
        let cpus = self.specs.cpu.logical_cores.max(1);
        let mut next_proc = HashMap::with_capacity(raw.len());
        let mut details = Vec::with_capacity(raw.len());
        let mut alive = HashSet::with_capacity(raw.len());

        for p in raw {
            alive.insert(p.id);
            let io_total = p.io_read_bytes.saturating_add(p.io_write_bytes);
            let (proc_cpu, disk_bps) = match self.prev_proc.get(&p.id) {
                Some(&(pc, pio)) => (
                    cpu_percent(pc, p.cpu_100ns, elapsed_100ns, cpus),
                    (io_total.saturating_sub(pio) as f64 / secs) as u64,
                ),
                None => (0.0, 0),
            };
            next_proc.insert(p.id, (p.cpu_100ns, io_total));

            let exe_path = self.names.path(p.id);
            let protected = exe_path.is_none() || super::calc::is_protected(&p.image) || p.id.pid <= 4 || p.id.pid == std::process::id();
            let desc = exe_path.as_deref().and_then(|path| self.names.describe(path));
            let company = exe_path.as_deref().and_then(|path| self.names.company(path));
            let admin = !protected && self.names.admin(p.id);
            let user = if need_user_meta { self.names.user(p.id) } else { None };
            let arch = if self.page == FullPage::Details { self.names.arch(p.id) } else { None };
            let priority = if self.page == FullPage::Details { self.names.priority(p.id) } else { None };
            let efficiency = if need_user_meta && self.names.efficiency(p.id) { true } else { false };
            let status = if p.suspended {
                ProcessStatus::Suspended
            } else if efficiency {
                ProcessStatus::Efficiency
            } else {
                ProcessStatus::Running
            };
            let display = desc.unwrap_or_else(|| display_fallback(&p.image));
            let gpu = pid_gpu.get(&p.id.pid).copied().unwrap_or(0.0);

            details.push(ProcEntry {
                id: p.id,
                parent_pid: p.parent_pid,
                image: p.image,
                display,
                exe_path,
                company,
                user,
                arch,
                priority,
                session_id: p.session_id,
                cpu: proc_cpu,
                cpu_time_100ns: p.cpu_100ns,
                mem: p.private_ws,
                working_set: p.working_set,
                commit_bytes: p.commit_bytes,
                disk_bps,
                io_total_bytes: io_total,
                gpu,
                threads: p.threads,
                handles: p.handles,
                status,
                has_window: win_pids.contains(&p.id.pid),
                protected,
                admin,
            });
        }
        self.prev_proc = next_proc;
        self.names.retain(&alive);

        let groups = build_process_groups(details.clone());
        self.history.record(&groups, &details, elapsed_ms);
        let history = if self.page == FullPage::AppHistory { self.history.snapshot() } else { Vec::new() };

        let users = if need_sessions {
            if self.sessions_at.elapsed() >= Duration::from_secs(5) {
                self.sessions = users::list_sessions();
                self.sessions_at = Instant::now();
            }
            users::aggregate_users(&self.sessions, &groups, &details)
        } else {
            Vec::new()
        };

        let mem = sys::memory_details();
        FullSample {
            cpu,
            cpu_kernel,
            per_core,
            cpu_mhz,
            uptime_ms: sys::uptime_ms(),
            mem,
            disks,
            nets,
            gpus,
            has_npu: !self.specs.npu_luids.is_empty(),
            npu,
            disk_total_bps,
            net_total_bps,
            gpu_total_pct,
            specs: self.specs.clone(),
            elevated: self.elevated,
            groups,
            details,
            users,
            history,
        }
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

    #[test]
    fn full_sampler_rejects_prior_generations() {
        let (cmd, _rx) = channel();
        let reopened = FullSampler { generation: 10, cmd };
        assert!(!reopened.accepts(9));
        assert!(reopened.accepts(10));
    }
}
