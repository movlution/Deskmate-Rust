//! A look at the file selected in Explorer or on the desktop: Space opens
//! it, the arrow keys go on to the next file, Space or Esc closes it.
//! Explorer keeps the keyboard all the while.

pub mod content;
pub mod keys;
pub mod selection;
pub mod window;

use std::sync::mpsc::{Sender, channel};

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, KillTimer, SetTimer};

use crate::config::Theme;
use crate::events::{AppEvent, EventSender};
use crate::log;
use crate::render::device::RenderDevice;
use crate::ui::painter::TextCache;
use content::Loaded;
use keys::Keys;
use window::PreviewWindow;

/// How often the selection is looked at while a preview is up.
const FOLLOW_MS: u32 = 150;

#[derive(Debug)]
pub struct News {
    /// Which opening it answers.
    session: u64,
    /// The file to show; `None`: still the same one, or none is selected.
    file: Option<Box<Loaded>>,
    went: bool,
}

struct Ask {
    session: u64,
    explorer: isize,
    /// The file on view, not worth loading again.
    shown: Option<String>,
    go: Option<String>,
}

/// Switched off: nothing of it stays.
impl Drop for Preview {
    fn drop(&mut self) {
        self.close();
    }
}

/// What reaches the island's window from the keys and the preview's window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Toggle = 1,
    Close = 2,
    Open = 3,
    /// The wheel, with its turn.
    Wheel = 4,
    /// A header control's visible state changed on the window in LPARAM.
    RedrawHeader = 5,
    /// Immutable displayed folder row or Back, bound to its presentation.
    Browse = 6,
}

impl Signal {
    fn current(self, argument: isize, target: Option<(isize, isize)>) -> bool {
        match self {
            Signal::RedrawHeader => target.is_some_and(|(handle, _)| handle == argument),
            Signal::Close if argument == 0 => true, // Explorer keyboard.
            Signal::Open | Signal::Close => argument != 0 && target.is_some_and(|(_, view)| view == argument),
            Signal::Browse => target.is_some_and(|(_,view)| window::browse_offset(view,argument).is_some()),
            Signal::Toggle | Signal::Wheel => true,
        }
    }

    pub fn from_id(id: usize) -> Option<Signal> {
        [Signal::Toggle, Signal::Close, Signal::Open, Signal::Wheel, Signal::RedrawHeader, Signal::Browse].into_iter().find(|s| *s as usize == id)
    }
}

pub struct Preview {
    tx: EventSender,
    timer: usize,
    ask: Sender<Ask>,
    _keys: Option<Keys>,
    /// The Explorer window looked at, while a preview is up or on its way.
    explorer: Option<isize>,
    session: u64,
    waiting: bool,
    window: Option<PreviewWindow>,
    text: TextCache,
    pace:f32,
    motion_enabled:bool,
    trail: Vec<String>,
    navigating: bool,
}

