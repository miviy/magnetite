//! Keyboard shortcuts: every action that has one, where it works, its default
//! keys and the person's own choices.
//!
//! Choices live in `settings.json` under `shortcuts`, as action id → key
//! names (`"new_note": ["Cmd+Shift+N"]`). Only actions whose keys differ from
//! the ones they start with are saved, and an empty list clears a shortcut.
//! They start with the defaults, or follow another action's keys
//! ([`Action::follows`]). Ids and key
//! names this version can't read are skipped, so a file from a newer version
//! or a typo never breaks the settings.
//!
//! Each action works in one [`Scope`]. A scope inside another wins: while
//! typing in a note the editor's ⌘K inserts a link, and everywhere else ⌘K
//! opens search. Two actions with the same keys in the same scope conflict.
//!
//! Keys that type or edit text (no ⌘/Ctrl, and on macOS no Option either)
//! only work while no text field has focus, so they never steal typing.

use std::collections::BTreeMap;

use eframe::egui::{self, Key, Modifiers};

use crate::customize::{Tool, ToolSet};
use crate::model::ViewMode;

/// Shortcuts are shown and matched for the platform the app runs on.
pub const MAC: bool = cfg!(target_os = "macos");

// ---------------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------------

/// Modifier keys of a shortcut. `cmd` is ⌘ on macOS and Ctrl elsewhere;
/// `ctrl` is the macOS Control key, so it is never set on other platforms.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Mods {
    pub cmd: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

const NONE: Mods = Mods { cmd: false, ctrl: false, alt: false, shift: false };
const CMD: Mods = Mods { cmd: true, ..NONE };
const CMD_SHIFT: Mods = Mods { cmd: true, shift: true, ..NONE };
const CMD_ALT: Mods = Mods { cmd: true, alt: true, ..NONE };
const CMD_ALT_SHIFT: Mods = Mods { cmd: true, alt: true, shift: true, ..NONE };
const ALT: Mods = Mods { alt: true, ..NONE };

/// One key with its modifiers, such as ⌘Shift+N.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    pub key: Key,
    pub mods: Mods,
}

/// A chord literal (struct literals can be promoted to `&'static`).
macro_rules! ch {
    ($mods:expr, $key:ident) => {
        Chord { key: Key::$key, mods: $mods }
    };
}

/// Symbols most layouts type with Shift. Their Shift is part of the symbol,
/// so ⌘+ matches whether or not the layout needs Shift for +.
fn shift_is_part_of(key: Key) -> bool {
    matches!(
        key,
        Key::Plus | Key::Colon | Key::Pipe | Key::Questionmark | Key::Exclamationmark | Key::OpenCurlyBracket | Key::CloseCurlyBracket
    )
}

/// Keys a shortcut can use. Modifier keys alone, clipboard keys and keys
/// egui reports only on some keyboards are left out.
fn bindable(key: Key) -> bool {
    !matches!(
        key,
        Key::ShiftLeft
            | Key::ShiftRight
            | Key::ControlLeft
            | Key::ControlRight
            | Key::AltLeft
            | Key::AltRight
            | Key::SuperLeft
            | Key::SuperRight
            | Key::Copy
            | Key::Cut
            | Key::Paste
            | Key::BrowserBack
            | Key::IntlBackslash
    )
}

fn is_function_key(key: Key) -> bool {
    key.name().strip_prefix('F').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// A modifier key pressed on its own, while a shortcut is being typed.
pub fn is_modifier(key: Key) -> bool {
    matches!(
        key,
        Key::ShiftLeft | Key::ShiftRight | Key::ControlLeft | Key::ControlRight | Key::AltLeft | Key::AltRight | Key::SuperLeft | Key::SuperRight
    )
}

impl Chord {
    /// The chord of a key press, if a shortcut can use that key.
    pub fn from_event(key: Key, m: Modifiers) -> Option<Self> {
        if !bindable(key) {
            return None;
        }
        // egui sets `command` for ⌘ on macOS and for Ctrl elsewhere.
        let (cmd, ctrl) = if MAC { (m.command || m.mac_cmd, m.ctrl) } else { (m.command || m.ctrl, false) };
        Some(Self::new(key, Mods { cmd, ctrl, alt: m.alt, shift: m.shift }))
    }

    fn new(key: Key, mut mods: Mods) -> Self {
        if shift_is_part_of(key) {
            mods.shift = false;
        }
        if !MAC && mods.ctrl {
            mods.ctrl = false;
            mods.cmd = true;
        }
        Self { key, mods }
    }

    /// A key Vim mode knows: Ctrl and a letter, also on a Mac.
    fn is_vims(self) -> bool {
        let ctrl = if MAC { Mods { ctrl: true, ..NONE } } else { CMD };
        self.mods == ctrl && crate::notes::editor::vim::ctrl_letter(self.key).is_some()
    }

    /// Read a saved key name such as `"Cmd+Shift+N"`.
    pub fn parse(text: &str) -> Option<Self> {
        let mut mods = NONE;
        let mut key = None;
        for part in text.split('+').map(str::trim) {
            if key.is_some() {
                return None; // the key comes last
            }
            match part.to_ascii_lowercase().as_str() {
                "cmd" | "command" | "super" | "meta" | "\u{2318}" => mods.cmd = true,
                "ctrl" | "control" => mods.ctrl = true,
                "alt" | "option" | "opt" => mods.alt = true,
                "shift" => mods.shift = true,
                _ => key = Some(Key::from_name(part).filter(|k| bindable(*k))?),
            }
        }
        Some(Self::new(key?, mods))
    }

    /// The saved form, the same on every platform: `"Cmd+Shift+N"`.
    pub fn to_id(self) -> String {
        let m = self.mods;
        let mut s = String::new();
        for (on, name) in [(m.cmd, "Cmd+"), (m.ctrl, "Ctrl+"), (m.alt, "Alt+"), (m.shift, "Shift+")] {
            if on {
                s.push_str(name);
            }
        }
        s.push_str(self.key.name());
        s
    }

    /// How the chord is shown: "⌘Shift+N" on macOS, "Ctrl+Shift+N" elsewhere.
    /// The bundled fonts have ⌘ but not ⌥ or ⇧, so those are spelled out.
    pub fn label(self) -> String {
        let m = self.mods;
        let mut s = String::new();
        if MAC {
            if m.cmd {
                s.push('\u{2318}');
            }
            for (on, name) in [(m.ctrl, "Ctrl+"), (m.alt, "Option+"), (m.shift, "Shift+")] {
                if on {
                    s.push_str(name);
                }
            }
        } else {
            for (on, name) in [(m.cmd, "Ctrl+"), (m.alt, "Alt+"), (m.shift, "Shift+")] {
                if on {
                    s.push_str(name);
                }
            }
        }
        s.push_str(key_label(self.key));
        s
    }

    /// Pressed in a text field, the chord would type or edit text: it has no
    /// ⌘/Ctrl (on macOS Option types characters too) and isn't a function key.
    pub fn types_text(self) -> bool {
        let m = self.mods;
        !(m.cmd || m.ctrl || (m.alt && !MAC) || is_function_key(self.key))
    }

    /// Lowercase spellings to search by, without spaces or chord separators.
    fn search_forms(self) -> [String; 2] {
        let m = self.mods;
        let key = key_label(self.key).to_lowercase();
        let mut long = String::new();
        let primary = if MAC { "cmd" } else { "ctrl" };
        for (on, name) in [(m.cmd, primary), (m.ctrl, "ctrl"), (m.alt, "alt"), (m.shift, "shift")] {
            if on {
                long.push_str(name);
            }
        }
        long.push_str(&key);
        let short = normalize_query(&self.label());
        [long, short]
    }
}

fn key_label(key: Key) -> &'static str {
    match key {
        Key::ArrowUp => "\u{2191}",
        Key::ArrowDown => "\u{2193}",
        Key::ArrowLeft => "\u{2190}",
        Key::ArrowRight => "\u{2192}",
        Key::Escape => "Esc",
        Key::PageUp => "Page Up",
        Key::PageDown => "Page Down",
        Key::Comma => ",",
        Key::Period => ".",
        Key::Minus => "-",
        Key::Plus => "+",
        Key::Equals => "=",
        Key::Slash => "/",
        Key::Backslash => "\\",
        Key::Semicolon => ";",
        Key::Colon => ":",
        Key::Quote => "'",
        Key::Backtick => "`",
        Key::OpenBracket => "[",
        Key::CloseBracket => "]",
        Key::OpenCurlyBracket => "{",
        Key::CloseCurlyBracket => "}",
        Key::Pipe => "|",
        Key::Questionmark => "?",
        Key::Exclamationmark => "!",
        other => other.name(),
    }
}

