//! Pure layout of one dock: Start and the app icons, a divider, then the
//! "^" button, tray icons, battery and clock.
//!
//! A dock lays out along its length: left to right on a bottom or top
//! dock, top to bottom on a left or right one. Below, "along" sizes are
//! measured that way; every cell spans the dock's full thickness, and
//! positions are relative to the dock's own corner.

use crate::layout::RectF;

/// Space before the first cell and after the last.
pub const DOCK_PAD: f32 = 6.0;
pub const BUTTON_W: f32 = 44.0;
/// The slot holding the thin line between the apps and the rest.
pub const DIVIDER: f32 = 13.0;
pub const CHEVRON_W: f32 = 30.0;
pub const TRAY_W: f32 = 36.0;
/// Width of each Quick Settings status icon (Wi-Fi, Sound).
pub const QUICK_W: f32 = 34.0;
/// Battery icon and percentage, side by side (stacked on a vertical dock).
pub const BATTERY_LEN: f32 = 72.0;
pub const BATTERY_LEN_V: f32 = 44.0;
/// Time over date (the short two-line clock on a vertical dock).
pub const CLOCK_LEN: f32 = 86.0;
pub const CLOCK_LEN_V: f32 = 44.0;
/// The strip that shows the desktop, at the very end.
pub const DESKTOP_W: f32 = 16.0;

/// Where everything on one dock goes (DIPs, from the dock's corner).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct DockParts {
    /// The dock's length.
    pub len: f32,
    pub start: RectF,
    pub notes: Option<RectF>,
    pub todo: Option<RectF>,
    pub tasks: Vec<RectF>,
    /// Shown when not every app fits; lists the rest.
    pub more: Option<RectF>,
    pub divider: RectF,
    /// The "^" button for tray icons kept off the dock.
    pub chevron: Option<RectF>,
    pub tray: Vec<RectF>,
    /// None on a PC without a microphone, or when it's switched off.
    pub mic: Option<RectF>,
    /// Network / Wi-Fi status icon.
    pub wifi: Option<RectF>,
    /// Sound / volume status icon.
    pub sound: Option<RectF>,
    /// None on a PC without a battery.
    pub battery: Option<RectF>,
    /// Only when it's switched on (the notch shows the time too).
    pub clock: Option<RectF>,
    /// The "Show desktop" strip, when it's switched on.
    pub desktop: Option<RectF>,
}

/// What a dock holds besides Start.
#[derive(Clone, Copy, Debug, Default)]
pub struct Contents {
    pub notes: bool,
    pub todo: bool,
    pub tasks: usize,
    pub tray: usize,
    pub chevron: bool,
    pub mic: bool,
    pub wifi: bool,
    pub sound: bool,
    pub battery: bool,
    pub clock: bool,
    pub desktop: bool,
}

/// Lays out a dock `thick` DIPs thick that may be at most `max_len` long,
/// with Start's and the apps' buttons `button` long.
pub fn layout_dock(thick: f32, max_len: f32, vertical: bool, contents: Contents, button: f32) -> DockParts {
    let Contents { notes, todo, tasks, tray, chevron, mic, wifi, sound, battery, clock, desktop } = contents;
    let cell = |at: f32, size: f32| {
        if vertical { RectF { x: 0.0, y: at, w: thick, h: size } } else { RectF { x: at, y: 0.0, w: size, h: thick } }
    };
    let (battery_len, clock_len) = if vertical { (BATTERY_LEN_V, CLOCK_LEN_V) } else { (BATTERY_LEN, CLOCK_LEN) };
    let battery_len = if battery { battery_len } else { 0.0 };
    let clock_len = if clock { clock_len } else { 0.0 };
    // With nothing after it, there is nothing to divide.
    let divider_len = if tray > 0 || chevron || mic || wifi || sound || battery || clock || desktop { DIVIDER } else { 0.0 };
    let desktop_len = if desktop { DESKTOP_W } else { 0.0 };
    let mic_len = if mic { TRAY_W } else { 0.0 };
    let wifi_len = if wifi { QUICK_W } else { 0.0 };
    let sound_len = if sound { QUICK_W } else { 0.0 };
    let tail = divider_len + if chevron { CHEVRON_W } else { 0.0 } + TRAY_W * tray as f32 + mic_len + wifi_len + sound_len + battery_len + clock_len + desktop_len;
    let base = DOCK_PAD + button + tail + DOCK_PAD;
    let task_reserve = if tasks > 0 { button } else { 0.0 };
    let notes = notes && base + button + task_reserve <= max_len;
    let fixed = base + if notes { button } else { 0.0 };
    let todo = todo && fixed + button + task_reserve <= max_len;
    let fixed = fixed + if todo { button } else { 0.0 };

    // When the apps don't fit, keep a slot for "more".
    let (shown, more) =
        if fixed + button * tasks as f32 <= max_len { (tasks, false) } else { ((((max_len - fixed - button) / button).floor().max(0.0) as usize).min(tasks), true) };

    let mut at = DOCK_PAD;
    let mut take = |size: f32| {
        let r = cell(at, size);
        at += size;
        r
    };
    let start = take(button);
    let notes = notes.then(|| take(button));
    let todo = todo.then(|| take(button));
    let task_cells = (0..shown).map(|_| take(button)).collect();
    let more = more.then(|| take(button));
    let divider = take(divider_len);
    let chevron = chevron.then(|| take(CHEVRON_W));
    let tray_cells = (0..tray).map(|_| take(TRAY_W)).collect();
    let mic = mic.then(|| take(mic_len));
    let wifi = wifi.then(|| take(wifi_len));
    let sound = sound.then(|| take(sound_len));
    let battery = battery.then(|| take(battery_len));
    let clock = clock.then(|| take(clock_len));
    let desktop = desktop.then(|| take(desktop_len));
    DockParts { len: at + DOCK_PAD, start, notes, todo, tasks: task_cells, more, divider, chevron, tray: tray_cells, mic, wifi, sound, battery, clock, desktop }
}

