//! The Tools tab: screenshots at the left, the file converter at the right.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;

use super::capture::{self, SHOWN};
use super::convert::{self, Kind, Outcome, To};
use super::documents::Engine;
use super::{News, choose, libre};
use crate::config::Rgba;
use crate::events::AppEvent;
use crate::i18n::{tr, trf};
use crate::layout::RectF;
use crate::log;
use crate::panels::{Ctx, Panel, PanelId};
use crate::popups::PopupKind;
use crate::render::image::upload_pbgra;
use crate::platform::shell::show_in_folder;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::tabs::arcade_notch as ace;
use crate::ui::painter::{Align, Painter, TextStyle};

const GAP: f32 = 8.0;
const PAD: f32 = 14.0;
const RADIUS: f32 = 16.0;
const SHOT_W: f32 = 244.0;
const HEAD: f32 = 20.0;
const BUTTON_H: f32 = 32.0;
const CHIP_H: f32 = 28.0;
const CHIP_PAD: f32 = 13.0;
const TILE_ALPHA: u8 = 0x12;
const BUTTON_ALPHA: u8 = 0x1C;
const CAUTION: Rgba = Rgba(0xF1, 0x9B, 0x8E, 0xFF);

const GLYPH_AREA: char = '\u{EF20}';
const GLYPH_SCREEN: char = '\u{E7F4}';
const GLYPH_FOLDER: char = '\u{E838}';
const GLYPH_FILES: char = '\u{E896}';
const GLYPH_CLOSE: char = '\u{E711}';
const GLYPH_DONE: char = crate::popups::DONE_GLYPH;
pub const GLYPH_SHOT: char = '\u{E722}';
pub const GLYPH_TROUBLE: char = '\u{E783}';

#[derive(Clone, Debug, PartialEq)]
pub enum ToolAction {
    /// A screenshot of an area or window, or of the whole screen.
    Area,
    Screen,
    OpenShot(usize),
    /// The folder the screenshots are in.
    Folder,
    /// Pick files to convert.
    Choose,
    Convert(To),
    /// Toggle full-width converter or move between the supported preset pages.
    Options(bool),
    OptionPage(usize),
    Cancel,
    /// Show what was made in its folder.
    Show,
    /// Put the files away.
    Clear,
    /// Where to get LibreOffice.
    GetLibre,
}

/// Where the converter is.
#[derive(Default)]
enum Work {
    #[default]
    Empty,
    Checking { job: u64, kind: Kind, files: Vec<String>, stop: Arc<AtomicBool> },
    Ready {
        kind: Kind,
        files: Vec<String>,
    },
    Running {
        job: u64,
        to: To,
        part: f32,
        kind: Kind,
        files: Vec<String>,
        stop: Arc<AtomicBool>,
    },
    /// At least one file was made.
    Done(Outcome),
}

#[derive(Default)]
pub struct ToolsPanel {
    shots: Vec<(PathBuf, ID2D1Bitmap1, (u32, u32))>,
    /// The screenshot key, as people write it.
    key: String,
    work: Work,
    /// What can convert the files there are, if they need one.
    engine: Option<Engine>,
    /// Only output formats validated for the current selection.
    choices: Vec<To>,
    advanced: bool,
    option_page: usize,
    /// Why the last try didn't work.
    trouble: Option<String>,
    jobs: u64,
    popups: Vec<PopupKind>,
}

