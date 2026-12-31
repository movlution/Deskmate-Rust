//! Behavior of the island, including transitions, click routing and timer isolation.

use super::notices::app_of_popup;
use super::*;
use crate::config::Rgba;

fn notice(aumid: &str) -> PopupKind {
    PopupKind::Notification { id: 1, at_ms: 0, app: "App".into(), title: "Hi".into(), body: String::new(), aumid: aumid.into() }
}

#[test]
fn a_notification_showing_opens_the_island_on_its_tab() {
    let ids = [PanelId::Music, PanelId::Notifications];
    assert_eq!(tab_on_open(Some(&notice("a.b")), &ids, 0), 1);
    assert_eq!(tab_on_open(Some(&PopupKind::Error("x".into())), &ids, 0), 0, "other popups keep the tab");
    assert_eq!(tab_on_open(None, &ids, 0), 0);
    assert_eq!(tab_on_open(Some(&notice("a.b")), &[PanelId::Music], 0), 0, "no tab to show it in");
}

#[test]
fn a_click_on_a_notification_opens_the_app_it_came_from() {
    assert_eq!(app_of_popup(Some(&notice("com.squirrel.Discord.Discord"))), Some("com.squirrel.Discord.Discord"));
    assert_eq!(app_of_popup(Some(&notice(""))), None, "nothing known to open");
    assert_eq!(app_of_popup(Some(&PopupKind::Error("x".into()))), None);
    assert_eq!(app_of_popup(None), None);
}

#[test]
fn controls_hover_only_highlights_like_other_tabs() {
    let cfg = Config::default();
    let order = panel_ids(&cfg);
    for (w, h) in [(520, 200), (560, 260)] {
        let shoulder = crate::layout::shoulder_snapped_dip(&cfg.island, SizeClass::Expanded, 1.0);
        let full = RectF { x: shoulder, y: 0.0, w: w as f32 - 2.0 * shoulder, h: h as f32 };
        for (slug, hovered, focus) in
            [("controls", PanelId::Controls, None), ("sibling", PanelId::Calendar, None), ("keyboard-reference", PanelId::Controls, Some(Action::SelectTab(PanelId::Controls)))]
        {
            crate::ui::painter::shot::themed(&format!("notch-hover-title-{slug}-{w}"), w, h, &cfg.themes["glass"], |p| {
                let mut hits = Vec::new();
                let area = draw_tabs(p, full, &order, PanelId::Notes, &mut hits);
                p.text("Sample note", RectF { h: 28.0, ..area }, &TextStyle { color: p.theme.text, ..TextStyle::default() });
                let tab = hits.iter().find(|hit| hit.action == Action::SelectTab(hovered)).unwrap();
                let mark = messages::notch_hover_mark(&hits, tab.rect.x + tab.rect.w / 2.0, tab.rect.y + tab.rect.h / 2.0).unwrap();
                assert_eq!(mark.rect, tab.rect);
                assert_eq!(mark.radius, TAB_HOVER_RADIUS);
                p.round_rect(mark.rect, mark.radius, mark.ink(p.theme));
                assert_eq!(draw_notch_keyboard_title(p, full, area, PanelId::Notes, &hits, focus.as_ref()), focus.is_some());
                assert!(messages::notch_hover_mark(&hits, full.x + 20.0, full.y + 16.0).is_none(), "the header's text is not itself a hover target");
            });
        }
    }
}