/// Lowercase, with ⌘/⌥/⇧ and long modifier names in their short form and
/// without spaces or chord separators, so "Cmd + K", "⌘K" and "command k" agree.
pub fn normalize_query(text: &str) -> String {
    let mut s = text.to_lowercase();
    for (from, to) in [
        ("\u{2318}", "cmd"),
        ("command", "cmd"),
        ("control", "ctrl"),
        ("\u{2325}", "alt"),
        ("option", "alt"),
        ("\u{21e7}", "shift"),
    ] {
        s = s.replace(from, to);
    }
    if !MAC {
        s = s.replace("cmd", "ctrl");
    }
    s.retain(|c| !c.is_whitespace());
    // A trailing plus is the key itself; any earlier plus separates parts.
    let plus_key = s.ends_with('+');
    s.retain(|c| c != '+');
    if plus_key {
        s.push('+');
    }
    s
}

// ---------------------------------------------------------------------------
// Scopes and actions
// ---------------------------------------------------------------------------

/// Where a shortcut works. Scopes nest: the note editor is inside an open
/// note, which is inside the window, and an inner scope wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Scope {
    Anywhere,
    Tasks,
    TaskList,
    Calendar,
    Note,
    Editor,
}

impl Scope {
    pub const ALL: [Self; 6] = [Self::Anywhere, Self::Tasks, Self::TaskList, Self::Calendar, Self::Note, Self::Editor];

    pub fn label(self) -> &'static str {
        match self {
            Self::Anywhere => "Anywhere",
            Self::Tasks => "Tasks",
            Self::TaskList => "Task list",
            Self::Calendar => "Calendar",
            Self::Note => "Open note",
            Self::Editor => "Note editor",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Anywhere => "Anywhere in the window, also while typing.",
            Self::Tasks => "In Tasks, also while typing.",
            Self::TaskList => "In Tasks, when no text field has focus.",
            Self::Calendar => "In Calendar, when no text field has focus.",
            Self::Note => "While a note is open, also while typing in it.",
            Self::Editor => "While typing in a note. These win over the same keys elsewhere.",
        }
    }

    /// Completes "⌘K means Insert link …" for an inner scope.
    fn phrase(self) -> &'static str {
        match self {
            Self::Anywhere => "anywhere",
            Self::Tasks => "in Tasks",
            Self::TaskList => "in the task list",
            Self::Calendar => "in the calendar",
            Self::Note => "while a note is open",
            Self::Editor => "in the note editor",
        }
    }

    fn parent(self) -> Option<Self> {
        match self {
            Self::Anywhere => None,
            Self::Tasks | Self::Calendar | Self::Note => Some(Self::Anywhere),
            Self::TaskList => Some(Self::Tasks),
            Self::Editor => Some(Self::Note),
        }
    }

    fn depth(self) -> u8 {
        self.parent().map_or(0, |p| p.depth() + 1)
    }

    /// `self` is `outer` or lies inside it.
    fn within(self, outer: Self) -> bool {
        self == outer || self.parent().is_some_and(|p| p.within(outer))
    }

    /// Both can be active at the same time.
    fn overlaps(self, other: Self) -> bool {
        self.within(other) || other.within(self)
    }

    /// Shortcuts here work while a text field has focus, so the keys that
    /// edit text must stay with the field.
    fn while_typing(self) -> bool {
        !matches!(self, Self::TaskList | Self::Calendar)
    }
}

/// Something a shortcut can do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    Search,
    NewTask,
    NewNote,
    /// Open a document from any folder.
    OpenFile,
    /// The home pages.
    TasksHome,
    CalendarHome,
    NotesHome,
    /// The note graph, centred on the open note.
    Graph,
    /// Back and forward between the places visited in Notes.
    GoBack,
    GoForward,
    GoToTasks,
    GoToNotes,
    GoToCalendar,
    FocusMode,
    /// Open or close the second pane.
    SplitScreen,
    /// Go to the other pane.
    SwitchPane,
    Settings,
    Help,
    Save,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    View(ViewMode),
    SelectPrevious,
    SelectNext,
    SelectFirst,
    SelectLast,
    RenameTask,
    CompleteTask,
    DeleteTask,
    DuplicateTask,
    MoveTaskUp,
    MoveTaskDown,
    UndoDelete,
    NewEvent,
    DeleteEvent,
    ReadingView,
    FindInNote,
    RenameNote,
    VersionHistory,
    PrintNote,
    /// Draw a picture for the open note.
    InsertDrawing,
    /// Pin the open note to the top of its folder, or unpin it.
    PinNote,
    /// Star the open note, or take its star away.
    StarNote,
    /// Pick up the formatting at the caret or of the selection,
    CopyFormatting,
    /// and give it to the text selected.
    PasteFormatting,
    /// Zoom the note's page, leaving the rest of the window as it is.
    NoteZoomIn,
    NoteZoomOut,
    NoteZoomReset,
    /// A formatting toolbar tool (not the style menu or indenting).
    Format(Tool),
    /// A paragraph style: 0 is body text, 1–6 the heading levels.
    Heading(u8),
}

