//! The notes at the left, the open one at the right, ready to write in.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VIRTUAL_KEY, VK_DELETE, VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_SHIFT, VK_UP};

mod format_ui;
mod markdown_ui;
mod media_ui;
mod slash_ui;

use format_ui::{FormatView, Source, Surface, compact_edit_height, draw_tools};
pub(crate) use format_ui::format_label;
use super::attachments::{AttachmentError, AttachmentId};
use super::format::{self, Edit, FormatKind};
use super::markdown;
use super::media_input;
use super::slash::{self, Cursor as SlashCursor, Session, SlashCommand};
use super::storage::{Reply, SaveProblem, Storage};
use super::{MOST, Note};
use crate::time::{clear_confirmed, now_unix_ms, relative_time, tick_ms};
use crate::config::{Rgba, data_dir};
use crate::events::{AppEvent, EventSender};
use crate::i18n::{tr, trf};
use crate::layout::RectF;
use crate::log;
use crate::panels::{Ctx, Panel, PanelId, TextInput};
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};
use crate::ui::scroll::{THUMB_W, into_view, thumb};
use crate::ui::textbox::TextBox;

const LIST_W: f32 = 158.0;
const GAP: f32 = 10.0;
const ROW_H: f32 = 30.0;
const NOTE_CARD_H: f32 = 56.0;
const ROW_GAP: f32 = 3.0;
const ROW_STEP: f32 = ROW_H + ROW_GAP;
const RADIUS: f32 = 14.0;
const PAD: f32 = 12.0;
const FOOT_H: f32 = 22.0;
const TEXT: f32 = 13.5;
const DANGER: Rgba = Rgba(0xFF, 0x6B, 0x62, 0xFF);
const THUMB_ALPHA: u8 = 0x66;

const GLYPH_NEW: char = '\u{E710}';
const GLYPH_DELETE: char = '\u{E74D}';

#[derive(Clone, Debug, PartialEq)]
pub enum NoteAction {
    New,
    Search,
    ClearSearch,
    FocusEdit,
    ShowPreview,
    ShowEditor,
    OpenFull,
    Format(FormatKind),
    SlashSelect {
        token: u64,
        command: SlashCommand,
    },
    SlashPopup,
    MarkdownTask {
        note: usize,
        revision: u64,
        at: usize,
        checked: bool,
    },
    MarkdownLink {
        note: usize,
        revision: u64,
        at: usize,
    },
    OpenWebLink {
        note: usize,
        revision: u64,
        at: usize,
        link: usize,
    },
    ToggleChecklist {
        note: usize,
        revision: u64,
        at: usize,
        checked: bool,
    },
    Open(usize),
    /// The open one; only the second click does it.
    Delete,
    RetrySave,
    ImportRecovery,
}

#[derive(Clone, Copy)]
struct PendingImage {
    ticket: u64,
    cursor: SlashCursor,
}

#[derive(Clone, Copy)]
enum ImageNotice {
    Waiting,
    Failed,
}

impl ImageNotice {
    fn label(self) -> &'static str {
        tr(match self {
            Self::Waiting => k!("Pasting image..."),
            Self::Failed => k!("Couldn't paste image"),
        })
    }
}

#[derive(Default)]
pub struct NotesPanel {
    notes: Vec<Note>,
    search: crate::ui::field::Field,
    matches: Vec<usize>,
    search_row: usize,
    results_current: bool,
    detached: bool,
    open: usize,
    text: TextBox,
    format_view: FormatView,
    media_view: media_ui::MediaView,
    painted_editor: Option<RectF>,
    slash: Option<Session>,
    slash_token: u64,
    slash_key_ready: bool,
    ime_composing: bool,
    suppress_slash_enter: bool,
    pending_image: Option<PendingImage>,
    image_ticket: u64,
    image_notice: Option<ImageNotice>,
    painted_slash: Option<RectF>,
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

fn slash_label(command: SlashCommand) -> &'static str {
    tr(command.label_key())
}

/// Only translated characters paired with a plausible text key can open a
/// menu. IME processing keys (VK_PROCESSKEY/packet) are deliberately absent.
fn slash_text_key(key: VIRTUAL_KEY) -> bool {
    matches!(key.0, 0x08 | 0x20 | 0x30..=0x39 | 0x41..=0x5a | 0x60..=0x6f | 0xba..=0xc0 | 0xdb..=0xe2)
}

