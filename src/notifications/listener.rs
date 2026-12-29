//! Reads the notifications Windows holds (needs package identity: see
//! setup/identity.rs). Runs on its own thread; the UI gets the
//! full list as `AppEvent::Notifications` whenever it changes.

use std::collections::{HashSet, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::Management::{UserNotificationListener, UserNotificationListenerAccessStatus};
use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds, UserNotification};
use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

use super::store::NotifItem;
use crate::events::{AppEvent, EventSender};
use crate::log;

/// Fallback poll period when Windows won't send change events to this app.
const POLL_MS: u64 = 3000;
/// 100 ns ticks between 1601-01-01 and 1970-01-01.
const EPOCH_DIFF_TICKS: i64 = 116_444_736_000_000_000;

/// Whether this process runs with a package identity (the sparse package).
pub fn has_package_identity() -> bool {
    let mut len = 0u32;
    unsafe { GetCurrentPackageFullName(&mut len, None) == ERROR_INSUFFICIENT_BUFFER }
}

/// A WinRT `DateTime` (100 ns since 1601) as Unix milliseconds.
pub fn winrt_time_to_unix_ms(universal: i64) -> i64 {
    (universal - EPOCH_DIFF_TICKS) / 10_000
}

/// A toast's text lines as (title, body): the first line, then the rest.
pub fn split_text(lines: &[String]) -> (String, String) {
    let mut it = lines.iter().map(|l| l.trim()).filter(|l| !l.is_empty());
    let title = it.next().unwrap_or_default().to_string();
    let body = it.collect::<Vec<_>>().join("\n");
    (title, body)
}

enum Cmd {
    /// Island visible and not paused (poll) or not (sleep).
    Active(bool),
    Refresh,
    Dismiss {
        id: Option<u32>,
        request: u64,
    },
    /// The tab was switched off. Windows' change events hold a sender too, so
    /// the channel doesn't end by itself.
    Stop,
}

/// Handle to the listener thread; dropping it stops the thread.
pub struct Listener {
    cmd: Sender<Cmd>,
}

impl Listener {
    pub fn start(tx: EventSender) -> Listener {
        let (cmd, rx) = channel();
        let refresh = cmd.clone();
        let spawned = std::thread::Builder::new().name("notifications".into()).spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            if let Err(e) = run(&tx, &rx, refresh) {
                log::debug(&format!("notifications listener stopped: {e}"));
            }
        });
        if let Err(e) = spawned {
            log::debug(&format!("notifications thread failed to start: {e}"));
        }
        Listener { cmd }
    }

    pub fn set_active(&self, on: bool) {
        let _ = self.cmd.send(Cmd::Active(on));
    }

    pub fn refresh(&self) {
        let _ = self.cmd.send(Cmd::Refresh);
    }

    pub fn dismiss(&self, id: Option<u32>, request: u64) -> bool {
        self.cmd.send(Cmd::Dismiss { id, request }).is_ok()
    }
}

/// Whether Windows' post-dismiss snapshot confirms the requested removal(s).
fn dismiss_confirmed(id: Option<u32>, remaining: &HashSet<u32>) -> bool {
    match id {
        Some(id) => !remaining.contains(&id),
        None => remaining.is_empty(),
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self.cmd.send(Cmd::Stop);
    }
}

fn run(tx: &EventSender, rx: &Receiver<Cmd>, refresh: Sender<Cmd>) -> windows::core::Result<()> {
    let l = UserNotificationListener::Current()?;
    let status = l.RequestAccessAsync()?.join()?;
    if status != UserNotificationListenerAccessStatus::Allowed {
        tx.send(AppEvent::NotificationAccess(false));
        return Ok(());
    }
    tx.send(AppEvent::NotificationAccess(true));
    // Change events are the cheap path; many desktop apps don't get them,
    // so fall back to polling while the island is on screen.
    let handler = TypedEventHandler::new(move |_, _| {
        let _ = refresh.send(Cmd::Refresh);
        Ok(())
    });
    let events = l.NotificationChanged(&handler).ok();
    serve(&l, tx, rx, events.is_some());
    if let Some(token) = events {
        let _ = l.RemoveNotificationChanged(token);
    }
    Ok(())
}

