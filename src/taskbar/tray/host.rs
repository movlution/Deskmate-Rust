//! Our `Shell_TrayWnd`: receives the icons apps add and passes every
//! message on to Windows' taskbar.
//!
//! Apps send their icons to the first window of that class. Ours is made
//! topmost so it comes first. It runs on its own thread, so a slow app or a
//! busy Explorer never holds up the bar.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{COLORREF, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualQuery};
use windows::Win32::UI::Shell::{SHLockShared, SHUnlockShared};
use windows::Win32::UI::WindowsAndMessaging::{
    CopyIcon, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, FindWindowW, GetMessageW, GetPropW, GetWindowRect, GetWindowThreadProcessId, HICON,
    HWND_TOPMOST, HTTRANSPARENT, InSendMessage, IsWindow, IsWindowVisible, LWA_ALPHA, MA_NOACTIVATE, MSG, PostMessageW, PostQuitMessage, RegisterClassExW, RemovePropW,
    SMTO_ABORTIFHUNG, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SendMessageTimeoutW, SetLayeredWindowAttributes, SetPropW, SetWindowPos,
    TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_COMMAND, WM_COPYDATA, WM_DESTROY, WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_NCHITTEST, WM_USER, WNDCLASSEXW, WNDPROC,
    WS_CHILD, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use super::parse::{
    ABMDATA_LEN, ABM_GETAUTOHIDEBAR, ABM_GETAUTOHIDEBAREX, ABM_GETSTATE, ABM_GETTASKBARPOS, ABS_ALWAYSONTOP, ABS_AUTOHIDE, AB_SHARED_LEN, AppBarQuery, NIF_ICON, NIM_ADD,
    TrayId, TrayMsg, match_monitor_bar, parse_appbar_query, parse_icon_query, parse_tray, write_taskbar_pos_shared,
};
use super::store::{TrayIcon, TrayStore};
use super::settings::IconSetting;
use super::{held, settings};
use super::wide_handle;
use crate::events::{AppEvent, EventSender};
use crate::layout::RectI;
use crate::log;
use crate::taskbar::explorer;

/// An icon's picture: our own copy, destroyed with the last reference.
#[derive(Debug)]
pub struct OwnedIcon {
    handle: isize,
    /// A fingerprint of its pixels (0: unknown).
    picture: u64,
}

impl OwnedIcon {
    /// Takes over `h`, which must be ours to destroy.
    pub fn new(h: HICON) -> OwnedIcon {
        OwnedIcon { handle: h.0 as isize, picture: picture_of(h) }
    }

    pub fn handle(&self) -> HICON {
        HICON(self.handle as *mut _)
    }
}

/// Two copies of the same picture are the same icon: many apps send theirs
/// again and again unchanged.
impl PartialEq for OwnedIcon {
    fn eq(&self, other: &Self) -> bool {
        self.handle == other.handle || (self.picture != 0 && self.picture == other.picture)
    }
}

/// A fingerprint of an icon's pixels and size; 0 when they can't be read.
fn picture_of(h: HICON) -> u64 {
    use windows::Win32::Graphics::Gdi::{BITMAP, DeleteObject, GetBitmapBits, GetObjectW};
    use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};
    let mut info = ICONINFO::default();
    if unsafe { GetIconInfo(h, &mut info) }.is_err() {
        return 0;
    }
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for bmp in [info.hbmColor, info.hbmMask] {
        if bmp.is_invalid() {
            continue;
        }
        let mut b = BITMAP::default();
        unsafe {
            if GetObjectW(bmp.into(), size_of::<BITMAP>() as i32, Some((&mut b as *mut BITMAP).cast())) != 0 {
                let mut bytes = vec![0u8; (b.bmWidthBytes.max(0) * b.bmHeight.max(0)) as usize];
                let got = GetBitmapBits(bmp, bytes.len() as i32, bytes.as_mut_ptr().cast()).max(0) as usize;
                hash = bytes[..got.min(bytes.len())].iter().fold(hash ^ ((b.bmWidth as u64) << 32 | b.bmHeight as u64), |h, x| (h ^ *x as u64).wrapping_mul(0x0100_0000_01b3));
            }
            let _ = DeleteObject(bmp.into());
        }
    }
    hash.max(1)
}

