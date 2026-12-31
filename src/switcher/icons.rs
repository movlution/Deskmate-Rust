//! Bounded off-thread app-name and icon resolver for Alt+Tab cards.
//! Works independently of the Dock (`taskbar`) so icons and friendly names
//! load cleanly whether or not Deskmate replaces Explorer's taskbar.
use std::collections::{HashMap, HashSet};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, SyncSender, sync_channel},
};
use std::thread::JoinHandle;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use crate::{
    events::WM_APP_ALT_TAB,
    i18n::tr,
    platform::{shell, win_facts},
    render::{device::RenderDevice, image::upload_pbgra},
};
use super::keys::Action;

const ICON_PX: i32 = 64;
const MAX_APPS: usize = 96;
const MAX_HWNDS: usize = 192;
const QUEUE_CAP: usize = 48;

type Pixels = (u32, u32, Vec<u8>);

fn visible((w, h, b): &Pixels) -> bool {
    (*w as usize).checked_mul(*h as usize).and_then(|n| n.checked_mul(4)) == Some(b.len()) && b.chunks_exact(4).any(|p| p[3] != 0)
}

struct CachedApp {
    name: Option<String>,
    icon: Option<ID2D1Bitmap1>,
    stamp: u64,
}

struct Job {
    hwnd: isize,
    tid: u32,
    pid: u32,
}

pub(super) struct Reply {
    pub hwnd: isize,
    pub tid: u32,
    pub pid: u32,
    key: String,
    pub name: Option<String>,
    pixels: Option<Pixels>,
}

struct Worker {
    tx: SyncSender<Job>,
    rx: Receiver<Reply>,
    handle: Option<JoinHandle<()>>,
}

