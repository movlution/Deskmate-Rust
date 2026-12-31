//! One model per Notes, Todo and Calendar panel across the island, detached
//! windows and desktop. The desktop only receives snapshots and sends commands.

use super::{App, DOCK_HOLD_MS};
use crate::calendar::panel::{CalAction, CalendarPanel, DesktopAddError};
use crate::events::{AppEvent, DesktopCmd};
use crate::layout::SizeClass;
use crate::notes::panel::NotesPanel;
use crate::panels::{Panel, PanelId};
use crate::taskbar;
use crate::time::date::Day;
use crate::todo::panel::TodoPanel;
use crate::ui::hit::Action;

/// Prefer the configured panel. The fallback exists only when its tab is absent.
/// Borrow the two fields separately so a window can paint with the same model.
pub(super) fn shared_panel<'a, T: Panel>(panels: &'a mut [Box<dyn Panel>], id: PanelId, fallback: &'a mut Option<T>) -> Option<&'a mut dyn Panel> {
    if let Some(panel) = panels.iter_mut().find(|p| p.id() == id) {
        return Some(panel.as_mut());
    }
    fallback.as_mut().map(|panel| panel as &mut dyn Panel)
}

impl App {
    fn todo_panel_mut(&mut self) -> Option<&mut TodoPanel> {
        shared_panel(&mut self.panels, PanelId::Todo, &mut self.desktop_todo)?.as_any_mut()?.downcast_mut()
    }

    fn notes_panel_mut(&mut self) -> Option<&mut NotesPanel> {
        shared_panel(&mut self.panels, PanelId::Notes, &mut self.desktop_notes)?.as_any_mut()?.downcast_mut()
    }

    pub(super) fn calendar_panel_mut(&mut self) -> Option<&mut CalendarPanel> {
        shared_panel(&mut self.panels, PanelId::Calendar, &mut self.desktop_calendar)?.as_any_mut()?.downcast_mut()
    }

    fn ensure_desktop_panels(&mut self) {
        if !self.panels.iter().any(|p| p.id() == PanelId::Todo) && self.desktop_todo.is_none() {
            self.desktop_todo = Some(TodoPanel::new());
        }
        if !self.panels.iter().any(|p| p.id() == PanelId::Notes) && self.desktop_notes.is_none() {
            self.desktop_notes = Some(NotesPanel::new());
        }
        if !self.panels.iter().any(|p| p.id() == PanelId::Calendar) && self.desktop_calendar.is_none() {
            self.desktop_calendar = Some(CalendarPanel::new(&self.tx));
        }
        if let Some(todo) = self.todo_panel_mut() {
            todo.ensure_loaded();
        }
        let tx = self.tx.clone();
        if let Some(notes) = self.notes_panel_mut() {
            notes.ensure_loaded(&tx);
        }
    }

    pub(super) fn sync_desktop_productivity(&mut self, calendar_events_changed: bool) {
        if !taskbar::desktop::is_active() {
            return;
        }
        self.ensure_desktop_panels();
        let (todos, todo_problem) = self.todo_panel_mut().map_or((Vec::new(), None), |p| p.desktop_snapshot());
        let (notes, notes_revision, notes_loading, notes_problem) =
            self.notes_panel_mut().map_or((Vec::new(), 0, false, false), |p| p.desktop_snapshot());
        let reminders = self.calendar_panel_mut().map_or_else(Vec::new, |p| p.desktop_reminders());
        taskbar::desktop::sync_productivity(
            taskbar::desktop::ProductivityData {
                todos,
                todo_problem,
                notes,
                notes_revision,
                notes_loading,
                notes_problem,
                reminders,
            },
            calendar_events_changed,
        );
    }

