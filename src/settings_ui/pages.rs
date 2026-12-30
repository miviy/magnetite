//! The pages of Settings: their names, icons and order in the sidebar, the
//! search index of every setting, and what "Restore defaults" puts back on
//! each page.
//!
//! The index is a table rather than something gathered by drawing the
//! pages, so searching costs nothing while Settings is closed and little
//! while it is open. `tests_window` draws every page and checks that the
//! table and the pages name the same rows, so a new setting can't be left
//! out of search.

use super::SettingsTab;
use crate::caret::Tint;
use crate::icons::Icon;
use crate::model::{DueStart, ImageStorage, Settings};

/// The sidebar: groups of pages under a heading.
pub(super) const NAV: [(&str, &[SettingsTab]); 3] = [
    ("Personalize", &[SettingsTab::General, SettingsTab::Appearance, SettingsTab::Fonts, SettingsTab::Layout]),
    ("Apps", &[SettingsTab::Tasks, SettingsTab::Calendar, SettingsTab::Notes, SettingsTab::Focus, SettingsTab::CommandBar]),
    (
        "System",
        &[SettingsTab::Notifications, SettingsTab::Shortcuts, SettingsTab::Mcp, SettingsTab::Advanced, SettingsTab::Archive, SettingsTab::Updates],
    ),
];

impl SettingsTab {
    /// Every page, in sidebar order.
    pub(super) fn all() -> impl Iterator<Item = SettingsTab> {
        NAV.into_iter().flat_map(|(_, pages)| pages.iter().copied())
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Fonts => "Fonts",
            Self::Layout => "Layout",
            Self::Tasks => "Tasks",
            Self::Calendar => "Calendar",
            Self::Notes => "Notes",
            Self::Focus => "Focus timer",
            Self::CommandBar => "Command bar",
            Self::Notifications => "Notifications",
            Self::Shortcuts => "Shortcuts",
            Self::Mcp => "AI assistants",
            Self::Advanced => "Data & storage",
            Self::Archive => "Archive",
            Self::Updates => "Updates",
        }
    }

    pub(super) fn icon(self) -> Icon {
        match self {
            Self::General => Icon::Gear,
            Self::Appearance => Icon::Contrast,
            Self::Fonts => Icon::Font,
            Self::Layout => Icon::Layout,
            Self::Tasks => Icon::Check,
            Self::Calendar => Icon::Calendar,
            Self::Notes => Icon::Page,
            Self::Focus => Icon::Timer,
            Self::CommandBar => Icon::Find,
            Self::Notifications => Icon::Bell,
            Self::Shortcuts => Icon::Keyboard,
            Self::Mcp => Icon::Plug,
            Self::Advanced => Icon::Folder,
            Self::Archive => Icon::Archive,
            Self::Updates => Icon::ArrowDown,
        }
    }

    /// One line under the page's name.
    pub(super) fn about(self) -> &'static str {
        match self {
            Self::General => "Startup, date and time, and interaction preferences.",
            Self::Appearance => "Manage themes, colours, spacing and window controls.",
            Self::Fonts => "Typefaces for the interface, notes, headings and code.",
            Self::Layout => "Choose which sections and controls appear in your workspace.",
            Self::Tasks => "Task lists, what each task shows, the board and the matrix.",
            Self::Calendar => "The calendar's views, its time grid and new events.",
            Self::Notes => "Writing, code, documents, daily notes, links and pictures.",
            Self::Focus => "Focus sessions and breaks, and what the timer shows.",
            Self::CommandBar => "What the command bar finds, understands and shows.",
            Self::Notifications => "Desktop alerts for reminders and the focus timer.",
            Self::Shortcuts => "Change, add or remove the keys for any action.",
            Self::Mcp => "Let AI assistants such as Claude use your tasks, calendar and notes, and decide what they may do.",
            Self::Advanced => "Autosave, your Magnetite folder, exports and the archive.",
            Self::Archive => "Move items out of your workspace or restore them to their original locations.",
            Self::Updates => "Check your version, and manage updates and backups.",
        }
    }

    /// Extra words a search for this page may use.
    pub(super) fn words(self) -> &'static str {
        match self {
            Self::General => "preferences startup",
            Self::Appearance => "look dark light colour color theme",
            Self::Fonts => "typeface text",
            Self::Layout => "hide show customize sidebar toolbar top bar",
            Self::Tasks => "todo to-do list",
            Self::Calendar => "events schedule",
            Self::Notes => "editor markdown documents writing",
            Self::Focus => "pomodoro timer break",
            Self::CommandBar => "palette search launcher quick",
            Self::Notifications => "alerts reminders",
            Self::Shortcuts => "keys hotkeys keyboard",
            Self::Mcp => "mcp ai claude chatgpt codex assistant",
            Self::Archive => "unarchive restore reopen notes documents tasks lists events calendars bulk created date range",
            Self::Advanced => "magnetite data folder location move copy welcome setup backup export archive storage autosave save",
            Self::Updates => "version upgrade release about",
        }
    }
}

/// A setting as search finds it: the page, the group and the row's label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub tab: SettingsTab,
    pub group: &'static str,
    pub label: &'static str,
    /// Other words someone might look for it by.
    pub words: &'static str,
}

const fn e(tab: SettingsTab, group: &'static str, label: &'static str, words: &'static str) -> Entry {
    Entry { tab, group, label, words }
}

use SettingsTab as T;