impl Drop for OwnedIcon {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyIcon(self.handle());
        }
    }
}

/// An icon as the bar sees it.
pub type Icon = TrayIcon<Arc<OwnedIcon>>;

/// One replacement dock bar's reported shell geometry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShellBar {
    pub hwnd: isize,
    pub screen: RectI,
    pub strip: RectI,
    pub edge: u32,
}

/// Snapshot of our taskbar state for shell queries and `Shell_TrayWnd` visibility.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShellState {
    pub active: bool,
    pub keeps_room: bool,
    pub autohide: bool,
    pub visible: bool,
    pub frame: RectI,
    pub bars: Vec<ShellBar>,
    pub primary: usize,
}

/// What the tray thread and the bar share.
struct Shared {
    store: Mutex<TrayStore<Arc<OwnedIcon>>>,
    /// Where each shown icon is on screen, for apps that ask.
    rects: Mutex<Vec<(TrayId, RectI)>>,
    /// Replacement taskbar state answered directly on `WM_COPYDATA`.
    shell: Mutex<ShellState>,
    /// Set by `stop`; any other `WM_CLOSE` is not ours to act on.
    stopping: AtomicBool,
    tx: EventSender,
    /// Windows' choices of icons. Reading them takes tens of milliseconds,
    /// so it is done on a thread of its own, never on the UI's.
    settings: Mutex<Arc<Vec<IconSetting>>>,
    /// A read is under way, and another was asked for meanwhile.
    reading: AtomicBool,
    again: AtomicBool,
}

/// Reads Windows' choices again on a short thread, and says so when they
/// changed. Asks that come while a read runs are folded into one more.
fn reread_settings(shared: &Arc<Shared>) {
    if shared.reading.swap(true, Ordering::SeqCst) {
        shared.again.store(true, Ordering::SeqCst);
        return;
    }
    let spawned = std::thread::Builder::new().name("tray-settings".into()).spawn({
        let shared = shared.clone();
        move || {
            loop {
                shared.again.store(false, Ordering::SeqCst);
                let read = settings::read_settings();
                let changed = {
                    let mut kept = lock(&shared.settings);
                    let changed = **kept != read;
                    if changed {
                        *kept = Arc::new(read);
                    }
                    changed
                };
                if changed {
                    shared.tx.send(AppEvent::TrayChanged);
                }
                shared.reading.store(false, Ordering::SeqCst);
                if !shared.again.load(Ordering::SeqCst) || shared.reading.swap(true, Ordering::SeqCst) {
                    break;
                }
            }
        }
    });
    if let Err(e) = spawned {
        shared.reading.store(false, Ordering::SeqCst);
        log::debug(&format!("tray: settings not read: {e}"));
    }
}

thread_local! {
    /// The tray thread's view of `Shared` (its window procedure has no
    /// other way in).
    static SHARED: RefCell<Option<Arc<Shared>>> = const { RefCell::new(None) };
}

/// Running apps get this long to add their icons again before the rest are
/// taken from Windows' taskbar, and then to answer when asked again. Several
/// times: at sign-in everything starts at once, and slowly.
const ADOPT_AFTER: [Duration; 4] = [Duration::from_secs(3), Duration::from_secs(5), Duration::from_secs(15), Duration::from_secs(40)];
/// How long Windows' taskbar gets to answer a passed-on message.
const FORWARD_MS: u32 = 2000;
/// `COPYDATASTRUCT::dwData` of an icon message.
const DATA_ICON: usize = 1;
/// `COPYDATASTRUCT::dwData` of "where is my icon?".
pub(super) const DATA_ICON_RECT: usize = 3;
/// What "where is my icon?" asks: its top-left corner, or its size.
const QUERY_POS: u32 = 1;
pub(super) const QUERY_SIZE: u32 = 2;
/// Registered messages (broadcasts such as TaskbarCreated) start here.
pub(super) const FIRST_REGISTERED: u32 = 0xC000;
/// Synchronises the proxy window's geometry and visibility on the tray thread.
const WM_SYNC_SHELL: u32 = WM_APP + 0x40;

