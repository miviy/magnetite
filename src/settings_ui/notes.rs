//! The Notes page: writing, the note page, code blocks, documents, daily notes, links,
//! pictures, saving, and the formatting toolbar of each kind of document.

use eframe::egui::{self, Key, Modifiers, Response, Ui};

use super::controls::{
    apply_edit, bullet_menu, button, card, choice, group, group_title, margins, number, order_list, percent, row, row_warning,
    section_off, menu, slider, switch_row, text_field, wide_row, ListEdit, Side,
};
use crate::customize::{self, LayoutItem, SidebarLayout, Tool};
use crate::model::{
    clean_notebook_name, CodeBlocks, DrawingSettings, ImageDisplay, ImagePlace, ImageStorage, Settings, CODE_INDENTS, CODE_LANGUAGE_LAST, CODE_SIZE_PCT,
    DEFAULT_DAILY_NOTEBOOK, DRAWING_CANVASES, DRAWING_PAPERS, DRAWING_SHARPNESS, DRAWING_SMOOTHING, IMAGE_MAX_HEIGHT, IMAGE_WIDTH_PCT, LIST_INDENT_PCT, NOTES_RESCAN_QUICK, NOTES_RESCAN_SECS, NOTE_FONT_SIZE,
    NOTE_WIDTH, READING_WPM,
};
use crate::notes::{count::Count, drawing::{Pattern, Rgba}, format::Kind, syntax};
use crate::notes::page::{Margins, PaperMargins, MARGIN, PAPER_MARGIN, ZOOM};
use crate::shortcuts::Chord;

/// The margins of a note's page, for all notes or for one.
pub(super) fn page_margins(ui: &mut Ui, value: &mut Margins) -> Response {
    const PRESETS: [(&str, Margins); 3] = [("Narrow", Margins::NARROW), ("Normal", Margins::NORMAL), ("Wide", Margins::WIDE)];
    const SIDES: [Side<Margins>; 3] = [("Left", |m| &mut m.left), ("Right", |m| &mut m.right), ("Top", |m| &mut m.top)];
    margins(ui, value, &PRESETS, &SIDES, MARGIN)
}

fn paper_margins(ui: &mut Ui, value: &mut PaperMargins) -> Response {
    const PRESETS: [(&str, PaperMargins); 3] =
        [("Narrow", PaperMargins::NARROW), ("Normal", PaperMargins::NORMAL), ("Wide", PaperMargins::WIDE)];
    const SIDES: [Side<PaperMargins>; 4] =
        [("Left", |m| &mut m.left), ("Right", |m| &mut m.right), ("Top", |m| &mut m.top), ("Bottom", |m| &mut m.bottom)];
    margins(ui, value, &PRESETS, &SIDES, PAPER_MARGIN)
}

