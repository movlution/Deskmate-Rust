//! Drawing the Settings window: the sidebar, a page's cards and rows, the
//! preview, and the sizes rows take.

use super::*;
use std::cell::RefCell;

#[derive(Clone, Copy)]
struct RowMetrics {
    text_w: f32,
    title_h: f32,
    desc_h: f32,
    stacked: bool,
    height: f32,
}
impl RowMetrics {
    fn text_h(self) -> f32 {
        self.title_h + if self.desc_h > 0.0 { 3.0 + self.desc_h } else { 0.0 }
    }
}

pub(super) struct RowCache {
    page: usize,
    width: f32,
    heights: Vec<f32>,
}

fn settings_text_height(p: &Painter, text: &str, width: f32, st: &TextStyle) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let mut m = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
    if let Some(layout) = p.lines(text, width.max(1.0), st)
        && unsafe { layout.GetMetrics(&mut m) }.is_ok()
    {
        return m.height.ceil().max(st.size + 3.0);
    }
    st.size * 1.3
}

fn wrapped_choices(p: &Painter, labels: &[&str], width: f32) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    for i in 1..=labels.len() {
        if i > start + 1 && widgets::segments_width(p, &labels[start..i]) > width {
            out.push(start..i - 1);
            start = i - 1;
        }
    }
    if start < labels.len() {
        out.push(start..labels.len());
    }
    out
}

fn slider_sizes(w: f32) -> (f32, f32) {
    let value = (w * 0.25).clamp(40.0, VALUE_W);
    ((w - value).clamp(30.0, SLIDER_W), value)
}

fn label_style() -> TextStyle {
    TextStyle { size: 13.5, weight: 600, color: WHITE, ellipsis: false, ..TextStyle::default() }
}

fn description_style() -> TextStyle {
    TextStyle { size: 11.5, color: faint(0x96), ellipsis: false, ..TextStyle::default() }
}

/// What the window shows, and everything needed to draw it.
pub(super) struct View {
    pub(super) notice: Option<Notice>,
    pub(super) pages: Vec<Page>,
    pub(super) page: usize,
    pub(super) cfg: Config,
    pub(super) scroll: f32,
    pub(super) nav_scroll: f32,
    pub(super) measured: RefCell<Option<RowCache>>,
    /// Slider being dragged: (row index, track, value shown).
    pub(super) drag: Option<(usize, RectF, f32)>,
    /// Whose steps "Your calendars" shows.
    pub(super) provider: usize,
    /// The mouse, for what lights up under it.
    pub(super) ptr: Pointer,
    /// The client area in DIPs.
    pub(super) size: (f32, f32),
}

/// The up and down buttons beside a tab's switch.
const ARROW: f32 = 26.0;
const ARROWS_W: f32 = 2.0 * ARROW + 4.0;

impl View {
    pub(super) fn window_name(&self) -> String {
        let name = tr("Deskmate Settings");
        self.notice.map_or_else(|| name.to_owned(), |n| format!("{name}: {}", n.words()))
    }

    /// Takes the settings as they are now; the tab rows follow their order.
    pub(super) fn set_cfg(&mut self, cfg: Config) {
        self.cfg = cfg;
        let _ = self.measured.borrow_mut().take();
        for page in &mut self.pages {
            order_tabs(&mut page.rows, &self.cfg.panels);
        }
    }

    /// Draw the window and collect controls in visual and keyboard order.
    /// Offscreen controls are kept for scrolling them into reach with Tab.
    pub(super) fn draw_controls(&self, p: &mut Painter, backdrop: bool, controls: &mut Vec<(RectF, Hit)>) {
        let (w, h) = self.size;
        if backdrop {
            aurora(p, w, h);
        }
        let side = self.sidebar_w();
        let room = self.content_w();
        let metrics: Vec<_> = self.pages[self.page].rows.iter().map(|r| self.row_metrics(p, r, room)).collect();
        let heights = metrics.iter().map(|m| m.height).collect();
        let _ = self.measured.replace(Some(RowCache { page: self.page, width: room, heights }));
        self.draw_sidebar(p, h, controls);
        self.draw_page(p, RectF { x: side, y: 0.0, w: w - side, h }, &metrics, controls);
    }

    #[cfg(test)]
    fn draw(&self, p: &mut Painter, backdrop: bool, hits: &mut Vec<(RectF, Hit)>) {
        self.draw_controls(p, backdrop, hits);
        hits.retain_mut(|(r, hit)| {
            self.clip_hit(*r, hit).is_some_and(|visible| {
                *r = visible;
                true
            })
        });
    }

    pub(super) fn clip_hit(&self, r: RectF, hit: &Hit) -> Option<RectF> {
        let (w, h) = self.size;
        let is_nav = matches!(hit, Hit::Nav(_));
        let (min_x, min_y) = if is_nav { (0.0, NAV_TOP) } else { (self.sidebar_w(), TOP) };
        let x = r.x.max(min_x);
        let y = r.y.max(min_y);
        let right = (r.x + r.w).min(if is_nav { self.sidebar_w() } else { w });
        let bottom = (r.y + r.h).min(h);
        (right > x && bottom > y).then_some(RectF { x, y, w: right - x, h: bottom - y })
    }

    pub(super) fn reveal(&mut self, r: RectF, hit: &Hit) {
        if matches!(hit, Hit::Nav(_)) {
            if r.y < NAV_TOP {
                self.nav_scroll += r.y - NAV_TOP;
            } else if r.y + r.h > self.size.1 {
                self.nav_scroll += r.y + r.h - self.size.1;
            }
            self.nav_scroll = self.nav_scroll.clamp(0.0, self.nav_limit());
            return;
        }
        if r.y < TOP || r.h >= self.size.1 - TOP {
            self.scroll += r.y - TOP;
        } else if r.y + r.h > self.size.1 {
            self.scroll += r.y + r.h - self.size.1;
        }
        self.clamp_scroll();
    }

    fn sidebar_w(&self) -> f32 {
        (self.size.0 * 0.31).clamp(124.0, SIDEBAR_W)
    }

    fn page_pad(&self) -> f32 {
        if self.size.0 < 720.0 { 16.0 } else { PAD }
    }

    fn nav_limit(&self) -> f32 {
        (NAV_TOP + self.pages.len().saturating_sub(1) as f32 * NAV_STEP + NAV_H + 8.0 - self.size.1).max(0.0)
    }

    pub(super) fn scroll_wheel(&mut self, delta: f32) {
        if self.ptr.at.is_some_and(|(x, y)| x < self.sidebar_w() && y >= NAV_TOP) && self.nav_limit() > 0.0 {
            self.nav_scroll = (self.nav_scroll - delta).clamp(0.0, self.nav_limit());
        } else {
            self.scroll -= delta;
            self.clamp_scroll();
        }
    }

    fn draw_sidebar(&self, p: &mut Painter, h: f32, hits: &mut Vec<(RectF, Hit)>) {
        let side = self.sidebar_w();
        p.round_rect(RectF { x: 0.0, y: 0.0, w: side, h }, 0.0, faint(0x06));
        p.round_rect(RectF { x: side - 1.0, y: 0.0, w: 1.0, h }, 0.0, faint(0x0E));
        p.push_clip(RectF { x: 0.0, y: 0.0, w: side, h });
        draw_brand(p);
        p.pop_clip();
        p.push_clip(RectF { x: 0.0, y: NAV_TOP, w: side, h: (h - NAV_TOP).max(0.0) });
        let scroll = self.nav_scroll.clamp(0.0, self.nav_limit());
        for (i, page) in self.pages.iter().enumerate() {
            let r = RectF { x: 12.0, y: NAV_TOP + i as f32 * NAV_STEP - scroll, w: side - 24.0, h: NAV_H };
            self.draw_nav(p, r, page, i == self.page);
            hits.push((r, Hit::Nav(i)));
        }
        p.pop_clip();
    }

    /// One page in the sidebar: its icon tile and name, on a glass pill when chosen.
    fn draw_nav(&self, p: &mut Painter, r: RectF, page: &Page, on: bool) {
        let look = self.ptr.look(r);
        if on {
            p.round_rect(r, R_CONTROL, lit(0x1A, look));
            p.sheen(r, R_CONTROL, WHITE, 0x0C);
            p.round_rect_stroke(r, R_CONTROL, 1.0, faint(0x16));
        } else if look != Look::Idle {
            p.round_rect(r, R_CONTROL, lit(0x00, look));
        }
        widgets::tile(p, RectF { x: r.x + 5.0, y: r.y + (r.h - TILE) / 2.0, w: TILE, h: TILE }, page.colour, page.glyph);
        let st = TextStyle { size: 13.0, weight: if on { 600 } else { 400 }, color: if on { WHITE } else { faint(0xD0) }, ..TextStyle::default() };
        p.text(tr(page.title), RectF { x: r.x + 40.0, w: r.w - 46.0, ..r }, &st);
    }