impl Preview {
    pub fn start(tx: EventSender, timer: usize, pace:f32) -> Preview {
        let (ask, asked) = channel::<Ask>();
        let answer = tx.clone();
        let spawned = std::thread::Builder::new().name("preview".into()).spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            while let Ok(mut a) = asked.recv() {
                while let Ok(newer) = asked.try_recv() {
                    a = newer;
                }
                let went = a.go.is_some();
                let file = match a.go {
                    Some(p) => Some(Box::new(content::load(&p))),
                    None => {
                        let path = selection::selected(HWND(a.explorer as *mut _));
                        path.filter(|p| a.shown.as_ref() != Some(p)).map(|p| Box::new(content::load(&p)))
                    }
                };
                answer.send(AppEvent::Preview(News { session: a.session, file, went }));
            }
        });
        if let Err(e) = spawned {
            log::debug(&format!("preview thread failed: {e}"));
        }
        let keys = Keys::start(tx.hwnd()).inspect_err(|e| log::debug(e)).ok();
        Preview { tx, timer, ask, _keys: keys, explorer: None, session: 0, waiting: false, window: None, text: TextCache::default(), pace, motion_enabled:crate::window::motion::enabled(), trail: Vec::new(), navigating: false }
    }

    pub(crate) fn sync_visual_theme(&mut self,dev:&RenderDevice,theme:&Theme,pace:f32){
        let motion=crate::window::motion::enabled();
        let settle=self.pace!=pace || (self.motion_enabled&&!motion);
        self.pace=pace;
        self.motion_enabled=motion;
        if let Some(w)=&mut self.window{
            if let Err(e)=w.sync_visual_theme(dev,&self.text,theme,pace,settle){
                log::debug(&format!("preview visual theme failed: {e}"));
            }
        }
    }

    pub fn on_signal(&mut self, s: Signal, lp: LPARAM, dev: &RenderDevice, theme: &Theme) {
        // Header taps are addressed to a unique file presentation. A queued
        // Open/Close cannot act on a newer file even when its HWND is reused.
        if !s.current(lp.0, self.window.as_ref().map(PreviewWindow::target_ids)) {
            return;
        }
        match s {
            Signal::Browse => self.browse(lp.0),
            Signal::RedrawHeader => {
                if let Some(w) = &mut self.window { w.redraw_header(dev, &self.text, theme); }
            }
            Signal::Toggle if self.explorer.is_some() => self.close(),
            Signal::Toggle => self.open(),
            Signal::Close => self.close(),
            Signal::Open => {
                let path = self.window.as_ref().map(|w| w.file().path.clone());
                self.close();
                if let Some(p) = path {
                    crate::platform::shell::launch(&p);
                }
            }
            Signal::Wheel => {
                if let Some(w) = &mut self.window {
                    w.scroll(lp.0 as i32, dev, &self.text, theme);
                }
            }
        }
    }

    fn browse(&mut self, ticket: isize) {
        if self.navigating { return; }
        let (Some(w),Some(explorer))=(&self.window,self.explorer) else {return};
        let Some(offset)=window::browse_offset(w.target_ids().1,ticket) else {return};
        let target=if offset==0 {self.trail.pop()} else {
            if self.trail.len()>=32 {return;}
            let p=w.folder_path(offset-1);
            if p.is_some() {self.trail.push(w.file().path.clone());}
            p
        };
        let Some(go)=target else {return};
        self.session=self.session.wrapping_add(1);
        w.working(true);
        self.navigating=true; self.waiting=true;
        if self.ask.send(Ask {session:self.session,explorer,shown:None,go:Some(go)}).is_err(){self.close();}
    }

    fn open(&mut self) {
        let explorer = unsafe { GetForegroundWindow() };
        if !keys::shows_files(explorer) {
            return;
        }
        self.explorer = Some(explorer.0 as isize);
        self.session += 1;
        self.look();
        unsafe {
            SetTimer(Some(self.tx.hwnd()), self.timer, FOLLOW_MS, None);
        }
    }

    fn look(&mut self) {
        let Some(explorer) = self.explorer else { return };
        self.waiting = true;
        let shown = self.trail.first().cloned().or_else(|| self.window.as_ref().map(|w| w.file().path.clone()));
        if self.ask.send(Ask { session: self.session, explorer, shown, go:None }).is_err() {
            self.close();
        }
    }

    fn close(&mut self) {
        keys::set_open(false);
        self.window = None;
        self.trail.clear();
        self.navigating=false;
        self.explorer = None;
        self.waiting = false;
        self.session += 1;
        unsafe {
            let _ = KillTimer(Some(self.tx.hwnd()), self.timer);
        }
    }

    /// Follows the selection; another window in front ends the preview.
    pub fn on_timer(&mut self) {
        if self.explorer != Some(unsafe { GetForegroundWindow() }.0 as isize) {
            self.close();
        } else if !self.waiting {
            self.look();
        }
    }

    pub fn on_news(&mut self, n: News, dev: &RenderDevice, theme: &Theme) {
        if n.session != self.session || self.explorer.is_none() {
            return;
        }
        self.waiting = false;
        self.navigating=false;
        if let Some(w) = &self.window { w.working(false); }
        if !n.went && n.file.is_some() { self.trail.clear(); }
        let Some(file) = n.file else {
            // Space with nothing selected.
            if self.window.is_none() {
                self.close();
            }
            return;
        };
        let explorer = HWND(self.explorer.unwrap_or_default() as *mut _);
        let shown = match &mut self.window {
            Some(w) => w.show(*file, !self.trail.is_empty(), explorer, dev, &self.text, theme),
            None => PreviewWindow::open(*file, explorer, self.tx.hwnd(), dev, &self.text, theme,self.pace).map(|w| self.window = Some(w)),
        };
        match shown {
            Ok(()) => keys::set_open(true),
            Err(e) => {
                log::debug(&format!("preview failed: {e}"));
                self.close();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_header_click_cannot_act_on_replacement_content_or_a_new_window() {
        let a = (41, 77);
        let b = (41, 78); // same HWND, new file
        let reopened = (42, 79);
        for s in [Signal::Open, Signal::Close] {
            assert!(s.current(a.1, Some(a)));
            assert!(!s.current(a.1, Some(b)));
            assert!(!s.current(a.1, Some(reopened)));
            assert!(!s.current(a.1, None));
        }
        assert!(Signal::Close.current(0, Some(b)));
        assert!(!Signal::Open.current(0, Some(b)));
        assert!(Signal::RedrawHeader.current(a.0, Some(b))); // draw the current header
        assert!(!Signal::RedrawHeader.current(a.0, Some(reopened)));
    }

    #[test]
    fn signals_come_back_from_their_numbers() {
        for s in [Signal::Toggle, Signal::Close, Signal::Open, Signal::Wheel, Signal::RedrawHeader, Signal::Browse] {
            assert_eq!(Signal::from_id(s as usize), Some(s));
        }
        assert_eq!(Signal::from_id(0), None);
    }
}