/// Every row on every page. Keep in step with the pages (a test checks).
pub(super) const INDEX: &[Entry] = &[
    e(T::General, "Startup", "Open on launch", "start section first last"),
    e(T::General, "Date and time", "Week starts on", "monday sunday first day"),
    e(T::General, "Date and time", "Clock", "24 hour 12 hour am pm time format"),
    e(T::General, "Behaviour", "Tool tips", "tooltips hover help explanations"),
    e(T::General, "Behaviour", "Hover delay", "tooltip wait"),
    e(T::General, "Behaviour", "Messages stay for", "toasts notices corner seconds"),
    e(T::General, "Behaviour", "Reduce motion", "animations accessibility smooth scrolling"),
    e(T::General, "Behaviour", "Check spelling", "spellcheck spelling typos misspelled dictionary words underline"),
    e(T::General, "Scrolling", "Smooth scrolling", "scroll mouse wheel glide animation jump"),
    e(T::General, "Scrolling", "Mouse wheel speed", "scroll faster slower sensitivity lines notch"),
    e(T::General, "Scrolling", "Trackpad speed", "scroll faster slower sensitivity touchpad swipe"),
    e(T::Appearance, "Theme", "Mode", "dark light system night theme"),
    e(T::Appearance, "Theme", "Light theme", "palette sandstone mist catppuccin latte nord gruvbox solarized rose pine dawn colours"),
    e(T::Appearance, "Theme", "Dark theme", "palette evergreen velvet catppuccin mocha macchiato frappe nord dracula gruvbox solarized rose pine tokyo night colours"),
    e(T::Appearance, "Colours", "Accent colour", "color hex highlight tint theme"),
    e(T::Appearance, "Colours", "Share colours", "color theme copy paste import export json"),
    e(T::Appearance, "Colours", "Advanced colours", "color theme editor custom every"),
    e(T::Appearance, "Advanced colours", "Background", "color theme window behind"),
    e(T::Appearance, "Advanced colours", "Sidebar", "color theme top bar"),
    e(T::Appearance, "Advanced colours", "Cards and menus", "color theme surface popups dialogs"),
    e(T::Appearance, "Advanced colours", "Text fields", "color theme input search"),
    e(T::Appearance, "Advanced colours", "Lines", "color theme borders dividers"),
    e(T::Appearance, "Advanced colours", "Text", "color theme foreground"),
    e(T::Appearance, "Advanced colours", "Secondary text", "color theme muted hints dates"),
    e(T::Appearance, "Advanced colours", "Success", "color theme green saved"),
    e(T::Appearance, "Advanced colours", "Warning", "color theme yellow orange due soon"),
    e(T::Appearance, "Advanced colours", "Danger", "color theme red overdue errors delete"),
    e(T::Appearance, "Advanced colours", "Code keywords", "color theme syntax highlighting"),
    e(T::Appearance, "Advanced colours", "Code strings", "color theme syntax highlighting quotes"),
    e(T::Appearance, "Advanced colours", "Code numbers", "color theme syntax highlighting"),
    e(T::Appearance, "Advanced colours", "Code functions", "color theme syntax highlighting"),
    e(T::Appearance, "Advanced colours", "Code types", "color theme syntax highlighting variables"),
    e(T::Appearance, "Advanced colours", "Code comments", "color theme syntax highlighting"),
    e(T::Appearance, "Advanced colours", "Reset colours", "color theme default restore"),
    e(T::Appearance, "Interface", "Density", "compact comfortable roomy spacing padding"),
    e(T::Appearance, "Interface", "Corners", "radius rounded round square"),
    e(T::Appearance, "Interface", "Zoom", "scale bigger smaller text size interface"),
    e(T::Appearance, "Interface", "Sidebar width", "panel"),
    e(T::Appearance, "Window", "App icon", "dock taskbar logo colour color colourway"),
    e(T::Appearance, "Typing cursor", "Cursor style", "caret shape line bar block underline terminal insertion point text"),
    e(T::Appearance, "Typing cursor", "Cursor colour", "caret color accent custom insertion point"),
    e(T::Appearance, "Typing cursor", "Custom colour", "caret cursor color hex picker"),
    e(T::Appearance, "Typing cursor", "Cursor thickness", "caret size width thin thick bigger"),
    e(T::Appearance, "Typing cursor", "Cursor height", "caret size tall short bigger smaller"),
    e(T::Appearance, "Typing cursor", "Blinking", "caret cursor blink flash steady solid power battery"),
    e(T::Appearance, "Typing cursor", "Blink every", "caret cursor blinking speed rate seconds fast slow"),
    e(T::Appearance, "Window", "Standard title bar", "frame decorations system"),
    e(T::Fonts, "Fonts", "Fonts for", "per area each one font"),
    e(T::Fonts, "Fonts", "Text", "font typeface"),
    e(T::Fonts, "Fonts", "Interface", "font menus"),
    e(T::Fonts, "Fonts", "Note text", "font body"),
    e(T::Fonts, "Fonts", "Headings", "font titles"),
    e(T::Fonts, "Fonts", "Code", "monospace font"),
    e(T::Layout, "Sections", "Tasks", "hide show section turn off"),
    e(T::Layout, "Sections", "Calendar", "hide show section turn off"),
    e(T::Layout, "Sections", "Notes", "hide show section turn off"),
    e(T::Layout, "Top bar", "Search", "hide command palette field"),
    e(T::Layout, "Top bar", "Focus timer", "hide pomodoro turn off"),
    e(T::Layout, "Top bar", "Save status", "hide saving check mark indicator"),
    e(T::Layout, "Top bar", "Split screen button", "two panes side by side hide show"),
    e(T::Layout, "Split screen", "Opens with", "second pane two notes tasks calendar side by side beside"),
    e(T::Layout, "Tasks sidebar", "Tasks sidebar", "hide reorder smart lists tags"),
    e(T::Layout, "Notes sidebar", "Notes sidebar", "hide reorder notebooks trash graph daily"),
    e(T::Layout, "Tasks home page", "Tasks home page", "customize sections hide reorder dashboard overview today plan"),
    e(T::Layout, "Calendar home page", "Calendar home page", "customize sections hide reorder dashboard overview agenda upcoming"),
    e(T::Layout, "Notes home page", "Notes home page", "customize sections hide reorder dashboard overview pinned starred recent"),
    e(T::Tasks, "Lists", "Open on startup", "smart list today first home page"),
    e(T::Tasks, "Lists", "Task view", "list board kanban matrix calendar"),
    e(T::Tasks, "Lists", "Sort by", "order due priority title"),
    e(T::Tasks, "Lists", "Show folders in the sidebar", "hide folders inside lists"),
    e(T::Tasks, "New tasks", "Show details for new tasks", "add create quick entry panel menu open urgency priority due date"),
    e(T::Tasks, "New tasks", "Default due time", "new task start hour from now offset fixed notification"),
    e(T::Tasks, "New tasks", "Time from now", "default due offset minutes hours later"),
    e(T::Tasks, "New tasks", "Set time", "default due fixed always 5pm"),
    e(T::Tasks, "Task rows", "Compact rows", "density dense"),
    e(T::Tasks, "Task rows", "Details shown", "due date repeat reminder subtasks notes estimate focus sessions list tags hide"),
    e(T::Tasks, "Board", "Columns", "kanban group by status priority list due"),
    e(T::Tasks, "Matrix", "Urgent when due within", "eisenhower days"),
    e(T::Tasks, "Completed tasks", "Show completed tasks", "done finished hide"),
    e(T::Tasks, "Completed tasks", "Archive completed after", "auto archive cleanup memory days never"),
    e(T::Calendar, "Views", "Open in", "day week month home page"),
    e(T::Calendar, "Views", "Weekends in Week view", "saturday sunday workweek"),
    e(T::Calendar, "Day and Week grid", "Scroll to", "start hour morning"),
    e(T::Calendar, "Day and Week grid", "Hour height", "zoom rows size"),
    e(T::Calendar, "New events", "Length", "duration default minutes"),
    e(T::Calendar, "New events", "Alert", "reminder notification before"),
    e(T::Notes, "Writing", "Editing", "formatted markdown source wysiwyg mode"),
    e(T::Notes, "Writing", "Font size", "text size bigger"),
    e(T::Notes, "Writing", "Text column width", "line length readability"),
    e(T::Notes, "Writing", "Margins", "page edges left right top space narrow wide padding"),
    e(T::Notes, "Writing", "Document zoom", "scale bigger smaller percent size page"),
    e(T::Notes, "Writing", "Pinch or scroll to zoom", "trackpad gesture mouse wheel ctrl command"),
    e(T::Notes, "Writing", "Notebook paper", "lines ruled lined"),
    e(T::Notes, "Writing", "Format as you type", "markdown shortcuts autoformat automatic bold italic heading list checkbox stars"),
    e(T::Notes, "Writing", "Format the word at the caret", "bold italic style word selection"),
    e(T::Notes, "Writing", "Select the line first", "select all whole note selection"),
    e(T::Notes, "Lists", "Bullet style", "bullets levels nested symbols dash star arrow square circle"),
    e(T::Notes, "Lists", "List indent", "bullets numbers checklist nested tab indentation spacing"),
    e(T::Notes, "Lists", "Cross out finished items", "checklist checkbox done strikethrough to-do"),
    e(T::Notes, "Lists", "Continue lists on Enter", "bullets numbers"),
    e(T::Notes, "Tables", "Column alignment", "align left center centre right text columns cells"),
    e(T::Notes, "Formatting", "Paste", "clipboard copy plain text without formatting styles"),
    e(T::Notes, "Formatting", "Text highlighting", "highlight highlighter marker mark equals signs ==text== yellow color"),
    e(T::Notes, "Formatting", "Clear headings", "clear formatting remove style"),
    e(T::Notes, "Formatting", "Clear lists and quotes", "clear formatting remove bullets numbers"),
    e(T::Notes, "Formatting", "Clear links", "clear formatting remove unlink"),
    e(T::Notes, "Formatting", "Paint headings and lists", "format painter copy formatting style"),
    e(T::Notes, "Equations", "Show equations", "math latex formula dollar sign fraction symbols tex"),
    e(T::Notes, "Equations", "Preview in Markdown source", "math latex equation formula live"),
    e(T::Notes, "Note page", "Formatting toolbar", "hide tools undo redo"),
    e(T::Notes, "Note page", "Heading outline", "hide table of contents"),
    e(T::Notes, "Note page", "Zoom control", "hide percent menu document size"),
    e(T::Notes, "Note page", "Linked notes", "backlinks hide panel"),
    e(T::Notes, "Word count", "Word count", "hide counter characters"),
    e(T::Notes, "Word count", "Counts shown", "words characters letters spaces paragraphs lines reading time counter reorder"),
    e(T::Notes, "Word count", "Count selected text", "selection words characters counter"),
    e(T::Notes, "Word count", "Count formatting symbols", "markdown latex markup words characters counter"),
    e(T::Notes, "Word count", "Reading speed", "reading time words per minute wpm"),
    e(T::Notes, "Code blocks", "Colour code", "syntax highlighting color language programming"),
    e(T::Notes, "Code blocks", "Language and copy button", "syntax hover bar programming"),
    e(T::Notes, "Code blocks", "Line numbers", "gutter programming"),
    e(T::Notes, "Code blocks", "Wrap long lines", "scroll sideways horizontal programming"),
    e(T::Notes, "Code blocks", "Code size", "font text monospace programming"),
    e(T::Notes, "Code blocks", "Indent with", "tab key spaces indentation programming"),
    e(T::Notes, "Code blocks", "New code blocks", "default language syntax highlighting programming"),
    e(T::Notes, "Vim mode", "Vim mode", "vi neovim modal keys keyboard normal insert visual"),
    e(T::Notes, "Vim mode", "Start notes in", "vim insert normal"),
    e(T::Notes, "Vim mode", "Leave insert mode with", "vim escape jj jk kj"),
    e(T::Notes, "Vim mode", "j and k move by", "vim wrapped lines rows gj gk"),
    e(T::Notes, "Vim mode", "Share the clipboard", "vim registers yank paste copy unnamed"),
    e(T::Notes, "Vim mode", "Vim's Ctrl keys", "vim control shortcuts scroll"),
    e(T::Notes, "Documents", "New notes", "format markdown text latex"),
    e(T::Notes, "Documents", "Markdown in plain text", "txt"),
    e(T::Notes, "Daily notes", "Notebook", "daily journal folder name"),
    e(T::Notes, "Daily notes", "Tasks due today", "daily journal agenda"),
    e(T::Notes, "Links", "Suggest notes after [[", "wiki links autocomplete"),
    e(T::Notes, "Links", "Suggestions shown", "wiki links count"),
    e(T::Notes, "Links", "Update links when notes move", "rename wiki links"),
    e(T::Notes, "Images", "Keep dropped images in", "pictures attachments folder"),
    e(T::Notes, "Images", "Shared folder", "pictures attachments"),
    e(T::Notes, "Images", "Show images", "pictures inline hover links"),
    e(T::Notes, "Images", "Widest image", "pictures size"),
    e(T::Notes, "Images", "Tallest image", "pictures size"),
    e(T::Notes, "Images", "Text beside images", "pictures wrap float left right"),
    e(T::Notes, "Images", "Put new images", "pictures wrap left right place"),
    e(T::Notes, "Images", "Resize and move with the mouse", "pictures drag size"),
    e(T::Notes, "Drawing", "Drawing tools", "draw sketch pen canvas ink handwriting"),
    e(T::Notes, "Drawing", "New drawing size", "canvas"),
    e(T::Notes, "Drawing", "Paper colour", "canvas background color"),
    e(T::Notes, "Drawing", "Paper pattern", "canvas background dots grid lines ruled"),
    e(T::Notes, "Drawing", "Smooth strokes", "pen smoothing stabilizer ink"),
    e(T::Notes, "Drawing", "Vary pen thickness", "pressure stylus speed ink"),
    e(T::Notes, "Drawing", "Snap shapes to the grid", "align canvas"),
    e(T::Notes, "Drawing", "Trim empty paper", "crop canvas"),
    e(T::Notes, "Drawing", "Drawing sharpness", "resolution pixels quality"),
    e(T::Notes, "Drawing", "Drawing colours", "palette swatches color"),
    e(T::Notes, "Printing", "Paper margins", "print page pdf edges left right top bottom inch narrow wide"),
    e(T::Notes, "Files", "Look for outside changes", "rescan refresh sync other apps files"),
    e(T::Notes, "Toolbar tools", "Toolbar tools", "formatting buttons reorder hide"),
    e(T::Focus, "Focus timer", "Focus timer", "pomodoro turn off hide"),
    e(T::Focus, "Focus timer", "Focus session", "pomodoro length minutes work"),
    e(T::Focus, "Focus timer", "Short break", "pomodoro minutes"),
    e(T::Focus, "Focus timer", "Long break", "pomodoro minutes"),
    e(T::Focus, "Focus timer", "Long break every", "pomodoro sessions cycle"),
    e(T::Focus, "Sessions", "Start breaks automatically", "pomodoro auto"),
    e(T::Focus, "Sessions", "Start next focus automatically", "pomodoro auto"),
    e(T::Focus, "Sessions", "Count sessions on tasks", "pomodoro tally"),
    e(T::Focus, "While it runs", "Show seconds", "pomodoro countdown power battery"),
    e(T::Focus, "While it runs", "Show the task", "pomodoro name"),
    e(T::CommandBar, "Results", "Search in", "palette sources commands settings tasks notes events hide order"),
    e(T::CommandBar, "Results", "Order of results", "palette ranking sort best match first"),
    e(T::CommandBar, "Results", "Forgive typos", "palette misspelled spelling mistakes fuzzy"),
    e(T::CommandBar, "Results", "Learn what you use", "palette often recent frequent history suggestions privacy"),
    e(T::CommandBar, "Results", "Clear what it learned", "palette history forget reset privacy"),
    e(T::CommandBar, "What you type", "Quick answers", "palette calculator math sums units convert percent dates"),
    e(T::CommandBar, "What you type", "Plain language", "palette natural language requests remind me"),
    e(T::CommandBar, "What you type", "Text nothing matches", "palette create fallback new task note event"),
    e(T::CommandBar, "Creating", "Open what you create", "palette new task event"),
    e(T::CommandBar, "Creating", "Notebook for new notes", "palette folder where default"),
    e(T::CommandBar, "When it opens", "Before you type", "palette empty home suggested up next recent favourites"),
    e(T::CommandBar, "When it opens", "Keep the last search", "palette remember query"),
    e(T::CommandBar, "When it opens", "Size", "palette big small compact large width"),
    e(T::CommandBar, "Aliases", "Aliases", "palette abbreviations keywords shortcuts snippets"),
    e(T::CommandBar, "Favourites", "Favourites", "palette pinned favorites starred"),
    e(T::Notifications, "Desktop notifications", "Desktop notifications", "alerts system banners"),
    e(T::Notifications, "Desktop notifications", "Test notification", "try sample"),
    e(T::Notifications, "Task reminders", "Tasks with a due time", "default reminder early before minutes hours notify"),
    e(T::Notifications, "Task reminders", "Tasks with only a date", "default reminder all day before early notify"),
    e(T::Notifications, "Task reminders", "Remind at", "reminder hour morning time of day"),
    e(T::Notifications, "Task reminders", "Snooze for", "later minutes"),
    e(T::Notifications, "Focus timer", "Session and break ends", "pomodoro alert"),
    e(T::Mcp, "AI assistants (MCP)", "Allow assistants", "turn off mcp ai privacy permissions access security"),
    e(T::Mcp, "Permissions", "What assistants may do", "ai mcp permission preset look read only recommended everything access"),
    e(T::Mcp, "Activity", "Keep a list of what assistants do", "ai mcp log history connected used"),
    e(T::Mcp, "Activity", "Clear the list", "ai mcp log history activity delete"),
    e(T::Mcp, "Notes", "Picture size", "assistant ai mcp images photos detail"),
    e(T::Mcp, "Notes", "Pictures from", "assistant ai mcp images photos add web download anywhere computer folders privacy access"),
    e(T::Mcp, "Notes", "Picture folders", "assistant ai mcp images photos add downloads screenshots access"),
    e(T::Advanced, "Magnetite folder", "Folder", "data location where path notes database open show reveal finder explorer copy"),
    e(T::Advanced, "Magnetite folder", "Move or change", "move copy relocate another folder location drive"),
    e(T::Advanced, "Magnetite folder", "Welcome", "setup again first run onboarding look"),
    e(T::Advanced, "Autosave", "Autosave interval", "auto save automatic delay frequency seconds typing how often"),
    e(T::Advanced, "File names", "Name files", "filename format style lowercase underscore hyphen spaces rename snake kebab case automatic formatting"),
    e(T::Advanced, "File names", "Letters", "filename capitals lowercase uppercase case"),
    e(T::Advanced, "File names", "Between words", "filename spaces underscore hyphen dash separator"),
    e(T::Advanced, "File names", "Format note names", "filename style lowercase underscore documents"),
    e(T::Advanced, "File names", "Format folder names", "filename style lowercase underscore notebooks"),
    e(T::Advanced, "File names", "Format Magnetite's own folders", "filename style lowercase tasks calendar settings archive exports rename magnetite folder"),
    e(T::Advanced, "File names", "Notes folder", "rename notes database filename"),
    e(T::Advanced, "Saved files", "Notes", "where location saved folder autosave version history show reveal finder explorer"),
    e(T::Advanced, "Saved files", "Tasks", "where location saved folder tasks.json autosave version history show reveal finder explorer"),
    e(T::Advanced, "Saved files", "Calendar", "where location saved folder calendar.json events autosave version history show reveal finder explorer"),
    e(T::Advanced, "Trash", "Auto-delete after", "trash retention days empty permanently deleted tasks lists notes folders events calendars never"),
    e(T::Advanced, "Trash", "Deleted items", "trash restore recover undelete empty bin tasks lists notes folders events calendars"),
    e(T::Advanced, "Exports and archive", "Export tasks", "markdown backup save"),
    e(T::Advanced, "Exports and archive", "Manage archived items", "completed restore reopen archive"),
    e(T::Updates, "Automatic check", "Check automatically", "updates daily automatic new version"),
    e(T::Updates, "Automatic check", "How often", "updates daily weekly monthly launch startup schedule"),
    e(T::Updates, "Automatic check", "Day", "updates weekly weekday schedule"),
    e(T::Updates, "Automatic check", "Time", "updates hour schedule morning"),
    e(T::Updates, "Backups", "Back up before updating", "backup copy safety roll back restore previous version"),
    e(T::Updates, "Backups", "Backups folder", "backup location where drive restore roll back previous version"),
];

