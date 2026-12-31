//! Frame, navigation, toolbar, menus and dialogs around the active Task Manager page.

use super::*;
use crate::ui::painter::{Align, Painter, TextStyle};

impl FullTaskMgr {
    pub fn draw(&mut self, p: &mut Painter, area: RectF) {
        self.last_area = area;
        self.hits.clear();
        let theme = p.theme.clone();

        let compact = area.w < 860.0;
        let nav_w = if compact { 56.0 } else { 196.0 };
        let nav = RectF { x: area.x, y: area.y, w: nav_w, h: area.h };
        p.round_rect(nav, 0.0, faint(theme.text, 0x09));

        // Left navigation rail.
        let mut ny = nav.y + 12.0;
        let mut hits = Vec::new();
        for page in FullPage::ALL {
            let r = RectF { x: nav.x + 8.0, y: ny, w: nav.w - 16.0, h: 36.0 };
            let active = self.page == page;
            if active {
                p.round_rect(r, 8.0, faint(theme.accent, 0x36));
                p.round_rect(RectF { x: r.x + 2.0, y: r.y + 8.0, w: 3.0, h: r.h - 16.0 }, 1.5, theme.accent);
            }
            let icon_r = RectF { x: r.x + 8.0, y: r.y, w: 24.0, h: r.h };
            p.icon(page.glyph(), icon_r, 14.0, if active { theme.text } else { theme.subtext });
            if !compact {
                p.text(
                    tr(page.title_key()),
                    RectF { x: icon_r.x + 30.0, y: r.y, w: r.w - 42.0, h: r.h },
                    &TextStyle { size: 13.0, weight: if active { 600 } else { 400 }, color: if active { theme.text } else { theme.subtext }, ..Default::default() },
                );
            }
            hits.push((r, FullHit::Nav(page)));
            ny += 40.0;
        }

        // Bottom utility buttons in rail.
        let util_h = 34.0;
        let mut uy = nav.y + nav.h - 12.0 - util_h * 3.0 - 8.0;
        let sys_replace_active = !crate::store::STORE && matches!(self.ifeo_state, crate::taskmgr::ifeo::SystemReplaceState::ActiveForUs);
        let third_util = if sys_replace_active {
            (GLYPH_OPEN, tr("Restore Windows Task Manager"), FullHit::ToggleSystemReplace(false), true)
        } else {
            (GLYPH_OPEN, tr("Windows Task Manager"), FullHit::OpenWinTaskMgr, false)
        };
        let utils = [
            (GLYPH_ADD, tr("Run new task"), FullHit::OpenRunModal, false),
            (GLYPH_PIN, tr("Always on top"), FullHit::TogglePinTop, self.always_on_top),
            third_util,
        ];
        for (glyph, label, hit, on) in utils {
            let r = RectF { x: nav.x + 8.0, y: uy, w: nav.w - 16.0, h: util_h };
            if on {
                p.round_rect(r, 8.0, faint(theme.accent, 0x2E));
            }
            p.icon(glyph, RectF { x: r.x + 8.0, y: r.y, w: 24.0, h: r.h }, 13.0, if on { theme.accent } else { theme.subtext });
            if !compact {
                p.text(label, RectF { x: r.x + 36.0, y: r.y, w: r.w - 44.0, h: r.h }, &TextStyle { size: 12.0, color: if on { theme.text } else { theme.subtext }, ..Default::default() });
            }
            hits.push((r, hit));
            uy += util_h + 4.0;
        }

        // Main content area + top bar.
        let main = RectF { x: nav.x + nav.w + 14.0, y: area.y + 12.0, w: (area.w - nav.w - 28.0).max(200.0), h: (area.h - 24.0).max(200.0) };
        let top = RectF { x: main.x, y: main.y, w: main.w, h: 42.0 };
        p.text(tr(self.page.title_key()), RectF { x: top.x, y: top.y, w: 160.0, h: top.h }, &TextStyle { size: 20.0, weight: 700, color: theme.text, ..Default::default() });

        // Top right controls: Speed pill, Pause, Refresh, Primary action.
        let mut rx = top.x + top.w;
        let speed_txt = tr(match self.speed {
            TaskUpdateSpeed::High => k!("High"),
            TaskUpdateSpeed::Normal => k!("Normal"),
            TaskUpdateSpeed::Low => k!("Low"),
            TaskUpdateSpeed::Paused => k!("Paused"),
        });
        let sp_w = (p.text_width(speed_txt, &TextStyle { size: 11.5, weight: 600, ..Default::default() }).ceil() + 20.0).max(58.0);
        rx -= sp_w;
        let sp_r = RectF { x: rx, y: top.y + 6.0, w: sp_w, h: 30.0 };
        p.round_rect(sp_r, 8.0, faint(theme.text, 0x12));
        p.text(speed_txt, sp_r, &TextStyle { size: 11.5, weight: 600, color: theme.subtext, align: Align::Center, ..Default::default() });
        hits.push((sp_r, FullHit::CycleSpeed));
        rx -= 6.0;

        rx -= 32.0;
        let ref_r = RectF { x: rx, y: top.y + 6.0, w: 32.0, h: 30.0 };
        p.round_rect(ref_r, 8.0, faint(theme.text, 0x12));
        p.icon(GLYPH_REFRESH, ref_r, 13.0, theme.text);
        hits.push((ref_r, FullHit::Refresh));
        rx -= 6.0;

        rx -= 32.0;
        let pause_r = RectF { x: rx, y: top.y + 6.0, w: 32.0, h: 30.0 };
        p.round_rect(pause_r, 8.0, faint(if self.paused_manual { theme.accent } else { theme.text }, if self.paused_manual { 0x36 } else { 0x12 }));
        p.icon(if self.paused_manual { GLYPH_PLAY } else { GLYPH_PAUSE }, pause_r, 12.0, theme.text);
        hits.push((pause_r, FullHit::TogglePause));
        rx -= 8.0;

        if let Some((label, enabled, danger)) = self.primary_action_label() {
            let pw = (p.text_width(label, &TextStyle { size: 12.0, weight: 600, ..Default::default() }).ceil() + 26.0).max(86.0);
            rx -= pw;
            let pr = RectF { x: rx, y: top.y + 6.0, w: pw, h: 30.0 };
            let bg = if !enabled {
                faint(theme.text, 0x0C)
            } else if danger {
                faint(C_DANGER, 0xD8)
            } else {
                faint(theme.accent, 0xD8)
            };
            let fg = if !enabled {
                theme.subtext
            } else {
                crate::config::readable_ink(Rgba(255, 255, 255, 255), bg)
            };
            p.round_rect(pr, 8.0, bg);
            p.text(label, pr, &TextStyle { size: 12.0, weight: 600, color: fg, align: Align::Center, ..Default::default() });
            if enabled {
                hits.push((pr, FullHit::PrimaryAction));
            }
            rx -= 10.0;
        }

        // Search box (hidden on Performance).
        if self.page != FullPage::Performance && rx - (top.x + 152.0) >= 120.0 {
            let sw = (rx - (top.x + 152.0)).min(250.0);
            let sr = RectF { x: rx - sw, y: top.y + 6.0, w: sw, h: 30.0 };
            p.round_rect(sr, 8.0, faint(theme.text, if self.search_focused { 0x1A } else { 0x10 }));
            if self.search_focused {
                p.round_rect_stroke(sr, 8.0, 1.0, faint(theme.accent, 0xB8));
            }
            p.icon(GLYPH_SEARCH, RectF { x: sr.x + 6.0, y: sr.y, w: 20.0, h: sr.h }, 12.0, theme.subtext);
            let inner = RectF { x: sr.x + 28.0, y: sr.y, w: sr.w - if self.search.text.is_empty() { 36.0 } else { 54.0 }, h: sr.h };
            self.draw_inline_field(p, inner, &self.search.text, self.search_focused, tr("Search name, PID…"), 12.0);
            hits.push((sr, FullHit::SearchFocus));
            if !self.search.text.is_empty() {
                let clr = RectF { x: sr.x + sr.w - 26.0, y: sr.y, w: 22.0, h: sr.h };
                p.icon(GLYPH_CLOSE, clr, 10.0, theme.subtext);
                hits.push((clr, FullHit::SearchClear));
            }
        }

        // Inline feedback banner (pending / success / error / needs elevation).
        let mut content_y = top.y + top.h + 10.0;
        if let Some(banner) = self.banner.clone() {
            let br = RectF { x: main.x, y: content_y, w: main.w, h: 34.0 };
            let col = match banner.kind {
                BannerKind::Success => C_OK,
                BannerKind::Error => C_DANGER,
                BannerKind::NeedsElevation { .. } => C_HOT,
            };
            p.round_rect(br, 8.0, faint(col, 0x26));
            p.round_rect_stroke(br, 8.0, 1.0, faint(col, 0x80));
            let close_r = RectF { x: br.x + br.w - 30.0, y: br.y, w: 26.0, h: br.h };
            let mut text_end = close_r.x - 6.0;
            if matches!(banner.kind, BannerKind::NeedsElevation { .. }) {
                let el_lbl = tr("Run as administrator");
                let ew = p.text_width(el_lbl, &TextStyle { size: 11.5, weight: 600, ..Default::default() }).ceil() + 20.0;
                let er = RectF { x: close_r.x - ew - 6.0, y: br.y + 5.0, w: ew, h: 24.0 };
                p.round_rect(er, 6.0, faint(C_HOT, 0xD0));
                p.text(el_lbl, er, &TextStyle { size: 11.5, weight: 600, color: Rgba(0x14, 0x16, 0x1E, 0xFF), align: Align::Center, ..Default::default() });
                hits.push((er, FullHit::BannerElevate));
                text_end = er.x - 8.0;
            }
            p.text(&banner.text, RectF { x: br.x + 12.0, y: br.y, w: (text_end - br.x - 12.0).max(40.0), h: br.h }, &TextStyle { size: 12.0, color: theme.text, ..Default::default() });
            p.icon(GLYPH_CLOSE, close_r, 10.0, theme.subtext);
            hits.push((close_r, FullHit::DismissBanner));
            content_y += 42.0;
        } else if !crate::store::STORE && self.replace_windows && !sys_replace_active {
            let br = RectF { x: main.x, y: content_y, w: main.w, h: 34.0 };
            p.round_rect(br, 8.0, faint(C_HOT, 0x20));
            p.round_rect_stroke(br, 8.0, 1.0, faint(C_HOT, 0x70));
            let btn_lbl = tr("Block Windows Task Manager");
            let bw = p.text_width(btn_lbl, &TextStyle { size: 11.5, weight: 600, ..Default::default() }).ceil() + 20.0;
            let btn_r = RectF { x: br.x + br.w - bw - 6.0, y: br.y + 5.0, w: bw, h: 24.0 };
            p.round_rect(btn_r, 6.0, faint(C_HOT, 0xD0));
            p.text(btn_lbl, btn_r, &TextStyle { size: 11.5, weight: 600, color: Rgba(0x14, 0x16, 0x1E, 0xFF), align: Align::Center, ..Default::default() });
            hits.push((btn_r, FullHit::ToggleSystemReplace(true)));
            p.text(
                tr("Windows may still open its own Task Manager on Ctrl+Shift+Esc."),
                RectF { x: br.x + 12.0, y: br.y, w: (btn_r.x - br.x - 20.0).max(40.0), h: br.h },
                &TextStyle { size: 12.0, color: theme.text, ..Default::default() },
            );
            content_y += 42.0;
        }

        // Page content.
        let body = RectF { x: main.x, y: content_y, w: main.w, h: (main.y + main.h - content_y).max(60.0) };
        match self.page {
            FullPage::Startup => self.draw_startup(p, body, &mut hits),
            FullPage::Services => self.draw_services(p, body, &mut hits),
            page => {
                if let Some(sample) = self.sample.as_ref().map(Arc::clone) {
                    match page {
                        FullPage::Processes => self.draw_processes(p, body, &sample, &mut hits),
                        FullPage::Performance => self.draw_performance(p, body, &sample, &mut hits),
                        FullPage::AppHistory => self.draw_app_history(p, body, &sample, &mut hits),
                        FullPage::Users => self.draw_users(p, body, &sample, &mut hits),
                        FullPage::Details => self.draw_details(p, body, &sample, &mut hits),
                        FullPage::Startup | FullPage::Services => {}
                    }
                } else {
                    p.text(tr("Measuring…"), body, &TextStyle { size: 14.0, color: theme.subtext, align: Align::Center, ..Default::default() });
                }
            }
        }

        // Overlays: context menu & modal dialogs.
        if self.menu.is_some() {
            hits.push((area, FullHit::MenuClose));
            self.draw_context_menu(p, area, &mut hits);
        }
        if self.modal.is_some() {
            hits.push((area, FullHit::ModalBackdrop));
            self.draw_modal(p, area, &mut hits);
        }
        if let Some((r, hit)) = self.hovered.and_then(|i| hits.get(i)) {
            let is_overlay = self.modal.is_some() || self.menu.is_some();
            let overlay_hit = matches!(
                hit,
                FullHit::MenuAction(_)
                    | FullHit::ModalClose
                    | FullHit::ModalConfirm
                    | FullHit::ModalToggleAdmin
                    | FullHit::ModalToggleCore(_)
                    | FullHit::ModalQuickCmd(_)
            );
            let skip = matches!(
                hit,
                FullHit::Noop | FullHit::MenuClose | FullHit::ModalBackdrop | FullHit::SearchFocus | FullHit::ModalInput
            );
            if !skip && (!is_overlay || overlay_hit) {
                if matches!(hit, FullHit::SelectRow(_) | FullHit::ToggleGroup(_) | FullHit::ToggleUser(_)) {
                    p.round_rect(*r, 6.0, faint(theme.text, 0x10));
                } else {
                    p.round_rect(*r, 7.0, faint(theme.text, 0x16));
                }
            }
        }
        self.hits = hits;
    }

