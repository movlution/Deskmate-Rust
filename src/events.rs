//! Cross-thread events delivered to the UI thread.
//!
//! Background threads and WinRT callbacks call `EventSender::send`. The event
//! goes into a channel and the overlay window gets `WM_APP_EVENT`, so the UI
//! thread drains the channel inside its normal message loop (no polling).

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{Receiver, Sender, channel},
};

use crate::time::date::Day;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Posted to the overlay window when events are waiting in the channel.
pub const WM_APP_EVENT: u32 = WM_APP + 1;
/// Posted by a second instance to ask the running one to show itself.
pub const WM_APP_SHOW: u32 = WM_APP + 2;
/// Tray icon callback message.
pub const WM_APP_TRAY: u32 = WM_APP + 3;
/// Posted when a compositor shrink animation finishes.
pub const WM_APP_ANIM_DONE: u32 = WM_APP + 4;
/// Posted by the WinEvent hook when the foreground window changes or moves.
pub const WM_APP_FOREGROUND: u32 = WM_APP + 5;
/// A window was cloaked or uncloaked (its handle in wParam), for the taskbar.
pub const WM_APP_TASKS: u32 = WM_APP + 7;

/// Win and a digit (app number from 0 in wParam; 1 in lParam: a new window).
pub const WM_APP_NUMBER: u32 = WM_APP + 8;

/// For the file preview: a `preview::Signal` in wParam.
pub const WM_APP_PREVIEW: u32 = WM_APP + 9;

/// From the screenshot picker: a `tools::picker::Signal` in wParam.
pub const WM_APP_PICKER: u32 = WM_APP + 10;

/// End the app (once nothing of it is running any more).
pub const WM_APP_QUIT: u32 = WM_APP + 11;
/// Windows' news for a dock registered as an app bar.
pub const WM_APP_APPBAR: u32 = WM_APP + 12;

/// The Windows key was pressed alone: the dock's Start menu. Its own
/// number: sharing one with `WM_APP_APPBAR` made every app-bar notice
/// toggle the menu.
pub const WM_APP_START: u32 = WM_APP + 13;

/// Native Casino window-action observation; window in wParam, WinEvent in lParam.
pub const WM_APP_DOCK_WINDOW: u32 = WM_APP + 14;

// Versioned, synchronous installer-only negotiation. Older applications return
// zero for QUERY. SETUP_CLOSE_READY means "can try", never permission to quit.
pub const WM_APP_SETUP_CLOSE_QUERY: u32 = WM_APP + 15;
pub const WM_APP_SETUP_CLOSE_REQUEST: u32 = WM_APP + 16;
pub const WM_APP_ALT_TAB: u32 = WM_APP + 17;
/// Ctrl+Shift+Esc pressed while Deskmate replaces Windows Task Manager.
pub const WM_APP_TASKMGR: u32 = WM_APP + 18;
/// Win+D pressed while Deskmate handles Show Desktop via the Desktop Launcher.
pub const WM_APP_SHOW_DESKTOP: u32 = WM_APP + 19;
/// Caps Lock edge forwarded asynchronously from `keyhook-hub`'s raw-input sink.
pub const WM_APP_CAPS_LOCK: u32 = WM_APP + 20;
pub const SETUP_CLOSE_READY: usize = 0x4453_0101;
pub const SETUP_CLOSE_BUSY: usize = 0x4453_0102;
pub const SETUP_CLOSE_BLOCKED: usize = 0x4453_0103;
pub const SETUP_CLOSE_ACCEPTED: usize = 0x4453_0104;

pub fn setup_close_gate_name(pid: u32, deadline: usize) -> windows::core::HSTRING {
    windows::core::HSTRING::from(format!(r"Local\Deskmate.SetupClose.v1.{pid}.{deadline}"))
}