/// The settings `query` finds (the label first, then the other words), best
/// first. Assistant permissions are listed from `mcp::access`.
pub(super) fn search(query: &str) -> Vec<Entry> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let perms = crate::mcp::access::Perm::ALL.into_iter().map(|p| Entry {
        tab: SettingsTab::Mcp,
        group: p.area().label(),
        label: p.label(),
        words: "assistant ai mcp permission allow privacy",
    });
    let pages = SettingsTab::all().map(|tab| Entry { tab, group: "", label: tab.label(), words: tab.words() });
    let whole = words.join(" ");
    let mut found: Vec<(u8, Entry)> = pages
        .chain(INDEX.iter().copied())
        .chain(perms)
        .filter_map(|entry| {
            let label = entry.label.to_lowercase();
            let all = format!("{label} {} {} {}", entry.group, entry.tab.label(), entry.words).to_lowercase();
            if !words.iter().all(|w| all.contains(w.as_str())) {
                return None;
            }
            let rank = if label.starts_with(&whole) {
                0
            } else if words.iter().all(|w| label.contains(w.as_str())) {
                1
            } else {
                2
            };
            Some((rank, entry))
        })
        .collect();
    // Stable: equal ranks keep the order of the pages.
    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().map(|(_, entry)| entry).collect()
}

