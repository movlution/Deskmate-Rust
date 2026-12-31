//! Switching tabs in the open island: the tab row answers at once, the old
//! tab fades out, and the next one opens and comes in just after.

use super::*;

// Fade only: directional movement would compete with scanning the new panel.
const SWITCH_OUT_MS: i64 = 55;

const SWITCH_IN_MS: i64 = 120;

/// A tab switch on its way. The click shows at once: the tab row is drawn
/// again, and what was below it fades out. The next tab opens right after
/// (that may take a moment), and is drawn once the old picture has gone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Switch {
    /// The tab whose picture fades out.
    from: usize,
    /// The tab coming.
    pub(super) to: usize,
    /// When that picture has gone (tick, ms).
    gone_at: u64,
}

/// What a click on tab `idx` does, with tab `active` open.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Pick {
    /// It is the tab there is, or the one coming.
    Stay,
    /// Off to it.
    Go,
    /// Off to it instead of the one that was coming.
    Instead,
    /// Back to the open tab, before it was even closed.
    Back,
}

pub(super) fn pick(active: usize, switch: Option<Switch>, idx: usize) -> Pick {
    match switch {
        None if idx == active => Pick::Stay,
        None => Pick::Go,
        Some(s) if idx == s.to => Pick::Stay,
        Some(s) if idx == s.from && active == s.from => Pick::Back,
        Some(_) => Pick::Instead,
    }
}

/// Where the open island's tab row ends on the surface (px): whole pixels,
/// in the gap between its dots and the first thing a tab draws.
pub(super) fn tab_split(scale: f32) -> f32 {
    (TAB_ROW_HEIGHT * scale).round()
}

impl App {
    /// While tabs switch, only the tab row is drawn again (tab `selected`
    /// lit): below it, the old tab's picture stays as it was, fading out.
    /// Only the tabs can be clicked meanwhile.
    pub(super) fn redraw_tabs(&mut self, selected: usize) {
        let theme = self.cfg.current.notch_content_theme();
        let arcade = self.cfg.current.notch_arcade_ace();
        let full = self.body_rect();
        let order: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
        let s = self.monitor.scale;
        let band = RECT { left: 0, top: 0, right: self.content_px().0 as i32, bottom: tab_split(s) as i32 };
        let mut hits = Vec::new();
        let res = draw_part(self.visual.content_surface(), band, &self.dev.dwrite, &self.text, &theme, s, |p| {
            p.set_notch_arcade(arcade);
            draw_tab_row(p, full, &order, selected, &mut hits);
        });
        if let Err(e) = res {
            log::debug(&format!("tab row redraw failed: {e}"));
        }
        self.replace_notch_hits(hits);
        self.sync_notch_access();
    }

    /// Goes to tab `id` (see `Switch`). Opening a tab can take a moment (its
    /// files, icons): the click shows first, so it never seems ignored.
    /// Wheel steps towards the next tab (`delta` > 0) or the one before.
    pub(super) fn turn_tabs(&mut self, delta: i32) {
        let step = self.tab_wheel.turn(delta);
        let shown = self.shown_tab();
        let mut to = step_tab(shown, self.panels.len(), step);
        for _ in 0..self.panels.len() { if to == shown || !self.is_detached(self.panels[to].id()) { break; } to = step_tab(to, self.panels.len(), step.signum()); }
        if to != shown {
            self.select_tab(self.panels[to].id());
        }
    }

    /// Opened by the pointer: the calendar instead of an empty Music tab.
    pub(super) fn pick_first_tab(&mut self) {
        let at = |id| self.panels.iter().position(|p| p.id() == id);
        let playing = self.panels.iter().any(|p| p.live().is_some());
        (self.active, self.stood_in) = first_tab(self.active, at(PanelId::Music), at(PanelId::Calendar), playing, self.stood_in);
    }

    pub(super) fn select_tab(&mut self, id: PanelId) {
        if (id == PanelId::Notes && self.focus_notes_window()) || (id == PanelId::Todo && self.focus_todo_window()) {
            return;
        }
        if !can_select_tab(self.size) || !self.content_shown {
            return;
        }
        self.stood_in = false;
        let Some(idx) = self.panels.iter().position(|p| p.id() == id) else { return };
        match pick(self.active, self.switch, idx) {
            Pick::Stay => return,
            Pick::Go => {
                self.cancel_pointer_interaction();
                self.half_char = None;
                let delay = if windows_animates() { SWITCH_OUT_MS } else { 0 };
                if delay > 0
                    && let Err(e) = self.visual.panel_out(0.0, delay)
                {
                    log::debug(&format!("tab switch failed: {e}"));
                }
                self.switch = Some(Switch { from: self.active, to: idx, gone_at: Self::now_ms() + self.visual.motion_ms(delay) as u64 });
            }
            Pick::Instead => {
                if let Some(s) = &mut self.switch {
                    s.to = idx;
                }
            }
            Pick::Back => {
                self.drop_switch();
                if let Err(e) = if windows_animates() { self.visual.panel_back(SWITCH_IN_MS) } else { self.visual.panel_at_rest() } {
                    log::debug(&format!("tab switch failed: {e}"));
                }
                self.redraw();
                return;
            }
        }
        // A timer comes after Windows has shown what was just drawn; a
        // posted message would come before.
        unsafe {
            SetTimer(Some(self.hwnd()), TIMER_SWITCH, 1, None);
        }
        self.redraw();
    }