pub(super) fn page(ui: &mut Ui, s: &mut Settings, d: &Settings) {
    if !s.notes_section {
        section_off(ui, "Notes", &mut s.notes_section);
    }
    group(ui, "Writing", |ui| {
        let help = "Formatted: notes look as they read while you type, like a word processor. \
                    Markdown source: edit the plain Markdown with its symbols. The file is the same either way.";
        row(ui, "Editing", Some(help), &mut s.editor_markdown, d.editor_markdown, |ui, v| {
            menu(ui, v, &[(false, "Formatted", ""), (true, "Markdown source", "")])
        });
        row(ui, "Font size", Some("The size of note text. Headings grow with it."), &mut s.editor_font_size, d.editor_font_size, |ui, v| {
            slider(ui, v, NOTE_FONT_SIZE, " pt", 0.5)
        });
        let help = "The widest the text gets on a wide window, with normal margins. Shorter lines are easier to read.";
        row(ui, "Text column width", Some(help), &mut s.editor_max_width, d.editor_max_width, |ui, v| {
            slider(ui, v, NOTE_WIDTH, " pt", 10.0)
        });
        let help = "The space between the edges of the page and the text. Wider margins make the text narrower. \
                    They shrink in a small window, and a note can have its own.";
        row(ui, "Margins", Some(help), &mut s.note_margins, d.note_margins, page_margins);
        let help = "Makes the note's text, pictures and margins bigger or smaller, and leaves the rest of Magnetite as it is.";
        row(ui, "Document zoom", Some(help), &mut s.note_zoom, d.note_zoom, |ui, v| percent(ui, v, ZOOM));
        let help = if crate::shortcuts::MAC {
            "Pinching on the trackpad, or scrolling with \u{2318} held, zooms the note under the pointer."
        } else {
            "Pinching, or scrolling with Ctrl held, zooms the note under the pointer."
        };
        switch_row(ui, "Pinch or scroll to zoom", Some(help), &mut s.note_zoom_pointer, d.note_zoom_pointer);
        let help = "Rule the page like notebook paper. Only drawn: nothing is added to the note.";
        switch_row(ui, "Notebook paper", Some(help), &mut s.editor_notebook_paper, d.editor_notebook_paper);
        let help = "Markdown you type, like # or - at the start of a line and **bold** or `code` in it, becomes what it stands for. \
                    Undo brings back what you typed. For formatted editing.";
        switch_row(ui, "Format as you type", Some(help), &mut s.editor_format_as_you_type, d.editor_format_as_you_type);
        let help = "With nothing selected, Bold and the other styles change the word you're in. \
                    Off, they are for what you type next. For formatted editing.";
        switch_row(ui, "Format the word at the caret", Some(help), &mut s.editor_format_word, d.editor_format_word);
        let help = "Select all takes the line, table cell or block of code you're in first, and the whole note the second time. \
                    Off, it takes the whole note right away. For formatted editing.";
        switch_row(ui, "Select the line first", Some(help), &mut s.editor_select_line_first, d.editor_select_line_first);
    });
    group(ui, "Lists", |ui| {
        let help = "The bullets of each level of a list. Only drawn: the file keeps plain Markdown bullets.";
        row(ui, "Bullet style", Some(help), &mut s.editor_bullets, d.editor_bullets, bullet_menu);
        row(ui, "List indent", Some("How much further in each level of a list is."), &mut s.editor_list_indent, d.editor_list_indent, |ui, v| {
            slider(ui, v, LIST_INDENT_PCT, "%", 10.0)
        });
        let help = "Finished checklist items are crossed out and dimmed.";
        switch_row(ui, "Cross out finished items", Some(help), &mut s.editor_cross_out, d.editor_cross_out);
        let help = "Enter after a bullet, number or checkbox starts the next one. Enter on an empty one goes out a level, then ends the list.";
        switch_row(ui, "Continue lists on Enter", Some(help), &mut s.editor_continue_lists, d.editor_continue_lists);
    });
    group(ui, "Tables", |ui| {
        let help = "Right-click a cell to put its column left, centred or right. \
                    Off, every column is on the left. What a note already says is kept either way.";
        switch_row(ui, "Column alignment", Some(help), &mut s.editor_align_columns, d.editor_align_columns);
    });
    group(ui, "Formatting", |ui| {
        let keys = |key: Key| Chord::from_event(key, Modifiers::COMMAND | Modifiers::SHIFT).map(|c| c.label()).unwrap_or_default();
        let help = format!(
            "Keeps headings, lists, tables, links and text styles from other apps, or only their text. \
             {} pastes the other way. Pictures become links, and nothing is downloaded.",
            keys(Key::V)
        );
        row(ui, "Paste", Some(&help), &mut s.editor_paste_plain, d.editor_paste_plain, |ui, v| {
            menu(ui, v, &[(false, "Keep formatting", ""), (true, "Plain text only", "")])
        });
        let help = "Text written ==like this== is highlighted, and the toolbar has a Highlight tool. \
                    Off, notes show the signs as written. Your files stay the same either way.";
        switch_row(ui, "Text highlighting", Some(help), &mut s.text_highlighting, d.text_highlighting);
        let help = "Clear formatting takes away bold, italic and other text styles. This also turns headings into normal text.";
        switch_row(ui, "Clear headings", Some(help), &mut s.clear_headings, d.clear_headings);
        let help = "Clear formatting also takes lines out of lists and quotes.";
        switch_row(ui, "Clear lists and quotes", Some(help), &mut s.clear_lists, d.clear_lists);
        let help = "Clear formatting also removes links and keeps their text.";
        switch_row(ui, "Clear links", Some(help), &mut s.clear_links, d.clear_links);
        let help = "The format painter also copies a line's heading or list, when you use it with nothing selected or with whole lines.";
        switch_row(ui, "Paint headings and lists", Some(help), &mut s.paint_lines, d.paint_lines);
    });
    group(ui, "Equations", |ui| {
        let help = "LaTeX between dollar signs, like $x^2$, shows as math in notes, in reading view and on paper. \
                    Amounts like $5 stay as they are. Off, notes show what is typed. The file is the same either way.";
        switch_row(ui, "Show equations", Some(help), &mut s.note_equations, d.note_equations);
        let help = "Shows the equation you're typing in Markdown source under the line. Formatted notes always show it.";
        switch_row(ui, "Preview in Markdown source", Some(help), &mut s.equation_preview, d.equation_preview);
    });
    group(ui, "Note page", |ui| {
        switch_row(ui, "Formatting toolbar", Some("Undo, Redo and the formatting tools above the note."), &mut s.editor_show_toolbar, d.editor_show_toolbar);
        let help = "The note's headings beside it, for jumping around. Shown when the window is wide enough.";
        switch_row(ui, "Heading outline", Some(help), &mut s.editor_show_outline, d.editor_show_outline);
        let help = "The zoom percentage under the note, which opens a menu of sizes. The zoom keys work without it.";
        switch_row(ui, "Zoom control", Some(help), &mut s.editor_show_zoom, d.editor_show_zoom);
        let help = "The notes that link to the open note, and its links that lead nowhere.";
        switch_row(ui, "Linked notes", Some(help), &mut s.editor_show_backlinks, d.editor_show_backlinks);
    });
    word_count(ui, s, d);
    code_blocks(ui, &mut s.code_blocks, &d.code_blocks);
    vim(ui, s, d);
    group(ui, "Documents", |ui| {
        let help = "The format of new notes, notes made from links and, in Markdown or plain text, daily notes \
                    and templates. Any other kind is a click away in the + menu.";
        row(ui, "New notes", Some(help), &mut s.note_format, d.note_format.clone(), |ui, v| {
            let shown = Kind::from_id(v).filter(|k| Kind::NOTES.contains(k)).unwrap_or(Kind::Markdown);
            let mut kind = shown;
            let response = choice(ui, &mut kind, &Kind::NOTES, Kind::label);
            if kind != shown {
                *v = kind.id().to_owned();
            }
            response
        });
        let help = "Edit .txt files with the Markdown tools, styling, outline and reading view. The files stay plain text.";
        switch_row(ui, "Markdown in plain text", Some(help), &mut s.markdown_in_text, d.markdown_in_text);
    });
    group(ui, "Daily notes", |ui| {
        let help = "The notebook \u{201c}Today's note\u{201d} opens and makes notes in. \
                    For one inside another, type both, like School/Daily. \
                    Renaming it here doesn't move notes already made.";
        row(ui, "Notebook", Some(help), &mut s.daily_notebook, d.daily_notebook.clone(), |ui, v| text_field(ui, v, DEFAULT_DAILY_NOTEBOOK));
        match clean_notebook_name(&s.daily_notebook) {
            None => row_warning(ui, &format!("That can't be a notebook name, so \u{201c}{DEFAULT_DAILY_NOTEBOOK}\u{201d} is used.")),
            Some(name) if name.eq_ignore_ascii_case(&s.image_folder) && s.image_storage == ImageStorage::SharedFolder => {
                row_warning(ui, "That is also the shared picture folder. Pick another name to keep pictures and daily notes apart.");
            }
            Some(_) => {}
        }
        let help = "A new daily note lists the open tasks due that day, and those overdue, as checkboxes.";
        switch_row(ui, "Tasks due today", Some(help), &mut s.daily_note_tasks, d.daily_note_tasks);
    });
    group(ui, "Links", |ui| {
        let help = "Typing [[ lists notes and headings to link to.";
        switch_row(ui, "Suggest notes after [[", Some(help), &mut s.link_suggestions, d.link_suggestions);
        let on = s.link_suggestions;
        row(ui, "Suggestions shown", Some("The most notes that list shows at once."), &mut s.link_suggestion_rows, d.link_suggestion_rows, |ui, v| {
            ui.add_enabled_ui(on, |ui| number(ui, v, 3..=15, "", 0.05)).inner.on_disabled_hover_text("Turn on suggestions first")
        });
        let help = "Renaming or moving a note rewrites the links to it in other notes, so they keep working.";
        switch_row(ui, "Update links when notes move", Some(help), &mut s.link_auto_update, d.link_auto_update);
    });
    images(ui, s, d);
    drawing(ui, &mut s.drawing, &d.drawing);
    group(ui, "Printing", |ui| {
        let help = "The blank edges of a printed page. Paper has a fixed size, so these are apart from the margins on screen. \
                    72 pt is an inch, or 25 mm. Most printers can't print right up to the edge.";
        row(ui, "Paper margins", Some(help), &mut s.paper_margins, d.paper_margins, paper_margins);
    });
    group(ui, "Files", |ui| {
        let help = "While you use Notes, how often it looks in your notes folder for notes changed in other apps. \
                    It always looks when you come back to Magnetite, and never wakes Magnetite just to look.";
        row(ui, "Look for outside changes", Some(help), &mut s.notes_rescan_secs, d.notes_rescan_secs, |ui, v| {
            number(ui, v, NOTES_RESCAN_SECS, " s", 0.1)
        });
        if s.notes_rescan_secs < NOTES_RESCAN_QUICK {
            row_warning(ui, "Reads the whole notes folder this often. With many notes this uses noticeable CPU and disk.");
        }
    });
    group(ui, "Trash", |ui| {
        let help = "Permanently deletes notes and folders after this many days in the trash, including those already there. Enter 0 for Never.";
        row(ui, "Auto-delete after", Some(help), &mut s.trash_retention_days, d.trash_retention_days, |ui, v| {
            ui.add(
                egui::DragValue::new(v)
                    .range(0..=3650)
                    .clamp_existing_to_range(false)
                    .speed(0.25)
                    .custom_formatter(|n, _| if n < 0.5 { "Never".into() } else { super::plural_days(n) })
                    .custom_parser(super::parse_days),
            )
        });
    });
    toolbar_tools(ui, s, d);
}