impl Action {
    /// Every action, in the order Settings and Help list them.
    pub const ALL: &'static [Self] = &[
        Self::Search,
        Self::NewTask,
        Self::NewNote,
        Self::OpenFile,
        Self::TasksHome,
        Self::CalendarHome,
        Self::NotesHome,
        Self::Graph,
        Self::GoBack,
        Self::GoForward,
        Self::GoToTasks,
        Self::GoToNotes,
        Self::GoToCalendar,
        Self::FocusMode,
        Self::SplitScreen,
        Self::SwitchPane,
        Self::Save,
        Self::Settings,
        Self::Help,
        Self::ZoomIn,
        Self::ZoomOut,
        Self::ZoomReset,
        Self::View(ViewMode::List),
        Self::View(ViewMode::Kanban),
        Self::View(ViewMode::Matrix),
        Self::View(ViewMode::Calendar),
        Self::View(ViewMode::Plan),
        Self::SelectPrevious,
        Self::SelectNext,
        Self::SelectFirst,
        Self::SelectLast,
        Self::RenameTask,
        Self::CompleteTask,
        Self::DeleteTask,
        Self::DuplicateTask,
        Self::MoveTaskUp,
        Self::MoveTaskDown,
        Self::UndoDelete,
        Self::NewEvent,
        Self::DeleteEvent,
        Self::ReadingView,
        Self::FindInNote,
        Self::RenameNote,
        Self::VersionHistory,
        Self::PrintNote,
        Self::InsertDrawing,
        Self::PinNote,
        Self::StarNote,
        Self::NoteZoomIn,
        Self::NoteZoomOut,
        Self::NoteZoomReset,
        Self::Format(Tool::Bold),
        Self::Format(Tool::Italic),
        Self::Format(Tool::Strikethrough),
        Self::Format(Tool::Highlight),
        Self::Format(Tool::Code),
        Self::Format(Tool::ClearFormatting),
        Self::CopyFormatting,
        Self::PasteFormatting,
        Self::Format(Tool::Link),
        Self::Heading(0),
        Self::Heading(1),
        Self::Heading(2),
        Self::Heading(3),
        Self::Heading(4),
        Self::Heading(5),
        Self::Heading(6),
        Self::Format(Tool::Bullets),
        Self::Format(Tool::Numbers),
        Self::Format(Tool::Checklist),
        Self::Format(Tool::Quote),
        Self::Format(Tool::Table),
        Self::Format(Tool::CodeBlock),
        Self::Format(Tool::Divider),
        Self::Format(Tool::Date),
        Self::Format(Tool::Time),
        Self::Format(Tool::Sort),
        Self::Format(Tool::Comment),
        Self::Format(Tool::Math),
    ];

    /// The id saved in `settings.json`. Never change one: saved choices use it.
    pub fn id(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::NewTask => "new_task",
            Self::NewNote => "new_note",
            Self::OpenFile => "open_file",
            Self::TasksHome => "tasks_home",
            Self::CalendarHome => "calendar_home",
            Self::NotesHome => "notes_home",
            Self::Graph => "note_graph",
            Self::GoBack => "go_back",
            Self::GoForward => "go_forward",
            Self::GoToTasks => "go_to_tasks",
            Self::GoToNotes => "go_to_notes",
            Self::GoToCalendar => "go_to_calendar",
            Self::NewEvent => "new_event",
            Self::DeleteEvent => "delete_event",
            Self::FocusMode => "focus_mode",
            Self::SplitScreen => "split_screen",
            Self::SwitchPane => "switch_pane",
            Self::Settings => "settings",
            Self::Help => "shortcuts_help",
            Self::Save => "save",
            Self::ZoomIn => "zoom_in",
            Self::ZoomOut => "zoom_out",
            Self::ZoomReset => "zoom_reset",
            Self::View(ViewMode::List) => "view_list",
            Self::View(ViewMode::Kanban) => "view_board",
            Self::View(ViewMode::Matrix) => "view_matrix",
            Self::View(ViewMode::Calendar) => "view_calendar",
            Self::View(ViewMode::Plan) => "view_plan",
            Self::SelectPrevious => "select_previous_task",
            Self::SelectNext => "select_next_task",
            Self::SelectFirst => "select_first_task",
            Self::SelectLast => "select_last_task",
            Self::RenameTask => "rename_task",
            Self::CompleteTask => "complete_task",
            Self::DeleteTask => "delete_task",
            Self::DuplicateTask => "duplicate_task",
            Self::MoveTaskUp => "move_task_up",
            Self::MoveTaskDown => "move_task_down",
            Self::UndoDelete => "undo_delete",
            Self::ReadingView => "reading_view",
            Self::FindInNote => "find_in_note",
            Self::RenameNote => "rename_note",
            Self::VersionHistory => "version_history",
            Self::PrintNote => "print_note",
            Self::InsertDrawing => "insert_drawing",
            Self::PinNote => "pin_note",
            Self::StarNote => "star_note",
            Self::CopyFormatting => "copy_formatting",
            Self::PasteFormatting => "paste_formatting",
            Self::NoteZoomIn => "note_zoom_in",
            Self::NoteZoomOut => "note_zoom_out",
            Self::NoteZoomReset => "note_zoom_reset",
            Self::Format(tool) => match tool {
                Tool::Bold => "bold",
                Tool::Italic => "italic",
                Tool::Strikethrough => "strikethrough",
                Tool::Highlight => "highlight",
                Tool::Code => "inline_code",
                Tool::ClearFormatting => "clear_formatting",
                Tool::Link => "insert_link",
                Tool::Bullets => "bulleted_list",
                Tool::Numbers => "numbered_list",
                Tool::Checklist => "checklist",
                Tool::Quote => "quote",
                Tool::Table => "insert_table",
                Tool::CodeBlock => "insert_code_block",
                Tool::Divider => "insert_divider",
                Tool::Date => "insert_date",
                Tool::Time => "insert_time",
                Tool::Sort => "sort_lines",
                Tool::Comment => "toggle_comment",
                Tool::Math => "inline_math",
                Tool::Style | Tool::Indent | Tool::Outdent | Tool::Case | Tool::Painter | Tool::Drawing => "",
            },
            Self::Heading(level) => match level {
                0 => "normal_text",
                1 => "heading_1",
                2 => "heading_2",
                3 => "heading_3",
                4 => "heading_4",
                5 => "heading_5",
                _ => "heading_6",
            },
        }
    }

    #[cfg(test)]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|a| a.id() == id)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Search => "Search and commands",
            Self::NewTask => "New task",
            Self::NewNote => "New note",
            Self::OpenFile => "Open file\u{2026}",
            Self::TasksHome => "Tasks home",
            Self::CalendarHome => "Calendar home",
            Self::NotesHome => "Notes home",
            Self::Graph => "Note graph",
            Self::GoBack => "Back (in Notes)",
            Self::GoForward => "Forward (in Notes)",
            Self::GoToTasks => "Go to Tasks",
            Self::GoToNotes => "Go to Notes",
            Self::GoToCalendar => "Go to Calendar",
            Self::NewEvent => "New event",
            Self::DeleteEvent => "Delete selected event",
            Self::FocusMode => "Focus mode (hide sidebar)",
            Self::SplitScreen => "Split screen",
            Self::SwitchPane => "Go to the other pane",
            Self::Settings => "Settings",
            Self::Help => "Keyboard shortcuts",
            Self::Save => "Save now",
            Self::ZoomIn => "Zoom in",
            Self::ZoomOut => "Zoom out",
            Self::ZoomReset => "Actual size",
            Self::View(ViewMode::List) => "List view",
            Self::View(ViewMode::Kanban) => "Board view",
            Self::View(ViewMode::Matrix) => "Matrix view",
            Self::View(ViewMode::Calendar) => "Calendar view",
            Self::View(ViewMode::Plan) => "Plan view",
            Self::SelectPrevious => "Select previous task",
            Self::SelectNext => "Select next task",
            Self::SelectFirst => "Select first task",
            Self::SelectLast => "Select last task",
            Self::RenameTask => "Rename selected task",
            Self::CompleteTask => "Complete selected task",
            Self::DeleteTask => "Delete selected task",
            Self::DuplicateTask => "Duplicate selected task",
            Self::MoveTaskUp => "Move selected task up",
            Self::MoveTaskDown => "Move selected task down",
            Self::UndoDelete => "Undo delete",
            Self::ReadingView => "Reading view",
            Self::FindInNote => "Find and replace",
            Self::RenameNote => "Rename note",
            Self::VersionHistory => "Version history",
            Self::PrintNote => "Print note",
            Self::InsertDrawing => "New drawing",
            Self::PinNote => "Pin or unpin note",
            Self::StarNote => "Star or unstar note",
            Self::CopyFormatting => "Copy formatting",
            Self::PasteFormatting => "Paste formatting",
            Self::NoteZoomIn => "Zoom in on the note",
            Self::NoteZoomOut => "Zoom out of the note",
            Self::NoteZoomReset => "Show the note at 100%",
            Self::Format(tool) => match tool {
                Tool::Link => "Insert link",
                Tool::Table => "Insert table",
                Tool::CodeBlock => "Insert code block",
                Tool::Divider => "Insert divider",
                Tool::Date => "Insert today's date",
                Tool::Time => "Insert the current time",
                Tool::Comment => "Comment or uncomment lines",
                Tool::Math => "Insert equation",
                other => crate::customize::LayoutItem::label(other),
            },
            Self::Heading(level) => match level {
                0 => "Normal text",
                1 => "Title (heading 1)",
                2 => "Heading (heading 2)",
                3 => "Subheading (heading 3)",
                4 => "Heading 4",
                5 => "Heading 5",
                _ => "Heading 6",
            },
        }
    }

    /// Extra words to find the action by.
    fn keywords(self) -> &'static str {
        match self {
            Self::Search => "palette find command open go",
            Self::NewTask => "add create quick todo",
            Self::NewNote => "add create page document markdown",
            Self::OpenFile => "document load folder outside edit anywhere",
            Self::TasksHome => "overview today week lists start",
            Self::CalendarHome => "overview agenda today week start",
            Self::NotesHome => "all recent pinned starred notebooks overview start",
            Self::Graph => "map links connections backlinks network web mind brain",
            Self::GoBack | Self::GoForward => "previous next history navigate return",
            Self::GoToTasks | Self::GoToNotes => "section switch",
            Self::GoToCalendar => "section switch schedule week month",
            Self::NewEvent => "add create class appointment meeting",
            Self::DeleteEvent => "remove trash occurrence",
            Self::FocusMode => "zen distraction free sidebar",
            Self::SplitScreen => "side by side two panes beside half divide window close",
            Self::SwitchPane => "split screen side next half focus",
            Self::Settings => "preferences options",
            Self::Help => "help cheat sheet keys hotkeys",
            Self::Save => "write disk",
            Self::ZoomIn | Self::ZoomOut | Self::ZoomReset => "zoom scale bigger smaller reset 100",
            Self::View(_) => "layout switch kanban eisenhower",
            Self::SelectPrevious | Self::SelectNext | Self::SelectFirst | Self::SelectLast => "move navigate arrow up down home end",
            Self::RenameTask => "edit title",
            Self::CompleteTask => "done check finish toggle",
            Self::DeleteTask => "remove trash",
            Self::DuplicateTask => "copy",
            Self::MoveTaskUp | Self::MoveTaskDown => "reorder order",
            Self::UndoDelete => "restore",
            Self::ReadingView => "preview read render",
            Self::FindInNote => "search replace",
            Self::RenameNote => "title name",
            Self::VersionHistory => "versions earlier previous restore revisions changes",
            Self::PrintNote => "printer paper pdf save export",
            Self::InsertDrawing => "draw sketch pen canvas picture insert",
            Self::PinNote => "top keep first sidebar",
            Self::StarNote => "starred favorite favourite bookmark sidebar",
            Self::CopyFormatting | Self::PasteFormatting => "format painter style look apply",
            Self::Format(Tool::ClearFormatting) => "format toolbar remove plain unformat reset",
            Self::NoteZoomIn | Self::NoteZoomOut | Self::NoteZoomReset => "document page zoom scale bigger smaller larger reset actual size",
            Self::Format(Tool::Comment) => "format toolbar code latex comment out",
            Self::Format(Tool::Sort) => "format toolbar order alphabetical lines",
            Self::Format(_) => "format formatting toolbar",
            Self::Heading(_) => "style paragraph heading title",
        }
    }

    pub fn scope(self) -> Scope {
        match self {
            Self::Search
            | Self::NewTask
            | Self::NewNote
            | Self::OpenFile
            | Self::TasksHome
            | Self::CalendarHome
            | Self::NotesHome
            | Self::Graph
            | Self::GoBack
            | Self::GoForward
            | Self::GoToTasks
            | Self::GoToNotes
            | Self::GoToCalendar
            | Self::FocusMode
            | Self::SplitScreen
            | Self::SwitchPane
            | Self::Settings
            | Self::Help
            | Self::Save
            | Self::ZoomIn
            | Self::ZoomOut
            | Self::ZoomReset => Scope::Anywhere,
            Self::View(_) => Scope::Tasks,
            Self::SelectPrevious
            | Self::SelectNext
            | Self::SelectFirst
            | Self::SelectLast
            | Self::RenameTask
            | Self::CompleteTask
            | Self::DeleteTask
            | Self::DuplicateTask
            | Self::MoveTaskUp
            | Self::MoveTaskDown
            | Self::UndoDelete => Scope::TaskList,
            Self::NewEvent | Self::DeleteEvent => Scope::Calendar,
            Self::ReadingView
            | Self::FindInNote
            | Self::RenameNote
            | Self::VersionHistory
            | Self::PrintNote
            | Self::InsertDrawing
            | Self::PinNote
            | Self::StarNote
            | Self::NoteZoomIn
            | Self::NoteZoomOut
            | Self::NoteZoomReset => Scope::Note,
            Self::CopyFormatting | Self::PasteFormatting | Self::Format(_) | Self::Heading(_) => Scope::Editor,
        }
    }

    /// Works while the Settings window is open.
    pub fn works_in_settings(self) -> bool {
        matches!(self, Self::Settings | Self::Help | Self::Save | Self::ZoomIn | Self::ZoomOut | Self::ZoomReset)
    }

    /// Belongs to the Tasks, Calendar or Notes section, so it is left out
    /// while that section is turned off.
    pub fn section(self) -> Option<crate::state::Section> {
        use crate::state::Section;
        match self {
            Self::NewTask | Self::GoToTasks | Self::TasksHome => Some(Section::Tasks),
            Self::NewNote | Self::OpenFile | Self::GoToNotes | Self::NotesHome | Self::Graph | Self::GoBack | Self::GoForward => Some(Section::Notes),
            Self::GoToCalendar | Self::CalendarHome => Some(Section::Calendar),
            _ => match self.scope() {
                Scope::Tasks | Scope::TaskList => Some(Section::Tasks),
                Scope::Calendar => Some(Section::Calendar),
                Scope::Note | Scope::Editor => Some(Section::Notes),
                Scope::Anywhere => None,
            },
        }
    }

    /// Whether its default keys came in a version after shortcuts could be
    /// chosen, on keys that were free until then.
    fn came_later(self) -> bool {
        matches!(self, Self::Format(Tool::ClearFormatting) | Self::CopyFormatting | Self::PasteFormatting | Self::SplitScreen | Self::SwitchPane)
    }

    /// The action whose keys this one has, also when they were changed, until
    /// it is given keys of its own: while a note is open the zoom keys zoom
    /// it, elsewhere everything.
    pub fn follows(self) -> Option<Self> {
        match self {
            Self::NoteZoomIn => Some(Self::ZoomIn),
            Self::NoteZoomOut => Some(Self::ZoomOut),
            Self::NoteZoomReset => Some(Self::ZoomReset),
            _ => None,
        }
    }

    pub fn defaults(self) -> &'static [Chord] {
        match self {
            Self::Search => &[ch!(CMD, K), ch!(CMD, P), ch!(NONE, Slash)],
            Self::NewTask => &[ch!(CMD, N)],
            Self::NewNote => &[ch!(CMD_SHIFT, N)],
            Self::OpenFile => &[ch!(CMD, O)],
            Self::TasksHome | Self::CalendarHome | Self::NotesHome => &[],
            Self::Graph => &[ch!(CMD_SHIFT, G)],
            // As in browsers: ⌘[ and ⌘] on macOS (Option+arrows move by word
            // there), Alt+arrows elsewhere.
            Self::GoBack => if MAC { &[ch!(CMD, OpenBracket)] } else { &[ch!(ALT, ArrowLeft)] },
            Self::GoForward => if MAC { &[ch!(CMD, CloseBracket)] } else { &[ch!(ALT, ArrowRight)] },
            Self::GoToTasks => &[ch!(CMD_SHIFT, T)],
            Self::GoToNotes => &[ch!(CMD_SHIFT, E)],
            // ⌘⇧C can't be used: ⌘C copies.
            Self::GoToCalendar => &[ch!(CMD_SHIFT, D)],
            Self::NewEvent => &[ch!(CMD, N)],
            Self::DeleteEvent => &[ch!(NONE, Delete), ch!(NONE, Backspace)],
            Self::FocusMode => &[ch!(CMD_SHIFT, F)],
            // Keyboards differ in what Shift makes of the backslash key.
            Self::SplitScreen => &[ch!(CMD, Pipe), ch!(CMD_SHIFT, Backslash)],
            Self::SwitchPane => &[ch!(NONE, F6)],
            Self::Settings => &[ch!(CMD, Comma)],
            Self::Help => &[ch!(NONE, F1)],
            Self::Save => &[ch!(CMD, S)],
            Self::ZoomIn => &[ch!(CMD, Plus), ch!(CMD, Equals)],
            Self::ZoomOut => &[ch!(CMD, Minus)],
            Self::ZoomReset => &[ch!(CMD, Num0)],
            Self::View(ViewMode::List) => &[ch!(CMD, Num1)],
            Self::View(ViewMode::Kanban) => &[ch!(CMD, Num2)],
            Self::View(ViewMode::Matrix) => &[ch!(CMD, Num3)],
            Self::View(ViewMode::Calendar) => &[ch!(CMD, Num4)],
            Self::View(ViewMode::Plan) => &[ch!(CMD, Num5)],
            Self::SelectPrevious => &[ch!(NONE, ArrowUp)],
            Self::SelectNext => &[ch!(NONE, ArrowDown)],
            Self::SelectFirst => &[ch!(NONE, Home)],
            Self::SelectLast => &[ch!(NONE, End)],
            Self::RenameTask => &[ch!(NONE, Enter)],
            Self::CompleteTask => &[ch!(NONE, Space)],
            Self::DeleteTask => &[ch!(NONE, Delete), ch!(NONE, Backspace)],
            Self::DuplicateTask => &[ch!(CMD, D)],
            Self::MoveTaskUp => &[ch!(ALT, ArrowUp)],
            Self::MoveTaskDown => &[ch!(ALT, ArrowDown)],
            Self::UndoDelete => &[ch!(CMD, Z)],
            Self::ReadingView => &[ch!(CMD_SHIFT, P)],
            Self::FindInNote => &[ch!(CMD, F)],
            Self::RenameNote => &[ch!(NONE, F2)],
            Self::VersionHistory => &[ch!(CMD_ALT_SHIFT, H)],
            // While a note is open ⌘P prints it; elsewhere it searches.
            Self::PrintNote => &[ch!(CMD, P)],
            // For the person to choose, in Settings > Shortcuts.
            Self::PinNote | Self::StarNote | Self::InsertDrawing => &[],
            Self::CopyFormatting => &[ch!(CMD_ALT, C)],
            Self::PasteFormatting => &[ch!(CMD_ALT, V)],
            Self::NoteZoomIn | Self::NoteZoomOut | Self::NoteZoomReset => self.follows().map_or(&[], Self::defaults),
            Self::Format(tool) => match tool {
                Tool::Bold => &[ch!(CMD, B)],
                Tool::Italic => &[ch!(CMD, I)],
                Tool::Strikethrough => &[ch!(CMD_SHIFT, S)],
                Tool::Highlight => &[ch!(CMD_SHIFT, H)],
                Tool::Code => &[ch!(CMD, E)],
                Tool::ClearFormatting => &[ch!(CMD, Backslash)],
                Tool::Link => &[ch!(CMD, K)],
                Tool::Numbers => &[ch!(CMD_SHIFT, Num7)],
                Tool::Bullets => &[ch!(CMD_SHIFT, Num8)],
                Tool::Checklist => &[ch!(CMD_SHIFT, Num9)],
                Tool::Comment => &[ch!(CMD, Slash)],
                _ => &[],
            },
            Self::Heading(level) => match level {
                0 => &[ch!(CMD_ALT, Num0)],
                1 => &[ch!(CMD_ALT, Num1)],
                2 => &[ch!(CMD_ALT, Num2)],
                3 => &[ch!(CMD_ALT, Num3)],
                4 => &[ch!(CMD_ALT, Num4)],
                5 => &[ch!(CMD_ALT, Num5)],
                _ => &[ch!(CMD_ALT, Num6)],
            },
        }
    }

    /// Whether `query` (already [`normalize_query`]d) finds this action.
    fn matches(self, query: &str, keys: &[Chord]) -> bool {
        if query.is_empty() {
            return true;
        }
        let words = normalize_query(&format!("{} {} {}", self.label(), self.scope().label(), self.keywords()));
        words.contains(query) || keys.iter().any(|k| k.search_forms().iter().any(|f| f.contains(query)))
    }
}

