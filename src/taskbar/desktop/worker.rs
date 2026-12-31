//! Only immutable names, Shell entries and pixels cross the STA boundary.
use crate::platform::shell::{self, APPS_FOLDER_SHELL};
use std::sync::mpsc::{sync_channel, SyncSender, Receiver};
use windows::Win32::{
    Foundation::{HWND, WPARAM, LPARAM},
    System::Com::*,
    UI::WindowsAndMessaging::PostMessageW,
};

pub(super) enum Job {
    Scan,
    Icons(Vec<String>),
    Open(String),
}
pub(super) enum Reply {
    Apps(Vec<(String, String)>),
    Icon(String, Option<Vec<u8>>),
    Opened(String, bool),
}
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release)
    }
}
pub(super) struct Worker {
    cancel: Arc<AtomicBool>,
    pub tx: SyncSender<Job>,
    pub rx: Receiver<Reply>,
}
impl Worker {
    pub fn start(handle: isize) -> std::io::Result<Self> {
        let cancel = Arc::new(AtomicBool::new(false));
        let stopped = cancel.clone();
        let (tx, jobs) = sync_channel(3);
        let (out, rx) = sync_channel(16);
        std::thread::Builder::new().name("desktop-shell".into()).spawn(move || {
            let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok() };
            let send = |r| out.send(r).is_ok() && unsafe { PostMessageW(Some(HWND(handle as *mut _)), super::READY, WPARAM(0), LPARAM(0)).is_ok() };
            'work: while let Ok(job) = jobs.recv() {
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                match job {
                    Job::Scan => {
                        let mut apps: Vec<_> = shell::list_apps_folder().into_iter().map(|(name, id)| (name, format!("{APPS_FOLDER_SHELL}{id}"))).collect();
                        apps.sort_by_cached_key(|a| a.0.to_lowercase());
                        if !send(Reply::Apps(apps)) {
                            break;
                        }
                    }
                    Job::Icons(ids) => {
                        for id in ids {
                            let data = shell::icons::icon_pixels(&id, 96).ok().map(|a| a.2);
                            if !send(Reply::Icon(id, data)) {
                                break 'work;
                            }
                        }
                    }
                    Job::Open(id) => {
                        let ok = shell::launch(&id);
                        if !send(Reply::Opened(id, ok)) {
                            break;
                        }
                    }
                }
            }
            if com {
                unsafe { CoUninitialize() }
            }
        })?;
        Ok(Self { tx, rx, cancel })
    }
}
