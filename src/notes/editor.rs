//! The edit and reading surfaces share a single plain Markdown buffer.
mod find;
mod toolbar;

use std::{
    fmt::Write,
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
    images::{
        cache::ImageCache,
        links,
        marks::{Gravity, Marks},
        view::{self, Embed, Look, Pictures, Placed, Relink, Request},
    },
    markdown::{self, commands, Block, List, Style},
    store::{hash_str, OpenNote},
};
use crate::model::{ImageDisplay, Settings};
use crate::shortcuts::{Action as Shortcut, Active, Chord, Keymap, Scope};
use find::FindBar;
use toolbar::Action;

pub(super) use super::markdown::outline;

#[derive(Default)]
pub struct EditorState {
    pub focused: bool,
    reading: bool,
    reset_widget: bool,
    selection: Range<usize>,
    jump: Option<usize>,
    focus_body: bool,
    find: FindBar,
    layout: Option<LayoutCache>,
    stats: WordCount,
    paragraph: Option<ParagraphAtCaret>,
    composing: bool,
    deferred_input: Vec<egui::Event>,
    /// Reading mode was requested while typed input was still queued.
    toggle_after_input: bool,
    rename_after_input: bool,
    /// A toolbar command picked in the note bar, applied by `show`.
    pending: Option<Action>,
    /// Scroll to the top on the next frame shown in writing / reading mode.
    /// Set for every opened note, so switching notes starts at the top while
    /// a rename keeps the position. The scroll areas keep stable ids, so
    /// opening notes does not accumulate scroll state.
    reset_scroll: [bool; 2],
    /// Decoded images, kept across notes (each image is dropped when it
    /// hasn't been drawn for a while).
    images: ImageCache,
    /// Image markup to insert (finished drops), in order, each at its
    /// drop's mark (at the caret without one).
    inserts: Vec<(String, Option<u64>)>,
    /// Images to point at another file once it was copied.
    relinks: Vec<(Relink, String)>,
    /// Where files still being copied go, followed through edits.
    marks: Marks,
    caret_line: Option<CaretLine>,
    /// A scroll to this character, repeated for a moment while pictures
    /// above it load and change size: (character, image generation, when).
    settle: Option<(usize, u64, Instant)>,
}

