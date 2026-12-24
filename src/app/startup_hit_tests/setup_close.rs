//! Native app-side setup handshake on an owned, non-input desktop only.
use super::*;
use crate::events::{setup_close_gate_name, WM_APP_SETUP_CLOSE_QUERY, WM_APP_SETUP_CLOSE_REQUEST,
    SETUP_CLOSE_READY, SETUP_CLOSE_BUSY, SETUP_CLOSE_BLOCKED, SETUP_CLOSE_ACCEPTED};
use crate::todo::panel::{TodoAction, TodoPanel};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{CreateSemaphoreW, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging as win;

struct Owned(HWND);
impl Drop for Owned {
    fn drop(&mut self) {
        if unsafe { win::IsWindow(Some(self.0)) }.as_bool() {
            unsafe { let _ = win::DestroyWindow(self.0); }
        }
    }
}
struct Ticket(HANDLE, usize);
impl Ticket {
    fn fresh() -> Self {
        std::thread::sleep(Duration::from_millis(2));
        let deadline = (unsafe { GetTickCount64() } as usize).wrapping_add(4000);
        Self::at(deadline)
    }
    fn at(deadline: usize) -> Self {
        let name = setup_close_gate_name(std::process::id(), deadline);
        let h = unsafe { CreateSemaphoreW(None, 1, 1, &name) }.unwrap();
        Self(h, deadline)
    }
    fn take(&self) -> bool { unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 } }
}
impl Drop for Ticket {
    fn drop(&mut self) { unsafe { let _ = CloseHandle(self.0); } }
}
fn pump() {
    let mut m = win::MSG::default();
    for _ in 0..64 {
        if !unsafe { win::PeekMessageW(&mut m, None, 0, 0, win::PM_REMOVE) }.as_bool() { break }
        if m.message != win::WM_QUIT { unsafe { win::DispatchMessageW(&m); } }
    }
}
fn send(hwnd: HWND, message: u32, arg: usize) -> usize {
    // Sender is a different thread. The target uses the shipped WndProc and
    // InSendMessageEx guard instead of accepting a local or posted imitation.
    let raw = hwnd.0 as isize;
    let worker = std::thread::spawn(move || {
        let mut result = 0usize;
        let sent = unsafe { win::SendMessageTimeoutW(HWND(raw as *mut _), message, WPARAM(arg), LPARAM(0),
            win::SMTO_ABORTIFHUNG, 3000, Some(&mut result)) };
        assert_ne!(sent.0, 0, "private native SendMessageTimeout failed");
        result
    });
    let start = Instant::now();
    while !worker.is_finished() {
        pump();
        assert!(start.elapsed() < Duration::from_secs(4), "private receiver timed out");
        std::thread::sleep(Duration::from_millis(3));
    }
    worker.join().unwrap()
}
struct NotesRefusal { blocked: Rc<Cell<bool>>, calls: Rc<Cell<u32>>, cancel_during_save: Rc<Cell<isize>> }
impl Panel for NotesRefusal {
    fn id(&self) -> PanelId { PanelId::Notes }
    fn on_open(&mut self, _: &mut Ctx) {}
    fn on_close(&mut self, _: &mut Ctx) {}
    fn prepare_remove(&mut self) -> bool {
        self.calls.set(self.calls.get() + 1);
        let cancel = self.cancel_during_save.replace(0);
        if cancel != 0 { assert_eq!(unsafe { WaitForSingleObject(HANDLE(cancel as *mut _), 0) }, WAIT_OBJECT_0); }
        !self.blocked.get()
    }
    fn draw(&mut self, _: &mut Painter, _: RectF, _: &mut Vec<HitRegion>) {}
    fn on_action(&mut self, _: &Action, _: &mut Ctx) -> bool { false }
    fn on_event(&mut self, _: &AppEvent, _: &mut Ctx) -> bool { false }
}
fn todo_edit(app: &mut App, c: char) {
    let hwnd = app.todo_window.as_ref().expect("owned detached Todo keyboard target").hwnd;
    let mut ctx = Ctx { cfg: &app.cfg.current, tx: &app.tx, hwnd, dev: &app.dev };
    let panel = app.panels.iter_mut().find(|p| p.id() == PanelId::Todo).unwrap();
    assert!(panel.on_action(&Action::Todo(TodoAction::Write), &mut ctx));
    assert!(panel.on_char(c, &mut ctx));
}
fn with_app<T>(hwnd: HWND, f: impl FnOnce(&mut App)->T) -> T {
    let ptr = unsafe { win::GetWindowLongPtrW(hwnd, win::GWLP_USERDATA) } as *mut App;
    assert!(!ptr.is_null());
    // All work here is on the owning thread, without native message dispatch.
    f(unsafe { &mut *ptr })
}
fn is_live(hwnd: HWND) -> bool { unsafe { win::IsWindow(Some(hwnd)) }.as_bool() }

