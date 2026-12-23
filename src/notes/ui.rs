//! Notes sidebar tree and note page.
//!
//! * [`sidebar`]: filter box, the "new" menu, the tree of notebooks,
//!   folders and notes (virtualised rows, inline rename, context menus, drag & drop moves)
//!   and the trash.
//! * [`central`]: the notes home page when no note is open, otherwise the note
//!   page: a bar with the formatting controls, the note's location and name
//!   and view controls; the outline, the editor and a status footer.
//!
//! Notes need no title: a new note opens ready for typing, and while a note's
//! name is managed by the editor, saving it updates its filename from the
//! first line. An explicit rename gives the user control over that filename.
//!
//! Notebooks hold other documents too (see [`super::format`]): plain text,
//! LaTeX, code and data files. Each is named and listed like a note, with
//! its extension shown, and opens with the tools of its own format.
//!
//! Everything shown is derived from `st.notes.entries` (names + mtimes only).
//! Per-frame work is limited to the visible rows; derived lists (filter
//! matches, recent notes, outline) are cached and rebuilt only when the data
//! they come from changes. UI code never touches the filesystem directly
//! except through `NoteStore`, and every error becomes a toast.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use chrono::{Datelike, NaiveDate, NaiveDateTime};
use eframe::egui::{
    self,
    text::{CCursor, CCursorRange, LayoutJob, TextWrapping},
    Align, Align2, Color32, FontId, Key, Layout, Margin, Pos2, Rect, RichText, Sense, Stroke, TextFormat,
    UiBuilder,
};

use crate::customize::{LayoutItem, NoteNav};
use crate::icons::{self, Icon};
use crate::model::{contains_ci, At};
use crate::model::ImageStorage;
use crate::notes::editor;
use crate::notes::images::{
    attach, clean_folder,
    import::{Done, Imports, Purpose},
    links,
    view::Request,
};
use crate::notes::format::{self, Format, Kind, Lang};
use crate::shortcuts::Action as Shortcut;
use crate::notes::links::{
    external_url, heading_matches, is_file_link, join_rel, link_stem, name_order, other_url_scheme, parse_link,
    LinkIndex, LinkTarget, Names, Retitle,
};
#[cfg(test)]
use crate::notes::links::{percent_decode, slug};
use crate::notes::marks::NoteMarks;
use crate::notes::order::FolderKind;
use crate::notes::store::{parent_rel, sanitize_component, Chosen, NoteEntry, OpenNote, MAX_DEPTH};
use crate::state::{AppState, Confirm, ConfirmAction};

mod linking;
pub(crate) use linking::{linked_into, links_after, links_before};
mod manage;
pub(crate) use manage::{make_folder, move_into, name_of, note_links, rename_item, send_to_trash, OpError};
use crate::theme::{self, Palette};

mod history;
pub(crate) mod starred;
pub(crate) mod trash;

mod graph;
pub(crate) use graph::GraphView;
mod trail;
mod outside;
pub(crate) use outside::take_dropped;

/// Height of a tree row (all rows are equal so the tree can be virtualised).
const ROW_H: f32 = crate::widgets::NAV_ROW_H;
/// Horizontal indent per tree level.
const INDENT: f32 = 14.0;
const OUTLINE_ROW_H: f32 = 22.0;
const RECENT_COUNT: usize = 6;
/// Bytes of a recent note read for the words its card shows.
const SNIPPET_BYTES: u64 = 2048;
/// Characters of a note a card shows.
const SNIPPET_CHARS: usize = 140;
/// The outline panel is only shown when the note area is at least this wide.
const OUTLINE_MIN_WIDTH: f32 = 900.0;
/// Below this width the formatting controls get their own row in the note bar.
const SHARED_BAR_MIN: f32 = 650.0;
/// Room the formatting controls leave for the view controls and the note's name.
const BAR_RIGHT_RESERVE: f32 = 280.0;
const UNTITLED: &str = "Untitled";
/// Longest name a file may get (matches `store::sanitize_component`).
const NAME_LIMIT: usize = 120;
/// Notes named after their first line use at most this many characters of it.
const AUTO_NAME_CHARS: usize = 60;
const TITLE_ID: &str = "notes_title_edit";
const RENAME_ID: &str = "notes_tree_rename";
const NEW_FOLDER_ID: &str = "notes_new_folder";
// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Drag-and-drop payload for a note or folder: its path relative to the
/// notes root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteDrag(pub String);

/// Something to make once the page is drawn (see `leave`).
#[derive(Clone, Debug, PartialEq)]
pub enum NewItem {
    /// A note in the default format, in this folder or where new notes go.
    Note(Option<String>),
    Document(Option<String>, Format),
    Outside(PathBuf),
    Template(Template),
    Daily,
}

/// Starter content for new notes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Template {
    Lecture,
    Meeting,
    WeeklyReview,
    Blank,
}

impl Template {
    pub const ALL: [Template; 4] = [Template::Lecture, Template::Meeting, Template::WeeklyReview, Template::Blank];

    pub fn label(self) -> &'static str {
        match self {
            Template::Lecture => "Lecture notes",
            Template::Meeting => "Meeting notes",
            Template::WeeklyReview => "Weekly review",
            Template::Blank => "Blank note",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Template::Lecture => "Course, date, key ideas, notes, questions and a summary",
            Template::Meeting => "Attendees, agenda, notes, decisions and action items",
            Template::WeeklyReview => "Wins, challenges, lessons and next week's plan",
            Template::Blank => "An empty note",
        }
    }
}

/// Where the caret goes in a note that was just created.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Caret {
    Start,
    /// After the first line (a template's heading), ready to retitle it.
    FirstLineEnd,
    End,
}

/// How the name field should take focus on the next frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum TitleFocus {
    #[default]
    None,
    /// Focus with the whole title selected (typing replaces it).
    SelectAll,
}


/// Inline rename of a tree item.
struct Rename {
    rel: String,
    /// Name before editing (file stem / folder name).
    orig: String,
    buf: String,
    focus: bool,
}

/// Inline "new notebook" / "new folder" name prompt.
struct NewFolder {
    /// Parent folder ("" = top level).
    parent: String,
    kind: FolderKind,
    buf: String,
    focus: bool,
}

/// Identifies one state of `st.notes.entries` (every scan replaces them).
type ScanKey = (Option<Instant>, usize);

#[derive(Default)]
struct OutlineCache {
    valid: bool,
    stale: bool,
    format: Format,
    rel: String,
    len: usize,
    hash: u64,
    items: Vec<(u8, String, usize)>,
}

#[derive(Default)]
struct HomeCache {
    key: Option<ScanKey>,
    /// Whether .txt documents were read as Markdown for the snippets.
    markdown_in_text: bool,
    /// Indices into `entries` of the most recently modified notes.
    recent: Vec<usize>,
    /// The first words of each recent note, read once per scan.
    snippets: Vec<String>,
    /// Notebooks that aren't in another one, and how many notes each holds.
    notebooks: Vec<(String, usize)>,
    /// How many notes there are in all.
    notes: usize,
}

/// Which document chooser to show, and how to handle its answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileDialog {
    Open,
    New,
}

/// UI state of the notes section (lives in `AppState::notes_ui`).
pub struct NotesUi {
    /// Path of the open note whose automatic filename update failed, or
    /// waits for a move.
    rename_pending: std::collections::BTreeSet<String>,
    /// Set by New note (its shortcut, the palette, the buttons), a template
    /// and the daily note: made once the page is drawn.
    pub request_new: Option<NewItem>,
    /// Set by the Open file shortcut and the palette: show the file chooser.
    pub request_file: Option<FileDialog>,
    /// Set by Cmd+Alt+Shift+H and the palette: show the open note's versions.
    pub request_history: bool,
    /// Set by the graph shortcut and the palette: show the note graph.
    pub request_graph: bool,
    /// Set by Print (the button, the menu, the shortcut and the palette):
    /// the note to print once what was typed before is in it (`leave`).
    pub request_print: Option<String>,
    /// Back (true) and Forward (false) presses from the shortcuts, in order.
    pub request_nav: Vec<bool>,
    /// Frames `request_nav` and `request_graph` have waited for the editor
    /// without it getting further.
    leave_waits: u16,
    /// Input queued in the editor when `leave` last waited for it.
    leave_queued: Option<usize>,
    /// Expanded folders (rel paths).
    expanded: HashSet<String>,
    /// Folder new notes go into (last opened note's folder or clicked
    /// folder), "" being the top level.
    current_folder: Option<String>,
    rename: Option<Rename>,
    new_folder: Option<NewFolder>,
    filter: String,
    filter_dirty: bool,
    filter_key: ScanKey,
    filter_mask: Vec<bool>,
    /// Reused buffer: entry indices of the visible tree rows.
    rows: Vec<usize>,
    pub(crate) show_trash: bool,
    starred: starred::Section,
    /// Last automatic check and the retention period used.
    trash_check: Option<(NaiveDateTime, u32)>,
    /// A failed automatic deletion was reported (once is enough).
    trash_failed: bool,
    /// Cached `NoteStore::trash_items()` (reads the disk, so not every frame).
    trash: Option<Vec<(String, String)>>,
    outline: OutlineCache,
    title_buf: String,
    /// Rel path of the note `title_buf` belongs to.
    title_for: Option<String>,
    title_focus: TitleFocus,
    last_rescan: Option<Instant>,
    last_pass: Option<u64>,
    was_focused: bool,
    confirm_was_open: bool,
    /// Open note whose ancestors were last auto-expanded.
    revealed_for: Option<String>,
    /// Scroll the tree so this rel is visible (one-shot).
    scroll_to: Option<String>,
    /// (rel, disk mtime) we already warned about (external change / deletion).
    /// The open note and the disk content hash last warned about (`None` = removed).
    conflict_warned: Option<(String, Option<u64>)>,
    home: HomeCache,
    /// Measured height of the sidebar's bottom area (trash), last frame.
    bottom_h: f32,
    /// Tree scroll offset and viewport height, last frame.
    tree_scroll: (f32, f32),
    /// File-manager processes we launched; reaped without blocking.
    /// Running helper processes and what each one opens (for error reports).
    children: Vec<(Child, String)>,
    /// The open note's version history, shown instead of the editor.
    history: Option<history::HistoryView>,
    /// Image files being added to notes.
    imports: Imports,
    /// The file chooser, open to pick an image for a note.
    image_pick: Option<ImagePick>,
    /// Where every note's links lead, and which notes link to each note.
    links: LinkIndex,
    /// Links that could not be updated after a move (shown as a warning).
    link_problems: Vec<linking::LinkProblem>,
    /// The open note's backlinks and broken links, for the side panel.
    linked_from: linking::LinkedFrom,
    /// The note graph, shown instead of the note while `graph.shown`.
    graph: GraphView,
    /// The places visited, for Back and Forward.
    trail: trail::Trail,
    /// Open file… and the documents opened from other folders.
    opener: outside::Opener,
    /// Set by Print while a document from another folder is open: that
    /// document, to print once what was typed before is in it (`leave`).
    pub request_print_outside: Option<PathBuf>,
    /// A document to open (dropped, chosen, or from the recent list), once
    /// `leave` has let the editor finish what was typed.
    pub request_open: Option<PathBuf>,
    /// A note picked in the sidebar or a list, opened once `leave` has let
    /// the editor finish what was typed in the page it replaces.
    pub request_note: Option<String>,
    /// Return to all notes (Home, Close), once `leave` has let the editor
    /// finish what was typed in the page it leaves.
    pub request_home: bool,
    /// Copy into notes or Keep both for that document, once `leave` has
    /// let the editor finish what was typed in it.
    request_keep: Option<(PathBuf, outside::Keep)>,
    /// The pass in which the open note's or document's editor was last
    /// drawn: only then can what was typed into it settle.
    pub editor_pass: Option<u64>,
}

/// A file chooser asking for an image, and what it is for.
struct ImagePick {
    rx: Receiver<crate::feeds::Picked>,
    note: String,
    purpose: Purpose,
}

impl Default for NotesUi {
    fn default() -> Self {
        Self {
            rename_pending: std::collections::BTreeSet::new(),
            request_new: None,
            request_file: None,
            request_history: false,
            request_graph: false,
            request_print: None,
            request_nav: Vec::new(),
            leave_waits: 0,
            leave_queued: None,
            expanded: HashSet::new(),
            current_folder: None,
            rename: None,
            new_folder: None,
            filter: String::new(),
            filter_dirty: true,
            filter_key: (None, 0),
            filter_mask: Vec::new(),
            rows: Vec::new(),
            show_trash: false,
            starred: starred::Section::default(),
            trash_check: None,
            trash_failed: false,
            trash: None,
            outline: OutlineCache::default(),
            title_buf: String::new(),
            title_for: None,
            title_focus: TitleFocus::None,
            last_rescan: None,
            last_pass: None,
            was_focused: true,
            confirm_was_open: false,
            revealed_for: None,
            scroll_to: None,
            conflict_warned: None,
            home: HomeCache::default(),
            bottom_h: 34.0,
            tree_scroll: (0.0, 0.0),
            children: Vec::new(),
            history: None,
            imports: Imports::default(),
            image_pick: None,
            links: LinkIndex::default(),
            link_problems: Vec::new(),
            linked_from: linking::LinkedFrom::default(),
            graph: GraphView::default(),
            trail: trail::Trail::default(),
            opener: outside::Opener::default(),
            request_print_outside: None,
            request_open: None,
            request_note: None,
            request_home: false,
            request_keep: None,
            editor_pass: None,
        }
    }
}

impl NotesUi {
    /// Whether images are still being copied into the notes folder.
    pub fn adding_images(&self) -> bool {
        self.imports.busy()
    }

    /// Whether the file chooser for a picture is open: its file comes back
    /// to this window only.
    pub fn choosing_image(&self) -> bool {
        self.image_pick.is_some()
    }

    /// Leave the version history, back to the note. Returns whether it was open.
    pub fn close_history(&mut self) -> bool {
        self.history.take().is_some()
    }
}

/// Deferred UI actions: widgets record what the user asked for, and the
/// actions run after drawing, when `AppState` can be borrowed freely.
enum Action {
    Open(String),
    ToggleDir(String),
    RevealDir(String),
    StartRename(String, String),
    /// The same, in its row under Starred.
    RenameStarred(String, String),
    /// Pin a note, or (false) unpin it.
    Pin(String, bool),
    /// Star a note, or (false) take its star away.
    Star(String, bool),
    /// Put a note at a place among the starred ones, starring it if it
    /// isn't yet.
    PlaceStarred(String, At<String>),
    CommitRename,
    CancelRename,
    /// Ask the name of a new notebook or folder in this folder.
    PromptFolder(String, FolderKind),
    /// Show this folder as a notebook, or as a plain folder.
    SetKind(String, FolderKind),
    /// New notes go to the top level.
    SelectTopLevel,
    CommitNewFolder,
    CancelNewFolder,
    /// In a folder (or the current one), in the default format.
    NewNote(Option<String>),
    NewDocument(Option<String>, Format),
    ChangeFormat(Format),
    /// Save, then open the file with the system's default app.
    OpenExternally(String),
    Template(Template),
    Daily,
    MoveTo(String, String),
    /// Put the item at `.0` in folder `.1` ("" = the top level) at `.2`
    /// among its items (drag and drop, Move up / Move down).
    Place(String, String, At<String>),
    Reveal(String),
    CopyPath(String),
    CreateTask(String),
    Archive(String),
    Delete(String),
    Restore(String),
    /// Permanently delete this trash item, or all of them.
    EmptyTrash(Option<String>),
    OpenTrash,
    OpenFirstMatch,
    OpenRoot,
    CommitTitle,
    FocusTitle,
    /// Back to the text after naming the note.
    FocusBody,
    CloseNote,
    CopyMarkdown,
    ToggleMarkdownSource,
    ToggleOutline,
    ToggleReading,
    JumpTo(usize),
    Link(String),
    History,
    Print,
    InsertImage,
    /// Open a note with the caret at a char index (a link to the open note).
    OpenAt(String, usize),
    /// Create the note a link inserted from the suggestions names.
    CreateLinked(String),
    RetryLinks,
    DismissLinkProblems,
    /// The graph around the open note (or of every note).
    ShowGraph,
    CloseGraph,
    /// Open a note from the graph (it is marked there to come back to).
    GraphOpen(String),
    /// The graph around this note.
    GraphAround(String),
    GraphZoom(f32),
    GraphFit,
    GraphRelayout,
    /// Show a note in the sidebar tree.
    RevealNote(String),
    /// Back (true) or forward (false).
    Go(bool),
    /// About documents from other folders.
    Outside(outside::Cmd),
}

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

/// The notes sidebar: filter, "new" menu, tree and trash.
pub fn sidebar(ui: &mut egui::Ui, st: &mut AppState) {
    tick(ui, st);
    let pal = theme::palette(ui, &st.settings);
    let mut actions: Vec<Action> = Vec::new();

    ui.add_space(4.0);
    sidebar_header(ui, st, &mut actions);
    ui.add_space(2.0);
    refresh_filter(st);

    // Items before the notebooks sit above the tree; items after them are
    // pinned to the bottom (Trash, by default).
    let items = st.settings.note_sidebar.shown::<NoteNav>();
    if items.is_empty() {
        crate::app::MagnetiteApp::empty_sidebar(ui, st);
    }
    let tree_at = items.iter().position(|i| *i == NoteNav::Notebooks);
    let (above, below) = match tree_at {
        Some(i) => (&items[..i], &items[i + 1..]),
        None => (&items[..], &[][..]),
    };
    ui.spacing_mut().item_spacing.y = 2.0;
    for &item in above {
        nav_item(ui, st, item, &pal, &mut actions);
    }
    new_folder_prompt(ui, st, &pal, &mut actions);
    if tree_at.is_none() {
        apply_all(ui, st, actions);
        return;
    }

    // The tree fills the middle. The bottom area's height is measured each
    // frame; if it changes we redo the pass (no visible jump).
    let full = ui.available_rect_before_wrap();
    let bottom_h = st.notes_ui.bottom_h.clamp(0.0, (full.height() * 0.75).max(0.0));
    let split_y = (full.bottom() - bottom_h).max(full.top());
    let tree_rect = Rect::from_min_max(full.min, egui::pos2(full.right(), split_y));
    let bottom_rect = Rect::from_min_max(egui::pos2(full.left(), split_y), full.max);

    ui.scope_builder(UiBuilder::new().max_rect(tree_rect).id_salt("notes_tree_area"), |ui| {
        tree_area(ui, st, &pal, &mut actions);
    });
    let used = ui
        .scope_builder(UiBuilder::new().max_rect(bottom_rect).id_salt("notes_bottom_area"), |ui| {
            bottom_area(ui, st, &pal, below, &mut actions);
        })
        .response
        .rect
        .height();
    if (used - st.notes_ui.bottom_h).abs() > 0.5 {
        st.notes_ui.bottom_h = used;
        ui.ctx().request_discard("notes sidebar layout");
    }

    drag_ghost(ui, st, &pal);
    apply_all(ui, st, actions);
}

/// The notes main area: home page or the open note.
pub fn central(ui: &mut egui::Ui, st: &mut AppState) {
    tick(ui, st);
    // The sidebar (drawn first) may have opened another note this pass.
    sync_open_note(st);
    let editing = if graph::page(ui, st) {
        false
    } else if st.outside.is_some() {
        outside::page(ui, st);
        true
    } else if st.open_note.is_some() {
        note_page(ui, st);
        // Not its version history.
        st.notes_ui.history.is_none()
    } else {
        home_page(ui, st);
        false
    };
    if editing {
        st.notes_ui.editor_pass = Some(ui.ctx().cumulative_pass_nr());
    } else {
        st.editor.trim_hidden_images(ui.ctx());
    }
    leave(ui, st, editing);
}

/// Frames Print, Back, Forward and the graph wait for an input method
/// composition to end, or for queued input that stopped going down.
const LEAVE_WAIT_FRAMES: u16 = 30;

/// Print, New note, opening a note or document, Home, Back, Forward and the graph, once
/// the note page has been drawn: what was typed before their keys (in the
/// same frame, or waiting behind a command) is then in the note that is
/// printed, or saved and left.
fn leave(ui: &egui::Ui, st: &mut AppState, editing: bool) {
    let nui = &st.notes_ui;
    if nui.request_nav.is_empty()
        && !nui.request_graph
        && nui.request_new.is_none()
        && nui.request_open.is_none()
        && nui.request_note.is_none()
        && !nui.request_home
        && nui.request_print.is_none()
        && nui.request_print_outside.is_none()
        && nui.request_keep.is_none()
    {
        return;
    }
    ui.ctx().request_repaint();
    if editing && !editor::settled(&st.editor) {
        let queued = editor::queued(&st.editor);
        let nui = &mut st.notes_ui;
        // Queued input is written a command a frame: wait for as long as it
        // goes down.
        if nui.leave_queued.is_some_and(|was| queued < was) {
            nui.leave_waits = 0;
        }
        nui.leave_queued = Some(queued);
        if nui.leave_waits < LEAVE_WAIT_FRAMES {
            nui.leave_waits += 1;
            return;
        }
        nui.leave_waits = 0;
        nui.leave_queued = None;
        if queued > 0 {
            // It stopped: stay rather than lose what was typed.
            let leaving = !nui.request_nav.is_empty()
                || nui.request_graph
                || nui.request_new.is_some()
                || nui.request_open.is_some()
                || nui.request_note.is_some()
                || nui.request_home;
            nui.request_nav.clear();
            nui.request_graph = false;
            nui.request_new = None;
            nui.request_open = None;
            nui.request_note = None;
            nui.request_home = false;
            nui.request_print = None;
            nui.request_print_outside = None;
            let copying = nui.request_keep.take().is_some();
            st.toast_err(if leaving {
                "Stayed on this note: what you typed is still being written. Try again."
            } else if copying {
                "Didn\u{2019}t copy it: what you typed is still being written. Try again."
            } else {
                "Didn\u{2019}t print: what you typed is still being written. Try again."
            });
            return;
        }
        // Still composing. Going elsewhere ends the composition, but the
        // page would be printed or copied without it.
        if nui.request_print.take().is_some() | nui.request_print_outside.take().is_some() {
            st.toast_err("Didn\u{2019}t print: finish what you\u{2019}re typing, then try again.");
        }
        if st.notes_ui.request_keep.take().is_some() {
            st.toast_err("Didn\u{2019}t copy it: finish what you\u{2019}re typing, then try again.");
        }
    }
    st.notes_ui.leave_waits = 0;
    st.notes_ui.leave_queued = None;
    // The note Print was asked for in, before going anywhere else.
    if let Some(target) = st.notes_ui.request_print.take() {
        if st.open_note.as_ref().is_some_and(|n| n.rel == target) {
            super::print::print_open_note(st);
        } else {
            st.toast_err(format!("Didn\u{2019}t print \u{201c}{}\u{201d}: it is no longer open.", display_name(&target)));
        }
    }
    if let Some(target) = st.notes_ui.request_print_outside.take() {
        if st.outside.as_ref().is_some_and(|d| d.path == target) {
            super::print::print_outside(st);
        } else {
            st.toast_err(format!("Didn\u{2019}t print \u{201c}{}\u{201d}: it is no longer open.", crate::notes::outside::file_name(&target)));
        }
    }
    if let Some((target, keep)) = st.notes_ui.request_keep.take() {
        if st.outside.as_ref().is_some_and(|d| d.path == target) {
            outside::keep(st, keep);
        }
    }
    // A confirmed file name owns this transition. A simultaneous drop,
    // sidebar click or navigation key must not hide the file we just made
    // or take the user away from their current text if creation fails.
    if matches!(st.notes_ui.request_new, Some(NewItem::Outside(_))) {
        let nui = &mut st.notes_ui;
        nui.request_home = false;
        nui.request_note = None;
        nui.request_open = None;
        nui.request_graph = false;
        nui.request_nav.clear();
    }
    if std::mem::take(&mut st.notes_ui.request_home) {
        commit_title(st);
        if st.save_open_note() && st.leave_outside() {
            st.open_note = None;
            st.notes_ui.graph.shown = false;
        }
    }
    match st.notes_ui.request_new.take() {
        Some(NewItem::Note(folder)) => {
            let format = st.settings.note_kind().note_format();
            new_document(st, folder.as_deref(), format);
        }
        Some(NewItem::Document(folder, format)) => {
            new_document(st, folder.as_deref(), format);
        }
        Some(NewItem::Outside(path)) => outside::create(st, &path),
        Some(NewItem::Template(t)) => new_from_template(st, t),
        Some(NewItem::Daily) => open_daily(st),
        None => {}
    }
    if let Some(rel) = st.notes_ui.request_note.take() {
        open_note(st, &rel);
    }
    if let Some(path) = st.notes_ui.request_open.take() {
        outside::open_path(st, &path);
    }
    if std::mem::take(&mut st.notes_ui.request_graph) {
        graph::show(st);
    }
    for back in std::mem::take(&mut st.notes_ui.request_nav) {
        trail::go(st, back);
    }
}

// ---------------------------------------------------------------------------
// Per-frame housekeeping
// ---------------------------------------------------------------------------

/// Runs once per pass (from whichever of `sidebar` / `central` comes first;
/// the sidebar is hidden in focus mode).
fn tick(ui: &egui::Ui, st: &mut AppState) {
    let ctx = ui.ctx();
    let pass = ctx.cumulative_pass_nr();
    if st.notes_ui.last_pass == Some(pass) {
        return;
    }
    st.notes_ui.last_pass = Some(pass);

    // Reap finished helper processes (file manager launches) without blocking.
    let mut failed = Vec::new();
    st.notes_ui.children.retain_mut(|(child, what)| match child.try_wait() {
        Ok(None) => true,
        // Explorer reports a failure status even after it opened the item.
        Ok(Some(status)) if !status.success() && !cfg!(windows) => {
            failed.push(format!("Could not open {what} (the system opener exited with {status})"));
            false
        }
        _ => false,
    });
    for message in failed {
        st.toast_err(message);
    }

    // A confirmation dialog just closed: the trash may have changed.
    let confirm_open = st.confirm.is_some();
    if st.notes_ui.confirm_was_open && !confirm_open {
        st.notes_ui.trash = None;
    }
    st.notes_ui.confirm_was_open = confirm_open;

    // Cheap periodic rescan to pick up external changes; immediately when
    // the window regains focus (e.g. after editing a file elsewhere).
    let focused = ctx.input(|i| i.focused);
    let regained = focused && !st.notes_ui.was_focused;
    st.notes_ui.was_focused = focused;
    let last = match (st.notes.last_scan, st.notes_ui.last_rescan) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    // At most this often while visible and focused (Settings > Notes).
    let every = st.settings.notes_rescan();
    let due = last.is_none_or(|t| t.elapsed() >= every);
    let look = regained || (focused && due);
    if look {
        rescan(st, regained);
    }
    // A document from another folder is looked at as often; its text is
    // read again when the window comes back (otherwise only if its size or
    // time changed).
    if let Some(dialog) = st.notes_ui.request_file.take() {
        outside::choose(ctx, st, dialog);
    }
    outside::tick(ctx, st, look, regained);

    // A print asked for first is of the note open now (`leave` prints once
    // the page is drawn): what would take that note's place waits for it.
    // (New note waits in `leave` too.)
    let printing = st.notes_ui.request_print.is_some() || st.notes_ui.request_print_outside.is_some();
    if st.outside.is_some() && std::mem::take(&mut st.notes_ui.request_history) {
        st.toast("Version history is kept for notes in your Notes database. Copy this document into your notes to keep its versions.");
    } else if !printing && std::mem::take(&mut st.notes_ui.request_history) {
        history::open(st);
        // It shows in place of the graph, if the note could be saved.
        if st.notes_ui.history.is_some() {
            st.notes_ui.graph.shown = false;
        }
    }
    images_tick(ctx, st);

    sync_open_note(st);
    // Re-reads only the notes that changed since the last scan.
    if st.notes_ui.links.stale(&st.notes) {
        linking::refresh_index(st);
    }
    // A mouse's back and forward buttons work like the shortcuts (and are
    // gone to after the page is drawn, in `leave`).
    if !st.notes_ui.show_trash && st.confirm.is_none() && !st.palette.open {
        let (back, forward) = ctx.input(|i| {
            (i.pointer.button_pressed(egui::PointerButton::Extra1), i.pointer.button_pressed(egui::PointerButton::Extra2))
        });
        if back || forward {
            st.notes_ui.request_nav.push(back);
        }
    }
    trail::observe(st);
}

/// Keep the hidden shared image folder in step with Settings, and take
/// finished image copies and file choices.
pub(crate) fn images_tick(ctx: &egui::Context, st: &mut AppState) {
    let folder = clean_folder(&st.settings.image_folder).unwrap_or_else(|| crate::model::DEFAULT_IMAGE_FOLDER.to_owned());
    if st.notes.image_folder != folder {
        st.notes.image_folder = folder;
        st.notes.scan();
    }
    st.notes.markdown_in_text = st.settings.markdown_in_text;
    for done in st.notes_ui.imports.take(&st.notes) {
        finish_import(st, done);
    }
    for (file, e) in st.notes_ui.imports.discard_errors() {
        st.toast_err(format!("Could not remove the unused copy \u{201c}{}\u{201d}: {e}", display_name(&file)));
    }
    let Some(pick) = st.notes_ui.image_pick.as_ref() else { return };
    let Some(result) = crate::feeds::poll(&pick.rx) else { return };
    let Some(pick) = st.notes_ui.image_pick.take() else { return };
    if let Some(Ok(Some(path))) = result {
        st.editor.chosen(pick.purpose.mark());
        let storage = st.settings.image_storage;
        add_images(ctx, st, pick.note, vec![path], pick.purpose, storage);
        return;
    }
    // Nothing chosen: nothing will arrive at the place it was for.
    st.editor.release_mark(pick.purpose.mark());
    match result {
        Some(Err(e)) => st.toast_err(e),
        None => st.toast_err("The file chooser closed without an answer"),
        _ => {}
    }
}

/// Add image files to the note at `note`, in the background.
fn add_images(ctx: &egui::Context, st: &mut AppState, note: String, files: Vec<PathBuf>, purpose: Purpose, storage: ImageStorage) {
    // The folder in effect, as the notes tree hides it (Settings may hold an invalid one).
    let (root, shared) = (st.notes.root.clone(), st.notes.image_folder.clone());
    let storage = attach::storage_for(&note, storage);
    st.notes_ui.imports.start(ctx, root, note, files, purpose, storage, shared);
}

/// Put a finished image copy into its note: at the caret, or as the new
/// file of an image that was missing.
fn finish_import(st: &mut AppState, done: Done) {
    let name = done.source.file_name().map_or_else(|| done.source.display().to_string(), |n| n.to_string_lossy().into_owned());
    let added = match done.result {
        Ok(added) => added,
        Err(e) => {
            st.editor.release_mark(done.purpose.mark());
            st.toast_err(format!("Couldn't add \u{201c}{name}\u{201d}: {e}"));
            return;
        }
    };
    // Its mark goes with the note: once the note was closed (even if it was
    // opened again since), the picture has no place, and a copy nothing
    // links to is taken back.
    let open = st.open_note.as_ref().filter(|n| n.rel == done.note && done.purpose.mark().is_none_or(|m| st.editor.has_mark(m)));
    let Some(note) = open else {
        st.editor.release_mark(done.purpose.mark());
        st.notes_ui.imports.discard(&st.notes, &added);
        st.toast(format!("\u{201c}{name}\u{201d} wasn't added: \u{201c}{}\u{201d} was closed first", display_name(&done.note)));
        return;
    };
    // Markdown in plain text may have been turned off meanwhile.
    if editing_format(st, note) != Format::Markdown {
        st.editor.release_mark(done.purpose.mark());
        st.notes_ui.imports.discard(&st.notes, &added);
        st.toast(format!("\u{201c}{name}\u{201d} wasn't added: \u{201c}{}\u{201d} isn't edited as Markdown now", display_name(&done.note)));
        return;
    }
    // The file may sit where a missing image was looked for: look again now.
    let file = links::parse_destination(&added.dest).and_then(|d| attach::resolve_file(&st.notes.root, &note.rel, &d.target));
    if let Some(file) = file {
        st.editor.refresh_image(&file);
    }
    match done.purpose {
        Purpose::Insert(mark) => st.editor.insert_image(added.markup, mark),
        Purpose::Relink(relink) => st.editor.relink_image(relink, added.dest),
    }
}

/// Ask for an image file for the open note.
fn pick_image(ctx: &egui::Context, st: &mut AppState, purpose: Purpose) {
    // One chooser at a time.
    let Some(note) = st.open_note.as_ref().map(|n| n.rel.clone()).filter(|_| st.notes_ui.image_pick.is_none()) else {
        st.editor.release_mark(purpose.mark());
        return;
    };
    let rx = crate::feeds::start_pick(ctx.clone(), crate::feeds::PickKind::Image);
    st.notes_ui.image_pick = Some(ImagePick { rx, note, purpose });
}

/// Carry out what a click or menu choice on an image asked for.
fn image_request(ctx: &egui::Context, st: &mut AppState, request: Request) {
    let Some(note) = st.open_note.as_ref().map(|n| n.rel.clone()) else { return };
    let name = |p: &Path| p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
    match request {
        Request::Open(path) => {
            // Only ever hand an image to the system opener, never a program
            // or script that a note's link names.
            if !attach::looks_like_image(&path) {
                st.toast_err(format!("\u{201c}{}\u{201d} isn't an image, so it isn't opened from the note", name(&path)));
            } else if !path.is_file() {
                st.toast_err(format!("\u{201c}{}\u{201d} isn't there anymore", name(&path)));
            } else {
                spawn_helper(st, open_command(&path), "the image");
            }
        }
        Request::Reveal(path) => {
            if path.exists() {
                spawn_helper(st, reveal_command(&path), "the file manager");
            } else {
                st.toast_err(format!("\u{201c}{}\u{201d} isn't there anymore", name(&path)));
            }
        }
        Request::Locate(relink) => pick_image(ctx, st, Purpose::Relink(relink)),
        Request::Use(relink, file) => {
            let storage = st.settings.image_storage;
            add_images(ctx, st, note, vec![file], Purpose::Relink(relink), storage);
        }
        Request::CopyIn(relink, file) => {
            let storage = match st.settings.image_storage {
                ImageStorage::LinkOriginal => ImageStorage::NoteFolder,
                storage => storage,
            };
            add_images(ctx, st, note, vec![file], Purpose::Relink(relink), storage);
        }
        // The editor makes these itself.
        Request::Change(_) | Request::Caret(_) => {}
    }
}

/// Another program (an AI assistant) changed files under the notes folder:
/// show new notes, and the open note's new text when it has no unsaved
/// changes (otherwise both versions are kept when it is saved).
pub fn outside_change(st: &mut AppState) {
    rescan(st, false);
}

fn rescan(st: &mut AppState, refresh_trash: bool) {
    st.notes.scan();
    st.notes_ui.last_rescan = Some(Instant::now());
    if refresh_trash {
        st.notes_ui.trash = None;
    }
    let entries = &st.notes.entries;
    let nui = &mut st.notes_ui;
    nui.expanded.retain(|k| entries.iter().any(|e| e.is_dir && e.rel == *k));
    // Drop inline edits whose item disappeared (deleted / moved elsewhere).
    if nui.rename.as_ref().is_some_and(|r| !entries.iter().any(|e| e.rel == r.rel)) {
        nui.rename = None;
    }
    if nui.new_folder.as_ref().is_some_and(|f| !f.parent.is_empty() && !is_dir(entries, &f.parent)) {
        nui.new_folder = None;
    }
    if nui.current_folder.as_deref().is_some_and(|f| !f.is_empty() && !is_dir(entries, f)) {
        nui.current_folder = None;
    }
    check_external_change(st);
}

