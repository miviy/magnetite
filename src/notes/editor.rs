//! The edit and reading surfaces share a single buffer: the document's text
//! exactly as it is on disk. Its format decides the markup shown, the tools
//! and what Enter, Tab, pasting and clicking do. Markdown is written either
//! formatted (the note edited as it reads, see [`formatted`]) or as its
//! source in one text field, like every other format.
mod counter;
mod equation;
mod find;
mod formatted;
mod history;
mod language;
mod line_endings;
mod suggest;
mod toolbar;
pub(crate) mod vim;

use std::{
    borrow::Cow,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use eframe::egui::{
    self,
    text::{CCursor, CCursorRange},
    Align, Id, Key, Modifiers, TextEdit,
};

use super::{
    bullets::ListChoices,
    code,
    images::{
        cache::ImageCache,
        links,
        marks::{Gravity, Marks},
        view::{self, Embed, Hands, Look, Pictures, Placed, Relink, Request},
    },
    format::Format,
    latex, lines, math,
    markdown::{
        self, commands, from_html,
        rich::{
            insert,
            look::{self, Look as TextLook, Restyle},
            Caret, Doc, FieldKind,
        },
        Block, List, Style,
    },
    paper,
    store::{hash_str, OpenNote, MAX_EDIT_BYTES},
    syntax,
    vim::Query,
};
use crate::caret;
use crate::clipboard::{self, Pastes};
use crate::customize::Tool;
use crate::model::{CodeBlocks, ImageDisplay, Settings};
use crate::shortcuts::{Action as Shortcut, Active, Chord, Keymap, Scope};
pub(super) use counter::update as update_counter;
use find::FindBar;
pub(crate) use suggest::Links;
use toolbar::{Action, HistoryAction, HistoryButtons};

#[cfg(test)]
pub(super) use super::markdown::outline;

#[derive(Default)]
pub struct EditorState {
    pub focused: bool,
    /// Reading view is chosen; it shows only in formats that have it.
    reading: bool,
    /// The rules the open document is edited by.
    format: Format,
    reset_widget: bool,
    selection: Range<usize>,
    jump: Option<usize>,
    focus_body: bool,
    find: FindBar,
    /// Notes and headings to link to, while typing after `[[`.
    links: suggest::LinkPopup,
    layout: Option<LayoutCache>,
    pub(super) counter: counter::Counter,
    /// The characters of a code file on screen in the last frame.
    seen: Range<usize>,
    paragraph: Option<ParagraphAtCaret>,
    composing: bool,
    deferred_input: Vec<egui::Event>,
    pastes: Pastes,
    painter: Painter,
    /// Reading mode was requested while typed input was still queued.
    toggle_after_input: bool,
    rename_after_input: bool,
    /// A toolbar command picked in the note bar, applied by `show`.
    pending: Option<Action>,
    /// Undo or Redo clicked in the note bar, applied by `show`.
    history_action: Option<HistoryAction>,
    source_history: SourceHistory,
    /// The equation the caret is in, and the text and caret it was found for.
    equation: Option<AtCaret>,
    /// A LaTeX document's reading view, rebuilt when its text changes, and
    /// whether it was made with equations.
    latex_view: Option<(TextKey, bool, latex::Reading)>,
    /// The selection was moved from outside (the text was rewritten): hand
    /// it to the text field on the next frame.
    reselect: bool,
    /// Scroll to the top on the next frame shown in writing / reading mode.
    /// Set for every opened note, so switching notes starts at the top while
    /// a rename keeps the position. The scroll areas keep stable ids, so
    /// opening notes does not accumulate scroll state.
    reset_scroll: [bool; 2],
    /// Formatted editing's own state.
    rich: formatted::Formatted,
    /// Whether the last frame wrote in formatted mode.
    formatted_mode: Option<bool>,
    /// Decoded images, kept across notes (each image is dropped when it
    /// hasn't been drawn for a while).
    images: ImageCache,
    /// Image markup to insert (finished drops), in order, each at its
    /// drop's mark (at the caret without one).
    inserts: Vec<(String, Option<u64>)>,
    /// Images to point at another file once it was copied.
    relinks: Vec<(Relink, String)>,
    /// Changes to pictures' own markup to make on the next frame.
    changes: Vec<view::Change>,
    /// The toolbar asked for a new drawing.
    pub(crate) request_drawing: bool,
    /// Where files still being copied go, followed through edits.
    marks: Marks,
    /// Relinks a later choice for the same image replaced: their files
    /// change nothing when they arrive.
    superseded: Vec<u64>,
    /// Relinks waiting in the file chooser, with the earlier requests for
    /// the same image they replace once a file is chosen.
    choosing: Vec<(u64, Vec<u64>)>,
    caret_line: Option<CaretLine>,
    /// What a mode of the editor makes of the text cursor; `None` draws it as
    /// chosen in Settings. Read when the text is drawn.
    pub(crate) caret_mode: Option<caret::Mode>,
    /// A scroll to this character, repeated for a moment while pictures
    /// above it load and change size: (character, image generation, when).
    settle: Option<(usize, u64, Instant)>,
    /// Vim mode, while it is on.
    vim: Option<Box<vim::VimMode>>,
    /// Vim mode starts the next note in insert mode, as Settings asks.
    vim_types: bool,
    /// Vim mode, if it is on, starts typing in this note.
    vim_begins: bool,
    zoomed: Zoomed,
    page: Seen,
}

/// What keeps the text in place when the note's zoom changes: what is under
/// the pointer of a pinch or a scroll wheel, else the top of the view.
#[derive(Default)]
struct Zoomed {
    /// The zoom drawn last, for this note.
    last: Option<f32>,
    /// Where on screen the pointer zoomed.
    at: Option<f32>,
    /// Where the last frame drew the editor.
    area: Option<egui::Rect>,
    /// Where the source text started on screen, and the blocks of the
    /// reading view (then where the last one ended).
    text_top: f32,
    tops: Vec<f32>,
    /// What the last passes of the reading view kept in place, and whether
    /// it is to be put right once more: a table still has the row heights of
    /// the old zoom in the first pass at a new one.
    settling: Option<(HeldBlock, bool)>,
}

/// A place in the reading view that stays at `y` on screen.
#[derive(Clone, Copy)]
struct HeldBlock {
    y: f32,
    block: usize,
    /// How far down the block it is (0 to 1, more past the end).
    part: f32,
}

impl Zoomed {
    /// The note is drawn at `zoom` now. If that changed: where on screen to
    /// keep the text in place (inside `None`: at the top of the view).
    fn take(&mut self, zoom: f32) -> Option<Option<f32>> {
        let at = self.at.take();
        self.last.replace(zoom).is_some_and(|last| last != zoom).then_some(at)
    }

    /// The place in the source text last drawn (as `galley`) at `y` on
    /// screen: a character of its line, and how many lines further down
    /// (less than one, or past the end). `None` in the margin above it.
    fn char_at(&self, galley: &egui::Galley, y: f32) -> Option<(CCursor, f32)> {
        let y = y - self.text_top;
        if y < 0.0 {
            return None;
        }
        let at = galley.cursor_from_pos(egui::vec2(0.0, y));
        let row = galley.pos_from_cursor(at);
        Some((at, (y - row.top()) / row.height().max(1.0)))
    }

    /// The place in the reading view last drawn at `y` on screen.
    fn block_at(&self, y: f32) -> Option<HeldBlock> {
        // Still being put there: the last pass drew it a little off.
        if let Some((held, _)) = self.settling.filter(|(h, _)| h.y == y) {
            return Some(held);
        }
        let last = self.tops.len().checked_sub(2)?;
        let i = self.tops.partition_point(|top| *top <= y).checked_sub(1)?.min(last);
        let (top, bottom) = (self.tops[i], self.tops[i + 1]);
        Some(HeldBlock { y, block: i, part: (y - top) / (bottom - top).max(1.0) })
    }

    /// The reading view was drawn with its blocks at `tops`: keep `held` in
    /// place, or what was held in the last pass.
    fn blocks_drawn(&mut self, ui: &egui::Ui, held: Option<HeldBlock>, tops: Vec<f32>) {
        let again = self.settling.and_then(|(h, again)| again.then_some(h));
        self.settling = held.map(|h| (h, true)).or(again.map(|h| (h, false)));
        if let Some(h) = held.or(again) {
            if let (Some(top), Some(bottom)) = (tops.get(h.block), tops.get(h.block + 1)) {
                keep_in_place(ui, top + h.part * (bottom - top), h.y);
            }
        }
        self.tops = tops;
    }
}

/// What is drawn at `now` on screen belongs at `y`: scroll it there. This
/// pass is laid out again before it is shown, so nothing jumps. The scroll
/// area must not animate, or it would show the way there.
fn keep_in_place(ui: &egui::Ui, now: f32, y: f32) {
    if (now - y).abs() >= 0.5 {
        ui.scroll_with_delta(egui::vec2(0.0, y - now));
        ui.ctx().request_discard("the note was zoomed");
    }
}

/// Where the page was drawn last. A click is aimed at that, but the page may
/// have moved by the frame that takes it (a wheel still gliding, a jump on its
/// way), which would put the caret in another place or line.
#[derive(Default)]
struct Seen {
    top: f32,
    pass: u64,
    /// A mouse button goes down or up on the page in this frame.
    clicked: bool,
}

impl Seen {
    /// Where to draw a page that starts at `now` on screen: there, or, with
    /// `hold`, where the last pass drew it.
    fn top(&mut self, ctx: &egui::Context, now: f32, hold: bool) -> f32 {
        let pass = ctx.cumulative_pass_nr();
        if !hold || self.pass + 1 != pass {
            self.top = now;
        }
        self.pass = pass;
        self.top
    }
}

/// Whether a mouse button goes down or up inside `area` in this frame.
fn clicked_in(ui: &egui::Ui, area: egui::Rect) -> bool {
    ui.input(|i| (i.pointer.any_pressed() || i.pointer.any_released()) && i.pointer.interact_pos().is_some_and(|p| area.contains(p)))
}

/// The format painter. What it picked up in one note goes into others too.
#[derive(Clone, Copy, Default)]
struct Painter {
    look: Option<TextLook>,
    painting: Painting,
}

/// Whether text the mouse selects is painted.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Painting {
    #[default]
    Off,
    Once,
    /// Until it is turned off.
    Keep,
}

impl Painter {
    fn on(self) -> bool {
        self.painting != Painting::Off
    }

    /// Run the part of `action` that is the painter's own (`pick` gives the
    /// look of the selection), and return the look to give the selection.
    fn take(&mut self, action: Action, pick: impl FnOnce() -> Option<TextLook>) -> Option<TextLook> {
        match action {
            Action::Tool(Tool::Painter) if self.on() => self.painting = Painting::Off,
            Action::KeepPainting if self.on() => self.painting = Painting::Keep,
            Action::Tool(Tool::Painter) | Action::KeepPainting | Action::CopyFormatting => {
                // Code has no formatting to pick up.
                let look = pick()?;
                self.look = Some(look);
                match action {
                    Action::CopyFormatting => {}
                    Action::KeepPainting => self.painting = Painting::Keep,
                    _ => self.painting = Painting::Once,
                }
            }
            Action::PasteFormatting => return self.look,
            Action::Paint => return self.look.filter(|_| self.on()),
            _ => {}
        }
        None
    }

    /// Something was painted.
    fn painted(&mut self) {
        if self.painting == Painting::Once {
            self.painting = Painting::Off;
        }
    }
}

/// What `action` does to the formatting of the text selected, if that is
/// what it does.
fn restyling(action: Action, painter: &mut Painter, settings: &Settings, pick: impl FnOnce() -> Option<TextLook>) -> Option<Restyle> {
    if action == Action::Tool(Tool::ClearFormatting) {
        return Some(Restyle::Clear { headings: settings.clear_headings, lists: settings.clear_lists, links: settings.clear_links });
    }
    painter.take(action, pick).map(|look| Restyle::Paint { look, lines: settings.paint_lines })
}

impl EditorState {
    /// An editor outside the active section no longer draws frames.
    pub fn trim_hidden_images(&mut self, ctx: &egui::Context) {
        self.images.trim_hidden(ctx);
    }

    /// Where the last frame drew the editor.
    pub fn area(&self) -> Option<egui::Rect> {
        self.zoomed.area
    }

    /// The zoom is changed by the pointer at `y`: what is there stays there.
    pub fn zoom_at(&mut self, y: f32) {
        self.zoomed.at = Some(y);
    }

    /// An input method is composing text. The buffer then holds provisional
    /// text the user has not committed, so it must not be saved or formatted.
    pub fn composing(&self) -> bool {
        self.composing
    }

    /// Reset for another note. Input still queued for the previous note
    /// (`deferred_input`) is dropped on purpose: it must never be replayed
    /// into a different note.
    pub fn on_note_opened(&mut self) {
        *self = Self {
            reset_widget: true,
            reading: self.reading,
            format: self.format,
            reset_scroll: [true; 2],
            images: std::mem::take(&mut self.images),
            vim: self.vim.take().map(|vim| Box::new(vim.reopened(self.vim_types))),
            vim_types: self.vim_types,
            pastes: std::mem::take(&mut self.pastes),
            painter: self.painter,
            ..Self::default()
        };
    }

    /// How Markdown is read changed (`markdown::set_highlighting`): read the
    /// open note again. Undo starts over, as when the editing mode changes.
    pub fn read_again(&mut self) {
        self.rich.read_again();
        self.layout = None;
        self.equation = None;
        self.counter = counter::Counter::default();
        self.find.read_again();
        // The look it picked up may have a highlight.
        self.painter = Painter::default();
        if let Some(vim) = &mut self.vim {
            vim.read_again();
        }
    }

    /// The open note was reloaded from disk: like opening it, but files
    /// still being copied for it keep their places (followed into the new
    /// text on the next frame), and finished ones still go in.
    pub fn on_note_reloaded(&mut self) {
        let marks = std::mem::take(&mut self.marks);
        let superseded = std::mem::take(&mut self.superseded);
        let choosing = std::mem::take(&mut self.choosing);
        let inserts = std::mem::take(&mut self.inserts);
        let relinks = std::mem::take(&mut self.relinks);
        let changes = std::mem::take(&mut self.changes);
        // Vim mode goes on typing, or not.
        let begins = self.vim_begins || self.vim.as_ref().is_some_and(|vim| vim.begin || vim.keys.inserting());
        self.on_note_opened();
        if let Some(vim) = &mut self.vim {
            vim.begin = begins;
        }
        (self.marks, self.superseded, self.choosing) = (marks, superseded, choosing);
        (self.inserts, self.relinks, self.changes) = (inserts, relinks, changes);
    }

    /// Insert image markup into the open note on the next frame, at the
    /// drop's `mark` (at the caret without one).
    pub(crate) fn insert_image(&mut self, markup: String, mark: Option<u64>) {
        self.inserts.push((markup, mark));
    }

    /// The open note moved from `from` to `to` (or stayed, `from == to`),
    /// and the image files and folders in `moved` (old, new) moved: rewrite
    /// the links of pictures still waiting to go in, as the note's own
    /// links were.
    pub(crate) fn note_moved(&mut self, from: &str, to: &str, moved: &[(String, String)]) {
        let mv = links::Move { from, to, moved };
        // A note that stayed changes only links to files that moved.
        let rewrite = |text: &str| if from == to { links::follow_files(text, from, moved) } else { links::rewrite(text, &mv) };
        for (markup, _) in &mut self.inserts {
            let edits = rewrite(markup);
            *markup = links::apply(markup, &edits);
        }
        // A destination alone is rewritten as the link it will be.
        let follow = |dest: &mut String| {
            let link = format!("![]({dest})");
            let edits = rewrite(&link);
            let link = links::apply(&link, &edits);
            if let Some(moved) = link.strip_prefix("![](").and_then(|l| l.strip_suffix(')')) {
                *dest = moved.to_owned();
            }
        };
        for (relink, dest) in &mut self.relinks {
            follow(&mut relink.dest);
            follow(dest);
        }
    }

    /// Point an image of the open note at a new destination on the next frame.
    pub(crate) fn relink_image(&mut self, relink: Relink, dest: String) {
        self.relinks.push((relink, dest));
    }

    /// Make `change` on the next frame, if the text it changes is still there.
    pub(crate) fn change_picture(&mut self, change: view::Change) {
        self.changes.push(change);
    }

    /// Mark the byte `at` of the open note (`text`) as where one file goes.
    pub(crate) fn mark_at(&mut self, text: &str, at: usize) -> u64 {
        self.marks.add(text, at, Gravity::Before, 1)
    }

    /// Where the open note (`text`) links the picture `relink` names: at its
    /// mark if the link there is as it was, or, for one without a mark, the
    /// only link with its destination. Never a guess between two.
    pub(crate) fn picture_at(&mut self, text: &str, relink: &Relink) -> Option<Range<usize>> {
        self.marks.follow(text);
        match relink.mark.and_then(|m| self.marks.span(m)) {
            Some((span, lost)) => (!lost && text.get(span.clone()).is_some()).then_some(span),
            None => view::only_span(text, &relink.dest),
        }
    }

    /// Mark the picture whose link is at `span` of the open note.
    pub(crate) fn mark_picture(&mut self, text: &str, span: Range<usize>) -> u64 {
        self.marks.add_span(text, span)
    }

    /// Keep `mark` after a file for it arrives or fails, until it is
    /// released once more.
    pub(crate) fn hold_mark(&mut self, mark: Option<u64>) {
        if let Some(mark) = mark {
            self.marks.hold(mark);
        }
    }

    /// Mark the caret of the open note (`text`) as where `files` chosen
    /// files go once copied.
    pub(crate) fn mark_caret(&mut self, text: &str, files: usize) -> u64 {
        self.marks.add(text, commands::byte_at(text, self.selection.end), Gravity::Before, files)
    }

    /// A file for `mark` won't arrive (it failed, or the chooser closed).
    pub(crate) fn release_mark(&mut self, mark: Option<u64>) {
        if let Some(mark) = mark {
            self.marks.release(mark);
            if self.marks.span(mark).is_none() {
                self.superseded.retain(|m| *m != mark);
                self.choosing.retain(|(m, _)| *m != mark);
                // A chooser that returns a file later has nothing left of it to replace.
                for (_, earlier) in &mut self.choosing {
                    earlier.retain(|m| *m != mark);
                }
            }
        }
    }

    /// Whether the open note still waits for a file at `mark`: not once it
    /// was closed or opened again, which forgets its marks.
    pub(crate) fn has_mark(&self, mark: u64) -> bool {
        self.marks.span(mark).is_some()
    }

    /// The file chooser for the relink at `mark` returned a file: it now
    /// replaces earlier requests for the same image.
    pub(crate) fn chosen(&mut self, mark: Option<u64>) {
        if let Some(i) = self.choosing.iter().position(|(m, _)| Some(*m) == mark) {
            let (_, earlier) = self.choosing.swap_remove(i);
            self.superseded.extend(earlier);
        }
    }

    /// The open note's text became `text` outside the editor through
    /// `edits` on `before` (its image links followed a move): keep the
    /// caret at `selection`, keep marks on their places, and start a new
    /// undo history, since the old one would bring the old links back.
    pub(crate) fn text_replaced(&mut self, selection: Range<usize>, before: &str, edits: &[links::Edit], text: &str) {
        // The marks may not have seen the last frame's typing yet.
        self.marks.follow(before);
        self.marks.follow_rewrite(edits, text);
        self.selection = selection;
        self.reset_widget = true;
        // The new text field state has no caret of its own: hand it this one.
        self.reselect = true;
        self.jump = None;
        self.layout = None;
    }

    /// The open note's text became `text` outside the editor through
    /// `edits` on `before` (its note links followed a move or a new
    /// title), keeping its undo history: drop places and images waiting
    /// for a file follow the edits exactly, as they follow typing. A change
    /// that made `before` and wasn't followed yet (a rename's new title
    /// heading) is followed first.
    pub(crate) fn text_edited(&mut self, before: &str, edits: &[links::Edit], text: &str) {
        self.marks.follow(before);
        self.marks.follow_edits(edits, text);
    }

    pub(crate) fn selection(&self) -> Range<usize> {
        self.selection.clone()
    }

    /// Look at an image file again soon (it was just written).
    pub(crate) fn refresh_image(&mut self, path: &Path) {
        self.images.refresh(path);
    }

    /// The rules the open document is edited by.
    pub fn format(&self) -> Format {
        self.format
    }
}

/// Follow the open document's format (it changes when the document's
/// extension or the Markdown in plain text setting does). Called before
/// anything about the note is drawn.
pub(crate) fn sync(ed: &mut EditorState, note: &OpenNote, settings: &Settings) {
    ed.format = note.format().editing(settings.markdown_in_text);
}

/// Leave keyboard focus where it is instead of moving it to the text
/// (a new document is named first).
pub(crate) fn hold_focus(ed: &mut EditorState) {
    ed.focus_body = false;
}

/// Put the caret back in the text, where it was.
pub(crate) fn focus_body(ed: &mut EditorState) {
    ed.focus_body = !is_reading(ed);
}

/// The note line the caret is on, cached until the caret or text changes.
struct CaretLine {
    cursor: usize,
    edited: Option<Instant>,
    saved_hash: u64,
    line: usize,
}

fn caret_line(note: &OpenNote, ed: &mut EditorState) -> usize {
    let cursor = ed.selection.end;
    if let Some(c) = ed.caret_line.as_ref().filter(|c| c.cursor == cursor && c.edited == note.last_edit && c.saved_hash == note.saved_hash) {
        return c.line;
    }
    let byte = commands::byte_at(&note.text, cursor);
    let line = note.text.as_bytes()[..byte].iter().filter(|b| **b == b'\n').count();
    ed.caret_line = Some(CaretLine { cursor, edited: note.last_edit, saved_hash: note.saved_hash, line });
    line
}

/// Start writing in a just-created note: edit mode, caret at `char_index`.
pub(crate) fn start_writing(ed: &mut EditorState, char_index: usize) {
    ed.reading = false;
    ed.vim_begins = true;
    jump_to(ed, char_index);
}

pub(super) fn find_open(ed: &EditorState) -> bool {
    ed.find.open
}

pub(super) fn toggle_find(ed: &mut EditorState) {
    if ed.find.open {
        ed.find.open = false;
        ed.focus_body = true;
    } else {
        ed.find.start();
    }
}

/// Identifies one state of the open note's text without hashing it.
type TextKey = (u64, Option<Instant>, usize);

/// The equation at a caret (its place and source), and the text and caret it
/// was found for.
type AtCaret = (TextKey, usize, Option<(Range<usize>, String)>);

/// Avoid traversing from the start of a long note on hover-only repaints.
struct ParagraphAtCaret {
    format: Format,
    cursor: usize,
    edited: Option<Instant>,
    saved_hash: u64,
    on: toolbar::On,
}

/// The formatting controls, drawn by the note bar: the chosen `tools` that
/// work in the document's format, as many as fit in `budget` points. The
/// picked command is applied to the text by the next [`show`]. The list
/// menus change `lists`.
pub(super) fn toolbar(
    ui: &mut egui::Ui,
    note: &OpenNote,
    ed: &mut EditorState,
    tools: &[Tool],
    budget: f32,
    keymap: &Keymap,
    lists: &mut ListChoices,
) {
    let start = ui.cursor().left();
    // Text rewritten from outside (`reselect`) is taken in by the next `show`.
    let buttons = if ed.reset_widget || ed.reselect || !settled(ed) && !asking(ed) {
        HistoryButtons::default()
    } else if ed.formatted_mode == Some(true) {
        ed.rich.history_buttons()
    } else if let Some(vim) = &ed.vim {
        vim.history_buttons()
    } else {
        ed.source_history.buttons(&ed.selection)
    };
    ed.history_action = toolbar::history(ui, buttons);
    if tools.is_empty() {
        return;
    }
    crate::icons::separator(ui);
    let budget = budget - (ui.cursor().left() - start);
    let on = if ed.formatted_mode == Some(true) { ed.rich.styles_on() } else { caret_styles(note, ed) };
    let on = toolbar::On { painting: ed.painter.on(), ..on };
    match toolbar::show(ui, ed.format, on, tools, budget, keymap, lists) {
        // Not a change to the text: the canvas opens over the note.
        Some(Action::Tool(Tool::Drawing)) => ed.request_drawing = true,
        Some(action) => ed.pending = Some(action),
        None => {}
    }
}

