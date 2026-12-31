//! Virtualized tables for App History, Startup apps, Users, Details, and Services.

use super::processes::{draw_metric_cell, draw_status_badge};
use super::{C_DANGER, C_HOT, C_OK, FullHit, FullTaskMgr, GLYPH_CHEVRON_DOWN, GLYPH_CHEVRON_RIGHT, ROW_H, faint};
use crate::config::Rgba;
use crate::i18n::tr;
use crate::layout::RectF;
use crate::taskmgr::calc::{SortCol, fmt_bytes_short, fmt_cpu_time, fmt_uptime};
use crate::taskmgr::panel::{fmt_mem, fmt_rate};
use crate::taskmgr::rows::{contains, filter_and_sort_details, pid_matches};
use crate::taskmgr::sampler::FullSample;
use crate::taskmgr::services::ServiceStatus;
use crate::ui::painter::{Align, Painter, TextStyle};

const HEAD_H: f32 = 30.0;

impl FullTaskMgr {
    pub(super) fn draw_app_history(&mut self, p: &mut Painter, area: RectF, s: &FullSample, hits: &mut Vec<(RectF, FullHit)>) {
        let theme = p.theme.clone();
        let head = RectF { x: area.x, y: area.y, w: area.w, h: HEAD_H };
        p.round_rect(head, 7.0, faint(theme.text, 0x0E));
        let cpu_w = 100.0;
        let mem_w = 96.0;
        let io_w = 100.0;
        let gpu_w = 92.0;
        let status_w = 88.0;
        let name_w = (head.w - cpu_w - mem_w - io_w - gpu_w - status_w).max(120.0);

        let st = TextStyle { size: 11.5, weight: 600, color: theme.subtext, ..Default::default() };
        let mut x = head.x;
        p.text(tr("Name"), RectF { x: x + 10.0, y: head.y, w: name_w - 14.0, h: head.h }, &st);
        x += name_w;
        p.text(tr("CPU time"), RectF { x, y: head.y, w: cpu_w - 8.0, h: head.h }, &TextStyle { align: Align::Right, ..st });
        x += cpu_w;
        p.text(tr("Peak memory"), RectF { x, y: head.y, w: mem_w - 8.0, h: head.h }, &TextStyle { align: Align::Right, ..st });
        x += mem_w;
        p.text(tr("Disk I/O"), RectF { x, y: head.y, w: io_w - 8.0, h: head.h }, &TextStyle { align: Align::Right, ..st });
        x += io_w;
        p.text(tr("GPU time"), RectF { x, y: head.y, w: gpu_w - 8.0, h: head.h }, &TextStyle { align: Align::Right, ..st });
        x += gpu_w;
        p.text(tr("Status"), RectF { x, y: head.y, w: status_w, h: head.h }, &TextStyle { align: Align::Center, ..st });

        let body = RectF { x: area.x, y: head.y + HEAD_H + 4.0, w: area.w, h: (area.y + area.h - HEAD_H - 4.0).max(0.0) };
        self.list_rect = body;
        let q = self.search.text.trim();
        let rows: Vec<_> = s.history.iter().filter(|h| q.is_empty() || contains(&h.display, q)).collect();
        self.visible_keys = rows.iter().map(|h| h.key.clone()).collect();

        let total_h = rows.len() as f32 * ROW_H;
        self.max_scroll = (total_h - body.h).max(0.0);
        self.scroll = self.scroll.clamp(0.0, self.max_scroll);

        if rows.is_empty() {
            p.text(tr("Collecting app history…"), body, &TextStyle { size: 13.0, color: theme.subtext, align: Align::Center, ..Default::default() });
            return;
        }
        let first = (self.scroll / ROW_H).floor() as usize;
        let last = ((self.scroll + body.h) / ROW_H).ceil() as usize;
        p.push_clip(body);
        for (i, h) in rows.iter().enumerate().take(last.min(rows.len())).skip(first) {
            let r = RectF { x: body.x, y: body.y + i as f32 * ROW_H - self.scroll, w: body.w, h: ROW_H - 2.0 };
            let selected = self.selected_row.as_deref() == Some(h.key.as_str());
            if selected {
                p.round_rect(r, 6.0, faint(theme.accent, 0x34));
            } else if i % 2 == 1 {
                p.round_rect(r, 6.0, faint(theme.text, 0x07));
            }
            let mut x = r.x;
            self.draw_app_icon(p, RectF { x: x + 8.0, y: r.y + (r.h - 15.0) / 2.0, w: 15.0, h: 15.0 }, h.exe_path.as_deref(), theme.subtext);
            p.text(&h.display, RectF { x: x + 28.0, y: r.y, w: name_w - 34.0, h: r.h }, &TextStyle { size: 12.5, color: theme.text, ..Default::default() });
            x += name_w;
            let num = TextStyle { size: 12.0, color: theme.text, align: Align::Right, mono: true, ..Default::default() };
            p.text(&fmt_cpu_time(h.cpu_time_100ns), RectF { x, y: r.y, w: cpu_w - 8.0, h: r.h }, &num);
            x += cpu_w;
            p.text(&fmt_mem(h.peak_mem), RectF { x, y: r.y, w: mem_w - 8.0, h: r.h }, &TextStyle { color: theme.subtext, ..num });
            x += mem_w;
            p.text(&fmt_bytes_short(h.disk_io_bytes), RectF { x, y: r.y, w: io_w - 8.0, h: r.h }, &TextStyle { color: theme.subtext, ..num });
            x += io_w;
            p.text(&fmt_uptime(h.gpu_active_ms), RectF { x, y: r.y, w: gpu_w - 8.0, h: r.h }, &TextStyle { color: theme.subtext, ..num });
            x += gpu_w;
            let state = if h.running { tr("Running") } else { tr("Closed") };
            p.text(state, RectF { x, y: r.y, w: status_w, h: r.h }, &TextStyle { size: 11.0, color: if h.running { C_OK } else { theme.subtext }, align: Align::Center, ..Default::default() });
            hits.push((r, FullHit::SelectRow(h.key.clone())));
        }
        p.pop_clip();
        self.draw_scrollbar(p, body, total_h);
    }