    pub(super) fn draw_scrollbar(&self, p: &mut Painter, body: RectF, total_h: f32) {
        if total_h <= body.h + 1.0 || body.h <= 16.0 {
            return;
        }
        let ratio = (body.h / total_h).clamp(0.08, 1.0);
        let th = body.h * ratio;
        let ty = body.y + (self.scroll / self.max_scroll.max(1.0)) * (body.h - th);
        let bar = RectF { x: body.x + body.w - 5.0, y: ty, w: 4.0, h: th };
        p.round_rect(bar, 2.0, faint(p.theme.subtext, 0x70));
    }

    fn primary_action_label(&self) -> Option<(&'static str, bool, bool)> {
        match self.page {
            FullPage::Processes | FullPage::Details => {
                let can = self.selected_process_target().is_some_and(|(_, _, prot)| !prot);
                Some((tr("End task"), can, true))
            }
            FullPage::Performance => Some((tr("Copy"), self.sample.is_some(), false)),
            FullPage::AppHistory => Some((tr("Delete usage history"), self.sample.is_some(), false)),
            FullPage::Startup => {
                let it = self.selected_startup();
                match it {
                    Some(x) if x.disabled_by_policy => Some((tr("Enable"), false, false)),
                    Some(x) if x.enabled => Some((tr("Disable"), true, false)),
                    Some(_) => Some((tr("Enable"), true, false)),
                    None => Some((tr("Disable"), false, false)),
                }
            }
            FullPage::Services => {
                let sv = self.selected_service();
                match sv {
                    Some(x) if x.status == ServiceStatus::Running => Some((tr("Stop"), true, true)),
                    Some(_) => Some((tr("Start"), true, false)),
                    None => Some((tr("Start"), false, false)),
                }
            }
            FullPage::Users => {
                let enabled = self.selected_row.as_deref().is_some_and(|k| k.starts_with("user:") || k.starts_with("uapp:"));
                Some((tr("End task"), enabled, true))
            }
        }
    }

