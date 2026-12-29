//! Vim mode in the editors: what of a frame's input is its keys, and the
//! source editor's text as the engine ([`crate::notes::vim`]) sees it.
//! Formatted editing has its own view of the text in `formatted/vim.rs`.
//!
//! The text field stays what it is. In insert mode it types by itself, and
//! the engine only notes what was typed. In the other modes the keys are
//! taken out of the input before the field sees them, and the field shows the
//! caret or selection the engine leaves.

use std::{borrow::Cow, cell::OnceCell, collections::VecDeque, ops::Range, rc::Rc, sync::Arc};

use eframe::egui::{
    self,
    epaint::text::cursor::LayoutCursor,
    text::{CCursor, CCursorRange},
    Align, Event, Galley, Id, Key, Modifiers, Pos2, Rect, TextEdit,
};

use super::{
    char_range, format_action, kind_at,
    history::{EditKind, History},
    line_endings, may_change_text_or_selection, put_cursors,
    toolbar::{Action, HistoryAction, HistoryButtons},
    with_formatting, EditorOutput, EditorState,
};
use crate::caret;
use crate::clipboard::Pastes;
use crate::customize::Tool;
use crate::model::Settings;
use crate::notes::{
    format::Format,
    lines,
    markdown::{self, commands, rich::Spot, List},
    store::{OpenNote, MAX_EDIT_BYTES},
    vim::{self, Goal, Mode, Pos, Query, Scroll, Span, Surface, Typed, Vim},
};

/// Vim mode's part of the editor. There is one only while it is on.
#[derive(Default)]
pub(super) struct VimMode {
    pub keys: Vim,
    /// Vim's Control keys come before the app's outside insert mode.
    ctrl: bool,
    /// Start typing in the note without `i` first.
    pub begin: bool,
    /// The source editor's undo history.
    past: Past,
    /// The text as the source editor last drew it.
    view: Option<View>,
    /// The field's anchor and caret as they were left, to notice when
    /// something else moved them.
    given: Option<(usize, usize)>,
    /// The character the cursor is on then.
    on: Option<usize>,
    /// The same two in formatted editing.
    pub spots: Option<(Spot, Spot)>,
    pub at: Option<Spot>,
    /// The field typed something this frame.
    pub typed: bool,
    pub look: Look,
    /// The view scrolls after this frame, so `view` is behind.
    pub scrolls: bool,
    /// The frame in which a put asked for the clipboard's text.
    asked: Option<u64>,
    marked: Marked,
}

/// How the view follows the cursor this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Look {
    /// Scroll by this many points, down when positive.
    pub by: f32,
    /// Bring the cursor into view, to this place in it if one is given.
    pub to: Option<Option<Align>>,
}

/// The matches of the search, kept until the text or the search changes.
#[derive(Default)]
struct Marked {
    key: Option<(u64, Query)>,
    hits: Rc<[Range<usize>]>,
}

impl VimMode {
    /// How Markdown is read changed: look for the search's matches again.
    pub(super) fn read_again(&mut self) {
        self.marked = Marked::default();
    }

    fn new(settings: &Settings) -> Self {
        let mut vim = Self { keys: Vim::new(config(settings)), ..Self::default() };
        vim.follow(settings);
        vim
    }

    fn follow(&mut self, settings: &Settings) {
        self.keys.config = config(settings);
        self.ctrl = settings.vim_ctrl_keys;
    }

    /// Another note is open now.
    pub(super) fn reopened(mut self, begin: bool) -> Self {
        self.keys.reopened();
        Self { keys: self.keys, ctrl: self.ctrl, begin, asked: self.asked, ..Self::default() }
    }

    /// Before a frame's input is looked at. The clipboard answers a put in the
    /// frame after it asked, or not at all when it has no text.
    pub(super) fn new_frame(&mut self, ui: &egui::Ui) {
        let frame = ui.ctx().cumulative_frame_nr();
        let Some(asked) = self.asked.filter(|&asked| asked < frame) else { return };
        if asked + 1 < frame {
            // Answered last frame, unless nothing here had the keyboard then.
            self.asked = None;
            self.keys.missed();
            return;
        }
        let answer = |e: &Event| matches!(e, Event::Paste(_));
        if !ui.input(|i| i.events.iter().any(answer)) {
            self.asked = None;
            self.keys.unanswered();
        } else if !self.keys.asking() {
            // It was for the note open before.
            self.asked = None;
            ui.input_mut(|i| i.events.iter().position(answer).map(|at| i.events.remove(at)));
        }
    }

    pub(super) fn history_buttons(&self) -> HistoryButtons {
        HistoryButtons { undo: self.past.history.can_undo(), redo: self.past.history.can_redo() }
    }

    /// The text was replaced from outside: its history starts over.
    pub(super) fn forget(&mut self) {
        self.past = Past::default();
        // What insert mode types is still one step.
        self.past.history.group(self.keys.inserting());
        self.view = None;
        self.given = None;
        self.spots = None;
    }

    /// Escape has something to do here before it closes the find bar.
    pub(super) fn takes_escape(&self) -> bool {
        self.keys.busy() || self.keys.escape_clears()
    }

    /// A note was picked from the link suggestions.
    pub(super) fn picked(&mut self, name: &str) {
        self.typed = true;
        self.keys.picked(name);
    }

    /// The caret outside insert mode, on character `at` of its field.
    pub(super) fn caret(&self, at: Option<usize>) -> Option<caret::Mode> {
        (!self.keys.inserting()).then_some(caret::Mode { shape: caret::Shape::Block, at })
    }

    /// The source editor's caret with `selection` in it: on the cursor,
    /// unless something else moved it since.
    pub(super) fn source_caret(&self, selection: &Range<usize>) -> Option<caret::Mode> {
        let own = self.given.is_some_and(|(a, b)| (a.min(b)..a.max(b)) == *selection);
        self.caret(self.on.filter(|_| own))
    }

    /// The matches to mark in the note `text` in formatted editing, which
    /// shows no markup.
    pub(super) fn hits(&mut self, text: &str) -> Option<Rc<[Range<usize>]>> {
        let Some(query) = self.keys.marked() else {
            self.marked = Marked::default();
            return None;
        };
        let hash = super::hash_str(text);
        if self.marked.key.as_ref().is_none_or(|(h, q)| *h != hash || q != query) {
            let mut hits = markdown::rich::visible_matches(text, &query.text);
            hits.retain(|hit| query.accepts(text, hit));
            self.marked = Marked { key: Some((hash, query.clone())), hits: hits.into() };
        }
        Some(Rc::clone(&self.marked.hits))
    }
}

