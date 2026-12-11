//! The Notifications tab: what Windows' notification centre holds, grouped
//! by app. Click opens the app, × dismisses (in Windows too).

use std::collections::{HashMap, HashSet};

use super::windows_settings::{self, Allowed};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::SystemInformation::GetTickCount64;

use super::listener::{Listener, has_package_identity};
use super::store::{NotifItem, NotifStore, is_muted, muted_with};
use crate::clipboard::panel::relative_time;
use crate::config::Rgba;
use crate::events::AppEvent;
use crate::i18n::{tr, trf};
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId};
use crate::popups::PopupKind;
use crate::render::image::upload_pbgra;
use crate::search::{News, shell::Shell};
use crate::platform::shell::valid_app_id;
use crate::setup::identity::{self, Outcome};
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

const HEAD_H: f32 = 24.0;
const GROUP_H: f32 = 24.0;
const APP_ICON_DIP: f32 = 16.0;
const APP_ICON_PX: i32 = 32;
const ITEM_H: f32 = 54.0;
const GAP: f32 = 6.0;
const WHEEL_STEP: f32 = 48.0;
const CLEAR_CONFIRM_MS: u64 = 3000;
const DANGER: Rgba = Rgba(0xFF, 0x45, 0x3A, 0xFF);
const GLYPH_BELL: char = '\u{EA8F}';
const GLYPH_CLOSE: char = '\u{E711}';
const GLYPH_MUTE: char = '\u{E7ED}';

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NotifAction {
    Open(u32),
    Dismiss(u32),
    DismissAll,
    /// Never pop up this item's app again.
    Mute(u32),
    /// Get the identity Windows asks for.
    SetUp,
}

/// Where the panel stands with Windows.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Access {
    /// The exe has no package identity yet.
    NoIdentity,
    /// It is getting one.
    SettingUp,
    Waiting,
    Denied,
    Allowed,
}

/// Items that should pop up: new since the last list, not muted, and only
/// after the first list (what was already there at start isn't news).
/// `banner`: whether Windows lets the item's app show banners.
pub fn new_popups<'a>(known: &HashSet<u32>, items: &'a [NotifItem], muted: &[String], primed: bool, banner: &dyn Fn(&NotifItem) -> bool) -> Vec<&'a NotifItem> {
    if !primed {
        return Vec::new();
    }
    items.iter().filter(|i| !known.contains(&i.id) && !is_muted(&i.app, muted) && banner(i)).collect()
}

/// Total height of the grouped list.
pub fn list_height(groups: &[(String, Vec<&NotifItem>)]) -> f32 {
    groups.iter().map(|(_, v)| GROUP_H + v.len() as f32 * (ITEM_H + GAP)).sum()
}

fn icon_source(aumid: &str) -> Option<String> {
    if !valid_app_id(aumid) || aumid.contains(':') || aumid.split('\\').any(|part| matches!(part, "" | "." | "..")) {
        return None;
    }
    let id = aumid.to_ascii_lowercase();
    Some(format!("shell:AppsFolder\\{id}"))
}

pub struct NotifPanel {
    store: NotifStore,
    access: Access,
    listener: Option<Listener>,
    shell: Option<Shell>,
    requested_icons: HashSet<String>,
    app_icons: HashMap<String, ID2D1Bitmap1>,
    primed: bool,
    scroll: f32,
    clear_armed: Option<u64>,
    popups: Vec<PopupKind>,
}

impl NotifPanel {
    pub fn new(ctx_tx: &crate::events::EventSender) -> Self {
        let identity = has_package_identity();
        NotifPanel {
            store: NotifStore::default(),
            access: if identity { Access::Waiting } else { Access::NoIdentity },
            listener: identity.then(|| Listener::start(ctx_tx.clone())),
            shell: None,
            requested_icons: HashSet::new(),
            app_icons: HashMap::new(),
            primed: false,
            scroll: 0.0,
            clear_armed: None,
            popups: Vec::new(),
        }
    }