    fn draw_context_menu(&self, p: &mut Painter, area: RectF, hits: &mut Vec<(RectF, FullHit)>) {
        let Some(menu) = &self.menu else { return };
        let theme = p.theme.clone();
        let w = 224.0;
        let item_h = 26.0;
        let h: f32 = 12.0 + menu.items.iter().map(|it| item_h + if it.sep_before { 7.0 } else { 0.0 }).sum::<f32>();
        let x = menu.x.clamp(area.x + 8.0, (area.x + area.w - w - 8.0).max(area.x + 8.0));
        let y = menu.y.clamp(area.y + 8.0, (area.y + area.h - h - 8.0).max(area.y + 8.0));
        let box_r = RectF { x, y, w, h };
        hits.push((box_r, FullHit::Noop));
        p.round_rect(box_r, 10.0, Rgba(theme.tint.0, theme.tint.1, theme.tint.2, 0xFA));
        p.round_rect_stroke(box_r, 10.0, 1.0, faint(theme.text, 0x30));

        let mut iy = y + 6.0;
        for it in &menu.items {
            if it.sep_before {
                p.round_rect(RectF { x: x + 10.0, y: iy + 3.0, w: w - 20.0, h: 1.0 }, 0.5, faint(theme.subtext, 0x38));
                iy += 7.0;
            }
            let r = RectF { x: x + 6.0, y: iy, w: w - 12.0, h: item_h };
            p.text(&it.label, RectF { x: r.x + 10.0, y: r.y, w: r.w - 20.0, h: r.h }, &TextStyle { size: 12.0, color: if it.enabled { theme.text } else { theme.subtext }, ..Default::default() });
            if it.enabled {
                hits.push((r, FullHit::MenuAction(it.choice.clone())));
            }
            iy += item_h;
        }
    }