fn config(settings: &Settings) -> vim::Config {
    let mut pair = settings.vim_escape.chars();
    vim::Config {
        rows: settings.vim_rows,
        clipboard: settings.vim_clipboard,
        escape: pair.next().zip(pair.next()),
    }
}

/// Turn Vim mode on or off in this editor as Settings asks.
pub(super) fn sync(ed: &mut EditorState, settings: &Settings) {
    ed.vim_types = settings.vim_start_insert;
    let begin = std::mem::take(&mut ed.vim_begins);
    match &mut ed.vim {
        Some(vim) if settings.vim_mode => {
            vim.follow(settings);
            vim.begin |= begin;
        }
        None if !settings.vim_mode => {}
        Some(_) => {
            ed.vim = None;
            ed.caret_mode = None;
            ed.rich.group_typing(false);
            restart(ed);
        }
        None => {
            ed.vim = Some(Box::new(VimMode { begin: begin || ed.vim_types, ..VimMode::new(settings) }));
            restart(ed);
        }
    }
}

/// The source editor's two undo histories know nothing of each other's edits.
fn restart(ed: &mut EditorState) {
    if ed.formatted_mode == Some(false) {
        ed.reset_widget = true;
        ed.reselect = true;
    }
}

/// What the strip under the text says about Vim mode.
pub(crate) struct Status<'a> {
    pub mode: &'static str,
    /// The search or command being typed, after its `/`, `?` or `:`.
    pub prompt: Option<(char, &'a str)>,
    /// The keys of a command that isn't finished, or what the last one said.
    pub note: &'a str,
}

/// The names [`Status::mode`] can have, the longest first.
pub(crate) const MODES: [&str; 4] = ["VISUAL LINE", "VISUAL", "NORMAL", "INSERT"];

/// `None` while Vim mode is off or the text is only read.
pub(crate) fn status(ed: &EditorState) -> Option<Status<'_>> {
    let keys = &ed.vim.as_ref().filter(|_| !super::is_reading(ed))?.keys;
    let mode = match keys.mode() {
        Mode::VisualLine => MODES[0],
        Mode::Visual => MODES[1],
        Mode::Normal => MODES[2],
        Mode::Insert => MODES[3],
    };
    let note = if keys.pending().is_empty() { keys.message().unwrap_or_default() } else { keys.pending() };
    Some(Status { mode, prompt: keys.prompt().map(|p| (p.kind, p.text.as_str())), note })
}

// ---------------------------------------------------------------------------
// Input
// ---------------------------------------------------------------------------

/// What a key press means to Vim mode outside insert mode.
enum Meaning {
    Key(vim::Key),
    /// Nothing: a letter's press, whose text comes by itself.
    Nothing,
    /// It isn't for Vim: a shortcut, or a selection with Shift.
    Other,
}

impl VimMode {
    fn meaning(&self, key: Key, m: Modifiers) -> Meaning {
        if m.ctrl && !(m.alt || m.shift || m.mac_cmd) {
            return match ctrl_letter(key).filter(|&c| self.ctrl || c == '[') {
                Some(c) => Meaning::Key(vim::Key::Ctrl(c)),
                None => Meaning::Other,
            };
        }
        if m.command || m.ctrl || m.alt || m.mac_cmd {
            return Meaning::Other;
        }
        Meaning::Key(match key {
            Key::Escape => vim::Key::Esc,
            Key::Enter => vim::Key::Enter,
            Key::Backspace => vim::Key::Backspace,
            Key::Tab => vim::Key::Tab,
            Key::Delete => vim::Key::Delete,
            _ if m.shift && moves(key) => return Meaning::Other,
            Key::ArrowUp => vim::Key::Up,
            Key::ArrowDown => vim::Key::Down,
            Key::ArrowLeft => vim::Key::Left,
            Key::ArrowRight => vim::Key::Right,
            Key::Home => vim::Key::Home,
            Key::End => vim::Key::End,
            Key::PageUp => vim::Key::PageUp,
            Key::PageDown => vim::Key::PageDown,
            // The function keys and the like.
            _ if key >= Key::F1 => return Meaning::Other,
            _ => return Meaning::Nothing,
        })
    }

    /// Whether this frame's input has anything for the engine to do, so an
    /// idle frame and plain typing cost nothing.
    pub(super) fn wants(&self, events: &[Event]) -> bool {
        if !self.keys.inserting() {
            return events.iter().any(|e| matches!(e, Event::Key { pressed: true, .. } | Event::Text(_) | Event::Paste(_) | Event::Ime(_)));
        }
        events.iter().any(|e| match e {
            Event::Key { key, pressed: true, modifiers, .. } => leaves_insert(*key, *modifiers),
            Event::Text(t) => self.keys.config.escape.is_some_and(|(_, second)| t.chars().eq([second])),
            _ => false,
        })
    }

    /// While a put waits for the clipboard, its text comes before what was
    /// typed since then, some of it `deferred`.
    pub(super) fn answer_first(&self, ui: &egui::Ui, deferred: &mut Vec<Event>) {
        if !self.keys.asking() {
            return;
        }
        ui.input_mut(|i| {
            i.events.splice(0..0, deferred.drain(..));
            if let Some(at) = i.events.iter().position(|e| matches!(e, Event::Paste(_))) {
                i.events[..=at].rotate_right(1);
            }
        });
    }