#[test]
#[ignore = "synthetic Direct2D capture of the actual Notch target and painter paths"]
fn quick_controls_feedback_stays_on_its_tile_face() {
    use crate::controls::{
        panel::ControlsPanel,
        tiles::{CtlAction, TileId},
    };
    use crate::ui::painter::shot;
    let cfg = Config::default();
    let order = panel_ids(&cfg);
    let center = |r: RectF| (r.x + r.w * 0.5, r.y + r.h * 0.5);
    let inside = |a: RectF, b: RectF| a.x >= b.x && a.y >= b.y && a.x + a.w <= b.x + b.w + 0.01 && a.y + a.h <= b.y + b.h + 0.01;
    let steps = [
        ("wifi-details", CtlAction::More(TileId::Wifi)),
        ("wifi-toggle", CtlAction::Toggle(TileId::Wifi)),
        ("bluetooth-details", CtlAction::More(TileId::Bluetooth)),
        ("bluetooth-toggle", CtlAction::Toggle(TileId::Bluetooth)),
        ("neighbor-airplane", CtlAction::Toggle(TileId::Airplane)),
    ];
    for (w, h) in [(520, 200), (560, 260)] {
        let shoulder = crate::layout::shoulder_snapped_dip(&cfg.island, SizeClass::Expanded, 1.0);
        let full = RectF { x: shoulder, y: 0.0, w: w as f32 - shoulder * 2.0, h: h as f32 };
        for theme_name in ["glass", "light"] {
            let theme = &cfg.themes[theme_name];
            let mut panel = ControlsPanel::for_tile_feedback_picture();
            let mut hits = Vec::new();
            let label = |tag: &str| format!("controls-feedback-{theme_name}-{w}-{tag}");
            let paint_panel = |p: &mut Painter, panel: &mut ControlsPanel, hits: &mut Vec<HitRegion>| {
                let body = draw_tabs(p, full, &order, PanelId::Controls, hits);
                panel.draw(p, body, hits);
            };
            shot::themed(&label("idle"), w, h, theme, |p| paint_panel(p, &mut panel, &mut hits));
            let target = |action: CtlAction| hits.iter().find(|hit| hit.action == Action::Ctl(action.clone())).unwrap();
            let mut previous = None::<RectF>;
            for (slug, action) in &steps {
                let hit = target(action.clone());
                let (x, y) = center(hit.rect);
                let mark = messages::notch_hover_mark(&hits, x, y).unwrap();
                assert!(inside(mark.rect, hit.rect));
                assert!(mark.rect.h == 2.0 && mark.rect.w <= 18.0);
                assert!(hit.rect.w >= 36.0 && hit.rect.h >= 45.0);
                assert_eq!(messages::notch_pressed_mark(&hits, hit).rect, mark.rect);
                assert_eq!(messages::notch_hover_mark(&hits, x, hit.rect.y + hit.rect.h - 1.0).unwrap().rect, mark.rect);
                assert!(previous.is_none_or(|r| r != mark.rect), "moving to a different action moves its own mark");
                previous = Some(mark.rect);
                shot::themed(&label(slug), w, h, theme, |p| {
                    // The live compositor places the mark below the D2D content, too.
                    p.round_rect(mark.rect, mark.radius, mark.ink(p.theme));
                    paint_panel(p, &mut panel, &mut Vec::new());
                });
            }
            for id in [TileId::Wifi, TileId::Bluetooth] {
                let toggle = target(CtlAction::Toggle(id));
                let detail = target(CtlAction::More(id));
                assert!(toggle.rect.x + toggle.rect.w <= detail.rect.x + 0.01);
                for (tag, hit) in [("toggle", toggle), ("details", detail)] {
                    let face = messages::notch_focus_face(&hits, hit);
                    assert!(inside(face, hit.rect));
                    shot::themed(&label(&format!("key-{id:?}-{tag}")), w, h, theme, |p| {
                        paint_panel(p, &mut panel, &mut Vec::new());
                        p.round_rect_stroke(face, 6.0, 2.0, p.theme.text);
                    });
                }
            }
            assert!(messages::notch_hover_mark(&hits, full.x + full.w + 1.0, full.y + full.h + 1.0).is_none());
            shot::themed(&label("leave"), w, h, theme, |p| paint_panel(p, &mut panel, &mut Vec::new()));
        }
    }
}

#[test]
fn choosing_windows_quick_settings_keeps_the_notch_controls_tab() {
    use crate::config::BatteryOpens;
    let mut cfg = Config::default();
    assert!(panel_ids(&cfg).contains(&PanelId::Controls));
    cfg.taskbar.battery = BatteryOpens::Windows;
    // With the dock off, the battery button isn't there: the tab stays.
    assert!(panel_ids(&cfg).contains(&PanelId::Controls));
    cfg.taskbar.enabled = true;
    let ids = panel_ids(&cfg);
    assert!(ids.contains(&PanelId::Controls));
    assert_eq!(ids, panel_ids(&Config::default()));
}

#[test]
fn a_solid_closed_island_hides_what_is_behind_but_the_open_one_stays_glass() {
    use crate::config::{Backdrop, Rgba, Theme};
    for size in [SizeClass::Slim, SizeClass::Idle, SizeClass::Collapsed] {
        assert!(solid_closed(true, size));
        assert!(!solid_closed(false, size));
    }
    assert!(!solid_closed(true, SizeClass::Expanded));
    let glass = Theme { tint: Rgba(0x20, 0x30, 0x40, 0x80), ..Theme::default() };
    let s = solid_of(glass.clone());
    assert_eq!((s.backdrop, s.tint), (Backdrop::Solid, Rgba(0x20, 0x30, 0x40, 0xFF)));
    assert_eq!(s.text, glass.text);
}