/// The counter under a note, and what it counts.
fn word_count(ui: &mut Ui, s: &mut Settings, d: &Settings) {
    group(ui, "Word count", |ui| {
        let help = "Counts under the note as you write. Click them there to see every count.";
        switch_row(ui, "Word count", Some(help), &mut s.editor_show_word_count, d.editor_show_word_count);
        let help = "What it shows, in this order. Every line with text is a paragraph; Lines counts the blank ones too.";
        let (reset, ()) = wide_row(ui, "Counts shown", Some(help), s.note_counts != d.note_counts, |ui| {
            let mut rows = s.note_counts.items::<Count>();
            let len = rows.len();
            let paint = |ui: &Ui, at: egui::Pos2, c: Count, color: egui::Color32| crate::icons::paint(ui.painter(), at, c.icon(), color);
            if let Some(edit) = order_list(ui, "counts", &rows, len, |c: Count| c.label(), paint) {
                apply_edit(&mut rows, edit);
                s.note_counts = SidebarLayout::from_items(&rows);
            }
        });
        if reset {
            s.note_counts.clone_from(&d.note_counts);
        }
        let help = "While you write, show how much of the note the selected text is, such as 12 of 340 words.";
        switch_row(ui, "Count selected text", Some(help), &mut s.count_selection, d.count_selection);
        let help = "Count Markdown symbols, link addresses and LaTeX commands as text too. Off, only what a reader sees counts.";
        switch_row(ui, "Count formatting symbols", Some(help), &mut s.count_markup, d.count_markup);
        let help = "For the reading time. Most people read 200 to 300 words a minute.";
        row(ui, "Reading speed", Some(help), &mut s.reading_wpm, d.reading_wpm, |ui, v| number(ui, v, READING_WPM, " words/min", 1.0));
    });
}

