//! A document opened from a folder outside the Magnetite folder: its page,
//! shown in Notes in place of a note, and the ways to open one (Open file…,
//! dropping it on the window, a link in another such document, and the
//! recent list on the notes home page).
//!
//! Only the file itself is ever written (see `notes::outside`). What needs
//! the Notes database (version history, note links, pictures, renaming)
//! isn't offered; Copy into notes makes a note of it for that.
use super::*;
use crate::notes::outside::{self as file, Disk, OutsideDoc, Place};

/// One chooser at a time for Open file and New file, and the recent list.
#[derive(Default)]
pub(super) struct Opener {
    pick: Option<(FileDialog, Receiver<crate::feeds::Picked>)>,
    /// Documents last opened from other folders, newest first, with their
    /// names and folders as shown. Read when first needed.
    recent: Option<Vec<Recent>>,
    /// A locked document's edit was taken back: said once per document.
    locked_said: Option<PathBuf>,
}

pub(super) struct Recent {
    path: PathBuf,
    name: String,
    folder: String,
}

impl Recent {
    fn new(path: PathBuf, home: Option<&Path>) -> Self {
        Self { name: file::file_name(&path), folder: file::shown_folder(&path, home), path }
    }
}

/// What the page's controls ask for, done after drawing.
#[derive(Clone, Debug)]
pub(super) enum Cmd {
    /// Show the file chooser.
    Choose(FileDialog),
    Open(PathBuf),
    Close,
    /// Close, dropping the unsaved edits (when they can't be saved there).
    CloseWithoutSaving,
    /// After another app changed the file: save this version over it.
    KeepMine,
    /// Load the other app's version, dropping the edits here.
    UseTheirs,
    /// This version as a new note, then the other app's version.
    KeepBoth,
    CopyIntoNotes,
    Reveal,
    CopyPath,
    OpenExternally,
    Forget(PathBuf),
    ClearRecent,
}

/// Copy into notes or Keep both, done in `leave` once what was typed is in
/// the text they copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Keep {
    Copy,
    Both,
}

/// Ask for `keep` for the document open now.
fn request_keep(st: &mut AppState, keep: Keep) {
    if let Some(path) = st.outside.as_ref().map(|d| d.path.clone()) {
        st.notes_ui.request_keep = Some((path, keep));
    }
}

/// Carry out what [`request_keep`] asked for.
pub(super) fn keep(st: &mut AppState, keep: Keep) {
    match keep {
        Keep::Copy => copy_into_notes(st),
        Keep::Both => keep_both(st),
    }
}

// ---------------------------------------------------------------------------
// Opening
// ---------------------------------------------------------------------------

/// Open the file at `path`: as a note when it is in the Notes database,
/// otherwise as a document from another folder. Returns whether it opened
/// (otherwise the reason was shown).
pub(crate) fn open_path(st: &mut AppState, path: &Path) -> bool {
    match file::place(path, &st.storage.root, &st.notes.root) {
        Ok(Place::Note(rel)) => open_note(st, &rel),
        Ok(Place::Outside(real)) => open_outside(st, real),
        Err(e) => {
            st.toast_err(e);
            false
        }
    }
}

fn open_outside(st: &mut AppState, path: PathBuf) -> bool {
    if st.outside.as_ref().is_some_and(|d| d.path == path) {
        // Asked for again: as it is now (its text, if there are no unsaved
        // edits, and whether it can be changed).
        check_disk(st, true);
        shown_again(st);
        return true;
    }
    // In one pane at a time; what is open here now is saved first, and if
    // it can't be, it stays open.
    if !st.outside_to_open(&path) || !saved_before_new(st) {
        return false;
    }
    match OutsideDoc::open(path) {
        Ok(doc) => {
            show_document(st, doc);
            true
        }
        Err(e) => {
            st.toast_err(e);
            false
        }
    }
}

/// Called from `leave` after queued typing. Never leave an empty file
/// behind just because the current document could not be saved.
pub(super) fn create(st: &mut AppState, path: &Path) {
    if !saved_before_new(st) {
        return;
    }
    match OutsideDoc::create(path, &st.storage.root, &st.notes.root) {
        Ok(doc) => {
            show_document(st, doc);
            editor::start_writing(&mut st.editor, 0);
        }
        Err(e) => st.toast_err(e),
    }
}

fn show_document(st: &mut AppState, doc: OutsideDoc) {
    remember(st, &doc.path);
    st.open_note = None;
    st.outside = Some(Box::new(doc));
    st.notes_ui.opener.locked_said = None;
    st.notes_ui.outline.stale = true;
    st.editor.on_note_opened();
    shown_again(st);
}

/// Bring the open document to the front: Notes, not its graph or a note's
/// version history.
fn shown_again(st: &mut AppState) {
    st.section = crate::state::Section::Notes;
    st.notes_ui.history = None;
    st.notes_ui.note_opened();
}

/// Open `path` (see [`open_path`]) once the page is drawn and what was
/// typed in the open document is in it (`leave` waits for the editor), so
/// nothing typed just before is lost when the editor turns to it.
pub(crate) fn request_open(st: &mut AppState, path: PathBuf) {
    st.notes_ui.request_open = Some(path);
    // The notes page draws this pass, so the request is carried out.
    st.section = crate::state::Section::Notes;
}

/// Ask for a document with the system's file chooser.
pub(super) fn choose(ctx: &egui::Context, st: &mut AppState, dialog: FileDialog) {
    use crate::feeds::PickKind;
    if st.notes_ui.opener.pick.is_none() {
        let kind = match dialog {
            FileDialog::Open => PickKind::Document,
            FileDialog::New => PickKind::NewDocument(st.settings.note_kind()),
        };
        st.notes_ui.opener.pick = Some((dialog, crate::feeds::start_pick(ctx.clone(), kind)));
    }
}