    /// Take Vim's keys out of this frame's input and carry them out. `popup`:
    /// the link suggestions are open and take some keys while typing. `each`:
    /// see [`Turn`]. Returns whether any key was, and the input that has to
    /// wait for the next frame.
    pub(super) fn feed(&mut self, ui: &egui::Ui, s: &mut dyn Surface, popup: bool, each: bool) -> (bool, Vec<Event>) {
        let now = ui.input(|i| i.time);
        self.answer_first(ui, &mut Vec::new());
        let mut events = VecDeque::from(ui.input_mut(|i| std::mem::take(&mut i.events)));
        let mut left = Vec::with_capacity(events.len());
        let mut rest = Vec::new();
        let mut handled = false;
        // Input left for the field: what comes after it has to find it done.
        let mut waiting = false;
        let mut turn = Turn { each, last: None };
        while let Some(event) = events.pop_front() {
            if handled && self.keys.asking() {
                // The clipboard's text comes with the next frame.
                rest.push(event);
                rest.extend(events);
                break;
            }
            let inserting = self.keys.inserting();
            let takes = matches!(event, Event::Key { pressed: true, .. } | Event::Text(_) | Event::Paste(_) | Event::Ime(_));
            let ours = if inserting {
                match &event {
                    Event::Key { key, pressed: true, modifiers, .. } => leaves_insert(*key, *modifiers),
                    Event::Text(t) => self.keys.config.escape.is_some_and(|(_, second)| t.chars().eq([second])),
                    _ => false,
                }
            } else {
                takes
            };
            let unseen = (handled || self.scrolls) && !inserting && sees_view(&event);
            if ours && (waiting || unseen || s.stale()) || inserting && turn.at(&event, popup) {
                rest.push(event);
                rest.extend(events);
                break;
            }
            if inserting {
                if ours {
                    match &event {
                        Event::Text(t) => {
                            if self.keys.escapes(t.chars().next().unwrap_or_default(), now) {
                                self.keys.escape_pair(s);
                                handled = true;
                                continue;
                            }
                        }
                        _ => {
                            self.keys.key(vim::Key::Esc, s);
                            handled = true;
                            continue;
                        }
                    }
                }
                self.note(&event, popup, now);
                waiting |= may_change_text_or_selection(&event);
                left.push(event);
                continue;
            }
            match event {
                // An input method has nothing to compose here; what it
                // commits is keys like any other.
                Event::Text(t) | Event::Ime(egui::ImeEvent::Commit(t)) => {
                    let mut chars = t.chars();
                    if let Some(c) = chars.next() {
                        self.keys.key(vim::Key::Char(c), s);
                        handled = true;
                    }
                    if !chars.as_str().is_empty() {
                        events.push_front(Event::Text(chars.as_str().to_owned()));
                    }
                }
                Event::Paste(t) => {
                    let plain = s.paste_is_plain();
                    if !self.keys.clipboard(&t, plain, s) {
                        self.keys.pasted(&t, plain, s);
                    }
                    handled = true;
                }
                Event::Ime(_) => {}
                Event::Key { key, pressed: true, modifiers, .. } => match self.meaning(key, modifiers) {
                    Meaning::Key(vim::Key::Esc) if !self.takes_escape() => {
                        // Nothing of ours to leave: it can close the find bar.
                        left.push(event);
                    }
                    Meaning::Key(key) => {
                        self.keys.key(key, s);
                        handled = true;
                    }
                    Meaning::Nothing => {}
                    Meaning::Other => {
                        waiting = true;
                        left.push(event);
                    }
                },
                event => {
                    waiting |= may_change_text_or_selection(&event);
                    left.push(event);
                }
            }
        }
        ui.input_mut(|i| i.events = left);
        self.asked = self.keys.asking().then(|| ui.ctx().cumulative_frame_nr());
        if !rest.is_empty() {
            ui.ctx().request_repaint();
        }
        (handled, rest)
    }

    /// Remember what the field is about to type, for `.`.
    pub(super) fn note(&mut self, event: &Event, popup: bool, now: f64) {
        let Some(typed) = types(event, popup) else { return };
        self.typed = true;
        self.keys.typed(typed, now);
    }

    /// Note what is typed this frame when there is nothing else to do.
    pub(super) fn note_typed(&mut self, ui: &egui::Ui, popup: bool, now: f64) {
        ui.input(|i| {
            for event in &i.events {
                self.note(event, popup, now);
            }
        });
    }

    /// Note what an input method wrote this frame. An Escape after that waits
    /// for the next frame. While the method is `composing`, or ends that
    /// without writing anything, Escape is its own.
    pub(super) fn note_composed(&mut self, ui: &egui::Ui, popup: bool, now: f64, mut composing: bool) -> Vec<Event> {
        let mut leaves = |e: &Event| {
            match e {
                Event::Ime(egui::ImeEvent::Preedit { text, .. }) => composing |= !text.is_empty(),
                Event::Ime(egui::ImeEvent::Commit(_)) => composing = false,
                Event::Key { key, pressed: true, modifiers, .. } => return !composing && leaves_insert(*key, *modifiers),
                _ => {}
            }
            false
        };
        let held = ui.input_mut(|i| {
            let at = i.events.iter().position(&mut leaves);
            at.map(|at| i.events.split_off(at)).unwrap_or_default()
        });
        if !held.is_empty() {
            ui.ctx().request_repaint();
        }
        self.note_typed(ui, popup, now);
        held
    }

    /// In insert mode, take out the input from where typing turns into
    /// something else, for the next frame: see [`Turn`].
    pub(super) fn hold_typing(ui: &egui::Ui, popup: bool, each: bool) -> Vec<Event> {
        let held = ui.input_mut(|i| {
            let mut turn = Turn { each, last: None };
            let at = i.events.iter().position(|event| turn.at(event, popup));
            at.map(|at| i.events.split_off(at)).unwrap_or_default()
        });
        if !held.is_empty() {
            ui.ctx().request_repaint();
        }
        held
    }
}