/// How code blocks look, and what typing in one does.
fn code_blocks(ui: &mut Ui, s: &mut CodeBlocks, d: &CodeBlocks) {
    group(ui, "Code blocks", |ui| {
        let help = "Keywords, strings and comments in colours of the theme, by the block's language. In code files too.";
        switch_row(ui, "Colour code", Some(help), &mut s.highlight, d.highlight);
        let help = "The block's language, a click away from another one, and a button that copies the code.";
        row(ui, "Language and copy button", Some(help), &mut s.bar, d.bar, |ui, v| {
            menu(ui, v, &[(true, "Always shown", ""), (false, "When pointing at the code", "")])
        });
        switch_row(ui, "Line numbers", Some("Beside the code. They are not part of it."), &mut s.line_numbers, d.line_numbers);
        let help = "Lines wider than the page go on below. Off, the code scrolls sideways.";
        switch_row(ui, "Wrap long lines", Some(help), &mut s.wrap, d.wrap);
        row(ui, "Code size", Some("Compared to the note's text."), &mut s.size, d.size, |ui, v| slider(ui, v, CODE_SIZE_PCT, "%", 1.0));
        let help = "What Tab types in code. Automatic follows the code already in the block, then its language.";
        row(ui, "Indent with", Some(help), &mut s.indent, d.indent.clone(), |ui, v| pick_id(ui, v, &CODE_INDENTS));
        let help = "The language a new code block starts with.";
        row(ui, "New code blocks", Some(help), &mut s.language, d.language.clone(), |ui, v| {
            let mut options = vec![(CODE_LANGUAGE_LAST, "Like the one before"), ("", syntax::PLAIN)];
            options.extend(syntax::all().iter().map(|l| (l.id, l.name)));
            pick_id(ui, v, &options)
        });
    });
}