/// Keeps the UI's list up to date until the handle is dropped.
fn serve(l: &UserNotificationListener, tx: &EventSender, rx: &Receiver<Cmd>, events: bool) {
    log::debug(&format!("notifications: change events {}", if events { "on" } else { "off, polling" }));
    let mut active = true;
    let mut last = 0u64;
    let mut send = |snapshot: windows::core::Result<(Vec<NotifItem>, HashSet<u32>)>, request: Option<u64>| match snapshot {
        Ok((items, ids)) => {
            if let Some(request) = request {
                tx.send(AppEvent::NotificationDismissed { request, remaining: Some(ids) });
            }
            let h = digest(&items);
            if h != last {
                last = h;
                tx.send(AppEvent::Notifications(items));
            }
        }
        Err(e) => {
            log::debug(&format!("notifications read failed: {e}"));
            if let Some(request) = request {
                tx.send(AppEvent::NotificationDismissed { request, remaining: None });
            }
        }
    };
    send(read_all(l), None);
    while let Some(cmd) = next(rx, (active && !events).then_some(Duration::from_millis(POLL_MS))) {
        match cmd {
            Cmd::Active(on) => {
                active = on;
                if !on {
                    continue;
                }
            }
            Cmd::Dismiss { id, request } => {
                let result = match id {
                    Some(id) => l.RemoveNotification(id),
                    None => l.ClearNotifications(),
                };
                if let Err(e) = &result {
                    log::debug(&format!("notification dismissal failed: {e}"));
                }
                // WpnUserService may take a short moment to commit a successful
                // removal before GetNotificationsAsync reflects it. Perform a
                // bounded confirmation check off the UI thread so we don't
                // falsely report "Removal not confirmed".
                let mut snapshot = read_all(l);
                if result.is_ok() {
                    for delay_ms in [40u64, 80, 120] {
                        if matches!(&snapshot, Ok((_, ids)) if dismiss_confirmed(id, ids)) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(delay_ms));
                        snapshot = read_all(l);
                    }
                }
                send(snapshot, Some(request));
                continue;
            }
            Cmd::Refresh | Cmd::Stop => {}
        }
        send(read_all(l), None);
    }
}

/// What to do next: look again when `wait` is over, or nothing more.
fn next(rx: &Receiver<Cmd>, wait: Option<Duration>) -> Option<Cmd> {
    let got = match wait {
        Some(w) => rx.recv_timeout(w),
        None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
    };
    match got {
        Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => None,
        Ok(c) => Some(c),
        Err(RecvTimeoutError::Timeout) => Some(Cmd::Refresh),
    }
}

fn read_all(l: &UserNotificationListener) -> windows::core::Result<(Vec<NotifItem>, HashSet<u32>)> {
    let list = l.GetNotificationsAsync(NotificationKinds::Toast)?.join()?;
    let mut out = Vec::new();
    let mut ids = HashSet::new();
    for n in list {
        ids.insert(n.Id()?);
        match to_item(&n) {
            Ok(i) => out.push(i),
            Err(e) => log::debug(&format!("notification skipped: {e}")),
        }
    }
    Ok((out, ids))
}

pub(super) fn to_item(n: &UserNotification) -> windows::core::Result<NotifItem> {
    let info = n.AppInfo()?;
    let app = info.DisplayInfo().and_then(|d| d.DisplayName()).map(|s| s.to_string_lossy()).unwrap_or_default();
    let aumid = info.AppUserModelId().map(|s| s.to_string_lossy()).unwrap_or_default();
    let lines: Vec<String> = n
        .Notification()?
        .Visual()?
        .GetBinding(&KnownNotificationBindings::ToastGeneric()?)
        .and_then(|b| b.GetTextElements())
        .map(|els| els.into_iter().filter_map(|t| t.Text().ok()).map(|s| s.to_string_lossy()).collect())
        .unwrap_or_default();
    let (title, body) = split_text(&lines);
    let at_ms = winrt_time_to_unix_ms(n.CreationTime()?.universal_time);
    Ok(NotifItem { id: n.Id()?, aumid, app, title, body, at_ms })
}

fn digest(items: &[NotifItem]) -> u64 {
    let mut h = DefaultHasher::new();
    for i in items {
        (i.id, &i.aumid, &i.app, &i.title, &i.body, i.at_ms).hash(&mut h);
    }
    h.finish().max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winrt_time_converts_to_unix_ms() {
        assert_eq!(winrt_time_to_unix_ms(EPOCH_DIFF_TICKS), 0);
        assert_eq!(winrt_time_to_unix_ms(EPOCH_DIFF_TICKS + 15_000), 1);
    }

    #[test]
    fn reading_ends_with_the_handle_although_windows_still_holds_a_sender() {
        let (cmd, rx) = channel();
        let windows = cmd.clone();
        let l = Listener { cmd };
        l.refresh();
        assert!(l.dismiss(Some(7), 4));
        drop(l);
        let soon = Some(Duration::from_millis(1));
        assert!(matches!(next(&rx, soon), Some(Cmd::Refresh)));
        assert!(matches!(next(&rx, soon), Some(Cmd::Dismiss { id: Some(7), request: 4 })));
        assert!(next(&rx, soon).is_none());
        drop(windows);
    }

    #[test]
    fn dismiss_confirmation_matches_single_or_all_removals() {
        let remaining = HashSet::from([2, 3]);
        assert!(dismiss_confirmed(Some(1), &remaining));
        assert!(!dismiss_confirmed(Some(2), &remaining));
        assert!(!dismiss_confirmed(None, &remaining));
        assert!(dismiss_confirmed(None, &HashSet::new()));
    }

    #[test]
    fn first_text_line_is_the_title_rest_is_body() {
        let l = ["  Anna ".to_string(), "".into(), "Lunch?".into(), "At 1".into()];
        assert_eq!(split_text(&l), ("Anna".into(), "Lunch?\nAt 1".into()));
        assert_eq!(split_text(&[]), (String::new(), String::new()));
    }
}