/// Draw a toolbar tool's icon as it looks in `format`, for lists of tools
/// outside the toolbar.
pub(crate) fn paint_tool_icon(ui: &egui::Ui, center: egui::Pos2, tool: Tool, format: Format, color: egui::Color32) {
    toolbar::paint_icon(ui, center, tool, format, color);
}

/// Style of the caret's line, cached until the caret or text changes.
fn caret_styles(note: &OpenNote, ed: &mut EditorState) -> toolbar::On {
    let cursor = ed.selection.end;
    let format = ed.format;
    let current = ed.paragraph.as_ref().filter(|p| {
        p.format == format && p.cursor == cursor && p.edited == note.last_edit && p.saved_hash == note.saved_hash
    });
    match current {
        Some(p) => p.on,
        None => {
            let line = commands::current_line(&note.text, cursor);
            let list = if format == Format::Markdown { markdown::classify(line).kind.list() } else { None };
            let on = toolbar::On { level: format.style_of(line), list, ..Default::default() };
            ed.paragraph = Some(ParagraphAtCaret { format, cursor, edited: note.last_edit, saved_hash: note.saved_hash, on });
            on
        }
    }
}

/// How far around what is on screen a code file is in colour, in characters:
/// a few hundred lines. Colours for all of a long file would make every key
/// and every frame of it slow.
const LIT_AROUND: usize = 12_000;

struct LayoutCache {
    format: Format,
    style: Style,
    width: f32,
    pixels_per_point: f32,
    /// `theme::font_generation` when laid out.
    fonts: u64,
    needle: Query,
    active: Option<usize>,
    /// The link index generation broken links were marked for.
    links: Option<u64>,
    /// The characters of a code file that have their colours.
    lit: Range<usize>,
    galley: Arc<egui::Galley>,
    /// The note the text belongs to and the images found in it.
    note: String,
    root: PathBuf,
    embeds: Vec<Embed>,
    gaps: Option<Gaps>,
}

impl LayoutCache {
    /// The galley the text field shows.
    fn shown(&self) -> &Arc<egui::Galley> {
        self.gaps.as_ref().map_or(&self.galley, |g| &g.galley)
    }
}

/// The galley with room for images, and where they go.
struct Gaps {
    base: Arc<egui::Galley>,
    generation: u64,
    look: Look,
    galley: Arc<egui::Galley>,
    placed: Vec<Placed>,
}

pub(crate) fn jump_to(ed: &mut EditorState, char_index: usize) {
    ed.jump = Some(char_index);
    ed.selection = char_index..char_index;
    ed.focus_body = !is_reading(ed);
}

/// The selection, as char indices.
pub(crate) fn selection(ed: &EditorState) -> (usize, usize) {
    (ed.selection.start, ed.selection.end)
}

/// Move the selection after the note's text was rewritten from outside,
/// without scrolling.
pub(crate) fn set_selection(ed: &mut EditorState, selection: Range<usize>) {
    ed.selection = selection;
    ed.reselect = true;
}

/// Reading view is showing: it was chosen and the format has one.
pub(super) fn is_reading(ed: &EditorState) -> bool {
    ed.reading && ed.format.reading_view()
}

/// Nothing typed into formatted editing is waiting to be written. Only asked
/// while it is the writing mode: in source editing it never runs to catch up.
fn formatted_idle(ed: &EditorState) -> bool {
    ed.formatted_mode != Some(true) || ed.rich.idle()
}

/// Everything typed is in the note: no input method composition, and no
/// input waiting behind a command for the next frame.
pub(crate) fn settled(ed: &EditorState) -> bool {
    !ed.composing && ed.deferred_input.is_empty() && formatted_idle(ed) && !asking(ed)
}

/// The note is about to be printed, copied or left: an equation being written
/// goes into it first, when it is drawn next ([`settled`] waits for that).
pub(crate) fn finish_form(ed: &mut EditorState) {
    if ed.formatted_mode == Some(true) && !(ed.reading && ed.format.reading_view()) {
        ed.rich.finish_equation();
    }
}

/// A put in Vim mode waits for the clipboard's text, a frame at most.
pub(crate) fn asking(ed: &EditorState) -> bool {
    ed.vim.as_ref().is_some_and(|vim| vim.keys.asking())
}

/// An input method's unfinished text won't be finished (the note is being
/// left, or the mode switched): lines it was to replace come back.
pub(crate) fn give_back(ed: &mut EditorState, note: &mut OpenNote) {
    if ed.rich.give_back(&mut note.text) {
        ed.rich.lead(&mut ed.marks);
        note.last_edit = Some(Instant::now());
        ed.composing = false;
    }
}

/// Shows a text box that keeps the focus through a click elsewhere while
/// `hold`, so typing queued behind a command (written a command a frame)
/// goes in first. A click on something that takes no typing (a sidebar row,
/// a button) leaves the text focused until it has; another text box still
/// takes the focus when clicked, and the queue goes with it.
pub(crate) fn keep_focus<R>(ctx: &egui::Context, hold: bool, show: impl FnOnce() -> R) -> R {
    if !hold {
        return show();
    }
    let was =
        ctx.options_mut(|o| std::mem::replace(&mut o.input_options.surrender_focus_on, egui::SurrenderFocusOn::Never));
    let shown = show();
    ctx.options_mut(|o| o.input_options.surrender_focus_on = was);
    shown
}

/// How many input events wait behind a command (they are written a command
/// a frame).
pub(crate) fn queued(ed: &EditorState) -> usize {
    let rich = if ed.formatted_mode == Some(true) { ed.rich.queued_len() } else { 0 };
    ed.deferred_input.len() + rich
}

pub(super) fn toggle_mode(ed: &mut EditorState) {
    // Reading mode has no text field to finish an IME composition in: wait
    // until the composition is committed or cancelled.
    if ed.composing || !ed.format.reading_view() {
        return;
    }
    if !ed.deferred_input.is_empty() || !formatted_idle(ed) || asking(ed) {
        // Apply queued typing first; `show` switches modes afterwards.
        ed.toggle_after_input = true;
        return;
    }
    ed.reading = !ed.reading;
    ed.jump = Some(ed.selection.start);
    ed.find.open = false;
    ed.focused = false;
    ed.focus_body = !ed.reading;
}

#[derive(Default)]
pub struct EditorOutput {
    pub changed: bool,
    pub open_link: Option<String>,
    pub rename: bool,
    /// Files dropped on the note, to add at the caret.
    pub dropped: Vec<PathBuf>,
    /// The mark at the caret where `dropped` go.
    pub drop_mark: Option<u64>,
    /// Found files that weren't linked: their image was deleted or changed
    /// while the file was copied.
    pub missed: usize,
    /// Text wasn't pasted, or an equation written: with it the document could no longer be opened
    /// here ([`MAX_EDIT_BYTES`]).
    pub too_large: bool,
    /// Image requests the notes UI carries out (open, reveal, relink).
    pub images: Vec<Request>,
    /// A link to a note that doesn't exist was inserted from the
    /// suggestions: create that note (the destination as written).
    pub create_note: Option<String>,
    /// Vim mode's `:w`: save the note now.
    pub save: bool,
}

fn cursors(selection: &Range<usize>) -> CCursorRange {
    CCursorRange::two(CCursor::new(selection.start), CCursor::new(selection.end))
}

fn char_range(cursors: &CCursorRange) -> Range<usize> {
    let range = cursors.as_sorted_char_range();
    range.start.0..range.end.0
}

fn select(ctx: &egui::Context, id: Id, selection: &Range<usize>) {
    put_cursors(ctx, id, cursors(selection));
}

fn put_cursors(ctx: &egui::Context, id: Id, cursors: CCursorRange) {
    let mut state = TextEdit::load_state(ctx, id).unwrap_or_default();
    state.cursor.set_char_range(Some(cursors));
    state.store(ctx, id);
}

/// Let this frame's arrow keys step over a Windows line ending in field `id`
/// as over one character. `redo`: the field has something to redo.
fn cross_line_endings(ui: &egui::Ui, id: Id, text: &str, redo: bool) {
    if !text.contains('\r') || !ui.memory(|m| m.has_focus(id)) {
        return;
    }
    if let Some(cursors) = TextEdit::load_state(ui.ctx(), id).and_then(|s| s.cursor.char_range()) {
        let os = ui.ctx().os();
        ui.input_mut(|i| line_endings::cross(&mut i.events, text, cursors, redo, os));
    }
}

/// Move the caret field `id` was left with (by a key or the pointer) out of a
/// Windows line ending.
fn leave_line_ending(ctx: &egui::Context, id: Id, text: &str, state: &egui::text_edit::TextEditState) {
    if let Some(left) = state.cursor.char_range() {
        let outside = line_endings::cursors_outside(text, left);
        if outside != left {
            put_cursors(ctx, id, outside);
        }
    }
}

// Native typing, toolbar commands, and reading-mode checkbox clicks use the
// same undo history. Save the preceding contents before an external mutation.
fn checkpoint(ctx: &egui::Context, id: Id, text: &str, selection: &Range<usize>) {
    let mut state = TextEdit::load_state(ctx, id).unwrap_or_default();
    let mut undo = state.undoer();
    undo.add_undo(&(cursors(selection), text.to_owned()));
    state.set_undoer(undo);
    state.store(ctx, id);
}

/// What the source editor's text field can undo and redo. The field only
/// shows its history as a copy of every text in it, so this is worked out when
/// a step is taken and kept up to date by the edits after it.
#[derive(Clone, Copy, Default)]
struct SourceHistory {
    undo: bool,
    /// The caret the next redo starts from: moving it ends what can be redone.
    redo: Option<CCursorRange>,
}

impl SourceHistory {
    fn buttons(&self, selection: &Range<usize>) -> HistoryButtons {
        HistoryButtons { undo: self.undo, redo: self.redo.is_some_and(|caret| char_range(&caret) == *selection) }
    }
}

/// A caret and text the source editor's history can go back to.
type HistoryPoint = (CCursorRange, String);

/// Follow `history` from `now` to the next point where the text differs. The
/// text field also keeps points where only the caret moved.
fn next_text(history: &mut egui::util::undoer::Undoer<HistoryPoint>, now: &HistoryPoint, action: HistoryAction) -> Option<HistoryPoint> {
    let mut at = now.clone();
    loop {
        at = match action {
            HistoryAction::Undo => history.undo(&at),
            HistoryAction::Redo => history.redo(&at),
        }?
        .clone();
        if at.1 != now.1 {
            return Some(at);
        }
    }
}

/// Undo or redo one change in source editing. Returns whether there was one.
fn step_history(ctx: &egui::Context, id: Id, note: &mut OpenNote, ed: &mut EditorState, action: HistoryAction) -> bool {
    let mut state = TextEdit::load_state(ctx, id).unwrap_or_default();
    let mut history = state.undoer();
    let now = (state.cursor.char_range().unwrap_or_else(|| cursors(&ed.selection)), note.text.clone());
    // Typing the text field has made no point of yet counts too.
    history.feed_state(ctx.input(|i| i.time), &now);
    let Some(mut point) = next_text(&mut history, &now, action) else {
        match action {
            HistoryAction::Undo => ed.source_history.undo = false,
            HistoryAction::Redo => ed.source_history.redo = None,
        }
        return false;
    };
    // The field keeps carets as its keys and clicks left them. The history
    // goes on from the caret the note gets, or it couldn't be redone.
    let outside = line_endings::cursors_outside(&point.1, point.0);
    if outside != point.0 {
        point.0 = outside;
        history.add_undo(&point);
    }
    let more = next_text(&mut history.clone(), &point, action).is_some();
    let (caret, text) = point;
    ed.source_history = match action {
        HistoryAction::Undo => SourceHistory { undo: more, redo: Some(caret) },
        HistoryAction::Redo => SourceHistory { undo: true, redo: more.then_some(caret) },
    };
    ed.selection = char_range(&caret);
    note.text = text;
    state.cursor.set_char_range(Some(caret));
    state.set_undoer(history);
    state.store(ctx, id);
    true
}

/// The undo or redo keys the text field knows, taken from this frame's input.
fn take_history_key(ui: &egui::Ui) -> Option<HistoryAction> {
    ui.input_mut(|i| {
        let (at, action) = i.events.iter().enumerate().find_map(|(at, event)| match event {
            egui::Event::Key { key, pressed: true, modifiers, .. } => Some((at, HistoryAction::from_key(*key, *modifiers)?)),
            _ => None,
        })?;
        i.events.remove(at);
        Some(action)
    })
}

/// The link index generation, and whether a link destination leads nowhere.
type BrokenLinks<'a> = (Option<u64>, &'a dyn Fn(&str) -> bool);

// The layouter closure passes each input through; grouping them would only
// add a struct built every frame.
#[allow(clippy::too_many_arguments)]
fn layout(
    cache: &mut Option<LayoutCache>,
    ui: &egui::Ui,
    text: &str,
    width: f32,
    format: Format,
    style: Style,
    search: (&Query, Option<usize>),
    editing: bool,
    broken: BrokenLinks,
    seen: &Range<usize>,
    pics: &mut Pictures<'_>,
) -> Arc<egui::Galley> {
    let base = text_layout(cache, ui, text, width, format, style, search, editing, broken, seen, pics);
    let Some(c) = cache.as_mut() else { return base };
    if pics.look.display != ImageDisplay::Inline || c.embeds.is_empty() {
        c.gaps = None;
        return base;
    }
    // Sizes change only when the cache learns something (its generation).
    let generation = pics.cache.generation();
    if let Some(g) = c.gaps.as_ref().filter(|g| Arc::ptr_eq(&g.base, &base) && g.generation == generation && g.look == pics.look) {
        return Arc::clone(&g.galley);
    }
    let items = view::sized(pics, ui.ctx(), &c.embeds, width);
    let (galley, placed) = view::open_gaps(&base, &items, width);
    c.gaps = Some(Gaps { base, generation, look: pics.look, galley: Arc::clone(&galley), placed });
    galley
}

/// The highlighted text alone, laid out again only when something changed.
/// `seen`: the characters on screen, for the colours of code.
#[allow(clippy::too_many_arguments)]
fn text_layout(
    cache: &mut Option<LayoutCache>,
    ui: &egui::Ui,
    text: &str,
    width: f32,
    format: Format,
    style: Style,
    search: (&Query, Option<usize>),
    editing: bool,
    broken: BrokenLinks,
    seen: &Range<usize>,
    pics: &Pictures<'_>,
) -> Arc<egui::Galley> {
    let (needle, active) = search;
    let (links, broken) = broken;
    let pixels_per_point = ui.ctx().pixels_per_point();
    let fonts = crate::theme::font_generation();
    if let Some(c) = cache {
        if c.format == format
            && c.style == style
            && c.width == width
            && c.fonts == fonts
            && c.pixels_per_point == pixels_per_point
            && c.needle == *needle
            && c.active == active
            && c.note == pics.note
            && c.root == pics.root
            && c.links == links
            && c.lit.start <= seen.start
            && seen.end <= c.lit.end
            && c.galley.text() == text
        {
            if !editing {
                return Arc::clone(&c.galley);
            }
            // While editing, laying out egui's cached job each frame keeps its
            // per-paragraph layouts alive across key releases, so the next
            // keystroke can reuse untouched rows.
            return ui.fonts_mut(|fonts| fonts.layout_job((*c.galley.job).clone()));
        }
    }
    let mut hits = markdown::matches(text, &needle.text);
    hits.retain(|hit| needle.accepts(text, hit));
    let (mut job, lit) = match format.language() {
        Some(language) => {
            let lit = seen.start.saturating_sub(LIT_AROUND)..seen.end.saturating_add(LIT_AROUND);
            (lines::code(text, language, style, &hits, active, commands::byte_range(text, lit.clone())), lit)
        }
        None => (format.highlight(text, style, &hits, active, broken), 0..usize::MAX),
    };
    job.wrap.max_width = width;
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    // The images are found again only when the text or the note changed.
    // Only Markdown has pictures.
    let embeds = match cache.take() {
        _ if format != Format::Markdown => Vec::new(),
        Some(c) if c.format == format && c.note == pics.note && c.root == pics.root && c.galley.text() == text => c.embeds,
        _ => view::embeds(text, pics.root, pics.note),
    };
    *cache = Some(LayoutCache {
        format,
        style,
        fonts,
        width,
        pixels_per_point,
        needle: needle.clone(),
        active,
        links,
        lit,
        galley: Arc::clone(&galley),
        note: pics.note.to_owned(),
        root: pics.root.to_path_buf(),
        embeds,
        gaps: None,
    });
    galley
}

fn consume(ui: &egui::Ui, modifiers: Modifiers, key: Key) -> bool {
    ui.input_mut(|i| i.consume_key(modifiers, key))
}

fn may_change_text_or_selection(event: &egui::Event) -> bool {
    use egui::Event;
    matches!(
        event,
        Event::Key { pressed: true, .. }
            | Event::Text(_)
            | Event::Paste(_)
            | Event::Cut
            | Event::Ime(_)
            | Event::PointerButton { pressed: true, .. }
    )
}

/// TextEdit owns the caret. If a cursor move or edit and an editor command arrive
/// together, let TextEdit apply the earlier events before running the command
/// (or a paste, whose text depends on where it goes).
/// Around Windows line endings, a one-character move after an edit waits too.
fn order_editor_input(ui: &egui::Ui, deferred: &mut Vec<egui::Event>, keymap: &Keymap, text: &str) {
    use egui::Event;
    let os = ui.ctx().os();
    ui.input_mut(|input| {
        if !deferred.is_empty() {
            input.events.splice(0..0, deferred.drain(..));
        }
        let stranded = text.contains('\r').then(|| line_endings::stranded(&input.events, false, os)).flatten();
        let mut earlier_edit = false;
        for (index, event) in input.events.iter().enumerate() {
            let command = matches!(event, Event::Key { pressed: true, key, modifiers, .. }
                if modifiers.command || (matches!(key, Key::Enter | Key::Tab)
                    && (*modifiers == Modifiers::NONE || *modifiers == Modifiers::SHIFT))
                    || Chord::from_event(*key, *modifiers).is_some_and(|c| keymap.binds(c, &[Scope::Note, Scope::Editor])))
                || matches!(event, Event::Paste(_))
                || stranded == Some(index);
            if earlier_edit && command {
                *deferred = input.events.split_off(index);
                break;
            }
            earlier_edit |= may_change_text_or_selection(event);
        }
    });
    if !deferred.is_empty() {
        ui.ctx().request_repaint();
    }
}

/// What to say when [`EditorOutput::too_large`].
pub const TOO_LARGE: &str = "That's too much text for one document, so it wasn't added. Magnetite edits documents of up to 2 MB.";

/// Whether `text` can be opened again after a paste of `pasted` bytes over
/// `replaced`. A document already too large can still shrink.
fn has_room(text: &str, replaced: usize, pasted: usize) -> bool {
    pasted < replaced || (text.len() + pasted).saturating_sub(replaced) as u64 <= MAX_EDIT_BYTES
}

/// What a paste of `text` over `selection` puts into a document's source, and
/// the characters it replaces, if not just those.
fn pasted(format: Format, source: &str, selection: &Range<usize>, text: &str, plain: bool, pastes: &Pastes) -> Option<(Range<usize>, String)> {
    let markdown = format == Format::Markdown;
    let there = |text: String| (selection.clone(), text);
    if plain {
        return match pastes.plain(text) {
            Cow::Owned(text) => Some(there(text)),
            Cow::Borrowed(_) => None,
        };
    }
    let range = commands::byte_range(source, selection.clone());
    // A web address pasted over selected text links it.
    if !range.is_empty() && commands::is_web_url(text) && matches!(format, Format::Markdown | Format::Latex) {
        let selected = &source[range];
        return Some(there(if markdown { commands::link_markup(selected, text) } else { latex::href(selected, text) }));
    }
    let mut kind = None;
    let place = || {
        kind = kind_at(source, range.start);
        kind
    };
    let new = if markdown { with_formatting(text, place) } else { None }?;
    if kind == Some(FieldKind::Cell) {
        return Some(there(new));
    }
    let (range, new) = insert::source(source, range, &new);
    Some((commands::selection_after(source, range), new))
}

/// What the text at a byte of a note is part of, if it can be written in.
fn kind_at(source: &str, byte: usize) -> Option<FieldKind> {
    let doc = Doc::parse(source);
    match doc.locate(byte) {
        Caret::Field(key, _) => doc.field_kind(key),
        _ => None,
    }
}

/// What another program copied as `text`, written as Markdown where there is
/// formatting with it and the `place` it goes to can have that.
fn with_formatting(text: &str, place: impl FnOnce() -> Option<FieldKind>) -> Option<String> {
    let html = clipboard::html(text)?;
    let place = place();
    if place == Some(FieldKind::Literal) {
        return None;
    }
    let cell = place == Some(FieldKind::Cell);
    let new = from_html::markdown(&html, text, cell)?;
    Some(if cell { new.replace('|', "\\|") } else { new })
}

const MD_TABLE: &str = "| Column 1 | Column 2 | Column 3 |\n| --- | --- | --- |\n|  |  |  |\n|  |  |  |";

/// The language of the code block the selection starts in, one level of its
/// indentation, and where its code is.
fn code_typed_in(text: &str, selection: &Range<usize>, code_blocks: &CodeBlocks) -> Option<(Option<&'static syntax::Language>, &'static str, code::Body)> {
    let (info, body) = markdown::code_at(text, commands::byte_at(text, selection.start))?;
    let language = syntax::of_block(info);
    Some((language, code::unit(code_blocks, language, &text[body.at.clone()], body.quotes), body))
}

/// Apply a command in the document's own syntax. A tool the format doesn't
/// have changes nothing.
fn format_action(format: Format, action: Action, text: &mut String, selection: Range<usize>, code_blocks: &CodeBlocks) -> Range<usize> {
    use commands::Lines;
    if let (Format::Markdown, Action::Tab | Action::Tool(Tool::Indent | Tool::Outdent)) = (format, action) {
        if let Some((_, unit, body)) = code_typed_in(text, &selection, code_blocks) {
            return match action {
                Action::Tab => code::tab(text, selection, unit, &body),
                _ => code::shift(text, selection, unit, &body, action == Action::Tool(Tool::Outdent)),
            };
        }
    }
    match action {
        Action::Case(case) => lines::change_case(text, selection, case),
        Action::Tab => lines::tab(text, selection, format.indent()),
        Action::Make(list) if format == Format::Markdown => commands::format_lines(text, selection, Lines::Make(list)),
        Action::Make(_) => selection,
        Action::Heading(n) => match format {
            Format::Markdown => commands::format_lines(text, selection, Lines::Heading(n.min(6))),
            Format::Latex => latex::set_section(text, selection, n.min(4)),
            _ => selection,
        },
        Action::Tool(tool) if !format.allows(tool) => selection,
        Action::Tool(tool) => match (format, tool) {
            (_, Tool::Date) => commands::insert_text(text, selection, &crate::model::today().format("%b %-d, %Y").to_string()),
            (_, Tool::Time) => commands::insert_text(text, selection, &crate::widgets::written_time(crate::model::now().time())),
            (_, Tool::Sort) => lines::sort_lines(text, selection),
            (_, Tool::Comment) => match format.comment() {
                Some(marks) => lines::toggle_comment(text, selection, marks),
                None => selection,
            },
            (Format::Markdown, tool) => match tool {
                Tool::Bold => commands::toggle_inline(text, selection, "**"),
                Tool::Italic => commands::toggle_inline(text, selection, "*"),
                Tool::Strikethrough => commands::toggle_inline(text, selection, "~~"),
                Tool::Code => commands::toggle_inline(text, selection, "`"),
                Tool::Highlight => commands::toggle_inline(text, selection, "=="),
                Tool::Bullets => commands::format_lines(text, selection, Lines::List(List::Bullet)),
                Tool::Numbers => commands::format_lines(text, selection, Lines::List(List::Number)),
                Tool::Checklist => commands::format_lines(text, selection, Lines::List(List::Task)),
                Tool::Quote => commands::format_lines(text, selection, Lines::List(List::Quote)),
                Tool::Indent => commands::format_lines(text, selection, Lines::Indent),
                Tool::Outdent => commands::format_lines(text, selection, Lines::Outdent),
                Tool::Link => commands::insert_link(text, selection, None),
                Tool::Table => commands::insert_block(text, selection, MD_TABLE),
                Tool::CodeBlock => {
                    let start = commands::byte_range(text, selection.clone()).start;
                    let info = code::new_info(code_blocks, text, start);
                    commands::code_block(text, selection, &info)
                }
                Tool::Divider => commands::insert_block(text, selection, "---"),
                Tool::Math => lines::toggle_wrap(text, selection, "$", "$"),
                _ => selection,
            },
            (Format::Latex, tool) => match tool {
                Tool::Bold => lines::toggle_wrap(text, selection, "\\textbf{", "}"),
                Tool::Italic => lines::toggle_wrap(text, selection, "\\emph{", "}"),
                Tool::Code => lines::toggle_wrap(text, selection, "\\texttt{", "}"),
                Tool::Math => lines::toggle_wrap(text, selection, "$", "$"),
                Tool::Bullets => latex::wrap_environment(text, selection, "itemize", latex::Body::Items),
                Tool::Numbers => latex::wrap_environment(text, selection, "enumerate", latex::Body::Items),
                Tool::Quote => latex::wrap_environment(text, selection, "quote", latex::Body::Indented),
                Tool::CodeBlock => latex::wrap_environment(text, selection, "verbatim", latex::Body::Literal),
                Tool::Table => latex::insert_lines(text, selection, latex::TABLE),
                Tool::Link => latex::insert_link(text, selection, None),
                Tool::Indent => lines::indent(text, selection, format.indent()),
                Tool::Outdent => lines::outdent(text, selection, format.indent()),
                _ => selection,
            },
            (_, Tool::Indent) => lines::indent(text, selection, format.indent()),
            (_, Tool::Outdent) => lines::outdent(text, selection, format.indent()),
            _ => selection,
        },
        // The painter's (see `restyling`).
        Action::KeepPainting | Action::Paint | Action::CopyFormatting | Action::PasteFormatting => selection,
    }
}