/// Documents dropped on the window open here, wherever they land (a note
/// would only refuse them as pictures). Calendar files and pictures are
/// left for the calendar and the note under the pointer. Runs before
/// anything is drawn.
pub(crate) fn take_dropped(ctx: &egui::Context, st: &mut AppState) {
    if !st.settings.notes_section || st.notes_ui.show_trash || st.welcome.is_some() || st.folder_dialog.is_some() || st.confirm.is_some() {
        return;
    }
    let documents: Vec<PathBuf> = ctx.input_mut(|i| {
        let mut taken = Vec::new();
        i.raw.dropped_files.retain(|f| match &f.path {
            Some(path) if is_document(path) => {
                taken.push(path.clone());
                false
            }
            _ => true,
        });
        taken
    });
    let Some(first) = documents.first() else { return };
    // The drawing belongs to the note that is open.
    if st.notes_ui.drawing.is_some() {
        return st.toast("Insert or close the drawing first, then drop the document again");
    }
    if documents.len() > 1 {
        st.toast(format!("Opening \u{201c}{}\u{201d}. Drop one document at a time.", file::file_name(first)));
    }
    request_open(st, first.clone());
    ctx.request_repaint();
}

/// A file Magnetite edits, by its extension, or a file with none (a
/// `README`, a `Makefile`), which opens as plain text if it is text.
fn is_document(path: &Path) -> bool {
    match path.file_name().and_then(|n| n.to_str()) {
        Some(name) if Format::of(name).is_some() => true,
        Some(_) => path.extension().is_none() && path.is_file(),
        None => false,
    }
}

/// Once per pass (from `tick`): the file chosen, and, as often as notes
/// are rescanned, the open document's file on disk. `read`: compare its
/// text even if its size and time look unchanged.
pub(super) fn tick(ctx: &egui::Context, st: &mut AppState, look: bool, read: bool) {
    let picked = st.notes_ui.opener.pick.as_ref().and_then(|(dialog, rx)| crate::feeds::poll(rx).map(|result| (*dialog, result)));
    if let Some((dialog, result)) = picked {
        st.notes_ui.opener.pick = None;
        match result {
            Some(Ok(Some(path))) => match dialog {
                FileDialog::Open => request_open(st, path),
                FileDialog::New => st.notes_ui.request_new = Some(NewItem::Outside(path)),
            },
            Some(Ok(None)) => {}
            Some(Err(e)) => st.toast_err(e),
            None => st.toast_err("The file chooser closed without an answer"),
        }
        ctx.request_repaint();
    }
    if look {
        check_disk(st, read);
        st.in_other(|st| check_disk(st, read));
    }
}

fn check_disk(st: &mut AppState, read: bool) {
    let Some(doc) = st.outside.as_mut() else { return };
    let found = doc.check_disk(read);
    let name = doc.label().to_owned();
    let (stopped, saves_again) = (doc.unfinished, doc.saves_again());
    match found {
        Disk::Same | Disk::Changed(false) | Disk::Missing(false) | Disk::Elsewhere(false) => {}
        Disk::Elsewhere(true) => {
            st.toast_err(format!("\u{201c}{name}\u{201d} now leads to another place, so Magnetite stopped reading and saving it. Your text is still open."));
        }
        Disk::Reloaded => {
            st.editor.on_note_reloaded();
            st.notes_ui.outline.stale = true;
        }
        Disk::Changed(true) if stopped => {
            st.toast_err(format!("\u{201c}{name}\u{201d} changed after a save stopped part way. Choose which version to keep, above the text."));
        }
        Disk::Changed(true) => {
            st.toast_err(format!("\u{201c}{name}\u{201d} was changed in another app. Choose which version to keep, above the text."));
        }
        Disk::Missing(true) if !saves_again => {
            st.toast_err(format!("\u{201c}{name}\u{201d} was moved or deleted. It had an access list of its own, so it isn\u{2019}t saved again: copy your text into your notes to keep it."));
        }
        Disk::Missing(true) => {
            st.toast(format!("\u{201c}{name}\u{201d} was moved or deleted. Your text is still open; editing it saves it again in its folder."));
        }
    }
}

// ---------------------------------------------------------------------------
// The recent list
// ---------------------------------------------------------------------------

/// Read the recent list, the first time it is needed.
pub(super) fn load_recent(st: &mut AppState) {
    if st.notes_ui.opener.recent.is_some() {
        return;
    }
    let home = file::home();
    let paths = file::load_recent(&st.storage.recent_files_path());
    st.notes_ui.opener.recent = Some(paths.into_iter().map(|p| Recent::new(p, home.as_deref())).collect());
}

fn remember(st: &mut AppState, path: &Path) {
    load_recent(st);
    let mut paths = recent_paths(st);
    file::remember(&mut paths, path);
    set_recent(st, paths);
}

fn recent_paths(st: &AppState) -> Vec<PathBuf> {
    st.notes_ui.opener.recent.iter().flatten().map(|r| r.path.clone()).collect()
}

fn set_recent(st: &mut AppState, paths: Vec<PathBuf>) {
    if let Err(e) = file::save_recent(&st.storage.recent_files_path(), &paths) {
        st.toast_err(format!("Could not save the list of recent documents: {e}"));
    }
    let home = file::home();
    st.notes_ui.opener.recent = Some(paths.into_iter().map(|p| Recent::new(p, home.as_deref())).collect());
}

/// Whether the home page has documents from other folders to list.
pub(super) fn any_recent(st: &AppState) -> bool {
    st.notes_ui.opener.recent.as_ref().is_some_and(|r| !r.is_empty())
}

