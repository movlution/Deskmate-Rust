//! What the Start menu lists: the installed apps from the Search tab's
//! worker, their icons, and the apps opened from it (`data\\start.json`).

use super::*;

/// What the Start menu keeps between openings: the apps with their icons,
/// and what was opened from it.
#[derive(Default)]
pub struct Catalog {
    /// Every app, A to Z, each once, and the letter each is listed under.
    pub(super) apps: Vec<AppItem>,
    pub(super) letters: Vec<char>,
    /// The list came at least once.
    pub(super) loaded: bool,
    /// Asked for it, not answered yet.
    pub(super) asking: bool,
    pub(super) recent: Recent,
    pub(super) icons: HashMap<String, ID2D1Bitmap1>,
    pub(super) icons_asked: HashSet<String>,
    /// The size icons are fetched at (px).
    pub(super) icon_px: i32,
    pub(super) shell: Option<Shell>,
    pub(super) files: Option<Files>,
}

impl Catalog {
    pub(crate) fn loading(&self) -> bool { self.asking && !self.loaded }

    /// Starts reading the apps before the menu first opens.
    pub fn prefetch(&mut self, tx: &EventSender) {
        if !self.loaded && !self.asking {
            self.ask_apps(tx);
        }
    }

    fn ask_apps(&mut self, tx: &EventSender) {
        self.shell.get_or_insert_with(|| Shell::start(tx.clone(), AppEvent::Start)).apps();
        self.asking = true;
    }

    /// The menu opens on a screen at `scale`. The apps are read again
    /// (some may have come or gone); the old list serves meanwhile.
    pub fn on_open(&mut self, tx: &EventSender, scale: f32) {
        self.ask_apps(tx);
        self.files.get_or_insert_with(|| Files::start(tx.clone(), AppEvent::Start));
        if !self.recent.is_loaded() {
            self.recent = Recent::load(data_dir().join("start.json"));
        }
        let px = native_icon_px(ICON, scale);
        if px != self.icon_px {
            self.icon_px = px;
            self.icons.clear();
            self.icons_asked.clear();
        }
    }

    /// The menu closed: its threads end once done, and of the icons, those
    /// it shows first stay.
    pub fn on_close(&mut self) {
        (self.shell, self.files, self.asking) = (None, None, false);
        let first = self.shown_first();
        self.icons.retain(|of, _| first.contains(of));
        // Asked for and not come: asked again next time.
        self.icons_asked.retain(|of| self.icons.contains_key(of));
    }

    /// The icons of what shows first when the menu opens.
    pub(super) fn shown_first(&self) -> HashSet<String> {
        self.recent_apps().into_iter().chain(self.apps.iter().take(KEEP_ICONS).map(app_found)).filter_map(|f| icon_source(&f.target)).collect()
    }

    /// Apps and icons; whether the menu shows anything new.
    pub fn on_news(&mut self, dev: &RenderDevice, news: News) -> bool {
        match news {
            News::Apps(list) => self.set_apps(list),
            News::Icon { of, size, pixels } => match upload_pbgra(dev, size.0, size.1, &pixels) {
                Ok(bmp) => {
                    self.icons.insert(of, bmp);
                    true
                }
                Err(e) => {
                    log::debug(&format!("start menu icon failed: {e}"));
                    false
                }
            },
            // For the open menu.
            News::Files { .. } | News::Paste { .. } | News::PathChecked { .. } => false,
        }
    }

    /// Whether the list is another now (it is read again at each opening).
    pub(super) fn set_apps(&mut self, list: Vec<AppItem>) -> bool {
        let list = sorted(list);
        let changed = !self.loaded || list != self.apps;
        if changed {
            self.letters = list.iter().map(|a| letter_of(&a.name)).collect();
            self.apps = list;
        }
        (self.loaded, self.asking) = (true, false);
        changed
    }

    /// The recent apps still there, the last opened first.
    pub(super) fn recent_apps(&self) -> Vec<Found> {
        let there = |id: &str| !self.loaded || self.apps.iter().any(|a| a.id == id);
        self.recent.list().iter().filter(|f| matches!(&f.target, Target::App(id) if there(id))).take(RECENT).cloned().collect()
    }

    /// Recent starts empty again.
    pub fn clear_recent(&mut self) {
        self.recent.clear();
    }

    /// Something was opened from the menu: an app comes first in Recent.
    pub fn opened(&mut self, f: &Found) {
        if matches!(f.target, Target::App(_)) {
            self.recent.add(&Found { detail: "App".into(), ..f.clone() });
        }
    }

    /// The icon for `t`, asked for when it isn't there yet.
    pub(super) fn icon(&mut self, t: &Target) -> Option<ID2D1Bitmap1> {
        let of = icon_source(t)?;
        if let Some(b) = self.icons.get(&of) {
            return Some(b.clone());
        }
        if self.icons.len() > MOST_ICONS {
            self.icons.clear();
            self.icons_asked.clear();
        }
        if let Some(shell) = &self.shell
            && self.icons_asked.insert(of.clone())
        {
            shell.icon(&of, self.icon_px);
        }
        None
    }
}
