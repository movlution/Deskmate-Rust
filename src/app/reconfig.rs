//! Applying the config and what follows from it: hotkeys, sources, the
//! island's colours from the wallpaper or music, starting with Windows.

use super::*;
use crate::window::hotkeys::Hotkey;

/// A config update that changes the visual/input owner of the Notch. A
/// captured slider remembers a DIP rectangle, not just its action, so even
/// equal-size profile switches invalidate a pending gesture. Unrelated
/// changes must not interrupt editing or pointer input.
fn notch_visual_boundary(previous:&Config,next:&Config)->bool {
    previous.theme_profile_id()!=next.theme_profile_id()
        || previous.island!=next.island
        || previous.taskbar.speed!=next.taskbar.speed
        || previous.notch_arcade_ace()!=next.notch_arcade_ace()
        || previous.notch_theme()!=next.notch_theme()
        || previous.panels!=next.panels
}

fn wants_app_raw_keyboard(caps_lock: bool, hook_owns_raw: bool, hook_active: bool) -> bool {
    // Never register keyboard raw input in-process while WH_KEYBOARD_LL is active:
    // Windows skips WH_KEYBOARD_LL when an own-process window is foreground if
    // the same process owns a keyboard Raw Input device.
    caps_lock && !hook_owns_raw && !hook_active
}

fn search_key(enabled: bool, paused: bool, presence: Presence, configured: Hotkey) -> Hotkey {
    if enabled && can_open_tab(paused, presence) { configured } else { Hotkey::default() }
}

#[cfg(test)]
mod shortcut_tests {
    use super::*;

    #[test]
    fn b04_search_releases_alt_space_while_hidden_paused_or_disabled() {
        let key = Hotkey::parse("alt+space").unwrap();
        assert_eq!(search_key(true, false, Presence::Normal, key), key);
        assert_eq!(search_key(true, true, Presence::Normal, key), Hotkey::default());
        assert_eq!(search_key(true, false, Presence::Hidden, key), Hotkey::default());
        assert_eq!(search_key(false, false, Presence::Normal, key), Hotkey::default());
        assert!(!wants_app_raw_keyboard(false, false, false));
        assert!(wants_app_raw_keyboard(true, false, false));
        assert!(!wants_app_raw_keyboard(true, true, false));
        assert!(!wants_app_raw_keyboard(true, false, true));
        assert!(!wants_app_raw_keyboard(true, true, true));
        assert!(!wants_app_raw_keyboard(false, true, true));
    }
}

impl App {
    /// Synchronizes keyboard `RIDEV_INPUTSINK` raw-input ownership:
    /// whenever `WH_KEYBOARD_LL` is active, raw keyboard capture stays in the
    /// out-of-process `--raw-keyboard` helper spawned by `keyhook-hub`
    /// (forwarding Caps Lock edges asynchronously via `WM_APP_CAPS_LOCK`); `App`
    /// registers in-process raw input ONLY when `caps_lock` popups are enabled
    /// and no `WH_KEYBOARD_LL` hook is active.
    pub(super) fn sync_raw_keyboard(&mut self) {
        let caps_lock = self.cfg.has_confirmed_text() && self.cfg.current.popups.caps_lock;
        let hook_owns_raw = crate::platform::keyhook::owns_raw_input();
        let hook_active = crate::platform::keyhook::is_active();
        crate::platform::keyhook::set_caps_lock_target(
            (caps_lock && hook_owns_raw).then_some((self.hwnd(), crate::events::WM_APP_CAPS_LOCK)),
        );
        let want_app_raw = wants_app_raw_keyboard(caps_lock, hook_owns_raw, hook_active);
        if want_app_raw != self.caps_registered {
            if want_app_raw {
                self.caps_registered = sources::register_caps_lock(self.hwnd()).is_ok();
            } else {
                sources::unregister_caps_lock();
                self.caps_registered = false;
            }
        }
        self.update_foreground_watch();
    }