/// The home page's list of documents from other folders.
pub(super) fn recent_section(ui: &mut egui::Ui, st: &AppState, pal: &Palette, actions: &mut Vec<Action>) {
    let recent = st.notes_ui.opener.recent.as_deref().unwrap_or_default();
    if recent.is_empty() {
        return;
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().interact_size.y = 0.0;
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            let clear = egui::Button::new(RichText::new("Clear").small().color(pal.muted)).frame(false);
            if ui.add(clear).on_hover_text("Forget these documents. The files stay where they are.").clicked() {
                actions.push(Action::Outside(Cmd::ClearRecent));
            }
            ui.with_layout(Layout::top_down(Align::Min), |ui| super::home::caption(ui, "From other folders", pal));
        });
    });
    for r in recent {
        let resp = recent_row(ui, r, pal);
        if resp.clicked() {
            actions.push(Action::Outside(Cmd::Open(r.path.clone())));
        }
        resp.context_menu(|ui| {
            if ui.button("Remove from this list").clicked() {
                actions.push(Action::Outside(Cmd::Forget(r.path.clone())));
                ui.close();
            }
        });
    }
}

fn recent_row(ui: &mut egui::Ui, r: &Recent, pal: &Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 38.0), Sense::click());
    if ui.is_rect_visible(rect) {
        super::home::paint_hover(ui, rect, &resp, pal);
        let painter = ui.painter();
        let (x, max_w) = (rect.left(), rect.width());
        paint_truncated(painter, egui::pos2(x, rect.top() + 13.0), &r.name, FontId::proportional(14.0), ui.visuals().text_color(), max_w);
        paint_truncated(painter, egui::pos2(x, rect.top() + 28.0), &r.folder, FontId::proportional(11.5), pal.muted, max_w);
    }
    resp.on_hover_text(file::shown(&r.path))
}

// ---------------------------------------------------------------------------
// The page
// ---------------------------------------------------------------------------

/// The open document: a bar, a notice when something needs a choice, the
/// outline and the text.
pub(super) fn page(ui: &mut egui::Ui, st: &mut AppState) {
    let Some(doc) = st.outside.as_ref() else { return };
    editor::sync(&mut st.editor, &doc.note, &st.settings);
    super::zoom::follow_pointer(ui, st);
    let format = st.editor.format();
    let pal = theme::palette(ui, &st.settings);
    let mut actions: Vec<Action> = Vec::new();
    let wide = ui.available_width() > OUTLINE_MIN_WIDTH;

    let strip = footer::reserve(ui, "outside_footer", st, &pal, false, &mut actions);
    egui::Panel::top(crate::split::id("outside_bar"))
        .resizable(false)
        .frame(egui::Frame::NONE.inner_margin(Margin { left: 0, right: 0, top: 0, bottom: 4 }))
        .show(ui, |ui| bar(ui, st, &pal, wide, &mut actions));
    if notice_needed(st) {
        egui::Panel::top(crate::split::id("outside_notice"))
            .resizable(false)
            .frame(egui::Frame::NONE.inner_margin(Margin { left: 0, right: 0, top: 2, bottom: 6 }))
            .show(ui, |ui| notice(ui, st, &pal, &mut actions));
    }
    let outline = st.settings.editor_show_outline && format.has_outline();
    if outline && wide {
        if let Some(doc) = st.outside.as_ref() {
            refresh_outline(&mut st.notes_ui.outline, &doc.note, format);
        }
    } else if !outline && st.notes_ui.outline.valid {
        st.notes_ui.outline = OutlineCache::default();
    }
    if outline && wide && !st.notes_ui.outline.items.is_empty() {
        egui::Panel::right(crate::split::id("outside_outline"))
            .resizable(true)
            .default_size(210.0)
            .size_range(150.0..=360.0)
            .frame(egui::Frame::NONE.inner_margin(Margin { left: 14, right: 0, top: 8, bottom: 0 }))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt("outside_side_panel").auto_shrink([false, false]).show(ui, |ui| {
                    outline_panel(ui, st, &pal, &mut actions);
                });
            });
    }

    if let Some(doc) = st.outside.as_mut() {
        let OutsideDoc { note, dir, .. } = &mut **doc;
        let out = footer::keep_focus(ui, &strip, st.editor.counter.places, |ui| {
            editor::show(ui, note, &mut st.editor, dir, &st.settings, &st.keymap, st.key_scopes, st.palette.open, None)
        });
        if out.changed {
            if doc.locked.is_some() && doc.take_back() {
                st.editor.on_note_reloaded();
                if st.notes_ui.opener.locked_said.as_deref() != Some(doc.path.as_path()) {
                    st.notes_ui.opener.locked_said = Some(doc.path.clone());
                    st.toast_err("This document can\u{2019}t be changed here. Copy it into your notes to edit a copy.");
                }
            } else {
                doc.note.last_edit = Some(Instant::now());
                st.notes_ui.outline.stale = true;
            }
        }
        if out.save {
            actions.push(Action::Save);
        }
        if out.too_large {
            st.toast_err(editor::TOO_LARGE);
        }
        if let Some(link) = out.open_link {
            actions.push(Action::Link(link));
        }
        if !out.dropped.is_empty() {
            st.toast_err("Pictures can be added only to notes in your Notes database. Copy this document into your notes first.");
        }
        for request in out.images {
            image_request(st, request);
        }
    }
    footer::show(ui, st, &strip, &pal);
    apply_all(ui, st, actions);
}