/// Detect edits made to the open note by other programs. The content is
/// compared, not only the modification time: sync tools can replace a file
/// and keep its timestamp, and a save can land between reading a note and
/// reading its timestamp.
fn check_external_change(st: &mut AppState) {
    let Some(note) = st.open_note.as_ref() else { return };
    let rel = note.rel.clone();
    let title = note.title().to_string();
    let disk_note = match st.notes.open(&rel) {
        Ok(n) => n,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Deleted or moved by another program: keep the text (an edit saves it again).
            let key = Some((rel, None));
            if st.notes_ui.conflict_warned != key {
                st.notes_ui.conflict_warned = key;
                st.toast(format!("\u{201c}{title}\u{201d} was removed from disk. Your text is still open; editing it saves it again."));
            }
            return;
        }
        Err(_) => return, // unreadable right now; try again next rescan
    };
    let Some(note) = st.open_note.as_mut() else { return };
    if disk_note.saved_hash == note.saved_hash {
        // Unchanged, or only touched (e.g. by a sync tool): content is what we have.
        note.disk_mtime = disk_note.disk_mtime;
        // Back on disk: warn again if it disappears later.
        if st.notes_ui.conflict_warned.as_ref().is_some_and(|(r, hash)| *r == rel && hash.is_none()) {
            st.notes_ui.conflict_warned = None;
        }
        return;
    }
    let key = Some((rel, Some(disk_note.saved_hash)));
    if !note.is_dirty() {
        // The text Magnetite saved stays recoverable as a version.
        if let Err(e) = st.notes.keep_before_reload(note) {
            st.toast_err(format!("Could not keep the replaced text as a version: {e}"));
        }
        st.open_note = Some(disk_note);
        history::reload(st);
        st.editor.on_note_reloaded();
        st.notes_ui.outline.stale = true;
        check_auto_name(st);
    } else if st.notes_ui.conflict_warned != key {
        st.notes_ui.conflict_warned = key;
        st.toast_err(format!("\u{201c}{title}\u{201d} changed on disk; both versions will be kept when you save"));
    }
}

/// Keep tree expansion, current folder and the title buffer in step with the
/// open note (which can also be changed by the palette, links, etc.).
fn sync_open_note(st: &mut AppState) {
    let nui = &mut st.notes_ui;
    let Some(note) = st.open_note.as_ref() else {
        nui.revealed_for = None;
        nui.title_for = None;
        return;
    };
    if nui.revealed_for.as_deref() != Some(note.rel.as_str()) {
        for a in ancestors(&note.rel) {
            if !nui.expanded.contains(a) {
                nui.expanded.insert(a.to_string());
            }
        }
        nui.current_folder = Some(parent_rel(&note.rel).to_owned());
        nui.scroll_to = Some(note.rel.clone());
        nui.revealed_for = Some(note.rel.clone());
    }
    if nui.title_for.as_deref() != Some(note.rel.as_str()) {
        nui.title_buf.clear();
        nui.title_buf.push_str(note.title());
        nui.title_for = Some(note.rel.clone());
    }
}

fn scan_key(st: &AppState) -> ScanKey {
    (st.notes.last_scan, st.notes.entries.len())
}

// ---------------------------------------------------------------------------
// Sidebar
// ---------------------------------------------------------------------------

fn sidebar_header(ui: &mut egui::Ui, st: &mut AppState, actions: &mut Vec<Action>) {
    let new_note_keys = st.keymap.hint(Shortcut::NewNote);
    let open_file_keys = st.keymap.hint(Shortcut::OpenFile);
    let default = st.settings.note_kind().note_format();
    let target = target_folder(st);
    ui.horizontal(|ui| {
        let menu_w = 28.0;
        let w = (ui.available_width() - menu_w - ui.spacing().item_spacing.x).max(40.0);
        let nui = &mut st.notes_ui;
        let r = crate::widgets::search_field(ui, &mut nui.filter, "Filter notes", w);
        if r.changed() {
            nui.filter_dirty = true;
        }
        if r.lost_focus() {
            if ui.input(|i| i.key_pressed(Key::Escape)) {
                nui.filter.clear();
                nui.filter_dirty = true;
            } else if ui.input(|i| i.key_pressed(Key::Enter)) && !nui.filter.trim().is_empty() {
                actions.push(Action::OpenFirstMatch);
            }
        }
        r.on_hover_text("Show only notes whose name contains this text (Enter opens the first match, Esc clears)");
        let plus = icons::button(ui, Icon::Plus, false, "New note or document, notebook, folder, daily note or template");
        egui::Popup::menu(&plus).show(|ui| new_menu(ui, [&new_note_keys, &open_file_keys], default, &target, &st.settings.daily_notebook(), actions));
    });
}

const NEW_FILE_TIP: &str = "Choose a name and folder outside Magnetite. The extension sets the format, for example .md, .txt or .tex.";

fn new_menu(ui: &mut egui::Ui, [new_note_keys, open_file_keys]: [&str; 2], default: Format, target: &str, daily: &str, actions: &mut Vec<Action>) {
    ui.set_min_width(220.0);
    let place = if target.is_empty() { "at the top level".to_owned() } else { format!("in \u{201c}{target}\u{201d}") };
    if ui.add(egui::Button::new("New note").shortcut_text(new_note_keys)).on_hover_text(format!("A new {} note {place}", default.name())).clicked() {
        actions.push(Action::NewNote(None));
        ui.close();
    }
    if !target.is_empty() && ui.button("New note at the top level").on_hover_text("Outside your notebooks").clicked() {
        actions.push(Action::NewNote(Some(String::new())));
        ui.close();
    }
    ui.menu_button("New document", |ui| {
        if ui.button("New file anywhere…").on_hover_text(NEW_FILE_TIP).clicked() {
            actions.push(Action::Outside(outside::Cmd::Choose(FileDialog::New)));
            ui.close();
        }
        ui.separator();
        ui.weak("In the Notes database");
        if let Some(f) = format_menu(ui, None, Some(default)) {
            actions.push(Action::NewDocument(None, f));
        }
    });
    new_folder_items(ui, "", ["New notebook…", "New folder…"], actions);
    if !target.is_empty() {
        ui.menu_button(format!("New in \u{201c}{}\u{201d}", last_component(target)), |ui| {
            new_folder_items(ui, target, ["Notebook…", "Folder…"], actions);
        });
    }
    ui.separator();
    if ui.button("Today's daily note").on_hover_text(format!("Opens (or creates) today's note in \u{201c}{daily}\u{201d}")).clicked() {
        actions.push(Action::Daily);
        ui.close();
    }
    ui.menu_button("From template", |ui| template_items(ui, actions));
    ui.separator();
    let open_file = egui::Button::new("Open file\u{2026}").shortcut_text(open_file_keys);
    if ui.add(open_file).on_hover_text("Read or edit a document from any folder. New notes still go to your Notes database.").clicked() {
        actions.push(Action::Outside(outside::Cmd::Choose(FileDialog::Open)));
        ui.close();
    }
    if ui.button("Open notes folder").clicked() {
        actions.push(Action::OpenRoot);
        ui.close();
    }
}

/// The menu items that make a notebook and a plain folder in `parent`.
fn new_folder_items(ui: &mut egui::Ui, parent: &str, labels: [&str; 2], actions: &mut Vec<Action>) {
    // Items may be created at most MAX_DEPTH - 1 levels deep (store rule).
    let can_nest = parent.is_empty() || depth_of(parent) + 2 <= MAX_DEPTH;
    let kinds = [
        (FolderKind::Notebook, "Holds notes, for example one notebook per class. It can hold folders and other notebooks too."),
        (FolderKind::Folder, "Groups notebooks or notes, for example School with a notebook per class"),
    ];
    for ((kind, tip), label) in kinds.into_iter().zip(labels) {
        let r = ui.add_enabled(can_nest, egui::Button::new(label)).on_hover_text(tip);
        if r.on_disabled_hover_text("Folders can't be nested any deeper").clicked() {
            actions.push(Action::PromptFolder(parent.to_owned(), kind));
            ui.close();
        }
    }
}

/// The document formats, as menu items: the note formats, then code and
/// data languages in a submenu. `current` is checked, and `default` marked.
/// Returns the format picked.
fn format_menu(ui: &mut egui::Ui, current: Option<Format>, default: Option<Format>) -> Option<Format> {
    let mut picked = None;
    let mut item = |ui: &mut egui::Ui, f: Format, label: &str| {
        let note = if Some(f) == default { "default" } else { "" };
        let button = egui::Button::selectable(Some(f) == current, label).shortcut_text(note);
        if ui.add(button).on_hover_text(format!("A .{} file", f.ext())).clicked() {
            picked = Some(f);
            ui.close();
        }
    };
    ui.set_min_width(200.0);
    item(ui, Format::Markdown, "Markdown note");
    item(ui, Format::Text, "Plain text");
    item(ui, Format::Latex, "LaTeX document");
    let in_code = current.is_some_and(|f| f.kind() == Kind::Code);
    let code_label = if in_code { format!("Code and data: {}", current.map_or("", Format::name)) } else { "Code and data".to_owned() };
    ui.menu_button(code_label, |ui| {
        ui.set_min_width(160.0);
        egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
            for lang in Lang::all() {
                let f = Format::Code(lang);
                item(ui, f, f.name());
            }
        });
    });
    picked
}

fn template_items(ui: &mut egui::Ui, actions: &mut Vec<Action>) {
    for t in Template::ALL {
        if ui.button(t.label()).on_hover_text(t.hint()).clicked() {
            actions.push(Action::Template(t));
            ui.close();
        }
    }
}

fn refresh_filter(st: &mut AppState) {
    let key = scan_key(st);
    let entries = &st.notes.entries;
    let nui = &mut st.notes_ui;
    if nui.filter_dirty || nui.filter_key != key {
        let needle = nui.filter.trim();
        if needle.is_empty() {
            nui.filter_mask.clear();
        } else {
            nui.filter_mask = filter_mask(entries, &needle.to_lowercase());
        }
        nui.filter_key = key;
        nui.filter_dirty = false;
    }
}

fn tree_area(ui: &mut egui::Ui, st: &mut AppState, pal: &Palette, actions: &mut Vec<Action>) {
    if st.notes.entries.is_empty() {
        if st.notes_ui.new_folder.is_none() {
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.add_space(crate::widgets::NAV_ICON_X);
                ui.label(RichText::new("No notes yet").small().weak());
            });
        }
        return;
    }

    let entries = &st.notes.entries;
    let graph_shown = st.notes_ui.graph.shown;
    let nui = &mut st.notes_ui;
    let filtering = !nui.filter.trim().is_empty();
    let mut rows = std::mem::take(&mut nui.rows);
    visible_rows(entries, &nui.expanded, filtering.then_some(nui.filter_mask.as_slice()), &mut rows);

    if rows.is_empty() {
        ui.add_space(12.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new(format!("No notes match \u{201c}{}\u{201d}", nui.filter.trim())).color(pal.muted));
        });
        nui.rows = rows;
        return;
    }

    // One-shot scroll so a newly opened / created item is visible.
    ui.spacing_mut().item_spacing.y = 2.0;
    let row_step = ROW_H + ui.spacing().item_spacing.y;
    let mut area = egui::ScrollArea::vertical().id_salt("notes_tree").auto_shrink([false, false]);
    if let Some(target) = nui.scroll_to.take() {
        let (off, view) = nui.tree_scroll;
        if view <= 0.0 {
            nui.scroll_to = Some(target); // not laid out yet: try next frame
        } else if let Some(pos) = rows.iter().position(|&i| entries.get(i).is_some_and(|e| e.rel == target)) {
            let y = pos as f32 * row_step;
            if y < off || y + ROW_H > off + view {
                area = area.vertical_scroll_offset((y - view / 2.0 + ROW_H / 2.0).max(0.0));
            }
        }
    }

    let rc = RowCtx {
        entries,
        marks: &st.notes.marks,
        root: &st.notes.root,
        expanded: &nui.expanded,
        current: nui.current_folder.as_deref(),
        // The graph shows instead of the open note.
        open_rel: st.open_note.as_ref().filter(|_| !graph_shown).map(|n| n.rel.as_str()),
        pal,
        filtering,
        dragging: egui::DragAndDrop::has_payload_of_type::<NoteDrag>(ui.ctx()),
        now: SystemTime::now(),
        tasks_on: st.settings.tasks_section,
        default_format: st.settings.note_kind().note_format(),
    };
    // One being renamed under Starred has its field there.
    let rename = if nui.starred.renaming { &mut None } else { &mut nui.rename };
    let (off, view) = nui.tree_scroll;
    let content_h = rows.len() as f32 * row_step;
    let out = area.show_rows(ui, ROW_H, rows.len(), |ui, range| {
        for r in range {
            if let Some(e) = rows.get(r).and_then(|&i| entries.get(i)) {
                tree_row(ui, e, &rc, rename, actions);
            }
        }
        if rc.dragging {
            crate::reorder::autoscroll(ui, off, view, content_h);
        }
    });
    nui.tree_scroll = (out.state.offset.y, out.inner_rect.height());
    nui.rows = rows;

    // The space below the items is the top level.
    let below = Rect::from_min_max(egui::pos2(out.inner_rect.left(), out.inner_rect.top() + content_h - out.state.offset.y), out.inner_rect.max);
    if below.height() > 0.0 {
        let r = ui.interact(below, ui.id().with("notes_tree_empty"), Sense::click());
        if r.clicked() {
            actions.push(Action::SelectTopLevel);
        }
        r.context_menu(|ui| {
            ui.set_min_width(200.0);
            if ui.button("New note").clicked() {
                actions.push(Action::NewNote(Some(String::new())));
                ui.close();
            }
            new_folder_items(ui, "", ["New notebook…", "New folder…"], actions);
        });
    }
}

/// Shared, read-only data for drawing tree rows.
struct RowCtx<'a> {
    entries: &'a [NoteEntry],
    marks: &'a NoteMarks,
    /// Notes root (for full paths in tooltips).
    root: &'a Path,
    expanded: &'a HashSet<String>,
    current: Option<&'a str>,
    open_rel: Option<&'a str>,
    pal: &'a Palette,
    filtering: bool,
    dragging: bool,
    now: SystemTime,
    /// The Tasks section is on (notes can become tasks).
    tasks_on: bool,
    /// The format new notes are written in.
    default_format: Format,
}

fn entry_icon(e: &NoteEntry) -> Icon {
    match (e.is_dir, e.is_notebook()) {
        (_, true) => Icon::Notebook,
        (true, false) => Icon::Folder,
        (false, false) => document_icon(e.format),
    }
}

fn document_icon(format: Option<Format>) -> Icon {
    match format.map(Format::kind) {
        Some(Kind::Code) => Icon::CodeFile,
        _ => Icon::Page,
    }
}

/// Paint a document's name with its extension (if shown) muted after it.
#[allow(clippy::too_many_arguments)]
fn paint_label(painter: &egui::Painter, pos: Pos2, name: &str, ext: Option<&str>, font: FontId, color: Color32, muted: Color32, max_w: f32) {
    if max_w < 8.0 || name.is_empty() {
        return;
    }
    let mut job = LayoutJob::default();
    job.append(name, 0.0, TextFormat::simple(font.clone(), color));
    if let Some(ext) = ext {
        job.append(".", 0.0, TextFormat::simple(font.clone(), muted));
        job.append(ext, 0.0, TextFormat::simple(font, muted));
    }
    job.wrap = TextWrapping::truncate_at_width(max_w);
    let galley = painter.layout_job(job);
    let y = pos.y - galley.size().y / 2.0;
    painter.galley(egui::pos2(pos.x, y), galley, color);
}

/// A row being renamed: a text field in place of its name.
fn rename_row(ui: &mut egui::Ui, e: &NoteEntry, rc: &RowCtx, r: &mut Rename, indent_x: f32, actions: &mut Vec<Action>) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_H), Sense::hover());
    let icon_x = rect.left() + indent_x + 14.0;
    icons::paint(ui.painter(), egui::pos2(icon_x + 8.0, rect.center().y), entry_icon(e), rc.pal.muted);
    let edit_rect = Rect::from_min_max(
        egui::pos2(icon_x + 20.0, rect.top() + 1.0),
        egui::pos2((rect.right() - 4.0).max(icon_x + 60.0), rect.bottom() - 1.0),
    );
    let id = egui::Id::new(RENAME_ID);
    if r.focus {
        focus_text_edit(ui.ctx(), id, &r.buf, true);
        r.focus = false;
    }
    // `place` (not `put`): the row is already allocated, so the cursor must not move.
    let resp = ui.place(
        edit_rect,
        egui::TextEdit::singleline(&mut r.buf).id(id).char_limit(NAME_LIMIT).desired_width(edit_rect.width()),
    );
    if resp.lost_focus() {
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            actions.push(Action::CancelRename);
        } else {
            actions.push(Action::CommitRename);
        }
    } else if !resp.has_focus() {
        // Focus went elsewhere without us seeing it (e.g. scrolled away).
        actions.push(Action::CancelRename);
    }
}

/// Paint small icons at the right of a note's row for what it is marked
/// with. Returns how far right its name can go.
fn paint_marks(painter: &egui::Painter, rect: Rect, e: &NoteEntry, rc: &RowCtx) -> f32 {
    let mut right = rect.right() - 6.0;
    let marks = [(Icon::Pushpin, rc.marks.is_pinned(&e.rel)), (Icon::StarFilled, rc.marks.is_starred(&e.rel))];
    for (icon, _) in marks.into_iter().filter(|(_, on)| *on && !e.is_dir) {
        icons::paint_sized(painter, egui::pos2(right - 6.0, rect.center().y), icon, rc.pal.muted, 11.0);
        right -= 16.0;
    }
    right
}

/// Pin and Star, or their opposites, in a note's menu, with their shortcuts.
fn mark_items(ui: &mut egui::Ui, rel: &str, marks: &NoteMarks, [pin_keys, star_keys]: [&str; 2], actions: &mut Vec<Action>) {
    let (pinned, starred) = (marks.is_pinned(rel), marks.is_starred(rel));
    let pin = egui::Button::new(if pinned { "Unpin" } else { "Pin to top" }).shortcut_text(pin_keys);
    let tip = if pinned { "It goes back to its place in the folder" } else { "Keeps it at the top of the folder it is in" };
    if ui.add(pin).on_hover_text(tip).clicked() {
        actions.push(Action::Pin(rel.to_owned(), !pinned));
        ui.close();
    }
    let star = egui::Button::new(if starred { "Unstar" } else { "Star" }).shortcut_text(star_keys);
    let tip = if starred { "Takes it out of Starred" } else { "Also lists it under Starred in the sidebar" };
    if ui.add(star).on_hover_text(tip).clicked() {
        actions.push(Action::Star(rel.to_owned(), !starred));
        ui.close();
    }
}

fn tree_row(ui: &mut egui::Ui, e: &NoteEntry, rc: &RowCtx, rename: &mut Option<Rename>, actions: &mut Vec<Action>) {
    let width = ui.available_width();
    let indent_x = 6.0 + e.depth as f32 * INDENT;
    let is_notebook = e.is_notebook();
    let expanded = e.is_dir && (rc.filtering || rc.expanded.contains(&e.rel));

    // Inline rename: a text field in place of the label.
    if let Some(r) = rename.as_mut().filter(|r| r.rel == e.rel) {
        rename_row(ui, e, rc, r, indent_x, actions);
        return;
    }

    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, ROW_H), Sense::click_and_drag());
    let is_open = !e.is_dir && rc.open_rel == Some(e.rel.as_str());
    let is_current = e.is_dir && rc.current == Some(e.rel.as_str());

    // Drag source: every item, notebooks too.
    if resp.drag_started() {
        resp.dnd_set_drag_payload(NoteDrag(e.rel.clone()));
    }

    // Drop target: before or after this item (in its folder), or into a
    // folder. While the tree is filtered, only into a folder (or a note's
    // folder): the items between can't be seen.
    let mut drop_hover = false;
    if rc.dragging {
        let payload = egui::DragAndDrop::payload::<NoteDrag>(ui.ctx()).filter(|_| crate::reorder::over(ui, rect));
        // Where it is let go: a touch that lifts keeps only this position.
        let y = ui.ctx().pointer_interact_pos().map_or(rect.center().y, |p| p.y);
        if let Some(drop) = payload.and_then(|p| note_drop(rc.entries, rc.marks, &p.0, e, rect, y, expanded, rc.filtering)) {
            let released = ui.input(|i| i.pointer.any_released());
            match drop {
                NoteDrop::Into(_) => drop_hover = true,
                NoteDrop::Place(_, ref at) => {
                    // Into an open folder at its start: the line is at its children's indent.
                    let (after, x) = match at {
                        At::Before(_) => (false, indent_x),
                        At::Start => (true, indent_x + INDENT),
                        _ => (true, indent_x),
                    };
                    crate::reorder::paint(ui, crate::reorder::line(rect, after, rect.left() + x + 14.0), rc.pal.accent);
                }
            }
            if released {
                if let Some(p) = egui::DragAndDrop::take_payload::<NoteDrag>(ui.ctx()) {
                    actions.push(match drop {
                        NoteDrop::Into(dest) => Action::MoveTo(p.0.clone(), dest),
                        NoteDrop::Place(dir, at) => Action::Place(p.0.clone(), dir, at),
                    });
                }
            }
        }
    }

    if ui.is_rect_visible(rect) {
        let vis = ui.visuals();
        let painter = ui.painter();
        if drop_hover {
            painter.rect_filled(rect, theme::radius(), rc.pal.accent.gamma_multiply(0.25));
            painter.rect_stroke(rect, theme::radius(), Stroke::new(1.0, rc.pal.accent), egui::StrokeKind::Inside);
        } else if is_open || (resp.hovered() && !rc.dragging) {
            crate::widgets::paint_item_bg(ui, rect, is_open, true);
        } else if is_current {
            painter.rect_filled(rect, theme::radius(), vis.faint_bg_color);
        }
        let cy = rect.center().y;
        let mut x = rect.left() + indent_x;
        if e.is_dir {
            icons::disclosure(painter, egui::pos2(x + 5.0, cy), expanded, rc.pal.muted);
        }
        x += 14.0;
        let icon_color = if is_open { rc.pal.accent } else { rc.pal.muted };
        icons::paint(painter, egui::pos2(x + 8.0, cy), entry_icon(e), icon_color);
        x += 22.0;
        let font = if is_notebook { theme::bold(14.0) } else { FontId::proportional(14.0) };
        let color = if is_open { vis.strong_text_color() } else { vis.text_color() };
        let right = paint_marks(painter, rect, e, rc);
        paint_label(painter, egui::pos2(x, cy), &e.name, e.shown_ext(), font, color, rc.pal.muted, right - x);
    }

    if resp.clicked() {
        actions.push(if e.is_dir { Action::ToggleDir(e.rel.clone()) } else { Action::Open(e.rel.clone()) });
    }
    if resp.double_clicked() {
        actions.push(Action::StartRename(e.rel.clone(), e.name.clone()));
    }
    resp.context_menu(|ui| item_menu(ui, e, rc, None, actions));
    if !rc.dragging {
        resp.on_hover_ui(|ui| row_tooltip(ui, e, rc));
    }
}

fn row_tooltip(ui: &mut egui::Ui, e: &NoteEntry, rc: &RowCtx) {
    ui.label(RichText::new(e.label()).strong());
    if e.is_dir {
        let n = rc.entries.iter().filter(|x| !x.is_dir && is_within(&x.rel, &e.rel)).count();
        ui.label(format!("{} \u{b7} {}", if e.is_notebook() { "Notebook" } else { "Folder" }, plural(n, "note")));
    } else {
        let kind = e.format.map_or("", Format::name);
        match e.modified {
            Some(m) => ui.label(format!("{kind} \u{b7} edited {}", relative_time(m, rc.now))),
            None => ui.label(kind),
        };
    }
    ui.label(RichText::new(rc.root.join(&e.rel).display().to_string()).small().color(rc.pal.muted));
    let hint = "Drag to move or reorder. Double-click to rename. Right-click for actions.";
    ui.label(RichText::new(hint).small().color(rc.pal.muted));
}

/// Right-click options of a tree item. `starred`: of its row under Starred
/// instead, which lists these notes; it is renamed and moved up and down there.
fn item_menu(ui: &mut egui::Ui, e: &NoteEntry, rc: &RowCtx, starred: Option<&[&str]>, actions: &mut Vec<Action>) {
    let (entries, pal) = (rc.entries, rc.pal);
    ui.set_min_width(200.0);
    if e.is_dir {
        if ui.button("New note here").clicked() {
            actions.push(Action::NewNote(Some(e.rel.clone())));
            ui.close();
        }
        ui.menu_button("New document here", |ui| {
            if let Some(f) = format_menu(ui, None, Some(rc.default_format)) {
                actions.push(Action::NewDocument(Some(e.rel.clone()), f));
            }
        });
        new_folder_items(ui, &e.rel, ["New notebook here", "New folder here"], actions);
        ui.separator();
    }
    if !e.is_dir {
        mark_items(ui, &e.rel, rc.marks, ["", ""], actions);
        ui.separator();
    }
    if ui.button("Rename").clicked() {
        let (rel, name) = (e.rel.clone(), e.name.clone());
        actions.push(if starred.is_some() { Action::RenameStarred(rel, name) } else { Action::StartRename(rel, name) });
        ui.close();
    }
    if e.is_dir {
        let (label, kind) = if e.is_notebook() { ("Turn into a folder", FolderKind::Folder) } else { ("Turn into a notebook", FolderKind::Notebook) };
        if ui.button(label).on_hover_text("Changes how it is shown and grouped. Its files stay where they are.").clicked() {
            actions.push(Action::SetKind(e.rel.clone(), kind));
            ui.close();
        }
    }
    ui.menu_button("Move to", |ui| move_menu(ui, e, entries, actions));
    let dir = parent_rel(&e.rel);
    // Pinned notes move among the pinned ones, which stay first.
    let pinned = rc.marks.is_pinned(&e.rel);
    let beside = |x: &&NoteEntry| x.depth == e.depth && parent_rel(&x.rel) == dir && rc.marks.is_pinned(&x.rel) == pinned;
    let siblings: Vec<&str> = match starred {
        Some(notes) => notes.to_vec(),
        None => entries.iter().filter(beside).map(|x| x.rel.as_str()).collect(),
    };
    for (label, step) in [("Move up", -1), ("Move down", 1)] {
        let to = At::step(&siblings, &e.rel.as_str(), step);
        if ui.add_enabled(to.is_some(), egui::Button::new(label)).clicked() {
            if let Some(to) = to {
                actions.push(match starred {
                    Some(_) => Action::PlaceStarred(e.rel.clone(), to.map(str::to_owned)),
                    None => Action::Place(e.rel.clone(), dir.to_owned(), to.map(|x| name_in_folder(x).to_owned())),
                });
            }
            ui.close();
        }
    }
    if ui.button("Reveal in file manager").clicked() {
        actions.push(Action::Reveal(e.rel.clone()));
        ui.close();
    }
    if ui.button("Copy path").clicked() {
        actions.push(Action::CopyPath(e.rel.clone()));
        ui.close();
    }
    if !e.is_dir && ui.button("Open with default app").on_hover_text("Saves it first, then opens it in the app your system uses for this kind of file").clicked() {
        actions.push(Action::OpenExternally(e.rel.clone()));
        ui.close();
    }
    if !e.is_dir && rc.tasks_on && ui.button("Create task from note").clicked() {
        actions.push(Action::CreateTask(e.rel.clone()));
        ui.close();
    }
    ui.separator();
    if ui.button(if e.is_dir { "Archive notes in folder…" } else { "Archive" }).clicked() {
        actions.push(Action::Archive(e.rel.clone()));
        ui.close();
    }
    if ui.button(RichText::new("Delete…").color(pal.danger)).clicked() {
        actions.push(Action::Delete(e.rel.clone()));
        ui.close();
    }
}

fn move_menu(ui: &mut egui::Ui, e: &NoteEntry, entries: &[NoteEntry], actions: &mut Vec<Action>) {
    ui.set_min_width(180.0);
    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
        if ui.add_enabled(can_move(entries, &e.rel, ""), egui::Button::new("Top level")).clicked() {
            actions.push(Action::MoveTo(e.rel.clone(), String::new()));
            ui.close();
        }
        for d in entries.iter().filter(|d| d.is_dir) {
            if ui.add_enabled(can_move(entries, &e.rel, &d.rel), egui::Button::new(indented(d))).clicked() {
                actions.push(Action::MoveTo(e.rel.clone(), d.rel.clone()));
                ui.close();
            }
        }
    });
}

/// A folder's name in a menu that lists the tree.
fn indented(d: &NoteEntry) -> String {
    format!("{}{}", "    ".repeat(d.depth), d.name)
}

fn new_folder_prompt(ui: &mut egui::Ui, st: &mut AppState, pal: &Palette, actions: &mut Vec<Action>) {
    let Some(nf) = st.notes_ui.new_folder.as_mut() else { return };
    let (what, hint) = match nf.kind {
        FolderKind::Notebook => ("New notebook", "e.g. CS 101"),
        FolderKind::Folder if nf.parent.is_empty() => ("New folder", "e.g. School"),
        FolderKind::Folder => ("New folder", "e.g. Lectures"),
    };
    let caption = if nf.parent.is_empty() { what.to_owned() } else { format!("{what} in \u{201c}{}\u{201d}", last_component(&nf.parent)) };
    ui.label(RichText::new(caption).small().color(pal.muted));
    let id = egui::Id::new(NEW_FOLDER_ID);
    if nf.focus {
        focus_text_edit(ui.ctx(), id, &nf.buf, true);
        nf.focus = false;
    }
    let r = ui.add(
        egui::TextEdit::singleline(&mut nf.buf)
            .id(id)
            .hint_text(hint)
            .char_limit(NAME_LIMIT)
            .desired_width(ui.available_width().min(360.0)),
    );
    if r.lost_focus() {
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            actions.push(Action::CancelNewFolder);
        } else {
            actions.push(Action::CommitNewFolder);
        }
    } else if !r.has_focus() {
        actions.push(Action::CancelNewFolder);
    }
    ui.label(RichText::new("Enter to create, Esc to cancel").small().color(pal.muted));
    ui.add_space(4.0);
}

fn bottom_area(ui: &mut egui::Ui, st: &mut AppState, pal: &Palette, items: &[NoteNav], actions: &mut Vec<Action>) {
    // While dragging: a drop zone that moves the item to the top level.
    if let Some(p) = egui::DragAndDrop::payload::<NoteDrag>(ui.ctx()) {
        if can_move(&st.notes.entries, &p.0, "") {
            ui.add_space(4.0);
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 30.0), Sense::hover());
            let hover = resp.dnd_hover_payload::<NoteDrag>().is_some();
            let painter = ui.painter();
            if hover {
                painter.rect_filled(rect, theme::radius(), pal.accent.gamma_multiply(0.25));
            }
            painter.rect_stroke(rect, theme::radius(), Stroke::new(1.0, if hover { pal.accent } else { pal.border }), egui::StrokeKind::Inside);
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "Drop here to move to the top level",
                FontId::proportional(12.5),
                if hover { pal.accent } else { pal.muted },
            );
            if let Some(p) = resp.dnd_release_payload::<NoteDrag>() {
                actions.push(Action::MoveTo(p.0.clone(), String::new()));
            }
        }
    }

    if !items.is_empty() {
        ui.separator();
    }
    for &item in items {
        nav_item(ui, st, item, pal, actions);
    }
    ui.add_space(2.0);
}

/// A Notes sidebar item other than the notebook tree.
fn nav_item(ui: &mut egui::Ui, st: &mut AppState, item: NoteNav, pal: &Palette, actions: &mut Vec<Action>) {
    use crate::widgets::{nav_row, NavMark};
    let mark = NavMark::Icon(item.icon(), None);
    let response = match item {
        NoteNav::Notebooks => return,
        NoteNav::Trash => {
            trash_item(ui, st, pal, actions);
            return;
        }
        NoteNav::Starred => {
            starred::section(ui, st, pal, actions);
            return;
        }
        NoteNav::Home => {
            let home = st.open_note.is_none() && st.outside.is_none() && !st.notes_ui.graph.shown;
            let r = nav_row(ui, home, mark, item.label(), None, 0.0, pal.accent);
            if r.clicked() {
                actions.push(Action::CloseNote);
            }
            r.on_hover_text("Recently edited notes")
        }
        NoteNav::Daily => {
            let stem = st.today.format("%Y-%m-%d").to_string();
            let notebook = st.settings.daily_notebook();
            let wanted = crate::notes::store::display_name(&notebook);
            let open = st.open_note.as_ref().is_some_and(|n| {
                crate::notes::store::display_name(parent_rel(&n.rel)).eq_ignore_ascii_case(&wanted)
                    && n.title() == stem
                    && n.format().names_from_first_line()
            });
            let r = nav_row(ui, open, mark, item.label(), None, 0.0, pal.accent);
            if r.clicked() {
                actions.push(Action::Daily);
            }
            r.on_hover_text(format!("Open or create today's note in \u{201c}{notebook}\u{201d}"))
        }
        NoteNav::Graph => {
            let r = nav_row(ui, st.notes_ui.graph.shown, mark, item.label(), None, 0.0, pal.accent);
            if r.clicked() {
                actions.push(Action::ShowGraph);
            }
            let tip = if st.open_note.is_some() { "The open note and the notes linked to it" } else { "Every note and the links between them" };
            r.on_hover_text(st.keymap.tip(tip, Shortcut::Graph))
        }
    };
    let response = crate::reorder::source(response, || crate::reorder::SidebarDrag::NoteNav(item));
    crate::reorder::drop_on_note_nav(ui, st, item, response.rect);
    hide_menu(&response, st, item);
}

/// Right-click options shared by the Notes sidebar items.
fn hide_menu(response: &egui::Response, st: &mut AppState, item: NoteNav) {
    response.context_menu(|ui| {
        if ui.button("Hide from sidebar").clicked() {
            st.settings.note_sidebar = st.settings.note_sidebar.with_shown(item, false);
            st.settings_dirty = true;
            st.toast(format!("{} is hidden. Show it again in Settings > Layout.", item.label()));
            ui.close();
        }
        if ui.button("Customize sidebar\u{2026}").clicked() {
            crate::settings_ui::open_tab(st, crate::settings_ui::SettingsTab::Layout);
            ui.close();
        }
    });
}

fn trash_item(ui: &mut egui::Ui, st: &mut AppState, pal: &Palette, actions: &mut Vec<Action>) {
    let nui = &mut st.notes_ui;
    let items = nui.trash.get_or_insert_with(|| st.notes.trash_items());
    let n = items.len();
    let muted = pal.muted;
    let mark = crate::widgets::NavMark::Icon(Icon::Trash, None);
    let b = crate::widgets::nav_row(ui, nui.show_trash, mark, "Trash", Some((n, muted)), 0.0, pal.accent);
    let b = b.on_hover_text("View and restore deleted notes and folders");
    let b = crate::reorder::source(b, || crate::reorder::SidebarDrag::NoteNav(NoteNav::Trash));
    if b.clicked() {
        actions.push(Action::OpenTrash);
    }
    crate::reorder::drop_on_note_nav(ui, st, NoteNav::Trash, b.rect);
    hide_menu(&b, st, NoteNav::Trash);
}