/// How long a jump keeps its target in view while pictures above it load.
const SETTLE: Duration = Duration::from_millis(1500);

/// Make `change` with undo if the text still reads as it did, keeping the
/// selection on the same characters.
fn apply_change(ctx: &egui::Context, id: Id, note: &mut OpenNote, ed: &mut EditorState, change: &view::Change) -> bool {
    if !change.applies_to(&note.text) {
        return false;
    }
    let edits = [change.as_edit()];
    let selection = links::shift_char_index(&note.text, &edits, ed.selection.start)..links::shift_char_index(&note.text, &edits, ed.selection.end);
    if ed.formatted_mode == Some(true) {
        // Formatted editing keeps its own history: the change is a step of it.
        let old = note.text.clone();
        note.text.replace_range(change.range.clone(), &change.text);
        ed.rich.changed_outside(&old, &note.text, selection.clone(), ctx.input(|i| i.time));
    } else {
        checkpoint(ctx, id, &note.text, &ed.selection);
        note.text.replace_range(change.range.clone(), &change.text);
    }
    ed.selection = selection;
    true
}

/// Take the files dropped on the window this frame, except calendar files
/// (the calendar imports those).
fn take_dropped_files(ui: &egui::Ui) -> Vec<PathBuf> {
    ui.input_mut(|i| {
        let mut taken = Vec::new();
        i.raw.dropped_files.retain(|f| match &f.path {
            Some(path) if !is_calendar_file(path) => {
                taken.push(path.clone());
                false
            }
            _ => true,
        });
        taken
    })
}

fn is_calendar_file(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("ics"))
}

/// Write the link destination picked from the suggestions.
fn insert_pick(ctx: &egui::Context, id: Id, note: &mut OpenNote, ed: &mut EditorState, pick: suggest::Pick, output: &mut EditorOutput) -> usize {
    checkpoint(ctx, id, &note.text, &ed.selection);
    let cell = crate::notes::images::links::in_cell(&note.text, commands::byte_at(&note.text, pick.start));
    let caret = suggest::insert_link(&mut note.text, pick.start, ed.selection.end.max(pick.start), &pick.markup(cell));
    ed.selection = caret..caret;
    output.changed = true;
    if pick.create {
        output.create_note = Some(pick.insert);
    }
    caret
}

/// `root`: the notes folder, which the note's image links are relative to.
/// `keymap` and `active`: the shortcuts in effect and where they work this
/// frame; the editor takes the keys of its own actions and the note's.
/// `links`: the other notes, for link suggestions, marking broken links and
/// the settings this note has of its own.
// Each input is a separate part of the app state the editor reads.
#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut egui::Ui,
    note: &mut OpenNote,
    ed: &mut EditorState,
    root: &Path,
    settings: &Settings,
    keymap: &Keymap,
    active: Active,
    palette_open: bool,
    links: Option<Links>,
) -> EditorOutput {
    let id = ui.make_persistent_id("markdown_body");
    sync(ed, note, settings);
    vim::sync(ed, settings);
    let own = links.map(|l| l.notes.marks.own(&note.rel)).unwrap_or_default();
    let note_look = settings.note_look(own).fitted(ui.ctx());
    crate::spell::check(note_look.spell_check);
    let format = ed.format;
    let markdown = format == Format::Markdown;
    let mut painting = false;
    // Only Markdown is edited formatted; other formats show their source.
    let wanted = markdown && !note_look.markdown;
    // Typing still queued in the mode being left is written there first:
    // its Enter or Tab means something else in the other editor. (Each
    // frame runs at least one queued command, and an editor without focus
    // drops its queue, so this ends.)
    let queued = match ed.formatted_mode {
        Some(true) => ed.rich.queued(),
        Some(false) => !ed.deferred_input.is_empty(),
        None => false,
    };
    let formatted = match ed.formatted_mode {
        Some(was) if was != wanted && markdown && queued && !ed.composing && !is_reading(ed) => {
            ui.ctx().request_repaint();
            was
        }
        _ => wanted,
    };
    if ed.formatted_mode != Some(formatted) {
        // Input the formatted editor hasn't written (an unfinished input
        // method composition) is dropped, never written in a later frame.
        give_back(ed, note);
        ed.rich.reset_history(ed.vim.as_ref().is_some_and(|vim| vim.keys.inserting()));
        ed.history_action = None;
        if ed.formatted_mode.is_some() && !ed.composing {
            // Switching modes keeps the text and the caret's place in it; the
            // two undo histories start over, since neither knows the other's
            // edits.
            ed.reset_widget = true;
            ed.deferred_input.clear();
            ed.jump = Some(ed.selection.start);
            ed.focus_body = ed.focused;
            ed.layout = None;
        }
        ed.formatted_mode = Some(formatted);
    }
    if ed.reset_widget {
        // A single slot also releases the previous note's undo data. An undo
        // after switching or externally reloading can never restore another note.
        egui::text_edit::TextEditState::default().store(ui.ctx(), id);
        ed.source_history = SourceHistory::default();
        if let Some(vim) = &mut ed.vim {
            vim.forget();
        }
        ed.reset_widget = false;
    }
    let area = ui.available_rect_before_wrap();
    ed.page.clicked = clicked_in(ui, area);
    if ed.page.clicked {
        // A picture's size arriving now would move what is clicked.
        ed.images.hold_frame();
        ui.ctx().request_repaint();
    } else {
        ed.images.begin_frame();
    }
    if ed.images.held.is_some() && ui.input(|i| !i.pointer.any_down() && !i.pointer.any_released()) {
        // Let go of where nothing saw it, such as in another note.
        ed.images.hold(None);
    }
    // Last frame's typing: the caret it left says where it went.
    ed.marks.follow_near(&note.text, commands::byte_at(&note.text, ed.selection.end));
    ed.zoomed.area = Some(area);
    let body_focused = if formatted { ed.focused && !is_reading(ed) } else { ui.memory(|m| m.has_focus(id)) };
    if let Some(vim) = &mut ed.vim {
        vim.new_frame(ui);
    }
    if body_focused && !is_reading(ed) {
        let waiting = if formatted { ed.rich.queued() } else { !ed.deferred_input.is_empty() };
        ui.input(|i| ed.pastes.arrived(&i.events, i.modifiers, waiting));
    }
    if formatted && body_focused {
        // Typing queued last frame comes first, as in source editing.
        ed.rich.replay(ui);
    }
    // Whether the editor's own shortcuts apply follows this frame's focus.
    let mut active = Active {
        editor: active.note && body_focused && !is_reading(ed),
        editor_unavailable: format.tool_set().complement(),
        typing: active.typing || body_focused,
        vim: body_focused && vim::has_ctrl(ed),
        ..active
    };
    let mut output = EditorOutput { dropped: take_dropped_files(ui), ..EditorOutput::default() };
    if !output.dropped.is_empty() && format == Format::Markdown {
        let at = commands::byte_at(&note.text, ed.selection.end);
        output.drop_mark = Some(ed.marks.add(&note.text, at, Gravity::Before, output.dropped.len()));
    }
    // Pictures go only in Markdown: elsewhere a drop shows no place for them.
    let dragging_files = format == Format::Markdown
        && ui.input(|i| i.raw.hovered_files.iter().any(|f| f.path.as_deref().is_none_or(|p| !is_calendar_file(p))));
    let mut scroll_to = ed.jump.take();
    // Finished drops and relinks, in the order they arrived. Never into
    // provisional IME text or under typing not yet written: they wait for
    // it, and for the text to be Markdown again if it stopped being.
    let ready = !ed.composing && (!formatted || ed.rich.idle());
    if ready && format == Format::Markdown && has_pending_images(ed) {
        for change in std::mem::take(&mut ed.changes) {
            if apply_change(ui.ctx(), id, note, ed, &change) {
                ed.marks.follow_rewrite(&[change.as_edit()], &note.text);
                output.changed = true;
            }
        }
        for (markup, mark) in std::mem::take(&mut ed.inserts) {
            let caret = commands::byte_at(&note.text, ed.selection.end);
            // Where it was dropped, which typing since may have moved (where
            // the text around it was deleted, if it was).
            let at = match mark.and_then(|m| ed.marks.get(m)) {
                Some((at, _)) if note.text.is_char_boundary(at) => at,
                _ => caret,
            };
            let (change, after) = view::insertion(&note.text, note.text[..at].chars().count(), &markup);
            if apply_change(ui.ctx(), id, note, ed, &change) {
                ed.marks.follow(&note.text);
                if let Some(m) = mark {
                    // The next picture of the drop goes below this one.
                    ed.marks.set(m, commands::byte_at(&note.text, after));
                }
                // The caret follows the pictures unless it went elsewhere meanwhile.
                if at == caret && ed.selection.is_empty() {
                    ed.selection = after..after;
                    scroll_to = Some(after);
                }
                output.changed = true;
            }
            ed.release_mark(mark);
        }
        for (relink, dest) in std::mem::take(&mut ed.relinks) {
            let superseded = relink.mark.is_some_and(|m| ed.superseded.contains(&m));
            let placed = relink.mark.and_then(|m| ed.marks.span(m));
            ed.release_mark(relink.mark);
            if superseded {
                continue;
            }
            // A link edited meanwhile (by hand or by another relink) stays,
            // and so does every link once the request's mark is gone: the
            // image is never guessed by its destination then.
            let change = match (relink.mark, placed) {
                (_, Some((_, true))) | (Some(_), None) => None,
                (_, Some((span, false))) => view::relink_change(&note.text, &relink, Some(span), &dest),
                (None, None) => view::relink_change(&note.text, &relink, None, &dest),
            };
            match change.filter(|c| apply_change(ui.ctx(), id, note, ed, c)) {
                Some(c) => {
                    // A chooser still open for the same image keeps its
                    // place on it: the file chosen there replaces this one.
                    ed.marks.follow_rewrite(&[c.as_edit()], &note.text);
                    output.changed = true;
                }
                None => output.missed += 1,
            }
        }
        if output.changed && scroll_to.is_none() {
            select(ui.ctx(), id, &ed.selection);
        }
    }
    // Typing that arrives before the shortcut in this frame (or is still
    // queued from an earlier one) is applied first; then the mode switches.
    let reading_key = ui.input_mut(|i| {
        let (at, _) = keymap.find(&i.events, active, |a| a == Shortcut::ReadingView && format.reading_view())?;
        let edits_first = i.events[..at].iter().any(may_change_text_or_selection);
        crate::shortcuts::remove_press(&mut i.events, at);
        Some(edits_first)
    });
    if let Some(edits_first) = reading_key {
        if edits_first && !is_reading(ed) {
            ed.toggle_after_input = true;
        } else {
            // With typing still queued, this only schedules the switch.
            toggle_mode(ed);
            scroll_to = ed.jump.take();
        }
    }
    if ed.painter.on() {
        // The painter is for writing in Markdown, and Escape puts it down.
        let escaped = consume(ui, Modifiers::NONE, Key::Escape);
        if escaped || is_reading(ed) || !markdown {
            ed.painter.painting = Painting::Off;
            // Escape took focus from the text before anything saw it.
            ed.focus_body |= escaped && ed.focused;
        } else {
            painting = true;
        }
    }
    if let Some(vim) = ed.vim.as_ref().filter(|_| body_focused && !is_reading(ed) && !formatted) {
        vim.answer_first(ui, &mut ed.deferred_input);
        order_editor_input(ui, &mut ed.deferred_input, keymap, &note.text);
        if !ed.composing {
            vim::source(ui, id, note, ed, settings, &mut output);
            active.vim = vim::has_ctrl(ed);
        } else if let Some(vim) = ed.vim.as_mut().filter(|vim| vim.keys.inserting()) {
            let held = vim.note_composed(ui, false, ui.input(|i| i.time), true);
            ed.deferred_input.splice(0..0, held);
        }
    }
    let vims = formatted && body_focused && ed.vim.as_ref().is_some_and(|vim| vim.takes_escape());
    if !is_reading(ed) && ed.find.open && !vims && consume(ui, Modifiers::NONE, Key::Escape) {
        ed.find.open = false;
        ed.focus_body = true;
    }
    if body_focused && !is_reading(ed) && !formatted && ed.vim.is_none() {
        order_editor_input(ui, &mut ed.deferred_input, keymap, &note.text);
    }
    // A rename queued behind an edit is replayed through order_editor_input
    // before the title can take focus away from the body.
    if ui.input_mut(|i| keymap.take(i, active, |a| a == Shortcut::RenameNote)).is_some() {
        ed.rename_after_input = true;
    }
    if body_focused && !format.allows(Tool::Highlight) {
        // egui reads Ctrl+H, with Shift too, as Backspace.
        ui.input_mut(|i| keymap.drop_unused(i, active, Shortcut::Format(Tool::Highlight)));
    }
    let zoomed = ed.zoomed.take(note_look.zoom);
    if formatted && !is_reading(ed) {
        let hold = zoomed.filter(|_| scroll_to.is_none() && !ed.reset_scroll[0]);
        let caret = formatted::show(ui, note, ed, root, settings, note_look, keymap, active, palette_open, links, scroll_to, hold, &mut output);
        if dragging_files {
            view::drop_overlay(ui, area, caret, ui.visuals().hyperlink_color);
        }
        if painting && ui.rect_contains_pointer(area) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        finish(ui, note, ed, &mut output);
        return output;
    }
    let mut history_action = ed.history_action.take().filter(|_| !ed.composing && !is_reading(ed));
    // The text is as an undo or redo in this frame left it.
    let mut stepped = false;
    ed.find.visible_only = false;
    let style = Style::from_ui(ui, note_look.font_size, settings).zoomed(note_look.zoom).with_lists(note_look.lists);
    if !is_reading(ed) {
        // A toolbar command never applies to provisional IME text.
        let mut action = ed.pending.take().filter(|_| !ed.composing);
        if !palette_open && ui.input_mut(|i| keymap.take(i, active, |a| a == Shortcut::FindInNote)).is_some() {
            ed.find.start();
        }
        if body_focused {
            // A platform may send a composition commit and Enter in the same
            // update. Leave the whole sequence to TextEdit when IME is active,
            // and never format provisional composition text.
            let ime_event = ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Ime(_))));
            if ime_event || ed.composing {
                action = None;
            } else {
                action = action.or_else(|| {
                    let shortcut = ui.input_mut(|i| keymap.take(i, active, |a| a.scope() == Scope::Editor))?;
                    toolbar::for_shortcut(shortcut)
                });
                history_action = history_action.or_else(|| take_history_key(ui));
            }
            if !ime_event && !ed.composing {
                // The open suggestions take Up, Down, Enter, Tab and Escape.
                if let Some(pick) = ed.links.keys(ui) {
                    if let Some(vim) = &mut ed.vim {
                        vim.picked(&pick.markup(false));
                    }
                    scroll_to = Some(insert_pick(ui.ctx(), id, note, ed, pick, &mut output));
                }
                if action.is_none() && ui.input(|i| i.key_pressed(Key::Tab)) {
                    action = tab_action(ui, format, &note.text, &ed.selection);
                }
                if ui.input(|i| {
                    i.events.iter().any(|e| {
                        matches!(e, egui::Event::Key {
                    pressed: true, key: Key::Enter, modifiers, ..
                } if *modifiers == Modifiers::NONE)
                    })
                }) {
                    let before = |original: &str| checkpoint(ui.ctx(), id, original, &ed.selection);
                    let entered = enter(format, &mut note.text, ed.selection.clone(), settings, before);
                    if let Some(selection) = entered {
                        consume(ui, Modifiers::NONE, Key::Enter);
                        ed.selection = selection;
                        scroll_to = Some(ed.selection.end);
                        output.changed = true;
                    }
                }
                // What a paste replaces beside the selection.
                let mut wider = None;
                ui.input_mut(|i| {
                    // Behind another edit or caret move a paste waits for
                    // the next frame.
                    if let Some(egui::Event::Paste(text)) = i.events.iter_mut().find(|e| may_change_text_or_selection(e)) {
                        let plain = ed.pastes.next_is_plain(settings.editor_paste_plain);
                        let crlf = lines::newline_at(&note.text, 0) == Some("\r\n");
                        let fits = |over: &Range<usize>, new: &str| {
                            // As long as it gets with the document's line endings.
                            let added = if crlf { new.matches('\n').count() - new.matches("\r\n").count() } else { 0 };
                            has_room(&note.text, commands::byte_range(&note.text, over.clone()).len(), new.len() + added)
                        };
                        if let Some((over, new)) =
                            pasted(format, &note.text, &ed.selection, text, plain, &ed.pastes).filter(|(over, new)| fits(over, new))
                        {
                            *text = new;
                            wider = Some(over).filter(|over| *over != ed.selection);
                        } else if !fits(&ed.selection, text) {
                            text.clear();
                            output.too_large = true;
                        }
                    }
                });
                if let Some(over) = wider {
                    select(ui.ctx(), id, &over);
                    ed.selection = over;
                }
            }
            ui.input(|i| {
                for event in &i.events {
                    if let egui::Event::Ime(ime) = event {
                        ed.composing =
                            matches!(ime, egui::ImeEvent::Preedit { text, .. } if !text.is_empty());
                    }
                }
            });
        } else {
            ed.deferred_input.clear();
            ed.composing = false;
        }
        // A suggestion clicked last frame (the click took focus from the text).
        if let Some(pick) = ed.links.take_click() {
            if let Some(vim) = &mut ed.vim {
                vim.picked(&pick.markup(false));
            }
            scroll_to = Some(insert_pick(ui.ctx(), id, note, ed, pick, &mut output));
            ed.focus_body = true;
        }

        if let Some(step) = history_action {
            stepped = if ed.vim.is_some() { vim::step(ui.ctx(), id, note, ed, step) } else { step_history(ui.ctx(), id, note, ed, step) };
            output.changed |= stepped;
            ed.focus_body = true;
        } else if let Some(action) = action {
            checkpoint(ui.ctx(), id, &note.text, &ed.selection);
            let before = hash_str(&note.text);
            let selection = ed.selection.clone();
            let pick = || look::pick_source(&note.text, &selection);
            ed.selection = match restyling(action, &mut ed.painter, settings, pick) {
                Some(how) => {
                    let new = look::restyle_source(&mut note.text, selection.clone(), how, action == Action::Paint);
                    if action == Action::Paint && new.is_some() {
                        ed.painter.painted();
                    }
                    new.unwrap_or(selection)
                }
                None => format_action(format, action, &mut note.text, selection, &settings.code_blocks),
            };
            output.changed |= before != hash_str(&note.text);
            scroll_to = Some(ed.selection.end);
            ed.focus_body = true;
        }
        if ed.find.open {
            let ctx = ui.ctx().clone();
            ed.marks.follow(&note.text);
            let result = ed.find.show(ui, &mut note.text, |original| {
                checkpoint(&ctx, id, original, &ed.selection)
            });
            // Replacements apart from each other leave the images between them.
            ed.marks.follow_edits(&result.edits, &note.text);
            output.changed |= result.changed;
            if let Some(selection) = result.select {
                scroll_to = Some(selection.start);
                ed.selection = selection;
            }
            if !ed.find.open {
                ed.focus_body = true;
            }
        }
        let rewritten = std::mem::take(&mut ed.reselect);
        if rewritten {
            // The text field undoes this change from its last point.
            let now = (cursors(&ed.selection), note.text.clone());
            let undo = TextEdit::load_state(ui.ctx(), id).is_some_and(|s| s.undoer().has_undo(&now));
            ed.source_history = SourceHistory { undo, redo: None };
        }
        if rewritten || scroll_to.is_some() {
            select(ui.ctx(), id, &ed.selection);
        }
        if std::mem::take(&mut ed.focus_body) {
            ui.memory_mut(|m| m.request_focus(id));
            // egui takes keyboard focus from every widget a click misses in
            // the frame it lands (a toolbar button's), so ask again next frame.
            if ui.input(|i| i.pointer.any_click()) {
                ed.focus_body = true;
                ui.ctx().request_repaint();
            }
        }
    }

    // Pictures above a jump target change its position as their sizes
    // arrive: follow it for a moment, until the user scrolls or types.
    let generation = ed.images.generation();
    let mut rescroll = None;
    if let Some(target) = scroll_to {
        ed.settle = Some((target, generation, Instant::now()));
    } else if let Some((target, seen, since)) = ed.settle {
        let user = ui.input(|i| i.events.iter().any(|e| may_change_text_or_selection(e) || matches!(e, egui::Event::MouseWheel { .. })));
        if user || since.elapsed() > SETTLE {
            ed.settle = None;
        } else if seen != generation {
            rescroll = Some(target);
            ed.settle = Some((target, generation, since));
        }
    }
    let look = Look::of(settings, note_look.zoom);
    let accent = ui.visuals().hyperlink_color;
    let draw = settings.drawing.on && links.is_some();
    let warn = crate::theme::palette(ui, settings).warn;
    let mut requests: Vec<Request> = Vec::new();
    let mut caret_rect = None;

    let reading = is_reading(ed);
    let scroll_id = if reading { "reading" } else { "writing" };
    let mut hold = zoomed.filter(|_| scroll_to.is_none() && rescroll.is_none());
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt(scroll_id)
        .auto_shrink([false, false])
        .animated(hold.is_none() && (!reading || !ed.zoomed.settling.is_some_and(|s| s.1)));
    if ed.vim.is_some() && !reading {
        // The next key has to find the view where this one put it, and an
        // animation still on its way would take it back.
        scroll = scroll.animated(false);
    }
    let opened = std::mem::take(&mut ed.reset_scroll[usize::from(reading)]);
    if opened || note.text.is_empty() {
        scroll = scroll.vertical_scroll_offset(0.0);
        hold = None;
    }
    if opened && reading {
        code::scroll_back(ui.ctx());
    }
    let link_gen = links.map(|l| l.index.generation());
    // The text field and the pictures borrow the note while this is used.
    let cur_rel = note.rel.clone();
    let broken = |dest: &str| links.is_some_and(|l| l.index.broken(dest, &cur_rel));
    scroll.show(ui, |ui| {
        let place = note_look.place(ui.available_width());
        let still = ed.page.clicked && !opened && hold.is_none() && scroll_to.or(rescroll).is_none();
        // Notebook paper is ruled across the whole page, margins included.
        let ruled = note_look.paper.then_some(ui.max_rect().x_range());
        let width = place.width;
        let hold = hold.map(|at| at.unwrap_or(ui.clip_rect().top()));
        ui.add_space(place.top);
        let height = (ui.available_height() - 24.0).max(48.0);
        let held = hold.filter(|_| reading).and_then(|y| ed.zoomed.block_at(y));
        let mut column = place.column(ui);
        // How far from its place a click holds the page in this frame.
        let mut moved = egui::Vec2::ZERO;
        if !reading {
            let top = ui.cursor().top();
            moved.y = ed.page.top(ui.ctx(), top, still) - top;
            column.max_rect = column.max_rect.map(|r| r.translate(moved));
        }
        ui.scope_builder(column, |ui| {
            ui.with_layout(egui::Layout::top_down(Align::Min), |ui| {
                if reading && format == Format::Latex {
                    ed.focused = false;
                    ed.links.close();
                    let key = (note.saved_hash, note.last_edit, note.text.len());
                    let math = math::dollars::enabled();
                    if ed.latex_view.as_ref().is_none_or(|(k, m, _)| (*k, *m) != (key, math)) {
                        ed.latex_view = Some((key, math, latex::Reading::new(&note.text)));
                    }
                    if let Some((_, _, view)) = ed.latex_view.as_ref() {
                        let jump = scroll_to.map(|at| view.position(&note.text, at));
                        // A sketch of the page: LaTeX's figures aren't drawn.
                        let r = markdown::render(ui, &view.markdown, style, jump, ruled, &broken, None);
                        ed.zoomed.blocks_drawn(ui, held, r.tops);
                        output.open_link = r.link;
                    }
                    return;
                }
                if reading {
                    ed.focused = false;
                    ed.links.close();
                    let mut pics = Pictures { cache: &mut ed.images, root, note: &note.rel, look, accent, warn, caret_line: None, draw, out: Vec::new(), hands: Hands::None };
                    let r = markdown::render(ui, &note.text, style, scroll_to.or(rescroll), ruled, &broken, Some(&mut pics));
                    requests.append(&mut pics.out);
                    ed.zoomed.blocks_drawn(ui, held, r.tops);
                    if let Some(line) = r.toggle_task {
                        // Formatted editing keeps its own history: the tick is
                        // a step of it, as one made there is.
                        let old = (ed.formatted_mode == Some(true)).then(|| note.text.clone());
                        if old.is_none() {
                            checkpoint(ui.ctx(), id, &note.text, &ed.selection);
                        }
                        if commands::toggle_task(&mut note.text, line) {
                            output.changed = true;
                            if let Some(old) = old {
                                ed.rich.changed_outside(&old, &note.text, ed.selection.clone(), ui.input(|i| i.time));
                            }
                        }
                    }
                    output.open_link = r.link;
                    return;
                }
                let held = hold.and_then(|y| Some((y, ed.zoomed.char_at(ed.layout.as_ref()?.shown(), y)?)));
                let caret = ed.focused.then(|| caret_line(note, ed));
                let needle = match ed.vim.as_ref().and_then(|vim| vim.keys.marked()) {
                    _ if ed.find.open => Query { text: ed.find.query.clone(), ..Query::default() },
                    Some(query) => query.clone(),
                    None => Query::default(),
                };
                let editing = ed.focused;
                let mut pics = Pictures { cache: &mut ed.images, root, note: &note.rel, look, accent, warn, caret_line: caret, draw, out: Vec::new(), hands: if look.mouse { Hands::Resize } else { Hands::None } };
                let mut layouter = |ui: &egui::Ui, b: &dyn egui::TextBuffer, w: f32| {
                    layout(
                        &mut ed.layout,
                        ui,
                        b.as_str(),
                        w,
                        format,
                        style,
                        (&needle, ed.find.open.then_some(ed.find.active)),
                        editing,
                        (link_gen, &broken),
                        &ed.seen,
                        &mut pics,
                    )
                };
                let font = if format.monospace() {
                    egui::FontId::monospace(style.size)
                } else {
                    crate::theme::note(style.size)
                };
                let row = ui.fonts_mut(|f| f.row_height(&font));
                let rules = ruled.map(|page| (page, paper::reserve(ui)));
                cross_line_endings(ui, id, &note.text, ed.source_history.redo.is_some());
                // The text may lose all its line endings before it gets a new one.
                let newline = lines::newline_at(&note.text, 0);
                let mut text = line_endings::Paired::new(&mut note.text, newline);
                let edit = TextEdit::multiline(&mut text)
                    .hint_text(format.hint())
                    .id(id)
                    .frame(egui::Frame::NONE)
                    .lock_focus(true)
                    .cursor_at_end(false)
                    // Down to the page's end, so a click below the text lands in it.
                    .desired_rows((height / row.max(1.0)) as usize)
                    .desired_width(width)
                    .font(font.clone())
                    .layouter(&mut layouter);
                let ctx = ui.ctx().clone();
                let hold = !ed.deferred_input.is_empty();
                if let Some(vim) = &ed.vim {
                    ed.caret_mode = vim.source_caret(&ed.selection);
                }
                let drawn = (!ed.composing).then(|| caret::Look::of(&settings.caret, ed.caret_mode));
                let r = caret::field(ui, drawn, &font, |ui| keep_focus(&ctx, hold, || edit.show(ui)));
                if let Some((page, slot)) = rules {
                    paper::under_text(ui, slot, page, r.galley_pos, &r.galley, style.line_height(ui));
                }
                ed.zoomed.text_top = r.galley_pos.y;
                if let Some((y, (at, part))) = held {
                    let row = r.galley.pos_from_cursor(at);
                    keep_in_place(ui, r.galley_pos.y + row.top() + part * row.height(), y);
                }
                if format.language().is_some() {
                    ed.seen = crate::spell::visible_chars(&r.galley, r.galley_pos, ui.clip_rect());
                    if ed.layout.as_ref().is_some_and(|c| ed.seen.start < c.lit.start || c.lit.end < ed.seen.end) {
                        // Scrolled to where the file has no colours yet.
                        ui.ctx().request_repaint();
                    }
                }
                let response = &r.response.response;
                ed.focused = response.has_focus();
                output.changed |= response.changed();
                stepped &= !response.changed();
                // Also in the frame a click gives focus, which has no range yet.
                leave_line_ending(ui.ctx(), id, &note.text, &r.state);
                if let Some(cursor) = r.cursor_range {
                    if ed.source_history.redo.is_some_and(|caret| caret != cursor) {
                        ed.source_history.redo = None;
                    }
                    ed.selection = char_range(&line_endings::cursors_outside(&note.text, cursor));
                }
                if format.spell_checked() && crate::spell::active() {
                    let caret = (ed.focused && !ed.composing).then_some(ed.selection.end);
                    spelling(ui, &r, &note.text, ed.composing, caret, format, &mut requests);
                }
                // Note links are Markdown's: other formats get no suggestions.
                match links.filter(|_| settings.link_suggestions && !ed.composing && markdown) {
                    Some(links) if ed.focused => {
                        let rows = settings.link_suggestion_rows.clamp(3, 15) as usize;
                        ed.links.track(&note.text, &ed.selection, response.changed(), links, &note.rel, rows);
                    }
                    // A click on the list takes focus before the list sees it.
                    Some(_) if ed.links.awaiting_click(ui) => {}
                    _ => ed.links.close(),
                }
                if let Some(start) = ed.links.start() {
                    let anchor = r
                        .galley
                        .pos_from_cursor(CCursor::new(start.saturating_sub(2)))
                        .translate(r.galley_pos.to_vec2());
                    if r.text_clip_rect.intersects(anchor) {
                        ed.links.show(ui, anchor, settings);
                    }
                    // Escape closes the list instead of leaving the text.
                    ui.memory_mut(|m| {
                        m.set_focus_lock_filter(
                            id,
                            egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
                        )
                    });
                }
                if let Some(vim) = &mut ed.vim {
                    vim::shown(ui, id, vim, &r, moved);
                }
                if markdown && settings.equation_preview && ed.focused && !ed.composing && ed.links.start().is_none() {
                    if output.changed {
                        // `last_edit` tells so only from the next frame on.
                        ed.equation = None;
                    }
                    let key = (note.saved_hash, note.last_edit, note.text.len());
                    preview_equation(ui, &r, &note.text, (key, ed.selection.end), &mut ed.equation, style, id);
                }
                let jump = scroll_to.or(rescroll);
                if let Some(target) = jump.or(stepped.then_some(ed.selection.end)) {
                    let rect = r
                        .galley
                        .pos_from_cursor(CCursor::new(target))
                        .translate(r.galley_pos.to_vec2() - moved);
                    // An undo scrolls only as far as it takes to show it.
                    ui.scroll_to_rect(rect, jump.map(|_| Align::Center));
                }
                if dragging_files {
                    let caret = r.galley.pos_from_cursor(CCursor::new(ed.selection.end));
                    caret_rect = Some(caret.translate(r.galley_pos.to_vec2()));
                }
                // The images go in the room the layout left for them, over
                // the text field, so their clicks and menus are their own.
                if let Some(c) = ed.layout.as_ref() {
                    if let Some(gaps) = c.gaps.as_ref().filter(|g| Arc::ptr_eq(&g.galley, &r.galley)) {
                        let offset = r.galley_pos.to_vec2();
                        for p in &gaps.placed {
                            if let Some(e) = c.embeds.get(p.embed) {
                                view::draw(ui, p.rect.translate(offset), e, &note.text, &mut pics);
                            }
                        }
                    }
                    if look.display == ImageDisplay::OnHover {
                        let hovered = response.hover_pos().and_then(|pos| view::char_under(&r.galley, (pos - r.galley_pos).to_pos2()));
                        if let Some(e) = hovered.and_then(|i| view::embed_at_char(&c.embeds, i)) {
                            response.clone().on_hover_ui_at_pointer(|ui| view::preview(ui, e, &mut pics));
                        }
                    }
                }
                if painting && (response.clicked() || response.drag_stopped()) {
                    ed.pending = Some(Action::Paint);
                    ui.ctx().request_repaint();
                }
                if response.clicked() {
                    if let Some(pos) = response
                        .interact_pointer_pos()
                        .filter(|p| r.text_clip_rect.contains(*p))
                    {
                        let cursor = r.galley.cursor_from_pos(pos - r.galley_pos).index.0;
                        if ui.input(|i| i.modifiers.command || i.modifiers.ctrl) {
                            output.open_link = match format {
                                Format::Markdown => markdown::link_at(&note.text, cursor),
                                Format::Latex => latex::url_at(&note.text, cursor),
                                _ => lines::url_at(&note.text, cursor),
                            };
                            // Command-click on an image opens its file.
                            let image = ed.layout.as_ref().and_then(|c| view::embed_at_char(&c.embeds, cursor));
                            if let (None, Some(e)) = (&output.open_link, image) {
                                match &e.file {
                                    Some(file) => pics.out.push(Request::Open(file.clone())),
                                    None => output.open_link = view::link_text(e, &note.text),
                                }
                            }
                        } else if let Some(line) = checkbox_at(&note.text, cursor).filter(|_| markdown) {
                            checkpoint(ui.ctx(), id, &note.text, &ed.selection);
                            output.changed |= commands::toggle_task(&mut note.text, line);
                        }
                    }
                }
                requests.append(&mut pics.out);
            });
        });
    });
    if dragging_files {
        view::drop_overlay(ui, area, caret_rect.filter(|_| !reading), accent);
    }
    for request in requests {
        match request {
            Request::Change(change) => {
                if !ed.composing && apply_change(ui.ctx(), id, note, ed, &change) {
                    output.changed = true;
                    select(ui.ctx(), id, &ed.selection);
                    ui.ctx().request_repaint();
                }
            }
            Request::Caret(at) => {
                if !reading {
                    ed.selection = at..at;
                    select(ui.ctx(), id, &ed.selection);
                    ui.memory_mut(|m| m.request_focus(id));
                    ui.ctx().request_repaint();
                }
            }
            // A found file goes to this image even if the text moves meanwhile.
            other => output.images.push(mark_image_request(ed, note, other)),
        }
    }
    if output.changed && !formatted && !stepped {
        ed.source_history = SourceHistory { undo: true, redo: None };
    }
    finish(ui, note, ed, &mut output);
    output
}