/// The running receiver. Dropping it (or `stop`) takes the window down.
pub struct TrayHost {
    hwnd: isize,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl TrayHost {
    /// Starts the tray thread and its window; returns once apps can reach it.
    pub fn start(tx: EventSender) -> Result<TrayHost, String> {
        let shared = Arc::new(Shared {
            store: Mutex::new(TrayStore::default()),
            rects: Mutex::new(Vec::new()),
            shell: Mutex::new(ShellState::default()),
            stopping: AtomicBool::new(false),
            tx,
            settings: Mutex::new(Arc::new(Vec::new())),
            reading: AtomicBool::new(false),
            again: AtomicBool::new(false),
        });
        let (ready_tx, ready_rx) = mpsc::channel::<Result<isize, String>>();
        let theirs = shared.clone();
        let thread = std::thread::Builder::new().name("tray".into()).spawn(move || run(theirs, ready_tx)).map_err(|e| format!("tray thread: {e}"))?;
        match ready_rx.recv() {
            Ok(Ok(hwnd)) => Ok(TrayHost { hwnd, shared, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err("tray thread ended before it was ready".into())
            }
        }
    }

    pub fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }

    /// Once running apps have had time to add their icons again, takes the
    /// ones only Windows' taskbar has (see `held`), and asks their apps where
    /// the clicks go.
    pub fn adopt_missing_later(&self) {
        let (shared, hwnd) = (self.shared.clone(), self.hwnd);
        let spawned = std::thread::Builder::new().name("tray-held".into()).spawn(move || {
            for wait in ADOPT_AFTER {
                std::thread::sleep(wait);
                if shared.stopping.load(Ordering::SeqCst) {
                    return;
                }
                adopt_missing(&shared);
                ask_silent(&shared, HWND(hwnd as *mut _));
            }
        });
        if let Err(e) = spawned {
            log::debug(&format!("tray: held icons skipped: {e}"));
        }
    }

    /// Asks the apps of icons that can't be clicked yet once more.
    pub fn ask_silent(&self) {
        ask_silent(&self.shared, self.hwnd());
    }

    /// Whether clicks on this icon have nowhere to go: it was taken from
    /// Windows' taskbar and its app hasn't answered.
    pub fn is_silent(&self, id: TrayId) -> bool {
        lock(&self.shared.store).silent().contains(&id)
    }

    /// Windows' choices of icons, as last read.
    pub fn settings(&self) -> Arc<Vec<IconSetting>> {
        lock(&self.shared.settings).clone()
    }

    /// Windows' choices may have changed: read them again, off this thread.
    /// `AppEvent::TrayChanged` follows if they did.
    pub fn reread_settings(&self) {
        reread_settings(&self.shared);
    }

    /// Every icon, in the order apps added them.
    pub fn snapshot(&self) -> Vec<Icon> {
        lock(&self.shared.store).icons().to_vec()
    }

    /// Where the icons are on screen now (only those shown).
    pub fn set_rects(&self, rects: Vec<(TrayId, RectI)>) {
        *lock(&self.shared.rects) = rects;
    }

    /// Updates shell query state and requests proxy window repositioning/visibility on the tray thread.
    pub fn update_shell_state(&self, next: ShellState) {
        let sync_needed = {
            let mut cur = lock(&self.shared.shell);
            if *cur == next {
                return;
            }
            let visual_changed = cur.visible != next.visible || cur.frame != next.frame;
            *cur = next;
            visual_changed
        };
        if sync_needed {
            unsafe {
                let _ = PostMessageW(Some(self.hwnd()), WM_SYNC_SHELL, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Puts ours back in front if Windows' taskbar came above it.
    pub fn ensure_first(&self) {
        link_band(self.hwnd());
        come_first(self.hwnd());
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), WM_SYNC_SHELL, WPARAM(0), LPARAM(0));
        }
    }

    /// Drops the icons of a window that is gone; whether there were any.
    pub fn remove_window(&self, hwnd: u32) -> bool {
        lock(&self.shared.store).remove_window(hwnd)
    }

    /// Drops the icons of apps that ended without saying so (Windows'
    /// own taskbar waits for the pointer to find them); whether any went.
    pub fn remove_dead(&self) -> bool {
        lock(&self.shared.store).remove_dead(|h| unsafe { IsWindow(Some(HWND(wide_handle(h) as *mut _))) }.as_bool())
    }
}

impl Drop for TrayHost {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A lock that survives a panic elsewhere (the data stays usable).
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn come_first(hwnd: HWND) {
    let first = unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) }.ok();
    if first != Some(hwnd) {
        bring_to_front(hwnd);
    }
}

fn bring_to_front(hwnd: HWND) {
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

/// Where Windows looks for the part of the taskbar that holds the buttons.
const BAND: PCWSTR = w!("TaskbandHWND");

/// Apps take their windows off the taskbar and put them back through the
/// first `Shell_TrayWnd`. Ours leads them on to Windows' taskbar: without it
/// every such call fails, and a window once taken off never comes back.
fn link_band(hwnd: HWND) {
    let Some(theirs) = explorer::explorer_main_tray() else { return };
    unsafe {
        let band = GetPropW(theirs, BAND);
        if !band.is_invalid()
            && GetPropW(hwnd, BAND) != band
            && let Err(e) = SetPropW(hwnd, BAND, Some(band))
        {
            log::debug(&format!("tray: the taskbar's buttons can't be linked: {e}"));
        }
    }
}

/// The answers go to the first `Shell_TrayWnd`, so ours is put there first.
fn ask_silent(shared: &Shared, hwnd: HWND) {
    let owners: Vec<u32> = {
        let store = lock(&shared.store);
        let silent = store.silent();
        store.icons().iter().filter(|i| silent.contains(&i.id)).map(|i| i.hwnd).collect()
    };
    if !owners.is_empty() {
        log::debug(&format!("tray: asking about {} icon(s) that can't be clicked", owners.len()));
        come_first(hwnd);
        held::ask_again(&owners);
    }
}

fn adopt_missing(shared: &Shared) {
    if let Some(tray) = explorer::explorer_main_tray() {
        adopt_from(shared, tray);
    }
}

fn adopt_from(shared: &Shared, explorer: HWND) {
    // Not under the lock: Explorer may be slow, and apps may be adding.
    let known: Vec<TrayId> = lock(&shared.store).icons().iter().map(|i| i.id).collect();
    let read = settings::read_settings();
    let found = held::missing_icons(&read, explorer, &known);
    let added = found.into_iter().filter(|i| lock(&shared.store).adopt(i.clone())).count();
    let changed = {
        let mut kept = lock(&shared.settings);
        let changed = **kept != read;
        if changed {
            *kept = Arc::new(read);
        }
        changed
    };
    if added > 0 {
        log::debug(&format!("tray: {added} icon(s) taken from Windows' taskbar"));
    }
    if added > 0 || changed {
        shared.tx.send(AppEvent::TrayChanged);
    }
}

/// The tray thread: our windows, then their messages until `stop`.
fn run(shared: Arc<Shared>, ready: mpsc::Sender<Result<isize, String>>) {
    SHARED.with_borrow_mut(|s| *s = Some(shared));
    let hwnd = match create_windows() {
        Ok(h) => h,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    link_band(hwnd);
    bring_to_front(hwnd);
    let _ = ready.send(Ok(hwnd.0 as isize));
    if let Some(s) = SHARED.with_borrow(|s| s.clone()) {
        reread_settings(&s);
    }
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    SHARED.with_borrow_mut(|s| *s = None);
}

fn register(class: PCWSTR, proc: WNDPROC) -> Result<(), String> {
    let instance = unsafe { GetModuleHandleW(None) }.map_err(|e| e.to_string())?;
    let wc = WNDCLASSEXW { cbSize: size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: proc, hInstance: instance.into(), lpszClassName: class, ..Default::default() };
    // A second start in the same run finds the class already there.
    if unsafe { RegisterClassExW(&wc) } == 0 {
        let e = unsafe { GetLastError() };
        if e != ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!("tray class: {e:?}"));
        }
    }
    Ok(())
}

/// `Shell_TrayWnd` (click-through, zero-alpha layered tool window shown when
/// replacing Explorer in Always Show) and `TrayNotifyWnd` inside it.
fn create_windows() -> Result<HWND, String> {
    register(w!("Shell_TrayWnd"), Some(tray_proc))?;
    register(w!("TrayNotifyWnd"), Some(plain_proc))?;
    let instance = unsafe { GetModuleHandleW(None) }.map_err(|e| e.to_string())?;
    let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED;
    let hwnd =
        unsafe { CreateWindowExW(ex, w!("Shell_TrayWnd"), w!(""), WS_POPUP, 0, 0, 0, 0, None, None, Some(instance.into()), None) }.map_err(|e| format!("tray window: {e}"))?;
    unsafe {
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
    }
    let child = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("TrayNotifyWnd"), w!(""), WS_CHILD, 0, 0, 0, 0, Some(hwnd), None, Some(instance.into()), None) };
    if let Err(e) = child {
        log::debug(&format!("tray: TrayNotifyWnd failed: {e}"));
    }
    Ok(hwnd)
}

