//! The notes at the left, the open one at the right, ready to write in.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY;

use super::storage::{Reply, SaveProblem, Storage};
use super::{MOST, Note};
use crate::clipboard::panel::{clear_confirmed, now_unix_ms, relative_time, tick_ms};
use crate::config::{Rgba, data_dir};
use crate::events::{AppEvent, EventSender};
use crate::i18n::{tr, trf};
use crate::layout::RectF;
use crate::log;
use crate::panels::{Ctx, Panel, PanelId};
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};
use crate::ui::textbox::TextBox;

const LIST_W: f32 = 158.0;
const GAP: f32 = 10.0;
const ROW_H: f32 = 30.0;
const ROW_GAP: f32 = 3.0;
const ROW_STEP: f32 = ROW_H + ROW_GAP;
const RADIUS: f32 = 14.0;
const PAD: f32 = 12.0;
const FOOT_H: f32 = 22.0;
const TEXT: f32 = 13.5;
const DANGER: Rgba = Rgba(0xFF, 0x6B, 0x62, 0xFF);

const GLYPH_NEW: char = '\u{E710}';
const GLYPH_DELETE: char = '\u{E74D}';

#[derive(Clone, Debug, PartialEq)]
pub enum NoteAction {
    New,
    FocusEdit,
    Open(usize),
    /// The open one; only the second click does it.
    Delete,
    RetrySave,
    ImportRecovery,
}

#[derive(Default)]
pub struct NotesPanel {
    notes: Vec<Note>,
    open: usize,
    text: TextBox,
    file: Option<PathBuf>,
    notify: Option<EventSender>,
    storage: Option<Storage>,
    reading: bool,
    read_problem: bool,
    save_problem: Option<SaveProblem>,
    recovery: Vec<Note>,
    recovered_revision: Option<u64>,
    /// Written in since the latest acknowledged snapshot.
    dirty: bool,
    revision: u64,
    next_ticket: u64,
    /// Submission identifier; a Retry can submit the same revision again.
    pending: Option<u64>,
    delete_armed: Option<u64>,
    scroll: f32,
    /// Reveal the selected row once, then leave the wheel in control.
    reveal_open: bool,
    /// The list as drawn last, to know what the wheel is over.
    list: RectF,
    over_list: bool,
}