    /// The next tab opens, and is drawn once the old picture has gone.
    pub(super) fn on_switch(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_SWITCH);
        }
        let Some(s) = self.switch else { return };
        if self.active != s.to {
            self.open_tab(s.to);
        }
        let now = Self::now_ms();
        if now < s.gone_at {
            unsafe {
                SetTimer(Some(self.hwnd()), TIMER_SWITCH, (s.gone_at - now) as u32, None);
            }
            return;
        }
        self.switch = None;
        if let Err(e) = if windows_animates() { self.visual.panel_in(0.0, SWITCH_IN_MS) } else { self.visual.panel_at_rest() } {
            log::debug(&format!("tab switch failed: {e}"));
        }
        self.redraw();
    }

    /// Closes the open tab and opens tab `idx`.
    fn open_tab(&mut self, idx: usize) {
        self.with_active(|p, ctx| p.on_close(ctx));
        self.active = idx;
        self.with_active(|p, ctx| p.on_open(ctx));
        // Clicked to search, or its key pressed: type at once.
        if self.panels[idx].id() == PanelId::Search {
            self.with_active(|p, ctx| p.on_action(&Action::Search(SearchAction::Focus), ctx));
        } else if self.panels[idx].id() == PanelId::Calendar
            && self.calendar_panel_mut().is_some_and(crate::calendar::panel::CalendarPanel::take_handoff_focus)
        {
            self.editor_focus = Some(Action::Cal(crate::calendar::panel::CalAction::Write));
        }
    }

    /// A tab switch stops where it is: the open tab stays open (to close
    /// with the island), and its picture fades out with the rest.
    pub(super) fn drop_switch(&mut self) {
        self.switch = None;
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_SWITCH);
        }
    }

    /// A tab switch ends at once, the next tab open: the panels or the
    /// surface are about to change. The caller draws it whole.
    pub(super) fn finish_switch(&mut self) {
        let Some(s) = self.switch else { return };
        self.drop_switch();
        if self.active != s.to {
            self.open_tab(s.to);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_on_a_tab_goes_there_and_another_click_changes_its_mind() {
        let going = |from, to| Some(Switch { from, to, gone_at: 0 });
        assert_eq!(pick(2, None, 2), Pick::Stay);
        assert_eq!(pick(2, None, 5), Pick::Go);
        // On the way from 2 to 5, before 2 has closed, and after.
        for active in [2, 5] {
            assert_eq!(pick(active, going(2, 5), 5), Pick::Stay, "{active}");
            assert_eq!(pick(active, going(2, 5), 7), Pick::Instead, "{active}");
        }
        assert_eq!(pick(2, going(2, 5), 2), Pick::Back, "2 is still open: it only comes back");
        assert_eq!(pick(5, going(2, 5), 2), Pick::Instead, "5 has opened: 2 opens again");
        // On the way to 7 instead, with 5 open already.
        assert_eq!(pick(5, going(2, 7), 5), Pick::Instead);
    }
    #[test]
    fn the_tab_row_and_what_a_tab_draws_meet_where_nothing_is() {
        let dev = crate::ui::painter::shot::device();
        let order = crate::panels::panel_order(&Config::default().panels);
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.5] {
            let split = tab_split(scale);
            let w = (560.0 * scale) as u32;
            let mut area = RectF::default();
            let px = crate::ui::painter::shot::drawn(&dev, (w, (80.0 * scale) as u32), scale, (0, 0), Rgba(0, 0, 0, 0), |p| {
                area = draw_tabs(p, RectF { x: 12.0, y: 0.0, w: 536.0, h: 260.0 }, &order, order[0], &mut Vec::new());
            });
            let lowest = px.chunks_exact(4).enumerate().filter(|(_, c)| c[3] != 0).map(|(i, _)| i as u32 / w).max();
            assert!(lowest.is_some_and(|y| (y as f32) < split), "{scale}: tabs down to row {lowest:?}, split at {split}");
            // The first a tab draws (the wallpapers' head) is 4 DIP above its area.
            assert!((area.y - 4.0) * scale >= split, "{scale}: {area:?}, split at {split}");
        }
    }
}
