use super::*;
use std::ffi::c_void;
use std::io::Write;
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::notes::{
    Note,
    panel::{NoteAction, NotesPanel},
};

#[test]
fn detached_feedback_ignores_editor_and_popup_backdrop() {
    let region = |x, w, action| HitRegion { rect: RectF { x, y: 0.0, w, h: 32.0 }, action: Action::Note(action), drag: false };
    let editor = region(0.0, 300.0, NoteAction::FocusEdit);
    let background = region(0.0, 190.0, NoteAction::SlashPopup);
    let button = region(4.0, 55.0, NoteAction::New);
    let hits = [editor, background, button];
    assert_eq!(feedback_target(&hits, 8.0, 5.0), Some(Action::Note(NoteAction::New)));
    for x in [61.0, 204.0, 350.0] { assert_eq!(feedback_target(&hits, x, 5.0), None); }
}

#[test]
fn detached_keyboard_navigation_enters_and_wraps_in_both_directions() {
    assert_eq!(focus_index(None, 0, false), None);
    assert_eq!(focus_index(None, 4, false), Some(0));
    assert_eq!(focus_index(None, 4, true), Some(3));
    assert_eq!(focus_index(Some(2), 4, false), Some(3));
    assert_eq!(focus_index(Some(2), 4, true), Some(1));
    assert_eq!(focus_index(Some(3), 4, false), Some(0));
    assert_eq!(focus_index(Some(0), 4, true), Some(3));
}

#[test]
fn placement_clamps_resize_and_negative_monitor_coordinates_to_work_area() {
    let work = RectI { left: -1680, top: -32, right: -400, bottom: 848 };
    let larger = RectI { left: -1800, top: -100, right: 40, bottom: 900 };
    assert_eq!(fit(larger, work), work);
    let crossing = RectI { left: -790, top: 0, right: -100, bottom: 520 };
    assert_eq!(fit(crossing, work), RectI { left: -1090, top: 0, right: -400, bottom: 520 });
    assert_eq!(fit(fit(crossing, work), work), fit(crossing, work));
}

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