/// The bar above the text, as for a note: the formatting controls on the
/// left; the document's folder and name, and the view controls, on the
/// right. The name can't be edited: renaming is for notes.
fn bar(ui: &mut egui::Ui, st: &mut AppState, pal: &Palette, wide: bool, actions: &mut Vec<Action>) {
    let Some(locked) = st.outside.as_ref().map(|d| d.locked.is_some()) else { return };
    let format = st.editor.format();
    let tools: Vec<crate::customize::Tool> =
        crate::customize::toolbar(&st.settings, format.kind()).into_iter().filter(|t| format.allows(*t)).collect();
    let formatting = !locked && !editor::is_reading(&st.editor) && st.settings.editor_show_toolbar;
    let row = ui.available_width();
    let own_row = formatting && row < SHARED_BAR_MIN;
    let was = st.list_choices(None);
    let mut lists = was;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        if let Some(doc) = st.outside.as_ref().filter(|_| formatting && !own_row) {
            editor::toolbar(ui, &doc.note, &mut st.editor, &tools, row - BAR_RIGHT_RESERVE, &st.keymap, &mut lists);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            view_controls(ui, st, wide, actions);
            location(ui, st, pal, actions);
        });
    });
    if let Some(doc) = st.outside.as_ref().filter(|_| own_row) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            editor::toolbar(ui, &doc.note, &mut st.editor, &tools, row, &st.keymap, &mut lists);
        });
    }
    st.set_list_choices(None, was, lists);
}

/// The "more" menu, print, outline, reading view and find, right to left.
fn view_controls(ui: &mut egui::Ui, st: &mut AppState, wide: bool, actions: &mut Vec<Action>) {
    let Some(doc) = st.outside.as_ref() else { return };
    let format = st.editor.format();
    let more = icons::button(ui, Icon::More, false, "Document actions");
    let print_keys = st.keymap.hint(Shortcut::PrintNote);
    let source = (format == Format::Markdown).then_some(st.settings.editor_markdown);
    egui::Popup::menu(&more).show(|ui| more_menu(ui, doc, source, &print_keys, actions));
    let tip = st.keymap.tip("Print or save as PDF", Shortcut::PrintNote);
    if icons::button(ui, Icon::Print, false, &tip).clicked() {
        actions.push(Action::Print);
    }
    if format.has_outline() {
        let shown = st.settings.editor_show_outline && wide;
        let tip = if format == Format::Latex { "Show or hide the section outline" } else { "Show or hide the heading outline" };
        let outline = ui.add_enabled_ui(wide, |ui| icons::button(ui, Icon::Outline, shown, tip)).inner;
        if outline.on_disabled_hover_text("Outline (needs a wider window)").clicked() {
            actions.push(Action::ToggleOutline);
        }
    }
    let reading = editor::is_reading(&st.editor);
    if format.reading_view() {
        let tip = st.keymap.tip(if reading { "Back to editing" } else { "Reading view" }, Shortcut::ReadingView);
        if icons::button(ui, Icon::Reading, reading, &tip).clicked() {
            actions.push(Action::ToggleReading);
        }
    }
    if !reading {
        let tip = st.keymap.tip("Find and replace", Shortcut::FindInNote);
        if icons::button(ui, Icon::Find, editor::find_open(&st.editor), &tip).clicked() {
            editor::toggle_find(&mut st.editor);
        }
    }
}

/// The document's name and folder, right to left. The folder says the file
/// isn't in the Notes database, and where it is.
fn location(ui: &mut egui::Ui, st: &AppState, pal: &Palette, actions: &mut Vec<Action>) {
    let Some(doc) = st.outside.as_ref() else { return };
    if ui.available_width() < 72.0 {
        return;
    }
    ui.add_space(12.0);
    let name = ui.add(egui::Label::new(RichText::new(&doc.name).size(14.0)).truncate());
    name.on_hover_text(format!(
        "{}\n\nOpened from outside your Magnetite folder. Only this file is changed: it has no version history, and new notes still go to your Notes database.",
        file::shown(&doc.path)
    ));
    if ui.available_width() >= 120.0 {
        ui.label(RichText::new("\u{203a}").color(pal.muted));
        let folder = egui::Button::new(RichText::new(&doc.folder).color(pal.muted)).frame(false).truncate();
        let reveal = if ui.ctx().os() == egui::os::OperatingSystem::Mac { "Show in Finder" } else { "Show in the file manager" };
        if ui.add(folder).on_hover_text(reveal).clicked() {
            actions.push(Action::Outside(Cmd::Reveal));
        }
    }
    if ui.available_width() >= 40.0 && icons::button(ui, Icon::Home, false, "Close and go to Notes home").clicked() {
        actions.push(Action::Outside(Cmd::Close));
    }
    if ui.available_width() >= 64.0 && trail::any(st) {
        trail::buttons(ui, st, [false, true], actions);
    }
}

