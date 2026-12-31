//! The apps Windows knows and icons for results, read on a thread of their
//! own; and showing a file in its folder.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
    mpsc::{Receiver, Sender, channel},
};

use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::core::Result;

use super::{AppItem, News};
use crate::events::{AppEvent, EventSender};
use crate::log;
use crate::platform::shell::{icons::icon_pixels, visit_apps_folder};

type Generation = (Arc<AtomicU64>, u64);

fn current(generation: &Option<Generation>) -> bool {
    generation.as_ref().is_none_or(|(live, asked)| live.load(Ordering::Acquire) == *asked)
}

enum Ask {
    Apps,
    Icon { of: String, px: i32, reply_on_missing: bool, generation: Option<Generation> },
}

/// Answers with `News::Apps` and `News::Icon`, as `wrap` makes them an
/// event (the Search tab and the dock's Start menu each have their own).
pub struct Shell(Sender<Ask>);

impl Shell {
    pub fn start(tx: EventSender, wrap: fn(News) -> AppEvent) -> Shell {
        let (ask, asked) = channel();
        let spawned = std::thread::Builder::new().name("search-shell".into()).spawn(move || run(&asked, &tx, wrap));
        if let Err(e) = spawned {
            log::debug(&format!("app search thread failed: {e}"));
        }
        Shell(ask)
    }

    pub fn apps(&self) {
        let _ = self.0.send(Ask::Apps);
    }

    pub fn icon(&self, of: &str, px: i32) {
        let _ = self.0.send(Ask::Icon { of: of.into(), px, reply_on_missing: false, generation: None });
    }

    /// Reports every queued request so callers can bound outstanding work.
    pub fn icon_with_completion(&self, of: &str, px: i32) -> bool {
        self.0.send(Ask::Icon { of: of.into(), px, reply_on_missing: true, generation: None }).is_ok()
    }

    pub fn search_icon(&self, of: &str, px: i32, generation: Arc<AtomicU64>, asked: u64) -> bool {
        self.0.send(Ask::Icon { of: of.into(), px, reply_on_missing: true, generation: Some((generation, asked)) }).is_ok()
    }
}

fn run(asked: &Receiver<Ask>, tx: &EventSender, wrap: fn(News) -> AppEvent) {
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    while let Ok(ask) = asked.recv() {
        match ask {
            Ask::Apps => match apps() {
                Ok(list) => tx.send(wrap(News::Apps(list))),
                Err(e) => log::debug(&format!("listing apps failed: {e}")),
            },
            // Without an icon the row keeps its plain glyph.
            Ask::Icon { of, px, reply_on_missing, generation } => {
                let reply = current(&generation).then(|| icon_pixels(&of, px).ok()).flatten();
                if let Some((w, h, pixels)) = reply.filter(|_| current(&generation)) {
                    tx.send(wrap(News::Icon { of, size: (w, h), pixels }));
                } else if reply_on_missing {
                    tx.send(wrap(News::Icon { of, size: (0, 0), pixels: Vec::new() }));
                }
            }
        }
    }
    if com {
        unsafe { windows::Win32::System::Com::CoUninitialize() };
    }
}

fn apps() -> Result<Vec<AppItem>> {
    let mut out = Vec::new();
    visit_apps_folder(|name, id| out.push(AppItem { name, id }))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obsolete_shell_icon_requests_are_skipped_before_lookup() {
        let generation = Arc::new(AtomicU64::new(3));
        let queued = Some((Arc::clone(&generation), 3));
        assert!(current(&queued));
        generation.store(4, Ordering::Release);
        assert!(!current(&queued));
        assert!(current(&None)); // Start/Task Manager still work unchanged
    }

    #[test]
    #[ignore = "requires the installed Start entries"]
    fn installed_productivity_apps_are_searchable() {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap(); }
        let list = apps().unwrap();
        for term in ["notes", "todo"] {
            let expected = format!("deskmate {term}");
            let found = super::super::rank(&list, &[], term);
            assert!(found.iter().any(|item| item.name.eq_ignore_ascii_case(&expected) && matches!(item.target, super::super::Target::App(_))), "{term}");
        }
    }

    /// Live check (run with --ignored): Windows lists its apps. Counts only.
    #[test]
    #[ignore]
    fn apps_are_listed_on_this_pc() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let t = std::time::Instant::now();
        let list = apps().expect("apps");
        println!("{} apps in {} ms", list.len(), t.elapsed().as_millis());
        assert!(list.len() > 10);
    }
}