    /// Starts/stops popup sources to match `popups.*` flags.
    pub(super) fn update_sources(&mut self) {
        if !self.cfg.has_confirmed_text() {
            // In the startup fallback there are no saved opt-ins yet. Do not
            // start background sources, claim hotkeys, or contact the updater,
            // while keeping the keyhook watchdog active if any hook is live.
            self.sync_raw_keyboard();
            return;
        }
        let p = self.cfg.current.popups.clone();
        let hwnd = self.hwnd();
        let t = &self.cfg.current.taskbar;
        if p.volume || p.mic || ((t.enabled || t.preview) && (t.mic || t.sound)) {
            if self.audio.is_none() {
                self.audio = AudioWatch::new(self.tx.clone()).inspect_err(|e| log::debug(&format!("audio watch failed: {e}"))).ok();
            }
        } else {
            self.audio = None;
        }
        if p.brightness && self.brightness.is_none() {
            self.brightness_primed = false;
            self.brightness = sources::register_brightness(hwnd);
        } else if !p.brightness {
            if let Some(h) = self.brightness.take() {
                sources::unregister_brightness(h);
            }
        }
        if p.bluetooth {
            if self.bluetooth.is_none() {
                self.bluetooth = BluetoothWatch::new(self.tx.clone()).inspect_err(|e| log::debug(&format!("bluetooth watch failed: {e}"))).ok();
            }
        } else {
            self.bluetooth = None;
        }
        if p.volume {
            if self.volume_keys.is_none() {
                self.volume_keys = VolumeKeys::start().inspect_err(|e| log::debug(e)).ok();
            }
        } else {
            self.volume_keys = None;
        }
        self.update_volume_keys();
        self.update_daily();
        update::sync(self.cfg.current.general.updates, &self.tx);
        self.update_hotkeys();
        if !self.cfg.current.preview.enabled {
            self.preview = None;
        } else if self.preview.is_none() {
            self.preview = Some(Preview::start(self.tx.clone(), TIMER_PREVIEW,self.cfg.current.taskbar.speed.pace()));
        }
        self.sync_raw_keyboard();
        self.sync_preview_visual_theme();
    }

    pub(super) fn sync_preview_visual_theme(&mut self){
        if let Some(preview)=&mut self.preview{
            preview.sync_visual_theme(&self.dev,self.cfg.current.active_theme(),self.cfg.current.taskbar.speed.pace());
        }
    }

    /// Asks Windows for the keys in the settings.
    pub(super) fn update_hotkeys(&mut self) {
        let hwnd = self.hwnd();
        let mut refused = Vec::new();
        for job in JOBS {
            let has = |id| self.panels.iter().any(|p| p.id() == id);
            let key = match job {
                // B04: give Windows its own Alt+Space back if Search cannot open.
                Job::Search => search_key(has(PanelId::Search), self.paused, self.presence, self.cfg.current.search.key),
                Job::Screenshot if has(PanelId::Tools) => self.cfg.current.screenshots.key,
                Job::Notch if can_open_tab(self.paused, self.presence) => crate::window::hotkeys::Hotkey::parse("ctrl+alt+space").unwrap_or_default(),
                _ => Default::default(),
            };
            if !self.hotkeys.set(hwnd, job, key) {
                refused.push(key);
            }
        }
        for key in self.refused.note(&refused) {
            self.push_popup(PopupKind::Error(trf("{} is taken by another app. Pick other keys in Settings, Tabs.", &[&key])));
        }
        unsafe {
            match self.refused.wait() {
                Some(ms) => {
                    SetTimer(Some(hwnd), TIMER_KEYS, ms, None);
                }
                None => {
                    let _ = KillTimer(Some(hwnd), TIMER_KEYS);
                }
            }
        }
    }