/// Where a frame's typing turns into something else (an arrow key, a
/// shortcut, a click) or back. The rest waits for the next frame, so what
/// moved the caret is known.
struct Turn {
    last: Option<Input>,
    /// Enter and its like, and what is pasted, come one a frame, as formatted
    /// editing takes them: nothing it puts off is noted twice.
    each: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Input {
    Text,
    Key,
    Other,
}

impl Turn {
    fn at(&mut self, event: &Event, popup: bool) -> bool {
        let input = match event {
            event if types(event, popup).is_some() => match event {
                Event::Key { .. } | Event::Paste(_) if self.each => Input::Key,
                _ => Input::Text,
            },
            // The suggestions take these.
            Event::Key { key: Key::ArrowUp | Key::ArrowDown, .. } if popup && !self.each => return false,
            Event::Key { key: Key::Enter | Key::Tab, pressed: true, .. } if popup && self.each => Input::Other,
            Event::Key { key, pressed: true, modifiers, .. } if moves(*key) || !(modifiers.is_none() || modifiers.shift_only()) => Input::Other,
            Event::PointerButton { pressed: true, .. } | Event::Cut => Input::Other,
            _ => return false,
        };
        self.last.replace(input).is_some_and(|last| last != input || input == Input::Key)
    }
}

/// What the text field types for an event. `popup`: the link suggestions are
/// open, and take some keys.
fn types(event: &Event, popup: bool) -> Option<Typed> {
    Some(match event {
        Event::Text(t) | Event::Ime(egui::ImeEvent::Commit(t)) => Typed::Text(t.clone()),
        Event::Paste(t) => Typed::Paste(t.clone()),
        Event::Key { key, pressed: true, modifiers: Modifiers::NONE, .. } => match key {
            // What a suggestion writes is noted when it does.
            Key::Enter | Key::Tab if popup => return None,
            Key::Enter => Typed::Enter,
            Key::Tab => Typed::Tab,
            Key::Backspace => Typed::Backspace,
            Key::Delete => Typed::Delete,
            _ => return None,
        },
        Event::Key { key: Key::Tab, pressed: true, modifiers: Modifiers::SHIFT, .. } if !popup => Typed::Untab,
        _ => return None,
    })
}

/// What the engine calls a key it knows with Ctrl.
pub(crate) fn ctrl_letter(key: Key) -> Option<char> {
    Some(match key {
        Key::B => 'b',
        Key::D => 'd',
        Key::E => 'e',
        Key::F => 'f',
        Key::H => 'h',
        Key::J => 'j',
        Key::N => 'n',
        Key::P => 'p',
        Key::R => 'r',
        Key::U => 'u',
        Key::W => 'w',
        Key::Y => 'y',
        Key::OpenBracket => '[',
        _ => return None,
    })
}

/// Whether Vim's Control keys come before the app's now, once the text has
/// the keyboard.
pub(crate) fn has_ctrl(ed: &EditorState) -> bool {
    !super::is_reading(ed) && ed.vim.as_ref().is_some_and(|vim| vim.ctrl && !vim.keys.inserting())
}

/// [`has_ctrl`] for the next of `events`, which the editor hasn't seen yet: an
/// Escape before it leaves insert mode first.
pub(crate) fn has_next_ctrl(ed: &EditorState, events: &[Event]) -> bool {
    let next = || {
        events.iter().find_map(|e| match e {
            Event::Key { key, pressed: true, modifiers, .. } if leaves_insert(*key, *modifiers) => Some(true),
            Event::Key { pressed: true, modifiers, .. } if modifiers.ctrl => Some(false),
            _ => None,
        })
    };
    has_ctrl(ed) || !super::is_reading(ed) && ed.vim.as_ref().is_some_and(|vim| vim.ctrl) && next() == Some(true)
}

fn leaves_insert(key: Key, m: Modifiers) -> bool {
    match key {
        Key::Escape => m.is_none(),
        Key::OpenBracket => m.ctrl && !(m.alt || m.shift || m.mac_cmd),
        _ => false,
    }
}

/// Whether a key may go by what is in view, as `H` and Ctrl+Y do.
fn sees_view(event: &Event) -> bool {
    match event {
        Event::Text(t) => matches!(t.as_str(), "H" | "M" | "L"),
        Event::Key { key: Key::E | Key::Y, pressed: true, modifiers, .. } => modifiers.ctrl,
        _ => false,
    }
}

fn moves(key: Key) -> bool {
    matches!(
        key,
        Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight | Key::Home | Key::End | Key::PageUp | Key::PageDown
    )
}

// ---------------------------------------------------------------------------
// The source editor
// ---------------------------------------------------------------------------

/// Undo in the source editor while Vim mode is on. egui's own history makes
/// steps by the clock, and forgets what can be redone once the caret moves.
#[derive(Default)]
struct Past {
    history: History<Range<usize>>,
    /// The text up to which `history` is kept.
    text: Option<String>,
    /// The selection then.
    at: Range<usize>,
}

impl Past {
    /// Record what changed since the last time, with the selection now.
    fn record(&mut self, text: &str, at: Range<usize>, time: f64) {
        match &mut self.text {
            None => self.text = Some(text.to_owned()),
            Some(old) if old != text => {
                self.history.record(old, text, self.at.clone(), at.clone(), EditKind::Other, time);
                text.clone_into(old);
            }
            Some(_) => {}
        }
        self.at = at;
    }
}

/// The text field's layout, and where it is on the screen.
struct View {
    galley: Arc<Galley>,
    origin: Pos2,
    clip: Rect,
}

/// Where a line starts, in bytes and in characters.
type Start = (usize, usize);

/// The source editor's text while the engine works on it.
pub(super) struct Source<'a> {
    text: &'a mut String,
    starts: OnceCell<Vec<Start>>,
    format: Format,
    settings: &'a Settings,
    past: &'a mut Past,
    view: Option<&'a View>,
    time: f64,
    ctx: &'a egui::Context,
    /// The text isn't the one `view` shows any more.
    changed: bool,
    look: &'a mut Look,
    save: &'a mut bool,
    /// The pastes on their way, and whether they are plain text unless asked
    /// for otherwise.
    pastes: Option<(&'a mut Pastes, bool)>,
}

/// What a [`Source`] needs besides the text when there is no source editor.
#[derive(Default)]
pub(super) struct Scratch {
    past: Past,
    look: Look,
    save: bool,
}

impl<'a> Source<'a> {
    /// Work on `text` by itself, as formatted editing does.
    pub(super) fn over(text: &'a mut String, format: Format, settings: &'a Settings, ctx: &'a egui::Context, scratch: &'a mut Scratch) -> Self {
        Self {
            text,
            starts: OnceCell::new(),
            format,
            settings,
            past: &mut scratch.past,
            view: None,
            time: 0.0,
            ctx,
            changed: false,
            look: &mut scratch.look,
            save: &mut scratch.save,
            pastes: None,
        }
    }
}

impl Source<'_> {
    fn starts(&self) -> &[Start] {
        self.starts.get_or_init(|| {
            let mut starts = vec![(0, 0)];
            let mut chars = 0;
            for (i, &b) in self.text.as_bytes().iter().enumerate() {
                // Every byte but a character's later ones.
                chars += usize::from(b & 0xC0 != 0x80);
                if b == b'\n' {
                    starts.push((i + 1, chars));
                }
            }
            starts
        })
    }

    /// The bytes of `line` without its line break.
    fn content(&self, line: usize) -> Range<usize> {
        let starts = self.starts();
        let start = starts[line].0;
        let Some(&(next, _)) = starts.get(line + 1) else { return start..self.text.len() };
        let end = next - 1;
        start..end - usize::from(self.text[start..end].ends_with('\r'))
    }