/// The row to mark when `entry` is opened, with the settings as they are:
/// a row shown only for some values points to the setting that shows it.
/// `None` for a page, which has no row to mark.
pub(super) fn row_to_mark(entry: &Entry, s: &Settings) -> Option<&'static str> {
    if entry.group.is_empty() {
        return None;
    }
    if entry.group == "Vim mode" && !s.vim_mode {
        return Some("Vim mode");
    }
    if entry.group == "Drawing" && !s.drawing.on {
        return Some("Drawing tools");
    }
    Some(match (entry.tab, entry.label) {
        (SettingsTab::Notes, "Put new images") if !s.image_beside => "Text beside images",
        (SettingsTab::Notes, "Shared folder") if s.image_storage != ImageStorage::SharedFolder => "Keep dropped images in",
        (SettingsTab::Fonts, "Interface" | "Note text" | "Headings") if !s.fonts.per_area => "Fonts for",
        (SettingsTab::Fonts, "Text") if s.fonts.per_area => "Fonts for",
        (SettingsTab::Tasks, "Time from now") if s.due_start() != DueStart::FromNow => "Default due time",
        (SettingsTab::Tasks, "Set time") if s.due_start() != DueStart::SetTime => "Default due time",
        (SettingsTab::Appearance, "Custom colour") if s.caret.tint() != Tint::Custom => "Cursor colour",
        (SettingsTab::Appearance, "Cursor height") if !s.caret.shape().has_height() => "Cursor style",
        (SettingsTab::Advanced, "Letters" | "Between words") if crate::notes::names::FileNames::STYLES.contains(&(s.file_names.letters, s.file_names.spaces)) => "Name files",
        (SettingsTab::Advanced, "Format note names" | "Format folder names" | "Format Magnetite's own folders") if s.file_names.as_typed() => "Name files",
        // Only a folder that still has the old name shows it, just below.
        (SettingsTab::Advanced, "Notes folder") => "Name files",
        (SettingsTab::Updates, "Day") if s.update_frequency != "weekly" => "How often",
        (SettingsTab::Updates, "Time") if s.update_frequency == "launch" => "How often",
        (SettingsTab::Mcp, "Picture size" | "Pictures from" | "Picture folders") if !s.mcp.notes_pictures || !s.mcp.notes_read => "See pictures in notes",
        (_, label) => label,
    })
}

