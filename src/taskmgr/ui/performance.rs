//! Performance tab renderer: left hardware card rail with mini-sparklines,
//! gridlined Direct2D area & dual-line charts, CPU per-core toggle, 4-segment
//! Memory composition bar, Disk R/W, Network Send/Recv, GPU 2x2 engine grid,
//! and NPU details.

use super::{C_DISK, C_GPU, C_MEM, C_NET, C_NPU, FullHit, FullTaskMgr, PerfTarget, faint};
use crate::config::Rgba;
use crate::i18n::{tr, trf};
use crate::layout::RectF;
use crate::taskmgr::calc::{fmt_bits_rate, fmt_bytes_short, fmt_mhz, fmt_uptime};
use crate::taskmgr::panel::{History, fmt_mem, fmt_rate};
use crate::taskmgr::sampler::FullSample;
use crate::ui::painter::{Align, Painter, TextStyle};

const RAIL_W: f32 = 208.0;
const CARD_H: f32 = 58.0;
const GAP: f32 = 10.0;
const RATE_FLOOR: f32 = 256.0 * 1024.0;

impl FullTaskMgr {
    pub(super) fn draw_performance(&mut self, p: &mut Painter, area: RectF, s: &FullSample, hits: &mut Vec<(RectF, FullHit)>) {
        let theme = p.theme.clone();
        let rail_w = if area.w < 780.0 { 164.0 } else { RAIL_W };
        let rail = RectF { x: area.x, y: area.y, w: rail_w, h: area.h };
        let detail = RectF { x: area.x + rail_w + GAP + 4.0, y: area.y, w: (area.w - rail_w - GAP - 4.0).max(200.0), h: area.h };

        // Left hardware selector cards.
        let mut cy = rail.y;
        let mem_pct = if s.mem.total_phys > 0 { s.mem.used_phys as f32 * 100.0 / s.mem.total_phys as f32 } else { 0.0 };

        self.draw_perf_card(
            p,
            RectF { x: rail.x, y: cy, w: rail.w, h: CARD_H },
            tr("CPU"),
            &format!("{:.0}%  {}", s.cpu, fmt_mhz(s.cpu_mhz)),
            &self.hist_cpu.points(100.0),
            theme.accent,
            PerfTarget::Cpu,
            hits,
        );
        cy += CARD_H + 6.0;

        self.draw_perf_card(
            p,
            RectF { x: rail.x, y: cy, w: rail.w, h: CARD_H },
            tr("Memory"),
            &format!("{}/{} ({mem_pct:.0}%)", fmt_bytes_short(s.mem.used_phys), fmt_bytes_short(s.mem.total_phys)),
            &self.hist_mem.points(100.0),
            C_MEM,
            PerfTarget::Memory,
            hits,
        );
        cy += CARD_H + 6.0;

        for (i, d) in s.disks.iter().enumerate() {
            if cy + CARD_H > rail.y + rail.h {
                break;
            }
            let pts = self.hist_disks.get(&d.name).map(|(h, _, _)| h.points(100.0)).unwrap_or_default();
            let title = format!("{} {}", tr("Disk"), d.name);
            self.draw_perf_card(p, RectF { x: rail.x, y: cy, w: rail.w, h: CARD_H }, &title, &format!("{:.0}%", d.active_pct), &pts, C_DISK, PerfTarget::Disk(i), hits);
            cy += CARD_H + 6.0;
        }

        for (i, n) in s.nets.iter().enumerate() {
            if cy + CARD_H > rail.y + rail.h {
                break;
            }
            let pts = self.hist_nets.get(&n.luid).map(|(r, _)| r.points(RATE_FLOOR)).unwrap_or_default();
            let sub = format!("R: {} S: {}", fmt_bits_rate(n.recv_bps), fmt_bits_rate(n.send_bps));
            let label = if n.is_wifi { tr("Wi-Fi") } else { tr("Ethernet") };
            self.draw_perf_card(p, RectF { x: rail.x, y: cy, w: rail.w, h: CARD_H }, label, &sub, &pts, C_NET, PerfTarget::Net(i), hits);
            cy += CARD_H + 6.0;
        }

        for (i, g) in s.gpus.iter().enumerate() {
            if cy + CARD_H > rail.y + rail.h {
                break;
            }
            let pts = self.hist_gpus.get(&g.luid).map(|h| h.overall.points(100.0)).unwrap_or_default();
            let sub = match g.temp_c {
                Some(t) => format!("{:.0}%  {t}°C", g.engines.overall),
                None => format!("{:.0}%", g.engines.overall),
            };
            self.draw_perf_card(p, RectF { x: rail.x, y: cy, w: rail.w, h: CARD_H }, &format!("GPU {i}"), &sub, &pts, C_GPU, PerfTarget::Gpu(i), hits);
            cy += CARD_H + 6.0;
        }

        if s.has_npu && cy + CARD_H <= rail.y + rail.h {
            let sub = s.npu.map_or_else(|| "—".into(), |v| format!("{v:.0}%"));
            self.draw_perf_card(p, RectF { x: rail.x, y: cy, w: rail.w, h: CARD_H }, tr("NPU"), &sub, &self.hist_npu.points(100.0), C_NPU, PerfTarget::Npu, hits);
        }

        // Right detail panel.
        match self.perf_target {
            PerfTarget::Cpu => self.draw_perf_cpu(p, detail, s, hits),
            PerfTarget::Memory => self.draw_perf_memory(p, detail, s),
            PerfTarget::Disk(i) => {
                if let Some(d) = s.disks.get(i).or_else(|| s.disks.first()) {
                    self.draw_perf_disk(p, detail, d);
                } else {
                    self.draw_perf_cpu(p, detail, s, hits);
                }
            }
            PerfTarget::Net(i) => {
                if let Some(n) = s.nets.get(i).or_else(|| s.nets.first()) {
                    self.draw_perf_net(p, detail, n);
                } else {
                    p.text(tr("No active network adapters."), detail, &TextStyle { size: 13.0, color: theme.subtext, align: Align::Center, ..Default::default() });
                }
            }
            PerfTarget::Gpu(i) => {
                if let Some(g) = s.gpus.get(i).or_else(|| s.gpus.first()) {
                    self.draw_perf_gpu(p, detail, g);
                } else {
                    self.draw_perf_cpu(p, detail, s, hits);
                }
            }
            PerfTarget::Npu => self.draw_perf_npu(p, detail, s),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_perf_card(
        &self,
        p: &mut Painter,
        r: RectF,
        title: &str,
        sub: &str,
        points: &[f32],
        color: Rgba,
        target: PerfTarget,
        hits: &mut Vec<(RectF, FullHit)>,
    ) {
        let theme = p.theme.clone();
        let active = self.perf_target == target;
        p.round_rect(r, 8.0, faint(if active { theme.accent } else { theme.text }, if active { 0x2A } else { 0x0D }));
        if active {
            p.round_rect_stroke(r, 8.0, 1.2, faint(theme.accent, 0xB8));
        }
        let mini = RectF { x: r.x + 8.0, y: r.y + 10.0, w: 46.0, h: r.h - 20.0 };
        p.round_rect(mini, 4.0, faint(color, 0x18));
        p.area_chart(points, 60, mini.inset(2.0), color);

        let tx = mini.x + mini.w + 10.0;
        let tw = (r.x + r.w - tx - 8.0).max(20.0);
        p.text(title, RectF { x: tx, y: r.y + 10.0, w: tw, h: 18.0 }, &TextStyle { size: 12.5, weight: 600, color: theme.text, ..Default::default() });
        p.text(sub, RectF { x: tx, y: r.y + 30.0, w: tw, h: 16.0 }, &TextStyle { size: 11.0, color: theme.subtext, mono: true, ..Default::default() });
        hits.push((r, FullHit::SelectPerf(target)));
    }

    fn draw_perf_cpu(&self, p: &mut Painter, r: RectF, s: &FullSample, hits: &mut Vec<(RectF, FullHit)>) {
        let theme = p.theme.clone();
        let head_h = 44.0;
        p.text(tr("CPU"), RectF { x: r.x, y: r.y, w: 80.0, h: 28.0 }, &TextStyle { size: 20.0, weight: 700, color: theme.text, ..Default::default() });
        p.text(&s.specs.cpu.name, RectF { x: r.x + 70.0, y: r.y + 4.0, w: (r.w - 230.0).max(80.0), h: 22.0 }, &TextStyle { size: 12.5, color: theme.subtext, align: Align::Right, ..Default::default() });

        let toggle_label = if self.cpu_per_core_view { tr("Overall") } else { tr("Logical processors") };
        let tw = p.text_width(toggle_label, &TextStyle { size: 11.0, weight: 600, ..Default::default() }).ceil() + 20.0;
        let toggle = RectF { x: r.x + r.w - tw, y: r.y + 2.0, w: tw, h: 26.0 };
        p.round_rect(toggle, 7.0, faint(theme.text, 0x16));
        p.text(toggle_label, toggle, &TextStyle { size: 11.0, weight: 600, color: theme.text, align: Align::Center, ..Default::default() });
        hits.push((toggle, FullHit::ToggleCpuCores));

        let chart_h = (r.h - head_h - 168.0).clamp(150.0, 290.0);
        let chart = RectF { x: r.x, y: r.y + head_h, w: r.w, h: chart_h };
        if self.cpu_per_core_view && !self.hist_cores.is_empty() {
            let n = self.hist_cores.len();
            let cols = (n as f32).sqrt().ceil() as usize;
            let rows = n.div_ceil(cols);
            let cw = (chart.w - 6.0 * (cols - 1) as f32) / cols as f32;
            let ch = (chart.h - 6.0 * (rows - 1) as f32) / rows as f32;
            for (i, h) in self.hist_cores.iter().enumerate() {
                let cx = chart.x + (i % cols) as f32 * (cw + 6.0);
                let cy = chart.y + (i / cols) as f32 * (ch + 6.0);
                let cell = RectF { x: cx, y: cy, w: cw, h: ch };
                draw_grid_chart(p, cell, &h.points(100.0), None, theme.accent, theme.subtext);
                let cur = s.per_core.get(i).copied().unwrap_or(0.0);
                p.text(&format!("{cur:.0}%"), RectF { x: cx + 4.0, y: cy + 2.0, w: cw - 8.0, h: 14.0 }, &TextStyle { size: 10.0, color: theme.subtext, mono: true, ..Default::default() });
            }
        } else {
            draw_grid_chart(p, chart, &self.hist_cpu.points(100.0), Some((&self.hist_cpu_kernel.points(100.0), faint(theme.accent, 0xAA))), theme.accent, theme.subtext);
        }

        let stats_y = chart.y + chart.h + 14.0;
        let virt = if s.specs.cpu.virtualization { tr("Enabled") } else { tr("Disabled") };
        let specs = [
            (tr("Utilization"), format!("{:.0}%", s.cpu)),
            (tr("Speed"), fmt_mhz(s.cpu_mhz)),
            (tr("Processes"), s.mem.processes.to_string()),
            (tr("Threads"), s.mem.threads.to_string()),
            (tr("Handles"), s.mem.handles.to_string()),
            (tr("Up time"), fmt_uptime(s.uptime_ms)),
            (tr("Base speed"), fmt_mhz(s.specs.cpu.base_mhz)),
            (tr("Sockets"), s.specs.cpu.sockets.to_string()),
            (tr("Cores"), s.specs.cpu.physical_cores.to_string()),
            (tr("Logical processors"), s.specs.cpu.logical_cores.to_string()),
            (tr("Virtualization"), virt.to_string()),
            (tr("L1 / L2 / L3 cache"), format!("{} / {} / {}", fmt_bytes_short(s.specs.cpu.l1_bytes), fmt_bytes_short(s.specs.cpu.l2_bytes), fmt_bytes_short(s.specs.cpu.l3_bytes))),
        ];
        draw_spec_grid(p, RectF { x: r.x, y: stats_y, w: r.w, h: (r.y + r.h - stats_y).max(0.0) }, &specs);
    }

    fn draw_perf_memory(&self, p: &mut Painter, r: RectF, s: &FullSample) {
        let theme = p.theme.clone();
        let m = s.mem;
        p.text(tr("Memory"), RectF { x: r.x, y: r.y, w: 120.0, h: 28.0 }, &TextStyle { size: 20.0, weight: 700, color: theme.text, ..Default::default() });
        p.text(&fmt_bytes_short(m.total_phys), RectF { x: r.x + r.w - 140.0, y: r.y + 4.0, w: 140.0, h: 22.0 }, &TextStyle { size: 14.0, weight: 600, color: theme.subtext, align: Align::Right, mono: true, ..Default::default() });

        let chart_h = (r.h - 210.0).clamp(140.0, 260.0);
        let chart = RectF { x: r.x, y: r.y + 44.0, w: r.w, h: chart_h };
        draw_grid_chart(p, chart, &self.hist_mem.points(100.0), None, C_MEM, theme.subtext);

        // 4-segment Memory Composition bar (In use / Cached / Paged+Nonpaged / Free).
        let bar_y = chart.y + chart.h + 12.0;
        p.text(tr("Memory composition"), RectF { x: r.x, y: bar_y, w: r.w, h: 16.0 }, &TextStyle { size: 11.0, weight: 600, color: theme.subtext, ..Default::default() });
        let bar = RectF { x: r.x, y: bar_y + 18.0, w: r.w, h: 18.0 };
        p.round_rect(bar, 5.0, faint(theme.text, 0x10));
        if m.total_phys > 0 {
            let kernel_pool = m.paged_pool.saturating_add(m.nonpaged_pool);
            let active = m.used_phys.saturating_sub(kernel_pool);
            let standby = m.cached.min(m.avail_phys);
            let segs = [
                (active, C_MEM),
                (kernel_pool, Rgba(0xFF, 0xB8, 0x4D, 0xFF)),
                (standby, Rgba(0x4D, 0xA6, 0xFF, 0xFF)),
            ];
            let mut sx = bar.x;
            for (bytes, col) in segs {
                let sw = (bytes as f32 / m.total_phys as f32 * bar.w).clamp(0.0, bar.x + bar.w - sx);
                if sw >= 1.5 {
                    p.round_rect(RectF { x: sx, y: bar.y, w: sw, h: bar.h }, 3.0, col);
                    sx += sw;
                }
            }
        }

        let stats_y = bar.y + bar.h + 16.0;
        let specs = [
            (tr("In use"), fmt_mem(m.used_phys)),
            (tr("Available"), fmt_mem(m.avail_phys)),
            (tr("Committed"), format!("{} / {}", fmt_bytes_short(m.commit_total), fmt_bytes_short(m.commit_limit))),
            (tr("Cached"), fmt_mem(m.cached)),
            (tr("Paged pool"), fmt_mem(m.paged_pool)),
            (tr("Non-paged pool"), fmt_mem(m.nonpaged_pool)),
        ];
        draw_spec_grid(p, RectF { x: r.x, y: stats_y, w: r.w, h: (r.y + r.h - stats_y).max(0.0) }, &specs);
    }

    fn draw_perf_disk(&self, p: &mut Painter, r: RectF, d: &crate::taskmgr::sampler::DiskSample) {
        let theme = p.theme.clone();
        p.text(&trf("Disk {}", &[&d.name]), RectF { x: r.x, y: r.y, w: r.w, h: 28.0 }, &TextStyle { size: 20.0, weight: 700, color: theme.text, ..Default::default() });
        let (active_h, read_h, write_h) = match self.hist_disks.get(&d.name) {
            Some(t) => (&t.0, &t.1, &t.2),
            None => return,
        };
        let half_h = ((r.h - 160.0) / 2.0).clamp(90.0, 150.0);
        let c1 = RectF { x: r.x, y: r.y + 42.0, w: r.w, h: half_h };
        draw_grid_chart(p, c1, &active_h.points(100.0), None, C_DISK, theme.subtext);
        let c2 = RectF { x: r.x, y: c1.y + c1.h + 10.0, w: r.w, h: half_h };
        let peak = read_h.peak(RATE_FLOOR).max(write_h.peak(RATE_FLOOR));
        draw_grid_chart(p, c2, &read_h.points(peak), Some((&write_h.points(peak), Rgba(0xFF, 0x70, 0x43, 0xFF))), C_DISK, theme.subtext);

        let stats_y = c2.y + c2.h + 14.0;
        let specs = [
            (tr("Active time"), format!("{:.0}%", d.active_pct)),
            (tr("Avg. response time"), format!("{:.1} ms", d.avg_response_ms)),
            (tr("Read speed"), fmt_rate(d.read_bps)),
            (tr("Write speed"), fmt_rate(d.write_bps)),
        ];
        draw_spec_grid(p, RectF { x: r.x, y: stats_y, w: r.w, h: (r.y + r.h - stats_y).max(0.0) }, &specs);
    }

    fn draw_perf_net(&self, p: &mut Painter, r: RectF, n: &crate::taskmgr::sampler::NetSample) {
        let theme = p.theme.clone();
        let kind = if n.is_wifi { tr("Wi-Fi") } else { tr("Ethernet") };
        p.text(kind, RectF { x: r.x, y: r.y, w: 130.0, h: 28.0 }, &TextStyle { size: 20.0, weight: 700, color: theme.text, ..Default::default() });
        p.text(&n.description, RectF { x: r.x + 120.0, y: r.y + 4.0, w: (r.w - 120.0).max(80.0), h: 22.0 }, &TextStyle { size: 12.5, color: theme.subtext, align: Align::Right, ..Default::default() });
        if let Some((rh, sh)) = self.hist_nets.get(&n.luid) {
            let peak = rh.peak(RATE_FLOOR).max(sh.peak(RATE_FLOOR));
            let chart_h = (r.h - 170.0).clamp(140.0, 280.0);
            let chart = RectF { x: r.x, y: r.y + 44.0, w: r.w, h: chart_h };
            draw_grid_chart(p, chart, &rh.points(peak), Some((&sh.points(peak), Rgba(0xB3, 0x8C, 0xFF, 0xFF))), C_NET, theme.subtext);
            let stats_y = chart.y + chart.h + 14.0;
            let specs = [
                (tr("Receive"), fmt_bits_rate(n.recv_bps)),
                (tr("Send"), fmt_bits_rate(n.send_bps)),
                (tr("Adapter name"), n.name.clone()),
                (tr("Link speed"), fmt_bits_rate(n.link_speed_bps / 8)),
                (tr("IPv4 address"), if n.ipv4.is_empty() { "—".into() } else { n.ipv4.clone() }),
                (tr("IPv6 address"), if n.ipv6.is_empty() { "—".into() } else { n.ipv6.clone() }),
            ];
            draw_spec_grid(p, RectF { x: r.x, y: stats_y, w: r.w, h: (r.y + r.h - stats_y).max(0.0) }, &specs);
        }
    }

    fn draw_perf_gpu(&self, p: &mut Painter, r: RectF, g: &crate::taskmgr::sampler::GpuSample) {
        let theme = p.theme.clone();
        p.text("GPU", RectF { x: r.x, y: r.y, w: 70.0, h: 28.0 }, &TextStyle { size: 20.0, weight: 700, color: theme.text, ..Default::default() });
        p.text(&g.name, RectF { x: r.x + 70.0, y: r.y + 4.0, w: (r.w - 70.0).max(80.0), h: 22.0 }, &TextStyle { size: 12.5, color: theme.subtext, align: Align::Right, ..Default::default() });
        if let Some(h) = self.hist_gpus.get(&g.luid) {
            let grid_h = (r.h - 176.0).clamp(150.0, 260.0);
            let cw = (r.w - 10.0) / 2.0;
            let ch = (grid_h - 10.0) / 2.0;
            let cells = [
                ("3D", g.engines.d3d, &h.d3d, 0, 0),
                ("Copy", g.engines.copy, &h.copy, 1, 0),
                ("Video Decode", g.engines.video_decode, &h.decode, 0, 1),
                ("Video Encode", g.engines.video_encode, &h.encode, 1, 1),
            ];
            for (title, val, hist, cx, cy) in cells {
                let rect = RectF { x: r.x + cx as f32 * (cw + 10.0), y: r.y + 44.0 + cy as f32 * (ch + 10.0), w: cw, h: ch };
                draw_grid_chart(p, rect, &hist.points(100.0), None, C_GPU, theme.subtext);
                p.text(&format!("{title}  {val:.0}%"), RectF { x: rect.x + 8.0, y: rect.y + 4.0, w: rect.w - 16.0, h: 16.0 }, &TextStyle { size: 11.0, weight: 600, color: theme.text, ..Default::default() });
            }
            let bar_y = r.y + 44.0 + grid_h + 12.0;
            let ded_frac = if g.dedicated_total > 0 { g.dedicated_used as f32 / g.dedicated_total as f32 } else { 0.0 };
            let sh_frac = if g.shared_total > 0 { g.shared_used as f32 / g.shared_total as f32 } else { 0.0 };
            p.text(&format!("{}: {} / {}", tr("Dedicated GPU memory"), fmt_bytes_short(g.dedicated_used), fmt_bytes_short(g.dedicated_total)), RectF { x: r.x, y: bar_y, w: r.w, h: 16.0 }, &TextStyle { size: 11.5, color: theme.subtext, mono: true, ..Default::default() });
            p.progress(RectF { x: r.x, y: bar_y + 18.0, w: r.w, h: 8.0 }, ded_frac, C_GPU);
            p.text(&format!("{}: {} / {}", tr("Shared GPU memory"), fmt_bytes_short(g.shared_used), fmt_bytes_short(g.shared_total)), RectF { x: r.x, y: bar_y + 32.0, w: r.w, h: 16.0 }, &TextStyle { size: 11.5, color: theme.subtext, mono: true, ..Default::default() });
            p.progress(RectF { x: r.x, y: bar_y + 50.0, w: r.w, h: 8.0 }, sh_frac, faint(C_GPU, 0xCC));
            let temp = g.temp_c.map_or_else(|| "—".into(), |t| format!("{t}°C"));
            let specs = [(tr("Utilization"), format!("{:.0}%", g.engines.overall)), (tr("Temperature"), temp)];
            draw_spec_grid(p, RectF { x: r.x, y: bar_y + 66.0, w: r.w, h: 52.0 }, &specs);
        }
    }

    fn draw_perf_npu(&self, p: &mut Painter, r: RectF, s: &FullSample) {
        let theme = p.theme.clone();
        p.text(tr("NPU"), RectF { x: r.x, y: r.y, w: 120.0, h: 28.0 }, &TextStyle { size: 20.0, weight: 700, color: theme.text, ..Default::default() });
        let chart = RectF { x: r.x, y: r.y + 44.0, w: r.w, h: (r.h - 140.0).clamp(140.0, 260.0) };
        draw_grid_chart(p, chart, &self.hist_npu.points(100.0), None, C_NPU, theme.subtext);
        let val = s.npu.map_or_else(|| "—".into(), |v| format!("{v:.0}%"));
        draw_spec_grid(p, RectF { x: r.x, y: chart.y + chart.h + 14.0, w: r.w, h: 60.0 }, &[(tr("Utilization"), val)]);
    }
}

fn draw_grid_chart(p: &mut Painter, r: RectF, primary: &[f32], secondary: Option<(&[f32], Rgba)>, color: Rgba, grid_col: Rgba) {
    p.round_rect(r, 8.0, faint(color, 0x10));
    let line = faint(grid_col, 0x26);
    for i in 1..4 {
        let y = r.y + r.h * i as f32 / 4.0;
        p.stroke(&[windows::Foundation::Numerics::Vector2 { x: r.x, y }, windows::Foundation::Numerics::Vector2 { x: r.x + r.w, y }], 1.0, line);
    }
    for i in 1..6 {
        let x = r.x + r.w * i as f32 / 6.0;
        p.stroke(&[windows::Foundation::Numerics::Vector2 { x, y: r.y }, windows::Foundation::Numerics::Vector2 { x, y: r.y + r.h }], 1.0, line);
    }
    p.area_chart(primary, 60, r.inset(3.0), color);
    if let Some((sec, sec_col)) = secondary {
        p.area_chart(sec, 60, r.inset(3.0), sec_col);
    }
    p.round_rect_stroke(r, 8.0, 1.0, faint(color, 0x60));
}

fn draw_spec_grid(p: &mut Painter, r: RectF, items: &[(&str, String)]) {
    let theme = p.theme.clone();
    let cols = if r.w >= 500.0 { 3 } else { 2 };
    let cw = r.w / cols as f32;
    let row_h = 40.0;
    for (i, (label, val)) in items.iter().enumerate() {
        let x = r.x + (i % cols) as f32 * cw;
        let y = r.y + (i / cols) as f32 * row_h;
        if y + row_h > r.y + r.h + 4.0 {
            break;
        }
        p.text(label, RectF { x, y, w: cw - 12.0, h: 16.0 }, &TextStyle { size: 11.0, color: theme.subtext, ..Default::default() });
        p.text(val, RectF { x, y: y + 16.0, w: cw - 12.0, h: 20.0 }, &TextStyle { size: 13.5, weight: 600, color: theme.text, mono: true, ..Default::default() });
    }
}

trait PeakExt {
    fn peak(&self, floor: f32) -> f32;
}
impl PeakExt for History {
    fn peak(&self, floor: f32) -> f32 {
        self.max_value(floor)
    }
}
