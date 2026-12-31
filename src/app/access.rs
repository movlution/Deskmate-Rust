//! Notch accessibility binds published names and coordinates to the same
//! current actions used by mouse and keyboard, without exposing record text.

use super::*;
use crate::calendar::panel::CalAction;
use crate::clipboard::{panel::ClipAction, store::ClipKind};
use crate::controls::tiles::{CtlAction, Slider, TileId};
use crate::notes::panel::NoteAction;
use crate::notifications::panel::NotifAction;
use crate::widgets::panel::WidgetAction;
use crate::window::notch_access::{Control, Input, Role};

fn named(action: &Action, active: PanelId, index: Option<usize>, level: Option<f32>) -> Option<(String, Role)> {
    let plain = |key| Some((tr(key).to_owned(), Role::Button));
    let field = |key| Some((tr(key).to_owned(), Role::Edit));
    let numbered = |key| Some((with_index(tr(key), index), Role::Button));
    let range = |key| level.filter(|v| v.is_finite()).map(|v| (tr(key).to_owned(), Role::Range(f64::from(v.clamp(0.0, 1.0)) * 100.0)));
    match action {
        Action::SelectTab(id) => Some((tr(id.title()).into(), Role::Tab { selected: *id == active })),
        Action::Update => plain("Update"),
        Action::Assistant(crate::ai::panel::Command::Field(_)) => field("AI"),
        Action::Ai(_) | Action::Assistant(_) => plain("AI"),
        Action::Todo(todo) => {
            use crate::todo::panel::TodoAction;
            match todo {
                TodoAction::Write => field(k!("Add a task, e.g. Pay rent friday")),
                TodoAction::OpenFull => plain(k!("Open full Todo window")),
                TodoAction::Search => field(k!("Search")),
                TodoAction::Add => plain(k!("Add")),
                TodoAction::ClearSearch => plain(k!("Clear")),
                TodoAction::Due(day) => plain(day.label()),
                TodoAction::Undo => plain(k!("Undo")),
                TodoAction::Filter(filter) => Some((format!("{} · {}", tr("Filter"), tr(filter.label())), Role::Button)),
                TodoAction::Edit(_, _) => numbered(k!("Edit")),
                TodoAction::FocusEdit => field(k!("Edit")),
                TodoAction::CancelEdit => plain(k!("Cancel")),
                TodoAction::Toggle(_, done) => numbered(if *done { k!("Mark task incomplete") } else { k!("Mark task complete") }),
                TodoAction::Remove(_, _) => numbered(k!("Remove")),
                TodoAction::ShowDone => plain(k!("Todo")),
                TodoAction::ClearDone => plain(k!("Clear")),
                TodoAction::Retry => plain(k!("Retry")),
            }
        }
        Action::Note(NoteAction::Search) => field(k!("Search")),
        Action::Note(NoteAction::ClearSearch) => plain(k!("Clear")),
        Action::Note(NoteAction::New) => plain("New note"),
        Action::Note(NoteAction::FocusEdit) => field("Write something down…"),
        Action::Note(NoteAction::OpenFull) => plain(k!("Open full Notes window")),
        Action::Note(NoteAction::ShowPreview) => plain(k!("Preview")),
        Action::Note(NoteAction::ShowEditor) => plain(k!("Edit")),
        Action::Note(NoteAction::Format(kind)) => Some((crate::notes::panel::format_label(*kind).to_owned(), Role::Button)),
        Action::Note(NoteAction::SlashSelect { command, .. }) => plain(command.label_key()),
        Action::Note(NoteAction::OpenWebLink { .. } | NoteAction::MarkdownLink { .. }) => plain(k!("Open link")),
        Action::Note(NoteAction::ToggleChecklist { checked, .. } | NoteAction::MarkdownTask { checked, .. }) => {
            numbered(if *checked { k!("Mark task incomplete") } else { k!("Mark task complete") })
        }
        Action::Note(NoteAction::Open(i)) => Some((with_index(&trf("Open {}", &[&tr("Notes")]), Some(i + 1)), Role::Button)),
        Action::Note(NoteAction::Delete) => plain(k!("Delete note")),
        Action::Note(NoteAction::RetrySave) | Action::Clip(ClipAction::RetrySave) => plain("Retry"),
        Action::Note(NoteAction::ImportRecovery) => plain("Import"),
        Action::Clip(ClipAction::Tab(kind)) => plain(match kind {
            None => "All",
            Some(ClipKind::Text) => "Text",
            Some(ClipKind::Link) => "Links",
            Some(ClipKind::Image) => "Images",
            Some(ClipKind::Files) => "Files",
        }),
        Action::Clip(ClipAction::FocusSearch) | Action::Search(SearchAction::Focus) => field("Search"),
        Action::Clip(ClipAction::Copy(_)) => numbered(k!("Copy clipboard item")),
        Action::Clip(ClipAction::Pin(_, true)) => numbered(k!("Pin clipboard item")),
        Action::Clip(ClipAction::Pin(_, false)) => numbered(k!("Unpin clipboard item")),
        Action::Clip(ClipAction::Delete(_)) => numbered(k!("Remove clipboard item")),
        Action::Clip(ClipAction::ClearUnpinned) => plain("Clear unpinned?"),
        Action::Clip(ClipAction::TogglePause) => plain(k!("Pause or resume recording")),
        Action::Clip(ClipAction::Scroll(by)) if *by < 0 => plain(k!("Previous page")),
        Action::Ctl(CtlAction::ScrollOutputs(by) | CtlAction::ScrollMixer(by)) if *by < 0 => plain(k!("Previous page")),
        Action::Clip(ClipAction::Scroll(_)) | Action::Ctl(CtlAction::ScrollOutputs(_) | CtlAction::ScrollMixer(_)) => plain(k!("Next page")),
        Action::Clip(ClipAction::Undo) | Action::Cal(CalAction::Undo) | Action::Search(SearchAction::Undo) => plain("Undo"),
        Action::Cal(CalAction::Move(by)) if *by < 0 => plain(k!("Previous month")),
        Action::Cal(CalAction::Move(_)) => plain(k!("Next month")),
        Action::Cal(CalAction::Pick(day)) => Some((clock::format_day(*day, "dddd, d MMMM yyyy"), Role::Button)),
        Action::Cal(CalAction::Today) => plain("Today"),
        Action::Cal(CalAction::ClearMarks) => plain(k!("Clear marked dates")),
        Action::Cal(CalAction::Write) => field("Reminder"),
        Action::Cal(CalAction::Submit) => plain(k!("Create event")),
        Action::Cal(CalAction::Remove(..)) => numbered(k!("Remove reminder")),
        Action::Widget(WidgetAction::OpenDrive(letter, _)) => Some((format!("{}: {}", tr("Open"), trf("Drive {}", &[letter])), Role::Button)),
        Action::Widget(WidgetAction::ChoosePlace(_, name)) => Some((name.clone(), Role::Button)),
        Action::Widget(WidgetAction::NextPlaces(_, _, _)) => plain(k!("Next page")),
        Action::Widget(WidgetAction::EditPlace) => field("Weather"),
        Action::Widget(WidgetAction::SwitchUnit) => plain(k!("Change temperature unit")),
        Action::Widget(WidgetAction::Start(s)) => Some((format!("{}: {}", tr("Start"), trf("{} min", &[&(s / 60)])), Role::Button)),
        Action::Widget(WidgetAction::SetTimer) => field("Timer"),
        Action::Widget(WidgetAction::PauseOrGoOn) => plain(k!("Pause or resume timer")),
        Action::Widget(WidgetAction::Stop) => plain(k!("Stop timer")),
        Action::Search(SearchAction::Open(i)) => Some((with_index(tr("Open"), Some(i + 1)), Role::Button)),
        Action::Search(SearchAction::Show(i)) => Some((with_index(tr("Show it"), Some(i + 1)), Role::Button)),
        Action::Search(SearchAction::Forget(i)) => Some((with_index(tr("Remove"), Some(i + 1)), Role::Button)),
        Action::Search(SearchAction::ForgetAll) => plain("Clear all"),
        Action::VolumeBar | Action::Ctl(CtlAction::Slider(Slider::Volume) | CtlAction::MixerSlider(_)) => range("Volume"),
        Action::Ctl(CtlAction::Slider(Slider::Brightness)) => range("Brightness"),
        Action::Music(crate::music::MusicAction::Seek(_)) => range(k!("Playback position")),
        Action::Music(crate::music::MusicAction::PlayPause) => plain(k!("Play or pause")),
        Action::Music(crate::music::MusicAction::Prev) => plain(k!("Previous track")),
        Action::Music(crate::music::MusicAction::Next) => plain(k!("Next track")),
        Action::ToggleMute | Action::Ctl(CtlAction::SpeakerMute | CtlAction::MixerMute(_)) => plain(k!("Mute or unmute")),
        Action::Ctl(CtlAction::OpenMixer) => plain("Volume mixer"),
        Action::Ctl(CtlAction::CycleScreen(_)) => plain("Screen"),
        Action::Ctl(CtlAction::ShowOutputs) => plain("Sound output"),
        Action::Ctl(CtlAction::Toggle(tile)) => Some((trf("Toggle {}", &[&tile_name(*tile)]), Role::Button)),
        Action::Ctl(CtlAction::More(tile)) => Some((trf("Open {}", &[&tile_name(*tile)]), Role::Button)),
        Action::Ctl(CtlAction::Page(i)) => Some((trf("Page {}", &[&(i + 1)]), Role::Button)),
        Action::Ctl(CtlAction::Settings) => plain("Settings"),
        Action::Ctl(CtlAction::Back | CtlAction::CloseMixer) => plain("Back"),
        Action::Notif(NotifAction::Open(_)) => numbered(k!("Open")),
        Action::Notif(NotifAction::Dismiss(_)) => numbered(k!("Remove")),
        Action::Notif(NotifAction::Mute(_)) => numbered(k!("Mute or unmute")),
        Action::Notif(NotifAction::DismissAll) => plain("Clear all"),
        Action::Notif(NotifAction::SetUp) => plain("Set up"),
        Action::Notif(NotifAction::OpenWindowsSettings) => plain("Open settings"),
        Action::Notif(NotifAction::RetryAccess) => plain("Retry"),
        Action::Task(crate::taskmgr::panel::TaskAction::OpenTaskManager) => plain(k!("Task Manager")),
        Action::Notif(NotifAction::Enable) => plain("Turn on"),
        _ => None,
    }
}