    fn row_height(&self, r: &Row) -> f32 {
        row_height(r, self.content_w(), self.cfg.themes.len())
    }

    /// How wide the page's cards are.
    fn content_w(&self) -> f32 {
        (self.size.0 - self.sidebar_w() - 2.0 * self.page_pad()).clamp(24.0, CONTENT_MAX_W)
    }

    /// The preview's height and the gap under it, on the page that has one
    /// (the one with the themes).
    fn preview_room(page: &Page) -> f32 {
        if page.rows.iter().any(|r| matches!(r.control, Control::Themes)) { PREVIEW_H + CARD_GAP } else { 0.0 }
    }

    /// How tall each row of the page is.
    fn row_heights(&self) -> Vec<f32> {
        if let Some(cache) = self.measured.borrow().as_ref().filter(|l| l.page == self.page && l.width == self.content_w()) {
            return cache.heights.clone();
        }
        self.pages[self.page].rows.iter().map(|r| self.row_height(r)).collect()
    }

    fn scroll_limit(&self) -> f32 {
        let page = &self.pages[self.page];
        let (_, rows) = scoped_stack(page, &self.row_heights(), &cards(&page.rows));
        let total = Self::preview_room(page) + rows;
        (total - (self.size.1 - TOP) + BOTTOM_ROOM).max(0.0)
    }

    /// Keeps both independent viewports within their contents.
    pub(super) fn clamp_scroll(&mut self) {
        self.scroll = self.scroll.clamp(0.0, self.scroll_limit());
        self.nav_scroll = self.nav_scroll.clamp(0.0, self.nav_limit());
    }

    fn draw_page(&self, p: &mut Painter, area: RectF, metrics: &[RowMetrics], hits: &mut Vec<(RectF, Hit)>) {
        let page = &self.pages[self.page];
        let (x, w) = (area.x + self.page_pad(), self.content_w());
        let scroll = self.scroll.clamp(0.0, self.scroll_limit());
        draw_head(p, page, self.notice, x, w);
        let view = RectF { x: area.x, y: TOP, w: area.w, h: area.h - TOP };
        if scroll > 0.0 {
            // A fine line where the cards slide under the title.
            widgets::hairline(p, area.x, TOP - 1.0, area.w);
        }
        p.push_clip(view);
        let mut y = TOP - scroll;
        if Self::preview_room(page) > 0.0 {
            self.draw_preview(p, RectF { x, y, w, h: PREVIEW_H });
            y += Self::preview_room(page);
        }
        let heights = self.row_heights();
        let groups = cards(&page.rows);
        let (ys, _) = scoped_stack(page, &heights, &groups);
        let shows = |r: RectF| r.y + r.h > view.y && r.y < view.y + view.h;
        for g in groups {
            let last = g.end - 1;
            let head = scope_room(page, g.start);
            let c = RectF { x, y: y + ys[g.start] - head, w, h: ys[last] + heights[last] - ys[g.start] + head };
            if shows(c) {
                widgets::card(p, c);
                if head > 0.0 {
                    let band = RectF { h: head, ..c };
                    self.draw_scope(p, band, page.rows[g.start].control.theme_scoped());
                }
            }
            for i in g.clone() {
                let r = RectF { x, y: y + ys[i], w, h: heights[i] };
                if i > g.start && shows(r) {
                    widgets::hairline(p, x + INSET, r.y, w - 2.0 * INSET);
                }
                self.draw_row(p, r, i, &page.rows[i], metrics[i], hits);
            }
        }
        p.pop_clip();
    }

    fn draw_scope(&self, p: &mut Painter, r: RectF, scoped: bool) {
        let label = if scoped {
            format!("{} · {}", tr("This theme"), theme_name(self.cfg.theme_profile_id()))
        } else { tr("All themes").to_owned() };
        let x = r.x + INSET;
        let ink = if scoped {
            crate::config::readable_ink(self.cfg.active_theme().accent, Rgba(32, 36, 44, 255))
        } else { faint(0x9A) };
        p.circle(x + 3.0, r.y + r.h / 2.0 + 1.0, 2.5, ink);
        p.text(&label, RectF { x: x + 13.0, y: r.y + 2.0, w: (r.w - 2.0 * INSET - 13.0).max(0.0), h: r.h - 2.0 },
            &TextStyle { size: 11.5, weight: 600, color: ink, ..TextStyle::default() });
    }

    /// Approximate the physical glass over two identical little desktop
    /// swatches using live size/shape rules. This stays visual-only; the
    /// Settings window never samples the user's wallpaper for this card.
    fn draw_preview(&self, p: &mut Painter, r: RectF) {
        use crate::config::Shape;
        use crate::layout::SizeClass;
        widgets::card(p, r);
        let theme = self.cfg.notch_theme();
        let isl = &self.cfg.island;
        let (slots, bodies, scale) = preview_geometry(r, isl);
        for (i, (slot, body)) in slots.into_iter().zip(bodies).enumerate() {
            p.round_rect(slot, 10.0, Rgba(42, 51, 69, 255));
            let stripes = [Rgba(96, 115, 141, 255), Rgba(72, 112, 114, 255), Rgba(113, 83, 111, 255)];
            for (j, ink) in stripes.into_iter().enumerate() {
                let sw = slot.w / 4.0;
                p.round_rect(RectF { x: slot.x + sw * (j as f32 + 0.5), y: slot.y + slot.h * 0.27, w: sw * 0.88, h: slot.h * 0.61 }, 4.0, ink);
            }
            let closed = i == 0;
            let kind = if closed { SizeClass::Collapsed } else { SizeClass::Expanded };
            let ink = preview_tint(&theme, isl, closed);
            let radius = ((if closed { isl.radius_collapsed } else { isl.radius_expanded }) * scale).min(body.h * 0.5);
            let shoulder = crate::layout::shoulder_dip(isl, kind) * scale;
            let body = RectF { x: body.x + shoulder, w: (body.w - 2.0 * shoulder).max(1.0), ..body };
            p.round_rect(body, radius, ink);
            if isl.shape == Shape::Hanging {
                p.round_rect(RectF { h: radius.max(1.0), ..body }, 0.0, ink);
                for x in [body.x - shoulder, body.x + body.w] {
                    p.round_rect(RectF { x, y: body.y, w: shoulder, h: (shoulder * 0.48).max(1.0) }, shoulder * 0.22, ink);
                }
            }
            let accent = theme.accent_ink();
            if closed {
                p.circle(body.x + body.w * 0.82, body.y + body.h * 0.5, (body.h * 0.23).min(3.5), accent);
            } else if body.w > 54.0 && body.h > 22.0 {
                let st = TextStyle { size: 11.0, align: Align::Center, color: theme.text, ..TextStyle::default() };
                p.text(tr("Music"), RectF { y: body.y + 4.0, h: (body.h * 0.36).min(16.0), ..body }, &st);
                p.progress(RectF { x: body.x + body.w * 0.13, y: body.y + body.h * 0.73, w: body.w * 0.74, h: 3.0 }, 0.4, accent);
            }
        }
    }

    /// Report a real legacy custom motion without pretending the new Theme
    /// option is selected. Dormant controls explain which mode enables them.
    pub(super) fn row_description(&self, row: &Row) -> String {
        let mut desc = tr(row.desc).to_owned();
        let control = match row.control {
            Control::Toggle { table, key, .. } | Control::Choice { table, key, .. } | Control::Slider { table, key, .. } => Some((table, key)),
            _ => None,
        };
        let extra = if control == Some(("taskbar", "window_effect"))
            && !matches!(self.cfg.profile_window_effect_mode(), config::ProfileWindowEffect::Off | config::ProfileWindowEffect::Theme)
        {
            let style = match self.cfg.taskbar.window_effect {
                config::WindowEffect::Casino => tr("Casino"),
                config::WindowEffect::Glide => tr("Glide"),
                config::WindowEffect::Off => tr("Off"),
            };
            Some(crate::i18n::trf("Custom effect: {}", &[&style]))
        } else if !row.control.available(&self.cfg) {
            match control {
                Some(("island", "slim_w" | "slim_h")) => Some(format!("{}: {}", tr("Thin line"), tr("Off"))),
                Some(("island", "hover_delay_ms")) => Some(format!("{}: {}", tr("Open with"), tr("Click"))),
                Some(("taskbar", "zoom_size")) => Some(format!("{}: {}", tr("Icon zoom"), tr("Off"))),
                Some(("taskbar", "desktop_line")) => Some(format!("{}: {}", tr("Show desktop"), tr("Off"))),
                Some(("taskbar", "vertical_align")) => Some(format!("{}: {}", tr("Side"), if self.cfg.taskbar.edge == config::BarEdge::Top { tr("Top") } else { tr("Bottom") })),
                _ => None, // The original description already states its required mode.
            }
        } else { None };
        if let Some(extra) = extra {
            if !desc.is_empty() { desc.push_str(" · "); }
            desc.push_str(&extra);
        }
        desc
    }

