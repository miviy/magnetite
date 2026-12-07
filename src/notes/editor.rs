//! The edit and reading surfaces share a single buffer: the document's text
//! exactly as it is on disk. Its format decides the markup shown, the tools
//! and what Enter, Tab, pasting and clicking do. Markdown is written either
//! formatted (the note edited as it reads, see [`formatted`]) or as its
//! source in one text field, like every other format.
mod find;
mod formatted;
mod images;
mod suggest;
mod toolbar;

use std::{fmt::Write, ops::Range, path::PathBuf, sync::Arc, time::Instant};

use eframe::egui::{
    self,
    text::{CCursor, CCursorRange},
    Align, Id, Key, Modifiers, TextEdit,
};

use super::{
    format::Format,
    latex, lines,
    markdown::{self, commands, Block, List, Style},
    paper,
    store::{hash_str, OpenNote},
};
use crate::customize::Tool;
use crate::model::Settings;
use crate::shortcuts::{Action as Shortcut, Active, Chord, Keymap, Scope};
use find::FindBar;
pub(crate) use suggest::Links;
use toolbar::Action;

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
    stats: WordCount,
    paragraph: Option<ParagraphAtCaret>,
    composing: bool,
    deferred_input: Vec<egui::Event>,
    /// Reading mode was requested while typed input was still queued.
    toggle_after_input: bool,
    rename_after_input: bool,
    /// A toolbar command picked in the note bar, applied by `show`.
    pending: Option<Action>,
    /// A LaTeX document's reading view, rebuilt when its text changes.
    latex_view: Option<(TextKey, latex::Reading)>,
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
            format: self.format,
            reset_scroll: [true; 2],
            ..Self::default()
        };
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

/// Identifies one state of the open note's text without hashing it.
type TextKey = (u64, Option<Instant>, usize);

/// Avoid traversing from the start of a long note on hover-only repaints.
struct ParagraphAtCaret {
    format: Format,
    cursor: usize,
    edited: Option<Instant>,
    saved_hash: u64,
    level: u8,
}

/// The formatting controls, drawn by the note bar: the chosen `tools` that
/// work in the document's format, as many as fit in `budget` points. The
/// picked command is applied to the text by the next [`show`].
pub(super) fn toolbar(ui: &mut egui::Ui, note: &OpenNote, ed: &mut EditorState, tools: &[Tool], budget: f32, keymap: &Keymap) {
    let level = caret_level(note, ed);
    if let Some(action) = toolbar::show(ui, ed.format, level, tools, budget, keymap) {
        ed.pending = Some(action);
    }
}

/// Draw a toolbar tool's icon as it looks in `format`, for lists of tools
/// outside the toolbar.
pub(crate) fn paint_tool_icon(ui: &egui::Ui, center: egui::Pos2, tool: Tool, format: Format, color: egui::Color32) {
    toolbar::paint_icon(ui, center, tool, format, color);
}

/// Paragraph style of the caret's line, cached until the caret or text changes.
fn caret_level(note: &OpenNote, ed: &mut EditorState) -> u8 {
    let cursor = ed.selection.end;
    let format = ed.format;
    let current = ed.paragraph.as_ref().filter(|p| {
        p.format == format && p.cursor == cursor && p.edited == note.last_edit && p.saved_hash == note.saved_hash
    });
    match current {
        Some(p) => p.level,
        None => {
            let level = format.style_of(commands::current_line(&note.text, cursor));
            ed.paragraph = Some(ParagraphAtCaret { format, cursor, edited: note.last_edit, saved_hash: note.saved_hash, level });
            level
        }
    }
}

