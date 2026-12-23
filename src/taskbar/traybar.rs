//! Tray icons on the dock: the ones the person keeps there, the "^"
//! flyout with the rest, clicks passed to their apps, and the tips that
//! name what the pointer rests on.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use windows::Win32::Foundation::{LPARAM, POINT, RECT};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP};

use super::bar::{BarHit, TRAY_ICON, centred};
use super::buttons::OpenFlyout;
use super::flyout::{self, Flyout, FlyoutKind};
use super::tray::click::{TrayClick, post_click};
use super::tray::host::Icon;
use super::tray::parse::TrayId;
use super::tray::settings::{self, IconSetting};
use super::tray::{is_mic_sign, sign_page, split_icons};
use super::{Host, NOTES, clock, netwatch};
use crate::layout::RectI;
use crate::log;
use crate::render::image::icon_bitmap;
use crate::i18n::tr;

/// Cache a good conversion for the lifetime of its handle, but retry transient
/// conversion failures. Existing dock/overflow redraws drive retries, not a new timer.
enum TrayPicture<T> {
    Ready(T),
    RetryAt(u64),
}
impl<T: Clone> TrayPicture<T> {
    fn get(&mut self, now: u64, load: impl FnOnce() -> Option<T>) -> Option<T> {
        match self {
            Self::Ready(b) => return Some(b.clone()),
            Self::RetryAt(at) if now < *at => return None,
            _ => {}
        }
        let picture = load();
        *self = match &picture {
            Some(b) => Self::Ready(b.clone()),
            None => Self::RetryAt(now.saturating_add(5000)),
        };
        picture
    }
}

pub(super) fn paint_cell(p: &mut crate::ui::painter::Painter, cell: crate::layout::RectF, bmp: Option<&ID2D1Bitmap1>, ink: crate::config::Rgba) {
    let bounds = centred(cell, TRAY_ICON);
    if let Some(b) = bmp {
        p.crisp_image(b, bounds);
    } else {
        // Keep the hit target discoverable until its owner provides artwork.
        p.icon('\u{ECAA}', bounds, TRAY_ICON * 0.85, ink);
    }
}

/// What the dock knows of the tray between redraws.
#[derive(Default)]
pub(super) struct TrayView {
    /// On the dock, and under "^", in the order apps added them.
    pub shown: Vec<Icon>,
    pub more: Vec<Icon>,
    /// An app is using the microphone: what Windows says about it.
    pub mic_use: Option<String>,
    /// Windows' choices, as the tray thread last read them.
    settings: Arc<Vec<IconSetting>>,
    ids: Vec<TrayId>,
    /// Whether each icon is on the dock by those choices, worked out once:
    /// Windows keeps a long list, and apps change their icons often.
    promoted: HashMap<TrayId, bool>,
    /// Pictures by stable tray entry, HICON and requested size.
    bitmaps: HashMap<(TrayId, isize, i32), TrayPicture<ID2D1Bitmap1>>,
    /// The left button's next release ends a double click already sent.
    swallow_up: bool,
}

impl TrayView {
    /// A separate new press can never be the release of an earlier double
    /// click canceled by leaving the dock or by closing its overflow.
    pub(super) fn new_primary_press(&mut self) { self.swallow_up = false; }

    /// What the dock draws of the tray: which icons, with which pictures,
    /// and whether "^" has any. A new tooltip alone changes nothing here.
    pub fn look(&self) -> (Vec<(TrayId, isize)>, bool) {
        let shown = self.shown.iter().map(|i| (i.id, i.icon.as_ref().map_or(0, |p| p.handle().0 as isize))).collect();
        (shown, self.more.is_empty())
    }
}