    fn take_list(&mut self, items: &[NotifItem], ctx: &Ctx) {
        // What was turned off in Windows stays off here too.
        let mut looked: HashMap<String, Allowed> = HashMap::new();
        let mut allowed = |i: &NotifItem| *looked.entry(i.aumid.clone()).or_insert_with(|| windows_settings::for_app(&i.aumid));
        let kept: Vec<NotifItem> = items.iter().filter(|i| allowed(i) != Allowed::Nothing).cloned().collect();
        let banners: HashSet<u32> = kept.iter().filter(|i| allowed(i) == Allowed::Banner).map(|i| i.id).collect();
        let items = &kept[..];
        let known: HashSet<u32> = self.store.items.iter().map(|i| i.id).collect();
        let fresh = new_popups(&known, items, &ctx.cfg.notifications.muted_apps, self.primed, &|i| banners.contains(&i.id));
        if ctx.cfg.popups.notifications {
            self.popups.extend(fresh.iter().map(|i| PopupKind::Notification { id: i.id, aumid: i.aumid.clone(), app: i.app.clone(), title: i.title.clone() }));
        }
        let ids: HashSet<u32> = items.iter().map(|i| i.id).collect();
        self.store.sync(&ids);
        for i in items {
            self.store.upsert(i.clone());
        }
        self.primed = true;
        let current: HashSet<_> = self.store.items.iter().filter_map(|i| icon_source(&i.aumid)).collect();
        self.app_icons.retain(|source, _| current.contains(source));
        self.requested_icons.retain(|source| current.contains(source));
        self.want_icons();
    }

    fn want_icons(&mut self) {
        let Some(shell) = &self.shell else { return };
        for source in self.store.items.iter().filter_map(|i| icon_source(&i.aumid)) {
            if !self.app_icons.contains_key(&source) && !self.requested_icons.contains(&source) {
                shell.icon(&source, APP_ICON_PX);
                self.requested_icons.insert(source);
            }
        }
    }

    fn draw_message(&self, p: &mut Painter, r: RectF, title: &str, sub: &str) {
        let theme = p.theme.clone();
        let mid = r.y + r.h / 2.0;
        p.icon(GLYPH_BELL, RectF { y: mid - 46.0, h: 30.0, ..r }, 22.0, theme.subtext);
        let t = TextStyle { size: 14.0, weight: 700, color: theme.text, align: Align::Center, ..TextStyle::default() };
        p.text(title, RectF { y: mid - 10.0, h: 20.0, ..r }, &t);
        let s = TextStyle { size: 12.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
        p.text(sub, RectF { y: mid + 12.0, h: 18.0, ..r }, &s);
    }

    fn draw_head(&self, p: &mut Painter, r: RectF, count: usize, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let count_label = trf("Total: {}", &[&count]);
        let count_style = TextStyle { size: 12.0, weight: 600, color: theme.text, ..TextStyle::default() };
        p.text(&count_label, RectF { w: r.w / 2.0, ..r }, &count_style);
        let armed = self.clear_armed.is_some_and(|t| tick_ms().saturating_sub(t) <= CLEAR_CONFIRM_MS);
        let normal = tr("Clear all");
        let confirm = tr("Clear all?");
        let (label, fg, bg) = if armed {
            (confirm, DANGER, Rgba(DANGER.0, DANGER.1, DANGER.2, 0x33))
        } else {
            (normal, theme.text, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x14))
        };
        let st = TextStyle { size: 11.5, weight: 600, color: fg, align: Align::Center, ..TextStyle::default() };
        let label_w = p.text_width(normal, &st).max(p.text_width(confirm, &st));
        let w = (label_w.ceil() + 22.0).max(84.0).min((r.w / 2.0 - 8.0).max(0.0));
        let b = RectF { x: r.x + r.w - w, w, ..r };
        p.round_rect(b, r.h / 2.0, bg);
        p.text(label, b, &st);
        hits.push(HitRegion { rect: b, action: Action::Notif(NotifAction::DismissAll), drag: false });
    }