#[test]
fn the_music_colour_is_on_the_closed_island_only() {
    let c = Some(Rgba(250, 250, 250, 255));
    for size in [SizeClass::Slim, SizeClass::Idle, SizeClass::Collapsed, SizeClass::Level, SizeClass::Popup] {
        assert_eq!(music_colour(c, true, size), c, "{size:?}");
    }
    assert_eq!(music_colour(c, true, SizeClass::Expanded), None, "open, the text must stay easy to read");
    assert_eq!(music_colour(c, false, SizeClass::Collapsed), None, "not chosen");
    assert_eq!(music_colour(None, true, SizeClass::Collapsed), None);
}

#[test]
fn notch_opened_from_the_dock_waits_for_the_pointer() {
    assert!(held_open(Some(6_000), 1_000));
    assert!(!held_open(Some(6_000), 6_000));
    assert!(!held_open(None, 1_000));
}

#[test]
fn the_calendar_stands_in_for_silent_music_only() {
    let (m, c) = (Some(0), Some(1));
    assert_eq!(first_tab(0, m, c, false, false), (1, true));
    assert_eq!(first_tab(1, m, c, true, true), (0, false));
    // Picked by hand, it stays; other tabs always do.
    assert_eq!(first_tab(1, m, c, true, false), (1, false));
    assert_eq!(first_tab(4, m, c, false, false), (4, false));
    assert_eq!(first_tab(0, m, None, false, false), (0, false));
}

#[test]
fn battery_opens_the_notch_tab_or_windows_quick_settings() {
    assert_eq!(controls_action(true), ControlsAction::Notch);
    assert_eq!(controls_action(false), ControlsAction::WindowsQuickSettings);
}

#[test]
fn characters_that_come_in_two_are_put_together() {
    let mut half = None;
    assert_eq!(joined(&mut half, u16::from(b'a')), Some('a'));
    assert_eq!(joined(&mut half, 0xD83D), None);
    assert_eq!(joined(&mut half, 0xDC4D), Some('👍'));
    assert_eq!(joined(&mut half, 0xD83D), None);
    assert_eq!(joined(&mut half, u16::from(b'b')), Some('b'));
    assert_eq!(joined(&mut half, 0xDC4D), None);
}

#[test]
fn slim_line_redraws_when_the_music_colour_changes() {
    let (a, b) = (Some(Rgba(1, 2, 3, 255)), Some(Rgba(9, 9, 9, 255)));
    assert!(needs_redraw(SizeClass::Slim, true, a, b));
    assert!(needs_redraw(SizeClass::Slim, true, None, a));
    assert!(!needs_redraw(SizeClass::Slim, true, a, a));
    assert!(needs_redraw(SizeClass::Collapsed, true, a, a));
    assert!(!needs_redraw(SizeClass::Expanded, false, a, b));
}

#[test]
fn closing_transition_suppresses_panel_redraw_until_content_settles() {
    let a = Some(Rgba(1, 2, 3, 255));
    assert!(!should_redraw_panel_update(false, false, SizeClass::Collapsed, true, a, a));
    assert!(!should_redraw_panel_update(false, false, SizeClass::Idle, true, None, None));
    assert!(!should_redraw_panel_update(true, true, SizeClass::Collapsed, true, a, a));
    assert!(should_redraw_panel_update(true, false, SizeClass::Collapsed, true, a, a));
    assert!(!should_redraw_surface(false, false));
    assert!(!should_redraw_surface(true, true));
    assert!(should_redraw_surface(true, false));
}

#[test]
fn tabs_only_switch_while_expanded() {
    for size in SizeClass::ALL {
        assert_eq!(can_select_tab(size), size == SizeClass::Expanded, "{size:?}");
    }
}

#[test]
fn the_closed_picture_and_bars_shrink_with_a_low_island() {
    assert_eq!(live_sizes(34.0), (LIVE_ART, LIVE_BARS_H));
    assert_eq!(live_sizes(18.0), (12.0, 8.0));
}

#[test]
fn a_press_opens_the_closed_island_only_when_it_opens_on_click() {
    for size in SizeClass::ALL {
        assert_eq!(press_opens(OpenOn::Click, size, false), size != SizeClass::Expanded, "{size:?}");
        assert!(!press_opens(OpenOn::Hover, size, false), "{size:?}");
        assert!(!press_opens(OpenOn::Click, size, true), "{size:?}");
    }
}

#[test]
fn panel_interaction_requires_expanded_and_shown_content() {
    for size in SizeClass::ALL {
        assert_eq!(can_interact_with_panel(size, true), size == SizeClass::Expanded, "{size:?}");
        assert!(!can_interact_with_panel(size, false), "{size:?}");
    }
}

