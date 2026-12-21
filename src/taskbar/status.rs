//! What the dock shows of the PC's state: sound and its output, the
//! microphone, network, brightness and battery, and changing the volume.

use super::*;

impl Host {
    /// Battery and power source changes, reported to the first bar.
    pub(super) fn watch_power(&mut self) {
        self.unwatch_power();
        let Some(b) = self.bars.first() else { return };
        for guid in [&GUID_BATTERY_PERCENTAGE_REMAINING, &GUID_ACDC_POWER_SOURCE] {
            match unsafe { RegisterPowerSettingNotification(HANDLE(b.hwnd.0), guid, DEVICE_NOTIFY_WINDOW_HANDLE) } {
                Ok(h) => self.power.push(h),
                Err(e) => log::debug(&format!("taskbar battery watch failed: {e}")),
            }
        }
    }

    pub(super) fn unwatch_power(&mut self) {
        for h in self.power.drain(..) {
            unsafe {
                let _ = UnregisterPowerSettingNotification(h);
            }
        }
    }

    /// The microphone's button, when this PC has one and it is on.
    pub(super) fn mic_button(&self) -> Option<Mic> {
        let muted = self.mic.filter(|_| self.cfg.mic)?;
        Some(Mic { muted, in_use: self.tray_view.mic_use.is_some() })
    }

    pub(super) fn refresh_mic(&mut self) {
        let now = match &self.audio {
            Some(a) => a.mic_muted(),
            None => mic_muted(),
        };
        if now != self.mic {
            self.mic = now;
            self.refresh_tray();
            self.redraw_all();
        }
        if let Some(f) = self.flyout.as_mut()
            && let Some(q) = f.quick.as_mut()
            && let Some(m) = now
            && q.on_mic_event(m)
        {
            self.draw_quick();
        }
    }

    pub(super) fn on_volume(&mut self, level: f32, muted: bool) {
        self.apply_dock_volume((level, muted));
        if self.tip.is_shown()
            && let Some((hwnd, BarHit::Volume)) = self.hover
            && let Some(i) = self.bars.iter().position(|b| b.hwnd.0 as isize == hwnd)
        {
            self.on_bar_hover(i);
        }
        if let Some(f) = self.flyout.as_mut()
            && let Some(q) = f.quick.as_mut()
            && q.on_volume_event(level, muted)
        {
            self.draw_quick();
        }
    }

    pub(super) fn apply_dock_volume(&mut self, v: (f32, bool)) {
        let prev = self.volume;
        self.volume = Some(v);
        let glyph_changed = prev.is_none_or(|(pl, pm)| volume_glyph(pl, pm) != volume_glyph(v.0, v.1));
        if glyph_changed && self.cfg.sound {
            self.redraw_all();
        }
    }

    pub(super) fn on_audio_device_changed(&mut self) {
        if self.audio.is_none() {
            self.audio = Audio::new().ok();
        }
        self.refresh_mic();
        self.volume = self.audio.as_ref().and_then(Audio::volume);
        refresh_output_name(self.tx.clone());
        if self.cfg.sound {
            self.redraw_all();
        }
        if self.tip.is_shown()
            && let Some((hwnd, BarHit::Volume)) = self.hover
            && let Some(i) = self.bars.iter().position(|b| b.hwnd.0 as isize == hwnd)
        {
            self.on_bar_hover(i);
        }
        if let Some(f) = self.flyout.as_mut()
            && let Some(q) = f.quick.as_mut()
            && q.on_output_changed(self.volume)
        {
            super::panes::release_quick_capture(f.flyout.hwnd);
            self.draw_quick();
        }
    }

    pub(super) fn on_output_name(&mut self, name: Option<String>) {
        if name == self.output_name {
            return;
        }
        self.output_name = name;
        if self.tip.is_shown()
            && let Some((hwnd, BarHit::Volume)) = self.hover
            && let Some(i) = self.bars.iter().position(|b| b.hwnd.0 as isize == hwnd)
        {
            self.on_bar_hover(i);
        }
    }

    pub(super) fn on_net_status(&mut self, s: netwatch::NetStatus) {
        let visual_changed = (s.icon, s.internet) != (self.net_status.icon, self.net_status.internet);
        let tip_changed = s != self.net_status;
        self.net_status = s;
        if visual_changed && self.cfg.wifi {
            self.redraw_all();
        }
        if tip_changed
            && self.tip.is_shown()
            && let Some((hwnd, BarHit::Wifi)) = self.hover
            && let Some(i) = self.bars.iter().position(|b| b.hwnd.0 as isize == hwnd)
        {
            self.on_bar_hover(i);
        }
    }

    pub(super) fn on_brightness(&mut self, b: u8) {
        self.quick_brightness = Some(f32::from(b) / 100.0);
        if let Some(f) = self.flyout.as_mut()
            && let Some(q) = f.quick.as_mut()
        {
            if q.on_brightness_event(b) {
                self.draw_quick();
            }
        }
    }

    pub(super) fn on_controls_event(&mut self, s: ControlsState) {
        if let Some(f) = self.flyout.as_mut()
            && let Some(q) = f.quick.as_mut()
        {
            let was_dragging = q.has_drag();
            if q.on_controls(s) {
                if was_dragging && !q.has_drag() {
                    super::panes::release_quick_capture(f.flyout.hwnd);
                }
                self.quick_brightness = q.state.brightness;
                self.draw_quick();
            }
        }
    }

    pub(super) fn toggle_mute(&mut self) {
        let Some(a) = &self.audio else { return };
        let Some((level, muted)) = self.volume else { return };
        let next = !muted;
        if a.set_speaker_mute(next).is_ok() {
            self.on_volume(level, next);
        }
    }

    pub(super) fn step_volume(&mut self, delta: i32) {
        let Some(a) = &self.audio else { return };
        let Some((level, muted)) = self.volume else { return };
        self.wheel_vol += delta;
        let steps = self.wheel_vol / 120;
        self.wheel_vol -= steps * 120;
        if steps == 0 {
            return;
        }
        let mut next = level;
        for _ in 0..steps.abs() {
            next = next_level(next, steps > 0);
        }
        let next_muted = muted && next <= 0.0;
        if a.set_volume(next).is_ok() {
            self.on_volume(next, next_muted);
        }
    }

    pub(super) fn volume_tip(&self) -> String {
        let name = self.output_name.as_deref().unwrap_or("Speakers");
        match self.volume {
            Some((_level, true)) => format!("{name}: Muted"),
            Some((level, false)) => format!("{name}: {}%", (level.clamp(0.0, 1.0) * 100.0).round() as i32),
            None => "No audio output device".into(),
        }
    }

    /// Redraws only when the battery changed (its cell can come or go).
    pub(super) fn refresh_battery(&mut self) {
        let now = crate::controls::system::battery();
        if now != self.battery {
            self.battery = now;
            self.redraw_all();
        }
    }
}