/// Why `chord` can't be a shortcut in `scope`, if it can't.
pub fn refusal(chord: Chord, scope: Scope) -> Option<String> {
    let m = chord.mods;
    let label = chord.label();
    let only_cmd = m.cmd && !m.ctrl && !m.alt && !m.shift;
    let reason = match chord.key {
        Key::Escape => "Esc closes and cancels, so it can't be a shortcut.".to_owned(),
        Key::Tab if !(m.cmd || m.ctrl || m.alt) => "Tab moves between controls and indents list items.".to_owned(),
        // With Alt they are free (see `clipboard::free_alt_keys`).
        Key::X | Key::C | Key::V if m.cmd && !m.alt => format!("{label} cuts, copies or pastes."),
        Key::Q if m.cmd && !m.ctrl => format!("{label} quits Magnetite."),
        Key::H if MAC && m.cmd && !m.ctrl && !m.shift => format!("{label} hides apps in macOS."),
        Key::Space if MAC && m.cmd => format!("{label} belongs to macOS."),
        Key::Tab if MAC && m.cmd || !MAC && m.alt && !m.cmd => format!("{label} switches between apps."),
        Key::F4 if !MAC && m.alt && !m.cmd => format!("{label} closes the window."),
        Key::A if scope.while_typing() && only_cmd => format!("{label} selects all text."),
        Key::Z if scope.while_typing() && m.cmd && !m.ctrl && !m.alt => format!("{label} undoes or redoes typing."),
        Key::Y if !MAC && scope.while_typing() && only_cmd => format!("{label} redoes typing."),
        _ if scope == Scope::Editor && chord.types_text() => {
            let keys = if MAC { "\u{2318} or Ctrl" } else { "Ctrl or Alt" };
            format!("In the note editor, {label} types text. Add {keys}.")
        }
        _ => return None,
    };
    Some(reason)
}