    /// Looks for the picture of the day now and then while that is on.
    fn update_daily(&mut self) {
        let from = self.cfg.current.wallpapers.section();
        if from == self.daily_from {
            return;
        }
        self.daily_from = from;
        unsafe {
            if from.is_some() {
                SetTimer(Some(self.hwnd()), TIMER_DAILY, DAILY_MS, None);
                self.tx.send(AppEvent::DailyWallpaper);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_DAILY);
            }
        }
    }

    /// The volume keys are ours exactly while the notch would show their
    /// popup; otherwise Windows handles them and shows its own.
    pub(super) fn update_volume_keys(&self) {
        let shows = self.cfg.current.popups.volume && !self.paused && self.presence != Presence::Hidden && self.size != SizeClass::Expanded;
        volume_keys::set_taking(shows && self.volume_keys.is_some());
    }

    /// Editors can briefly remove or lock the file while saving. Retry a few times.
    pub(super) fn reload_config(&mut self) {
        self.config_retries = CONFIG_READ_RETRIES;
        self.try_reload_config();
    }

    pub(super) fn retry_config(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_CONFIG_RETRY);
        }
        if self.config_retries != 0 {
            self.config_retries -= 1;
            self.try_reload_config();
        }
    }

    fn try_reload_config(&mut self) {
        let previous=self.cfg.current.clone();
        match self.cfg.reload_file(config::read_text()) {
            Err(error) => self.config_failed(error),
            Ok(changed) => {
                self.config_retries = 0;
                if let Some(previous) = self.config_error.take() {
                    let previous = previous.to_string();
                    self.waiting.retain(|kind| !matches!(kind, PopupKind::Error(text) if text == &previous));
                }
                if changed {
                    self.apply_config(&previous);
                    self.apply_autostart();
                    self.look_at_wallpaper(false);
                }
            }
        }
    }

    pub(super) fn config_failed(&mut self, error: config::ReloadError) {
        let error = match error {
            config::ReloadError::Read(error) => {
                log::debug(&format!("can't read config.toml: {error}"));
                if self.config_retries != 0 && unsafe { SetTimer(Some(self.hwnd()), TIMER_CONFIG_RETRY, CONFIG_RETRY_MS, None) } != 0 {
                    return;
                }
                config::ConfigError { line: None, message: tr("Couldn't read the settings file.").into() }
            }
            config::ReloadError::Parse(error) => {
                self.config_retries = 0;
                error
            }
        };
        if self.config_error.as_ref() != Some(&error) {
            self.config_error = Some(error.clone());
            self.on_event(AppEvent::ConfigError(error));
        }
    }

    /// The desktop's picture has other colours: the config means them now.
    pub(super) fn on_wallpaper_colours(&mut self) {
        let previous=self.cfg.current.clone();
        if self.cfg.refresh_wallpaper_theme() {
            self.apply_config(&previous);
        }
        crate::settings::window::reread();
    }

    /// Looks whether the island's colours still are the desktop's.
    pub(super) fn look_at_wallpaper(&self, changed: bool) {
        if self.cfg.current.theme == config::WALLPAPER_THEME {
            crate::wallpaper::colours::look(changed, self.tx.clone());
        }
    }

    pub(super) fn apply_autostart(&self) {
        if let Err(e) = crate::autostart::apply(self.cfg.current.general.start_with_windows) {
            log::debug(&format!("start with windows failed: {e}"));
        }
    }

    /// The island's theme, its tint leaning towards the music's colour
    /// while it plays (with that option on).
    fn island_theme(&self) -> crate::config::Theme {
        let theme = self.cfg.current.notch_theme();
        let theme = match self.tinted {
            Some(c) => crate::config::Theme { tint: crate::render::music_tint(theme.tint, c), ..theme },
            None => theme,
        };
        if self.solid_now { solid_of(theme) } else { theme }
    }

    pub(super) fn refresh_windows_accent(&mut self) {
        let previous=self.cfg.current.notch_theme();
        if self.cfg.refresh_accent() {
            if previous!=self.cfg.current.notch_theme(){
                // System colour-only changes leave pointer geometry alone.
                // Do retire visual receipts using the superseded pigment.
                self.retire_notch_decorations();
                self.sync_motion_pace();
            }
            self.set_island_theme();
            if !self.taskbar_released {
                taskbar::update_palette(self.cfg.current.island_dock_theme());
            }
            self.redraw();
            self.redraw_notes_window(false);
            self.redraw_todo_window(false);
            self.redraw_taskmgr_window();
            self.sync_preview_visual_theme();
            crate::settings::window::reread();
        }
    }

    pub(super) fn set_island_theme(&mut self) {
        if let Err(e) = self.visual.set_theme(&self.island_theme()) {
            log::debug(&format!("theme failed: {e}"));
        }
        self.sync_notch_arcade_chrome();
    }

    /// Optional decorative chrome does not own the Notch's input or lifecycle.
    pub(super) fn sync_notch_arcade_chrome(&mut self) {
        if let Err(e) = self.visual.set_notch_arcade(self.cfg.current.notch_arcade_ace(), self.monitor.scale, crate::config::Rgba(210, 171, 106, 255)) {
            log::debug(&format!("Notch chrome failed: {e}"));
        }
    }

    /// Tints the island with the playing music's colour, or stops.
    pub(super) fn follow_music_colour(&mut self, live: Option<crate::config::Rgba>) {
        let want = music_colour(live, self.cfg.current.music.tint, self.size);
        let solid = solid_closed(self.cfg.current.island.solid, self.size);
        if want != self.tinted || solid != self.solid_now {
            self.tinted = want;
            self.solid_now = solid;
            self.set_island_theme();
        }
    }

    pub(super) fn sync_motion_pace(&mut self) {
        self.visual.set_pace(self.cfg.current.taskbar.speed.pace());
        for panel in &mut self.panels { panel.set_motion_pace(self.cfg.current.taskbar.speed.pace()); }
    }

    fn retire_notch_decorations(&mut self){
        self.clear_notch_ack();
        // Retire a previous palette's hover immediately, not with its
        // own outgoing ink during the next theme's first frame.
        let _=self.visual.set_notch_highlight(None,0.0,Rgba(0,0,0,0),false);
        self.popups.discard_celebrations();
        let _=self.visual.finish_notch_decorations();
    }

    /// Cancel previous-theme input/visual ownership without closing a panel,
    /// changing keyboard focus, or mutating its editor draft.
    pub(super) fn retire_notch_visual_boundary(&mut self){
        self.cancel_click_open();
        self.cancel_pointer_interaction();
        self.retire_notch_decorations();
    }

    fn apply_config(&mut self, previous:&Config) {
        if notch_visual_boundary(previous,&self.cfg.current){
            self.retire_notch_visual_boundary();
        }
        // Before the tabs may change places.
        self.finish_switch();
        self.sync_motion_pace();
        // Settings may have switched it already; the words are drawn again below.
        if crate::i18n::apply(&self.cfg.current.general.language) {
            // Changed in the file: an open Settings window follows too.
            crate::settings::window::reread();
        } else {
            // Use the config we actually accepted. An external theme switch
            // must retire stale visual gestures even when dimensions match.
            crate::settings::window::sync_accepted_config(&self.cfg.current);
        }
        self.set_island_theme();
        crate::calendar::feeds::sync(&self.cfg.current.calendar, &self.tx);
        self.tray.set_shown(self.cfg.current.general.show_tray_icon);
        let cfg = &self.cfg.current;
        // After emergency restore, do not hide Windows' bar again until the file
        // records "off". This also lets a later explicit off/on re-enable the dock.
        self.taskbar_released &= cfg.taskbar.enabled;
        if !self.taskbar_released {
            taskbar::sync(cfg, &self.dev, &self.tx);
        }
        self.sync_theme_surfaces();
        let cfg = &self.cfg.current;
        let mut new_order = panel_ids(cfg);
        let old_order: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
        if !new_order.contains(&PanelId::Notes)
            && let Some(index) = old_order.iter().position(|id| *id == PanelId::Notes)
            && !self.notes_can_leave()
        {
            // The setting is recorded, but the current instance must keep a
            // draft the worker couldn't save. Reevaluate on later config edits.
            new_order.insert(index.min(new_order.len()), PanelId::Notes);
        }
        if !new_order.contains(&PanelId::Todo)
            && let Some(index) = old_order.iter().position(|id| *id == PanelId::Todo)
            && !self.panels[index].prepare_remove()
        {
            new_order.insert(index.min(new_order.len()), PanelId::Todo);
            self.show_action_error(tr("Todo has an unsaved draft. Save or cancel it first.").into());
        }
        if new_order != old_order {
            if !new_order.contains(&PanelId::Todo) { self.close_todo_window(); }
            if new_order.iter().all(|id| self.is_detached(*id)) && self.size == SizeClass::Expanded { self.collapse(); }
            if !new_order.contains(&PanelId::Notes) {
                self.close_notes_window();
            } else if new_order == [PanelId::Notes] && self.notes_window_open() && self.size == SizeClass::Expanded {
                // Do not attach the full model to the fallback compact tab
                // just because every other tab was disabled by the config.
                self.collapse();
            }
            let active_id = old_order.get(self.active).copied();
            let (active, same) = compact_panel_after_reload(&new_order, active_id, self.notes_window_open(), self.todo_window_open());
            let mut old = std::mem::take(&mut self.panels);
            if new_order.contains(&PanelId::Todo)
                && let Some(p) = self.desktop_todo.take()
            {
                old.push(Box::new(p));
            }
            if new_order.contains(&PanelId::Notes)
                && let Some(p) = self.desktop_notes.take()
            {
                old.push(Box::new(p));
            }
            if new_order.contains(&PanelId::Calendar)
                && let Some(p) = self.desktop_calendar.take()
            {
                old.push(Box::new(p));
            }
            self.panels = arrange_panels(&new_order, old, &self.tx);
            for panel in &mut self.panels { panel.set_motion_pace(self.cfg.current.taskbar.speed.pace()); }
            self.active = active;
            if self.size == SizeClass::Expanded && !same {
                self.with_active(|p, ctx| p.on_open(ctx));
            }
        }
        self.update_foreground_watch();
        self.tell_tabs();
        self.route_to_panels(&AppEvent::ConfigChanged);
        // refresh_monitor selects the new output before evaluating its
        // fullscreen presence, sizing the notch, or showing it.
        self.refresh_monitor();
        self.update_sources();
        self.redraw();
        self.redraw_notes_window(true);
        self.redraw_todo_window(true);
        self.sync_desktop_productivity(true);
    }
}