fn tile_name(tile: TileId) -> &'static str {
    tr(match tile {
        TileId::Wifi => "Wi-Fi",
        TileId::Bluetooth => "Bluetooth",
        TileId::Airplane => "Airplane mode",
        TileId::Accessibility => "Accessibility",
        TileId::EnergySaver => "Energy saver",
        TileId::LiveCaptions => "Live captions",
        TileId::NightLight => "Night light",
        TileId::Hotspot => "Mobile hotspot",
        TileId::Nearby => "Nearby sharing",
        TileId::Cast => "Cast",
        TileId::Project => "Project",
        TileId::Mic => "Microphone",
    })
}

fn output_picker_showing(hits: &[HitRegion]) -> bool {
    // These actions are painted only inside the picker, never on its opener.
    // Output indices alone are deliberately not published as UIA targets:
    // the OS can replace or reorder devices between enumeration and invocation.
    hits.iter().any(|h| matches!(h.action, Action::Ctl(CtlAction::PickOutput(_) | CtlAction::ScrollOutputs(_))))
}

/// Only painted task rows, in their visible order; never expose task text or persistent IDs.
fn painted_todo_rows<'a>(actions: impl Iterator<Item = &'a Action>) -> Vec<u64> {
    actions.filter_map(|a| match a {
        Action::Todo(crate::todo::panel::TodoAction::Toggle(id, _)) => Some(*id),
        _ => None,
    }).collect()
}