fn more_menu(ui: &mut egui::Ui, doc: &OutsideDoc, source: Option<bool>, print_keys: &str, actions: &mut Vec<Action>) {
    ui.set_min_width(220.0);
    let copy = ui.button("Copy into notes").on_hover_text(
        "Makes a note of this document in your Notes database and opens it there, with version history and links. Unsaved changes are saved to this file first where they can be; where they can\u{2019}t, the note keeps them.",
    );
    if copy.clicked() {
        actions.push(Action::Outside(Cmd::CopyIntoNotes));
    }
    ui.separator();
    let reveal = if ui.ctx().os() == egui::os::OperatingSystem::Mac { "Show in Finder" } else { "Show in file manager" };
    if ui.button(reveal).clicked() {
        actions.push(Action::Outside(Cmd::Reveal));
    }
    if ui.button("Copy path").clicked() {
        actions.push(Action::Outside(Cmd::CopyPath));
    }
    let print = egui::Button::new("Print\u{2026}").shortcut_text(print_keys);
    if ui.add(print).on_hover_text("Opens your computer\u{2019}s print dialog, where you can also save a PDF").clicked() {
        actions.push(Action::Print);
    }
    if ui.button(if doc.format() == Format::Markdown { "Copy as Markdown" } else { "Copy all text" }).clicked() {
        actions.push(Action::CopyMarkdown);
    }
    if let Some(source) = source {
        let item = egui::Button::selectable(source, "Edit Markdown source");
        if ui.add(item).on_hover_text("Edit the Markdown with its symbols instead of formatted text (for every document; also in Settings)").clicked() {
            actions.push(Action::ToggleMarkdownSource);
        }
    }
    if ui.button("Open with default app").on_hover_text("Saves it, then opens it in the app your system uses for this kind of file").clicked() {
        actions.push(Action::Outside(Cmd::OpenExternally));
    }
    ui.separator();
    if ui.button("Close").on_hover_text("Saves it and goes to Notes home").clicked() {
        actions.push(Action::Outside(Cmd::Close));
    }
}

fn notice_needed(st: &AppState) -> bool {
    st.outside.as_ref().is_some_and(|d| d.elsewhere || d.conflict.is_some() || d.unfinished || (d.refused.is_some() && d.is_dirty()) || d.locked.is_some() || d.missing)
}

/// What needs the user: another app's version to choose against, a file
/// that can't be changed, or one that is gone.
fn notice(ui: &mut egui::Ui, st: &AppState, pal: &Palette, actions: &mut Vec<Action>) {
    let Some(doc) = st.outside.as_ref() else { return };
    let (color, title, text) = if doc.elsewhere {
        let text = "This file, or a folder on its way, was replaced with a link to another place, so Magnetite stopped reading and saving it. Your text is still here: copy it into your notes to keep it.";
        (pal.danger, "Its path leads somewhere else", text.to_owned())
    } else if doc.unfinished && doc.conflict.is_some() {
        // What the file holds may be this text, partly written, or
        // another app's: it isn't called theirs.
        let text = "Saving stopped part way, and the file changed since (or can\u{2019}t be checked), so it may hold part of your text or another app\u{2019}s. Your text is still here. Nothing is saved until you choose which version to keep.";
        (pal.danger, "Not saved completely", text.to_owned())
    } else if doc.unfinished {
        // Before another app's version: what the file holds may be this
        // text, partly written, which is never offered as theirs.
        let text = "Saving stopped part way, so the file may be incomplete. Your text is still here, and Magnetite keeps trying to save it. To keep a copy now, copy it into your notes.";
        (pal.danger, "Not saved completely", text.to_owned())
    } else if doc.conflict.is_some() {
        (pal.danger, "Changed in another app", "Another app saved a different version while you were editing here. Nothing is saved until you choose which version to keep.".to_owned())
    } else if let Some(why) = doc.refused.filter(|_| doc.is_dirty()) {
        (pal.warn, "Can\u{2019}t be saved as it is", format!("Your changes aren\u{2019}t saved: {why}."))
    } else if let Some(locked) = doc.locked {
        (pal.muted, "Read-only", format!("{} Copy it into your notes to edit a copy.", locked.reason()))
    } else {
        let text = if !doc.saves_again() {
            "It was moved or deleted. It had an access list of its own (who else may open it), which a new file wouldn\u{2019}t get, so it isn\u{2019}t saved again. Copy your text into your notes to keep it.".to_owned()
        } else if doc.folder_there() {
            "It was moved or deleted. Your text is still open, and editing it saves it again in its folder.".to_owned()
        } else {
            "Its folder isn\u{2019}t there (a drive that was removed?). Your text stays open, and is saved once the folder is back.".to_owned()
        };
        (pal.warn, "Not in its folder anymore", text)
    };
    egui::Frame::NONE
        .fill(color.gamma_multiply(0.12))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.6)))
        .corner_radius(8.0)
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).font(theme::bold(14.0)).color(if color == pal.muted { ui.visuals().text_color() } else { color }));
            ui.label(text);
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if doc.elsewhere {
                    if ui.button("Copy into notes").clicked() {
                        actions.push(Action::Outside(Cmd::CopyIntoNotes));
                    }
                    let tip = "Close it. Changes that weren\u{2019}t saved are dropped; the file isn\u{2019}t touched.";
                    if doc.is_dirty() && ui.button("Close without saving").on_hover_text(tip).clicked() {
                        actions.push(Action::Outside(Cmd::CloseWithoutSaving));
                    }
                } else if doc.unfinished && doc.conflict.is_none() {
                    if ui.button("Copy into notes").clicked() {
                        actions.push(Action::Outside(Cmd::CopyIntoNotes));
                    }
                } else if doc.conflict.is_some() {
                    if ui.button("Keep mine").on_hover_text("Save your version over the file").clicked() {
                        actions.push(Action::Outside(Cmd::KeepMine));
                    }
                    let (label, theirs, both) = if doc.unfinished {
                        (
                            "Use the file as it is",
                            "Show the file as it is now, which may be incomplete. Your changes here are dropped.",
                            "Save your version as a new note in your Notes database, then show the file as it is now",
                        )
                    } else {
                        (
                            "Use theirs",
                            "Show the file as the other app saved it. Your changes here are dropped.",
                            "Save your version as a new note in your Notes database, then show the file as the other app saved it",
                        )
                    };
                    if ui.button(label).on_hover_text(theirs).clicked() {
                        actions.push(Action::Outside(Cmd::UseTheirs));
                    }
                    if ui.button("Keep both").on_hover_text(both).clicked() {
                        actions.push(Action::Outside(Cmd::KeepBoth));
                    }
                } else if doc.refused.is_some() && doc.is_dirty() {
                    let tip = "Close it. Changes that weren\u{2019}t saved are dropped; the file isn\u{2019}t touched.";
                    if ui.button("Close without saving").on_hover_text(tip).clicked() {
                        actions.push(Action::Outside(Cmd::CloseWithoutSaving));
                    }
                } else if (doc.locked.is_some() || (doc.missing && !doc.saves_again())) && ui.button("Copy into notes").clicked() {
                    actions.push(Action::Outside(Cmd::CopyIntoNotes));
                }
            });
        });
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