/// An active detached Notes model must never be drawn by the compact Notch as
/// a fallback when the current compact panel disappears in a config reload.
fn compact_panel_after_reload(order: &[PanelId], previous: Option<PanelId>, notes_detached: bool, todo_detached: bool) -> (usize, bool) {
    let eligible = |id| (!notes_detached || id != PanelId::Notes) && (!todo_detached || id != PanelId::Todo);
    if let Some(stays) = previous.filter(|id| eligible(*id)).and_then(|id| order.iter().position(|p| *p == id)) {
        (stays, true)
    } else {
        // apply_config already closed the compact surface if only the
        // detached Notes panel is left, so zero is then just a dormant index.
        (order.iter().position(|id| eligible(*id)).unwrap_or(0), false)
    }
}

#[cfg(test)]
mod reload_tests {
    use super::*;
    #[test]
    fn canonical_visual_boundary_retires_stale_gesture_even_at_same_size(){
        let balatro=config::parse("theme=\"balatro\"").unwrap();
        let glass=config::parse("theme=\"glass\"").unwrap();
        assert_eq!(balatro.island.expanded_w,glass.island.expanded_w);
        assert!(notch_visual_boundary(&balatro,&glass));
        assert!(notch_visual_boundary(&glass,&balatro));
        assert!(!notch_visual_boundary(&balatro,&balatro));
        let mut unrelated=balatro.clone();
        unrelated.general.updates=!unrelated.general.updates;
        assert!(!notch_visual_boundary(&balatro,&unrelated));
        let mut width=balatro.clone();
        width.island.expanded_w+=20.0;
        assert!(notch_visual_boundary(&balatro,&width));
        let mut speed=balatro.clone();
        speed.taskbar.speed=crate::config::BarSpeed::Calm;
        assert!(notch_visual_boundary(&balatro,&speed));
    }
    #[test]
    fn replacing_the_active_compact_tab_never_reattaches_open_full_notes() {
        let order = [PanelId::Notes, PanelId::Calendar, PanelId::Music];
        assert_eq!(compact_panel_after_reload(&order, Some(PanelId::Tools), true, false), (1, false));
        assert_eq!(compact_panel_after_reload(&order, Some(PanelId::Notes), true, false), (1, false));
        assert_eq!(compact_panel_after_reload(&order, Some(PanelId::Music), true, false), (2, true));
        assert_eq!(compact_panel_after_reload(&order, Some(PanelId::Tools), false, false), (0, false));
        assert_eq!(compact_panel_after_reload(&[PanelId::Notes], Some(PanelId::Tools), true, false), (0, false));
        let both = [PanelId::Notes, PanelId::Todo, PanelId::Calendar];
        assert_eq!(compact_panel_after_reload(&both, Some(PanelId::Todo), true, true), (2,false));
        assert_eq!(compact_panel_after_reload(&both, Some(PanelId::Todo), true, false), (1,true));
    }
}
