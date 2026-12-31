//! The task manager panel: machine totals with sparklines, the top apps,
//! and End task (polite close first, force only when offered).

use std::collections::{HashMap, HashSet, VecDeque};

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::SystemInformation::GetTickCount64;

use super::calc::{AppRow, ProcId};
use super::endtask::{self, EndEvent, EndState, FORCE_AFTER_MS, Liveness, end_step};
use super::sampler::{Sampler, SystemSample};
use crate::config::{Rgba, SortBy};
use crate::events::AppEvent;
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId};
use crate::render::image::upload_pbgra;
use crate::search::{News, shell::Shell};
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};
use crate::i18n::tr;

#[derive(Clone, Debug, PartialEq)]
pub enum TaskAction {
    SortBy(SortBy),
    End(String, Vec<ProcId>),
    ConfirmEnd(u64),
    ForceEnd(u64),
    Cancel(u64),
    OpenTaskManager,
}

pub const MIB: u64 = 1024 * 1024;
const HISTORY: usize = 60;
const TILE_H: f32 = 58.0;
const GAP: f32 = 6.0;
const LIST_HEAD_H: f32 = 18.0;
const ROW_H: f32 = 21.0;
const ICON: f32 = 16.0;
const ICON_CACHE: usize = 96;
const ICON_INFLIGHT: usize = 6;
/// Rates below this scale as if they were this (keeps idle sparklines flat).
const RATE_FLOOR: f32 = 256.0 * 1024.0;

const C_MEM: Rgba = Rgba(0xB3, 0x8C, 0xFF, 0xFF);
const C_NPU: Rgba = Rgba(0x4D, 0xD0, 0xC3, 0xFF);
const C_GPU: Rgba = Rgba(0x5C, 0xE0, 0x8A, 0xFF);
const C_DISK: Rgba = Rgba(0xFF, 0xB8, 0x4D, 0xFF);
const C_NET: Rgba = Rgba(0x4D, 0xA6, 0xFF, 0xFF);
const C_HOT: Rgba = Rgba(0xFF, 0xB8, 0x4D, 0xFF);
const C_DANGER: Rgba = Rgba(0xFF, 0x45, 0x3A, 0xFF);
const TILE_VALUE: f32 = 12.0;
const GLYPH_CLOSE: char = '\u{E711}';
const GLYPH_OPEN: char = '\u{E8A7}';
const GLYPH_APP: char = '\u{ECAA}';

pub fn fmt_mem(bytes: u64) -> String {
    if bytes < 1024 * MIB { format!("{} MB", bytes / MIB) } else { format!("{:.1} GB", bytes as f64 / (1024 * MIB) as f64) }
}

pub fn fmt_rate(bps: u64) -> String {
    if bps < MIB {
        format!("{} KB/s", bps / 1024)
    } else if bps < 1024 * MIB {
        format!("{:.1} MB/s", bps as f64 / MIB as f64)
    } else {
        format!("{:.1} GB/s", bps as f64 / (1024 * MIB) as f64)
    }
}

/// The last 60 readings of one metric, for a sparkline.
#[derive(Clone, Default)]
pub struct History(VecDeque<f32>);

impl History {
    /// Adds a reading. The first one fills the whole history, so the graph
    /// spans its tile from the moment the panel opens.
    pub fn push(&mut self, v: f32) {
        if self.0.is_empty() {
            self.0.extend(std::iter::repeat_n(v, HISTORY - 1));
        }
        if self.0.len() == HISTORY {
            self.0.pop_front();
        }
        self.0.push_back(v);
    }

    /// Points in 0..=1, scaled to the larger of the peak and `floor`.
    pub fn points(&self, floor: f32) -> Vec<f32> {
        let peak = self.max_value(floor);
        self.0.iter().map(|v| v / peak).collect()
    }

    pub fn max_value(&self, floor: f32) -> f32 {
        self.0.iter().copied().fold(floor, f32::max)
    }
}

pub fn rows_that_fit(height: f32, cap: usize) -> usize {
    ((height / ROW_H).floor().max(0.0) as usize).min(cap)
}

fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

#[derive(Default)]
struct Histories {
    cpu: History,
    mem: History,
    gpu: History,
    npu: History,
    disk: History,
    net: History,
}

pub struct TaskPanel {
    sampler: Option<Sampler>,
    sample: Option<SystemSample>,
    hist: Histories,
    sort: Option<SortBy>,
    icons: HashMap<String, Option<ID2D1Bitmap1>>,
    icons_worker: Option<Shell>,
    icons_pending: HashSet<String>,
    end: EndState,
    end_procs: Vec<ProcId>,
    end_row: Option<AppRow>,
    end_ticket: u64,
    list: RectF,
    list_offset: usize,
    over_list: bool,
}