#[derive(Debug)]
pub enum AppEvent {
    ConfigChanged,
    /// Coalesced Settings slider preview; take the newest UI-thread request.
    DockMetricPreview,
    /// config.toml failed to parse; the last good config stays active.
    ConfigError(crate::config::ConfigError),
    /// Master volume changed (0..=1).
    Volume {
        level: f32,
        muted: bool,
    },
    MicMuted(bool),
    CapsLock(bool),
    Brightness(u8),
    BluetoothConnected {
        name: String,
        battery: Option<u8>,
    },
    /// The default audio device changed; re-bind volume watchers.
    AudioDeviceChanged,
    /// The media session to show changed (None: nothing is playing anywhere).
    Media {
        source: u64,
        snapshot: Option<crate::music::MediaSnapshot>,
    },
    /// Lyrics for (title, artist); empty when none were found.
    Lyrics {
        key: (String, String),
        lines: Vec<crate::music::lyrics::LyricLine>,
    },
    /// Fixed-drive storage statistics from the bounded background worker.
    WidgetDrives { request: u64, drives: Vec<crate::widgets::drives::Drive> },
    /// The weather at `place` (as the user typed it), or why there is none.
    Weather {
        place: String,
        answer: Result<crate::widgets::weather::Report, crate::widgets::weather::Trouble>,
    },
    /// The qualified choices for one deliberate weather lookup; never saved on a failed search.
    Places { request: u64, names: Result<Vec<String>, crate::widgets::weather::Trouble> },
    /// The wait for this run of the timer is over.
    TimerEnded(u64),
    /// A reminder's time has come.
    ReminderDue,
    /// The followed calendars were fetched again.
    CalendarsChanged,
    /// A calendar event starts soon (local minutes).
    EventSoon {
        what: String,
        at: i64,
    },
    Wallpaper(crate::wallpaper::News),
    /// The colours taken from the desktop's picture are others now.
    WallpaperColours,
    /// Time to see whether there is a new picture of the day.
    DailyWallpaper,
    /// A task manager sample (only while the task manager panel is open).
    TaskSample {
        generation: u64,
        sample: crate::taskmgr::sampler::SystemSample,
    },
    /// A Task Manager application icon, including completion on lookup failure.
    TaskIcon(crate::search::News),
    /// Open the full Deskmate Task Manager window.
    OpenTaskManager,
    /// Events from the full Deskmate Task Manager native window.
    TaskMgrWindow(crate::taskmgr::window::Event),
    /// Snapshot for the full Deskmate Task Manager window.
    FullTaskSample {
        generation: u64,
        sample: Arc<crate::taskmgr::sampler::FullSample>,
    },
    /// On-demand startup app scan result for the full Task Manager.
    FullTaskStartup {
        generation: u64,
        items: Vec<crate::taskmgr::startup::StartupItem>,
    },
    /// On-demand Windows services scan result for the full Task Manager.
    FullTaskServices {
        generation: u64,
        items: Vec<crate::taskmgr::services::ServiceItem>,
    },
    /// Result of an async process/startup/service/session action.
    FullTaskActionResult {
        generation: u64,
        feedback: crate::taskmgr::endtask::ActionFeedback,
    },
    /// Icon lookup completion for the full Task Manager.
    FullTaskIcon(crate::search::News),
    /// Persist a `[taskmgr]` setting without importing `settings` into Layer 3.
    SaveTaskMgrSetting {
        key: &'static str,
        value: String,
    },
    /// The Windows clipboard changed.
    ClipboardChanged,
    /// The clipboard worker finished reading and preparing a capture.
    ClipboardReady,
    /// The Notes storage worker has a load or save result.
    NotesReady,
    /// Every notification Windows currently holds.
    Notifications(Vec<crate::notifications::store::NotifItem>),
    /// Ask the WinRT notification listener for a fresh snapshot on demand.
    RefreshNotifications,
    /// Whether Windows allowed reading notifications.
    NotificationAccess(bool),
    /// Original activation succeeded for this exact notification card.
    NotificationOpened(crate::notifications::store::NotifKey),
    /// No original activation route was available; don't silently launch an unrelated view.
    NotificationOpenUnavailable,
    NotificationIcon(crate::search::News),
    NotificationDismissed {
        request: u64,
        remaining: Option<std::collections::HashSet<u32>>,
    },
    /// Quick Controls state (only while that tab is open).
    Controls(crate::controls::service::ControlsState),
    /// A command picked from the dock's own menu (as from the tray icon's).
    Run(crate::window::tray::TrayCommand),
    /// The dock's battery was clicked: open the notch's Quick Controls.
    OpenControls,
    /// Found by the Search tab's background threads.
    Search(crate::search::News),
    /// The same for the dock's Start menu.
    Start(crate::search::News),
    /// A file was loaded for the preview.
    Preview(crate::preview::News),
    /// For the Tools tab.
    Tool(crate::tools::News),
    Shelf(crate::shelf::News),
    /// Take a screenshot once the island is out of the way: of the whole
    /// screen, or of what is picked.
    Screenshot {
        whole: bool,
    },
    /// The open tab is done (something was opened from it).
    CloseIsland,
    /// What looking for an update has found.
    Update(crate::update::Status),
    /// Notifications were set up from their tab, or not.
    Identity(crate::setup::identity::Outcome),
    /// An app added, changed or removed a tray icon.
    TrayChanged,
    /// Network status changed (for the dock's Wi-Fi/Ethernet icon).
    NetStatus(crate::taskbar::netwatch::NetStatus),
    /// Default audio output device's friendly name changed.
    AudioOutputName(Option<String>),
    /// Open a specific tab in the island (from a dock flyout).
    OpenTab(crate::panels::PanelId),
    /// Open the Calendar tab carrying marked dates and focused day from a flyout.
    OpenCalendarWithMarks { days: Vec<Day>, picked: Day },
    /// Activate the dedicated Notes dock cell. Unlike the Notch action,
    /// a click can minimize the already foreground editor.
    ActivateDockNotes {
        display: String,
        source: isize,
    },
    NotesWindow(crate::window::notes::Event),
    ActivateDockTodo { display: String, source: isize },
    TodoWindow(crate::window::notes::Event),
    /// Bounded app artwork worker has pixels ready for the dock's UI thread.
    DockArtReady,
    /// Dismiss one notification (`Some(id)`) or all (`None`) from the dock's Calendar flyout.
    DismissNotif(Option<u32>),
    /// Productivity actions dispatched from the primary-desktop launcher.
    Desktop(DesktopCmd),
}