pub(super) fn apply(ui: &egui::Ui, st: &mut AppState, cmd: Cmd) {
    match cmd {
        Cmd::Choose(dialog) => choose(ui.ctx(), st, dialog),
        Cmd::Open(path) => {
            if !path.exists() {
                st.toast_err(format!("\u{201c}{}\u{201d} isn\u{2019}t there anymore, so it was removed from the list", file::file_name(&path)));
                forget(st, &path);
            } else {
                request_open(st, path);
            }
        }
        // Closed once the page is drawn, after what was typed just before.
        Cmd::Close => st.notes_ui.request_home = Some(String::new()),
        Cmd::CloseWithoutSaving => {
            if let Some(doc) = st.outside.as_mut() {
                doc.set_aside();
            }
            if st.leave_outside() {
                st.notes_ui.graph.shown = false;
            }
        }
        Cmd::KeepMine => {
            let Some(doc) = st.outside.as_mut() else { return };
            match doc.keep_mine() {
                Ok(_) => st.toast_ok("Saved your version"),
                Err(e) => st.toast_err(format!("Could not save your version: {e}")),
            }
        }
        Cmd::UseTheirs => use_theirs(st),
        // Once the page is drawn, with what was typed just before.
        Cmd::KeepBoth => request_keep(st, Keep::Both),
        Cmd::CopyIntoNotes => request_keep(st, Keep::Copy),
        Cmd::Reveal => {
            if let Some(path) = st.outside.as_ref().map(|d| d.path.clone()) {
                if path.exists() {
                    spawn_helper(st, reveal_command(&path), "the file manager");
                } else if let Some(dir) = path.parent().filter(|d| d.is_dir()) {
                    spawn_helper(st, open_command(dir), "the file manager");
                } else {
                    st.toast_err("Its folder isn\u{2019}t there anymore");
                }
            }
        }
        Cmd::CopyPath => {
            if let Some(path) = st.outside.as_ref().map(|d| file::shown(&d.path)) {
                ui.ctx().copy_text(path);
                st.toast("Path copied");
            }
        }
        Cmd::OpenExternally => {
            if !st.flush_outside() {
                return;
            }
            if let Some(path) = st.outside.as_ref().map(|d| d.path.clone()) {
                spawn_helper(st, open_command(&path), "the file");
            }
        }
        Cmd::Forget(path) => forget(st, &path),
        Cmd::ClearRecent => set_recent(st, Vec::new()),
    }
}

fn forget(st: &mut AppState, path: &Path) {
    load_recent(st);
    let mut paths = recent_paths(st);
    paths.retain(|p| p != path);
    set_recent(st, paths);
}

fn use_theirs(st: &mut AppState) {
    let Some(doc) = st.outside.as_mut() else { return };
    match doc.use_theirs() {
        Ok(()) => {
            st.editor.on_note_reloaded();
            st.notes_ui.outline.stale = true;
        }
        Err(e) => st.toast_err(format!("Could not read the file: {e}")),
    }
}

/// The name, extension and text of a note made from the open document: its
/// own extension when it names a format, otherwise `.txt`.
fn as_note(doc: &OutsideDoc) -> (String, String, String) {
    let ext = format::ext_of(&doc.name).unwrap_or("txt").to_owned();
    (format::stem(&doc.name).to_owned(), ext, doc.note.text.clone())
}

/// Keep both versions: this one as a new note (where new notes go), the
/// other app's in the file.
/// The other app's version is read first: if it can't be, no note is made
/// and everything stays as it was (so trying again makes one note).
fn keep_both(st: &mut AppState) {
    let Some(doc) = st.outside.as_mut() else { return };
    let (stem, ext, text) = as_note(doc);
    if !fits_in_notes(st, &text) {
        return;
    }
    let Some(doc) = st.outside.as_mut() else { return };
    let theirs = match doc.theirs() {
        Ok(theirs) => theirs,
        Err(e) => {
            st.toast_err(format!("Could not read the other version: {e}"));
            return;
        }
    };
    let folder = target_folder(st);
    match st.notes.create_file(&folder, &format!("{stem} (my version)"), &ext, &text) {
        Ok(rel) => {
            if let Some(doc) = st.outside.as_mut() {
                doc.take_theirs(theirs);
            }
            st.editor.on_note_reloaded();
            st.notes_ui.outline.stale = true;
            st.toast_ok(format!("Your version is now the note \u{201c}{}\u{201d}", display_name(&rel)));
        }
        Err(e) => st.toast_err(format!("Could not save your version as a note: {e}")),
    }
}

/// Whether `text` fits in a note (one the Notes database opens); says why
/// not.
fn fits_in_notes(st: &mut AppState, text: &str) -> bool {
    let why = if text.len() as u64 > crate::notes::store::MAX_EDIT_BYTES {
        "It is larger than 2 MB, the most a note holds"
    } else if crate::notes::store::not_text(text.as_bytes()).is_some() {
        "It has a NUL character in its first 8 KB, so a note couldn\u{2019}t open it"
    } else {
        return true;
    };
    st.toast_err(format!("{why}, so it wasn\u{2019}t copied into your notes."));
    false
}