// ---------------------------------------------------------------------------
// The keymap
// ---------------------------------------------------------------------------

/// Which scopes are active this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Active {
    /// Shortcuts work at all (no modal dialog owns the keyboard).
    pub window: bool,
    pub tasks: bool,
    pub task_list: bool,
    /// App task actions also work in the other task views.
    pub task_actions: bool,
    /// The Calendar section, with no text field focused and no dialog open.
    pub calendar: bool,
    pub note: bool,
    pub editor: bool,
    /// Tools the open document's format doesn't have: their keys keep the
    /// meaning they have outside the editor.
    pub editor_unavailable: ToolSet,
    /// Drawing is off, or the open document can't hold one: likewise.
    pub drawing_unavailable: bool,
    /// A text field or other control has keyboard focus.
    pub typing: bool,
    /// Vim mode has its Ctrl keys before any shortcut.
    pub vim: bool,
}

impl Active {
    fn has(self, action: Action) -> bool {
        self.window
            && match action.scope() {
                Scope::Anywhere => true,
                Scope::Tasks => self.tasks,
                Scope::TaskList => self.task_list || (self.task_actions
                    && matches!(action, Action::CompleteTask | Action::DeleteTask | Action::UndoDelete)),
                Scope::Calendar => self.calendar,
                Scope::Note => self.note && !(self.drawing_unavailable && action == Action::InsertDrawing),
                Scope::Editor => {
                    self.editor
                        && match action {
                            Action::Format(tool) => !self.editor_unavailable.contains(tool),
                            Action::Heading(_) => !self.editor_unavailable.contains(Tool::Style),
                            Action::CopyFormatting | Action::PasteFormatting => !self.editor_unavailable.contains(Tool::Painter),
                            _ => true,
                        }
                }
            }
    }
}

/// The keys of every action: the saved choices over the defaults.
#[derive(Clone, Debug, PartialEq)]
pub struct Keymap {
    /// In [`Action::ALL`] order.
    keys: Vec<(Action, Vec<Chord>)>,
    /// The saved choices this was built from.
    source: BTreeMap<String, Vec<String>>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::new(&BTreeMap::new())
    }
}

impl Keymap {
    pub fn new(saved: &BTreeMap<String, Vec<String>>) -> Self {
        let keys = Action::ALL.iter().map(|&action| (action, chosen_keys(saved, action))).collect();
        Self { keys, source: saved.clone() }
    }

    /// Built from these saved choices.
    pub fn is_for(&self, saved: &BTreeMap<String, Vec<String>>) -> bool {
        self.source == *saved
    }

    pub fn keys(&self, action: Action) -> &[Chord] {
        self.keys.iter().find(|(a, _)| *a == action).map_or(&[], |(_, k)| k.as_slice())
    }

    /// The keys `action` goes back to when its own are given up.
    pub fn starting_keys(&self, action: Action) -> Vec<Chord> {
        starting_keys(&self.source, action)
    }

    /// The first shortcut of `action` as shown, or an empty string.
    pub fn hint(&self, action: Action) -> String {
        self.keys(action).first().map(|c| c.label()).unwrap_or_default()
    }

    /// `"{text}  {shortcut}"`, or just `text` without a shortcut.
    pub fn tip(&self, text: &str, action: Action) -> String {
        match self.keys(action).first() {
            Some(chord) => format!("{text}  {}", chord.label()),
            None => text.to_owned(),
        }
    }

    /// The action `chord` triggers now: the innermost active scope wins, and
    /// keys that type text wait until no text field has focus.
    pub fn resolve(&self, chord: Chord, active: Active) -> Option<Action> {
        if active.typing && chord.types_text() || active.vim && chord.is_vims() {
            return None;
        }
        let mut best: Option<Action> = None;
        for (action, keys) in &self.keys {
            let scope = action.scope();
            if !active.has(*action) || !keys.contains(&chord) {
                continue;
            }
            if best.is_none_or(|b| scope.depth() > b.scope().depth()) {
                best = Some(*action);
            }
        }
        best
    }

    /// The first key press among `events` that triggers an action `wants`
    /// accepts, with its index. Presses egui marks as repeats count too: egui
    /// marks any press of a key it never saw released, and on macOS a release
    /// can go missing while ⌘ is held, so the next real press looks repeated.
    pub fn find(&self, events: &[egui::Event], active: Active, wants: impl Fn(Action) -> bool) -> Option<(usize, Action)> {
        events.iter().enumerate().find_map(|(i, event)| {
            let egui::Event::Key { key, pressed: true, modifiers, .. } = *event else { return None };
            let action = self.resolve(Chord::from_event(key, modifiers)?, active)?;
            wants(action).then_some((i, action))
        })
    }

    /// Like [`Self::find`], removing the key press so nothing else sees it.
    pub fn take(&self, input: &mut egui::InputState, active: Active, wants: impl Fn(Action) -> bool) -> Option<Action> {
        let (index, action) = self.find(&input.events, active, wants)?;
        remove_press(&mut input.events, index);
        Some(action)
    }

    /// Take out the presses of `action`'s keys that do nothing now, so the
    /// text field doesn't give them a meaning of its own.
    pub fn drop_unused(&self, input: &mut egui::InputState, active: Active, action: Action) {
        let keys = self.keys(action);
        input.events.retain(|event| {
            let egui::Event::Key { key, pressed: true, modifiers, .. } = *event else { return true };
            Chord::from_event(key, modifiers).is_none_or(|chord| {
                !keys.contains(&chord) || active.vim && chord.is_vims() || active.typing && chord.types_text() || self.resolve(chord, active).is_some()
            })
        });
    }