/// Put every setting on `tab` back to its default. Data the page lists
/// (font files and their checks) stays; pages with their own way back
/// (Shortcuts, AI assistants) and those without a setting of their own
/// change nothing here.
pub(super) fn reset(tab: SettingsTab, s: &mut Settings, d: &Settings) {
    match tab {
        SettingsTab::General => {
            s.startup_section.clone_from(&d.startup_section);
            s.week_starts_monday = d.week_starts_monday;
            s.clock_24h = d.clock_24h;
            s.tool_tips = d.tool_tips;
            s.tooltip_delay_ms = d.tooltip_delay_ms;
            s.toast_secs = d.toast_secs;
            s.reduce_motion = d.reduce_motion;
            s.spell_check = d.spell_check;
            s.smooth_scrolling = d.smooth_scrolling;
            s.wheel_speed = d.wheel_speed;
            s.trackpad_speed = d.trackpad_speed;
        }
        SettingsTab::Appearance => {
            s.theme = d.theme;
            s.accent = d.accent;
            s.light_theme.clone_from(&d.light_theme);
            s.dark_theme.clone_from(&d.dark_theme);
            s.theme_colors.clone_from(&d.theme_colors);
            s.corner_radius = d.corner_radius;
            s.density.clone_from(&d.density);
            s.zoom = d.zoom;
            s.sidebar_width = d.sidebar_width;
            s.app_icon.clone_from(&d.app_icon);
            s.caret.clone_from(&d.caret);
            s.standard_title_bar = d.standard_title_bar;
        }
        SettingsTab::Fonts => {
            let f = &mut s.fonts;
            f.per_area = d.fonts.per_area;
            f.interface.clone_from(&d.fonts.interface);
            f.notes.clone_from(&d.fonts.notes);
            f.headings.clone_from(&d.fonts.headings);
            f.code.clone_from(&d.fonts.code);
        }
        SettingsTab::Layout => {
            s.tasks_section = d.tasks_section;
            s.calendar_section = d.calendar_section;
            s.notes_section = d.notes_section;
            s.top_bar = d.top_bar.clone();
            s.split_opens.clone_from(&d.split_opens);
            s.split_ratio = d.split_ratio;
            s.focus_timer = d.focus_timer;
            s.task_sidebar = d.task_sidebar.clone();
            s.note_sidebar = d.note_sidebar.clone();
            s.task_home = d.task_home.clone();
            s.calendar_home = d.calendar_home.clone();
            s.note_home = d.note_home.clone();
        }
        SettingsTab::Tasks => {
            s.startup_list = d.startup_list;
            s.startup_task_home = d.startup_task_home;
            s.view = d.view;
            s.sort = d.sort;
            s.show_completed = d.show_completed;
            s.sidebar_list_folders = d.sidebar_list_folders;
            s.new_task_details = d.new_task_details;
            s.due_start.clone_from(&d.due_start);
            s.due_after_min = d.due_after_min;
            s.due_at_min = d.due_at_min;
            s.compact_task_rows = d.compact_task_rows;
            s.task_details = d.task_details;
            s.show_task_tags = d.show_task_tags;
            s.board_group.clone_from(&d.board_group);
            s.auto_urgent_days = d.auto_urgent_days;
            s.auto_archive_days = d.auto_archive_days;
        }
        SettingsTab::Calendar => {
            s.calendar_view = d.calendar_view;
            s.calendar_at_home = d.calendar_at_home;
            s.calendar_weekends = d.calendar_weekends;
            s.calendar_day_start = d.calendar_day_start;
            s.calendar_hour_height = d.calendar_hour_height;
            s.calendar_event_minutes = d.calendar_event_minutes;
            s.calendar_alert_min = d.calendar_alert_min;
        }
        SettingsTab::Notes => {
            s.editor_markdown = d.editor_markdown;
            s.editor_font_size = d.editor_font_size;
            s.editor_max_width = d.editor_max_width;
            s.note_margins = d.note_margins;
            s.note_zoom = d.note_zoom;
            s.note_zoom_pointer = d.note_zoom_pointer;
            s.editor_notebook_paper = d.editor_notebook_paper;
            s.editor_bullets = d.editor_bullets;
            s.editor_list_indent = d.editor_list_indent;
            s.editor_cross_out = d.editor_cross_out;
            s.editor_continue_lists = d.editor_continue_lists;
            s.editor_format_as_you_type = d.editor_format_as_you_type;
            s.editor_format_word = d.editor_format_word;
            s.text_highlighting = d.text_highlighting;
            s.note_equations = d.note_equations;
            s.equation_preview = d.equation_preview;
            s.editor_select_line_first = d.editor_select_line_first;
            s.editor_align_columns = d.editor_align_columns;
            s.editor_paste_plain = d.editor_paste_plain;
            s.clear_headings = d.clear_headings;
            s.clear_lists = d.clear_lists;
            s.clear_links = d.clear_links;
            s.paint_lines = d.paint_lines;
            s.vim_mode = d.vim_mode;
            s.vim_start_insert = d.vim_start_insert;
            s.vim_escape.clone_from(&d.vim_escape);
            s.vim_rows = d.vim_rows;
            s.vim_clipboard = d.vim_clipboard;
            s.vim_ctrl_keys = d.vim_ctrl_keys;
            s.editor_show_toolbar = d.editor_show_toolbar;
            s.editor_show_outline = d.editor_show_outline;
            s.editor_show_word_count = d.editor_show_word_count;
            s.editor_show_zoom = d.editor_show_zoom;
            s.note_counts.clone_from(&d.note_counts);
            s.count_selection = d.count_selection;
            s.count_markup = d.count_markup;
            s.reading_wpm = d.reading_wpm;
            s.editor_show_backlinks = d.editor_show_backlinks;
            s.code_blocks.clone_from(&d.code_blocks);
            s.note_format.clone_from(&d.note_format);
            s.markdown_in_text = d.markdown_in_text;
            s.daily_notebook.clone_from(&d.daily_notebook);
            s.daily_note_tasks = d.daily_note_tasks;
            s.link_suggestions = d.link_suggestions;
            s.link_suggestion_rows = d.link_suggestion_rows;
            s.link_auto_update = d.link_auto_update;
            s.image_storage = d.image_storage;
            s.image_folder.clone_from(&d.image_folder);
            s.image_display = d.image_display;
            s.image_width = d.image_width;
            s.image_max_height = d.image_max_height;
            s.image_beside = d.image_beside;
            s.image_place = d.image_place;
            s.image_mouse = d.image_mouse;
            s.drawing.clone_from(&d.drawing);
            s.paper_margins = d.paper_margins;
            s.notes_rescan_secs = d.notes_rescan_secs;
            s.note_toolbar.clone_from(&d.note_toolbar);
            s.format_toolbars.clone_from(&d.format_toolbars);
        }
        SettingsTab::Focus => {
            s.focus_timer = d.focus_timer;
            s.pomodoro_work_min = d.pomodoro_work_min;
            s.pomodoro_short_break_min = d.pomodoro_short_break_min;
            s.pomodoro_long_break_min = d.pomodoro_long_break_min;
            s.pomodoro_long_every = d.pomodoro_long_every;
            s.pomodoro_auto_start_breaks = d.pomodoro_auto_start_breaks;
            s.pomodoro_auto_start_focus = d.pomodoro_auto_start_focus;
            s.pomodoro_count_sessions = d.pomodoro_count_sessions;
            s.pomodoro_show_seconds = d.pomodoro_show_seconds;
            s.pomodoro_show_task = d.pomodoro_show_task;
        }
        SettingsTab::CommandBar => {
            // What the user wrote or picked there stays, as notes would.
            let own = std::mem::replace(&mut s.command_bar, d.command_bar.clone());
            s.command_bar.aliases = own.aliases;
            s.command_bar.favourites = own.favourites;
        }
        SettingsTab::Notifications => {
            s.notifications = d.notifications;
            s.task_reminder_min = d.task_reminder_min;
            s.day_reminder_days = d.day_reminder_days;
            s.day_reminder_hour = d.day_reminder_hour;
            s.reminder_snooze_min = d.reminder_snooze_min;
            s.pomodoro_notify = d.pomodoro_notify;
        }
        SettingsTab::Updates => {
            s.check_for_updates = d.check_for_updates;
            s.update_frequency.clone_from(&d.update_frequency);
            s.update_weekday = d.update_weekday;
            s.update_hour = d.update_hour;
            s.backup_before_update = d.backup_before_update;
            s.backup_folder.clone_from(&d.backup_folder);
        }
        SettingsTab::Shortcuts | SettingsTab::Mcp | SettingsTab::Advanced | SettingsTab::Archive => {}
    }
}

