//! The AI launcher keeps the existing seven-column tiles. Management is a separate
//! view: choosing, reordering or typing never opens a site or reads the clipboard.
use super::{
    LINKS,
    model::{self, AiCfg, Face, Key},
};
use crate::{
    config::Rgba,
    events::AppEvent,
    layout::RectF,
    panels::{Ctx, Panel, PanelId},
    ui::{
        brand::Brands,
        field::Field,
        hit::{Action, HitRegion},
        painter::{Align, Painter, TextStyle},
    },
};
use crate::i18n::tr;

const COLUMNS: usize = 7;
const GAP: f32 = 6.0;
const RADIUS: f32 = 16.0;
const TILE_ALPHA: u8 = 0x12;
const LOGO: f32 = 30.0;
const LABEL_H: f32 = 16.0;
const SPACE: f32 = 10.0;
const PER_PAGE: usize = 4;
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Manage,
    Back,
    Add,
    Cancel,
    Save,
    Field(usize),
    Page(usize),
    Select(Key),
    Show(Key, bool),
    Shift(Key, bool),
    Remove(Key),
    Open(Key),
}
#[derive(Default, PartialEq, Copy, Clone)]
enum View {
    #[default]
    Launch,
    Manage,
    Add,
}
#[derive(Default)]
pub struct AiPanel {
    brands: Brands,
    cfg: AiCfg,
    view: View,
    page: usize,
    sel: Option<Key>,
    field: Field,
    editing: Option<usize>,
    draft: [String; 2],
    error: Option<&'static str>,
}
fn tile(i: usize, n: usize, area: RectF) -> RectF {
    let rows = n.div_ceil(COLUMNS).max(1);
    let w = (area.w - GAP * (COLUMNS - 1) as f32) / COLUMNS as f32;
    let h = (area.h - GAP * (rows - 1) as f32) / rows as f32;
    RectF { x: area.x + (i % COLUMNS) as f32 * (w + GAP), y: area.y + (i / COLUMNS) as f32 * (h + GAP), w, h }
}
fn row(r: RectF, y: f32, h: f32) -> RectF {
    RectF { y: r.y + y, h, ..r }
}
fn segment(r: RectF, i: usize, weights: &[f32]) -> RectF {
    let sum: f32 = weights.iter().sum();
    let space = (r.w - GAP * (weights.len() - 1) as f32).max(0.0);
    let prev: f32 = weights[..i].iter().sum();
    RectF { x: r.x + space * prev / sum + GAP * i as f32, w: space * weights[i] / sum, ..r }
}
fn st(size: f32, color: Rgba) -> TextStyle {
    TextStyle { size, weight: 600, color, align: Align::Center, ..TextStyle::default() }
}
fn caption(p: &mut Painter, r: RectF, s: &str, size: f32) {
    p.push_clip(r);
    p.text(s, r, &st(size, p.theme.text));
    p.pop_clip();
}
fn button(p: &mut Painter, hits: &mut Vec<HitRegion>, r: RectF, s: &str, a: Command, selected: bool) {
    let col = if selected { p.theme.accent } else { p.theme.text };
    p.round_rect(r, 8.0, Rgba(col.0, col.1, col.2, if selected { 0x3c } else { 0x16 }));
    caption(p, r, s, 11.0);
    hits.push(HitRegion { rect: r, action: Action::Assistant(a), drag: false })
}
/// A failed or refused Shell request cannot masquerade as a successful launch.
fn open_site(url: &str) -> bool {
    if !model::allowed(url) {
        return false;
    }
    use windows::{
        core::{HSTRING, w},
        Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    };
    let h = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(url), None, None, SW_SHOWNORMAL) };
    (h.0 as isize) > 32
}
fn ai_keys(old: &AiCfg, next: &AiCfg) -> Vec<(&'static str, String)> {
    use crate::settings::edit::{toml_array, toml_string};
    let apps = format!("[{}]", next.apps.iter().map(|s| format!("{{ name = {}, target = {} }}", toml_string(&s.name), toml_string(&s.target))).collect::<Vec<_>>().join(", "));
    let hidden = toml_array(&next.hidden);
    let order = toml_array(&next.order);
    let mut changed = Vec::new();
    if next.apps != old.apps {
        changed.push(("apps", apps));
    }
    if next.hidden != old.hidden {
        changed.push(("hidden", hidden));
    }
    if next.order != old.order {
        changed.push(("order", order));
    }
    changed
}
fn read_ai() -> Result<AiCfg, ()> {
    match crate::config::read_text() {
        Ok(t) => crate::config::parse(&t).map(|c| c.ai).map_err(|_| ()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(AiCfg::default()),
        Err(_) => Err(()),
    }
}
impl AiPanel {
    fn fresh(&mut self) -> bool {
        match read_ai() {
            Ok(d) if d == self.cfg => true,
            Ok(d) => {
                self.cfg = d;
                self.sel = None;
                self.error = Some(k!("Settings changed. Try again."));
                false
            }
            Err(()) => {
                self.error = Some(k!("Couldn't read settings"));
                false
            }
        }
    }
    fn commit(&mut self, next: AiCfg) -> bool {
        use crate::settings::edit::save_keys;
        if next == self.cfg {
            return true;
        }
        if !self.fresh() {
            return false;
        }
        let fields = ai_keys(&self.cfg, &next);
        let changed: Vec<_> = fields.iter().map(|(key, val)| (*key, val.as_str())).collect();
        match save_keys("ai", &changed) {
            Ok(c) => {
                self.cfg = c.ai;
                self.error = None;
                true
            }
            Err(_) => {
                self.error = Some(k!("Couldn't save settings"));
                false
            }
        }
    }
    fn stop_field(&mut self) {
        if let Some(i) = self.editing.take() {
            self.draft[i] = std::mem::take(&mut self.field.text);
            self.field.release()
        }
    }
    fn edit(&mut self, i: usize, ctx: &Ctx) {
        if i > 1 {
            return;
        }
        if self.editing != Some(i) {
            self.stop_field();
            self.field.text = self.draft[i].clone();
            self.editing = Some(i)
        }
        self.field.focus(ctx.hwnd);
    }
    fn card_data(&self) -> Vec<Key> {
        self.cfg.all().into_iter().filter(|k| self.cfg.shown(k)).collect()
    }
    fn draw_launcher(&mut self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let top = row(r, 0.0, 22.0);
        let manage = RectF { x: top.x + top.w - 110.0, w: 110.0, ..top };
        button(p, hits, manage, tr(k!("Manage")), Command::Manage, false);
        if let Some(s) = self.error {
            caption(p, RectF { w: (r.w - 115.0).max(0.0), ..top }, tr(s), 11.0)
        }
        let area = row(r, 26.0, (r.h - 26.0).max(1.0));
        let keys = self.card_data();
        if keys.is_empty() {
            caption(p, area, tr(k!("No assistants selected")), 13.0)
        }
        for (i, k) in keys.iter().enumerate() {
            let Some(f) = self.cfg.face(k) else { continue };
            let boxr = tile(i, keys.len(), area);
            let theme = p.theme.clone();
            p.round_rect(boxr, RADIUS, Rgba(theme.text.0, theme.text.1, theme.text.2, TILE_ALPHA));
            let size = LOGO.min((boxr.h - LABEL_H - 4.0).max(1.0)).min(boxr.w.max(1.0));
            let gap = SPACE.min((boxr.h - size - LABEL_H).max(0.0));
            let y = boxr.y + (boxr.h - size - gap - LABEL_H).max(0.0) / 2.0;
            let logo = RectF { x: boxr.x + (boxr.w - size) / 2.0, y, w: size, h: size };
            match &f {
                Face::Brand(l) => self.brands.draw(p, l.brand, logo),
                Face::Site(site) => {
                    p.round_rect(logo, size / 3.0, model::swatch(&site.target));
                    let initial = site.name.chars().next().unwrap_or('+').to_string();
                    p.text(&initial, logo, &st(15.0, Rgba(255, 255, 255, 255)));
                }
            }
            caption(p, RectF { y: y + size + gap, h: LABEL_H, ..boxr }, f.name(), 11.0);
            let action = match k {
                Key::Builtin(i) => Action::Ai(*i),
                Key::Site(_) => Action::Assistant(Command::Open(k.clone())),
            };
            hits.push(HitRegion { rect: boxr, action, drag: false })
        }
    }
    fn draw_manager(&mut self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let all = self.cfg.all();
        let pages = all.len().div_ceil(PER_PAGE).max(1);
        self.page = self.page.min(pages - 1);
        let top = row(r, 0.0, 24.0);
        let ws = [1.2, 1.5, 1.0, 1.0, 1.0];
        button(p, hits, segment(top, 0, &ws), tr("Back"), Command::Back, false);
        if self.cfg.apps.len() < model::MAX_CUSTOM {
            button(p, hits, segment(top, 1, &ws), tr(k!("Add website")), Command::Add, false);
        }
        if self.page > 0 {
            button(p, hits, segment(top, 2, &ws), "‹", Command::Page(self.page - 1), false)
        }
        caption(p, segment(top, 3, &ws), &format!("{}/{}", self.page + 1, pages), 11.0);
        if self.page + 1 < pages {
            button(p, hits, segment(top, 4, &ws), "›", Command::Page(self.page + 1), false)
        }
        let strip_h = 26.0;
        let body = row(r, 29.0, (r.h - 29.0 - strip_h - 5.0).max(1.0));
        let h = ((body.h - 3.0 * GAP) / 4.0).max(1.0);
        for (i, k) in all.iter().skip(self.page * PER_PAGE).take(PER_PAGE).enumerate() {
            let Some(face) = self.cfg.face(k) else { continue };
            let rr = row(body, i as f32 * (h + GAP), h);
            let ws = [4.0, 1.0];
            let marked = self.sel.as_ref() == Some(k);
            button(p, hits, segment(rr, 0, &ws), face.name(), Command::Select(k.clone()), marked);
            let shown = self.cfg.shown(k);
            button(p, hits, segment(rr, 1, &ws), tr(if shown { "On" } else { "Off" }), Command::Show(k.clone(), !shown), shown);
        }
        let bottom = row(r, (r.h - strip_h).max(0.0), strip_h);
        if let Some(s) = self.error {
            caption(p, bottom, tr(s), 11.0);
            return;
        }
        let Some(k) = self.sel.as_ref() else {
            caption(p, bottom, tr(k!("Select an assistant to change its order")), 11.0);
            return;
        };
        let Some(pos) = all.iter().position(|v| v == k) else { return };
        let ws = [1.0, 1.0, 1.4];
        if pos > 0 {
            button(p, hits, segment(bottom, 0, &ws), tr("Move up"), Command::Shift(k.clone(), false), false)
        }
        if pos + 1 < all.len() {
            button(p, hits, segment(bottom, 1, &ws), tr("Move down"), Command::Shift(k.clone(), true), false)
        }
        if matches!(k, Key::Site(_)) {
            button(p, hits, segment(bottom, 2, &ws), tr("Remove"), Command::Remove(k.clone()), false)
        }
    }
    fn draw_add(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let gap = 6.0;
        let h = ((r.h - 4.0 * gap) / 5.0).clamp(14.0, 34.0);
        caption(p, row(r, 0.0, h), tr(k!("Add a custom HTTPS website")), 13.0);
        for (i, hint) in [k!("Name"), "https://example.com/"].iter().enumerate() {
            let rr = row(r, (i + 1) as f32 * (h + gap), h);
            let col = p.theme.text;
            p.round_rect(rr, 8.0, Rgba(col.0, col.1, col.2, 0x16));
            let inset = rr.inset(4.0);
            if self.editing == Some(i) {
                self.field.draw(p, inset, if i == 0 { tr(hint) } else { *hint }, 12.0)
            } else {
                caption(p, inset, if self.draft[i].is_empty() { if i == 0 { tr(hint) } else { *hint } } else { &self.draft[i] }, 12.0)
            }
            hits.push(HitRegion { rect: rr, action: Action::Assistant(Command::Field(i)), drag: false })
        }
        let msg = row(r, 3.0 * (h + gap), h);
        if let Some(s) = self.error {
            caption(p, msg, tr(s), 11.0)
        }
        let last = row(r, 4.0 * (h + gap), h);
        button(p, hits, segment(last, 0, &[1.0, 1.0]), tr("Cancel"), Command::Cancel, false);
        button(p, hits, segment(last, 1, &[1.0, 1.0]), tr(k!("Save")), Command::Save, true)
    }
    fn launch(&mut self, k: &Key, ctx: &Ctx) -> bool {
        if self.view != View::Launch || !self.fresh() || !self.cfg.shown(k) {
            return true;
        };
        let Some(face) = self.cfg.face(k) else { return true };
        if open_site(face.url()) {
            ctx.tx.send(AppEvent::CloseIsland)
        } else {
            self.error = Some("Couldn't be opened")
        }
        true
    }
    fn action(&mut self, a: &Command, ctx: &Ctx) -> bool {
        use Command::*;
        match a {
            Open(k) => return self.launch(k, ctx),
            Manage if self.view == View::Launch => {
                self.view = View::Manage;
                self.page = 0;
                self.sel = None;
                self.error = None;
            }
            Back if self.view == View::Manage => {
                self.view = View::Launch;
                self.error = None;
            }
            Add if self.view == View::Manage && self.cfg.apps.len() < model::MAX_CUSTOM => {
                self.view = View::Add;
                self.draft = Default::default();
                self.error = None;
            }
            Cancel if self.view == View::Add => {
                self.stop_field();
                self.view = View::Manage;
                self.error = None;
            }
            Field(i) if self.view == View::Add => self.edit(*i, ctx),
            Save if self.view == View::Add => {
                self.stop_field();
                let mut next = self.cfg.clone();
                let name = self.draft[0].trim();
                let url = self.draft[1].trim();
                if !next.add(name, url) {
                    self.error = Some(k!("Use a unique HTTPS address and a name of 1–24 characters"));
                    return true;
                }
                let k = Key::Site(url.into());
                if self.commit(next) {
                    self.view = View::Manage;
                    self.sel = Some(k.clone());
                    self.page = self.cfg.all().iter().position(|v| v == &k).unwrap_or(0) / PER_PAGE;
                }
            }
            Page(i) if self.view == View::Manage => {
                self.page = *i;
                self.sel = None;
                self.error = None;
            }
            Select(k) if self.view == View::Manage && self.cfg.face(k).is_some() => {
                self.sel = Some(k.clone());
                self.error = None;
            }
            Show(k, want) if self.view == View::Manage && self.cfg.shown(k) != *want => {
                let mut next = self.cfg.clone();
                if next.toggle(k) {
                    self.commit(next);
                }
            }
            Shift(k, d) if self.view == View::Manage && self.sel.as_ref() == Some(k) => {
                let mut next = self.cfg.clone();
                if next.shift(k, *d) && self.commit(next) {
                    self.page = self.cfg.all().iter().position(|v| v == k).unwrap_or(0) / PER_PAGE;
                }
            }
            Remove(k) if self.view == View::Manage && self.sel.as_ref() == Some(k) => {
                let mut next = self.cfg.clone();
                if next.remove(k) && self.commit(next) {
                    self.sel = None;
                }
            }
            _ => return false,
        }
        true
    }
}
impl Panel for AiPanel {
    fn id(&self) -> PanelId {
        PanelId::Ai
    }
    fn on_open(&mut self, ctx: &mut Ctx) {
        self.cfg = ctx.cfg.ai.clone();
        self.view = View::Launch;
        self.error = None;
        self.sel = None;
    }
    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.stop_field();
        self.draft = Default::default();
        self.view = View::Launch;
    }
    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        match self.view {
            View::Launch => self.draw_launcher(p, area, hits),
            View::Manage => self.draw_manager(p, area, hits),
            View::Add => self.draw_add(p, area, hits),
        }
    }
    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        match a {
            Action::Ai(i) => self.launch(&Key::Builtin(*i), ctx),
            Action::Assistant(c) => self.action(c, ctx),
            _ => false,
        }
    }
    fn holds_open(&self) -> bool {
        self.field.has_keyboard()
    }
    fn dismiss_transient_input(&mut self) -> bool {
        if self.editing.is_some() {
            self.stop_field();
            true
        } else {
            false
        }
    }
    fn on_char(&mut self, c: char, ctx: &mut Ctx) -> bool {
        let Some(i) = self.editing else { return false };
        if self.view != View::Add || !self.field.has_keyboard() {
            return false;
        }
        match c {
            '\u{1b}' => self.stop_field(),
            '\r' if i == 0 => self.edit(1, ctx),
            '\r' => {
                self.stop_field();
            }
            _ => {
                self.error = None;
                if i == 1 && !c.is_control() {
                    if self.field.text.len() < 2048 && c.is_ascii() {
                        self.field.text.push(c)
                    }
                } else {
                    self.field.type_char(c)
                }
            }
        }
        true
    }
    fn accessibility_name(&self, a: &Action) -> Option<String> {
        match a {
            Action::Ai(i) => self.cfg.face(&Key::Builtin(*i)).map(|s| format!("{} {}", tr("Open"), s.name())),
            Action::Assistant(c) => {
                let label = match c {
                    Command::Manage => tr(k!("Manage assistants")),
                    Command::Back => tr("Back"),
                    Command::Add => tr(k!("Add website")),
                    Command::Cancel => tr("Cancel"),
                    Command::Save => tr(k!("Save")),
                    Command::Field(0) => tr(k!("Website name")),
                    Command::Field(_) => tr(k!("HTTPS address")),
                    Command::Page(i) => return Some(format!("{} {}", tr(k!("Page")), i + 1)),
                    Command::Show(k, v) | Command::Shift(k, v) => {
                        return self.cfg.face(k).map(|s| {
                            format!(
                                "{}: {}",
                                s.name(),
                                tr(match c {
                                    Command::Show(..) if *v => k!("Show"),
                                    Command::Show(..) => k!("Hide"),
                                    _ if *v => "Move down",
                                    _ => "Move up",
                                })
                            )
                        });
                    }
                    Command::Select(k) | Command::Remove(k) | Command::Open(k) => {
                        return self.cfg.face(k).map(|s| {
                            format!(
                                "{}: {}",
                                tr(match c {
                                    Command::Select(_) => k!("Select"),
                                    Command::Remove(_) => "Remove",
                                    _ => "Open",
                                }),
                                s.name()
                            )
                        });
                    }
                };
                Some(label.into())
            }
            _ => None,
        }
    }
    fn on_event(&mut self, _: &AppEvent, _: &mut Ctx) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::painter::shot;
    #[test]
    fn default_grid_and_manager_do_not_overlap_or_run_outside_small_surfaces() {
        let dev = shot::device();
        for width in [340, 528] {
            let mut panel = AiPanel::default();
            for view in [View::Launch, View::Manage, View::Add] {
                panel.view = view;
                let r = RectF { x: 0.0, y: 0.0, w: width as f32, h: 164.0 };
                let mut hits = Vec::new();
                shot::drawn(&dev, (width, 164), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| panel.draw(p, r, &mut hits));
                if view == View::Launch {
                    let ids: Vec<_> = hits.iter().filter_map(|h| if let Action::Ai(i) = h.action { Some(i) } else { None }).collect();
                    assert_eq!(ids, (0..LINKS.len()).collect::<Vec<_>>());
                }
                for (i, a) in hits.iter().enumerate() {
                    assert!(panel.accessibility_name(&a.action).is_some() && !a.drag);
                    let z = a.rect;
                    assert!(z.w > 0.0 && z.h > 0.0 && z.x >= -0.01 && z.y >= -0.01 && z.x + z.w <= r.w + 0.01 && z.y + z.h <= r.h + 0.01);
                    assert!(
                        hits[..i]
                            .iter()
                            .all(|b| z.x >= b.rect.x + b.rect.w - 0.01 || z.y >= b.rect.y + b.rect.h - 0.01 || b.rect.x >= z.x + z.w - 0.01 || b.rect.y >= z.y + z.h - 0.01)
                    );
                }
            }
        }
    }
    #[test]
    fn manual_sites_and_order_round_trip_without_touching_a_file() {
        let cfg =
            crate::config::parse("[ai]\nhidden=['chatgpt']\norder=['app:https://example.org/Path','claude']\napps=[{name='My assistant',target='https://example.org/Path'}]\n")
                .unwrap();
        let p = AiPanel { cfg: cfg.ai, ..Default::default() };
        assert_eq!(p.card_data()[0], Key::Site("https://example.org/Path".into()));
        assert_eq!(p.card_data()[1], Key::Builtin(1));
        assert!(!p.card_data().contains(&Key::Builtin(0)));
    }
    #[test]
    fn persisted_controls_preserve_other_configuration() {
        let mut text = "# fixture only\n[island]\nexpanded_h = 220\n".to_owned();
        let mut old = AiCfg::default();
        let k = Key::Site("https://example.org/MyPath".into());
        for step in 0..5 {
            let mut next = old.clone();
            assert!(match step {
                0 => next.add("Research", "https://example.org/MyPath"),
                1 => next.toggle(&k),
                2 => next.shift(&k, false),
                3 => next.toggle(&k),
                _ => next.remove(&k),
            });
            for (key, val) in ai_keys(&old, &next) {
                text = crate::settings::edit::set_value(&text, "ai", key, &val);
            }
            let disk = crate::config::parse(&text).unwrap();
            assert_eq!(disk.island.expanded_h, 220.0);
            assert!(text.contains("# fixture only"));
            assert_eq!(disk.ai, next);
            old = disk.ai;
        }
    }
    #[test]
    fn minimum_height_keeps_visible_label_pixels_in_all_fourteen_and_twenty_one_tiles() {
        let dev = shot::device();
        for n in [0, model::MAX_CUSTOM] {
            let mut panel = AiPanel::default();
            for i in 0..n {
                assert!(panel.cfg.add(&format!("Research {i}"), &format!("https://example.org/p/{i}")));
            }
            for width in [340, 528] {
                let h = 142; // minimum Settings height 200 minus the real tab chrome (58 DIP)
                let r = RectF { x: 0.0, y: 0.0, w: width as f32, h: h as f32 };
                let mut hits = Vec::new();
                let rgba = shot::drawn(&dev, (width, h), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| panel.draw(p, r, &mut hits));
                assert_eq!(hits.len(), 1 + LINKS.len() + n);
                for (i, action) in hits[1..].iter().enumerate() {
                    let t = action.rect;
                    assert!(t.h >= 32.0 && t.y + t.h <= r.h + 0.01);
                    let ink = ((t.y + t.h - 16.0).ceil() as u32..(t.y + t.h).floor() as u32)
                        .flat_map(|y| (t.x.ceil() as u32..(t.x + t.w).floor() as u32).map(move |x| (y * width + x) as usize * 4))
                        .filter(|idx| rgba[*idx + 3] > 140)
                        .count();
                    assert!(ink >= 4, "no label ink in tile {i} at {width} with {n} custom sites");
                }
            }
        }
    }
    #[test]
    #[ignore = "synthetic WARP plates"]
    fn picture_ai_management() {
        for n in [0, model::MAX_CUSTOM] {
            let mut panel = AiPanel::default();
            for i in 0..n {
                assert!(panel.cfg.add(&format!("Research {i}"), &format!("https://example.org/p/{i}")));
            }
            shot::tab_as(&format!("ai-launch-{}", 14 + n), PanelId::Ai, |p, r, h| panel.draw(p, r, h));
            panel.view = View::Manage;
            shot::tab_as(&format!("ai-manage-{}", 14 + n), PanelId::Ai, |p, r, h| panel.draw(p, r, h));
        }
    }
    #[test]
    #[ignore = "picture fixture"]
    fn picture_ai() {
        shot::tab(PanelId::Ai, |p, area, hits| AiPanel::default().draw(p, area, hits));
    }
}