    pub(super) fn draw_startup(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<(RectF, FullHit)>) {
        let theme = p.theme.clone();
        let head = RectF { x: area.x, y: area.y, w: area.w, h: HEAD_H };
        p.round_rect(head, 7.0, faint(theme.text, 0x0E));
        let pub_w = if head.w >= 760.0 { 160.0 } else { 0.0 };
        let status_w = 108.0;
        let src_w = 150.0;
        let name_w = (head.w - pub_w - status_w - src_w).max(160.0);

        let st = TextStyle { size: 11.5, weight: 600, color: theme.subtext, ..Default::default() };
        let mut x = head.x;
        p.text(tr("Name"), RectF { x: x + 10.0, y: head.y, w: name_w - 14.0, h: head.h }, &st);
        x += name_w;
        if pub_w > 0.0 {
            p.text(tr("Publisher"), RectF { x: x + 6.0, y: head.y, w: pub_w - 12.0, h: head.h }, &st);
            x += pub_w;
        }
        p.text(tr("Status"), RectF { x, y: head.y, w: status_w, h: head.h }, &TextStyle { align: Align::Center, ..st });
        x += status_w;
        p.text(tr("Source"), RectF { x: x + 6.0, y: head.y, w: src_w - 12.0, h: head.h }, &st);

        let body = RectF { x: area.x, y: head.y + HEAD_H + 4.0, w: area.w, h: (area.y + area.h - HEAD_H - 4.0).max(0.0) };
        self.list_rect = body;
        let q = self.search.text.trim();
        let rows: Vec<_> = self
            .startup_items
            .iter()
            .filter(|it| q.is_empty() || contains(&it.name, q) || contains(&it.publisher, q) || contains(&it.command, q))
            .collect();
        self.visible_keys = rows.iter().map(|it| it.id.clone()).collect();

        let total_h = rows.len() as f32 * ROW_H;
        self.max_scroll = (total_h - body.h).max(0.0);
        self.scroll = self.scroll.clamp(0.0, self.max_scroll);

        if rows.is_empty() {
            let msg = if self.startup_items.is_empty() { tr("Loading startup apps…") } else { tr("No matching startup apps.") };
            p.text(msg, body, &TextStyle { size: 13.0, color: theme.subtext, align: Align::Center, ..Default::default() });
            return;
        }
        let first = (self.scroll / ROW_H).floor() as usize;
        let last = ((self.scroll + body.h) / ROW_H).ceil() as usize;
        p.push_clip(body);
        for (i, it) in rows.iter().enumerate().take(last.min(rows.len())).skip(first) {
            let r = RectF { x: body.x, y: body.y + i as f32 * ROW_H - self.scroll, w: body.w, h: ROW_H - 2.0 };
            let selected = self.selected_row.as_deref() == Some(it.id.as_str());
            if selected {
                p.round_rect(r, 6.0, faint(theme.accent, 0x34));
            } else if i % 2 == 1 {
                p.round_rect(r, 6.0, faint(theme.text, 0x07));
            }
            let mut x = r.x;
            self.draw_app_icon(p, RectF { x: x + 8.0, y: r.y + (r.h - 15.0) / 2.0, w: 15.0, h: 15.0 }, it.exe_path.as_deref(), theme.subtext);
            p.text(&it.name, RectF { x: x + 28.0, y: r.y, w: name_w - 34.0, h: r.h }, &TextStyle { size: 12.5, color: theme.text, ..Default::default() });
            x += name_w;
            if pub_w > 0.0 {
                p.text(&it.publisher, RectF { x: x + 6.0, y: r.y, w: pub_w - 12.0, h: r.h }, &TextStyle { size: 12.0, color: theme.subtext, ..Default::default() });
                x += pub_w;
            }
            let (col, label) = if it.disabled_by_policy {
                (C_HOT, tr("Group Policy"))
            } else if it.enabled {
                (C_OK, tr("Enabled"))
            } else {
                (C_DANGER, tr("Disabled"))
            };
            let pill = RectF { x: x + 10.0, y: r.y + (r.h - 18.0) / 2.0, w: status_w - 20.0, h: 18.0 };
            p.round_rect(pill, 5.0, faint(col, 0x2A));
            p.text(label, pill, &TextStyle { size: 10.5, weight: 600, color: crate::config::readable_ink(col, theme.ink_surface()), align: Align::Center, ..Default::default() });
            x += status_w;
            p.text(tr(it.source.label_key()), RectF { x: x + 6.0, y: r.y, w: src_w - 12.0, h: r.h }, &TextStyle { size: 11.5, color: theme.subtext, ..Default::default() });
            hits.push((r, FullHit::SelectRow(it.id.clone())));
        }
        p.pop_clip();
        self.draw_scrollbar(p, body, total_h);
    }