    fn row_metrics(&self, p: &Painter, row: &Row, w: f32) -> RowMetrics {
        let available = (w - 2.0 * INSET).max(24.0);
        if row.control.is_block() {
            let height =
                if matches!(row.control, Control::Muted) { self.muted_chips(p, w).last().map_or(100.0, |r| r.y + r.h + 14.0) } else { row_height(row, w, self.cfg.themes.len()) };
            return RowMetrics { text_w: available, title_h: 18.0, desc_h: if row.desc.is_empty() { 0.0 } else { 17.0 }, stacked: false, height };
        }
        let enabled = row.control.available(&self.cfg);
        let room = if enabled { self.control_w(p, row, available) }
            else { (p.text_width(tr("Not available"), &description_style()).ceil() + 8.0).min(available) };
        let normal = (available - if room > 0.0 { room + 16.0 } else { 0.0 }).max(1.0);
        let stacked = room > 0.0 && normal < 150.0;
        let text_w = if stacked { available } else { normal };
        let title_h = settings_text_height(p, tr(row.label), text_w, &label_style());
        let desc_h = settings_text_height(p, &self.row_description(row), text_w, &description_style());
        let mut result = RowMetrics { text_w, title_h, desc_h, stacked, height: 0.0 };
        let text_h = result.text_h();
        let controls_h = if enabled && let Control::Choice { options, .. } = &row.control { wrapped_choices(p, &labels(options), available).len().max(1) as f32 * 34.0 - 4.0 } else { 30.0 };
        result.height = if stacked { 12.0 + text_h + 8.0 + controls_h + 10.0 } else { (text_h + 22.0).max(controls_h + 16.0) };
        result.height = result.height.max(row_height(row, w, self.cfg.themes.len()));
        result
    }

    /// How wide a row's control is, so its words stop short of it.
    fn control_w(&self, p: &Painter, row: &Row, available: f32) -> f32 {
        match &row.control {
            Control::Toggle { .. } => widgets::SWITCH_W,
            Control::Panel(_) => widgets::SWITCH_W + 12.0 + ARROWS_W,
            Control::Choice { options, .. } => widgets::segments_width(p, &labels(options)),
            Control::Slider { .. } => {
                let (a, b) = slider_sizes(available);
                a + b
            }
            _ => 0.0,
        }
    }

    fn draw_row(&self, p: &mut Painter, r: RectF, i: usize, row: &Row, metrics: RowMetrics, hits: &mut Vec<(RectF, Hit)>) {
        // A switch's whole row is pressed to flip it, so the whole row lights up.
        let enabled = row.control.available(&self.cfg);
        let flips = enabled && matches!(row.control, Control::Toggle { .. } | Control::Panel(_));
        let look = if flips { self.ptr.look(r) } else { Look::Idle };
        if look != Look::Idle {
            p.round_rect(r.inset(4.0), R_CARD - 4.0, lit(0x00, look));
        }
        self.draw_label(p, r, row, metrics);
        let cy = if metrics.stacked { r.y + 12.0 + metrics.text_h() + 23.0 } else { r.y + r.h / 2.0 };
        let right = r.x + r.w - INSET;
        if !enabled {
            let st = TextStyle { size: 11.5, color: faint(0xA0), align: Align::Right, ..TextStyle::default() };
            let w = (p.text_width(tr("Not available"), &st).ceil() + 8.0).min((r.w - 2.0 * INSET).max(24.0));
            p.text(tr("Not available"), RectF { x: right - w, y: cy - 10.0, w, h: 20.0 }, &st);
            hits.push((r, Hit::Unavailable(i)));
            return; // Visible information only; Win excludes it from mouse/keyboard.
        }
        match &row.control {
            Control::Toggle { table, key, get } => {
                let on = get(&self.cfg);
                widgets::switch_as(p, right, cy, on, look);
                hits.push((r, Hit::Toggle(table, key, !on)));
            }
            Control::Panel(name) => {
                let at = self.cfg.panels.iter().position(|p| p == name);
                widgets::switch_as(p, right, cy, at.is_some(), look);
                hits.push((r, Hit::Panel(name, at.is_none())));
                // A tab that is on moves up or down among the others.
                if let Some(at) = at {
                    let x = right - widgets::SWITCH_W - 12.0 - ARROWS_W;
                    let last = self.cfg.panels.len() - 1;
                    for (k, (glyph, by, can)) in [('\u{E70E}', -1, at > 0), ('\u{E70D}', 1, at < last)].into_iter().enumerate() {
                        let b = RectF { x: x + k as f32 * (ARROW + 4.0), y: cy - ARROW / 2.0, w: ARROW, h: ARROW };
                        widgets::arrow(p, &self.ptr, b, glyph, can);
                        if can {
                            hits.push((b, Hit::MoveTab(name, by)));
                        }
                    }
                }
            }
            Control::Choice { table, key, options, get } => {
                let names = labels(options);
                let cur = get(&self.cfg);
                let chosen = options.iter().position(|(v, _)| *v == cur);
                let groups = wrapped_choices(p, &names, (r.w - 2.0 * INSET).max(24.0));
                for (line, group) in groups.into_iter().enumerate() {
                    let labels = &names[group.clone()];
                    let x = (right - widgets::segments_width(p, labels)).max(r.x + INSET);
                    let local = chosen.filter(|i| group.contains(i)).map(|i| i - group.start);
                    let segs = widgets::segments(p, &self.ptr, x, cy + line as f32 * 34.0, labels, local);
                    hits.extend(segs.into_iter().zip(options[group].iter()).map(|(s, (v, _))| (s, Hit::Choice(table, key, v))));
                }
            }
            Control::Slider { .. } => self.draw_slider(p, right, cy, i, row, slider_sizes((r.w - 2.0 * INSET).max(24.0)), hits),
            Control::Themes => self.draw_themes(p, r, hits),
            Control::Muted => self.draw_muted(p, r, hits),
            Control::DataFolder => draw_data(p, &self.ptr, r, hits),
            Control::Updates => draw_updates(p, &self.ptr, r, &crate::update::status(), hits),
            Control::Language => self.draw_languages(p, r, hits),
            Control::Calendars => {
                let mut cal = Vec::new();
                calendars::draw(p, &self.ptr, r, self.provider, &mut cal);
                hits.extend(cal.into_iter().map(|(r, h)| (r, Hit::Cal(h))));
            }
        }
    }

    /// Same wrapped metrics drive the text, row, control and hit geometry.
    fn draw_label(&self, p: &mut Painter, r: RectF, row: &Row, m: RowMetrics) {
        let top = if row.control.is_block() || m.desc_h > 0.0 || m.stacked { r.y + 12.0 } else { r.y + (r.h - m.title_h) / 2.0 };
        p.text(tr(row.label), RectF { x: r.x + INSET, y: top, w: m.text_w, h: m.title_h }, &label_style());
        if m.desc_h > 0.0 {
            p.text(&self.row_description(row), RectF { x: r.x + INSET, y: top + m.title_h + 3.0, w: m.text_w, h: m.desc_h }, &description_style());
        }
    }

    fn draw_slider(&self, p: &mut Painter, right: f32, cy: f32, i: usize, row: &Row, (track_w, value_w): (f32, f32), hits: &mut Vec<(RectF, Hit)>) {
        let Control::Slider { min, max, step, unit, get, .. } = &row.control else { return };
        let dragged = matches!(self.drag, Some((di, _, _)) if di == i);
        let v = match self.drag {
            Some((di, _, dv)) if di == i => dv,
            _ => get(&self.cfg),
        };
        let track = RectF { x: right - track_w, y: cy - 10.0, w: track_w, h: 20.0 };
        let hit = RectF { x: track.x - 10.0, y: cy - 14.0, w: track.w + 20.0, h: 28.0 };
        let look = if dragged { Look::Pressed } else { self.ptr.look(hit) };
        widgets::slider(p, track, (v - min) / (max - min), look);
        let st = TextStyle { size: 12.0, color: faint(0xC8), align: Align::Right, mono: true, ..TextStyle::default() };
        p.text(&format!("{}{unit}", slider_toml(v, *step)), RectF { x: track.x - value_w, y: cy - 9.0, w: value_w - 12.0, h: 18.0 }, &st);
        hits.push((hit, Hit::Slider(i, track)));
    }

