//! Tests of the island's visuals. Those called `live_` open a small window
//! and read its pixels; they are ignored unless asked for.

use super::*;
use crate::layout::RectI;
use std::time::{Duration, Instant};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

const W: i32 = 420;
const H: i32 = 60;

/// Lets the compositor work for `ms`.
fn wait(ms: u64) {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        unsafe {
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&m);
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The box around everything red in the window.
fn red(at: RectI) -> Option<(i32, i32, i32, i32)> {
    let shot = crate::tools::capture::grab(at).unwrap();
    let mut b: Option<(i32, i32, i32, i32)> = None;
    for (k, p) in shot.px.chunks_exact(4).enumerate() {
        if p[2] > 200 && p[1] < 60 && p[0] < 60 {
            let (x, y) = (k as i32 % W, k as i32 / W);
            b = Some(b.map_or((x, y, x + 1, y + 1), |b| (b.0.min(x), b.1.min(y), b.2.max(x + 1), b.3.max(y + 1))));
        }
    }
    b
}

/// A small black window with nothing in it, in the corner of the screen.
struct Stage {
    /// Kept alive so the test window's compositor objects stay valid.
    _dev: RenderDevice,
    hwnd: HWND,
    at: RectI,
    _queue: windows::System::DispatcherQueueController,
}

impl Stage {
    fn new() -> (Stage, IslandVisual) {
        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        let at = RectI { left: 40, top: 200, right: 40 + W, bottom: 200 + H };
        let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP;
        let hwnd = unsafe { CreateWindowExW(ex, w!("Static"), w!("PixelPerch test"), WS_POPUP, at.left, at.top, W, H, None, None, None, None).unwrap() };
        let mut v = IslandVisual::new(&dev, hwnd).unwrap();
        v.resize_content(&dev, W as f32, H as f32).unwrap();
        unsafe {
            SetWindowPos(hwnd, Some(HWND_TOPMOST), at.left, at.top, W, H, SWP_SHOWWINDOW | SWP_NOACTIVATE).unwrap();
        }
        (Stage { _dev: dev, hwnd, at, _queue }, v)
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn solid(c: Rgba) -> Theme {
    Theme { backdrop: Backdrop::Solid, tint: c, ..Theme::default() }
}

const RED: Rgba = Rgba(255, 0, 0, 255);

#[test]
#[ignore = "shows a window and reads its pixels"]
fn live_highlight_is_where_it_was_put() {
    let (stage, mut v) = Stage::new();
    v.set_theme(&solid(Rgba(0, 0, 0, 255))).unwrap();
    v.set_shape(Vector2 { x: W as f32, y: H as f32 }, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
    let mut show = |r: Option<(f32, f32, f32)>, ms: u64| {
        v.set_highlight(r.map(|(x, y, side)| RectF { x, y, w: side, h: side }), 8.0, RED).unwrap();
        wait(ms);
    };
    let mut wrong = Vec::new();
    // On one button, on to the next, off it for a moment, on a third.
    for (rest, gap) in [(0, 0), (0, 30), (0, 125), (130, 0), (130, 30), (130, 125), (400, 0), (400, 125)] {
        show(Some((20.0, 4.0, 48.0)), 300);
        show(Some((100.0, 4.0, 48.0)), rest);
        show(None, gap);
        show(Some((170.0, 12.0, 34.0)), 450);
        let seen = red(stage.at);
        if seen != Some((170, 12, 204, 46)) {
            wrong.push((rest, gap, seen));
        }
        show(None, 150);
    }
    assert!(wrong.is_empty(), "(rested, gap, seen): {wrong:?}");
}

/// The pointer going along the dock a hundred times at each speed. Takes
/// six minutes.
#[test]
#[ignore = "shows a window and reads its pixels"]
fn live_highlight_follows_the_pointer_at_every_speed() {
    let (stage, mut v) = Stage::new();
    v.set_theme(&solid(Rgba(0, 0, 0, 255))).unwrap();
    v.set_shape(Vector2 { x: W as f32, y: H as f32 }, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
    // Xorshift: the same moves every time.
    let mut seed = 0x2545_F491u32;
    let mut pick = |n: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % n
    };
    let mut wrong = Vec::new();
    // How long it stays on a button, or between two (ms).
    let speeds = [("fast", 0, 60, 12), ("medium", 60, 190, 6), ("slow", 250, 650, 3)];
    for (speed, least, more, steps) in speeds.iter().flat_map(|s| std::iter::repeat_n(*s, 100)) {
        let mut last = None;
        for _ in 0..2 + pick(steps) {
            last = (pick(4) > 0).then(|| {
                let (k, side) = (pick(8) as i32, if pick(2) == 0 { 34 } else { 48 });
                (10 + k * 50, (H - side) / 2, side)
            });
            v.set_highlight(last.map(|(x, y, s)| RectF { x: x as f32, y: y as f32, w: s as f32, h: s as f32 }), 8.0, RED).unwrap();
            wait(u64::from(least + pick(more)));
        }
        wait(500);
        let seen = red(stage.at);
        if seen != last.map(|(x, y, s)| (x, y, x + s, y + s)) {
            wrong.push((speed, last, seen));
        }
    }
    assert!(wrong.is_empty(), "(speed, wanted, seen): {wrong:?}");
}

/// From one part to another the highlight doesn't travel: nothing
/// between them is ever lit, and the next is fully lit at once.
#[test]
#[ignore = "shows a window and reads its pixels"]
fn live_highlight_jumps_from_part_to_part() {
    let (stage, mut v) = Stage::new();
    v.set_theme(&solid(Rgba(0, 0, 0, 255))).unwrap();
    v.set_shape(Vector2 { x: W as f32, y: H as f32 }, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
    const SIDE: i32 = 48;
    let part = |x: i32| Some(RectF { x: x as f32, y: 6.0, w: SIDE as f32, h: SIDE as f32 });
    // The most red in a column of the window.
    let red_in = |shot: &crate::tools::capture::Shot, x: i32| (0..H).map(|y| shot.px[((y * W + x) * 4 + 2) as usize]).max().unwrap_or(0);
    let mut wrong = Vec::new();
    for (from, to) in [(20, 300), (300, 20), (20, 150), (150, 90)] {
        v.set_highlight(part(from), 8.0, RED).unwrap();
        wait(300);
        v.set_highlight(part(to), 8.0, RED).unwrap();
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(300) {
            let ms = start.elapsed().as_millis();
            let shot = crate::tools::capture::grab(stage.at).unwrap();
            let between = from.min(to) + SIDE + 2..from.max(to) - 2;
            if let Some(x) = between.clone().find(|&x| red_in(&shot, x) > 24) {
                wrong.push((from, to, ms, format!("lit at {x}")));
            }
            // Within three frames, at 60 Hz.
            if ms > 50 && red_in(&shot, to + SIDE / 2) < 230 {
                wrong.push((from, to, ms, "not lit yet".into()));
            }
            wait(3);
        }
        v.set_highlight(None, 0.0, RED).unwrap();
        wait(300);
    }
    assert!(wrong.is_empty(), "(from, to, ms, what): {wrong:?}");
}

/// Put somewhere, then sprung on from there at once (the island opening
/// from its slim line): it never starts from anywhere else.
#[test]
#[ignore = "shows a window and reads its pixels"]
fn live_a_spring_starts_where_the_shape_was_put() {
    let (stage, mut v) = Stage::new();
    v.set_theme(&solid(RED)).unwrap();
    let mut wrong = Vec::new();
    for settled in [true, false] {
        v.set_shape(Vector2 { x: 60.0, y: 20.0 }, Vector2 { x: 300.0, y: 30.0 }, 0.0, None, 0.0, false).unwrap();
        wait(if settled { 300 } else { 0 });
        v.set_shape(Vector2 { x: 80.0, y: 10.0 }, Vector2 { x: 200.0, y: 40.0 }, 0.0, None, 0.0, false).unwrap();
        v.set_shape(Vector2 { x: 200.0, y: 50.0 }, Vector2 { x: 100.0, y: 5.0 }, 0.0, None, 0.0, true).unwrap();
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(400) {
            // It goes from 200 to 100, overshooting a little. Until the next
            // frame (60 Hz) the screen may still show what was there.
            let before = settled && start.elapsed() < Duration::from_millis(17);
            if let Some(seen) = red(stage.at).filter(|s| (s.0 < 85 || s.0 > 201) && !(before && s.0 == 300)) {
                wrong.push((settled, start.elapsed().as_millis(), seen));
            }
            wait(4);
        }
        wait(600);
    }
    assert!(wrong.is_empty(), "(settled, ms, seen): {wrong:?}");
}

#[test]
#[ignore = "shows a window and reads its pixels"]
fn live_shape_is_where_it_was_put() {
    let (stage, mut v) = Stage::new();
    v.set_theme(&solid(RED)).unwrap();
    let mut shape = |x: f32, y: f32, w: f32, h: f32, animate: bool, ms: u64| {
        v.set_shape(Vector2 { x: w, y: h }, Vector2 { x, y }, 0.0, None, 0.0, animate).unwrap();
        wait(ms);
    };
    let mut wrong = Vec::new();
    for gap in [0, 30, 125, 300, 600] {
        shape(20.0, 4.0, 100.0, 40.0, false, 100);
        shape(120.0, 4.0, 140.0, 40.0, true, gap);
        shape(200.0, 14.0, 90.0, 36.0, false, 450);
        let seen = red(stage.at);
        if seen != Some((200, 14, 290, 50)) {
            wrong.push((gap, seen));
        }
        // To the very place a spring is heading for.
        shape(60.0, 8.0, 120.0, 30.0, true, gap);
        shape(60.0, 8.0, 120.0, 30.0, false, 450);
        let seen = red(stage.at);
        if seen != Some((60, 8, 180, 38)) {
            wrong.push((gap, seen));
        }
    }
    assert!(wrong.is_empty(), "(gap, seen): {wrong:?}");
}

/// The running app's island, opened by putting the pointer on it for a
/// moment (it goes back after): it grows where it is, never first moving
/// aside. Prints edges only.
#[test]
#[ignore = "moves the pointer onto the running app's island"]
fn live_the_running_island_opens_where_it_is() {
    use windows::Win32::Foundation::{POINT, RECT};
    let hwnd = unsafe { FindWindowW(crate::window::overlay::CLASS_NAME, None) }.expect("PixelPerch is running");
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r).unwrap() };
    let at = RectI { left: r.left - 40, top: r.top, right: r.right + 40, bottom: r.top + 70 };
    // The island against the wallpaper: brighter than black.
    let edges = || {
        let shot = crate::tools::capture::grab(at).unwrap();
        let w = at.width() as usize;
        let mut cols = (0..w).filter(|x| {
            (0..70usize).any(|y| {
                let p = &shot.px[(y * w + x) * 4..][..4];
                p[0].max(p[1]).max(p[2]) > 14
            })
        });
        let left = cols.next();
        (left, cols.last().or(left))
    };
    let mut was = POINT::default();
    unsafe { GetCursorPos(&mut was).unwrap() };
    let before = edges();
    let centre = ((r.left + r.right) / 2, r.top + 12);
    unsafe { SetCursorPos(centre.0, centre.1).unwrap() };
    let start = Instant::now();
    let mut seen = Vec::new();
    while start.elapsed() < Duration::from_millis(500) {
        seen.push((start.elapsed().as_millis(), edges()));
    }
    unsafe { SetCursorPos(was.x, was.y).unwrap() };
    println!("closed: {before:?}");
    let (Some(l0), Some(r0)) = before else { panic!("no island seen") };
    let mut jumped = Vec::new();
    for (ms, e) in &seen {
        if let (Some(l), Some(rt)) = e {
            if *rt + 6 < r0 || *l > l0 + 6 {
                jumped.push((*ms, *l, *rt));
            }
        }
    }
    println!("frames: {}, last: {:?}, aside: {jumped:?}", seen.len(), seen.last());
    assert!(jumped.is_empty(), "moved aside: (ms, left, right) {jumped:?}");
}

#[test]
#[ignore = "uses the Windows compositor"]
fn live_shoulders_slide_and_anim_gen_work_without_error() {
    let (_stage, mut v) = Stage::new();
    v.content_from_island();
    v.set_theme(&solid(RED)).unwrap();
    // Slim -> Expanded with hanging top shoulders, then back to Slim (retracting).
    v.set_shape(Vector2 { x: 120.0, y: 6.0 }, Vector2 { x: 150.0, y: 0.0 }, 3.0, Some(Edge::Top), 0.0, false).unwrap();
    let g1 = v.anim_gen as usize;
    assert!(v.is_current_anim(g1));
    v.set_shape(Vector2 { x: 300.0, y: 50.0 }, Vector2 { x: 60.0, y: 0.0 }, 16.0, Some(Edge::Top), 12.0, true).unwrap();
    assert!(!v.is_current_anim(g1));
    let g2 = v.anim_gen as usize;
    assert!(v.is_current_anim(g2));
    wait(40);
    v.set_shape(Vector2 { x: 120.0, y: 6.0 }, Vector2 { x: 150.0, y: 0.0 }, 3.0, Some(Edge::Top), 0.0, true).unwrap();
    wait(40);
    v.settle_content().unwrap();
    // Bottom/Left edge shoulders + slide out/in + highlight dedup.
    v.set_shape(Vector2 { x: 240.0, y: 48.0 }, Vector2 { x: 90.0, y: 12.0 }, 14.0, Some(Edge::Bottom), 10.0, false).unwrap();
    v.set_shape(Vector2 { x: 48.0, y: 56.0 }, Vector2 { x: 0.0, y: 2.0 }, 14.0, Some(Edge::Left), 10.0, false).unwrap();
    v.set_highlight(Some(RectF { x: 10.0, y: 4.0, w: 32.0, h: 32.0 }), 8.0, RED).unwrap();
    v.set_highlight(Some(RectF { x: 10.0, y: 4.0, w: 32.0, h: 32.0 }), 8.0, RED).unwrap();
    v.set_highlight(None, 0.0, RED).unwrap();
    v.slide(Vector2 { x: 0.0, y: 50.0 }, 0.0, true).unwrap();
    wait(200);
    v.slide(Vector2 { x: 0.0, y: 0.0 }, 1.0, false).unwrap();
    wait(40);
}

/// Switching tabs: the tab row stays as it is while what is below it
/// fades out and in again, and drawing the row anew keeps the rest.
#[test]
#[ignore = "shows a window and reads its pixels"]
fn live_the_tab_row_stays_while_the_panel_switches() {
    use crate::ui::painter::{TextCache, draw_on, draw_part};
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory};
    const GREEN: Rgba = Rgba(0, 255, 0, 255);
    const BLUE: Rgba = Rgba(0, 0, 255, 255);
    const ROW: i32 = 20;
    let (stage, mut v) = Stage::new();
    let black = solid(Rgba(0, 0, 0, 255));
    v.set_theme(&black).unwrap();
    v.set_shape(Vector2 { x: W as f32, y: H as f32 }, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
    v.set_split(ROW as f32).unwrap();
    let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap() };
    let cache = TextCache::default();
    let band = |y: i32, h: i32| RectF { x: 0.0, y: y as f32, w: W as f32, h: h as f32 };
    draw_on(v.content_surface(), &dw, &cache, &black, 1.0, |p| {
        p.round_rect(band(0, ROW), 0.0, RED);
        p.round_rect(band(ROW, H - ROW), 0.0, GREEN);
    })
    .unwrap();
    wait(300);
    // The colours in the row and below it, by a column: (r, g, b).
    let look = |x: i32| {
        let shot = crate::tools::capture::grab(stage.at).unwrap();
        let at = |y: i32| {
            let p = &shot.px[((y * W + x) * 4) as usize..][..4];
            (p[2], p[1], p[0])
        };
        (at(ROW / 2), at(ROW + 20))
    };
    let row_at = |y: i32| {
        let shot = crate::tools::capture::grab(stage.at).unwrap();
        let p = &shot.px[((y * W + 200) * 4) as usize..][..4];
        (p[2], p[1], p[0])
    };
    // Whole, with no seam where the two parts meet.
    assert_eq!([row_at(ROW - 1), row_at(ROW)], [(255, 0, 0), (0, 255, 0)]);

    // Only the row drawn again: the rest stays.
    draw_part(v.content_surface(), RECT { left: 0, top: 0, right: W, bottom: ROW }, &dw, &cache, &black, 1.0, |p| p.round_rect(band(0, H), 0.0, BLUE)).unwrap();
    wait(150);
    assert_eq!(look(200), ((0, 0, 255), (0, 255, 0)));

    // Out: the row stays lit throughout; below, it fades, not at once.
    let watch = |v: &mut IslandVisual, ms: u64, go: &dyn Fn(&mut IslandVisual)| {
        go(v);
        let start = Instant::now();
        let mut seen = Vec::new();
        while start.elapsed() < Duration::from_millis(ms) {
            seen.push((start.elapsed().as_millis(), look(200)));
            wait(3);
        }
        seen
    };
    let seen = watch(&mut v, 250, &|v| v.panel_out(-12.0, 90).unwrap());
    assert!(seen.iter().all(|s| s.1.0 == (0, 0, 255)), "row: {seen:?}");
    assert!(seen.iter().any(|s| s.1.1.1 > 30 && s.1.1.1 < 225), "no fade seen: {seen:?}");
    assert!(seen.iter().filter(|s| s.0 > 140).all(|s| s.1.1 == (0, 0, 0)), "not gone: {seen:?}");

    // In: from nothing, aside, to whole and in place.
    let seen = watch(&mut v, 400, &|v| v.panel_in(12.0, 180).unwrap());
    assert!(seen.iter().all(|s| s.1.0 == (0, 0, 255)), "row: {seen:?}");
    assert!(seen.first().is_some_and(|s| s.1.1.1 < 128), "came in at once: {seen:?}");
    assert_eq!(look(1), ((0, 0, 255), (0, 255, 0)), "not back in place");

    // Called off halfway: back from there. And shown anew: whole at once.
    let seen = watch(&mut v, 300, &|v| {
        v.panel_out(-12.0, 90).unwrap();
        wait(40);
        v.panel_back(180).unwrap();
    });
    assert!(seen.last().is_some_and(|s| s.1.1 == (0, 255, 0)), "not back: {seen:?}");
    v.panel_out(-12.0, 90).unwrap();
    wait(200);
    v.set_content_opacity(1.0).unwrap();
    wait(60);
    assert_eq!(look(1), ((0, 0, 255), (0, 255, 0)), "not whole again");
}

#[test]
fn anchor_deferral_follows_caller_intent_and_animation_flag() {
    let big = Vector2 { x: 404.0, y: 60.0 };
    let small = Vector2 { x: 254.0, y: 38.0 };
    assert!(shrinks_to(true, big, small));
    assert!(!shrinks_to(false, big, small));
    assert!(!shrinks_to(true, small, big));
    assert!(!should_defer_anchor(true, false));
    assert!(should_defer_anchor(true, true));
    assert!(!should_defer_anchor(false, true));
}

#[test]
fn a_highlight_stays_with_a_growing_part_but_not_with_the_next_one() {
    let icon = RectF { x: 100.0, y: 10.0, w: 28.0, h: 28.0 };
    assert!(same_place(icon, icon));
    // The dock swelling under the pointer, one frame of it and all of it.
    assert!(same_place(icon, RectF { x: 99.0, y: 9.3, w: 29.9, h: 29.9 }));
    assert!(same_place(icon, RectF { x: 95.1, y: 5.1, w: 37.8, h: 37.8 }));
    assert!(same_place(RectF { x: 95.1, y: 5.1, w: 37.8, h: 37.8 }, icon));
    // Moved a little, as when its window grows.
    assert!(same_place(icon, RectF { y: 16.0, ..icon }));
    // The next button, right beside it or further on.
    assert!(!same_place(icon, RectF { x: 128.0, ..icon }));
    assert!(!same_place(icon, RectF { x: 136.0, ..icon }));
    // Moved more than half its width: another part.
    assert!(!same_place(icon, RectF { x: 116.0, ..icon }));
    // A preview and its close button.
    let (card, close) = (RectF { x: 0.0, y: 0.0, w: 200.0, h: 140.0 }, RectF { x: 176.0, y: 4.0, w: 20.0, h: 20.0 });
    assert!(!same_place(card, close) && !same_place(close, card));
}

#[test]
#[ignore = "uses the Windows compositor"]
fn live_set_shape_holding_controls_content_anchor() {
    let (_stage, mut v) = Stage::new();
    v.content_from_island();
    let anchor_at = |v: &IslandVisual| {
        let mut at = Vector3::default();
        let _ = v.anchor.TryGetVector3(&HSTRING::from("at"), &mut at).unwrap();
        at.x
    };
    // Popup -> Level shrink with immediate redraw (`hold_content = false`):
    // anchor moves to the Level offset at once instead of staying clipped at Popup's offset.
    v.set_shape_holding(Vector2 { x: 404.0, y: 60.0 }, Vector2 { x: 78.0, y: 0.0 }, 20.0, Some(Edge::Top), 12.0, false, false).unwrap();
    assert_eq!(anchor_at(&v), 78.0);
    v.set_shape_holding(Vector2 { x: 254.0, y: 38.0 }, Vector2 { x: 153.0, y: 0.0 }, 19.0, Some(Edge::Top), 12.0, true, false).unwrap();
    assert_eq!(anchor_at(&v), 153.0);

    // Idle -> Collapsed grow during a closing fade (`hold_content = true`):
    // anchor stays at Idle's offset while fading out, then moves on `settle_anchor`.
    v.set_shape_holding(Vector2 { x: 172.0, y: 30.0 }, Vector2 { x: 194.0, y: 0.0 }, 15.0, Some(Edge::Top), 12.0, false, false).unwrap();
    assert_eq!(anchor_at(&v), 194.0);
    v.set_shape_holding(Vector2 { x: 200.0, y: 34.0 }, Vector2 { x: 180.0, y: 0.0 }, 17.0, Some(Edge::Top), 12.0, true, true).unwrap();
    assert_eq!(anchor_at(&v), 194.0);
    v.settle_anchor().unwrap();
    assert_eq!(anchor_at(&v), 180.0);

    // Expanded -> Slim closing transition interrupted by expand (`hold_content = false`):
    // stale `content_after` is cleared and anchor moves back to Expanded's offset at once.
    v.set_shape_holding(Vector2 { x: 560.0, y: 260.0 }, Vector2 { x: 0.0, y: 0.0 }, 28.0, Some(Edge::Top), 12.0, false, false).unwrap();
    assert_eq!(anchor_at(&v), 0.0);
    v.set_shape_holding(Vector2 { x: 120.0, y: 6.0 }, Vector2 { x: 220.0, y: 0.0 }, 3.0, Some(Edge::Top), 0.0, true, true).unwrap();
    assert_eq!(anchor_at(&v), 0.0);
    v.set_shape_holding(Vector2 { x: 560.0, y: 260.0 }, Vector2 { x: 0.0, y: 0.0 }, 28.0, Some(Edge::Top), 12.0, true, false).unwrap();
    assert_eq!(anchor_at(&v), 0.0);
    assert!(v.content_after.is_none());
    v.settle_content().unwrap();
    assert_eq!(anchor_at(&v), 0.0);
}

#[test]
fn a_held_part_is_shaded_about_twice_as_strongly_as_its_hover() {
    assert_eq!(pressed_shade(Rgba(0xFF, 0xFF, 0xFF, 0x1A)), Rgba(0xFF, 0xFF, 0xFF, 0x3C));
    assert_eq!(pressed_shade(Rgba(1, 2, 3, 0xF0)), Rgba(1, 2, 3, 0xFF), "never past opaque");
}

/// The box around what is lit in the window, and how bright its red gets.
fn lit(at: RectI) -> Option<((i32, i32, i32, i32), u8)> {
    let shot = crate::tools::capture::grab(at).unwrap();
    let mut b: Option<(i32, i32, i32, i32)> = None;
    let mut most = 0;
    for (k, p) in shot.px.chunks_exact(4).enumerate() {
        if p[2] > 24 {
            let (x, y) = (k as i32 % W, k as i32 / W);
            b = Some(b.map_or((x, y, x + 1, y + 1), |b| (b.0.min(x), b.1.min(y), b.2.max(x + 1), b.3.max(y + 1))));
            most = most.max(p[2]);
        }
    }
    b.map(|b| (b, most))
}

#[test]
#[ignore = "shows a window and reads its pixels"]
fn live_a_held_part_darkens_and_gives_way_then_springs_back() {
    let (stage, mut v) = Stage::new();
    v.set_theme(&solid(Rgba(0, 0, 0, 255))).unwrap();
    v.set_shape(Vector2 { x: W as f32, y: H as f32 }, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
    v.set_highlight(Some(RectF { x: 100.0, y: 10.0, w: 100.0, h: 40.0 }), 8.0, Rgba(255, 0, 0, 0x50)).unwrap();
    wait(300);
    let (rest, shade) = lit(stage.at).expect("lit");
    assert_eq!(rest, (100, 10, 200, 50));

    v.press(true, true).unwrap();
    wait(250);
    let (held, held_shade) = lit(stage.at).expect("held");
    assert!(held.0 > rest.0 && held.2 < rest.2 && held.1 > rest.1 && held.3 < rest.3, "gives way: {held:?}");
    assert!(held_shade > shade + 40, "darker: {shade} -> {held_shade}");

    v.press(false, true).unwrap();
    wait(700);
    let (back, back_shade) = lit(stage.at).expect("back");
    assert_eq!(back, rest);
    assert!(back_shade.abs_diff(shade) <= 3, "{shade} -> {back_shade}");

    // Without Windows' animations only the shade changes.
    v.press(true, false).unwrap();
    wait(250);
    let (still, still_shade) = lit(stage.at).expect("still");
    assert_eq!(still, rest);
    assert!(still_shade > shade + 40);
    v.press(false, false).unwrap();
    wait(400);
    assert!(lit(stage.at).expect("after").1.abs_diff(shade) <= 3);
}

#[test]
#[ignore = "shows a window and reads its pixels"]
fn live_confetti_flies_and_is_gone() {
    let (stage, mut v) = Stage::new();
    v.set_theme(&solid(Rgba(0, 0, 0, 255))).unwrap();
    v.set_shape(Vector2 { x: W as f32, y: H as f32 }, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
    wait(300);
    let lit = || crate::tools::capture::grab(stage.at).unwrap().px.chunks_exact(4).filter(|p| p[0] > 60 || p[1] > 60 || p[2] > 60).count();
    assert_eq!(lit(), 0, "the stage starts black");
    // Small, so it all stays inside the stage.
    v.confetti(Vector2 { x: W as f32 / 2.0, y: 4.0 }, 0.3, Rgba(0x3B, 0x82, 0xF6, 0xFF)).unwrap();
    wait(200);
    let flying = lit();
    assert!(flying > 40, "pieces in the air: {flying}");
    wait(1000);
    assert_eq!(lit(), 0, "all gone once it is over");
}
