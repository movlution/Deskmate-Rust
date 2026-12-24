//! The Notifications tab: what Windows' notification centre holds, grouped
//! by app. Click opens the app, × dismisses (in Windows too).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use super::windows_settings::{self, Allowed};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::SystemInformation::GetTickCount64;

use super::dismiss::{Feedback, Outcome as DismissOutcome};
use super::listener::{Listener, has_package_identity};
use super::store::{NotifItem, NotifKey, NotifStore, group_items, is_muted, muted_with};
use crate::clipboard::panel::relative_time;
use crate::config::Rgba;
use crate::events::AppEvent;
use crate::i18n::{tr, trf};
use crate::layout::RectF;
use crate::ui::tabs::arcade_notch as ace;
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
static NEXT_DISMISS: AtomicU64 = AtomicU64::new(1);
const DANGER: Rgba = Rgba(0xFF, 0x45, 0x3A, 0xFF);
const GLYPH_BELL: char = '\u{EA8F}';
const GLYPH_CLOSE: char = '\u{E711}';
const GLYPH_MUTE: char = '\u{E7ED}';

/// An earned mark is strictly a confirmed full removal (or a persisted mute).
/// Partial removal retains the explicit error/remaining state, not a trophy.
fn complete_result(result: Option<DismissOutcome>) -> bool {
    matches!(result, Some(DismissOutcome::Removed(n)) if n > 0)
        || result == Some(DismissOutcome::Muted)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NotifAction {
    Open(NotifKey),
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
#[cfg(test)]
fn list_height(groups: &[(String, Vec<&NotifItem>)]) -> f32 {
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
    open: bool,
    requested_icons: HashSet<String>,
    app_icons: HashMap<String, ID2D1Bitmap1>,
    primed: bool,
    scroll: f32,
    clear_armed: Option<u64>,
    feedback: Feedback,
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
            open: false,
            requested_icons: HashSet::new(),
            app_icons: HashMap::new(),
            primed: false,
            scroll: 0.0,
            clear_armed: None,
            feedback: Feedback::default(),
            popups: Vec::new(),
        }
    }

    /// Synthetic render input only: no notification store, worker or shell access.
    #[cfg(test)]
    pub(crate) fn arcade_fixture() -> Self {
        let item = |id: u32, app: &str, title: &str, body: &str| NotifItem {
            id, aumid: format!("fixture.{id}"), app: app.into(), title: title.into(),
            body: body.into(), at_ms: 1_700_000_000_000 - i64::from(id) * 60_000,
        };
        Self {
            store: NotifStore {items: vec![
                item(1, "Team Chat", "Build ready", "The review is ready."),
                item(2, "Studio Mail", "New project update", "Sample message for this preview."),
            ]},
            access: Access::Allowed, listener: None, shell: None, open: true,
            requested_icons: HashSet::new(), app_icons: HashMap::new(), primed: true,
            scroll: 0.0, clear_armed: None, feedback: Feedback::default(), popups: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn arcade_impact_fixture(mode: u8) -> Self {
        let mut panel = Self::arcade_fixture();
        let now = tick_ms();
        let first = panel.store.items[0].clone();
        panel.feedback.begin(42, now, vec![first.clone()]);
        if mode == 1 {
            let remaining = HashSet::from([panel.store.items[1].id]);
            panel.feedback.finish(42, Some(&remaining), now, false);
            panel.store.sync(&remaining);
        } else if mode == 2 {
            panel.feedback.finish(42, None, now, false);
        } else if mode == 3 {
            let rest = panel.store.items.clone();
            panel.feedback.begin(43, now, rest);
            let remaining = HashSet::from([first.id]);
            panel.feedback.finish(43, Some(&remaining), now, false);
            panel.store.sync(&remaining);
        }
        panel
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
        let popup_sources = if ctx.cfg.popups.notifications {
            self.popups.extend(fresh.iter().map(|i| PopupKind::Notification {
                id: i.id,
                at_ms: i.at_ms,
                aumid: i.aumid.clone(),
                app: i.app.clone(),
                title: i.title.clone(),
                body: i.body.clone(),
            }));
            fresh.iter().filter_map(|i| icon_source(&i.aumid)).collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let ids: HashSet<u32> = items.iter().map(|i| i.id).collect();
        self.store.sync(&ids);
        for i in items {
            self.store.upsert(i.clone());
        }
        self.primed = true;
        let current: HashSet<_> = self.store.items.iter().filter_map(|i| icon_source(&i.aumid)).collect();
        self.app_icons.retain(|source, _| current.contains(source));
        self.requested_icons.retain(|source| current.contains(source));
        self.want_icons(popup_sources.into_iter(), ctx);
        if self.open {
            self.want_icons(current.into_iter(), ctx);
        }
    }

    fn want_icons(&mut self, sources: impl IntoIterator<Item = String>, ctx: &Ctx) {
        for source in sources {
            if !self.app_icons.contains_key(&source) && self.requested_icons.insert(source.clone()) {
                let shell = self.shell.get_or_insert_with(|| Shell::start(ctx.tx.clone(), AppEvent::NotificationIcon));
                shell.icon(&source, APP_ICON_PX);
            }
        }
    }

    fn app_icon(&self, aumid: &str) -> Option<&ID2D1Bitmap1> {
        self.app_icons.get(&icon_source(aumid)?)
    }

    fn begin_dismiss(&mut self, id: Option<u32>) {
        if self.feedback.pending.is_some() {
            return;
        }
        let now = tick_ms();
        let items: Vec<_> = self.store.items.iter().filter(|i| id.is_none_or(|id| id == i.id)).cloned().collect();
        if items.is_empty() {
            return;
        }
        let request = NEXT_DISMISS.fetch_add(1, Ordering::Relaxed);
        self.clear_armed = None;
        if self.listener.as_ref().is_some_and(|l| l.dismiss(id, request)) {
            self.feedback.begin(request, now, items);
        } else {
            self.feedback.report(DismissOutcome::Unconfirmed, now);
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
        let (status, bad) = match (self.feedback.pending.is_some(), self.feedback.result()) {
            (true, _) => (Some(tr("Removing notifications…").into()), false),
            (_, Some(DismissOutcome::Removed(n))) => (Some(trf("{} cleared", &[&n])), false),
            (_, Some(DismissOutcome::Partial(n))) => (Some(trf("{} cleared; others remain", &[&n])), true),
            (_, Some(DismissOutcome::Unconfirmed)) => (Some(tr("Removal not confirmed").into()), true),
            (_, Some(DismissOutcome::Muted)) => (Some(tr("App banners muted").into()), false),
            (_, Some(DismissOutcome::MuteFailed)) => (Some(tr("Could not mute app").into()), true),
            _ => (None, false),
        };
        let label = status.map_or(count_label.clone(), |status| format!("{count_label}  ·  {status}"));
        let count_w = if count == 0 { r.w } else { r.w * 0.65 };
        let earned = self.feedback.pending.is_none() && complete_result(self.feedback.result());
        let count_style = TextStyle { color: if bad { DANGER } else { count_style.color }, ..count_style };
        p.text(&label, RectF { w: count_w, ..r }, &count_style);
        if p.notch_arcade() && count_w >= 96.0 {
            let w = p.text_width(&label, &count_style).ceil().min(count_w).max(0.0);
            if earned && count_w - w >= 23.0 {
                // Redundant decorative seal, using spare room only. A longer
                // localized status never loses any of its original text area.
                let seal = RectF { x: r.x + w + 5.0, y: r.y + 3.0, w: 17.0, h: 18.0 };
                ace::stock(p, seal, 4.0, ace::CHERRY, ace::GOLD);
                p.icon(crate::popups::DONE_GLYPH, seal, 10.0, theme.text);
            } else if earned || self.feedback.pending.is_some() || bad {
                p.round_rect(RectF { x: r.x, y: r.y + r.h - 1.5, w, h: 1.0 }, 0.5,
                    if bad { DANGER } else if earned { ace::GOLD } else { ace::EDGE });
            }
        }
        if count == 0 {
            return;
        }
        let armed = self.clear_armed.is_some_and(|t| tick_ms().saturating_sub(t) <= CLEAR_CONFIRM_MS);
        let normal = tr("Clear all");
        let confirm = tr("Clear all?");
        let (label, fg, bg) =
            if armed { (confirm, DANGER, Rgba(DANGER.0, DANGER.1, DANGER.2, 0x33)) } else { (normal, theme.text, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x14)) };
        let st = TextStyle { size: 11.5, weight: 600, color: if p.notch_arcade() && armed { theme.text } else { fg }, align: Align::Center, ..TextStyle::default() };
        let label_w = p.text_width(normal, &st).max(p.text_width(confirm, &st));
        let w = (label_w.ceil() + 22.0).max(84.0).min((r.w / 2.0 - 8.0).max(0.0));
        let b = RectF { x: r.x + r.w - w, w, ..r };
        if p.notch_arcade() {
            ace::stock(p, b, r.h / 2.0, if armed { ace::CHERRY } else { ace::SURFACE }, if armed { DANGER } else { ace::EDGE });
        } else {
            p.round_rect(b, r.h / 2.0, bg);
        }
        p.text(label, b, &st);
        if self.feedback.pending.is_none() {
            hits.push(HitRegion { rect: b, action: Action::Notif(NotifAction::DismissAll), drag: false });
        }
    }

    fn draw_item(&self, p: &mut Painter, r: RectF, it: &NotifItem, now: i64, exit: Option<f32>, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let fade = |c: Rgba| Rgba(c.0, c.1, c.2, (c.3 as f32 * exit.unwrap_or(1.0)).round() as u8);
        let pending = self.feedback.pending.as_ref().is_some_and(|p| p.items.iter().any(|item| item.id == it.id));
        let base = if pending { Rgba(theme.accent.0, theme.accent.1, theme.accent.2, 0x29) } else { Rgba(theme.text.0, theme.text.1, theme.text.2, 0x12) };
        if p.notch_arcade() {
            let ink = fade(if pending { theme.accent_ink() } else { ace::GOLD });
            // A disappearing ghost carries the receipt only if the whole request
            // was verified. Use its existing shrinking/fading phase and clip.
            let earned_exit = exit.is_some() && self.feedback.pending.is_none()
                && complete_result(self.feedback.result());
            ace::stock(p, r, 12.0, fade(if pending { ace::SELECTED } else { ace::SURFACE }),
                fade(if earned_exit { ace::GOLD } else if pending { theme.accent_ink() } else { ace::EDGE }));
            if r.h > 18.0 {
                p.round_rect(RectF { x: r.x + 3.0, y: r.y + 9.0, w: 1.5, h: r.h - 18.0 }, 0.7, ink);
            }
        } else {
            p.round_rect(r, 12.0, fade(base));
        }
        if exit.is_none() {
            hits.push(HitRegion { rect: r, action: Action::Notif(NotifAction::Open(it.key())), drag: false });
        }
        let x = r.x + 12.0;
        let w = r.w - 12.0 - 94.0;
        let title = TextStyle { size: 12.5, weight: 700, color: fade(theme.text), ..TextStyle::default() };
        p.text(&it.title, RectF { x, y: r.y + 8.0, w, h: 18.0 }, &title);
        let body = TextStyle { size: 12.0, color: fade(theme.subtext), ..TextStyle::default() };
        let line = it.body.lines().next().unwrap_or("");
        p.text(line, RectF { x, y: r.y + 28.0, w: r.w - 24.0, h: 18.0 }, &body);
        if exit.is_some() {
            if p.notch_arcade() && self.feedback.pending.is_none() && complete_result(self.feedback.result()) {
                let stamp = RectF { x: r.x + r.w - 29.0, y: r.y + 4.0, w: 23.0, h: 24.0 };
                ace::stock(p, stamp, 5.0, fade(ace::CHERRY), fade(ace::GOLD));
                p.icon(crate::popups::DONE_GLYPH, stamp, 12.0, fade(theme.text));
            }
            return;
        }
        let age = TextStyle { size: 11.0, color: theme.subtext, align: Align::Right, ..TextStyle::default() };
        p.text(&relative_time(now, it.at_ms), RectF { x: r.x + r.w - 94.0, y: r.y + 8.0, w: 30.0, h: 18.0 }, &age);
        let mute = RectF { x: r.x + r.w - 58.0, y: r.y + 4.0, w: 26.0, h: 26.0 };
        p.icon(GLYPH_MUTE, mute, 11.0, theme.subtext);
        hits.push(HitRegion { rect: mute, action: Action::Notif(NotifAction::Mute(it.id)), drag: false });
        let close = RectF { x: r.x + r.w - 30.0, y: r.y + 4.0, w: 26.0, h: 26.0 };
        p.icon(GLYPH_CLOSE, close, 10.0, theme.subtext);
        if self.feedback.pending.is_none() {
            hits.push(HitRegion { rect: close, action: Action::Notif(NotifAction::Dismiss(it.id)), drag: false });
        }
    }
}

impl Panel for NotifPanel {
    fn id(&self) -> PanelId {
        PanelId::Notifications
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        self.open = true;
        let sources: Vec<_> = self.store.items.iter().filter_map(|i| icon_source(&i.aumid)).collect();
        self.want_icons(sources, ctx);
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.clear_armed = None;
        self.open = false;
        self.feedback.stop_motion();
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        match self.access {
            Access::NoIdentity => {
                self.draw_message(p, RectF { h: area.h - 40.0, ..area }, tr("Notifications need your permission"), tr("Windows asks once; Deskmate then restarts"));
                let accent = p.theme.accent;
                let ink = if p.notch_arcade() { crate::config::readable_ink(p.theme.text, accent) } else { Rgba(0x10, 0x10, 0x12, 0xFF) };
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
        let time = tick_ms();
        if !crate::window::motion::enabled() { self.feedback.stop_motion(); }
        self.feedback.settle(time);
        let (ghosts, exit) = self.feedback.ghosts(time);
        let gone: HashSet<_> = ghosts.iter().map(|i| i.id).collect();
        let groups = group_items(self.store.items.iter().chain(ghosts.iter().filter(|g| !self.store.items.iter().any(|i| i.id == g.id))));
        if groups.is_empty() && self.feedback.result().is_none() {
            return self.draw_message(p, area, tr("You're all caught up"), tr("New notifications from your apps show up here"));
        }
        self.draw_head(p, RectF { h: HEAD_H, ..area }, self.store.items.len(), hits);
        let list = RectF { y: area.y + HEAD_H + 4.0, h: area.h - HEAD_H - 4.0, ..area };
        if groups.is_empty() {
            return self.draw_message(p, list, tr("You're all caught up"), tr("New notifications from your apps show up here"));
        }
        let factor = |id| if gone.contains(&id) { exit } else { 1.0 };
        let group_factor = |items: &[&NotifItem]| if items.iter().all(|i| gone.contains(&i.id)) { exit } else { 1.0 };
        let height: f32 = groups.iter().map(|(_, items)| GROUP_H * group_factor(items) + items.iter().map(|it| (ITEM_H + GAP) * factor(it.id)).sum::<f32>()).sum();
        self.scroll = self.scroll.clamp(0.0, (height - list.h).max(0.0));
        let now = now_unix_ms();
        let theme = p.theme.clone();
        let row_hits = hits.len();
        p.push_clip(list);
        let mut y = list.y - self.scroll;
        for (app, items) in &groups {
            let header_h = GROUP_H * group_factor(items);
            p.push_clip(RectF { x: list.x, y, w: list.w, h: header_h });
            let st = TextStyle { size: 11.5, weight: 600, color: if p.notch_arcade() { theme.accent_ink() } else { theme.subtext }, ..TextStyle::default() };
            let icon = RectF { x: list.x + 4.0, y: y + (GROUP_H - APP_ICON_DIP) / 2.0, w: APP_ICON_DIP, h: APP_ICON_DIP };
            if let Some(bitmap) = self.app_icon(&items[0].aumid) {
                p.scaled_image(bitmap, icon);
            } else {
                if p.notch_arcade() { ace::stock(p, icon, 4.0, ace::INDIGO, ace::EDGE); }
                p.icon(GLYPH_BELL, icon, 12.0, if p.notch_arcade() { theme.text } else { theme.subtext });
            }
            let name_x = 4.0 + APP_ICON_DIP + 8.0;
            p.text(app, RectF { x: list.x + name_x, y, w: list.w - name_x - 4.0, h: GROUP_H }, &st);
            p.pop_clip();
            y += header_h;
            for it in items {
                let row_factor = factor(it.id);
                let row_exit = gone.contains(&it.id).then_some(row_factor);
                let r = RectF { x: list.x, y, w: list.w, h: ITEM_H };
                if row_factor > 0.0 && r.y + r.h * row_factor > list.y && r.y < list.y + list.h {
                    p.push_clip(RectF { h: r.h * row_factor, ..r });
                    self.draw_item(p, r, it, now, row_exit, hits);
                    p.pop_clip();
                }
                y += (ITEM_H + GAP) * row_factor;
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
            NotifAction::Open(key) => {
                if let Some(item) = self.store.items.iter().find(|i| i.key() == key).cloned() {
                    ctx.tx.send(AppEvent::CloseIsland);
                    super::activate::open(item, ctx.tx.clone());
                }
                return false;
            }
            NotifAction::Dismiss(id) => self.begin_dismiss(Some(id)),
            NotifAction::Mute(id) => {
                let Some(app) = self.store.items.iter().find(|i| i.id == id).map(|i| i.app.clone()) else { return false };
                let list = muted_with(&ctx.cfg.notifications.muted_apps, &app);
                let result = match crate::settings::edit::save_key("notifications", "muted_apps", &crate::settings::edit::toml_array(&list)) {
                    Ok(_) => DismissOutcome::Muted,
                    Err(e) => {
                        crate::log::debug(&format!("mute failed: {e}"));
                        DismissOutcome::MuteFailed
                    }
                };
                self.feedback.report(result, tick_ms());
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
                self.begin_dismiss(None);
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
            AppEvent::DismissNotif(id) => {
                self.begin_dismiss(*id);
                true
            }
            AppEvent::NotificationDismissed { request, remaining } => {
                let matched = self.feedback.finish_with_pace(*request, remaining.as_ref(), tick_ms(), self.open && crate::window::motion::enabled(), ctx.cfg.taskbar.speed.pace());
                if matched && let Some(ids) = remaining {
                    self.store.sync(ids);
                }
                matched
            }
            _ => false,
        }
    }

    fn tick_ms(&self) -> Option<u32> {
        let now = tick_ms();
        let confirmation = self.clear_armed.filter(|t| now.saturating_sub(*t) <= CLEAR_CONFIRM_MS).map(|t| (t + CLEAR_CONFIRM_MS + 1).saturating_sub(now) as u32);
        [confirmation, self.feedback.next_tick(now)].into_iter().flatten().min()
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

    fn popup_icon(&self, popup: &PopupKind) -> Option<&ID2D1Bitmap1> {
        match popup {
            PopupKind::Notification { aumid, .. } => self.app_icon(aumid),
            _ => None,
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
    fn earned_stamp_requires_full_acknowledgment() {
        use DismissOutcome::*;
        assert!(!complete_result(None));
        assert!(!complete_result(Some(Removed(0))));
        assert!(!complete_result(Some(Partial(1))));
        assert!(!complete_result(Some(Unconfirmed)));
        assert!(!complete_result(Some(MuteFailed)));
        assert!(complete_result(Some(Removed(1))));
        assert!(complete_result(Some(Muted)));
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