    pub(super) fn draw_users(&mut self, p: &mut Painter, area: RectF, s: &FullSample, hits: &mut Vec<(RectF, FullHit)>) {
        let theme = p.theme.clone();
        let head = RectF { x: area.x, y: area.y, w: area.w, h: HEAD_H };
        p.round_rect(head, 7.0, faint(theme.text, 0x0E));
        let status_w = 96.0;
        let cpu_w = 80.0;
        let mem_w = 96.0;
        let disk_w = 90.0;
        let gpu_w = 78.0;
        let name_w = (head.w - status_w - cpu_w - mem_w - disk_w - gpu_w).max(160.0);

        let st = TextStyle { size: 11.5, weight: 600, color: theme.subtext, ..Default::default() };
        let mut x = head.x;
        p.text(tr("User"), RectF { x: x + 10.0, y: head.y, w: name_w - 14.0, h: head.h }, &st);
        x += name_w;
        p.text(tr("Status"), RectF { x, y: head.y, w: status_w, h: head.h }, &TextStyle { align: Align::Center, ..st });
        x += status_w;
        p.text(tr("CPU"), RectF { x, y: head.y, w: cpu_w - 8.0, h: head.h }, &TextStyle { align: Align::Right, ..st });
        x += cpu_w;
        p.text(tr("Memory"), RectF { x, y: head.y, w: mem_w - 8.0, h: head.h }, &TextStyle { align: Align::Right, ..st });
        x += mem_w;
        p.text(tr("Disk"), RectF { x, y: head.y, w: disk_w - 8.0, h: head.h }, &TextStyle { align: Align::Right, ..st });
        x += disk_w;
        p.text(tr("GPU"), RectF { x, y: head.y, w: gpu_w - 8.0, h: head.h }, &TextStyle { align: Align::Right, ..st });

        let body = RectF { x: area.x, y: head.y + HEAD_H + 4.0, w: area.w, h: (area.y + area.h - HEAD_H - 4.0).max(0.0) };
        self.list_rect = body;

        enum URow {
            Session(usize),
            App(usize, usize),
        }
        let mut rows = Vec::new();
        for (ui, u) in s.users.iter().enumerate() {
            rows.push(URow::Session(ui));
            if self.expanded_users.contains(&u.session_id) {
                for gi in 0..u.groups.len() {
                    rows.push(URow::App(ui, gi));
                }
            }
        }
        self.visible_keys = rows
            .iter()
            .map(|r| match *r {
                URow::Session(ui) => format!("user:{}", s.users[ui].session_id),
                URow::App(ui, gi) => format!("uapp:{}:{}", s.users[ui].session_id, s.users[ui].groups[gi].key),
            })
            .collect();

        let total_h = rows.len() as f32 * ROW_H;
        self.max_scroll = (total_h - body.h).max(0.0);
        self.scroll = self.scroll.clamp(0.0, self.max_scroll);

        if rows.is_empty() {
            p.text(tr("No user sessions found."), body, &TextStyle { size: 13.0, color: theme.subtext, align: Align::Center, ..Default::default() });
            return;
        }
        let first = (self.scroll / ROW_H).floor() as usize;
        let last = ((self.scroll + body.h) / ROW_H).ceil() as usize;
        p.push_clip(body);
        for (idx, row) in rows.iter().enumerate().take(last.min(rows.len())).skip(first) {
            let r = RectF { x: body.x, y: body.y + idx as f32 * ROW_H - self.scroll, w: body.w, h: ROW_H - 2.0 };
            match *row {
                URow::Session(ui) => {
                    let u = &s.users[ui];
                    let key = format!("user:{}", u.session_id);
                    let selected = self.selected_row.as_deref() == Some(key.as_str());
                    p.round_rect(r, 6.0, faint(if selected { theme.accent } else { theme.text }, if selected { 0x34 } else { 0x0C }));
                    let expanded = self.expanded_users.contains(&u.session_id);
                    let chev = RectF { x: r.x + 2.0, y: r.y, w: 22.0, h: r.h };
                    p.icon(if expanded { GLYPH_CHEVRON_DOWN } else { GLYPH_CHEVRON_RIGHT }, chev, 9.0, theme.subtext);
                    hits.push((chev, FullHit::ToggleUser(u.session_id)));
                    let mut x = r.x;
                    p.text(&format!("{} ({})", u.user, u.groups.len()), RectF { x: x + 28.0, y: r.y, w: name_w - 34.0, h: r.h }, &TextStyle { size: 13.0, weight: 600, color: theme.text, ..Default::default() });
                    x += name_w;
                    p.text(tr(u.state.label_key()), RectF { x, y: r.y, w: status_w, h: r.h }, &TextStyle { size: 11.5, color: C_OK, align: Align::Center, ..Default::default() });
                    x += status_w;
                    draw_metric_cell(p, RectF { x, y: r.y, w: cpu_w, h: r.h }, &format!("{:.1}%", u.cpu), u.cpu / 100.0, theme.accent, theme.text);
                    x += cpu_w;
                    let mf = if s.mem.total_phys > 0 { u.mem as f32 / s.mem.total_phys as f32 } else { 0.0 };
                    draw_metric_cell(p, RectF { x, y: r.y, w: mem_w, h: r.h }, &fmt_mem(u.mem), mf, theme.accent, theme.text);
                    x += mem_w;
                    draw_metric_cell(p, RectF { x, y: r.y, w: disk_w, h: r.h }, &fmt_rate(u.disk_bps), 0.0, theme.accent, theme.subtext);
                    x += disk_w;
                    draw_metric_cell(p, RectF { x, y: r.y, w: gpu_w, h: r.h }, &format!("{:.1}%", u.gpu), u.gpu / 100.0, theme.accent, theme.subtext);
                    hits.push((r, FullHit::SelectRow(key)));
                }
                URow::App(ui, gi) => {
                    let g = &s.users[ui].groups[gi];
                    let key = format!("uapp:{}:{}", s.users[ui].session_id, g.key);
                    let selected = self.selected_row.as_deref() == Some(key.as_str());
                    if selected {
                        p.round_rect(r, 6.0, faint(theme.accent, 0x34));
                    }
                    let mut x = r.x;
                    self.draw_app_icon(p, RectF { x: x + 28.0, y: r.y + (r.h - 15.0) / 2.0, w: 15.0, h: 15.0 }, g.exe_path.as_deref(), theme.subtext);
                    p.text(&g.display, RectF { x: x + 48.0, y: r.y, w: name_w - 54.0, h: r.h }, &TextStyle { size: 12.0, color: theme.text, ..Default::default() });
                    x += name_w + status_w;
                    draw_metric_cell(p, RectF { x, y: r.y, w: cpu_w, h: r.h }, &format!("{:.1}%", g.cpu), g.cpu / 100.0, theme.accent, theme.text);
                    x += cpu_w;
                    draw_metric_cell(p, RectF { x, y: r.y, w: mem_w, h: r.h }, &fmt_mem(g.mem), 0.0, theme.accent, theme.subtext);
                    x += mem_w;
                    draw_metric_cell(p, RectF { x, y: r.y, w: disk_w, h: r.h }, &fmt_rate(g.disk_bps), 0.0, theme.accent, theme.subtext);
                    x += disk_w;
                    draw_metric_cell(p, RectF { x, y: r.y, w: gpu_w, h: r.h }, &format!("{:.1}%", g.gpu), g.gpu / 100.0, theme.accent, theme.subtext);
                    hits.push((r, FullHit::SelectRow(key)));
                }
            }
        }
        p.pop_clip();
        self.draw_scrollbar(p, body, total_h);
    }