    fn draw_themes(&self, p: &mut Painter, r: RectF, hits: &mut Vec<(RectF, Hit)>) {
        let in_row = themes_in_row(r.w);
        for (i, name) in self.cfg.theme_names().into_iter().enumerate() {
            // The tile previews each base theme. A stock Balatro swatch keeps
            // its designed gold chip while the actual live preview above
            // follows the user's optional Windows accent. Custom cards and
            // every other theme retain their normal configured colours.
            let Some(t) = self.cfg.theme_swatch(name) else { continue };
            let x = r.x + INSET + (i % in_row) as f32 * (SWATCH_W + SWATCH_GAP);
            let card = RectF { x, y: r.y + 60.0 + (i / in_row) as f32 * SWATCH_STEP, w: SWATCH_W, h: 62.0 };
            let look = self.ptr.look(card);
            let ring = RectF { x: card.x - 3.5, y: card.y - 3.5, w: card.w + 7.0, h: card.h + 7.0 };
            if name == self.cfg.theme_profile_id() {
                p.round_rect_stroke(ring, R_CARD + 2.0, 2.0, p.theme.accent);
            } else if look != Look::Idle {
                p.round_rect_stroke(ring, R_CARD + 2.0, 1.5, lit(0x40, look));
            }
            let fill = Rgba(t.tint.0, t.tint.1, t.tint.2, t.tint.3.max(0xD0));
            p.round_rect(card, R_CARD - 1.0, fill);
            p.sheen(card, R_CARD - 1.0, WHITE, 0x14);
            p.round_rect_stroke(card, R_CARD - 1.0, 1.0, faint(0x18));
            p.round_rect(RectF { x: card.x + 14.0, y: card.y + 14.0, w: 44.0, h: 10.0 }, 5.0, Rgba(t.text.0, t.text.1, t.text.2, 0xE0));
            p.circle(card.x + card.w - 18.0, card.y + 19.0, 5.0, t.accent);
            let st = TextStyle { size: 12.0, weight: 600, color: t.text, ..TextStyle::default() };
            p.text(&theme_name(name), RectF { x: card.x + 14.0, y: card.y + 34.0, w: card.w - 20.0, h: 18.0 }, &st);
            if look == Look::Pressed {
                p.round_rect(card, R_CARD - 1.0, Rgba(0, 0, 0, 0x30));
            }
            hits.push((card, Hit::Theme(name.to_string())));
        }
    }

    /// Every language as a chip; "Same as Windows" says which one that is.
    fn draw_languages(&self, p: &mut Painter, r: RectF, hits: &mut Vec<(RectF, Hit)>) {
        let in_row = languages_in_row(r.w);
        // The chips share the card's width.
        let w = (r.w - 2.0 * INSET - (in_row - 1) as f32 * LANG_GAP) / in_row as f32;
        let chosen = chosen_language(&self.cfg.general.language);
        for (i, (code, name)) in languages().into_iter().enumerate() {
            let x = r.x + INSET + (i % in_row) as f32 * (w + LANG_GAP);
            let chip = RectF { x, y: r.y + LANG_TOP + (i / in_row) as f32 * LANG_STEP, w, h: LANG_H };
            let system = code == crate::i18n::SYSTEM;
            let sub = system.then(|| crate::i18n::windows_lang().native_name());
            widgets::chip(p, &self.ptr, chip, if system { tr(name) } else { name }, sub, code == chosen);
            hits.push((chip, Hit::Language(code)));
        }
    }

    fn muted_chips(&self, p: &Painter, w: f32) -> Vec<RectF> {
        let st = TextStyle { size: 12.0, color: WHITE, ..TextStyle::default() };
        let avail = (w - 2.0 * INSET).max(28.0);
        let mut x = 0.0;
        let mut y = 58.0;
        self.cfg
            .notifications
            .muted_apps
            .iter()
            .map(|name| {
                let w = (p.text_width(name, &st).ceil() + 46.0).min(avail).max(28.0);
                if x > 0.0 && x + w > avail {
                    x = 0.0;
                    y += 36.0;
                }
                let r = RectF { x: INSET + x, y, w, h: 28.0 };
                x += w + 8.0;
                r
            })
            .collect()
    }

    fn draw_muted(&self, p: &mut Painter, r: RectF, hits: &mut Vec<(RectF, Hit)>) {
        let muted = &self.cfg.notifications.muted_apps;
        if muted.is_empty() {
            let st = TextStyle { size: 12.0, color: faint(0x80), ellipsis: false, ..TextStyle::default() };
            p.text(tr("None. Use the bell-off button on a notification to mute its app."), RectF { x: r.x + INSET, y: r.y + 58.0, w: (r.w - 2.0 * INSET).max(1.0), h: 35.0 }, &st);
            return;
        }
        let st = TextStyle { size: 12.0, color: WHITE, ..TextStyle::default() };
        for (app, chip) in muted.iter().zip(self.muted_chips(p, r.w)) {
            let chip = RectF { x: r.x + chip.x, y: r.y + chip.y, ..chip };
            p.round_rect(chip, R_CONTROL, faint(0x14));
            p.round_rect_stroke(chip, R_CONTROL, 1.0, faint(0x14));
            let x_btn = RectF { x: chip.x + chip.w - 28.0, w: 28.0, ..chip };
            p.text(app, RectF { x: chip.x + 10.0, w: (chip.w - 40.0).max(0.0), ..chip }, &st);
            widgets::cross(p, &self.ptr, x_btn, 9.0);
            hits.push((x_btn, Hit::Unmute(app.clone())));
        }
    }

    pub(super) fn slider_of(&self, i: usize) -> Option<(&'static str, &'static str, f32, f32, f32)> {
        self.slider_info(i).map(|(table, key, min, max, step, _)| (table, key, min, max, step))
    }

    pub(super) fn slider_info(&self, i: usize) -> Option<(&'static str, &'static str, f32, f32, f32, f32)> {
        let row = self.pages[self.page].rows.get(i)?;
        if !row.control.available(&self.cfg) { return None; }
        match row.control {
            Control::Slider { table, key, min, max, step, get, .. } => Some((table, key, min, max, step, get(&self.cfg))),
            _ => None,
        }
    }
}

/// A tiny island as the logo, the app's name and "Settings".
fn draw_brand(p: &mut Painter) {
    let accent = p.theme.accent;
    p.round_rect(RectF { x: 22.0, y: 30.0, w: 34.0, h: 13.0 }, 6.5, Rgba(0, 0, 0, 0xFF));
    p.circle(49.0, 36.5, 2.6, accent);
    let title = TextStyle { size: 17.0, weight: 700, color: WHITE, ..TextStyle::default() };
    p.text("Deskmate", RectF { x: 66.0, y: 24.0, w: 150.0, h: 24.0 }, &title);
    let sub = TextStyle { size: 11.5, color: faint(0x88), ..TextStyle::default() };
    p.text(tr("Settings"), RectF { x: 66.0, y: 45.0, w: 150.0, h: 16.0 }, &sub);
}

/// The page's title, large, with its one line under it.
fn draw_head(p: &mut Painter, page: &Page, notice: Option<Notice>, x: f32, w: f32) {
    let title = TextStyle { size: 28.0, weight: 700, color: WHITE, ..TextStyle::default() };
    p.text(tr(page.title), RectF { x, y: TITLE_Y, w, h: 38.0 }, &title);
    let line = RectF { x, y: SUBTITLE_Y, w, h: 20.0 };
    if let Some(n) = notice {
        p.text(&n.words(), line, &TextStyle { size: 13.0, weight: 600, color: WHITE, ..TextStyle::default() });
    } else {
        p.text(tr(page.subtitle), line, &TextStyle { size: 13.0, color: faint(0x9A), ..TextStyle::default() });
    }
}

/// A row: without a description, and with one.
const ROW_H: f32 = 50.0;

const ROW_DESC_H: f32 = 64.0;

/// A slider's track, and the room for its value to its left.
const SLIDER_W: f32 = 220.0;

const VALUE_W: f32 = 80.0;

/// Theme cards.
const SWATCH_W: f32 = 104.0;

const SWATCH_GAP: f32 = 14.0;

const SWATCH_STEP: f32 = 76.0;

/// Language chips: from the row's top to the first, their least width and
/// their height, and the step from one line of them to the next.
const LANG_TOP: f32 = 60.0;

const LANG_W: f32 = 130.0;