    pub(super) fn on_desktop_cmd(&mut self, cmd: DesktopCmd) {
        if !matches!(cmd, DesktopCmd::OpenTab(_)) {
            self.ensure_desktop_panels();
        }
        let (panel, changed) = match cmd {
            DesktopCmd::OpenTab(id) => {
                self.open_held_tab(id);
                return;
            }
            DesktopCmd::OpenTodoWindow => return self.open_todo_window(None),
            DesktopCmd::TodoAdd(text) => {
                let ok = self.todo_panel_mut().is_some_and(|p| p.desktop_add(&text));
                taskbar::desktop::on_todo_add_result(ok);
                (PanelId::Todo, ok)
            }
            DesktopCmd::TodoToggle { id, done } => (PanelId::Todo, self.todo_panel_mut().is_some_and(|p| p.desktop_toggle(id, done))),
            DesktopCmd::TodoRemove { id, done } => (PanelId::Todo, self.todo_panel_mut().is_some_and(|p| p.desktop_remove(id, done))),
            DesktopCmd::TodoClearDone => (PanelId::Todo, self.todo_panel_mut().is_some_and(TodoPanel::desktop_clear_done)),
            DesktopCmd::TodoRetry => {
                if let Some(p) = self.todo_panel_mut() {
                    p.desktop_retry();
                }
                (PanelId::Todo, true)
            }
            DesktopCmd::OpenNotesWindow(target) => {
                if let Some((idx, at_ms)) = target
                    && let Some(p) = self.notes_panel_mut()
                {
                    p.desktop_select_note(idx, at_ms);
                }
                return self.open_notes_window(None);
            }
            DesktopCmd::NoteAdd(text) => {
                let ok = self.notes_panel_mut().is_some_and(|p| p.desktop_add_note(&text));
                taskbar::desktop::on_note_add_result(ok);
                (PanelId::Notes, ok)
            }
            DesktopCmd::NoteToggleChecklist { note, revision, at, checked } => {
                (PanelId::Notes, self.notes_panel_mut().is_some_and(|p| p.desktop_toggle_checklist(note, revision, at, checked)))
            }
            DesktopCmd::NoteRetry => {
                if let Some(p) = self.notes_panel_mut() {
                    p.desktop_retry();
                }
                (PanelId::Notes, true)
            }
            DesktopCmd::ReminderAdd { text, day } => {
                let result = self.calendar_panel_mut().map_or(Err(DesktopAddError::Full), |p| p.desktop_add_reminder(&text, day));
                let ok = result.is_ok();
                taskbar::desktop::on_reminder_add_result(result);
                (PanelId::Calendar, ok)
            }
            DesktopCmd::ReminderAddMany { text, days } => {
                let result = self.calendar_panel_mut().map_or(Err(DesktopAddError::Full), |p| p.desktop_add_for_days(&text, &days));
                let ok = result.is_ok();
                taskbar::desktop::on_reminder_add_result(result);
                (PanelId::Calendar, ok)
            }
            DesktopCmd::ReminderRemove { at, what } => (PanelId::Calendar, self.calendar_panel_mut().is_some_and(|p| p.desktop_remove_reminder(at, &what))),
        };
        if !changed {
            return;
        }
        match panel {
            PanelId::Todo => self.redraw_todo_window(true),
            PanelId::Notes => self.redraw_notes_window(true),
            PanelId::Calendar => taskbar::on_event(&AppEvent::ReminderDue),
            _ => return,
        }
        if self.size == SizeClass::Expanded && self.switch.is_none() && self.panels[self.active].id() == panel {
            self.redraw();
        }
        self.sync_desktop_productivity(panel == PanelId::Calendar);
    }

    pub(super) fn open_held_tab(&mut self, id: PanelId) -> bool {
        if !self.show_tab(id) {
            return false;
        }
        self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
        true
    }

    pub(super) fn open_calendar_with_marks(&mut self, days: Vec<Day>, picked: Day) {
        // Only a configured tab can accept the handoff.
        if let Some(p) = self.panels.iter_mut().find(|p| p.id() == PanelId::Calendar)
            && let Some(cal) = p.as_any_mut().and_then(|a| a.downcast_mut::<CalendarPanel>())
        {
            cal.queue_handoff(days, picked);
        }
        if self.open_held_tab(PanelId::Calendar) && self.switch.is_none() && self.panels[self.active].id() == PanelId::Calendar {
            let hwnd = self.hwnd();
            if let Some(cal) = self.calendar_panel_mut() {
                cal.consume_handoff(hwnd);
                let _ = cal.take_handoff_focus();
            }
            self.editor_focus = Some(Action::Cal(CalAction::Write));
            self.redraw();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detached_windows_share_the_tab_and_can_fall_back_when_it_is_disabled() {
        let mut panels: Vec<Box<dyn Panel>> = vec![Box::new(TodoPanel::arcade_fixture())];
        let mut fallback = Some(TodoPanel::new());
        let count = |panels: &mut [Box<dyn Panel>], fallback: &mut Option<TodoPanel>| {
            let panel = shared_panel(panels, PanelId::Todo, fallback)?;
            Some(panel.as_any_mut()?.downcast_mut::<TodoPanel>()?.desktop_snapshot().0.len())
        };
        assert_eq!(count(&mut panels, &mut fallback), Some(3));
        panels.clear();
        assert_eq!(count(&mut panels, &mut fallback), Some(0));
        assert_eq!(count(&mut panels, &mut None), None);
    }
}