fn todo_ordinal(a: &Action, visible: &[u64]) -> Option<usize> {
    use crate::todo::panel::TodoAction::{Edit, Remove, Toggle};
    match a {
        Action::Todo(Toggle(id, _) | Remove(id, _) | Edit(id, _)) => visible.iter().position(|i| i == id).map(|i| i + 1),
        _ => None,
    }
}

/// Only painted notification rows, in their visible order; never expose sender or message text.
fn painted_notif_rows<'a>(actions: impl Iterator<Item = &'a Action>) -> Vec<u32> {
    actions
        .filter_map(|a| match a {
            Action::Notif(NotifAction::Open(key)) => Some(key.id),
            _ => None,
        })
        .collect()
}

fn notif_ordinal(a: &Action, visible: &[u32]) -> Option<usize> {
    match a {
        Action::Notif(NotifAction::Open(key)) => visible.iter().position(|id| *id == key.id).map(|i| i + 1),
        Action::Notif(NotifAction::Dismiss(id) | NotifAction::Mute(id)) => visible.iter().position(|row| row == id).map(|i| i + 1),
        _ => None,
    }
}

fn with_index(label: &str, index: Option<usize>) -> String {
    index.map_or_else(|| label.to_owned(), |i| format!("{label} {i}"))
}

fn screen_bounds(bounds: RectI, r: RectF, scale: f32) -> Option<RectI> {
    let rect = RectI {
        left: (bounds.left + (r.x * scale).floor() as i32).max(bounds.left),
        top: (bounds.top + (r.y * scale).floor() as i32).max(bounds.top),
        right: (bounds.left + ((r.x + r.w) * scale).ceil() as i32).min(bounds.right),
        bottom: (bounds.top + ((r.y + r.h) * scale).ceil() as i32).min(bounds.bottom),
    };
    (rect.width() > 0 && rect.height() > 0).then_some(rect)
}

