//! Single owner for low-level keyboard hooks (`WH_KEYBOARD_LL`).
//!
//! Each hook runs on a dedicated thread with its own message pump so a busy UI
//! thread can never stall system typing or trigger Windows' hook timeout.
//! Dropping `KeyHook` posts `WM_QUIT`, unhooks cleanly, and joins the thread.

use std::sync::mpsc::Sender;
use std::thread::JoinHandle;

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_QUIT};

pub type HookProc = unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT;

/// A running low-level keyboard hook and its dedicated thread; dropping it
/// unhooks and stops the thread cleanly.
pub struct KeyHook {
    thread_id: u32,
    handle: Option<JoinHandle<()>>,
}

impl KeyHook {
    /// Starts a dedicated-thread `WH_KEYBOARD_LL` hook with a standard message pump.
    pub fn start(name: &str, proc: HookProc) -> Result<KeyHook, String> {
        Self::start_with_loop(name, proc, |_| Ok(()), |_, _| {}, |_| {})
    }

    /// Starts a dedicated-thread `WH_KEYBOARD_LL` hook with per-thread setup,
    /// thread-message handling, and teardown executed on the hook thread itself.
    pub fn start_with_loop<S: 'static>(
        name: &str,
        proc: HookProc,
        setup: impl FnOnce(u32) -> Result<S, String> + Send + 'static,
        on_msg: impl FnMut(&mut S, &MSG) + Send + 'static,
        on_exit: impl FnOnce(S) + Send + 'static,
    ) -> Result<KeyHook, String> {
        let label = name.to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::Builder::new()
            .name(label.clone())
            .spawn(move || run(&label, proc, setup, on_msg, on_exit, &tx))
            .map_err(|e| format!("{name}: {e}"))?;
        match rx.recv() {
            Ok(Ok(thread_id)) => Ok(KeyHook { thread_id, handle: Some(handle) }),
            Ok(Err(e)) => {
                let _ = handle.join();
                Err(e)
            }
            Err(_) => {
                let _ = handle.join();
                Err(format!("{name} ended early"))
            }
        }
    }
}

impl Drop for KeyHook {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn run<S>(
    name: &str,
    proc: HookProc,
    setup: impl FnOnce(u32) -> Result<S, String>,
    mut on_msg: impl FnMut(&mut S, &MSG),
    on_exit: impl FnOnce(S),
    ready: &Sender<Result<u32, String>>,
) {
    let mut msg = MSG::default();
    let id = unsafe {
        // Create the thread's message queue before setup or callers post to it.
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        GetCurrentThreadId()
    };
    let mut state = match setup(id) {
        Ok(s) => s,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let hook = unsafe { GetModuleHandleW(None).and_then(|m| SetWindowsHookExW(WH_KEYBOARD_LL, Some(proc), Some(m.into()), 0)) };
    let hook = match hook {
        Ok(h) => h,
        Err(e) => {
            on_exit(state);
            let _ = ready.send(Err(format!("{name}: {e}")));
            return;
        }
    };
    let _ = ready.send(Ok(id));
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        on_msg(&mut state, &msg);
    }
    unsafe {
        let _ = UnhookWindowsHookEx(hook);
    }
    on_exit(state);
}