impl Worker {
    fn start(owner: HWND, wake: Arc<AtomicBool>) -> Option<Self> {
        let (tx, jobs) = sync_channel::<Job>(QUEUE_CAP);
        let (done, rx) = mpsc::channel::<Reply>();
        let owner_raw = owner.0 as isize;
        let handle = std::thread::Builder::new()
            .name("switcher-icons".into())
            .spawn(move || {
                let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
                while let Ok(job) = jobs.recv() {
                    let hwnd = HWND(job.hwnd as *mut _);
                    if win_facts::window_identity(hwnd) != Some((job.tid, job.pid)) {
                        continue;
                    }
                    let reply = resolve_window(job, com);
                    if done.send(reply).is_err() {
                        break;
                    }
                    if !wake.swap(true, Ordering::AcqRel) {
                        let _ = unsafe { PostMessageW(Some(HWND(owner_raw as *mut _)), WM_APP_ALT_TAB, WPARAM(Action::Icons as usize), LPARAM(0)) };
                    }
                }
                if com {
                    unsafe { CoUninitialize() };
                }
            })
            .ok()?;
        Some(Self { tx, rx, handle: Some(handle) })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Close sender by replacing with a dummy disconnected channel before joining.
        let (dead_tx, _) = sync_channel(0);
        self.tx = dead_tx;
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn cache_key_for(hwnd: isize, pid: u32, aumid: Option<&str>, exe: &str) -> String {
    if let Some(id) = aumid.filter(|id| !id.is_empty()) {
        return format!("aumid:{}", id.to_ascii_lowercase());
    }
    let is_frame_host = exe.to_ascii_lowercase().ends_with("\\applicationframehost.exe");
    if !exe.is_empty() && !is_frame_host {
        return format!("exe:{}", exe.to_ascii_lowercase());
    }
    format!("hwnd:{hwnd}:{pid}")
}

fn resolve_window(job: Job, com: bool) -> Reply {
    let hwnd = HWND(job.hwnd as *mut _);
    let class = win_facts::class_of(hwnd);
    if let Some((key, name, icon_id)) = match class.as_str() {
        "DeskmateNotes" => Some(("deskmate:notes".to_string(), tr("Notes").to_string(), 2u16)),
        "DeskmateTodo" => Some(("deskmate:todo".to_string(), tr("Todo").to_string(), 3u16)),
        "DeskmateTaskManager" => Some(("deskmate:taskmgr".to_string(), tr("Task Manager").to_string(), 1u16)),
        "DeskmateSettings" => Some(("deskmate:settings".to_string(), tr("Settings").to_string(), 1u16)),
        _ => None,
    } {
        let pixels = if com { shell::icons::exe_resource_icon_pixels(icon_id, ICON_PX).ok().filter(visible) } else { None };
        return Reply { hwnd: job.hwnd, tid: job.tid, pid: job.pid, key, name: Some(name), pixels };
    }

    let (real_pid, exe) = win_facts::process_of(hwnd);
    let aumid = if com {
        win_facts::window_aumid(hwnd).or_else(|| win_facts::process_aumid(real_pid))
    } else {
        win_facts::process_aumid(real_pid)
    };
    let valid_id = aumid.as_deref().filter(|id| shell::valid_app_id(id));
    let key = cache_key_for(job.hwnd, job.pid, aumid.as_deref(), &exe);
    let is_frame_host = exe.to_ascii_lowercase().ends_with("\\applicationframehost.exe");

    let name = valid_id
        .filter(|_| com)
        .and_then(|id| shell::shell_name(&format!("{}{id}", shell::APPS_FOLDER_SHELL)))
        .or_else(|| (!exe.is_empty() && !is_frame_host).then(|| win_facts::exe_display_name(&exe)).flatten());

    let pixels = if com {
        valid_id
            .and_then(|id| shell::icons::icon_pixels(&format!("{}{id}", shell::APPS_FOLDER_SHELL), ICON_PX).ok().filter(visible))
            .or_else(|| (!exe.is_empty() && !is_frame_host).then(|| shell::icons::icon_pixels(&exe, ICON_PX).ok().filter(visible)).flatten())
    } else {
        None
    };

    Reply { hwnd: job.hwnd, tid: job.tid, pid: job.pid, key, name, pixels }
}

pub(super) struct IconCache {
    owner: HWND,
    worker: Option<Worker>,
    wake: Arc<AtomicBool>,
    hwnd_keys: HashMap<(isize, u32, u32), (String, u64)>,
    apps: HashMap<String, CachedApp>,
    in_flight: HashSet<(isize, u32, u32)>,
    stamp: u64,
}

impl Default for IconCache {
    fn default() -> Self {
        Self {
            owner: HWND::default(),
            worker: None,
            wake: Arc::new(AtomicBool::new(false)),
            hwnd_keys: HashMap::new(),
            apps: HashMap::new(),
            in_flight: HashSet::new(),
            stamp: 0,
        }
    }
}

impl IconCache {
    pub(super) fn set_owner(&mut self, owner: HWND) {
        if self.owner != owner {
            self.stop();
            self.owner = owner;
        }
    }

    pub(super) fn stop(&mut self) {
        self.worker = None;
        self.wake.store(false, Ordering::Release);
        self.in_flight.clear();
        self.hwnd_keys.clear();
        self.apps.clear();
    }

    pub(super) fn lookup(&mut self, hwnd: isize) -> Option<(Option<String>, Option<ID2D1Bitmap1>)> {
        let (tid, pid) = win_facts::window_identity(HWND(hwnd as *mut _))?;
        self.stamp = self.stamp.saturating_add(1);
        let entry = self.hwnd_keys.get_mut(&(hwnd, tid, pid))?;
        entry.1 = self.stamp;
        let app = self.apps.get_mut(&entry.0)?;
        app.stamp = self.stamp;
        Some((app.name.clone(), app.icon.clone()))
    }

    pub(super) fn request_for(&mut self, windows: &[isize]) {
        if self.owner.is_invalid() {
            return;
        }
        let mut missing = Vec::new();
        for &raw in windows {
            let Some((tid, pid)) = win_facts::window_identity(HWND(raw as *mut _)) else {
                continue;
            };
            let ident = (raw, tid, pid);
            if let Some((key, _)) = self.hwnd_keys.get(&ident)
                && self.apps.contains_key(key)
            {
                continue;
            }
            if !self.in_flight.contains(&ident) {
                missing.push(ident);
            }
        }
        if missing.is_empty() {
            return;
        }
        if self.worker.is_none() {
            self.worker = Worker::start(self.owner, self.wake.clone());
        }
        let Some(worker) = &self.worker else { return };
        for (hwnd, tid, pid) in missing {
            if worker.tx.try_send(Job { hwnd, tid, pid }).is_ok() {
                self.in_flight.insert((hwnd, tid, pid));
            } else {
                break;
            }
        }
    }

    pub(super) fn drain(&mut self, dev: &RenderDevice) -> Vec<(isize, Option<String>, Option<ID2D1Bitmap1>)> {
        self.wake.store(false, Ordering::Release);
        let Some(worker) = &self.worker else {
            return Vec::new();
        };
        let mut out = Vec::new();
        while let Ok(reply) = worker.rx.try_recv() {
            self.in_flight.remove(&(reply.hwnd, reply.tid, reply.pid));
            if win_facts::window_identity(HWND(reply.hwnd as *mut _)) != Some((reply.tid, reply.pid)) {
                continue;
            }
            let icon = reply.pixels.and_then(|(w, h, buf)| upload_pbgra(dev, w, h, &buf).ok());
            self.stamp = self.stamp.saturating_add(1);
            if self.hwnd_keys.len() >= MAX_HWNDS
                && let Some(evict) = self.hwnd_keys.iter().min_by_key(|(_, (_, s))| *s).map(|(k, _)| *k)
            {
                self.hwnd_keys.remove(&evict);
            }
            self.hwnd_keys.insert((reply.hwnd, reply.tid, reply.pid), (reply.key.clone(), self.stamp));
            if self.apps.len() >= MAX_APPS
                && !self.apps.contains_key(&reply.key)
                && let Some(evict) = self.apps.iter().min_by_key(|(_, v)| v.stamp).map(|(k, _)| k.clone())
            {
                self.apps.remove(&evict);
            }
            self.apps.insert(reply.key, CachedApp { name: reply.name.clone(), icon: icon.clone(), stamp: self.stamp });
            out.push((reply.hwnd, reply.name, icon));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_key_separates_aumid_and_never_collides_application_frame_host() {
        assert_eq!(cache_key_for(1, 10, Some("App.One!App"), r"C:\Windows\System32\ApplicationFrameHost.exe"), "aumid:app.one!app");
        assert_eq!(cache_key_for(2, 20, None, r"C:\Windows\System32\ApplicationFrameHost.exe"), "hwnd:2:20");
        assert_eq!(cache_key_for(3, 30, None, r"C:\Windows\System32\ApplicationFrameHost.exe"), "hwnd:3:30");
        assert_eq!(cache_key_for(4, 40, None, r"C:\Tools\Code.exe"), r"exe:c:\tools\code.exe");
    }
}
