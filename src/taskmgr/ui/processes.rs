//! Processes tab renderer: filter chips, live column-header system totals,
//! heat-map metric cells, grouped app chevrons, and virtualized row list.

use super::{
    C_DANGER, C_HOT, C_OK, FullHit, FullTaskMgr, GLYPH_APP, GLYPH_CHEVRON_DOWN, GLYPH_CHEVRON_RIGHT, ROW_H, faint, heat_color,
};
use crate::config::Rgba;
use crate::i18n::tr;
use crate::layout::RectF;
use crate::taskmgr::calc::{ProcessFilter, ProcessStatus, SortCol, SortDir};
use crate::taskmgr::rows::{ProcessRow, ProcessView};
use crate::taskmgr::panel::{fmt_mem, fmt_rate};
use crate::taskmgr::sampler::FullSample;
use crate::ui::painter::{Align, Painter, TextStyle};

const CHIP_H: f32 = 26.0;
const HEAD_H: f32 = 42.0;

#[derive(Clone, Copy)]
struct Cols {
    name_w: f32,
    status_w: f32,
    cpu_w: f32,
    mem_w: f32,
    disk_w: f32,
    gpu_w: f32,
}

fn columns(total_w: f32) -> Cols {
    let status_w = if total_w >= 760.0 { 92.0 } else { 0.0 };
    let gpu_w = if total_w >= 680.0 { 76.0 } else { 0.0 };
    let disk_w = 88.0;
    let mem_w = 96.0;
    let cpu_w = 78.0;
    let name_w = (total_w - status_w - cpu_w - mem_w - disk_w - gpu_w).max(160.0);
    Cols { name_w, status_w, cpu_w, mem_w, disk_w, gpu_w }
}

