//! A short, cancellable Casino prelude for a known minimized app. The
//! renderer owns only pixels; this lifecycle posts the ordinary Windows
//! action exactly once, and falls back to Windows without the effect.

use windows::Win32::Foundation::HWND;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::{
    Host, WindowEffect,
    title_motion::{Motion, ReopenToken, TitleMotion},
};
use crate::layout::RectI;
use crate::taskbar::{
    bar::BarHit,
    geometry::Side,
    hide::Place,
    tasks::Group,
    window_motion::{self, Anchor, Frame, Identity, Sample, State},
    winwatch,
};

pub(super) const TIMER: usize = 26;
const TICK_MS: u32 = 20;
const READY_MARGIN_MS: u64 = 20;
const MAX_PRELUDE_MS: u64 = 625;
const NATIVE_CONFIRM_MS: u64 = 360;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Gate {
    Prelude,
    Issued,
    Finished,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Step {
    Wait,
    ShowWithHandoff,
    ShowPlain,
    Finish,
    Cancel,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Signals {
    pub identity_ok: bool,
    pub context_ok: bool,
    pub still_minimized: bool,
    pub visual_ok: bool,
    pub ready: bool,
    pub timeout: bool,
    pub stable_native_frame: bool,
}

impl Gate {
    pub(super) fn advance(&mut self, s: Signals) -> Step {
        let next = match *self {
            Self::Finished => Step::Cancel,
            _ if !s.identity_ok || !s.context_ok => Step::Cancel,
            Self::Prelude if !s.still_minimized => Step::Cancel,
            Self::Prelude if s.timeout || !s.visual_ok => Step::ShowPlain,
            Self::Prelude if s.ready => Step::ShowWithHandoff,
            Self::Issued if s.timeout || !s.visual_ok => Step::Cancel,
            Self::Issued if s.stable_native_frame => Step::Finish,
            _ => Step::Wait,
        };
        match next {
            Step::ShowWithHandoff => *self = Self::Issued,
            Step::ShowPlain | Step::Finish | Step::Cancel => *self = Self::Finished,
            Step::Wait => {}
        }
        next
    }
}

pub(super) struct Pending {
    pub(super) window: isize,
    identity: Identity,
    origin: Launcher,
    previous_front: Option<isize>,
    notes_epoch: Option<u64>,
    predicted: Frame,
    token: ReopenToken,
    gate: Gate,
    expires: u64,
    ready_at: Option<u64>,
    candidate: Option<Sample>,
}

#[derive(Clone, Copy)]
struct Launcher {
    anchor: Anchor,
    side: Side,
    screen: RectI,
    scale: f32,
}

impl Launcher {
    fn still_on_output(self, side: Side, screen: RectI, scale: f32) -> bool {
        self.side == side && self.screen == screen && (self.scale - scale).abs() < 0.001
    }
}

pub(super) fn click_origin(click: Option<RectI>, actual: RectI, screen: RectI) -> Option<RectI> {
    let rect = click.unwrap_or(actual);
    (rect.width() >= 3
        && rect.height() >= 3
        && rect.overlaps(&actual)
        && rect.left >= screen.left
        && rect.top >= screen.top
        && rect.right <= screen.right
        && rect.bottom <= screen.bottom)
        .then_some(rect)
}

fn now() -> u64 {
    unsafe { GetTickCount64() }
}

fn same_output(a: Frame, b: Frame) -> bool {
    a.screen == b.screen && (a.scale - b.scale).abs() < 0.001
}

fn exact_predicted(predicted: Frame, actual: Frame) -> bool {
    // A held opaque plate is safe only over the exact verified pixels.
    same_output(predicted, actual) && predicted.rect == actual.rect
}

fn ready_after_margin(since: &mut Option<u64>, at: u64, committed: bool) -> bool {
    if !committed {
        *since = None;
        return false;
    }
    at.saturating_sub(*since.get_or_insert(at)) >= READY_MARGIN_MS
}

fn notes_epoch(w: isize) -> Option<u64> {
    crate::window::notes::open_generation(HWND(w as *mut _))
}

/// Generic external HWNDs retain their historical focus helper; Notes must never inject
/// input, switch desktops, or re-focus a stale/recycled document when Windows denies activation.
fn activate_expected(w:isize, expected:Option<u64>) {
    let hwnd=HWND(w as *mut _);
    if let Some(epoch)=expected {
        if notes_epoch(w)!=Some(epoch) { return; }
        use windows::Win32::UI::WindowsAndMessaging::{ShowWindow,SetForegroundWindow,SW_RESTORE};
        if winwatch::is_minimized(w) { unsafe { let _=ShowWindow(hwnd,SW_RESTORE); } }
        if notes_epoch(w)==Some(epoch) { unsafe{let _=SetForegroundWindow(hwnd);} }
    } else if !crate::window::notes::owns(hwnd) { winwatch::activate(w); }
}

fn relevant_front(_w: isize, epoch: Option<u64>) -> Option<isize> {
    if epoch.is_some() {
        // Include Settings/Notch/another same-process owner as a real focus change.
        return window_motion::root_foreground();
    }
    window_motion::external_foreground()
}

fn focus_allowed(front: Option<isize>, original: Option<isize>, target: isize) -> bool {
    front.is_none() || front == original || front == Some(target)
}

impl Host {
    fn open_effect_enabled(&self) -> bool {
        self.cfg.window_effect == WindowEffect::Casino && self.motion && crate::window::motion::enabled()
    }

    fn launcher(&self, source: usize, key: &str, click: Option<RectI>) -> Option<Launcher> {
        let b = self.bars.get(source).filter(|b| b.hiding.place() == Place::Out)?;
        let index = self.bar_groups(source).iter().position(|g| g.key == key)?;
        // Validate the actual group/cell while handling the click. Never
        // substitute "More" or move an origin to another app after redraw.
        let actual = b.part_on_screen(BarHit::Task(index))?;
        let (screen, scale) = (b.monitor.rect, b.monitor.scale);
        let rect = click_origin(click, actual, screen)?;
        Some(Launcher { anchor: Anchor { bar: b.hwnd.0 as isize, rect }, side: b.side, screen, scale })
    }

    fn notes_launcher(&self, source: usize, click: Option<RectI>) -> Option<Launcher> {
        let b = self.bars.get(source).filter(|b| b.hiding.place() == Place::Out)?;
        let actual = b.part_on_screen(BarHit::Notes)?;
        let screen = b.monitor.rect;
        let rect = click_origin(click, actual, screen)?;
        Some(Launcher { anchor: Anchor { bar: b.hwnd.0 as isize, rect }, side:b.side, screen, scale:b.monitor.scale })
    }

    pub(in crate::taskbar) fn cancel_owned_open(&mut self, w: isize) {
        if self.card.open.as_ref().is_some_and(|p| p.window == w) { self.cancel_open_motion(); }
    }

    pub(in crate::taskbar) fn owned_notes_dock(&mut self, hwnd: HWND, generation:u64, source:isize, kind:crate::taskbar::NotesDockMotion) -> bool {
        use crate::taskbar::NotesDockMotion as Op;
        let w = hwnd.0 as isize;
        if notes_epoch(w) != Some(generation) { return false }
        if !crate::window::notes::owns_custom_motion(hwnd) {
            self.cancel_owned_open(w);
            self.retire_notes_effects();
            return false; // caller falls back to the real native state change
        }
        let index = self.bar_index(HWND(source as *mut _));
        let origin = index.and_then(|i| self.notes_launcher(i, None));
        match kind {
            Op::Launched => {
                self.retire_notes_effects();
                self.sample_owned_notes(w,generation);
                if self.open_effect_enabled() && let Some(origin) = origin {
                    self.cancel_open_motion();
                    self.play_local_open(origin);
                    self.card.notes_local = true;
                    #[cfg(test)]
                    if self.card.local_open.as_ref().is_some_and(|v| unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(v.overlay_hwnd()) }.as_bool()) {
                        crate::taskbar::notes_dock_fixture::record("launch",w,origin.anchor.rect);
                    }
                } else if let (Some(i), Some(o)) = (index, origin) { self.owned_glide(w, i, o.anchor.rect, None, true); }
                false
            }
            Op::Restore => {
                if !winwatch::is_minimized(w) { return false }
                self.retire_notes_effects();
                if self.open_effect_enabled() && let Some(i) = index {
                    self.focus_with_casino(w,i,None);
                    #[cfg(test)]
                    if let Some(o) = origin && (self.card.open.as_ref().is_some_and(|p| p.window == w)
                        || self.card.local_open.as_ref().is_some_and(|v| unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(v.overlay_hwnd()) }.as_bool())) {
                        crate::taskbar::notes_dock_fixture::record("restore",w,o.anchor.rect);
                    }
                    true
                } else {
                    // For Glide, wait until the same window has actually restored before acknowledging.
                    if self.cfg.window_effect == WindowEffect::Glide { self.note_owned_restore_source(w,generation,origin.map(|o|o.anchor)); }
                    false
                }
            }
            Op::Minimize => {
                self.cancel_owned_open(w);
                self.retire_notes_effects();
                self.owned_notes_minimize_intent(w,generation,origin.map(|o|o.anchor));
                false
            }
        }
    }

    fn launcher_for_window(&self, window: isize, source: usize, click: Option<RectI>) -> Option<Launcher> {
        if notes_epoch(window).is_some() { return self.notes_launcher(source, click) }
        let key = &self.tasks.groups()[self.tasks.group_of(window)?].key;
        self.launcher(source, key, click)
    }

    pub(super) fn focus_with_casino(&mut self, window: isize, source: usize, click: Option<RectI>) {
        let epoch = notes_epoch(window);
        let minimized = winwatch::is_minimized(window);
        let origin = if self.open_effect_enabled() && minimized && !window_motion::owned_foreground(window) { self.launcher_for_window(window, source, click) } else { None };
        if self.stage_reopen(window, origin) {
            return;
        }
        // A native dispatch is still immediate whenever a trustworthy
        // window-sized handoff couldn't be staged. Focusing a window that
        // is already visible doesn't imply an Open animation.
        activate_expected(window,epoch);
        if let Some(origin) = origin {
            self.play_local_open(origin);
            self.card.notes_local = epoch.is_some();
        }
    }

    fn play_local_open(&mut self, origin: Launcher) {
        self.card.notes_local = false;
        // A later native Minimize/Resize must not replace the cue before
        // its first frame. Neither layer captures app pixels or focus.
        if self.card.local_open.is_none() {
            match TitleMotion::new(&self.dev) {
                Ok(visual) => self.card.local_open = Some(visual),
                Err(e) => {
                    crate::log::debug(&format!("dock-local reopen cue unavailable: {e}"));
                    return;
                }
            }
        }
        if let Some(visual) = &mut self.card.local_open
            && let Err(e) = visual.play_local_open(&self.dev, &self.text, &self.theme, origin.anchor.rect, origin.screen, origin.side, origin.scale, crate::taskbar::pace())
        {
            visual.hide();
            crate::log::debug(&format!("dock-local reopen cue failed: {e}"));
        }
    }

    fn clear_open_timer(&self, p: &Pending) {
        let _ = unsafe { KillTimer(Some(HWND(p.origin.anchor.bar as *mut _)), TIMER) };
    }

    fn hide_pending_overlay(&mut self, p: &Pending) {
        if let Some(native) = &mut self.card.native {
            native.cancel_reopen(&p.token);
        }
    }

    pub(in crate::taskbar) fn cancel_open_motion(&mut self) {
        if let Some(p) = self.card.open.take() {
            self.clear_open_timer(&p);
            self.hide_pending_overlay(&p);
        }
    }

    pub(in crate::taskbar) fn open_foreground_changed(&mut self) {
        if self.card.open.as_ref().is_some_and(|p| !focus_allowed(relevant_front(p.window, p.notes_epoch), p.previous_front, p.window) || window_motion::owned_foreground(p.window)) {
            self.cancel_open_motion();
        }
    }

    /// If accessibility, display layout or the dock itself changes while a
    /// click is waiting, release it natively only if the same target still
    /// owns the intent and the user has not moved to another foreground app.
    pub(in crate::taskbar) fn release_open_motion(&mut self) {
        if let Some(p) = self.card.open.take() {
            self.clear_open_timer(&p);
            self.hide_pending_overlay(&p);
            if p.gate == Gate::Prelude
                && p.notes_epoch == notes_epoch(p.window)
                && focus_allowed(relevant_front(p.window,p.notes_epoch), p.previous_front, p.window)
                && !window_motion::owned_foreground(p.window)
                && window_motion::snapshot(p.window).is_some_and(|s| s.identity == p.identity && s.state == State::Minimized)
            {
                activate_expected(p.window,p.notes_epoch);
            }
        }
    }

    /// true: the activation was accepted by the timed reveal, or has
    /// already been sent for this same pending click.
    fn stage_reopen(&mut self, window: isize, origin: Option<Launcher>) -> bool {
        if self.card.open.as_ref().is_some_and(|p| p.window == window) {
            let p = self.card.open.take().expect("same pending window");
            self.clear_open_timer(&p);
            self.hide_pending_overlay(&p);
            // A reused HWND is a new request, not a duplicate of this one.
            if p.notes_epoch != notes_epoch(window) || !window_motion::same_identity(window, p.identity) {
                return false;
            }
            // A second explicit click fast-forwards, but cannot double-post.
            if p.gate == Gate::Prelude && window_motion::snapshot(window).is_some_and(|s| s.identity == p.identity && s.state == State::Minimized) {
                activate_expected(window,p.notes_epoch);
                return true;
            }
            return p.gate != Gate::Prelude;
        }
        self.cancel_open_motion();
        let Some(origin) = origin else { return false };
        let Some((identity, predicted)) = self.trusted_minimized_frame(window) else { return false };
        let Launcher { anchor: Anchor { bar, rect }, side, screen, scale } = origin;
        if predicted.screen != screen || (predicted.scale - scale).abs() >= 0.001 {
            return false;
        }
        let notes_epoch = notes_epoch(window);
        let previous_front = relevant_front(window, notes_epoch).or(self.front);
        if self.card.native.is_none() {
            match TitleMotion::new(&self.dev) {
                Ok(native) => self.card.native = Some(native),
                Err(e) => {
                    crate::log::debug(&format!("window reopen cue unavailable: {e}"));
                    return false;
                }
            }
        }
        let Some(native) = &mut self.card.native else { return false };
        if self.card.notes_lane == Some(native.overlay_hwnd()) { self.card.notes_lane = None; }
        let motion = Motion::Open { to: predicted.rect, dock: rect, side };
        let token = match native.prepare_reopen(&self.dev, &self.text, &self.theme, motion, screen, scale, crate::taskbar::pace()) {
            Ok(Some(token)) => token,
            Ok(None) => return false,
            Err(e) => {
                crate::log::debug(&format!("window reopen cue could not be staged: {e}"));
                return false;
            }
        };
        let expires = now() + token.timeout_ms().min(MAX_PRELUDE_MS);
        if unsafe { SetTimer(Some(HWND(bar as *mut _)), TIMER, TICK_MS, None) } == 0 {
            native.cancel_reopen(&token);
            return false;
        }
        if let Some(visual) = &self.card.local_open {
            visual.hide();
        }
        self.card.open = Some(Pending { window, identity, origin, previous_front, notes_epoch, predicted, token, gate: Gate::Prelude, expires, ready_at: None, candidate: None });
        true
    }

    pub(in crate::taskbar) fn launch_from_dock(&mut self, bar: Option<usize>, group: &Group, entry: String, fallback: Option<String>, click: Option<RectI>) {
        self.cancel_open_motion();
        let local = if self.open_effect_enabled() { bar.and_then(|i| self.launcher(i, &group.key, click)) } else { None };
        if self.cfg.window_effect != WindowEffect::Casino
            && let Some(i) = bar
        {
            self.start_card(i, group, super::Action::Launch, Vec::new());
        }
        // Cold launch has no destination yet. Dispatch it normally; the
        // optional cue acknowledges only the launcher click, not success.
        crate::taskbar::pins::launch_async(entry, fallback);
        if let Some(origin) = local {
            self.play_local_open(origin);
        }
    }

    pub(in crate::taskbar) fn open_motion_timer(&mut self, hwnd: HWND) {
        let Some(mut p) = self.card.open.take() else {
            let _ = unsafe { KillTimer(Some(hwnd), TIMER) };
            return;
        };
        if p.origin.anchor.bar != hwnd.0 as isize {
            self.card.open = Some(p);
            let _ = unsafe { KillTimer(Some(hwnd), TIMER) };
            return;
        }
        let at = now();
        let live = window_motion::snapshot(p.window);
        let identity_ok = live.is_some_and(|s| s.identity == p.identity) && p.notes_epoch == notes_epoch(p.window);
        let still_minimized = live.is_some_and(|s| s.state == State::Minimized);
        let front = relevant_front(p.window,p.notes_epoch);
        let context_ok = focus_allowed(front, p.previous_front, p.window) && !window_motion::owned_foreground(p.window);
        let output_ok = window_motion::current_output(p.window).is_some_and(|(rect, dpi)| p.predicted.screen == rect && (p.predicted.scale - dpi).abs() < 0.001);
        // The coordinates are a snapshot of the click, not a condition
        // for later hover, lens motion or automatic dock tucking.
        let anchor_ok = self.bars.iter().find(|b| b.hwnd == hwnd).is_some_and(|b| p.origin.still_on_output(b.side, b.monitor.rect, b.monitor.scale));
        let owned_motion = p.notes_epoch.is_none() || crate::window::notes::owns_custom_motion(HWND(p.window as *mut _));
        let visual_ok = self.open_effect_enabled() && owned_motion && output_ok && anchor_ok && !p.token.failed() && live.is_none_or(|s| s.state != State::Fullscreen);
        let ready = ready_after_margin(&mut p.ready_at, at, p.token.ready());

        let valid = live.filter(|s| matches!(s.state, State::Normal | State::Maximized) && s.frame.is_some_and(|f| same_output(p.predicted, f)));
        let settled = front == Some(p.window) && valid.is_some() && valid == p.candidate;
        let exact = valid.and_then(|s| s.frame).is_some_and(|frame| exact_predicted(p.predicted, frame));
        let stable_native_frame = settled && exact;
        // Even the first measured native frame can invalidate the matte.
        let visual_ok = visual_ok && (p.gate != Gate::Issued || valid.is_none() || exact);
        p.candidate = valid;
        let step = p.gate.advance(Signals { identity_ok, context_ok, still_minimized, visual_ok, ready, timeout: at >= p.expires, stable_native_frame });
        match step {
            Step::Wait => self.card.open = Some(p),
            Step::ShowWithHandoff => {
                p.expires = at + NATIVE_CONFIRM_MS;
                let (target,epoch) = (p.window,p.notes_epoch);
                self.card.open = Some(p);
                activate_expected(target,epoch);
            }
            Step::ShowPlain => {
                self.clear_open_timer(&p);
                self.hide_pending_overlay(&p);
                activate_expected(p.window,p.notes_epoch);
            }
            Step::Finish => {
                self.clear_open_timer(&p);
                if let Some(frame) = valid.and_then(|s| s.frame)
                    && let Some(native) = &mut self.card.native
                    && let Err(e) = native.finish_reopen(&self.dev, &p.token, frame.rect)
                {
                    native.cancel_reopen(&p.token);
                    crate::log::debug(&format!("window reopen handoff failed: {e}"));
                }
            }
            Step::Cancel => {
                self.clear_open_timer(&p);
                self.hide_pending_overlay(&p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid() -> Signals {
        Signals { identity_ok: true, context_ok: true, still_minimized: true, visual_ok: true, ..Signals::default() }
    }

    #[test]
    fn card_readiness_precedes_the_single_native_restore_and_fade() {
        let mut gate = Gate::Prelude;
        assert_eq!(gate.advance(valid()), Step::Wait);
        assert_eq!(gate.advance(valid()), Step::Wait);
        assert_eq!(gate.advance(Signals { ready: true, ..valid() }), Step::ShowWithHandoff);
        assert_eq!(gate.advance(Signals { ready: true, ..valid() }), Step::Wait);
        assert_eq!(gate.advance(Signals { still_minimized: false, stable_native_frame: true, ..valid() }), Step::Finish);
        assert_eq!(gate.advance(Signals { ready: true, ..valid() }), Step::Cancel);
    }

    #[test]
    fn failed_visuals_reduced_motion_monitor_loss_or_deadline_release_natively_once() {
        for s in [Signals { visual_ok: false, ..valid() }, Signals { timeout: true, ..valid() }] {
            let mut gate = Gate::Prelude;
            assert_eq!(gate.advance(s), Step::ShowPlain);
            assert_eq!(gate.advance(s), Step::Cancel);
        }
        let mut issued = Gate::Issued;
        assert_eq!(issued.advance(Signals { timeout: true, ..valid() }), Step::Cancel);
    }

    #[test]
    fn click_anchor_is_exact_but_only_output_identity_is_required_after_acceptance() {
        let screen = RectI { left: -1600, top: 0, right: 0, bottom: 1000 };
        let clicked = RectI { left: -402, top: 948, right: -356, bottom: 991 };
        let nudged_by_lens = RectI { left: -398, right: -351, ..clicked };
        assert_eq!(click_origin(Some(clicked), nudged_by_lens, screen), Some(clicked));
        assert_eq!(click_origin(None, nudged_by_lens, screen), Some(nudged_by_lens));
        let wrong_group = RectI { left: -505, right: -460, ..clicked };
        assert_eq!(click_origin(Some(wrong_group), nudged_by_lens, screen), None);
        assert_eq!(click_origin(Some(RectI { bottom: 1001, ..clicked }), nudged_by_lens, screen), None);
        let l = Launcher { anchor: Anchor { bar: 5, rect: clicked }, side: Side::Bottom, screen, scale: 1.25 };
        assert!(l.still_on_output(Side::Bottom, screen, 1.25));
        assert!(!l.still_on_output(Side::Left, screen, 1.25));
        assert!(!l.still_on_output(Side::Bottom, screen, 1.50));
        assert!(!l.still_on_output(Side::Bottom, RectI { left: -1920, ..screen }, 1.25));
    }

    #[test]
    fn ready_ack_gets_one_margin_and_a_bounded_native_fallback_never_double_dispatches() {
        let mut first = None;
        assert!(!ready_after_margin(&mut first, 338, true));
        assert!(!ready_after_margin(&mut first, 354, true));
        assert!(ready_after_margin(&mut first, 360, true));
        assert!(!ready_after_margin(&mut first, 380, false));
        assert!(!ready_after_margin(&mut first, 400, true));
        let mut gate = Gate::Prelude;
        assert_eq!(gate.advance(Signals { timeout: true, ..valid() }), Step::ShowPlain);
        assert_eq!(gate.advance(Signals { ready: true, ..valid() }), Step::Cancel);
    }

    #[test]
    fn handoff_rejects_a_changed_monitor_scale_or_materially_moved_frame() {
        let screen = crate::layout::RectI { left: -1600, top: 0, right: 0, bottom: 1000 };
        let rect = crate::layout::RectI { left: -1400, top: 15, right: -400, bottom: 800 };
        let f = Frame { rect, screen, scale: 1.25 };
        assert!(exact_predicted(f, f));
        assert!(!exact_predicted(f, Frame { rect: crate::layout::RectI { right: -398, ..rect }, ..f }));
        assert!(!exact_predicted(f, Frame { scale: 1.50, ..f }));
        assert!(!exact_predicted(f, Frame { screen: rect, ..f }));
    }

    #[test]
    #[ignore = "native compositor sequence for a self-owned fixture on an isolated desktop"]
    fn casino_commits_the_card_before_posting_restore() {
        use crate::{config::Theme, layout::RectI, render::device::RenderDevice, taskbar::geometry::Side, ui::painter::TextCache};
        use std::time::{Duration, Instant};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, IsIconic, IsWindowVisible, MSG, PM_REMOVE, PeekMessageW, SW_RESTORE, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE,
            ShowWindow, ShowWindowAsync, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
        };
        use windows::core::w;

        struct Window(HWND);
        impl Drop for Window {
            fn drop(&mut self) {
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }

        // Refuse even a manually invoked ignored test on the input desktop.
        use std::ffi::c_void;
        #[link(name = "user32")]
        unsafe extern "system" {
            fn GetThreadDesktop(thread: u32) -> *mut c_void;
            fn OpenInputDesktop(flags: u32, inherit: i32, access: u32) -> *mut c_void;
            fn CloseDesktop(desktop: *mut c_void) -> i32;
            fn GetUserObjectInformationW(object: *mut c_void, index: i32, data: *mut c_void, len: u32, needed: *mut u32) -> i32;
        }
        fn desktop_name(handle: *mut c_void) -> String {
            assert!(!handle.is_null(), "desktop query failed");
            let mut name = [0u16; 128];
            let mut bytes = 0;
            let ok = unsafe { GetUserObjectInformationW(handle, 2, name.as_mut_ptr().cast(), size_of_val(&name) as u32, &mut bytes) };
            assert_ne!(ok, 0, "desktop name query failed");
            String::from_utf16_lossy(&name[..name.iter().position(|c| *c == 0).unwrap_or(name.len())])
        }
        let expected = std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("must run in the isolated QA desktop");
        assert!(expected.starts_with("DotDeskmateQa-"));
        let own = unsafe { GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId()) };
        let input = unsafe { OpenInputDesktop(0, 0, 0x0001) };
        let input_name = desktop_name(input);
        let _ = unsafe { CloseDesktop(input) };
        assert_eq!(desktop_name(own), expected);
        assert_ne!(input_name, expected);

        let _queue = crate::ui_thread().expect("fixture dispatcher");
        let dev = RenderDevice::new().expect("fixture compositor");
        let monitor = crate::monitors::enumerate().into_iter().next().expect("fixture monitor");
        let s = monitor.rect;
        let x = s.left + 130;
        let y = s.top + 120;
        let shell = Window(
            unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("Deskmate fixture"), WS_OVERLAPPEDWINDOW, x, y, 560, 360, None, None, None, None) }
                .expect("fixture HWND"),
        );
        let hwnd = shell.0;
        let iconic = || unsafe { IsIconic(hwnd).as_bool() };
        let pump = || {
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        let raw = hwnd.0 as isize;
        let visible = window_motion::snapshot(raw).expect("fixture visible state");
        let frame = visible.frame.expect("fixture prior physical bounds");
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
        }
        assert!(iconic());
        let live = window_motion::snapshot(raw).expect("fixture minimized state");
        assert_eq!(
            window_motion::fixture_quick_reopen(visible, live, window_motion::current_output(raw).expect("fixture output")),
            Some(frame),
            "live first minimize need not wait for the observing timer to confirm it"
        );
        let dock = RectI { left: x, top: s.bottom - 52, right: x + 40, bottom: s.bottom - 12 };
        let mut overlay = TitleMotion::new(&dev).expect("card");
        let pace = if std::env::var("DESKMATE_QA_CALM").as_deref() == Ok("1") { 1.5 } else { 1.0 };
        let inject_late_ack = std::env::var("DESKMATE_QA_NATIVE_FALLBACK").as_deref() == Ok("1");
        let started = Instant::now();
        let token = overlay
            .prepare_reopen(&dev, &TextCache::default(), &Theme::default(), Motion::Open { to: frame.rect, dock, side: Side::Bottom }, s, frame.scale, pace)
            .expect("prepare card")
            .expect("valid card bounds");
        let staged = Instant::now();
        let mut gate = Gate::Prelude;
        let mut first_ready = None;
        let mut next_poll = TICK_MS as u64;
        let path = loop {
            pump();
            assert!(iconic(), "the app must remain minimized until native restore is permitted");
            let elapsed = staged.elapsed().as_millis() as u64;
            if elapsed < next_poll {
                continue;
            }
            next_poll = elapsed + u64::from(TICK_MS);
            let ready = ready_after_margin(&mut first_ready, elapsed, token.ready() && !inject_late_ack);
            let step = gate.advance(Signals { visual_ok: !token.failed(), ready, timeout: elapsed >= token.timeout_ms(), ..valid() });
            if step != Step::Wait {
                break step;
            }
        };
        assert_eq!(
            path,
            if inject_late_ack { Step::ShowPlain } else { Step::ShowWithHandoff },
            "ready_at={first_ready:?}, elapsed={:?}, deadline={}",
            staged.elapsed(),
            token.timeout_ms()
        );
        if path == Step::ShowPlain {
            overlay.cancel_reopen(&token);
            assert!(token.failed(), "fallback must remove the prepared visual");
        }
        // Cross-thread ShowWindowAsync posts to this self-owned HWND while
        // its owner intentionally isn't pumping, as for a busy application.
        // It never activates any desktop or injects input.
        let posted = started.elapsed();
        assert!(std::thread::spawn(move || unsafe { ShowWindowAsync(HWND(raw as *mut _), SW_RESTORE).as_bool() }).join().expect("owned async restore thread"));
        std::thread::sleep(Duration::from_millis(65));
        assert!(iconic(), "the queue has not delivered the one native dispatch");
        assert_eq!(gate.advance(valid()), if path == Step::ShowPlain { Step::Cancel } else { Step::Wait });
        let deadline = Instant::now() + Duration::from_millis(NATIVE_CONFIRM_MS - 65);
        while (iconic() || !unsafe { IsWindowVisible(hwnd).as_bool() }) && Instant::now() < deadline {
            pump();
        }
        assert!(!iconic());
        let actual = window_motion::snapshot(raw).and_then(|s| s.frame).expect("native visible bounds");
        assert!(exact_predicted(frame, actual), "the fixture must reach the original visible bounds");
        if path == Step::ShowWithHandoff {
            assert_eq!(gate.advance(Signals { still_minimized: false, stable_native_frame: true, ..valid() }), Step::Finish);
            overlay.finish_reopen(&dev, &token, actual.rect).expect("fade staged card into the actual bounds");
        }
        assert_eq!(gate.advance(Signals { ready: true, ..valid() }), Step::Cancel);
        println!("Casino {path:?} at pace {pace}: ready at {first_ready:?} ms; native queued at {posted:?}; visible at {:?}", started.elapsed());
    }

    #[test]
    fn stale_identity_external_focus_and_already_restored_windows_cannot_be_reactivated() {
        for s in [
            Signals { identity_ok: false, ready: true, ..valid() },
            Signals { context_ok: false, ready: true, ..valid() },
            Signals { still_minimized: false, ready: true, ..valid() },
        ] {
            assert_eq!(Gate::Prelude.advance(s), Step::Cancel);
        }
        assert!(focus_allowed(Some(4), Some(4), 8));
        assert!(focus_allowed(Some(8), Some(4), 8));
        assert!(focus_allowed(None, Some(4), 8));
        assert!(!focus_allowed(Some(9), Some(4), 8));
    }
}
