//! Updates from the project's releases on GitHub: looked for every ten
//! minutes, fetched, and put in place when the user says so. Nothing is run
//! that isn't signed with the project's own key. The copy from the Microsoft
//! Store does none of this: the Store updates it.

pub mod offer;

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use crate::i18n::tr;
use crate::config::data_dir;
use crate::setup::install;
use crate::events::{AppEvent, EventSender};
use crate::log;
use crate::net::{self, Net};
use crate::store::STORE;
use crate::window::tray::TrayCommand;
use offer::{Found, Offer};

pub const PAGE: &str = "https://github.com/movlution/Deskmate-Rust";
/// Where the newest release keeps its files. Set while building to try
/// updates without GitHub.
const FEED: &str = match option_env!("DESKMATE_FEED") {
    Some(f) => f,
    None => "https://github.com/movlution/Deskmate-Rust/releases/latest/download/",
};
const SETUP: &str = "Deskmate-Setup.exe";
const MAX_OFFER_BYTES: u32 = 16 * 1024;
static TRIAL_READY: AtomicBool = AtomicBool::new(false);
const EVERY: Duration = Duration::from_secs(10 * 60);
/// After signing in, the network takes a moment.
const FIRST: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq, Default)]
pub enum Status {
    #[default]
    Unknown,
    Looking,
    Latest,
    /// Fetched; it can be put in place.
    Ready(Offer),
    Trouble,
}

thread_local! {
    /// The looking thread, and whether it looks by itself.
    static THREAD: RefCell<Option<(bool, Sender<()>)>> = const { RefCell::new(None) };
    static TO_APP: RefCell<Option<EventSender>> = const { RefCell::new(None) };
    static STATUS: RefCell<Status> = const { RefCell::new(Status::Unknown) };
}

fn folder() -> PathBuf {
    data_dir().join("update")
}

/// UI thread: starts looking, or only when asked to (`by_itself` off).
pub fn sync(by_itself: bool, tx: &EventSender) {
    if STORE {
        return;
    }
    TO_APP.set(Some(tx.clone()));
    THREAD.with_borrow_mut(|t| {
        if t.as_ref().is_some_and(|(b, _)| *b == by_itself) {
            return;
        }
        let (ask, asked) = channel();
        let tx = tx.clone();
        net::spawn("update", move || run(&tx, &asked, by_itself));
        // The one before ends as its sender goes.
        *t = Some((by_itself, ask));
    });
}

/// Where things stand, for the Settings window.
pub fn status() -> Status {
    STATUS.with_borrow(Clone::clone)
}

/// The user wants to know now.
pub fn check_now() {
    if STORE {
        return crate::platform::shell::open_target("ms-windows-store://downloadsandupdates");
    }
    let sent = THREAD.with_borrow(|t| t.as_ref().is_some_and(|(_, ask)| ask.send(()).is_ok()));
    if sent && !matches!(status(), Status::Ready(_)) {
        STATUS.set(Status::Looking);
    }
}

/// From the Settings window: the app is to do it.
pub fn ask_install() {
    TO_APP.with_borrow(|t| {
        if let Some(tx) = t {
            tx.send(AppEvent::Run(TrayCommand::Update));
        }
    });
}

/// News from the thread. True: an update has just become ready.
pub fn note(now: Status) -> bool {
    let was = STATUS.replace(now.clone());
    matches!(now, Status::Ready(_)) && was != now
}

/// What to say after looking: a fetched update stays there without a network.
fn after(found: Option<Status>, ready: &Option<Offer>) -> Status {
    match (found, ready) {
        (Some(s @ Status::Ready(_)), _) => s,
        (_, Some(o)) => Status::Ready(o.clone()),
        (Some(s), None) => s,
        (None, None) => Status::Trouble,
    }
}

fn run(tx: &EventSender, asked: &Receiver<()>, by_itself: bool) {
    let mut ready: Option<Offer> = None;
    let mut wait = FIRST;
    loop {
        let next = if by_itself { asked.recv_timeout(wait) } else { asked.recv().map_err(|_| RecvTimeoutError::Disconnected) };
        if next == Err(RecvTimeoutError::Disconnected) {
            return;
        }
        wait = EVERY;
        let found = look(&ready).inspect_err(|e| log::debug(&format!("update: {e}"))).ok();
        let now = after(found, &ready);
        if let Status::Ready(o) = &now {
            ready = Some(o.clone());
        }
        tx.send(AppEvent::Update(now));
    }
}

/// The setup that lies there, if it is still the one of `offer`.
fn fetched(offer: &Offer) -> Option<Vec<u8>> {
    std::fs::read(folder().join(SETUP)).ok().filter(|f| offer.matches(f))
}

/// Missing, malformed or unsigned metadata cannot establish that we are up to date.
fn release_offer(body: Option<&[u8]>, current: offer::Version) -> Result<Option<Offer>, String> {
    let body = body.ok_or("the release has no usable update metadata")?;
    let json = serde_json::from_slice(body).map_err(|e| format!("invalid update metadata: {e}"))?;
    match offer::read(json, current) {
        Found::Latest => Ok(None),
        Found::Refused => Err("the release metadata isn't a signed update offer".into()),
        Found::Newer(o) => Ok(Some(o)),
    }
}