impl DockParts {
    /// The same parts on a dock `full` long, like Windows' taskbar: Start and
    /// the apps in its middle (or as far towards it as the rest allows), and
    /// the rest at its far end.
    pub fn stretched(&self, full: f32, vertical: bool, align_top: bool) -> DockParts {
        if full <= self.len {
            return self.clone();
        }
        let at = |r: RectF| if vertical { r.y } else { r.x };
        let by = |d: f32| move |r: RectF| if vertical { RectF { y: r.y + d, ..r } } else { RectF { x: r.x + d, ..r } };
        let end = |r: RectF| at(r) + if vertical { r.h } else { r.w };
        let head_end = self.more.or(self.tasks.last().copied()).or(self.todo).or(self.notes).map_or(end(self.start), end);
        let (head, tail) = (head_end - at(self.start), full - self.len);
        let middle = ((full - head) / 2.0).min(at(self.divider) + tail - head).max(at(self.start));
        let (h, t) = (by(if vertical && align_top { 0.0 } else { middle - at(self.start) }), by(tail));
        DockParts {
            len: full,
            start: h(self.start),
            notes: self.notes.map(h),
            todo: self.todo.map(h),
            tasks: self.tasks.iter().copied().map(h).collect(),
            more: self.more.map(h),
            divider: t(self.divider),
            chevron: self.chevron.map(t),
            tray: self.tray.iter().copied().map(t).collect(),
            mic: self.mic.map(t),
            wifi: self.wifi.map(t),
            sound: self.sound.map(t),
            battery: self.battery.map(t),
            clock: self.clock.map(t),
            desktop: self.desktop.map(t),
        }
    }