fn faint(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

impl NotesPanel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Isolated native test fixture. The caller owns the disposable path.
    #[cfg(test)]
    pub(crate) fn load_window_fixture(file: PathBuf, tx: EventSender) -> Self {
        let mut panel = Self::new();
        panel.load(file, Some(tx));
        panel
    }

    fn load(&mut self, file: PathBuf, tx: Option<EventSender>) {
        self.media_view.bind(&file, tx.clone());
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
            Reply::ImageCommitted { ticket, result } => {
                let foreground = unsafe { GetForegroundWindow() };
                let still_focused = self.text.keys.has_keyboard() && self.pending_image.is_some_and(|p| p.cursor.host == foreground.0 as isize);
                self.finish_image(ticket, result, still_focused);
            }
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
        self.search.let_go();
        self.results_current = false;
        self.clear_slash_input();
        if self.notes.is_empty() {
            self.notes.push(Note { text: "".into(), at_ms: now_unix_ms() });
        }
        self.open = i.min(self.notes.len() - 1);
        self.reveal_open = true;
        self.text.set(&self.notes[self.open].text);
        self.format_view.reset();
        self.painted_editor = None;
        self.delete_armed = None;
    }

    fn discard_pending_image(&mut self) -> bool {
        let pending = self.pending_image.take();
        if let (Some(request), Some(storage)) = (pending, &self.storage) {
            storage.cancel_image(request.ticket);
        }
        let was_visible = pending.is_some() || self.image_notice.is_some();
        self.image_notice = None;
        was_visible
    }

    /// Clipboard contents are selected only for an explicit paste into the
    /// focused source editor. A text format always takes the existing path.
    fn try_image_paste(&mut self, hwnd: HWND) -> bool {
        if self.ime_composing || self.format_view.showing || !self.text.keys.has_keyboard() {
            return false;
        }
        let Some(sequence) = media_input::image_sequence() else { return false };
        self.dismiss_slash();
        if self.pending_image.is_some() {
            return true;
        }
        self.image_ticket = self.image_ticket.wrapping_add(1);
        let cursor = self.slash_cursor(hwnd.0 as isize);
        let ticket = self.image_ticket;
        if self.storage.as_ref().is_some_and(|storage| storage.store_image(ticket, sequence)) {
            self.pending_image = Some(PendingImage { ticket, cursor });
            self.image_notice = Some(ImageNotice::Waiting);
        } else {
            self.image_notice = Some(ImageNotice::Failed);
        }
        true
    }

    fn finish_image(&mut self, ticket: u64, result: Result<AttachmentId, AttachmentError>, still_focused: bool) {
        let Some(request) = self.pending_image.filter(|p| p.ticket == ticket) else { return };
        self.pending_image = None;
        self.image_notice = None;
        if !still_focused || self.unavailable() || self.format_view.showing || request.cursor != self.slash_cursor(request.cursor.host) {
            return;
        }
        let edit = result.ok().and_then(|id| format::image_block(self.text.text(), request.cursor.caret, request.cursor.anchor, &id.to_string()));
        if !self.apply_text_edit(edit) {
            self.image_notice = Some(ImageNotice::Failed);
        }
    }

    fn slash_cursor(&self, host: isize) -> SlashCursor {
        let (caret, anchor) = self.text.positions();
        SlashCursor { note: self.open, revision: self.revision, host, caret, anchor }
    }

    fn slash_snapshot(&self) -> Option<slash::Snapshot> {
        let menu = self.slash.as_ref()?;
        if self.unavailable() || self.format_view.showing || (menu.position.host != 0 && !self.text.keys.has_keyboard()) {
            return None;
        }
        menu.snapshot(self.text.text(), self.slash_cursor(menu.position.host), slash_label)
    }

    fn dismiss_slash(&mut self) -> bool {
        self.painted_slash = None;
        self.slash.take().is_some()
    }

    fn clear_slash_input(&mut self) {
        self.discard_pending_image();
        self.dismiss_slash();
        self.slash_key_ready = false;
        self.ime_composing = false;
        self.suppress_slash_enter = false;
    }

    fn slash_visible_to_input(&self, hwnd: HWND) -> bool {
        hwnd.is_invalid() || (self.painted_slash.is_some() && self.text.keys.has_keyboard())
    }

    fn select_slash(&mut self, token: u64, command: SlashCommand, hwnd: HWND) -> bool {
        if !self.slash_visible_to_input(hwnd) || self.unavailable() || self.format_view.showing {
            return false;
        }
        let at = self.slash_cursor(hwnd.0 as isize);
        let edit = self.slash.as_ref().and_then(|m| m.apply(token, command, self.text.text(), at, slash_label));
        if edit.is_none() {
            return false;
        }
        self.dismiss_slash();
        self.apply_text_edit(edit);
        true
    }

    fn handle_text_input(&mut self, c: char, input: TextInput, hwnd: HWND) -> bool {
        let key_ready = std::mem::take(&mut self.slash_key_ready);
        let physical = input.physical && key_ready && !self.ime_composing;
        if self.unavailable() {
            return false;
        }
        if self.search.active() {
            if c == '\r' {
                self.refresh_matches();
                if let Some(&index) = self.matches.get(self.search_row) {
                    self.search.let_go();
                    if index != self.open { self.open_note(index); }
                    self.reveal_open = true;
                }
            } else {
                self.search.type_char(c);
                self.search_row = 0;
                self.results_current = false;
                self.scroll = 0.0;
                if c == '\u{1b}' {
                    self.search.let_go();
                    self.reveal_open = true;
                }
            }
            return true;
        }
        if c == '\u{13}' {
            self.dismiss_slash();
            // Flush only the existing Notes writer.
            self.written();
            self.queue_save(true);
            return true;
        }
        if !self.text.keys.active() {
            return false;
        }
        if c == '\u{16}' && self.try_image_paste(hwnd) {
            return true;
        }
        let discard_image = self.discard_pending_image();
        if c == '\u{1b}' {
            if !self.dismiss_slash() && !discard_image {
                self.text.keys.release();
            }
            return true;
        }
        let enter = matches!(c, '\r' | '\n');
        if enter && input.repeat && self.suppress_slash_enter {
            return true;
        }
        self.suppress_slash_enter = false;
        if enter
            && !input.shift
            && !self.ime_composing
            && self.slash_visible_to_input(hwnd)
            && let Some(snapshot) = self.slash_snapshot()
            && let Some(&command) = snapshot.items.get(snapshot.selected)
            && self.select_slash(snapshot.token, command, hwnd)
        {
            self.suppress_slash_enter = true;
            return true;
        }
        let before = self.slash_cursor(hwnd.0 as isize);
        let old = self.slash.take();
        if old.is_some() {
            self.painted_slash = None;
        }
        let previous = old.as_ref().filter(|menu| menu.query(self.text.text(), before).is_some());
        let start = if physical && (slash::query_char(c) || c == '\u{8}') && previous.is_some() {
            previous.map(|m| m.start)
        } else if physical && !input.repeat && c == '/' && old.is_none() && slash::can_trigger(self.text.text(), before.caret, before.anchor) {
            Some(before.caret)
        } else {
            None
        };
        self.write_char(c, hwnd, input.shift);
        let after = self.slash_cursor(hwnd.0 as isize);
        if let Some(start) = start
            && before.revision != after.revision
            && slash::query(self.text.text(), start, after.caret, after.anchor).is_some()
        {
            self.slash_token = self.slash_token.wrapping_add(1);
            self.slash = Some(Session { token: self.slash_token, start, position: after, selected: 0 });
        }
        true
    }

    fn apply_text_edit(&mut self, edit: Option<Edit>) -> bool {
        let Some(edit) = edit else { return false };
        if !self.text.edit_transaction(edit.range, &edit.replacement, edit.caret, edit.anchor) {
            return false;
        }
        self.written();
        true
    }

    fn apply_format(&mut self, kind: FormatKind) -> bool {
        if self.unavailable() || self.notes.get(self.open).is_none() {
            return false;
        }
        let (caret, anchor) = self.text.positions();
        self.apply_text_edit(format::apply(self.text.text(), caret, anchor, kind))
    }

    fn toggle_markdown_task(&mut self, note: usize, revision: u64, at: usize, checked: bool) -> bool {
        if self.unavailable() || !self.format_view.showing || (self.open, self.revision) != (note, revision) || !markdown::task_at(self.text.text(), at, checked) {
            return false;
        }
        let (caret, anchor) = self.text.positions();
        self.apply_text_edit(Some(Edit { range: at..at + 1, replacement: if checked { " " } else { "x" }.into(), caret, anchor }))
    }

    fn activate_markdown_link(&self, note: usize, revision: u64, at: usize, open: impl FnOnce(&str) -> bool) -> bool {
        !self.unavailable() && self.format_view.showing && (self.open, self.revision) == (note, revision) && markdown::link_at(self.text.text(), at).is_some_and(|url| open(&url))
    }

    fn toggle_checklist(&mut self, note: usize, revision: u64, at: usize, checked: bool) -> bool {
        if self.unavailable() || self.open != note || self.revision != revision || self.notes.get(note).is_none() {
            return false;
        }
        let (caret, anchor) = self.text.positions();
        self.apply_text_edit(format::toggle_checklist(self.text.text(), at, checked, caret, anchor))
    }

    fn write_char(&mut self, c: char, hwnd: HWND, shift: bool) {
        let (caret, anchor) = self.text.positions();
        let smart = match c {
            '\r' | '\n' if !shift => format::enter(self.text.text(), caret, anchor),
            '\u{8}' => format::backspace(self.text.text(), caret, anchor),
            '\u{2}' => format::apply(self.text.text(), caret, anchor, FormatKind::Bold),
            _ => None,
        };
        if !self.apply_text_edit(smart) {
            self.text.on_char(c, hwnd, shift);
            self.written();
        }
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
        self.discard_pending_image();
        self.results_current = false;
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
        self.search.text.clear();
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

    /// Only rescan on a changed collection or query. Hits carry the source
    /// index, so filtering never swaps the editor or changes stored order.
    fn refresh_matches(&mut self) {
        if self.results_current { return; }
        let query = self.search.text.trim().to_lowercase();
        self.matches.clear();
        self.matches.extend(self.notes.iter().enumerate().filter_map(|(i, n)| {
            (query.is_empty() || n.text.to_lowercase().contains(&query)).then_some(i)
        }));
        self.search_row = self.search_row.min(self.matches.len().saturating_sub(1));
        self.results_current = true;
    }

    fn draw_list(&mut self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        if r.h < ROW_H || r.w <= 0.0 {
            return;
        }
        let theme = p.theme.clone();
        let new = RectF { h: ROW_H, ..r };
        p.round_rect(new, if self.detached { 9.0 } else { ROW_H / 2.0 },
            if self.detached { faint(theme.accent, 0x29) } else { faint(theme.text, 0x1C) });
        p.icon(GLYPH_NEW, RectF { x: new.x + 10.0, w: 16.0, ..new }, 11.0, theme.accent);
        let full = self.notes.iter().filter(|n| !n.is_blank()).count() >= MOST;
        p.text(
            if full { tr("No more fit") } else { tr("New note") },
            RectF { x: new.x + 34.0, w: new.w - if self.detached && new.w > 175.0 && !full { 90.0 } else { 40.0 }, ..new },
            &TextStyle { size: 12.5, weight: 600, color: theme.text, ..TextStyle::default() },
        );
        if !full {
            if self.detached && new.w > 175.0 {
                p.text("Ctrl+N", RectF { x: new.x + new.w - 52.0, w: 44.0, ..new }, &TextStyle { size: 11.0, color: theme.subtext, align: Align::Right, ..Default::default() });
            }
            hits.push(HitRegion { rect: new, action: Action::Note(NoteAction::New), drag: false });
        }

        let list = RectF { y: r.y + ROW_H + 6.0, h: r.h - ROW_H - 6.0, ..r };
        if list.h <= 0.0 {
            return;
        }
        self.list = list;
        self.refresh_matches();
        let height = if self.detached { NOTE_CARD_H } else { ROW_H };
        let step = height + ROW_GAP;
        let all = self.matches.len() as f32 * step - ROW_GAP;
        if self.matches.is_empty() {
            p.text(tr("No matches"), RectF { h: 40.0, ..list }, &TextStyle { size: 13.0, color: theme.subtext, align: Align::Center, ..Default::default() });
        }
        if std::mem::take(&mut self.reveal_open) && let Some(pos) = self.matches.iter().position(|&i| i == self.open) {
            let top = pos as f32 * step;
            self.scroll = into_view(self.scroll, top, top + height, list.h);
        }
        self.scroll = self.scroll.min(all - list.h).max(0.0);
        p.push_clip(list);
        for (pos, &i) in self.matches.iter().enumerate() {
            let n = &self.notes[i];
            let row = RectF { y: list.y + pos as f32 * step - self.scroll, h: height, ..list };
            if row.y + row.h <= list.y || row.y >= list.y + list.h {
                continue;
            }
            let on = i == self.open;
            if self.search.active() && pos == self.search_row {
                p.round_rect_stroke(row.inset(1.0), 9.0, 1.0, theme.accent_ink());
            }
            if on {
                p.round_rect(row, 9.0, if self.detached { faint(theme.accent, 0x21) } else { faint(theme.text, 0x1C) });
                p.round_rect(RectF { x: row.x + 4.0, y: row.y + 8.0, w: 3.0, h: row.h - 16.0 }, 1.5, theme.accent);
            }
            let color = if on { theme.text } else { theme.subtext };
            let title = n.title();
            let parsed = format::parse_line(title);
            // Sidebar labels can name a heading without mirroring syntax;
            // the editor, saved text, and accessibility identifiers stay unchanged.
            let title = if matches!(parsed.kind, format::LineKind::Heading(_)) && !parsed.content.trim().is_empty() { parsed.content } else { title };
            let line = RectF { x: row.x + 12.0, w: row.w - 22.0, ..row };
            if self.detached {
                let detail = n.text.lines().map(str::trim).filter(|l| !l.is_empty()).nth(1);
                let head = if detail.is_some() { RectF { y: row.y + 6.0, h: 22.0, ..line } } else { line };
                p.text(title, head, &TextStyle { size: 14.0, weight: 600, color: theme.text, ..Default::default() });
                if let Some(detail) = detail {
                    p.text(detail, RectF { y: row.y + 28.0, h: 21.0, ..line }, &TextStyle { size: 12.0, color: theme.subtext, ..Default::default() });
                }
            } else {
                p.text(title, line, &TextStyle { size: 12.5, weight: if on { 600 } else { 400 }, color, ..TextStyle::default() });
            }
            let top = row.y.max(list.y);
            let seen = RectF { y: top, h: (row.y + row.h).min(list.y + list.h) - top, ..row };
            hits.push(HitRegion { rect: seen, action: Action::Note(NoteAction::Open(i)), drag: false });
        }
        p.pop_clip();
        if let Some((y, h)) = thumb(list.h, all, self.scroll) {
            p.round_rect(RectF { x: list.x + list.w - THUMB_W - 2.0, y: list.y + y, w: THUMB_W, h }, THUMB_W / 2.0, faint(theme.text, THUMB_ALPHA));
        }
    }

    fn draw_note(&mut self, p: &mut Painter, r: RectF, view: Surface, hits: &mut Vec<HitRegion>) {
        if r.w < 52.0 || r.h < 58.0 {
            return;
        }
        let theme = p.theme.clone();
        let reading = self.format_view.showing;
        let editing = !reading && self.text.keys.active();
        let detached = view == Surface::Detached;
        p.round_rect(
            r,
            RADIUS,
            faint(
                theme.text,
                if editing {
                    0x1C
                } else if detached {
                    0x16
                } else {
                    0x12
                },
            ),
        );
        if editing {
            p.round_rect_stroke(r, RADIUS, 1.0, faint(theme.accent_ink(), 0x99));
        }
        let pad = if detached { 21.0 } else { PAD };
        let w = (r.w - 2.0 * pad).clamp(0.0, 750.0);
        let x = r.x + (r.w - w) / 2.0;
        let tool = RectF { x, y: r.y + if detached { 17.0 } else { 9.0 }, w, h: 26.0 };
        draw_tools(p, tool, reading, view, hits);
        let foot = RectF { x, y: r.y + r.h - FOOT_H - if detached { 13.0 } else { 6.0 }, w, h: FOOT_H };
        let y = tool.y + tool.h + if detached { 18.0 } else { 11.0 };
        let area = RectF { x, y, w, h: (foot.y - y - 4.0).max(0.0) };
        if reading {
            self.format_view.draw(p, area, Source { text: self.text.text(), note: self.open, revision: self.revision, surface: view }, &mut self.media_view, hits);
        } else if area.h > 0.0 && area.w > 0.0 {
            let area = if detached { area } else { RectF { h: compact_edit_height(p, area), ..area } };
            self.painted_editor = Some(area);
            self.text.draw(p, area, tr("Write something down…"), if detached { 15.0 } else { TEXT });
            hits.push(HitRegion { rect: area, action: Action::Note(NoteAction::FocusEdit), drag: false });
        }
        let image_notice = self.image_notice.map(ImageNotice::label);
        let Some(n) = self.notes.get(self.open).filter(|n| !n.is_blank()) else {
            if let Some(notice) = image_notice {
                p.text(notice, foot, &TextStyle { size: 11.0, color: theme.subtext, ..TextStyle::default() });
            }
            return;
        };
        let small = TextStyle { size: 11.0, color: theme.subtext, ..TextStyle::default() };
        let now = now_unix_ms();
        let words = if now - n.at_ms < 60_000 { tr("Saved just now").to_string() } else { trf("Saved {} ago", &[&relative_time(now, n.at_ms)]) };
        let clipboard_problem = self.text.clipboard_problem();
        let notice = if let Some(notice) = image_notice {
            notice
        } else if clipboard_problem {
            tr("Couldn't copy")
        } else if self.dirty {
            tr("Not saved yet")
        } else {
            &words
        };
        let status = if clipboard_problem { TextStyle { color: DANGER, ..small } } else { small };
        p.text(notice, RectF { w: (foot.w - 110.0).max(0.0), ..foot }, &status);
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

    fn draw_view(&mut self, p: &mut Painter, mut area: RectF, view: Surface, hits: &mut Vec<HitRegion>) {
        self.painted_editor = None;
        self.painted_slash = None;
        self.list = RectF::default();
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
        if area.h < 60.0 || area.w < 140.0 {
            return;
        }
        let full = view == Surface::Detached;
        self.detached = full;
        let (lw, gap) = if full { ((area.w * 0.28).clamp(158.0, 244.0).min(area.w * 0.44), 14.0) } else { (LIST_W.min(area.w * 0.49), GAP) };
        let list = RectF { w: lw, ..area };
        if full {
            let theme = p.theme.clone();
            p.round_rect(list, RADIUS, faint(theme.text, 0x0E));
            let inset = list.inset(10.0);
            let headline = RectF { x: inset.x + 3.0, h: 26.0, ..inset };
            self.refresh_matches();
            let badge = RectF { x: inset.x + inset.w - 34.0, y: inset.y + 2.0, w: 34.0, h: 22.0 };
            p.round_rect(badge, 10.0, faint(theme.text, 0x16));
            p.text(&self.matches.len().to_string(), badge, &TextStyle { size: 12.0, weight: 600, color: theme.text, align: Align::Center, ..Default::default() });
            p.text(tr("Your notes"), RectF { w: headline.w - 41.0, ..headline }, &TextStyle { size: 16.0, weight: 700, color: theme.text, ..TextStyle::default() });
            let search = RectF { y: inset.y + 35.0, h: 34.0, ..inset };
            let clear = self.search.draw_search(p, search);
            hits.push(HitRegion { rect: RectF { w: search.w - clear.map_or(0.0, |r| r.w), ..search }, action: Action::Note(NoteAction::Search), drag: false });
            if let Some(rect) = clear { hits.push(HitRegion { rect, action: Action::Note(NoteAction::ClearSearch), drag: false }); }
            self.draw_list(p, RectF { y: inset.y + 77.0, h: (inset.h - 77.0).max(0.0), ..inset }, hits);
        } else {
            self.draw_list(p, list, hits);
        }
        let offset = lw + gap;
        self.draw_note(p, RectF { x: area.x + offset, w: area.w - offset, ..area }, view, hits);
        if !self.format_view.showing
            && self.painted_editor.is_some()
            && let Some(caret) = self.text.caret_rect()
            && let Some(snapshot) = self.slash_snapshot()
        {
            self.painted_slash = slash_ui::draw(p, area, caret, view, &snapshot, hits);
        }
    }
    pub(super) fn handle_key_input(&mut self, key: VIRTUAL_KEY, shift: bool, ctrl: bool, hwnd: HWND) -> bool {
        if self.search.active() && !self.ime_composing && !self.unavailable() && matches!(key, VK_UP | VK_DOWN) {
            self.refresh_matches();
            if self.matches.is_empty() { return false; }
            self.search_row = if key == VK_UP { self.search_row.saturating_sub(1) } else { (self.search_row + 1).min(self.matches.len() - 1) };
            let top = self.search_row as f32 * (NOTE_CARD_H + ROW_GAP);
            self.scroll = into_view(self.scroll, top, top + NOTE_CARD_H, self.list.h);
            self.reveal_open = false;
            return true;
        }
        self.slash_key_ready = self.text.keys.active() && !self.ime_composing && slash_text_key(key);
        if self.unavailable() || !self.text.keys.active() {
            return false;
        }
        if !shift
            && !ctrl
            && matches!(key, VK_UP | VK_DOWN)
            && self.slash_visible_to_input(hwnd)
            && let Some(snapshot) = self.slash_snapshot()
            && !snapshot.items.is_empty()
            && let Some(menu) = self.slash.as_mut()
        {
            let len = snapshot.items.len();
            menu.selected = (snapshot.selected + if key == VK_UP { len - 1 } else { 1 }) % len;
            return true;
        }
        let dismissed = matches!(key, VK_UP | VK_DOWN | VK_LEFT | VK_RIGHT | VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_DELETE) && self.dismiss_transient_input();
        let meant = self.text.on_key(key, shift, ctrl);
        self.written();
        meant || dismissed
    }
}

impl NotesPanel {
    pub(crate) fn ensure_loaded(&mut self, tx: &EventSender) {
        if self.file.is_none() {
            self.load(data_dir().join("notes.json"), Some(tx.clone()));
        } else if self.read_problem {
            self.retry();
        }
    }

    pub(crate) fn desktop_snapshot(&self) -> (Vec<(usize, Note)>, u64, bool, bool) {
        let mut list: Vec<(usize, Note)> = self.notes.iter().enumerate().filter(|(_, n)| !n.is_blank()).map(|(i, n)| (i, n.clone())).collect();
        list.sort_by_key(|(_, n)| std::cmp::Reverse(n.at_ms));
        (list, self.revision, self.reading, self.read_problem || self.save_problem.is_some())
    }

    pub(crate) fn desktop_add_note(&mut self, text: &str) -> bool {
        let trimmed = text.trim();
        if self.unavailable() || trimmed.is_empty() || self.notes.iter().filter(|n| !n.is_blank()).count() >= MOST {
            return false;
        }
        self.written();
        let note = Note { text: text.trim_end().into(), at_ms: now_unix_ms() };
        if !self.text.keys.active() && !self.format_view.showing && self.notes.get(self.open).is_some_and(Note::is_blank) {
            self.notes[self.open] = note;
            self.text.set(&self.notes[self.open].text);
            self.mark_dirty(true);
        } else {
            self.notes.insert(0, note);
            self.open = self.open.saturating_add(1).min(self.notes.len().saturating_sub(1));
            self.reveal_open = true;
            self.mark_dirty(true);
        }
        true
    }

    pub(crate) fn desktop_select_note(&mut self, index: usize, at_ms: i64) {
        if self.unavailable() || self.ime_composing || self.pending_image.is_some() {
            return;
        }
        if self.notes.get(index).is_some_and(|n| n.at_ms == at_ms && !n.is_blank()) {
            self.written();
            self.open_note(index);
        }
    }

    pub(crate) fn desktop_toggle_checklist(&mut self, note: usize, revision: u64, at: usize, checked: bool) -> bool {
        if self.unavailable() || self.revision != revision || note >= self.notes.len() {
            return false;
        }
        if note == self.open {
            if self.text.keys.has_keyboard() || self.ime_composing {
                return false;
            }
            let (caret, anchor) = self.text.positions();
            if self.apply_text_edit(format::toggle_checklist(self.text.text(), at, checked, caret, anchor)) {
                self.queue_save(true);
                return true;
            }
            return false;
        }
        let Some(edit) = format::toggle_checklist(&self.notes[note].text, at, checked, 0, 0) else {
            return false;
        };
        let mut updated = self.notes[note].text.to_string();
        updated.replace_range(edit.range, &edit.replacement);
        self.notes[note] = Note { text: updated.into(), at_ms: now_unix_ms() };
        self.mark_dirty(true);
        true
    }

    pub(crate) fn desktop_retry(&mut self) {
        self.retry();
    }
}

impl Panel for NotesPanel {
    fn working(&self) -> bool { self.reading || self.pending.is_some() || self.pending_image.is_some() || (self.format_view.showing && self.media_view.loading()) }

    fn id(&self) -> PanelId {
        PanelId::Notes
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        if self.file.is_none() {
            self.load(data_dir().join("notes.json"), Some(ctx.tx.clone()));
        } else if self.read_problem {
            self.retry();
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.search = Default::default();
        self.results_current = false;
        self.clear_slash_input();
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

    fn setup_blocks_close(&self) -> bool { self.ime_composing || self.pending_image.is_some() }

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

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        self.draw_view(p, area, Surface::Compact, hits);
    }

    fn draw_detached(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        self.draw_view(p, area.inset(17.0), Surface::Detached, hits);
    }

    fn on_detached_focus_lost(&mut self) {
        self.search.let_go();
        self.clear_slash_input();
        self.text.keys.release();
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Note(a) = a else { return false };
        match a {
            NoteAction::SlashSelect { token, command } => return self.select_slash(*token, *command, ctx.hwnd),
            NoteAction::SlashPopup => return false,
            _ => {
                self.dismiss_slash();
                self.discard_pending_image();
            }
        }
        if *a == NoteAction::RetrySave {
            self.retry();
            return true;
        }
        if self.unavailable() {
            return false;
        }
        self.written();
        self.search.let_go();
        match a {
            NoteAction::Search | NoteAction::ClearSearch => {
                self.delete_armed = None;
                self.text.keys.let_go();
                if *a == NoteAction::ClearSearch {
                    self.search.text.clear();
                    self.results_current = false;
                }
                self.search_row = 0;
                self.scroll = 0.0;
                self.reveal_open = false;
                self.search.focus(ctx.hwnd);
            }
            NoteAction::New => {
                self.new_note();
                self.text.keys.focus(ctx.hwnd);
            }
            NoteAction::FocusEdit if !self.format_view.showing => self.text.keys.focus(ctx.hwnd),
            NoteAction::FocusEdit | NoteAction::OpenFull => return false,
            NoteAction::ShowPreview => {
                if self.format_view.showing {
                    return false;
                }
                // Read mode never holds an editing caret or accepts typing.
                // Keep native focus on this host; don't activate another app.
                self.text.keys.let_go();
                self.format_view.toggle(true);
            }
            NoteAction::ShowEditor => {
                if !self.format_view.showing {
                    return false;
                }
                self.format_view.toggle(false);
                if !ctx.hwnd.is_invalid() {
                    self.text.keys.focus(ctx.hwnd);
                }
            }
            NoteAction::Format(kind) => {
                if self.format_view.showing {
                    return false;
                }
                let changed = self.apply_format(*kind);
                if !ctx.hwnd.is_invalid() {
                    self.text.keys.focus(ctx.hwnd);
                }
                return changed || self.text.keys.active();
            }
            NoteAction::ToggleChecklist { note, revision, at, checked } => {
                return self.format_view.showing && self.toggle_checklist(*note, *revision, *at, *checked);
            }
            NoteAction::MarkdownTask { note, revision, at, checked } => return self.toggle_markdown_task(*note, *revision, *at, *checked),
            NoteAction::MarkdownLink { note, revision, at } => {
                return !ctx.hwnd.is_invalid() && self.activate_markdown_link(*note, *revision, *at, |url| media_ui::open_web(ctx.hwnd, url));
            }

            NoteAction::OpenWebLink { .. } => {
                return !ctx.hwnd.is_invalid()
                    && media_ui::activate_link(self.text.text(), self.format_view.showing, (self.open, self.revision), a, |url| media_ui::open_web(ctx.hwnd, url));
            }
            NoteAction::Open(i) => {
                if *i != self.open { self.open_note(*i); }
                self.reveal_open = true;
            }
            NoteAction::Delete => self.delete(),
            NoteAction::RetrySave | NoteAction::SlashPopup | NoteAction::SlashSelect { .. } => (),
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

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        if !matches!(e, AppEvent::NotesReady) {
            return false;
        }
        let mut changed = self.media_view.finish(ctx.dev);
        if let Some(reply) = self.storage.as_ref().and_then(Storage::take) {
            self.finish(reply);
            changed = true;
        }
        changed
    }

    /// Only the confirmation expiry needs redraw ticks; storage reports itself.
    fn tick_ms(&self) -> Option<u32> {
        self.delete_armed.is_some().then_some(500)
    }

    fn notes_handoff(&mut self) {
        self.search = Default::default();
        self.results_current = false;
        self.clear_slash_input();
        // A deliberate host change moves focus itself. Preserve text, caret
        // and both history stacks; ordinary quick-panel close isn't a handoff.
        self.text.keys.let_go();
        self.delete_armed = None;
        self.written();
        self.queue_save(true);
    }

    fn on_char(&mut self, c: char, ctx: &mut Ctx) -> bool {
        let shift = unsafe { GetKeyState(VK_SHIFT.0.into()) } < 0;
        self.handle_text_input(c, TextInput { shift, ..TextInput::default() }, ctx.hwnd)
    }

    fn on_text_input(&mut self, c: char, input: TextInput, ctx: &mut Ctx) -> bool {
        self.handle_text_input(c, input, ctx.hwnd)
    }

    fn has_transient_input(&self) -> bool {
        self.slash.is_some() || self.pending_image.is_some()
    }

    fn dismiss_transient_input(&mut self) -> bool {
        let slash = self.dismiss_slash();
        self.discard_pending_image() || slash
    }

    fn on_text_composition(&mut self, active: bool) -> bool {
        self.ime_composing = active;
        self.slash_key_ready = false;
        active && self.dismiss_transient_input()
    }

    fn on_key_with_modifiers(&mut self, key: VIRTUAL_KEY, shift: bool, ctrl: bool, ctx: &mut Ctx) -> bool {
        self.handle_key_input(key, shift, ctrl, ctx.hwnd)
    }

    fn on_press(&mut self, x: f32, y: f32, ctx: &mut Ctx) -> bool {
        if self.painted_slash.is_some_and(|rect| rect.contains(x, y)) && self.slash.is_some() {
            return false;
        }
        self.dismiss_slash();
        self.discard_pending_image();
        if self.unavailable() || self.format_view.showing || !self.painted_editor.is_some_and(|area| area.contains(x, y)) || !self.text.press(x, y) {
            return false;
        }
        self.search.let_go();
        self.text.keys.focus(ctx.hwnd);
        true
    }

    fn on_press_move(&mut self, x: f32, y: f32) {
        if !self.format_view.showing {
            self.text.drag(x, y);
        }
    }

    fn on_hover(&mut self, x: f32, y: f32) {
        self.over_list = self.list.contains(x, y);
    }

    fn holds_open(&self) -> bool {
        self.search.has_keyboard() || self.text.keys.has_keyboard()
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        self.dismiss_slash();
        if self.unavailable() {
            return false;
        }
        if self.over_list {
            self.scroll -= delta as f32 / 120.0 * ROW_STEP;
        } else if self.format_view.showing {
            self.format_view.wheel(delta);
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

    #[test]
    fn search_matches_body_without_writing_or_renumbering_the_editor() {
        let mut panel = NotesPanel::new();
        panel.notes = ["Travel\nTrain", "Plan\nCafé in town", "CAFÉ menu"].map(|text| Note { text: text.into(), at_ms: 10 }).to_vec();
        panel.open_note(0);
        panel.search = crate::ui::field::Field::typed("");
        let input = |panel: &mut NotesPanel, c| panel.handle_text_input(c, TextInput::default(), HWND::default());
        for c in "café".chars() { assert!(input(&mut panel, c)); }
        panel.refresh_matches();
        assert_eq!(panel.matches, [1, 2]);
        assert!(panel.handle_key_input(VK_DOWN, false, false, HWND::default()));
        assert_eq!(panel.search_row, 1);
        assert!(panel.handle_key_input(VK_UP, false, false, HWND::default()));
        assert_eq!(panel.search_row, 0);
        assert_eq!(panel.text.text(), "Travel\nTrain");
        assert!(input(&mut panel, '\r'));
        assert_eq!(panel.open, 1);
        assert_eq!(panel.text.text(), "Plan\nCafé in town");
        assert!(!panel.dirty && !panel.search.active());
        panel.search = crate::ui::field::Field::typed("café");
        assert!(input(&mut panel, 'x'));
        assert!(input(&mut panel, '\r'));
        assert!(panel.matches.is_empty() && panel.search.active());
        assert!(input(&mut panel, '\u{1b}'));
        panel.refresh_matches();
        assert_eq!(panel.matches, [0, 1, 2]);
        assert!(!panel.search.active() && !panel.dirty);
        panel.new_note();
        panel.refresh_matches();
        assert_eq!(panel.matches, [0, 1, 2, 3]);
    }

    #[test]
    fn notes_media_ack_is_anchored_and_one_literal_undo_step() {
        let mut panel = slash_editor();
        for c in "title".chars() {
            direct_note_char(&mut panel, c);
        }
        let before = panel.slash_cursor(0);
        let id = AttachmentId::parse("0123456789abcdef0123456789abcdef").unwrap();
        panel.pending_image = Some(PendingImage { ticket: 7, cursor: before });
        panel.finish_image(6, Ok(id), true);
        assert_eq!(panel.text.text(), "title");
        panel.finish_image(7, Ok(id), true);
        assert_eq!(panel.notes[0].text.as_ref(), "title\n![](deskmate-attachment:0123456789abcdef0123456789abcdef)\n");
        direct_note_char(&mut panel, '\u{1a}');
        assert_eq!(panel.notes[0].text.as_ref(), "title");
        panel.pending_image = Some(PendingImage { ticket: 8, cursor: before });
        panel.finish_image(8, Ok(id), true);
        assert_eq!(panel.notes[0].text.as_ref(), "title", "undo changed the verified revision");
        panel.pending_image = Some(PendingImage { ticket: 9, cursor: panel.slash_cursor(0) });
        panel.finish_image(9, Ok(id), false);
        assert_eq!(panel.notes[0].text.as_ref(), "title", "unfocused paste cannot apply");
    }

    #[test]
    fn notes_markdown_interactions_revalidate_preview_revision_and_source() {
        let text = "\u{1f3ae}\r\n\r\n> 4. [ ] Task\r\n\r\n[open][my]\r\n\r\n[my]: https://example.test/reference\r\n";
        let mut panel = NotesPanel::new();
        panel.notes.push(Note { text: text.into(), at_ms: 0 });
        panel.open_note(0);
        let revision = panel.revision;
        let check = text.find("[ ]").unwrap() + 1;
        let link = text.find("[open]").unwrap();
        assert!(!panel.toggle_markdown_task(0, revision, check, false));
        assert!(!panel.activate_markdown_link(0, revision, link, |_| panic!("Edit must not open anything")));
        panel.format_view.toggle(true);
        let mut opened = Vec::new();
        assert!(panel.activate_markdown_link(0, revision, link, |url| {
            opened.push(url.to_owned());
            true
        }));
        assert_eq!(opened, ["https://example.test/reference"]);
        assert!(panel.toggle_markdown_task(0, revision, check, false));
        assert_eq!(panel.notes[0].text.as_ref(), text.replacen("[ ]", "[x]", 1));
        assert!(!panel.toggle_markdown_task(0, revision, check, true), "stale check action");
        assert!(!panel.activate_markdown_link(0, revision, link, |_| panic!("stale link")));
    }

    fn slash_editor() -> NotesPanel {
        let mut panel = NotesPanel::new();
        panel.open_note(0);
        panel.text.keys = crate::ui::field::Keyboard::for_picture();
        panel
    }

    fn direct_note_char(panel: &mut NotesPanel, c: char) {
        panel.slash_key_ready = true;
        assert!(panel.handle_text_input(c, TextInput { physical: true, ..TextInput::default() }, HWND::default()));
    }

    #[test]
    fn notes_slash_real_editor_literal_filter_apply_and_atomic_undo() {
        let mut panel = slash_editor();
        direct_note_char(&mut panel, ' ');
        direct_note_char(&mut panel, '/');
        let initial = panel.slash_snapshot().unwrap().token;
        for c in "h2".chars() {
            direct_note_char(&mut panel, c);
        }
        let menu = panel.slash_snapshot().unwrap();
        assert_eq!(menu.items, [SlashCommand::Heading2]);
        assert_eq!(panel.notes[0].text.as_ref(), " /h2");
        assert!(!panel.select_slash(initial, SlashCommand::Heading2, HWND::default()));
        direct_note_char(&mut panel, '\r');
        assert_eq!(panel.notes[0].text.as_ref(), " ## ");
        assert!(panel.handle_text_input('\r', TextInput { repeat: true, ..TextInput::default() }, HWND::default()));
        assert_eq!(panel.notes[0].text.as_ref(), " ## ");
        direct_note_char(&mut panel, '\u{1a}');
        assert_eq!(panel.notes[0].text.as_ref(), " /h2");
        assert!(panel.slash_snapshot().is_none(), "undo cannot reopen a command");
    }

    #[test]
    fn notes_slash_editor_dismiss_backspace_and_nonphysical_input_keep_text() {
        let mut panel = slash_editor();
        direct_note_char(&mut panel, '/');
        direct_note_char(&mut panel, 't');
        direct_note_char(&mut panel, '\u{1b}');
        assert_eq!(panel.text.text(), "/t");
        assert!(panel.text.keys.active());
        assert!(panel.slash_snapshot().is_none());
        panel.text.set("");
        direct_note_char(&mut panel, '/');
        direct_note_char(&mut panel, '\u{8}');
        assert_eq!(panel.text.text(), "");
        assert!(panel.slash_snapshot().is_none());
        panel.slash_key_ready = true;
        assert!(panel.handle_text_input('/', TextInput::default(), HWND::default()));
        assert_eq!(panel.text.text(), "/");
        assert!(panel.slash_snapshot().is_none());
        panel.text.set("");
        panel.on_text_composition(true);
        direct_note_char(&mut panel, '/');
        assert_eq!(panel.text.text(), "/");
        assert!(panel.slash_snapshot().is_none());
        panel.on_text_composition(false);
        panel.text.set("");
        panel.slash_key_ready = slash_text_key(VIRTUAL_KEY(0xe5));
        assert!(panel.handle_text_input('/', TextInput { physical: true, ..TextInput::default() }, HWND::default()));
        assert_eq!(panel.text.text(), "/");
        assert!(panel.slash_snapshot().is_none(), "an IME processing key is not a slash key");
    }

    #[test]
    fn notes_slash_handoff_and_unknown_query_never_apply_hidden_or_stale_actions() {
        let mut panel = slash_editor();
        direct_note_char(&mut panel, '/');
        let menu = panel.slash_snapshot().unwrap();
        assert!(!panel.select_slash(menu.token, SlashCommand::Text, HWND(1isize as *mut _)));
        panel.notes_handoff();
        assert_eq!(panel.text.text(), "/");
        assert!(!panel.select_slash(menu.token, SlashCommand::Text, HWND::default()));
        let mut panel = slash_editor();
        for c in "/video".chars() {
            direct_note_char(&mut panel, c);
        }
        assert!(panel.slash_snapshot().unwrap().items.is_empty());
        direct_note_char(&mut panel, '\r');
        assert_eq!(panel.text.text(), "/video\n");
        assert!(panel.slash_snapshot().is_none());
    }

    #[test]
    fn notes_undo_and_redo_use_the_shift_captured_with_each_character() {
        let mut panel = slash_editor();
        for c in "/h2\r".chars() {
            direct_note_char(&mut panel, c);
        }
        assert_eq!(panel.text.text(), "## ");
        let hwnd = HWND::default();
        let z = '\u{1a}';
        let y = '\u{19}';
        let normal = TextInput { physical: true, ..TextInput::default() };
        let shifted = TextInput { shift: true, ..normal };

        // Only the modifier captured with the message varies. No live keys
        // or OS keyboard state need to be changed to exercise either path.
        assert!(panel.handle_text_input(z, normal, hwnd));
        assert_eq!(panel.notes[0].text.as_ref(), "/h2");
        assert!(panel.handle_text_input(z, shifted, hwnd));
        assert_eq!(panel.notes[0].text.as_ref(), "## ");
        assert!(panel.handle_text_input(z, normal, hwnd));
        assert_eq!(panel.notes[0].text.as_ref(), "/h2");
        assert!(panel.handle_text_input(y, normal, hwnd));
        assert_eq!(panel.notes[0].text.as_ref(), "## ");
    }

    #[test]
    fn notes_format_shared_panel_commands_and_history_keep_one_text_revision() {
        let mut n = NotesPanel::new();
        n.open_note(0);
        let hwnd = HWND(std::ptr::null_mut());
        for c in "7. nasi 👩🏽‍💻".chars() {
            n.write_char(c, hwnd, false);
        }
        n.write_char('\r', hwnd, false);
        assert_eq!(n.notes[0].text.as_ref(), "7. nasi 👩🏽‍💻\n8. ");
        n.write_char('\u{8}', hwnd, false);
        assert_eq!(n.notes[0].text.as_ref(), "7. nasi 👩🏽‍💻\n");
        assert!(n.apply_format(FormatKind::Checklist));
        let rev = n.revision;
        let at = "7. nasi 👩🏽‍💻\n".len();
        assert!(n.toggle_checklist(0, rev, at, false));
        assert_eq!(n.revision, rev + 1);
        assert!(!n.toggle_checklist(0, rev, at, false), "stale preview action");
        assert_eq!(n.notes[0].text.as_ref(), "7. nasi 👩🏽‍💻\n- [x] ");
        n.notes_handoff();
        n.write_char('\u{1a}', hwnd, false);
        assert_eq!(n.notes[0].text.as_ref(), "7. nasi 👩🏽‍💻\n- [ ] ");
        n.write_char('\u{19}', hwnd, false);
        assert_eq!(n.notes[0].text.as_ref(), "7. nasi 👩🏽‍💻\n- [x] ");
        n.write_char('\r', hwnd, true);
        assert!(!n.notes[0].text.ends_with("\n- [ ] "));
    }

    #[test]
    fn notes_format_open_and_handoff_never_rewrite_legacy_data() {
        let mut n = NotesPanel::new();
        let original = "---\r\n7. titles\r\n- [ ] 그대로\r\n";
        n.notes.push(Note { text: original.into(), at_ms: 7 });
        n.open_note(0);
        n.notes_handoff();
        assert_eq!(n.notes[0].text.as_ref(), original);
        assert_eq!(n.notes[0].at_ms, 7);
        assert_eq!(n.revision, 0);
        assert!(!n.dirty);
    }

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
        s.chars().for_each(|c| n.text.on_char(c, HWND::default(), false));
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
    fn page_keys_navigate_long_notes_and_dismiss_slash_menu() {
        let mut n = slash_editor();
        n.notes[0].text = "line\n".repeat(40).into();
        n.open_note(0);
        n.text.keys = crate::ui::field::Keyboard::for_picture();
        let dev = shot::device();
        let draw = |n: &mut NotesPanel| {
            let mut hits = Vec::new();
            shot::drawn(&dev, (464, 202), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
                n.draw(p, RectF { x: 0.0, y: 0.0, w: 464.0, h: 202.0 }, &mut hits);
            });
        };
        draw(&mut n);
        let top_caret = n.text.caret_rect().expect("caret at top");
        assert!(n.handle_key_input(VK_NEXT, false, false, HWND::default()));
        draw(&mut n);
        let paged_at = n.text.positions().0;
        assert!(paged_at > 0);
        assert!(n.text.caret_rect().is_some(), "caret stays visible after Page Down");
        assert!(n.handle_key_input(VK_PRIOR, false, false, HWND::default()));
        draw(&mut n);
        assert_eq!(n.text.positions().0, 0);
        assert_eq!(n.text.caret_rect(), Some(top_caret));
        // Slash popup on an empty first line is dismissed by Page Down.
        n.notes[0].text = format!("\n{}", "line\n".repeat(40)).into();
        n.open_note(0);
        n.text.keys = crate::ui::field::Keyboard::for_picture();
        draw(&mut n);
        direct_note_char(&mut n, '/');
        assert!(n.slash_snapshot().is_some());
        assert!(n.handle_key_input(VK_NEXT, false, false, HWND::default()));
        assert!(n.slash_snapshot().is_none(), "Page Down dismisses slash popup");
    }

    #[test]
    #[ignore = "synthetic detached productivity windows"]
    fn picture_productivity() {
        let mut notes = NotesPanel::new();
        notes.notes = ["Studio day\n\nBring the portable lights and the blue backdrop.\n\nMeet at the north entrance at 9 am.\n\nEquipment\n• Camera and tripod\n• Spare batteries\n• Reflector", "Book list\nThe Design of Everyday Things", "Weekend plans\nVisit the new gallery", "Project ideas\nMake a field guide"].into_iter()
            .map(|text| Note { text: text.into(), at_ms: now_unix_ms() - 300_000 }).collect();
        notes.open_note(0);
        let mut todo = crate::todo::panel::TodoPanel::arcade_fixture();
        let cfg = crate::config::Config::default();
        let mut custom = cfg.active_theme().clone();
        custom.accent = Rgba(230, 156, 90, 255);
        for (name, panel) in [("notes", &mut notes as &mut dyn Panel), ("todo", &mut todo as &mut dyn Panel)] {
            for (w, h) in [(880, 540), (540, 300)] {
                for (style, scale, theme) in [
                    ("glass", 1.0, cfg.active_theme()),
                    ("balatro", 1.25, &cfg.themes["balatro"]),
                    ("custom", 1.5, &custom),
                    ("light", 2.0, &cfg.themes["light"]),
                ] {
                    shot::themed_at(&format!("{name}-{style}"), w, h, scale, theme, |p| {
                        let area = RectF { w: w as f32, h: h as f32, ..Default::default() };
                        let mut hits = vec![];
                        panel.draw_detached(p, area, &mut hits);
                        for hit in hits {
                            let r = hit.rect;
                            assert!(r.x >= 0.0 && r.y >= 0.0 && r.x + r.w <= area.w && r.y + r.h <= area.h && r.w > 0.0 && r.h > 0.0, "{:?}", hit.action);
                        }
                    });
                }
            }
        }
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