struct LayoutCache {
    format: Format,
    style: Style,
    width: f32,
    pixels_per_point: f32,
    system_fonts: bool,
    needle: String,
    active: Option<usize>,
    /// The link index generation broken links were marked for.
    links: Option<u64>,
    galley: Arc<egui::Galley>,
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

pub(super) fn toggle_mode(ed: &mut EditorState) {
    // Reading mode has no text field to finish an IME composition in: wait
    // until the composition is committed or cancelled.
    if ed.composing || !ed.format.reading_view() {
        return;
    }
    if !ed.deferred_input.is_empty() || !formatted_idle(ed) {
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
    /// A link to a note that doesn't exist was inserted from the
    /// suggestions: create that note (the destination as written).
    pub create_note: Option<String>,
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
    system_fonts: bool,
    search: (&str, Option<usize>),
    editing: bool,
    broken: BrokenLinks,
) -> Arc<egui::Galley> {
    let (needle, active) = search;
    let (links, broken) = broken;
    let pixels_per_point = ui.ctx().pixels_per_point();
    if let Some(c) = cache {
        if c.format == format
            && c.style == style
            && c.width == width
            && c.system_fonts == system_fonts
            && c.pixels_per_point == pixels_per_point
            && c.needle == needle
            && c.active == active
            && c.links == links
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
    let mut job = format.highlight(text, style, &hits, active, broken);
    job.wrap.max_width = width;
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    *cache = Some(LayoutCache {
        format,
        style,
        system_fonts,
        width,
        pixels_per_point,
        needle: needle.to_owned(),
        active,
        links,
        galley: Arc::clone(&galley),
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

const MD_CODE_BLOCK: &str = "```\ncode\n```";
const MD_TABLE: &str = "| Column 1 | Column 2 | Column 3 |\n| --- | --- | --- |\n|  |  |  |\n|  |  |  |";

/// Apply a command in the document's own syntax. A tool the format doesn't
/// have changes nothing.
fn format_action(format: Format, action: Action, text: &mut String, selection: Range<usize>) -> Range<usize> {
    use commands::Lines;
    match action {
        Action::Case(case) => lines::change_case(text, selection, case),
        Action::Tab => lines::tab(text, selection, format.indent()),
        Action::Heading(n) => match format {
            Format::Markdown => commands::format_lines(text, selection, Lines::Heading(n.min(6))),
            Format::Latex => latex::set_section(text, selection, n.min(4)),
            _ => selection,
        },
        Action::Tool(tool) if !format.allows(tool) => selection,
        Action::Tool(tool) => match (format, tool) {
            (_, Tool::Date) => commands::insert_text(text, selection, &crate::model::today().format("%b %-d, %Y").to_string()),
            (_, Tool::Time) => commands::insert_text(text, selection, &crate::model::now().format("%-I:%M %p").to_string()),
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
                Tool::CodeBlock => commands::insert_block(text, selection, MD_CODE_BLOCK),
                Tool::Divider => commands::insert_block(text, selection, "---"),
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
    }
}

/// Write the link destination picked from the suggestions.
fn insert_pick(ctx: &egui::Context, id: Id, note: &mut OpenNote, ed: &mut EditorState, pick: suggest::Pick, output: &mut EditorOutput) -> usize {
    checkpoint(ctx, id, &note.text, &ed.selection);
    let caret = suggest::insert_link(&mut note.text, pick.start, ed.selection.end.max(pick.start), &pick.insert);
    ed.selection = caret..caret;
    output.changed = true;
    if pick.create {
        output.create_note = Some(pick.insert);
    }
    caret
}

/// `keymap` and `active`: the shortcuts in effect and where they work this
/// frame; the editor takes the keys of its own actions and the note's.
/// `links`: the other notes, for link suggestions and marking broken links.
/// `resolve` finds a picture link's file inside the notes folder.
#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut egui::Ui,
    note: &mut OpenNote,
    ed: &mut EditorState,
    settings: &Settings,
    keymap: &Keymap,
    active: Active,
    palette_open: bool,
    links: Option<Links>,
    resolve: &dyn Fn(&str) -> Option<PathBuf>,
) -> EditorOutput {
    let id = ui.make_persistent_id("markdown_body");
    sync(ed, note, settings);
    let format = ed.format;
    let markdown = format == Format::Markdown;
    // Only Markdown is edited formatted; other formats show their source.
    let formatted = markdown && !settings.editor_markdown;
    if ed.formatted_mode != Some(formatted) {
        // Input the formatted editor hasn't written (an unfinished input
        // method composition) is dropped, never written in a later frame.
        ed.rich.reset_history();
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
        ed.reset_widget = false;
    }
    let body_focused = if formatted { ed.focused && !is_reading(ed) } else { ui.memory(|m| m.has_focus(id)) };
    if formatted && body_focused {
        // Typing queued last frame comes first, as in source editing.
        ed.rich.replay(ui);
    }
    // Whether the editor's own shortcuts apply follows this frame's focus.
    let active = Active {
        editor: active.note && body_focused && !is_reading(ed),
        editor_unavailable: format.tool_set().complement(),
        typing: active.typing || body_focused,
        ..active
    };
    let mut output = EditorOutput::default();
    let mut scroll_to = ed.jump.take();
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
    if !is_reading(ed) && ed.find.open && consume(ui, Modifiers::NONE, Key::Escape) {
        ed.find.open = false;
        ed.focus_body = true;
    }
    if body_focused && !is_reading(ed) && !formatted {
        order_editor_input(ui, &mut ed.deferred_input, keymap);
    }
    // A rename queued behind an edit is replayed through order_editor_input
    // before the title can take focus away from the body.
    if ui.input_mut(|i| keymap.take(i, active, |a| a == Shortcut::RenameNote)).is_some() {
        ed.rename_after_input = true;
    }
    if formatted && !is_reading(ed) {
        formatted::show(ui, note, ed, settings, keymap, active, palette_open, links, resolve, scroll_to, &mut output);
        finish(ui, note, ed, &mut output);
        return output;
    }
    ed.find.visible_only = false;
    let style = Style::from_ui(ui, settings);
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
            }
            if !ime_event && !ed.composing {
                // The open suggestions take Up, Down, Enter, Tab and Escape.
                if let Some(pick) = ed.links.keys(ui) {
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
                    let selection = ed.selection.clone();
                    let continue_lists = settings.editor_continue_lists;
                    let entered = match format {
                        Format::Markdown => {
                            // Markdown keeps its own newlines; Windows line endings stay.
                            let crlf = commands::current_line(&note.text, selection.start).ends_with('\r');
                            let mut before = Some(before);
                            let mut edit = |original: &str| {
                                if let Some(f) = before.take() {
                                    f(original);
                                }
                            };
                            commands::enter(&mut note.text, selection.clone(), continue_lists, &mut edit)
                                .or_else(|| crlf.then(|| lines::enter(&mut note.text, selection, false, &mut edit)).flatten())
                        }
                        Format::Latex => latex::enter(&mut note.text, selection, continue_lists, before),
                        _ => lines::enter(&mut note.text, selection, true, before),
                    };
                    if let Some(selection) = entered {
                        consume(ui, Modifiers::NONE, Key::Enter);
                        ed.selection = selection;
                        scroll_to = Some(ed.selection.end);
                        output.changed = true;
                    }
                }
                if !ed.selection.is_empty() && matches!(format, Format::Markdown | Format::Latex) {
                    ui.input_mut(|i| {
                        for event in &mut i.events {
                            if let egui::Event::Paste(url) = event {
                                if commands::is_web_url(url) {
                                    let selected = &note.text
                                        [commands::byte_range(&note.text, ed.selection.clone())];
                                    *url = if markdown { commands::link_markup(selected, url) } else { latex::href(selected, url) };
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
        // A suggestion clicked last frame (the click took focus from the text).
        if let Some(pick) = ed.links.take_click() {
            scroll_to = Some(insert_pick(ui.ctx(), id, note, ed, pick, &mut output));
            ed.focus_body = true;
        }

        if let Some(action) = action {
            checkpoint(ui.ctx(), id, &note.text, &ed.selection);
            let before = hash_str(&note.text);
            ed.selection = format_action(format, action, &mut note.text, ed.selection.clone());
            output.changed |= before != hash_str(&note.text);
            scroll_to = Some(ed.selection.end);
            ed.focus_body = true;
        }
        if ed.find.open {
            let ctx = ui.ctx().clone();
            let result = ed.find.show(ui, &mut note.text, |original| {
                checkpoint(&ctx, id, original, &ed.selection)
            });
            output.changed |= result.changed;
            if let Some(selection) = result.select {
                scroll_to = Some(selection.start);
                ed.selection = selection;
            }
            if !ed.find.open {
                ed.focus_body = true;
            }
        }
        if std::mem::take(&mut ed.reselect) || scroll_to.is_some() {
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

    let reading = is_reading(ed);
    let scroll_id = if reading { "reading" } else { "writing" };
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt(scroll_id)
        .auto_shrink([false, false]);
    if std::mem::take(&mut ed.reset_scroll[usize::from(reading)]) || note.text.is_empty() {
        scroll = scroll.vertical_scroll_offset(0.0);
    }
    let link_gen = links.map(|l| l.index.generation());
    let cur_rel = note.rel.as_str();
    let broken = |dest: &str| links.is_some_and(|l| l.index.broken(dest, cur_rel));
    scroll.show(ui, |ui| {
        // Keep a margin on both sides of the text (less in a narrow window)
        // and centre the column when the page is wider than the line length.
        let avail = ui.available_width();
        // Notebook paper is ruled across the whole page, margins included.
        let ruled = settings.editor_notebook_paper.then_some(ui.max_rect().x_range());
        let gutter = (avail * 0.05).clamp(8.0, 32.0);
        let width = (avail - 2.0 * gutter).min(settings.editor_max_width).max(1.0);
        ui.add_space(14.0);
        let height = (ui.available_height() - 24.0).max(48.0);
        ui.vertical_centered(|ui| {
            ui.set_max_width(width);
            ui.with_layout(egui::Layout::top_down(Align::Min), |ui| {
                if reading && format == Format::Latex {
                    ed.focused = false;
                    ed.links.close();
                    let key = (note.saved_hash, note.last_edit, note.text.len());
                    if ed.latex_view.as_ref().is_none_or(|(k, _)| *k != key) {
                        ed.latex_view = Some((key, latex::Reading::new(&note.text)));
                    }
                    if let Some((_, view)) = ed.latex_view.as_ref() {
                        let jump = scroll_to.map(|at| view.position(&note.text, at));
                        output.open_link = markdown::render(ui, &view.markdown, style, jump, ruled, &broken).link;
                    }
                    return;
                }
                if reading {
                    ed.focused = false;
                    ed.links.close();
                    let r = markdown::render(ui, &note.text, style, scroll_to, ruled, &broken);
                    if let Some(line) = r.toggle_task {
                        checkpoint(ui.ctx(), id, &note.text, &ed.selection);
                        output.changed |= commands::toggle_task(&mut note.text, line);
                    }
                    output.open_link = r.link;
                    return;
                }
                let needle = if ed.find.open { &ed.find.query } else { "" };
                let editing = ed.focused;
                let mut layouter = |ui: &egui::Ui, b: &dyn egui::TextBuffer, w: f32| {
                    layout(
                        &mut ed.layout,
                        ui,
                        b.as_str(),
                        w,
                        format,
                        style,
                        settings.system_fonts,
                        (needle, ed.find.open.then_some(ed.find.active)),
                        editing,
                        (link_gen, &broken),
                    )
                };
                let font = if format.monospace() {
                    egui::FontId::monospace(settings.editor_font_size)
                } else {
                    egui::FontId::proportional(settings.editor_font_size)
                };
                let rules = ruled.map(|page| (page, paper::reserve(ui)));
                let r = TextEdit::multiline(&mut note.text)
                    .hint_text(format.hint())
                    .id(id)
                    .frame(egui::Frame::NONE)
                    .lock_focus(true)
                    .cursor_at_end(false)
                    .min_size(egui::vec2(0.0, height))
                    .desired_width(width)
                    .font(font)
                    .layouter(&mut layouter)
                    .show(ui);
                if let Some((page, slot)) = rules {
                    paper::under_text(ui, slot, page, r.galley_pos, &r.galley, style.line_height(ui));
                }
                let response = &r.response.response;
                ed.focused = response.has_focus();
                output.changed |= response.changed();
                if let Some(cursor) = r.cursor_range {
                    let range = cursor.as_sorted_char_range();
                    ed.selection = range.start.0..range.end.0;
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
                if let Some(target) = scroll_to {
                    let rect = r
                        .galley
                        .pos_from_cursor(CCursor::new(target))
                        .translate(r.galley_pos.to_vec2());
                    ui.scroll_to_rect(rect, Some(Align::Center));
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
                        } else if let Some(line) = checkbox_at(&note.text, cursor).filter(|_| markdown) {
                            checkpoint(ui.ctx(), id, &note.text, &ed.selection);
                            output.changed |= commands::toggle_task(&mut note.text, line);
                        }
                    }
                }
            });
        });
    });
    finish(ui, note, ed, &mut output);
    output
}

/// What every frame of the editor ends with, in either writing mode.
fn finish(ui: &egui::Ui, note: &mut OpenNote, ed: &mut EditorState, output: &mut EditorOutput) {
    // Provisional composition text is not an edit to save yet: keep pushing
    // the idle autosave out until the composition is committed or cancelled.
    if output.changed || (ed.composing && note.last_edit.is_some()) {
        note.last_edit = Some(Instant::now());
    }
    let idle = ed.deferred_input.is_empty() && formatted_idle(ed) && !ed.composing;
    if ed.toggle_after_input && idle {
        ed.toggle_after_input = false;
        toggle_mode(ed);
        ui.ctx().request_repaint();
    }
    if idle {
        output.rename = std::mem::take(&mut ed.rename_after_input);
    }
}

/// What Tab does here, taking the key press. In Markdown it indents list
/// items (and never replaces a selection that spans lines); in other
/// formats it indents the selected lines or types one level of indentation.
fn tab_action(ui: &egui::Ui, format: Format, text: &str, selection: &Range<usize>) -> Option<Action> {
    if format == Format::Markdown {
        let spans_lines = text[commands::byte_range(text, selection.clone())].contains('\n');
        let list = markdown::classify(commands::current_line(text, selection.start)).kind.list().is_some();
        if !list && !spans_lines {
            return None; // the text field types a tab
        }
    }
    if consume(ui, Modifiers::SHIFT, Key::Tab) {
        Some(Action::Tool(Tool::Outdent))
    } else if consume(ui, Modifiers::NONE, Key::Tab) {
        Some(if format == Format::Markdown { Action::Tool(Tool::Indent) } else { Action::Tab })
    } else {
        None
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
    use super::*;
    use egui::{Context, Event, RawInput};

    struct Harness {
        ctx: Context,
        note: OpenNote,
        editor: EditorState,
        settings: Settings,
        keymap: Keymap,
        links: Option<(crate::notes::links::LinkIndex, crate::notes::store::NoteStore)>,
        /// The last note the editor asked to create.
        created: Option<String>,
        /// What the last frame painted.
        shapes: Vec<egui::epaint::ClippedShape>,
        /// Width of a panel beside the editor, like the heading outline.
        side_panel: Option<f32>,
    }

    impl Harness {
        fn new(text: &str) -> Self {
            Self::document("Math/Calculus.md", text)
        }

        fn document(rel: &str, text: &str) -> Self {
            let ctx = Context::default();
            ctx.set_fonts(crate::theme::fonts(false));
            let mut h = Self {
                ctx,
                note: OpenNote {
                    rel: rel.into(),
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
                links: None,
                created: None,
                shapes: Vec::new(),
                side_panel: None,
            };
            jump_to(&mut h.editor, text.chars().count());
            h.frame(Vec::new(), Modifiers::NONE);
            assert!(h.editor.focused);
            h
        }

        fn frame(&mut self, events: Vec<Event>, modifiers: Modifiers) {
            let input = RawInput {
                events,
                modifiers,
                focused: true,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800., 600.),
                )),
                ..Default::default()
            };
            let output = self.ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    if let Some(width) = self.side_panel {
                        // As the note page does with its heading outline.
                        egui::Panel::right("side").resizable(false).exact_size(width).show(ui, |_| {});
                    }
                    let active = Active { window: true, note: true, ..Default::default() };
                    let links = self.links.as_ref().map(|(index, notes)| Links { index, notes });
                    let out = show(ui, &mut self.note, &mut self.editor, &self.settings, &self.keymap, active, false, links, &|_| None);
                    if out.create_note.is_some() {
                        self.created = out.create_note;
                    }
                });
            });
            self.shapes = output.shapes;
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
            self.ctx.fonts_mut(|f| f.row_height(&egui::FontId::proportional(size)))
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
        let (_, view) = h.editor.latex_view.as_ref().expect("reading view");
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
                    - [ ] Plot the data\n- [x] Weigh the bob\n\n```\nlet g = 9.81;\n```\n![Pendulum](pendulum.png)\n---\nEnd.\n";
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
        for line in ["Lab report", "Trial", "Result", "4.2 s", "2", "Pendulum", "End."] {
            on_rule(line);
        }
        // Lines follow one another a line apart, as on paper; a blank line
        // is one ruled line.
        let apart = |a: &str, b: &str| (on_rule(b) - on_rule(a)) / pitch;
        assert!((apart("Plot the data", "Weigh the bob") - 1.0).abs() < 0.05);
        assert!((apart("Setup notes.", "Trial") - 2.0).abs() < 0.05);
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
