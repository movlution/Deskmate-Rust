//! Popups on the island: which one shows, which wait, and opening the app a
//! notification came from.

use super::*;

/// The app a click on `popup` opens: a notification's, when known.
#[cfg(test)]
pub(super) fn app_of_popup(popup: Option<&PopupKind>) -> Option<&str> {
    match popup {
        Some(PopupKind::Notification { aumid, .. }) if !aumid.is_empty() => Some(aumid),
        _ => None,
    }
}

/// Preserve the latest important error while the notch cannot display it.
fn queue_action_error(waiting: &mut Vec<PopupKind>, text: String) {
    waiting.retain(|kind| !matches!(kind, PopupKind::Error(_)));
    waiting.push(PopupKind::Error(text));
}

/// Grace period (ms) after the pointer leaves a hovered notification popup.
const POPUP_RESUME_GRACE_MS: u64 = 1500;

impl App {
    pub(super) fn is_interactive_notification_popup(&self) -> bool {
        self.size == SizeClass::Popup && self.content_shown && matches!(self.popups.peek(), Some(PopupKind::Notification { .. }))
    }

    pub(super) fn pause_notification_popup(&mut self) {
        if self.is_interactive_notification_popup() && self.popups.pause(Self::now_ms()) {
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
            }
        }
    }

    pub(super) fn resume_notification_popup(&mut self) {
        if self.popups.resume(Self::now_ms(), POPUP_RESUME_GRACE_MS)
            && let Some(deadline) = self.popups.deadline()
        {
            let wait = deadline.saturating_sub(Self::now_ms()).max(1) as u32;
            unsafe {
                SetTimer(Some(self.hwnd()), TIMER_POPUP, wait, None);
            }
        }
    }

    pub(super) fn dismiss_notification_popup(&mut self) {
        if !self.is_interactive_notification_popup() {
            return;
        }
        self.click_press = None;
        self.release_part();
        self.clear_hover_highlight();
        if self.popups.dismiss_current(Self::now_ms()) {
            self.show_current_popup();
        }
    }

    pub(super) fn show_action_error(&mut self, text: String) {
        if self.paused || self.presence == Presence::Hidden || self.size == SizeClass::Expanded {
            queue_action_error(&mut self.waiting, text);
        } else {
            self.push_popup(PopupKind::Error(text));
        }
    }

    /// Queues a popup and shows it unless the island is open, hidden or paused.
    pub(super) fn push_popup(&mut self, k: PopupKind) {
        if self.paused || self.presence == Presence::Hidden || self.size == SizeClass::Expanded {
            if k.can_wait() {
                self.waiting.push(k);
            }
            return;
        }
        let dur = self.cfg.current.popups.duration_ms as u64;
        if k.doubles_windows() {
            popup::osd::keep_away(dur.max(OSD_AWAY_MS));
        }
        let nods = matches!(k, PopupKind::Caps(_) | PopupKind::Mic(_));
        self.popups.push(k, Self::now_ms(), dur);
        if !windows_animates(){self.popups.discard_celebrations();}
        self.show_current_popup();
        // Caps Lock and the microphone get a nod, as a yes to the switch.
        if nods && windows_animates() {
            let x = ((self.target_rect.left + self.target_rect.right) / 2 - self.window_rect.left) as f32;
            if let Err(e) = self.visual.nod(x) {
                log::debug(&format!("nod failed: {e}"));
            }
        }
    }

    /// The island can be seen again, closed: what has waited for that.
    pub(super) fn show_waiting(&mut self) {
        for k in std::mem::take(&mut self.waiting) {
            self.push_popup(k);
        }
    }

    /// Shows the current popup (growing into popup size if needed) or, when
    /// none is left, returns to the closed island (or opens it if hovered).
    pub(super) fn show_current_popup(&mut self) {
        let now = Self::now_ms();
        let current = self.popups.current(now).cloned();
        let generation=self.popups.generation();
        if self.popup_visual_generation!=generation {
            // Covers same-size replacements, expiry, and unrelated queued
            // arrivals. A success effect must not outlive its owner.
            let _=self.visual.stop_popup_celebrations();
            self.popup_visual_generation=generation;
        }
        if self.paused || self.presence==Presence::Hidden || !windows_animates(){
            self.popups.discard_celebrations();
        }
        let Some(kind) = current else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
            }
            if self.size.is_popup() {
                if self.cfg.current.island.open_on == OpenOn::Hover && self.cursor_inside() {
                    self.expand();
                } else {
                    self.begin_closed_transition(self.rest_size());
                }
            }
            return;
        };
        let size = kind.size();
        if self.size != size {
            if !self.preflight_shape_change() {
                // Keep the previous surface and let this queued popup retry, but not past expiry.
                let wait = self.popups.deadline().unwrap_or(now).saturating_sub(now).clamp(1, 100) as u32;
                unsafe { SetTimer(Some(self.hwnd()), TIMER_POPUP, wait, None); }
                return;
            }
            self.kill_content_swap();
            self.content_shown = true;
            self.clear_hover_highlight();
            let _ = self.visual.set_content_opacity(0.0);
            let _ = self.visual.set_bars(None);
            if let Err(e) = self.place(size, true) {
                log::debug(&format!("popup place failed: {e}"));
                self.restore_failed_placement();
                return;
            }
            self.redraw();
            if windows_animates() {
                let _ = self.visual.fade_content(1.0, FADE_IN_MS, FADE_IN_DELAY_MS);
            } else {
                let _ = self.visual.set_content_opacity(1.0);
            }
        } else {
            self.redraw();
        }
        if generation.is_some_and(|g|self.popups.take_celebration(g))
            && kind.celebrates() && self.startup_presented && self.content_shown
            && !self.paused && self.presence!=Presence::Hidden {
            self.throw_confetti();
        }
        // A click-mode non-notification popup opens the notch; a notification
        // activates its own app. Do not overwrite the common hit policy on redraw.
        self.sync_rest_input();
        if let Some(deadline) = self.popups.deadline() {
            let wait = deadline.saturating_sub(now).max(1) as u32;
            unsafe {
                SetTimer(Some(self.hwnd()), TIMER_POPUP, wait, None);
            }
        } else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
            }
        }
    }

    /// Once per shown confirmed success. Arcade uses the existing bottom
    /// print belt instead of particles clipped outside a click-mode popup.
    fn throw_confetti(&mut self) {
        if !windows_animates() {
            return;
        }
        if self.cfg.current.notch_arcade_ace(){
            let body=self.body_rect();
            let s=self.monitor.scale;
            let body=RectF{x:body.x*s,y:body.y*s,w:body.w*s,h:body.h*s};
            if let Err(e)=self.visual.arcade_celebration(body,s,true){
                log::debug(&format!("arcade earned print unavailable: {e}"));
            }
            return;
        }
        let (t, w) = (self.target_rect, self.window_rect);
        let at = Vector2 { x: ((t.left + t.right) / 2 - w.left) as f32, y: (t.bottom - w.top) as f32 };
        let accent = self.cfg.current.active_theme().accent;
        if let Err(e) = self.visual.confetti(at, self.monitor.scale, accent) {
            log::debug(&format!("confetti failed: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_important_error_waits_without_replacing_calendar_reminders() {
        let reminder = PopupKind::Reminder { what: "Review".into(), when: "Tomorrow".into() };
        let mut waiting = vec![reminder.clone()];
        queue_action_error(&mut waiting, "Earlier problem".into());
        queue_action_error(&mut waiting, "Current problem".into());
        assert_eq!(waiting, [reminder, PopupKind::Error("Current problem".into())]);
    }
}