unsafe extern "system" fn plain_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

unsafe extern "system" fn tray_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COPYDATA => on_copydata(hwnd, wp, lp),
        WM_SYNC_SHELL => {
            sync_shell_window(hwnd);
            LRESULT(0)
        }
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_CLOSE => {
            if SHARED.with_borrow(|s| s.as_ref().is_some_and(|s| s.stopping.load(Ordering::SeqCst))) {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                let _ = RemovePropW(hwnd, BAND);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        // Explorer's own messages. Registered ones are broadcasts, which
        // reach Explorer by themselves.
        m if m == WM_COMMAND || (WM_USER..FIRST_REGISTERED).contains(&m) => {
            if unsafe { InSendMessage() }.as_bool() {
                forward(m, wp, lp)
            } else {
                post_on(m, wp, lp);
                LRESULT(0)
            }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn valid_frame(r: RectI) -> bool {
    r.width() > 0 && r.height() > 0
}

fn sync_shell_window(hwnd: HWND) {
    let Some((visible, frame)) = SHARED.with_borrow(|s| {
        s.as_ref().map(|s| {
            let g = lock(&s.shell);
            (g.visible && valid_frame(g.frame), g.frame)
        })
    }) else {
        return;
    };
    unsafe {
        let cur_vis = IsWindowVisible(hwnd).as_bool();
        let mut cur_r = RECT::default();
        let same_r = GetWindowRect(hwnd, &mut cur_r).is_ok()
            && cur_r.left == frame.left
            && cur_r.top == frame.top
            && cur_r.right == frame.right
            && cur_r.bottom == frame.bottom;
        if visible == cur_vis && same_r {
            return;
        }
        let show = if visible { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), frame.left, frame.top, frame.width().max(0), frame.height().max(0), SWP_NOACTIVATE | show);
    }
}

fn on_copydata(hwnd: HWND, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if lp.0 == 0 {
        return LRESULT(0);
    }
    // SAFETY: WM_COPYDATA's lParam is a COPYDATASTRUCT for the whole call.
    let cds = unsafe { &*(lp.0 as *const COPYDATASTRUCT) };
    let bytes: &[u8] = if cds.lpData.is_null() || cds.cbData == 0 {
        &[]
    } else {
        // SAFETY: lpData holds cbData bytes for the whole call.
        unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) }
    };
    match cds.dwData {
        DATA_ICON => match parse_tray(bytes) {
            Some(m) => on_icon(&m, wp, lp),
            None => forward(WM_COPYDATA, wp, lp),
        },
        DATA_ICON_RECT => {
            let Some((what, id)) = parse_icon_query(bytes) else { return LRESULT(0) };
            let rect = SHARED.with_borrow(|s| s.as_ref().and_then(|s| lock(&s.rects).iter().find(|(i, _)| *i == id).map(|(_, r)| *r)));
            LRESULT(rect_answer(what, rect))
        }
        0 if bytes.len() == ABMDATA_LEN => on_appbar_copydata(hwnd, bytes, wp, lp),
        _ => forward(WM_COPYDATA, wp, lp),
    }
}