    /// Whether `chord` is a shortcut of any action in one of `scopes`.
    pub fn binds(&self, chord: Chord, scopes: &[Scope]) -> bool {
        self.keys.iter().any(|(a, keys)| scopes.contains(&a.scope()) && keys.contains(&chord))
    }

    /// Other actions of the same scope that share a shortcut with `action`.
    pub fn conflicts(&self, action: Action) -> Vec<(Chord, Action)> {
        self.sharing(action, |a, b| a == b)
    }

    /// Actions of an inner or outer scope that share a shortcut with `action`:
    /// the same keys, meaning different things in different places.
    pub fn overlaps(&self, action: Action) -> Vec<(Chord, Action)> {
        self.sharing(action, |a, b| a != b && a.overlaps(b))
    }

    fn sharing(&self, action: Action, scopes: impl Fn(Scope, Scope) -> bool) -> Vec<(Chord, Action)> {
        let mut out = Vec::new();
        for &chord in self.keys(action) {
            for (other, keys) in &self.keys {
                if *other != action && scopes(action.scope(), other.scope()) && keys.contains(&chord) {
                    out.push((chord, *other));
                }
            }
        }
        out
    }

    /// Actions that conflict with another action.
    pub fn conflicted(&self) -> Vec<Action> {
        Action::ALL.iter().copied().filter(|a| !self.conflicts(*a).is_empty()).collect()
    }

    /// The actions that `query` finds, in order.
    pub fn search(&self, query: &str) -> Vec<Action> {
        let query = normalize_query(query);
        self.keys.iter().filter(|(a, keys)| a.matches(&query, keys)).map(|(a, _)| *a).collect()
    }
}

/// Remove the key press at `index`, with the text it typed if it is a key
/// that types (such as N alone): egui reports that text as a separate event
/// right after the key, and a field the shortcut focuses would receive it.
pub fn remove_press(events: &mut Vec<egui::Event>, index: usize) {
    let types_text = matches!(events.get(index), Some(egui::Event::Key { key, modifiers, .. })
        if Chord::from_event(*key, *modifiers).is_some_and(|chord| {
            // egui-winit can emit text for Alt on any platform. Non-Mac Alt
            // bindings still work in fields, so discard their text here.
            let m = chord.mods;
            chord.types_text() || (m.alt && !m.cmd && !m.ctrl)
        }));
    events.remove(index);
    if !types_text {
        return;
    }
    // The text follows its key, before the next key press.
    let text = events[index..]
        .iter()
        .take_while(|e| !matches!(e, egui::Event::Key { pressed: true, .. }))
        .position(|e| matches!(e, egui::Event::Text(_)));
    if let Some(offset) = text {
        events.remove(index + offset);
    }
}

/// A sentence about a shortcut shared with an action in another scope.
pub fn overlap_note(action: Action, chord: Chord, other: Action) -> String {
    if other.scope().within(action.scope()) {
        format!("{} means {} {}.", chord.label(), other.label(), other.scope().phrase())
    } else {
        format!("{} means {} elsewhere.", chord.label(), other.label())
    }
}

/// The keys `action` has with these saved choices.
fn chosen_keys(saved: &BTreeMap<String, Vec<String>>, action: Action) -> Vec<Chord> {
    let Some(names) = saved.get(action.id()) else { return starting_keys(saved, action) };
    let mut keys: Vec<Chord> = Vec::with_capacity(names.len());
    for chord in names.iter().filter_map(|n| Chord::parse(n)) {
        if !keys.contains(&chord) && refusal(chord, action.scope()).is_none() {
            keys.push(chord);
        }
    }
    // Only an empty list clears a shortcut. A list with no usable keys
    // (unreadable or refused) counts as none saved.
    if keys.is_empty() && !names.is_empty() {
        return starting_keys(saved, action);
    }
    keys
}

/// The keys `action` has until it is given its own.
fn starting_keys(saved: &BTreeMap<String, Vec<String>>, action: Action) -> Vec<Chord> {
    if let Some(other) = action.follows() {
        return chosen_keys(saved, other);
    }
    let mut keys = action.defaults().to_vec();
    // A default newer than the user's own choice yields to it.
    if action.came_later() {
        let near = || Action::ALL.iter().filter(|&&a| a != action && a.scope().overlaps(action.scope()));
        let given = |chord| near().filter_map(|a| saved.get(a.id())).flatten().any(|n| Chord::parse(n) == Some(chord));
        keys.retain(|&chord| !given(chord));
    }
    keys
}

/// Save `keys` as the shortcuts of `action`. Keys equal to the ones it
/// starts with are saved as no entry at all, so a later change of those
/// reaches it.
pub fn set_keys(saved: &mut BTreeMap<String, Vec<String>>, action: Action, keys: &[Chord]) {
    if keys == starting_keys(saved, action) {
        saved.remove(action.id());
    } else {
        saved.insert(action.id().to_owned(), keys.iter().map(|c| c.to_id()).collect());
    }
}

/// A shortcut being typed in Settings: which action, and which of its keys it
/// replaces (`None` adds one).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recording {
    pub action: Action,
    pub replace: Option<usize>,
    /// Why the last keys typed weren't accepted.
    pub message: Option<String>,
}