#[derive(Debug, Clone)]
pub enum DesktopCmd {
    OpenTab(crate::panels::PanelId),
    OpenTodoWindow,
    TodoAdd(String),
    TodoToggle { id: u64, done: bool },
    TodoRemove { id: u64, done: bool },
    TodoClearDone,
    TodoRetry,
    OpenNotesWindow(Option<(usize, i64)>),
    NoteAdd(String),
    NoteToggleChecklist { note: usize, revision: u64, at: usize, checked: bool },
    NoteRetry,
    ReminderAdd { text: String, day: Day },
    ReminderAddMany { text: String, days: Vec<Day> },
    ReminderRemove { at: i64, what: String },
}

/// Cloneable, thread-safe handle for sending events to the UI thread.
#[derive(Clone)]
pub struct EventSender {
    tx: Sender<AppEvent>,
    wake_posted: Arc<AtomicBool>,
    urgent_posted: Arc<AtomicBool>,
    /// Raw HWND value; HWND itself isn't `Send`.
    hwnd: isize,
}

impl EventSender {
    pub fn new(hwnd: HWND) -> (EventSender, Receiver<AppEvent>) {
        let (tx, rx) = channel();
        (EventSender { tx, wake_posted: Arc::new(AtomicBool::new(false)), urgent_posted: Arc::new(AtomicBool::new(false)), hwnd: hwnd.0 as isize }, rx)
    }