    pub(super) fn byte(&self, at: Pos) -> usize {
        let line = self.content(at.line);
        line.start + commands::byte_at(&self.text[line], at.col)
    }

    fn char(&self, at: Pos) -> usize {
        self.starts()[at.line].1 + at.col
    }

    fn pos(&self, char: usize) -> Pos {
        let line = self.starts().partition_point(|s| s.1 <= char) - 1;
        let len = self.text[self.content(line)].chars().count();
        Pos::new(line, (char - self.starts()[line].1).min(len))
    }

    pub(super) fn pos_of_byte(&self, byte: usize) -> Pos {
        let line = self.starts().partition_point(|s| s.0 <= byte) - 1;
        Pos::new(line, self.text[self.starts()[line].0..byte].chars().count())
    }

    /// The character before `char`: the line break above, at a line's start.
    fn before(&self, char: usize) -> Pos {
        let at = self.pos(char);
        if at.col > 0 {
            let line = self.line(at.line);
            let last = commands::byte_at(&line, at.col);
            let cluster = unicode_segmentation::UnicodeSegmentation::graphemes(&line[..last], true).next_back();
            return Pos::new(at.line, at.col - cluster.map_or(1, |c| c.chars().count()));
        }
        let above = at.line.saturating_sub(1);
        Pos::new(above, if at.line == 0 { 0 } else { self.text[self.content(above)].chars().count() })
    }

    fn splice(&mut self, bytes: Range<usize>, new: &str) {
        self.text.replace_range(bytes, new);
        self.touched();
    }

    fn touched(&mut self) {
        self.starts.take();
        self.changed = true;
    }

    fn newline(&self, at: usize) -> &'static str {
        lines::newline_at(self.text, at).unwrap_or("\n")
    }

    /// The bytes `span` covers, whole lines without the last one's break.
    fn bytes(&self, span: Span) -> Range<usize> {
        match span {
            Span::Chars(a, b) => self.byte(a)..self.byte(b).max(self.byte(a)),
            Span::Lines(a, b) => self.content(a).start..self.content(b).end,
        }
    }

    /// The row a character is drawn on, and the rows of its line.
    fn rows(&self, at: Pos) -> Option<(&View, LayoutCursor, Range<usize>)> {
        let view = self.view.filter(|_| !self.changed)?;
        let place = |col: usize| {
            let index = egui::text::CharIndex(self.char(Pos::new(at.line, col)));
            view.galley.layout_from_cursor(CCursor { index, prefer_next_row: true })
        };
        let len = self.text[self.content(at.line)].chars().count();
        let (first, last) = (place(0).row, place(len).row);
        Some((view, place(at.col), first..last + 1))
    }

    /// The place at `x` on a row of the layout.
    fn on_row(&self, view: &View, row: usize, x: f32) -> Pos {
        self.pos(on_row(&view.galley, row, x))
    }

    fn char_count(&self) -> usize {
        let &(byte, chars) = &self.starts()[self.starts().len() - 1];
        chars + self.text[byte..].chars().count()
    }

    /// The rows that are wholly in the view, if any are.
    fn shown(&self, view: &View, by: f32) -> Option<(usize, usize)> {
        let (top, bottom) = (view.clip.top() - view.origin.y + by, view.clip.bottom() - view.origin.y + by);
        let whole = |r: &egui::epaint::text::PlacedRow| r.min_y() >= top - 0.5 && r.max_y() <= bottom + 0.5;
        let first = view.galley.rows.iter().position(whole)?;
        let last = view.galley.rows.iter().rposition(whole)?;
        Some((first, last))
    }

    fn list(&self, line: usize) -> Option<List> {
        if self.format != Format::Markdown {
            return None;
        }
        let content = self.content(line);
        let kind = markdown::classify(&self.text[content.clone()]).kind.list()?;
        (!markdown::inside_code(&self.text[..content.start], &self.text[content])).then_some(kind)
    }

    /// Whether character `at` is in the code of a block.
    fn in_code(&self, at: usize) -> bool {
        super::code_typed_in(self.text, &(at..at), &self.settings.code_blocks).is_some()
    }

    /// Enter at character `at`, as pressing it does.
    fn enter(&mut self, at: usize) -> usize {
        let entered = super::enter(self.format, self.text, at..at, self.settings, |_| {});
        let after = match entered {
            Some(caret) => caret.end,
            None => {
                let byte = commands::byte_at(self.text, at);
                let newline = self.newline(byte);
                self.text.insert_str(byte, newline);
                at + newline.len()
            }
        };
        self.touched();
        after
    }
}

/// The width a character counts for before anything was laid out.
pub(super) const COLUMN: f32 = 8.0;

/// The character at `x` on a row of a layout.
pub(super) fn on_row(galley: &Galley, row: usize, x: f32) -> usize {
    let rows = &galley.rows;
    let before: usize = rows[..row].iter().map(|r| r.char_count_including_newline().0).sum();
    let r = &rows[row];
    let count = r.char_count_excluding_newline().0;
    // A wrapped row's end is the next one's start.
    let last = if r.ends_with_newline || row + 1 == rows.len() { count } else { count.saturating_sub(1) };
    before + r.char_at(x - r.pos.x).0.min(last)
}