/// What typing `chord` while recording does to the saved choices.
pub fn record(saved: &mut BTreeMap<String, Vec<String>>, keymap: &Keymap, rec: &Recording, chord: Chord) -> Result<(), String> {
    let action = rec.action;
    if let Some(reason) = refusal(chord, action.scope()) {
        return Err(reason);
    }
    let mut keys = keymap.keys(action).to_vec();
    match rec.replace.filter(|i| *i < keys.len()) {
        Some(i) => {
            keys[i] = chord;
            let mut seen = Vec::with_capacity(keys.len());
            keys.retain(|k| {
                let first = !seen.contains(k);
                seen.push(*k);
                first
            });
        }
        None if keys.contains(&chord) => return Err(format!("{} is already a shortcut for {}.", chord.label(), action.label())),
        None => keys.push(chord),
    }
    set_keys(saved, action, &keys);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(text: &str) -> Chord {
        Chord::parse(text).unwrap_or_else(|| panic!("{text:?} should parse"))
    }

    fn typing() -> Active {
        Active { window: true, typing: true, ..Default::default() }
    }

    #[test]
    fn key_names_round_trip_and_unknown_names_are_skipped() {
        for action in Action::ALL {
            assert!(!action.id().is_empty(), "{action:?} needs an id");
            assert_eq!(Action::from_id(action.id()), Some(*action));
            for &c in action.defaults() {
                assert_eq!(Chord::parse(&c.to_id()), Some(c), "{c:?}");
            }
        }
        assert_eq!(chord("cmd + shift + n"), Chord { key: Key::N, mods: CMD_SHIFT });
        assert_eq!(chord("Option+Up"), Chord { key: Key::ArrowUp, mods: ALT });
        // Shift is part of +, so ⌘Shift++ and ⌘+ are the same keys.
        assert_eq!(chord("Cmd+Shift+Plus"), chord("Cmd+Plus"));
        for bad in ["", "Cmd+", "Cmd+Sparkles", "K+Cmd", "Shift", "Cmd+ShiftLeft"] {
            assert_eq!(Chord::parse(bad), None, "{bad:?}");
        }
        let mut saved = BTreeMap::new();
        saved.insert("new_note".to_owned(), vec!["Cmd+Sparkles".to_owned()]);
        assert_eq!(Keymap::new(&saved).keys(Action::NewNote), Action::NewNote.defaults());
        // Readable but refused keys leave nothing usable either: keep the defaults.
        saved.insert("new_note".to_owned(), vec!["Cmd+Q".to_owned(), "Escape".to_owned()]);
        assert_eq!(Keymap::new(&saved).keys(Action::NewNote), Action::NewNote.defaults());
        saved.insert("new_note".to_owned(), vec!["Cmd+Q".to_owned(), "F6".to_owned()]);
        assert_eq!(Keymap::new(&saved).keys(Action::NewNote), [chord("F6")]);
        saved.insert("new_note".to_owned(), vec![]);
        assert_eq!(Keymap::new(&saved).keys(Action::NewNote), [], "an empty list clears the shortcut");
        saved.insert("new_note".to_owned(), vec!["Cmd+Sparkles".to_owned(), "F6".to_owned(), "F6".to_owned()]);
        saved.insert("from_a_newer_version".to_owned(), vec!["F7".to_owned()]);
        let keymap = Keymap::new(&saved);
        assert_eq!(keymap.keys(Action::NewNote), [chord("F6")]);
        assert_eq!(keymap.keys(Action::NewTask), Action::NewTask.defaults());
    }

    #[test]
    fn labels_follow_the_platform() {
        let label = chord("Cmd+Shift+N").label();
        if MAC {
            assert_eq!(label, "\u{2318}Shift+N");
            assert_eq!(chord("Cmd+Alt+1").label(), "\u{2318}Option+1");
            assert_eq!(chord("Ctrl+K").label(), "Ctrl+K");
        } else {
            assert_eq!(label, "Ctrl+Shift+N");
            assert_eq!(chord("Cmd+Alt+1").label(), "Ctrl+Alt+1");
            // Off macOS, Ctrl is the command key.
            assert_eq!(chord("Ctrl+K"), chord("Cmd+K"));
        }
        assert_eq!(chord("Alt+Up").label(), if MAC { "Option+\u{2191}" } else { "Alt+\u{2191}" });
    }

    #[test]
    fn vim_has_its_control_keys_first() {
        let keymap = Keymap::default();
        let ctrl = |key| Chord::from_event(key, if MAC { Modifiers::CTRL } else { Modifiers::COMMAND | Modifiers::CTRL }).unwrap();
        let active = Active { window: true, note: true, editor: true, typing: true, ..Default::default() };
        let vim = Active { vim: true, ..active };
        if !MAC {
            assert_eq!(keymap.resolve(ctrl(Key::N), active), Some(Action::NewTask));
        }
        for key in [Key::B, Key::E, Key::F, Key::N, Key::P] {
            assert_eq!(keymap.resolve(ctrl(key), vim), None, "{key:?}");
        }
        // Others stay, and so do these with another key held.
        for (key, action) in [(Key::S, Action::Save), (Key::K, Action::Format(Tool::Link))] {
            assert_eq!(keymap.resolve(Chord::from_event(key, Modifiers::COMMAND).unwrap(), vim), Some(action));
        }
        let shift = Chord::from_event(Key::P, Modifiers::COMMAND | Modifiers::SHIFT).unwrap();
        assert_eq!(keymap.resolve(shift, vim), Some(Action::ReadingView));
    }

    #[test]
    fn the_defaults_have_no_conflicts() {
        let keymap = Keymap::default();
        assert_eq!(keymap.conflicted(), []);
        for action in Action::ALL {
            for &c in action.defaults() {
                assert_eq!(refusal(c, action.scope()), None, "{action:?} {c:?}");
            }
        }
    }

    #[test]
    fn keys_that_do_nothing_are_dropped_and_others_kept() {
        let highlight = Action::Format(Tool::Highlight);
        let active = Active { window: true, note: true, editor: true, typing: true, editor_unavailable: ToolSet::of(&[Tool::Highlight]), ..Default::default() };
        let left = |keymap: &Keymap| {
            let modifiers = Modifiers::COMMAND | Modifiers::SHIFT;
            let mut input = egui::InputState::default();
            for key in [Key::H, Key::B] {
                input.events.push(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
            }
            keymap.drop_unused(&mut input, active, highlight);
            input.events.len()
        };
        assert_eq!(left(&Keymap::default()), 1);
        // Keys chosen for something of the note's too are for that.
        let keys = Keymap::default().keys(highlight).iter().map(|c| c.to_id()).collect::<Vec<_>>();
        let shared = Keymap::new(&BTreeMap::from([(Action::ReadingView.id().to_owned(), keys)]));
        assert_eq!(left(&shared), 2);
    }

    #[test]
    fn the_innermost_scope_wins_so_keys_can_mean_different_things() {
        let keymap = Keymap::default();
        let cmd_k = chord("Cmd+K");
        let window = Active { window: true, ..Default::default() };
        assert_eq!(keymap.resolve(cmd_k, window), Some(Action::Search));
        let editing = Active { window: true, note: true, editor: true, typing: true, ..Default::default() };
        assert_eq!(keymap.resolve(cmd_k, editing), Some(Action::Format(Tool::Link)));
        // In a document without links (plain text), the keys mean Search again.
        let plain_text = Active { editor_unavailable: ToolSet::of(&[Tool::Link, Tool::Style]), ..editing };
        assert_eq!(keymap.resolve(cmd_k, plain_text), Some(Action::Search));
        assert_eq!(keymap.resolve(chord("Cmd+Alt+1"), plain_text), None);
        // ⌘P prints while a note is open and searches everywhere else.
        let cmd_p = chord("Cmd+P");
        assert_eq!(keymap.resolve(cmd_p, window), Some(Action::Search));
        assert_eq!(keymap.resolve(cmd_p, Active { window: true, note: true, ..Default::default() }), Some(Action::PrintNote));
        assert_eq!(keymap.resolve(cmd_p, editing), Some(Action::PrintNote));
        // Same keys in nested scopes overlap; they don't conflict.
        assert_eq!(keymap.conflicts(Action::Search), []);
        assert_eq!(keymap.overlaps(Action::Search), [(cmd_k, Action::Format(Tool::Link)), (cmd_p, Action::PrintNote)]);
        assert_eq!(overlap_note(Action::Search, cmd_k, Action::Format(Tool::Link)).replace('\u{2318}', "Cmd+"),
            if MAC { "Cmd+K means Insert link in the note editor." } else { "Ctrl+K means Insert link in the note editor." });
        assert!(overlap_note(Action::Format(Tool::Link), cmd_k, Action::Search).ends_with("means Search and commands elsewhere."));
        // A modal dialog turns everything off.
        assert_eq!(keymap.resolve(cmd_k, Active::default()), None);
        // Sibling scopes are never active together: no overlap.
        let mut saved = BTreeMap::new();
        set_keys(&mut saved, Action::View(ViewMode::List), &[chord("F5")]);
        set_keys(&mut saved, Action::RenameNote, &[chord("F5")]);
        assert_eq!(Keymap::new(&saved).overlaps(Action::RenameNote), []);
    }

    #[test]
    fn keys_that_type_wait_until_no_field_has_focus() {
        let keymap = Keymap::default();
        let slash = chord("Slash");
        assert_eq!(keymap.resolve(slash, typing()), None);
        assert_eq!(keymap.resolve(slash, Active { window: true, ..Default::default() }), Some(Action::Search));
        // ⌘ and function keys work while typing.
        assert_eq!(keymap.resolve(chord("F1"), typing()), Some(Action::Help));
        assert_eq!(keymap.resolve(chord("Cmd+N"), typing()), Some(Action::NewTask));
        // The editor never takes typing keys, even from a hand-edited file.
        let mut saved = BTreeMap::new();
        saved.insert("bold".to_owned(), vec!["B".to_owned(), "Shift+B".to_owned(), "F3".to_owned()]);
        assert_eq!(Keymap::new(&saved).keys(Action::Format(Tool::Bold)), [chord("F3")]);
    }

    #[test]
    fn same_keys_in_the_same_scope_conflict() {
        let mut saved = BTreeMap::new();
        let keymap = Keymap::default();
        let rec = Recording { action: Action::Format(Tool::Italic), replace: Some(0), message: None };
        record(&mut saved, &keymap, &rec, chord("Cmd+B")).unwrap();
        let keymap = Keymap::new(&saved);
        assert_eq!(keymap.keys(Action::Format(Tool::Italic)), [chord("Cmd+B")]);
        assert_eq!(keymap.conflicts(Action::Format(Tool::Bold)), [(chord("Cmd+B"), Action::Format(Tool::Italic))]);
        assert_eq!(keymap.conflicted(), [Action::Format(Tool::Bold), Action::Format(Tool::Italic)]);
    }

    #[test]
    fn recording_changes_adds_and_restores_keys() {
        let mut saved = BTreeMap::new();
        let keymap = Keymap::default();
        let change = Recording { action: Action::NewNote, replace: Some(0), message: None };
        record(&mut saved, &keymap, &change, chord("Cmd+Alt+N")).unwrap();
        assert_eq!(saved["new_note"], ["Cmd+Alt+N"]);
        let keymap = Keymap::new(&saved);
        let add = Recording { replace: None, ..change.clone() };
        assert!(record(&mut saved, &keymap, &add, chord("Cmd+Alt+N")).unwrap_err().contains("already a shortcut"));
        record(&mut saved, &keymap, &add, chord("F6")).unwrap();
        assert_eq!(saved["new_note"], ["Cmd+Alt+N", "F6"]);
        // Clearing saves an empty list; the defaults save nothing.
        set_keys(&mut saved, Action::NewNote, &[]);
        assert_eq!(Keymap::new(&saved).keys(Action::NewNote), []);
        set_keys(&mut saved, Action::NewNote, Action::NewNote.defaults());
        assert!(saved.is_empty());
    }

    #[test]
    fn a_newer_default_leaves_keys_the_user_chose_alone() {
        let (clear, link) = (Action::Format(Tool::ClearFormatting), Action::Format(Tool::Link));
        let keys = |saved: &[(Action, &str)]| {
            let mut map = BTreeMap::new();
            saved.iter().for_each(|&(a, c)| set_keys(&mut map, a, &[chord(c)]));
            Keymap::new(&map).keys(clear).to_vec()
        };
        assert_eq!(keys(&[]), clear.defaults());
        assert_eq!(keys(&[(link, "Cmd+Backslash")]), []);
        assert_eq!(keys(&[(Action::NewNote, "Cmd+Backslash")]), [], "works while writing too");
        assert_eq!(keys(&[(Action::View(ViewMode::List), "Cmd+Backslash")]), clear.defaults());
        assert_eq!(keys(&[(link, "Cmd+Backslash"), (clear, "Cmd+Alt+Backslash")]), [chord("Cmd+Alt+Backslash")]);
        // Chosen all the same, it's kept.
        assert_eq!(keys(&[(link, "Cmd+Backslash"), (clear, "Cmd+Backslash")]), clear.defaults());
    }

    #[test]
    fn the_zoom_keys_of_a_note_follow_the_windows_until_changed() {
        let (window, note) = (Action::ZoomOut, Action::NoteZoomOut);
        let mut saved = BTreeMap::new();
        assert_eq!(Keymap::new(&saved).keys(note), window.defaults());
        // Keys chosen before notes had a zoom: the old ones are free for
        // something else, with a note open too.
        set_keys(&mut saved, window, &[chord("F6")]);
        set_keys(&mut saved, Action::NewTask, window.defaults());
        let keymap = Keymap::new(&saved);
        assert_eq!(keymap.keys(note), [chord("F6")]);
        let open = Active { window: true, note: true, ..Default::default() };
        assert_eq!(keymap.resolve(window.defaults()[0], open), Some(Action::NewTask));
        assert_eq!(keymap.resolve(chord("F6"), open), Some(note));
        set_keys(&mut saved, window, &[]);
        assert_eq!(Keymap::new(&saved).keys(note), []);
        // Its own keys stay, also the ones it would have by default.
        set_keys(&mut saved, note, window.defaults());
        let keymap = Keymap::new(&saved);
        assert_eq!((keymap.keys(note), keymap.starting_keys(note)), (window.defaults(), vec![]));
        // Giving them up follows the window's again.
        set_keys(&mut saved, note, &[]);
        assert!(!saved.contains_key(note.id()));
    }

    #[test]
    fn keys_given_to_drawing_keep_their_other_meaning_where_nothing_can_be_drawn() {
        let mut saved = BTreeMap::new();
        let keys = Action::FocusMode.defaults();
        set_keys(&mut saved, Action::InsertDrawing, keys);
        let keymap = Keymap::new(&saved);
        let open = Active { window: true, note: true, ..Default::default() };
        assert_eq!(keymap.resolve(keys[0], open), Some(Action::InsertDrawing));
        assert_eq!(keymap.resolve(keys[0], Active { drawing_unavailable: true, ..open }), Some(Action::FocusMode));
    }

    #[test]
    fn reserved_and_typing_keys_are_refused_with_a_reason() {
        let editor = Scope::Editor;
        assert!(refusal(chord("Escape"), Scope::Anywhere).is_some());
        assert!(refusal(chord("Tab"), Scope::TaskList).is_some());
        assert!(refusal(chord("Cmd+C"), Scope::TaskList).is_some());
        assert!(refusal(chord("Cmd+Ctrl+C"), editor).is_some());
        assert_eq!(refusal(chord("Cmd+Alt+V"), editor), None);
        if MAC {
            assert_eq!(refusal(chord("Ctrl+C"), editor), None);
        }
        assert!(refusal(chord("Cmd+Q"), Scope::Anywhere).is_some());
        assert!(refusal(chord("Cmd+A"), Scope::Anywhere).is_some());
        assert!(refusal(chord("Cmd+Z"), Scope::Editor).is_some());
        // Undo delete may use ⌘Z: the task list never has a text field focused.
        assert_eq!(refusal(chord("Cmd+Z"), Scope::TaskList), None);
        assert!(refusal(chord("B"), editor).unwrap().contains("types text"));
        assert_eq!(refusal(chord("Cmd+Shift+B"), editor), None);
        assert_eq!(refusal(chord("F9"), editor), None);
        assert_eq!(refusal(chord("J"), Scope::TaskList), None);
    }

    #[test]
    fn search_finds_actions_by_name_place_or_keys() {
        let keymap = Keymap::default();
        assert!(keymap.search("bold").contains(&Action::Format(Tool::Bold)));
        assert!(keymap.search("editor").contains(&Action::Format(Tool::Link)));
        let by_keys = keymap.search(if MAC { "\u{2318}K" } else { "ctrl + k" });
        assert_eq!(by_keys, [Action::Search, Action::Format(Tool::Link)]);
        assert_eq!(keymap.search("cmd shift n"), [Action::NewNote]);
        assert_eq!(keymap.search("Cmd+K"), keymap.search("Cmd K"));
        assert_eq!(keymap.search("+"), [Action::ZoomIn, Action::NoteZoomIn]);
        assert_eq!(keymap.search("\u{2318}+"), [Action::ZoomIn, Action::NoteZoomIn]);
        let mut saved = BTreeMap::new();
        set_keys(&mut saved, Action::ZoomIn, &[chord("Ctrl+Plus")]);
        assert_eq!(Keymap::new(&saved).search("Ctrl++"), [Action::ZoomIn, Action::NoteZoomIn], "a note's zoom follows");
        assert_eq!(keymap.search(""), Action::ALL);
    }

    #[test]
    fn a_key_press_reaches_only_the_handler_that_wants_it() {
        let keymap = Keymap::default();
        let press = |key, modifiers, repeat| egui::Event::Key { key, physical_key: None, pressed: true, repeat, modifiers };
        let events = vec![press(Key::K, Modifiers::COMMAND, false), press(Key::ArrowDown, Modifiers::NONE, true)];
        let list = Active { window: true, tasks: true, task_list: true, ..Default::default() };
        assert_eq!(keymap.find(&events, list, |a| a == Action::Search), Some((0, Action::Search)));
        assert_eq!(keymap.find(&events, list, |a| a != Action::Search), Some((1, Action::SelectNext)));
        // A press that egui marks as a repeat (it missed the key's release) still counts.
        let missed_release = vec![press(Key::T, Modifiers::COMMAND | Modifiers::SHIFT, true)];
        assert_eq!(keymap.find(&missed_release, list, |_| true), Some((0, Action::GoToTasks)));
        // A key that types takes its text along, so a field it focuses gets none.
        let mut saved = BTreeMap::new();
        set_keys(&mut saved, Action::NewNote, &[chord("N")]);
        let keymap = Keymap::new(&saved);
        let idle = Active { window: true, ..Default::default() };
        let mut input = egui::InputState::default();
        input.events = vec![press(Key::N, Modifiers::NONE, false), egui::Event::Text("n".into()), press(Key::A, Modifiers::NONE, false), egui::Event::Text("a".into())];
        assert_eq!(keymap.take(&mut input, idle, |_| true), Some(Action::NewNote));
        assert_eq!(input.events, [press(Key::A, Modifiers::NONE, false), egui::Event::Text("a".into())]);
        if !MAC {
            set_keys(&mut saved, Action::NewNote, &[chord("Alt+N")]);
            let keymap = Keymap::new(&saved);
            let mut input = egui::InputState::default();
            input.events = vec![press(Key::N, Modifiers::ALT, false), egui::Event::Text("n".into())];
            assert_eq!(keymap.take(&mut input, typing(), |_| true), Some(Action::NewNote));
            assert!(input.events.is_empty());
        }
        // A shortcut with Cmd types nothing, so the next text stays.
        let mut input = egui::InputState::default();
        input.events = vec![press(Key::N, Modifiers::COMMAND, false), egui::Event::Text("x".into())];
        assert_eq!(Keymap::default().take(&mut input, idle, |_| true), Some(Action::NewTask));
        assert_eq!(input.events, [egui::Event::Text("x".into())]);
        let keymap = Keymap::default();
        // Exact modifiers: ⌘Shift+P is not ⌘P.
        let shifted = vec![press(Key::P, Modifiers::COMMAND | Modifiers::SHIFT, false)];
        assert_eq!(keymap.find(&shifted, list, |_| true), None);
    }
}