fn on_appbar_copydata(hwnd: HWND, bytes: &[u8], wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(query) = parse_appbar_query(bytes) else {
        return forward(WM_COPYDATA, wp, lp);
    };
    let Some(state) = SHARED.with_borrow(|s| s.as_ref().map(|s| lock(&s.shell).clone())) else {
        return forward(WM_COPYDATA, wp, lp);
    };
    if !state.active {
        return forward(WM_COPYDATA, wp, lp);
    }
    match query.message {
        ABM_GETSTATE => LRESULT(if state.keeps_room { ABS_ALWAYSONTOP } else { ABS_AUTOHIDE } as isize),
        ABM_GETTASKBARPOS => {
            let primary = state.bars.get(state.primary).or_else(|| state.bars.first());
            if let Some(bar) = primary
                && write_shared_taskbar_pos(query.shared_mem, query.source_pid, hwnd.0 as isize as u32, bar.edge, bar.strip)
            {
                return LRESULT(1);
            }
            forward(WM_COPYDATA, wp, lp)
        }
        ABM_GETAUTOHIDEBAR | ABM_GETAUTOHIDEBAREX => {
            let ans = autohide_bar_reply(
                &state,
                query,
                || forward(WM_COPYDATA, wp, lp).0,
                |h| explorer::explorer_trays().iter().any(|t| t.0 as isize == h),
            );
            LRESULT(ans)
        }
        _ => forward(WM_COPYDATA, wp, lp),
    }
}