    pub fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }

    pub fn send(&self, e: AppEvent) {
        let urgent = matches!(&e, AppEvent::NotesWindow(_) | AppEvent::TodoWindow(_)
            | AppEvent::TaskMgrWindow(_) | AppEvent::OpenTaskManager | AppEvent::SaveTaskMgrSetting { .. }
            | AppEvent::ActivateDockNotes { .. } | AppEvent::ActivateDockTodo { .. }
            | AppEvent::DockMetricPreview | AppEvent::Run(_) | AppEvent::OpenTab(_) | AppEvent::OpenCalendarWithMarks { .. } | AppEvent::OpenControls | AppEvent::Desktop(_));
        if self.tx.send(e).is_ok() {
            if urgent { self.wake_urgent(); } else { self.wake_ui(); }
        }
    }

    pub(crate) fn send_urgent(&self, e: AppEvent) {
        if self.tx.send(e).is_ok() { self.wake_urgent(); }
    }

    /// Explicit UI actions retain an immediate wake even while background
    /// events are yielding to the low-priority timer. FIFO is unchanged.
    fn wake_urgent(&self) {
        self.claim_wake();
        if self.urgent_posted.swap(true, Ordering::AcqRel) { return; }
        if unsafe { PostMessageW(Some(self.hwnd()), WM_APP_EVENT, WPARAM(1), LPARAM(0)) }.is_err() {
            self.urgent_delivered();
            self.begin_drain();
            self.wake_ui();
        }
    }

    pub(crate) fn urgent_delivered(&self) { self.urgent_posted.store(false, Ordering::Release); }

    /// One queued Windows message is enough to wake the inbox even when
    /// several producers finish together. The actual app events stay FIFO.
    pub fn wake_ui(&self) -> bool {
        if self.wake_posted.swap(true, Ordering::AcqRel) {
            return true;
        }
        let posted = unsafe { PostMessageW(Some(self.hwnd()), WM_APP_EVENT, WPARAM(0), LPARAM(0)) }.is_ok();
        if !posted {
            self.begin_drain();
        }
        posted
    }

    /// Reserve a single continuation without posting another high-priority
    /// Windows message. Producers keep their events in FIFO behind the latch.
    pub(crate) fn claim_wake(&self) -> bool {
        !self.wake_posted.swap(true, Ordering::AcqRel)
    }

    pub fn begin_drain(&self) {
        self.wake_posted.store(false, Ordering::Release);
    }
}

const EVENTS_PER_TURN: usize = 24;

/// Yield back to the window after a bounded FIFO slice. True means the
/// receiver might have more events and should receive another wake.
pub(crate) fn drain_turn(mut work: impl FnMut() -> bool, mut expired: impl FnMut() -> bool) -> bool {
    for _ in 0..EVENTS_PER_TURN {
        if !work() {
            return false;
        }
        if expired() {
            return true;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_event_bursts_yield_and_keep_remaining_order() {
        let mut source = 0..35;
        let mut handled = Vec::new();
        assert!(drain_turn(
            || source.next().is_some_and(|n| {
                handled.push(n);
                true
            }),
            || false
        ));
        assert_eq!(handled, (0..24).collect::<Vec<_>>());
        assert!(drain_turn(
            || source.next().is_some_and(|n| {
                handled.push(n);
                true
            }),
            || true
        ));
        assert_eq!(handled.len(), 25);
        assert!(!drain_turn(
            || source.next().is_some_and(|n| {
                handled.push(n);
                true
            }),
            || false
        ));
        assert_eq!(handled, (0..35).collect::<Vec<_>>());
    }

    #[test]
    fn every_app_message_has_a_number_of_its_own() {
        let all = [
            WM_APP_EVENT,
            WM_APP_SHOW,
            WM_APP_TRAY,
            WM_APP_ANIM_DONE,
            WM_APP_FOREGROUND,
            WM_APP_TASKS,
            WM_APP_NUMBER,
            WM_APP_PREVIEW,
            WM_APP_PICKER,
            WM_APP_QUIT,
            WM_APP_APPBAR,
            WM_APP_START,
            WM_APP_DOCK_WINDOW,
            WM_APP_SETUP_CLOSE_QUERY,
            WM_APP_SETUP_CLOSE_REQUEST,
            WM_APP_ALT_TAB,
            WM_APP_TASKMGR,
        ];
        for (i, a) in all.iter().enumerate() {
            assert!(all[i + 1..].iter().all(|b| b != a), "{a:#x} is used twice");
        }
    }
}