const LANG_H: f32 = 42.0;

const LANG_GAP: f32 = 10.0;

const LANG_STEP: f32 = LANG_H + LANG_GAP;

fn preview_tint(theme: &config::Theme, island: &config::IslandCfg, closed: bool) -> Rgba {
    let Rgba(r, g, b, opacity) = theme.tint;
    let opaque = theme.backdrop == config::Backdrop::Solid || closed && island.solid;
    Rgba(r, g, b, if opaque { 255 } else { opacity })
}

fn preview_geometry(r: RectF, cfg: &config::IslandCfg) -> ([RectF; 2], [RectF; 2], f32) {
    use crate::layout::{SizeClass, island_size_dip};
    let w = ((r.w - 36.0) * 0.5).max(1.0);
    let h = (r.h - 22.0).max(1.0);
    let slots = [RectF { x: r.x + 12.0, y: r.y + 11.0, w, h }, RectF { x: r.x + 24.0 + w, y: r.y + 11.0, w, h }];
    let sizes = [island_size_dip(cfg, SizeClass::Collapsed), island_size_dip(cfg, SizeClass::Expanded)];
    let float_gap = if cfg.shape == config::Shape::Floating { cfg.top_offset.max(0.0) } else { 0.0 };
    let widest = sizes[0].0.max(sizes[1].0).max(1.0);
    let tallest = sizes[0].1.max(sizes[1].1).max(1.0);
    let scale = ((w - 14.0).max(1.0) / widest).min((h - 12.0).max(1.0) / (tallest + float_gap)).min(1.0);
    let bodies = [0, 1].map(|i| {
        let (iw, ih) = sizes[i];
        RectF { x: slots[i].x + (w - iw * scale) * 0.5, y: slots[i].y + float_gap * scale, w: iw * scale, h: ih * scale }
    });
    (slots, bodies, scale)
}

fn languages_in_row(w: f32) -> usize {
    ((w - 2.0 * INSET + LANG_GAP) / (LANG_W + LANG_GAP)).max(1.0) as usize
}

/// The language row's height in a card this wide.
fn language_height(w: f32) -> f32 {
    LANG_TOP + languages().len().div_ceil(languages_in_row(w)) as f32 * LANG_STEP - LANG_GAP + 20.0
}

/// How many fit side by side in a row this wide.
fn themes_in_row(w: f32) -> usize {
    ((w - 2.0 * INSET + SWATCH_GAP) / (SWATCH_W + SWATCH_GAP)).max(1.0) as usize
}

fn row_height(r: &Row, w: f32, themes: usize) -> f32 {
    match r.control {
        Control::Themes => 66.0 + themes.div_ceil(themes_in_row(w)) as f32 * SWATCH_STEP,
        Control::Muted => 100.0,
        Control::DataFolder => 150.0,
        Control::Updates => 112.0,
        Control::Calendars => calendars::height(feeds::feeds().len()),
        Control::Language => language_height(w),
        _ if r.desc.is_empty() => ROW_H,
        _ => ROW_DESC_H,
    }
}

/// The words of a choice's options, in the current language.
fn labels(options: &[(&'static str, &'static str)]) -> Vec<&'static str> {
    options.iter().map(|(_, l)| tr(l)).collect()
}

/// With Windows' transparency off there is no acrylic: paint a deep
/// background with soft colour glows so the frosted cards still read as glass.
pub(crate) fn aurora(p: &mut Painter, w: f32, h: f32) {
    p.round_rect(RectF { x: 0.0, y: 0.0, w, h }, 0.0, Rgba(0x0E, 0x0E, 0x14, 0xFF));
    let a = p.theme.accent;
    for (cx, cy, r, c) in [
        (w * 0.85, h * 0.10, h * 0.70, Rgba(a.0, a.1, a.2, 0x40)),
        (w * 0.30, h * 1.00, h * 0.80, Rgba(0x8A, 0x3F, 0xFC, 0x55)),
        (w * 0.02, h * 0.15, h * 0.45, Rgba(0xFF, 0x3D, 0x9A, 0x38)),
    ] {
        p.glow(cx, cy, r, c);
    }
}

fn draw_data(p: &mut Painter, ptr: &Pointer, r: RectF, hits: &mut Vec<(RectF, Hit)>) {
    let mono = TextStyle { size: 12.0, color: faint(0xD8), mono: true, ..TextStyle::default() };
    let dir = config::data_dir();
    p.text(&dir.to_string_lossy(), RectF { x: r.x + INSET, y: r.y + 58.0, w: r.w - 2.0 * INSET, h: 18.0 }, &mono);
    draw_buttons(p, ptr, r.x + INSET, r.y + 86.0, [(tr("Open data folder"), Hit::OpenData), (tr("Open config file"), Hit::OpenConfig)], hits);
    let ident = if crate::notifications::listener::has_package_identity() { tr("Notifications: set up") } else { tr("Notifications: not set up yet: see the Notifications tab") };
    let st = TextStyle { size: 11.5, color: faint(0x88), ..TextStyle::default() };
    p.text(ident, RectF { x: r.x + INSET, y: r.y + 124.0, w: r.w - 2.0 * INSET, h: 18.0 }, &st);
}

/// Buttons in a row from `x`; where the next would go.
fn draw_buttons<const N: usize>(p: &mut Painter, ptr: &Pointer, mut x: f32, y: f32, all: [(&str, Hit); N], hits: &mut Vec<(RectF, Hit)>) -> f32 {
    for (label, hit) in all {
        let b = widgets::button(p, ptr, x, y, label);
        hits.push((b, hit));
        x += b.w + 10.0;
    }
    x
}

/// Where things stand (if there is anything to say), and what the button is for.
fn update_words(s: &Status) -> (Option<String>, &'static str, Hit) {
    let check = |words: &str| ((!words.is_empty()).then(|| words.to_string()), tr("Check for updates"), Hit::CheckUpdate);
    match s {
        Status::Unknown if crate::store::STORE => check(tr("Updates come from the Microsoft Store")),
        Status::Unknown => check(""),
        Status::Looking => check(tr("Looking…")),
        Status::Latest => check(tr("This is the newest")),
        Status::Trouble => check(tr("GitHub couldn't be asked")),
        Status::Ready(o) => (Some(trf("{} is ready", &[&o.version])), tr("Install and restart"), Hit::InstallUpdate),
    }
}

fn draw_updates(p: &mut Painter, ptr: &Pointer, r: RectF, status: &Status, hits: &mut Vec<(RectF, Hit)>) {
    let (words, label, hit) = update_words(status);
    let st = TextStyle { size: 12.0, color: faint(0xD8), ..TextStyle::default() };
    let version = trf("Version {}", &[&env!("CARGO_PKG_VERSION")]);
    let line = match words {
        Some(w) => format!("{version} · {w}"),
        None => version,
    };
    p.text(&line, RectF { x: r.x + INSET, y: r.y + 40.0, w: r.w - 2.0 * INSET, h: 18.0 }, &st);
    let x = draw_buttons(p, ptr, r.x + INSET, r.y + 68.0, [(label, hit), (tr("Project page"), Hit::Project)], hits);
    // Only the installed copy can remove itself; the Store's goes through Windows.
    if crate::store::STORE || crate::setup::install::is_installed_here() {
        draw_buttons(p, ptr, x, r.y + 68.0, [(tr("Uninstall"), Hit::Uninstall)], hits);
    }
}