impl Surface for Source<'_> {
    fn lines(&self) -> usize {
        self.starts().len()
    }

    fn line(&self, line: usize) -> Cow<'_, str> {
        Cow::Borrowed(&self.text[self.content(line)])
    }

    fn stale(&self) -> bool {
        self.changed
    }

    fn goal(&self, at: Pos) -> Goal {
        match self.rows(at) {
            Some((view, place, rows)) => Goal { row: place.row - rows.start, x: view.galley.pos_from_layout_cursor(&place).left() },
            None => Goal { row: 0, x: at.col as f32 * COLUMN },
        }
    }

    fn col_at(&self, line: usize, goal: Goal) -> usize {
        let len = self.text[self.content(line)].chars().count();
        if goal == Goal::END {
            return len;
        }
        match self.rows(Pos::new(line, 0)) {
            Some((view, _, rows)) => self.on_row(view, (rows.start + goal.row).min(rows.end - 1), goal.x).col,
            None => ((goal.x / COLUMN).round() as usize).min(len),
        }
    }

    fn next_line(&self, line: usize, _: Goal, down: bool) -> Option<usize> {
        if down {
            Some(line + 1).filter(|&l| l < self.lines())
        } else {
            line.checked_sub(1)
        }
    }

    fn next_row(&self, at: Pos, goal: Goal, down: bool) -> Option<Pos> {
        let Some((view, place, _)) = self.rows(at) else {
            let line = self.next_line(at.line, goal, down)?;
            return Some(Pos::new(line, self.col_at(line, goal)));
        };
        let row = if down { Some(place.row + 1).filter(|&r| r < view.galley.rows.len())? } else { place.row.checked_sub(1)? };
        Some(self.on_row(view, row, goal.x))
    }

    fn row(&self, at: Pos) -> (usize, usize) {
        let len = self.text[self.content(at.line)].chars().count();
        let Some((view, place, _)) = self.rows(at) else { return (0, len) };
        let start = self.on_row(view, place.row, f32::NEG_INFINITY).col;
        (start, (start + view.galley.rows[place.row].char_count_excluding_newline().0).min(len))
    }

    fn in_view(&self) -> (usize, usize) {
        let last = self.lines() - 1;
        let Some(view) = self.view.filter(|_| !self.changed) else { return (0, last) };
        match self.shown(view, 0.0) {
            Some((a, b)) => (self.on_row(view, a, 0.0).line, self.on_row(view, b, 0.0).line),
            None => (0, last),
        }
    }

    fn pages(&self, at: Pos, goal: Goal, pages: f32) -> Pos {
        let Some((view, place, _)) = self.rows(at) else { return at };
        let rows = &view.galley.rows;
        let y = rows[place.row].rect().center().y + pages * view.clip.height();
        let row = rows.partition_point(|r| r.max_y() < y).min(rows.len() - 1);
        self.on_row(view, row, goal.x)
    }

    fn scroll(&mut self, by: Scroll, at: Pos) -> Option<Pos> {
        let to = |align| Look { by: 0.0, to: Some(Some(align)) };
        let (look, moved) = {
            let (view, place, _) = self.rows(at)?;
            match by {
                Scroll::Top => (to(Align::TOP), None),
                Scroll::Middle => (to(Align::Center), None),
                Scroll::Bottom => (to(Align::BOTTOM), None),
                Scroll::Pages(pages) => (Look { by: pages * view.clip.height(), to: None }, None),
                Scroll::Rows(rows) => {
                    // As far as there is text to show.
                    let end = view.galley.rect.bottom() + view.origin.y - view.clip.bottom();
                    let start = view.origin.y - view.clip.top();
                    let by = (rows * view.galley.rows[place.row].height()).clamp(start.min(0.0), end.max(0.0));
                    let moved = self.shown(view, by).and_then(|(first, last)| {
                        let row = place.row.clamp(first, last);
                        let x = view.galley.pos_from_layout_cursor(&place).left();
                        (row != place.row).then(|| self.on_row(view, row, x))
                    });
                    (Look { by, to: None }, moved)
                }
            }
        };
        *self.look = look;
        moved
    }

    fn copy(&self, span: Span) -> String {
        lines::with_newlines(&self.text[self.bytes(span)], "\n").into_owned()
    }

    fn delete(&mut self, span: Span) -> Pos {
        let mut bytes = self.bytes(span);
        let start = match span {
            Span::Chars(a, _) => a,
            Span::Lines(a, b) => {
                match self.starts().get(b + 1) {
                    Some(next) => bytes.end = next.0,
                    // The last line goes with the break before it.
                    None if a > 0 => bytes.start = self.content(a - 1).end,
                    None => {}
                }
                Pos::new(a, 0)
            }
        };
        self.splice(bytes, "");
        Pos::new(start.line.min(self.lines() - 1), start.col)
    }

    fn clear(&mut self, first: usize, last: usize) -> Pos {
        let line = self.line(first);
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
        let bytes = self.content(first).start + indent..self.content(last).end;
        self.splice(bytes, "");
        Pos::new(first, indent)
    }

    fn put(&mut self, at: Pos, text: &str) -> Pos {
        let byte = self.byte(at);
        let text = lines::with_newlines(text, self.newline(byte)).into_owned();
        self.splice(byte..byte, &text);
        self.pos_of_byte(byte + text.len())
    }

    fn put_lines(&mut self, line: usize, below: bool, text: &str) -> (usize, usize) {
        let content = self.content(line);
        let newline = self.newline(content.start);
        let text = lines::with_newlines(text, newline);
        let (at, new) = if below { (content.end, format!("{newline}{text}")) } else { (content.start, format!("{text}{newline}")) };
        let first = line + usize::from(below);
        let last = first + text.matches('\n').count();
        self.splice(at..at, &new);
        (first, last)
    }

    fn open(&mut self, line: usize, below: bool) -> Pos {
        let content = self.content(line);
        let old = self.text[content.clone()].to_owned();
        let shape = markdown::classify(&old);
        let list = self.list(line).filter(|_| self.settings.editor_continue_lists);
        // A list goes on, except after an item with nothing in it, where
        // Enter would end it instead of making a line.
        let empty = old[shape.indent + shape.prefix..].trim().is_empty();
        if below && (list.is_none() || !empty) && (self.format != Format::Latex || old.trim() != "\\item") {
            let at = self.char(Pos::new(line, old.chars().count()));
            let caret = self.enter(at);
            return self.pos(caret);
        }
        let keeps_indent = self.format != Format::Markdown || markdown::inside_code(&self.text[..content.start], &old);
        let prefix = match list {
            Some(List::Task) => format!("{} [ ] ", &old[..shape.indent + 1]),
            Some(_) => old[..shape.indent + shape.prefix].to_owned(),
            None if keeps_indent => old[..old.len() - old.trim_start_matches([' ', '\t']).len()].to_owned(),
            None => String::new(),
        };
        let (at, _) = self.put_lines(line, below, &prefix);
        if list == Some(List::Number) {
            let renumbered = markdown::rich::renumber(self.text, at);
            *self.text = renumbered;
            self.touched();
        }
        Pos::new(at, prefix.chars().count())
    }

    fn rewrite(&mut self, span: Span, with: &dyn Fn(&str) -> String) {
        let bytes = self.bytes(span);
        let mut new = String::with_capacity(bytes.len());
        for (i, line) in self.text[bytes.clone()].split('\n').enumerate() {
            if i > 0 {
                new.push('\n');
            }
            let content = line.strip_suffix('\r').unwrap_or(line);
            new.push_str(&with(content));
            new.push_str(&line[content.len()..]);
        }
        if new != self.text[bytes.clone()] {
            self.splice(bytes, &new);
        }
    }

    fn indent(&mut self, first: usize, last: usize, by: isize) {
        let end = self.text[self.content(last)].chars().count();
        // List items and code go a level in or out as the Indent tool takes
        // them; other lines by a step.
        let items = (first..=last).all(|l| self.list(l).is_some() || self.blank(l));
        for _ in 0..by.unsigned_abs() {
            let range = self.char(Pos::new(first, 0))..self.char(Pos::new(last, 0)) + end;
            let range = range.start..range.end.min(self.char_count());
            if items || self.format != Format::Markdown || self.in_code(range.start) {
                let tool = if by > 0 { Tool::Indent } else { Tool::Outdent };
                format_action(self.format, Action::Tool(tool), self.text, range, &self.settings.code_blocks);
            } else if by > 0 {
                lines::indent(self.text, range, "  ");
            } else {
                lines::outdent(self.text, range, "  ");
            }
            self.touched();
        }
    }

    fn join(&mut self, line: usize, times: usize, space: bool) -> Option<Pos> {
        let last = (line + times).min(self.lines() - 1);
        if last == line {
            return None;
        }
        let bytes = self.content(line).start..self.content(last).end;
        let mut joined = self.line(line).into_owned();
        let mut at = 0;
        for l in line + 1..=last {
            let text = self.line(l);
            let mut next = &*text;
            if space {
                if self.list(l).is_some() {
                    let shape = markdown::classify(next);
                    next = &next[shape.indent + shape.prefix..];
                }
                next = next.trim_start();
            }
            at = joined.chars().count();
            if space && !next.is_empty() && !next.starts_with(')') && !joined.is_empty() && !joined.ends_with([' ', '\t']) {
                joined.push(' ');
            }
            joined.push_str(next);
        }
        self.splice(bytes, &joined);
        Some(Pos::new(line, at))
    }

    fn type_in(&mut self, at: Pos, typed: &[Typed]) -> Pos {
        let mut at = self.char(at);
        for typed in typed {
            match typed {
                Typed::Text(t) | Typed::Paste(t) => {
                    let end = self.put(self.pos(at), t);
                    at = self.char(end);
                }
                Typed::Link(link) => {
                    let cell = crate::notes::images::links::in_cell(self.text, commands::byte_at(self.text, at));
                    let link = if cell { Cow::Owned(link.replacen('|', "\\|", 1)) } else { Cow::Borrowed(link.as_str()) };
                    let end = self.put(self.pos(at), &link);
                    at = self.char(end);
                }
                Typed::Enter => at = self.enter(at),
                Typed::Tab | Typed::Untab => {
                    let action = match (typed, self.format) {
                        (Typed::Untab, _) => Action::Tool(Tool::Outdent),
                        (_, Format::Markdown) if self.in_code(at) => Action::Tab,
                        (_, Format::Markdown) if self.list(self.pos(at).line).is_none() => {
                            let end = self.put(self.pos(at), "\t");
                            at = self.char(end);
                            continue;
                        }
                        (_, Format::Markdown) => Action::Tool(Tool::Indent),
                        _ => Action::Tab,
                    };
                    at = format_action(self.format, action, self.text, at..at, &self.settings.code_blocks).end;
                    self.touched();
                }
                Typed::Backspace => {
                    if at > 0 {
                        let from = self.before(at);
                        let bytes = self.byte(from)..commands::byte_at(self.text, at);
                        self.splice(bytes, "");
                        at = self.char(from);
                    }
                }
                Typed::Delete => {
                    let from = commands::byte_at(self.text, at);
                    let rest = &self.text[from..];
                    let next = unicode_segmentation::UnicodeSegmentation::graphemes(rest, true).next().map_or(0, str::len);
                    self.splice(from..from + next, "");
                }
            }
        }
        self.pos(at)
    }

    fn group(&mut self, on: bool, at: Pos) {
        let at = self.char(at);
        self.past.record(self.text, at..at, self.time);
        self.past.history.group(on);
    }

    fn undo(&mut self) -> Option<Pos> {
        self.step(false)
    }

    fn redo(&mut self) -> Option<Pos> {
        self.step(true)
    }

    fn save(&mut self) {
        *self.save = true;
    }

    fn set_clipboard(&mut self, text: String) {
        self.ctx.copy_text(text);
    }

    fn ask_clipboard(&mut self) {
        self.ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
    }

    fn paste_is_plain(&mut self) -> bool {
        self.pastes.as_mut().is_some_and(|(pastes, usual)| pastes.next_is_plain(*usual))
    }

    fn foreign(&mut self, at: Pos, text: String, plain: bool) -> String {
        let new = match &self.pastes {
            Some((pastes, _)) if plain => return pastes.plain(&text).into_owned(),
            _ if self.format == Format::Markdown => with_formatting(&text, || kind_at(self.text, self.byte(at))),
            _ => None,
        };
        new.unwrap_or(text)
    }

    fn room(&self) -> usize {
        (MAX_EDIT_BYTES as usize).saturating_sub(self.text.len())
    }
}

