//! Interactive Arcade Ace pointer for the UI thread's own client areas.
mod session;
mod spark;
pub(crate) use session::dispatch;
use crate::{config::Config, platform::cursor::Cursor};
use std::cell::RefCell;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;

const ARROW: [&[u8; 16]; 16] = [
    b"##..............",
    b"#c#.............",
    b"#cc#............",
    b"#ccc#...........",
    b"#cccc#..........",
    b"#ccrcc#.........",
    b"#crrrcc#........",
    b"#ccrcccc#.......",
    b"#cccccccc#......",
    b"#cccgggggg#.....",
    b"#cc#g######.....",
    b"#c#.#cg#........",
    b"##..#cg#........",
    b".....#cg#.......",
    b".....#gg#.......",
    b"......##........",
];

fn pixel(x: usize, y: usize, size: usize) -> u32 {
    match ARROW[y * 16 / size][x * 16 / size] {
        b'#' => 0xff171a29,
        b'c' => 0xfff4e8cc,
        b'g' => 0xffd2ab6a,
        b'r' => 0xff85374b,
        _ => 0,
    }
}

const SIZES: [usize; 7] = [32, 40, 48, 56, 64, 80, 96];
pub(crate) const TIMER: usize = 0xACED;
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) enum Target {
    #[default]
    Arrow,
    Button,
    Text,
    Slider,
    Disabled,
}