    fn draw_item(&self, p: &mut Painter, r: RectF, it: &NotifItem, now: i64, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        p.round_rect(r, 12.0, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x12));
        hits.push(HitRegion { rect: r, action: Action::Notif(NotifAction::Open(it.id)), drag: false });
        let x = r.x + 12.0;
        let w = r.w - 12.0 - 94.0;
        let title = TextStyle { size: 12.5, weight: 700, color: theme.text, ..TextStyle::default() };
        p.text(&it.title, RectF { x, y: r.y + 8.0, w, h: 18.0 }, &title);
        let body = TextStyle { size: 12.0, color: theme.subtext, ..TextStyle::default() };
        let line = it.body.lines().next().unwrap_or("");
        p.text(line, RectF { x, y: r.y + 28.0, w: r.w - 24.0, h: 18.0 }, &body);
        let age = TextStyle { size: 11.0, color: theme.subtext, align: Align::Right, ..TextStyle::default() };
        p.text(&relative_time(now, it.at_ms), RectF { x: r.x + r.w - 94.0, y: r.y + 8.0, w: 30.0, h: 18.0 }, &age);
        let mute = RectF { x: r.x + r.w - 58.0, y: r.y + 4.0, w: 26.0, h: 26.0 };
        p.icon(GLYPH_MUTE, mute, 11.0, theme.subtext);
        hits.push(HitRegion { rect: mute, action: Action::Notif(NotifAction::Mute(it.id)), drag: false });
        let close = RectF { x: r.x + r.w - 30.0, y: r.y + 4.0, w: 26.0, h: 26.0 };
        p.icon(GLYPH_CLOSE, close, 10.0, theme.subtext);
        hits.push(HitRegion { rect: close, action: Action::Notif(NotifAction::Dismiss(it.id)), drag: false });
    }
}