fn autohide_bar_reply(state: &ShellState, query: AppBarQuery, forward_fn: impl FnOnce() -> isize, is_explorer: impl Fn(isize) -> bool) -> isize {
    if !state.active {
        return forward_fn();
    }
    if state.autohide {
        let screens: Vec<RectI> = state.bars.iter().map(|b| b.screen).collect();
        if let Some(i) = match_monitor_bar(query.rect, &screens, state.primary)
            && state.bars[i].edge == query.edge
        {
            return state.bars[i].hwnd;
        }
    }
    let ext = forward_fn();
    if ext != 0 && is_explorer(ext) { 0 } else { ext }
}

fn write_shared_taskbar_pos(shared_mem: u64, source_pid: u32, hwnd: u32, edge: u32, rect: RectI) -> bool {
    if shared_mem == 0 || source_pid == 0 {
        return false;
    }
    let handle = HANDLE(shared_mem as usize as *mut _);
    // SAFETY: `SHLockShared` maps the caller-owned section created by the shell runtime.
    let ptr = unsafe { SHLockShared(handle, source_pid) };
    if ptr.is_null() {
        return false;
    }
    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    let queried = unsafe { VirtualQuery(Some(ptr), &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) };
    let offset = (ptr as usize).saturating_sub(mbi.BaseAddress as usize);
    let avail = mbi.RegionSize.saturating_sub(offset);
    let writable = (mbi.Protect.0 & (PAGE_READWRITE.0 | PAGE_EXECUTE_READWRITE.0)) != 0;
    let ok = if queried != 0 && mbi.State == MEM_COMMIT && writable && avail >= AB_SHARED_LEN {
        // SAFETY: `VirtualQuery` confirmed at least `AB_SHARED_LEN` writable bytes from `ptr`.
        let buf = unsafe { std::slice::from_raw_parts_mut(ptr.cast::<u8>(), AB_SHARED_LEN) };
        write_taskbar_pos_shared(buf, hwnd, edge, rect)
    } else {
        false
    };
    unsafe {
        let _ = SHUnlockShared(ptr);
    }
    ok
}

/// One `Shell_NotifyIcon` call: kept for our bar, then passed on so
/// Windows' taskbar keeps the same icons.
fn on_icon(m: &TrayMsg, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let icon = if m.flags & NIF_ICON != 0 && m.icon != 0 { copy_icon(m.icon) } else { None };
    let exe = if m.op == NIM_ADD { exe_of(m.hwnd) } else { String::new() };
    let Some((accepted, changed)) = SHARED.with_borrow(|s| s.as_ref().map(|s| lock(&s.store).apply(m, icon, &exe))) else {
        return forward(WM_COPYDATA, wp, lp);
    };
    forward(WM_COPYDATA, wp, lp);
    if changed {
        SHARED.with_borrow(|s| s.iter().for_each(|s| s.tx.send(AppEvent::TrayChanged)));
        // A new icon may have a choice of its own in Windows' list by now.
        if m.op == NIM_ADD {
            SHARED.with_borrow(|s| s.iter().for_each(reread_settings));
        }
    }
    LRESULT(accepted as isize)
}