impl TaskPanel {
    pub fn new() -> TaskPanel {
        TaskPanel {
            sampler: None,
            sample: None,
            hist: Histories::default(),
            sort: None,
            icons: HashMap::new(),
            icons_worker: None,
            icons_pending: HashSet::new(),
            end: EndState::Idle,
            end_procs: Vec::new(),
            end_row: None,
            end_ticket: 0,
            list: RectF::default(),
            list_offset:0,
            over_list:false,
        }
    }

    fn take_sample(&mut self, s: &SystemSample, ctx: &Ctx) {
        self.hist.cpu.push(s.cpu);
        let mem = if s.mem_total > 0 { s.mem_used as f32 * 100.0 / s.mem_total as f32 } else { 0.0 };
        self.hist.mem.push(mem);
        self.hist.gpu.push(s.gpu.unwrap_or(0.0));
        if let Some(v) = s.npu { self.hist.npu.push(v); }
        self.hist.disk.push(s.disk_bps as f32);
        self.hist.net.push(s.net_bps as f32);
        if self.icons.len() >= ICON_CACHE {
            self.icons.retain(|path, _| s.apps.iter().any(|r| r.exe_path.as_ref() == Some(path)));
        }
        for path in s.apps.iter().filter_map(|r| r.exe_path.as_ref()) {
            if self.icons_pending.len() >= ICON_INFLIGHT {
                break;
            }
            if self.icons.contains_key(path) || self.icons_pending.contains(path) {
                continue;
            }
            let worker = self.icons_worker.get_or_insert_with(|| Shell::start(ctx.tx.clone(), AppEvent::TaskIcon));
            if worker.icon_with_completion(path, 32) {
                self.icons_pending.insert(path.clone());
            } else {
                self.icons_worker = None;
                self.icons_pending.clear();
                break;
            }
        }
        self.sample = Some(s.clone());
        self.advance_end();
    }

    /// Moves End task along once per sample: finished, or time to offer force.
    fn advance_end(&mut self) {
        let ev = if endtask::target(&self.end).is_some() {
            match endtask::liveness(&self.end_procs) {
                Liveness::Exited=>EndEvent::AllExited,
                Liveness::Unknown=>EndEvent::CannotVerify,
                Liveness::Alive=>EndEvent::Tick,
            }
        } else { EndEvent::Tick };
        self.end = end_step(&self.end, ev, now_ms());
        if endtask::target(&self.end).is_none() { self.end_row=None; self.end_procs.clear(); }
    }

    fn cancel_end(&mut self) {
        self.end=EndState::Idle;
        self.end_row=None;
        self.end_procs.clear();
    }

    fn row(&self, key: &str) -> Option<&AppRow> {
        self.sample.as_ref()?.apps.iter().find(|r| r.key == key)
    }

    fn act(&mut self, a: &TaskAction) {
        let now = now_ms();
        match a {
            TaskAction::SortBy(s) => {
                self.sort = Some(*s);
                self.list_offset=0;
                if let Some(smp) = &self.sampler {
                    smp.set_sort(*s);
                }
            }
            TaskAction::End(key, expected) => {
                if endtask::target(&self.end).is_some() { return; }
                let Some(row)=self.row(key).filter(|r| eligible_end(r,expected)).cloned() else { return; };
                self.end_procs=row.procs.clone();
                self.end_row=Some(row);
                self.end_ticket=self.end_ticket.wrapping_add(1).max(1);
                self.end=end_step(&self.end,EndEvent::Request(key.clone()),now);
                self.advance_end();
            }
            TaskAction::ConfirmEnd(ticket) if ticket_action(&self.end,self.end_ticket,*ticket,EndEvent::Confirm) => {
                self.end=end_step(&self.end,EndEvent::Confirm,now);
                match endtask::polite_close(&self.end_procs) {
                    Ok(0)=>self.end=end_step(&self.end,EndEvent::Tick,now+FORCE_AFTER_MS),
                    Ok(_)=>{},
                    Err(_)=>self.end=end_step(&self.end,EndEvent::CannotVerify,now),
                }
                self.advance_end();
            }
            TaskAction::ForceEnd(ticket) if ticket_action(&self.end,self.end_ticket,*ticket,EndEvent::Force) => {
                if endtask::force_end(&self.end_procs).is_ok() {
                    self.end=end_step(&self.end,EndEvent::Force,now);
                } else {
                    self.end=end_step(&self.end,EndEvent::CannotVerify,now);
                }
                self.advance_end();
            }
            TaskAction::Cancel(ticket) if ticket_action(&self.end,self.end_ticket,*ticket,EndEvent::Cancel) => self.cancel_end(),
            TaskAction::ConfirmEnd(_) | TaskAction::ForceEnd(_) | TaskAction::Cancel(_) => {},
            TaskAction::OpenTaskManager => endtask::open_task_manager(),
        }
    }
}