pub(super) fn new_slider_value(value: f32, key: VIRTUAL_KEY) -> Option<f32> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_RIGHT, VK_UP};
    let f = match key {
        VK_LEFT | VK_DOWN => value - 0.05,
        VK_RIGHT | VK_UP => value + 0.05,
        VK_HOME => 0.0,
        VK_END => 1.0,
        _ => return None,
    };
    Some(f.clamp(0.0, 1.0))
}

impl App {
    pub(super) fn sync_notch_access(&mut self) {
        let visible = !self.paused && self.presence != Presence::Hidden;
        if !visible || !can_interact_with_panel(self.size, self.content_shown) {
            self.notch_access.sync(visible.then_some(self.target_rect), Vec::new(), None);
            return;
        }
        let tabs = self.panels[self.shown_tab()].id();
        let ids: Vec<_> = self
            .hits
            .iter()
            .filter_map(|h| match h.action {
                Action::Clip(ClipAction::Copy(id)) => Some(id),
                _ => None,
            })
            .collect();
        let todo_rows = painted_todo_rows(self.hits.iter()
            .filter(|h| screen_bounds(self.target_rect, h.rect, self.monitor.scale).is_some())
            .map(|h| &h.action));
        let notif_rows = painted_notif_rows(self.hits.iter()
            .filter(|h| screen_bounds(self.target_rect, h.rect, self.monitor.scale).is_some())
            .map(|h| &h.action));
        let output_picker = tabs == PanelId::Controls && output_picker_showing(&self.hits);
        let mut reminders = 0;
        let mut note_tasks = 0;
        let controls = self
            .hits
            .iter()
            .filter_map(|h| {
                let index = match h.action {
                    Action::Clip(ClipAction::Copy(id) | ClipAction::Pin(id, _) | ClipAction::Delete(id)) => ids.iter().position(|i| *i == id).map(|i| i + 1),
                    Action::Note(NoteAction::ToggleChecklist { .. } | NoteAction::MarkdownTask { .. }) => {
                        note_tasks += 1;
                        Some(note_tasks)
                    }
                    Action::Todo(_) => todo_ordinal(&h.action, &todo_rows),
                    Action::Notif(_) => notif_ordinal(&h.action, &notif_rows),
                    Action::Cal(CalAction::Remove(..)) => {
                        reminders += 1;
                        Some(reminders)
                    }
                    _ => None,
                };
                let level = if h.drag { self.panels[self.active].slider_value(&h.action) } else { None };
                let (mut name, role) = named(&h.action, tabs, index, level)?;
                if let Some(label) = self.panels[self.active].accessibility_name(&h.action) {
                    name = label;
                }
                if output_picker && matches!(h.action, Action::Ctl(CtlAction::ShowOutputs)) {
                    name = tr("Back").to_owned();
                }
                let rect = screen_bounds(self.target_rect, h.rect, self.monitor.scale)?;
                Some(Control { action: h.action.clone(), name, rect, role })
            })
            .collect();
        let panel_edit = self.panels[self.active].holds_open();
        let focus = self.key_focus.as_ref().filter(|_| self.notch_keys.has_keyboard()).or_else(|| self.editor_focus.as_ref().filter(|_| panel_edit));
        self.notch_access.sync(Some(self.target_rect), controls, focus);
    }

