//! One serialized editing session for a notes file. Windows I/O and the
//! guarded file snapshot are owned here, not by the panel or its painter.
use std::io;
use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::{Note, tidy};
use crate::events::{AppEvent, EventSender};
use crate::kept::{GuardedSaveError, Snapshot};
use crate::log;

const SAVE_DELAY: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SaveProblem {
    Changed,
    Unavailable,
}

pub(super) enum Reply {
    Loaded(io::Result<Vec<Note>>),
    Recovery(Vec<Note>),
    Saved { ticket: u64, revision: u64, result: Result<(), SaveProblem> },
    RecoverySaved { revision: u64, saved: bool },
}

enum Work {
    Read,
    Save { ticket: u64, revision: u64, notes: Vec<Note>, retry: bool, due: Instant },
}

#[derive(Default)]
struct Pending {
    work: Option<Work>,
    closing: bool,
}

impl Pending {
    fn save(&mut self, ticket: u64, revision: u64, notes: Vec<Note>, immediate: bool) {
        let now = Instant::now();
        let previous = match &self.work {
            Some(Work::Save { due, retry, .. }) => Some((*due, *retry)),
            _ => None,
        };
        // A stream of letters never postpones an already scheduled save.
        let due = if immediate { now } else { previous.map_or(now + SAVE_DELAY, |p| p.0) };
        let retry = immediate || previous.is_some_and(|p| p.1);
        self.work = Some(Work::Save { ticket, revision, notes, retry, due });
    }

    fn until_ready(&self) -> Option<Duration> {
        match &self.work {
            Some(Work::Read) => Some(Duration::ZERO),
            Some(Work::Save { due, .. }) if !self.closing => Some(due.saturating_duration_since(Instant::now())),
            Some(Work::Save { .. }) => Some(Duration::ZERO),
            None => None,
        }
    }
}

pub(super) struct Storage {
    pending: Arc<(Mutex<Pending>, Condvar)>,
    replies: Receiver<Reply>,
    thread: Option<JoinHandle<()>>,
}

impl Storage {
    pub fn start(file: PathBuf, notify: Option<EventSender>) -> io::Result<Self> {
        // Unit tests use only their synthetic temp file's sibling, not user storage.
        let recovery_root = if cfg!(test) { None } else { user_recovery_folder() };
        Self::start_in(file, notify, recovery_root)
    }

    fn start_in(file: PathBuf, notify: Option<EventSender>, recovery_root: Option<PathBuf>) -> io::Result<Self> {
        let pending = Arc::new((Mutex::new(Pending::default()), Condvar::new()));
        let inbox = Arc::clone(&pending);
        let (out, replies) = mpsc::channel();
        let thread = thread::Builder::new().name("notes-storage".into()).spawn(move || run(file, recovery_root.as_deref(), &inbox, &out, notify.as_ref()))?;
        Ok(Self { pending, replies, thread: Some(thread) })
    }

    pub fn read(&self) {
        let (pending, wake) = &*self.pending;
        pending.lock().unwrap_or_else(|e| e.into_inner()).work = Some(Work::Read);
        wake.notify_one();
    }

    pub fn write(&self, ticket: u64, revision: u64, notes: Vec<Note>, immediate: bool) {
        let (pending, wake) = &*self.pending;
        pending.lock().unwrap_or_else(|e| e.into_inner()).save(ticket, revision, notes, immediate);
        wake.notify_one();
    }

    pub fn take(&self) -> Option<Reply> {
        self.replies.try_recv().ok()
    }

    pub fn wait_for(&self, timeout: Duration) -> Option<Reply> {
        self.replies.recv_timeout(timeout).ok()
    }

    #[cfg(test)]
    pub fn wait(&self) -> Reply {
        self.replies.recv_timeout(Duration::from_secs(10)).expect("Notes storage did not reply")
    }
}