/// Show the equation the caret is in under its last line, as it will look.
fn preview_equation(ui: &egui::Ui, r: &egui::text_edit::TextEditOutput, text: &str, (key, caret): (TextKey, usize), shown: &mut Option<AtCaret>, style: Style, id: Id) {
    if shown.as_ref().is_none_or(|(k, at, _)| (*k, *at) != (key, caret)) {
        let found = markdown::equation_at(text, commands::byte_at(text, caret));
        *shown = Some((key, caret, found.map(|(whole, tex)| (whole, tex.into_owned()))));
    }
    let Some((_, _, Some((whole, tex)))) = shown else { return };
    let (Some(before), Some(through)) = (text.get(..whole.start), text.get(..whole.end)) else { return };
    if tex.trim().is_empty() {
        return;
    }
    let end = through.chars().count();
    let at = r.galley.pos_from_cursor(CCursor::new(end)).translate(r.galley_pos.to_vec2());
    if !r.text_clip_rect.intersects(at) || !ui.clip_rect().intersects(at) {
        return;
    }
    let left = r.galley.pos_from_cursor(CCursor::new(before.chars().count())).min.x + r.galley_pos.x;
    let room = (r.text_clip_rect.width() - 16.0).max(80.0);
    let problem = math::problem(tex);
    egui::Area::new(id.with("equation_preview"))
        .order(egui::Order::Foreground)
        .interactable(false)
        .fixed_pos(egui::pos2(left, at.max.y + 4.0))
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| match problem {
                Some(problem) => {
                    ui.label(egui::RichText::new(problem.message).small().color(ui.visuals().warn_fg_color));
                }
                None => {
                    let color = ui.visuals().text_color();
                    ui.add(egui::Label::new(equation::picture(ui, tex, true, style.size, room, color)).selectable(false));
                }
            });
        });
}

/// Mark the misspelled words the source editor shows, and offer
/// suggestions on right-click. A suggestion picked replaces the word as a
/// change of the note, undone like typing.
/// `caret`: where the user types (that word isn't judged yet); `composing`:
/// an input method's provisional text is in `text`.
fn spelling(
    ui: &egui::Ui,
    r: &egui::text_edit::TextEditOutput,
    text: &str,
    composing: bool,
    caret: Option<usize>,
    format: Format,
    requests: &mut Vec<Request>,
) {
    use crate::spell;
    let clip = r.text_clip_rect.intersect(ui.clip_rect());
    let visible = spell::visible_chars(&r.galley, r.galley_pos, clip);
    let lines = spell::lines_around(text, visible.clone());
    let prose = match format {
        Format::Markdown => markdown::prose(text, lines),
        Format::Latex => latex::prose(text, lines),
        _ => vec![lines],
    };
    // Only the words on screen, even of a long paragraph.
    let prose = spell::within(&prose, &spell::words_around(text, visible));
    let wrong = if composing { Vec::new() } else { spell::misspelled(text, &prose, caret) };
    spell::underline(&ui.painter().with_clip_rect(clip), &r.galley, r.galley_pos, &wrong, spell::color(ui));
    let picked = spell::popup(&r.response.response, |p| spell::hit_at(&r.galley, r.galley_pos, p, text, &wrong));
    if let Some((hit, word)) = picked {
        let range = commands::byte_range(text, hit.chars.clone());
        requests.push(Request::Change(view::Change { range, expect: hit.word, text: word }));
    }
}

/// What every frame of the editor ends with, in either writing mode.
fn finish(ui: &egui::Ui, note: &mut OpenNote, ed: &mut EditorState, output: &mut EditorOutput) {
    // Provisional composition text is not an edit to save yet: keep pushing
    // the idle autosave out until the composition is committed or cancelled.
    if output.changed || (ed.composing && note.last_edit.is_some()) {
        note.last_edit = Some(Instant::now());
    }
    let idle = settled(ed);
    if ed.toggle_after_input && idle {
        ed.toggle_after_input = false;
        toggle_mode(ed);
        ui.ctx().request_repaint();
    }
    if idle {
        output.rename = std::mem::take(&mut ed.rename_after_input);
    }
}

/// Sizes of the images laid out in the editor this frame, in order.
#[cfg(test)]
pub(crate) fn placed_image_sizes(ed: &EditorState) -> Vec<egui::Vec2> {
    if ed.formatted_mode == Some(true) {
        return ed.rich.placed_picture_sizes();
    }
    let Some(c) = ed.layout.as_ref() else { return Vec::new() };
    c.gaps.as_ref().map(|g| g.placed.iter().map(|p| p.rect.size()).collect()).unwrap_or_default()
}

/// Mark the image a request to relink names, so its place is followed
/// through edits while its file is found and copied.
fn mark_image_request(ed: &mut EditorState, note: &OpenNote, request: Request) -> Request {
    if let Request::EditDrawing(mut relink, file) = request {
        relink.mark = view::relink_span(&note.text, &relink).map(|span| ed.marks.add_span(&note.text, span));
        return Request::EditDrawing(relink, file);
    }
    // A file chosen again for this image replaces the earlier choice: at
    // once, or for the file chooser once it returns a file.
    let mut mark = |mut relink: Relink, chooser: bool| {
        relink.mark = view::relink_span(&note.text, &relink).map(|span| {
            let earlier = ed.marks.spans_over(&note.text, &span);
            let mark = ed.marks.add_span(&note.text, span);
            if chooser {
                ed.choosing.push((mark, earlier));
            } else {
                ed.superseded.extend(earlier);
            }
            mark
        });
        relink
    };
    match request {
        Request::Locate(relink) => Request::Locate(mark(relink, true)),
        Request::Use(relink, file) => Request::Use(mark(relink, false), file),
        Request::CopyIn(relink, file) => Request::CopyIn(mark(relink, false), file),
        other => other,
    }
}

/// Where a drop's pictures go in `text`, as the next frame finds it.
#[cfg(test)]
pub(crate) fn drop_place(ed: &mut EditorState, text: &str, mark: u64) -> Option<usize> {
    ed.marks.follow(text);
    ed.marks.get(mark).map(|(at, _)| at)
}

/// Pictures copied for the note that wait for the editor to show to go into
/// the text (it doesn't while version history is open).
pub(crate) fn has_pending_images(ed: &EditorState) -> bool {
    !ed.inserts.is_empty() || !ed.relinks.is_empty() || !ed.changes.is_empty()
}

/// Pictures waiting for the next frame to go into the text.
#[cfg(test)]
pub(crate) fn pending_inserts(ed: &EditorState) -> Vec<&str> {
    ed.inserts.iter().map(|(markup, _)| markup.as_str()).collect()
}

/// Image relinks waiting for the next frame.
#[cfg(test)]
pub(crate) fn pending_relinks(ed: &EditorState) -> &[(Relink, String)] {
    &ed.relinks
}

/// What Tab does here, taking the key press. In Markdown it indents list
/// items (and never replaces a selection that spans lines); in other
/// formats it indents the selected lines or types one level of indentation.
fn tab_action(ui: &egui::Ui, format: Format, text: &str, selection: &Range<usize>) -> Option<Action> {
    let in_code = format == Format::Markdown && markdown::code_at(text, commands::byte_at(text, selection.start)).is_some();
    if format == Format::Markdown && !in_code {
        let spans_lines = text[commands::byte_range(text, selection.clone())].contains('\n');
        let line = commands::current_line(text, selection.start);
        let start = text[..commands::byte_at(text, selection.start)].rfind('\n').map_or(0, |i| i + 1);
        let list = markdown::classify(line).kind.list().is_some() && !markdown::inside_code(&text[..start], line);
        if !list && !spans_lines {
            return None; // the text field types a tab
        }
    }
    if consume(ui, Modifiers::SHIFT, Key::Tab) {
        Some(Action::Tool(Tool::Outdent))
    } else if consume(ui, Modifiers::NONE, Key::Tab) {
        Some(if format == Format::Markdown && !in_code { Action::Tool(Tool::Indent) } else { Action::Tab })
    } else {
        None
    }
}

/// What Enter does to `text` in the document's own syntax. `None` when the
/// text field's own line break is all there is to it.
fn enter(format: Format, text: &mut String, selection: Range<usize>, settings: &Settings, before: impl FnOnce(&str)) -> Option<Range<usize>> {
    let continue_lists = settings.editor_continue_lists;
    match format {
        Format::Markdown => {
            // Markdown keeps its own newlines; Windows line endings stay.
            let crlf = commands::current_line(text, selection.start).ends_with('\r');
            let mut before = Some(before);
            let mut edit = |original: &str| {
                if let Some(f) = before.take() {
                    f(original);
                }
            };
            let code = code_typed_in(text, &selection, &settings.code_blocks).map(|(language, unit, body)| {
                let newline = lines::newline_at(text, commands::byte_at(text, selection.start)).unwrap_or("\n");
                edit(text);
                code::enter(text, selection.clone(), newline, unit, language, body.quotes)
            });
            code.or_else(|| commands::enter(text, selection.clone(), continue_lists, &mut edit))
                .or_else(|| crlf.then(|| lines::enter(text, selection, false, &mut edit)).flatten())
        }
        Format::Latex => latex::enter(text, selection, continue_lists, before),
        _ => lines::enter(text, selection, true, before),
    }
}

/// Only the three source characters in the checkbox are click targets.
fn checkbox_at(text: &str, cursor: usize) -> Option<usize> {
    let byte = commands::byte_at(text, cursor);
    let start = text[..byte].rfind('\n').map_or(0, |i| i + 1);
    let line = text[start..].split('\n').next()?;
    let b = markdown::classify(line);
    if !matches!(b.kind, Block::Item(List::Task, _)) {
        return None;
    }
    let marker = start + b.indent + line[b.indent..].find('[')?;
    (marker..marker + 3)
        .contains(&byte)
        .then(|| text[..start].bytes().filter(|ch| *ch == b'\n').count())
}

#[cfg(test)]
mod tests {
    pub(super) mod vim_mode;

    use super::*;
    use egui::{Context, Event, RawInput};

    struct Harness {
        ctx: Context,
        root: PathBuf,
        note: OpenNote,
        editor: EditorState,
        settings: Settings,
        keymap: Keymap,
        out: EditorOutput,
        /// Dropped files the editor left for others this frame.
        left: Vec<egui::DroppedFile>,
        /// What the last frame asked of the system, such as copying text.
        commands: Vec<egui::OutputCommand>,
        links: Option<(crate::notes::links::LinkIndex, crate::notes::store::NoteStore)>,
        /// The last note the editor asked to create.
        created: Option<String>,
        /// What the last frame painted.
        shapes: Vec<egui::epaint::ClippedShape>,
        /// Width of a panel beside the editor, like the heading outline.
        side_panel: Option<f32>,
        with_toolbar: bool,
        tools: Vec<Tool>,
        lists: ListChoices,
        buttons: Option<[egui::Response; 2]>,
    }

    impl Harness {
        fn new(text: &str) -> Self {
            Self::document("Math/Calculus.md", text)
        }

        fn document(rel: &str, text: &str) -> Self {
            let ctx = Context::default();
            ctx.set_fonts(crate::theme::builtin_fonts());
            let mut h = Self {
                ctx,
                root: std::env::temp_dir().join("magnetite-editor-tests-no-notes"),
                note: OpenNote {
                    rel: rel.into(),
                    title: None,
                    text: text.into(),
                    saved_hash: hash_str(text),
                    last_edit: None,
                    disk_mtime: None,
                    checkpoint: None,
                },
                editor: EditorState::default(),
                // These tests cover Markdown source editing; formatted
                // editing has its own in `formatted`.
                settings: Settings { editor_markdown: true, ..Settings::default() },
                keymap: Keymap::default(),
                out: EditorOutput::default(),
                left: Vec::new(),
                commands: Vec::new(),
                links: None,
                created: None,
                shapes: Vec::new(),
                side_panel: None,
                with_toolbar: false,
                tools: vec![Tool::Bold],
                lists: ListChoices { bullets: Default::default(), cross_out: true, own: None, source: true },
                buttons: None,
            };
            jump_to(&mut h.editor, text.chars().count());
            h.frame(Vec::new(), Modifiers::NONE);
            assert!(h.editor.focused);
            h
        }