    /// The same parts with every cell moved by (`dx`, `dy`): from the dock's
    /// corner to its place in a larger window.
    pub fn moved(&self, dx: f32, dy: f32) -> DockParts {
        let m = |r: RectF| RectF { x: r.x + dx, y: r.y + dy, ..r };
        DockParts {
            len: self.len,
            start: m(self.start),
            notes: self.notes.map(m),
            todo: self.todo.map(m),
            tasks: self.tasks.iter().copied().map(m).collect(),
            more: self.more.map(m),
            divider: m(self.divider),
            chevron: self.chevron.map(m),
            tray: self.tray.iter().copied().map(m).collect(),
            mic: self.mic.map(m),
            wifi: self.wifi.map(m),
            sound: self.sound.map(m),
            battery: self.battery.map(m),
            clock: self.clock.map(m),
            desktop: self.desktop.map(m),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Just the battery and the clock.
    const ENDS: Contents = Contents { notes: false, todo: false, tasks: 0, tray: 0, chevron: false, mic: false, wifi: false, sound: false, battery: true, clock: true, desktop: false };

    #[test]
    fn todo_and_notes_reserve_an_external_app_or_overflow_cell() {
        for vertical in [false,true] {
            for tasks in [1,20] {
                let c=Contents { notes:true,todo:true,tasks,..Contents::default() };
                let tight=layout_dock(48.0,144.0,vertical,c,BUTTON_W);
                assert!(tight.len<=144.0);
                assert!(tight.notes.is_some() && tight.todo.is_none());
                assert!(tight.more.is_some() || !tight.tasks.is_empty());
                let wide=layout_dock(48.0,188.0,vertical,c,BUTTON_W);
                assert!(wide.len<=188.0 && wide.todo.is_some() && wide.notes.is_some());
                assert!(wide.more.is_some() || !wide.tasks.is_empty());
                let moved=wide.stretched(260.0,vertical,true).moved(23.0,14.0);
                assert_ne!(moved.todo,moved.notes);
                assert_ne!(moved.todo,Some(moved.start));
            }
        }
    }

    #[test]
    fn the_show_desktop_strip_ends_the_dock() {
        let all = Contents { notes: false, todo: false, tasks: 3, tray: 1, chevron: true, mic: true, wifi: false, sound: false, battery: true, clock: true, desktop: false };
        let without = layout_dock(48.0, 1536.0, false, all, BUTTON_W);
        let with = layout_dock(48.0, 1536.0, false, Contents { desktop: true, ..all }, BUTTON_W);
        let d = with.desktop.expect("the strip");
        assert_eq!(with.len, without.len + DESKTOP_W);
        assert_eq!((d.x, d.w, d.h), (with.len - DOCK_PAD - DESKTOP_W, DESKTOP_W, 48.0));
        assert_eq!(without.desktop, None);
        // On its own it still has a divider before it.
        let alone = layout_dock(48.0, 1536.0, false, Contents { desktop: true, ..Contents::default() }, BUTTON_W);
        assert_eq!(alone.divider.w, DIVIDER);
        // Down a side dock it ends the column.
        let v = layout_dock(48.0, 900.0, true, Contents { desktop: true, ..all }, BUTTON_W).desktop.unwrap();
        assert_eq!((v.w, v.h), (48.0, DESKTOP_W));
    }

    #[test]
    fn dock_is_as_long_as_its_contents() {
        let all = Contents { notes: false, todo: false, tasks: 3, tray: 1, chevron: true, mic: true, wifi: false, sound: false, battery: true, clock: true, desktop: false };
        let p = layout_dock(48.0, 1536.0, false, all, BUTTON_W);
        assert_eq!(p.len, 461.0);
        assert_eq!((p.start.x, p.tasks[2].x, p.divider.x, p.clock.map(|c| c.x)), (6.0, 138.0, 182.0, Some(369.0)));
        // The microphone sits between the tray icons and the battery.
        assert_eq!(p.mic.map(|m| (m.x, m.w)), Some((261.0, TRAY_W)));
        // Without the clock it ends after the battery.
        let p = layout_dock(48.0, 1536.0, false, Contents { clock: false, ..all }, BUTTON_W);
        assert_eq!((p.len, p.clock), (375.0, None));
        let p = layout_dock(48.0, 1536.0, false, Contents { mic: false, ..all }, BUTTON_W);
        assert_eq!((p.len, p.mic), (425.0, None));
    }

    #[test]
    fn the_apps_come_right_after_start() {
        let p = layout_dock(48.0, 1536.0, false, Contents { tasks: 2, ..ENDS }, BUTTON_W);
        assert_eq!((p.start.x, p.tasks[0].x, p.tasks[1].x), (DOCK_PAD, DOCK_PAD + BUTTON_W, DOCK_PAD + 2.0 * BUTTON_W));
    }

    #[test]
    fn with_only_apps_there_is_no_divider() {
        let p = layout_dock(48.0, 1536.0, false, Contents { tasks: 1, ..Contents::default() }, BUTTON_W);
        assert_eq!((p.divider.w, p.len), (0.0, 100.0));
    }

    #[test]
    fn crowded_dock_stops_at_the_side_and_shows_more() {
        let p = layout_dock(48.0, 600.0, false, Contents { tasks: 30, ..ENDS }, BUTTON_W);
        assert!(p.len <= 600.0 && p.more.is_some() && p.tasks.len() < 30);
    }

    #[test]
    fn vertical_dock_runs_top_to_bottom() {
        let p = layout_dock(48.0, 864.0, true, Contents { tasks: 2, ..ENDS }, BUTTON_W);
        assert_eq!(p.start, RectF { x: 0.0, y: 6.0, w: 48.0, h: 44.0 });
        assert_eq!((p.battery.map(|b| b.h), p.clock.map(|c| c.h), p.len), (Some(44.0), Some(44.0), 245.0));
    }

    #[test]
    fn no_battery_means_no_battery_cell() {
        assert!(layout_dock(48.0, 1536.0, false, Contents::default(), BUTTON_W).battery.is_none());
    }

    #[test]
    fn a_full_width_dock_centres_the_apps_and_ends_with_the_rest() {
        let c = Contents { tasks: 3, tray: 2, clock: true, ..Contents::default() };
        let parts = layout_dock(48.0, 2000.0, false, c, BUTTON_W);
        let full = parts.stretched(1600.0, false, false);
        assert_eq!(full.len, 1600.0);
        let head = full.tasks[2].x + BUTTON_W - full.start.x;
        assert!((full.start.x - (1600.0 - head) / 2.0).abs() < 0.01);
        let clock = full.clock.unwrap();
        assert!((clock.x + clock.w - (1600.0 - DOCK_PAD)).abs() < 0.01);
        assert_eq!(full.tray[1].w, parts.tray[1].w);
        // Too short to centre: the apps stay clear of the rest.
        let tight = parts.stretched(parts.len + 20.0, false, false);
        assert!(tight.tasks[2].x + BUTTON_W <= tight.divider.x + 0.01);
        assert_eq!(parts.stretched(parts.len - 5.0, false, false), parts);
    }

    #[test]
    fn top_aligned_start_notes_apps_and_more_keep_their_hit_rects() {
        for n in [0, 2, 40] {
            let c = Contents { notes: true, tasks: n, tray: 1, clock: true, ..Contents::default() };
            let p = layout_dock(48.0, 650.0, true, c, BUTTON_W);
            let top = p.stretched(700.0, true, true);
            let mid = p.stretched(700.0, true, false);
            assert_eq!((top.start, top.notes, &top.tasks, top.more), (p.start, p.notes, &p.tasks, p.more));
            assert_eq!((top.divider, &top.tray, top.clock), (mid.divider, &mid.tray, mid.clock));
            assert!(top.notes.unwrap().y + top.notes.unwrap().h <= top.divider.y);
            assert_eq!(p.stretched(p.len, true, true), p);
            let horizontal = layout_dock(48.0, 650.0, false, c, BUTTON_W);
            assert_eq!(horizontal.stretched(700.0, false, true), horizontal.stretched(700.0, false, false));
        }
    }

    #[test]
    fn moved_parts_keep_their_sizes() {
        let p = layout_dock(48.0, 1536.0, false, Contents { tasks: 1, ..ENDS }, BUTTON_W);
        let m = p.moved(10.0, 2.0);
        assert_eq!(m.start, RectF { x: 16.0, y: 2.0, w: 44.0, h: 48.0 });
        assert_eq!((m.tasks[0].x, m.len), (60.0, p.len));
        assert_eq!((m.battery.map(|b| b.x), m.clock.map(|c| c.x)), (p.battery.map(|b| b.x + 10.0), p.clock.map(|c| c.x + 10.0)));
    }

    #[test]
    fn zero_tasks_still_place_the_start_button() {
        assert_eq!(layout_dock(48.0, 1536.0, false, ENDS, BUTTON_W).start.w, 44.0);
    }

    #[test]
    fn wifi_and_sound_sit_between_mic_and_battery_with_divider() {
        let base = Contents { tasks: 2, mic: true, battery: true, clock: true, ..Contents::default() };
        let without = layout_dock(48.0, 1536.0, false, base, BUTTON_W);
        let with = layout_dock(48.0, 1536.0, false, Contents { wifi: true, sound: true, ..base }, BUTTON_W);
        assert_eq!(with.len, without.len + 2.0 * QUICK_W);
        let (mic, wifi, sound, bat) = (with.mic.unwrap(), with.wifi.unwrap(), with.sound.unwrap(), with.battery.unwrap());
        assert_eq!(wifi.x, mic.x + mic.w);
        assert_eq!(sound.x, wifi.x + wifi.w);
        assert_eq!(bat.x, sound.x + sound.w);
        let alone = layout_dock(48.0, 1536.0, false, Contents { wifi: true, ..Contents::default() }, BUTTON_W);
        assert_eq!(alone.divider.w, DIVIDER);
        assert_eq!(with.moved(5.0, 0.0).wifi.unwrap().x, wifi.x + 5.0);
        assert_eq!(with.moved(0.0, 7.0).sound.unwrap().y, sound.y + 7.0);
    }
}