/// A note with the document's text, where new notes go, opened in its
/// place. Its edits are saved to the file first, so nothing typed is lost.
/// Where they can't be (its path leads elsewhere, it is read-only, another
/// app changed it, the save failed), the note keeps them and the file
/// stays as it is. The document stays open unless the note opened.
fn copy_into_notes(st: &mut AppState) {
    let Some(doc) = st.outside.as_ref() else { return };
    let (stem, ext, text) = as_note(doc);
    if !fits_in_notes(st, &text) {
        return;
    }
    let Some(doc) = st.outside.as_ref() else { return };
    // Saving can't work there: the text goes to the note.
    let unsavable = doc.elsewhere || doc.locked.is_some() || doc.conflict.is_some();
    let edited = doc.is_dirty();
    let saved = !unsavable && st.flush_outside();
    let Some(doc) = st.outside.as_mut() else { return };
    let kept_here = doc.is_dirty();
    let unfinished = doc.unfinished;
    let aside = (!saved).then(|| doc.set_aside());
    let rel = new_file(st, None, NewName::Fixed(&stem), &ext, &text, Caret::Start);
    let opened = rel.as_ref().is_some_and(|rel| st.open_note.as_ref().is_some_and(|n| &n.rel == rel));
    if let (false, Some(aside), Some(doc)) = (opened, aside, st.outside.as_mut()) {
        // Still open, with its edits unsaved and saved as usual (a stopped
        // save too, against the version it left), and why the last save
        // failed still shown.
        doc.restore(aside);
    }
    match rel {
        Some(rel) if opened && unfinished => {
            st.toast_ok(format!("Copied into your notes as \u{201c}{}\u{201d}, with your changes. The original file may still be incomplete.", display_name(&rel)));
        }
        Some(rel) if opened && kept_here && !saved => {
            st.toast_ok(format!("Copied into your notes as \u{201c}{}\u{201d}, with your changes. The original file wasn\u{2019}t changed.", display_name(&rel)));
        }
        Some(rel) if opened && edited && saved => {
            st.toast_ok(format!("Saved your changes to the original file and copied it into your notes as \u{201c}{}\u{201d}.", display_name(&rel)));
        }
        Some(rel) if opened => st.toast_ok(format!("Copied into your notes as \u{201c}{}\u{201d}. The original file is unchanged.", display_name(&rel))),
        Some(rel) => st.toast_err(format!("Copied into your notes as \u{201c}{}\u{201d}, but it couldn\u{2019}t be opened. This document is still open.", display_name(&rel))),
        // Not copied (new_file said why).
        None => {}
    }
}

/// A link clicked in the document. Web and e-mail links open in the
/// browser; a link to a document beside it opens that document here; one
/// to an attachment (a PDF, a picture) opens with its app. Nothing is
/// ever made: a link to a missing document only says so.
pub(super) fn follow_link(ui: &egui::Ui, st: &mut AppState, raw: &str) {
    if let Some(url) = external_url(raw) {
        ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        return;
    }
    if let Some(scheme) = other_url_scheme(raw) {
        st.toast_err(format!("\u{201c}{scheme}://\u{201d} links aren't opened from documents; only web and e-mail links are"));
        return;
    }
    let Some(dir) = st.outside.as_ref().map(|d| d.dir.clone()) else { return };
    let target = parse_link(raw);
    if target.path.is_empty() {
        if let Some(anchor) = target.anchor.as_deref() {
            jump_to_heading(st, anchor);
        }
        return;
    }
    let (name, path, attachment) = link_file(&dir, &target);
    if !path.is_file() {
        st.toast_err(format!("Couldn\u{2019}t find \u{201c}{name}\u{201d} next to this document"));
    } else if attachment {
        match openable_attachment(&path) {
            Some(real) => spawn_helper(st, open_command(&real), "the file"),
            None => st.toast_err(format!("\u{201c}{name}\u{201d} isn\u{2019}t a kind of file Magnetite opens from a link")),
        }
    } else {
        let opened = open_path(st, &path);
        let Some(anchor) = target.anchor.as_deref() else { return };
        // A link into the Notes database opened a note.
        let jump = |st: &mut AppState| if st.outside.is_some() { jump_to_heading(st, anchor) } else { jump_to_anchor(st, anchor) };
        if opened {
            jump(st);
        } else if st.split.switching() {
            // The other pane has it, and becomes active.
            st.in_other(jump);
        }
    }
}

/// The real path of an attachment a link names, once it is known to be an
/// ordinary file whose own name (after any symbolic link) is one of the
/// attachment kinds. The link's text alone isn't trusted: `photo.png` can be
/// a link to a script, which the system opener would run.
fn openable_attachment(path: &Path) -> Option<PathBuf> {
    openable(path, |real| real.file_name().and_then(|n| n.to_str()).is_some_and(crate::notes::links::is_file_link))
}

/// The real path of the file at `path`, once it is an ordinary file that
/// `kind` accepts by its own name (after any symbolic link): only that is
/// handed to the system's opener.
fn openable(path: &Path, kind: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let real = std::fs::canonicalize(path).ok()?;
    (real.is_file() && kind(&real)).then_some(real)
}