/// Floating label that follows the pointer while dragging a note/folder.
fn drag_ghost(ui: &egui::Ui, st: &AppState, pal: &Palette) {
    let ctx = ui.ctx();
    let Some(p) = egui::DragAndDrop::payload::<NoteDrag>(ctx) else { return };
    let Some(pos) = ctx.pointer_interact_pos() else { return };
    ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
    let text = display_name(&p.0).to_owned();
    let icon = st.notes.entries.iter().find(|e| e.rel == p.0).map_or(Icon::Page, entry_icon);
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("notes_drag_ghost")));
    let color = ui.visuals().text_color();
    let galley = painter.layout_no_wrap(text, FontId::proportional(13.0), color);
    let rect = Rect::from_min_size(pos + egui::vec2(14.0, 6.0), galley.size() + egui::vec2(36.0, 8.0));
    painter.rect_filled(rect, theme::radius(), ui.visuals().window_fill);
    painter.rect_stroke(rect, theme::radius(), Stroke::new(1.0, pal.border), egui::StrokeKind::Inside);
    icons::paint_sized(&painter, egui::pos2(rect.left() + 16.0, rect.center().y), icon, pal.muted, 12.0);
    painter.galley(rect.min + egui::vec2(28.0, 4.0), galley, color);
}

// ---------------------------------------------------------------------------
// Home page (no note open)
// ---------------------------------------------------------------------------

fn home_page(ui: &mut egui::Ui, st: &mut AppState) {
    outside::load_recent(st);
    let pal = theme::palette(ui, &st.settings);
    let mut actions: Vec<Action> = Vec::new();
    let key = scan_key(st);
    let markdown_in_text = st.settings.markdown_in_text;
    if st.notes_ui.home.key != Some(key) || st.notes_ui.home.markdown_in_text != markdown_in_text {
        let recent = recent_notes(&st.notes.entries, RECENT_COUNT);
        let snippets =
            recent.iter().map(|&i| st.notes.entries.get(i).map(|e| snippet(&st.notes, e, markdown_in_text)).unwrap_or_default()).collect();
        let (notebooks, notes) = notebook_counts(&st.notes.entries);
        st.notes_ui.home = HomeCache { key: Some(key), markdown_in_text, recent, snippets, notebooks, notes };
    }
    egui::ScrollArea::vertical().id_salt("notes_home").auto_shrink([false, false]).show(ui, |ui| {
        let avail = ui.available_width();
        let inset = f32::from(theme::page_inset(avail + 32.0)) - 16.0;
        let col = (avail - 2.0 * inset).min(960.0);
        let pad = ((avail - col) / 2.0).max(0.0);
        ui.horizontal_top(|ui| {
            ui.add_space(pad);
            ui.vertical(|ui| {
                ui.set_width(col);
                home_contents(ui, st, &pal, &mut actions);
                ui.add_space(32.0);
            });
        });
    });
    apply_all(ui, st, actions);
}

/// The notebooks that aren't in another one, with how many notes each holds
/// (in its folders and notebooks too), and how many notes there are in all.
fn notebook_counts(entries: &[NoteEntry]) -> (Vec<(String, usize)>, usize) {
    let mut notebooks: Vec<(String, usize)> = Vec::new();
    let mut notes = 0;
    // A folder is listed right before everything in it.
    for e in entries {
        let current = notebooks.last_mut().filter(|(rel, _)| is_within(&e.rel, rel));
        if !e.is_dir {
            notes += 1;
            if let Some((_, n)) = current {
                *n += 1;
            }
        } else if current.is_none() && e.is_notebook() {
            notebooks.push((e.rel.clone(), 0));
        }
    }
    (notebooks, notes)
}

/// The first words of a note, for its card: in Markdown, front matter, its
/// title heading and marks left out; other documents as written. Reads only
/// the start of the file.
fn snippet(store: &crate::notes::store::NoteStore, e: &NoteEntry, markdown_in_text: bool) -> String {
    use std::io::Read;
    let Ok(path) = store.abs(&e.rel) else { return String::new() };
    let mut bytes = Vec::new();
    if std::fs::File::open(path).and_then(|f| f.take(SNIPPET_BYTES).read_to_end(&mut bytes)).is_err() {
        return String::new();
    }
    let markdown = Format::of(&e.rel).unwrap_or_default().editing(markdown_in_text) == Format::Markdown;
    snippet_of(&String::from_utf8_lossy(&bytes), &e.name, markdown)
}

fn snippet_of(text: &str, title: &str, markdown: bool) -> String {
    let mut lines = text.lines().peekable();
    // YAML front matter.
    if markdown && lines.peek().is_some_and(|l| l.trim() == "---") {
        lines.next();
        for line in lines.by_ref() {
            if line.trim() == "---" {
                break;
            }
        }
    }
    let mut out = String::new();
    for line in lines {
        if !markdown {
            // Plain text and code keep every character; only lines join.
            let plain = line.trim();
            if !plain.is_empty() {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(plain);
            }
            if out.chars().count() >= SNIPPET_CHARS {
                break;
            }
            continue;
        }
        let plain = line
            .trim()
            .trim_start_matches(['#', '>', '-', '*', '+'])
            .trim_start()
            .trim_start_matches("[ ] ")
            .trim_start_matches("[x] ")
            .trim();
        if plain.is_empty() || (out.is_empty() && plain.eq_ignore_ascii_case(title.trim())) || plain.chars().all(|c| matches!(c, '-' | '=' | '*' | '_' | '|' | ':' | ' ')) {
            continue;
        }
        if !out.is_empty() {
            // Lines become sentences: "Monday sync. Ship it", not "Monday sync Ship it".
            if out.ends_with(|c: char| c.is_alphanumeric()) {
                out.push('.');
            }
            out.push(' ');
        }
        out.extend(plain.chars().filter(|c| !matches!(c, '*' | '_' | '`' | '[' | ']')));
        if out.chars().count() >= SNIPPET_CHARS {
            break;
        }
    }
    if out.chars().count() > SNIPPET_CHARS {
        let cut: String = out.chars().take(SNIPPET_CHARS).collect();
        return format!("{}\u{2026}", cut.trim_end());
    }
    out
}

fn section_caption(ui: &mut egui::Ui, text: &str, pal: &Palette) {
    ui.label(RichText::new(text).small().strong().color(pal.muted));
    ui.add_space(2.0);
}

/// The title of a part of the Notes page.
fn home_heading(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).font(theme::bold(13.5)).color(ui.visuals().strong_text_color()));
    ui.add_space(8.0);
}

fn home_contents(ui: &mut egui::Ui, st: &AppState, pal: &Palette, actions: &mut Vec<Action>) {
    let home = &st.notes_ui.home;
    ui.add_space(if ui.available_width() < 465.0 { 4.0 } else { 12.0 });
    let narrow = ui.available_width() < 610.0;
    let heading = |ui: &mut egui::Ui| {
        ui.label(RichText::new("Notes").size(20.0).color(ui.visuals().strong_text_color()));
        let notebooks = home.notebooks.len();
        if home.notes > 0 || notebooks > 0 {
            let summary = if notebooks == 0 {
                plural(home.notes, "note")
            } else {
                format!("{} \u{b7} {}", plural(home.notes, "note"), plural(notebooks, "notebook"))
            };
            ui.label(RichText::new(summary).size(13.0).color(pal.muted));
        }
    };
    let mut buttons = |ui: &mut egui::Ui| {
        if ui.add(crate::widgets::primary(ui, "New note")).on_hover_text(st.keymap.tip("A new note in your Notes database", Shortcut::NewNote)).clicked() {
            actions.push(Action::NewNote(None));
        }
        if icons::labeled_button(ui, Icon::Calendar, "Today").on_hover_text("Open today’s daily note").clicked() {
            actions.push(Action::Daily);
        }
        if icons::labeled_button(ui, Icon::Page, "New file…").on_hover_text(NEW_FILE_TIP).clicked() {
            actions.push(Action::Outside(outside::Cmd::Choose(FileDialog::New)));
        }
        let tip = st.keymap.tip("Open a document from any folder to read or edit it. New notes still go to your Notes database.", Shortcut::OpenFile);
        if icons::labeled_button(ui, Icon::Folder, "Open file…").on_hover_text(tip).clicked() {
            actions.push(Action::Outside(outside::Cmd::Choose(FileDialog::Open)));
        }
    };
    if narrow {
        ui.horizontal_wrapped(heading);
        ui.horizontal_wrapped(buttons);
    } else {
        ui.horizontal(|ui| {
            ui.vertical(heading);
            ui.with_layout(Layout::right_to_left(Align::Center), &mut buttons);
        });
    }
    if !st.notes_ui.link_problems.is_empty() {
        ui.add_space(12.0);
        linking::problems_banner(ui, st, pal, actions);
    }
    let now = SystemTime::now();
    let recent: Vec<(&NoteEntry, &str)> = home
        .recent
        .iter()
        .enumerate()
        .filter_map(|(n, &i)| st.notes.entries.get(i).map(|e| (e, home.snippets.get(n).map_or("", String::as_str))))
        .collect();
    if recent.is_empty() {
        ui.add_space(28.0);
        empty_home(ui, pal, &st.keymap.hint(Shortcut::NewNote));
    } else {
        ui.add_space(26.0);
        home_heading(ui, "Recently edited");
        card_grid(ui, recent.len(), 220.0, 132.0, |ui, n, rect| {
            let (e, words) = recent[n];
            if note_card(ui, rect, e, words, now, pal).clicked() {
                actions.push(Action::Open(e.rel.clone()));
            }
        });
    }
    if !home.notebooks.is_empty() {
        ui.add_space(26.0);
        home_heading(ui, "Notebooks");
        card_grid(ui, home.notebooks.len(), 180.0, 58.0, |ui, n, rect| {
            let (rel, count) = &home.notebooks[n];
            if notebook_card(ui, rect, rel, *count, pal).on_hover_text("Show it in the sidebar").clicked() {
                actions.push(Action::RevealDir(rel.clone()));
            }
        });
    }
    outside::recent_section(ui, st, pal, actions);
}

fn plural(n: usize, what: &str) -> String {
    if n == 1 { format!("1 {what}") } else { format!("{n} {what}s") }
}

/// Lays out `count` cards at least `min_w` wide, as many to a line as fit,
/// and draws each with `card(ui, index, rect)`.
fn card_grid(ui: &mut egui::Ui, count: usize, min_w: f32, h: f32, mut card: impl FnMut(&mut egui::Ui, usize, egui::Rect)) {
    const GAP: f32 = 12.0;
    let width = ui.available_width();
    let per_line = (((width + GAP) / (min_w + GAP)).floor() as usize).clamp(1, 4);
    let card_w = (width - GAP * (per_line - 1) as f32) / per_line as f32;
    for line in 0..count.div_ceil(per_line) {
        if line > 0 {
            ui.add_space(GAP);
        }
        let (row, _) = ui.allocate_exact_size(egui::vec2(width, h), Sense::hover());
        for col in 0..per_line {
            let n = line * per_line + col;
            if n >= count {
                break;
            }
            let x = row.left() + col as f32 * (card_w + GAP);
            card(ui, n, egui::Rect::from_min_size(egui::pos2(x, row.top()), egui::vec2(card_w, h)));
        }
    }
}

/// A card's background, lifted while hovered.
fn paint_card(ui: &egui::Ui, rect: egui::Rect, hovered: bool, pal: &Palette) {
    let fill = if hovered { pal.card_hover } else { pal.card };
    let stroke = egui::Stroke::new(1.0, if hovered { theme::mix(pal.border, pal.accent, 0.35) } else { pal.border });
    ui.painter().rect(rect, theme::card_radius(), fill, stroke, egui::StrokeKind::Inside);
}

fn note_card(ui: &mut egui::Ui, rect: egui::Rect, e: &NoteEntry, words: &str, now: SystemTime, pal: &Palette) -> egui::Response {
    let resp = ui.interact(rect, ui.id().with(("note_card", &e.rel)), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, e.label()));
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    paint_card(ui, rect, resp.hovered(), pal);
    let inner = rect.shrink2(egui::vec2(14.0, 12.0));
    let painter = ui.painter_at(rect);
    let text = ui.visuals().strong_text_color();
    icons::paint(&painter, inner.left_top() + egui::vec2(7.0, 10.0), entry_icon(e), pal.accent);
    paint_label(&painter, inner.left_top() + egui::vec2(24.0, 10.0), &e.name, e.shown_ext(), theme::bold(14.0), text, pal.muted, inner.width() - 24.0);
    let body = if words.is_empty() { "Empty note" } else { words };
    let mut job = LayoutJob::single_section(body.to_owned(), TextFormat::simple(FontId::proportional(12.5), pal.muted));
    job.wrap = TextWrapping { max_width: inner.width(), max_rows: 2, break_anywhere: false, overflow_character: Some('\u{2026}') };
    painter.galley(inner.left_top() + egui::vec2(0.0, 32.0), painter.layout_job(job), pal.muted);
    let parent = parent_rel(&e.rel);
    let place = if parent.is_empty() { "Top level" } else { parent };
    let when = e.modified.map(|t| relative_time(t, now)).unwrap_or_default();
    let footer = if when.is_empty() { place.to_owned() } else { format!("{place}  \u{b7}  {when}") };
    painter.hline(inner.x_range(), inner.bottom() - 24.0, egui::Stroke::new(1.0, pal.border));
    paint_truncated(&painter, egui::pos2(inner.left(), inner.bottom() - 7.0), &footer, FontId::proportional(11.5), pal.muted, inner.width());
    resp
}

fn notebook_card(ui: &mut egui::Ui, rect: egui::Rect, rel: &str, count: usize, pal: &Palette) -> egui::Response {
    let resp = ui.interact(rect, ui.id().with(("notebook_card", rel)), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, rel));
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    paint_card(ui, rect, resp.hovered(), pal);
    let painter = ui.painter_at(rect);
    let icon_at = egui::pos2(rect.left() + 24.0, rect.center().y);
    painter.circle_filled(icon_at, 14.0, theme::mix(pal.card, pal.accent, 0.16));
    icons::paint(&painter, icon_at, Icon::Notebook, pal.accent);
    let x = rect.left() + 48.0;
    let w = rect.right() - x - 12.0;
    paint_truncated(&painter, egui::pos2(x, rect.center().y - 9.0), last_component(rel), FontId::proportional(14.0), ui.visuals().strong_text_color(), w);
    let parent = parent_rel(rel);
    let about = if parent.is_empty() { plural(count, "note") } else { format!("{}  \u{b7}  {parent}", plural(count, "note")) };
    paint_truncated(&painter, egui::pos2(x, rect.center().y + 9.0), &about, FontId::proportional(11.5), pal.muted, w);
    resp
}

/// What the page shows before there is any note: a way to start.
fn empty_home(ui: &mut egui::Ui, pal: &Palette, shortcut: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space(32.0);
        crate::widgets::empty_art(ui, Icon::Page);
        ui.add_space(8.0);
        ui.label(RichText::new("No notes yet").size(17.0));
        let hint = if shortcut.is_empty() {
            "Choose New note, or create or open a file in another folder.".to_owned()
        } else {
            format!("Press {shortcut} to write a note, or create or open a file in another folder.")
        };
        ui.label(RichText::new(hint).color(pal.muted));
        ui.label(RichText::new("Notes are saved as local files.").small().color(pal.muted));
        ui.add_space(32.0);
    });
}

// ---------------------------------------------------------------------------
// Note page
// ---------------------------------------------------------------------------

fn note_page(ui: &mut egui::Ui, st: &mut AppState) {
    if history::page(ui, st) {
        return;
    }
    if let Some(note) = st.open_note.as_ref() {
        editor::sync(&mut st.editor, note, &st.settings);
    }
    let format = st.editor.format();
    let pal = theme::palette(ui, &st.settings);
    let mut actions: Vec<Action> = Vec::new();

    let wide = ui.available_width() > OUTLINE_MIN_WIDTH;
    if st.settings.editor_show_backlinks {
        linking::refresh_linked_from(st);
    }
    let links_in_panel = wide && linking::panel_has_links(st);
    let status_rect = egui::Panel::bottom("note_footer")
        .resizable(false)
        .frame(egui::Frame::NONE.inner_margin(Margin { left: 0, right: 0, top: 4, bottom: 0 }))
        .show(ui, |ui| footer(ui, st, &pal, !links_in_panel, &mut actions))
        .inner;

    egui::Panel::top("note_bar")
        .resizable(false)
        .frame(egui::Frame::NONE.inner_margin(Margin { left: 0, right: 0, top: 0, bottom: 4 }))
        .show(ui, |ui| note_bar(ui, st, &pal, wide, &mut actions));
    if !st.notes_ui.link_problems.is_empty() {
        egui::Panel::top("link_problems")
            .resizable(false)
            .frame(egui::Frame::NONE.inner_margin(Margin { left: 0, right: 0, top: 2, bottom: 2 }))
            .show(ui, |ui| linking::problems_banner(ui, st, &pal, &mut actions));
    }
    // The side panel holds the outline (in formats that have one) and the
    // notes that link here.
    let outline = st.settings.editor_show_outline && format.has_outline();
    if outline && wide {
        if let Some(note) = st.open_note.as_ref() {
            refresh_outline(&mut st.notes_ui.outline, note, format);
        }
    } else if !outline && st.notes_ui.outline.valid {
        st.notes_ui.outline = OutlineCache::default();
    }
    let outline_in_panel = outline && wide && !st.notes_ui.outline.items.is_empty();
    if outline_in_panel || links_in_panel {
        egui::Panel::right("note_outline")
            .resizable(true)
            .default_size(210.0)
            .size_range(150.0..=360.0)
            .frame(egui::Frame::NONE.inner_margin(Margin { left: 14, right: 0, top: 8, bottom: 0 }))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt("note_side_panel").auto_shrink([false, false]).show(ui, |ui| {
                    if outline_in_panel {
                        outline_panel(ui, st, &pal, &mut actions);
                        ui.add_space(14.0);
                    }
                    if links_in_panel {
                        linking::panel(ui, st, &pal, &mut actions);
                    }
                });
            });
    }

    if let Some(note) = st.open_note.as_mut() {
        let links = editor::Links { index: &st.notes_ui.links, notes: &st.notes };
        let out = editor::show(ui, note, &mut st.editor, &st.notes.root, &st.settings, &st.keymap, st.key_scopes, st.palette.open, Some(links));
        if let Some(dest) = out.create_note {
            actions.push(Action::CreateLinked(dest));
        }
        if out.rename {
            st.notes_ui.title_focus = TitleFocus::SelectAll;
            ui.ctx().request_repaint();
        }
        if out.changed {
            note.last_edit = Some(Instant::now());
            st.notes_ui.outline.stale = true;
        }
        if let Some(link) = out.open_link {
            actions.push(Action::Link(link));
        }
        if out.dropped.is_empty() {
        } else if note.format().editing(st.settings.markdown_in_text) == Format::Markdown {
            let (note, storage) = (note.rel.clone(), st.settings.image_storage);
            add_images(ui.ctx(), st, note, out.dropped, Purpose::Insert(out.drop_mark), storage);
        } else {
            let name = format::label(&note.rel).to_owned();
            st.toast_err(format!("Pictures can go only in Markdown notes, not in \u{201c}{name}\u{201d}"));
        }
        if out.missed > 0 {
            st.toast("The image was changed while its file was being added, so its link stayed as it was");
        }
        for request in out.images {
            image_request(ui.ctx(), st, request);
        }
    }
    // The status line is painted after the editor so it reflects this
    // frame's text / cursor (no extra repaint needed).
    if let (Some(rect), Some(note)) = (status_rect, st.open_note.as_ref()) {
        let status = editor::status_line(note, &mut st.editor);
        let font = egui::TextStyle::Small.resolve(ui.style());
        paint_truncated(&ui.painter_at(rect), egui::pos2(rect.left(), rect.center().y), status, font, pal.muted, rect.width());
    }
    apply_all(ui, st, actions);
}

/// The bar above the text: formatting controls on the left; the note's
/// location, its name (editing it renames the file) and the view controls on
/// the right. A narrow page puts the formatting controls on their own row.
fn note_bar(ui: &mut egui::Ui, st: &mut AppState, pal: &Palette, wide: bool, actions: &mut Vec<Action>) {
    if st.open_note.is_none() {
        return;
    }
    let format = st.editor.format();
    let tools: Vec<crate::customize::Tool> =
        crate::customize::toolbar(&st.settings, format.kind()).into_iter().filter(|t| format.allows(*t)).collect();
    let formatting = !editor::is_reading(&st.editor) && st.settings.editor_show_toolbar;
    let row = ui.available_width();
    // Sharing a row, the tools leave room for the view controls and the note's
    // name; a narrow page gives them a row of their own.
    let own_row = formatting && row < SHARED_BAR_MIN;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        if let Some(note) = st.open_note.as_ref().filter(|_| formatting && !own_row) {
            editor::toolbar(ui, note, &mut st.editor, &tools, row - BAR_RIGHT_RESERVE, &st.keymap);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            view_controls(ui, st, pal, wide, actions);
            location(ui, st, pal, actions);
        });
    });
    if own_row {
        if let Some(note) = st.open_note.as_ref() {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                editor::toolbar(ui, note, &mut st.editor, &tools, row, &st.keymap);
            });
        }
    }
}

/// Find, reading view, outline, graph, print and the "more" menu, laid out right to left.
fn view_controls(ui: &mut egui::Ui, st: &mut AppState, pal: &Palette, wide: bool, actions: &mut Vec<Action>) {
    let Some(note) = st.open_note.as_ref() else { return };
    let format = st.editor.format();
    let more = icons::button(ui, Icon::More, false, "Note actions");
    let tasks_on = st.settings.tasks_section;
    let rename_keys = st.keymap.hint(Shortcut::RenameNote);
    let history_keys = st.keymap.hint(Shortcut::VersionHistory);
    let print_keys = st.keymap.hint(Shortcut::PrintNote);
    let pictures = format == Format::Markdown;
    // Markdown can be edited formatted or as its source.
    let source = pictures.then_some(st.settings.editor_markdown);
    let keys = [rename_keys.as_str(), history_keys.as_str(), print_keys.as_str()];
    let mark_keys = [st.keymap.hint(Shortcut::PinNote), st.keymap.hint(Shortcut::StarNote)];
    egui::Popup::menu(&more).show(|ui| {
        mark_items(ui, &note.rel, &st.notes.marks, [&mark_keys[0], &mark_keys[1]], actions);
        ui.separator();
        more_menu(ui, note, pal, tasks_on, pictures, source, keys, actions);
    });
    let tip = st.keymap.tip("Print or save as PDF", Shortcut::PrintNote);
    if icons::button(ui, Icon::Print, false, &tip).clicked() {
        actions.push(Action::Print);
    }
    let graph_tip = st.keymap.tip("Graph: this note and the notes linked to it", Shortcut::Graph);
    if icons::button(ui, Icon::Graph, false, &graph_tip).clicked() {
        actions.push(Action::ShowGraph);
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

/// The note's folders and its name, laid out right to left (so the name sits
/// next to the view controls). Folders reveal themselves in the sidebar.
fn location(ui: &mut egui::Ui, st: &mut AppState, pal: &Palette, actions: &mut Vec<Action>) {
    let rename_tip = st.keymap.tip("Rename", Shortcut::RenameNote);
    let Some(note) = st.open_note.as_ref() else { return };
    let nui = &mut st.notes_ui;
    let room = ui.available_width() - 16.0;
    if room < 72.0 {
        // No room for the name: renaming happens in the sidebar instead.
        if std::mem::take(&mut nui.title_focus) != TitleFocus::None {
            actions.push(Action::StartRename(note.rel.clone(), note.title().to_string()));
        }
        return;
    }
    ui.add_space(12.0);
    format_chip(ui, note, st.settings.markdown_in_text, pal, actions);
    let id = egui::Id::new(TITLE_ID);
    let font = FontId::proportional(14.0);
    if nui.title_focus != TitleFocus::None {
        focus_text_edit(ui.ctx(), id, &nui.title_buf, nui.title_focus == TitleFocus::SelectAll);
        nui.title_focus = TitleFocus::None;
    }
    let shown = if nui.title_buf.is_empty() { UNTITLED } else { nui.title_buf.as_str() };
    let text_w = ui.painter().layout_no_wrap(shown.to_owned(), font.clone(), Color32::PLACEHOLDER).size().x;
    let r = ui.add(
        egui::TextEdit::singleline(&mut nui.title_buf)
            .id(id)
            .font(font)
            .frame(egui::Frame::NONE)
            .margin(Margin::symmetric(4, 2))
            .hint_text(UNTITLED)
            .char_limit(NAME_LIMIT)
            .desired_width((text_w + 4.0).clamp(20.0, room.min(320.0))),
    );
    if r.hovered() && !r.has_focus() {
        ui.painter().rect_stroke(r.rect, 4.0, Stroke::new(1.0, pal.border), egui::StrokeKind::Inside);
    }
    if r.lost_focus() {
        let escape = ui.input(|i| i.key_pressed(Key::Escape));
        if escape {
            nui.title_buf.clear();
            nui.title_buf.push_str(note.title());
        } else {
            actions.push(Action::CommitTitle);
        }
        // Enter and Esc go back to the text; a click elsewhere goes there.
        if escape || ui.input(|i| i.key_pressed(Key::Enter)) {
            actions.push(Action::FocusBody);
        }
    }
    if !r.has_focus() {
        r.on_hover_text(rename_tip);
    }

    for (end, _) in note.rel.rmatch_indices('/') {
        if ui.available_width() < 96.0 {
            break;
        }
        let folder = &note.rel[..end];
        ui.label(RichText::new("›").color(pal.muted));
        let label = RichText::new(last_component(folder)).color(pal.muted);
        let r = ui.add(egui::Button::new(label).frame(false).truncate());
        if r.on_hover_text(format!("Show {folder} in sidebar")).clicked() {
            actions.push(Action::RevealDir(folder.to_string()));
        }
    }
    if ui.available_width() >= 40.0 && icons::button(ui, Icon::Home, false, "Return to all notes").clicked() {
        actions.push(Action::CloseNote);
    }
    if ui.available_width() >= 64.0 && trail::any(st) {
        trail::buttons(ui, st, [false, true], actions);
    }
}

/// The note's extension after its name, muted. It names the format and
/// opens a menu that changes it (renaming only the extension).
fn format_chip(ui: &mut egui::Ui, note: &OpenNote, markdown_in_text: bool, pal: &Palette, actions: &mut Vec<Action>) {
    let Some(ext) = format::ext_of(&note.rel) else { return };
    let format = note.format();
    let chip = ui.add(egui::Button::new(RichText::new(format!(".{ext}")).size(12.5).color(pal.muted)).frame(false).small());
    let tip = if format == Format::Text && markdown_in_text {
        "Plain text, edited with the Markdown tools (Settings \u{203a} Notes). Click to change the format.".to_owned()
    } else {
        format!("{}. Click to change the format.", format.name())
    };
    let chip = chip.on_hover_text(tip);
    egui::Popup::menu(&chip).show(|ui| {
        ui.label(RichText::new("Format").small().strong().color(pal.muted));
        if let Some(f) = format_menu(ui, Some(format), None).filter(|f| *f != format) {
            actions.push(Action::ChangeFormat(f));
        }
        ui.separator();
        ui.label(RichText::new("The text stays exactly as it is.").small().color(pal.muted));
    });
}

/// `keys`: the current shortcuts for Rename, Version history and Print.
/// `pictures`: the note is edited as Markdown, so pictures can go in.
/// `source`: for a document edited as Markdown, whether its source is edited
/// instead of formatted text.
// Each flag decides a separate item of the menu.
#[allow(clippy::too_many_arguments)]
fn more_menu(
    ui: &mut egui::Ui,
    note: &OpenNote,
    pal: &Palette,
    tasks_on: bool,
    pictures: bool,
    source: Option<bool>,
    keys: [&str; 3],
    actions: &mut Vec<Action>,
) {
    let rel = note.rel.as_str();
    let format = note.format();
    let [rename_keys, history_keys, print_keys] = keys;
    ui.set_min_width(200.0);
    if ui.button("All notes").clicked() {
        actions.push(Action::CloseNote);
    }
    if ui.add(egui::Button::new("Rename").shortcut_text(rename_keys)).clicked() {
        actions.push(Action::FocusTitle);
    }
    if pictures && ui.button("Insert image\u{2026}").on_hover_text("Adds it at the caret. You can also drop images onto the note").clicked() {
        actions.push(Action::InsertImage);
    }
    let reveal = if ui.ctx().os() == egui::os::OperatingSystem::Mac { "Show in Finder" } else { "Show in file manager" };
    if ui.button(reveal).clicked() {
        actions.push(Action::Reveal(rel.to_string()));
    }
    if ui.button("Copy path").clicked() {
        actions.push(Action::CopyPath(rel.to_string()));
    }
    let print = egui::Button::new("Print\u{2026}").shortcut_text(print_keys);
    if ui.add(print).on_hover_text("Opens your computer\u{2019}s print dialog, where you can also save a PDF").clicked() {
        actions.push(Action::Print);
    }
    if ui.button(if format == Format::Markdown { "Copy as Markdown" } else { "Copy all text" }).clicked() {
        actions.push(Action::CopyMarkdown);
    }
    if let Some(source) = source {
        let item = egui::Button::selectable(source, "Edit Markdown source");
        if ui.add(item).on_hover_text("Edit the Markdown with its symbols instead of formatted text (for every note; also in Settings)").clicked() {
            actions.push(Action::ToggleMarkdownSource);
        }
    }
    if ui.button("Open with default app").on_hover_text("Saves the note, then opens it in the app your system uses for this kind of file").clicked() {
        actions.push(Action::OpenExternally(rel.to_string()));
    }
    ui.menu_button(format!("Format: {}", format.name()), |ui| {
        if let Some(f) = format_menu(ui, Some(format), None).filter(|f| *f != format) {
            actions.push(Action::ChangeFormat(f));
        }
    });
    let history = egui::Button::new("Version history").shortcut_text(history_keys);
    if ui.add(history).on_hover_text("See, compare and restore earlier versions of this note").clicked() {
        actions.push(Action::History);
    }
    if tasks_on && ui.button("Make a task from this note").on_hover_text("Adds a task to the Inbox that links here").clicked() {
        actions.push(Action::CreateTask(rel.to_string()));
    }
    ui.separator();
    if ui.button("Archive").clicked() {
        actions.push(Action::Archive(rel.to_string()));
    }
    if ui.button(RichText::new("Move to trash").color(pal.danger)).clicked() {
        actions.push(Action::Delete(rel.to_string()));
    }
}

fn refresh_outline(cache: &mut OutlineCache, note: &OpenNote, format: Format) {
    if cache.valid
        && !cache.stale
        && cache.format == format
        && cache.rel == note.rel
        && cache.len == note.text.len()
        && cache.hash == note.saved_hash
    {
        return;
    }
    cache.items = format.outline(&note.text);
    cache.format = format;
    cache.rel.clone_from(&note.rel);
    cache.len = note.text.len();
    cache.hash = note.saved_hash;
    cache.stale = false;
    cache.valid = true;
}

/// The heading outline, inside the side panel's scroll area. Rows outside
/// the view only reserve their space.
fn outline_panel(ui: &mut egui::Ui, st: &AppState, pal: &Palette, actions: &mut Vec<Action>) {
    section_caption(ui, "Outline", pal);
    let items = &st.notes_ui.outline.items;
    let min_level = items.iter().map(|h| h.0).min().unwrap_or(1);
    for (level, title, idx) in items {
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), OUTLINE_ROW_H), Sense::click());
        if !ui.is_rect_visible(rect) {
            continue;
        }
        let vis = ui.visuals();
        let painter = ui.painter();
        if resp.hovered() {
            painter.rect_filled(rect, theme::radius(), vis.widgets.hovered.weak_bg_fill);
        }
        let depth = level.saturating_sub(min_level) as f32;
        let x = rect.left() + 6.0 + depth * 12.0;
        let (font, color) = if *level == min_level {
            (theme::bold(13.0), vis.text_color())
        } else {
            (FontId::proportional(13.0), if depth > 1.0 { pal.muted } else { vis.text_color() })
        };
        paint_truncated(painter, egui::pos2(x, rect.center().y), title, font, color, rect.right() - 4.0 - x);
        if resp.on_hover_text("Jump to this heading").clicked() {
            actions.push(Action::JumpTo(*idx));
        }
    }
}