impl FullTaskMgr {
    pub(super) fn draw_processes(&mut self, p: &mut Painter, area: RectF, s: &FullSample, hits: &mut Vec<(RectF, FullHit)>) {
        let theme = p.theme.clone();
        // Filter chips + Grouped/Flat toggle.
        let mut cx = area.x;
        let filters = [
            (ProcessFilter::All, k!("All")),
            (ProcessFilter::Apps, k!("Apps")),
            (ProcessFilter::Background, k!("Background")),
            (ProcessFilter::Windows, k!("Windows")),
            (ProcessFilter::HighUsage, k!("High usage")),
        ];
        let chip_st = TextStyle { size: 11.5, weight: 600, ..Default::default() };
        for (f, key) in filters {
            let label = tr(key);
            let w = (p.text_width(label, &chip_st).ceil() + 20.0).max(46.0);
            let r = RectF { x: cx, y: area.y, w, h: CHIP_H };
            let on = self.filter == f;
            let bg = if on { faint(theme.accent, 0x3A) } else { faint(theme.text, 0x10) };
            let fg = if on { theme.text } else { theme.subtext };
            p.round_rect(r, CHIP_H / 2.0, bg);
            if on {
                p.round_rect_stroke(r, CHIP_H / 2.0, 1.0, faint(theme.accent, 0xA0));
            }
            p.text(label, r, &TextStyle { color: fg, align: Align::Center, ..chip_st });
            hits.push((r, FullHit::SetFilter(f)));
            cx += w + 6.0;
        }

        let grp_label = if self.grouped { tr("Grouped") } else { tr("Flat") };
        let grp_w = (p.text_width(grp_label, &chip_st).ceil() + 24.0).max(66.0);
        let grp_r = RectF { x: area.x + area.w - grp_w, y: area.y, w: grp_w, h: CHIP_H };
        p.round_rect(grp_r, 8.0, faint(theme.text, if self.grouped { 0x1F } else { 0x10 }));
        p.text(grp_label, grp_r, &TextStyle { color: theme.text, align: Align::Center, ..chip_st });
        hits.push((grp_r, FullHit::ToggleGrouped));

        if self.ctrl_held {
            let held_label = tr("Order paused (Ctrl)");
            let hw = p.text_width(held_label, &chip_st).ceil() + 16.0;
            let hr = RectF { x: grp_r.x - hw - 8.0, y: area.y, w: hw, h: CHIP_H };
            if hr.x > cx + 8.0 {
                p.round_rect(hr, 6.0, faint(C_HOT, 0x30));
                p.text(held_label, hr, &TextStyle { color: crate::config::readable_ink(C_HOT, theme.ink_surface()), align: Align::Center, ..chip_st });
            }
        }

        // Sticky header row with live system totals above CPU / Memory / Disk / GPU.
        let head = RectF { x: area.x, y: area.y + CHIP_H + 8.0, w: area.w, h: HEAD_H };
        let cols = columns(head.w);
        p.round_rect(head, 8.0, faint(theme.text, 0x0E));
        let mem_pct = if s.mem.total_phys > 0 { s.mem.used_phys as f32 * 100.0 / s.mem.total_phys as f32 } else { 0.0 };
        let disk_pct = s.disks.iter().map(|d| d.active_pct).fold(0.0f32, f32::max);
        let gpu_pct = s.gpu_total_pct;

        let mut x = head.x;
        let name_h = RectF { x, y: head.y, w: cols.name_w, h: head.h };
        self.draw_sort_head(p, name_h, tr("Name"), None, SortCol::Name, Align::Left, hits);
        x += cols.name_w;

        if cols.status_w > 0.0 {
            let sr = RectF { x, y: head.y, w: cols.status_w, h: head.h };
            self.draw_sort_head(p, sr, tr("Status"), None, SortCol::Status, Align::Center, hits);
            x += cols.status_w;
        }
        let cpu_r = RectF { x, y: head.y, w: cols.cpu_w, h: head.h };
        self.draw_sort_head(p, cpu_r, tr("CPU"), Some(format!("{:.0}%", s.cpu)), SortCol::Cpu, Align::Right, hits);
        x += cols.cpu_w;

        let mem_r = RectF { x, y: head.y, w: cols.mem_w, h: head.h };
        self.draw_sort_head(p, mem_r, tr("Memory"), Some(format!("{mem_pct:.0}%")), SortCol::Memory, Align::Right, hits);
        x += cols.mem_w;

        let disk_r = RectF { x, y: head.y, w: cols.disk_w, h: head.h };
        self.draw_sort_head(p, disk_r, tr("Disk"), Some(format!("{disk_pct:.0}%")), SortCol::Disk, Align::Right, hits);
        x += cols.disk_w;

        if cols.gpu_w > 0.0 {
            let gpu_r = RectF { x, y: head.y, w: cols.gpu_w, h: head.h };
            self.draw_sort_head(p, gpu_r, tr("GPU"), Some(format!("{gpu_pct:.0}%")), SortCol::Gpu, Align::Right, hits);
        }

        // Virtualized body.
        let body = RectF { x: area.x, y: head.y + HEAD_H + 4.0, w: area.w, h: (area.y + area.h - (head.y + HEAD_H + 4.0)).max(0.0) };
        self.list_rect = body;

        let view = ProcessView {
            query: &self.search.text,
            grouped: self.grouped,
            filter: self.filter,
            col: self.sort_col,
            dir: self.sort_dir,
            expanded: &self.expanded_groups,
        };
        let rows = view.rows(&s.groups, &s.details);
        self.visible_keys.clear();
        self.visible_keys.extend(rows.iter().filter_map(ProcessRow::key));

        let total_h = rows.len() as f32 * ROW_H;
        self.max_scroll = (total_h - body.h).max(0.0);
        self.scroll = self.scroll.clamp(0.0, self.max_scroll);

        if rows.is_empty() {
            p.text(tr("No matching processes."), body, &TextStyle { size: 13.0, color: theme.subtext, align: Align::Center, ..Default::default() });
            return;
        }

        let first = (self.scroll / ROW_H).floor() as usize;
        let last = ((self.scroll + body.h) / ROW_H).ceil() as usize;
        p.push_clip(body);
        for (idx, dr) in rows.iter().enumerate().take(last.min(rows.len())).skip(first) {
            let y = body.y + idx as f32 * ROW_H - self.scroll;
            let r = RectF { x: body.x, y, w: body.w, h: ROW_H - 2.0 };
            match *dr {
                ProcessRow::Section(key, count) => {
                    let text = format!("{} ({count})", tr(key));
                    p.text(&text, RectF { x: r.x + 8.0, w: r.w - 16.0, ..r }, &TextStyle { size: 11.5, weight: 700, color: theme.accent, ..Default::default() });
                }
                ProcessRow::Group(g) => {
                    let selected = self.selected_row.as_deref() == Some(g.key.as_str());
                    let bg = if selected {
                        faint(theme.accent, 0x36)
                    } else if idx % 2 == 1 {
                        faint(theme.text, 0x07)
                    } else {
                        Rgba(0, 0, 0, 0)
                    };
                    if bg.3 > 0 {
                        p.round_rect(r, 6.0, bg);
                    }
                    if selected {
                        p.round_rect_stroke(r, 6.0, 1.0, faint(theme.accent, 0xB0));
                    }
                    let mut x = r.x;
                    if g.children.len() > 1 {
                        let expanded = self.expanded_groups.contains(&g.key);
                        let chev = RectF { x: x + 2.0, y: r.y, w: 20.0, h: r.h };
                        p.icon(if expanded { GLYPH_CHEVRON_DOWN } else { GLYPH_CHEVRON_RIGHT }, chev, 9.0, theme.subtext);
                        hits.push((chev, FullHit::ToggleGroup(g.key.clone())));
                    }
                    let icon_r = RectF { x: x + 24.0, y: r.y + (r.h - 16.0) / 2.0, w: 16.0, h: 16.0 };
                    self.draw_app_icon(p, icon_r, g.exe_path.as_deref(), theme.subtext);
                    let label = if g.children.len() > 1 { format!("{} ({})", g.display, g.children.len()) } else { g.display.clone() };
                    p.text(
                        &label,
                        RectF { x: x + 46.0, y: r.y, w: (cols.name_w - 52.0).max(20.0), h: r.h },
                        &TextStyle { size: 12.5, weight: if selected { 600 } else { 400 }, color: theme.text, ..Default::default() },
                    );
                    x += cols.name_w;

                    if cols.status_w > 0.0 {
                        draw_status_badge(p, RectF { x, y: r.y, w: cols.status_w, h: r.h }, g.status, g.admin, theme.subtext);
                        x += cols.status_w;
                    }
                    draw_metric_cell(p, RectF { x, y: r.y, w: cols.cpu_w, h: r.h }, &format!("{:.1}%", g.cpu), g.cpu / 100.0, theme.accent, theme.text);
                    x += cols.cpu_w;
                    let mem_frac = if s.mem.total_phys > 0 { g.mem as f32 / s.mem.total_phys as f32 } else { 0.0 };
                    draw_metric_cell(p, RectF { x, y: r.y, w: cols.mem_w, h: r.h }, &fmt_mem(g.mem), mem_frac, theme.accent, theme.text);
                    x += cols.mem_w;
                    let disk_frac = (g.disk_bps as f32 / (100.0 * 1024.0 * 1024.0)).clamp(0.0, 1.0);
                    draw_metric_cell(p, RectF { x, y: r.y, w: cols.disk_w, h: r.h }, &fmt_rate(g.disk_bps), disk_frac, theme.accent, theme.subtext);
                    x += cols.disk_w;
                    if cols.gpu_w > 0.0 {
                        draw_metric_cell(p, RectF { x, y: r.y, w: cols.gpu_w, h: r.h }, &format!("{:.1}%", g.gpu), g.gpu / 100.0, theme.accent, theme.subtext);
                    }
                    hits.push((r, FullHit::SelectRow(g.key.clone())));
                }
                ProcessRow::Process { entry, indented } => {
                    let row_key = format!("pid:{}", entry.id.pid);
                    self.draw_proc_row(p, r, cols, entry, &row_key, indented, s.mem.total_phys, hits);
                }
            }
        }
        p.pop_clip();
        self.draw_scrollbar(p, body, total_h);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_proc_row(
        &self,
        p: &mut Painter,
        r: RectF,
        cols: Cols,
        c: &crate::taskmgr::calc::ProcEntry,
        row_key: &str,
        indented: bool,
        total_mem: u64,
        hits: &mut Vec<(RectF, FullHit)>,
    ) {
        let theme = p.theme.clone();
        let selected = self.selected_row.as_deref() == Some(row_key);
        if selected {
            p.round_rect(r, 6.0, faint(theme.accent, 0x36));
            p.round_rect_stroke(r, 6.0, 1.0, faint(theme.accent, 0xB0));
        }
        let mut x = r.x;
        let pad = if indented { 46.0 } else { 28.0 };
        if !indented {
            let icon_r = RectF { x: x + 8.0, y: r.y + (r.h - 15.0) / 2.0, w: 15.0, h: 15.0 };
            self.draw_app_icon(p, icon_r, c.exe_path.as_deref(), theme.subtext);
        }
        let label = format!("{}  ({})", c.display, c.id.pid);
        p.text(&label, RectF { x: x + pad, y: r.y, w: (cols.name_w - pad - 6.0).max(20.0), h: r.h }, &TextStyle { size: 12.0, color: theme.text, ..Default::default() });
        x += cols.name_w;

        if cols.status_w > 0.0 {
            draw_status_badge(p, RectF { x, y: r.y, w: cols.status_w, h: r.h }, c.status, c.admin, theme.subtext);
            x += cols.status_w;
        }
        draw_metric_cell(p, RectF { x, y: r.y, w: cols.cpu_w, h: r.h }, &format!("{:.1}%", c.cpu), c.cpu / 100.0, theme.accent, theme.text);
        x += cols.cpu_w;
        let mem_frac = if total_mem > 0 { c.mem as f32 / total_mem as f32 } else { 0.0 };
        draw_metric_cell(p, RectF { x, y: r.y, w: cols.mem_w, h: r.h }, &fmt_mem(c.mem), mem_frac, theme.accent, theme.text);
        x += cols.mem_w;
        let disk_frac = (c.disk_bps as f32 / (100.0 * 1024.0 * 1024.0)).clamp(0.0, 1.0);
        draw_metric_cell(p, RectF { x, y: r.y, w: cols.disk_w, h: r.h }, &fmt_rate(c.disk_bps), disk_frac, theme.accent, theme.subtext);
        x += cols.disk_w;
        if cols.gpu_w > 0.0 {
            draw_metric_cell(p, RectF { x, y: r.y, w: cols.gpu_w, h: r.h }, &format!("{:.1}%", c.gpu), c.gpu / 100.0, theme.accent, theme.subtext);
        }
        hits.push((r, FullHit::SelectRow(row_key.to_string())));
    }

    pub(super) fn draw_sort_head(
        &self,
        p: &mut Painter,
        r: RectF,
        title: &str,
        total: Option<String>,
        col: SortCol,
        align: Align,
        hits: &mut Vec<(RectF, FullHit)>,
    ) {
        let theme = p.theme.clone();
        let active = self.sort_col == col;
        let arrow = if active { if self.sort_dir == SortDir::Asc { " ▲" } else { " ▼" } } else { "" };
        let fg = if active { theme.text } else { theme.subtext };
        let inner = RectF { x: r.x + 8.0, w: (r.w - 16.0).max(8.0), ..r };
        if let Some(tot) = total {
            p.text(&tot, RectF { y: inner.y + 3.0, h: 20.0, ..inner }, &TextStyle { size: 14.5, weight: 700, color: theme.text, align, mono: true, ..Default::default() });
            p.text(&format!("{title}{arrow}"), RectF { y: inner.y + 22.0, h: 16.0, ..inner }, &TextStyle { size: 11.0, weight: 600, color: fg, align, ..Default::default() });
        } else {
            p.text(&format!("{title}{arrow}"), inner, &TextStyle { size: 11.5, weight: 600, color: fg, align, ..Default::default() });
        }
        hits.push((r, FullHit::Sort(col)));
    }

    pub(super) fn draw_app_icon(&self, p: &mut Painter, r: RectF, path: Option<&str>, fallback: Rgba) {
        match path.and_then(|s| self.icons.get(s)).and_then(Option::as_ref) {
            Some(bmp) => p.image(bmp, r, 3.0),
            None => p.icon(GLYPH_APP, r, 12.0, fallback),
        }
    }
}

pub(super) fn draw_metric_cell(p: &mut Painter, r: RectF, text: &str, frac: f32, accent: Rgba, fg: Rgba) {
    let heat = heat_color(frac, accent);
    if heat.3 > 0 {
        p.round_rect(r.inset(1.5), 4.0, heat);
    }
    p.text(text, RectF { x: r.x + 4.0, w: (r.w - 10.0).max(4.0), ..r }, &TextStyle { size: 12.0, color: fg, align: Align::Right, mono: true, ..Default::default() });
}

pub(super) fn draw_status_badge(p: &mut Painter, r: RectF, status: ProcessStatus, admin: bool, sub: Rgba) {
    let (label, col) = match (status, admin) {
        (ProcessStatus::Suspended, _) => (Some(tr("Suspended")), C_HOT),
        (ProcessStatus::Efficiency, _) => (Some(tr("Efficiency")), C_OK),
        (ProcessStatus::Running, true) => (Some(tr("Admin")), sub),
        _ => (None, sub),
    };
    if let Some(txt) = label {
        let pill = RectF { x: r.x + 6.0, y: r.y + (r.h - 18.0) / 2.0, w: (r.w - 12.0).max(20.0), h: 18.0 };
        p.round_rect(pill, 5.0, faint(col, 0x28));
        p.text(txt, pill, &TextStyle { size: 10.0, weight: 600, color: crate::config::readable_ink(col, p.theme.ink_surface()), align: Align::Center, ..Default::default() });
    }
}

#[allow(dead_code)]
fn _danger_ref() -> Rgba {
    C_DANGER
}