    pub(super) fn notch_access_action(&mut self) {
        for (id, input) in self.notch_access.take() {
            let Some(action) = self.notch_access.current(id) else { continue };
            if !can_interact_with_panel(self.size, self.content_shown) || self.paused || self.presence == Presence::Hidden || !self.hits.iter().any(|h| h.action == action) {
                continue;
            }
            match input {
                Input::Focus if self.is_notch_field(&action) => self.activate_access_action(&action),
                Input::Focus => {
                    // The provider explicitly asked for keyboard focus.
                    self.notch_keys.focus(self.hwnd());
                    self.key_focus = Some(action);
                    self.redraw();
                }
                Input::Invoke => self.activate_access_action(&action),
                Input::SetValue(v) => {
                    if !self.owns_pointer_sequence() && self.panels[self.active].slider_value(&action).is_some() {
                        self.panel_action(&drag_action(&action, (v / 100.0).clamp(0.0, 1.0) as f32, true));
                    }
                }
            }
        }
    }

    pub(super) fn is_notch_field(&self, action: &Action) -> bool {
        super::messages::is_edit_target(action)
    }

    pub(super) fn activate_access_action(&mut self, action: &Action) {
        self.activate_access_action_with_modifiers(action, false, false);
    }

    pub(super) fn activate_access_action_with_modifiers(&mut self, action: &Action, shift: bool, ctrl: bool) {
        if self.is_notch_field(action) {
            self.notch_keys.focus(self.hwnd());
        }
        self.activate_notch_action_with_modifiers(action, shift, ctrl);
        if self.panels[self.active].holds_open() {
            // The editor now receives the keyboard, not the navigation layer.
            self.key_focus = None;
            self.redraw();
        }
        self.sync_notch_access();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_END, VK_LEFT, VK_RIGHT};

    #[test]
    fn todo_toggle_and_remove_share_the_visible_row_number_not_private_id_or_sorted_index() {
        use crate::todo::panel::TodoAction::{Remove, ShowDone, Toggle};
        let rows = [Action::Todo(Toggle(881122, false)), Action::Todo(Remove(881122, false)),
                    Action::Todo(ShowDone), Action::Todo(Toggle(781111, true)), Action::Todo(Remove(781111, true))];
        let ids = painted_todo_rows(rows.iter());
        for (i, expected) in [Some(1), Some(1), None, Some(2), Some(2)].into_iter().enumerate() {
            assert_eq!(todo_ordinal(&rows[i], &ids), expected);
            if let Some(n) = expected {
                let (name, _) = named(&rows[i], PanelId::Todo, expected, None).unwrap();
                assert!(name.ends_with(&format!(" {n}")) && !name.contains("881122") && !name.contains("781111"));
            }
        }
        assert_eq!(todo_ordinal(&Action::Todo(Remove(111111, false)), &ids), None);
    }