/// The published row and initial press/click must still refer to the exact
/// snapshot. Unverified paths, admin and protected processes never get End.
fn eligible_end(row:&AppRow,expected:&[ProcId])->bool {
    !row.protected && !row.admin && row.exe_path.is_some() && !expected.is_empty() && row.procs==expected
}

/// A stale or wrong-phase confirmation is a no-op, including when the user
/// canceled and a newly selected group uses the same on-screen rectangle.
fn ticket_action(state:&EndState,current:u64,asked:u64,event:EndEvent)->bool {
    current!=0 && asked==current && match event {
        EndEvent::Confirm=>matches!(state,EndState::Confirm {..}),
        EndEvent::Force=>matches!(state,EndState::OfferForce {..}),
        EndEvent::Cancel=>endtask::target(state).is_some(),
        _=>false,
    }
}

fn scroll_offset(total:usize,visible:usize,current:usize,delta:i32)->usize {
    let maximum=total.saturating_sub(visible);
    let rows=(delta/120).clamp(-12,12);
    if rows>0 { current.saturating_sub(rows as usize).min(maximum) }
    else { current.saturating_add(rows.unsigned_abs() as usize).min(maximum) }
}

struct Tile<'a> {
    label: &'a str,
    value: String,
    points: Vec<f32>,
    color: Rgba,
}