impl Panel for NotifPanel {
    fn id(&self) -> PanelId {
        PanelId::Notifications
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        self.shell.get_or_insert_with(|| Shell::start(ctx.tx.clone(), AppEvent::NotificationIcon));
        self.want_icons();
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.clear_armed = None;
        self.shell = None;
        self.requested_icons.clear();
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        match self.access {
            Access::NoIdentity => {
                self.draw_message(p, RectF { h: area.h - 40.0, ..area }, tr("Notifications need your permission"), tr("Windows asks once; PixelPerch then restarts"));
                let accent = p.theme.accent;
                let ink = Rgba(0x10, 0x10, 0x12, 0xFF);
                let st = TextStyle { size: 12.5, weight: 700, color: ink, align: Align::Center, ..TextStyle::default() };
                let label = tr("Set up");
                let bw = (p.text_width(label, &st).ceil() + 28.0).max(92.0);
                let b = RectF { x: area.x + (area.w - bw) / 2.0, y: area.y + area.h / 2.0 + 24.0, w: bw, h: 30.0 };
                p.round_rect(b, 15.0, accent);
                p.text(label, b, &st);
                hits.push(HitRegion { rect: b, action: Action::Notif(NotifAction::SetUp), drag: false });
                return;
            }
            Access::SettingUp => {
                return self.draw_message(p, area, tr("Setting up"), tr("Say Yes when Windows asks"));
            }
            Access::Denied => {
                return self.draw_message(p, area, tr("Notification access is off"), tr("Allow it in Windows Settings › Privacy & security › Notifications"));
            }
            Access::Waiting | Access::Allowed => {}
        }
        let groups = self.store.grouped();
        if groups.is_empty() {
            return self.draw_message(p, area, tr("You're all caught up"), tr("New notifications from your apps show up here"));
        }
        self.draw_head(p, RectF { h: HEAD_H, ..area }, self.store.items.len(), hits);
        let list = RectF { y: area.y + HEAD_H + 4.0, h: area.h - HEAD_H - 4.0, ..area };
        self.scroll = self.scroll.clamp(0.0, (list_height(&groups) - list.h).max(0.0));
        let now = now_unix_ms();
        let theme = p.theme.clone();
        let row_hits = hits.len();
        p.push_clip(list);
        let mut y = list.y - self.scroll;
        for (app, items) in &groups {
            let st = TextStyle { size: 11.5, weight: 600, color: theme.subtext, ..TextStyle::default() };
            let icon = RectF { x: list.x + 4.0, y: y + (GROUP_H - APP_ICON_DIP) / 2.0, w: APP_ICON_DIP, h: APP_ICON_DIP };
            let source = icon_source(&items[0].aumid);
            if let Some(bitmap) = source.as_ref().and_then(|key| self.app_icons.get(key)) {
                p.scaled_image(bitmap, icon);
            } else {
                p.icon(GLYPH_BELL, icon, 12.0, theme.subtext);
            }
            let name_x = 4.0 + APP_ICON_DIP + 8.0;
            p.text(app, RectF { x: list.x + name_x, y, w: list.w - name_x - 4.0, h: GROUP_H }, &st);
            y += GROUP_H;
            for it in items {
                let r = RectF { x: list.x, y, w: list.w, h: ITEM_H };
                if r.y + r.h >= list.y && r.y <= list.y + list.h {
                    self.draw_item(p, r, it, now, hits);
                }
                y += ITEM_H + GAP;
            }
        }
        p.pop_clip();
        for hit in &mut hits[row_hits..] {
            let bottom = (hit.rect.y + hit.rect.h).min(list.y + list.h);
            hit.rect.y = hit.rect.y.max(list.y);
            hit.rect.h = (bottom - hit.rect.y).max(0.0);
        }
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Notif(a) = a else { return false };
        match *a {
            NotifAction::Open(id) => {
                let aumid = self.store.items.iter().find(|i| i.id == id).map(|i| i.aumid.clone()).unwrap_or_default();
                super::activate::open(id, aumid);
                ctx.tx.send(AppEvent::CloseIsland);
                return false;
            }
            NotifAction::Dismiss(id) => {
                self.store.remove(id);
                if let Some(l) = &self.listener {
                    l.dismiss(id);
                }
            }
            NotifAction::Mute(id) => {
                let Some(app) = self.store.items.iter().find(|i| i.id == id).map(|i| i.app.clone()) else { return false };
                let list = muted_with(&ctx.cfg.notifications.muted_apps, &app);
                if let Err(e) = crate::settings::edit::save_key("notifications", "muted_apps", &crate::settings::edit::toml_array(&list)) {
                    crate::log::debug(&format!("mute failed: {e}"));
                }
            }
            NotifAction::SetUp => {
                self.access = Access::SettingUp;
                let tx = ctx.tx.clone();
                crate::net::spawn("identity", move || {
                    let exe = std::env::current_exe().unwrap_or_default();
                    tx.send(AppEvent::Identity(identity::register(exe.parent().unwrap_or(&exe), true)));
                });
            }
            NotifAction::DismissAll => {
                let armed = self.clear_armed.is_some_and(|t| tick_ms().saturating_sub(t) <= CLEAR_CONFIRM_MS);
                if !armed {
                    self.clear_armed = Some(tick_ms());
                    return true;
                }
                self.clear_armed = None;
                self.store.clear();
                if let Some(l) = &self.listener {
                    l.dismiss_all();
                }
            }
        }
        true
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::NotificationAccess(ok) => {
                self.access = if *ok { Access::Allowed } else { Access::Denied };
                true
            }
            AppEvent::Identity(how) if *how != Outcome::Done => {
                self.access = Access::NoIdentity;
                true
            }
            AppEvent::Notifications(items) if ctx.cfg.notifications.enabled => {
                self.access = Access::Allowed;
                self.take_list(items, ctx);
                true
            }
            AppEvent::NotificationIcon(News::Icon { of, size, pixels }) if self.requested_icons.contains(of) => {
                let Ok(bitmap) = upload_pbgra(ctx.dev, size.0, size.1, pixels) else { return false };
                self.app_icons.insert(of.clone(), bitmap);
                true
            }
            AppEvent::DismissNotif(Some(id)) => {
                self.store.remove(*id);
                if let Some(l) = &self.listener {
                    l.dismiss(*id);
                }
                true
            }
            AppEvent::DismissNotif(None) => {
                self.clear_armed = None;
                self.store.clear();
                if let Some(l) = &self.listener {
                    l.dismiss_all();
                }
                true
            }
            _ => false,
        }
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        self.scroll -= delta as f32 / 120.0 * WHEEL_STEP;
        true
    }

    fn on_visibility(&mut self, visible: bool) {
        if let Some(l) = &self.listener {
            l.set_active(visible);
        }
    }

    fn take_popups(&mut self) -> Vec<PopupKind> {
        std::mem::take(&mut self.popups)
    }
}