impl Drop for Storage {
    fn drop(&mut self) {
        let (pending, wake) = &*self.pending;
        pending.lock().unwrap_or_else(|e| e.into_inner()).closing = true;
        wake.notify_one();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn next(inbox: &(Mutex<Pending>, Condvar)) -> Option<Work> {
    let (pending, wake) = inbox;
    let mut pending = pending.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        match pending.until_ready() {
            Some(delay) if delay.is_zero() => return pending.work.take(),
            Some(delay) => pending = wake.wait_timeout(pending, delay).unwrap_or_else(|e| e.into_inner()).0,
            None if pending.closing => return None,
            None => pending = wake.wait(pending).unwrap_or_else(|e| e.into_inner()),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Recovery {
    origin: PathBuf,
    notes: Vec<Note>,
}

// The alternate directory is per Windows account. There is no fallback to the
// system temp folder, or to writing unencrypted content.
fn user_recovery_folder() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).map(|v| PathBuf::from(v).join("Deskmate").join("Recovery"))
}

fn recovery_paths(file: &Path, fallback: Option<&Path>) -> Vec<PathBuf> {
    use std::os::windows::ffi::OsStrExt;
    // Stable file-name bucket, not the security mechanism. Recovery records also
    // carry and check the actual path, and DPAPI protects every written draft.
    let bucket = file.as_os_str().encode_wide().fold(0xcbf29ce484222325u64, |h, unit| (h ^ u64::from(unit)).wrapping_mul(0x100000001b3));
    let mut paths = vec![file.with_extension("recovery")];
    if let Some(fallback) = fallback {
        paths.push(fallback.join(format!("notes-{bucket:016x}.recovery")));
    }
    paths
}

fn recovery_notes(file: &Path, paths: &[PathBuf]) -> Vec<Note> {
    let mut result = Vec::new();
    for path in paths {
        if let Ok((Snapshot::Loaded(_), recovery)) = Snapshot::load::<Recovery>(path)
            && recovery.origin == file
        {
            add_missing(&mut result, &recovery.notes);
        }
    }
    result
}

fn add_missing(into: &mut Vec<Note>, notes: &[Note]) {
    for n in notes {
        if !n.is_blank() && !into.iter().any(|existing| existing.text == n.text) {
            into.push(n.clone());
        }
    }
}

fn save_recovery(file: &Path, paths: &[PathBuf], previous: &[Note], latest: &[Note]) -> bool {
    let mut notes = latest.to_vec();
    add_missing(&mut notes, previous);
    let recovery = Recovery { origin: file.to_path_buf(), notes };
    for path in paths {
        let Some(parent) = path.parent() else { continue };
        if std::fs::create_dir_all(parent).is_err() {
            continue;
        }
        let Ok((mut snapshot, old)) = Snapshot::load::<Recovery>(path) else { continue };
        if matches!(snapshot, Snapshot::Loaded(_)) && old.origin != file {
            continue;
        }
        if snapshot.save_protected(path, &recovery).is_ok() {
            return true;
        }
    }
    false
}

fn reply(out: &Sender<Reply>, notify: Option<&EventSender>, message: Reply) {
    if out.send(message).is_ok()
        && let Some(tx) = notify
    {
        tx.send(AppEvent::NotesReady);
    }
}

fn run(file: PathBuf, fallback: Option<&Path>, inbox: &(Mutex<Pending>, Condvar), out: &Sender<Reply>, notify: Option<&EventSender>) {
    let paths = recovery_paths(&file, fallback);
    let previous = recovery_notes(&file, &paths);
    let mut recovered_revision = None;
    let mut snapshot = None;
    let mut last_saved = None;
    let mut problem = None;
    while let Some(job) = next(inbox) {
        let reply = match job {
            Work::Read => {
                if !previous.is_empty() {
                    reply(out, notify, Reply::Recovery(previous.clone()));
                }
                let loaded = Snapshot::load::<Vec<Note>>(&file).map(|(seen, mut notes)| {
                    snapshot = Some(seen);
                    tidy(&mut notes);
                    notes
                });
                Reply::Loaded(loaded)
            }
            Work::Save { ticket, revision, mut notes, retry, .. } => {
                let result = if last_saved == Some(revision) {
                    Ok(())
                } else if let Some(err) = problem.filter(|_| !retry) {
                    Err(err)
                } else if let Some(snapshot) = &mut snapshot {
                    tidy(&mut notes);
                    match snapshot.save(&file, &notes) {
                        Ok(()) => Ok(()),
                        Err(GuardedSaveError::Changed) => Err(SaveProblem::Changed),
                        Err(GuardedSaveError::Io(e)) => {
                            log::debug(&format!("keeping the notes failed: {e}"));
                            Err(SaveProblem::Unavailable)
                        }
                    }
                } else {
                    Err(SaveProblem::Unavailable)
                };
                if result.is_ok() {
                    last_saved = Some(revision);
                }
                problem = result.err();
                if problem.is_some() {
                    let saved = recovered_revision == Some(revision) || save_recovery(&file, &paths, &previous, &notes);
                    if saved {
                        recovered_revision = Some(revision);
                    }
                    reply(out, notify, Reply::RecoverySaved { revision, saved });
                }
                Reply::Saved { ticket, revision, result }
            }
        };
        if out.send(reply).is_ok()
            && let Some(tx) = notify
        {
            tx.send(AppEvent::NotesReady);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_coalesces_into_latest_notes_without_delaying_first_due() {
        let mut pending = Pending::default();
        pending.save(1, 1, vec![], false);
        let Some(Work::Save { due, .. }) = pending.work else { panic!("expected save") };
        pending.save(2, 2, vec![Note { text: "latest".into(), at_ms: 0 }], false);
        let Some(Work::Save { due: then, ticket, revision, notes, .. }) = pending.work else { panic!("expected save") };
        assert_eq!(then, due);
        assert_eq!(ticket, 2);
        assert_eq!(revision, 2);
        assert_eq!(notes[0].text.as_ref(), "latest");
    }

    #[test]
    fn a03_quit_keeps_encrypted_draft_when_primary_conflicts_and_sibling_is_blocked() {
        let root = crate::kept::test_file("a03-recovery");
        std::fs::create_dir(&root).unwrap();
        let primary = root.join("notes.json");
        let blocked = primary.with_extension("recovery");
        std::fs::create_dir(&blocked).unwrap();
        let alternate = root.join("alternate");
        let storage = Storage::start_in(primary.clone(), None, Some(alternate.clone())).unwrap();
        storage.read();
        assert!(matches!(storage.wait(), Reply::Loaded(Ok(_))));
        let external = br#"[{"text":"outside","at_ms":0}]"#;
        std::fs::write(&primary, external).unwrap();
        storage.write(1, 1, vec![Note { text: "private test draft".into(), at_ms: 1 }], false);
        drop(storage);
        assert_eq!(std::fs::read(&primary).unwrap(), external);
        let backup = recovery_paths(&primary, Some(&alternate)).pop().unwrap();
        let packed = std::fs::read(&backup).unwrap();
        assert!(packed.starts_with(b"sealed:"));
        assert!(!packed.windows(b"private test draft".len()).any(|w| w == b"private test draft"));
        assert_eq!(recovery_notes(&primary, &[backup.clone()])[0].text.as_ref(), "private test draft");
        std::fs::remove_file(backup).unwrap();
        std::fs::remove_file(primary).unwrap();
        std::fs::remove_dir(alternate).unwrap();
        std::fs::remove_dir(blocked).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn closing_drains_the_latest_draft_without_waiting_for_the_debounce() {
        let file = crate::kept::test_file("notes-storage-drain");
        let storage = Storage::start(file.clone(), None).unwrap();
        storage.read();
        assert!(matches!(storage.wait(), Reply::Loaded(Ok(_))));
        storage.write(1, 1, vec![Note { text: "older".into(), at_ms: 0 }], false);
        storage.write(2, 2, vec![Note { text: "latest".into(), at_ms: 1 }], false);
        drop(storage);
        let (_, notes) = Snapshot::load::<Vec<Note>>(&file).unwrap();
        assert_eq!(notes[0].text.as_ref(), "latest");
        std::fs::remove_file(file).unwrap();
    }
}