fn copy_icon(v: u32) -> Option<Arc<OwnedIcon>> {
    let copy = unsafe { CopyIcon(HICON(wide_handle(v) as *mut _)) }.ok()?;
    Some(Arc::new(OwnedIcon::new(copy)))
}

/// The program of the window an icon belongs to.
fn exe_of(hwnd: u32) -> String {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(HWND(wide_handle(hwnd) as *mut _), Some(&mut pid)) };
    if pid == 0 {
        return String::new();
    }
    crate::platform::process::exe_path(pid).unwrap_or_default()
}

/// Sends a message on to Windows' taskbar and returns its answer (0 when
/// Explorer isn't there or doesn't answer in time).
fn forward(msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(tray) = explorer::explorer_main_tray() else { return LRESULT(0) };
    let mut result = 0usize;
    let ok = unsafe { SendMessageTimeoutW(tray, msg, wp, lp, SMTO_ABORTIFHUNG, FORWARD_MS, Some(&mut result)) };
    if ok.0 == 0 { LRESULT(0) } else { LRESULT(result as isize) }
}

/// Posts a message on to Windows' taskbar (it was posted to us).
fn post_on(msg: u32, wp: WPARAM, lp: LPARAM) {
    if let Some(tray) = explorer::explorer_main_tray() {
        unsafe {
            let _ = PostMessageW(Some(tray), msg, wp, lp);
        }
    }
}