/// Whether "Restore defaults" would change anything on `tab`.
pub(super) fn differs(tab: SettingsTab, s: &Settings, d: &Settings) -> bool {
    let mut restored = s.clone();
    reset(tab, &mut restored, d);
    restored != *s
}

/// Pages that end with "Restore defaults".
pub(super) fn has_restore(tab: SettingsTab) -> bool {
    !matches!(tab, SettingsTab::Shortcuts | SettingsTab::Mcp | SettingsTab::Advanced | SettingsTab::Archive)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caret::Shape;

    #[test]
    fn every_page_is_in_the_sidebar_once() {
        let pages: Vec<SettingsTab> = SettingsTab::all().collect();
        for page in &pages {
            assert_eq!(pages.iter().filter(|p| *p == page).count(), 1, "{page:?}");
            assert!(!page.label().is_empty() && !page.about().is_empty());
        }
        assert_eq!(pages.len(), 15);
    }

    #[test]
    fn search_finds_by_label_by_other_words_and_by_page() {
        let labels = |q: &str| search(q).iter().map(|e| e.label).collect::<Vec<_>>();
        assert_eq!(labels("clock").first(), Some(&"Clock"));
        assert!(labels("24 hour").contains(&"Clock"));
        assert!(labels("pomodoro").contains(&"Focus timer"));
        // A label that starts with the query comes before one that only mentions it.
        let found = labels("focus");
        assert!(found.iter().position(|l| *l == "Focus timer") < found.iter().position(|l| *l == "Count sessions on tasks"));
        assert!(labels("delete tasks").contains(&"Delete tasks"), "assistant permissions too");
        assert!(labels("NOTIFICATIONS").contains(&"Notifications"), "pages, whatever the case");
        assert!(labels("   ").is_empty());
        assert!(labels("zzzz").is_empty());
        // Every word must match somewhere.
        assert!(!labels("clock banana").contains(&"Clock"));
    }

    #[test]
    fn a_row_hidden_by_another_setting_points_to_that_setting() {
        let entry = |tab, label| *INDEX.iter().find(|e| e.tab == tab && e.label == label).unwrap();
        let mut s = Settings::default();
        assert_eq!(row_to_mark(&entry(SettingsTab::Notes, "Shared folder"), &s), Some("Keep dropped images in"));
        assert_eq!(row_to_mark(&entry(SettingsTab::Fonts, "Headings"), &s), Some("Fonts for"));
        assert_eq!(row_to_mark(&entry(SettingsTab::Fonts, "Text"), &s), Some("Text"));
        assert_eq!(row_to_mark(&entry(SettingsTab::Tasks, "Time from now"), &s), Some("Time from now"));
        assert_eq!(row_to_mark(&entry(SettingsTab::Tasks, "Set time"), &s), Some("Default due time"));
        DueStart::SetTime.id().clone_into(&mut s.due_start);
        assert_eq!(row_to_mark(&entry(SettingsTab::Tasks, "Time from now"), &s), Some("Default due time"));
        assert_eq!(row_to_mark(&entry(SettingsTab::Tasks, "Set time"), &s), Some("Set time"));
        assert_eq!(row_to_mark(&entry(SettingsTab::Notes, "Share the clipboard"), &s), Some("Vim mode"));
        s.vim_mode = true;
        assert_eq!(row_to_mark(&entry(SettingsTab::Notes, "Share the clipboard"), &s), Some("Share the clipboard"));
        s.image_storage = ImageStorage::SharedFolder;
        s.fonts.per_area = true;
        assert_eq!(row_to_mark(&entry(SettingsTab::Notes, "Shared folder"), &s), Some("Shared folder"));
        assert_eq!(row_to_mark(&entry(SettingsTab::Fonts, "Headings"), &s), Some("Headings"));
        assert_eq!(row_to_mark(&entry(SettingsTab::Fonts, "Text"), &s), Some("Fonts for"));
        for (label, shape, color, shown) in [
            ("Cursor thickness", Shape::Block, Tint::Accent, "Cursor thickness"),
            ("Cursor height", Shape::Underline, Tint::Accent, "Cursor style"),
            ("Cursor height", Shape::Block, Tint::Accent, "Cursor height"),
            ("Custom colour", Shape::Line, Tint::Text, "Cursor colour"),
            ("Custom colour", Shape::Line, Tint::Custom, "Custom colour"),
        ] {
            (s.caret.shape, s.caret.color) = (shape.id().to_owned(), color.id().to_owned());
            assert_eq!(row_to_mark(&entry(SettingsTab::Appearance, label), &s), Some(shown));
        }
        let page = Entry { tab: SettingsTab::Notes, group: "", label: "Notes", words: "" };
        assert_eq!(row_to_mark(&page, &s), None);
    }

    #[test]
    fn index_rows_are_unique_on_each_page() {
        for (i, a) in INDEX.iter().enumerate() {
            for b in &INDEX[i + 1..] {
                assert!(!(a.tab == b.tab && a.label == b.label), "{a:?} twice");
            }
        }
    }

    #[test]
    fn restore_defaults_touches_only_its_own_page() {
        let d = Settings::default();
        let mut changed = d.clone();
        changed.clock_24h = true;
        changed.spell_check = false;
        changed.wheel_speed = 200.0;
        changed.zoom = 1.5;
        changed.compact_task_rows = true;
        changed.due_at_min = 9 * 60;
        changed.calendar_weekends = false;
        changed.editor_font_size = 20.0;
        changed.pomodoro_work_min = 50;
        changed.notifications = false;
        changed.top_bar.search = false;
        changed.caret.blink = false;
        changed.fonts.interface = "builtin".into();
        changed.fonts.files = vec!["/fonts/a.ttf".into()];
        changed.shortcuts.insert("settings".into(), vec![]);
        changed.mcp.enabled = true;
        for tab in SettingsTab::all() {
            let mut s = changed.clone();
            reset(tab, &mut s, &d);
            let moved = |f: fn(&Settings) -> bool| f(&s) != f(&changed);
            assert_eq!(moved(|s| s.clock_24h), tab == SettingsTab::General, "{tab:?}");
            assert_eq!(moved(|s| s.spell_check), tab == SettingsTab::General, "{tab:?}");
            assert_eq!(moved(|s| s.wheel_speed == 200.0), tab == SettingsTab::General, "{tab:?}");
            assert_eq!(moved(|s| s.zoom == 1.5), tab == SettingsTab::Appearance, "{tab:?}");
            assert_eq!(moved(|s| s.caret.blink), tab == SettingsTab::Appearance, "{tab:?}");
            assert_eq!(moved(|s| s.compact_task_rows), tab == SettingsTab::Tasks, "{tab:?}");
            assert_eq!(moved(|s| s.due_at_min == 540), tab == SettingsTab::Tasks, "{tab:?}");
            assert_eq!(moved(|s| s.calendar_weekends), tab == SettingsTab::Calendar, "{tab:?}");
            assert_eq!(moved(|s| s.editor_font_size == 20.0), tab == SettingsTab::Notes, "{tab:?}");
            assert_eq!(moved(|s| s.pomodoro_work_min == 50), tab == SettingsTab::Focus, "{tab:?}");
            assert_eq!(moved(|s| s.notifications), tab == SettingsTab::Notifications, "{tab:?}");
            assert_eq!(moved(|s| s.top_bar.search), tab == SettingsTab::Layout, "{tab:?}");
            assert_eq!(moved(|s| s.fonts.interface == "builtin"), tab == SettingsTab::Fonts, "{tab:?}");
            // Never by a page's restore: the font files, shortcuts and assistants.
            assert_eq!(s.fonts.files, changed.fonts.files);
            assert_eq!(s.shortcuts, changed.shortcuts);
            assert_eq!(s.mcp, changed.mcp);
            assert_eq!(differs(tab, &changed, &d), s != changed, "{tab:?}");
        }
        for tab in SettingsTab::all() {
            assert!(!differs(tab, &d, &d), "{tab:?} has nothing to restore from the defaults");
        }
    }
}