#[test]
#[ignore = "private non-input desktop: actual app installer receiver, synthetic Notes refusal and actual Todo draft"]
fn native_setup_close_gate_preserves_drafts_rejects_cancel_and_accepts_safe_exit() {
    let expected = std::env::var("DESKMATE_QA_NONINPUT_DESKTOP").expect("isolated desktop required");
    assert!(expected.starts_with("DotDeskmateQa-Notes-"));
    let ours = unsafe { GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId()) };
    let input = unsafe { OpenInputDesktop(0, 0, 1) };
    assert_eq!(desktop_name(ours), expected);
    assert_ne!(desktop_name(input), expected);
    unsafe { CloseDesktop(input); }
    let _queue = crate::ui_thread().unwrap();
    let hwnd = overlay::create().unwrap();
    let _owned = Owned(hwnd);

    let (tx, rx) = EventSender::new(hwnd);
    let (mut cfg, _) = ConfigHolder::startup(Ok("panels = [\"ai\"]\npanels_version = 1".into()));
    cfg.current.general.show_tray_icon = false;
    cfg.current.general.updates = false;
    cfg.current.general.start_with_windows = false;
    cfg.current.taskbar.enabled = false;
    let mut app = App::hidden(cfg, tx, rx).unwrap();
    app.todo_window = Some(crate::window::notes::Window::create_todo(&app.dev, &app.monitor, app.tx.clone()).unwrap());
    let todo_hwnd = app.todo_window.as_ref().unwrap().hwnd;
    assert!(crate::window::notes::todo_owns(todo_hwnd));
    let _keyboard = crate::ui::field::owned_notes_fixture_keyboard(todo_hwnd);
    let blocked = Rc::new(Cell::new(true));
    let calls = Rc::new(Cell::new(0));
    let cancel_during_save = Rc::new(Cell::new(0));
    // The real Todo composer gets a draft; no task is submitted, no store
    // is opened, and the Notes refusal probe never touches a user file.
    let scratch = std::env::temp_dir().join(format!("DeskmateSetupNativeQA-{}-{}", std::process::id(), App::now_ms()));
    assert!(!scratch.exists());
    app.panels = vec![Box::new(NotesRefusal { blocked: blocked.clone(), calls: calls.clone(), cancel_during_save: cancel_during_save.clone() }),
        Box::new(TodoPanel::for_fixture(scratch.join("todo.json")))];
    todo_edit(&mut app, 'x');
    assert!(!app.panels[1].prepare_remove());
    app.resize_content().unwrap(); app.place(SizeClass::Collapsed, false).unwrap(); app.redraw();
    overlay::attach(hwnd, Box::new(app));

    pump();
    assert_eq!(send(hwnd, WM_APP_SETUP_CLOSE_QUERY, 0), SETUP_CLOSE_READY);
    assert_eq!(calls.get(), 0, "capability query cannot save or discard");
    let held = Ticket::fresh();
    overlay::qa_setup_with_busy(|| {
        assert_eq!(send(hwnd, WM_APP_SETUP_CLOSE_QUERY, 0), SETUP_CLOSE_BUSY);
        assert_eq!(send(hwnd, WM_APP_SETUP_CLOSE_REQUEST, held.1), SETUP_CLOSE_BUSY);
    });
    assert!(held.take(), "busy must not consume ticket");
    assert_eq!(calls.get(), 0);
    drop(held);

    let invalid = (unsafe { GetTickCount64() } as usize).wrapping_sub(1);
    let expired = Ticket::at(invalid);
    assert_ne!(send(hwnd, WM_APP_SETUP_CLOSE_REQUEST, invalid), SETUP_CLOSE_ACCEPTED);
    assert!(expired.take());
    drop(expired);
    let cancelled = Ticket::fresh();
    assert!(cancelled.take());
    assert_ne!(send(hwnd, WM_APP_SETUP_CLOSE_REQUEST, cancelled.1), SETUP_CLOSE_ACCEPTED);
    assert!(is_live(hwnd));
    drop(cancelled);
    // Cancelled still-open ticket may run harmless save preflight; final claim is authoritative.
    let calls_after_cancel = calls.get();
    let posted = Ticket::fresh();
    unsafe { win::PostMessageW(Some(hwnd), WM_APP_SETUP_CLOSE_REQUEST, WPARAM(posted.1), LPARAM(0)).unwrap(); }
    pump();
    assert!(posted.take(), "posted message must not consume ticket");
    assert!(is_live(hwnd));
    drop(posted);
    let missing = Ticket::fresh();
    let deadline = missing.1;
    drop(missing);
    assert_ne!(send(hwnd, WM_APP_SETUP_CLOSE_REQUEST, deadline), SETUP_CLOSE_ACCEPTED);
    assert_eq!(calls.get(), calls_after_cancel, "posted/missing tickets cannot invoke save guards");

    let first = Ticket::fresh();
    assert_eq!(send(hwnd, WM_APP_SETUP_CLOSE_REQUEST, first.1), SETUP_CLOSE_BLOCKED);
    assert!(is_live(hwnd));
    drop(first);
    blocked.set(false);
    let second = Ticket::fresh();
    assert_eq!(send(hwnd, WM_APP_SETUP_CLOSE_REQUEST, second.1), SETUP_CLOSE_BLOCKED);
    assert!(is_live(hwnd));
    with_app(hwnd, |app| {
        assert!(!app.panels[1].prepare_remove(), "real unsent Todo draft remains");
        todo_edit(app, '\u{8}');
        assert!(app.panels[1].prepare_remove());
    });
    drop(second);
    assert!(!scratch.exists());

    let racing = Ticket::fresh();
    cancel_during_save.set(racing.0.0 as isize);
    assert_eq!(send(hwnd, WM_APP_SETUP_CLOSE_REQUEST, racing.1), SETUP_CLOSE_BLOCKED);
    assert_eq!(cancel_during_save.get(), 0, "cancellation happened inside real save preflight");
    assert!(is_live(hwnd), "clean app cannot close after its request was revoked");
    drop(racing);

    let good = Ticket::fresh();
    let answer = send(hwnd, WM_APP_SETUP_CLOSE_REQUEST, good.1);
    assert_eq!(answer, SETUP_CLOSE_ACCEPTED);
    pump();
    assert!(!is_live(hwnd), "safe request must destroy exact app HWND");
    assert_eq!(unsafe { WaitForSingleObject(good.0, 0) }, WAIT_TIMEOUT, "only one ticket credit");
    assert!(!scratch.exists());
    eprintln!("native setup close: capability, busy, expired, cancelled, posted/missing tickets, Notes refusal, real Todo draft blocked; clean request closed exact owned app with one credit");
}