/// The answer to "where is my icon?": its corner or its size packed as two
/// 16-bit halves, 0 when we don't show it.
pub fn rect_answer(what: u32, rect: Option<RectI>) -> isize {
    let pack = |lo: i32, hi: i32| ((lo as u16 as u32) | ((hi as u16 as u32) << 16)) as isize;
    match (what, rect) {
        (QUERY_POS, Some(r)) => pack(r.left, r.top),
        (QUERY_SIZE, Some(r)) => pack(r.width(), r.height()),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_icon_rect_is_answered_as_corner_then_size() {
        let r = RectI { left: -40, top: 1000, right: -10, bottom: 1032 };
        assert_eq!(rect_answer(QUERY_POS, Some(r)), ((-40i32 as u16 as u32) | (1000 << 16)) as isize);
        assert_eq!(rect_answer(QUERY_SIZE, Some(r)), (30 | (32 << 16)) as isize);
        assert_eq!(rect_answer(QUERY_POS, None), 0);
        assert_eq!(rect_answer(7, Some(r)), 0);
    }

    #[test]
    fn autohide_bar_reply_suppresses_explorer_and_keeps_third_party_and_active_dock() {
        let primary = RectI { left: 0, top: 0, right: 1920, bottom: 1080 };
        let side = RectI { left: -1920, top: 0, right: 0, bottom: 1080 };
        let q = |edge: u32, rect: RectI| AppBarQuery { hwnd: 0, edge, rect, message: ABM_GETAUTOHIDEBAREX, shared_mem: 0, source_pid: 0 };
        let always_show = ShellState {
            active: true,
            keeps_room: true,
            autohide: false,
            visible: true,
            frame: RectI { top: 1043, ..primary },
            bars: vec![
                ShellBar { hwnd: 101, screen: primary, strip: RectI { top: 1043, ..primary }, edge: 3 },
                ShellBar { hwnd: 102, screen: side, strip: RectI { left: -1920, top: 0, right: -1870, bottom: 1080 }, edge: 0 },
            ],
            primary: 0,
        };
        assert_eq!(autohide_bar_reply(&always_show, q(3, primary), || 999, |h| h == 999), 0);
        assert_eq!(autohide_bar_reply(&always_show, q(3, primary), || 777, |h| h == 999), 777);

        let auto = ShellState { keeps_room: false, autohide: true, visible: false, ..always_show.clone() };
        assert_eq!(autohide_bar_reply(&auto, q(3, primary), || 999, |h| h == 999), 101);
        assert_eq!(autohide_bar_reply(&auto, q(0, side), || 999, |h| h == 999), 102);
        assert_eq!(autohide_bar_reply(&auto, q(3, side), || 999, |h| h == 999), 0);
        assert_eq!(autohide_bar_reply(&auto, q(1, RectI::default()), || 999, |h| h == 999), 0);

        let inactive = ShellState { active: false, ..always_show };
        assert_eq!(autohide_bar_reply(&inactive, q(3, primary), || 999, |h| h == 999), 999);
    }

    /// Live check (run with --ignored): running apps re-add their icons to
    /// us when asked, as when Explorer restarts. Counts only.
    #[test]
    #[ignore]
    fn live_running_apps_add_their_icons() {
        use windows::Win32::UI::WindowsAndMessaging::{HWND_BROADCAST, RegisterWindowMessageW};
        let (tx, _rx) = EventSender::new(HWND::default());
        let host = TrayHost::start(tx).expect("tray host");
        host.ensure_first();
        unsafe {
            let created = RegisterWindowMessageW(w!("TaskbarCreated"));
            let _ = PostMessageW(Some(HWND_BROADCAST), created, WPARAM(0), LPARAM(0));
        }
        std::thread::sleep(std::time::Duration::from_secs(3));
        let icons = host.snapshot();
        drop(host);
        let settings = super::super::settings::read_settings();
        let count = |f: &dyn Fn(&Icon) -> bool| icons.iter().filter(|i| f(i)).count();
        println!(
            "icons {}, with picture {}, with tip {}, with program {}, with callback {}, hidden {}, guid {}, promoted {}",
            icons.len(),
            count(&|i| i.icon.is_some()),
            count(&|i| !i.tip.is_empty()),
            count(&|i| !i.exe.is_empty()),
            count(&|i| i.callback != 0),
            count(&|i| i.hidden),
            count(&|i| matches!(i.id, TrayId::Guid(_))),
            count(&|i| super::super::settings::is_promoted(
                &settings,
                match i.id {
                    TrayId::Guid(g) => Some(g),
                    _ => None,
                },
                i.uid,
                &i.exe
            )),
        );
        assert!(!icons.is_empty());
    }

    /// Live check (run with --ignored): at sign-in apps may add their icons
    /// while Windows' taskbar is in front, so we only take them over, with no
    /// way to click them. Asked again, their apps tell us. Counts only.
    #[test]
    #[ignore]
    fn live_icons_we_only_took_over_can_be_clicked_after_asking() {
        use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetShellWindow};
        let (tx, _rx) = EventSender::new(HWND::default());
        let host = TrayHost::start(tx).expect("tray host");
        // Explorer's own, also while the app runs with its dock.
        let pid_of = |h: HWND| {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
            pid
        };
        let shell = pid_of(unsafe { GetShellWindow() });
        let mut tray = None;
        while let Ok(h) = unsafe { FindWindowExW(None, tray, w!("Shell_TrayWnd"), None) } {
            tray = Some(h);
            if pid_of(h) == shell {
                break;
            }
        }
        adopt_from(&host.shared, tray.expect("Windows' taskbar"));
        let (all, before) = (host.snapshot().len(), lock(&host.shared.store).silent().len());
        host.ask_silent();
        std::thread::sleep(Duration::from_secs(3));
        let after = lock(&host.shared.store).silent().len();
        drop(host);
        println!("icons {all}, not clickable: {before} before asking, {after} after");
        assert!(before > 0 && after < before);
    }

    /// Live check (run with --ignored): an app asking where its icon is
    /// (Shell_NotifyIconGetRect) reaches our window and gets our rect back.
    /// Everything else in that moment is passed on to Windows' taskbar.
    #[test]
    #[ignore]
    fn live_icon_rect_query_reaches_us() {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::Shell::{NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect};
        let (tx, _rx) = EventSender::new(HWND::default());
        let host = TrayHost::start(tx).expect("tray host");
        let me = host.hwnd();
        let r = RectI { left: 11, top: 22, right: 43, bottom: 54 };
        host.set_rects(vec![(TrayId::Window(me.0 as isize as u32, 7), r)]);
        host.ensure_first();
        let nii = NOTIFYICONIDENTIFIER { cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32, hWnd: me, uID: 7, ..Default::default() };
        let got = unsafe { Shell_NotifyIconGetRect(&nii) };
        drop(host);
        assert_eq!(got.ok(), Some(RECT { left: 11, top: 22, right: 43, bottom: 54 }));
    }
}