impl Source<'_> {
    fn step(&mut self, redo: bool) -> Option<Pos> {
        let history = &mut self.past.history;
        // Either way the cursor goes where the change began.
        let from = history.redoes_from();
        let sel = if redo { history.redo(self.text).and(from) } else { history.undo(self.text) }?;
        if let Some(text) = &mut self.past.text {
            self.text.clone_into(text);
        }
        self.past.at = sel.clone();
        self.touched();
        Some(self.pos(sel.start.min(self.char_count())))
    }
}

/// Undo or redo for the source editor's buttons and shortcuts. Returns
/// whether there was anything to.
pub(super) fn step(ctx: &egui::Context, id: Id, note: &mut OpenNote, ed: &mut EditorState, action: HistoryAction) -> bool {
    let Some(vim) = &mut ed.vim else { return false };
    let past = &mut vim.past;
    past.record(&note.text, ed.selection.clone(), ctx.input(|i| i.time));
    let sel = match action {
        HistoryAction::Undo => past.history.undo(&mut note.text),
        HistoryAction::Redo => {
            // The cursor goes where the change began, as with Ctrl+R.
            let from = past.history.redoes_from().map(|sel| sel.start..sel.start);
            past.history.redo(&mut note.text).and(from)
        }
    };
    let Some(sel) = sel else { return false };
    past.text = Some(note.text.clone());
    past.at.clone_from(&sel);
    ed.selection = line_endings::range_outside(&note.text, &sel);
    super::select(ctx, id, &ed.selection);
    true
}