    pub(super) fn draw_details(&mut self, p: &mut Painter, area: RectF, s: &FullSample, hits: &mut Vec<(RectF, FullHit)>) {
        let theme = p.theme.clone();
        let head = RectF { x: area.x, y: area.y, w: area.w, h: HEAD_H };
        p.round_rect(head, 7.0, faint(theme.text, 0x0E));
        let wide = head.w >= 860.0;
        let pid_w = 60.0;
        let status_w = 84.0;
        let user_w = if wide { 110.0 } else { 0.0 };
        let cpu_w = 64.0;
        let mem_w = 84.0;
        let handles_w = if wide { 66.0 } else { 0.0 };
        let threads_w = if wide { 62.0 } else { 0.0 };
        let prio_w = 90.0;
        let arch_w = if wide { 56.0 } else { 0.0 };
        let name_w = (head.w - pid_w - status_w - user_w - cpu_w - mem_w - handles_w - threads_w - prio_w - arch_w).max(120.0);

        let mut x = head.x;
        self.draw_sort_head(p, RectF { x, y: head.y, w: name_w, h: head.h }, tr("Name"), None, SortCol::Name, Align::Left, hits);
        x += name_w;
        self.draw_sort_head(p, RectF { x, y: head.y, w: pid_w, h: head.h }, tr("PID"), None, SortCol::Pid, Align::Right, hits);
        x += pid_w;
        self.draw_sort_head(p, RectF { x, y: head.y, w: status_w, h: head.h }, tr("Status"), None, SortCol::Status, Align::Center, hits);
        x += status_w;
        if user_w > 0.0 {
            self.draw_sort_head(p, RectF { x, y: head.y, w: user_w, h: head.h }, tr("User"), None, SortCol::User, Align::Left, hits);
            x += user_w;
        }
        self.draw_sort_head(p, RectF { x, y: head.y, w: cpu_w, h: head.h }, tr("CPU"), None, SortCol::Cpu, Align::Right, hits);
        x += cpu_w;
        self.draw_sort_head(p, RectF { x, y: head.y, w: mem_w, h: head.h }, tr("Memory"), None, SortCol::Memory, Align::Right, hits);
        x += mem_w;
        if handles_w > 0.0 {
            self.draw_sort_head(p, RectF { x, y: head.y, w: handles_w, h: head.h }, tr("Handles"), None, SortCol::Handles, Align::Right, hits);
            x += handles_w;
        }
        if threads_w > 0.0 {
            self.draw_sort_head(p, RectF { x, y: head.y, w: threads_w, h: head.h }, tr("Threads"), None, SortCol::Threads, Align::Right, hits);
            x += threads_w;
        }
        self.draw_sort_head(p, RectF { x, y: head.y, w: prio_w, h: head.h }, tr("Priority"), None, SortCol::Priority, Align::Center, hits);
        x += prio_w;
        if arch_w > 0.0 {
            self.draw_sort_head(p, RectF { x, y: head.y, w: arch_w, h: head.h }, tr("Arch"), None, SortCol::Arch, Align::Center, hits);
        }

        let body = RectF { x: area.x, y: head.y + HEAD_H + 4.0, w: area.w, h: (area.y + area.h - HEAD_H - 4.0).max(0.0) };
        self.list_rect = body;
        let rows = filter_and_sort_details(&s.details, &self.search.text, self.sort_col, self.sort_dir);
        self.visible_keys = rows.iter().map(|d| format!("pid:{}", d.id.pid)).collect();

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
        for (i, d) in rows.iter().enumerate().take(last.min(rows.len())).skip(first) {
            let r = RectF { x: body.x, y: body.y + i as f32 * ROW_H - self.scroll, w: body.w, h: ROW_H - 2.0 };
            let key = format!("pid:{}", d.id.pid);
            let selected = self.selected_row.as_deref() == Some(key.as_str());
            if selected {
                p.round_rect(r, 6.0, faint(theme.accent, 0x36));
                p.round_rect_stroke(r, 6.0, 1.0, faint(theme.accent, 0xB0));
            } else if i % 2 == 1 {
                p.round_rect(r, 6.0, faint(theme.text, 0x07));
            }
            let mut x = r.x;
            self.draw_app_icon(p, RectF { x: x + 6.0, y: r.y + (r.h - 15.0) / 2.0, w: 15.0, h: 15.0 }, d.exe_path.as_deref(), theme.subtext);
            p.text(&d.image, RectF { x: x + 26.0, y: r.y, w: name_w - 30.0, h: r.h }, &TextStyle { size: 12.0, color: theme.text, ..Default::default() });
            x += name_w;
            let num = TextStyle { size: 12.0, color: theme.subtext, align: Align::Right, mono: true, ..Default::default() };
            p.text(&d.id.pid.to_string(), RectF { x, y: r.y, w: pid_w - 6.0, h: r.h }, &num);
            x += pid_w;
            draw_status_badge(p, RectF { x, y: r.y, w: status_w, h: r.h }, d.status, d.admin, theme.subtext);
            x += status_w;
            if user_w > 0.0 {
                p.text(d.user.as_deref().unwrap_or("—"), RectF { x: x + 6.0, y: r.y, w: user_w - 10.0, h: r.h }, &TextStyle { size: 11.5, color: theme.subtext, ..Default::default() });
                x += user_w;
            }
            draw_metric_cell(p, RectF { x, y: r.y, w: cpu_w, h: r.h }, &format!("{:.1}%", d.cpu), d.cpu / 100.0, theme.accent, theme.text);
            x += cpu_w;
            let mf = if s.mem.total_phys > 0 { d.mem as f32 / s.mem.total_phys as f32 } else { 0.0 };
            draw_metric_cell(p, RectF { x, y: r.y, w: mem_w, h: r.h }, &fmt_mem(d.mem), mf, theme.accent, theme.text);
            x += mem_w;
            if handles_w > 0.0 {
                p.text(&d.handles.to_string(), RectF { x, y: r.y, w: handles_w - 6.0, h: r.h }, &num);
                x += handles_w;
            }
            if threads_w > 0.0 {
                p.text(&d.threads.to_string(), RectF { x, y: r.y, w: threads_w - 6.0, h: r.h }, &num);
                x += threads_w;
            }
            let prio_s = d.priority.map_or("—", |pr| tr(pr.label_key()));
            p.text(prio_s, RectF { x, y: r.y, w: prio_w, h: r.h }, &TextStyle { size: 11.0, color: theme.subtext, align: Align::Center, ..Default::default() });
            x += prio_w;
            if arch_w > 0.0 {
                p.text(d.arch.unwrap_or("—"), RectF { x, y: r.y, w: arch_w, h: r.h }, &TextStyle { size: 11.0, color: theme.subtext, align: Align::Center, mono: true, ..Default::default() });
            }
            hits.push((r, FullHit::SelectRow(key)));
        }
        p.pop_clip();
        self.draw_scrollbar(p, body, total_h);
    }