#[test]
fn closed_island_only_opens_tabs_when_visible_and_unpaused() {
    assert!(can_open_tab(false, Presence::Normal));
    assert!(can_open_tab(false, Presence::Slim));
    assert!(!can_open_tab(true, Presence::Normal));
    assert!(!can_open_tab(false, Presence::Hidden));
    assert!(!can_open_tab(true, Presence::Hidden));
}

#[test]
fn clicks_are_gated_by_state_and_closing_transition() {
    use crate::notifications::panel::NotifAction;
    let key = crate::notifications::store::NotifItem { id: 7, at_ms: 1, aumid: "QA.App".into(), app: "QA".into(), title: "test".into(), body: "test".into() }.key();
    let notif = Action::Notif(NotifAction::Open(key));
    let tab_search = Action::SelectTab(PanelId::Search);
    let focus_search = Action::Search(SearchAction::Focus);
    let update = Action::Update;

    // Expanded & shown: panel clicks work, including Notifications panel items.
    assert_eq!(classify_click(SizeClass::Expanded, true, &tab_search), ClickTarget::Panel);
    assert_eq!(classify_click(SizeClass::Expanded, true, &focus_search), ClickTarget::Panel);
    assert_eq!(classify_click(SizeClass::Expanded, true, &update), ClickTarget::Panel);
    assert_eq!(classify_click(SizeClass::Expanded, true, &notif), ClickTarget::Panel);

    // Active notification popup: only NotifAction::Open triggers popup activation.
    assert_eq!(classify_click(SizeClass::Popup, true, &notif), ClickTarget::PopupNotif(key));
    assert_eq!(classify_click(SizeClass::Popup, true, &tab_search), ClickTarget::Ignore);

    // During closing transition (content_shown == false) or other closed sizes: stale hits are ignored.
    for size in SizeClass::ALL {
        assert_eq!(classify_click(size, false, &notif), ClickTarget::Ignore, "{size:?}");
        assert_eq!(classify_click(size, false, &tab_search), ClickTarget::Ignore, "{size:?}");
        assert_eq!(classify_click(size, false, &focus_search), ClickTarget::Ignore, "{size:?}");
        assert_eq!(classify_click(size, false, &update), ClickTarget::Ignore, "{size:?}");
    }
    for size in [SizeClass::Slim, SizeClass::Idle, SizeClass::Collapsed, SizeClass::Level] {
        assert_eq!(classify_click(size, true, &notif), ClickTarget::Ignore, "{size:?}");
        assert_eq!(classify_click(size, true, &tab_search), ClickTarget::Ignore, "{size:?}");
    }
}

#[test]
fn shape_of_snaps_hanging_shoulders_to_whole_pixels() {
    let cfg = crate::config::IslandCfg::default();
    for scale in [1.0, 1.1, 1.25, 1.33, 1.5, 1.75] {
        let (_, edge, sh) = shape_of(&cfg, SizeClass::Collapsed, scale);
        assert_eq!(edge, Some(crate::render::shoulder::Edge::Top));
        assert!((sh - sh.round()).abs() < 1e-3, "scale {scale}: shoulder {sh}");
    }
    assert_eq!(shape_of(&cfg, SizeClass::Slim, 1.25).2, 0.0);
}

#[test]
fn overlay_timer_ids_are_distinct() {
    let ids = [
        crate::window::cursor::TIMER,
        TIMER_COLLAPSE,
        TIMER_POLL,
        TIMER_POPUP,
        TIMER_TICK,
        TIMER_CLIP,
        TIMER_IDLE,
        TIMER_DAILY,
        TIMER_PREVIEW,
        TIMER_SHOT,
        TIMER_KEYS,
        TIMER_SETTLE,
        TIMER_DWELL,
        TIMER_CONTENT,
        TIMER_SWITCH,
        TIMER_FRAMES,
        TIMER_CONFIG_RETRY,
        TIMER_EVENT_RETRY,
        TIMER_CLICK_OPEN_RETRY,
        TIMER_ALT_TAB,
        TIMER_KEYHOOK_SETTLE,
    ];
    let unique: std::collections::HashSet<usize> = ids.iter().copied().collect();
    assert_eq!(unique.len(), ids.len(), "duplicate overlay HWND timer IDs");
    assert!(ids.iter().all(|&id| id != 0), "Win32 timer IDs must be non-zero");
}

#[test]
#[ignore = "a picture for the README"]
fn picture_closed() {
    let theme = crate::config::Theme::default();
    crate::ui::painter::shot::clear("closed", 160, 30, |p| draw_idle(p, RectF { x: 0.0, y: 0.0, w: 160.0, h: 30.0 }, &theme, None, None, &clock::clock_text().0, None));
}