/// What a theme card says: the built-in ones in the current language,
/// one of the user's own as it is named.
pub(super) fn theme_name(name: &str) -> String {
    let builtin = match name {
        config::WALLPAPER_THEME => k!("Wallpaper"),
        "glass" => k!("Glass"),
        "black" => k!("Black"),
        config::BALATRO_THEME => return "Balatro".to_owned(), // proper name, also used by UI Automation
        "graphite" => k!("Graphite"), // explicit custom legacy name only
        "light" => k!("Light"),
        "ocean" => k!("Ocean"),
        "forest" => k!("Forest"),
        "sunset" => k!("Sunset"),
        "rose" => k!("Rose"),
        "violet" => k!("Violet"),
        _ => return capitalise(name),
    };
    tr(builtin).to_string()
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// Where each row starts below the top of the page's content, and how tall
/// it all is: the rows of a card touch, and cards stand `CARD_GAP` apart.
fn scope_room(page: &Page, start: usize) -> f32 {
    // Only mixed/visual pages need scope headings. Theme selection itself
    // already names the active theme. No repeated banners on ordinary pages.
    if !matches!(page.rows[start].control, Control::Themes)
        && page.rows.iter().any(|r| r.control.theme_scoped()) { 23.0 } else { 0.0 }
}

fn scoped_stack(page: &Page, heights: &[f32], cards: &[Range<usize>]) -> (Vec<f32>, f32) {
    stack_with_headers(heights, cards, |i| scope_room(page, i))
}

#[cfg(test)]
fn stack(heights: &[f32], cards: &[Range<usize>]) -> (Vec<f32>, f32) {
    stack_with_headers(heights, cards, |_| 0.0)
}

fn stack_with_headers(heights: &[f32], cards: &[Range<usize>], head: impl Fn(usize) -> f32) -> (Vec<f32>, f32) {
    let mut ys = vec![0.0; heights.len()];
    let mut y = 0.0;
    for (k, card) in cards.iter().enumerate() {
        if k > 0 {
            y += CARD_GAP;
        }
        y += head(card.start);
        for i in card.clone() {
            ys[i] = y;
            y += heights[i];
        }
    }
    (ys, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The window at its first size, less the title bar.
    const W: f32 = START_W;
    const H: f32 = START_H - 32.0;

    fn view(title: &str, ptr: Pointer) -> View {
        let pages = pages();
        let page = pages.iter().position(|p| p.title == title).expect("page");
        let mut v = View { notice: None, pages, page, cfg: Config::default(), scroll: 0.0, nav_scroll: 0.0, measured: Default::default(), drag: None, provider: 0, ptr, size: (W, H) };
        v.clamp_scroll();
        v
    }

    fn drawn(name: &str, v: &View) -> Vec<(RectF, Hit)> {
        let mut hits = Vec::new();
        crate::ui::painter::shot::take(name, W as u32, H as u32, |p| v.draw(p, true, &mut hits));
        hits
    }

    #[test]
    fn balatro_theme_grid_preserves_actions_and_selection() {
        use crate::ui::painter::shot;
        const GRID_W: u32 = 640;
        const GRID_H: u32 = 340;
        const SCALE: f32 = 2.0;
        const STOCK: [&str; 10] = ["wallpaper", "glass", "black", config::BALATRO_THEME,
            "light", "ocean", "forest", "sunset", "rose", "violet"];

        let draw_grid = |name: &str, v: &View| {
            let mut hits = Vec::new();
            let settings = Config::default();
            let px = shot::themed_at(name, GRID_W, GRID_H, SCALE, settings.active_theme(), |p| {
                let grid = RectF { x: 0.0, y: 0.0, w: GRID_W as f32, h: GRID_H as f32 };
                v.draw_themes(p, grid, &mut hits);
            });
            (hits, px)
        };
        let at = |pixels: &[u8], x: f32, y: f32| {
            let i = ((y * SCALE).round() as usize * (GRID_W as f32 * SCALE) as usize
                + (x * SCALE).round() as usize) * 4;
            [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
        };

        let mut v = view("Appearance", Pointer::default());
        let legacy = config::parse("theme = \"graphite\"").unwrap();
        assert_eq!(legacy.theme, config::BALATRO_THEME);
        v.set_cfg(legacy.clone());
        let (hits, migrated_px) = draw_grid("settings-appearance-balatro-grid", &v);
        assert_eq!(hits.len(), STOCK.len());
        for (i, (rect, hit)) in hits.iter().enumerate() {
            assert_eq!(*hit, Hit::Theme(STOCK[i].to_owned()));
            assert!(rect.x >= 0.0 && rect.y >= 0.0 && rect.x + rect.w <= GRID_W as f32 && rect.y + rect.h <= GRID_H as f32);
            assert_eq!((rect.w, rect.h), (SWATCH_W, 62.0));
        }
        let balatro = hits[3].0;
        let selected_pixel = at(&migrated_px, balatro.x + balatro.w / 2.0, balatro.y - 3.5);
        let gold_chip = at(&migrated_px, balatro.x + balatro.w - 18.0, balatro.y + 19.0);
        assert_eq!(gold_chip, [0x6A, 0xAB, 0xD2, 0xFF], "stock tile's gold chip");
        let t = v.cfg.theme_swatch(config::BALATRO_THEME).unwrap();
        assert_eq!(t.tint, Rgba(0x17, 0x1A, 0x29, 0xFF));
        assert_eq!(t.text, Rgba(0xF4, 0xE8, 0xCC, 0xFF));
        assert_eq!(t.accent, Rgba(0xD2, 0xAB, 0x6A, 0xFF));

        // The old on-disk name and newly written name paint exactly the
        // same selected card, at the same position. A different selection
        // moves its real ring without changing any target rectangle.
        let mut canonical = config::parse("theme = \"balatro\"").unwrap();
        // Compare the same wallpaper sample even if an unrelated fixture
        // updates the cached wallpaper palette during a parallel test.
        canonical.themes.insert(config::WALLPAPER_THEME.into(), legacy.themes[config::WALLPAPER_THEME].clone());
        v.set_cfg(canonical);
        let (canonical_hits, canonical_px) = draw_grid("settings-appearance-balatro-canonical-grid", &v);
        assert_eq!(hits, canonical_hits);
        assert_eq!(migrated_px, canonical_px);
        let mut light = legacy.clone();
        light.select_preview_theme("light");
        v.set_cfg(light);
        let (light_hits, light_px) = draw_grid("settings-appearance-balatro-light-selected-grid", &v);
        assert_eq!(hits, light_hits);
        assert_ne!(selected_pixel, at(&light_px, balatro.x + balatro.w / 2.0, balatro.y - 3.5));

        // Synthetic accent, no dependency on the test PC's actual setting.
        // The actual theme still exposes this user's colour; the tile is gold.
        let mut accent = legacy.clone();
        accent.general.windows_accent = true;
        let chosen = Rgba(0x69, 0xB8, 0xEA, 0xFF);
        accent.themes.get_mut(config::BALATRO_THEME).unwrap().accent = chosen;
        assert_eq!(accent.active_theme().accent, chosen);
        v.set_cfg(accent);
        let (accent_hits, accent_px) = draw_grid("settings-appearance-balatro-system-accent-grid", &v);
        assert_eq!(hits, accent_hits);
        assert_eq!(gold_chip, at(&accent_px, balatro.x + balatro.w - 18.0, balatro.y + 19.0));
        let visible = drawn("settings-appearance-balatro-selected", &v);
        let selected = visible.iter().filter(|(_, h)| matches!(h, Hit::Theme(name) if name == config::BALATRO_THEME)).count();
        assert_eq!(selected, 1, "the normal Appearance page exposes the selected theme");
        assert!(!visible.iter().any(|(_, h)| matches!(h, Hit::Theme(name) if name == "graphite")));

        // Explicit custom Graphite remains discoverable and selected by its
        // own exact ID/colour. It is not mistaken for the stock legacy alias.
        let custom = config::parse("theme = \"graphite\"\n[themes.graphite]\ntint = \"#334455\"\naccent = \"#98C4EF\"").unwrap();
        assert_eq!(custom.theme, "graphite");
        v.set_cfg(custom);
        let (custom_hits, custom_px) = draw_grid("settings-appearance-balatro-custom-graphite-grid", &v);
        assert_eq!(custom_hits.len(), STOCK.len() + 1);
        assert_eq!(&custom_hits[..STOCK.len()], &hits);
        let (graphite, hit) = &custom_hits[STOCK.len()];
        assert_eq!(*hit, Hit::Theme("graphite".into()));
        assert_ne!(selected_pixel, at(&custom_px, balatro.x + balatro.w / 2.0, balatro.y - 3.5));
        assert_eq!(selected_pixel, at(&custom_px, graphite.x + graphite.w / 2.0, graphite.y - 3.5));
        assert_eq!(at(&custom_px, graphite.x + graphite.w - 18.0, graphite.y + 19.0), [0xEF, 0xC4, 0x98, 0xFF]);
        let custom_balatro = config::parse("theme = \"balatro\"\n[themes.balatro]\ntint = \"#334455\"\naccent = \"#ABCDEF\"").unwrap();
        assert_eq!(custom_balatro.theme_swatch(config::BALATRO_THEME).unwrap().accent, Rgba(0xAB, 0xCD, 0xEF, 0xFF));
    }

    #[test]
    fn balatro_label_is_the_same_proper_name_in_every_locale() {
        use crate::i18n::{Lang, current, set};
        let previous = current();
        for lang in Lang::ALL {
            set(lang);
            assert_eq!(theme_name(config::BALATRO_THEME), "Balatro");
            assert_eq!(theme_name("graphite"), tr("Graphite"));
            assert_eq!(theme_name("studio custom"), "Studio custom");
        }
        set(previous);
    }

    #[test]
    fn preview_uses_profile_opacity_and_closed_solid_override() {
        use crate::ui::painter::shot;
        let sample = |opacity| config::parse(&format!("theme = \"balatro\"\n[theme_profiles.balatro.island]\nopacity = {opacity}\nsolid = true\n")).unwrap();
        let mut v = view("Appearance", Pointer::default());
        let mut frames = Vec::new();
        for opacity in [40, 80] {
            v.set_cfg(sample(opacity));
            let theme = v.cfg.notch_theme();
            assert_eq!(preview_tint(&theme, &v.cfg.island, false).3, (opacity as f32 * 2.55).round() as u8);
            assert_eq!(preview_tint(&theme, &v.cfg.island, true).3, 255);
            let settings = config::Theme { text: WHITE, subtext: faint(0x9E), accent: v.cfg.active_theme().accent, ..Default::default() };
            frames.push(shot::themed_at(&format!("settings-theme-opacity-{opacity}"), 430, 140, 1.25, &settings, |p|
                v.draw_preview(p, RectF { x: 0.0, y: 0.0, w: 430.0, h: 140.0 })));
        }
        assert_ne!(frames[0], frames[1], "real preview must change when profile opacity changes");
    }

    #[test]
    fn responsive_theme_settings_keep_scope_and_disabled_targets_at_125_percent() {
        use crate::ui::painter::shot;
        let draw = |v: &View, name: &str| {
            let theme = config::Theme { text: WHITE, subtext: faint(0x9E), accent: v.cfg.active_theme().accent, ..Default::default() };
            let mut controls = Vec::new();
            shot::themed_at(name, v.size.0 as u32, v.size.1 as u32, 1.25, &theme, |p| v.draw_controls(p, true, &mut controls));
            let (w, h) = v.size;
            assert!(!controls.is_empty());
            for (rect, hit) in &controls {
                if let Some(r) = v.clip_hit(*rect, hit) {
                    assert!(r.x >= 0.0 && r.y >= 0.0 && r.x + r.w <= w + 0.01 && r.y + r.h <= h + 0.01, "{name}: {hit:?} {r:?}");
                    assert!(r.w > 0.0 && r.h > 0.0);
                }
                if let Hit::Unavailable(i) = hit {
                    assert!(!v.pages[v.page].rows[*i].control.available(&v.cfg));
                    assert!(v.slider_info(*i).is_none(), "disabled row must not accept a slider command");
                }
                assert!(!matches!(hit, Hit::Choice("taskbar", "icon_style" | "marks" | "hover", _)));
            }
            controls
        };
        let mut appearance = view("Appearance", Pointer::default());
        appearance.size = (640.0, 520.0);
        appearance.set_cfg(config::parse("theme = \"balatro\"\n[theme_profiles.balatro.taskbar]\nwindow_effect = \"theme\"\n").unwrap());
        let initial = draw(&appearance, "settings-theme-balatro-narrow-125");
        let (r, h) = initial.iter().find(|(_, h)| matches!(h, Hit::Choice("taskbar", "window_effect", "theme"))).unwrap();
        appearance.reveal(*r, h);
        let motion = draw(&appearance, "settings-theme-balatro-motion-125");
        assert!(motion.iter().any(|(r, h)| matches!(h, Hit::Choice("taskbar", "window_effect", "theme")) && appearance.clip_hit(*r, h).is_some()));
        assert!(motion.iter().any(|(_, h)| matches!(h, Hit::Choice("taskbar", "window_effect", "off"))));
        assert!(!motion.iter().any(|(_, h)| matches!(h, Hit::Choice("taskbar", "window_effect", "casino" | "glide"))));

        // Explicit old fixed style is a truthful read-only caption, even
        // if it currently resolves to the same engine as the theme.
        let cfg = config::parse("theme = \"balatro\"\n[theme_profiles.balatro.taskbar]\nwindow_effect = \"casino\"").unwrap();
        appearance.set_cfg(cfg);
        let row = appearance.pages[appearance.page].rows.iter().find(|r|
            matches!(r.control, Control::Choice { table: "taskbar", key: "window_effect", .. })).unwrap();
        assert!(appearance.row_description(row).contains("Casino"));
        draw(&appearance, "settings-theme-balatro-legacy-motion-125");

        let mut taskbar = view("Taskbar", Pointer::default());
        taskbar.size = (720.0, 520.0);
        taskbar.set_cfg(config::parse("theme = \"light\"\n[taskbar]\nedge = \"bottom\"\n[theme_profiles.light.taskbar]\nshape = \"notch\"\nzoom = false\n").unwrap());
        let controls = draw(&taskbar, "settings-theme-light-dock-125");
        for key in ["gap", "zoom_size", "vertical_align"] {
            let i = taskbar.pages[taskbar.page].rows.iter().position(|r| match r.control {
                Control::Choice { table: "taskbar", key: k, .. } | Control::Slider { table: "taskbar", key: k, .. } => k == key,
                _ => false,
            }).unwrap();
            assert!(controls.iter().any(|(_, h)| *h == Hit::Unavailable(i)), "{key}");
        }
        let size = taskbar.pages[taskbar.page].rows.iter().position(|r| matches!(r.control, Control::Slider { table: "taskbar", key: "height", .. })).unwrap();
        assert!(controls.iter().any(|(_, h)| matches!(h, Hit::Slider(i, _) if *i == size)));
        let mut enabled = taskbar.cfg.clone();
        enabled.taskbar.zoom = true;
        enabled.taskbar.shape = config::BarShape::Island;
        taskbar.set_cfg(enabled);
        let controls = draw(&taskbar, "settings-theme-light-dock-enabled-125");
        for key in ["gap", "zoom_size"] {
            let i = taskbar.pages[taskbar.page].rows.iter().position(|r|
                matches!(r.control, Control::Slider { table: "taskbar", key: k, .. } if k == key)).unwrap();
            assert!(controls.iter().any(|(_, h)| matches!(h, Hit::Slider(index, _) if *index == i)));
        }

        let name = "My exceptionally long custom theme name for the narrow settings preview";
        let mut general = view("General", Pointer::default());
        general.size = (640.0, 520.0);
        general.set_cfg(config::parse(&format!("theme = {}\n[themes.{}]\ntint = \"#334455\"", crate::settings::edit::toml_string(name), crate::settings::edit::toml_string(name))).unwrap());
        let general_controls = draw(&general, "settings-theme-custom-general-125");
        let scoped = general.pages[general.page].rows.iter().position(|r| r.control.theme_scoped()).unwrap();
        let (r, h) = general_controls.iter().find(|(_, h)| matches!(h, Hit::Slider(i, _) | Hit::Unavailable(i) if *i == scoped)).unwrap();
        general.reveal(*r, h);
        draw(&general, "settings-theme-custom-general-scope-125");
    }

    #[test]
    fn every_page_draws_inside_the_window() {
        for page in pages() {
            let hits = drawn("settings-any", &view(page.title, Pointer::default()));
            assert!(hits.iter().any(|(_, h)| !matches!(h, Hit::Nav(_))), "{}", page.title);
            for (r, h) in &hits {
                assert!(r.x >= 0.0 && r.x + r.w <= W && r.y + r.h > 0.0, "{}: {h:?} at {r:?}", page.title);
            }
        }
    }

    #[test]
    fn scroll_clips_hits_but_keyboard_can_reveal_them() {
        let mut v = view("General", Pointer::default());
        let hit = Hit::Toggle("general", "start_with_windows", true);
        let r = RectF { x: SIDEBAR_W + 10.0, y: TOP - 18.0, w: 120.0, h: 50.0 };
        assert!(r.contains(r.x + 8.0, TOP - 8.0));
        let clipped = v.clip_hit(r, &hit).expect("partly visible");
        assert!(!clipped.contains(r.x + 8.0, TOP - 8.0));
        assert!(clipped.contains(r.x + 8.0, TOP + 8.0));
        let offscreen = RectF { y: H + 31.0, ..r };
        assert!(v.clip_hit(offscreen, &hit).is_none());
        v.reveal(offscreen, &hit);
        assert_eq!(v.scroll, 81.0);
        assert!(v.clip_hit(RectF { y: offscreen.y - v.scroll, ..offscreen }, &hit).is_some());
    }

    #[test]
    fn a_switch_flips_from_anywhere_on_its_row() {
        let hits = drawn("settings-general", &view("General", Pointer::default()));
        let (r, _) = hits.iter().find(|(_, h)| matches!(h, Hit::Toggle("general", "start_with_windows", _))).expect("switch row");
        assert!(r.w > W - SIDEBAR_W - 2.0 * PAD - 1.0 && r.h >= ROW_H, "{r:?}");
    }

    /// Run with NP_SHOTS set to look at them.
    /// Long and non-Latin text in the Settings window. Run alone with NP_SHOTS
    /// set: it changes the app's language while it draws.
    /// The Tabs page with a tab order of the user's own.
    #[test]
    #[ignore = "a picture of ordering the tabs"]
    fn picture_settings_tab_order() {
        let mut v = view("Tabs", Pointer::default());
        let mut cfg = Config::default();
        cfg.panels = ["clipboard", "music", "notes", "calendar"].map(String::from).to_vec();
        v.set_cfg(cfg);
        let hits = drawn("settings-tab-order", &v);
        assert!(hits.iter().any(|(_, h)| matches!(h, Hit::MoveTab("clipboard", 1))));
        assert!(!hits.iter().any(|(_, h)| matches!(h, Hit::MoveTab("clipboard", -1))), "the first can't go up");
    }

    #[test]
    #[ignore]
    fn picture_settings_languages() {
        use crate::i18n::{Lang, set};
        for (lang, name) in [(Lang::Ja, "ja"), (Lang::Hi, "hi"), (Lang::De, "de"), (Lang::Ru, "ru"), (Lang::ZhCn, "zh"), (Lang::Ko, "ko")] {
            set(lang);
            drawn(&format!("settings-taskbar-{name}"), &view("Taskbar", Pointer::default()));
        }
        set(Lang::En);
    }

    #[test]
    #[ignore = "pictures to look at"]
    fn picture_settings() {
        let at = |x: f32, y: f32| Pointer { at: Some((x, y)), down: false };
        drawn("settings-general", &view("General", at(600.0, 140.0)));
        let mut language = view("General", at(560.0, 560.0));
        language.scroll = f32::MAX;
        language.clamp_scroll();
        drawn("settings-language", &language);
        drawn("settings-appearance", &view("Appearance", at(120.0, 98.0)));
        drawn("settings-taskbar", &view("Taskbar", Pointer { at: Some((697.0, 282.0)), down: true }));
        drawn("settings-tabs", &view("Tabs", at(780.0, 190.0)));
        drawn("settings-data", &view("Data & about", at(330.0, 205.0)));
        drawn("settings-calendar", &view("Calendar", Pointer::default()));
        let mut narrow = view("Taskbar", at(330.0, 210.0));
        narrow.size = (MIN_W, MIN_H - 32.0);
        let mut hits = Vec::new();
        crate::ui::painter::shot::take("settings-narrow", MIN_W as u32, (MIN_H - 32.0) as u32, |p| narrow.draw(p, true, &mut hits));
        // The dock's look, at the narrowest: its longest descriptions.
        narrow.scroll = 1150.0;
        narrow.clamp_scroll();
        crate::ui::painter::shot::take("settings-narrow-look", MIN_W as u32, (MIN_H - 32.0) as u32, |p| narrow.draw(p, true, &mut hits));
    }

    #[test]
    fn appearance_previews_share_one_scale_and_stay_within_their_swatches() {
        use crate::{
            config::Shape,
            layout::{SizeClass, island_size_dip},
        };
        for w in [320.0, 480.0, 640.0, 820.0] {
            for shape in [Shape::Hanging, Shape::Floating] {
                let cfg = config::IslandCfg { shape, collapsed_w: 320.0, expanded_w: 800.0, expanded_h: 200.0, top_offset: 70.0, ..Default::default() };
                let bounds = RectF { x: 14.0, y: 22.0, w, h: PREVIEW_H };
                let (slots, bodies, scale) = preview_geometry(bounds, &cfg);
                assert!(slots[0].x + slots[0].w < slots[1].x && scale > 0.0);
                for i in 0..2 {
                    let slot = slots[i];
                    let body = bodies[i];
                    assert!(slot.x >= bounds.x && slot.x + slot.w <= bounds.x + bounds.w);
                    assert!(body.x >= slot.x && body.x + body.w <= slot.x + slot.w + 0.01);
                    assert!(body.y >= slot.y && body.y + body.h <= slot.y + slot.h + 0.01);
                    let kind = if i == 0 { SizeClass::Collapsed } else { SizeClass::Expanded };
                    let (w, h) = island_size_dip(&cfg, kind);
                    assert!((body.w / w - scale).abs() < 0.001 && (body.h / h - scale).abs() < 0.001);
                    assert_eq!(body.y > slot.y, shape == Shape::Floating);
                }
            }
        }
    }

    #[test]
    #[ignore = "synthetic WARP fixtures; writes NP_SHOTS, temporarily changes locale"]
    fn picture_settings_responsive() {
        use crate::{
            i18n::{Lang, set},
            ui::painter::shot,
        };
        for (language, suffix) in [(Lang::En, "en"), (Lang::De, "de"), (Lang::Ru, "ru")] {
            set(language);
            let mut v = view("Taskbar", Pointer::default());
            v.size = (780.0, 490.0);
            let mut hits = Vec::new();
            shot::take(&format!("settings-responsive-taskbar-{suffix}"), 780, 490, |p| {
                let row = &v.pages[v.page].rows[0];
                let metrics = v.row_metrics(p, row, v.content_w());
                let one_line = p.text_width(tr(row.desc), &description_style());
                assert!(metrics.desc_h > 14.0 && metrics.height >= metrics.text_h() + 16.0, "{suffix}");
                if one_line.ceil() > metrics.text_w {
                    assert!(metrics.desc_h > 24.0, "{suffix}: long recovery help must wrap");
                }
                v.draw(p, true, &mut hits);
            });
            let recovery = hits.iter().find(|(_, h)| matches!(h, Hit::Toggle("taskbar", "enabled", _))).unwrap();
            assert!(recovery.0.y >= TOP && recovery.0.y + recovery.0.h <= v.size.1);
        }
        set(Lang::En);
        let mut v = view("Appearance", Pointer::default());
        v.size = (625.0, 480.0);
        for (suffix, theme, shape, solid) in [("glass-hanging", "glass", config::Shape::Hanging, false), ("light-floating-solid", "light", config::Shape::Floating, true)] {
            let mut cfg = Config::default();
            cfg.select_preview_theme(theme);
            cfg.island.shape = shape;
            cfg.island.solid = solid;
            cfg.island.expanded_w = 800.0;
            cfg.island.expanded_h = 200.0;
            cfg.island.collapsed_w = 320.0;
            cfg.island.top_offset = 48.0;
            v.set_cfg(cfg);
            shot::take(&format!("settings-responsive-{suffix}"), 625, 480, |p| v.draw(p, true, &mut Vec::new()));
        }
        let mut v = view("Notifications", Pointer::default());
        v.size = (625.0, 480.0);
        let mut cfg = Config::default();
        cfg.notifications.muted_apps = [
            "Notification Source 1",
            "Notification Source 2",
            "Extraordinarily long application name for fitting".repeat(4).as_str(),
            "Notification Source 4",
            "Notification Source 5",
        ]
        .map(String::from)
        .to_vec();
        v.set_cfg(cfg);
        shot::take("settings-responsive-muted", 625, 480, |p| {
            let mut hits = Vec::new();
            v.draw_controls(p, true, &mut hits);
            let xs: Vec<_> = hits.iter().filter_map(|(r, h)| matches!(h, Hit::Unmute(_)).then_some(*r)).collect();
            assert_eq!(xs.len(), 5);
            assert!(xs.iter().all(|r| r.w == 28.0 && r.h == 28.0 && r.x + r.w < v.size.0));
            assert!(xs.first().unwrap().y < xs.last().unwrap().y);
        });
    }

    #[test]
    fn rows_of_a_card_touch_and_cards_stand_apart() {
        let (ys, total) = stack(&[50.0, 64.0, 50.0, 120.0], &[0..2, 2..3, 3..4]);
        assert_eq!(ys, [0.0, 50.0, 114.0 + CARD_GAP, 164.0 + 2.0 * CARD_GAP]);
        assert_eq!(total, 284.0 + 2.0 * CARD_GAP);
        assert_eq!(stack(&[], &[]), (vec![], 0.0));
    }

    #[test]
    fn the_pointer_is_over_the_topmost_thing() {
        let a = RectF { x: 0.0, y: 0.0, w: 100.0, h: 40.0 };
        let b = RectF { x: 60.0, y: 10.0, w: 20.0, h: 20.0 };
        let hits = [(a, Hit::Nav(0)), (b, Hit::OpenData)];
        assert_eq!(under(&hits, Some((70.0, 20.0))), Some(b));
        assert_eq!(under(&hits, Some((10.0, 20.0))), Some(a));
        assert_eq!(under(&hits, Some((10.0, 50.0))), None);
        assert_eq!(under(&hits, None), None);
    }
}