/// The file a link in a document in `dir` names, as shown and as a path,
/// and whether it is an attachment (opened with its own app). The file
/// named exactly comes first, so `README` and `output.log` beside the
/// document are found; a name with no document extension then means the
/// Markdown note, as in notes (`Next` is `Next.md`).
fn link_file(dir: &Path, target: &LinkTarget) -> (String, PathBuf, bool) {
    let at = |name: &str| if target.root { Path::new("/").join(name) } else { dir.join(name) };
    let exact = at(&target.path);
    if crate::notes::links::is_file_link(&target.path) {
        return (target.path.clone(), exact, true);
    }
    if exact.is_file() {
        return (target.path.clone(), exact, false);
    }
    let name = crate::notes::links::with_md(&target.path);
    let path = at(&name);
    (name, path, false)
}

fn jump_to_heading(st: &mut AppState, anchor: &str) {
    let Some(doc) = st.outside.as_ref() else { return };
    let items = doc.format().editing(st.settings.markdown_in_text).outline(&doc.note.text);
    match find_heading(&items, anchor) {
        Some(idx) => editor::jump_to(&mut st.editor, idx),
        None => st.toast(format!("No heading \u{201c}{anchor}\u{201d} in this document")),
    }
}

/// A click or menu choice on a picture: it can be opened or shown in its
/// folder. Changing pictures copies files, which only notes do.
fn image_request(st: &mut AppState, request: Request) {
    let name = |p: &Path| p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
    match request {
        Request::Open(path) => {
            if !attach::looks_like_image(&path) {
                st.toast_err(format!("\u{201c}{}\u{201d} isn't an image, so it isn't opened from the document", name(&path)));
            } else if !path.exists() {
                st.toast_err(format!("\u{201c}{}\u{201d} isn't there anymore", name(&path)));
            } else {
                match openable(&path, attach::looks_like_image) {
                    Some(real) => spawn_helper(st, open_command(&real), "the image"),
                    None => st.toast_err(format!("\u{201c}{}\u{201d} doesn\u{2019}t lead to an image, so it isn\u{2019}t opened", name(&path))),
                }
            }
        }
        Request::Reveal(path) => {
            if path.exists() {
                spawn_helper(st, reveal_command(&path), "the file manager");
            } else {
                st.toast_err(format!("\u{201c}{}\u{201d} isn't there anymore", name(&path)));
            }
        }
        Request::Locate(_) | Request::Use(..) | Request::CopyIn(..) => {
            st.toast_err("Pictures can be changed only in notes in your Notes database. Copy this document into your notes first.");
        }
        // Only notes offer it.
        Request::EditDrawing(..) => {}
        Request::Change(_) | Request::Caret(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_find_the_file_named_exactly_before_the_markdown_note() {
        let dir = std::env::temp_dir().join(format!("magnetite-outside-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Next")).unwrap();
        for name in ["README", "output.log", "Next.md", "Plan.md"] {
            std::fs::write(dir.join(name), "text").unwrap();
        }
        let file = |raw: &str| {
            let (name, path, attachment) = link_file(&dir, &parse_link(raw));
            assert_eq!(path, dir.join(&name), "{raw}");
            (name, attachment)
        };
        assert_eq!(file("README"), ("README".into(), false));
        assert_eq!(file("output.log"), ("output.log".into(), false));
        assert_eq!(file("./Plan.md#Goals"), ("Plan.md".into(), false));
        // A folder named like the note isn't the file: the note is.
        assert_eq!(file("Next"), ("Next.md".into(), false));
        // A missing name without an extension means a note, as in notes.
        assert_eq!(file("Gone"), ("Gone.md".into(), false));
        assert_eq!(file("slides.pdf"), ("slides.pdf".into(), true));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn attachments_open_only_when_the_real_file_is_one() {
        let dir = std::env::temp_dir().join(format!("magnetite-outside-attach-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("album.png")).unwrap();
        std::fs::write(dir.join("slides.pdf"), "pdf").unwrap();
        std::fs::write(dir.join("run.sh"), "echo hi").unwrap();
        let real_dir = std::fs::canonicalize(&dir).unwrap();
        assert_eq!(openable_attachment(&dir.join("slides.pdf")), Some(real_dir.join("slides.pdf")));
        // A folder named like a picture isn't opened.
        assert_eq!(openable_attachment(&dir.join("album.png")), None);
        assert_eq!(openable_attachment(&dir.join("gone.pdf")), None);
        #[cfg(unix)]
        {
            // A picture's name that leads to a script isn't handed to the opener;
            // one that leads to a real attachment opens that file.
            std::os::unix::fs::symlink(dir.join("run.sh"), dir.join("photo.png")).unwrap();
            assert_eq!(openable_attachment(&dir.join("photo.png")), None);
            std::os::unix::fs::symlink(dir.join("slides.pdf"), dir.join("deck.pdf")).unwrap();
            assert_eq!(openable_attachment(&dir.join("deck.pdf")), Some(real_dir.join("slides.pdf")));
            // Pictures too: one whose name leads to a script isn't opened.
            std::fs::write(dir.join("real.png"), "png").unwrap();
            std::os::unix::fs::symlink(dir.join("run.sh"), dir.join("cover.jpg")).unwrap();
            assert_eq!(openable(&dir.join("cover.jpg"), attach::looks_like_image), None);
            assert_eq!(openable(&dir.join("real.png"), attach::looks_like_image), Some(real_dir.join("real.png")));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dropped_files_without_an_extension_open_as_documents() {
        let dir = std::env::temp_dir().join(format!("magnetite-outside-drops-kind-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Folder")).unwrap();
        std::fs::write(dir.join("README"), "text").unwrap();
        assert!(is_document(&dir.join("README")));
        assert!(is_document(&dir.join("Plan.md")));
        // Folders, pictures and calendars are left for the rest of the window.
        assert!(!is_document(&dir.join("Folder")));
        assert!(!is_document(&dir.join("photo.png")));
        assert!(!is_document(&dir.join("classes.ics")));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