    fn draw_modal(&self, p: &mut Painter, area: RectF, hits: &mut Vec<(RectF, FullHit)>) {
        let Some(modal) = &self.modal else { return };
        let theme = p.theme.clone();
        p.round_rect(area, 0.0, Rgba(0, 0, 0, 0x7A));
        let (mw, mh) = match modal {
            Modal::RunNewTask { .. } => (440.0, 210.0),
            Modal::SetAffinity { .. } => (440.0, 250.0),
            Modal::Confirm { .. } => (420.0, 165.0),
        };
        let box_r = RectF { x: area.x + (area.w - mw) / 2.0, y: area.y + (area.h - mh) / 2.0, w: mw, h: mh };
        hits.push((box_r, FullHit::Noop));
        p.round_rect(box_r, 12.0, Rgba(theme.tint.0, theme.tint.1, theme.tint.2, 0xFF));
        p.round_rect_stroke(box_r, 12.0, 1.2, faint(theme.text, 0x36));
        let pad = 20.0;

        match modal {
            Modal::RunNewTask { elevated, .. } => {
                p.text(tr("Run new task"), RectF { x: box_r.x + pad, y: box_r.y + 16.0, w: mw - pad * 2.0, h: 24.0 }, &TextStyle { size: 16.0, weight: 700, color: theme.text, ..Default::default() });
                let input_r = RectF { x: box_r.x + pad, y: box_r.y + 52.0, w: mw - pad * 2.0, h: 34.0 };
                p.round_rect(input_r, 8.0, faint(theme.text, 0x16));
                p.round_rect_stroke(input_r, 8.0, 1.0, faint(theme.accent, 0xA0));
                self.draw_inline_field(p, RectF { x: input_r.x + 10.0, w: input_r.w - 20.0, ..input_r }, &self.run_field.text, true, tr("cmd, powershell, wt, regedit…"), 13.0);
                hits.push((input_r, FullHit::ModalInput));

                // Quick commands.
                let mut qx = box_r.x + pad;
                for cmd in ["wt", "powershell", "cmd", "explorer", "regedit"] {
                    let qr = RectF { x: qx, y: box_r.y + 96.0, w: 68.0, h: 24.0 };
                    p.round_rect(qr, 6.0, faint(theme.text, 0x12));
                    p.text(cmd, qr, &TextStyle { size: 11.0, color: theme.subtext, align: Align::Center, mono: true, ..Default::default() });
                    hits.push((qr, FullHit::ModalQuickCmd(cmd)));
                    qx += 74.0;
                }

                let cb = RectF { x: box_r.x + pad, y: box_r.y + 130.0, w: mw - pad * 2.0, h: 24.0 };
                p.round_rect(RectF { x: cb.x, y: cb.y + 3.0, w: 18.0, h: 18.0 }, 4.0, if *elevated { theme.accent } else { faint(theme.text, 0x20) });
                if *elevated {
                    p.text("✓", RectF { x: cb.x, y: cb.y + 2.0, w: 18.0, h: 18.0 }, &TextStyle { size: 12.0, weight: 700, color: Rgba(0, 0, 0, 255), align: Align::Center, ..Default::default() });
                }
                p.text(tr("Create this task with administrator privileges"), RectF { x: cb.x + 26.0, y: cb.y, w: cb.w - 26.0, h: 24.0 }, &TextStyle { size: 12.0, color: theme.text, ..Default::default() });
                hits.push((cb, FullHit::ModalToggleAdmin));
                draw_modal_buttons(p, box_r, tr("Run"), tr("Cancel"), false, hits);
            }
            Modal::SetAffinity { name, mask, sys_mask, .. } => {
                p.text(&trf("Processor affinity: {}", &[name]), RectF { x: box_r.x + pad, y: box_r.y + 16.0, w: mw - pad * 2.0, h: 24.0 }, &TextStyle { size: 15.0, weight: 700, color: theme.text, ..Default::default() });
                let count = (0..usize::BITS as usize).rev().find(|&b| (sys_mask & (1usize << b)) != 0).map_or(1, |b| b + 1).min(32);
                let cols = 4;
                let cw = (mw - pad * 2.0 - 24.0) / cols as f32;
                for i in 0..count {
                    let allowed = (sys_mask & (1usize << i)) != 0;
                    if !allowed {
                        continue;
                    }
                    let on = (mask & (1usize << i)) != 0;
                    let cx = box_r.x + pad + (i % cols) as f32 * (cw + 8.0);
                    let cy = box_r.y + 52.0 + (i / cols) as f32 * 28.0;
                    let cr = RectF { x: cx, y: cy, w: cw, h: 22.0 };
                    p.round_rect(cr, 5.0, faint(if on { theme.accent } else { theme.text }, if on { 0x44 } else { 0x10 }));
                    p.text(&format!("CPU {i}"), cr, &TextStyle { size: 11.5, color: theme.text, align: Align::Center, mono: true, ..Default::default() });
                    hits.push((cr, FullHit::ModalToggleCore(i)));
                }
                draw_modal_buttons(p, box_r, tr("Apply"), tr("Cancel"), false, hits);
            }
            Modal::Confirm { title, detail, confirm_label, .. } => {
                p.text(title, RectF { x: box_r.x + pad, y: box_r.y + 18.0, w: mw - pad * 2.0, h: 24.0 }, &TextStyle { size: 16.0, weight: 700, color: theme.text, ..Default::default() });
                p.text(detail, RectF { x: box_r.x + pad, y: box_r.y + 50.0, w: mw - pad * 2.0, h: 52.0 }, &TextStyle { size: 12.5, color: theme.subtext, ellipsis: false, ..Default::default() });
                draw_modal_buttons(p, box_r, confirm_label, tr("Cancel"), true, hits);
            }
        }
    }