/// Footer: the editor's word count (painted by `note_page` once the editor
/// has run) and, when the side panel doesn't list them, the notes that link
/// here. Save state lives in the top bar with the rest of the app's.
fn footer(ui: &mut egui::Ui, st: &AppState, pal: &Palette, links: bool, actions: &mut Vec<Action>) -> Option<Rect> {
    st.open_note.as_ref()?;
    let row = ui.available_rect_before_wrap();
    let row = Rect::from_min_size(row.min, egui::vec2(row.width(), 18.0));
    ui.allocate_rect(row, Sense::hover());
    let mut status = row;
    if links && st.settings.editor_show_backlinks {
        let used = ui
            .scope_builder(UiBuilder::new().max_rect(row).layout(Layout::right_to_left(Align::Center)), |ui| {
                linking::footer_button(ui, st, pal, actions);
            })
            .response
            .rect;
        if used.width() > 1.0 {
            status.max.x = (used.left() - 12.0).max(status.left());
        }
    }
    st.settings.editor_show_word_count.then_some(status)
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

fn apply_all(ui: &egui::Ui, st: &mut AppState, actions: Vec<Action>) {
    if actions.is_empty() {
        return;
    }
    for a in actions {
        apply(ui, st, a);
    }
    // Parts of the UI drawn earlier this frame are now stale: one more frame.
    ui.ctx().request_repaint();
}

fn apply(ui: &egui::Ui, st: &mut AppState, action: Action) {
    match action {
        // Opened once the page is drawn, after what was typed just before.
        Action::Open(rel) => st.notes_ui.request_note = Some(rel),
        Action::ToggleDir(rel) => {
            let nui = &mut st.notes_ui;
            if !nui.expanded.remove(&rel) {
                nui.expanded.insert(rel.clone());
            }
            nui.current_folder = Some(rel);
        }
        Action::RevealDir(rel) => {
            if !st.notes_ui.filter.is_empty() {
                // It may hide the folder.
                st.notes_ui.filter.clear();
                st.notes_ui.filter_dirty = true;
            }
            reveal_folder(&mut st.notes_ui, &rel);
            st.notes_ui.scroll_to = Some(rel);
        }
        Action::StartRename(rel, name) => {
            st.notes_ui.rename = Some(Rename { rel, buf: name.clone(), orig: name, focus: true });
            st.notes_ui.starred.renaming = false;
        }
        Action::RenameStarred(rel, name) => {
            st.notes_ui.rename = Some(Rename { rel, buf: name.clone(), orig: name, focus: true });
            st.notes_ui.starred.renaming = true;
        }
        Action::Pin(rel, on) => starred::pin(st, &rel, on),
        Action::Star(rel, on) => starred::star(st, &rel, on),
        Action::PlaceStarred(rel, at) => {
            st.notes.place_starred(&rel, at.as_deref());
        }
        Action::CommitRename => commit_rename(st),
        Action::CancelRename => st.notes_ui.rename = None,
        Action::PromptFolder(parent, kind) => {
            reveal_folder(&mut st.notes_ui, &parent);
            st.notes_ui.new_folder = Some(NewFolder { parent, kind, buf: String::new(), focus: true });
        }
        Action::SetKind(rel, kind) => manage::set_kind(st, &rel, kind),
        Action::SelectTopLevel => st.notes_ui.current_folder = Some(String::new()),
        Action::CommitNewFolder => commit_new_folder(st),
        Action::CancelNewFolder => st.notes_ui.new_folder = None,
        // Made once the page is drawn, after what was typed just before.
        Action::NewNote(folder) => st.notes_ui.request_new = Some(NewItem::Note(folder)),
        Action::NewDocument(folder, format) => st.notes_ui.request_new = Some(NewItem::Document(folder, format)),
        Action::ChangeFormat(format) => change_format(st, format),
        Action::OpenExternally(rel) => {
            let affects_open = st.open_note.as_ref().is_some_and(|n| n.rel == rel);
            if affects_open && !st.flush_note() {
                return;
            }
            match st.notes.abs(&rel) {
                Ok(p) => spawn_helper(st, open_command(&p), "the file"),
                Err(e) => st.toast_err(format!("Could not open it: {e}")),
            }
        }
        Action::Template(t) => st.notes_ui.request_new = Some(NewItem::Template(t)),
        Action::Daily => st.notes_ui.request_new = Some(NewItem::Daily),
        Action::MoveTo(rel, dest) => request_move(st, rel, dest, None),
        Action::Place(rel, dir, at) => request_move(st, rel, dir, Some(at)),
        Action::Reveal(rel) => match st.notes.abs(&rel) {
            Ok(p) => spawn_helper(st, reveal_command(&p), "the file manager"),
            Err(e) => st.toast_err(format!("Could not reveal: {e}")),
        },
        Action::OpenRoot => {
            let root = st.notes.root.clone();
            spawn_helper(st, open_command(&root), "the file manager");
        }
        Action::CopyPath(rel) => match st.notes.abs(&rel) {
            Ok(p) => {
                ui.ctx().copy_text(p.display().to_string());
                st.toast("Path copied");
            }
            Err(e) => st.toast_err(format!("Could not copy path: {e}")),
        },
        Action::CreateTask(rel) => create_task_from_note(st, &rel),
        Action::Archive(rel) => {
            if is_dir(&st.notes.entries, &rel) {
                let keys: std::io::Result<Vec<_>> = st.notes.notes().filter(|e| is_within(&e.rel, &rel))
                    .map(|e| crate::archive::Key::note(&st.notes, &e.rel)).collect();
                match keys {
                    Ok(keys) => {
                        let message = format!("Archive {} documents in “{rel}” and its subfolders? Empty folders stay in place.", keys.len());
                        crate::archive::ask(st, keys, message);
                    }
                    Err(e) => st.toast_err(format!("Could not check the folder before archiving: {e}")),
                }
            } else {
                match crate::archive::Key::note(&st.notes, &rel) {
                    Ok(key) => crate::archive::quick(st, &[key]),
                    Err(e) => st.toast_err(format!("Could not check the document before archiving: {e}")),
                }
            }
        }
        Action::Delete(rel) => ask_delete(st, rel),
        Action::Restore(name) => restore(st, &name),
        Action::EmptyTrash(only) => trash::ask_delete(st, only.as_deref()),
        Action::OpenTrash => trash::open(st),
        Action::OpenFirstMatch => {
            let first = st
                .notes
                .entries
                .iter()
                .zip(st.notes_ui.filter_mask.iter())
                .find(|(e, m)| **m && !e.is_dir)
                .map(|(e, _)| e.rel.clone());
            if let Some(rel) = first {
                st.notes_ui.request_note = Some(rel);
            }
        }
        Action::CommitTitle => commit_title(st),
        Action::FocusTitle => st.notes_ui.title_focus = TitleFocus::SelectAll,
        Action::FocusBody => editor::focus_body(&mut st.editor),
        // The note, or the document from another folder, saved and closed
        // once the page is drawn, after what was typed just before.
        Action::CloseNote => st.notes_ui.request_home = true,
        Action::CopyMarkdown => {
            if let Some(n) = st.open_note.as_ref().or(st.outside.as_ref().map(|d| &d.note)) {
                ui.ctx().copy_text(n.text.clone());
                st.toast(if n.format() == Format::Markdown { "Copied as Markdown" } else { "Copied" });
            }
        }
        Action::ToggleMarkdownSource => {
            st.settings.editor_markdown = !st.settings.editor_markdown;
            st.settings_dirty = true;
        }
        Action::ToggleOutline => {
            st.settings.editor_show_outline = !st.settings.editor_show_outline;
            st.settings_dirty = true;
        }
        Action::ToggleReading => editor::toggle_mode(&mut st.editor),
        Action::JumpTo(c) => editor::jump_to(&mut st.editor, c),
        Action::OpenAt(rel, at) => {
            if open_note(st, &rel) {
                editor::jump_to(&mut st.editor, at);
            }
        }
        Action::CreateLinked(dest) => linking::create_linked(st, &dest),
        Action::RetryLinks => linking::retry(st),
        Action::DismissLinkProblems => st.notes_ui.link_problems.clear(),
        Action::Link(link) if st.outside.is_some() => outside::follow_link(ui, st, &link),
        Action::Link(link) => handle_link(ui, st, &link),
        Action::History => history::open(st),
        Action::Print => super::print::request(st),
        Action::ShowGraph => graph::show(st),
        Action::CloseGraph => {
            st.notes_ui.close_graph();
        }
        Action::GraphOpen(rel) => graph::open(st, rel),
        Action::GraphAround(rel) => graph::around(st, rel),
        Action::GraphZoom(factor) => graph::zoom(st, factor),
        Action::GraphFit => graph::fit(st),
        Action::GraphRelayout => graph::relayout(st),
        Action::RevealNote(rel) => {
            let nui = &mut st.notes_ui;
            reveal_folder(nui, parent_rel(&rel));
            if !nui.filter.is_empty() {
                nui.filter.clear(); // it may hide the note
                nui.filter_dirty = true;
            }
            nui.scroll_to = Some(rel);
        }
        Action::Go(back) => trail::go(st, back),
        Action::Outside(cmd) => outside::apply(ui, st, cmd),
        Action::InsertImage => {
            // The chosen file goes where the caret is now, even if typing moves on.
            let mark = st.open_note.as_ref().map(|n| st.editor.mark_caret(&n.text, 1));
            pick_image(ui.ctx(), st, Purpose::Insert(mark));
        }
    }
}

/// Open a note from the notes UI (commits a pending title edit first).
fn open_note(st: &mut AppState, rel: &str) -> bool {
    if st.open_note.as_ref().is_some_and(|n| n.rel == rel) {
        st.notes_ui.note_opened();
        return true;
    }
    commit_title(st);
    st.open_note(rel)
}

/// Expand `folder` and its ancestors and make it the current folder.
fn reveal_folder(nui: &mut NotesUi, folder: &str) {
    if folder.is_empty() {
        return;
    }
    for a in ancestors(folder).chain(std::iter::once(folder)) {
        if !nui.expanded.contains(a) {
            nui.expanded.insert(a.to_string());
        }
    }
    nui.current_folder = Some(folder.to_string());
}

fn is_dir(entries: &[NoteEntry], rel: &str) -> bool {
    entries.iter().any(|e| e.is_dir && e.rel == rel)
}

/// Folder new notes go into: the current folder, else the open note's
/// folder, else the top level ("").
fn target_folder(st: &AppState) -> String {
    let open = || st.open_note.as_ref().map(|n| parent_rel(&n.rel));
    let current = st.notes_ui.current_folder.as_deref().filter(|f| f.is_empty() || is_dir(&st.notes.entries, f));
    current.or_else(|| open().filter(|f| is_dir(&st.notes.entries, f))).unwrap_or_default().to_owned()
}

enum NewName<'a> {
    FirstLine(&'a str),
    Fixed(&'a str),
}

/// A new empty document. Notes and plain text are named after their first
/// line; other documents are named first: the name field takes focus.
fn new_document(st: &mut AppState, folder: Option<&str>, format: Format) -> Option<String> {
    if format.names_from_first_line() {
        return new_note(st, folder, NewName::FirstLine(UNTITLED), format, "", Caret::Start);
    }
    let rel = new_note(st, folder, NewName::Fixed(UNTITLED), format, "", Caret::Start)?;
    editor::hold_focus(&mut st.editor);
    st.notes_ui.title_focus = TitleFocus::SelectAll;
    Some(rel)
}

/// Create a note (in `folder`, or the current folder) and open it for writing.
fn new_note(st: &mut AppState, folder: Option<&str>, name: NewName, format: Format, content: &str, caret: Caret) -> Option<String> {
    new_file(st, folder, name, format.ext(), content, caret)
}

/// [`new_note`] with the file's extension as given: a link to `config.yml`
/// makes `config.yml`, which the same link then finds again.
fn new_file(st: &mut AppState, folder: Option<&str>, name: NewName, ext: &str, content: &str, caret: Caret) -> Option<String> {
    if !saved_before_new(st) {
        return None;
    }
    let folder = folder.map_or_else(|| target_folder(st), str::to_owned);
    let (title, follow) = match name {
        NewName::FirstLine(title) => (title, true),
        NewName::Fixed(title) => (title, false),
    };
    links_before(st);
    match st.notes.create_file(&folder, title, ext, content) {
        Ok(rel) => {
            // Links elsewhere that already use this name keep their note.
            links_after(st, &[], std::slice::from_ref(&rel));
            let key = super::path_key(&rel).into_owned();
            if follow {
                let hash = Some(super::store::hash_str(content));
                st.store.auto_note_names.insert(key, crate::model::AutoName::new(title, hash));
                st.store.dirty = true;
            } else if st.store.auto_note_names.remove(&key).is_some() {
                st.store.dirty = true;
            }
            let nui = &mut st.notes_ui;
            reveal_folder(nui, &folder);
            if !nui.filter.is_empty() {
                nui.filter.clear(); // make sure the new note is visible
                nui.filter_dirty = true;
            }
            if open_note(st, &rel) {
                let at = match caret {
                    Caret::Start => 0,
                    Caret::FirstLineEnd => content.lines().next().map_or(0, |l| l.chars().count()),
                    Caret::End => content.chars().count(),
                };
                editor::start_writing(&mut st.editor, at);
            }
            Some(rel)
        }
        Err(e) => {
            st.toast_err(format!("Could not create note: {e}"));
            None
        }
    }
}

/// First `base`, `base 2`, `base 3`, … that doesn't exist in `folder` with
/// extension `ext` (so a template's heading matches the file name).
fn free_title(st: &AppState, folder: &str, base: &str, ext: &str) -> String {
    let path = |t: &str| if folder.is_empty() { format!("{t}.{ext}") } else { format!("{folder}/{t}.{ext}") };
    if !st.notes.exists(&path(base)) {
        return base.to_string();
    }
    (2..1000).map(|i| format!("{base} {i}")).find(|t| !st.notes.exists(&path(t))).unwrap_or_else(|| base.to_string())
}

/// Templates and daily notes are written for notes: plain text when that is
/// the default, Markdown otherwise.
fn note_template_format(st: &AppState) -> Format {
    if st.settings.note_kind() == Kind::Text { Format::Text } else { Format::Markdown }
}

/// Template content in `format`.
fn in_format(markdown: String, format: Format) -> String {
    if format == Format::Text { plain_text(&markdown) } else { markdown }
}

/// Save what is open (a note, or a document from another folder) before
/// creating a note or switching documents: if it can't be saved, the
/// editor stays on it and nothing is made, not even a folder.
fn saved_before_new(st: &mut AppState) -> bool {
    commit_title(st);
    st.save_open_note() && st.flush_outside()
}

fn new_from_template(st: &mut AppState, t: Template) {
    if !saved_before_new(st) {
        return;
    }
    let folder = target_folder(st);
    let today = st.today;
    let format = note_template_format(st);
    let title = free_title(st, &folder, &template_title(t, today), format.ext());
    let content = in_format(template_content(t, &title, last_component(home_folder(&st.notes.entries, &folder)), today, st.settings.week_starts_monday), format);
    let caret = if t == Template::Blank { Caret::Start } else { Caret::FirstLineEnd };
    new_note(st, Some(&folder), NewName::FirstLine(&title), format, &content, caret);
}

fn open_daily(st: &mut AppState) {
    if !saved_before_new(st) {
        return;
    }
    // Settings > Notes > Daily notes; a name that can't be a notebook is "Daily".
    let name = st.settings.daily_notebook();
    let notebook = match daily_folder(st, &name) {
        Ok(rel) => rel,
        Err(e) => {
            st.toast_err(e);
            return;
        }
    };
    let stem = st.today.format("%Y-%m-%d").to_string();
    // Today's note may be in either note format.
    for ext in [Format::Markdown.ext(), Format::Text.ext()] {
        let rel = format!("{notebook}/{stem}.{ext}");
        if st.notes.exists(&rel) {
            open_note(st, &rel);
            return;
        }
    }
    let today = st.today;
    // The tasks list only while Tasks is on and the setting asks for it.
    let tasks = (st.settings.daily_note_tasks && st.settings.tasks_section).then(|| {
        let mut due: Vec<&crate::model::Task> = st
            .store
            .tasks
            .iter()
            .filter(|t| !t.is_done() && !t.is_deferred(today) && t.due.is_some_and(|d| d <= today))
            .collect();
        due.sort_by_key(|t| (t.due, std::cmp::Reverse(t.priority), t.order));
        due.iter().map(|t| (t.title.clone(), t.due.is_some_and(|d| d < today))).collect::<Vec<(String, bool)>>()
    });
    let format = note_template_format(st);
    let content = in_format(daily_note(today, tasks.as_deref()), format);
    new_note(st, Some(&notebook), NewName::Fixed(&stem), format, &content, Caret::End);
}

/// The daily notes notebook `name` (a path when it is in another folder),
/// made with the folders on the way when there is none.
fn daily_folder(st: &mut AppState, name: &str) -> Result<String, String> {
    use crate::notes::store::display_name;
    let mut at = String::new();
    for part in name.split('/') {
        // Folders are listed by their composed (NFC) names.
        let wanted = display_name(part);
        let existing = st.notes.entries.iter().find(|e| e.is_dir && parent_rel(&e.rel) == at && e.name.eq_ignore_ascii_case(&wanted));
        let path = if at.is_empty() { part.to_owned() } else { format!("{at}/{part}") };
        at = match existing {
            Some(e) => e.rel.clone(),
            // A folder the list leaves out (one holding only pictures) is used as it is,
            // rather than a new "Name 2" each time.
            None if st.notes.abs(&path).is_ok_and(|p| p.is_dir()) => path,
            // A file by that name: creating "Name 2" would leave the next Daily looking
            // for "Name" again, so say why instead.
            None if st.notes.abs(&path).is_ok_and(|p| p.exists()) => {
                return Err(format!("A file named {path} is in the way of the daily notes notebook. Rename it, or choose another notebook in Settings > Notes."));
            }
            None => st.notes.create_folder(&at, part, Some(FolderKind::Notebook)).map_err(|e| format!("Could not create the {path} notebook: {e}"))?,
        };
    }
    Ok(at)
}

/// The daily notes notebook moved, or a folder it is in did: daily notes
/// keep going there. Giving it another name itself is left alone: that can
/// also put the old notes aside to start again.
fn follow_daily(st: &mut AppState, old: &str, new: &str) {
    use crate::notes::store::display_name;
    let daily = st.settings.daily_notebook();
    let (shown, old) = (display_name(&daily), display_name(old));
    let Some((head, rest)) = shown.split_at_checked(old.len()) else { return };
    let named = rest.is_empty() && !last_component(&old).eq_ignore_ascii_case(&display_name(last_component(new)));
    if !head.eq_ignore_ascii_case(&old) || !(rest.is_empty() || rest.starts_with('/')) || named {
        return;
    }
    if let Some(path) = crate::model::clean_notebook_name(&format!("{new}{rest}")) {
        st.settings.daily_notebook = path;
        st.settings_dirty = true;
    }
}

fn commit_new_folder(st: &mut AppState) {
    let Some(nf) = st.notes_ui.new_folder.take() else { return };
    let name = nf.buf.trim();
    if name.is_empty() {
        return;
    }
    match make_folder(st, &nf.parent, name, Some(nf.kind)) {
        Ok(rel) => {
            reveal_folder(&mut st.notes_ui, &rel);
            st.notes_ui.scroll_to = Some(rel);
        }
        Err(e) => st.toast_err(format!("Could not create folder: {}", e.message())),
    }
}

fn commit_rename(st: &mut AppState) {
    let Some(r) = st.notes_ui.rename.take() else { return };
    // An unedited name stays exactly as it is ("Report.md" for Report.md.md
    // is a name, not a typed extension).
    if r.buf.trim() == r.orig.trim() {
        return;
    }
    let is_folder = is_dir(&st.notes.entries, &r.rel);
    let name = if is_folder { r.buf.trim() } else { without_own_ext(r.buf.trim(), &r.rel) };
    if name.is_empty() || name == r.orig {
        return;
    }
    if let Err(OpError::Failed(e)) = rename_item(st, &r.rel, name) {
        st.toast_err(format!("Could not rename \u{201c}{}\u{201d}: {e}", r.orig));
    }
}

/// Rename the open note's file from the title field.
fn commit_title(st: &mut AppState) {
    let Some(note) = st.open_note.as_ref() else { return };
    if st.notes_ui.title_for.as_deref() != Some(note.rel.as_str()) {
        return; // the buffer belongs to another note
    }
    let old_title = note.title().to_string();
    let new_title = without_own_ext(st.notes_ui.title_buf.trim(), &note.rel).to_string();
    if st.notes_ui.title_buf == old_title || new_title == old_title {
        // Only surrounding spaces were typed: no draft remains to block naming.
        st.notes_ui.title_buf = old_title;
        return;
    }
    if new_title.is_empty() {
        st.notes_ui.title_buf = old_title;
        return;
    }
    let old_rel = note.rel.clone();
    if !st.flush_note() { return; }
    links_before(st);
    match st.notes.rename(&old_rel, &new_title) {
        Ok(new_rel) => {
            st.store.dirty |= st.store.auto_note_names.remove(super::path_key(&old_rel).as_ref()).is_some();
            path_changed(st, &old_rel, &new_rel);
            let retitled = sync_open_heading(st, &old_title);
            let retitle = retitled.as_ref().map(|(old, new)| Retitle { rel: &old_rel, old, new });
            linking::links_after_retitle(st, &[(old_rel.clone(), new_rel)], &[], retitle.as_ref());
        }
        Err(e) => {
            st.toast_err(format!("Could not rename: {e}"));
            st.notes_ui.title_buf = old_title;
        }
    }
}

/// The rules `note` is edited by. Read from the note, not the editor, which
/// learns of a newly opened note only when it draws it.
fn editing_format(st: &AppState, note: &OpenNote) -> Format {
    note.format().editing(st.settings.markdown_in_text)
}

/// A name typed for the document at `rel`, without its own extension when
/// typed out ("fib.py" for `fib.py`). Any other ending is part of the name:
/// a format changes only through the format menu.
pub(crate) fn without_own_ext<'a>(typed: &'a str, rel: &str) -> &'a str {
    match (format::split_ext(typed), format::ext_of(rel)) {
        (Some((stem, ext)), Some(own)) if ext.eq_ignore_ascii_case(own) && !stem.trim().is_empty() => stem.trim_end(),
        _ => typed,
    }
}

/// Give the open note another format: the same name and text with the
/// format's extension.
fn change_format(st: &mut AppState, format: Format) {
    let Some(note) = st.open_note.as_ref() else { return };
    if note.format() == format {
        return;
    }
    commit_title(st);
    let Some(old) = st.open_note.as_ref().map(|n| n.rel.clone()) else { return };
    if !st.flush_note() {
        return;
    }
    // Like a rename: links to the document keep leading to it.
    links_before(st);
    match st.notes.change_format(&old, format) {
        Ok(new_rel) => {
            path_changed(st, &old, &new_rel);
            st.report_history_warning();
            // Only notes and plain text follow their first line.
            if !format.names_from_first_line() {
                st.store.dirty |= st.store.auto_note_names.remove(super::path_key(&new_rel).as_ref()).is_some();
            }
            st.toast_ok(format!("Changed to {}: {}", format.name(), format::label(&new_rel)));
            links_after(st, &[(old, new_rel)], &[]);
        }
        Err(e) => st.toast_err(format!("Could not change the format: {e}")),
    }
}

/// After renaming the open note: keep a first-line `# Title` heading that
/// mirrored the old title in step with the new one (in Markdown only: other
/// documents keep their text exactly). When it changed, returns the
/// heading's text before and after as Markdown reads it, which drops closing
/// hashes (`# Cells #` reads as `Cells`), so anchors can follow it.
fn sync_open_heading(st: &mut AppState, old_title: &str) -> Option<(String, String)> {
    if st.open_note.as_ref().is_none_or(|n| editing_format(st, n) != Format::Markdown) {
        return None;
    }
    let n = st.open_note.as_mut()?;
    let new_title = n.title().to_string();
    let text = sync_heading(&n.text, old_title, &new_title)?;
    n.text = text;
    n.last_edit = Some(Instant::now());
    st.notes_ui.outline.stale = true;
    let heading = |title: &str| crate::notes::markdown::heading_title(title).map(str::to_owned);
    heading(old_title).zip(heading(&new_title))
}

/// Reserve name ownership while a document is out of the notes tree.
/// Move exact paths together so a bulk action visits each alias only once.
pub(crate) fn archive_names(st: &mut AppState, paths: HashSet<String>, restore: bool) {
    let mut moves = std::collections::HashMap::new();
    for rel in paths {
        let rel = super::path_key(&rel).into_owned();
        let reserved = format!("{}{rel}", super::store::ARCHIVED);
        // Reserve the current name as well as any older names. Otherwise
        // following a plain wiki link could create a blank replacement.
        // Don't take ownership of an alias belonging to a different note.
        if restore {
            if st.store.note_aliases.get(&rel) == Some(&reserved) {
                st.store.note_aliases.remove(&rel);
                st.store.dirty = true;
            }
        } else if let std::collections::btree_map::Entry::Vacant(entry) = st.store.note_aliases.entry(rel.clone()) {
            entry.insert(reserved.clone());
            st.store.dirty = true;
        }
        let (old, new) = if restore { (reserved, rel) } else { (rel, reserved) };
        st.notes.marks.follow(&old, &new);
        if let Some(day) = st.store.note_created.remove(&old) {
            st.store.note_created.insert(new.clone(), day);
            st.store.dirty = true;
        }
        if let Some(value) = st.store.auto_note_names.remove(&old) {
            st.store.auto_note_names.insert(new.clone(), value);
            st.store.dirty = true;
        }
        moves.insert(old, new);
    }
    for path in st.store.note_aliases.values_mut() {
        if let Some(new) = moves.get(super::path_key(path).as_ref()) {
            path.clone_from(new);
            st.store.dirty = true;
        }
    }
    st.notes_ui.rename_pending.retain(|p| !moves.contains_key(super::path_key(p).as_ref()));
}

/// Keep ownership of automatic names, and the targets of links to their old
/// names, through moves, including folder moves and trash/restore. A
/// permanently deleted path loses its entries.
pub(crate) fn relocate_auto_names(st: &mut AppState, old: &str, new: Option<&str>) {
    // Pending filename retries follow their note too (and end with it).
    let pending = std::mem::take(&mut st.notes_ui.rename_pending);
    st.notes_ui.rename_pending = pending
        .into_iter()
        .filter_map(|p| match (rewrite_rel(old, new.unwrap_or(old), &p), new) {
            (Some(_), None) => None,
            (Some(moved), Some(_)) => Some(moved),
            (None, _) => Some(p),
        })
        .collect();
    // Compare in the normalized form a volume may report paths in.
    let old_key = super::path_key(old).into_owned();
    let new_key = new.map(|n| super::path_key(n).into_owned());
    let mut changed = false;
    st.store.note_aliases.retain(|_, target| {
        let key = super::path_key(target).into_owned();
        match new_key.as_deref() {
            Some(new) => {
                if let Some(moved) = rewrite_rel(&old_key, new, &key) {
                    *target = moved;
                    changed = true;
                }
                true
            }
            None => {
                let stale = key == old_key || is_within(&key, &old_key);
                changed |= stale;
                !stale
            }
        }
    });
    if changed {
        st.store.dirty = true;
    }
    let old = super::path_key(old);
    let new = new.map(super::path_key);
    let mut dates = Vec::new();
    st.store.note_created.retain(|path, day| {
        if path != old.as_ref() && !is_within(path, &old) { return true; }
        if let Some(new) = &new {
            dates.push((format!("{new}{}", &path[old.len()..]), *day));
        }
        st.store.dirty = true;
        false
    });
    st.store.note_created.extend(dates);
    let mut moved = Vec::new();
    st.store.auto_note_names.retain(|path, base| {
        if path != old.as_ref() && !is_within(path, &old) {
            return true;
        }
        if let Some(new) = &new {
            moved.push((format!("{new}{}", &path[old.len()..]), base.clone()));
        }
        st.store.dirty = true;
        false
    });
    st.store.auto_note_names.extend(moved);
}

/// Update every reference to a renamed / moved item.
fn path_changed(st: &mut AppState, old: &str, new: &str) {
    follow_question(st, old, new);
    follow_daily(st, old, new);
    relocate_auto_names(st, old, Some(new));
    // Image files that went along: files first, then the note or folder.
    let mut moved = std::mem::take(&mut st.notes.image_moves);
    // Other notes may show pictures from the files that moved: the note's
    // own images, or anything in a folder.
    let files = match moved.is_empty() {
        false => moved.clone(),
        true if is_dir(&st.notes.entries, new) => vec![(old.to_owned(), new.to_owned())],
        true => Vec::new(),
    };
    moved.push((old.to_owned(), new.to_owned()));
    let nui = &mut st.notes_ui;
    if let Some(n) = st.open_note.as_mut() {
        if let Some(r) = rewrite_rel(old, new, &n.rel) {
            // Pictures still to go into it get links for where it is now.
            st.editor.note_moved(&n.rel, &r, &moved);
            n.rel = r;
            nui.title_for = None; // resync the title field with the (sanitised) new name
            // Its folders were re-keyed below / revealed by the caller; don't
            // re-reveal (that would steal the caller's scroll target).
            nui.revealed_for = Some(n.rel.clone());
            nui.conflict_warned = None;
            nui.outline.stale = true;
        } else {
            // It stayed, but pictures waiting to go into it may have moved.
            st.editor.note_moved(&n.rel, &n.rel, &moved);
        }
    }
    // Images being added, or chosen, for a note that moved go with it.
    for (from, to) in &moved {
        nui.imports.follow(from, to);
    }
    if let Some(pick) = nui.image_pick.as_mut() {
        if let Some(r) = rewrite_rel(old, new, &pick.note) {
            pick.note = r;
        }
    }
    // The move rewrote the open note's image links on disk (it was saved
    // first): make the same edits to the open text, keeping the caret.
    let rewrites = std::mem::take(&mut st.notes.link_rewrites);
    // A note named from its first line is recognized by its content, open
    // or not: its naming record follows the rewrite, if it described the
    // text the move rewrote.
    for rw in &rewrites {
        if let Some(record) = st.store.auto_note_names.get_mut(super::path_key(&rw.rel).as_ref()) {
            if record.hash == Some(rw.before) {
                record.hash = Some(rw.after);
                st.store.dirty = true;
            }
        }
    }
    let mut reload = false;
    if let Some(n) = st.open_note.as_mut() {
        match rewrites.iter().find(|r| r.rel == n.rel) {
            Some(rw) if rw.before == n.saved_hash && !n.is_dirty() => {
                let selection = st.editor.selection();
                let shift = |i| links::shift_char_index(&n.text, &rw.edits, i);
                let selection = shift(selection.start)..shift(selection.end);
                let after = links::apply(&n.text, &rw.edits);
                let before = std::mem::replace(&mut n.text, after);
                n.saved_hash = crate::notes::store::hash_str(&n.text);
                n.disk_mtime = st.notes.mtime(&n.rel);
                st.editor.text_replaced(selection, &before, &rw.edits, &n.text);
                nui.outline.stale = true;
            }
            // Another program changed the file before the move rewrote it:
            // take the rewritten file now, before the stale links are edited.
            Some(_) => reload = !n.is_dirty(),
            None => {}
        }
    }
    if nui.expanded.iter().any(|k| rewrite_rel(old, new, k).is_some()) {
        nui.expanded = nui.expanded.drain().map(|k| rewrite_rel(old, new, &k).unwrap_or(k)).collect();
    }
    if let Some(r) = nui.current_folder.as_deref().and_then(|f| rewrite_rel(old, new, f)) {
        nui.current_folder = Some(r);
    }
    if let Some(r) = nui.new_folder.as_ref().and_then(|f| rewrite_rel(old, new, &f.parent)) {
        if let Some(f) = nui.new_folder.as_mut() {
            f.parent = r;
        }
    }
    if nui.rename.as_ref().is_some_and(|r| rewrite_rel(old, new, &r.rel).is_some()) {
        nui.rename = None;
    }
    if let Some(r) = nui.scroll_to.as_deref().and_then(|t| rewrite_rel(old, new, t)) {
        nui.scroll_to = Some(r);
    }
    if let Some(r) = nui.request_print.as_deref().and_then(|t| rewrite_rel(old, new, t)) {
        nui.request_print = Some(r);
    }
    if let Some(view) = nui.history.as_mut() {
        view.follow(old, new);
    }
    nui.trail.follow(old, new);
    graph::follow(nui, old, new);
    linking::problems_moved(nui, old, new);

    // Tasks link notes by path: keep those links working.
    let mut changed = false;
    for t in st.store.tasks.iter_mut() {
        if let Some(np) = t.note.as_deref().and_then(|p| rewrite_rel(old, new, p)) {
            t.note = Some(np);
            changed = true;
        }
    }
    if changed {
        st.store.dirty = true;
    }
    // So do deleted tasks waiting in an Undo toast.
    for t in st.toasts.iter_mut().filter_map(|toast| toast.undo_task.as_mut()) {
        if let Some(np) = t.note.as_deref().and_then(|p| rewrite_rel(old, new, p)) {
            t.note = Some(np);
        }
    }
    linking::image_links_after(st, &files, new);
    if reload {
        check_external_change(st);
    }
}

fn request_move(st: &mut AppState, rel: String, dest: String, at: Option<At<String>>) {
    if parent_rel(&rel) == dest || is_dir(&st.notes.entries, &rel) {
        finish_move(st, &rel, &dest, at, None);
        return;
    }
    if !can_move(&st.notes.entries, &rel, &dest) {
        return;
    }
    let Some(chosen) = st.notes.chosen(&rel, &dest) else {
        st.toast_err("The file or destination is unavailable.");
        return;
    };
    st.confirm = Some(Confirm {
        title: "Move file?".into(), message: move_message(&rel, &dest), confirm_label: "Move anyway".into(),
        action: ConfirmAction::MoveNote { rel, dest, at, chosen, copy_images: false },
    });
}

/// A note asked about got a new name in its folder (autosave names notes
/// from their first line): the question is about it under that name. If the
/// file renamed was another one, put in its place meanwhile, drop the question.
fn follow_question(st: &mut AppState, old: &str, new: &str) {
    let Some(Confirm { message, action: ConfirmAction::MoveNote { rel, dest, chosen, .. }, .. }) = &mut st.confirm else { return };
    if rel != old || parent_rel(old) != parent_rel(new) {
        return;
    }
    let now = st.notes.identity_of(new);
    // Rewriting the note's image links for the new name replaced its file.
    let renamed = st.notes.link_rewrites.iter().find(|r| r.rel == new).map_or(now, |r| r.replaced);
    match now.filter(|_| renamed == Some(chosen.file)) {
        Some(id) => {
            chosen.file = id;
            *rel = new.to_owned();
            *message = move_message(rel, dest);
        }
        None => {
            st.confirm = None;
            st.toast_err("The file to move changed. Choose the move again.");
        }
    }
}

/// The person agreed to the move `st.confirm` asks about.
pub(crate) fn confirm_move(st: &mut AppState, copy_images: bool) {
    let Some(ConfirmAction::MoveNote { rel, .. }) = st.confirm.as_ref().map(|c| &c.action) else { return };
    // While the question is still there to follow the save.
    if let Some(before) = st.open_note.as_ref().filter(|n| n.rel == *rel).map(|n| n.saved_hash) {
        if !st.flush_note() {
            return;
        }
        // The saved text may give the note a new automatic name, which waits
        // for the move so that it still finds its source.
        if let Some(note) = st.open_note.as_ref().filter(|n| n.saved_hash != before) {
            st.notes_ui.rename_pending.insert(note.rel.clone());
        }
    }
    if let Some(Confirm { action: ConfirmAction::MoveNote { rel, dest, at, chosen, .. }, .. }) = st.confirm.take() {
        finish_move(st, &rel, &dest, at, Some((chosen, copy_images)));
    }
}

fn move_message(rel: &str, dest: &str) -> String {
    let folder = if dest.is_empty() { "the top level" } else { dest };
    let mut message = format!("Moving “{rel}” to {folder} may break relative links to images and other files.");
    if links::assets_rel(rel).is_some() {
        message.push_str("\n\nCopy linked images from this notes database to a folder beside the note and keep the originals. Moving anyway takes the note’s own image folder with it.");
    }
    message
}

/// Move the note or folder at `rel` into the folder `dir` ("" = the top
/// level), to the place `at` among its items if given, which is kept
/// (`notes::order`). Within its own folder only its place changes. `agreed`:
/// what the person was asked about, and whether to copy the note's images.
fn finish_move(st: &mut AppState, rel: &str, dir: &str, at: Option<At<String>>, agreed: Option<(Chosen, bool)>) {
    let rel = if parent_rel(rel) == dir {
        if !st.notes.entries.iter().any(|e| e.rel == rel) {
            return;
        }
        rel.to_owned()
    } else {
        match manage::move_with(st, rel, dir, agreed) {
            Ok(new_rel) => new_rel,
            Err(OpError::Failed(e)) => {
                st.toast_err(format!("Could not move “{}”: {e}", display_name(rel)));
                return;
            }
            Err(OpError::Unsaved) => return,
        }
    };
    let Some(at) = at else {
        reveal_folder(&mut st.notes_ui, dir);
        st.notes_ui.scroll_to = Some(rel);
        return;
    };
    st.notes.forget_gone_orders();
    st.notes.place(&rel, at.as_deref());
    if !dir.is_empty() {
        reveal_folder(&mut st.notes_ui, dir);
    }
    st.notes_ui.scroll_to = Some(rel);
}

fn ask_delete(st: &mut AppState, rel: String) {
    let name = display_name(&rel).to_string();
    let (title, message) = if let Some(e) = st.notes.entries.iter().find(|e| e.is_dir && e.rel == rel) {
        (
            if e.is_notebook() { "Delete notebook?" } else { "Delete folder?" },
            format!("\u{201c}{name}\u{201d} and everything in it will be moved to the trash. You can restore it."),
        )
    } else {
        ("Delete note?", format!("\u{201c}{name}\u{201d} will be moved to the trash. You can restore it."))
    };
    st.confirm = Some(Confirm {
        title: title.into(),
        message,
        confirm_label: "Move to trash".into(),
        action: ConfirmAction::TrashNote(rel),
    });
}