impl EditorState {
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
            reset_scroll: [true; 2],
            images: std::mem::take(&mut self.images),
            ..Self::default()
        };
    }

    /// The open note was reloaded from disk: like opening it, but files
    /// still being copied for it keep their places (followed into the new
    /// text on the next frame).
    pub fn on_note_reloaded(&mut self) {
        let marks = std::mem::take(&mut self.marks);
        self.on_note_opened();
        self.marks = marks;
    }

    /// Insert image markup into the open note on the next frame, at the
    /// drop's `mark` (at the caret without one).
    pub(crate) fn insert_image(&mut self, markup: String, mark: Option<u64>) {
        self.inserts.push((markup, mark));
    }

    /// The open note moved from `from` to `to`, taking along the image
    /// files and folders in `moved` (old, new): rewrite the links of
    /// pictures still waiting to go in, as the note's own links were.
    pub(crate) fn note_moved(&mut self, from: &str, to: &str, moved: &[(String, String)]) {
        let mv = links::Move { from, to, moved };
        for (markup, _) in &mut self.inserts {
            let edits = links::rewrite(markup, &mv);
            *markup = links::apply(markup, &edits);
        }
        // A destination alone is rewritten as the link it will be.
        let follow = |dest: &mut String| {
            let link = format!("![]({dest})");
            let edits = links::rewrite(&link, &mv);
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

    /// Mark the caret of the open note (`text`) as where `files` chosen
    /// files go once copied.
    pub(crate) fn mark_caret(&mut self, text: &str, files: usize) -> u64 {
        self.marks.add(text, commands::byte_at(text, self.selection.end), Gravity::Before, files)
    }

    /// A file for `mark` won't arrive (it failed, or the chooser closed).
    pub(crate) fn release_mark(&mut self, mark: Option<u64>) {
        if let Some(mark) = mark {
            self.marks.release(mark);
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
        self.jump = None;
        self.layout = None;
    }

    pub(crate) fn selection(&self) -> Range<usize> {
        self.selection.clone()
    }

    /// Look at an image file again soon (it was just written).
    pub(crate) fn refresh_image(&mut self, path: &Path) {
        self.images.refresh(path);
    }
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

/// Avoid traversing from the start of a long note on hover-only repaints.
struct ParagraphAtCaret {
    cursor: usize,
    edited: Option<Instant>,
    saved_hash: u64,
    level: u8,
}

/// The formatting controls, drawn by the note bar: the chosen `tools`, as
/// many as fit in `budget` points. The picked command is applied to the text
/// by the next [`show`].
pub(super) fn toolbar(ui: &mut egui::Ui, note: &OpenNote, ed: &mut EditorState, tools: &[crate::customize::Tool], budget: f32, keymap: &Keymap) {
    let level = caret_level(note, ed);
    if let Some(action) = toolbar::show(ui, level, tools, budget, keymap) {
        ed.pending = Some(action);
    }
}

/// Draw a toolbar tool's icon, for lists of tools outside the toolbar.
pub(crate) fn paint_tool_icon(ui: &egui::Ui, center: egui::Pos2, tool: crate::customize::Tool, color: egui::Color32) {
    toolbar::paint_icon(ui, center, tool, color);
}

/// Heading level of the caret's line, cached until the caret or text changes.
fn caret_level(note: &OpenNote, ed: &mut EditorState) -> u8 {
    let cursor = ed.selection.end;
    let current = ed.paragraph.as_ref().filter(|p| {
        p.cursor == cursor && p.edited == note.last_edit && p.saved_hash == note.saved_hash
    });
    let level = match current {
        Some(p) => p.level,
        None => {
            let level = match markdown::paragraph_style(commands::current_line(&note.text, cursor)).kind {
                Block::Heading(n) => n,
                _ => 0,
            };
            ed.paragraph = Some(ParagraphAtCaret { cursor, edited: note.last_edit, saved_hash: note.saved_hash, level });
            level
        }
    };
    level
}

struct LayoutCache {
    style: Style,
    width: f32,
    pixels_per_point: f32,
    system_fonts: bool,
    needle: String,
    active: Option<usize>,
    galley: Arc<egui::Galley>,
    /// The note the text belongs to and the images found in it.
    note: String,
    root: PathBuf,
    embeds: Vec<Embed>,
    gaps: Option<Gaps>,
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
    ed.focus_body = !ed.reading;
}

pub(super) fn is_reading(ed: &EditorState) -> bool {
    ed.reading
}

pub(super) fn toggle_mode(ed: &mut EditorState) {
    // Reading mode has no text field to finish an IME composition in: wait
    // until the composition is committed or cancelled.
    if ed.composing {
        return;
    }
    if !ed.deferred_input.is_empty() {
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
struct WordCount {
    saved_hash: u64,
    last_edit: Option<Instant>,
    label: String,
}

pub(super) fn status_line<'a>(note: &OpenNote, ed: &'a mut EditorState) -> &'a str {
    let stats = &mut ed.stats;
    if stats.label.is_empty() || stats.saved_hash != note.saved_hash || stats.last_edit != note.last_edit {
        let words = note.text.split_whitespace().count();
        stats.label.clear();
        let _ = write!(stats.label, "{words} word{}", if words == 1 { "" } else { "s" });
        stats.saved_hash = note.saved_hash;
        stats.last_edit = note.last_edit;
    }
    &stats.label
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
    /// Image requests the notes UI carries out (open, reveal, relink).
    pub images: Vec<Request>,
}

fn cursors(selection: &Range<usize>) -> CCursorRange {
    CCursorRange::two(CCursor::new(selection.start), CCursor::new(selection.end))
}

fn select(ctx: &egui::Context, id: Id, selection: &Range<usize>) {
    let mut state = TextEdit::load_state(ctx, id).unwrap_or_default();
    state.cursor.set_char_range(Some(cursors(selection)));
    state.store(ctx, id);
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

// The layouter closure passes each input through; grouping them would only
// add a struct built every frame.
#[allow(clippy::too_many_arguments)]
fn layout(
    cache: &mut Option<LayoutCache>,
    ui: &egui::Ui,
    text: &str,
    width: f32,
    style: Style,
    system_fonts: bool,
    search: (&str, Option<usize>),
    editing: bool,
    pics: &mut Pictures<'_>,
) -> Arc<egui::Galley> {
    let base = text_layout(cache, ui, text, width, style, system_fonts, search, editing, pics);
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
#[allow(clippy::too_many_arguments)]
fn text_layout(
    cache: &mut Option<LayoutCache>,
    ui: &egui::Ui,
    text: &str,
    width: f32,
    style: Style,
    system_fonts: bool,
    search: (&str, Option<usize>),
    editing: bool,
    pics: &Pictures<'_>,
) -> Arc<egui::Galley> {
    let (needle, active) = search;
    let pixels_per_point = ui.ctx().pixels_per_point();
    if let Some(c) = cache {
        if c.style == style
            && c.width == width
            && c.system_fonts == system_fonts
            && c.pixels_per_point == pixels_per_point
            && c.needle == needle
            && c.active == active
            && c.note == pics.note
            && c.root == pics.root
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
    let hits = markdown::matches(text, needle);
    let mut job = markdown::highlight(text, style, &hits, active);
    job.wrap.max_width = width;
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    // The images are found again only when the text or the note changed.
    let embeds = match cache.take() {
        Some(c) if c.note == pics.note && c.root == pics.root && c.galley.text() == text => c.embeds,
        _ => view::embeds(text, pics.root, pics.note),
    };
    *cache = Some(LayoutCache {
        style,
        system_fonts,
        width,
        pixels_per_point,
        needle: needle.to_owned(),
        active,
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
/// together, let TextEdit apply the earlier events before running the command.
fn order_editor_input(ui: &egui::Ui, deferred: &mut Vec<egui::Event>, keymap: &Keymap) {
    use egui::Event;
    ui.input_mut(|input| {
        if !deferred.is_empty() {
            input.events.splice(0..0, deferred.drain(..));
        }
        let mut earlier_edit = false;
        for (index, event) in input.events.iter().enumerate() {
            let command = matches!(event, Event::Key { pressed: true, key, modifiers, .. }
                if modifiers.command || (matches!(key, Key::Enter | Key::Tab)
                    && (*modifiers == Modifiers::NONE || *modifiers == Modifiers::SHIFT))
                    || Chord::from_event(*key, *modifiers).is_some_and(|c| keymap.binds(c, &[Scope::Note, Scope::Editor])));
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

fn format_action(action: Action, text: &mut String, selection: Range<usize>) -> Range<usize> {
    match action {
        Action::Inline(marker) => commands::toggle_inline(text, selection, marker),
        Action::Lines(lines) => commands::format_lines(text, selection, lines),
        Action::Link => commands::insert_link(text, selection, None),
        Action::Block(block) => commands::insert_block(text, selection, block),
        Action::Date => {
            let today = crate::model::today().format("%b %-d, %Y").to_string();
            commands::insert_text(text, selection, &today)
        }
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
    checkpoint(ctx, id, &note.text, &ed.selection);
    note.text.replace_range(change.range.clone(), &change.text);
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

/// `root`: the notes folder, which the note's image links are relative to.
/// `keymap` and `active`: the shortcuts in effect and where they work this
/// frame; the editor takes the keys of its own actions and the note's.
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
) -> EditorOutput {
    let id = ui.make_persistent_id("markdown_body");
    if ed.reset_widget {
        // A single slot also releases the previous note's undo data. An undo
        // after switching or externally reloading can never restore another note.
        egui::text_edit::TextEditState::default().store(ui.ctx(), id);
        ed.reset_widget = false;
    }
    ed.images.begin_frame();
    ed.marks.follow(&note.text);
    let area = ui.available_rect_before_wrap();
    let body_focused = ui.memory(|m| m.has_focus(id));
    // Whether the editor's own shortcuts apply follows this frame's focus.
    let active = Active { editor: active.note && body_focused && !ed.reading, typing: active.typing || body_focused, ..active };
    let mut output = EditorOutput { dropped: take_dropped_files(ui), ..EditorOutput::default() };
    if !output.dropped.is_empty() {
        let at = commands::byte_at(&note.text, ed.selection.end);
        output.drop_mark = Some(ed.marks.add(&note.text, at, Gravity::Before, output.dropped.len()));
    }
    let dragging_files = ui.input(|i| i.raw.hovered_files.iter().any(|f| f.path.as_deref().is_none_or(|p| !is_calendar_file(p))));
    let mut scroll_to = ed.jump.take();
    // Finished drops and relinks, in the order they arrived. Never into
    // provisional IME text: they wait for the composition to end.
    if !ed.composing && (!ed.inserts.is_empty() || !ed.relinks.is_empty()) {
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
            let placed = relink.mark.and_then(|m| ed.marks.span(m));
            ed.release_mark(relink.mark);
            // A link edited meanwhile (by hand or by another relink) stays.
            let change = match placed {
                Some((_, true)) => None,
                Some((span, false)) => view::relink_change(&note.text, &relink, Some(span), &dest),
                None => view::relink_change(&note.text, &relink, None, &dest),
            };
            if change.is_some_and(|c| apply_change(ui.ctx(), id, note, ed, &c)) {
                ed.marks.follow(&note.text);
                output.changed = true;
            } else {
                output.missed += 1;
            }
        }
        if output.changed && scroll_to.is_none() {
            select(ui.ctx(), id, &ed.selection);
        }
    }
    // Typing that arrives before the shortcut in this frame (or is still
    // queued from an earlier one) is applied first; then the mode switches.
    let reading_key = ui.input_mut(|i| {
        let (at, _) = keymap.find(&i.events, active, |a| a == Shortcut::ReadingView)?;
        let edits_first = i.events[..at].iter().any(may_change_text_or_selection);
        crate::shortcuts::remove_press(&mut i.events, at);
        Some(edits_first)
    });
    if let Some(edits_first) = reading_key {
        if edits_first && !ed.reading {
            ed.toggle_after_input = true;
        } else {
            // With typing still queued, this only schedules the switch.
            toggle_mode(ed);
            scroll_to = ed.jump.take();
        }
    }
    if !ed.reading && ed.find.open && consume(ui, Modifiers::NONE, Key::Escape) {
        ed.find.open = false;
        ed.focus_body = true;
    }
    if body_focused && !ed.reading {
        order_editor_input(ui, &mut ed.deferred_input, keymap);
    }
    // A rename queued behind an edit is replayed through order_editor_input
    // before the title can take focus away from the body.
    if ui.input_mut(|i| keymap.take(i, active, |a| a == Shortcut::RenameNote)).is_some() {
        ed.rename_after_input = true;
    }
    let style = Style::from_ui(ui, settings);
    if !ed.reading {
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
            }
            if !ime_event && !ed.composing {
                if action.is_none()
                    && ui.input(|i| i.key_pressed(Key::Tab))
                    && markdown::classify(commands::current_line(&note.text, ed.selection.start))
                        .kind
                        .list()
                        .is_some()
                {
                    for (modifiers, op) in [
                        (Modifiers::SHIFT, commands::Lines::Outdent),
                        (Modifiers::NONE, commands::Lines::Indent),
                    ] {
                        if consume(ui, modifiers, Key::Tab) {
                            action = Some(Action::Lines(op));
                            break;
                        }
                    }
                }
                if ui.input(|i| {
                    i.events.iter().any(|e| {
                        matches!(e, egui::Event::Key {
                    pressed: true, key: Key::Enter, modifiers, ..
                } if *modifiers == Modifiers::NONE)
                    })
                }) {
                    if let Some(selection) = commands::enter(
                        &mut note.text, ed.selection.clone(), settings.editor_continue_lists,
                        |original| checkpoint(ui.ctx(), id, original, &ed.selection),
                    ) {
                        consume(ui, Modifiers::NONE, Key::Enter);
                        ed.selection = selection;
                        scroll_to = Some(ed.selection.end);
                        output.changed = true;
                    }
                }
                if !ed.selection.is_empty() {
                    ui.input_mut(|i| {
                        for event in &mut i.events {
                            if let egui::Event::Paste(url) = event {
                                if commands::is_web_url(url) {
                                    let selected = &note.text
                                        [commands::byte_range(&note.text, ed.selection.clone())];
                                    *url = commands::link_markup(selected, url);
                                }
                            }
                            if may_change_text_or_selection(event) {
                                break;
                            }
                        }
                    });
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

        if let Some(action) = action {
            checkpoint(ui.ctx(), id, &note.text, &ed.selection);
            let before = hash_str(&note.text);
            ed.selection = format_action(action, &mut note.text, ed.selection.clone());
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
        if scroll_to.is_some() {
            select(ui.ctx(), id, &ed.selection);
        }
        if std::mem::take(&mut ed.focus_body) {
            ui.memory_mut(|m| m.request_focus(id));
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
    let look = Look::of(settings);
    let accent = crate::theme::accent(settings);
    let warn = crate::theme::palette(ui, settings).warn;
    let mut requests: Vec<Request> = Vec::new();
    let mut caret_rect = None;

    let scroll_id = if ed.reading { "reading" } else { "writing" };
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt(scroll_id)
        .auto_shrink([false, false]);
    if std::mem::take(&mut ed.reset_scroll[usize::from(ed.reading)]) || note.text.is_empty() {
        scroll = scroll.vertical_scroll_offset(0.0);
    }
    scroll.show(ui, |ui| {
        // Keep a margin on both sides of the text (less in a narrow window)
        // and centre the column when the page is wider than the line length.
        let avail = ui.available_width();
        let gutter = (avail * 0.05).clamp(8.0, 32.0);
        let width = (avail - 2.0 * gutter).min(settings.editor_max_width).max(1.0);
        ui.add_space(14.0);
        let height = (ui.available_height() - 24.0).max(48.0);
        ui.vertical_centered(|ui| {
            ui.set_max_width(width);
            ui.with_layout(egui::Layout::top_down(Align::Min), |ui| {
                if ed.reading {
                    ed.focused = false;
                    let mut pics = Pictures { cache: &mut ed.images, root, note: &note.rel, look, accent, warn, caret_line: None, out: Vec::new() };
                    let r = markdown::render(ui, &note.text, style, scroll_to.or(rescroll), Some(&mut pics));
                    requests.append(&mut pics.out);
                    if let Some(line) = r.toggle_task {
                        checkpoint(ui.ctx(), id, &note.text, &ed.selection);
                        output.changed |= commands::toggle_task(&mut note.text, line);
                    }
                    output.open_link = r.link;
                    return;
                }
                let caret = ed.focused.then(|| caret_line(note, ed));
                let needle = if ed.find.open { &ed.find.query } else { "" };
                let editing = ed.focused;
                let mut pics = Pictures { cache: &mut ed.images, root, note: &note.rel, look, accent, warn, caret_line: caret, out: Vec::new() };
                let mut layouter = |ui: &egui::Ui, b: &dyn egui::TextBuffer, w: f32| {
                    layout(
                        &mut ed.layout,
                        ui,
                        b.as_str(),
                        w,
                        style,
                        settings.system_fonts,
                        (needle, ed.find.open.then_some(ed.find.active)),
                        editing,
                        &mut pics,
                    )
                };
                let r = TextEdit::multiline(&mut note.text)
                    .hint_text("Write a note…")
                    .id(id)
                    .frame(egui::Frame::NONE)
                    .lock_focus(true)
                    .cursor_at_end(false)
                    .min_size(egui::vec2(0.0, height))
                    .desired_width(width)
                    .font(egui::FontId::proportional(settings.editor_font_size))
                    .layouter(&mut layouter)
                    .show(ui);
                let response = &r.response.response;
                ed.focused = response.has_focus();
                output.changed |= response.changed();
                if let Some(cursor) = r.cursor_range {
                    let range = cursor.as_sorted_char_range();
                    ed.selection = range.start.0..range.end.0;
                }
                if let Some(target) = scroll_to.or(rescroll) {
                    let rect = r
                        .galley
                        .pos_from_cursor(CCursor::new(target))
                        .translate(r.galley_pos.to_vec2());
                    ui.scroll_to_rect(rect, Some(Align::Center));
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
                if response.clicked() {
                    if let Some(pos) = response
                        .interact_pointer_pos()
                        .filter(|p| r.text_clip_rect.contains(*p))
                    {
                        let cursor = r.galley.cursor_from_pos(pos - r.galley_pos).index.0;
                        if ui.input(|i| i.modifiers.command || i.modifiers.ctrl) {
                            output.open_link = markdown::link_at(&note.text, cursor);
                            // Command-click on an image opens its file.
                            let image = ed.layout.as_ref().and_then(|c| view::embed_at_char(&c.embeds, cursor));
                            if let (None, Some(e)) = (&output.open_link, image) {
                                match &e.file {
                                    Some(file) => pics.out.push(Request::Open(file.clone())),
                                    None => output.open_link = view::link_text(e, &note.text),
                                }
                            }
                        } else if let Some(line) = checkbox_at(&note.text, cursor) {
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
        view::drop_overlay(ui, area, caret_rect.filter(|_| !ed.reading), accent);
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
                if !ed.reading {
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
    // Provisional composition text is not an edit to save yet: keep pushing
    // the idle autosave out until the composition is committed or cancelled.
    if output.changed || (ed.composing && note.last_edit.is_some()) {
        note.last_edit = Some(Instant::now());
    }
    if ed.toggle_after_input && ed.deferred_input.is_empty() && !ed.composing {
        ed.toggle_after_input = false;
        toggle_mode(ed);
        ui.ctx().request_repaint();
    }
    if ed.deferred_input.is_empty() && !ed.composing {
        output.rename = std::mem::take(&mut ed.rename_after_input);
    }
    output
}

/// Sizes of the images laid out in the editor this frame, in order.
#[cfg(test)]
pub(crate) fn placed_image_sizes(ed: &EditorState) -> Vec<egui::Vec2> {
    let Some(c) = ed.layout.as_ref() else { return Vec::new() };
    c.gaps.as_ref().map(|g| g.placed.iter().map(|p| p.rect.size()).collect()).unwrap_or_default()
}

/// Mark the image a request to relink names, so its place is followed
/// through edits while its file is found and copied.
fn mark_image_request(ed: &mut EditorState, note: &OpenNote, request: Request) -> Request {
    let mut mark = |mut relink: Relink| {
        relink.mark = view::relink_span(&note.text, &relink).map(|span| ed.marks.add_span(&note.text, span));
        relink
    };
    match request {
        Request::Locate(relink) => Request::Locate(mark(relink)),
        Request::Use(relink, file) => Request::Use(mark(relink), file),
        Request::CopyIn(relink, file) => Request::CopyIn(mark(relink), file),
        other => other,
    }
}

/// Image relinks waiting for the next frame.
#[cfg(test)]
pub(crate) fn pending_relinks(ed: &EditorState) -> &[(Relink, String)] {
    &ed.relinks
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
    }

    impl Harness {
        fn new(text: &str) -> Self {
            let ctx = Context::default();
            ctx.set_fonts(crate::theme::fonts(false));
            let mut h = Self {
                ctx,
                root: std::env::temp_dir().join("magnetite-editor-tests-no-notes"),
                note: OpenNote {
                    rel: "Math/Calculus.md".into(),
                    text: text.into(),
                    saved_hash: hash_str(text),
                    last_edit: None,
                    disk_mtime: None,
                    checkpoint: None,
                },
                editor: EditorState::default(),
                settings: Settings::default(),
                keymap: Keymap::default(),
                out: EditorOutput::default(),
                left: Vec::new(),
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
            let _ = self.ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let active = Active { window: true, note: true, ..Default::default() };
                    out = show(ui, &mut self.note, &mut self.editor, &self.root, &self.settings, &self.keymap, active, false);
                });
                left = ui.input(|i| i.raw.dropped_files.clone());
            });
            (self.out, self.left) = (out, left);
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
        assert_eq!(h.note.text, format!("new {url}"));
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
        // Two files chosen in turn: the later choice stays even when the
        // earlier one finishes last.
        let mut h = Harness::new(text);
        let (first, second) = (locate(&mut h, "gone.png", 0), locate(&mut h, "gone.png", 0));
        h.editor.relink_image(second, "second.png".into());
        h.frame(vec![], Modifiers::NONE);
        h.editor.relink_image(first, "first.png".into());
        h.frame(vec![], Modifiers::NONE);
        assert_eq!((h.note.text.as_str(), h.out.missed), ("![a](second.png)\n![a](other.png)\n", 1));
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
    fn pictures_get_room_below_their_line_once_their_size_is_known() {
        let root = std::env::temp_dir().join(format!("magnetite-editor-images-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Math/Calculus.assets")).unwrap();
        image::RgbaImage::from_pixel(120, 60, image::Rgba([9, 9, 9, 255])).save(root.join("Math/Calculus.assets/wide.png")).unwrap();
        let mut h = Harness::new("Limits\n![w](Calculus.assets/wide.png) ![m](Calculus.assets/missing.png)\nAfter");
        h.root = root.clone();
        let deadline = Instant::now() + Duration::from_secs(10);
        while placed_image_sizes(&h.editor).first() != Some(&egui::vec2(120.0, 60.0)) && Instant::now() < deadline {
            h.frame(vec![], Modifiers::NONE);
            std::thread::sleep(Duration::from_millis(5));
        }
        let sizes = placed_image_sizes(&h.editor);
        assert_eq!(sizes.first(), Some(&egui::vec2(120.0, 60.0)), "{sizes:?}");
        // The missing one gets a card offering to find it.
        assert_eq!(sizes.len(), 2);
        assert!(sizes[1].y >= 60.0, "{sizes:?}");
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
}