#[test]
#[ignore = "only creates its own Windows on a verified isolated non-input QA desktop"]
fn owned_detached_theme_recolors_retained_surface_while_iconic(){
    use crate::panels::PanelId;
    use crate::ui::painter::Painter;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow,GetWindowPlacement,WINDOWPLACEMENT};
    let expected=std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("isolated private desktop");
    assert!(expected.starts_with("DotDeskmateQa-Notes-"));
    let own=unsafe{GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId())};
    let input=unsafe{OpenInputDesktop(0,0,0x0001)};
    let original=desktop_name(input);
    unsafe{CloseDesktop(input)};
    assert_eq!(desktop_name(own),expected);
    assert_ne!(original,expected);
    let _queue=crate::ui_thread().unwrap();
    let dev=RenderDevice::new().unwrap();
    let monitor=crate::monitors::enumerate().into_iter().find(|m|m.primary).unwrap();
    let(tx,_rx)=EventSender::new(HWND::default());
    let text=TextCache::default();
    let dark=crate::config::parse("theme=\"balatro\"").unwrap();
    let light=crate::config::parse("theme=\"light\"").unwrap();
    assert_ne!(dark.active_theme(),light.active_theme());

    // Use a synthetic model so actual HWND/render code can be tested
    // without opening either user's protected Notes/Todo store.
    struct Probe{app:PanelId,draws:u32,palette:Option<Theme>}
    impl Panel for Probe{
        fn id(&self)->PanelId{self.app}
        fn on_open(&mut self,_:&mut Ctx){}
        fn on_close(&mut self,_:&mut Ctx){}
        fn draw(&mut self,p:&mut Painter,_:RectF,_:&mut Vec<HitRegion>){self.draws+=1;self.palette=Some(p.theme.clone());}
        fn on_action(&mut self,_:&Action,_:&mut Ctx)->bool{false}
        fn on_event(&mut self,_:&AppEvent,_:&mut Ctx)->bool{false}
        fn tick_ms(&self)->Option<u32>{Some(30_000)}
    }
    let placement=|hwnd:HWND|{
        let mut p=WINDOWPLACEMENT{length:size_of::<WINDOWPLACEMENT>() as u32,..Default::default()};
        unsafe{GetWindowPlacement(hwnd,&mut p)}.unwrap();
        (p.rcNormalPosition.left,p.rcNormalPosition.top,p.rcNormalPosition.right,p.rcNormalPosition.bottom,p.showCmd)
    };
    for app in [DetachedApp::Notes,DetachedApp::Todo]{
        let mut w=match app{
            DetachedApp::Notes=>Window::create(&dev,&monitor,tx.clone()).unwrap(),
            DetachedApp::Todo=>Window::create_todo(&dev,&monitor,tx.clone()).unwrap(),
        };
        let hwnd=w.hwnd;
        let mut panel=Probe{app:if app==DetachedApp::Notes{PanelId::Notes}else{PanelId::Todo},draws:0,palette:None};
        let ctx_dark=Ctx{cfg:&dark,tx:&tx,hwnd,dev:&dev};
        let ctx_light=Ctx{cfg:&light,tx:&tx,hwnd,dev:&dev};
        w.prepare(&monitor);
        w.paint(&ctx_dark,&text,dark.active_theme(),&mut panel).unwrap();
        assert_eq!(panel.draws,1);
        assert_eq!(w.frame_style.as_ref().map(|(t,_)|t),Some(dark.active_theme()));
        assert_eq!(w.tick,Some(30_000));
        let _=unsafe{ShowWindow(hwnd,SW_SHOWNOACTIVATE)};
        let _=unsafe{ShowWindow(hwnd,SW_SHOWMINNOACTIVE)};
        assert!(unsafe{IsIconic(hwnd)}.as_bool()&&unsafe{IsWindowVisible(hwnd)}.as_bool());
        let before=placement(hwnd);
        let foreground=unsafe{GetForegroundWindow()};
        let retained=w.surface.as_ref().unwrap().0.as_raw();
        // Unchanged palette skips work; accepted theme change repaints
        // the exact existing surface, still iconic and without a UI tick.
        w.paint(&ctx_dark,&text,dark.active_theme(),&mut panel).unwrap();
        assert_eq!(panel.draws,1);
        assert_eq!(w.tick,None);
        w.paint(&ctx_light,&text,light.active_theme(),&mut panel).unwrap();
        assert_eq!(panel.draws,2);
        assert_eq!(panel.palette.as_ref(),Some(light.active_theme()));
        assert_eq!(w.frame_style.as_ref().map(|(t,_)|t),Some(light.active_theme()));
        assert_eq!(w.surface.as_ref().unwrap().0.as_raw(),retained);
        assert_eq!(w.tick,None);
        assert_eq!(placement(hwnd),before);
        assert_eq!(unsafe{GetForegroundWindow()},foreground);
        // Repeated redraw request does no work while minimized.
        w.paint(&ctx_light,&text,light.active_theme(),&mut panel).unwrap();
        assert_eq!(panel.draws,2);
        // Native restore plus normal layout repaint chooses real bounds
        // and restarts ordinary panel tick; still the exact same HWND.
        let _=unsafe{ShowWindow(hwnd,SW_SHOWNOACTIVATE)};
        assert!(!unsafe{IsIconic(hwnd)}.as_bool());
        w.paint(&ctx_light,&text,light.active_theme(),&mut panel).unwrap();
        assert_eq!(panel.draws,3);
        assert_eq!(w.hwnd,hwnd);
        assert_eq!(w.tick,Some(30_000));
        w.hide();
        eprintln!("owned {app:?}: same iconic HWND/placement/focus, retained themed surface repainted only on palette change, restore paint resumed");
    }
    let input=unsafe{OpenInputDesktop(0,0,0x0001)};
    assert_eq!(desktop_name(input),original);
    unsafe{CloseDesktop(input)};
}