    fn draw_inline_field(&self, p: &mut Painter, r: RectF, text: &str, focused: bool, hint: &str, size: f32) {
        let hinting = text.is_empty() && !focused;
        let (shown, color) = if hinting { (hint, p.theme.subtext) } else { (text, p.theme.text) };
        let st = TextStyle { size, color, ..TextStyle::default() };
        let tw = p.text_width(shown, &st).ceil();
        let over = if focused { (tw + 3.0 - r.w).max(0.0) } else { 0.0 };
        if over > 0.0 {
            p.push_clip(r);
            p.text(shown, RectF { x: r.x - over, w: tw + 2.0, ..r }, &st);
            p.pop_clip();
        } else {
            p.text(shown, r, &st);
        }
        if focused {
            let x = r.x + tw.min((r.w - 2.0).max(0.0)) + 1.0;
            p.round_rect(RectF { x, y: r.y + (r.h - 14.0) / 2.0, w: 1.5, h: 14.0 }, 0.75, p.theme.text);
        }
    }
}

fn draw_modal_buttons(p: &mut Painter, box_r: RectF, confirm: &str, cancel: &str, danger: bool, hits: &mut Vec<(RectF, FullHit)>) {
    let theme = p.theme.clone();
    let bw = 96.0;
    let bh = 30.0;
    let y = box_r.y + box_r.h - bh - 16.0;
    let cancel_r = RectF { x: box_r.x + box_r.w - 20.0 - bw, y, w: bw, h: bh };
    let ok_r = RectF { x: cancel_r.x - 10.0 - bw, y, w: bw, h: bh };
    p.round_rect(cancel_r, 8.0, faint(theme.text, 0x16));
    p.text(cancel, cancel_r, &TextStyle { size: 12.0, weight: 600, color: theme.text, align: Align::Center, ..Default::default() });
    hits.push((cancel_r, FullHit::ModalClose));
    let bg = if danger { C_DANGER } else { theme.accent };
    p.round_rect(ok_r, 8.0, bg);
    p.text(confirm, ok_r, &TextStyle { size: 12.0, weight: 600, color: crate::config::readable_ink(Rgba(255, 255, 255, 255), bg), align: Align::Center, ..Default::default() });
    hits.push((ok_r, FullHit::ModalConfirm));
}