fn faint(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

impl NotesPanel {
    pub fn new() -> Self {
        Self::default()
    }

    fn load(&mut self, file: PathBuf, tx: Option<EventSender>) {
        self.file = Some(file);
        self.notify = tx;
        self.request_read();
    }

    fn request_read(&mut self) {
        if self.reading {
            return;
        }
        if self.storage.is_none()
            && let Some(file) = self.file.clone()
        {
            self.storage = Storage::start(file, self.notify.clone()).inspect_err(|e| log::debug(&format!("notes storage worker failed: {e}"))).ok();
        }
        if let Some(storage) = &self.storage {
            self.reading = true;
            self.read_problem = false;
            storage.read();
        } else {
            self.read_problem = true;
        }
    }

    fn unavailable(&self) -> bool {
        self.reading || self.read_problem
    }

    fn retry(&mut self) {
        if self.read_problem {
            self.request_read();
        } else if self.pending.is_none() {
            self.queue_save(true);
        }
    }

    fn finish(&mut self, reply: Reply) {
        match reply {
            Reply::Recovery(notes) => self.recovery = notes,
            Reply::RecoverySaved { revision, saved } => {
                if saved {
                    self.recovered_revision = Some(revision);
                }
            }
            Reply::Loaded(read) => {
                self.reading = false;
                match read {
                    Ok(notes) => {
                        self.read_problem = false;
                        self.notes = notes;
                        self.scroll = 0.0;
                        self.open_note(0);
                    }
                    Err(e) => {
                        self.read_problem = true;
                        log::debug(&format!("reading the notes failed: {e}"));
                    }
                }
            }
            Reply::Saved { ticket, revision, result } => {
                if self.pending != Some(ticket) {
                    return;
                }
                self.pending = None;
                match result {
                    Ok(()) => {
                        self.save_problem = None;
                        if self.revision == revision {
                            self.dirty = false;
                        } else {
                            // Edits during a retry were kept in memory. Once
                            // the retry succeeds, queue the newest version.
                            self.queue_save(false);
                        }
                    }
                    Err(problem) => self.save_problem = Some(problem),
                }
            }
        }
    }

    /// There always is an open one: a blank one when there are none.
    fn open_note(&mut self, i: usize) {
        if self.notes.is_empty() {
            self.notes.push(Note { text: "".into(), at_ms: now_unix_ms() });
        }
        self.open = i.min(self.notes.len() - 1);
        self.reveal_open = true;
        self.text.set(&self.notes[self.open].text);
        self.delete_armed = None;
    }

    /// Takes what is in the text box over into the open note.
    fn written(&mut self) {
        let Some(n) = self.notes.get_mut(self.open) else { return };
        if n.text.as_ref() != self.text.text() {
            *n = Note { text: self.text.text().into(), at_ms: now_unix_ms() };
            self.mark_dirty(false);
        }
    }

    fn mark_dirty(&mut self, immediate: bool) {
        self.dirty = true;
        self.revision = self.revision.wrapping_add(1);
        self.queue_save(immediate);
    }

    fn queue_save(&mut self, immediate: bool) {
        if !self.dirty || self.unavailable() || (!immediate && self.save_problem.is_some()) {
            return;
        }
        if let Some(storage) = &self.storage {
            self.next_ticket = self.next_ticket.wrapping_add(1);
            self.pending = Some(self.next_ticket);
            storage.write(self.next_ticket, self.revision, self.notes.clone(), immediate);
        }
    }

    fn new_note(&mut self) {
        if self.notes.iter().filter(|n| !n.is_blank()).count() >= MOST {
            return;
        }
        self.notes.retain(|n| !n.is_blank());
        self.notes.insert(0, Note { text: "".into(), at_ms: now_unix_ms() });
        self.scroll = 0.0;
        self.open_note(0);
    }

    fn delete(&mut self) {
        if !clear_confirmed(self.delete_armed, tick_ms()) {
            self.delete_armed = Some(tick_ms());
            return;
        }
        self.notes.remove(self.open);
        self.open_note(self.open);
        self.mark_dirty(true);
    }

    fn draw_problem(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>, message: &str, button_action: Option<NoteAction>) {
        let theme = p.theme.clone();
        let button = RectF { x: r.x + r.w - 78.0, y: r.y + 4.0, w: 72.0, h: 34.0 };
        let label = RectF { x: r.x + 8.0, w: (r.w - if button_action.is_some() { 92.0 } else { 16.0 }).max(0.0), ..r };
        p.round_rect(r, 10.0, faint(DANGER, 0x25));
        p.text(message, label, &TextStyle { size: 12.0, color: theme.text, ellipsis: false, ..TextStyle::default() });
        if let Some(action) = button_action {
            p.round_rect(button, 8.0, faint(theme.accent, 0x3C));
            let label = if action == NoteAction::ImportRecovery { tr("Import") } else { tr("Retry") };
            p.text(label, button, &TextStyle { size: 12.0, weight: 600, align: Align::Center, color: theme.text, ..TextStyle::default() });
            hits.push(HitRegion { rect: button, action: Action::Note(action), drag: false });
        }
    }

    fn draw_list(&mut self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let new = RectF { h: ROW_H, ..r };
        p.round_rect(new, ROW_H / 2.0, faint(theme.text, 0x1C));
        p.icon(GLYPH_NEW, RectF { x: new.x + 10.0, w: 16.0, ..new }, 11.0, theme.accent);
        let full = self.notes.iter().filter(|n| !n.is_blank()).count() >= MOST;
        p.text(
            if full { tr("No more fit") } else { tr("New note") },
            RectF { x: new.x + 34.0, w: new.w - 40.0, ..new },
            &TextStyle { size: 12.5, weight: 600, color: theme.text, ..TextStyle::default() },
        );
        hits.push(HitRegion { rect: new, action: Action::Note(NoteAction::New), drag: false });

        let list = RectF { y: r.y + ROW_H + 6.0, h: r.h - ROW_H - 6.0, ..r };
        self.list = list;
        let all = self.notes.len() as f32 * ROW_STEP - ROW_GAP;
        if std::mem::take(&mut self.reveal_open) {
            let top = self.open as f32 * ROW_STEP;
            self.scroll = self.scroll.max(top + ROW_H - list.h).min(top);
        }
        self.scroll = self.scroll.min(all - list.h).max(0.0);
        p.push_clip(list);
        for (i, n) in self.notes.iter().enumerate() {
            let row = RectF { y: list.y + i as f32 * ROW_STEP - self.scroll, h: ROW_H, ..list };
            if row.y + row.h <= list.y || row.y >= list.y + list.h {
                continue;
            }
            let on = i == self.open;
            if on {
                p.round_rect(row, 9.0, faint(theme.text, 0x1C));
                p.round_rect(RectF { x: row.x + 4.0, y: row.y + 8.0, w: 3.0, h: row.h - 16.0 }, 1.5, theme.accent);
            }
            let color = if on { theme.text } else { theme.subtext };
            p.text(n.title(), RectF { x: row.x + 12.0, w: row.w - 20.0, ..row }, &TextStyle { size: 12.5, weight: if on { 600 } else { 400 }, color, ..TextStyle::default() });
            let top = row.y.max(list.y);
            let seen = RectF { y: top, h: (row.y + row.h).min(list.y + list.h) - top, ..row };
            hits.push(HitRegion { rect: seen, action: Action::Note(NoteAction::Open(i)), drag: false });
        }
        p.pop_clip();
    }

    fn draw_note(&mut self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let editing = self.text.keys.active();
        p.round_rect(r, RADIUS, faint(theme.text, if editing { 0x1C } else { 0x12 }));
        if editing {
            p.round_rect_stroke(r, RADIUS, 1.0, faint(theme.accent, 0x99));
        }
        let foot = RectF { x: r.x + PAD, y: r.y + r.h - FOOT_H - 6.0, w: r.w - 2.0 * PAD, h: FOOT_H };
        let area = RectF { x: r.x + PAD, y: r.y + PAD - 2.0, w: r.w - 2.0 * PAD, h: foot.y - r.y - PAD - 2.0 };
        self.text.draw(p, area, tr("Write something down…"), TEXT);
        hits.push(HitRegion { rect: area, action: Action::Note(NoteAction::FocusEdit), drag: false });
        let Some(n) = self.notes.get(self.open).filter(|n| !n.is_blank()) else { return };
        let small = TextStyle { size: 11.0, color: theme.subtext, ..TextStyle::default() };
        let now = now_unix_ms();
        let words = if now - n.at_ms < 60_000 { tr("Saved just now").to_string() } else { trf("Saved {} ago", &[&relative_time(now, n.at_ms)]) };
        let clipboard_problem = self.text.clipboard_problem();
        let notice = if clipboard_problem {
            tr("Couldn't copy")
        } else if self.dirty {
            tr("Not saved yet")
        } else {
            &words
        };
        let status = if clipboard_problem { TextStyle { color: DANGER, ..small } } else { small };
        p.text(notice, RectF { w: foot.w - 110.0, ..foot }, &status);
        let bin = if clear_confirmed(self.delete_armed, tick_ms()) {
            let b = RectF { x: foot.x + foot.w - 96.0, w: 100.0, ..foot };
            p.round_rect(b, b.h / 2.0, faint(DANGER, 0x33));
            p.text(tr("Delete it?"), b, &TextStyle { weight: 600, color: DANGER, align: Align::Center, ..small });
            b
        } else {
            let b = RectF { x: foot.x + foot.w - 20.0, w: 24.0, ..foot };
            p.icon(GLYPH_DELETE, b, 12.0, theme.subtext);
            b
        };
        hits.push(HitRegion { rect: bin, action: Action::Note(NoteAction::Delete), drag: false });
    }
}

impl Panel for NotesPanel {
    fn id(&self) -> PanelId {
        PanelId::Notes
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        if self.file.is_none() {
            self.load(data_dir().join("notes.json"), Some(ctx.tx.clone()));
        } else if self.read_problem {
            self.retry();
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.text.keys.release();
        self.written();
        self.queue_save(true);
        if self.unavailable() {
            return;
        }
        // In order again next time, with the same one open. Sort by moving
        // the notes instead of cloning the collection and every string.
        let mut ordered = std::mem::take(&mut self.notes).into_iter().enumerate().filter(|(_, note)| !note.is_blank()).collect::<Vec<_>>();
        ordered.sort_by_key(|(_, note)| std::cmp::Reverse(note.at_ms));
        let selected = ordered.iter().position(|(i, _)| *i == self.open).unwrap_or(0);
        self.notes = ordered.into_iter().map(|(_, note)| note).collect();
        self.open_note(selected);
        self.scroll = 0.0;
    }

    fn prepare_remove(&mut self) -> bool {
        self.written();
        if !self.dirty || self.recovered_revision == Some(self.revision) {
            return true;
        }
        // Wait briefly for the worker only on explicit Quit/Restart/Disable.
        // If both the primary and protected recovery are unavailable (or the
        // disk has not answered), keep the UI and the live draft intact.
        self.queue_save(true);
        let deadline = Instant::now() + Duration::from_millis(450);
        while self.pending.is_some() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let Some(reply) = self.storage.as_ref().and_then(|s| s.wait_for(remaining)) else {
                break;
            };
            self.finish(reply);
        }
        !self.dirty || self.recovered_revision == Some(self.revision)
    }

    fn draw(&mut self, p: &mut Painter, mut area: RectF, hits: &mut Vec<HitRegion>) {
        if self.reading {
            let st = TextStyle { size: 12.0, color: p.theme.subtext, ..TextStyle::default() };
            p.text(tr("Loading notes…"), RectF { h: 42.0, ..area }, &st);
            return;
        }
        if self.read_problem {
            self.draw_problem(p, RectF { h: 42.0, ..area }, hits, tr("Notes could not be read. The original file has not been changed."), Some(NoteAction::RetrySave));
            return;
        }
        if let Some(problem) = self.save_problem {
            let message = if self.recovered_revision == Some(self.revision) {
                tr("Notes could not be saved. An encrypted recovery copy was kept.")
            } else {
                match problem {
                    SaveProblem::Changed => tr("Notes changed on disk. Copy unsaved edits before closing Deskmate."),
                    SaveProblem::Unavailable => tr("Notes could not be saved. Retry, or copy edits before closing Deskmate."),
                }
            };
            self.draw_problem(p, RectF { h: 42.0, ..area }, hits, message, self.pending.is_none().then_some(NoteAction::RetrySave));
            area.y += 48.0;
            area.h -= 48.0;
        } else if self.recovery.iter().any(|r| !self.notes.iter().any(|n| n.text == r.text)) {
            let room = self.notes.iter().filter(|n| !n.is_blank()).count() < MOST;
            let message = if room { tr("Recovered notes are available as separate copies.") } else { tr("Recovered notes are available. Make space to import them.") };
            self.draw_problem(p, RectF { h: 42.0, ..area }, hits, message, room.then_some(NoteAction::ImportRecovery));
            area.y += 48.0;
            area.h -= 48.0;
        }
        self.delete_armed = self.delete_armed.filter(|t| clear_confirmed(Some(*t), tick_ms()));
        self.draw_list(p, RectF { w: LIST_W, ..area }, hits);
        self.draw_note(p, RectF { x: area.x + LIST_W + GAP, w: area.w - LIST_W - GAP, ..area }, hits);
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Note(a) = a else { return false };
        if *a == NoteAction::RetrySave {
            self.retry();
            return true;
        }
        if self.unavailable() {
            return false;
        }
        self.written();
        match a {
            NoteAction::New => {
                self.new_note();
                self.text.keys.focus(ctx.hwnd);
            }
            NoteAction::FocusEdit => self.text.keys.focus(ctx.hwnd),
            NoteAction::Open(i) => self.open_note(*i),
            NoteAction::Delete => self.delete(),
            NoteAction::RetrySave => (),
            NoteAction::ImportRecovery => {
                self.notes.retain(|n| !n.is_blank());
                let mut imported = 0;
                for draft in &self.recovery {
                    if self.notes.len() == MOST {
                        break;
                    }
                    if !self.notes.iter().any(|n| n.text == draft.text) {
                        self.notes.push(draft.clone());
                        imported += 1;
                    }
                }
                if imported > 0 {
                    let first = self.notes.len() - imported;
                    self.open_note(first);
                    self.mark_dirty(true);
                }
            }
        }
        true
    }

    fn on_event(&mut self, e: &AppEvent, _ctx: &mut Ctx) -> bool {
        if matches!(e, AppEvent::NotesReady)
            && let Some(reply) = self.storage.as_ref().and_then(Storage::take)
        {
            self.finish(reply);
            return true;
        }
        false
    }

    /// Only the confirmation expiry needs redraw ticks; storage reports itself.
    fn tick_ms(&self) -> Option<u32> {
        self.delete_armed.is_some().then_some(500)
    }

    fn on_char(&mut self, c: char, ctx: &mut Ctx) -> bool {
        if self.unavailable() || !self.text.keys.active() {
            return false;
        }
        if c == '\u{1b}' {
            self.text.keys.release();
            return true;
        }
        self.text.on_char(c, ctx.hwnd);
        self.written();
        true
    }

    fn on_key(&mut self, key: VIRTUAL_KEY, _ctx: &mut Ctx) -> bool {
        if self.unavailable() {
            return false;
        }
        let meant = self.text.keys.active() && self.text.on_key(key);
        self.written();
        meant
    }

    fn on_press(&mut self, x: f32, y: f32, ctx: &mut Ctx) -> bool {
        if self.unavailable() || !self.text.press(x, y) {
            return false;
        }
        self.text.keys.focus(ctx.hwnd);
        true
    }

    fn on_press_move(&mut self, x: f32, y: f32) {
        self.text.drag(x, y);
    }

    fn on_hover(&mut self, x: f32, y: f32) {
        self.over_list = self.list.contains(x, y);
    }

    fn holds_open(&self) -> bool {
        self.text.keys.has_keyboard()
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        if self.unavailable() {
            return false;
        }
        if self.over_list {
            self.scroll -= delta as f32 / 120.0 * ROW_STEP;
        } else {
            self.text.on_wheel(delta);
        }
        true
    }
}

impl Drop for NotesPanel {
    fn drop(&mut self) {
        self.written();
        self.queue_save(true);
        // Storage drains its latest revision before joining. Only destroying
        // the panel, not drawing or tab switching, waits for durability.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kept;
    use crate::ui::painter::shot;
    use windows::Win32::Foundation::HWND;

    fn panel(name: &str) -> NotesPanel {
        let mut n = NotesPanel::new();
        load(&mut n, kept::test_file(name));
        n
    }

    fn load(n: &mut NotesPanel, file: PathBuf) {
        n.load(file, None);
        finish_pending(n);
    }

    #[test]
    fn a03_discards_only_when_the_latest_draft_is_durable() {
        let mut n = NotesPanel::new();
        n.notes.push(Note { text: "unsaved synthetic draft".into(), at_ms: 0 });
        n.open_note(0);
        n.dirty = true;
        n.revision = 7;
        assert!(!n.prepare_remove());
        n.recovered_revision = Some(6);
        assert!(!n.prepare_remove());
        assert_eq!(n.text.text(), "unsaved synthetic draft");
        n.recovered_revision = Some(7);
        assert!(n.prepare_remove());
    }

    fn finish_pending(n: &mut NotesPanel) {
        while n.reading || n.pending.is_some() {
            let reply = n.storage.as_ref().unwrap().wait();
            n.finish(reply);
        }
    }

    fn save(n: &mut NotesPanel) {
        n.queue_save(true);
        finish_pending(n);
    }

    fn retry(n: &mut NotesPanel) {
        n.retry();
        finish_pending(n);
    }

    fn write(n: &mut NotesPanel, s: &str) {
        s.chars().for_each(|c| n.text.on_char(c, HWND::default()));
        n.written();
    }

    fn titles(n: &NotesPanel) -> Vec<&str> {
        n.notes.iter().map(Note::title).collect()
    }

    #[test]
    fn a_save_acknowledgment_does_not_mark_a_newer_edit_as_saved() {
        let mut n = NotesPanel::new();
        n.revision = 4;
        n.dirty = true;
        n.pending = Some(9);
        n.finish(Reply::Saved { ticket: 7, revision: 3, result: Ok(()) });
        assert!(n.dirty);
        assert_eq!(n.pending, Some(9));
        n.finish(Reply::Saved { ticket: 8, revision: 4, result: Err(SaveProblem::Changed) });
        assert!(n.save_problem.is_none());
        assert_eq!(n.pending, Some(9));
        n.finish(Reply::Saved { ticket: 9, revision: 4, result: Ok(()) });
        assert!(!n.dirty);
        assert_eq!(n.pending, None);
    }

    #[test]
    fn what_is_written_is_there_again_next_time() {
        let mut n = panel("notes-again");
        write(&mut n, "Milk");
        n.new_note();
        write(&mut n, "Call\nthe bank");
        drop(n);
        let n = panel("notes-again");
        assert_eq!(titles(&n).len(), 2);
        assert!(titles(&n).contains(&"Call") && titles(&n).contains(&"Milk"));
        std::fs::remove_file(kept::test_file("notes-again")).unwrap();
    }

    #[test]
    fn new_ones_dont_pile_up_while_blank() {
        let mut n = panel("notes-blank");
        n.new_note();
        n.new_note();
        assert_eq!(n.notes.len(), 1);
        write(&mut n, "a");
        n.new_note();
        assert_eq!((n.notes.len(), n.open), (2, 0));
        drop(n);
        std::fs::remove_file(kept::test_file("notes-blank")).unwrap();
    }

    #[test]
    fn deleting_asks_first_and_opens_the_next() {
        let mut n = panel("notes-delete");
        write(&mut n, "a");
        n.new_note();
        write(&mut n, "b");
        n.delete();
        assert_eq!(n.notes.len(), 2);
        n.delete();
        assert_eq!((titles(&n), n.text.text()), (vec!["a"], "a"));
        n.delete();
        n.delete();
        assert_eq!((n.notes.len(), n.text.text()), (1, ""));
        finish_pending(&mut n);
        drop(n);
        std::fs::remove_file(kept::test_file("notes-delete")).unwrap();
    }

    #[test]
    fn unreadable_notes_offer_retry_and_never_replace_the_original() {
        let path = kept::test_file("notes-unreadable");
        let unrelated = path.with_extension("bad");
        std::fs::write(&path, b"broken notebook").unwrap();
        std::fs::write(&unrelated, b"previous backup").unwrap();
        let mut n = panel("notes-unreadable");
        assert!(n.read_problem);

        let dev = shot::device();
        let mut hits = Vec::new();
        shot::drawn(&dev, (464, 202), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
            n.draw(p, RectF { x: 0.0, y: 0.0, w: 464.0, h: 202.0 }, &mut hits);
        });
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].action, Action::Note(NoteAction::RetrySave));
        retry(&mut n);
        n.dirty = true; // even an accidental save or drop must not replace it
        save(&mut n);
        drop(n);
        assert_eq!(std::fs::read(&path).unwrap(), b"broken notebook");
        assert_eq!(std::fs::read(&unrelated).unwrap(), b"previous backup");

        let mut n = panel("notes-unreadable");
        kept::save(&path, &[Note { text: "Recovered".into(), at_ms: 5 }]).unwrap();
        retry(&mut n);
        assert!(!n.unavailable());
        assert_eq!(titles(&n), ["Recovered"]);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(unrelated).unwrap();
    }

    #[test]
    fn first_save_wont_replace_a_file_that_appeared() {
        let file = kept::test_file("notes-first-conflict");
        let mut n = panel("notes-first-conflict");
        write(&mut n, "Unsaved text");
        std::fs::write(&file, b"other contents").unwrap();
        save(&mut n);
        assert!(matches!(n.save_problem, Some(SaveProblem::Changed)));
        assert!(n.dirty);
        assert_eq!(n.text.text(), "Unsaved text");
        assert_eq!(std::fs::read(&file).unwrap(), b"other contents");
        std::fs::remove_file(&file).unwrap();
        retry(&mut n);
        assert!(!n.dirty && n.save_problem.is_none());
        assert_eq!(titles(&panel("notes-first-conflict")), ["Unsaved text"]);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn a_later_external_change_stays_intact_and_keeps_the_draft_dirty() {
        let file = kept::test_file("notes-edited-elsewhere");
        let mut n = panel("notes-edited-elsewhere");
        write(&mut n, "Original");
        save(&mut n);
        let original = std::fs::read(&file).unwrap();
        write(&mut n, " changed here");
        std::fs::write(&file, b"external edit").unwrap();
        save(&mut n);
        assert!(matches!(n.save_problem, Some(SaveProblem::Changed)));
        assert!(n.dirty);
        assert_eq!(std::fs::read(&file).unwrap(), b"external edit");
        std::fs::write(&file, original).unwrap();
        retry(&mut n);
        assert!(!n.dirty && n.save_problem.is_none());
        assert_eq!(titles(&panel("notes-edited-elsewhere")), ["Original changed here"]);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn a_save_error_keeps_the_draft_and_retry_can_finish_it() {
        let folder = kept::test_file("notes-missing-dir");
        let file = folder.join("notes.json");
        let mut n = NotesPanel::new();
        load(&mut n, file.clone());
        write(&mut n, "Not lost");
        save(&mut n);
        assert!(matches!(n.save_problem, Some(SaveProblem::Unavailable)));
        assert!(n.dirty);
        // Recovery may recreate the directory for the sealed sibling, but
        // must not publish the primary before the user retries that save.
        let recovery = file.with_extension("recovery");
        assert!(!file.exists());
        assert_eq!(n.recovered_revision, Some(n.revision));
        assert!(std::fs::read(&recovery).unwrap().starts_with(b"sealed:"));
        std::fs::create_dir_all(&folder).unwrap();
        retry(&mut n);
        assert!(!n.dirty && n.save_problem.is_none());
        drop(n);
        assert_eq!(kept::Snapshot::load::<Vec<Note>>(&file).unwrap().1[0].text.as_ref(), "Not lost");
        std::fs::remove_file(recovery).unwrap();
        std::fs::remove_file(&file).unwrap();
        std::fs::remove_dir(&folder).unwrap();
    }

    #[test]
    fn opening_reveals_the_whole_selected_row_but_does_not_lock_the_list() {
        let mut n = NotesPanel::new();
        n.notes = (0..10).map(|i| Note { text: format!("Note {i}").into(), at_ms: 0 }).collect();
        let dev = shot::device();
        let draw = |n: &mut NotesPanel| {
            let mut hits = Vec::new();
            shot::drawn(&dev, (464, 202), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
                n.draw(p, RectF { x: 0.0, y: 0.0, w: 464.0, h: 202.0 }, &mut hits);
            });
            hits
        };
        n.open_note(9);
        let selected = Action::Note(NoteAction::Open(9));
        assert!(draw(&mut n).iter().any(|h| h.action == selected && h.rect.h == ROW_H));
        n.on_hover(n.list.x + 5.0, n.list.y + 5.0);
        n.on_wheel(240);
        assert!(draw(&mut n).iter().all(|h| h.action != selected));
        assert_eq!(n.text.text(), "Note 9");
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_notes() {
        let ago = |text: &str, m: i64| Note { text: text.into(), at_ms: now_unix_ms() - m * 60_000 };
        let mut n = NotesPanel::new();
        n.notes = vec![
            ago("Trip to the hills\n\nTickets: coach B, seats 14 and 15\nTake: torch, rain jacket, charger\n\nAsk Mira about the guest house", 2),
            ago("Shopping", 90),
            ago("Books to read", 60 * 26),
            ago("Wi-Fi at the café is slow before noon", 60 * 50),
        ];
        n.open_note(0);
        shot::tab(PanelId::Notes, |p, area, hits| n.draw(p, area, hits));
    }

    #[test]
    #[ignore = "long notes in the notch"]
    fn picture_long_notes() {
        let mut n = NotesPanel::new();
        n.notes = ["Shopping", "Books to read", "Garden", "Recipes", "Train tickets", "Weekend plans", "Packing list", "Trip to the hills"]
            .into_iter()
            .map(|title| Note { text: title.into(), at_ms: now_unix_ms() })
            .collect();
        let last = n.notes.last_mut().unwrap();
        last.text = format!(
            "{}{}",
            last.text,
            concat!(
                "\n\nFriday\nMeet Mira at the station at 08:30. The train leaves from platform 3 at 08:45.",
                "\n\nSaturday\nWalk to the lake before lunch.\nPick up the keys at the guest house.",
                "\n\nSunday\nReturn the bikes before 10:00.\nTake the bus back to the station.",
                "\n\nReturn tickets\nCoach B, seats 14 and 15.",
            )
        )
        .into();
        n.open_note(n.notes.len() - 1);
        shot::tab_as("notes-top", PanelId::Notes, |p, area, hits| n.draw(p, area, hits));
        n.on_wheel(-1200);
        shot::tab_as("notes-bottom", PanelId::Notes, |p, area, hits| n.draw(p, area, hits));
        n.text.keys = crate::ui::field::Keyboard::for_picture();
        n.open_note(n.open);
        shot::tab_as("notes-edit", PanelId::Notes, |p, area, hits| n.draw(p, area, hits));
    }
}
