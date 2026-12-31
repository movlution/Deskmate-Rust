//! Apply current-generation worker results and track live metrics independently of frozen rows.

use super::*;
use crate::render::device::RenderDevice;
use crate::render::image::upload_pbgra;
use crate::search::News;
use crate::taskmgr::endtask::ActionFeedback;

impl FullTaskMgr {
    pub fn on_event(&mut self, e: &AppEvent, dev: &RenderDevice) -> bool {
        match e {
            AppEvent::FullTaskSample { generation, sample } if self.sampler.as_ref().is_some_and(|s| s.accepts(*generation)) => {
                self.take_sample(sample);
                true
            }
            AppEvent::FullTaskStartup { generation, items } if self.sampler.as_ref().is_some_and(|s| s.accepts(*generation)) => {
                self.startup_items = items.clone();
                self.request_startup_icons();
                self.page == FullPage::Startup
            }
            AppEvent::FullTaskServices { generation, items } if self.sampler.as_ref().is_some_and(|s| s.accepts(*generation)) => {
                self.service_items = items.clone();
                self.page == FullPage::Services
            }
            AppEvent::FullTaskActionResult { generation, feedback } if self.generation == *generation => {
                self.pending_action = None;
                self.ifeo_state = crate::taskmgr::ifeo::status();
                self.banner = Some(match feedback {
                    ActionFeedback::Success(text) => Banner { text: text.clone(), kind: BannerKind::Success },
                    ActionFeedback::Error(text) => Banner { text: text.clone(), kind: BannerKind::Error },
                    ActionFeedback::NeedsElevation { message, tool, args } => Banner {
                        text: message.clone(),
                        kind: BannerKind::NeedsElevation { tool: tool.clone(), args: args.clone() },
                    },
                });
                if let Some(s) = &self.sampler {
                    match self.page {
                        FullPage::Startup => s.reload_startup(),
                        FullPage::Services => s.reload_services(),
                        _ => s.refresh_now(),
                    }
                }
                true
            }
            AppEvent::FullTaskIcon(News::Icon { of, size, pixels }) if self.icons_pending.remove(of) => {
                if self.icons.len() >= ICON_CACHE_MAX {
                    return false;
                }
                let bmp = if size.0 > 0 && size.1 > 0 { upload_pbgra(dev, size.0, size.1, pixels).ok() } else { None };
                let drawn = bmp.is_some();
                self.icons.insert(of.clone(), bmp);
                drawn
            }
            _ => false,
        }
    }

    pub(super) fn take_sample(&mut self, incoming: &Arc<FullSample>) {
        self.hist_cpu.push(incoming.cpu);
        self.hist_cpu_kernel.push(incoming.cpu_kernel);
        let mem_pct = if incoming.mem.total_phys > 0 { incoming.mem.used_phys as f32 * 100.0 / incoming.mem.total_phys as f32 } else { 0.0 };
        self.hist_mem.push(mem_pct);
        if let Some(npu) = incoming.npu {
            self.hist_npu.push(npu);
        }
        if !incoming.per_core.is_empty() {
            if self.hist_cores.len() != incoming.per_core.len() {
                self.hist_cores = vec![History::default(); incoming.per_core.len()];
            }
            for (h, &v) in self.hist_cores.iter_mut().zip(&incoming.per_core) {
                h.push(v);
            }
        }
        for d in &incoming.disks {
            let entry = self.hist_disks.entry(d.name.clone()).or_default();
            entry.0.push(d.active_pct);
            entry.1.push(d.read_bps as f32);
            entry.2.push(d.write_bps as f32);
        }
        for n in &incoming.nets {
            let entry = self.hist_nets.entry(n.luid).or_default();
            entry.0.push(n.recv_bps as f32);
            entry.1.push(n.send_bps as f32);
        }
        for g in &incoming.gpus {
            let entry = self.hist_gpus.entry(g.luid).or_default();
            entry.overall.push(g.engines.overall);
            entry.d3d.push(g.engines.d3d);
            entry.copy.push(g.engines.copy);
            entry.decode.push(g.engines.video_decode);
            entry.encode.push(g.engines.video_encode);
        }

        // Freeze process table updates while Ctrl is held so clicking never hits the wrong row.
        if !self.ctrl_held || self.sample.is_none() {
            self.sample = Some(Arc::clone(incoming));
        } else if let Some(previous) = &mut self.sample {
            let s = Arc::make_mut(previous);
            s.cpu = incoming.cpu;
            s.cpu_kernel = incoming.cpu_kernel;
            s.per_core = incoming.per_core.clone();
            s.cpu_mhz = incoming.cpu_mhz;
            s.uptime_ms = incoming.uptime_ms;
            s.mem = incoming.mem;
            s.disks = incoming.disks.clone();
            s.nets = incoming.nets.clone();
            s.gpus = incoming.gpus.clone();
            s.npu = incoming.npu;
            s.disk_total_bps = incoming.disk_total_bps;
            s.net_total_bps = incoming.net_total_bps;
            s.gpu_total_pct = incoming.gpu_total_pct;
        }
        self.request_process_icons(incoming);
    }

    fn request_process_icons(&mut self, s: &FullSample) {
        let Some(tx) = self.tx.clone() else { return };
        if self.icons.len() >= ICON_CACHE_MAX {
            self.icons.retain(|path, _| s.groups.iter().any(|g| g.exe_path.as_ref() == Some(path)));
        }
        for path in s.groups.iter().filter_map(|g| g.exe_path.as_ref()) {
            if self.icons_pending.len() >= ICON_INFLIGHT_MAX {
                break;
            }
            if self.icons.contains_key(path) || self.icons_pending.contains(path) {
                continue;
            }
            let worker = self.icons_worker.get_or_insert_with(|| Shell::start(tx.clone(), AppEvent::FullTaskIcon));
            if worker.icon_with_completion(path, 32) {
                self.icons_pending.insert(path.clone());
            } else {
                self.icons_worker = None;
                self.icons_pending.clear();
                break;
            }
        }
    }

    fn request_startup_icons(&mut self) {
        let Some(tx) = self.tx.clone() else { return };
        for path in self.startup_items.iter().filter_map(|it| it.exe_path.as_ref()) {
            if self.icons_pending.len() >= ICON_INFLIGHT_MAX {
                break;
            }
            if self.icons.contains_key(path) || self.icons_pending.contains(path) {
                continue;
            }
            let worker = self.icons_worker.get_or_insert_with(|| Shell::start(tx.clone(), AppEvent::FullTaskIcon));
            if worker.icon_with_completion(path, 32) {
                self.icons_pending.insert(path.clone());
            } else {
                break;
            }
        }
    }
}