fn restore(st: &mut AppState, trash_name: &str) {
    st.notes_ui.trash = None;
    links_before(st);
    match st.notes.restore(trash_name) {
        Ok(rel) => {
            st.notes_ui.show_trash = false;
            let trashed = format!("{}/{trash_name}", super::store::TRASH_DIR);
            relocate_auto_names(st, &trashed, Some(&rel));
            links_after(st, &[(trashed, rel.clone())], std::slice::from_ref(&rel));
            st.toast_ok(format!("Restored \u{201c}{}\u{201d}", display_name(&rel)));
            if is_dir(&st.notes.entries, &rel) {
                reveal_folder(&mut st.notes_ui, &rel);
                st.notes_ui.scroll_to = Some(rel);
            } else {
                open_note(st, &rel);
            }
        }
        Err(e) => st.toast_err(format!("Could not restore: {e}")),
    }
}

fn create_task_from_note(st: &mut AppState, rel: &str) {
    let title = format::stem(rel).to_string();
    let inbox = st.store.inbox_id();
    let id = st.store.add_task(inbox, &title);
    if let Some(t) = st.store.task_mut(id) {
        t.note = Some(rel.to_string());
    }
    st.toast_ok(format!("Task \u{201c}{title}\u{201d} added to the Inbox"));
}

/// Follow a link activated in the editor.
fn handle_link(ui: &egui::Ui, st: &mut AppState, raw: &str) {
    if let Some(url) = external_url(raw) {
        ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        return;
    }
    if let Some(scheme) = other_url_scheme(raw) {
        st.toast_err(format!("\u{201c}{scheme}://\u{201d} links aren't opened from notes; only web and e-mail links are"));
        return;
    }
    let target = parse_link(raw);
    let cur_rel = st.open_note.as_ref().map(|n| n.rel.clone()).unwrap_or_default();

    if target.path.is_empty() {
        // Same-note anchor: `#heading`.
        if let Some(anchor) = target.anchor.as_deref() {
            jump_to_anchor(st, anchor);
        }
        return;
    }

    if let Some(rel) = resolve_link_note(st, &target, &cur_rel) {
        if is_within(&rel, ".archive") {
            st.toast(format!("“{}” is archived. Restore it in Settings → Archive to follow this link.", link_stem(&target.path)));
        } else if is_within(&rel, super::store::TRASH_DIR) {
            // Not a missing note: don't create a blank one in its place.
            st.toast(format!("\u{201c}{}\u{201d} is in the trash. Restore it to follow this link.", link_stem(&target.path)));
        } else if open_note(st, &rel) {
            if let Some(anchor) = target.anchor.as_deref() {
                jump_to_anchor(st, anchor);
            }
        }
        return;
    }

    if let Some(dir) = resolve_folder_link(&target, &st.notes.entries, &cur_rel) {
        // A link to a notebook or folder: show it in the sidebar.
        reveal_folder(&mut st.notes_ui, &dir);
        st.notes_ui.scroll_to = Some(dir);
        return;
    }

    if is_file_link(&target.path) {
        // An attachment next to the notes: open it with the default app.
        match attachment(&st.notes, parent_rel(&cur_rel), raw) {
            Some(p) => spawn_helper(st, open_command(&p), "the file"),
            None => st.toast_err(format!("Couldn't find \u{201c}{}\u{201d}", target.path)),
        }
        return;
    }

    // A link to a note that doesn't exist yet creates it (wiki-style): in the
    // linked folder if it exists, else in the current note's notebook.
    let (folder, name) = new_note_target(&target, &st.notes.entries, &cur_rel);
    let Some(name) = name else {
        st.toast_err(format!("Can't open the link \u{201c}{}\u{201d}", raw.trim()));
        return;
    };
    let ext = new_link_ext(st, &target);
    if let Some(rel) = new_file(st, folder.as_deref(), NewName::Fixed(&name), &ext, "", Caret::Start) {
        st.toast_ok(format!("Created \u{201c}{}\u{201d}", display_name(&rel)));
    }
}

/// The file a link points at inside the notes folder: relative to `folder`
/// (the linking note's), then from the root. Never a web address, and never
/// a path that leaves the notes folder or goes through a symbolic link.
fn attachment(notes: &super::store::NoteStore, folder: &str, raw: &str) -> Option<std::path::PathBuf> {
    if external_url(raw).is_some() || other_url_scheme(raw).is_some() {
        return None;
    }
    let target = parse_link(raw);
    if target.path.is_empty() {
        return None;
    }
    let candidates = [if target.root { None } else { join_rel(folder, &target.path) }, join_rel("", &target.path)];
    candidates.iter().flatten().find_map(|rel| notes.abs(rel).ok().filter(|p| p.is_file()))
}

/// The extension of a document made for a link to a missing one: the link's
/// own when it names one (exactly as written, so following the link again
/// finds it), else that of the default note format.
fn new_link_ext(st: &AppState, target: &LinkTarget) -> String {
    match format::ext_of(&target.path) {
        Some(ext) => ext.to_owned(),
        None => st.settings.note_kind().note_format().ext().to_owned(),
    }
}

fn jump_to_anchor(st: &mut AppState, anchor: &str) {
    let Some(note) = st.open_note.as_ref() else { return };
    let items = editing_format(st, note).outline(&note.text);
    match find_heading(&items, anchor) {
        Some(idx) => editor::jump_to(&mut st.editor, idx),
        None => st.toast(format!("No heading \u{201c}{anchor}\u{201d} in this note")),
    }
}

// ---------------------------------------------------------------------------
// External helpers (file manager / default app)
// ---------------------------------------------------------------------------

pub(super) fn spawn_helper(st: &mut AppState, mut cmd: Command, what: &str) {
    match cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        Ok(child) => st.notes_ui.children.push((child, what.to_owned())),
        Err(e) => st.toast_err(format!("Could not open {what}: {e}")),
    }
}

/// Show `path` selected in the platform's file manager.
#[cfg(target_os = "macos")]
fn reveal_command(path: &Path) -> Command {
    let mut c = Command::new("open");
    c.arg("-R").arg(path);
    c
}

#[cfg(windows)]
fn reveal_command(path: &Path) -> Command {
    let mut c = Command::new("explorer");
    c.arg("/select,").arg(path);
    c
}

#[cfg(not(any(target_os = "macos", windows)))]
fn reveal_command(path: &Path) -> Command {
    // xdg-open can't select a file: open the folder containing it.
    let mut c = Command::new("xdg-open");
    c.arg(path.parent().unwrap_or(path));
    c
}

/// Open `path` (file or folder) with the default application.
#[cfg(target_os = "macos")]
pub(super) fn open_command(path: &Path) -> Command {
    let mut c = Command::new("open");
    c.arg(path);
    c
}

#[cfg(windows)]
pub(super) fn open_command(path: &Path) -> Command {
    let mut c = Command::new("explorer");
    c.arg(path);
    c
}

#[cfg(not(any(target_os = "macos", windows)))]
pub(super) fn open_command(path: &Path) -> Command {
    let mut c = Command::new("xdg-open");
    c.arg(path);
    c
}

// ---------------------------------------------------------------------------
// Drawing helpers
// ---------------------------------------------------------------------------

/// Give a single-line text field keyboard focus, selecting all of it or
/// placing the cursor at the end.
fn focus_text_edit(ctx: &egui::Context, id: egui::Id, text: &str, select_all: bool) {
    let n = text.chars().count();
    let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
    let range = if select_all {
        CCursorRange::two(CCursor::new(0), CCursor::new(n))
    } else {
        CCursorRange::one(CCursor::new(n))
    };
    state.cursor.set_char_range(Some(range));
    state.store(ctx, id);
    ctx.memory_mut(|m| m.request_focus(id));
}

/// Paint `text` left-aligned and vertically centred on `pos`, elided with
/// "…" to fit `max_w`.
fn paint_truncated(painter: &egui::Painter, pos: Pos2, text: &str, font: FontId, color: Color32, max_w: f32) {
    if max_w < 8.0 || text.is_empty() {
        return;
    }
    let mut job = LayoutJob::single_section(text.to_owned(), TextFormat::simple(font, color));
    job.wrap = TextWrapping::truncate_at_width(max_w);
    let galley = painter.layout_job(job);
    let y = pos.y - galley.size().y / 2.0;
    painter.galley(egui::pos2(pos.x, y), galley, color);
}

// ---------------------------------------------------------------------------
// Pure helpers (unit-tested)
// ---------------------------------------------------------------------------

/// Is `path` strictly inside folder `dir`? (`"a/b"` is within `"a"`, `"ab"` is not.)
pub fn is_within(path: &str, dir: &str) -> bool {
    !dir.is_empty() && path.len() > dir.len() && path.starts_with(dir) && path.as_bytes()[dir.len()] == b'/'
}

/// Ancestor folders of `rel`, outermost first: `"a/b/c.md"` → `"a"`, `"a/b"`.
pub fn ancestors(rel: &str) -> impl Iterator<Item = &str> + '_ {
    rel.match_indices('/').map(move |(i, _)| &rel[..i])
}

/// Number of `/` separators (0 for top-level items).
fn depth_of(rel: &str) -> usize {
    rel.matches('/').count()
}

fn last_component(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

/// How a rel path is named to the user: a Markdown note without its
/// extension, any other document with it, a folder by its name.
pub fn display_name(rel: &str) -> &str {
    format::label(rel)
}

/// The nearest notebook of the folder `dir` (itself, when it is one), else
/// the folder: what a note in it belongs to. "" is the top level.
fn home_folder<'a>(entries: &[NoteEntry], dir: &'a str) -> &'a str {
    match entries.iter().find(|e| e.is_dir && e.rel == dir) {
        Some(e) if e.notebook_len > 0 => &dir[..e.notebook_len],
        _ => dir,
    }
}

/// Path of `path` after `old` was renamed/moved to `new`, if affected.
pub fn rewrite_rel(old: &str, new: &str, path: &str) -> Option<String> {
    if path == old {
        Some(new.to_string())
    } else if is_within(path, old) {
        Some(format!("{new}{}", &path[old.len()..]))
    } else {
        None
    }
}

/// Can `rel` be moved into folder `dest` ("" = top level)? Rejects no-op
/// moves, moving a folder into itself, unknown destinations, and moves that
/// would nest items deeper than the store allows.
pub fn can_move(entries: &[NoteEntry], rel: &str, dest: &str) -> bool {
    if rel.is_empty() || dest == rel || parent_rel(rel) == dest || is_within(dest, rel) {
        return false;
    }
    if !entries.iter().any(|e| e.rel == rel) {
        return false;
    }
    if !dest.is_empty() && !is_dir(entries, dest) {
        return false;
    }
    let base = depth_of(rel);
    let height = entries
        .iter()
        .filter(|e| is_within(&e.rel, rel))
        .map(|e| depth_of(&e.rel).saturating_sub(base))
        .max()
        .unwrap_or(0);
    let new_depth = if dest.is_empty() { 0 } else { depth_of(dest) + 1 };
    new_depth + height < MAX_DEPTH
}

/// The last part of a path: an item's name in its folder (`Intro.md`).
fn name_in_folder(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

/// What dropping a dragged note or folder does.
#[derive(Clone, Debug, PartialEq)]
enum NoteDrop {
    /// Move it into this folder ("" = the top level), as Move to does.
    Into(String),
    /// Put it in this folder at this place among its items.
    Place(String, At<String>),
}

/// The drop of the item at `src` onto row `e` (of `rect`) with the pointer
/// at height `y`, if it can go there. A row's top half puts it before,
/// the bottom half after; a folder's middle half puts it inside, and the
/// bottom of an open folder at the start of its items. `filtering`: only
/// into a folder, or a note's folder, as hidden items lie between.
/// Pinned notes stay above the other items: a drop on the wrong side of
/// that line only moves an item into the folder.
#[allow(clippy::too_many_arguments)]
fn note_drop(
    entries: &[NoteEntry], marks: &NoteMarks, src: &str, e: &NoteEntry, rect: Rect, y: f32, expanded: bool, filtering: bool,
) -> Option<NoteDrop> {
    use crate::reorder::Spot;
    if src == e.rel {
        return None;
    }
    let into = |dest: &str| can_move(entries, src, dest).then(|| NoteDrop::Into(dest.to_owned()));
    if filtering {
        return into(if e.is_dir { e.rel.as_str() } else { parent_rel(&e.rel) });
    }
    let name = name_in_folder(&e.rel).to_owned();
    let (dir, at) = match crate::reorder::spot_at(rect, y, e.is_dir) {
        Spot::Into => return into(&e.rel),
        Spot::Before => (parent_rel(&e.rel), At::Before(name)),
        Spot::After if e.is_dir && expanded && entries.iter().any(|x| parent_rel(&x.rel) == e.rel) => (e.rel.as_str(), At::Start),
        Spot::After => (parent_rel(&e.rel), At::After(name)),
    };
    let (pinned, by_pinned) = (marks.is_pinned(src), marks.is_pinned(&e.rel));
    let mut inside = entries.iter().filter(|x| parent_rel(&x.rel) == dir);
    let will_show = match at {
        At::Before(_) => pinned == by_pinned || pinned && inside.find(|x| !marks.is_pinned(&x.rel)).is_some_and(|x| x.rel == e.rel),
        At::After(_) => pinned == by_pinned || by_pinned && inside.rfind(|x| marks.is_pinned(&x.rel)).is_some_and(|x| x.rel == e.rel),
        _ => pinned || !inside.any(|x| marks.is_pinned(&x.rel)),
    };
    if !will_show {
        return into(dir);
    }
    // Within its own folder only its place changes; anywhere else it
    // must be able to move there.
    let ok = if parent_rel(src) == dir { entries.iter().any(|x| x.rel == src) } else { can_move(entries, src, dir) };
    ok.then(|| NoteDrop::Place(dir.to_owned(), at))
}

/// Entry indices of visible tree rows: everything not inside a collapsed
/// folder, or, when filtering, exactly the entries in `filter`.
fn visible_rows(entries: &[NoteEntry], expanded: &HashSet<String>, filter: Option<&[bool]>, out: &mut Vec<usize>) {
    out.clear();
    if let Some(mask) = filter {
        out.extend(mask.iter().enumerate().filter(|(_, m)| **m).map(|(i, _)| i));
        return;
    }
    let mut collapsed: Option<&str> = None;
    for (i, e) in entries.iter().enumerate() {
        if let Some(c) = collapsed {
            if is_within(&e.rel, c) {
                continue;
            }
            collapsed = None;
        }
        out.push(i);
        if e.is_dir && !expanded.contains(&e.rel) {
            collapsed = Some(&e.rel);
        }
    }
}

/// Filter: notes whose name contains `needle_lower`, plus their ancestor
/// folders (so the matches stay in context).
pub fn filter_mask(entries: &[NoteEntry], needle_lower: &str) -> Vec<bool> {
    let needle_lower = super::store::display_name(needle_lower);
    let mut mask = vec![false; entries.len()];
    let mut keep: HashSet<&str> = HashSet::new();
    for (i, e) in entries.iter().enumerate() {
        // The extension counts too: ".txt" shows every text file.
        if !e.is_dir && contains_ci(&e.label(), &needle_lower) {
            mask[i] = true;
            keep.extend(ancestors(&e.rel));
        }
    }
    if !keep.is_empty() {
        for (i, e) in entries.iter().enumerate() {
            if e.is_dir && keep.contains(e.rel.as_str()) {
                mask[i] = true;
            }
        }
    }
    mask
}

/// Indices of the `n` most recently modified notes, newest first.
fn recent_notes(entries: &[NoteEntry], n: usize) -> Vec<usize> {
    // Keep only the visible rows. Equal timestamps retain the notebook tree order.
    let mut recent: Vec<usize> = Vec::with_capacity(n.min(entries.len()));
    for (i, entry) in entries.iter().enumerate() {
        if entry.is_dir || entry.modified.is_none() { continue; }
        if recent.len() == n && recent.last().is_some_and(|&j| entries[j].modified >= entry.modified) {
            continue;
        }
        let slot = recent.partition_point(|&j| entries[j].modified >= entry.modified);
        if slot < n {
            if recent.len() == n { recent.pop(); }
            recent.insert(slot, i);
        }
    }
    recent
}

/// "just now", "5 min ago", "3 h ago", "yesterday", "4 days ago", or `None`
/// for anything 30 days or older.
fn ago(secs: u64) -> Option<String> {
    const MIN: u64 = 60;
    const HOUR: u64 = 60 * MIN;
    const DAY: u64 = 24 * HOUR;
    Some(match secs {
        s if s < MIN => "just now".to_string(),
        s if s < HOUR => format!("{} min ago", s / MIN),
        s if s < DAY => format!("{} h ago", s / HOUR),
        s if s < 2 * DAY => "yesterday".to_string(),
        s if s < 30 * DAY => format!("{} days ago", s / DAY),
        _ => return None,
    })
}

/// Relative modification time ("Edited 3 h ago"); older dates as "Nov 3, 2026".
pub fn relative_time(t: SystemTime, now: SystemTime) -> String {
    let secs = now.duration_since(t).map(|d| d.as_secs()).unwrap_or(0);
    ago(secs).unwrap_or_else(|| chrono::DateTime::<chrono::Local>::from(t).format("%b %-d, %Y").to_string())
}

fn ago_naive(t: NaiveDateTime, now: NaiveDateTime) -> String {
    let secs = (now - t).num_seconds().max(0) as u64;
    ago(secs).unwrap_or_else(|| t.format("%b %-d, %Y").to_string())
}

/// Called after saving changed text, and on Save while an earlier filename
/// update failed. Only notes explicitly created with an automatic name
/// participate. The remembered base also distinguishes a collision suffix
/// from a number that was part of the first line.
pub(crate) fn follow_first_line(st: &mut AppState) {
    let Some(note) = st.open_note.as_ref() else { return };
    let key = super::path_key(&note.rel).into_owned();
    if !note.format().names_from_first_line() {
        st.notes_ui.rename_pending.remove(&note.rel);
        return;
    }
    let format = editing_format(st, note);
    let Some(record) = st.store.auto_note_names.get_mut(&key) else {
        st.notes_ui.rename_pending.remove(&note.rel);
        return;
    };
    // Magnetite just saved this content: it identifies the note from now on.
    if record.hash != Some(note.saved_hash) {
        record.hash = Some(note.saved_hash);
        st.store.dirty = true;
    }
    let previous = record.base.clone();
    // An in-progress explicit rename takes precedence over idle autosave.
    // The automatic name is applied on a later Save if the draft is dropped.
    if st.notes_ui.title_for.as_ref() == Some(&note.rel) && st.notes_ui.title_buf != note.title() {
        st.notes_ui.rename_pending.insert(note.rel.clone());
        return;
    }
    let Some(name) = name_for(format, &note.text).filter(|name| !super::same_spelling(&previous, name)) else {
        st.notes_ui.rename_pending.remove(&note.rel);
        return;
    };
    let old = note.rel.clone();
    let hash = note.saved_hash;
    links_before(st);
    // A name that another note's old links still point to stays reserved for
    // that note; the note itself can take back a name it had before.
    let aliases = &st.store.note_aliases;
    // Old names match the way links do (caselessly), so "draft" can't take
    // the links of a note that was "Draft".
    let reserved = |target: &str| {
        aliases
            .keys()
            .filter(|key| eq_ci(key, target))
            .filter_map(|key| alias_chain_end(aliases, key))
            .any(|owner| super::path_key(owner) != super::path_key(&old))
    };
    match st.notes.rename_from_line(&old, &name, reserved) {
        Ok(new_rel) => {
            st.notes_ui.rename_pending.remove(&old);
            // The note lives at this name again: links to it need no alias.
            st.store.note_aliases.remove(super::path_key(&new_rel).as_ref());
            path_changed(st, &old, &new_rel);
            // The move may have rewritten the note's image links (and its saved hash).
            let hash = st.open_note.as_ref().filter(|n| n.rel == new_rel).map_or(hash, |n| n.saved_hash);
            st.store.auto_note_names.insert(super::path_key(&new_rel).into_owned(), crate::model::AutoName::new(name, Some(hash)));
            // Links that name the old file keep opening the note, even in
            // files the link update can't reach.
            st.store.note_aliases.insert(super::path_key(&old).into_owned(), new_rel.clone());
            st.store.dirty = true;
            links_after(st, &[(old, new_rel)], &[]);
        }
        Err(e) => {
            // Retried on the next Save, even without another edit.
            st.notes_ui.rename_pending.insert(old);
            st.toast_err(format!("Note saved. Could not update its filename: {e}. Save again to retry."));
        }
    }
}

/// A note's versions changed on disk (for example, they were deleted).
pub(crate) fn history_changed(st: &mut AppState) {
    history::reload(st);
}

/// The open note was just written: its automatic-name record now identifies
/// this content, whatever happens to the file next (move, trash, rename).
pub(crate) fn note_saved(st: &mut AppState) {
    let Some(note) = st.open_note.as_ref() else { return };
    st.notes_ui.links.update(&note.rel, &note.text, note.disk_mtime);
    if let Some(record) = st.store.auto_note_names.get_mut(super::path_key(&note.rel).as_ref()) {
        if record.hash != Some(note.saved_hash) {
            record.hash = Some(note.saved_hash);
            st.store.dirty = true;
        }
    }
}

/// An earlier filename update of the open note failed and should be retried.
pub(crate) fn rename_pending(st: &AppState) -> bool {
    st.open_note.as_ref().is_some_and(|n| st.notes_ui.rename_pending.contains(&n.rel))
}

/// Check the open note's automatic-name record against the note just read
/// from disk. A record made for other content belongs to a different file
/// that once had this path (e.g. moved away by a sync tool), so it is dropped
/// rather than letting a first-line edit rename an unrelated note.
pub(crate) fn check_auto_name(st: &mut AppState) {
    let Some(note) = st.open_note.as_ref() else { return };
    let key = super::path_key(&note.rel);
    let Some(record) = st.store.auto_note_names.get_mut(key.as_ref()) else { return };
    match record.hash {
        Some(hash) if hash == note.saved_hash => return,
        Some(_) => {
            st.store.auto_note_names.remove(key.as_ref());
        }
        // A record from an earlier build: adopt the note as it is now.
        None => record.hash = Some(note.saved_hash),
    }
    st.store.dirty = true;
}

/// Where the alias for `rel` finally points, following later renames.
fn alias_chain_end<'a>(aliases: &'a std::collections::BTreeMap<String, String>, rel: &str) -> Option<&'a String> {
    let mut target = aliases.get(super::path_key(rel).as_ref())?;
    for _ in 0..16 {
        match aliases.get(super::path_key(target).as_ref()) {
            Some(next) if next != target => target = next,
            _ => break,
        }
    }
    Some(target)
}

/// The note a link opens: live notes and old names of renamed notes, exact
/// paths before names. A note in the trash is returned with its trash path.
/// (The same rules as the link index, from the notes as they are now.)
fn resolve_link_note(st: &AppState, t: &LinkTarget, cur_rel: &str) -> Option<String> {
    Names::new(&st.notes.entries, &st.store.note_aliases).resolve(t, cur_rel)
}

/// The file name a note gets from its first line: that line's text without
/// Markdown markup, shortened at a word boundary. `None` when the first line
/// has no usable text (the note then keeps its name).
pub fn name_from_text(text: &str) -> Option<String> {
    use crate::notes::markdown::{heading_title, paragraph_style, Block};
    let mut lines = text.lines();
    if text.starts_with("---\n") || text.starts_with("---\r\n") {
        lines.next(); // YAML front matter
        lines.by_ref().find(|l| l.trim_end() == "---")?;
    }
    // An image is not a title: the first line with words is.
    let line = lines.map(str::trim).find(|l| !l.is_empty() && !crate::notes::markdown::only_images(l))?;
    if crate::notes::markdown::is_fence_line(line) {
        return None;
    }
    let b = paragraph_style(line);
    let body = line.get(b.indent + b.prefix..).unwrap_or("");
    let body = match b.kind {
        Block::Heading(_) => heading_title(body)?,
        Block::Rule | Block::Table => return None,
        _ => body,
    };
    let plain: String = super::markdown::visible_inline(body).chars().filter(|c| !matches!(c, '?' | '*' | '"' | '<' | '>' | '|')).collect();
    let plain = plain.replace(": ", " - ");
    let plain = plain.trim().trim_end_matches(['.', ',', ';', ':', '!']).trim_end();
    sanitize_component(shorten(plain, AUTO_NAME_CHARS))
}

/// The file name a document gets from its first line: Markdown without its
/// markup, other text exactly as written (less what file names can't hold).
pub fn name_for(format: Format, text: &str) -> Option<String> {
    if format == Format::Markdown {
        return name_from_text(text);
    }
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let plain: String = line.chars().filter(|c| !matches!(c, '?' | '*' | '"' | '<' | '>' | '|')).collect();
    let plain = plain.replace(": ", " - ");
    let plain = plain.trim().trim_end_matches(['.', ',', ';', ':', '!']).trim_end();
    sanitize_component(shorten(plain, AUTO_NAME_CHARS))
}

/// Markdown as plain text: headings without their marks, inline markup
/// removed, list marks kept as written, hard line breaks trimmed.
pub fn plain_text(markdown: &str) -> String {
    use crate::notes::markdown::{classify, heading_title, visible_inline, Block};
    let mut out = String::with_capacity(markdown.len());
    for line in markdown.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        let newline = &line[body.len()..];
        let b = classify(body);
        let plain = match b.kind {
            Block::Heading(_) => heading_title(&body[b.indent + b.prefix..]).unwrap_or("").to_owned(),
            Block::Item(..) => format!("{}{}", &body[..b.indent + b.prefix], visible_inline(&body[b.indent + b.prefix..])),
            _ => visible_inline(body),
        };
        out.push_str(plain.trim_end());
        out.push_str(newline);
    }
    out
}

/// `s` cut to at most `max` characters, preferably at a word boundary.
fn shorten(s: &str, max: usize) -> &str {
    let Some((cut, _)) = s.char_indices().nth(max) else { return s };
    let head = &s[..cut];
    match head.rfind(char::is_whitespace) {
        Some(i) if i >= cut / 2 => head[..i].trim_end(),
        _ => head,
    }
}

/// If the first line of `text` is `# {old_title}`, return the text with that
/// heading changed to `# {new_title}` (everything else untouched).
pub fn sync_heading(text: &str, old_title: &str, new_title: &str) -> Option<String> {
    if old_title == new_title {
        return None;
    }
    let first_end = text.find('\n').unwrap_or(text.len());
    let line = text[..first_end].trim_end_matches('\r');
    let heading = line.strip_prefix("# ")?;
    if heading.trim() != old_title.trim() {
        return None;
    }
    Some(format!("# {new_title}{}", &text[line.len()..]))
}

/// "Friday, November 20, 2026"
pub fn long_date(d: NaiveDate) -> String {
    d.format("%A, %B %-d, %Y").to_string()
}

/// First day of `d`'s week.
fn week_start(d: NaiveDate, monday: bool) -> NaiveDate {
    let back = if monday { d.weekday().num_days_from_monday() } else { d.weekday().num_days_from_sunday() };
    d.checked_sub_days(chrono::Days::new(back.into())).unwrap_or(d)
}

fn one_line(s: &str) -> String {
    s.split(['\n', '\r']).map(str::trim).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ")
}

pub fn lecture_template(title: &str, notebook: &str, date: &str) -> String {
    format!(
        "# {title}\n\n**Course:** {notebook}  \n**Date:** {date}  \n**Topics:** \n\n## Key ideas\n\n- \n\n## Notes\n\n\n\
         ## Questions\n\n- [ ] \n\n## Summary\n\n"
    )
}

pub fn meeting_template(title: &str, date: &str) -> String {
    format!(
        "# {title}\n\n**Date:** {date}  \n**Attendees:** \n\n## Agenda\n\n- \n\n## Notes\n\n\n## Decisions\n\n- \n\n\
         ## Action items\n\n- [ ] \n"
    )
}

pub fn weekly_review_template(title: &str, week_of: &str) -> String {
    format!(
        "# {title}\n\n**Week of:** {week_of}\n\n## Wins\n\n- \n\n## Challenges\n\n- \n\n## Lessons learned\n\n- \n\n\
         ## Next week\n\n- [ ] \n"
    )
}

/// Today's daily note: heading, open tasks due today / overdue (unless
/// `tasks` is `None`), notes. `tasks` are (title, overdue).
pub fn daily_note(date: NaiveDate, tasks: Option<&[(String, bool)]>) -> String {
    let mut s = format!("# {}\n\n", long_date(date));
    if let Some(tasks) = tasks {
        s.push_str("## Tasks due today\n\n");
        if tasks.is_empty() {
            s.push_str("_Nothing due today._\n");
        }
        for (title, overdue) in tasks {
            s.push_str("- [ ] ");
            s.push_str(&one_line(title));
            if *overdue {
                s.push_str(" _(overdue)_");
            }
            s.push('\n');
        }
        s.push('\n');
    }
    s.push_str("## Notes\n\n");
    s
}

/// File name (title) for a new note from a template.
pub fn template_title(t: Template, today: NaiveDate) -> String {
    match t {
        Template::Lecture => format!("{} Lecture", today.format("%Y-%m-%d")),
        Template::Meeting => format!("{} Meeting", today.format("%Y-%m-%d")),
        Template::WeeklyReview => {
            let w = today.iso_week();
            format!("{}-W{:02} Weekly review", w.year(), w.week())
        }
        Template::Blank => UNTITLED.to_string(),
    }
}

pub fn template_content(t: Template, title: &str, notebook: &str, today: NaiveDate, week_starts_monday: bool) -> String {
    match t {
        Template::Lecture => lecture_template(title, notebook, &long_date(today)),
        Template::Meeting => meeting_template(title, &long_date(today)),
        Template::WeeklyReview => weekly_review_template(title, &long_date(week_start(today, week_starts_monday))),
        Template::Blank => String::new(),
    }
}

/// Unicode-aware, allocation-free case-insensitive equality.
use super::link_name_eq as eq_ci;

/// A note link resolved without old names, from `entries` alone.
#[cfg(test)]
pub fn resolve_note_link(t: &LinkTarget, entries: &[NoteEntry], cur_rel: &str) -> Option<String> {
    Names::new(entries, &Default::default()).resolve(t, cur_rel)
}

/// A link that names a folder (`[[CS 101]]`, `Lectures/`): relative to the
/// current note's folder, then from the notes root; exact, then
/// case-insensitive.
pub fn resolve_folder_link(t: &LinkTarget, entries: &[NoteEntry], cur_rel: &str) -> Option<String> {
    let path = t.path.trim_end_matches('/');
    if path.is_empty() {
        return None;
    }
    let cands = [if t.root { None } else { join_rel(parent_rel(cur_rel), path) }, join_rel("", path)];
    let dirs = || entries.iter().filter(|e| e.is_dir);
    for c in cands.iter().flatten() {
        if let Some(e) = dirs().find(|e| e.rel == *c) {
            return Some(e.rel.clone());
        }
    }
    // Caseless, the first by name (as `Names::folder` finds it), never the
    // first in the sidebar, which the user can reorder.
    cands.iter().flatten().find_map(|c| dirs().filter(|e| eq_ci(&e.rel, c)).min_by(|a, b| name_order(&a.rel, &b.rel)).map(|e| e.rel.clone()))
}

/// Where a note created from a link to a missing note goes, and its name:
/// the folder part of the link when that folder exists (relative to the
/// current note, then from the root), otherwise the current note's notebook,
/// or its own folder outside notebooks (`None` = where new notes go). The name is `None` when the link has none.
pub fn new_note_target(t: &LinkTarget, entries: &[NoteEntry], cur_rel: &str) -> (Option<String>, Option<String>) {
    let name = link_stem(&t.path);
    let name = (!name.is_empty()).then(|| name.to_string());
    let dir_part = parent_rel(t.path.trim_end_matches('/'));
    if !dir_part.is_empty() {
        let dir_link = LinkTarget { path: dir_part.to_string(), anchor: None, root: t.root };
        if let Some(d) = resolve_folder_link(&dir_link, entries, cur_rel) {
            return (Some(d), name);
        }
    }
    let home = home_folder(entries, parent_rel(cur_rel));
    let folder = (!cur_rel.is_empty() && (home.is_empty() || is_dir(entries, home))).then(|| home.to_owned());
    (folder, name)
}