/// A menu of choices saved by id. One this version doesn't know shows as
/// the first, as which it works.
fn pick_id(ui: &mut Ui, value: &mut String, options: &[(&str, &str)]) -> egui::Response {
    let shown = options.iter().position(|(id, _)| id == value).unwrap_or(0);
    let mut at = shown;
    let items: Vec<(usize, &str, &str)> = options.iter().enumerate().map(|(i, (_, label))| (i, *label, "")).collect();
    let response = menu(ui, &mut at, &items);
    if at != shown {
        options[at].0.clone_into(value);
    }
    response
}

/// Vim's keys in the note editors (`notes::vim`).
fn vim(ui: &mut Ui, s: &mut Settings, d: &Settings) {
    group(ui, "Vim mode", |ui| {
        let help = "Edit notes with Vim's keys, in formatted notes too. The mode you are in shows under the note. \
                    Macros, marks and visual block aren't included.";
        switch_row(ui, "Vim mode", Some(help), &mut s.vim_mode, d.vim_mode);
        if !s.vim_mode {
            return;
        }
        let help = "Normal mode: keys are commands until you press i. Insert mode: they type, until you press Escape.";
        row(ui, "Start notes in", Some(help), &mut s.vim_start_insert, d.vim_start_insert, |ui, v| {
            menu(ui, v, &[(false, "Normal mode", ""), (true, "Insert mode", "")])
        });
        let help = "Two letters typed quickly that go back to normal mode. Escape and Ctrl+[ always do.";
        row(ui, "Leave insert mode with", Some(help), &mut s.vim_escape, d.vim_escape.clone(), |ui, v| {
            let own = v.clone();
            let mut pair = own.as_str();
            let mut options = vec![("", "Escape only", ""), ("jj", "jj", ""), ("jk", "jk", ""), ("kj", "kj", "")];
            if !options.iter().any(|o| o.0 == pair) {
                options.push((pair, pair, ""));
            }
            let response = menu(ui, &mut pair, &options);
            pair.clone_into(v);
            response
        });
        let help = "Whole lines: as in Vim, a wrapped paragraph is one line, and gj and gk go by rows. \
                    Rows on screen: j and k go by rows too.";
        row(ui, "j and k move by", Some(help), &mut s.vim_rows, d.vim_rows, |ui, v| {
            menu(ui, v, &[(false, "Whole lines", ""), (true, "Rows on screen", "")])
        });
        let help = "What y, d, c and x take goes to the clipboard, and p puts what is there. \
                    Off, they use Vim's own registers, and \"+y and \"+p use the clipboard.";
        switch_row(ui, "Share the clipboard", Some(help), &mut s.vim_clipboard, d.vim_clipboard);
        let help = "Outside insert mode, Ctrl with B, D, E, F, H, J, N, P, R, U, W or Y does what it does in Vim, \
                    before any shortcut of Magnetite's with the same keys. Ctrl+R is redo.";
        switch_row(ui, "Vim's Ctrl keys", Some(help), &mut s.vim_ctrl_keys, d.vim_ctrl_keys);
    });
}