/// Take Vim's keys out of this frame's input for the source editor and carry
/// them out, before the text field sees the rest.
pub(super) fn source(ui: &egui::Ui, id: Id, note: &mut OpenNote, ed: &mut EditorState, settings: &Settings, output: &mut EditorOutput) {
    let Some(mut vim) = ed.vim.take() else { return };
    let ctx = ui.ctx();
    let time = ui.input(|i| i.time);
    let cursors = TextEdit::load_state(ctx, id).and_then(|s| s.cursor.char_range());
    let now = cursors.map_or((ed.selection.start, ed.selection.end), |c| (c.secondary.index.0, c.primary.index.0));
    vim.past.record(&note.text, ed.selection.clone(), time);
    let begin = std::mem::take(&mut vim.begin);
    let wants = begin || ui.input(|i| vim.wants(&i.events));
    // A drag is the field's own until the button is up.
    let moved = vim.given != Some(now) && (wants || !ui.input(|i| i.pointer.any_down()));
    let popup = ed.links.choosing();
    if vim.keys.inserting() {
        let held = VimMode::hold_typing(ui, popup, false);
        ed.deferred_input.splice(0..0, held);
    }
    if !wants && !moved {
        if vim.keys.inserting() {
            vim.note_typed(ui, popup, time);
        }
        ed.vim = Some(vim);
        return;
    }
    let (view, mut look, mut save) = (vim.view.take(), Look::default(), false);
    let mut past = std::mem::take(&mut vim.past);
    let mut s = Source {
        text: &mut note.text,
        starts: OnceCell::new(),
        format: ed.format,
        settings,
        past: &mut past,
        view: view.as_ref(),
        time,
        ctx,
        changed: false,
        look: &mut look,
        save: &mut save,
        pastes: Some((&mut ed.pastes, settings.editor_paste_plain)),
    };
    let end = s.char_count();
    let now = (now.0.min(end), now.1.min(end));
    let mut show = false;
    if moved {
        show = !vim.keys.inserting();
        vim.adopt(now, &mut s);
    } else if vim.keys.inserting() {
        vim.keys.cursor = s.pos(now.1);
    }
    if begin {
        vim.keys.key(vim::Key::Char('i'), &mut s);
    }
    let (handled, rest) = vim.feed(ui, &mut s, popup, false);
    if handled || show {
        let (anchor, caret) = native(&vim.keys, &s);
        let at = |i: usize| CCursor::new(i);
        put_cursors(ctx, id, CCursorRange { primary: at(caret), secondary: at(anchor), h_pos: None });
        vim.given = Some((anchor, caret));
        vim.on = Some(s.char(vim.keys.cursor));
        ed.selection = anchor.min(caret)..anchor.max(caret);
        if handled && s.look.to.is_none() && s.look.by == 0.0 {
            s.look.to = Some(None);
        }
    } else {
        vim.given = Some(now);
    }
    output.changed |= s.changed;
    output.save |= save;
    if handled {
        ed.links.close();
    }
    vim.past = past;
    vim.view = view;
    vim.look = look;
    ed.deferred_input.splice(0..0, rest);
    ed.vim = Some(vim);
}

impl VimMode {
    /// The field's anchor and caret were moved by something else.
    fn adopt(&mut self, (anchor, caret): (usize, usize), s: &mut Source) {
        if anchor == caret || self.keys.mode() == Mode::Insert {
            self.keys.moved(s.pos(caret), s);
        } else if anchor < caret {
            self.keys.selected(s.pos(anchor), s.before(caret));
        } else {
            self.keys.selected(s.before(anchor), s.pos(caret));
        }
    }
}

/// The field's anchor and caret for the engine's cursor and selection.
fn native(keys: &Vim, s: &Source) -> (usize, usize) {
    if !keys.visual() {
        let at = s.char(keys.cursor);
        return (at, at);
    }
    let (from, to) = match keys.selection(s) {
        Span::Chars(a, b) => (s.char(a), s.char(b)),
        Span::Lines(a, b) => (s.char(Pos::new(a, 0)), if b + 1 < s.lines() { s.char(Pos::new(b + 1, 0)) } else { s.char_count() }),
    };
    if keys.cursor < keys.anchor {
        (to, from)
    } else {
        (from, to)
    }
}

/// What the frame's text field did, once it was shown: `r` is its output,
/// drawn `moved` from its place on the page.
pub(super) fn shown(ui: &egui::Ui, id: Id, vim: &mut VimMode, r: &egui::text_edit::TextEditOutput, moved: egui::Vec2) {
    let focused = r.response.response.has_focus();
    let typed = std::mem::take(&mut vim.typed);
    if !focused {
        // What was typed until now is a change of its own.
        vim.given = vim.given.filter(|_| !vim.keys.inserting());
    } else if typed {
        if let Some(c) = r.cursor_range {
            vim.given = Some((c.secondary.index.0, c.primary.index.0));
        }
    }
    if focused {
        // Escape is a key like any other: the text keeps the focus.
        let filter = egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true };
        ui.memory_mut(|m| m.set_focus_lock_filter(id, filter));
        if !vim.keys.inserting() {
            // Keys are commands here, never text to compose.
            ui.output_mut(|o| o.ime = None);
        }
    }
    let look = std::mem::take(&mut vim.look);
    vim.scrolls = look != Look::default();
    if look.by != 0.0 {
        ui.scroll_with_delta(egui::vec2(0.0, -look.by));
    }
    if let Some(align) = look.to {
        let caret = char_range(&TextEdit::load_state(ui.ctx(), id).and_then(|s| s.cursor.char_range()).unwrap_or_default());
        let at = if vim.keys.visual() && vim.keys.cursor >= vim.keys.anchor { caret.end } else { caret.start };
        let rect = r.galley.pos_from_cursor(CCursor::new(at)).translate(r.galley_pos.to_vec2() - moved);
        ui.scroll_to_rect(rect, align);
    }
    vim.view = Some(View { galley: Arc::clone(&r.galley), origin: r.galley_pos, clip: ui.clip_rect() });
}