/// Looks at the newest release, and fetches its setup if it is newer.
fn look(ready: &Option<Offer>) -> Result<Status, String> {
    let net = Net::new().map_err(|e| e.to_string())?;
    let body = net.bytes_up_to(&format!("{FEED}update.json"), MAX_OFFER_BYTES).map_err(|e| e.to_string())?;
    let Some(offer) = release_offer(body.as_deref(), offer::current())? else { return Ok(Status::Latest) };
    if ready.as_ref() == Some(&offer) && fetched(&offer).is_some() {
        return Ok(Status::Ready(offer));
    }
    let file = net.bytes(&format!("{FEED}{SETUP}")).map_err(|e| e.to_string())?.ok_or("the release has no setup")?;
    if !offer.matches(&file) {
        return Err("the setup isn't the one the release speaks of".into());
    }
    std::fs::create_dir_all(folder()).and_then(|_| std::fs::write(folder().join(SETUP), file)).map_err(|e| e.to_string())?;
    Ok(Status::Ready(offer))
}

/// Starts the fetched setup; it waits for this program to end, takes its
/// place and starts it again.
pub fn install() -> Result<(), String> {
    let Status::Ready(offer) = status() else { return Err(tr("There is no update").into()) };
    if install::is_elevated() {
        return Err(tr("Close Deskmate and reopen it without administrator rights to install the update.").into());
    }
    // Once more: it has been lying there.
    let Some(file) = fetched(&offer) else {
        check_now();
        return Err(tr("The update is being fetched again").into());
    };
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = exe.parent().ok_or("no folder")?;
    install::check_update_backup(dir)?;
    // Outside our folder, which it works on.
    let setup = std::env::temp_dir().join(SETUP);
    std::fs::write(&setup, file).map_err(|e| e.to_string())?;
    let from = folder().join("from.txt");
    std::fs::write(&from, env!("CARGO_PKG_VERSION")).map_err(|e| e.to_string())?;
    install::start_setup(&setup, crate::setup::UPDATE, dir).inspect_err(|_| {
        // Nothing was tried, so the next start has nothing to report.
        let _ = std::fs::remove_file(&from);
    })
}

#[derive(Debug, PartialEq)]
pub enum Finished {
    /// This is the new version.
    New,
    /// The old one had to be started again.
    Not,
}

fn how_it_went(from: &str) -> Finished {
    if from.trim() == env!("CARGO_PKG_VERSION") { Finished::Not } else { Finished::New }
}

/// The replacement has attached its window. The setup may now discard its backup.
pub(crate) fn mark_ready() {
    if !STORE && install::signal_ready() {
        TRIAL_READY.store(true, Ordering::Release);
    }
}

/// At the start: tidies up after an update; None: there was none.
pub fn finish() -> Option<Finished> {
    if STORE {
        return None;
    }
    if let Some(app) = data_dir().parent() {
        install::tidy(app);
    }
    let dir = folder();
    let from = std::fs::read_to_string(dir.join("from.txt")).ok()?;
    let trial = install::in_update_trial();
    net::spawn("update-tidy", move || {
        // Keep the outcome marker for the original app if this trial never starts.
        // The setup that started us is also still using its executable.
        for _ in 0..20 {
            let setup = std::env::temp_dir().join(SETUP);
            if (!trial || TRIAL_READY.load(Ordering::Acquire)) && (!setup.exists() || std::fs::remove_file(&setup).is_ok()) && std::fs::remove_dir_all(&dir).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        log::debug("update: its folder is still in use");
    });
    Some(how_it_went(&from))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer() -> Offer {
        let json = serde_json::from_str(offer::SIGNED).unwrap();
        let Found::Newer(o) = offer::read(json, [0, 0, 0]) else { panic!() };
        o
    }

    #[test]
    fn only_a_signed_offer_can_say_this_is_the_newest() {
        for body in [None, Some(&b"not JSON"[..]), Some(&b"{}"[..])] {
            assert!(release_offer(body, [0, 0, 1]).is_err());
        }
        let signed = Some(offer::SIGNED.as_bytes());
        assert_eq!(release_offer(signed, [0, 0, 1]).unwrap(), None);
        assert_eq!(release_offer(signed, [0, 0, 0]).unwrap(), Some(offer()));
    }

    #[test]
    fn a_fetched_update_stays_without_a_network() {
        let o = offer();
        assert_eq!(after(None, &None), Status::Trouble);
        assert_eq!(after(None, &Some(o.clone())), Status::Ready(o.clone()));
        assert_eq!(after(Some(Status::Latest), &None), Status::Latest);
        assert_eq!(after(Some(Status::Ready(o.clone())), &None), Status::Ready(o));
    }

    #[test]
    fn the_same_version_again_means_it_didnt_work() {
        assert_eq!(how_it_went(concat!(env!("CARGO_PKG_VERSION"), "\r\n")), Finished::Not);
        assert_eq!(how_it_went("0.0.1"), Finished::New);
    }

    #[test]
    fn an_update_is_news_once() {
        let o = offer();
        assert!(!note(Status::Latest));
        assert!(note(Status::Ready(o.clone())));
        assert!(!note(Status::Ready(o)));
    }
}