/// Drawings made in Magnetite.
fn drawing(ui: &mut Ui, s: &mut DrawingSettings, d: &DrawingSettings) {
    group(ui, "Drawing", |ui| {
        let help = "Draw pictures for your notes, and edit them later. Off, drawings stay in your notes as pictures.";
        switch_row(ui, "Drawing tools", Some(help), &mut s.on, d.on);
        if !s.on {
            return;
        }
        let sizes: Vec<(&str, &str)> = DRAWING_CANVASES.iter().map(|c| (c.0, c.1)).collect();
        row(ui, "New drawing size", Some("Each drawing can get its own size."), &mut s.canvas, d.canvas.clone(), |ui, v| pick_id(ui, v, &sizes));
        let mut papers = DRAWING_PAPERS.to_vec();
        if !papers.iter().any(|p| p.0 == s.paper) {
            papers.push(("", "Another colour")); // chosen on the canvas
        }
        row(ui, "Paper colour", None, &mut s.paper, d.paper.clone(), |ui, v| {
            let mut shown = if papers.iter().any(|p| p.0 == v.as_str()) { v.clone() } else { String::new() };
            let response = pick_id(ui, &mut shown, &papers);
            if !shown.is_empty() {
                *v = shown;
            }
            response
        });
        let patterns = Pattern::ALL.map(|p| (p.id(), p.label()));
        row(ui, "Paper pattern", None, &mut s.pattern, d.pattern.clone(), |ui, v| pick_id(ui, v, &patterns));
        let smoothing = DRAWING_SMOOTHING.map(|x| (x.0, x.1));
        row(ui, "Smooth strokes", Some("Evens out a shaky pen."), &mut s.smoothing, d.smoothing.clone(), |ui, v| pick_id(ui, v, &smoothing));
        let help = "Harder presses, or slower strokes without a pressure pen, draw thicker lines.";
        switch_row(ui, "Vary pen thickness", Some(help), &mut s.vary, d.vary);
        switch_row(ui, "Snap shapes to the grid", None, &mut s.snap, d.snap);
        switch_row(ui, "Trim empty paper", Some("The picture in the note is only as large as what you drew."), &mut s.trim, d.trim);
        let help = "Pixels for each point. More looks sharper when enlarged and makes larger files.";
        row(ui, "Drawing sharpness", Some(help), &mut s.sharpness, d.sharpness, |ui, v| number(ui, v, DRAWING_SHARPNESS, "x", 0.05));
        row(ui, "Drawing colours", Some("Right-click a colour on the canvas to change it."), &mut s.colors, d.colors.clone(), |ui, v| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                // The row's controls are laid out from the right.
                for color in v.iter().take(12).rev().filter_map(|c| Rgba::parse(c)) {
                    let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(12.0), egui::Sense::hover());
                    let edge = ui.visuals().widgets.noninteractive.fg_stroke.color.gamma_multiply(0.4);
                    ui.painter().circle(rect.center(), 5.5, color.color(), egui::Stroke::new(1.0, edge));
                }
            })
            .response
        });
    });
}

/// Where images dropped on a note are kept, and how notes show them.
fn images(ui: &mut Ui, s: &mut Settings, d: &Settings) {
    group(ui, "Images", |ui| {
        let help = "A folder for each note: a copy beside the note, named after it, that moves with it. \
                    One shared folder: a copy in one folder used by every note. \
                    Link to the original: no copy; if the file moves, the note offers to find it.";
        row(ui, "Keep dropped images in", Some(help), &mut s.image_storage, d.image_storage, |ui, v| choice(ui, v, &ImageStorage::ALL, ImageStorage::label));
        if s.image_storage == ImageStorage::SharedFolder {
            let help = "A folder inside your notes folder. It is hidden from the notes list while it holds only images.";
            row(ui, "Shared folder", Some(help), &mut s.image_folder, d.image_folder.clone(), |ui, v| text_field(ui, v, crate::model::DEFAULT_IMAGE_FOLDER));
        }
        let help = "Links stay ordinary Markdown either way, so other apps can show the images too.";
        row(ui, "Show images", Some(help), &mut s.image_display, d.image_display, |ui, v| choice(ui, v, &ImageDisplay::ALL, ImageDisplay::label));
        let help = "Pictures are never shown larger than they are. A size given to one image (drag its corner, or right-click it) wins.";
        row(ui, "Widest image", Some(help), &mut s.image_width, d.image_width, |ui, v| slider(ui, v, IMAGE_WIDTH_PCT, "%", 1.0));
        row(ui, "Tallest image", Some("Taller pictures are shown smaller, unless they were given a size."), &mut s.image_max_height, d.image_max_height, |ui, v| {
            slider(ui, v, IMAGE_MAX_HEIGHT, " pt", 10.0)
        });
        let help = "Images placed at the left or right have the text after them beside them. \
                    Off, every image is on its own line; notes keep what was chosen for each.";
        switch_row(ui, "Text beside images", Some(help), &mut s.image_beside, d.image_beside);
        if s.image_beside {
            let help = "Where images you add go. Click an image to change that one.";
            row(ui, "Put new images", Some(help), &mut s.image_place, d.image_place, |ui, v| choice(ui, v, &ImagePlace::ALL, ImagePlace::label));
        }
        let help = "Drag an image's corner to resize it, or the image itself to move it. Moving works in formatted notes.";
        switch_row(ui, "Resize and move with the mouse", Some(help), &mut s.image_mouse, d.image_mouse);
    });
}