fn faint(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

fn file_name(path: &str) -> String {
    Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// "holiday.png", or "4 pictures".
fn called(kind: Kind, files: &[String]) -> String {
    match (files, kind) {
        ([one], _) => file_name(one),
        (many, Kind::Picture) => trf("{} pictures", &[&many.len()]),
        (many, Kind::Sound) => trf("{} sound files", &[&many.len()]),
        (many, Kind::Video) => trf("{} videos", &[&many.len()]),
        (many, Kind::Document) => trf("{} documents", &[&many.len()]),
        (many, Kind::Pdf) => trf("{} PDFs", &[&many.len()]),
        (many, Kind::Sheet) => trf("{} spreadsheets", &[&many.len()]),
        (many, Kind::Slides) => trf("{} presentations", &[&many.len()]),
    }
}

/// "Saved as holiday.jpg", or "4 files saved".
fn made_text(made: &[String]) -> String {
    match made {
        [one] => trf("Saved as {}", &[&file_name(one)]),
        many => trf("{} files saved", &[&many.len()]),
    }
}

/// What to say below it: which weren't converted, if any.
fn rest_text(o: &Outcome) -> String {
    match o.failed.as_slice() {
        [] if o.stopped => tr("Stopped; the rest wasn't converted").into(),
        [] => tr("Next to the original, which is unchanged").into(),
        [one] => trf("Not converted: {}", &[&file_name(one)]),
        many => trf("Not converted: {} and {} more", &[&file_name(&many[0]), &(many.len() - 1)]),
    }
}

/// A result seal represents an entirely published batch only. 100% reported
/// progress alone, partial output and cancellation do not qualify.
fn complete_output(o: &Outcome) -> bool {
    !o.made.is_empty() && o.failed.is_empty() && !o.stopped
}

impl ToolsPanel {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) fn arcade_impact_fixture(mode: u8) -> Self {
        let mut panel = Self {
            work: Work::Running {
                job: 4, to: To::Mp3, part: 0.62, kind: Kind::Sound,
                files: vec!["fixture.wav".into()], stop: Arc::default(),
            },
            choices: vec![To::Mp3], advanced: true, ..Self::default()
        };
        if mode != 0 {
            let outcome = Outcome {
                made: if mode == 4 || mode == 5 { vec![] } else { vec!["fixture.mp3".into()] },
                failed: if mode == 2 || mode == 4 { vec!["fixture.wav".into()] } else { vec![] },
                stopped: mode == 3 || mode == 5,
                why: if mode == 4 { "Fixture conversion unavailable".into() } else { String::new() },
                ..Default::default()
            };
            panel.on_converted(4, &outcome);
        }
        panel
    }

    /// Takes new files in, unless it is busy.
    fn take_files(&mut self, files: &[String], tx: &crate::events::EventSender) {
        if matches!(self.work, Work::Running { .. } | Work::Checking { .. }) {
            self.trouble = Some(tr("Wait for this one first").into());
            return;
        }
        self.choices.clear();
        self.advanced=false;self.option_page=0;
        self.engine = None;
        self.work = Work::Empty;
        match convert::together(files) {
            Some((kind, files)) => {
                self.jobs += 1;
                self.trouble = None;
                let stop = convert::probe(self.jobs, files.clone(), kind, tx.clone());
                self.work = Work::Checking { job: self.jobs, kind, files, stop };
            }
            None => self.trouble = Some(if files.len() > 1 { tr("Choose files of the same type") } else { tr("That kind of file can't be converted") }.into()),
        }
    }

    fn on_inspected(&mut self, of: u64, capability: &convert::Capability) -> bool {
        if !matches!(&self.work, Work::Checking { job, .. } if *job == of) { return false; }
        let Work::Checking { kind, files, stop, .. } = std::mem::take(&mut self.work) else { return false };
        self.trouble = None;
        if stop.load(Ordering::Acquire) { return true; }
        self.engine = capability.engine;
        self.choices = capability.choices.clone();
        self.option_page=0;
        self.trouble = capability.why.clone();
        self.work = Work::Ready { kind, files };
        true
    }

    fn start(&mut self, to: To, tx: &crate::events::EventSender) {
        if !self.choices.contains(&to) { return; }
        let (kind, files) = match std::mem::take(&mut self.work) {
            Work::Ready { kind, files } => (kind, files),
            other => {
                self.work = other;
                return;
            }
        };
        self.jobs += 1;
        self.trouble = None;
        let stop = convert::start(self.jobs, files.clone(), kind, to, tx.clone());
        self.work = Work::Running { job: self.jobs, to, part: 0.0, kind, files, stop };
    }

    fn on_progress(&mut self, of: u64, now: f32) -> bool {
        match &mut self.work {
            Work::Running { job, part, .. } if *job == of => {
                *part = part.max(now.clamp(0.0, 1.0));
                true
            }
            _ => false,
        }
    }

    fn on_converted(&mut self, of: u64, o: &Outcome) -> bool {
        if !matches!(&self.work, Work::Running { job, .. } if *job == of) {
            return false;
        }
        let Work::Running { kind, files, .. } = std::mem::take(&mut self.work) else { return false };
        let note = |glyph, title: &str, detail| PopupKind::Note { glyph, title: title.into(), detail };
        self.trouble = None;
        if !o.made.is_empty() {
            // Only the entire batch succeeding deserves a success checkmark.
            let (glyph, title) = if !o.failed.is_empty() {
                (GLYPH_TROUBLE, tr("Not all converted"))
            } else if o.stopped {
                (GLYPH_FILES, tr("Not all converted"))
            } else {
                (GLYPH_DONE, tr("Converted"))
            };
            self.popups.push(note(glyph, title, made_text(&o.made)));
            self.work = Work::Done(o.clone());
            return true;
        }
        // Another format may still work. Stopped by hand: no words.
        self.work = Work::Ready { kind, files };
        if !o.stopped {
            self.popups.push(note(GLYPH_TROUBLE, tr("Not converted"), o.why.clone()));
            self.trouble = Some(o.why.clone());
        }
        true
    }

    fn draw_shots(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        head(p, r, tr("Screenshot"));
        let inner = r.inset(PAD);
        let st = TextStyle { size: 11.0, color: theme.subtext, align: Align::Right, ..TextStyle::default() };
        p.text(&self.key, RectF { h: HEAD, w: inner.w - 28.0, ..inner }, &st);
        corner(p, r, GLYPH_FOLDER, 13.0, ToolAction::Folder, hits);
        let y = inner.y + HEAD + 8.0;
        let w = (inner.w - GAP) / 2.0;
        button(p, RectF { x: inner.x, y, w, h: BUTTON_H }, Some(GLYPH_AREA), tr("Area"), ToolAction::Area, hits);
        button(p, RectF { x: inner.x + w + GAP, y, w, h: BUTTON_H }, Some(GLYPH_SCREEN), tr("Screen"), ToolAction::Screen, hits);
        let row = RectF { y: y + BUTTON_H + 10.0, h: inner.y + inner.h - y - BUTTON_H - 10.0, ..inner };
        if self.shots.is_empty() {
            let st = TextStyle { size: 12.0, align: Align::Center, ..st };
            p.text(tr("The last ones show here"), row, &st);
            return;
        }
        let tw = (row.w - GAP * (SHOWN as f32 - 1.0)) / SHOWN as f32;
        for (i, (_, bmp, size)) in self.shots.iter().enumerate() {
            let cell = RectF { x: row.x + i as f32 * (tw + GAP), w: tw, ..row };
            p.round_rect(cell, 8.0, faint(theme.text, TILE_ALPHA));
            p.image(bmp, fitted(*size, cell.inset(3.0)), 5.0);
            hits.push(HitRegion { rect: cell, action: Action::Tool(ToolAction::OpenShot(i)), drag: false });
        }
    }

    fn draw_convert(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        head(p, r, if self.advanced{tr("Advanced converter")}else{tr("Convert files")});
        let all = r.inset(PAD);
        let inner = RectF { y: all.y + HEAD + 8.0, h: all.h - HEAD - 8.0, ..all };
        let name = TextStyle { size: 13.0, weight: 600, color: theme.text, ..TextStyle::default() };
        let soft = TextStyle { size: 12.0, color: theme.subtext, ..TextStyle::default() };
        let trouble_style = TextStyle { color: if p.notch_arcade() && self.trouble.is_some() { CAUTION } else { theme.subtext }, ..soft.clone() };
        let line = |n: f32| RectF { y: inner.y + n, h: 18.0, ..inner };
        let foot = RectF { y: inner.y + inner.h - BUTTON_H, h: BUTTON_H, ..inner };
        let trouble = self.trouble.as_deref();
        match &self.work {
            Work::Empty => {
                p.icon(GLYPH_FILES, RectF { h: 30.0, ..inner }, 20.0, theme.subtext);
                let mid = TextStyle { align: Align::Center, ..soft };
                p.text(trouble.unwrap_or(tr("Drop pictures, videos or documents here")), line(34.0), &mid);
                let label = tr("Choose files");
                let w = fit(p, label, 124.0).min(foot.w);
                button(p, RectF { x: foot.x + (foot.w - w) / 2.0, w, ..foot }, None, label, ToolAction::Choose, hits);
            }
            Work::Checking { kind, files, stop, .. } => {
                p.text(&called(*kind, files), line(0.0), &name);
                let stopping=stop.load(Ordering::Acquire);
                p.text(if stopping { tr("Stopping...") } else { trouble.unwrap_or(tr("Checking file formats...")) }, line(20.0), &soft);
                if !stopping { let label = tr("Cancel");button(p, RectF { w: fit(p, label, 86.0).min(foot.w), ..foot }, None, label, ToolAction::Cancel, hits); }
            }
            Work::Ready { kind, files } => {
                corner(p, r, GLYPH_CLOSE, 11.0, ToolAction::Clear, hits);
                p.text(&called(*kind, files), line(0.0), &name);
                let missing = kind.is_document() && *kind != Kind::Pdf && self.engine.is_none() && self.choices.is_empty();
                let hint = match kind {
                    Kind::Pdf if files.len()>1 && self.choices.contains(&To::PdfMerge) => tr("Merge uses selected order"),
                    Kind::Pdf if self.engine == Some(Engine::Office) => tr("PDF to Word may change layout"),
                    _ if missing => tr("Needs Office or LibreOffice (free)"),
                    _ if self.choices.is_empty() => tr("No compatible output format"),
                    Kind::Picture if files.len() > 1 => tr("Make them… (one PDF for all)"),
                    _ => tr("Make it…"),
                };
                p.text(trouble.unwrap_or(hint), line(20.0), &trouble_style);
                // A full-width, paged grid makes every verified option reachable
                // at the minimum 520-DIP Notch, without covering the footer.
                // Quick mode keeps one-click access to the four common outputs.
                let columns=if self.advanced{3}else{2};
                let y=inner.y+46.0;
                let rows=(((foot.y-y+6.0)/(CHIP_H+6.0)).floor().max(1.0)as usize).min(if self.advanced{3}else{2});
                let page_size=rows*columns;
                let mut quick:Vec<To>=self.choices.iter().copied().filter(|t|!t.advanced()).take(page_size).collect();
                if quick.is_empty(){quick=self.choices.iter().copied().take(page_size).collect()}
                let list=if self.advanced{&self.choices[..]}else{&quick[..]};
                let pages=list.len().max(1).div_ceil(page_size);
                let page=self.option_page.min(pages-1);
                let cw=(inner.w-6.0*((columns-1)as f32))/columns as f32;
                for (index,to) in list.iter().skip(page*page_size).take(page_size).copied().enumerate(){
                    let rect=RectF{x:inner.x+(index%columns)as f32*(cw+6.0),y:y+(index/columns)as f32*(CHIP_H+6.0),w:cw,h:CHIP_H};
                    button(p,rect,None,to.label(),ToolAction::Convert(to),hits);
                }
                if missing {
                    button(p,foot,None,tr("Get LibreOffice"),ToolAction::GetLibre,hits);
                }else if self.advanced{
                    let w=fit(p,tr("Back"),76.0).min(foot.w*0.4);
                    button(p,RectF{w,..foot},None,tr("Back"),ToolAction::Options(false),hits);
                    if pages>1{
                        let nav=36.0;
                        let right=foot.x+foot.w;
                        if page+1<pages{button(p,RectF{x:right-nav,w:nav,..foot},None,"›",ToolAction::OptionPage(page+1),hits);}
                        if page>0{button(p,RectF{x:right-2.0*nav-50.0-6.0,w:nav,..foot},None,"‹",ToolAction::OptionPage(page-1),hits);}
                        let pos=format!("{}/{}",page+1,pages);
                        p.text(&pos,RectF{x:right-nav-52.0,w:48.0,..foot},&TextStyle{align:Align::Center,..soft.clone()});
                    }
                }else if self.choices.len()>quick.len(){
                    button(p,foot,None,tr("More options"),ToolAction::Options(true),hits);
                }
            }
            Work::Running { to, part, kind, files, stop, .. } => {
                p.text(&called(*kind, files), line(0.0), &name);
                let how_far = trf("To {}  ·  {}%", &[&to.label(), &((part * 100.0) as u32)]);
                let stopping=stop.load(Ordering::Acquire);
                p.text(if stopping { tr("Stopping...") } else { trouble.unwrap_or(&how_far) }, line(20.0), &soft);
                let rail = RectF { y: inner.y + 50.0, h: 6.0, ..inner };
                if p.notch_arcade() {
                    // Still the real reported progress, never an optimistic
                    // completion mark. A stopping request stays neutral.
                    p.round_rect(rail, 3.0, ace::INDIGO);
                    if *part > 0.0 {
                        p.round_rect(RectF { w: rail.w * part.clamp(0.0, 1.0), ..rail }, 3.0, if stopping { theme.subtext } else { theme.accent });
                    }
                    p.round_rect_stroke(rail.inset(0.5), 2.5, 1.0, ace::EDGE);
                } else {
                    p.progress(rail, *part, theme.accent);
                }
                if !stopping { let label = tr("Cancel");button(p, RectF { w: fit(p, label, 86.0).min(foot.w), ..foot }, None, label, ToolAction::Cancel, hits); }
            }
            Work::Done(o) => {
                corner(p, r, GLYPH_CLOSE, 11.0, ToolAction::Clear, hits);
                p.text(&made_text(&o.made), line(0.0), &name);
                let complete = complete_output(o);
                let outcome_style = TextStyle { color: if p.notch_arcade() && !complete && !o.failed.is_empty() { CAUTION } else { theme.subtext }, ..soft.clone() };
                p.text(trouble.unwrap_or(&rest_text(o)), line(20.0), &outcome_style);
                // Spare body space may hold a small receipt. Never change the
                // file/status text or remove real output actions to make room.
                let y = inner.y + 42.0;
                let h = (foot.y - y - 4.0).min(24.0);
                if p.notch_arcade() && inner.w >= 140.0 && h >= 19.0 {
                    let label = if complete { tr("Converted") } else { tr("Not all converted") };
                    let (face, edge, mark, ink) = if complete {
                        (ace::CHERRY, ace::GOLD, GLYPH_DONE, theme.text)
                    } else if !o.failed.is_empty() {
                        (ace::SURFACE, CAUTION, GLYPH_TROUBLE, CAUTION)
                    } else {
                        (ace::SURFACE, ace::EDGE, GLYPH_FILES, theme.subtext)
                    };
                    let style = TextStyle { size: 11.5, weight: 600, color: ink, ..TextStyle::default() };
                    let width = (p.text_width(label, &style).ceil() + 29.0).min(inner.w).max(30.0);
                    let stamp = RectF { y, h, w: width, ..inner };
                    ace::stock(p, stamp, 5.0, face, edge);
                    p.icon(mark, RectF { w: 23.0, ..stamp }, 12.0, ink);
                    p.text(label, RectF { x: stamp.x + 23.0, w: stamp.w - 27.0, ..stamp }, &style);
                }
                let w = (foot.w - GAP) / 2.0;
                button(p, RectF { w, ..foot }, Some(GLYPH_FOLDER), tr("Show it"), ToolAction::Show, hits);
                button(p, RectF { x: foot.x + w + GAP, w, ..foot }, None, tr("More files"), ToolAction::Choose, hits);
            }
        }
    }
}

/// A picture in the middle of `r`, whole.
pub fn fitted(px: (u32, u32), r: RectF) -> RectF {
    let (w, h) = (px.0.max(1) as f32, px.1.max(1) as f32);
    let k = (r.w / w).min(r.h / h);
    RectF { x: r.x + (r.w - w * k) / 2.0, y: r.y + (r.h - h * k) / 2.0, w: w * k, h: h * k }
}

/// A button's width for `label`: at least `least`, wider for longer words.
fn fit(p: &Painter, label: &str, least: f32) -> f32 {
    let st = TextStyle { size: 12.5, weight: 600, ..TextStyle::default() };
    (p.text_width(label, &st).ceil() + 2.0 * CHIP_PAD + 8.0).max(least)
}

fn head(p: &mut Painter, r: RectF, title: &str) {
    let theme = p.theme.clone();
    if p.notch_arcade() { ace::stock(p, r, RADIUS, ace::SURFACE, ace::EDGE); }
    else { p.round_rect(r, RADIUS, faint(theme.text, TILE_ALPHA)); }
    let st = TextStyle { size: 12.5, weight: 600, color: theme.text, ..TextStyle::default() };
    let inner = r.inset(PAD);
    p.text(title, RectF { w: inner.w - 26.0, h: HEAD, ..inner }, &st);
}

/// A small button in a tile's top right corner.
fn corner(p: &mut Painter, r: RectF, glyph: char, size: f32, a: ToolAction, hits: &mut Vec<HitRegion>) {
    let b = RectF { x: r.x + r.w - PAD - 22.0, y: r.y + PAD - 3.0, w: 26.0, h: 26.0 };
    let color = p.theme.subtext;
    p.icon(glyph, b, size, color);
    hits.push(HitRegion { rect: b, action: Action::Tool(a), drag: false });
}

fn button(p: &mut Painter, r: RectF, glyph: Option<char>, label: &str, a: ToolAction, hits: &mut Vec<HitRegion>) {
    let theme = p.theme.clone();
    if p.notch_arcade() { ace::stock(p, r, r.h / 2.0, ace::SELECTED, ace::EDGE); }
    else { p.round_rect(r, r.h / 2.0, faint(theme.text, BUTTON_ALPHA)); }
    let st = TextStyle { size: 12.5, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
    match glyph {
        Some(g) => {
            let w = p.text_width(label, &st).ceil() + 1.0;
            let x = r.x + (r.w - w - 22.0) / 2.0;
            p.icon(g, RectF { x, w: 16.0, ..r }, 14.0, theme.text);
            p.text(label, RectF { x: x + 22.0, w, ..r }, &st);
        }
        None => {
            let mut fit=st;
            while fit.size>10.5&&p.text_width(label,&fit)>r.w-8.0{fit.size-=0.5;}
            if p.text_width(label,&fit)>r.w-8.0{fit.ellipsis=false;}
            p.text(label,r.inset(3.0),&fit);
        }
    }
    hits.push(HitRegion { rect: r, action: Action::Tool(a), drag: false });
}

impl Panel for ToolsPanel {
    fn working(&self) -> bool { matches!(self.work, Work::Checking { .. } | Work::Running { .. }) }

    fn id(&self) -> PanelId {
        PanelId::Tools
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        let key = ctx.cfg.screenshots.key;
        self.key = if key == Default::default() { String::new() } else { key.to_string() };
        capture::look(ctx.tx.clone());
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.trouble = None;
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        if self.advanced && !matches!(self.work,Work::Empty){self.draw_convert(p,area,hits)}
        else {self.draw_shots(p,RectF{w:SHOT_W,..area},hits);self.draw_convert(p,RectF{x:area.x+SHOT_W+GAP,w:area.w-SHOT_W-GAP,..area},hits);}
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Tool(a) = a else { return false };
        match a {
            ToolAction::Area => ctx.tx.send(AppEvent::Screenshot { whole: false }),
            ToolAction::Screen => ctx.tx.send(AppEvent::Screenshot { whole: true }),
            ToolAction::OpenShot(i) => {
                if let Some((file, ..)) = self.shots.get(*i) {
                    crate::platform::shell::open_target(&file.to_string_lossy());
                }
            }
            ToolAction::Folder => {
                let dir = capture::folder();
                // Before the first screenshot there is none yet.
                if let Err(e) = std::fs::create_dir_all(&dir) {
                    log::debug(&format!("screenshots folder: {e}"));
                }
                crate::platform::shell::open_target(&dir.to_string_lossy());
            }
            ToolAction::Choose => choose::choose(ctx.tx.clone()),
            ToolAction::Convert(to) => self.start(*to, &ctx.tx),
            ToolAction::Options(advanced)=>{if matches!(self.work,Work::Ready{..}){self.advanced=*advanced;self.option_page=0;}},
            ToolAction::OptionPage(page)=>{if self.advanced&&matches!(self.work,Work::Ready{..}){self.option_page=(*page).min(self.choices.len().saturating_sub(1));}},
            ToolAction::Cancel => {
                match &self.work {
                    Work::Running { stop, .. } | Work::Checking { stop, .. } => stop.store(true, Ordering::Release),
                    _ => {}
                }
            }
            ToolAction::Show => {
                if let Work::Done(o) = &self.work {
                    if let Some(f) = o.made.first() {
                        show_in_folder(f);
                    }
                }
            }
            ToolAction::GetLibre => crate::platform::shell::open_target(libre::SITE),
            ToolAction::Clear => {
                if !matches!(self.work, Work::Running { .. } | Work::Checking { .. }) {
                    self.work = Work::Empty;
                    self.advanced=false;self.option_page=0;
                    self.choices.clear();
                    self.trouble = None;
                }
            }
        }
        true
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        let AppEvent::Tool(news) = e else { return false };
        match news {
            News::DragIn => false,
            News::Files(files) => {
                self.take_files(files, &ctx.tx);
                true
            }
            News::Shot(s) => {
                if s.is_ok() {
                    capture::look(ctx.tx.clone());
                }
                false
            }
            News::Shots(list) => {
                let load = |t: &capture::Thumb| upload_pbgra(ctx.dev, t.size.0, t.size.1, &t.px).ok().map(|b| (t.file.clone(), b, t.size));
                self.shots = list.iter().filter_map(load).collect();
                true
            }
            News::Inspected { job, capability } => self.on_inspected(*job, capability),
            News::Progress { job, part } => self.on_progress(*job, *part),
            News::Converted { job, outcome } => self.on_converted(*job, outcome),
        }
    }

    fn take_popups(&mut self) -> Vec<PopupKind> {
        std::mem::take(&mut self.popups)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn running() -> ToolsPanel {
        let work = Work::Running { job: 4, to: To::Mp3, part: 0.0, kind: Kind::Sound, files: s(&["D:\\a.wav"]), stop: Arc::default() };
        ToolsPanel { work, ..ToolsPanel::new() }
    }

    #[test]
    fn files_are_taken_in_only_when_they_can_be_converted() {
        let mut t = ToolsPanel::new();
        let (tx, _rx) = crate::events::EventSender::new(windows::Win32::Foundation::HWND::default());
        t.take_files(&s(&["D:\\a.zip"]), &tx);
        assert!(matches!(t.work, Work::Empty) && t.trouble.is_some());
        t.take_files(&s(&["D:\\a.png", "D:\\b.mp3"]), &tx);
        assert!(matches!(t.work, Work::Empty) && t.trouble.is_some());
        t.jobs=1;
        t.work=Work::Checking { job: 1, kind: Kind::Picture, files:s(&["D:\\a.png","D:\\b.png"]), stop:Arc::default() };
        assert!(matches!(&t.work, Work::Checking { kind: Kind::Picture, files, .. } if files.len() == 2) && t.choices.is_empty());
        let checked = convert::Capability { choices: vec![To::Jpg], ..Default::default() };
        assert!(!t.on_inspected(0, &checked));
        assert!(t.on_inspected(1, &checked));
        assert!(matches!(t.work, Work::Ready { .. }) && t.choices == vec![To::Jpg]);
        // A running job isn't lost to a new drop.
        let mut t = running();
        t.take_files(&s(&["D:\\b.png"]), &tx);
        assert!(matches!(t.work, Work::Running { .. }));
    }

    #[test]
    fn real_selection_probe_and_start_publish_only_valid_output() {
        let dir=std::env::temp_dir().join(format!("np-tools-panel-{}",std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let file=dir.join("text.txt");std::fs::write(&file,"First line\nCafé, 世界").unwrap();
        let (tx,rx)=crate::events::EventSender::new(windows::Win32::Foundation::HWND::default());
        let mut t=ToolsPanel::new();let files=vec![file.to_string_lossy().into_owned()];
        t.take_files(&files,&tx);t.start(To::Rtf,&tx);
        assert!(matches!(t.work,Work::Checking{..}));
        let AppEvent::Tool(News::Inspected{job,capability})=rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap() else {panic!("expected inspection")};
        assert!(t.on_inspected(job,&capability) && t.choices.contains(&To::Rtf));
        t.start(To::Mp3,&tx);assert!(matches!(t.work,Work::Ready{..}));
        t.start(To::Rtf,&tx);assert!(matches!(t.work,Work::Running{..}));
        loop {match rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap(){
            AppEvent::Tool(News::Progress{job,part})=>{t.on_progress(job,part);},
            AppEvent::Tool(News::Converted{job,outcome})=>{assert!(t.on_converted(job,&outcome));break;},
            _=>panic!("unexpected event"),
        }}
        let Work::Done(o)=&t.work else {panic!("conversion not successful")};
        assert!(o.failed.is_empty() && o.made.len()==1 && std::fs::read(&o.made[0]).unwrap().starts_with(b"{\\rtf1"));
        assert_eq!(std::fs::read_to_string(file).unwrap(),"First line\nCafé, 世界");
        let _=std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_finished_job_shows_its_file_and_an_old_one_changes_nothing() {
        let mut t = running();
        assert!(t.working());
        assert!(!t.on_progress(3, 0.9) && t.on_progress(4, 0.5));
        assert!(!t.on_converted(3, &Outcome { made: s(&["D:\\x.mp3"]), ..Default::default() }));
        assert!(t.on_converted(4, &Outcome { made: s(&["D:\\a.mp3"]), ..Default::default() }));
        assert!(!t.working());
        assert!(matches!(&t.work, Work::Done(o) if made_text(&o.made) == "Saved as a.mp3"));
        assert_eq!(t.popups.len(), 1);
    }

    #[test]
    fn batch_feedback_celebrates_only_verified_complete_success() {
        for (stopped, failed, expected, label) in [
            (false, false, GLYPH_DONE, "Converted"),
            (true, false, GLYPH_FILES, "Not all converted"),
            (false, true, GLYPH_TROUBLE, "Not all converted"),
            (true, true, GLYPH_TROUBLE, "Not all converted"),
        ] {
            let mut t = running();
            let outcome = Outcome { made: s(&["saved.mp3"]), failed: if failed { s(&["unconverted.wav"]) } else { vec![] }, stopped, ..Default::default() };
            assert!(t.on_converted(4, &outcome));
            assert!(matches!(&t.popups[..], [PopupKind::Note { glyph, title, detail }]
                if *glyph == expected && title == label && detail == "Saved as saved.mp3"));
            assert_eq!(t.popups[0].celebrates(), !(stopped || failed));
            assert_eq!(complete_output(&outcome), !(stopped || failed));
        }
    }

    #[test]
    fn after_a_failure_the_files_are_still_there() {
        let mut t = running();
        t.on_converted(4, &Outcome { failed: s(&["D:\\a.wav"]), why: "no support".into(), ..Default::default() });
        assert!(matches!(t.work, Work::Ready { .. }) && t.trouble.as_deref() == Some("no support"));
        assert!(!complete_output(&Outcome::default()));
        // Stopped by hand: nothing to say.
        let mut t = running();
        t.on_converted(4, &Outcome { stopped: true, ..Default::default() });
        assert!(matches!(t.work, Work::Ready { .. }) && t.trouble.is_none() && t.popups.is_empty());
    }

    #[test]
    fn several_files_are_counted() {
        assert_eq!(called(Kind::Picture, &s(&["D:\\a.png"])), "a.png");
        assert_eq!(called(Kind::Video, &s(&["a.mp4", "b.mp4"])), "2 videos");
        assert_eq!(made_text(&s(&["a", "b", "c"])), "3 files saved");
        let o = |failed: &[&str], stopped| rest_text(&Outcome { made: s(&["a"]), failed: s(failed), stopped, ..Default::default() });
        assert_eq!(o(&["D:\\x.png", "D:\\y.png"], false), "Not converted: x.png and 1 more");
        assert!(o(&[], true).starts_with("Stopped"));
    }

    #[test]
    #[ignore = "render advanced converter states with WARP; no user files"]
    fn picture_advanced_converter_options() {
        use crate::ui::painter::shot;
        for (kind,file,label) in [(Kind::Picture,"sample.png","picture"),(Kind::Video,"movie.mp4","video"),(Kind::Pdf,"one.pdf","pdf")] {
            let files=if kind==Kind::Pdf{s(&[file,"two.pdf"])}else{s(&[file])};
            let choices=convert::offers(kind,&files,None);
            let mut t=ToolsPanel{work:Work::Ready{kind,files},choices,advanced:true,..ToolsPanel::new()};
            let mut found=Vec::<To>::new();
            for mode in [false,true] {t.advanced=mode;for page in 0..3 {
                t.option_page=page;
                // Normal Tab render and real hit rectangles, at the default size.
                shot::tab_as(&format!("tools-{mode}-{label}-{page}"),PanelId::Tools,|p,area,hits|{
                    t.draw(p,area,hits);
                    let buttons:Vec<_>=hits.iter().filter(|h|matches!(h.action,Action::Tool(_))).collect();
                    for (i,h) in buttons.iter().enumerate(){
                        assert!(h.rect.x>=area.x&&h.rect.y>=area.y&&h.rect.x+h.rect.w<=area.x+area.w+0.5&&h.rect.y+h.rect.h<=area.y+area.h+0.5,"{label} {page}: {:?}",h);
                        for other in buttons.iter().skip(i+1){let a=h.rect;let b=other.rect;assert!(a.x+a.w<=b.x+0.1||b.x+b.w<=a.x+0.1||a.y+a.h<=b.y+0.1||b.y+b.h<=a.y+0.1,"overlap {:?} {:?}",h,other)}
                        if let Action::Tool(ToolAction::Convert(to))=&h.action{if !found.contains(to){found.push(*to)}}
                    }
                });
            }}
            assert!(t.choices.iter().all(|x|found.contains(x)),"{label}: {found:?} vs {:?}",t.choices);
        }
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_tools() {
        let mut t = ToolsPanel { key: "Ctrl+Print Screen".into(), engine: Some(Engine::Office), ..ToolsPanel::new() };
        let files = s(&["D:\\Trip\\Holiday plan.docx"]);
        t.choices = convert::offers(Kind::Document, &files, t.engine);
        t.work = Work::Ready { kind: Kind::Document, files };
        use crate::ui::painter::shot;
        shot::tab(PanelId::Tools, |p, area, hits| {
            t.shots = (1..3).map(|i| (PathBuf::from(format!("{i}.png")), shot::landscape(p, 320, 180, i), (1920, 1080))).collect();
            t.draw(p, area, hits);
        });
    }
}