#[test]
#[ignore = "only creates its own HWND on a verified isolated non-input QA desktop"]
fn owned_notes_window_reuses_the_native_hwnd_across_minimize_close_and_reopen() {
    let expected = std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("must run in the isolated QA desktop");
    assert!(expected.starts_with("DotDeskmateQa-Notes-"));
    let own = unsafe { GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId()) };
    let input = unsafe { OpenInputDesktop(0, 0, 0x0001) };
    let input_name = desktop_name(input);
    let _ = unsafe { CloseDesktop(input) };
    assert_eq!(desktop_name(own), expected);
    assert_ne!(input_name, expected);

    // Refuse production paths even if someone supplies an env var.
    // A unique absent file below the private temp folder is our sole store.
    let scratch = std::fs::canonicalize(std::env::var_os("DESKMATE_QA_NOTES_PRIVATE_DIR").expect("isolated scratch folder")).unwrap();
    let temp = std::fs::canonicalize(std::env::temp_dir()).unwrap();
    assert!(scratch.is_dir() && scratch.starts_with(&temp));
    assert!(scratch.file_name().is_some_and(|s| s.eq_ignore_ascii_case("native-final-owned")));
    let suite = scratch.parent().expect("private QA suite");
    assert_eq!(suite.parent(), Some(temp.as_path()));
    assert!(suite.file_name().is_some_and(|s| s.to_string_lossy().starts_with("DeskmateNotesFormatQA-")));
    let fixture = scratch.join(format!("notes-window-fixture-{}.json", std::process::id()));
    let mut seed = std::fs::OpenOptions::new().write(true).create_new(true).open(&fixture).unwrap();
    serde_json::to_writer(&mut seed, &[Note { text: "Fixture notes\n- [ ] Only synthetic data".into(), at_ms: 0 }]).unwrap();
    seed.flush().unwrap();
    drop(seed);

    eprintln!("Notes QA: private desktop and fixture guarded");
    let _queue = crate::ui_thread().expect("fixture dispatcher");
    let dev = RenderDevice::new().expect("fixture compositor");
    eprintln!("Notes QA: renderer initialized");
    let monitor = crate::monitors::enumerate().into_iter().find(|m| m.primary).expect("fixture monitor");
    let (tx, rx) = EventSender::new(HWND::default());
    let mut window = Window::create(&dev, &monitor, tx.clone()).expect("create actual Notes HWND");
    eprintln!("Notes QA: native window created");
    let hwnd = window.hwnd;
    let icon = dock_icon(&dev).expect("read embedded Notes icon");
    let pixels = unsafe { icon.GetPixelSize() };
    assert_eq!((pixels.width, pixels.height), (64, 64));
    eprintln!("Notes QA: embedded icon decoded");
    assert!(owns(hwnd));
    assert!(!window.is_open());
    assert_eq!(open_generation(hwnd),None, "a created but unpresented HWND has no motion generation");
    assert_eq!(unsafe { GetWindow(hwnd, GW_OWNER) }.unwrap_or_default(), HWND::default());
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    assert_eq!(style & (WS_THICKFRAME.0 | WS_MINIMIZEBOX.0), WS_THICKFRAME.0 | WS_MINIMIZEBOX.0);

    let inbox = || {
        rx.try_iter()
            .filter_map(|event| match event {
                AppEvent::NotesWindow(note) => Some(note),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let mut notes = NotesPanel::load_window_fixture(fixture.clone(), tx.clone());
    let config = Config::default();
    let theme = config.active_theme();
    let text = TextCache::default();
    let mut compact = Ctx { cfg: &config, tx: &tx, hwnd: HWND::default(), dev: &dev };
    const WAIT: Duration = Duration::from_secs(3);
    let until = Instant::now() + WAIT;
    loop {
        let e = rx.recv_timeout(until.saturating_duration_since(Instant::now())).expect("private Notes load");
        if notes.on_event(&e, &mut compact) {
            break;
        }
    }
    eprintln!("Notes QA: shared Notes loaded");
    let initial = dev.create_surface(560.0, 330.0).unwrap();
    let compact_hits = |notes: &mut NotesPanel| {
        let mut hits = Vec::new();
        draw_on(&initial, &dev.dwrite, &text, theme, 1.0, |p| {
            notes.draw(p, RectF { x: 0.0, y: 0.0, w: 560.0, h: 330.0 }, &mut hits);
        })
        .unwrap();
        hits
    };
    assert!(compact_hits(&mut notes).iter().any(|h| h.action == Action::Note(NoteAction::OpenFull)), "actual Notch Notes has the full-window affordance");
    assert!(notes.on_action(&Action::Note(NoteAction::ShowPreview), &mut compact));
    let checklist_hit = |hits: &[HitRegion], state| {
        hits.iter().find_map(|h| match h.action {
            Action::Note(NoteAction::MarkdownTask { checked, .. }) if checked == state => Some(h.action.clone()),
            _ => None,
        })
    };
    let unchecked = checklist_hit(&compact_hits(&mut notes), false).expect("unchecked fixture in compact Notes");
    notes.notes_handoff();
    window.prepare(&monitor);
    let mut detached = Ctx { cfg: &config, tx: &tx, hwnd, dev: &dev };
    notes.on_open(&mut detached);
    window.paint(&detached, &text, theme, &mut notes).expect("draw actual detached Notes");
    #[cfg(not(feature = "store"))]
    assert_eq!(crate::platform::win_facts::window_aumid(hwnd).as_deref(), Some(DetachedApp::Notes.app_id()));
    {
        let _keyboard = crate::ui::field::owned_notes_fixture_keyboard(hwnd);
        let find = Input::Key { key: u16::from(b'F'), shift: false, ctrl: true, repeat: false };
        assert!(window.input(find, &mut notes, &mut detached));
        assert!(!window.input(Input::Char(6, TextInput::default()), &mut notes, &mut detached));
        for c in "synthetic".encode_utf16() {
            assert!(window.input(Input::Char(c, TextInput::default()), &mut notes, &mut detached));
        }
        window.paint(&detached, &text, theme, &mut notes).unwrap();
        assert!(window.hits.iter().any(|h| h.action == Action::Note(NoteAction::Open(0))));
        assert!(window.hits.iter().any(|h| h.action == Action::Note(NoteAction::ClearSearch)));
        assert!(window.input(Input::Char(27, TextInput::default()), &mut notes, &mut detached));
        window.paint(&detached, &text, theme, &mut notes).unwrap();
        assert!(!window.hits.iter().any(|h| h.action == Action::Note(NoteAction::ClearSearch)));
    }
    assert_eq!(checklist_hit(&window.hits, false), Some(unchecked.clone()));
    assert!(!window.hits.iter().any(|h| h.action == Action::Note(NoteAction::OpenFull)), "no nested duplicate launch");
    // Same detached HWND that the Dock opens. Hover, press and cancel on
    // the rendered fixture checklist must never toggle it or alter the note.
    let r = window.hits.iter().find(|h| h.action == unchecked).unwrap().rect;
    let scale = dpi(hwnd) as f32 / 96.0;
    let x = ((r.x + r.w / 2.0) * scale).round() as i32;
    let y = ((r.y + r.h / 2.0) * scale).round() as i32;
    assert!(window.input(Input::Down(x, y), &mut notes, &mut detached));
    assert_eq!(window.hovered.as_ref(), Some(&unchecked));
    assert_eq!(window.pressed.as_ref(), Some(&unchecked));
    window.paint(&detached, &text, theme, &mut notes).unwrap();
    assert!(window.input(Input::Cancel, &mut notes, &mut detached));
    assert!(window.hovered.is_none() && window.pressed.is_none());
    assert!(checklist_hit(&window.hits, false).is_some());
    let lp = LPARAM((((y as u16 as u32) << 16) | x as u16 as u32) as isize);
    unsafe { SendMessageW(hwnd, WM_MOUSEMOVE, None, Some(lp)) };
    let movement = inbox().into_iter().find(|e| e.input == Input::Move).expect("uncaptured native mouse move was delivered");
    assert!(window.input(movement.input, &mut notes, &mut detached));
    assert_eq!(window.hovered.as_ref(), Some(&unchecked));
    unsafe {
        SendMessageW(hwnd, 0x02A3, None, None);
        SendMessageW(hwnd, WM_MOUSEMOVE, None, Some(lp));
    }
    let reentry = inbox().into_iter().filter(|e| e.input == Input::Move).collect::<Vec<_>>();
    assert_eq!(reentry.len(), 1, "leave/re-entry share one latest-position frame");
    assert!(!window.input(reentry[0].input, &mut notes, &mut detached), "same target should not redraw");
    assert_eq!(window.hovered.as_ref(), Some(&unchecked));
    unsafe { SendMessageW(hwnd, 0x02A3, None, None) };
    let leave = inbox().into_iter().find(|e| e.input == Input::Move).unwrap();
    assert!(window.input(leave.input, &mut notes, &mut detached));
    assert!(window.hovered.is_none());
    // Focus a rendered checklist without asking Windows for foreground.
    let tab = Input::Key { key: VK_TAB.0, shift: false, ctrl: false, repeat: false };
    for _ in 0..window.hits.len() {
        assert!(window.input(tab, &mut notes, &mut detached));
        if window.key_focus.as_ref() == Some(&unchecked) {
            break;
        }
    }
    assert_eq!(window.key_focus, Some(unchecked));
    let space = |repeat| Input::Key { key: VK_SPACE.0, shift: false, ctrl: false, repeat };
    assert!(window.input(space(false), &mut notes, &mut detached));
    assert!(!window.input(Input::Char(u16::from(b' '), crate::panels::TextInput::default()), &mut notes, &mut detached), "translated WM_CHAR must not double-activate a checklist");
    assert!(window.input(space(true), &mut notes, &mut detached));
    window.paint(&detached, &text, theme, &mut notes).unwrap();
    assert!(checklist_hit(&window.hits, true).is_some());

    unsafe { SendMessageW(hwnd, WM_CHAR, Some(WPARAM(0x13)), None) };
    let save = inbox().into_iter().find(|e| matches!(e.input, Input::Char(0x13, _))).expect("actual Ctrl+S WM_CHAR delivery");
    assert!(window.accepts(save));
    assert!(window.input(save.input, &mut notes, &mut detached));
    let until = Instant::now() + WAIT;
    loop {
        let event = rx.recv_timeout(until.saturating_duration_since(Instant::now())).expect("private Notes Ctrl+S acknowledgment");
        if notes.on_event(&event, &mut detached)
            && crate::kept::Snapshot::load::<Vec<Note>>(&fixture).is_ok_and(|(_, items)| items.len() == 1 && items[0].text.as_ref() == "Fixture notes\n- [x] Only synthetic data")
        {
            break;
        }
    }
    eprintln!("Notes QA: both Notes surfaces, keyboard action and Ctrl+S save verified");
    assert_eq!(window.hwnd, hwnd);
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
    assert!(unsafe { IsWindowVisible(hwnd) }.as_bool());
    window.prepare(&monitor); // second entry path must not create/reset the window
    assert_eq!(window.hwnd, hwnd);

    let mut old = RECT::default();
    unsafe { GetClientRect(hwnd, &mut old) }.unwrap();
    let mut outer = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut outer) }.unwrap();
    let _ = inbox();
    window.dispatch.layout_posted.set(false);
    unsafe {
        SetWindowPos(hwnd, None, 0, 0, rect(outer).width() - 48, rect(outer).height() - 36, SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER).expect("resize only owned fixture");
    }
    let mut now = RECT::default();
    unsafe { GetClientRect(hwnd, &mut now) }.unwrap();
    assert!(old.right > now.right && old.bottom > now.bottom);
    assert!(inbox().iter().any(|e| window.accepts(*e) && e.input == Input::Layout));

    eprintln!("Notes QA: native resize verified");
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWMINNOACTIVE) };
    assert!(unsafe { IsIconic(hwnd) }.as_bool());
    assert!(window.is_open() && owns(hwnd), "minimize is not a Notes close");
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
    assert!(!unsafe { IsIconic(hwnd) }.as_bool());

    unsafe { SendMessageW(hwnd, WM_CLOSE, None, None) };
    let close = inbox().into_iter().find(|e| e.input == Input::Close).expect("actual native close dispatch");
    assert!(window.accepts(close));
    assert!(unsafe { IsWindow(Some(hwnd)) }.as_bool());
    window.hide(); // application close policy: keep the owner/model and release the surface
    notes.notes_handoff();
    assert!(checklist_hit(&compact_hits(&mut notes), true).is_some(), "same edited note when back in Notch");
    assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
    assert!(!window.accepts(close));
    window.prepare(&monitor);
    assert_eq!(window.hwnd, hwnd);
    assert!(!window.accepts(close), "an old queued close cannot hide a newly reopened instance");
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
    assert!(unsafe { IsWindowVisible(hwnd) }.as_bool());
    eprintln!("Notes QA: native minimize and close/reopen verified, destroying owned resources");
    drop(window);
    assert!(!owns(hwnd));
    assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
    eprintln!("Notes QA: native window destroyed safely");
    assert!(notes.prepare_remove());
    drop(notes);
    std::fs::remove_file(fixture).unwrap();
}