        fn frame(&mut self, events: Vec<Event>, modifiers: Modifiers) {
            self.frame_dropping(events, modifiers, Vec::new());
        }

        fn frame_dropping(&mut self, events: Vec<Event>, modifiers: Modifiers, dropped_files: Vec<egui::DroppedFile>) {
            let input = RawInput {
                events,
                modifiers,
                focused: true,
                dropped_files,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800., 600.),
                )),
                ..Default::default()
            };
            let (mut out, mut left) = (EditorOutput::default(), Vec::new());
            let output = self.ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    if let Some(width) = self.side_panel {
                        // As the note page does with its heading outline.
                        egui::Panel::right("side").resizable(false).exact_size(width).show(ui, |_| {});
                    }
                    if self.with_toolbar {
                        ui.horizontal(|ui| toolbar(ui, &self.note, &mut self.editor, &self.tools, 400.0, &self.keymap, &mut self.lists));
                        // Read responses while this pass is still current.
                        self.buttons = Some([HistoryAction::Undo, HistoryAction::Redo].map(|action| {
                            ui.ctx().read_response(action.id()).expect("history button")
                        }));
                    }
                    let active = Active { window: true, note: true, ..Default::default() };
                    let links = self.links.as_ref().map(|(index, notes)| Links { index, notes });
                    out = show(ui, &mut self.note, &mut self.editor, &self.root, &self.settings, &self.keymap, active, false, links);
                    if out.create_note.is_some() {
                        self.created = out.create_note.clone();
                    }
                });
                left = ui.input(|i| i.raw.dropped_files.clone());
            });
            self.shapes = output.shapes;
            self.commands = output.platform_output.commands;
            (self.out, self.left) = (out, left);
        }

        /// The notebook paper rules the last frame drew, top to bottom.
        fn rule_lines(&self) -> Vec<[egui::Pos2; 2]> {
            fn walk(shape: &egui::Shape, lines: &mut Vec<[egui::Pos2; 2]>) {
                match shape {
                    egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, lines)),
                    egui::Shape::LineSegment { points, stroke }
                        if stroke.color == paper::rule_color(&egui::Visuals::dark()) =>
                    {
                        lines.push(*points);
                    }
                    _ => {}
                }
            }
            let mut lines = Vec::new();
            self.shapes.iter().for_each(|s| walk(&s.shape, &mut lines));
            lines
        }

        /// Where the last frame drew notebook paper rules, top to bottom.
        fn rules(&self) -> Vec<f32> {
            self.rule_lines().iter().map(|[a, _]| a.y).collect()
        }

        /// Where the last frame drew the text cursor.
        fn caret(&self) -> Option<egui::Rect> {
            caret::tests::shown(&self.ctx, &self.shapes)
        }

        /// Where the last frame drew the text that starts with `start`.
        fn text(&self, start: &str) -> (egui::Pos2, Arc<egui::Galley>) {
            self.shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text().starts_with(start) => Some((t.pos, Arc::clone(&t.galley))),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{start:?} was not drawn"))
        }

        fn line_height(&self, size: f32) -> f32 {
            self.ctx.fonts_mut(|f| f.row_height(&crate::theme::note(size)))
        }

        /// In writing mode: every rule in view is under a row of the text,
        /// then every `pitch` below it. Returns how many rules sit on text.
        fn assert_rules_follow_the_text(&self, pitch: f32) -> usize {
            let (pos, galley) = self.text(&self.note.text);
            let rules = self.rules();
            let ppp = self.ctx.pixels_per_point();
            let near = |a: f32, b: f32| (a - b).abs() <= 1.0 / ppp;
            let last = pos.y + galley.rows.last().expect("rows").max_y();
            let on_text = rules.iter().take_while(|y| **y <= last + 0.5).count();
            for y in &rules[..on_text] {
                assert!(galley.rows.iter().any(|row| near(*y, pos.y + row.max_y())), "rule at {y} is not under a line");
            }
            let below = &rules[on_text.saturating_sub(1)..];
            assert!(below.windows(2).all(|w| near(w[1] - w[0], pitch)), "blank lines {below:?} are not {pitch} apart");
            on_text
        }

        fn history_button(&self, action: HistoryAction) -> &egui::Response {
            &self.buttons.as_ref().unwrap()[usize::from(action == HistoryAction::Redo)]
        }

        fn click_history(&mut self, action: HistoryAction) {
            let button = self.history_button(action);
            assert!(button.enabled(), "{action:?} disabled in source mode = {}", self.settings.editor_markdown);
            let pos = button.rect.center();
            for pressed in [true, false] {
                self.frame(vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
                ], Modifiers::NONE);
            }
            self.frame(Vec::new(), Modifiers::NONE);
            assert!(self.editor.focused);
        }

        /// Long enough without input for the text field to make an undo
        /// point (a second, at 60 frames a second).
        fn rest(&mut self) {
            for _ in 0..70 {
                self.frame(Vec::new(), Modifiers::NONE);
            }
        }

        fn key(&mut self, modifiers: Modifiers, key: Key) {
            for pressed in [true, false] {
                self.frame(
                    vec![Event::Key {
                        key,
                        modifiers,
                        physical_key: None,
                        pressed,
                        repeat: false,
                    }],
                    modifiers,
                );
            }
        }
    }

    #[test]
    fn the_equation_at_the_caret_follows_edits_and_the_setting() {
        let mut h = Harness::new("\u{e9}$x$z");
        let field = |h: &Harness| h.ctx.memory(|m| m.focused()).expect("the text field");
        let shown = |h: &Harness| h.editor.equation.as_ref().and_then(|e| e.2.as_ref()).map(|(_, tex)| tex.clone());
        h.editor.selection = 3..3;
        select(&h.ctx, field(&h), &(3..3));
        h.frame(Vec::new(), Modifiers::NONE);
        assert_eq!(shown(&h).as_deref(), Some("x"));
        // The same length and the same caret, but other characters.
        select(&h.ctx, field(&h), &(0..3));
        h.frame(vec![Event::Paste("a\u{e9}x".into())], Modifiers::NONE);
        assert_eq!(h.note.text, "a\u{e9}x$z");
        assert_eq!(shown(&h), None);
        // Turned on, it shows at once.
        crate::notes::math::dollars::enable(false);
        let mut h = Harness::new("$x$");
        assert_eq!(shown(&h), None);
        crate::notes::math::dollars::enable(true);
        h.editor.read_again();
        h.frame(Vec::new(), Modifiers::NONE);
        assert_eq!(shown(&h).as_deref(), Some("x"));
    }

    #[test]
    fn a_click_anywhere_below_the_text_goes_on_after_it() {
        let mut h = Harness::new("one\ntwo");
        for y in [120.0, 540.0] {
            h.ctx.memory_mut(|m| m.stop_text_input());
            h.frame(Vec::new(), Modifiers::NONE);
            assert!(!h.editor.focused);
            let pos = egui::pos2(500.0, y);
            for pressed in [true, false] {
                let button = Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
                h.frame(vec![Event::PointerMoved(pos), button], Modifiers::NONE);
            }
            assert!(h.editor.focused, "{y}");
            assert_eq!(h.editor.selection, 7..7);
        }
        // It doesn't scroll for that.
        assert!(h.text("one").0.y < 40.0);
    }

    #[test]
    fn code_in_markdown_source_is_typed_like_code() {
        for nl in ["\n", "\r\n"] {
            let note = |code: &[&str]| format!("- a{nl}{nl}```js{nl}{}{nl}```{nl}end", code.join(nl));
            let mut h = Harness::new(&note(&["f({"]));
            let text = h.note.text.clone();
            let at = text[..text.find("f({").unwrap() + 3].chars().count();
            jump_to(&mut h.editor, at);
            h.frame(Vec::new(), Modifiers::NONE);
            h.key(Modifiers::NONE, Key::Enter);
            h.frame(vec![Event::Text("x:".into())], Modifiers::NONE);
            h.key(Modifiers::NONE, Key::Tab);
            h.frame(vec![Event::Text("1".into())], Modifiers::NONE);
            h.key(Modifiers::NONE, Key::Enter);
            assert_eq!(h.note.text, note(&["f({", "  x:  1", "  "]), "{nl:?}");
            h.key(Modifiers::SHIFT, Key::Tab);
            assert_eq!(h.note.text, note(&["f({", "  x:  1", ""]), "{nl:?}");
        }
        // Lines selected past the block's end: only its code is indented, and
        // the closing fence still closes it.
        let mut h = Harness::new("```js\na\nb\n```\nafter");
        jump_to(&mut h.editor, 6);
        h.frame(Vec::new(), Modifiers::NONE);
        for _ in 0..3 {
            h.key(Modifiers::SHIFT, Key::ArrowDown);
        }
        assert_eq!(h.editor.selection, 6..14);
        h.key(Modifiers::NONE, Key::Tab);
        assert_eq!(h.note.text, "```js\n  a\n  b\n```\nafter");
        h.key(Modifiers::SHIFT, Key::Tab);
        assert_eq!(h.note.text, "```js\na\nb\n```\nafter");
    }

    #[test]
    fn a_long_code_file_has_its_colours_where_it_is_on_screen() {
        let line = "let a = 1; // a line of code\n";
        let mut h = Harness::document("Code/long.rs", &line.repeat(5000));
        // How many colour changes there are, and whether the first line on
        // screen has any.
        let lit = |h: &Harness| {
            let c = h.editor.layout.as_ref().expect("laid out");
            let at = h.editor.seen.start;
            let section = c.galley.job.sections.iter().find(|s| s.byte_range.contains(&egui::text::ByteIndex(at))).expect("a section");
            (c.galley.job.sections.len(), section.byte_range.end.0 - section.byte_range.start.0 < line.len())
        };
        for to in [0, 70_000, line.len() * 5000, 30_000, 0] {
            jump_to(&mut h.editor, to);
            h.rest();
            let (sections, coloured) = lit(&h);
            assert!(coloured, "at {to}");
            assert!(sections < 6000, "{sections} of 30,000 parts at {to}");
            h.frame(vec![Event::Text("x".into())], Modifiers::NONE);
            h.frame(Vec::new(), Modifiers::NONE);
            assert!(lit(&h).1, "typed at {to}");
        }
        // A short one is in colour from end to end.
        let mut h = Harness::document("Code/short.rs", &line.repeat(100));
        h.rest();
        assert!(lit(&h).0 >= 500);
    }

    #[test]
    fn tables_in_the_reading_view_follow_their_divider_row() {
        let mut h = Harness::new("|Top|Head|\n|:-:|--:|\n|A cell with a long text|Another long text|\n|mid|end|\n");
        h.editor.reading = true;
        // Where the text of a cell starts and ends on screen.
        let across = |h: &Harness, text: &str| {
            fn find(shape: &egui::Shape, text: &str) -> Option<(f32, f32)> {
                match shape {
                    egui::Shape::Text(t) if t.galley.text() == text => {
                        let row = &t.galley.rows[0];
                        Some((t.pos.x + row.pos.x, t.pos.x + row.pos.x + row.size.x))
                    }
                    egui::Shape::Vec(v) => v.iter().find_map(|s| find(s, text)),
                    _ => None,
                }
            }
            h.shapes.iter().find_map(|c| find(&c.shape, text)).expect("drawn")
        };
        let middle = |(l, r): (f32, f32)| (l + r) / 2.0;
        h.frame(Vec::new(), Modifiers::NONE);
        h.frame(Vec::new(), Modifiers::NONE);
        let (long, last) = (across(&h, "A cell with a long text"), across(&h, "Another long text"));
        for text in ["Top", "mid"] {
            assert!((middle(across(&h, text)) - middle(long)).abs() <= 1.0, "{text}");
        }
        for text in ["Head", "end"] {
            assert!((across(&h, text).1 - last.1).abs() <= 1.0, "{text}");
        }
        // Zoomed out with long cells, the columns get narrower with the text.
        let long = "word ".repeat(60);
        let widest = |h: &Harness| h.shapes.iter().filter_map(|c| match &c.shape {
            egui::Shape::Text(t) if t.galley.text().starts_with("word") => Some(t.pos.x + t.galley.rect.max.x),
            _ => None,
        }).fold(0.0, f32::max);
        let mut z = Harness::new(&format!("|Top|Head|\n|--:|--:|\n|{long}|{long}|\n"));
        z.editor.reading = true;
        z.frame(Vec::new(), Modifiers::NONE);
        z.frame(Vec::new(), Modifiers::NONE);
        let wide = widest(&z);
        z.settings.editor_max_width = 300.0;
        for _ in 0..4 {
            z.frame(Vec::new(), Modifiers::NONE);
        }
        let narrow = widest(&z);
        let mut fresh = Harness::new(&format!("|Top|Head|\n|--:|--:|\n|{long}|{long}|\n"));
        fresh.settings.editor_max_width = 300.0;
        fresh.editor.reading = true;
        for _ in 0..4 {
            fresh.frame(Vec::new(), Modifiers::NONE);
        }
        assert!(narrow < wide && (narrow - widest(&fresh)).abs() <= 1.0, "{wide}, then {narrow}, not {}", widest(&fresh));
        h.settings.editor_align_columns = false;
        h.frame(Vec::new(), Modifiers::NONE);
        h.frame(Vec::new(), Modifiers::NONE);
        assert!((across(&h, "mid").0 - across(&h, "Top").0).abs() <= 1.0);
        assert!((across(&h, "end").0 - across(&h, "Another long text").0).abs() <= 1.0);
    }

    #[test]
    fn code_blocks_in_the_reading_view_copy_and_scroll() {
        let long = "word ".repeat(80);
        let mut h = Harness::new(&format!("```rust\r\nfn a() {{}}\r\n{long}\r\n```\r\nend\r\n"));
        let text = |h: &Harness| {
            fn find(shape: &egui::Shape) -> Option<(egui::Pos2, usize)> {
                match shape {
                    egui::Shape::Text(t) if t.galley.text().starts_with("fn a") => Some((t.pos, t.galley.job.sections.len())),
                    egui::Shape::Vec(v) => v.iter().find_map(find),
                    _ => None,
                }
            }
            h.shapes.iter().find_map(|c| find(&c.shape)).expect("the code is drawn")
        };
        for colour in [true, false] {
            h.settings.code_blocks.highlight = colour;
            h.editor.reading = true;
            h.frame(Vec::new(), Modifiers::NONE);
            h.frame(Vec::new(), Modifiers::NONE);
            let (at, sections) = text(&h);
            assert_eq!(sections > 1, colour);
            // The wheel scrolls the block sideways while the pointer is on it.
            let wheel = |by: f32| Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(by, 0.0), phase: egui::TouchPhase::Move, modifiers: Modifiers::NONE };
            h.frame(vec![Event::PointerMoved(at + egui::vec2(20.0, 10.0))], Modifiers::NONE);
            h.frame(vec![wheel(-120.0)], Modifiers::NONE);
            h.rest();
            assert!((at.x - text(&h).0.x - 120.0).abs() < 1.0, "{at:?} {:?}", text(&h).0);
            h.frame(vec![wheel(500.0)], Modifiers::NONE);
            h.rest();
            assert_eq!(text(&h).0, at);
            // The next note's blocks start from the left.
            h.frame(vec![wheel(-120.0)], Modifiers::NONE);
            h.rest();
            assert_ne!(text(&h).0, at);
            h.editor.on_note_opened();
            h.frame(Vec::new(), Modifiers::NONE);
            assert_eq!(text(&h).0, at);
        }
        let copy = egui::pos2(h.ctx.content_rect().right() - 60.0, text(&h).0.y - 14.0);
        let press = |pressed| Event::PointerButton { pos: copy, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        h.frame(vec![Event::PointerMoved(copy), press(true)], Modifiers::NONE);
        h.frame(vec![press(false)], Modifiers::NONE);
        let copied = h.commands.iter().find_map(|c| match c {
            egui::OutputCommand::CopyText(text) => Some(text.as_str()),
            _ => None,
        });
        assert_eq!(copied, Some(format!("fn a() {{}}\n{long}").as_str()));
    }

    #[test]
    fn history_buttons_share_the_keyboard_history_in_both_editors() {
        use HistoryAction::{Redo, Undo};
        for source in [true, false] {
            let mut h = Harness::new("café");
            h.settings.editor_markdown = source;
            h.with_toolbar = true;
            h.frame(Vec::new(), Modifiers::NONE);
            assert!(!h.history_button(Undo).enabled());
            assert!(!h.history_button(Redo).enabled());

            h.frame(vec![Event::Text("!".into())], Modifiers::NONE);
            h.frame(Vec::new(), Modifiers::NONE);
            assert_eq!(h.note.text, "café!");
            h.click_history(Undo);
            assert_eq!(h.note.text, "café");
            assert!(!h.history_button(Undo).enabled());
            h.click_history(Redo);
            assert_eq!(h.note.text, "café!");
            assert!(!h.history_button(Redo).enabled());

            h.key(Modifiers::COMMAND, Key::Z);
            assert_eq!(h.note.text, "café");
            h.click_history(Redo);
            assert_eq!(h.note.text, "café!");
            h.click_history(Undo);
            h.frame(vec![Event::Text("?".into())], Modifiers::NONE);
            h.frame(Vec::new(), Modifiers::NONE);
            assert_eq!(h.note.text, "café?");
            assert!(!h.history_button(Redo).enabled());

            h.editor.on_note_opened();
            h.frame(Vec::new(), Modifiers::NONE);
            assert!(!h.history_button(Undo).enabled());
            assert!(!h.history_button(Redo).enabled());
        }
    }

    /// In source editing a step always changes the text: the points where
    /// only the caret moved are passed over, and never light the buttons.
    #[test]
    fn source_history_steps_skip_caret_moves() {
        use HistoryAction::{Redo, Undo};
        let mut h = Harness::document("Math/Notes.txt", "one two");
        h.with_toolbar = true;
        h.key(Modifiers::NONE, Key::Home);
        h.rest();
        assert!(!h.history_button(Undo).enabled(), "the caret moved, the text didn't change");
        h.frame(vec![Event::Text("x".into())], Modifiers::NONE);
        h.rest();
        h.key(Modifiers::NONE, Key::End);
        h.rest();
        h.click_history(Undo);
        assert_eq!(h.note.text, "one two", "one click takes back the typing");
        assert!(!h.history_button(Undo).enabled(), "nothing is left to undo");
        h.click_history(Redo);
        assert_eq!(h.note.text, "xone two");
        assert!(!h.history_button(Redo).enabled(), "nothing is left to redo");
        // The keyboard takes the same steps.
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "one two");
        let press = Event::Key { key: Key::Z, modifiers: Modifiers::COMMAND, physical_key: None, pressed: true, repeat: false };
        h.frame(vec![press], Modifiers::COMMAND);
        assert_eq!(h.note.text, "one two");
        assert!(!h.out.changed, "nothing to undo is not an edit");
        h.key(Modifiers::COMMAND, Key::Y);
        assert_eq!(h.note.text, "xone two");
    }

    /// The source editor's redo is gone once the caret leaves the undone
    /// edit, also when something else moves it (Find, the outline).
    #[test]
    fn source_redo_ends_when_the_caret_is_moved() {
        use HistoryAction::{Redo, Undo};
        let mut h = Harness::document("Math/Notes.txt", "one two");
        h.with_toolbar = true;
        for jump in [false, true] {
            h.frame(vec![Event::Text("x".into())], Modifiers::NONE);
            h.frame(Vec::new(), Modifiers::NONE);
            h.click_history(Undo);
            assert!(h.history_button(Redo).enabled());
            if jump {
                jump_to(&mut h.editor, 0);
                h.frame(Vec::new(), Modifiers::NONE);
            } else {
                h.key(Modifiers::NONE, Key::Home);
            }
            h.frame(Vec::new(), Modifiers::NONE);
            assert!(!h.history_button(Redo).enabled(), "jump: {jump}");
            h.key(Modifiers::NONE, Key::End);
        }
    }

    /// Links rewritten in the open document (a note was renamed) can be
    /// undone in source editing, and end what could be redone.
    #[test]
    fn source_history_buttons_follow_a_rewrite_from_outside() {
        use HistoryAction::{Redo, Undo};
        let mut h = Harness::new("[[Old]] a");
        h.with_toolbar = true;
        h.frame(vec![Event::Text("x".into())], Modifiers::NONE);
        h.frame(Vec::new(), Modifiers::NONE);
        h.click_history(Undo);
        assert!(!h.history_button(Undo).enabled() && h.history_button(Redo).enabled());
        h.note.text = "[[New name]] a".into();
        set_selection(&mut h.editor, 14..14);
        h.frame(Vec::new(), Modifiers::NONE);
        h.frame(Vec::new(), Modifiers::NONE);
        assert!(h.history_button(Undo).enabled() && !h.history_button(Redo).enabled());
        h.click_history(Undo);
        assert_eq!(h.note.text, "[[Old]] a");
    }

    /// Formatted editing's history ends when links are rewritten from
    /// outside: its buttons are off from the first frame after that.
    #[test]
    fn formatted_history_buttons_turn_off_after_a_rewrite_from_outside() {
        use HistoryAction::{Redo, Undo};
        let mut h = Harness::new("[[Old]] a");
        h.settings.editor_markdown = false;
        h.with_toolbar = true;
        h.frame(Vec::new(), Modifiers::NONE);
        h.frame(vec![Event::Text("x".into())], Modifiers::NONE);
        h.frame(Vec::new(), Modifiers::NONE);
        assert!(h.history_button(Undo).enabled());
        h.note.text = "[[New name]] ax".into();
        set_selection(&mut h.editor, 15..15);
        for _ in 0..2 {
            h.frame(Vec::new(), Modifiers::NONE);
            assert!(!h.history_button(Undo).enabled() && !h.history_button(Redo).enabled());
        }
    }

    #[test]
    fn plain_text_keeps_markdown_looking_text_literal() {
        let text = "- [ ] milk\n# Not a heading **really**";
        let mut h = Harness::document("Lists/Shopping.txt", text);
        assert_eq!(h.editor.format(), Format::Text);
        // Markdown shortcuts change nothing, and Enter starts no list.
        h.key(Modifiers::COMMAND, Key::A);
        for key in [Key::B, Key::I, Key::K] {
            h.key(Modifiers::COMMAND, key);
        }
        h.key(Modifiers::COMMAND | Modifiers::ALT, Key::Num1);
        assert_eq!(h.note.text, text);
        jump_to(&mut h.editor, 10);
        h.frame(vec![], Modifiers::NONE);
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.note.text, "- [ ] milk\n\n# Not a heading **really**");
        // A pasted address replaces the selection as it is.
        h.key(Modifiers::COMMAND, Key::A);
        h.frame(vec![Event::Paste("https://example.test".into())], Modifiers::NONE);
        assert_eq!(h.note.text, "https://example.test");
        // No reading view, and the text is laid out in one plain style.
        h.key(Modifiers::COMMAND | Modifiers::SHIFT, Key::P);
        assert!(!is_reading(&h.editor));
        h.frame(vec![], Modifiers::NONE);
        assert_eq!(h.editor.layout.as_ref().expect("layout").galley.job.sections.len(), 1);
    }

    /// Every source format edits Windows files in the same text field.
    const WINDOWS: [&str; 4] = ["Math/log.txt", "Math/Calculus.md", "Math/proof.tex", "Math/run.py"];

    /// `text` open with the caret at `at`.
    fn windows(rel: &str, text: &str, at: usize) -> Harness {
        let mut h = Harness::document(rel, text);
        jump_to(&mut h.editor, at);
        h.frame(Vec::new(), Modifiers::NONE);
        h
    }

    #[test]
    fn typing_at_the_end_of_a_windows_line_keeps_its_ending() {
        for rel in WINDOWS {
            // End, then typing, in later frames.
            let mut h = windows(rel, "ab\r\ncd\r\n", 0);
            h.key(Modifiers::NONE, Key::End);
            assert_eq!(h.editor.selection, 2..2, "{rel}");
            h.frame(vec![Event::Text("x".into())], Modifiers::NONE);
            h.frame(vec![Event::Text("y".into())], Modifiers::NONE);
            assert_eq!(h.note.text, "abxy\r\ncd\r\n", "{rel}");
            assert_eq!(h.editor.selection, 4..4, "{rel}");
            // All in one frame.
            let mut h = windows(rel, "ab\r\ncd\r\n", 0);
            h.frame(vec![press(Key::End, Modifiers::NONE), Event::Text("x".into())], Modifiers::NONE);
            assert_eq!(h.note.text, "abx\r\ncd\r\n", "{rel}");
            // A click past the end of the line, then a paste.
            let mut h = windows(rel, "ab\r\ncd\r\n", 0);
            let (pos, galley) = h.text("ab");
            let pos = pos + egui::vec2(300.0, galley.rows[0].rect().center().y);
            for pressed in [true, false] {
                let click = Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
                h.frame(vec![Event::PointerMoved(pos), click], Modifiers::NONE);
            }
            assert_eq!(h.editor.selection, 2..2, "{rel}");
            h.frame(vec![Event::Paste("x".into())], Modifiers::NONE);
            assert_eq!(h.note.text, "abx\r\ncd\r\n", "{rel}");
            // Enter and a tool.
            let mut h = windows(rel, "ab\r\ncd\r\n", 0);
            h.key(Modifiers::NONE, Key::End);
            h.key(Modifiers::NONE, Key::Enter);
            assert_eq!(h.note.text, "ab\r\n\r\ncd\r\n", "{rel}");
            h.key(Modifiers::NONE, Key::Tab);
            assert!(h.note.text.starts_with("ab\r\n") && h.note.text.ends_with("\r\ncd\r\n"), "{rel}: {:?}", h.note.text);
            assert!(!h.note.text.replace("\r\n", "").contains(['\r', '\n']), "{rel}: {:?}", h.note.text);
        }
    }

    #[test]
    fn composing_at_the_end_of_a_windows_line_keeps_its_ending() {
        let mut h = windows("Math/log.txt", "ab\r\ncd", 0);
        h.key(Modifiers::NONE, Key::End);
        for text in ["か", "かん"] {
            h.frame(vec![Event::Ime(egui::ImeEvent::Preedit { text: text.into(), active_range_chars: None })], Modifiers::NONE);
        }
        h.frame(vec![Event::Ime(egui::ImeEvent::Commit("漢".into()))], Modifiers::NONE);
        assert_eq!(h.note.text, "ab漢\r\ncd");
    }

    #[test]
    fn the_text_cursor_takes_the_chosen_shape_or_the_modes() {
        let mut h = Harness::new("one two\nthree");
        h.key(Modifiers::NONE, Key::ArrowLeft);
        let line = h.caret().expect("a line");
        assert!(line.width() <= 3.0 && line.height() > 12.0, "{line:?}");
        h.settings.caret.shape = caret::Shape::Block.id().to_owned();
        h.frame(Vec::new(), Modifiers::NONE);
        let block = h.caret().expect("a block");
        assert!(block.width() > 5.0 && (block.left() - line.center().x).abs() <= 1.5, "{block:?} at {line:?}");

        // A mode's shape, on a character of its own choice: the first w.
        h.editor.caret_mode = Some(caret::Mode { shape: caret::Shape::Underline, at: Some(5) });
        h.frame(Vec::new(), Modifiers::NONE);
        let under = h.caret().expect("an underline");
        let (pos, galley) = h.text("one two");
        let w = galley.rows[0].glyphs[5].pos.x + pos.x;
        assert!(under.height() <= 3.0 && (under.left() - w).abs() <= 1.0 && under.bottom() < block.top() + 4.0, "{under:?} at {w}");
        assert_eq!(h.editor.selection, 12..12, "the caret itself stays");

        // While an input method composes, egui's own line follows its text.
        h.frame(vec![Event::Ime(egui::ImeEvent::Preedit { text: "か".into(), active_range_chars: None })], Modifiers::NONE);
        h.frame(Vec::new(), Modifiers::NONE);
        assert_eq!(h.caret(), None, "none of ours");
        h.frame(vec![Event::Ime(egui::ImeEvent::Commit("か".into()))], Modifiers::NONE);
        h.frame(Vec::new(), Modifiers::NONE);
        assert!(h.caret().is_some());
    }

    #[test]
    fn deleting_takes_a_windows_line_ending_whole() {
        let mac = Modifiers { mac_cmd: true, command: true, ..Modifiers::NONE };
        // Where the caret starts, the key, what is left and the caret there.
        for (at, modifiers, key, left, caret) in [
            (2, Modifiers::NONE, Key::Delete, "abcd", 2),
            (4, Modifiers::NONE, Key::Backspace, "abcd", 2),
            (2, Modifiers::CTRL, Key::K, "abcd", 2),
            (0, Modifiers::CTRL, Key::K, "\r\ncd", 0),
            (2, mac, Key::Delete, "abcd", 2),
            (4, mac, Key::Backspace, "abcd", 2),
            (5, mac, Key::Backspace, "ab\r\nd", 4),
            (2, Modifiers::NONE, Key::Backspace, "a\r\ncd", 1),
            (6, Modifiers::NONE, Key::Delete, "ab\r\ncd", 6),
            (0, Modifiers::NONE, Key::Backspace, "ab\r\ncd", 0),
            (4, Modifiers::ALT, Key::Backspace, "cd", 0),
            (2, Modifiers::ALT, Key::Delete, "ab", 2),
        ] {
            let mut h = windows("Math/log.txt", "ab\r\ncd", at);
            h.frame(vec![press(key, modifiers)], modifiers);
            assert_eq!((h.note.text.as_str(), h.editor.selection.clone()), (left, caret..caret), "{key:?} {modifiers:?} at {at}");
        }
        // Selected to the end of the line, the ending isn't part of it: not
        // when typed over in the same frame, cut or copied.
        let end = press(Key::End, Modifiers::SHIFT);
        let mut h = windows("Math/log.txt", "ab\r\ncd", 1);
        h.frame(vec![end.clone(), Event::Text("x".into())], Modifiers::NONE);
        assert_eq!(h.note.text, "ax\r\ncd");
        // With nothing before it on the line, Delete takes the ending and
        // Copy takes nothing, in one frame too.
        for (then, left) in [(press(Key::Delete, Modifiers::NONE), "abcd"), (Event::Copy, "ab\r\ncd")] {
            let mut h = windows("Math/log.txt", "ab\r\ncd", 2);
            h.frame(vec![end.clone(), then], Modifiers::NONE);
            h.frame(Vec::new(), Modifiers::NONE);
            assert_eq!((h.note.text.as_str(), h.commands.len()), (left, 0));
        }
        let mut h = windows("Math/log.txt", "ab\r\ncd", 1);
        h.frame(vec![end], Modifiers::SHIFT);
        assert_eq!(h.editor.selection, 1..2);
        h.frame(vec![Event::Cut], Modifiers::NONE);
        assert_eq!(h.note.text, "a\r\ncd");
        assert!(matches!(&h.commands[..], [egui::OutputCommand::CopyText(t)] if t == "b"));
    }

    #[test]
    fn arrows_cross_a_windows_line_ending_in_one_press() {
        use Key::{ArrowLeft as Left, ArrowRight as Right};
        let mut h = windows("Math/log.txt", "ab\r\n\r\ncd", 1);
        for (key, at) in [(Right, 2), (Right, 4), (Right, 6), (Right, 7), (Left, 6), (Left, 4), (Left, 2), (Left, 1)] {
            h.key(Modifiers::NONE, key);
            assert_eq!(h.editor.selection, at..at, "{key:?}");
        }
        for (key, selection) in [(Right, 1..2), (Right, 1..4), (Right, 1..6), (Left, 1..4), (Left, 1..2)] {
            h.key(Modifiers::SHIFT, key);
            assert_eq!(h.editor.selection, selection, "Shift+{key:?}");
        }
        // Without Shift, an arrow only drops the selection.
        h.key(Modifiers::NONE, Right);
        assert_eq!(h.editor.selection, 2..2);
        // Pressed with typing on both sides, in one frame.
        let mut h = windows("Math/log.txt", "ab\r\ncd", 2);
        h.frame(vec![Event::Text("x".into()), press(Right, Modifiers::NONE), Event::Text("y".into())], Modifiers::NONE);
        h.frame(Vec::new(), Modifiers::NONE);
        assert_eq!(h.note.text, "abx\r\nycd");
        // Words, rows and unix files move as before.
        h.key(Modifiers::ALT, Left);
        assert_eq!(h.editor.selection, 5..5);
        h.key(Modifiers::NONE, Key::ArrowUp);
        assert_eq!(h.editor.selection, 0..0);
        let mut h = windows("Math/log.txt", "ab\ncd", 2);
        h.key(Modifiers::NONE, Right);
        assert_eq!(h.editor.selection, 3..3);
    }

    #[test]
    fn dragging_selects_in_windows_files_as_in_others() {
        let button = |pos, pressed| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let mut selected = Vec::new();
        for nl in ["\r\n", "\n"] {
            let open = || windows("Math/log.txt", &format!("one two{nl}three"), 0);
            let place = |h: &Harness, row: usize, x: f32| {
                let (pos, galley) = h.text("one");
                pos + egui::vec2(x, galley.rows[row].rect().center().y)
            };
            // Drag from past the end of the first line to the second line and
            // let go at once.
            let mut h = open();
            let (end, below) = (place(&h, 0, 300.0), place(&h, 1, 300.0));
            h.frame(vec![Event::PointerMoved(end), button(end, true)], Modifiers::NONE);
            h.frame(vec![Event::PointerMoved(below)], Modifiers::NONE);
            h.frame(vec![button(below, false)], Modifiers::NONE);
            h.frame(Vec::new(), Modifiers::NONE);
            let r = commands::byte_range(&h.note.text, h.editor.selection.clone());
            selected.push(h.note.text[r].replace("\r\n", "\n"));
        }
        assert_eq!(selected, ["\nthree", "\nthree"]);
    }

    #[test]
    fn a_held_arrow_key_moves_as_often_as_it_repeats_in_windows_files() {
        let mut h = windows("Math/log.txt", "ab\r\n\r\ncd", 0);
        let run = |key| vec![press(key, Modifiers::NONE); 5];
        h.frame(run(Key::ArrowRight), Modifiers::NONE);
        assert_eq!((h.editor.selection.clone(), h.editor.deferred_input.len()), (7..7, 0));
        h.frame(run(Key::ArrowLeft), Modifiers::NONE);
        assert_eq!((h.editor.selection.clone(), h.editor.deferred_input.len()), (0..0, 0));
    }

    /// Where char `at` of `text` is once its line endings are Windows ones.
    fn to_windows(text: &str, at: usize) -> usize {
        at + text.chars().take(at).filter(|c| *c == '\n').count()
    }

    #[test]
    fn every_tool_writes_a_files_own_line_endings() {
        // Lines of every kind the tools tell apart, and no last newline in one.
        let markdown = ["# Title\n\n- one\n- [ ] two\n\n\nplain *text*\n> quote\n", "ab\n\ncd", "\n\n", "a\n"];
        let latex = ["\\section{One}\n\\begin{itemize}\n  \\item a\n  \\item b\n\\end{itemize}\n\nplain\n", "ab\n\ncd", "\n\n", "a\n"];
        let code = ["b = 2\n    a = 1\n\n# note\n\tc\n", "ab\n\ncd", "\n\n", "a\n"];
        let mut actions: Vec<Action> = <Tool as crate::customize::LayoutItem>::ALL.iter().copied().filter(|t| !matches!(t, Tool::Style | Tool::Case | Tool::Time)).map(Action::Tool).collect();
        actions.extend((0..=6).map(Action::Heading));
        actions.extend(lines::Case::ALL.map(Action::Case));
        actions.push(Action::Tab);
        let mut wrong = Vec::new();
        for (rel, texts) in [("a.md", markdown), ("a.tex", latex), ("a.py", code), ("a.txt", code)] {
            let format = Format::of(rel).expect(rel);
            for unix in texts {
                let n = unix.chars().count();
                for action in &actions {
                    for (start, end) in (0..=n).flat_map(|a| (a..=n).map(move |b| (a, b))) {
                        let mut a = unix.to_owned();
                        let mut b = unix.replace('\n', "\r\n");
                        let sel_a = format_action(format, *action, &mut a, start..end, &CodeBlocks::default());
                        let sel_b = format_action(format, *action, &mut b, to_windows(unix, start)..to_windows(unix, end), &CodeBlocks::default());
                        let want = (a.replace('\n', "\r\n"), to_windows(&a, sel_a.start)..to_windows(&a, sel_a.end));
                        if (b.clone(), sel_b.clone()) != want {
                            wrong.push(format!("{rel} {action:?} {unix:?} {start}..{end}: {b:?} {sel_b:?}, not {want:?}"));
                        }
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.iter().take(20).cloned().collect::<Vec<_>>().join("\n"));
    }

    #[test]
    fn line_breaks_typed_or_pasted_become_the_files_own() {
        let breaks = [
            press(Key::Enter, Modifiers::NONE),
            press(Key::Enter, Modifiers::SHIFT),
            Event::Paste("1\n2\n".into()),
            Event::Paste("1\r\n\r\n2".into()),
            Event::Text("1\n2".into()),
            Event::Ime(egui::ImeEvent::Commit("1\n2".into())),
        ];
        let enter = |mut h: Harness, event: &Event| {
            let modifiers = if let Event::Key { modifiers, .. } = event { *modifiers } else { Modifiers::NONE };
            h.frame(vec![event.clone()], modifiers);
            // Typing goes on right after it.
            h.frame(vec![Event::Text("x".into())], Modifiers::NONE);
            h
        };
        let unix = "- ab\n\n\tcd";
        let n = unix.chars().count();
        for rel in WINDOWS {
            for event in &breaks {
                // The last replaces every line ending the file has.
                for (start, end) in [(0, 0), (3, 3), (4, 4), (5, 5), (n, n), (2, 8), (4, 5), (0, n)] {
                    let opened = |text: &str, selection: Range<usize>| {
                        let mut h = Harness::document(rel, text);
                        let id = h.ctx.memory(|m| m.focused()).expect("the text field");
                        select(&h.ctx, id, &selection);
                        h.editor.selection = selection;
                        h
                    };
                    let a = enter(opened(unix, start..end), event);
                    let mut b = enter(opened(&unix.replace('\n', "\r\n"), to_windows(unix, start)..to_windows(unix, end)), event);
                    let case = format!("{rel} {event:?} {start}..{end}");
                    assert!(!a.note.text.contains('\r'), "{case}: {:?}", a.note.text);
                    assert!(a.note.text.contains('x') && a.note.text != unix, "{case}: {:?}", a.note.text);
                    assert_eq!(b.note.text, a.note.text.replace('\n', "\r\n"), "{case}");
                    let caret = a.editor.selection;
                    assert_eq!(b.editor.selection, to_windows(&a.note.text, caret.start)..to_windows(&a.note.text, caret.end), "{case}");
                    for _ in 0..3 {
                        b.key(Modifiers::COMMAND, Key::Z);
                    }
                    assert_eq!(b.note.text, unix.replace('\n', "\r\n"), "{case}");
                }
            }
        }
        // Text of one line has no kind of its own: what is pasted keeps its.
        for pasted in ["1\n2", "1\r\n2"] {
            let h = enter(Harness::document("Math/log.txt", "ab"), &Event::Paste(pasted.into()));
            assert_eq!(h.note.text, format!("ab{pasted}x"));
        }
    }

    #[test]
    fn a_caret_left_by_undo_at_the_end_of_a_windows_line_moves_and_redoes() {
        // The field can keep an undo point as a click left the caret,
        // inside the line ending.
        let undone = || {
            let mut h = windows("Math/log.txt", "ab!\r\ncd", 3);
            let id = h.ctx.memory(|m| m.focused()).expect("the text field");
            checkpoint(&h.ctx, id, &h.note.text, &(4..4));
            h.frame(vec![Event::Text("x".into())], Modifiers::NONE);
            assert_eq!(h.note.text, "ab!x\r\ncd");
            h.key(Modifiers::COMMAND, Key::Z);
            assert_eq!((h.note.text.as_str(), h.editor.selection.clone()), ("ab!\r\ncd", 3..3));
            h
        };
        let mut h = undone();
        h.key(Modifiers::NONE, Key::ArrowLeft);
        assert_eq!(h.editor.selection, 2..2);
        let mut h = undone();
        h.key(Modifiers::SHIFT, Key::ArrowLeft);
        assert_eq!(h.editor.selection, 2..3);
        let mut h = undone();
        h.key(Modifiers::ALT, Key::Backspace);
        assert_eq!(h.note.text, "\r\ncd");
        // End, or a click where the caret is, leaves the redo.
        let redo = Modifiers { shift: true, ..Modifiers::COMMAND };
        let mut h = undone();
        h.key(Modifiers::NONE, Key::End);
        h.key(redo, Key::Z);
        assert_eq!(h.note.text, "ab!x\r\ncd");
        h.key(Modifiers::COMMAND, Key::Z);
        let (pos, galley) = h.text("ab");
        let pos = pos + egui::vec2(300.0, galley.rows[0].rect().center().y);
        for pressed in [true, false] {
            let click = Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            h.frame(vec![Event::PointerMoved(pos), click], Modifiers::NONE);
        }
        h.key(redo, Key::Z);
        assert_eq!(h.note.text, "ab!x\r\ncd");
        // The same click also gives back the focus.
        h.key(Modifiers::COMMAND, Key::Z);
        let id = h.ctx.memory(|m| m.focused()).expect("the text field");
        h.ctx.memory_mut(|m| m.surrender_focus(id));
        h.frame(Vec::new(), Modifiers::NONE);
        assert!(!h.editor.focused);
        // Not a double-click with the one before.
        h.rest();
        for pressed in [true, false] {
            let click = Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            h.frame(vec![Event::PointerMoved(pos), click], Modifiers::NONE);
        }
        h.key(redo, Key::Z);
        assert_eq!(h.note.text, "ab!x\r\ncd");
        // Undo and redo go on from there, more than once.
        for _ in 0..3 {
            h.key(Modifiers::COMMAND, Key::Z);
            assert_eq!((h.note.text.as_str(), h.editor.selection.clone()), ("ab!\r\ncd", 3..3));
            h.key(redo, Key::Z);
            assert_eq!((h.note.text.as_str(), h.editor.selection.clone()), ("ab!x\r\ncd", 4..4));
        }
    }

    #[test]
    fn undo_and_redo_keep_windows_line_endings() {
        use HistoryAction::{Redo, Undo};
        let mut h = windows("Math/log.txt", "ab\r\ncd", 0);
        h.with_toolbar = true;
        h.rest();
        h.key(Modifiers::NONE, Key::End);
        h.rest();
        h.frame(vec![Event::Text("x".into())], Modifiers::NONE);
        h.rest();
        for _ in 0..2 {
            h.click_history(Undo);
            assert_eq!(h.note.text, "ab\r\ncd");
            h.rest();
            h.click_history(Redo);
            assert_eq!(h.note.text, "abx\r\ncd");
        }
        h.click_history(Undo);
        h.frame(vec![Event::Text("y".into())], Modifiers::NONE);
        assert_eq!(h.note.text, "aby\r\ncd");
    }

    #[test]
    fn markdown_in_plain_text_follows_the_setting() {
        let mut h = Harness::document("Shopping.txt", "milk");
        h.settings.markdown_in_text = true;
        h.key(Modifiers::COMMAND, Key::A);
        h.key(Modifiers::COMMAND, Key::B);
        assert_eq!(h.note.text, "**milk**");
        assert_eq!(h.editor.format(), Format::Markdown);
        h.key(Modifiers::COMMAND | Modifiers::SHIFT, Key::P);
        assert!(is_reading(&h.editor));
    }

    #[test]
    fn the_bullet_menu_changes_the_look_and_makes_bullets() {
        let mut h = Harness::new("milk");
        (h.with_toolbar, h.tools) = (true, vec![Tool::Bullets]);
        h.frame(Vec::new(), Modifiers::NONE);
        // The arrow after Undo, Redo, a separator and the bullet button.
        let gap = h.ctx.global_style().spacing.item_spacing.x;
        let redo = h.buttons.as_ref().unwrap()[1].rect;
        let arrow = redo.right_center() + egui::vec2(gap + 9.0 + gap + crate::icons::ICON_W + 8.0, 0.0);
        let click = |h: &mut Harness, pos| {
            h.frame(vec![Event::PointerMoved(pos)], Modifiers::NONE);
            for pressed in [true, false] {
                h.frame(vec![Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE }], Modifiers::NONE);
            }
            h.frame(Vec::new(), Modifiers::NONE);
        };
        let row = |h: &Harness, text: &str| {
            fn find(shape: &egui::Shape, text: &str) -> Option<egui::Pos2> {
                match shape {
                    egui::Shape::Text(t) if t.galley.text() == text => Some(t.pos + egui::vec2(0.0, t.galley.size().y / 2.0)),
                    egui::Shape::Vec(v) => v.iter().find_map(|s| find(s, text)),
                    _ => None,
                }
            }
            h.shapes.iter().find_map(|c| find(&c.shape, text))
        };
        click(&mut h, arrow);
        let level_2 = row(&h, "Level 2").expect("the menu is open");
        // The ninth bullet of level 2 is the star. The menu stays open.
        click(&mut h, level_2 + egui::vec2(58.0 + 26.0 * 8.5, 0.0));
        assert_eq!(h.lists.bullets.label(), "disc, star, square");
        assert_eq!(h.note.text, "milk", "only the look");
        // A preset is a list to start: the line becomes a bullet.
        let level_1 = row(&h, "Level 1").unwrap();
        click(&mut h, level_1 - egui::vec2(-20.0, 50.0));
        assert_eq!(h.lists.bullets, crate::notes::bullets::Bullets::PRESETS[3]);
        assert_eq!(h.note.text, "- milk");
        assert!(row(&h, "Level 1").is_none(), "the menu closed");
    }

    #[test]
    fn tab_indents_list_items_but_not_code_that_looks_like_one() {
        let mut h = Harness::new("- milk\n- fruit\n  - apples");
        jump_to(&mut h.editor, 9);
        h.frame(Vec::new(), Modifiers::NONE);
        h.key(Modifiers::NONE, Key::Tab);
        assert_eq!(h.note.text, "- milk\n  - fruit\n    - apples");
        assert_eq!(h.editor.selection, 11..11);
        h.key(Modifiers::SHIFT, Key::Tab);
        assert_eq!(h.note.text, "- milk\n- fruit\n  - apples");
        // In a code block Tab types up to the code's next level.
        let mut h = Harness::new("- a\n```\n- b");
        h.key(Modifiers::NONE, Key::Tab);
        assert_eq!(h.note.text, "- a\n```\n- b    ");
    }

    #[test]
    fn code_keeps_indentation_and_comments_in_its_own_syntax() {
        let mut h = Harness::document("CS/fib.py", "def f():\n    return 1");
        h.key(Modifiers::NONE, Key::Enter);
        h.frame(vec![Event::Text("x".into())], Modifiers::NONE);
        assert_eq!(h.note.text, "def f():\n    return 1\n    x");
        h.key(Modifiers::COMMAND, Key::Slash);
        assert_eq!(h.note.text, "def f():\n    return 1\n    # x");
        h.key(Modifiers::COMMAND, Key::A);
        h.key(Modifiers::NONE, Key::Tab);
        assert_eq!(h.note.text, "    def f():\n        return 1\n        # x");
        h.key(Modifiers::SHIFT, Key::Tab);
        assert_eq!(h.note.text, "def f():\n    return 1\n    # x");
        // Tab with no selection types the language's indentation.
        jump_to(&mut h.editor, 0);
        h.frame(vec![], Modifiers::NONE);
        h.key(Modifiers::NONE, Key::Tab);
        assert!(h.note.text.starts_with("    def"));
        // A Windows line ending stays one, also when Enter replaces a selection.
        let mut crlf = Harness::document("a.json", "{\r\n  \"a\": 1");
        crlf.key(Modifiers::NONE, Key::Enter);
        assert_eq!(crlf.note.text, "{\r\n  \"a\": 1\r\n  ");
        let mut list = Harness::document("List.txt", "alpha\r\nbeta\r\n");
        list.key(Modifiers::COMMAND, Key::A);
        list.key(Modifiers::NONE, Key::Enter);
        assert_eq!(list.note.text, "\r\n");
    }

    #[test]
    fn latex_tools_write_latex() {
        let mut h = Harness::document("Essay.tex", "word");
        h.key(Modifiers::COMMAND, Key::A);
        h.key(Modifiers::COMMAND, Key::B);
        assert_eq!(h.note.text, "\\textbf{word}");
        h.key(Modifiers::COMMAND | Modifiers::ALT, Key::Num1);
        assert_eq!(h.note.text, "\\section{\\textbf{word}}");
        h.key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Num7);
        assert_eq!(h.note.text, "\\begin{enumerate}\n  \\item \\section{\\textbf{word}}\n\\end{enumerate}");
        h.key(Modifiers::NONE, Key::Enter);
        assert!(h.note.text.contains("\\section{\\textbf{word}}\n  \\item \n"));
        // The reading view shows the page, without changing the source.
        let source = h.note.text.clone();
        h.key(Modifiers::COMMAND | Modifiers::SHIFT, Key::P);
        assert!(is_reading(&h.editor));
        h.frame(vec![], Modifiers::NONE);
        let (_, _, view) = h.editor.latex_view.as_ref().expect("reading view");
        assert!(view.markdown.starts_with("1. ## **word**") || view.markdown.contains("**word**"), "{}", view.markdown);
        assert_eq!(h.note.text, source);
        h.key(Modifiers::COMMAND | Modifiers::SHIFT, Key::P);
        assert!(!is_reading(&h.editor));
    }

    #[test]
    fn formatting_shortcut_preserves_unicode_selection_and_undo_history() {
        let mut h = Harness::new("é🧪数学");
        h.key(Modifiers::COMMAND, Key::A);
        assert_eq!(h.editor.selection, 0..4);
        h.key(Modifiers::COMMAND, Key::B);
        assert_eq!(h.note.text, "**é🧪数学**");
        assert_eq!(h.editor.selection, 2..6);
        assert!(h.note.last_edit.is_some());
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "é🧪数学");
        h.key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
        assert_eq!(h.note.text, "**é🧪数学**");
    }

    #[test]
    fn find_selects_unicode_match_and_escape_returns_focus_to_body() {
        let mut h = Harness::new("🎵 ÉTÉ 学 été");
        h.key(Modifiers::COMMAND, Key::F);
        h.frame(vec![Event::Text("été".into())], Modifiers::NONE);
        assert_eq!(h.editor.selection, 2..5);
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.editor.selection, 8..11);
        h.key(Modifiers::NONE, Key::Escape);
        assert!(h.editor.focused);
        assert!(!h.editor.find.open);
        h.frame(vec![Event::Text("hiver".into())], Modifiers::NONE);
        assert_eq!(h.note.text, "🎵 ÉTÉ 学 hiver");
    }

    /// A notes folder with `files`, indexed, for link suggestions.
    fn with_notes(h: &mut Harness, name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("magnetite-editor-links-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (rel, text) in files {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let mut notes = crate::notes::store::NoteStore::new(root.clone());
        notes.scan();
        let mut index = crate::notes::links::LinkIndex::default();
        index.refresh(&notes, &Default::default(), None);
        h.links = Some((index, notes));
        root
    }

    #[test]
    fn a_titled_link_typed_again_in_a_table_keeps_its_cell() {
        let mut h = Harness::new("a\n\n| b |\n| --- |\n");
        let root = with_notes(&mut h, "again", &[("Math/week_1.md", "")]);
        h.settings.vim_mode = true;
        h.frame(Vec::new(), Modifiers::NONE);
        if let Some((index, notes)) = &mut h.links {
            notes.titles.set("Math/week_1.md", "Week 1", false);
            notes.scan();
            index.refresh(notes, &Default::default(), None);
        }
        jump_to(&mut h.editor, 0);
        h.frame(Vec::new(), Modifiers::NONE);
        for t in ["A", " [[week"] {
            h.frame(vec![Event::Text(t.into())], Modifiers::NONE);
        }
        h.key(Modifiers::NONE, Key::Enter);
        assert!(h.note.text.starts_with("a [[week_1|Week 1]]\n"), "{}", h.note.text);
        h.key(Modifiers::NONE, Key::Escape);
        for t in ["j", "j", "0", "l", "l", "."] {
            h.frame(vec![Event::Text(t.into())], Modifiers::NONE);
        }
        assert!(h.note.text.contains("[[week_1\\|Week 1]]"), "{}", h.note.text);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn typing_brackets_suggests_notes_and_inserts_the_pick() {
        // The note being edited is Math/Calculus.md.
        let mut h = Harness::new("");
        let root = with_notes(&mut h, "pick", &[
            ("Math/Calculus.md", ""),
            ("Math/Calculators.md", ""),
            ("Physics/Calculus.md", "# Calculus\n## Limits\n"),
        ]);
        h.frame(vec![Event::Text("See [[calcul".into())], Modifiers::NONE);
        assert_eq!(h.editor.links.start(), Some(6));
        // A note beside this one comes first. Physics/Calculus shares this
        // note's name, so its link names the folder.
        h.key(Modifiers::NONE, Key::ArrowDown);
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.note.text, "See [[Physics/Calculus]]");
        assert_eq!(h.editor.selection, 24..24);
        assert!(h.editor.links.start().is_none());
        h.frame(vec![Event::Text(" ok".into())], Modifiers::NONE);
        assert_eq!(h.note.text, "See [[Physics/Calculus]] ok");

        // Headings of a note, then a missing note to create.
        h.frame(vec![Event::Text(" [[Physics/Calculus#lim".into())], Modifiers::NONE);
        h.key(Modifiers::NONE, Key::Tab);
        assert!(h.note.text.ends_with(" [[Physics/Calculus#Limits]]"), "{}", h.note.text);
        h.frame(vec![Event::Text(" [[Optics".into())], Modifiers::NONE);
        assert!(h.created.is_none());
        h.key(Modifiers::NONE, Key::Enter);
        assert!(h.note.text.ends_with(" [[Optics]]"), "{}", h.note.text);
        assert_eq!(h.created.as_deref(), Some("Optics"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn escape_closes_link_suggestions_without_leaving_the_text() {
        let mut h = Harness::new("Intro\n");
        let root = with_notes(&mut h, "escape", &[("Math/Calculus.md", "")]);
        h.frame(vec![Event::Text("[[ca".into())], Modifiers::NONE);
        assert!(h.editor.links.start().is_some());
        h.key(Modifiers::NONE, Key::Escape);
        assert!(h.editor.links.start().is_none());
        assert!(h.editor.focused);
        // Stays closed while typing in the same link; Enter is a new line.
        h.frame(vec![Event::Text("l".into())], Modifiers::NONE);
        assert!(h.editor.links.start().is_none());
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.note.text, "Intro\n[[cal\n");
        // Moving the caret into an existing link doesn't open the list.
        h.key(Modifiers::NONE, Key::ArrowUp);
        assert!(h.editor.links.start().is_none());
        // Turned off in Settings: no list.
        h.settings.link_suggestions = false;
        h.frame(vec![Event::Text("[[c".into())], Modifiers::NONE);
        assert!(h.editor.links.start().is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hiding_toolbar_preserves_focus_shortcuts_and_find() {
        let mut h = Harness::new("Été");
        h.settings.editor_show_toolbar = false;
        h.key(Modifiers::COMMAND, Key::A);
        h.key(Modifiers::COMMAND, Key::B);
        assert_eq!(h.note.text, "**Été**");
        h.key(Modifiers::COMMAND, Key::F);
        assert!(h.editor.find.open);
    }

    #[test]
    fn disabled_list_continuation_inserts_plain_newlines_and_preserves_code_indent() {
        let mut h = Harness::new("- [x] réviser");
        h.settings.editor_continue_lists = false;
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.note.text, "- [x] réviser\n");
        let mut code = Harness::new("~~~\n  é");
        code.settings.editor_continue_lists = false;
        code.key(Modifiers::NONE, Key::Enter);
        assert_eq!(code.note.text, "~~~\n  é\n  ");
        code.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(code.note.text, "~~~\n  é");
    }

    #[test]
    fn list_continuation_and_new_note_clear_old_undo() {
        let mut h = Harness::new("- [x] réviser");
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.note.text, "- [x] réviser\n- [ ] ");
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.note.text, "- [x] réviser\n");
        h.key(Modifiers::COMMAND | Modifiers::SHIFT, Key::P);
        assert!(is_reading(&h.editor));
        h.key(Modifiers::COMMAND | Modifiers::SHIFT, Key::P);
        assert!(h.editor.focused);
        h.note.rel = "Math/Other.md".into();
        h.note.text = "other".into();
        h.editor.on_note_opened();
        jump_to(&mut h.editor, 0);
        h.frame(Vec::new(), Modifiers::NONE);
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "other");
    }

    #[test]
    fn editing_with_find_open_preserves_the_caret() {
        let mut h = Harness::new("photosynthesis is cool. typo here");
        h.key(Modifiers::COMMAND, Key::F);
        h.frame(vec![Event::Text("photo".into())], Modifiers::NONE);
        assert_eq!(h.editor.selection, 0..5);
        let end = h.note.text.chars().count();
        jump_to(&mut h.editor, end);
        h.frame(vec![], Modifiers::NONE);
        assert!(h.editor.focused);
        assert!(h.editor.find.open);
        assert_eq!(h.editor.selection, end..end);
        for ch in ["a", "b", "c"] {
            h.frame(vec![Event::Text(ch.into())], Modifiers::NONE);
        }
        assert_eq!(h.note.text, "photosynthesis is cool. typo hereabc");
    }

    #[test]
    fn strikethrough_chord_is_distinct_from_cut() {
        let mut h = Harness::new("word");
        h.key(Modifiers::COMMAND, Key::A);
        h.key(Modifiers::COMMAND | Modifiers::SHIFT, Key::S);
        assert_eq!(h.note.text, "~~word~~");
        // egui-winit sends a bare Event::Cut for Cmd/Ctrl+X: it stays a cut
        // whatever the modifiers are when the frame runs.
        let mut h = Harness::new("word");
        h.key(Modifiers::COMMAND, Key::A);
        h.frame(vec![Event::Cut], Modifiers::COMMAND | Modifiers::SHIFT);
        assert_eq!(h.note.text, "");
    }

    #[test]
    fn paste_wraps_only_when_the_frame_selection_is_current() {
        let url = "https://example.com";
        let mut h = Harness::new("label");
        h.key(Modifiers::COMMAND, Key::A);
        h.frame(vec![Event::Paste(url.into())], Modifiers::NONE);
        assert_eq!(h.note.text, format!("[label]({url})"));

        let mut h = Harness::new("label");
        h.key(Modifiers::COMMAND, Key::A);
        h.frame(
            vec![Event::Text("new ".into()), Event::Paste(url.into())],
            Modifiers::NONE,
        );
        h.frame(Vec::new(), Modifiers::NONE);
        assert_eq!(h.note.text, format!("new {url}"));
    }

    #[test]
    fn a_paste_never_makes_a_document_too_large_to_open() {
        let most = MAX_EDIT_BYTES as usize;
        assert!(has_room("ab", 0, most - 2) && !has_room("ab", 0, most - 1) && has_room("ab", 1, most - 1));
        // One that already is can shrink.
        assert!(has_room(&"a".repeat(most + 9), 3, 2));
        for rel in ["a.md", "a.txt"] {
            let mut h = Harness::document(rel, "ab");
            h.key(Modifiers::SHIFT, Key::ArrowLeft);
            h.frame(vec![Event::Paste("x".repeat(most))], Modifiers::COMMAND);
            assert!(h.note.text == "ab" && h.out.too_large, "{} bytes", h.note.text.len());
            h.frame(vec![Event::Paste("xy".into())], Modifiers::COMMAND);
            assert!(h.note.text == "axy" && !h.out.too_large);
            // Line breaks grow to the document's.
            let mut h = Harness::document(rel, "a\r\nb");
            h.frame(vec![Event::Paste("x\n".repeat(most / 3 + 1))], Modifiers::COMMAND);
            assert!(h.note.text == "a\r\nb" && h.out.too_large, "{} bytes", h.note.text.len());
        }
    }

    #[test]
    fn source_pastes_fit_the_line_they_go_into() {
        let paste = |note: &str, back: usize, html: &str, text: &str| {
            let mut h = Harness::document("a.md", note);
            for _ in 0..back {
                h.key(Modifiers::NONE, Key::ArrowLeft);
            }
            clipboard::COPIED.set(Some((html.into(), text.into())));
            h.frame(vec![Event::Paste(text.into())], Modifiers::COMMAND);
            h.frame(Vec::new(), Modifiers::NONE);
            h.frame(vec![Event::Text("!".into())], Modifiers::NONE);
            h.note.text
        };
        // A cell keeps its pipes.
        assert_eq!(paste("| a | b |\n| --- | --- |", 20, "<b>x|y</b>", "x|y"), "| a**x\\|y**! | b |\n| --- | --- |");
        // A list takes the place of an empty item.
        let list = "<ol><li>x</li><li>y</li></ol>";
        assert_eq!(paste("- a\n  - \n- b", 4, list, "x\ny"), "- a\n  1. x\n  2. y!\n- b");
    }

    #[test]
    fn source_pastes_write_formatting_as_markdown() {
        let (html, text) = ("<h2>Plan</h2><p>a <b>b</b></p>", "Plan\n\na b");
        let pasted = |rel: &str, note: &str, before: Vec<Event>, modifiers: Modifiers| {
            let mut h = Harness::document(rel, note);
            clipboard::COPIED.set(Some((html.into(), text.into())));
            let events = before.into_iter().chain([Event::Paste(text.into())]).collect();
            h.frame(events, modifiers);
            h.frame(Vec::new(), Modifiers::NONE);
            h.note.text
        };
        let plain = Modifiers::COMMAND | Modifiers::SHIFT;
        assert_eq!(pasted("a.md", "", vec![], Modifiers::COMMAND), "## Plan\n\na **b**");
        assert_eq!(pasted("a.md", "", vec![], plain), text);
        assert_eq!(pasted("a.md", "", vec![Event::Text("x".into())], Modifiers::COMMAND), "x\n## Plan\n\na **b**");
        assert_eq!(pasted("a.md", "x\r\n", vec![], Modifiers::COMMAND), "x\r\n## Plan\r\n\r\na **b**");
        assert_eq!(pasted("a.md", "```\nx", vec![], Modifiers::COMMAND), format!("```\nx{text}"));
        // Only Markdown has a way to write it.
        for rel in ["a.txt", "a.tex", "a.rs"] {
            assert_eq!(pasted(rel, "", vec![], Modifiers::COMMAND), text);
        }
        // A web address links the selection unless it is to be plain.
        let mut h = Harness::new("label");
        h.key(Modifiers::COMMAND, Key::A);
        h.frame(vec![Event::Paste("https://a.b".into())], plain);
        assert_eq!(h.note.text, "https://a.b");
    }

    #[test]
    fn list_continuation_after_batched_typing() {
        let mut h = Harness::new("- buy mil");
        h.frame(
            vec![
                Event::Text("k".into()),
                Event::Key {
                    key: Key::Enter,
                    modifiers: Modifiers::NONE,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                },
            ],
            Modifiers::NONE,
        );
        h.frame(
            vec![Event::Key {
                key: Key::Enter,
                modifiers: Modifiers::NONE,
                physical_key: None,
                pressed: false,
                repeat: false,
            }],
            Modifiers::NONE,
        );
        assert_eq!(h.note.text, "- buy milk\n- ");
    }
    fn press(key: Key, modifiers: Modifiers) -> Event {
        Event::Key { key, modifiers, physical_key: None, pressed: true, repeat: false }
    }

    #[test]
    fn bold_after_batched_selection_extension() {
        // "make bold", caret at the end. Shift+Left x4 selects "bold", then Cmd+B,
        // all delivered in one (slow) frame.
        let mut h = Harness::new("make bold");
        let mut events: Vec<Event> = (0..4).map(|_| press(Key::ArrowLeft, Modifiers::SHIFT)).collect();
        events.push(press(Key::B, Modifiers::COMMAND));
        h.frame(events, Modifiers::COMMAND);
        h.frame(vec![], Modifiers::NONE);
        assert_eq!(h.note.text, "make **bold**");
    }

    #[test]
    fn tab_after_batched_typing() {
        let mut h = Harness::new("- item");
        h.frame(vec![], Modifiers::NONE); // body has held focus for a frame (focus lock filter active)
        h.frame(vec![Event::Text("s".into()), press(Key::Tab, Modifiers::NONE)], Modifiers::NONE);
        h.frame(vec![], Modifiers::NONE);
        h.frame(vec![], Modifiers::NONE);
        assert_eq!(h.note.text, "  - items");
    }

    #[test]
    fn active_find_match_is_marked_in_galley() {
        let mut h = Harness::new("phi phi phi");
        h.key(Modifiers::COMMAND, Key::F);
        h.frame(vec![Event::Text("phi".into())], Modifiers::NONE);
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.editor.find.active, 1);
        h.frame(vec![], Modifiers::NONE);
        let galley = &h.editor.layout.as_ref().expect("layout").galley;
        let underlined: Vec<_> = galley
            .job
            .sections
            .iter()
            .filter(|s| s.format.underline != egui::Stroke::NONE)
            .map(|s| s.byte_range.start.0..s.byte_range.end.0)
            .collect();
        assert_eq!(underlined, vec![4..7]);
    }

    #[test]
    fn finished_drops_go_in_at_the_caret_on_their_own_lines_with_undo() {
        let mut h = Harness::new("Cells divide");
        h.editor.insert_image("![a](N.assets/a.png)".into(), None);
        h.editor.insert_image("![b](N.assets/b.png)".into(), None);
        h.frame(vec![], Modifiers::NONE);
        assert_eq!(h.note.text, "Cells divide\n![a](N.assets/a.png)\n![b](N.assets/b.png)\n");
        assert!(h.out.changed && h.note.last_edit.is_some());
        // Each picture is one undo step.
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "Cells divide\n![a](N.assets/a.png)\n");
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "Cells divide");
        h.key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
        h.key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
        assert_eq!(h.note.text, "Cells divide\n![a](N.assets/a.png)\n![b](N.assets/b.png)\n");
        // Typing goes on below the pictures.
        let end = h.note.text.chars().count();
        jump_to(&mut h.editor, end);
        h.frame(vec![], Modifiers::NONE);
        h.frame(vec![Event::Text("More".into())], Modifiers::NONE);
        assert!(h.note.text.ends_with("![b](N.assets/b.png)\nMore"), "{}", h.note.text);
    }

    #[test]
    fn pictures_dropped_in_turn_keep_the_blank_line_below_them() {
        let text = "Pictures go here:\n\nThe end.";
        let mut h = Harness::new(text);
        jump_to(&mut h.editor, "Pictures go here:".len());
        h.frame(vec![], Modifiers::NONE);
        // Two drops, each finished before the next arrived.
        for markup in ["![a](N.assets/a.png)", "![b](N.assets/b.png)"] {
            h.editor.insert_image(markup.into(), None);
            h.frame(vec![], Modifiers::NONE);
        }
        assert_eq!(h.note.text, "Pictures go here:\n![a](N.assets/a.png)\n![b](N.assets/b.png)\n\nThe end.");
    }

    #[test]
    fn a_found_file_relinks_the_image_it_was_found_for() {
        let mut h = Harness::new("![a](gone.png)\ntext ![b](gone.png)\n");
        let near = h.note.text.rfind("![b]").unwrap();
        h.editor.relink_image(Relink { dest: "gone.png".into(), near, mark: None }, "<found it.png>".into());
        h.frame(vec![], Modifiers::NONE);
        assert_eq!(h.note.text, "![a](gone.png)\ntext ![b](<found it.png>)\n");
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "![a](gone.png)\ntext ![b](gone.png)\n");
    }

    #[test]
    fn dropped_files_go_where_they_were_dropped_even_after_typing_elsewhere() {
        let mut h = Harness::new("Intro\nEnd");
        jump_to(&mut h.editor, 5);
        h.frame(vec![], Modifiers::NONE);
        let file = |p: &str| egui::DroppedFile { path: Some(PathBuf::from(p)), ..Default::default() };
        h.frame_dropping(vec![], Modifiers::NONE, vec![file("/a/one.png"), file("/a/two.png")]);
        let mark = h.out.drop_mark;
        assert!(mark.is_some());
        // While the files copy, the caret moves to the end and typing goes on there.
        jump_to(&mut h.editor, 9);
        h.frame(vec![], Modifiers::NONE);
        h.frame(vec![Event::Text(" here".into())], Modifiers::NONE);
        assert_eq!(h.note.text, "Intro\nEnd here");
        h.editor.insert_image("![one](N.assets/one.png)".into(), mark);
        h.editor.insert_image("![two](N.assets/two.png)".into(), mark);
        h.frame(vec![], Modifiers::NONE);
        assert_eq!(h.note.text, "Intro\n![one](N.assets/one.png)\n![two](N.assets/two.png)\nEnd here");
        // The caret stayed after what was typed.
        assert_eq!(h.editor.selection, 64..64);
        assert!(h.editor.marks.get(mark.unwrap()).is_none(), "the mark goes with its last file");
    }

    #[test]
    fn a_found_file_follows_its_image_and_skips_one_deleted_meanwhile() {
        let text = "![a](gone.png)\n![b](gone.png)\n";
        let mut h = Harness::new(text);
        // "Find it" on the second image: the editor marks its place.
        let near = text.rfind("![b]").unwrap();
        let request = Request::Locate(Relink { dest: "gone.png".into(), near, mark: None });
        let Request::Locate(relink) = super::mark_image_request(&mut h.editor, &h.note, request) else { panic!() };
        // Text typed above it moves it down.
        jump_to(&mut h.editor, 0);
        h.frame(vec![], Modifiers::NONE);
        h.frame(vec![Event::Text("Top\n".into())], Modifiers::NONE);
        h.editor.relink_image(relink.clone(), "found.png".into());
        h.frame(vec![], Modifiers::NONE);
        assert_eq!(h.note.text, "Top\n![a](gone.png)\n![b](found.png)\n");
        assert_eq!(h.out.missed, 0);
        // Deleted while its file was copied: nothing else is relinked.
        let mut h = Harness::new(text);
        let request = Request::Locate(Relink { dest: "gone.png".into(), near, mark: None });
        let Request::Locate(relink) = super::mark_image_request(&mut h.editor, &h.note, request) else { panic!() };
        h.note.text.replace_range(near.., "");
        h.frame(vec![], Modifiers::NONE);
        h.editor.relink_image(relink, "found.png".into());
        h.frame(vec![], Modifiers::NONE);
        assert_eq!(h.note.text, "![a](gone.png)\n");
        assert_eq!(h.out.missed, 1);
    }

    /// "Find it" on the image whose link is `dest`, nearest `near`.
    fn locate(h: &mut Harness, dest: &str, near: usize) -> Relink {
        let request = Request::Locate(Relink { dest: dest.into(), near, mark: None });
        let Request::Locate(relink) = super::mark_image_request(&mut h.editor, &h.note, request) else { panic!() };
        assert!(relink.mark.is_some());
        relink
    }

    /// As `locate`, with the file chooser returning a file.
    fn choose(h: &mut Harness, dest: &str, near: usize) -> Relink {
        let relink = locate(h, dest, near);
        h.editor.chosen(relink.mark);
        relink
    }

    #[test]
    fn a_found_file_never_writes_over_a_link_changed_meanwhile() {
        let text = "![a](gone.png)\n![a](other.png)\n";
        // The user retyped the link while the file was copied: theirs stays.
        let mut h = Harness::new(text);
        let relink = locate(&mut h, "gone.png", 0);
        h.note.text = text.replace("gone.png", "mine.png");
        h.frame(vec![], Modifiers::NONE);
        h.editor.relink_image(relink, "found.png".into());
        h.frame(vec![], Modifiers::NONE);
        assert_eq!((h.note.text.as_str(), h.out.missed), ("![a](mine.png)\n![a](other.png)\n", 1));
        // Two files chosen in turn: the later choice goes in whichever
        // finishes first, and the earlier one is no mistake to report.
        for later_first in [false, true] {
            let mut h = Harness::new(text);
            let (first, second) = (choose(&mut h, "gone.png", 0), choose(&mut h, "gone.png", 0));
            let mut done = [(first, "first.png"), (second, "second.png")];
            if later_first {
                done.reverse();
            }
            for (relink, dest) in done {
                h.editor.relink_image(relink, dest.into());
                h.frame(vec![], Modifiers::NONE);
                assert_eq!(h.out.missed, 0, "later first: {later_first}");
            }
            assert_eq!(h.note.text, "![a](second.png)\n![a](other.png)\n", "later first: {later_first}");
            assert!(h.editor.superseded.is_empty());
        }
        // A later choice that fails takes the earlier one with it.
        let mut h = Harness::new(text);
        let (first, second) = (choose(&mut h, "gone.png", 0), choose(&mut h, "gone.png", 0));
        h.editor.release_mark(second.mark);
        h.editor.relink_image(first, "first.png".into());
        h.frame(vec![], Modifiers::NONE);
        assert_eq!((h.note.text.as_str(), h.out.missed), (text, 0));
        assert!(h.editor.superseded.is_empty());
        // The earlier choice goes in while the chooser is still open: the
        // file chosen then still replaces it, and closing the chooser
        // without one keeps it.
        for cancel in [false, true] {
            let mut h = Harness::new(text);
            let first = choose(&mut h, "gone.png", 0);
            let open = locate(&mut h, "gone.png", 0);
            h.editor.relink_image(first, "first.png".into());
            h.frame(vec![], Modifiers::NONE);
            assert_eq!(h.note.text, "![a](first.png)\n![a](other.png)\n");
            if cancel {
                h.editor.release_mark(open.mark);
            } else {
                h.editor.chosen(open.mark);
                h.editor.relink_image(open, "second.png".into());
                h.frame(vec![], Modifiers::NONE);
            }
            let want = if cancel { "first.png" } else { "second.png" };
            assert_eq!((h.note.text.as_str(), h.out.missed), (format!("![a]({want})\n![a](other.png)\n").as_str(), 0));
            assert!(h.editor.superseded.is_empty() && h.editor.choosing.is_empty(), "cancel: {cancel}");
        }
        // A chooser closed without a file replaces nothing: the earlier
        // choice still goes in.
        let mut h = Harness::new(text);
        let first = choose(&mut h, "gone.png", 0);
        let cancelled = locate(&mut h, "gone.png", 0);
        h.editor.release_mark(cancelled.mark);
        h.editor.relink_image(first, "first.png".into());
        h.frame(vec![], Modifiers::NONE);
        assert_eq!((h.note.text.as_str(), h.out.missed), ("![a](first.png)\n![a](other.png)\n", 0));
        assert!(h.editor.superseded.is_empty() && h.editor.choosing.is_empty());
        // A request whose mark is gone (its note was opened again) never
        // guesses the image by its destination.
        let mut h = Harness::new(text);
        let relink = choose(&mut h, "gone.png", 0);
        h.editor.on_note_opened();
        assert!(!h.editor.has_mark(relink.mark.unwrap()));
        h.editor.relink_image(relink, "found.png".into());
        h.frame(vec![], Modifiers::NONE);
        assert_eq!((h.note.text.as_str(), h.out.missed), (text, 1));
        // Its line deleted: the next line, which starts the same, isn't
        // taken for it.
        let mut h = Harness::new(text);
        let relink = locate(&mut h, "gone.png", 0);
        h.note.text = "![a](other.png)\n".into();
        h.frame(vec![], Modifiers::NONE);
        h.editor.relink_image(relink, "found.png".into());
        h.frame(vec![], Modifiers::NONE);
        assert_eq!((h.note.text.as_str(), h.out.missed), ("![a](other.png)\n", 1));
        // A move rewriting the link keeps it: the found file still goes in.
        let mut h = Harness::new(text);
        let relink = locate(&mut h, "gone.png", 0);
        let edits = [links::Edit { range: 5..13, text: "../gone.png".into() }];
        let after = links::apply(text, &edits);
        h.note.text = after.clone();
        h.editor.text_replaced(0..0, text, &edits, &after);
        h.editor.relink_image(relink, "../found.png".into());
        h.frame(vec![], Modifiers::NONE);
        assert_eq!((h.note.text.as_str(), h.out.missed), ("![a](../found.png)\n![a](other.png)\n", 0));
    }

    #[test]
    fn a_rewrite_from_outside_keeps_the_caret_on_its_character_while_typing() {
        let text = "![a](N.assets/a.png) one\ntwo";
        let mut h = Harness::new(text);
        jump_to(&mut h.editor, 22);
        h.frame(vec![], Modifiers::NONE);
        assert!(h.editor.focused);
        let edits = [links::Edit { range: 5..13, text: "Moved.assets".into() }];
        let after = links::apply(text, &edits);
        h.note.text = after.clone();
        h.editor.text_replaced(26..26, text, &edits, &after);
        h.frame(vec![], Modifiers::NONE);
        assert!(h.editor.focused);
        assert_eq!(h.editor.selection(), 26..26);
        h.frame(vec![Event::Text("x".into())], Modifiers::NONE);
        assert_eq!(h.note.text, "![a](Moved.assets/a.png) oxne\ntwo");
    }

    #[test]
    fn a_rewrite_right_after_typing_keeps_drop_points_in_place() {
        let text = "# N\n![a](N.assets/a.png)\n\u{4e2d}";
        let mut h = Harness::new(text);
        jump_to(&mut h.editor, text.chars().count());
        h.frame(vec![], Modifiers::NONE);
        let file = egui::DroppedFile { path: Some(PathBuf::from("/a/b.png")), ..Default::default() };
        h.frame_dropping(vec![], Modifiers::NONE, vec![file]);
        let mark = h.out.drop_mark;
        // Typed before a rename that rewrote the links, with no frame between.
        h.note.text.insert(2, '\u{e9}');
        let before = h.note.text.clone();
        let moved = [("N.assets".to_owned(), "\u{e9}N.assets".to_owned())];
        let edits = links::rewrite(&before, &links::Move { from: "N.md", to: "\u{e9}N.md", moved: &moved });
        let after = links::apply(&before, &edits);
        h.note.text = after.clone();
        h.editor.text_replaced(0..0, &before, &edits, &after);
        h.editor.insert_image("![b](\u{e9}N.assets/b.png)".into(), mark);
        h.frame(vec![], Modifiers::NONE);
        assert_eq!(h.note.text, "# \u{e9}N\n![a](\u{e9}N.assets/a.png)\n\u{4e2d}\n![b](\u{e9}N.assets/b.png)\n");
    }

    #[test]
    fn pictures_waiting_to_go_in_follow_their_note_when_it_moves() {
        let mut h = Harness::new("Text\n");
        jump_to(&mut h.editor, 5);
        h.frame(vec![], Modifiers::NONE);
        h.editor.insert_image("![p](../Attachments/p.png)".into(), None);
        h.editor.insert_image("![a](Cells.assets/a.png)".into(), None);
        let moved = [("Bio/Cells.assets".to_owned(), "Bio/Lab/Cells.assets".to_owned()), ("Bio/Cells.md".to_owned(), "Bio/Lab/Cells.md".to_owned())];
        h.editor.note_moved("Bio/Cells.md", "Bio/Lab/Cells.md", &moved);
        h.frame(vec![], Modifiers::NONE);
        assert_eq!(h.note.text, "Text\n![p](../../Attachments/p.png)\n![a](Cells.assets/a.png)\n");
    }

    #[test]
    fn the_note_takes_dropped_files_but_leaves_calendar_files_to_the_calendar() {
        let mut h = Harness::new("x");
        let file = |p: &str| egui::DroppedFile { path: Some(PathBuf::from(p)), ..Default::default() };
        h.frame_dropping(vec![], Modifiers::NONE, vec![file("/a/photo.png"), file("/a/cal.ics"), file("/a/notes.txt")]);
        assert_eq!(h.out.dropped, [PathBuf::from("/a/photo.png"), PathBuf::from("/a/notes.txt")]);
        assert_eq!(h.left.iter().filter_map(|f| f.path.clone()).collect::<Vec<_>>(), [PathBuf::from("/a/cal.ics")]);
        // Nothing is inserted until a copy finishes.
        assert_eq!(h.note.text, "x");
    }

    #[test]
    fn a_drop_inside_repeated_letters_stays_between_the_same_ones() {
        let mut h = Harness::new("aaaa");
        jump_to(&mut h.editor, 2);
        h.frame(vec![], Modifiers::NONE);
        let file = egui::DroppedFile { path: Some(PathBuf::from("/a/one.png")), ..Default::default() };
        h.frame_dropping(vec![], Modifiers::NONE, vec![file]);
        let mark = h.out.drop_mark;
        jump_to(&mut h.editor, 0);
        h.frame(vec![], Modifiers::NONE);
        h.frame(vec![Event::Text("a".into())], Modifiers::NONE);
        assert_eq!(h.note.text, "aaaaa");
        h.editor.insert_image("![one](N.assets/one.png)".into(), mark);
        h.frame(vec![], Modifiers::NONE);
        assert_eq!(h.note.text, "aaa\n![one](N.assets/one.png)\naa");
    }

    #[test]
    fn finished_pictures_still_go_in_when_their_note_is_reloaded() {
        let mut h = Harness::new("Intro\nEnd ![a](gone.png)");
        jump_to(&mut h.editor, 5);
        h.frame(vec![], Modifiers::NONE);
        let file = egui::DroppedFile { path: Some(PathBuf::from("/a/one.png")), ..Default::default() };
        h.frame_dropping(vec![], Modifiers::NONE, vec![file]);
        let mark = h.out.drop_mark;
        let relink = choose(&mut h, "gone.png", 10);
        // Finished in the same pass as a reload (a rename that also changed
        // the note on disk).
        h.editor.insert_image("![one](N.assets/one.png)".into(), mark);
        h.editor.relink_image(relink, "found.png".into());
        h.note.text.push_str("\nMore");
        h.editor.on_note_reloaded();
        h.frame(vec![], Modifiers::NONE);
        assert_eq!(h.note.text, "Intro\n![one](N.assets/one.png)\nEnd ![a](found.png)\nMore");
        assert_eq!(h.out.missed, 0);
    }

    #[test]
    fn pictures_show_and_go_in_only_where_the_text_is_markdown() {
        let root = std::env::temp_dir().join(format!("magnetite-editor-formats-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Plan.assets")).unwrap();
        image::RgbaImage::from_pixel(120, 60, image::Rgba([9, 9, 9, 255])).save(root.join("Plan.assets/wide.png")).unwrap();
        let mut h = Harness::new("![w](Plan.assets/wide.png)\nAfter");
        h.root = root.clone();
        h.note.rel = "Plan.txt".into();
        let file = |p: &str| egui::DroppedFile { path: Some(PathBuf::from(p)), ..Default::default() };
        let settle = |h: &mut Harness| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while placed_image_sizes(&h.editor).first() != Some(&egui::vec2(120.0, 60.0)) && Instant::now() < deadline {
                h.frame(vec![], Modifiers::NONE);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        // Plain text: the link is text, and a drop has no place to go (it is
        // still taken, so the note page can say why).
        h.frame_dropping(vec![], Modifiers::NONE, vec![file("/a/one.png")]);
        assert_eq!(h.out.dropped, [PathBuf::from("/a/one.png")]);
        assert!(h.out.drop_mark.is_none());
        for _ in 0..20 {
            h.frame(vec![], Modifiers::NONE);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(placed_image_sizes(&h.editor).is_empty());
        // A picture finished for it waits while it isn't edited as Markdown.
        h.editor.insert_image("![n](new.png)".into(), None);
        h.frame(vec![], Modifiers::NONE);
        assert_eq!((h.note.text.as_str(), super::pending_inserts(&h.editor).len()), ("![w](Plan.assets/wide.png)\nAfter", 1));
        // Edited as Markdown, the same file shows its picture and takes drops.
        h.settings.markdown_in_text = true;
        h.frame_dropping(vec![], Modifiers::NONE, vec![file("/a/one.png")]);
        assert!(h.out.drop_mark.is_some());
        settle(&mut h);
        assert_eq!(placed_image_sizes(&h.editor).first(), Some(&egui::vec2(120.0, 60.0)));
        assert!(h.note.text.contains("![n](new.png)") && super::pending_inserts(&h.editor).is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pictures_get_room_below_their_line_once_their_size_is_known() {
        let root = std::env::temp_dir().join(format!("magnetite-editor-images-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Math/Calculus.assets")).unwrap();
        image::RgbaImage::from_pixel(120, 60, image::Rgba([9, 9, 9, 255])).save(root.join("Math/Calculus.assets/wide.png")).unwrap();
        let mut h = Harness::new("Limits\n![w](Calculus.assets/wide.png) ![m](Calculus.assets/missing.png)\nAfter");
        h.root = root.clone();
        // The missing one gets a card offering to find it (no longer the
        // taller tile shown while its file is looked at).
        let ready = |sizes: &[egui::Vec2]| sizes.len() == 2 && sizes[0] == egui::vec2(120.0, 60.0) && sizes[1].y == view::CARD_H;
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready(&placed_image_sizes(&h.editor)) && Instant::now() < deadline {
            h.frame(vec![], Modifiers::NONE);
            std::thread::sleep(Duration::from_millis(5));
        }
        let sizes = placed_image_sizes(&h.editor);
        assert!(ready(&sizes), "{sizes:?}");
        // The images belong to this note's folder: another note doesn't reuse them.
        h.note.rel = "Other.md".into();
        h.frame(vec![], Modifiers::NONE);
        let deadline = Instant::now() + Duration::from_secs(10);
        while placed_image_sizes(&h.editor).first() == Some(&egui::vec2(120.0, 60.0)) && Instant::now() < deadline {
            h.frame(vec![], Modifiers::NONE);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_ne!(placed_image_sizes(&h.editor).first(), Some(&egui::vec2(120.0, 60.0)));
        // Links only: no room at all.
        h.note.rel = "Math/Calculus.md".into();
        h.settings.image_display = ImageDisplay::Link;
        h.frame(vec![], Modifiers::NONE);
        assert!(placed_image_sizes(&h.editor).is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn notebook_paper_rules_each_line_and_leaves_the_text_alone() {
        let text = "# Lab report\nThe pendulum swung for a while before it settled down, so the second \
                    trial started late and the timing below is approximate.\n\n| Trial | Result |\n| --- | --- |\n\
                    | 1 | 4.2 s |\n![Pendulum](pendulum.png)\n";
        let mut h = Harness::new(text);
        assert!(h.rules().is_empty(), "off by default");
        h.settings.editor_notebook_paper = true;
        h.frame(vec![], Modifiers::NONE);
        let pitch = h.line_height(16.0);
        let (_, galley) = h.text(text);
        // Every row has its rule, the wrapped one too, and the rules carry
        // on down the page.
        assert_eq!(h.assert_rules_follow_the_text(pitch), galley.rows.len());
        assert!(galley.rows.len() > text.lines().count(), "the long line wraps");
        assert!(*h.rules().last().expect("rules") > 600.0 - 2.0 * pitch);
        let (pos, _) = h.text(text);
        assert!(h.rules()[0] - pos.y > pitch * 1.5, "the heading line is taller");
        // Only drawn: the text, its layout and its saved state are untouched,
        // and typing works as before.
        assert_eq!(h.note.text, text);
        assert_eq!(galley.job.text, text);
        assert!(h.note.last_edit.is_none());
        h.frame(vec![Event::Text("Done.".into())], Modifiers::NONE);
        assert_eq!(h.note.text, format!("{text}Done."));
        h.assert_rules_follow_the_text(pitch);
    }

    #[test]
    fn a_click_while_the_wheel_glides_goes_where_it_was_seen() {
        let text = "some words\n".repeat(80);
        for frames in 1..6 {
            let mut h = Harness::new(&text);
            jump_to(&mut h.editor, 11 * 40);
            (0..60).for_each(|_| h.frame(Vec::new(), Modifiers::NONE));
            let modifiers = Modifiers::NONE;
            let (unit, phase) = (egui::MouseWheelUnit::Point, egui::TouchPhase::Move);
            let pos = egui::pos2(200.0, 300.0);
            let delta = egui::vec2(0.0, 150.0);
            h.frame(vec![Event::PointerMoved(pos), Event::MouseWheel { unit, delta, phase, modifiers }], modifiers);
            (1..frames).for_each(|_| h.frame(Vec::new(), modifiers));
            // The line drawn at the pointer.
            let (at, _) = h.editor.zoomed.char_at(h.editor.layout.as_ref().unwrap().shown(), pos.y).unwrap();
            for pressed in [true, false] {
                h.frame(vec![Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers }], modifiers);
            }
            assert_eq!(h.editor.selection.start / 11, at.index.0 / 11, "after {frames} frames");
        }
    }

    #[test]
    fn notebook_paper_follows_scrolling_zoom_and_font_size() {
        let text: String = (1..=400).map(|n| format!("Line {n}\n")).collect();
        // Opened with the caret at the end, the view scrolls down to it.
        let mut h = Harness::new(&text);
        h.settings.editor_notebook_paper = true;
        let pitch = h.line_height(16.0);
        let mut tops = Vec::new();
        for _ in 0..40 {
            h.frame(vec![], Modifiers::NONE);
            // Only the lines in view are ruled, however long the note.
            let ruled = h.assert_rules_follow_the_text(pitch);
            assert!(ruled < 40, "{ruled} rules for one screen of 400 lines");
            tops.push(h.text("Line 1\n").0.y);
        }
        tops.dedup();
        assert!(tops.len() > 2 && tops.last() < tops.first(), "the text scrolled: {tops:?}");
        h.ctx.set_zoom_factor(1.5);
        h.frame(vec![], Modifiers::NONE);
        h.frame(vec![], Modifiers::NONE);
        h.assert_rules_follow_the_text(h.line_height(16.0));
        h.settings.editor_font_size = 24.0;
        h.frame(vec![], Modifiers::NONE);
        let pitch = h.line_height(24.0);
        assert!(pitch > h.line_height(16.0) * 1.4);
        h.assert_rules_follow_the_text(pitch);
    }

    #[test]
    fn reading_view_paper_puts_each_line_on_a_rule() {
        let text = "# Lab report\nSetup notes.\n\n| Trial | Result |\n| --- | --- |\n| 1 | 4.2 s |\n| 2 | 4.1 s |\n\n\
                    - [ ] Plot the data\n- [x] Weigh the bob\n\n```\nlet g = 9.81;\n```\nSwing: ![Pendulum](pendulum.png)\n---\nEnd.\n";
        let mut h = Harness::new(text);
        h.settings.editor_notebook_paper = true;
        h.key(Modifiers::COMMAND | Modifiers::SHIFT, Key::P);
        assert!(is_reading(&h.editor));
        h.frame(vec![], Modifiers::NONE);
        let rules = h.rules();
        let pitch = h.line_height(16.0);
        let on_rule = |start: &str| {
            let (pos, galley) = h.text(start);
            let bottom = pos.y + galley.rows[0].max_y();
            assert!(rules.iter().any(|y| (y - bottom).abs() <= 1.0), "{start:?} ends at {bottom}, rules {rules:?}");
            bottom
        };
        // The text before a picture has its own rule, the picture its room
        // below it (here the card of a missing file), and the next line its rule.
        for line in ["Lab report", "Trial", "Result", "4.2 s", "2", "Swing:", "End."] {
            on_rule(line);
        }
        // Lines follow one another a line apart, as on paper; a blank line
        // is one ruled line.
        let apart = |a: &str, b: &str| (on_rule(b) - on_rule(a)) / pitch;
        assert!((apart("Plot the data", "Weigh the bob") - 1.0).abs() < 0.05);
        assert!((apart("Setup notes.", "Trial") - 2.0).abs() < 0.05);
        assert!(apart("Swing:", "End.") > 3.0, "the picture has room");
        // A code block covers the paper; no rule runs through its text.
        let (pos, galley) = h.text("let g");
        assert!(!rules.iter().any(|y| (pos.y..pos.y + galley.size().y).contains(y)));
        // Never two rules closer than a line, then blank lines to the bottom.
        assert!(rules.windows(2).all(|w| w[1] - w[0] >= pitch - 1.0), "{rules:?}");
        assert!(*rules.last().expect("rules") > 600.0 - 2.0 * pitch);
        assert_eq!(h.note.text, text);
        assert!(h.note.last_edit.is_none());
    }

    #[test]
    fn text_goes_beside_a_picture_in_the_reading_view() {
        // Until the worker has looked for all the pictures of the note.
        let settle = |h: &mut Harness| {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                h.frame(vec![], Modifiers::NONE);
                let cards = h.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text().contains("gone"))).count();
                if cards == h.note.text.matches("![").count() {
                    break;
                }
                assert!(std::time::Instant::now() < end, "{cards} pictures shown of {:?}", h.note.text);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            h.frame(vec![], Modifiers::NONE);
        };
        let words = "Cells are the smallest unit of life. ".repeat(20);
        let mut h = Harness::new(&format!("![Missing|left](gone.png)\n{words}\n- An item\n> A quote\n\n```\nlet g = 1;\n```\nEnd.\n"));
        h.editor.reading = true;
        settle(&mut h);
        let left = h.text("End.").0.x;
        let (pos, galley) = h.text("Cells are");
        assert!((pos.x - left).abs() < 0.1, "the rows below it start at the edge");
        assert!(galley.rows[0].pos.x > 100.0 && galley.rows.last().unwrap().pos.x == 0.0);
        assert!(galley.rows.iter().all(|r| r.pos.x + r.size.x <= 800.0));
        // With the setting off it is on a line of its own.
        h.settings.image_beside = false;
        settle(&mut h);
        assert!(h.text("Cells are").1.rows.iter().all(|r| r.pos.x == 0.0));
        // An item's mark goes beside its own picture.
        let mut h = Harness::new("1. ![Missing|left](gone.png) Words\n");
        h.editor.reading = true;
        settle(&mut h);
        let (words, mark) = (h.text(" Words").1.rows[0].pos.x, h.text("1.").0.x);
        assert!(words > 100.0 && mark > 100.0, "{words} {mark}");
        // A picture without a side before it still shows.
        let mut h = Harness::new("- ![One](gone1.png) ![Two|left](gone2.png) Words\n");
        h.editor.reading = true;
        settle(&mut h);
        // Text on the line of a picture that leaves no room goes below it.
        let mut h = Harness::new("![One|left](gone.png) ![Two|right](gone.png) Words that are beside nothing\n");
        h.editor.reading = true;
        settle(&mut h);
        assert_eq!(h.text("  Words").1.rows.len(), 1);
        // Only a picture and code: the code goes below the picture.
        let mut h = Harness::new("Start\n![Missing|right](gone.png)\n```\nlet g = 1;\n```\n![Missing|left](gone.png)\n- An item\nEnd.\n");
        h.editor.reading = true;
        settle(&mut h);
        let start = h.text("Start").0;
        assert!(h.text("let g").0.y - start.y > 60.0);
        assert!(h.text("An item").1.rows[0].pos.x > 100.0 && h.text("End.").1.rows[0].pos.x > 100.0);
        assert!(h.text("End.").0.y - h.text("An item").0.y < 40.0);
    }

    #[test]
    fn notebook_paper_stays_on_the_page_beside_a_panel() {
        for reading in [false, true] {
            let mut h = Harness::new("# Title\nA line.\n");
            h.side_panel = Some(200.0);
            h.settings.editor_notebook_paper = true;
            if reading {
                h.key(Modifiers::COMMAND | Modifiers::SHIFT, Key::P);
            }
            h.frame(vec![], Modifiers::NONE);
            let lines = h.rule_lines();
            assert!(!lines.is_empty());
            // The page ends where the panel begins; the panel stays plain.
            let page_end = 800.0 - 200.0;
            assert!(lines.iter().all(|[a, b]| a.x >= 0.0 && b.x <= page_end), "reading {reading}: {lines:?}");
            assert!(lines.iter().all(|[_, b]| b.x > page_end - 40.0), "rules reach across the page");
        }
    }
}