fn now_unix_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn tick_ms() -> u64 {
    unsafe { GetTickCount64() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(id: u32, app: &str) -> NotifItem {
        NotifItem { id, aumid: String::new(), app: app.into(), title: "t".into(), body: String::new(), at_ms: id as i64 }
    }

    #[test]
    fn nothing_pops_up_for_the_first_list() {
        let items = [n(1, "Mail")];
        assert!(new_popups(&HashSet::new(), &items, &[], false, &|_| true).is_empty());
    }

    #[test]
    fn only_new_unmuted_items_pop_up() {
        let items = [n(1, "Mail"), n(2, "Mail"), n(3, "Spam")];
        let got = new_popups(&HashSet::from([1]), &items, &["spam".to_string()], true, &|_| true);
        assert_eq!(got.iter().map(|i| i.id).collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn apps_without_banners_in_windows_do_not_pop_up() {
        let items = [n(1, "Mail"), n(2, "Chat")];
        let got = new_popups(&HashSet::new(), &items, &[], true, &|i: &NotifItem| i.app != "Chat");
        assert_eq!(got.iter().map(|i| i.id).collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn notification_icon_is_scoped_to_apps_folder() {
        assert_eq!(icon_source("Microsoft.Windows.Explorer").as_deref(), Some(r"shell:AppsFolder\microsoft.windows.explorer"));
        for id in ["", r"C:\x.exe", r"..\file", r"\\server\file", "https://example.com"] {
            assert_eq!(icon_source(id), None);
        }
    }

    #[test]
    fn list_height_counts_headers_and_rows() {
        let (a, b) = (n(1, "A"), n(2, "A"));
        let g = vec![("A".to_string(), vec![&a, &b])];
        assert_eq!(list_height(&g), GROUP_H + 2.0 * (ITEM_H + GAP));
    }

    #[test]
    #[ignore = "queries an installed Windows app"]
    fn live_notification_icon_comes_from_windows_shell() {
        let (tx, rx) = crate::events::EventSender::new(Default::default());
        let shell = Shell::start(tx, AppEvent::NotificationIcon);
        let source = icon_source("Microsoft.Windows.Explorer").unwrap();
        shell.icon(&source, APP_ICON_PX);
        let event = rx.recv_timeout(std::time::Duration::from_secs(8)).expect("Explorer icon from AppsFolder");
        let AppEvent::NotificationIcon(News::Icon { of, size, pixels }) = event else { panic!("unexpected event") };
        assert_eq!(of, source);
        assert_eq!(size, (32, 32));
        assert_eq!(pixels.len(), 32 * 32 * 4);
        assert!(pixels.chunks_exact(4).any(|px| px[3] != 0));
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_notifications() {
        let (tx, _rx) = crate::events::EventSender::new(Default::default());
        let mut panel = NotifPanel::new(&tx);
        panel.access = Access::Allowed;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        let item = |id, app: &str, title: &str, body: &str| NotifItem { title: title.into(), body: body.into(), at_ms: now - id as i64 * 240_000, ..n(id, app) };
        panel.store.items = vec![
            NotifItem { aumid: "sample.mail".into(), ..item(1, "Mail", "Your tickets for Saturday", "Two seats, row F. Doors open at 19:30.") },
            NotifItem { aumid: "sample.mail".into(), ..item(2, "Mail", "Book club", "Shall we take the one about the lighthouse next?") },
            item(3, "Calendar", "Dentist", "Tomorrow at 10:15"),
        ];
        crate::ui::painter::shot::tab(PanelId::Notifications, |p, area, hits| {
            let mail = crate::ui::painter::shot::app_icon(p, 32, '\u{E715}', Rgba(0x2A, 0x70, 0xCC, 0xFF));
            panel.app_icons.insert(icon_source("sample.mail").unwrap(), mail);
            panel.draw(p, area, hits);
        });
    }
}
