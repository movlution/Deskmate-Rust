//! Watches the data folder and reports config.toml edits.
//!
//! A background thread blocks on a change notification (no polling), waits
//! 200 ms for editors that write in several steps, then sends
//! `ConfigChanged`. The UI thread ignores it when the file text is unchanged,
//! so other files in the folder changing costs only a cheap read.

use std::path::PathBuf;
use std::time::Duration;

use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
};
use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};
use windows::core::HSTRING;

use crate::events::{AppEvent, EventSender};
use crate::log;

const DEBOUNCE: Duration = Duration::from_millis(200);

// In-process edits already know exactly when the validated atomic rename
// succeeded. Queue a UI event; never re-enter Settings or the Dock wndproc.
// File watching remains the independent path for other editors.
thread_local! {
    static LOCAL: std::cell::RefCell<Option<EventSender>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn wake_dock_preview() {
    LOCAL.with_borrow(|tx| {
        if let Some(tx) = tx { tx.send(AppEvent::DockMetricPreview); }
    });
}

pub(crate) fn saved() {
    LOCAL.with_borrow(|tx| {
        if let Some(tx) = tx { tx.send_urgent(AppEvent::ConfigChanged); }
    });
}

pub fn spawn(dir: PathBuf, tx: EventSender) {
    LOCAL.with_borrow_mut(|slot| *slot = Some(tx.clone()));
    let spawned = std::thread::Builder::new().name("config-watch".into()).spawn(move || unsafe {
        let mut retry = 1;
        let mut recovery = false;
        loop {
            match FindFirstChangeNotificationW(&HSTRING::from(dir.as_os_str()), false, FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_FILE_NAME) {
                Ok(handle) => {
                    // Catch an edit made before registration or during downtime.
                    tx.send(AppEvent::ConfigChanged);
                    while WaitForSingleObject(handle, INFINITE) == WAIT_OBJECT_0 {
                        std::thread::sleep(DEBOUNCE);
                        let armed = FindNextChangeNotification(handle).is_ok();
                        // Rearm first, so an edit after the UI reads is never lost.
                        tx.send(AppEvent::ConfigChanged);
                        if !armed { break; }
                        retry = 1;
                        recovery = false;
                    }
                    let _ = FindCloseChangeNotification(handle);
                }
                Err(_) => {}
            }
            if !recovery { log::debug("config watch unavailable; retrying"); }
            recovery = true;
            std::thread::sleep(Duration::from_secs(retry));
            retry = (retry * 2).min(30);
        }
    });
    if let Err(e) = spawned {
        log::debug(&format!("config watch thread failed: {e}"));
    }
}