fn faint(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

/// The text size for a value `w` wide at `TILE_VALUE`, to fit into `room`.
fn value_size(w: f32, room: f32) -> f32 {
    if w <= room { TILE_VALUE } else { TILE_VALUE * room / w }
}

/// Keep one aligned header row if its longest reading really fits. The
/// six-tile NPU layout can leave < 25 DIP for "100% 88°" otherwise.
fn stacked_titles(p: &Painter, tw: f32, tiles: &[Tile<'_>]) -> bool {
    let label = TextStyle { size: 10.0, weight: 600, ..Default::default() };
    let value = TextStyle { size: 10.0, weight: 600, ..Default::default() };
    tiles.iter().any(|t| p.text_width(t.label, &label) + p.text_width(&t.value, &value) + 5.0 > tw - 18.0)
}

/// Same geometry for production and pixel tests. Label and number get
/// independent boxes when stacked, not overlapping full-width text runs.
fn tile_lines(p: &Painter, r: RectF, t: &Tile, stacked: bool) -> (RectF, RectF, f32, RectF) {
    let label = TextStyle { size: 10.0, weight: 600, ..Default::default() };
    let value = TextStyle { size: TILE_VALUE, weight: 600, ..Default::default() };
    let line = RectF { x: r.x + 8.0, y: r.y + 3.0, w: r.w - 16.0, h: 16.0 };
    let (label_box, value_box, plot_y) = if stacked {
        (line, RectF { y: line.y + 16.0, ..line }, 37.0)
    } else {
        let lw = p.text_width(t.label, &label).ceil();
        (RectF { w: lw + 1.0, ..line }, RectF { x: line.x + lw + 5.0, w: line.w - lw - 5.0, ..line }, 24.0)
    };
    let size = value_size(p.text_width(&t.value, &value), (value_box.w - 1.0).max(1.0));
    let plot = RectF { x: r.x + 7.0, y: r.y + plot_y, w: r.w - 14.0, h: r.h - plot_y - 5.0 };
    (label_box, value_box, size, plot)
}

fn draw_tile(p: &mut Painter, r: RectF, t: &Tile, stacked: bool) {
    let theme = p.theme.clone();
    p.round_rect(r, 10.0, faint(theme.text, 0x12));
    let (label, value, size, plot) = tile_lines(p, r, t, stacked);
    p.text(t.label, label, &TextStyle { size: 10.0, weight: 600, color: theme.subtext, ..Default::default() });
    let align = if stacked { Align::Left } else { Align::Right };
    p.text(&t.value, value, &TextStyle { size, weight: 600, color: theme.text, align, ..Default::default() });
    p.area_chart(&t.points, HISTORY, plot, t.color);
}

impl TaskPanel {
    fn tiles(&self, s: &SystemSample, accent: Rgba) -> Vec<Tile<'static>> {
        let h = &self.hist;
        let gpu = match (s.gpu, s.gpu_temp_c) {
            (Some(g), Some(t)) => format!("{g:.0}% {t}°"),
            (Some(g), None) => format!("{g:.0}%"),
            (None, _) => "—".into(),
        };
        let mem_pct = if s.mem_total > 0 { s.mem_used * 100 / s.mem_total } else { 0 };
        let mut tiles = vec![
            Tile { label: tr("CPU"), value: format!("{:.0}%", s.cpu), points: h.cpu.points(100.0), color: accent },
            Tile { label: tr("RAM"), value: format!("{mem_pct}%"), points: h.mem.points(100.0), color: C_MEM },
            Tile { label: tr("GPU"), value: gpu, points: h.gpu.points(100.0), color: C_GPU },
        ];
        if s.has_npu {
            tiles.push(Tile { label: tr("NPU"), value: s.npu.map_or_else(|| "—".into(), |v| format!("{v:.0}%")), points: h.npu.points(100.0), color: C_NPU });
        }
        tiles.extend([
            Tile { label: tr("DISK"), value: fmt_rate(s.disk_bps), points: h.disk.points(RATE_FLOOR), color: C_DISK },
            Tile { label: tr("NET"), value: fmt_rate(s.net_bps), points: h.net.points(RATE_FLOOR), color: C_NET },
        ]);
        tiles
    }

    fn draw_list_head(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let st = TextStyle { size: 11.0, weight: 600, color: theme.subtext, ..TextStyle::default() };
        p.text(tr("Apps"), RectF { w: 80.0, ..r }, &st);
        let open = RectF { x: r.x + r.w - 24.0, y: r.y, w: 24.0, h: r.h };
        p.icon(GLYPH_OPEN, open, 12.0, theme.subtext);
        hits.push(HitRegion { rect: open, action: Action::Task(TaskAction::OpenTaskManager), drag: false });
        let sort = self.sort.unwrap_or_default();
        let mut x = open.x - 6.0;
        for (label, by, least) in [(tr("Memory"), SortBy::Memory, 56.0), (tr("CPU"), SortBy::Cpu, 40.0)] {
            let pill_st = TextStyle { size: 10.5, weight: 600, ..TextStyle::default() };
            let w = (p.text_width(label, &pill_st).ceil() + 16.0).max(least);
            x -= w;
            let pill = RectF { x, y: r.y, w, h: r.h };
            let on = sort == by;
            if on {
                p.round_rect(pill, r.h / 2.0, faint(theme.accent, 0x33));
            }
            let c = if on { crate::config::readable_ink(theme.accent, crate::config::over(faint(theme.accent, 0x33), theme.ink_surface())) } else { theme.subtext };
            let st = TextStyle { size: 10.5, weight: 600, color: c, align: Align::Center, ..TextStyle::default() };
            p.text(label, pill, &st);
            hits.push(HitRegion { rect: pill, action: Action::Task(TaskAction::SortBy(by)), drag: false });
            x -= 4.0;
        }
    }

    fn draw_row(&self, p: &mut Painter, r: RectF, row: &AppRow, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let ending = endtask::target(&self.end) == Some(row.key.as_str());
        if ending {
            p.round_rect(r, 7.0, faint(C_DANGER, 0x26));
        }
        let icon = RectF { x: r.x + 4.0, y: r.y + (r.h - ICON) / 2.0, w: ICON, h: ICON };
        match row.exe_path.as_ref().and_then(|p| self.icons.get(p)).and_then(Option::as_ref) {
            Some(bmp) => p.image(bmp, icon, 3.0),
            None => p.icon(GLYPH_APP, icon, 12.0, theme.subtext),
        }
        let right = r.x + r.w;
        let name = RectF { x: r.x + 28.0, y: r.y, w: r.w - 28.0 - 150.0, h: r.h };
        let st = TextStyle { size: 12.5, color: theme.text, ..TextStyle::default() };
        p.text(&row.display, name, &st);
        if ending {
            self.draw_end_controls(p, RectF { x: right - 146.0, w: 146.0, ..r }, hits);
            return;
        }
        let cpu_c = if row.cpu >= 50.0 { crate::config::readable_ink(C_HOT, theme.ink_surface()) } else { theme.text };
        let num = TextStyle { size: 12.0, color: cpu_c, align: Align::Right, ..TextStyle::default() };
        p.text(&format!("{:.1}%", row.cpu), RectF { x: right - 150.0, w: 46.0, ..r }, &num);
        let mem = TextStyle { color: theme.subtext, ..num };
        p.text(&fmt_mem(row.mem), RectF { x: right - 102.0, w: 62.0, ..r }, &mem);
        let end = RectF { x: right - 34.0, y: r.y + 1.0, w: 30.0, h: r.h - 2.0 };
        if row.admin {
            let st = TextStyle { size: 9.5, weight: 600, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
            p.text(tr("admin"), end, &st);
        } else if !row.protected && row.exe_path.is_some() && endtask::target(&self.end).is_none() {
            p.round_rect(end, 7.0, faint(theme.text, 0x10));
            p.icon(GLYPH_CLOSE, end, 9.0, theme.subtext);
            hits.push(HitRegion { rect: end, action: Action::Task(TaskAction::End(row.key.clone(),row.procs.clone())), drag: false });
        }
    }

    /// Confirm / Closing… / Force end, and Cancel, right-aligned in `r`.
    fn draw_end_controls(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        // Each pill fits its words, and is never narrower than in English.
        let pill_st = TextStyle { size: 11.0, weight: 600, ..TextStyle::default() };
        let fit = |p: &Painter, label: &str, least: f32| (p.text_width(label, &pill_st).ceil() + 20.0).max(least);
        let cancel_w = fit(p, tr("Cancel"), 54.0);
        let cancel = RectF { x: r.x + r.w - cancel_w, y: r.y + 1.0, w: cancel_w, h: r.h - 2.0 };
        let pill = |p: &mut Painter, rect: RectF, label: &str, bg: Rgba, fg: Rgba| {
            p.round_rect(rect, rect.h / 2.0, bg);
            let st = TextStyle { size: 11.0, weight: 600, color: fg, align: Align::Center, ..TextStyle::default() };
            p.text(label, rect, &st);
        };
        pill(p, cancel, tr("Cancel"), faint(theme.text, 0x1A), theme.text);
        hits.push(HitRegion { rect: cancel, action: Action::Task(TaskAction::Cancel(self.end_ticket)), drag: false });
        let main = |w: f32| RectF { x: cancel.x - 6.0 - w, w, ..cancel };
        match &self.end {
            EndState::Confirm { .. } => {
                let b = main(fit(p, tr("End"), 48.0));
                pill(p, b, tr("End"), C_DANGER, crate::config::readable_ink(Rgba(255, 255, 255, 255), C_DANGER));
                hits.push(HitRegion { rect: b, action: Action::Task(TaskAction::ConfirmEnd(self.end_ticket)), drag: false });
            }
            EndState::OfferForce { .. } => {
                let b = main(fit(p, tr("Force end"), 78.0));
                pill(p, b, tr("Force end"), C_DANGER, crate::config::readable_ink(Rgba(255, 255, 255, 255), C_DANGER));
                hits.push(HitRegion { rect: b, action: Action::Task(TaskAction::ForceEnd(self.end_ticket)), drag: false });
            }
            _ => {
                let st = TextStyle { size: 11.0, color: theme.subtext, align: Align::Right, ..TextStyle::default() };
                p.text(if matches!(self.end,EndState::Unavailable{..}) { tr("Not available") } else { tr("Closing…") }, main(91.0), &st);
            }
        }
    }
}

impl Panel for TaskPanel {
    fn id(&self) -> PanelId {
        PanelId::TaskMgr
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        let cfg = &ctx.cfg.taskmgr;
        let sort = *self.sort.get_or_insert(cfg.sort);
        if self.sampler.is_none() {
            self.sample = None;
            self.hist=Histories::default();
            self.list_offset=0;
            self.sampler = Some(Sampler::start(ctx.tx.clone(), cfg.rows.clamp(1,12), sort));
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        if let Some(s) = self.sampler.take() {
            s.stop();
        }
        // A polite request already posted may still complete, but returning to
        // Task Manager must never present a stale confirmation/Force action.
        self.cancel_end();
        self.icons_worker=None;
        self.icons_pending.clear();
        self.over_list=false;
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let Some(s) = &self.sample else {
            let st = TextStyle { size: 13.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
            p.text(tr("Measuring…"), area, &st);
            return;
        };
        let tiles = self.tiles(s, theme.accent);
        let tw = (area.w - GAP * (tiles.len() - 1) as f32) / tiles.len() as f32;
        let stacked = stacked_titles(p, tw, &tiles);
        for (i, t) in tiles.iter().enumerate() {
            let r = RectF { x: area.x + i as f32 * (tw + GAP), y: area.y, w: tw, h: TILE_H };
            draw_tile(p, r, t, stacked);
        }
        let head = RectF { x: area.x, y: area.y + TILE_H + GAP, w: area.w, h: LIST_HEAD_H };
        self.draw_list_head(p, head, hits);
        let top = head.y + LIST_HEAD_H + 2.0;
        self.list=RectF { x:area.x, y:top, w:area.w, h:(area.y+area.h-top).max(0.0) };
        let active=self.end_row.as_ref().filter(|r|endtask::target(&self.end)==Some(r.key.as_str()));
        let regular:Vec<&AppRow>=s.apps.iter().filter(|r| active.is_none_or(|ending|ending.key!=r.key)).collect();
        let n=rows_that_fit(self.list.h,regular.len()+usize::from(active.is_some()));
        let room=n.saturating_sub(usize::from(active.is_some()));
        self.list_offset=self.list_offset.min(regular.len().saturating_sub(room));
        let rows=active.into_iter().chain(regular.into_iter().skip(self.list_offset).take(room));
        for (i,row) in rows.take(n).enumerate() {
            let r = RectF { x: area.x - 4.0, y: top + i as f32 * ROW_H, w: area.w + 8.0, h: ROW_H };
            self.draw_row(p, r, row, hits);
        }
    }

    fn on_hover(&mut self,x:f32,y:f32) { self.over_list=self.list.contains(x,y); }

    fn on_wheel(&mut self,delta:i32)->bool {
        let Some(s)=self.sample.as_ref().filter(|_|self.over_list) else { return false; };
        let active=self.end_row.as_ref().filter(|r|endtask::target(&self.end)==Some(r.key.as_str()));
        let total=s.apps.iter().filter(|r|active.is_none_or(|a|a.key!=r.key)).count();
        let room=rows_that_fit(self.list.h,total+usize::from(active.is_some())).saturating_sub(usize::from(active.is_some()));
        let next=scroll_offset(total,room,self.list_offset,delta);
        let changed=next!=self.list_offset;
        self.list_offset=next;
        changed
    }

    fn on_action(&mut self, a: &Action, _ctx: &mut Ctx) -> bool {
        match a {
            Action::Task(t) => {
                self.act(t);
                true
            }
            _ => false,
        }
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::TaskSample { generation, sample } if self.sampler.as_ref().is_some_and(|sampler| sampler.accepts(*generation)) => {
                self.take_sample(sample, ctx);
                true
            }
            AppEvent::TaskIcon(News::Icon { of, size, pixels }) if self.icons_pending.remove(of) => {
                if self.sampler.is_none() || !self.sample.as_ref().is_some_and(|s| s.apps.iter().any(|r| r.exe_path.as_ref() == Some(of))) {
                    return false;
                }
                if self.icons.len() >= ICON_CACHE {
                    return false;
                }
                let bitmap = if size.0 > 0 && size.1 > 0 { upload_pbgra(ctx.dev, size.0, size.1, pixels).ok() } else { None };
                let drawn = bitmap.is_some();
                self.icons.insert(of.clone(), bitmap);
                drawn
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_wrong_phase_or_replaced_ticket_cannot_run_the_destructive_operation() {
        let c=EndState::Confirm {key:"qa".into()};
        let f=EndState::OfferForce {key:"qa".into()};
        let mut fake_calls=0;
        for (state,expected,asked,event) in [
            (&EndState::Idle,1,1,EndEvent::Confirm), (&c,4,3,EndEvent::Confirm),
            (&c,4,4,EndEvent::Force), (&f,4,4,EndEvent::Confirm),
            (&EndState::Unavailable{key:"qa".into()},4,4,EndEvent::Force),
            (&f,5,4,EndEvent::Force), (&c,4,4,EndEvent::Confirm), (&f,4,4,EndEvent::Force),
        ] { if ticket_action(state,expected,asked,event) { fake_calls+=1; } }
        assert_eq!(fake_calls,2);
        assert!(ticket_action(&f,5,5,EndEvent::Cancel));
        assert!(!ticket_action(&EndState::Idle,5,5,EndEvent::Cancel));
    }

    #[test]
    fn end_snapshot_never_accepts_an_unverified_or_replaced_process() {
        let id=ProcId{pid:100,create_time:1000};
        let mut r=AppRow {key:"path:qa".into(),display:"Synthetic".into(),exe_path:Some("qa.exe".into()),
            procs:vec![id],cpu:0.0,mem:0,protected:false,admin:false};
        assert!(eligible_end(&r,&[id]));
        assert!(!eligible_end(&r,&[ProcId{pid:100,create_time:1001}]));
        assert!(!eligible_end(&r,&[]));
        r.admin=true; assert!(!eligible_end(&r,&[id]));
        r.admin=false; r.protected=true; assert!(!eligible_end(&r,&[id]));
        r.protected=false; r.exe_path=None; assert!(!eligible_end(&r,&[id]));
    }

    #[test]
    fn task_list_can_scroll_all_configured_rows_without_overrun() {
        assert_eq!(scroll_offset(12,4,0,-120),1);
        assert_eq!(scroll_offset(12,4,8,-120),8);
        assert_eq!(scroll_offset(12,4,1,360),0);
        assert_eq!(scroll_offset(3,4,7,-120),0);
    }

    #[test]
    fn npu_tile_is_stable_across_missing_and_idle_samples_without_moving_non_npu_layout() {
        let panel = TaskPanel::new();
        let mut sample = SystemSample::default();
        assert_eq!(panel.tiles(&sample, C_GPU).len(), 5);
        sample.has_npu = true;
        let missing = panel.tiles(&sample, C_GPU);
        assert_eq!(missing.len(), 6);
        assert_eq!(missing[3].value, "—");
        sample.npu = Some(0.0);
        assert_eq!(panel.tiles(&sample, C_GPU)[3].value, "0%");
        sample.npu = Some(23.7);
        assert_eq!(panel.tiles(&sample, C_GPU)[3].value, "24%");
    }

    #[test]
    #[ignore = "offscreen Windows WARP/DirectWrite layout, no live resources"]
    fn picture_metric_width_matrix() {
        use crate::{config::Config, layout::{SizeClass, island_size_dip, shoulder_snapped_dip, OPEN_WIDTH_MIN}, panels::panel_order};
        use crate::ui::{painter::shot, tabs::draw_tabs_with_update};
        for w in [OPEN_WIDTH_MIN as u32, 560] {
            let mut cfg = Config::default();
            cfg.island.expanded_w = w as f32;
            cfg.island.expanded_h = 200.0;
            let (dw, dh) = island_size_dip(&cfg.island, SizeClass::Expanded);
            let order = panel_order(&cfg.panels);
            for (theme_name, scale) in [("glass",1.0_f32), ("light",1.25_f32)] {
                let theme = &cfg.themes[theme_name];
                let sh = shoulder_snapped_dip(&cfg.island, SizeClass::Expanded, scale);
                let full = RectF { x: sh, y: 0.0, w: dw - 2.0*sh, h: dh };
                for npu in [false,true] {
                    let mut t = TaskPanel::new();
                    t.sample = Some(SystemSample { cpu: 99.0, mem_used: 998, mem_total: 1000,
                        gpu: Some(100.0), gpu_temp_c: Some(88), has_npu: npu, npu: npu.then_some(96.0),
                        disk_bps: 980 * MIB, net_bps: 123*MIB, ..Default::default() });
                    for i in 0..60 {
                        let v = ((i as f32 * 0.3).sin()+1.0)*35.0;
                        t.hist.cpu.push(v); t.hist.gpu.push(v); t.hist.mem.push(v);
                        t.hist.npu.push(v); t.hist.disk.push(v*1e6); t.hist.net.push(v*1e6);
                    }
                    let name=format!("metrics-{theme_name}-{w}-{}",if npu {6} else {5});
                    let px=shot::themed_at(&name,w,dh as u32,scale,theme,|p| {
                        let mut hits=Vec::new();
                        let area=draw_tabs_with_update(p,full,&order,PanelId::TaskMgr,false,&mut hits);
                        let tiles=t.tiles(t.sample.as_ref().unwrap(),theme.accent);
                        assert_eq!(tiles.len(),if npu {6} else {5});
                        let tw=(area.w-GAP*(tiles.len()-1) as f32)/tiles.len() as f32;
                        let stacked=stacked_titles(p,tw,&tiles);
                        for (i,tile) in tiles.iter().enumerate() {
                            let r=RectF { x: area.x+i as f32*(tw+GAP),y:area.y,w:tw,h:TILE_H };
                            let (label,value,size,plot)=tile_lines(p,r,tile,stacked);
                            let metric=|s:&str,fs|p.text_width(s,&TextStyle{size:fs,weight:600,..Default::default()});
                            assert!(r.x>=area.x && r.x+r.w<=area.x+area.w+0.01);
                            assert!(size>=9.95,"{name} {}: {size} DIP is illegible",tile.label);
                            assert!(metric(tile.label,10.0)<=label.w+0.5 && metric(&tile.value,size)<=value.w+0.5,"{name} {} clipped",tile.label);
                            assert!(label.x+label.w<=value.x || label.y+label.h<=value.y);
                            assert!(plot.y>=value.y+value.h && plot.h>=15.0 && plot.y+plot.h<r.y+r.h);
                        }
                        t.draw(p,area,&mut hits);
                    });
                    assert!(px.chunks_exact(4).any(|c| c!=&px[..4]),"empty panel {name}");
                }
            }
        }
    }

    #[test]
    fn memory_reads_like_task_manager() {
        assert_eq!(fmt_mem(0), "0 MB");
        assert_eq!(fmt_mem(350 * MIB), "350 MB");
        assert_eq!(fmt_mem(1536 * MIB), "1.5 GB");
    }

    #[test]
    fn rates_pick_a_unit() {
        assert_eq!(fmt_rate(0), "0 KB/s");
        assert_eq!(fmt_rate(500 * 1024), "500 KB/s");
        assert_eq!(fmt_rate(12 * MIB + MIB / 2), "12.5 MB/s");
    }

    #[test]
    fn a_long_value_gets_smaller_instead_of_running_into_its_label() {
        assert_eq!(value_size(40.0, 50.0), TILE_VALUE);
        assert_eq!(value_size(60.0, 50.0), TILE_VALUE * 50.0 / 60.0);
        assert_eq!(value_size(0.0, 50.0), TILE_VALUE);
    }

    #[test]
    fn history_keeps_sixty_points() {
        let mut h = History::default();
        for i in 0..70 {
            h.push(i as f32);
        }
        let pts = h.points(100.0);
        assert_eq!(pts.len(), 60);
        assert_eq!(pts[0], 0.10);
        assert_eq!(pts[59], 0.69);
    }

    #[test]
    fn first_reading_fills_the_whole_graph() {
        let mut h = History::default();
        h.push(42.0);
        let pts = h.points(100.0);
        assert_eq!(pts.len(), 60);
        assert!(pts.iter().all(|&p| p == 0.42));
    }

    #[test]
    fn rate_history_scales_to_its_peak_with_a_floor() {
        let mut h = History::default();
        h.push(0.0);
        h.push(10.0);
        assert_eq!(h.points(100.0)[58..], [0.0, 0.1], "peak below the floor uses the floor");
        h.push(400.0);
        assert_eq!(h.points(100.0)[57..], [0.0, 0.025, 1.0]);
    }

    #[test]
    fn rows_fit_the_space_and_respect_the_cap() {
        assert_eq!(rows_that_fit(126.0, 8), 6);
        assert_eq!(rows_that_fit(126.0, 3), 3);
        assert_eq!(rows_that_fit(10.0, 8), 0);
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_tasks() {
        use crate::ui::painter::shot;
        let row = |i: u32, name: &str, cpu, mem: u64| AppRow {
            key: name.to_lowercase(),
            display: name.into(),
            exe_path: Some(name.into()),
            procs: vec![ProcId { pid: i, create_time: 0 }],
            cpu,
            mem: mem * MIB,
            protected: false,
            admin: false,
        };
        let apps = vec![row(1, "Browser", 6.2, 1240), row(2, "Photo editor", 3.8, 910), row(3, "Music", 0.9, 310), row(4, "Mail", 0.4, 220), row(5, "Notes", 0.1, 84)];
        let mut t = TaskPanel::new();
        for i in 0..60 {
            let w = |k: f32, base: f32, swing: f32| base + swing * ((i as f32 * k).sin() + (i as f32 * k * 2.3).sin());
            t.hist.cpu.push(w(0.31, 22.0, 8.0));
            t.hist.mem.push(w(0.05, 46.0, 1.5));
            t.hist.gpu.push(w(0.22, 18.0, 7.0));
            t.hist.disk.push(w(0.9, 3.0e6, 1.4e6));
            t.hist.net.push(w(0.6, 2.0e6, 0.9e6));
        }
        t.sample = Some(SystemSample { cpu: 23.0, mem_used: 7500 * MIB, mem_total: 16384 * MIB, gpu: Some(17.0), gpu_temp_c: Some(51), has_npu: false, npu: None, disk_bps: 3 * MIB, net_bps: 2 * MIB, apps });
        shot::tab(PanelId::TaskMgr, |p, area, hits| {
            for (name, glyph, c) in [
                ("Browser", '\u{E774}', Rgba(0x3B, 0x82, 0xF6, 0xFF)),
                ("Photo editor", '\u{E91B}', Rgba(0xA8, 0x55, 0xF7, 0xFF)),
                ("Music", '\u{E8D6}', Rgba(0xF9, 0x73, 0x55, 0xFF)),
                ("Mail", '\u{E715}', Rgba(0x0E, 0xA5, 0xA5, 0xFF)),
                ("Notes", '\u{E70B}', Rgba(0xEA, 0xB3, 0x08, 0xFF)),
            ] {
                t.icons.insert(name.into(), Some(shot::app_icon(p, 40, glyph, c)));
            }
            t.draw(p, area, hits);
        });
        // Same production task faces on representative production Light glass.
        // WARP bitmaps belong to the device that made the first image.
        t.icons.clear();
        t.sample.as_mut().unwrap().apps[0].cpu = 68.2;
        t.end = EndState::Confirm { key: "photo editor".into() };
        t.end_row=t.sample.as_ref().unwrap().apps.iter().find(|r|r.key=="photo editor").cloned();
        t.end_ticket=1;
        let cfg = crate::config::Config::default();
        let mut hits = Vec::new();
        shot::themed("taskmgr-light-semantics", 560, 260, &cfg.themes["light"], |p| {
            t.draw(p, RectF { x: 16.0, y: 20.0, w: 528.0, h: 220.0 }, &mut hits);
        });
        assert!(hits.iter().any(|h| matches!(h.action, Action::Task(TaskAction::ConfirmEnd(_)))));
    }
}