/// Char index of the heading an anchor refers to.
fn find_heading(items: &[(u8, String, usize)], anchor: &str) -> Option<usize> {
    items.iter().find(|(_, title, _)| heading_matches(title, anchor)).map(|h| h.2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outline_headings_and_fences() {
        let text = "# Title\nintro\n## Part é\n```\n# not a heading\n```\n### Deep ###\n#nospace\n####### seven\n    # indented code\n## \n";
        let o = editor::outline(text);
        let titles: Vec<&str> = o.iter().map(|h| h.1.as_str()).collect();
        assert_eq!(titles, ["Title", "Part é", "Deep"]);
        assert_eq!(o[0].0, 1);
        assert_eq!(o[1].0, 2);
        assert_eq!(o[2].0, 3);
        // Char (not byte) indices of the heading lines.
        let chars: Vec<char> = text.chars().collect();
        for (_, t, i) in &o {
            let line: String = chars[*i..].iter().take_while(|c| **c != '\n').collect();
            assert!(line.contains(t.as_str()), "{line:?} vs {t:?}");
        }
    }

    #[test]
    fn outline_tilde_fence_and_unclosed() {
        assert!(editor::outline("~~~\n# a\n~~~~\n# b").iter().map(|h| h.1.as_str()).eq(["b"]));
        // A shorter closing fence doesn't close it.
        assert!(editor::outline("````\n```\n# x\n").is_empty());
        // Mismatched char doesn't close.
        assert!(editor::outline("```\n~~~\n# y\n").is_empty());
        assert!(editor::outline("").is_empty());
    }

    fn dir(rel: &str) -> NoteEntry {
        NoteEntry::test(rel, true)
    }

    fn note(rel: &str) -> NoteEntry {
        NoteEntry::test(rel, false)
    }

    /// Display order as produced by `NoteStore::scan`.
    fn tree() -> Vec<NoteEntry> {
        vec![
            dir("CS 101"),
            dir("CS 101/Lectures"),
            note("CS 101/Lectures/Intro.md"),
            note("CS 101/Lectures/Recursion.md"),
            note("CS 101/Syllabus.md"),
            dir("CS 1010"),
            note("CS 1010/Intro.md"),
            dir("Math"),
            note("Math/Limits.md"),
            note("Inbox.md"),
        ]
    }

    #[test]
    fn within_and_ancestors() {
        assert!(is_within("a/b", "a"));
        assert!(is_within("a/b/c.md", "a/b"));
        assert!(!is_within("ab", "a"));
        assert!(!is_within("a", "a"));
        assert!(!is_within("CS 1010/x.md", "CS 101"));
        assert!(!is_within("a", ""));
        assert_eq!(ancestors("a/b/c.md").collect::<Vec<_>>(), ["a", "a/b"]);
        assert_eq!(ancestors("top.md").count(), 0);
        assert_eq!(ancestors("ä/ö/ü.md").collect::<Vec<_>>(), ["ä", "ä/ö"]);
    }

    #[test]
    fn names() {
        assert_eq!(display_name("CS 101/Lectures/Intro.md"), "Intro");
        assert_eq!(display_name("CS 101/Lectures"), "Lectures");
        assert_eq!(display_name("Notes.MD"), "Notes");
        assert_eq!(display_name(".md"), ".md");
        assert_eq!(display_name("Café ☕.md"), "Café ☕");
        assert_eq!(home_folder(&tree(), "CS 101/Lectures"), "CS 101");
        assert_eq!(home_folder(&tree(), "Math"), "Math");
        assert_eq!(home_folder(&tree(), ""), "");
        assert_eq!(depth_of("a/b/c"), 2);
    }

    #[test]
    fn rewrite_paths() {
        assert_eq!(rewrite_rel("CS 101", "CS 102", "CS 101").as_deref(), Some("CS 102"));
        assert_eq!(rewrite_rel("CS 101", "CS 102", "CS 101/L/I.md").as_deref(), Some("CS 102/L/I.md"));
        assert_eq!(rewrite_rel("CS 101", "CS 102", "CS 1010/I.md"), None);
        assert_eq!(rewrite_rel("a/x.md", "b/x.md", "a/x.md").as_deref(), Some("b/x.md"));
        assert_eq!(rewrite_rel("a/x.md", "b/x.md", "a/y.md"), None);
        assert_eq!(rewrite_rel("Ä", "Ö", "Ä/ü.md").as_deref(), Some("Ö/ü.md"));
    }

    #[test]
    fn move_rules() {
        let t = tree();
        assert!(can_move(&t, "CS 101/Syllabus.md", "Math"));
        assert!(can_move(&t, "CS 101/Syllabus.md", ""));
        assert!(can_move(&t, "CS 101/Lectures", "Math"));
        assert!(can_move(&t, "CS 101/Lectures", ""));
        // No-ops and cycles.
        assert!(!can_move(&t, "CS 101/Syllabus.md", "CS 101"));
        assert!(!can_move(&t, "Inbox.md", ""));
        assert!(!can_move(&t, "CS 101", "CS 101"));
        assert!(!can_move(&t, "CS 101", "CS 101/Lectures"));
        assert!(!can_move(&t, "CS 101", ""));
        // Unknown source / destination, or a note as destination.
        assert!(!can_move(&t, "Nope.md", "Math"));
        assert!(!can_move(&t, "Inbox.md", "Nowhere"));
        assert!(!can_move(&t, "Inbox.md", "Math/Limits.md"));
        // Prefix collisions are not "inside".
        assert!(can_move(&t, "CS 101/Lectures", "CS 1010"));

        // Depth limit: items may live at most MAX_DEPTH - 1 levels deep.
        let mut deep = Vec::new();
        let mut path = String::new();
        for i in 0..MAX_DEPTH - 1 {
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(&format!("d{i}"));
            deep.push(dir(&path));
        }
        deep.push(dir("x"));
        deep.push(dir("x/y"));
        deep.push(note("x/y/n.md"));
        deep.push(note("x/n.md"));
        let deepest = path.clone(); // depth MAX_DEPTH - 2 folder
        let parent_of_deepest = parent_rel(&deepest).to_string();
        assert!(can_move(&deep, "x/n.md", &deepest)); // note ends at depth MAX_DEPTH - 1
        assert!(!can_move(&deep, "x/y", &deepest)); // its note would be too deep
        assert!(can_move(&deep, "x/y", &parent_of_deepest));
    }

    #[test]
    fn rows_respect_collapse() {
        let t = tree();
        let mut out = Vec::new();
        let none = HashSet::new();
        visible_rows(&t, &none, None, &mut out);
        let names: Vec<&str> = out.iter().map(|&i| t[i].rel.as_str()).collect();
        assert_eq!(names, ["CS 101", "CS 1010", "Math", "Inbox.md"]);

        let exp: HashSet<String> = ["CS 101".to_string()].into_iter().collect();
        visible_rows(&t, &exp, None, &mut out);
        let names: Vec<&str> = out.iter().map(|&i| t[i].rel.as_str()).collect();
        assert_eq!(names, ["CS 101", "CS 101/Lectures", "CS 101/Syllabus.md", "CS 1010", "Math", "Inbox.md"]);

        let exp: HashSet<String> = ["CS 101".to_string(), "CS 101/Lectures".to_string(), "Math".to_string()].into_iter().collect();
        visible_rows(&t, &exp, None, &mut out);
        assert_eq!(out.len(), 9); // everything except CS 1010/Intro.md

        // Expanded child inside a collapsed parent stays hidden.
        let exp: HashSet<String> = ["CS 101/Lectures".to_string()].into_iter().collect();
        visible_rows(&t, &exp, None, &mut out);
        assert_eq!(out.len(), 4);
    }

    #[test]
    fn filtering() {
        let t = tree();
        let m = filter_mask(&t, "intro");
        let shown: Vec<&str> = t.iter().zip(&m).filter(|(_, m)| **m).map(|(e, _)| e.rel.as_str()).collect();
        assert_eq!(shown, ["CS 101", "CS 101/Lectures", "CS 101/Lectures/Intro.md", "CS 1010", "CS 1010/Intro.md"]);
        // Folder names alone don't match.
        assert!(filter_mask(&t, "lectures").iter().all(|m| !m));
        let m = filter_mask(&t, "inbox");
        assert_eq!(m.iter().filter(|m| **m).count(), 1);
        let mut out = Vec::new();
        visible_rows(&t, &HashSet::new(), Some(&m), &mut out);
        assert_eq!(out, [9]);
        assert!(filter_mask(&[], "x").is_empty());
    }

    #[test]
    fn most_recent_notes_ignore_folders_and_respect_limit() {
        let mut t = tree();
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        t[2].modified = Some(base + Duration::from_secs(5));
        t[8].modified = Some(base + Duration::from_secs(10));
        t[9].modified = Some(base);
        t[0].modified = Some(base + Duration::from_secs(99)); // folders are ignored
        assert_eq!(recent_notes(&t, 12), [8, 2, 9]);
        assert_eq!(recent_notes(&t, 2), [8, 2]);
        t[9].modified = t[8].modified;
        assert_eq!(recent_notes(&t, 2), [8, 9]);
        assert!(recent_notes(&t, 0).is_empty());
    }

    #[test]
    fn note_cards_show_the_first_words_without_markdown() {
        let text = "---\ntags: [a]\n---\n# Meeting notes\n\n## Monday sync\n- [ ] Ship **the** redesign\n> Follow up\n";
        assert_eq!(snippet_of(text, "Meeting notes", true), "Monday sync. Ship the redesign. Follow up");
        assert_eq!(snippet_of("", "Empty", true), "");
        assert_eq!(snippet_of("# Title only\n", "Title only", true), "");
        let long = "word ".repeat(100);
        for markdown in [true, false] {
            let cut = snippet_of(&long, "x", markdown);
            assert!(cut.ends_with('\u{2026}') && cut.chars().count() <= SNIPPET_CHARS + 1);
            // Never splits a character.
            assert!(snippet_of(&"\u{e9}".repeat(300), "x", markdown).chars().all(|c| c == '\u{e9}' || c == '\u{2026}'));
        }
    }

    #[test]
    fn plain_text_and_code_cards_keep_every_character() {
        assert_eq!(snippet_of("-42\n\nuser_id = a_b\n", "Numbers.txt", false), "-42 user_id = a_b");
        assert_eq!(snippet_of("---\n# not a title\n[x] done\n", "Numbers.txt", false), "--- # not a title [x] done");
    }

    #[test]
    fn notebooks_count_the_notes_in_all_their_folders() {
        let e = NoteEntry::test;
        let entries = vec![
            e("School", true),
            e("School/Biology", true),
            e("School/Biology/Cells.md", false),
            e("School/Essay.md", false),
            e("Work", true),
            e("Reading.md", false),
        ];
        let (notebooks, notes) = notebook_counts(&entries);
        assert_eq!(notebooks, vec![("School".to_owned(), 2), ("Work".to_owned(), 0)]);
        assert_eq!(notes, 3);
    }

    #[test]
    fn relative_times() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000_000);
        let ago_s = |s: u64| relative_time(now - Duration::from_secs(s), now);
        assert_eq!(ago_s(0), "just now");
        assert_eq!(ago_s(59), "just now");
        assert_eq!(ago_s(60), "1 min ago");
        assert_eq!(ago_s(3 * 60 + 5), "3 min ago");
        assert_eq!(ago_s(3 * 3600 + 10), "3 h ago");
        assert_eq!(ago_s(30 * 3600), "yesterday");
        assert_eq!(ago_s(4 * 86400), "4 days ago");
        assert!(ago_s(60 * 86400).contains(", 19")); // a date in 1970
        // Future timestamps (clock skew) don't panic.
        assert_eq!(relative_time(now + Duration::from_secs(50), now), "just now");
        let d = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap().and_hms_opt(12, 0, 0).unwrap();
        assert_eq!(ago_naive(d - chrono::Duration::minutes(5), d), "5 min ago");
        assert_eq!(ago_naive(d + chrono::Duration::minutes(5), d), "just now");
        assert_eq!(ago_naive(d - chrono::Duration::days(40), d), "Oct 11, 2026");
    }

    #[test]
    fn trash_timestamps() {
        use crate::notes::store::trash_deleted_at;
        let t = trash_deleted_at("20261120-101530 Intro.md").unwrap();
        assert_eq!(t.format("%Y-%m-%d %H:%M:%S").to_string(), "2026-11-20 10:15:30");
        assert!(trash_deleted_at("20261120-101530-2 Intro.md").is_some());
        assert!(trash_deleted_at("Intro.md").is_none());
        assert!(trash_deleted_at("").is_none());
        assert!(trash_deleted_at("2026112ä-101530 x").is_none()); // non-ASCII doesn't panic
    }

    #[test]
    fn heading_sync() {
        assert_eq!(sync_heading("# Old\nbody", "Old", "New").as_deref(), Some("# New\nbody"));
        assert_eq!(sync_heading("# Old\r\nbody", "Old", "New").as_deref(), Some("# New\r\nbody"));
        assert_eq!(sync_heading("# Old", "Old", "New").as_deref(), Some("# New"));
        assert_eq!(sync_heading("# Other\nbody", "Old", "New"), None);
        assert_eq!(sync_heading("## Old\nbody", "Old", "New"), None);
        assert_eq!(sync_heading("text\n# Old", "Old", "New"), None);
        assert_eq!(sync_heading("# Old\n", "Old", "Old"), None);
        assert_eq!(sync_heading("", "Old", "New"), None);
        assert_eq!(sync_heading("# Écrit\nx", "Écrit", "Été").as_deref(), Some("# Été\nx"));
    }

    #[test]
    fn templates() {
        let d = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap();
        assert_eq!(long_date(d), "Friday, November 20, 2026");
        assert_eq!(
            lecture_template("Recursion", "CS 101", "Friday, November 20, 2026"),
            "# Recursion\n\n**Course:** CS 101  \n**Date:** Friday, November 20, 2026  \n**Topics:** \n\n## Key ideas\n\n- \n\n\
             ## Notes\n\n\n## Questions\n\n- [ ] \n\n## Summary\n\n"
        );
        let m = meeting_template("Standup", "today");
        assert!(m.starts_with("# Standup\n\n**Date:** today"));
        assert!(m.contains("## Action items\n\n- [ ] "));
        let w = weekly_review_template("Review", "Monday, November 16, 2026");
        for s in ["## Wins", "## Challenges", "## Next week", "**Week of:** Monday, November 16, 2026"] {
            assert!(w.contains(s), "{s}");
        }
        assert_eq!(template_title(Template::Lecture, d), "2026-11-20 Lecture");
        assert_eq!(template_title(Template::Meeting, d), "2026-11-20 Meeting");
        assert_eq!(template_title(Template::WeeklyReview, d), "2026-W47 Weekly review");
        assert_eq!(template_title(Template::Blank, d), "Untitled");
        let c = template_content(Template::WeeklyReview, "R", "nb", d, true);
        assert!(c.contains("Monday, November 16, 2026"));
        let c = template_content(Template::WeeklyReview, "R", "nb", d, false);
        assert!(c.contains("Sunday, November 15, 2026"));
        assert!(template_content(Template::Lecture, "L", "CS 101", d, true).contains("**Course:** CS 101"));
        assert!(template_content(Template::Blank, "B", "nb", d, true).is_empty());
        // Every template title is a valid file name as-is.
        for t in Template::ALL {
            let title = template_title(t, d);
            assert_eq!(crate::notes::store::sanitize_component(&title).as_deref(), Some(title.as_str()));
        }
    }

    #[test]
    fn week_starts() {
        let fri = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap();
        assert_eq!(week_start(fri, true), NaiveDate::from_ymd_opt(2026, 11, 16).unwrap());
        assert_eq!(week_start(fri, false), NaiveDate::from_ymd_opt(2026, 11, 15).unwrap());
        let mon = NaiveDate::from_ymd_opt(2026, 11, 16).unwrap();
        assert_eq!(week_start(mon, true), mon);
        let sun = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        assert_eq!(week_start(sun, false), sun);
        assert_eq!(week_start(sun, true), NaiveDate::from_ymd_opt(2026, 11, 9).unwrap());
    }

    #[test]
    fn daily() {
        let d = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap();
        let s = daily_note(d, Some(&[]));
        assert_eq!(s, "# Friday, November 20, 2026\n\n## Tasks due today\n\n_Nothing due today._\n\n## Notes\n\n");
        // Settings > Notes > Tasks due today off (or Tasks off): no task list.
        assert_eq!(daily_note(d, None), "# Friday, November 20, 2026\n\n## Notes\n\n");
        let s = daily_note(d, Some(&[("Essay".into(), false), ("Lab\nreport ".into(), true)]));
        assert!(s.contains("- [ ] Essay\n"));
        assert!(s.contains("- [ ] Lab report _(overdue)_\n"));
        assert!(s.ends_with("## Notes\n\n"));
        assert_eq!(one_line("  a \r\n b\n\nc "), "a b c");
    }

    #[test]
    fn external_links() {
        assert_eq!(external_url("https://example.com").as_deref(), Some("https://example.com"));
        assert_eq!(external_url(" HTTP://x.y ").as_deref(), Some("HTTP://x.y"));
        assert_eq!(external_url("www.rust-lang.org").as_deref(), Some("https://www.rust-lang.org"));
        assert_eq!(external_url("mailto:a@b.c").as_deref(), Some("mailto:a@b.c"));
        assert_eq!(external_url("HTTPS://x.y/a?b#c").as_deref(), Some("HTTPS://x.y/a?b#c"));
        // Other schemes are never opened.
        assert_eq!(external_url("zotero://select/items/1"), None);
        assert_eq!(external_url("file:///Applications/Calculator.app"), None);
        assert_eq!(external_url("javascript:alert(1)"), None);
        assert_eq!(external_url("Intro"), None);
        assert_eq!(external_url("Lectures/Intro.md"), None);
        assert_eq!(external_url("://nothing"), None);
        assert_eq!(external_url("http://"), None);
        assert_eq!(external_url("a b://x"), None);
        assert_eq!(external_url("mailto:"), None);
        assert_eq!(external_url("ww"), None);
        assert_eq!(external_url("é://x"), None);
        assert_eq!(external_url("[[Note]]"), None);
        assert_eq!(external_url("www."), None);
        assert_eq!(external_url("https://"), None);
        assert_eq!(external_url("ünïcode"), None);
    }

    #[test]
    fn other_schemes() {
        assert_eq!(other_url_scheme("file:///etc/passwd"), Some("file"));
        assert_eq!(other_url_scheme(" zotero://select/items/1 "), Some("zotero"));
        assert_eq!(other_url_scheme("svn+ssh://host/repo"), Some("svn+ssh"));
        // Web / mail links are handled by `external_url`.
        assert_eq!(other_url_scheme("https://example.com"), None);
        assert_eq!(other_url_scheme("mailto:a@b.c"), None);
        // Not URLs: notes, Windows drive letters, odd text.
        assert_eq!(other_url_scheme("Intro"), None);
        assert_eq!(other_url_scheme("Week 1: Intro"), None);
        assert_eq!(other_url_scheme("C://x"), None);
        assert_eq!(other_url_scheme("://x"), None);
        assert_eq!(other_url_scheme("a b://x"), None);
        assert_eq!(other_url_scheme("é://x"), None);
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("Intro%20Notes.md"), "Intro Notes.md");
        assert_eq!(percent_decode("caf%C3%A9"), "café");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("50%2"), "50%2");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("%"), "%");
        assert_eq!(percent_decode("é%20ü"), "é ü");
        assert_eq!(percent_decode("%FF"), "\u{FFFD}");
    }

    #[test]
    fn link_parsing() {
        let p = parse_link("[[Intro]]");
        assert_eq!(p, LinkTarget { path: "Intro".into(), anchor: None, root: false });
        let p = parse_link("[[Intro|the intro]]");
        assert_eq!(p.path, "Intro");
        let p = parse_link("./Lectures/Week%201.md#Key ideas");
        assert_eq!(p.path, "Lectures/Week 1.md");
        assert_eq!(p.anchor.as_deref(), Some("Key ideas"));
        let p = parse_link("#summary");
        assert_eq!(p.path, "");
        assert_eq!(p.anchor.as_deref(), Some("summary"));
        let p = parse_link("/CS 101/Syllabus.md");
        assert!(p.root);
        assert_eq!(p.path, "CS 101/Syllabus.md");
        let p = parse_link("<My Note.md>");
        assert_eq!(p.path, "My Note.md");
        let p = parse_link("sub\\Note");
        assert_eq!(p.path, "sub/Note");
        let p = parse_link("Note#");
        assert_eq!(p.anchor, None);
        assert_eq!(parse_link("").path, "");
    }

    #[test]
    fn joining() {
        assert_eq!(join_rel("CS 101", "Lectures/Intro.md").as_deref(), Some("CS 101/Lectures/Intro.md"));
        assert_eq!(join_rel("CS 101/Lectures", "../Syllabus.md").as_deref(), Some("CS 101/Syllabus.md"));
        assert_eq!(join_rel("CS 101", "./x/../y.md").as_deref(), Some("CS 101/y.md"));
        assert_eq!(join_rel("", "a.md").as_deref(), Some("a.md"));
        assert_eq!(join_rel("", "../a.md"), None);
        assert_eq!(join_rel("a", "../../b.md"), None);
        assert_eq!(join_rel("a", ".."), None);
        assert_eq!(join_rel("", ""), None);
    }

    #[test]
    fn link_resolution() {
        let t = tree();
        let r = |raw: &str, cur: &str| resolve_note_link(&parse_link(raw), &t, cur);
        // Relative to the current note's folder.
        assert_eq!(r("Recursion", "CS 101/Lectures/Intro.md").as_deref(), Some("CS 101/Lectures/Recursion.md"));
        assert_eq!(r("../Syllabus.md", "CS 101/Lectures/Intro.md").as_deref(), Some("CS 101/Syllabus.md"));
        // From the root.
        assert_eq!(r("Math/Limits", "CS 101/Syllabus.md").as_deref(), Some("Math/Limits.md"));
        assert_eq!(r("/Inbox.md", "CS 101/Syllabus.md").as_deref(), Some("Inbox.md"));
        // Case-insensitive path.
        assert_eq!(r("math/limits.MD", "Inbox.md").as_deref(), Some("Math/Limits.md"));
        // By name anywhere, preferring the current notebook.
        assert_eq!(r("[[intro]]", "CS 1010/Intro.md").as_deref(), Some("CS 1010/Intro.md"));
        assert_eq!(r("[[Intro]]", "CS 101/Syllabus.md").as_deref(), Some("CS 101/Lectures/Intro.md"));
        assert_eq!(r("[[limits]]", "CS 101/Syllabus.md").as_deref(), Some("Math/Limits.md"));
        assert_eq!(r("[[Intro]]", "Inbox.md").as_deref(), Some("CS 101/Lectures/Intro.md"));
        // Missing.
        assert_eq!(r("[[Nope]]", "Inbox.md"), None);
        assert_eq!(r("#anchor", "Inbox.md"), None);
        assert_eq!(r("../../escape", "CS 101/Syllabus.md"), None);
        // Folders are never note link targets.
        assert_eq!(r("CS 101", "Inbox.md"), None);
        // Names with characters that aren't allowed in file names.
        let mut t2 = tree();
        t2.push(note("Math/Week 1- Intro.md"));
        let r2 = |raw: &str, cur: &str| resolve_note_link(&parse_link(raw), &t2, cur);
        assert_eq!(r2("[[Week 1: Intro]]", "Inbox.md").as_deref(), Some("Math/Week 1- Intro.md"));
        assert_eq!(r2("[[week 1: intro]]", "Inbox.md").as_deref(), Some("Math/Week 1- Intro.md"));
        assert_eq!(r2("[[  ]]", "Inbox.md"), None);
    }

    #[test]
    fn folder_links() {
        let t = tree();
        let r = |raw: &str, cur: &str| resolve_folder_link(&parse_link(raw), &t, cur);
        assert_eq!(r("[[CS 101]]", "Inbox.md").as_deref(), Some("CS 101"));
        assert_eq!(r("cs 101/lectures/", "Inbox.md").as_deref(), Some("CS 101/Lectures"));
        assert_eq!(r("Lectures", "CS 101/Syllabus.md").as_deref(), Some("CS 101/Lectures"));
        assert_eq!(r("../Math", "CS 101/Syllabus.md").as_deref(), Some("Math"));
        assert_eq!(r("/Math", "CS 101/Lectures/Intro.md").as_deref(), Some("Math"));
        // Notes are not folders; missing folders resolve to nothing.
        assert_eq!(r("Inbox.md", "Inbox.md"), None);
        assert_eq!(r("Nope", "Inbox.md"), None);
        assert_eq!(r("", "Inbox.md"), None);
        assert_eq!(r("../../..", "CS 101/Syllabus.md"), None);
        // Two folders differing only in case (a case-sensitive disk): an exact
        // spelling finds its own, and another spelling the first by name,
        // whichever the sidebar lists first, as the link index does too.
        for t in [vec![dir("work"), dir("Work")], vec![dir("Work"), dir("work")]] {
            let names = Names::new(&t, &Default::default());
            let r = |raw: &str| resolve_folder_link(&parse_link(raw), &t, "Inbox.md");
            assert_eq!(r("work/").as_deref(), Some("work"));
            assert_eq!(r("Work/").as_deref(), Some("Work"));
            assert_eq!(r("WORK/").as_deref(), Some("Work"));
            assert_eq!(names.folder(&parse_link("WORK/"), "Inbox.md").map(String::as_str), Some("Work"));
            assert_eq!(new_note_target(&parse_link("WORK/New"), &t, "Inbox.md").0.as_deref(), Some("Work"));
        }
    }

    #[test]
    fn new_note_targets() {
        let t = tree();
        let tgt = |raw: &str, cur: &str| new_note_target(&parse_link(raw), &t, cur);
        // Plain name: the current note's notebook.
        assert_eq!(tgt("[[Graphs]]", "CS 101/Lectures/Intro.md"), (Some("CS 101".into()), Some("Graphs".into())));
        // A note outside notebooks: beside it. No current note: where new notes go.
        assert_eq!(tgt("[[Graphs]]", "Inbox.md"), (Some("".into()), Some("Graphs".into())));
        assert_eq!(tgt("[[Graphs]]", ""), (None, Some("Graphs".into())));
        // Existing folder in the link (relative, then from the root).
        assert_eq!(tgt("Lectures/Graphs", "CS 101/Syllabus.md"), (Some("CS 101/Lectures".into()), Some("Graphs".into())));
        assert_eq!(tgt("Math/Series.md", "CS 101/Syllabus.md"), (Some("Math".into()), Some("Series".into())));
        // Missing folder in the link: fall back to the current notebook.
        assert_eq!(tgt("Nowhere/Graphs", "Math/Limits.md"), (Some("Math".into()), Some("Graphs".into())));
        // No usable name.
        assert_eq!(tgt("Lectures/", "CS 101/Syllabus.md").1, None);
    }

    #[test]
    fn file_links() {
        assert!(is_file_link("assets/diagram.png"));
        assert!(is_file_link("Paper.PDF"));
        assert!(!is_file_link("v1.2"));
        assert!(!is_file_link("Intro.md"));
        assert!(!is_file_link(".png"));
        assert!(!is_file_link("folder.png/Note"));
        assert_eq!(link_stem("Lectures/Week 1.md"), "Week 1");
        assert_eq!(crate::notes::links::with_md("a"), "a.md");
        assert_eq!(crate::notes::links::with_md("a.MD"), "a.MD");
        assert!(eq_ci("ÉCOLE", "école"));
        assert!(!eq_ci("abc", "abd"));
    }

    /// Drives the real `sidebar` / `central` / action code headlessly (an
    /// egui `Context` without a window) through the main flows, checking the
    /// state and the files on disk along the way.
    #[test]
    fn ui_smoke() {
        use crate::state::ToastKind;
        use crate::storage::Storage;

        let root = std::env::temp_dir().join(format!("tempo-notes-ui-smoke-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(Storage::new(root.clone()));
        let ctx = egui::Context::default();
        ctx.set_fonts(theme::builtin_fonts());
        let run = |st: &mut AppState, actions: Vec<Action>, width: f32| {
            let mut actions = Some(actions);
            // A note an action asks for is made once the page is drawn: on
            // the next pass, as in the app.
            for pass in 0..2 {
                if pass == 1
                    && st.notes_ui.request_new.is_none()
                    && st.notes_ui.request_note.is_none()
                    && !st.notes_ui.request_home
                    && st.notes_ui.request_keep.is_none()
                {
                    break;
                }
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(width, 800.0))),
                    focused: true,
                    ..Default::default()
                };
                let _ = ctx.run_ui(input, |ui| {
                    egui::Panel::left("sidebar").show(ui, |ui| sidebar(ui, st));
                    egui::CentralPanel::default().show(ui, |ui| {
                        central(ui, st);
                        for a in actions.take().unwrap_or_default() {
                            apply(ui, st, a);
                        }
                    });
                });
            }
        };
        let open_rel = |st: &AppState| st.open_note.as_ref().map(|n| n.rel.clone()).unwrap_or_default();
        let errors = |st: &AppState| st.toasts.iter().filter(|t| t.kind == ToastKind::Error).count();

        // Empty state, then Cmd+Shift+N: a note outside notebooks, and none is made for it.
        run(&mut st, vec![], 1280.0);
        assert!(st.open_note.is_none());
        st.notes_ui.request_new = Some(NewItem::Note(None));
        run(&mut st, vec![], 1280.0);
        run(&mut st, vec![], 1280.0);
        assert_eq!(open_rel(&st), "Untitled.md");
        assert!(st.notes_ui.request_new.is_none());
        assert!(st.notes.notebooks().next().is_none());
        // In a notebook once one is picked; at the top level again when asked for.
        run(&mut st, vec![Action::PromptFolder(String::new(), FolderKind::Notebook)], 1280.0);
        st.notes_ui.new_folder.as_mut().unwrap().buf = "Notes".into();
        run(&mut st, vec![Action::CommitNewFolder, Action::SelectTopLevel, Action::NewNote(None)], 1280.0);
        assert_eq!(open_rel(&st), "Untitled 2.md");
        run(&mut st, vec![Action::RevealDir("Notes".into()), Action::NewNote(None)], 1280.0);
        assert_eq!(open_rel(&st), "Notes/Untitled.md");
        run(&mut st, vec![], 1280.0);

        // Renaming from the title field renames the file (sanitised).
        st.notes_ui.title_buf = "Week 1: Intro".into();
        run(&mut st, vec![Action::CommitTitle], 1280.0);
        assert_eq!(open_rel(&st), "Notes/Week 1- Intro.md");
        assert!(st.notes.exists("Notes/Week 1- Intro.md"));
        run(&mut st, vec![], 1280.0);
        assert_eq!(st.notes_ui.title_buf, "Week 1- Intro");

        // Template, and a title rename that keeps the `# heading` in sync.
        run(&mut st, vec![Action::Template(Template::Lecture)], 1280.0);
        let lecture = format!("Notes/{} Lecture.md", st.today.format("%Y-%m-%d"));
        assert_eq!(open_rel(&st), lecture);
        assert!(st.open_note.as_ref().is_some_and(|n| n.text.contains("**Course:** Notes")));
        run(&mut st, vec![], 1280.0);
        st.notes_ui.title_buf = "Recursion".into();
        run(&mut st, vec![Action::CommitTitle], 1280.0);
        assert_eq!(open_rel(&st), "Notes/Recursion.md");
        assert!(st.open_note.as_ref().is_some_and(|n| n.text.starts_with("# Recursion\n")));

        // Disabling the outline from the note header persists the preference
        // and releases the headings. A Settings change brings it back live.
        st.settings_dirty = false;
        run(&mut st, vec![Action::ToggleOutline], 1280.0);
        assert!(!st.settings.editor_show_outline && st.settings_dirty);
        run(&mut st, vec![], 1280.0);
        assert!(st.notes_ui.outline.items.is_empty());
        st.settings.editor_show_outline = true;
        run(&mut st, vec![], 1280.0);
        assert!(st.notes_ui.outline.items.iter().any(|(_, title, _)| title == "Recursion"));

        // Daily note lists tasks due today; opening it again reuses the file.
        let inbox = st.store.inbox_id();
        let id = st.store.add_task(inbox, "Essay");
        let today = st.today;
        if let Some(t) = st.store.task_mut(id) {
            t.due = Some(today);
        }
        run(&mut st, vec![Action::Daily], 1280.0);
        let daily = format!("Daily/{}.md", today.format("%Y-%m-%d"));
        assert_eq!(open_rel(&st), daily);
        assert!(st.open_note.as_ref().is_some_and(|n| n.text.contains("- [ ] Essay")));
        run(&mut st, vec![Action::Daily], 1280.0);
        assert_eq!(open_rel(&st), daily);
        assert!(!st.notes.exists(&format!("Daily/{} 2.md", today.format("%Y-%m-%d"))));
        // Settings > Notes > Daily notes: another notebook, without the tasks.
        "Journal".clone_into(&mut st.settings.daily_notebook);
        st.settings.daily_note_tasks = false;
        run(&mut st, vec![Action::Daily], 1280.0);
        let journal = format!("Journal/{}.md", today.format("%Y-%m-%d"));
        assert_eq!(open_rel(&st), journal);
        assert!(st.open_note.as_ref().is_some_and(|n| !n.text.contains("Essay") && !n.text.contains("Tasks due today")));
        // A name that can't be a notebook means the usual one.
        "../outside".clone_into(&mut st.settings.daily_notebook);
        run(&mut st, vec![Action::Daily], 1280.0);
        assert_eq!(open_rel(&st), daily);
        // A decomposed accent finds its notebook again (the list holds composed names).
        "Cafe\u{301}".clone_into(&mut st.settings.daily_notebook);
        run(&mut st, vec![Action::Daily], 1280.0);
        let cafe = open_rel(&st);
        run(&mut st, vec![Action::Daily], 1280.0);
        assert_eq!(open_rel(&st), cafe, "no second notebook");
        // So does a folder the notebook list leaves out because it holds only pictures.
        let pics = st.notes.abs("Pics").unwrap();
        std::fs::create_dir_all(&pics).unwrap();
        std::fs::write(pics.join("photo.png"), b"not really a png").unwrap();
        "Pics".clone_into(&mut st.settings.image_folder);
        run(&mut st, vec![], 1280.0);
        rescan(&mut st, false);
        assert!(!st.notes.notebooks().any(|e| e.rel == "Pics"), "the shared image folder is left out of the list");
        "Pics".clone_into(&mut st.settings.daily_notebook);
        run(&mut st, vec![Action::Daily], 1280.0);
        assert_eq!(open_rel(&st), format!("Pics/{}.md", today.format("%Y-%m-%d")));
        assert!(!st.notes.exists("Pics 2") && st.notes.abs("Pics 2").is_ok_and(|p| !p.exists()));
        st.settings.image_folder = crate::model::DEFAULT_IMAGE_FOLDER.to_owned();
        // A file with the notebook's name is reported, not worked around with "Name 2".
        std::fs::write(st.notes.abs("Journal.txt").unwrap(), "a note").unwrap();
        rescan(&mut st, false);
        "Journal.txt".clone_into(&mut st.settings.daily_notebook);
        st.toasts.clear();
        run(&mut st, vec![Action::Daily], 1280.0);
        assert!(st.toasts.iter().any(|t| t.text.contains("is in the way")));
        assert!(st.notes.abs("Journal.txt 2").is_ok_and(|p| !p.exists()));
        st.toasts.clear();
        std::fs::remove_file(st.notes.abs("Journal.txt").unwrap()).unwrap();
        rescan(&mut st, false);
        st.settings.daily_notebook = crate::model::DEFAULT_DAILY_NOTEBOOK.to_owned();
        st.settings.daily_note_tasks = true;

        // New notebook and folder through the inline prompt.
        run(&mut st, vec![Action::PromptFolder(String::new(), FolderKind::Notebook)], 1280.0);
        if let Some(nf) = st.notes_ui.new_folder.as_mut() {
            nf.buf = "CS 101".into();
        }
        run(&mut st, vec![Action::CommitNewFolder], 1280.0);
        assert!(is_dir(&st.notes.entries, "CS 101"));
        run(&mut st, vec![Action::PromptFolder("CS 101".into(), FolderKind::Folder)], 1280.0);
        if let Some(nf) = st.notes_ui.new_folder.as_mut() {
            nf.buf = "Lectures".into();
        }
        run(&mut st, vec![Action::CommitNewFolder], 1280.0);
        assert!(is_dir(&st.notes.entries, "CS 101/Lectures"));

        // Task linked to a note follows moves and folder renames.
        let week = "Notes/Week 1- Intro.md".to_string();
        run(&mut st, vec![Action::CreateTask(week.clone())], 1280.0);
        let linked = st.store.tasks.iter().find(|t| t.note.as_deref() == Some(week.as_str())).map(|t| t.id);
        assert!(linked.is_some());
        run(&mut st, vec![Action::MoveTo(week.clone(), "CS 101/Lectures".into())], 1280.0);
        assert!(st.notes.exists(&week));
        confirm_move(&mut st, false);
        let moved = "CS 101/Lectures/Week 1- Intro.md";
        assert!(st.notes.exists(moved) && !st.notes.exists(&week));
        run(&mut st, vec![Action::Open(moved.into())], 1280.0);
        assert_eq!(open_rel(&st), moved);
        assert!(st.notes_ui.expanded.contains("CS 101/Lectures"));
        st.notes_ui.rename = Some(Rename { rel: "CS 101".into(), orig: "CS 101".into(), buf: "CS 102".into(), focus: true });
        run(&mut st, vec![Action::CommitRename], 1280.0);
        let renamed = "CS 102/Lectures/Week 1- Intro.md";
        assert_eq!(open_rel(&st), renamed);
        assert!(st.notes_ui.expanded.contains("CS 102/Lectures") && !st.notes_ui.expanded.contains("CS 101"));
        let note_of = |st: &AppState| linked.and_then(|id| st.store.task(id)).and_then(|t| t.note.clone());
        assert_eq!(note_of(&st).as_deref(), Some(renamed));

        // Links: a missing wiki note is created in the notebook; existing
        // notes resolve by (sanitised) name; folders are revealed; other
        // schemes are refused.
        run(&mut st, vec![Action::Link("[[Graphs]]".into())], 1280.0);
        assert_eq!(open_rel(&st), "CS 102/Graphs.md");
        run(&mut st, vec![Action::Link("[[week 1: intro]]".into())], 1280.0);
        assert_eq!(open_rel(&st), renamed);
        st.notes_ui.expanded.clear();
        run(&mut st, vec![Action::Link("[[Daily]]".into())], 1280.0);
        assert_eq!(open_rel(&st), renamed);
        assert!(st.notes_ui.expanded.contains("Daily"));
        assert_eq!(errors(&st), 0);
        run(&mut st, vec![Action::Link("file:///etc/passwd".into())], 1280.0);
        assert_eq!(open_rel(&st), renamed);
        assert_eq!(errors(&st), 1);
        st.toasts.clear();

        // Trash and restore (what app.rs does on "Move to trash").
        st.open_note = None;
        st.notes.trash("CS 102/Graphs.md").expect("trash");
        run(&mut st, vec![Action::OpenTrash], 1280.0);
        run(&mut st, vec![], 1280.0);
        let items = st.notes_ui.trash.clone().unwrap_or_default();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].1, "CS 102/Graphs.md");
        run(&mut st, vec![Action::Restore(items[0].0.clone())], 1280.0);
        assert_eq!(open_rel(&st), "CS 102/Graphs.md");

        // External edits: reloaded when clean, warned about (once) when dirty,
        // and a vanished file keeps the buffer.
        let rel = open_rel(&st);
        st.notes.write(&rel, "from elsewhere\n").expect("write");
        if let Some(n) = st.open_note.as_mut() {
            n.disk_mtime = Some(SystemTime::UNIX_EPOCH);
        }
        rescan(&mut st, false);
        assert_eq!(st.open_note.as_ref().map(|n| n.text.as_str()), Some("from elsewhere\n"));
        if let Some(n) = st.open_note.as_mut() {
            n.text.push_str("mine\n");
            n.disk_mtime = Some(SystemTime::UNIX_EPOCH);
        }
        st.notes.write(&rel, "theirs\n").expect("write");
        rescan(&mut st, false);
        rescan(&mut st, false);
        assert_eq!(st.open_note.as_ref().map(|n| n.text.as_str()), Some("from elsewhere\nmine\n"));
        assert_eq!(st.toasts.iter().filter(|t| t.text.contains("changed on disk")).count(), 1);
        std::fs::remove_file(st.notes.abs(&rel).expect("abs")).expect("remove");
        rescan(&mut st, false);
        assert!(st.toasts.iter().any(|t| t.text.contains("removed from disk")));
        assert!(st.open_note.is_some());
        st.flush_note(); // saving recreates it
        assert_eq!(st.notes.read(&rel).ok().as_deref(), Some("from elsewhere\nmine\n"));

        // Filter + Enter opens the first match; narrow window (no outline);
        // back to the home page.
        st.notes_ui.filter = "week".into();
        st.notes_ui.filter_dirty = true;
        run(&mut st, vec![], 700.0);
        run(&mut st, vec![Action::OpenFirstMatch], 700.0);
        assert_eq!(open_rel(&st), renamed);

        // The filter and new folder prompt still work without the notebook tree.
        st.settings.note_sidebar = st.settings.note_sidebar.with_shown(NoteNav::Notebooks, false);
        st.notes_ui.filter = "recursion".into();
        st.notes_ui.filter_dirty = true;
        run(&mut st, vec![Action::OpenFirstMatch], 700.0);
        assert_eq!(open_rel(&st), "Notes/Recursion.md");
        run(&mut st, vec![Action::PromptFolder(String::new(), FolderKind::Notebook)], 700.0);
        run(&mut st, vec![], 700.0);
        assert!(ctx.memory(|m| m.has_focus(egui::Id::new(NEW_FOLDER_ID))));
        st.notes_ui.new_folder.as_mut().unwrap().buf = "Hidden tree notebook".into();
        run(&mut st, vec![Action::CommitNewFolder], 700.0);
        assert!(is_dir(&st.notes.entries, "Hidden tree notebook"));

        // Showing a notebook in the sidebar (its card on the home page) clears
        // a filter that would hide it.
        st.notes_ui.filter = "recursion".into();
        st.notes_ui.filter_dirty = true;
        run(&mut st, vec![Action::RevealDir("Hidden tree notebook".into())], 700.0);
        assert!(st.notes_ui.filter.is_empty());
        assert_eq!(st.notes_ui.scroll_to.as_deref(), Some("Hidden tree notebook"));

        // The Print button and menu item wait for the editor too, then print.
        crate::notes::print::PRINTED.take();
        run(&mut st, vec![Action::Print], 700.0);
        assert!(st.notes_ui.request_print.is_some());
        run(&mut st, vec![], 700.0);
        let text = st.open_note.as_ref().map(|n| n.text.clone()).unwrap_or_default();
        assert_eq!(crate::notes::print::PRINTED.take(), [text]);

        run(&mut st, vec![Action::CloseNote], 1280.0);
        run(&mut st, vec![], 1280.0);
        assert!(st.open_note.is_none());
        assert!(!st.notes_ui.home.recent.is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn anchors() {
        let items = vec![(1u8, "Key ideas!".to_string(), 10usize), (2, "Q&A".to_string(), 50), (2, "Été 2026".to_string(), 80)];
        assert_eq!(find_heading(&items, "key-ideas"), Some(10));
        assert_eq!(find_heading(&items, "Key ideas!"), Some(10));
        assert_eq!(find_heading(&items, "qa"), Some(50));
        assert_eq!(find_heading(&items, "été-2026"), Some(80));
        assert_eq!(find_heading(&items, "missing"), None);
        assert_eq!(find_heading(&items, "!!!"), None);
        assert_eq!(slug(" Hello World "), "hello-world");
    }

    /// A document from another folder: a link into the Notes database opens
    /// the note at the heading it names; while the document can't be saved
    /// (another app's version waits), New note, a template and the daily
    /// note make nothing, not even a folder.
    #[test]
    fn documents_from_other_folders_link_into_notes_and_hold_back_new_ones() {
        use crate::storage::Storage;
        let base = std::env::temp_dir().join(format!("magnetite-outside-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (root, elsewhere) = (base.join("Magnetite"), base.join("Elsewhere"));
        std::fs::create_dir_all(&elsewhere).unwrap();
        let mut st = AppState::new(Storage::new(root.clone()));
        let plan = "# Plan\n\nIntro\n\n## Goals\nLearn\n";
        st.notes.create_note("", "Plan", Format::Markdown, plan).unwrap();
        let doc = elsewhere.join("Doc.md");
        std::fs::write(&doc, "See [goals](../Magnetite/Notes%20database/Plan.md#Goals).\n").unwrap();
        let ctx = egui::Context::default();
        ctx.set_fonts(theme::builtin_fonts());
        let run = |st: &mut AppState, actions: Vec<Action>| {
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1280.0, 800.0))), focused: true, ..Default::default() };
            let mut actions = Some(actions);
            let _ = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    central(ui, st);
                    for a in actions.take().unwrap_or_default() {
                        apply(ui, st, a);
                    }
                });
            });
        };
        assert!(outside::open_path(&mut st, &doc));
        run(&mut st, vec![Action::Link("../Magnetite/Notes%20database/Plan.md#Goals".into())]);
        assert!(st.outside.is_none());
        assert_eq!(st.open_note.as_ref().map(|n| n.rel.as_str()), Some("Plan.md"));
        let (at, _) = editor::selection(&st.editor);
        assert!(plan.chars().skip(at).collect::<String>().starts_with("## Goals"), "{at}");

        // Another app's version waits for a choice.
        assert!(outside::open_path(&mut st, &doc));
        let open = st.outside.as_mut().unwrap();
        open.note.text.push_str("Mine.");
        open.note.last_edit = Some(std::time::Instant::now());
        std::fs::write(&doc, "Theirs.").unwrap();
        assert!(!st.flush_outside());
        let names = |dir: &std::path::Path| {
            let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            names
        };
        let before = names(&st.notes.root);
        st.notes_ui.request_new = Some(NewItem::Note(None));
        run(&mut st, vec![]);
        new_from_template(&mut st, Template::Lecture);
        open_daily(&mut st);
        let draft = elsewhere.join("Draft.md");
        st.notes_ui.request_new = Some(NewItem::Outside(draft.clone()));
        run(&mut st, vec![]);
        assert!(!draft.exists());
        assert_eq!(names(&st.notes.root), before);
        assert!(st.outside.is_some() && st.open_note.is_none());
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), "Theirs.");

        // Copied into notes, the unsaved version is kept as a note (once
        // the page is drawn, with what was typed just before).
        run(&mut st, vec![Action::Outside(outside::Cmd::CopyIntoNotes)]);
        assert!(st.outside.is_some() && st.notes_ui.request_keep.is_some());
        run(&mut st, vec![]);
        assert!(st.outside.is_none());
        assert!(st.open_note.as_ref().is_some_and(|n| n.text.ends_with("Mine.")));
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), "Theirs.");
        // A note that can't be opened leaves the document open.
        assert!(outside::open_path(&mut st, &doc));
        assert!(!st.open_note("Missing.md"));
        assert!(st.outside.is_some());
        // Too large for a note: nothing is copied.
        st.notes.scan();
        let notes = st.notes.notes().count();
        st.outside.as_mut().unwrap().note.text = "a".repeat(crate::notes::store::MAX_EDIT_BYTES as usize + 1);
        run(&mut st, vec![Action::Outside(outside::Cmd::CopyIntoNotes)]);
        run(&mut st, vec![]);
        st.notes.scan();
        assert_eq!(st.notes.notes().count(), notes);
        assert!(st.outside.is_some());
        // Nor with a NUL character near the start, which a note couldn't open.
        "a\0b".clone_into(&mut st.outside.as_mut().unwrap().note.text);
        run(&mut st, vec![Action::Outside(outside::Cmd::CopyIntoNotes)]);
        run(&mut st, vec![]);
        st.notes.scan();
        assert_eq!(st.notes.notes().count(), notes);
        assert!(st.outside.is_some());
        // Back to all notes: saved, then closed.
        "Short.".clone_into(&mut st.outside.as_mut().unwrap().note.text);
        run(&mut st, vec![Action::CloseNote]);
        assert!(st.outside.is_some() && st.notes_ui.request_home);
        run(&mut st, vec![]);
        assert!(st.outside.is_none() && st.open_note.is_none());
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), "Short.");
        // A note picked in the sidebar or a list opens once the page has
        // been drawn (what was typed is then in the document), and the
        // document is saved before it goes.
        assert!(outside::open_path(&mut st, &doc));
        let open = st.outside.as_mut().unwrap();
        "Saved first.".clone_into(&mut open.note.text);
        open.note.last_edit = Some(std::time::Instant::now());
        run(&mut st, vec![Action::Open("Plan.md".into())]);
        assert!(st.outside.is_some());
        assert_eq!(st.notes_ui.request_note.as_deref(), Some("Plan.md"));
        run(&mut st, vec![]);
        assert!(st.outside.is_none() && st.notes_ui.request_note.is_none());
        assert_eq!(st.open_note.as_ref().map(|n| n.rel.as_str()), Some("Plan.md"));
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), "Saved first.");

        // A simultaneous drop cannot hide the file just created, nor
        // take the editor away when a second creation hits a collision.
        let before = names(&st.notes.root);
        for _ in 0..2 {
            outside::request_open(&mut st, doc.clone());
            st.notes_ui.request_new = Some(NewItem::Outside(draft.clone()));
            run(&mut st, vec![]);
            assert!(st.notes_ui.request_open.is_none());
            assert!(st.open_note.is_none());
            let open = st.outside.as_ref().unwrap();
            assert_eq!(open.path, draft.canonicalize().unwrap());
            assert_eq!(open.note.format(), Format::Markdown);
        }
        assert_eq!(std::fs::read(&draft).unwrap(), b"");
        assert_eq!(names(&st.notes.root), before);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn link_resolves_to_the_existing_decomposed_filename() {
        let rel = "Geology/Re\u{301}vision.md";
        let entries = vec![note(rel)];
        assert_eq!(resolve_note_link(&parse_link("[[Révision]]"), &entries, "Geology/Index.md").as_deref(), Some(rel));
    }

    #[test]
    fn first_line_names_use_rendered_markdown_and_safe_file_components() {
        let cases = [
            ("## **Cell** _division_ ###\nbody", Some("Cell division")),
            ("---\r\ncourse: Bio\r\n---\r\n\r\n- [x] [[Course/Atoms|Atoms]] and [ions](notes.md)", Some("Atoms and ions")),
            ("1. `parse_name`: 今日 / mañana!", Some("parse_name - 今日 - mañana")),
            ("####", None),
            ("\n  \n", None),
            ("---\nmissing closing delimiter", None),
            ("```rust\nfn main() {}", None),
            ("| A | B |", None),
            ("NUL", Some("_NUL")),
        ];
        for (source, expected) in cases {
            assert_eq!(name_from_text(source).as_deref(), expected, "{source:?}");
        }
        let long = "生".repeat(80);
        let name = name_from_text(&long).unwrap();
        assert!(name.len() <= 120 && long.starts_with(&name));
    }

    #[test]
    fn automatic_names_persist_and_manual_and_legacy_names_stay_fixed() {
        let root = std::env::temp_dir().join(format!("magnetite-auto-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let state = || AppState::new(crate::storage::Storage::new(root.clone()));
        let mut st = state();
        let initial = new_note(&mut st, Some("Notes"), NewName::FirstLine(UNTITLED), Format::Markdown, "", Caret::Start).unwrap();
        assert_eq!(st.open_note.as_ref().unwrap().text, "");
        assert!(!editor::is_reading(&st.editor));
        let edit = |st: &mut AppState, text: &str| {
            let n = st.open_note.as_mut().unwrap();
            n.text = text.to_owned();
            n.last_edit = Some(Instant::now());
        };

        let original = "Notes/Cell division.md";
        st.notes.write(original, "# Cell division").unwrap();
        create_task_from_note(&mut st, &initial);
        edit(&mut st, "# Cell division\nFirst draft");
        assert!(st.save_all());
        assert_eq!(st.open_note.as_ref().unwrap().rel, "Notes/Cell division 2.md");
        assert_eq!(st.notes.read(original).unwrap(), "# Cell division");
        let mut st = state();
        let linked = st.store.tasks[0].note.clone().unwrap();
        assert_eq!(linked, "Notes/Cell division 2.md");
        assert!(st.open_note(&linked));

        // Another note with the same first line does not claim this note's
        // unique suffix. Moving away flushes and renames the one being edited.
        edit(&mut st, "# Mitosis");
        assert!(st.open_note(original));
        assert!(st.notes.exists("Notes/Mitosis.md"));
        edit(&mut st, "# Different");
        assert!(st.save_all());
        assert_eq!(st.open_note.as_ref().unwrap().rel, original);

        assert!(st.open_note("Notes/Mitosis.md"));
        sync_open_note(&mut st);
        st.notes_ui.title_buf = "My lecture".into();
        commit_title(&mut st);
        assert_eq!(st.open_note.as_ref().unwrap().text, "# My lecture");
        assert!(st.save_all());
        let mut st = state();
        assert!(st.open_note("Notes/My lecture.md"));
        edit(&mut st, "Editing a manually named note");
        assert!(st.save_all());
        assert_eq!(st.open_note.as_ref().unwrap().rel, "Notes/My lecture.md");
        assert!(st.store.auto_note_names.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn first_line_collisions_keep_unicode_suffixes_and_folder_moves_keep_ownership() {
        let root = std::env::temp_dir().join(format!("magnetite-auto-name-move-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let folder = st.notes.create_dir("", "Math").unwrap();
        let rel = new_note(&mut st, Some(&folder), NewName::FirstLine(UNTITLED), Format::Markdown, "", Caret::Start).unwrap();
        let long = "生".repeat(40);
        st.notes.create_note(&folder, &long, Format::Markdown, "Existing").unwrap();
        st.open_note.as_mut().unwrap().text = long;
        assert!(st.save_open_note());
        let collision = st.open_note.as_ref().unwrap().rel.clone();
        assert_ne!(collision, rel);
        assert!(collision.ends_with(" 2.md"));

        let moved = st.notes.rename(&folder, "Biology").unwrap();
        path_changed(&mut st, &folder, &moved);
        st.open_note.as_mut().unwrap().text = "Genetics 101".into();
        assert!(st.save_open_note());
        st.open_note.as_mut().unwrap().text = "Genetics".into();
        assert!(st.save_open_note());
        assert_eq!(st.open_note.as_ref().unwrap().rel, "Biology/Genetics.md");

        st.notes_ui.rename = Some(Rename {
            rel: "Biology/Genetics.md".into(), orig: "Genetics".into(), buf: "Lab".into(), focus: false,
        });
        commit_rename(&mut st);
        st.open_note.as_mut().unwrap().text = "Editing again".into();
        assert!(st.save_all());
        assert_eq!(st.open_note.as_ref().unwrap().rel, "Biology/Lab.md");
        std::fs::remove_dir_all(root).unwrap();
    }

    fn alias_lookup(st: &AppState, raw: &str, cur: &str) -> Option<String> {
        let t = parse_link(raw);
        let names = Names::new(&st.notes.entries, &st.store.note_aliases);
        names.alias(&t, cur, false).or_else(|| names.alias(&t, cur, true))
    }

    #[test]
    fn automatic_names_follow_their_file_links_and_moves() {
        let root = std::env::temp_dir().join(format!("magnetite-auto-name-identity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let folder = st.notes.create_dir("", "Bio").unwrap();
        new_note(&mut st, Some(&folder), NewName::FirstLine(UNTITLED), Format::Markdown, "", Caret::Start).unwrap();
        st.open_note.as_mut().unwrap().text = "Draft".into();
        assert!(st.save_open_note());
        assert_eq!(st.open_note.as_ref().unwrap().rel, "Bio/Draft.md");
        st.open_note.as_mut().unwrap().text = "Final".into();
        request_move(&mut st, "Bio/Draft.md".into(), String::new(), None);
        assert!(st.save_open_note());
        let final_rel = "Bio/Final.md";
        let confirm = st.confirm.take().unwrap();
        let ConfirmAction::MoveNote { rel, chosen, .. } = confirm.action else { panic!() };
        assert_eq!(rel, final_rel);
        assert_eq!(Some(chosen), st.notes.chosen(final_rel, ""));
        assert!(confirm.message.contains(final_rel));
        assert_eq!(st.open_note.as_ref().unwrap().rel, final_rel);

        // [[Draft]] and [[Untitled]] still open the renamed note.
        assert_eq!(alias_lookup(&st, "Draft", "Bio/Index.md").as_deref(), Some(final_rel));
        assert_eq!(alias_lookup(&st, UNTITLED, "Bio/Index.md").as_deref(), Some(final_rel));

        // A dirty note moved to another folder gets its automatic name there.
        let dest = st.notes.create_dir("", "Archive").unwrap();
        st.open_note.as_mut().unwrap().text = "Summary".into();
        finish_move(&mut st, final_rel, &dest, None, None);
        assert_eq!(st.open_note.as_ref().unwrap().rel, "Archive/Summary.md");
        assert_eq!(alias_lookup(&st, "Draft", "Bio/Index.md").as_deref(), Some("Archive/Summary.md"));

        // Trash and restore keep [[Draft]] on the original note, even when a
        // replacement took its name meanwhile.
        st.notes_ui.trash = None;
        let trashed = st.notes.trash("Archive/Summary.md").unwrap();
        relocate_auto_names(&mut st, "Archive/Summary.md", Some(&trashed));
        st.open_note = None;
        st.notes.write("Archive/Summary.md", "replacement").unwrap();
        st.notes.scan();
        restore(&mut st, trashed.rsplit('/').next().unwrap());
        assert_eq!(alias_lookup(&st, "Draft", "Bio/Index.md").as_deref(), Some("Archive/Summary 2.md"));
        st.notes.trash("Archive/Summary.md").unwrap();
        st.notes.rename("Archive/Summary 2.md", "Summary").unwrap();
        path_changed(&mut st, "Archive/Summary 2.md", "Archive/Summary.md");
        assert!(st.open_note("Archive/Summary.md"));

        // A sync tool moves the note away and another file takes its path:
        // editing that file's first line must not rename it.
        st.open_note = None;
        std::fs::rename(root.join("Notes database/Archive/Summary.md"), root.join("Notes database/Moved.md")).unwrap();
        st.notes.write("Archive/Summary.md", "Someone else's summary").unwrap();
        st.notes.scan();
        assert!(st.open_note("Archive/Summary.md"));
        st.open_note.as_mut().unwrap().text = "Unrelated".into();
        assert!(st.save_open_note());
        assert_eq!(st.open_note.as_ref().unwrap().rel, "Archive/Summary.md");
        assert!(st.store.auto_note_names.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn old_names_stay_with_their_note_until_it_takes_them_back() {
        let root = std::env::temp_dir().join(format!("magnetite-auto-name-reserve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let folder = st.notes.create_dir("", "Hist").unwrap();
        let write = |st: &mut AppState, text: &str| {
            st.open_note.as_mut().unwrap().text = text.into();
            assert!(st.save_open_note());
            st.open_note.as_ref().unwrap().rel.clone()
        };
        new_note(&mut st, Some(&folder), NewName::FirstLine(UNTITLED), Format::Markdown, "", Caret::Start).unwrap();
        assert_eq!(write(&mut st, "Draft"), "Hist/Draft.md");
        let first = write(&mut st, "Final");
        assert_eq!(first, "Hist/Final.md");

        // Another note named "Draft" doesn't take the name [[Draft]] links use.
        new_note(&mut st, Some(&folder), NewName::FirstLine(UNTITLED), Format::Markdown, "", Caret::Start).unwrap();
        assert_eq!(write(&mut st, "Draft"), "Hist/Draft 2.md");
        assert_eq!(write(&mut st, "draft"), "Hist/draft 2.md", "old names are reserved caselessly");
        assert_eq!(alias_lookup(&st, "Draft", "Hist/Index.md").as_deref(), Some(first.as_str()));

        // The first note can take its old name back.
        assert!(st.open_note(&first));
        assert_eq!(write(&mut st, "Draft"), "Hist/Draft.md");

        // A link to a note in the trash doesn't create a blank note.
        st.open_note = None;
        let trashed = st.notes.trash("Hist/Draft.md").unwrap();
        relocate_auto_names(&mut st, "Hist/Draft.md", Some(&trashed));
        assert_eq!(alias_lookup(&st, "Final", "Hist/Index.md").as_deref(), Some(trashed.as_str()));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_old_path_link_beats_a_live_note_with_the_same_name_elsewhere() {
        let root = std::env::temp_dir().join(format!("magnetite-alias-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let bio = st.notes.create_dir("", "Bio").unwrap();
        let chem = st.notes.create_dir("", "Chem").unwrap();
        st.notes.create_note(&chem, "Draft", Format::Markdown, "unrelated").unwrap();
        new_note(&mut st, Some(&bio), NewName::FirstLine(UNTITLED), Format::Markdown, "", Caret::Start).unwrap();
        st.open_note.as_mut().unwrap().text = "Draft".into();
        assert!(st.save_open_note());
        st.open_note.as_mut().unwrap().text = "Final".into();
        assert!(st.save_open_note());
        // [[Bio/Draft]] names the renamed note's old path exactly.
        let link = parse_link("Bio/Draft");
        assert_eq!(resolve_link_note(&st, &link, "Index.md").as_deref(), Some("Bio/Final.md"));
        // A bare name still prefers a live note.
        assert_eq!(resolve_link_note(&st, &parse_link("Draft"), "Chem/Index.md").as_deref(), Some("Chem/Draft.md"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_filename_update_is_retried_on_the_next_save() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("magnetite-auto-name-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let folder = st.notes.create_dir("", "Chem").unwrap();
        new_note(&mut st, Some(&folder), NewName::FirstLine(UNTITLED), Format::Markdown, "", Caret::Start).unwrap();
        let dir = root.join("Notes database/Chem");
        let rel = st.open_note.as_ref().unwrap().rel.clone();
        // The text reaches disk, then the filename update fails.
        st.open_note.as_mut().unwrap().text = "Titration".into();
        assert!(st.flush_note());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        if std::fs::write(dir.join("probe"), "").is_ok() {
            // Permissions are not enforced (e.g. running as root): nothing to test.
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::remove_dir_all(root).unwrap();
            return;
        }
        follow_first_line(&mut st);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(st.open_note.as_ref().unwrap().rel, rel);
        assert!(rename_pending(&st));
        // Save again without another edit: the update is retried.
        assert!(st.save_open_note());
        assert_eq!(st.open_note.as_ref().unwrap().rel, "Chem/Titration.md");
        assert!(!rename_pending(&st));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Plain text documents through creating, naming, renaming, linking,
    /// searching, changing format, trash and restore: the text on disk stays
    /// byte for byte what was typed, and the extension stays.
    #[test]
    fn plain_text_documents_keep_their_text_and_extension() {
        let root = std::env::temp_dir().join(format!("magnetite-plain-text-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        st.settings.note_format = Kind::Text.id().into();
        let disk = |rel: &str| std::fs::read(root.join("Notes database").join(rel)).unwrap();
        let edit = |st: &mut AppState, text: &str| {
            let n = st.open_note.as_mut().unwrap();
            n.text = text.to_owned();
            n.last_edit = Some(Instant::now());
        };

        // A new note in the default format, named from its first line as written.
        let format = st.settings.note_kind().note_format();
        let rel = new_document(&mut st, Some("Notes"), format).unwrap();
        assert_eq!(rel, "Notes/Untitled.txt");
        let text = "# Groceries: *today*\r\n- [ ] milk\r\n1. eggs\r\n[[Lecture]] `x`\r\n";
        edit(&mut st, text);
        assert!(st.save_all());
        let named = st.open_note.as_ref().unwrap().rel.clone();
        assert_eq!(named, "Notes/# Groceries - today.txt");
        assert_eq!(disk(&named), text.as_bytes());

        // Renaming keeps the extension (typing it doesn't double it) and the text.
        sync_open_note(&mut st);
        st.notes_ui.title_buf = "Groceries.txt".into();
        commit_title(&mut st);
        assert_eq!(st.open_note.as_ref().unwrap().rel, "Notes/Groceries.txt");
        let plan = st.notes.create_note("Notes", "Plan", Format::Text, "# Plan\n").unwrap();
        assert!(st.open_note(&plan));
        sync_open_note(&mut st);
        st.notes_ui.title_buf = "Agenda".into();
        commit_title(&mut st);
        assert!(st.save_all());
        assert_eq!(disk("Notes/Agenda.txt"), b"# Plan\n", "plain text has no heading to keep in step");

        // Links find plain text by name, or by name and extension; search finds its text.
        st.notes.scan();
        let lookup = |st: &AppState, raw: &str| resolve_link_note(st, &parse_link(raw), "Other/Index.md");
        assert_eq!(lookup(&st, "[[Groceries]]").as_deref(), Some("Notes/Groceries.txt"));
        assert_eq!(lookup(&st, "[[groceries.TXT]]").as_deref(), Some("Notes/Groceries.txt"));
        assert_eq!(lookup(&st, "[[Groceries.md]]"), None);
        assert!(st.notes.search("milk", 10).iter().any(|h| h.0 == "Notes/Groceries.txt" && h.1 == 2));
        assert!(!is_file_link("Notes/Groceries.txt"));

        // Another format renames the extension only; the bytes stay.
        assert!(st.open_note("Notes/Groceries.txt"));
        change_format(&mut st, Format::Markdown);
        assert_eq!(st.open_note.as_ref().unwrap().rel, "Notes/Groceries.md");
        assert_eq!(disk("Notes/Groceries.md"), text.as_bytes());
        change_format(&mut st, Format::Text);
        assert_eq!(st.open_note.as_ref().unwrap().rel, "Notes/Groceries.txt");

        // Trash and restore keep it a text file.
        st.open_note = None;
        let trashed = st.notes.trash("Notes/Groceries.txt").unwrap();
        assert!(trashed.ends_with(" Groceries.txt"));
        restore(&mut st, trashed.rsplit('/').next().unwrap());
        assert_eq!(st.open_note.as_ref().unwrap().rel, "Notes/Groceries.txt");
        assert_eq!(disk("Notes/Groceries.txt"), text.as_bytes());

        // Code files are named first, never after their first line.
        let py = new_document(&mut st, Some("Notes"), Format::of("x.py").unwrap()).unwrap();
        assert_eq!(py, "Notes/Untitled.py");
        assert_eq!(st.notes_ui.title_focus, TitleFocus::SelectAll);
        edit(&mut st, "import os\n");
        assert!(st.save_all());
        assert_eq!(st.open_note.as_ref().unwrap().rel, "Notes/Untitled.py");

        // A daily note and a template follow the default note format.
        open_daily(&mut st);
        let daily = st.open_note.as_ref().unwrap();
        assert!(daily.rel.ends_with(".txt"));
        assert!(daily.text.starts_with(&long_date(st.today)) && !daily.text.contains('#'));
        new_from_template(&mut st, Template::Meeting);
        let meeting = st.open_note.as_ref().unwrap();
        assert!(meeting.rel.ends_with("Meeting.txt"), "{}", meeting.rel);
        assert!(meeting.text.contains("\nDate: ") && !meeting.text.contains("**"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn following_an_archived_note_link_never_creates_a_replacement() {
        let root = std::env::temp_dir().join(format!("magnetite-archive-links-{}", std::process::id()));
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let folder = st.notes.create_dir("", "Course").unwrap();
        let index = st.notes.create_note(&folder, "Index", Format::Markdown, "[[Topic]]").unwrap();
        let topic = st.notes.create_note(&folder, "Topic", Format::Markdown, "Original").unwrap();
        let key = crate::archive::Key::note(&st.notes, &topic).unwrap();
        assert_eq!(crate::archive::run(&mut st, &[key], false, false).moved, 1);
        assert!(st.open_note(&index));
        let ctx = egui::Context::default();
        let _ = ctx.run_ui(Default::default(), |ui| handle_link(ui, &mut st, "[[Topic]]"));
        assert!(!st.notes.exists(&topic));
        assert_eq!(st.open_note.as_ref().unwrap().rel, index);
        let row = crate::archive::browse(&st, true).0.pop().unwrap();
        assert_eq!(crate::archive::run(&mut st, &[row.key], true, false).moved, 1);
        let _ = ctx.run_ui(Default::default(), |ui| handle_link(ui, &mut st, "[[Topic]]"));
        assert_eq!(st.open_note.unwrap().text, "Original");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn links_that_name_an_extension_create_and_find_exactly_that_file() {
        let root = std::env::temp_dir().join(format!("magnetite-link-ext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let nb = st.notes.create_dir("", "Code").unwrap();
        let index = st.notes.create_note(&nb, "Index", Format::Markdown, "").unwrap();
        let ctx = egui::Context::default();
        let follow = |st: &mut AppState, raw: &str| {
            let _ = ctx.run_ui(Default::default(), |ui| handle_link(ui, st, raw));
        };
        // A link to a missing document makes it under the extension it names,
        // and following it again opens that same file.
        for _ in 0..2 {
            assert!(st.open_note(&index));
            follow(&mut st, "[[config.yml]]");
            assert_eq!(st.open_note.as_ref().unwrap().rel, "Code/config.yml");
        }
        assert!(!st.notes.exists("Code/config.yaml") && !st.notes.exists("Code/config 2.yml"));
        // An old automatic name answers only links with its own extension.
        st.notes.create_note(&nb, "Shopping", Format::Markdown, "").unwrap();
        st.store.note_aliases.insert("Code/List.md".into(), "Code/Shopping.md".into());
        assert_eq!(alias_lookup(&st, "List", "Code/Index.md").as_deref(), Some("Code/Shopping.md"));
        assert_eq!(alias_lookup(&st, "List.md", "Code/Index.md").as_deref(), Some("Code/Shopping.md"));
        assert_eq!(alias_lookup(&st, "List.txt", "Code/Index.md"), None);
        assert_eq!(st.notes.create_file("", "x", "png", "").unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn changing_a_format_keeps_links_to_the_document() {
        let root = std::env::temp_dir().join(format!("magnetite-format-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let nb = st.notes.create_dir("", "Notes").unwrap();
        let list = st.notes.create_note(&nb, "List", Format::Text, "milk").unwrap();
        st.notes.create_note(&nb, "Index", Format::Markdown, "See [[List.txt]] and [List](List.txt).").unwrap();
        assert!(st.open_note(&list));
        change_format(&mut st, Format::Markdown);
        assert_eq!(st.open_note.as_ref().unwrap().rel, "Notes/List.md");
        assert_eq!(st.notes.read("Notes/Index.md").unwrap(), "See [[List]] and [List](List).");
        // Back again: the links as written still lead to it, so they stay.
        change_format(&mut st, Format::Text);
        assert_eq!(st.notes.read("Notes/Index.md").unwrap(), "See [[List]] and [List](List).");
        for dest in ["[[List]]", "List"] {
            assert_eq!(resolve_link_note(&st, &parse_link(dest), "Notes/Index.md").as_deref(), Some("Notes/List.txt"));
        }
        // The converted document itself keeps its text exactly, links and all.
        let own = st.notes.create_note(&nb, "Self", Format::Markdown, "See [[Self.md]] and [[List]].").unwrap();
        assert!(st.open_note(&own));
        change_format(&mut st, Format::Text);
        assert_eq!(st.open_note.as_ref().unwrap().rel, "Notes/Self.txt");
        assert_eq!(st.open_note.as_ref().unwrap().text, "See [[Self.md]] and [[List]].");
        assert_eq!(st.notes.read("Notes/Self.txt").unwrap(), "See [[Self.md]] and [[List]].");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unedited_names_that_look_like_extensions_stay() {
        let root = std::env::temp_dir().join(format!("magnetite-unedited-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let nb = st.notes.create_dir("", "Notes").unwrap();
        for file in ["Report.md.md", "data.txt.txt"] {
            std::fs::write(root.join("Notes database/Notes").join(file), "x").unwrap();
        }
        st.notes.scan();
        for (rel, orig) in [("Notes/Report.md.md", "Report.md"), ("Notes/data.txt.txt", "data.txt")] {
            st.notes_ui.rename = Some(Rename { rel: rel.into(), orig: orig.into(), buf: orig.into(), focus: false });
            commit_rename(&mut st);
            assert!(st.notes.exists(rel), "{rel} keeps its name");
        }
        // Typing the extension out still names the file without doubling it.
        st.notes_ui.rename = Some(Rename { rel: "Notes/data.txt.txt".into(), orig: "data.txt".into(), buf: "facts.txt".into(), focus: false });
        commit_rename(&mut st);
        assert!(st.notes.exists("Notes/facts.txt"));
        assert!(is_dir(&st.notes.entries, &nb));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn literal_names_and_plain_text_from_markdown() {
        assert_eq!(name_for(Format::Text, "  \n# Plan: *v2*?\nmore").as_deref(), Some("# Plan - v2"));
        assert_eq!(name_for(Format::Markdown, "# Plan: *v2*?").as_deref(), Some("Plan - v2"));
        assert_eq!(plain_text("# Title\n\n**Date:** today  \n- [ ] _task_\n"), "Title\n\nDate: today\n- [ ] task\n");
        assert_eq!(without_own_ext("fib.py", "CS/x.py"), "fib");
        assert_eq!(without_own_ext("Notes on Vue.js", "CS/x.md"), "Notes on Vue.js");
        assert_eq!(without_own_ext(".py", "CS/x.py"), ".py");
    }

    #[test]
    fn leaving_an_unedited_title_preserves_its_filename() {
        let root = std::env::temp_dir().join(format!("magnetite-padded-title-{}", std::process::id()));
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let rel = " Lecture.md";
        st.notes.write(rel, "# Lecture").unwrap();
        assert!(st.open_note(rel));
        sync_open_note(&mut st);
        commit_title(&mut st);
        assert!(st.notes.exists(rel));
        assert!(!st.notes.exists("Lecture.md"));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Wait for background image copies, then hand them to the note.
    fn finish_images(st: &mut AppState, ctx: &egui::Context) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while st.notes_ui.imports.busy() && Instant::now() < deadline {
            images_tick(ctx, st);
            std::thread::sleep(Duration::from_millis(5));
        }
        images_tick(ctx, st);
    }

    #[test]
    fn an_automatic_name_keeps_following_after_its_image_links_were_rewritten() {
        let root = std::env::temp_dir().join(format!("magnetite-auto-name-images-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let rel = new_note(&mut st, Some("Notes"), NewName::FirstLine(UNTITLED), Format::Markdown, "", Caret::Start).unwrap();
        let assets = links::assets_rel(&rel).unwrap();
        std::fs::create_dir_all(st.notes.abs(&assets).unwrap()).unwrap();
        std::fs::write(st.notes.abs(&format!("{assets}/a.png")).unwrap(), crate::notes::images::test_png(1)).unwrap();
        let n = st.open_note.as_mut().unwrap();
        n.text = format!("# Cells\n![a](<{}>)\n", assets.rsplit('/').next().unwrap().to_owned() + "/a.png");
        n.last_edit = Some(Instant::now());
        assert!(st.save_all());
        let n = st.open_note.as_ref().unwrap();
        assert_eq!((n.rel.as_str(), n.text.as_str()), ("Notes/Cells.md", "# Cells\n![a](Cells.assets/a.png)\n"));
        let record = st.store.auto_note_names.get(super::super::path_key("Notes/Cells.md").as_ref()).map(|r| r.hash);
        assert_eq!(record, Some(Some(n.saved_hash)), "the record is of the text on disk now");
        check_auto_name(&mut st);
        assert!(st.store.auto_note_names.contains_key(super::super::path_key("Notes/Cells.md").as_ref()));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A closed note named from its first line moves with its folder, and
    /// the move rewrites its image links: it still follows its first line.
    #[test]
    fn a_closed_automatic_name_keeps_following_after_a_move_rewrote_it() {
        let root = std::env::temp_dir().join(format!("magnetite-auto-name-moved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let bio = st.notes.create_dir("", "Bio").unwrap();
        st.notes.create_dir("", "Archive").unwrap();
        let text = "Cells\n![a](../Attachments/a.png)\n";
        st.notes.write("Bio/Cells.md", text).unwrap();
        st.notes.scan();
        let key = |rel: &str| super::super::path_key(rel).into_owned();
        let named = crate::model::AutoName::new("Cells", Some(crate::notes::store::hash_str(text)));
        st.store.auto_note_names.insert(key("Bio/Cells.md"), named);
        finish_move(&mut st, &bio, "Archive", None, None);
        let moved = st.notes.read("Archive/Bio/Cells.md").unwrap();
        assert_eq!(moved, "Cells\n![a](../../Attachments/a.png)\n");
        let record = st.store.auto_note_names.get(&key("Archive/Bio/Cells.md")).and_then(|r| r.hash);
        assert_eq!(record, Some(crate::notes::store::hash_str(&moved)));
        assert!(st.open_note("Archive/Bio/Cells.md"));
        check_auto_name(&mut st);
        assert!(st.store.auto_note_names.contains_key(&key("Archive/Bio/Cells.md")));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// While the question about a move is up, only what was asked about can
    /// move: not a file another program put in its place, whether Magnetite
    /// then saves over it or an assistant renames it.
    #[test]
    fn a_question_about_a_move_never_passes_to_another_file() {
        let root = std::env::temp_dir().join(format!("magnetite-move-question-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let notes = root.join(crate::storage::NOTES_DIR);
        std::fs::create_dir_all(notes.join("Lab")).unwrap();
        std::fs::write(notes.join("A.md"), "chosen").unwrap();
        st.notes.scan();
        // Another file under the same name, as a sync app puts it there.
        let replace = |text: &str| {
            std::fs::write(notes.join("new.tmp"), text).unwrap();
            std::fs::rename(notes.join("new.tmp"), notes.join("A.md")).unwrap();
        };

        request_move(&mut st, "A.md".into(), "Lab".into(), None);
        replace("another");
        rename_item(&mut st, "A.md", "B").unwrap();
        assert!(st.confirm.is_none(), "the question was about the file replaced");
        assert_eq!(st.notes.read("B.md").unwrap(), "another");

        std::fs::rename(notes.join("B.md"), notes.join("A.md")).unwrap();
        st.notes.scan();
        assert!(st.open_note("A.md"));
        request_move(&mut st, "A.md".into(), "Lab".into(), None);
        st.open_note.as_mut().unwrap().text = "edited here".into();
        replace("edited elsewhere");
        confirm_move(&mut st, false);
        assert!(st.confirm.is_none());
        assert_eq!(st.notes.read("A.md").unwrap(), "edited here");
        assert!(!st.notes.exists("Lab/A.md") && !notes.join("Lab/A.md").exists());

        // Its own edits, saved on the way, go along.
        st.open_note.as_mut().unwrap().text = "edited again".into();
        request_move(&mut st, "A.md".into(), "Lab".into(), None);
        confirm_move(&mut st, false);
        assert_eq!(std::fs::read_to_string(notes.join("Lab/A.md")).unwrap(), "edited again");
        let _ = std::fs::remove_dir_all(root);
    }

    /// An edit saved by agreeing to a move still names the note.
    #[test]
    fn a_confirmed_move_applies_the_automatic_name() {
        let root = std::env::temp_dir().join(format!("magnetite-move-auto-name-{}", std::process::id()));
        for copy_images in [false, true] {
            let _ = std::fs::remove_dir_all(&root);
            let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
            st.notes.create_dir("", "Lab").unwrap();
            let chem = st.notes.create_dir("", "Chem").unwrap();
            new_note(&mut st, Some(&chem), NewName::FirstLine(UNTITLED), Format::Markdown, "", Caret::Start).unwrap();
            let rel = st.open_note.as_ref().unwrap().rel.clone();
            request_move(&mut st, rel, "Lab".into(), None);
            st.open_note.as_mut().unwrap().text = "Titration".into();
            confirm_move(&mut st, copy_images);
            assert_eq!(st.open_note.as_ref().unwrap().rel, "Lab/Titration.md");
            assert_eq!(st.notes.read("Lab/Titration.md").unwrap(), "Titration");
            assert!(!rename_pending(&st));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    /// An import may still take back the file it made, so a note never
    /// shares one while imports run.
    #[test]
    fn copying_images_waits_for_imports_to_finish() {
        let root = std::env::temp_dir().join(format!("magnetite-move-import-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let notes = root.join(crate::storage::NOTES_DIR);
        std::fs::create_dir_all(notes.join("Lab")).unwrap();
        std::fs::write(notes.join("A.md"), "![a](a.png)").unwrap();
        std::fs::write(notes.join("a.png"), crate::notes::images::test_png(1)).unwrap();
        st.notes.scan();
        let ctx = egui::Context::default();
        add_images(&ctx, &mut st, "Lab/A.md".into(), vec![notes.join("a.png")], Purpose::Insert(None), ImageStorage::NoteFolder);
        request_move(&mut st, "A.md".into(), "Lab".into(), None);
        confirm_move(&mut st, true);
        assert!(notes.join("A.md").is_file() && !notes.join("Lab/A.md").exists());
        let deadline = Instant::now() + Duration::from_secs(10);
        while st.notes_ui.imports.busy() && Instant::now() < deadline {
            images_tick(&ctx, &mut st);
            std::thread::sleep(Duration::from_millis(5));
        }
        request_move(&mut st, "A.md".into(), "Lab".into(), None);
        let day = chrono::NaiveDate::from_ymd_opt(2020, 1, 2).unwrap();
        st.store.note_created.insert(super::super::path_key("A.md").into_owned(), day);
        confirm_move(&mut st, true);
        assert_eq!(st.store.note_created.get(super::super::path_key("Lab/A.md").as_ref()), Some(&day));
        assert_eq!(st.notes.read("Lab/A.md").unwrap(), "![a](A.assets/a.png)");
        assert!(notes.join("Lab/A.assets/a.png").is_file());
        let _ = std::fs::remove_dir_all(root);
    }

    /// A plain text note edited as Markdown takes pictures with the default
    /// setting too: it has no folder of its own beside it, so they go in
    /// the shared folder.
    #[test]
    fn pictures_for_a_note_without_its_own_folder_go_in_the_shared_folder() {
        let root = std::env::temp_dir().join(format!("magnetite-image-txt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let notes = root.join("Notes database");
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let ctx = egui::Context::default();
        st.settings.markdown_in_text = true;
        st.notes.write("Plan.txt", "Plan\n").unwrap();
        st.notes.scan();
        assert!(st.open_note("Plan.txt"));
        let photo = root.join("photo.png");
        std::fs::write(&photo, crate::notes::images::test_png(1)).unwrap();
        add_images(&ctx, &mut st, "Plan.txt".into(), vec![photo], Purpose::Insert(None), ImageStorage::NoteFolder);
        finish_images(&mut st, &ctx);
        assert!(st.toasts.iter().all(|t| !t.text.contains("add")), "{:?}", st.toasts.iter().map(|t| &t.text).collect::<Vec<_>>());
        assert!(notes.join("Attachments/photo.png").is_file() && !notes.join("Plan.assets").exists());
        assert_eq!(editor::pending_inserts(&st.editor), ["![photo](Attachments/photo.png)"]);
        // Markdown in plain text turned off before a copy finishes: the
        // picture isn't added, and its copy is taken back.
        let other = root.join("other.png");
        std::fs::write(&other, crate::notes::images::test_png(2)).unwrap();
        add_images(&ctx, &mut st, "Plan.txt".into(), vec![other], Purpose::Insert(None), ImageStorage::NoteFolder);
        st.settings.markdown_in_text = false;
        finish_images(&mut st, &ctx);
        assert!(st.toasts.iter().any(|t| t.text.contains("isn't edited as Markdown now")));
        assert!(!notes.join("Attachments/other.png").exists());
        assert_eq!(editor::pending_inserts(&st.editor).len(), 1);
        // A note with a folder of its own keeps using it.
        assert_eq!(attach::storage_for("Bio/Cells.md", ImageStorage::NoteFolder), ImageStorage::NoteFolder);
        assert_eq!(attach::storage_for("Plan.txt", ImageStorage::LinkOriginal), ImageStorage::LinkOriginal);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_copy_for_a_closed_note_is_removed_and_a_changed_file_is_reloaded_after_a_move() {
        let root = std::env::temp_dir().join(format!("magnetite-image-closed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let notes = root.join("Notes database");
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let ctx = egui::Context::default();
        let bio = st.notes.create_dir("", "Bio").unwrap();
        st.notes.write("Bio/Cells.md", "Cells\n").unwrap();
        st.notes.write("Bio/Other.md", "Other\n").unwrap();
        st.notes.scan();
        assert!(st.open_note("Bio/Cells.md"));
        let photo = root.join("photo.png");
        std::fs::write(&photo, crate::notes::images::test_png(1)).unwrap();
        // The note closes before its picture is copied: no copy is left behind.
        add_images(&ctx, &mut st, "Bio/Cells.md".into(), vec![photo], Purpose::Insert(None), ImageStorage::NoteFolder);
        assert!(st.open_note("Bio/Other.md"));
        finish_images(&mut st, &ctx);
        assert!(!notes.join("Bio/Cells.assets").exists());
        assert!(st.toasts.iter().any(|t| t.text.contains("was closed first")));

        // Another program changed the open note just before it moved: the
        // open text becomes the moved file, links and all.
        assert!(st.open_note("Bio/Cells.md"));
        std::fs::write(notes.join("Bio/Cells.md"), "Cells\n![x](../Attachments/x.png)\n").unwrap();
        let lab = st.notes.create_dir(&bio, "Lab").unwrap();
        finish_move(&mut st, "Bio/Cells.md", &lab, None, None);
        let n = st.open_note.as_ref().unwrap();
        assert_eq!((n.rel.as_str(), n.text.as_str()), ("Bio/Lab/Cells.md", "Cells\n![x](../../Attachments/x.png)\n"));
        assert!(!n.is_dirty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn image_links_follow_moves_trash_and_relinks_of_their_note() {
        let root = std::env::temp_dir().join(format!("magnetite-image-moves-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let notes = root.join("Notes database");
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let ctx = egui::Context::default();
        let bio = st.notes.create_dir("", "Bio").unwrap();
        std::fs::create_dir_all(notes.join("Attachments")).unwrap();
        std::fs::create_dir_all(notes.join("Bio/Cells.assets")).unwrap();
        std::fs::write(notes.join("Attachments/cell.png"), crate::notes::images::test_png(1)).unwrap();
        std::fs::write(notes.join("Bio/Cells.assets/own.png"), crate::notes::images::test_png(2)).unwrap();
        let outside = root.join("Elsewhere/far.png");
        std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
        std::fs::write(&outside, crate::notes::images::test_png(3)).unwrap();
        let far = links::absolute_link(&outside.canonicalize().unwrap()).unwrap();
        let text = format!("Cells\n![cell](../Attachments/cell.png)\n![own](Cells.assets/own.png)\n![far](<{far}>)\nEnd");
        st.notes.write("Bio/Cells.md", &text).unwrap();
        st.notes.scan();
        assert!(st.open_note("Bio/Cells.md"));
        // The image folder and the shared folder are not notes-tree folders.
        assert!(st.notes.entries.iter().all(|e| !e.rel.ends_with(".assets") && e.rel != "Attachments"), "{:?}", st.notes.entries);
        let end = text.chars().count();
        editor::jump_to(&mut st.editor, end);

        // Moved deeper: the shared folder is one more level up, its own
        // folder goes with it, the outside file stays as it is.
        let lab = st.notes.create_dir(&bio, "Lab").unwrap();
        finish_move(&mut st, "Bio/Cells.md", &lab, None, None);
        let moved = text.replace("../Attachments/", "../../Attachments/");
        let n = st.open_note.as_ref().unwrap();
        assert_eq!((n.rel.as_str(), n.text.as_str()), ("Bio/Lab/Cells.md", moved.as_str()));
        assert!(!n.is_dirty(), "the open text is what is on disk");
        assert_eq!(std::fs::read_to_string(notes.join("Bio/Lab/Cells.md")).unwrap(), moved);
        assert!(notes.join("Bio/Lab/Cells.assets/own.png").is_file() && !notes.join("Bio/Cells.assets").exists());
        assert_eq!(st.editor.selection(), end + 3..end + 3, "the caret stays on the same character");

        // Renamed: its folder takes the new name and the link follows.
        st.notes_ui.rename = Some(Rename { rel: "Bio/Lab/Cells.md".into(), buf: "Cell biology".into(), orig: "Cells".into(), focus: false });
        commit_rename(&mut st);
        let renamed = moved.replace("Cells.assets/", "<Cell biology.assets/").replace("own.png)", "own.png>)");
        assert_eq!(st.open_note.as_ref().unwrap().text, renamed);
        assert!(notes.join("Bio/Lab/Cell biology.assets/own.png").is_file());

        // Trash and restore: its pictures go and come back with it.
        st.open_note = None;
        let trashed = st.notes.trash("Bio/Lab/Cell biology.md").unwrap();
        assert!(!notes.join("Bio/Lab/Cell biology.assets").exists());
        restore(&mut st, trashed.rsplit('/').next().unwrap());
        assert_eq!(st.open_note.as_ref().unwrap().rel, "Bio/Lab/Cell biology.md");
        assert!(notes.join("Bio/Lab/Cell biology.assets/own.png").is_file());
        assert_eq!(st.open_note.as_ref().unwrap().text, renamed);

        // The outside picture moves away; the copy found for it is kept
        // with the note and the link points there.
        let found = root.join("Downloads/far.png");
        std::fs::create_dir_all(found.parent().unwrap()).unwrap();
        std::fs::rename(&outside, &found).unwrap();
        let dest = format!("<{far}>");
        let near = renamed.find("![far]").unwrap();
        let relink = crate::notes::images::view::Relink { dest: dest.clone(), near, mark: None };
        image_request(&ctx, &mut st, Request::Use(relink.clone(), found.clone()));
        finish_images(&mut st, &ctx);
        assert_eq!(editor::pending_relinks(&st.editor), [(relink, "<Cell biology.assets/far.png>".to_owned())]);
        assert!(notes.join("Bio/Lab/Cell biology.assets/far.png").is_file());

        // Programs and scripts named by a note are never opened.
        std::fs::write(root.join("run.command"), "echo hi").unwrap();
        image_request(&ctx, &mut st, Request::Open(root.join("run.command")));
        assert!(st.notes_ui.children.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Other notes can show pictures kept with a note, or in a folder
    /// (linked where they are). When those files move with their note or
    /// folder, the links follow: the open note's in the editor, the others'
    /// on disk. Links to anything else stay exactly as written.
    #[test]
    fn pictures_shown_by_other_notes_stay_shown_when_their_files_move() {
        let root = std::env::temp_dir().join(format!("magnetite-image-moves-elsewhere-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let notes = root.join("Notes database");
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        std::fs::create_dir_all(notes.join("Cells.assets")).unwrap();
        std::fs::create_dir_all(notes.join("Photos")).unwrap();
        std::fs::write(notes.join("Cells.assets/own.png"), crate::notes::images::test_png(1)).unwrap();
        std::fs::write(notes.join("Photos/lab.png"), crate::notes::images::test_png(2)).unwrap();
        std::fs::write(notes.join("other.png"), crate::notes::images::test_png(3)).unwrap();
        st.notes.write("Cells.md", "# Cells\n![own](Cells.assets/own.png)\n").unwrap();
        st.notes.write("Photos/Album.md", "![lab](lab.png)\n").unwrap();
        let review = "![own](./Cells.assets/own.png) ![lab](Photos/lab.png)\n![other](./other.png) `![code](Cells.assets/own.png)`\n";
        st.notes.write("Review.md", review).unwrap();
        st.notes.write("Plain.txt", "![own](Cells.assets/own.png)\n").unwrap();
        let open = "Open: ![own](Cells.assets/own.png) ![lab](Photos/lab.png)\nEnd\n";
        st.notes.write("Lab.md", open).unwrap();
        // Earlier versions show the picture too, even where the text no
        // longer does.
        st.notes.write("Old.md", "No pictures now\n").unwrap();
        let shown = "Was: ![own](Cells.assets/own.png) ![other](other.png)\n";
        for rel in ["Old.md", "Lab.md", "Plain.txt"] {
            st.notes.keep_version(rel, shown.as_bytes(), None, None).unwrap();
        }
        st.notes.scan();
        assert!(st.open_note("Lab.md"));
        let end = open.chars().count();
        editor::jump_to(&mut st.editor, end);

        // The note with the pictures gets a new name.
        request_move(&mut st, "Review.md".into(), "Photos".into(), None);
        st.notes_ui.rename = Some(Rename { rel: "Cells.md".into(), buf: "Biology".into(), orig: "Cells".into(), focus: false });
        commit_rename(&mut st);
        let ConfirmAction::MoveNote { chosen, .. } = st.confirm.take().unwrap().action else { panic!() };
        assert_eq!(Some(chosen), st.notes.chosen("Review.md", "Photos"));
        assert!(notes.join("Biology.assets/own.png").is_file());
        let review = review.replacen("./Cells.assets/", "Biology.assets/", 1);
        assert_eq!(st.notes.read("Review.md").unwrap(), review);
        assert_eq!(st.notes.read("Plain.txt").unwrap(), "![own](Cells.assets/own.png)\n", "only Markdown holds image links");
        let version = |st: &AppState, rel: &str| {
            let versions = st.notes.versions(rel).unwrap();
            assert_eq!(versions.len(), 1, "{rel}");
            st.notes.version_text(rel, &versions[0]).unwrap()
        };
        let followed = shown.replace("Cells.assets/", "Biology.assets/");
        assert_eq!(version(&st, "Old.md"), followed);
        assert_eq!(version(&st, "Lab.md"), followed);
        assert_eq!(version(&st, "Plain.txt"), shown);
        // A note whose links followed keeps no version of the old ones:
        // they would follow too, giving the text it has now.
        assert!(st.notes.versions("Review.md").unwrap().is_empty());
        let n = st.open_note.as_ref().unwrap();
        let open = open.replace("Cells.assets/", "Biology.assets/");
        assert_eq!(n.text, open);
        assert!(!n.is_dirty(), "its saved text followed on disk too");
        assert_eq!(st.notes.read("Lab.md").unwrap(), open);
        assert_eq!(st.editor.selection(), end + 2..end + 2, "the caret stays on the same character");
        assert!(st.save_all());
        assert_eq!(st.notes.read("Lab.md").unwrap(), open);

        // A folder of pictures gets a new name, while a picture from it
        // still waits to go into the open note, which has unsaved changes.
        st.editor.insert_image("![lab](Photos/lab.png)".into(), None);
        st.open_note.as_mut().unwrap().text.push_str("Unsaved\n");
        st.notes_ui.rename = Some(Rename { rel: "Photos".into(), buf: "Pictures".into(), orig: "Photos".into(), focus: false });
        commit_rename(&mut st);
        assert!(notes.join("Pictures/lab.png").is_file());
        assert_eq!(editor::pending_inserts(&st.editor), ["![lab](Pictures/lab.png)"]);
        let saved = open.replace("Photos/lab.png", "Pictures/lab.png");
        let n = st.open_note.as_ref().unwrap();
        assert_eq!(n.text, format!("{saved}Unsaved\n"));
        assert!(n.is_dirty(), "unsaved changes stay unsaved");
        assert_eq!(st.notes.read("Lab.md").unwrap(), saved);
        // Saved after a while, the text it replaces becomes a version: with
        // the links followed.
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options().write(true).open(notes.join("Lab.md")).unwrap().set_modified(long_ago).unwrap();
        st.open_note.as_mut().unwrap().disk_mtime = st.notes.mtime("Lab.md");
        assert!(st.save_all());
        let versions = st.notes.versions("Lab.md").unwrap();
        assert_eq!(st.notes.version_text("Lab.md", versions.last().unwrap()).unwrap(), saved);
        assert_eq!(st.notes.read("Review.md").unwrap(), review.replace("Photos/lab.png", "Pictures/lab.png"));
        assert_eq!(st.notes.read("Pictures/Album.md").unwrap(), "![lab](lab.png)\n");

        // A note moving without pictures, or to the trash, leaves others alone.
        let before = st.notes.read("Review.md").unwrap();
        st.notes_ui.rename = Some(Rename { rel: "Lab.md".into(), buf: "Lab notes".into(), orig: "Lab".into(), focus: false });
        commit_rename(&mut st);
        st.open_note = None;
        st.notes.trash("Biology.md").unwrap();
        assert_eq!(st.notes.read("Review.md").unwrap(), before);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn note_drops_go_before_after_or_into() {
        // Without pins (`starred::tests` has them).
        let note_drop = |entries: &[NoteEntry], src: &str, e: &NoteEntry, rect, y, expanded, filtering| {
            note_drop(entries, &NoteMarks::default(), src, e, rect, y, expanded, filtering)
        };
        let t = tree();
        let row = |rel: &str| t.iter().find(|e| e.rel == rel).unwrap().clone();
        let r = Rect::from_min_size(Pos2::new(0.0, 100.0), egui::vec2(200.0, 28.0));
        let place = |dir: &str, at: At<&str>| {
            let at = match at {
                At::Before(x) => At::Before(x.to_owned()),
                At::After(x) => At::After(x.to_owned()),
                At::Start => At::Start,
                At::End => At::End,
            };
            Some(NoteDrop::Place(dir.to_owned(), at))
        };
        // The top half of a note: before it, in its folder (moved there).
        assert_eq!(note_drop(&t, "CS 101/Syllabus.md", &row("CS 101/Lectures/Intro.md"), r, 105.0, false, false), place("CS 101/Lectures", At::Before("Intro.md")));
        assert_eq!(note_drop(&t, "Inbox.md", &row("Math/Limits.md"), r, 120.0, false, false), place("Math", At::After("Limits.md")));
        // A folder: its top quarter before it, the middle into it, the
        // bottom after it, or first inside it while it is open.
        assert_eq!(note_drop(&t, "Inbox.md", &row("Math"), r, 102.0, false, false), place("", At::Before("Math")));
        assert_eq!(note_drop(&t, "Inbox.md", &row("Math"), r, 114.0, false, false), Some(NoteDrop::Into("Math".into())));
        assert_eq!(note_drop(&t, "Inbox.md", &row("Math"), r, 126.0, false, false), place("", At::After("Math")));
        assert_eq!(note_drop(&t, "Inbox.md", &row("Math"), r, 126.0, true, false), place("Math", At::Start));
        // Notebooks reorder among themselves without moving.
        assert_eq!(note_drop(&t, "Math", &row("CS 101"), r, 102.0, true, false), place("", At::Before("CS 101")));
        // Never onto itself, into itself or among its own items.
        assert_eq!(note_drop(&t, "CS 101", &row("CS 101"), r, 102.0, true, false), None);
        assert_eq!(note_drop(&t, "CS 101", &row("CS 101/Syllabus.md"), r, 102.0, false, false), None);
        assert_eq!(note_drop(&t, "CS 101", &row("CS 101/Lectures"), r, 114.0, false, false), None);
        // Already in the folder: into it again does nothing.
        assert_eq!(note_drop(&t, "Math/Limits.md", &row("Math"), r, 114.0, false, false), None);
        // An item that is gone can't be placed.
        assert_eq!(note_drop(&t, "Math/Gone.md", &row("Math/Limits.md"), r, 102.0, false, false), None);
        // While filtering: only into the row's folder, as before.
        assert_eq!(note_drop(&t, "Inbox.md", &row("Math/Limits.md"), r, 102.0, false, true), Some(NoteDrop::Into("Math".into())));
        assert_eq!(note_drop(&t, "Inbox.md", &row("Math"), r, 126.0, true, true), Some(NoteDrop::Into("Math".into())));
    }

    /// Reordering changes no file, a drop in another folder moves the note
    /// there with its text, and the order survives a rename and a restart.
    #[test]
    fn placing_notes_keeps_their_text_and_the_order_lasts() {
        use crate::storage::Storage;
        let root = std::env::temp_dir().join(format!("magnetite-notes-place-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(Storage::new(root.clone()));
        st.notes.create_dir("", "CS").unwrap();
        st.notes.create_dir("", "Art").unwrap();
        for (dir, name) in [("CS", "Alpha"), ("CS", "Beta"), ("", "Loose")] {
            st.notes.create_note(dir, name, Format::Markdown, &format!("text of {name}")).unwrap();
        }
        st.notes.scan();
        let ctx = egui::Context::default();
        let apply_one = |st: &mut AppState, action: Action| {
            let mut action = Some(action);
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                if let Some(a) = action.take() {
                    apply(ui, st, a);
                }
            });
        };
        let rels = |st: &AppState| st.notes.entries.iter().map(|e| e.rel.clone()).collect::<Vec<_>>().join(", ");
        assert_eq!(rels(&st), "Art, CS, CS/Alpha.md, CS/Beta.md, Loose.md");
        let stamp = |st: &AppState, rel: &str| std::fs::metadata(st.notes.abs(rel).unwrap()).unwrap().modified().unwrap();
        let alpha_time = stamp(&st, "CS/Alpha.md");

        // Within a folder: only the order.
        apply_one(&mut st, Action::Place("CS/Beta.md".into(), "CS".into(), At::Before("Alpha.md".into())));
        assert_eq!(rels(&st), "Art, CS, CS/Beta.md, CS/Alpha.md, Loose.md");
        assert_eq!(stamp(&st, "CS/Alpha.md"), alpha_time);
        // Notebooks too.
        apply_one(&mut st, Action::Place("CS".into(), "".into(), At::Before("Art".into())));
        assert_eq!(rels(&st), "CS, CS/Beta.md, CS/Alpha.md, Art, Loose.md");
        // From the top level to between two notes of CS: moved, with its text.
        apply_one(&mut st, Action::Place("Loose.md".into(), "CS".into(), At::After("Beta.md".into())));
        assert!(st.notes.exists("Loose.md"));
        confirm_move(&mut st, false);
        assert_eq!(rels(&st), "CS, CS/Beta.md, CS/Loose.md, CS/Alpha.md, Art");
        assert_eq!(st.notes.read("CS/Loose.md").unwrap(), "text of Loose");
        assert!(!root.join(crate::storage::NOTES_DIR).join("Loose.md").exists());
        // Renamed: it keeps its place.
        let renamed = rename_item(&mut st, "CS/Beta.md", "Bravo").unwrap();
        assert_eq!(renamed, "CS/Bravo.md");
        st.notes.scan();
        assert_eq!(rels(&st), "CS, CS/Bravo.md, CS/Loose.md, CS/Alpha.md, Art");
        // Saved, and read back by the next launch.
        assert!(st.notes.order.dirty);
        assert!(st.save_all());
        assert!(root.join(crate::storage::SETTINGS_DIR).join(crate::storage::NOTE_ORDER_FILE).is_file());
        let again = AppState::new(Storage::new(root.clone()));
        assert_eq!(rels(&again), "CS, CS/Bravo.md, CS/Loose.md, CS/Alpha.md, Art");
        std::fs::remove_dir_all(root).unwrap();
    }

    fn fresh(tag: &str) -> AppState {
        let root = std::env::temp_dir().join(format!("magnetite-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        AppState::new(crate::storage::Storage::new(root))
    }

    /// A school folder with a notebook per class, made from notebooks that
    /// were at the top: links, tasks and the daily notes notebook follow,
    /// and nothing changes what it is.
    #[test]
    fn notebooks_go_into_a_folder_and_stay_notebooks() {
        let mut st = fresh("nested-notebooks");
        for (dir, name) in [("", "Math"), ("Math", "Unit 1"), ("", "CS"), ("", "Daily")] {
            st.notes.create_dir(dir, name).unwrap();
        }
        for rel in ["CS/Syllabus.md", "Math/Syllabus.md", "Math/Unit 1/Limits.md", "Daily/2026-01-05.md"] {
            st.notes.write(rel, "text\n").unwrap();
        }
        st.notes.write("Math/Unit 1/Sets.md", "[[Syllabus]] [[Limits]]\n").unwrap();
        st.notes.write("Inbox.md", "[[Math/Syllabus]] and [[Sets]]\n").unwrap();
        st.notes.scan();
        let id = st.store.add_task(st.store.inbox_id(), "Read");
        st.store.task_mut(id).unwrap().note = Some("Math/Unit 1/Sets.md".into());

        let school = make_folder(&mut st, "", "School", Some(FolderKind::Folder)).unwrap();
        for nb in ["Math", "CS", "Daily"] {
            move_into(&mut st, nb, &school).unwrap();
        }
        let kinds: Vec<(&str, bool)> = st.notes.entries.iter().filter(|e| e.is_dir).map(|e| (e.rel.as_str(), e.is_notebook())).collect();
        assert_eq!(kinds, [("School", false), ("School/CS", true), ("School/Daily", true), ("School/Math", true), ("School/Math/Unit 1", false)]);
        assert_eq!(st.notes.read("School/Math/Syllabus.md").unwrap(), "text\n");
        assert_eq!(st.store.task(id).unwrap().note.as_deref(), Some("School/Math/Unit 1/Sets.md"));
        assert_eq!(st.settings.daily_notebook(), "School/Daily");
        assert!(st.settings_dirty);
        let names = Names::new(&st.notes.entries, &st.store.note_aliases);
        let leads = |cur: &str| -> Vec<String> {
            crate::notes::links::note_links(&st.notes.read(cur).unwrap()).iter().map(|l| names.resolve(&parse_link(&l.dest), cur).unwrap()).collect()
        };
        assert_eq!(leads("Inbox.md"), ["School/Math/Syllabus.md", "School/Math/Unit 1/Sets.md"]);
        assert_eq!(leads("School/Math/Unit 1/Sets.md"), ["School/Math/Syllabus.md", "School/Math/Unit 1/Limits.md"]);

        // A folder taken out of its notebook is still a folder, and a
        // notebook put in another one a notebook.
        move_into(&mut st, "School/Math/Unit 1", "").unwrap();
        move_into(&mut st, "School/CS", "School/Math").unwrap();
        let kind = |st: &AppState, rel: &str| st.notes.entries.iter().find(|e| e.rel == rel).map(|e| e.is_notebook());
        assert_eq!((kind(&st, "Unit 1"), kind(&st, "School/Math/CS")), (Some(false), Some(true)));
        // Also through the trash and back.
        send_to_trash(&mut st, "School").unwrap();
        assert_eq!(kind(&st, "School"), None);
        let (name, _) = st.notes.trash_items().remove(0);
        restore(&mut st, &name);
        assert_eq!((kind(&st, "School"), kind(&st, "School/Math/CS")), (Some(false), Some(true)));
        // It all lasts.
        st.storage.save_note_order(&mut st.notes.order).unwrap();
        let again = AppState::new(crate::storage::Storage::new(st.storage.root.clone()));
        assert_eq!((kind(&again, "School"), kind(&again, "Unit 1"), kind(&again, "School/Math/CS")), (Some(false), Some(false), Some(true)));
        std::fs::remove_dir_all(&st.storage.root).unwrap();
    }

    /// Folders made before (or in another app) that hold a class each turn
    /// into notebooks with the folder around them, their links unchanged.
    #[test]
    fn turning_a_notebook_into_a_folder_keeps_links_leading_where_they_did() {
        let mut st = fresh("turn-kind");
        for rel in ["School/CS/Syllabus.md", "School/Math/Syllabus.md"] {
            std::fs::create_dir_all(st.notes.abs(parent_rel(rel)).unwrap()).unwrap();
            st.notes.write(rel, "text\n").unwrap();
        }
        std::fs::create_dir_all(st.notes.abs("School/Math/Unit 1").unwrap()).unwrap();
        // By name: the first in the notebook, which is the other class's.
        st.notes.write("School/Math/Unit 1/Sets.md", "[[Syllabus]]\n").unwrap();
        st.notes.scan();
        manage::set_kind(&mut st, "School", FolderKind::Folder);
        let notebooks: Vec<&str> = st.notes.notebooks().map(|e| e.rel.as_str()).collect();
        assert_eq!(notebooks, ["School/CS", "School/Math"]);
        let text = st.notes.read("School/Math/Unit 1/Sets.md").unwrap();
        let to = |st: &AppState, text: &str| {
            let link = crate::notes::links::note_links(text).remove(0);
            resolve_link_note(st, &parse_link(&link.dest), "School/Math/Unit 1/Sets.md").unwrap()
        };
        assert_eq!(to(&st, &text), "School/CS/Syllabus.md", "{text}");
        // A link typed now prefers its own class.
        assert_eq!(to(&st, "[[Syllabus]]"), "School/Math/Syllabus.md");
        manage::set_kind(&mut st, "School", FolderKind::Notebook);
        assert_eq!(st.notes.notebooks().count(), 1);
        std::fs::remove_dir_all(&st.storage.root).unwrap();
    }

    #[test]
    fn the_daily_notebook_follows_moves_but_not_a_new_name() {
        let mut st = fresh("daily-follow");
        st.settings.daily_notebook = "Daily".into();
        for (old, new, want) in [
            ("daily", "Journal", "Daily"),        // renamed itself
            ("Daily 2", "Old/Daily 2", "Daily"),  // another folder
            ("Daily", "Personal/Daily", "Personal/Daily"),
            ("Personal", "Home/Life", "Home/Life/Daily"),
            ("Home/Life/Daily/x.md", "x.md", "Home/Life/Daily"),
            ("Home/Life/Daily", "Daily", "Daily"),
        ] {
            follow_daily(&mut st, old, new);
            assert_eq!(st.settings.daily_notebook(), want, "{old} to {new}");
        }
        // Made with the folders on the way, and found again.
        let rel = daily_folder(&mut st, "Personal/Daily").unwrap();
        assert_eq!(rel, "Personal/Daily");
        assert_eq!(daily_folder(&mut st, "personal/daily").unwrap(), rel);
        assert!(st.notes.entries.iter().filter(|e| e.is_dir).all(|e| e.is_notebook()) && st.notes.entries.len() == 2);
        std::fs::remove_dir_all(&st.storage.root).unwrap();
    }
}