fn guid_of(id: TrayId) -> Option<u128> {
    match id {
        TrayId::Guid(g) => Some(g),
        TrayId::Window(..) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_tray_failure_recovers_same_handle_and_size_without_hot_loop() {
        let mut picture = TrayPicture::RetryAt(0);
        assert_eq!(picture.get(100, || None::<u8>), None);
        assert_eq!(picture.get(101, || panic!("retry too soon")), None);
        assert_eq!(picture.get(5100, || Some(7)), Some(7));
        assert_eq!(picture.get(6000, || panic!("good bitmap must be cached")), Some(7));
    }

    #[test]
    fn closed_overflow_uses_the_chevron_and_preserves_open_icon_cells() {
        let anchor = RectI { left: 10, top: 20, right: 30, bottom: 40 };
        let cell = RectI { left: 50, top: 60, right: 70, bottom: 80 };
        let (open, closed, unknown) = (TrayId::Window(1, 1), TrayId::Guid(2), TrayId::Window(3, 1));
        let mut rects = vec![(open, cell)];
        add_overflow_anchors(&mut rects, [open, closed], None);
        assert_eq!(rects, [(open, cell)]);
        add_overflow_anchors(&mut rects, [open, closed], Some(anchor));
        assert_eq!(rects, [(open, cell), (closed, anchor)]);
        assert!(!rects.iter().any(|(id, _)| *id == unknown));
    }
}

fn overflow_anchor(left: i32, top: i32, scale: f32, cell: crate::layout::RectF) -> RectI {
    let px = |v: f32| (v * scale).round() as i32;
    RectI { left: left + px(cell.x), top: top + px(cell.y), right: left + px(cell.x+cell.w), bottom: top + px(cell.y+cell.h) }
}

#[cfg(test)]
#[test]
fn overflow_tip_and_shell_anchor_share_the_cell_on_a_scaled_negative_origin_screen() {
    let cell = crate::layout::RectF { x: 3.0, y: 4.0, w: 11.0, h: 8.0 };
    let r = overflow_anchor(-100, -50, 1.25, cell);
    assert_eq!(r, RectI { left: -96, top: -45, right: -82, bottom: -35 });
    assert!(r.contains(-96,-45)); assert!(!r.contains(-82,-35));
}

fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

fn point(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

fn add_overflow_anchors(rects: &mut Vec<(TrayId, RectI)>, ids: impl IntoIterator<Item = TrayId>, chevron: Option<RectI>) {
    let Some(anchor) = chevron else { return };
    for id in ids {
        if !rects.iter().any(|(shown, _)| *shown == id) {
            rects.push((id, anchor));
        }
    }
}

impl Host {
    /// Windows' choice of icons may have changed (the person was just in
    /// Settings): read it again. The dock redraws through `TrayChanged` if
    /// it changed.
    pub(super) fn recheck_tray_settings(&mut self) {
        if let Some(t) = &self.tray {
            t.reread_settings();
        }
    }

    /// Drops the icons of apps that are gone, and shows the rest.
    pub(super) fn sweep_tray(&mut self) {
        if self.tray.as_ref().is_some_and(|t| t.remove_dead()) {
            self.on_tray_changed();
        }
    }

    /// Reads the icons again from the receiver.
    pub(super) fn refresh_tray(&mut self) {
        let Some(t) = &self.tray else {
            self.tray_view = TrayView::default();
            return;
        };
        let all = t.snapshot();
        let read = t.settings();
        let view = &mut self.tray_view;
        let ids: Vec<TrayId> = all.iter().map(|i| i.id).collect();
        if ids != view.ids || !Arc::ptr_eq(&read, &view.settings) {
            view.settings = read;
            view.ids = ids;
            view.promoted.clear();
        }
        let (s, promoted) = (&view.settings, &mut view.promoted);
        let (shown, more) = split_icons(&all, |i| *promoted.entry(i.id).or_insert_with(|| settings::is_promoted(s, guid_of(i.id), i.uid, &i.exe)));
        view.mic_use = shown.iter().find(|i| is_mic_sign(i.id)).map(|i| i.tip.clone());
        view.shown = shown;
        view.more = more;
        if self.mic_button().is_some() {
            // Its own button says it.
            self.tray_view.shown.retain(|i| !is_mic_sign(i.id));
        }
        let view = &mut self.tray_view;
        // Pictures of icons that changed or went are forgotten.
        let live: HashSet<(TrayId, isize)> = all.iter().filter_map(|i| Some((i.id, i.icon.as_ref()?.handle().0 as isize))).collect();
        view.bitmaps.retain(|(id, h, _), _| live.contains(&(*id, *h)));
    }

    fn tray_bitmap(&mut self, icon: &Icon, scale: f32) -> Option<ID2D1Bitmap1> {
        let h = icon.icon.as_ref()?.handle();
        let px = crate::platform::shell::icons::native_icon_px(TRAY_ICON, scale);
        let key = (icon.id, h.0 as isize, px);
        let dev = &self.dev;
        self.tray_view.bitmaps.entry(key).or_insert(TrayPicture::RetryAt(0)).get(super::buttons::now_ms(), || {
            icon_bitmap(dev, h, px.max(1) as u32).map_err(|e| log::debug(&format!("tray icon picture failed: {e}"))).ok()
        })
    }

    /// The dock that carries the tray: the primary monitor's (as Windows').
    pub(super) fn tray_bar(&self) -> Option<usize> {
        self.bars.iter().position(|b| b.monitor.primary).or((!self.bars.is_empty()).then_some(0))
    }

    /// What dock `i` shows of the tray: its icons' pictures, and the "^"
    /// button (whether its flyout is open) when some are kept off it.
    pub(super) fn tray_scene(&mut self, i: usize) -> (Vec<Option<ID2D1Bitmap1>>, Option<bool>) {
        if self.tray_bar() != Some(i) {
            return (Vec::new(), None);
        }
        // The dock's own scale, so its tray icons grow and shrink with it.
        let scale = self.bars[i].scale();
        let shown = self.tray_view.shown.clone();
        let cells = shown.iter().map(|ic| self.tray_bitmap(ic, scale)).collect();
        let open = self.flyout.as_ref().is_some_and(|f| f.flyout.kind == FlyoutKind::TrayOverflow);
        (cells, (!self.tray_view.more.is_empty()).then_some(open))
    }

    /// Gives apps the icon's cell, or the chevron when its overflow is closed.
    pub(super) fn publish_tray_rects(&self) {
        let Some(t) = &self.tray else { return };
        let mut rects = Vec::new();
        if let Some(i) = self.tray_bar() {
            for (k, ic) in self.tray_view.shown.iter().enumerate() {
                rects.extend(self.bars[i].part_on_screen(BarHit::Tray(k)).map(|r| (ic.id, r)));
            }
        }
        if let Some(f) = self.flyout.as_ref().filter(|f| f.flyout.kind == FlyoutKind::TrayOverflow) {
            let mut win = RECT::default();
            if unsafe { GetWindowRect(f.flyout.hwnd, &mut win) }.is_ok() {
                for (c, ic) in flyout::overflow_cells(f.tray.len()).into_iter().zip(&f.tray) {
                    rects.push((ic.id, overflow_anchor(win.left, win.top, f.flyout.scale(), c)));
                }
            }
        }
        let chevron = self.tray_bar().and_then(|i| self.bars[i].part_on_screen(BarHit::Chevron));
        add_overflow_anchors(&mut rects, self.tray_view.more.iter().map(|ic| ic.id), chevron);
        t.set_rects(rects);
    }

    /// A click on the dock's tray icon `k`.
    pub(super) fn click_tray(&mut self, k: usize, msg: u32) {
        if let Some(icon) = self.tray_view.shown.get(k).cloned() {
            self.tray_click(&icon, msg);
        }
    }

    /// Passes a button message on an icon to its app as Windows does.
    fn tray_click(&mut self, icon: &Icon, msg: u32) {
        let click = match msg {
            WM_LBUTTONDBLCLK => {
                self.tray_view.swallow_up = true;
                TrayClick::Double
            }
            WM_LBUTTONUP if std::mem::take(&mut self.tray_view.swallow_up) => return,
            WM_LBUTTONUP => TrayClick::Left,
            WM_RBUTTONUP => TrayClick::Right,
            _ => return,
        };
        self.tip.hide();
        if let Some(page) = sign_page(icon.id) {
            if click != TrayClick::Double {
                crate::controls::system::open(page);
            }
            return;
        }
        let silent = self.tray.as_ref().is_some_and(|t| t.is_silent(icon.id));
        if !post_click(icon, click, cursor()) {
            // Its app is gone without saying so.
            if let Some(t) = &self.tray {
                t.remove_window(icon.hwnd);
            }
            self.on_tray_changed();
        } else if silent {
            self.click_silent(icon, click);
        }
    }

    /// A click whose app hasn't said where clicks go: it is asked once more,
    /// and meanwhile its program can be opened.
    fn click_silent(&mut self, icon: &Icon, click: TrayClick) {
        if let Some(t) = &self.tray {
            t.ask_silent();
        }
        let Some(i) = self.tray_bar() else { return };
        if click == TrayClick::Right {
            let on_dock = self.tray_view.shown.iter().position(|s| s.id == icon.id);
            let anchor = self.bars[i].part_on_screen(on_dock.map_or(BarHit::Chevron, BarHit::Tray));
            self.silent_menu(i, icon, anchor);
        } else if click == TrayClick::Left {
            crate::controls::system::open(&icon.exe);
        }
    }

    /// "^": opens the flyout with the icons kept off the dock, or closes it.
    pub(super) fn toggle_overflow(&mut self, i: usize) {
        let kind = FlyoutKind::TrayOverflow;
        if self.flyout.as_ref().is_some_and(|f| f.flyout.kind == kind) {
            self.close_flyout();
            self.redraw(i);
            return;
        }
        self.sweep_tray();
        let last = self.last_close.as_ref().map(|(k, t)| (k, *t));
        if !flyout::should_reopen(last, &kind, super::buttons::now_ms()) || self.tray_view.more.is_empty() {
            return;
        }
        let Some(anchor) = self.bars[i].part_on_screen(BarHit::Chevron) else { return };
        self.tip.hide();
        let icons = self.tray_view.more.clone();
        let size = flyout::overflow_size(icons.len());
        match Flyout::open(&self.dev, &self.theme, kind, anchor, &self.bars[i].monitor, self.side, size) {
            Ok(f) => {
                let open = OpenFlyout::tray(f, i, anchor, icons);
                self.draw_overflow(&open);
                open.flyout.show();
                self.replace_flyout(open);
                self.redraw(i);
            }
            Err(e) => log::debug(&format!("taskbar tray flyout failed: {e}")),
        }
    }

    fn draw_overflow(&mut self, f: &OpenFlyout) {
        let scale = f.flyout.scale();
        let pictures: Vec<Option<ID2D1Bitmap1>> = f.tray.iter().map(|ic| self.tray_bitmap(ic, scale)).collect();
        let cells = flyout::overflow_cells(f.tray.len());
        let res = f.flyout.draw(&self.dev, &self.text, &self.theme, |p| {
            for (c, bmp) in cells.iter().zip(&pictures) {
                paint_cell(p, *c, bmp.as_ref(), self.theme.subtext);
            }
        });
        if let Err(e) = res {
            log::debug(&format!("taskbar tray flyout draw failed: {e}"));
        }
    }

    /// Keeps an open "^" flyout in step with the icons.
    pub(super) fn refresh_overflow(&mut self) {
        let Some(f) = self.flyout.as_ref().filter(|f| f.flyout.kind == FlyoutKind::TrayOverflow) else { return };
        let ids = |v: &[Icon]| v.iter().map(|i| i.id).collect::<Vec<_>>();
        if self.tray_view.more.is_empty() {
            self.close_flyout();
        } else if ids(&f.tray) == ids(&self.tray_view.more) {
            let mut open = self.flyout.take();
            if let Some(o) = open.as_mut() {
                o.tray = self.tray_view.more.clone();
                self.draw_overflow(o);
            }
            self.flyout = open;
        } else {
            // Icons came or went: the flyout takes its new size.
            let bar = f.bar;
            self.close_flyout();
            self.last_close = None;
            self.toggle_overflow(bar);
        }
    }

    /// A fresh Windows dwell, verified against the same cell used for native tray anchors.
    pub(super) fn overflow_tip(&mut self, lp: LPARAM) {
        let Some(f) = self.flyout.as_ref().filter(|f| f.is_overflow() && f.tracking) else { return };
        let (x, y) = point(lp);
        let (dx, dy) = f.flyout.to_dip(x, y);
        let Some((hit @ flyout::RowHit::Open(i), cell)) = f.hit(dx, dy) else { return };
        if f.hover != Some(hit) { return; }
        let (Some(icon), Some(bar)) = (f.tray.get(i), self.bars.get(f.bar)) else { return };
        let mut win = RECT::default();
        if unsafe { GetWindowRect(f.flyout.hwnd, &mut win) }.is_err() { return; }
        let anchor = overflow_anchor(win.left, win.top, f.flyout.scale(), cell);
        let pos = cursor();
        if !anchor.contains(pos.0, pos.1) { return; }
        post_click(icon, TrayClick::Hover, pos);
        self.tip.show(&self.dev, &self.text, &self.theme, &icon.tip, anchor, &bar.monitor, self.side);
    }

    /// A button message in the "^" flyout (client px).
    pub(super) fn overflow_click(&mut self, msg: u32, lp: windows::Win32::Foundation::LPARAM) {
        let Some(f) = self.flyout.as_ref() else { return };
        let (px, py) = point(lp);
        let (x, y) = f.flyout.to_dip(px, py);
        let cells = flyout::overflow_cells(f.tray.len());
        if let Some(icon) = flyout::menu_hit(&cells, x, y).and_then(|k| f.tray.get(k).cloned()) {
            self.tray_click(&icon, msg);
        }
    }

    /// The pointer has rested on a part of dock `i`: its tip (and, on a tray
    /// icon, the hover its app may want).
    pub(super) fn on_bar_hover(&mut self, i: usize) {
        let key = self.bars[i].hwnd.0 as isize;
        let Some(part) = self.hover.filter(|(h, _)| *h == key).map(|(_, p)| p) else { return };
        if self.flyout.is_some() || self.press.is_some() {
            return;
        }
        if let BarHit::Task(g) = part
            && self.show_peek(i, g)
        {
            return;
        }
        let text = match part {
            BarHit::Tray(k) => match self.tray_view.shown.get(k) {
                Some(ic) => {
                    post_click(ic, TrayClick::Hover, cursor());
                    ic.tip.clone()
                }
                None => String::new(),
            },
            BarHit::Task(g) => self.task_tip(i, g),
            BarHit::Clock => {
                let d = clock::long_date();
                let n = NOTES.with_borrow(|list| list.len());
                if n > 0 { format!("{d}\n{n} notification{}", if n == 1 { "" } else { "s" }) } else { d }
            }
            BarHit::Start => tr("Start").into(),
            BarHit::Notes => tr("Notes").into(),
            BarHit::Todo => tr("Todo").into(),
            BarHit::Chevron => tr("Show hidden icons").into(),
            BarHit::More => tr("More apps").into(),
            BarHit::Mic => match (&self.tray_view.mic_use, self.mic) {
                (_, Some(true)) => tr("Microphone is muted").into(),
                (Some(who), _) if !who.is_empty() => who.clone(),
                (Some(_), _) => tr("Microphone in use").into(),
                _ => tr("Microphone").into(),
            },
            BarHit::Wifi => netwatch::net_tooltip(&self.net_status),
            BarHit::Volume => self.volume_tip(),
            BarHit::Battery => match self.battery {
                Some((pct, true)) => format!("Battery status: {pct}% available (plugged in)"),
                Some((pct, false)) => format!("Battery status: {pct}% remaining"),
                None => String::new(),
            },
            BarHit::Desktop => "Show desktop".into(),
        };
        let Some(anchor) = self.bars[i].part_on_screen(part) else { return };
        let mon = self.bars[i].monitor.clone();
        self.tip.show(&self.dev, &self.text, &self.theme, &text, anchor, &mon, self.side);
    }
}