#[test]
#[ignore = "uses only a guarded inactive QA desktop, one owned Notes HWND and a disposable synthetic note"]
fn owned_notes_window_accepts_one_native_slash_command_and_saves_the_same_note() {
    use crate::notes::slash::SlashCommand;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_OEM_2, VK_RETURN, VK_UP};

    let expected = std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("must run in a private QA desktop");
    assert!(expected.starts_with("DotDeskmateQa-Notes-"));
    let thread = unsafe { GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId()) };
    let input = unsafe { OpenInputDesktop(0, 0, 0x0001) };
    let original_input = desktop_name(input);
    let _ = unsafe { CloseDesktop(input) };
    assert_eq!(desktop_name(thread), expected);
    assert_ne!(original_input, expected);
    let scratch = std::fs::canonicalize(std::env::var_os("DESKMATE_QA_NOTES_PRIVATE_DIR").expect("private QA path")).unwrap();
    let temp = std::fs::canonicalize(std::env::temp_dir()).unwrap();
    let root = scratch.parent().unwrap();
    assert_eq!(root.parent(), Some(temp.as_path()));
    assert!(root.file_name().is_some_and(|s| s.to_string_lossy().starts_with("DeskmateNotesSlashQA-")));
    assert!(scratch.file_name().is_some_and(|s| s == "native-slash-owned"));
    assert_eq!(std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap(), scratch);
    let fixture = scratch.join(format!("synthetic-slash-{}.json", std::process::id()));
    let mut contents = std::fs::OpenOptions::new().write(true).create_new(true).open(&fixture).unwrap();
    contents.write_all(b"[]").unwrap();
    drop(contents);

    let _queue = crate::ui_thread().expect("private dispatcher");
    let dev = RenderDevice::new().expect("private compositor");
    let monitor = crate::monitors::enumerate().into_iter().find(|m| m.primary).expect("fixture monitor");
    let (tx, rx) = EventSender::new(HWND::default());
    let mut window = Window::create(&dev, &monitor, tx.clone()).expect("create owned Notes HWND");
    let hwnd = window.hwnd;
    assert!(owns(hwnd));
    let _keyboard = crate::ui::field::owned_notes_fixture_keyboard(hwnd);
    window.prepare(&monitor);
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
    let mut notes = NotesPanel::load_window_fixture(fixture.clone(), tx.clone());
    let cfg = Config::default();
    let text = TextCache::default();
    let mut ctx = Ctx { cfg: &cfg, tx: &tx, hwnd, dev: &dev };
    const WAIT: Duration = Duration::from_secs(4);
    let until = Instant::now() + WAIT;
    loop {
        let e = rx.recv_timeout(until.saturating_duration_since(Instant::now())).expect("disposable Notes read");
        if notes.on_event(&e, &mut ctx) {
            break;
        }
    }
    window.paint(&ctx, &text, cfg.active_theme(), &mut notes).unwrap();

    let send = |window: &mut Window, notes: &mut NotesPanel, ctx: &mut Ctx<'_>, message, wparam, lparam| {
        unsafe { SendMessageW(hwnd, message, Some(WPARAM(wparam)), Some(LPARAM(lparam))) };
        let mut draw = false;
        for event in rx.try_iter() {
            match event {
                AppEvent::NotesWindow(change) if window.accepts(change) => draw |= window.input(change.input, notes, ctx),
                other => draw |= notes.on_event(&other, ctx),
            }
        }
        if draw {
            window.paint(ctx, &text, cfg.active_theme(), notes).unwrap();
        }
    };
    let point = |x: f32, y: f32| {
        let scale = dpi(hwnd) as f32 / 96.;
        let px = (x * scale).round() as i32;
        let py = (y * scale).round() as i32;
        assert!((0..=i16::MAX as i32).contains(&px) && (0..=i16::MAX as i32).contains(&py));
        LPARAM((((py as u32) << 16) | (px as u32)) as isize).0
    };
    let press = |window: &mut Window, notes: &mut NotesPanel, ctx: &mut Ctx<'_>, rect: RectF| {
        let lp = point(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
        send(window, notes, ctx, WM_LBUTTONDOWN, 0, lp);
        send(window, notes, ctx, WM_LBUTTONUP, 0, lp);
    };
    let key = |window: &mut Window, notes: &mut NotesPanel, ctx: &mut Ctx<'_>, key: u16| {
        send(window, notes, ctx, WM_KEYDOWN, usize::from(key), 0x0035_0001);
    };
    let typed = |window: &mut Window, notes: &mut NotesPanel, ctx: &mut Ctx<'_>, text: &str| {
        for c in text.bytes() {
            let vk = match c {
                b'/' => VK_OEM_2.0,
                b'\r' => VK_RETURN.0,
                0x1b => VK_ESCAPE.0,
                _ => u16::from(c.to_ascii_uppercase()),
            };
            key(window, notes, ctx, vk);
            send(window, notes, ctx, WM_CHAR, usize::from(c), 0x0035_0001);
        }
    };
    let popup = |window: &Window| window.hits.iter().find(|h| h.action == Action::Note(NoteAction::SlashPopup)).map(|h| h.rect);
    let row = |window: &Window, choice: SlashCommand| {
        window.hits.iter().find(|h| matches!(h.action, Action::Note(NoteAction::SlashSelect { command, .. }) if command == choice)).map(|h| h.rect)
    };
    let new = window.hits.iter().find(|h| h.action == Action::Note(NoteAction::New)).expect("rendered New note button").rect;
    press(&mut window, &mut notes, &mut ctx, new);

    // Exact production event delivery from a private HWND. User keyboard and mouse never move.
    typed(&mut window, &mut notes, &mut ctx, "/h2");
    assert!(popup(&window).is_some(), "physical slash and query must paint a menu");
    assert!(row(&window, SlashCommand::Heading2).is_some());
    assert!(row(&window, SlashCommand::Heading1).is_none());
    typed(&mut window, &mut notes, &mut ctx, "\r");
    send(&mut window, &mut notes, &mut ctx, WM_KEYDOWN, usize::from(VK_RETURN.0), 0x4035_0001);
    send(&mut window, &mut notes, &mut ctx, WM_CHAR, usize::from(b'\r'), 0x4035_0001);
    typed(&mut window, &mut notes, &mut ctx, "Plan\r/");
    assert!(popup(&window).is_some(), "normal Enter must permit another blank-line slash");
    key(&mut window, &mut notes, &mut ctx, VK_DOWN.0);
    key(&mut window, &mut notes, &mut ctx, VK_UP.0);
    typed(&mut window, &mut notes, &mut ctx, "todo");
    let board = popup(&window).unwrap();
    let header = RectF { y: board.y + 3.0, h: 12.0, ..board };
    press(&mut window, &mut notes, &mut ctx, header);
    assert!(popup(&window).is_some(), "palette chrome must not leak a click into the editor");
    let target = row(&window, SlashCommand::Checklist).expect("painted clicked command");
    press(&mut window, &mut notes, &mut ctx, target);
    assert!(popup(&window).is_none());
    typed(&mut window, &mut notes, &mut ctx, "Ship");
    send(&mut window, &mut notes, &mut ctx, WM_CHAR, 0x13, 0);

    let until = Instant::now() + WAIT;
    loop {
        if crate::kept::Snapshot::load::<Vec<Note>>(&fixture).is_ok_and(|(_, rows)| rows.len() == 1 && rows[0].text.as_ref() == "## Plan\n- [ ] Ship") {
            break;
        }
        assert!(Instant::now() < until, "Ctrl+S did not persist exactly one command per user action");
        if let Ok(event) = rx.recv_timeout(Duration::from_millis(25)) {
            notes.on_event(&event, &mut ctx);
        }
    }
    assert!(notes.prepare_remove());
    eprintln!("Slash QA: verified one Enter, one painted pointer action, and exact single-writer Ctrl+S bytes");

    let new = window.hits.iter().find(|h| h.action == Action::Note(NoteAction::New)).unwrap().rect;
    press(&mut window, &mut notes, &mut ctx, new);
    send(&mut window, &mut notes, &mut ctx, WM_CHAR, usize::from(b'/'), 0);
    assert!(popup(&window).is_none(), "unproven WM_CHAR must remain literal");
    typed(&mut window, &mut notes, &mut ctx, " literal\r/");
    assert!(popup(&window).is_some());
    key(&mut window, &mut notes, &mut ctx, windows::Win32::UI::Input::KeyboardAndMouse::VK_BACK.0);
    send(&mut window, &mut notes, &mut ctx, WM_CHAR, 8, 0x000e_0001);
    assert!(popup(&window).is_none(), "removing the trigger with Backspace closes the menu");
    typed(&mut window, &mut notes, &mut ctx, "/\u{1b}");
    assert!(popup(&window).is_none(), "Escape must close the palette without leaving the editor");
    typed(&mut window, &mut notes, &mut ctx, "kept\r");
    send(&mut window, &mut notes, &mut ctx, WM_IME_STARTCOMPOSITION, 0, 0);
    key(&mut window, &mut notes, &mut ctx, VK_OEM_2.0);
    send(&mut window, &mut notes, &mut ctx, WM_IME_CHAR, usize::from(b'/'), 0x0035_0001);
    assert!(popup(&window).is_none(), "IME slash stays literal even with a scan code");
    send(&mut window, &mut notes, &mut ctx, WM_IME_ENDCOMPOSITION, 0, 0);
    typed(&mut window, &mut notes, &mut ctx, "IME\r/");
    assert!(popup(&window).is_some());
    key(&mut window, &mut notes, &mut ctx, VK_TAB.0);
    send(&mut window, &mut notes, &mut ctx, WM_CHAR, 9, 0x000f_0001);
    assert!(popup(&window).is_none());
    assert!(window.key_focus.is_some());
    assert!(!matches!(window.key_focus, Some(Action::Note(NoteAction::SlashPopup | NoteAction::SlashSelect { .. }))), "Tab never focuses a stale popup hit");

    // Render compact with the same panel, after closing the owned full window.
    window.hide();
    notes.notes_handoff();
    let surface = dev.create_surface(560.0, 260.0).unwrap();
    let mut hits = Vec::new();
    draw_on(&surface, &dev.dwrite, &text, cfg.active_theme(), 1., |p| {
        notes.draw(p, RectF { x: 14., y: 41., w: 532., h: 207. }, &mut hits);
    })
    .unwrap();
    assert!(hits.iter().any(|h| h.action == Action::Note(NoteAction::OpenFull)));
    assert!(!hits.iter().any(|h| h.action == Action::Note(NoteAction::SlashPopup)));
    assert!(notes.prepare_remove());
    let (_, rows) = crate::kept::Snapshot::load::<Vec<Note>>(&fixture).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].text.as_ref(), "/ literal\n/kept\n/IME\n/");
    assert_eq!(rows[1].text.as_ref(), "## Plan\n- [ ] Ship");

    // Exercise /table via actual native messages in the same private window,
    // then verify the synthetic file through the existing writer. A single
    // Ctrl+Z must recover the literal query, not part of a template.
    window.prepare(&monitor);
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
    notes.on_open(&mut ctx);
    window.paint(&ctx, &text, cfg.active_theme(), &mut notes).unwrap();
    let new = window.hits.iter().find(|h| h.action == Action::Note(NoteAction::New)).unwrap().rect;
    press(&mut window, &mut notes, &mut ctx, new);
    typed(&mut window, &mut notes, &mut ctx, "/table");
    assert!(row(&window, SlashCommand::Table).is_some());
    typed(&mut window, &mut notes, &mut ctx, "\r");
    assert!(popup(&window).is_none());
    send(&mut window, &mut notes, &mut ctx, WM_CHAR, 0x13, 0);
    assert!(notes.prepare_remove());
    let (_, rows) = crate::kept::Snapshot::load::<Vec<Note>>(&fixture).unwrap();
    assert_eq!(rows.len(), 3);
    let template = &rows[0].text;
    let doc = crate::notes::markdown::parse(template);
    assert!(!doc.truncated);
    assert!(matches!(&doc.blocks[..], [block] if matches!(&block.kind,
        crate::notes::markdown::BlockKind::Table { header, rows, align }
        if header.len() >= 2 && align.len() == header.len() && rows.iter().all(|row| row.len() == header.len())
    )));
    assert!(template.lines().nth(1).is_some_and(|line| line.contains("---")));

    send(&mut window, &mut notes, &mut ctx, WM_CHAR, 0x1a, 0);
    send(&mut window, &mut notes, &mut ctx, WM_CHAR, 0x13, 0);
    assert!(notes.prepare_remove());
    let (_, rows) = crate::kept::Snapshot::load::<Vec<Note>>(&fixture).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].text.as_ref(), "/table");
    assert_eq!(rows[1].text.as_ref(), "/ literal\n/kept\n/IME\n/");
    assert_eq!(rows[2].text.as_ref(), "## Plan\n- [ ] Ship");
    eprintln!("Table QA: one native command saved a valid GFM table; one undo restored the literal synthetic query");

    assert_eq!(window.hwnd, hwnd);
    drop(window);
    drop(notes);
    std::fs::remove_file(fixture).unwrap();
    let input = unsafe { OpenInputDesktop(0, 0, 0x0001) };
    assert_eq!(desktop_name(input), original_input);
    let _ = unsafe { CloseDesktop(input) };
    eprintln!("Slash QA: untouched input desktop, literal slash/Escape and full-to-compact single writer verified");
}


// Read-only diagnostic for the isolated real Dock → Notes end-to-end fixture.
impl Window {
    pub(crate) fn qa_hit_for_dock_route(&self, action: &Action) -> Option<RectF> {
        self.hits.iter().rev().find(|h| &h.action == action).map(|h| h.rect)
    }
}