/// Which formatting tools the toolbar shows for each kind of document, and
/// in which order. Chosen tools come first; tools that don't fit the window
/// move into its + menu.
fn toolbar_tools(ui: &mut Ui, s: &mut Settings, d: &Settings) {
    group_title(ui, "Toolbar tools", Some("Each kind of document has the tools of its own syntax. Tools that don't fit the window move into the toolbar's + menu."));
    card(ui, |ui| {
        let id = egui::Id::new("settings.toolbar_kind");
        let mut kind = ui.data(|m| m.get_temp::<Kind>(id)).unwrap_or(Kind::Markdown);
        let options: Vec<(Kind, &str, String)> =
            Kind::ALL.iter().map(|k| (*k, k.label(), format!("The toolbar of {} documents", k.label()))).collect();
        ui.horizontal_wrapped(|ui| {
            if crate::widgets::segmented(ui, &mut kind, &options, false) {
                ui.data_mut(|m| m.insert_temp(id, kind));
            }
        });
        ui.add_space(4.0);
        if kind == Kind::Text && s.markdown_in_text {
            super::controls::muted(ui, "Plain text files use the Markdown tools while Markdown in plain text is on.");
        }
        if kind == Kind::Markdown && !s.text_highlighting {
            super::controls::muted(ui, "Highlight is left out while Text highlighting is off.");
        }
        let chosen = customize::toolbar(s, kind);
        let mut rows: Vec<(Tool, bool)> = chosen.iter().map(|t| (*t, true)).collect();
        rows.extend(kind.tools().iter().filter(|t| !chosen.contains(t)).map(|t| (*t, false)));
        let example = kind.example();
        let paint = |ui: &Ui, c: egui::Pos2, tool: Tool, color: egui::Color32| crate::notes::editor::paint_tool_icon(ui, c, tool, example, color);
        let label = |tool: Tool| example.tool_label(tool);
        if let Some(edit) = order_list(ui, kind.id(), &rows, chosen.len(), label, paint) {
            apply_edit(&mut rows, edit);
            // A newly chosen tool joins the end of the chosen ones; an unchosen one leaves them.
            let mut tools: Vec<Tool> = rows.iter().filter(|(_, on)| *on).map(|(t, _)| *t).collect();
            if let ListEdit::Toggle(i) = edit {
                let tool = rows[i].0;
                tools.retain(|t| *t != tool);
                if rows[i].1 {
                    let pos = chosen.len().min(tools.len());
                    tools.insert(pos, tool);
                }
            }
            let ids: Vec<String> = tools.iter().map(|t| t.id().to_owned()).collect();
            if kind == Kind::Markdown {
                s.note_toolbar = ids;
            } else if tools == kind.default_tools() {
                s.format_toolbars.remove(kind.id());
            } else {
                s.format_toolbars.insert(kind.id().to_owned(), ids);
            }
        }
        ui.add_space(4.0);
        let changed = customize::toolbar(s, kind) != customize::toolbar(d, kind);
        let restore = ui.add_enabled_ui(changed, |ui| button(ui, &format!("Restore the {} tools", kind.label()))).inner;
        if restore.on_disabled_hover_text("These are the default tools").clicked() {
            if kind == Kind::Markdown {
                s.note_toolbar.clone_from(&d.note_toolbar);
            } else {
                s.format_toolbars.remove(kind.id());
            }
        }
        super::controls::target(ui, "Toolbar tools", ui.min_rect());
    });
}