    #[test]
    fn b06_accessible_names_do_not_publish_private_record_contents() {
        let private = Action::Cal(CalAction::Remove(42, "private synthetic reminder body".into()));
        let (name, role) = named(&private, PanelId::Calendar, Some(1), None).unwrap();
        assert!(!name.contains("private synthetic"));
        assert!(name.ends_with(" 1"));
        assert_eq!(role, Role::Button);
        assert_eq!(named(&Action::Note(NoteAction::FocusEdit), PanelId::Notes, None, None).unwrap().1, Role::Edit);
        assert_eq!(named(&Action::VolumeBar, PanelId::Music, None, Some(0.25)).unwrap().1, Role::Range(25.0));
    }

    #[test]
    fn quick_controls_names_distinguish_toggling_from_opening_and_omit_unstable_device_ids() {
        for tile in [TileId::Wifi, TileId::Bluetooth] {
            let toggle = named(&Action::Ctl(CtlAction::Toggle(tile)), PanelId::Controls, None, None).unwrap();
            let open = named(&Action::Ctl(CtlAction::More(tile)), PanelId::Controls, None, None).unwrap();
            assert_ne!(toggle.0, open.0);
        }
        let opener = HitRegion { action: Action::Ctl(CtlAction::ShowOutputs), rect: RectF::default(), drag: false };
        assert!(!output_picker_showing(&[opener.clone()]));
        let row = HitRegion { action: Action::Ctl(CtlAction::PickOutput(0)), ..opener.clone() };
        assert!(output_picker_showing(&[opener, row.clone()]));
        assert!(named(&row.action, PanelId::Controls, None, None).is_none());
    }

    #[test]
    fn b06_key_slider_clamps_and_fractional_dpi_hit_bounds_are_clipped() {
        assert!((new_slider_value(0.25, VK_RIGHT).unwrap() - 0.30).abs() < 0.0001);
        assert_eq!(new_slider_value(0.01, VK_DOWN), Some(0.0));
        assert_eq!(new_slider_value(0.0, VK_LEFT), Some(0.0));
        assert_eq!(new_slider_value(0.25, VK_END), Some(1.0));
        let target = RectI { left: -800, right: -500, top: 0, bottom: 240 };
        let region = RectF { x: -3.0, y: 38.0, w: 20.0, h: 30.0 };
        assert_eq!(screen_bounds(target, region, 1.25), Some(RectI { left: -800, right: -778, top: 47, bottom: 85 }));
    }

    #[test]
    fn notification_controls_have_accessible_names_without_leaking_message_text() {
        let item = |id: u32, body: &str| crate::notifications::store::NotifItem {
            id,
            aumid: "App.Secret".into(),
            app: "SecretApp".into(),
            title: "Private subject".into(),
            body: body.into(),
            at_ms: i64::from(id) * 100,
        };
        let k1 = item(41, "sensitive OTP 999999").key();
        let k2 = item(99, "confidential note").key();
        let actions = [
            Action::Notif(NotifAction::Open(k1)),
            Action::Notif(NotifAction::Mute(41)),
            Action::Notif(NotifAction::Dismiss(41)),
            Action::Notif(NotifAction::Open(k2)),
            Action::Notif(NotifAction::Dismiss(99)),
            Action::Notif(NotifAction::DismissAll),
            Action::Notif(NotifAction::OpenWindowsSettings),
            Action::Notif(NotifAction::RetryAccess),
            Action::Notif(NotifAction::Enable),
        ];
        let rows = painted_notif_rows(actions.iter());
        assert_eq!(rows, [41, 99]);
        for (a, expected_ord) in [
            (&actions[0], Some(1)),
            (&actions[1], Some(1)),
            (&actions[2], Some(1)),
            (&actions[3], Some(2)),
            (&actions[4], Some(2)),
            (&actions[5], None),
            (&actions[6], None),
            (&actions[7], None),
            (&actions[8], None),
        ] {
            let ord = notif_ordinal(a, &rows);
            assert_eq!(ord, expected_ord);
            let (name, role) = named(a, PanelId::Notifications, ord, None).expect("accessible name");
            assert_eq!(role, Role::Button);
            assert!(!name.contains("999999") && !name.contains("SecretApp") && !name.contains("Private"));
            if let Some(n) = expected_ord {
                assert!(name.ends_with(&format!(" {n}")), "expected ordinal {n} in {name:?}");
            }
        }
    }
}