    pub(super) fn draw_services(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<(RectF, FullHit)>) {
        let theme = p.theme.clone();
        let head = RectF { x: area.x, y: area.y, w: area.w, h: HEAD_H };
        p.round_rect(head, 7.0, faint(theme.text, 0x0E));
        let name_w = 156.0;
        let pid_w = 60.0;
        let status_w = 96.0;
        let start_w = 96.0;
        let desc_w = (head.w - name_w - pid_w - status_w - start_w).max(120.0);

        let st = TextStyle { size: 11.5, weight: 600, color: theme.subtext, ..Default::default() };
        let mut x = head.x;
        p.text(tr("Name"), RectF { x: x + 10.0, y: head.y, w: name_w - 14.0, h: head.h }, &st);
        x += name_w;
        p.text(tr("PID"), RectF { x, y: head.y, w: pid_w - 6.0, h: head.h }, &TextStyle { align: Align::Right, ..st });
        x += pid_w;
        p.text(tr("Description"), RectF { x: x + 8.0, y: head.y, w: desc_w - 14.0, h: head.h }, &st);
        x += desc_w;
        p.text(tr("Status"), RectF { x, y: head.y, w: status_w, h: head.h }, &TextStyle { align: Align::Center, ..st });
        x += status_w;
        p.text(tr("Startup type"), RectF { x, y: head.y, w: start_w, h: head.h }, &TextStyle { align: Align::Center, ..st });

        let body = RectF { x: area.x, y: head.y + HEAD_H + 4.0, w: area.w, h: (area.y + area.h - HEAD_H - 4.0).max(0.0) };
        self.list_rect = body;
        let q = self.search.text.trim();
        let rows: Vec<_> = self
            .service_items
            .iter()
            .filter(|sv| q.is_empty() || contains(&sv.name, q) || contains(&sv.display_name, q) || (sv.pid > 0 && pid_matches(sv.pid, q)))
            .collect();
        self.visible_keys = rows.iter().map(|sv| format!("svc:{}", sv.name)).collect();

        let total_h = rows.len() as f32 * ROW_H;
        self.max_scroll = (total_h - body.h).max(0.0);
        self.scroll = self.scroll.clamp(0.0, self.max_scroll);

        if rows.is_empty() {
            let msg = if self.service_items.is_empty() { tr("Loading services…") } else { tr("No matching services.") };
            p.text(msg, body, &TextStyle { size: 13.0, color: theme.subtext, align: Align::Center, ..Default::default() });
            return;
        }
        let first = (self.scroll / ROW_H).floor() as usize;
        let last = ((self.scroll + body.h) / ROW_H).ceil() as usize;
        p.push_clip(body);
        for (i, sv) in rows.iter().enumerate().take(last.min(rows.len())).skip(first) {
            let r = RectF { x: body.x, y: body.y + i as f32 * ROW_H - self.scroll, w: body.w, h: ROW_H - 2.0 };
            let key = format!("svc:{}", sv.name);
            let selected = self.selected_row.as_deref() == Some(key.as_str());
            if selected {
                p.round_rect(r, 6.0, faint(theme.accent, 0x34));
            } else if i % 2 == 1 {
                p.round_rect(r, 6.0, faint(theme.text, 0x07));
            }
            let mut x = r.x;
            p.text(&sv.name, RectF { x: x + 10.0, y: r.y, w: name_w - 14.0, h: r.h }, &TextStyle { size: 12.0, weight: 600, color: theme.text, ..Default::default() });
            x += name_w;
            let pid_s = if sv.pid > 0 { sv.pid.to_string() } else { String::new() };
            p.text(&pid_s, RectF { x, y: r.y, w: pid_w - 6.0, h: r.h }, &TextStyle { size: 12.0, color: theme.subtext, align: Align::Right, mono: true, ..Default::default() });
            x += pid_w;
            p.text(&sv.display_name, RectF { x: x + 8.0, y: r.y, w: desc_w - 14.0, h: r.h }, &TextStyle { size: 12.0, color: theme.subtext, ..Default::default() });
            x += desc_w;
            let col = match sv.status {
                ServiceStatus::Running => C_OK,
                ServiceStatus::Stopped => theme.subtext,
                ServiceStatus::Paused | ServiceStatus::StartPending | ServiceStatus::StopPending => C_HOT,
                ServiceStatus::Other => Rgba(0x9E, 0x9E, 0x9E, 0xFF),
            };
            let pill = RectF { x: x + 10.0, y: r.y + (r.h - 18.0) / 2.0, w: status_w - 20.0, h: 18.0 };
            p.round_rect(pill, 5.0, faint(col, 0x26));
            p.text(tr(sv.status.label_key()), pill, &TextStyle { size: 10.5, weight: 600, color: crate::config::readable_ink(col, theme.ink_surface()), align: Align::Center, ..Default::default() });
            x += status_w;
            p.text(tr(sv.start_type.label_key()), RectF { x, y: r.y, w: start_w, h: r.h }, &TextStyle { size: 11.5, color: theme.subtext, align: Align::Center, ..Default::default() });
            hits.push((r, FullHit::SelectRow(key)));
        }
        p.pop_clip();
        self.draw_scrollbar(p, body, total_h);
    }
}