impl Target {
    pub(crate) fn button(hit: bool) -> Self {
        if hit { Self::Button } else { Self::Arrow }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Face {
    Idle,
    Gold,
    Press,
    Beam,
    Slide,
    Blocked,
    Chip(u8),
}
const FACES: [Face; 10] = [Face::Idle, Face::Gold, Face::Press, Face::Beam, Face::Slide, Face::Blocked, Face::Chip(0), Face::Chip(1), Face::Chip(2), Face::Chip(3)];

fn face(target: Target, down: bool, busy: bool, phase: u8) -> Face {
    match target {
        Target::Disabled => Face::Blocked,
        Target::Text => Face::Beam,
        Target::Slider => Face::Slide,
        _ if down => Face::Press,
        _ if busy => Face::Chip(phase % 4),
        Target::Button => Face::Gold,
        Target::Arrow => Face::Idle,
    }
}

const NAVY: u32 = 0xff171a29;
const GOLD: u32 = 0xffd2ab6a;
const CREAM: u32 = 0xfff4e8cc;
const WINE: u32 = 0xff85374b;

fn artwork(f: Face, x: usize, y: usize, size: usize) -> u32 {
    let (u, v) = ((x * 16 / size) as i32, (y * 16 / size) as i32);
    let (dx, dy) = ((u - 8).abs(), (v - 8).abs());
    match f {
        Face::Beam => {
            return match (dx, dy) {
                (0, 0..=5) => CREAM,
                (0..=3, 6) => GOLD,
                (1, 0..=4) | (1..=4, 5) | (4, 6) | (0..=4, 7) => NAVY,
                _ => 0,
            };
        }
        Face::Slide => {
            return if dx + dy <= 7 && (dy <= 1 || dx >= 3) {
                if dy == 0 && dx <= 6 {
                    CREAM
                } else if dx >= 4 && dx + dy <= 6 {
                    GOLD
                } else {
                    NAVY
                }
            } else {
                0
            };
        }
        Face::Blocked => {
            return match dx * dx + dy * dy {
                50.. => 0,
                37..=49 => NAVY,
                17..=36 => WINE,
                _ if (u + v - 16).abs() <= 1 => WINE,
                _ => CREAM,
            };
        }
        Face::Chip(phase) if u >= 9 && v <= 6 => {
            // A two-tone poker chip with a rotating pair of edge marks.
            let (a, b) = (u - 12, v - 3);
            let r = a * a + b * b;
            if r <= 12 {
                let spot = match phase {
                    0 => a == 0,
                    1 => a == b,
                    2 => b == 0,
                    _ => a == -b,
                };
                return if r > 9 {
                    NAVY
                } else if r < 2 {
                    GOLD
                } else if spot {
                    CREAM
                } else {
                    WINE
                };
            }
        }
        Face::Gold | Face::Press if u >= 9 && v <= 6 => {
            let (a, b) = ((u - 12).abs(), (v - 3).abs());
            if a + b <= 1 || (f == Face::Press && a * b == 0) {
                return if a + b == 0 { CREAM } else { GOLD };
            }
            if f == Face::Press && a == 2 && b == 2 {
                return WINE;
            }
        }
        _ => {}
    }
    match (f, pixel(x, y, size)) {
        (Face::Gold, CREAM) => GOLD,
        (Face::Gold, GOLD) => CREAM,
        (Face::Press, CREAM) => WINE,
        (Face::Press, WINE) => CREAM,
        (_, c) => c,
    }
}

type Pointers = [[Option<Cursor>; FACES.len()]; SIZES.len()];
struct State {
    pointers: Pointers,
    busy: Vec<HWND>,
    active: HWND,
    target: Target,
    down: bool,
    motion: bool,
    ticking: bool,
    phase: u8,
    shown: Option<(usize, usize)>,
}

impl State {
    fn timer(&mut self, on: bool) {
        if self.ticking == on {
            return;
        }
        unsafe {
            if on {
                self.ticking = SetTimer(Some(self.active), TIMER, 120, None) != 0;
            } else {
                let _ = KillTimer(Some(self.active), TIMER);
                self.ticking = false;
                self.phase = 0;
            }
        }
    }

    fn leave(&mut self) {
        self.timer(false);
        self.active = HWND::default();
        self.target = Target::Arrow;
        self.down = false;
        self.shown = None;
    }

    fn paint(&mut self, request: bool) -> bool {
        if self.active.0.is_null() {
            return false;
        }
        if !request && !self.shown.is_some_and(|(i, j)| self.pointers[i][j].as_ref().is_some_and(Cursor::current)) {
            self.leave();
            return false;
        }
        let f = face(self.target, self.down, self.busy.contains(&self.active), self.phase);
        let i = index(unsafe { GetDpiForWindow(self.active) });
        let j = FACES.iter().position(|&v| v == f).unwrap_or(0);
        let Some(cursor) = &self.pointers[i][j] else {
            self.leave();
            return false;
        };
        cursor.show();
        self.shown = Some((i, j));
        self.timer(self.motion && matches!(f, Face::Chip(_)));
        true
    }
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

pub(crate) fn sync(cfg: &Config, paused: bool) {
    let enabled = !paused && cfg.is_stock_balatro();
    session::sync(enabled);
    if !enabled {
        if let Some(mut state) = STATE.take() {
            state.leave();
        }
        return;
    }
    if STATE.with_borrow(Option::is_some) {
        return;
    }
    let pointers = SIZES.map(|size| {
        FACES.map(|f| {
            let tip = if matches!(f, Face::Beam | Face::Slide | Face::Blocked) { (size / 2, size / 2) } else { (0, 0) };
            Cursor::new(size, tip, |x, y| artwork(f, x, y, size))
        })
    });
    STATE.set(Some(State {
        pointers,
        busy: Vec::new(),
        active: HWND::default(),
        target: Target::Arrow,
        down: false,
        motion: super::motion::enabled(),
        ticking: false,
        phase: 0,
        shown: None,
    }));
}

fn index(dpi: u32) -> usize {
    SIZES.iter().enumerate().min_by_key(|(_, size)| (**size as u32 * 3).abs_diff(dpi)).unwrap().0
}

pub(crate) fn hover(hwnd: HWND, target: Target) {
    STATE.with_borrow_mut(|slot| {
        if let Some(s) = slot
            && s.active == hwnd
            && s.target != target
        {
            s.target = target;
            s.paint(false);
        }
    });
}

pub(crate) fn working(hwnd: HWND, busy: bool) {
    STATE.with_borrow_mut(|slot| {
        let Some(s) = slot else { return };
        if busy == s.busy.contains(&hwnd) {
            return;
        }
        if busy {
            s.busy.push(hwnd);
        } else {
            s.busy.retain(|&h| h != hwnd);
        }
        if s.active == hwnd {
            s.paint(false);
        }
    });
}

pub(crate) fn handle(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> bool {
    match msg {
        WM_TIMER if wp.0 != TIMER => return false,
        WM_SETCURSOR | WM_TIMER | WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP | WM_CAPTURECHANGED | WM_CANCELMODE | WM_MOUSELEAVE | WM_NCDESTROY | WM_SETTINGCHANGE
        | WM_KILLFOCUS | WM_MOUSEMOVE => {}
        _ => return false,
    }
    STATE.with_borrow_mut(|slot| {
        let Some(s) = slot else { return false };
        match msg {
            WM_SETCURSOR => {
                if wp.0 != hwnd.0 as usize || lp.0 as u16 != HTCLIENT as u16 {
                    if s.active == hwnd {
                        s.leave();
                    }
                    return false;
                }
                if s.active != hwnd {
                    s.leave();
                    s.active = hwnd;
                }
                return s.paint(true);
            }
            WM_NCDESTROY => {
                s.busy.retain(|&h| h != hwnd);
                if s.active == hwnd {
                    s.leave();
                }
            }
            WM_SETTINGCHANGE => {
                s.motion = super::motion::enabled();
                if !s.motion {
                    s.phase = 0;
                }
                s.paint(false);
            }
            _ if s.active != hwnd => return false,
            WM_TIMER => {
                if !s.ticking {
                    return true;
                }
                if !crate::platform::cursor::over(hwnd) {
                    s.leave();
                    return true;
                }
                s.phase = (s.phase + 1) % 4;
                s.paint(false);
                return true;
            }
            WM_MOUSELEAVE => s.leave(),
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                s.down = true;
                s.paint(false);
            }
            WM_MOUSEMOVE if wp.0 & 1 != 0 => {}
            _ if s.down => {
                s.down = false;
                s.paint(false);
            }
            _ => {}
        }
        false
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse;

    #[test]
    fn only_unpaused_stock_balatro_prepares_the_arrow() {
        let custom = "theme='balatro'\n[themes.balatro]\ntint='#31425AA0'";
        for (source, paused, active) in
            [("theme='balatro'", false, true), ("theme='balatro'", true, false), ("theme='graphite'", false, true), ("theme='glass'", false, false), (custom, false, false)]
        {
            sync(&parse(source).unwrap(), paused);
            STATE.with_borrow(|p| {
                assert_eq!(p.is_some(), active);
                if let Some(set) = p {
                    assert!(set.pointers.iter().flatten().all(Option::is_some));
                }
            });
        }
    }

    #[test]
    fn scaling_preserves_the_tip_and_diamond() {
        for (dpi, size) in [(96, 32), (120, 40), (144, 48), (192, 64), (288, 96)] {
            assert_eq!(SIZES[index(dpi)], size);
            assert_eq!(pixel(0, 0, size), 0xff171a29);
            assert_eq!(pixel(size - 1, 0, size), 0);
            assert_eq!(pixel(size / 4, size * 6 / 16, size), 0xff85374b);
        }
    }

    #[test]
    fn active_tools_keep_their_hotspots_while_busy() {
        assert_eq!(face(Target::Arrow, false, false, 0), Face::Idle);
        assert_eq!(face(Target::Button, false, false, 0), Face::Gold);
        assert_eq!(face(Target::Button, true, true, 0), Face::Press);
        for (target, expected) in [(Target::Text, Face::Beam), (Target::Slider, Face::Slide), (Target::Disabled, Face::Blocked)] {
            assert_eq!(face(target, true, true, 1), expected);
        }
        for n in SIZES {
            let frames: std::collections::HashSet<_> = (0..4)
                .map(|phase| {
                    let f = face(Target::Button, false, true, phase);
                    assert_eq!(artwork(f, 0, 0, n), NAVY);
                    (0..n * n).map(|k| artwork(f, k % n, k / n, n)).collect::<Vec<_>>()
                })
                .collect();
            assert_eq!(frames.len(), 4);
        }
    }

    #[test]
    #[ignore = "writes a synthetic BGRA strip to NP_SHOTS"]
    fn picture_cursor_faces() {
        let mut pixels = Vec::new();
        for y in 0..64 {
            for f in FACES {
                for x in 0..64 {
                    pixels.extend_from_slice(&artwork(f, x, y, 64).to_le_bytes());
                }
            }
        }
        std::fs::write(std::path::PathBuf::from(std::env::var_os("NP_SHOTS").unwrap()).join("cursor.bgra"), pixels).unwrap();
    }

    #[test]
    #[ignore = "creates a hidden overlay and sets the test thread cursor"]
    fn overlay_handles_only_its_client_and_restores_the_arrow_on_pause() {
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::Win32::Graphics::Gdi::DeleteObject;
        let hwnd = crate::window::overlay::create().unwrap();
        let wp = WPARAM(hwnd.0 as usize);
        let lp = LPARAM(((WM_MOUSEMOVE << 16) | HTCLIENT) as isize);
        let cfg = parse("theme='balatro'").unwrap();
        sync(&cfg, false);
        assert!(!handle(hwnd, WM_SETCURSOR, WPARAM(0), lp));
        assert!(!handle(hwnd, WM_SETCURSOR, wp, LPARAM(HTLEFT as isize)));
        unsafe {
            let arrow = LoadCursorW(None, IDC_ARROW).unwrap();
            for _ in 0..3 {
                assert_eq!(SendMessageW(hwnd, WM_SETCURSOR, Some(wp), Some(lp)).0, 1);
                let cursor = GetCursor();
                assert_ne!(cursor, arrow);
                let mut info = ICONINFO::default();
                GetIconInfo(HICON(cursor.0), &mut info).unwrap();
                let _ = DeleteObject(info.hbmColor.into());
                let _ = DeleteObject(info.hbmMask.into());
                assert!(!info.fIcon.as_bool());
                assert_eq!((info.xHotspot, info.yHotspot), (0, 0));
            }
            let idle = GetCursor();
            hover(hwnd, Target::Button);
            let hot = GetCursor();
            assert_ne!(hot, idle);
            assert!(!handle(hwnd, WM_LBUTTONDOWN, wp, lp));
            assert_ne!(GetCursor(), hot);
            handle(hwnd, WM_CAPTURECHANGED, wp, lp);
            assert_eq!(GetCursor(), hot);
            STATE.with_borrow_mut(|s| s.as_mut().unwrap().motion = false);
            working(hwnd, true);
            let chip = GetCursor();
            assert_ne!(chip, hot);
            STATE.with_borrow(|s| assert!(!s.as_ref().unwrap().ticking));
            working(hwnd, false);
            assert_eq!(GetCursor(), hot);
            STATE.with_borrow_mut(|s| s.as_mut().unwrap().motion = true);
            working(hwnd, true);
            STATE.with_borrow(|s| assert!(s.as_ref().unwrap().ticking));
            hover(hwnd, Target::Text);
            STATE.with_borrow(|s| assert!(!s.as_ref().unwrap().ticking));
            let mut info = ICONINFO::default();
            GetIconInfo(HICON(GetCursor().0), &mut info).unwrap();
            let _ = DeleteObject(info.hbmColor.into());
            let _ = DeleteObject(info.hbmMask.into());
            let center = SIZES[index(GetDpiForWindow(hwnd))] as u32 / 2;
            assert_eq!((info.xHotspot, info.yHotspot), (center, center));
            hover(hwnd, Target::Arrow);
            assert_eq!(GetCursor(), chip);
            sync(&cfg, true);
            assert_eq!(GetCursor(), arrow);
            assert!(!handle(hwnd, WM_SETCURSOR, wp, lp));
            DestroyWindow(hwnd).unwrap();
        }
    }
}
