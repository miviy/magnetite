//! Shared application state handed to every view as `&mut AppState`.
//!
//! Views read and mutate the store directly; anything that needs
//! confirmation or app-level handling goes through small request fields
//! (`confirm`, `toasts`, `request_*`).

use std::time::Instant;

use chrono::{Duration, NaiveDate, NaiveDateTime};

pub use crate::model::Smart;
use crate::events::EventStore;
use crate::history::events::EventHistory;
use crate::history::tasks::TaskHistory;
use crate::model::{self, Id, ListOwn, NoteLook, Priority, Settings, SortBy, StartSection, Task, TaskPlace, TaskStore, ViewMode};
use crate::notes::bullets::{ListChoices, OwnLists};
use crate::notes::editor::EditorState;
use crate::notes::marks::NoteOwn;
use crate::notes::store::{NoteStore, OpenNote};
use crate::notes::ui::NotesUi;
use crate::palette::Palette;
use crate::pomodoro::Pomodoro;
use crate::storage::Storage;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Tasks,
    Calendar,
    Notes,
}

impl Section {
    /// Is this section turned on in Settings?
    pub fn enabled(self, settings: &Settings) -> bool {
        match self {
            Section::Tasks => settings.tasks_section,
            Section::Calendar => settings.calendar_section,
            Section::Notes => settings.notes_section,
        }
    }

    /// The first section that is on (Tasks, then Calendar, then Notes).
    pub fn first_enabled(settings: &Settings) -> Section {
        [Section::Tasks, Section::Calendar, Section::Notes].into_iter().find(|s| s.enabled(settings)).unwrap_or(Section::Tasks)
    }

    /// The section to show at launch (Settings > General > Open on launch),
    /// or the first one that is on when that one is off.
    pub fn at_start(settings: &Settings) -> Section {
        let wanted = match settings.start_section() {
            StartSection::Tasks => Section::Tasks,
            StartSection::Calendar => Section::Calendar,
            StartSection::Notes => Section::Notes,
            StartSection::Last => Section::from_id(&settings.last_section).unwrap_or(Section::Tasks),
        };
        if wanted.enabled(settings) { wanted } else { Section::first_enabled(settings) }
    }

    /// The name kept in settings for "where I left off".
    pub fn id(self) -> &'static str {
        match self {
            Section::Tasks => "tasks",
            Section::Calendar => "calendar",
            Section::Notes => "notes",
        }
    }

    pub fn from_id(id: &str) -> Option<Section> {
        [Section::Tasks, Section::Calendar, Section::Notes].into_iter().find(|s| s.id() == id)
    }
}

/// An event picked in the calendar: the event and, for a repeating one, the
/// occurrence that was clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EventRef {
    pub id: Id,
    pub at: Option<NaiveDateTime>,
}

/// What the task area is showing.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Selection {
    /// The Tasks home page: no list in particular. Older versions can't read
    /// it, so it is saved apart (`Resume::home`).
    Home,
    Smart(Smart),
    List(Id),
    /// All lists inside a folder.
    Folder(Id),
    /// One folder inside a list.
    TaskFolder { list: Id, folder: Id },
    Tag(String),
}

impl Selection {
    /// The one list everything shown is in, if it is one.
    pub fn within_list(&self) -> Option<Id> {
        match self {
            Selection::List(list) | Selection::TaskFolder { list, .. } => Some(*list),
            _ => None,
        }
    }
}

impl Default for Selection {
    fn default() -> Self {
        Selection::Smart(Smart::Today)
    }
}

/// What narrows the current task view: typed text and picked tags. A task
/// has to match the text and have every picked tag.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskFilter {
    pub text: String,
    pub tags: Vec<String>,
}

impl TaskFilter {
    /// Nothing is typed (not even a space) and no tag is picked.
    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && self.tags.is_empty()
    }

    /// Whether it can hide tasks.
    pub fn is_active(&self) -> bool {
        !self.text.trim().is_empty() || !self.tags.is_empty()
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.tags.clear();
    }

    pub fn has_tag(&self, tag: &str) -> bool {
        self.tags.iter().any(|t| model::tag_eq(t, tag))
    }

    /// Pick a tag, or stop filtering by it.
    pub fn toggle_tag(&mut self, tag: &str) {
        if self.has_tag(tag) {
            self.tags.retain(|t| !model::tag_eq(t, tag));
        } else {
            self.tags.push(tag.to_owned());
        }
    }

    /// The check for each task; prepares the text once.
    pub fn matcher(&self) -> impl Fn(&Task) -> bool + '_ {
        let needle = self.text.trim().to_lowercase();
        move |t| self.tags.iter().all(|tag| t.has_tag(tag)) && t.matches(&needle)
    }
}

/// Only references into this workspace. Never reopen an outside path
/// supplied by a copied settings file.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Resume {
    #[serde(serialize_with = "save_selection")]
    selection: Selection,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    home: bool,
    task: Option<Id>,
    event: Option<EventRef>,
    day: Option<NaiveDate>,
    note: Option<String>,
    /// The pane's section, where it isn't `Settings::last_section`.
    section: Option<String>,
    /// The other pane of a split screen, and whether it is the left one.
    beside: Option<Box<Resume>>,
    beside_left: bool,
}

impl Resume {
    /// Whether it says this of a pane.
    pub fn is(&self, section: Section, selection: &Selection, task: Option<Id>, event: Option<EventRef>, day: Option<NaiveDate>, note: Option<&str>) -> bool {
        self.section() == section && self.selection() == selection && self.task == task && self.event == event && self.day == day && self.note.as_deref() == note
    }

    /// The notes are elsewhere now: each path becomes what `to` says.
    pub(crate) fn notes_moved(&mut self, to: &dyn Fn(&str) -> String) {
        self.note = self.note.as_deref().map(to);
        if let Some(beside) = &mut self.beside {
            beside.notes_moved(to);
        }
    }

    /// What the task area showed (home is saved apart).
    fn selection(&self) -> &Selection {
        if self.home { &Selection::Home } else { &self.selection }
    }

    pub fn section(&self) -> Section {
        self.section.as_deref().and_then(Section::from_id).unwrap_or(Section::Tasks)
    }
}

fn save_selection<S: serde::Serializer>(selection: &Selection, out: S) -> Result<S::Ok, S::Error> {
    let known = if *selection == Selection::Home { &Selection::default() } else { selection };
    serde::Serialize::serialize(known, out)
}

/// Transient notification shown in the bottom-right corner.
#[derive(Clone, Debug)]
pub struct Toast {
    pub text: String,
    pub kind: ToastKind,
    pub created: Instant,
    /// The deletions its Undo button brings back from the trash.
    pub undo: Vec<crate::trash::Key>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

/// Actions that need a confirmation dialog.
#[derive(Clone, Debug)]
pub enum ConfirmAction {
    Archive(Vec<crate::archive::Key>),
    DeleteList(Id),
    DeleteFolder(Id),
    /// A folder inside a list.
    DeleteTaskFolder { list: Id, folder: Id },
    /// Take a tag off every task.
    DeleteTag(String),
    /// Delete a note or notes folder (moves it to the trash).
    TrashNote(String),
    /// Move a note into another folder, only while both are the `chosen`
    /// ones: `at` a place among its items, or wherever it sorts.
    MoveNote { rel: String, dest: String, at: Option<crate::model::At<String>>, chosen: crate::notes::store::Chosen, copy_images: bool },
    /// Permanently delete the earlier versions of a note.
    ClearNoteHistory(String),
    /// Permanently delete the earlier versions of a task.
    ClearTaskHistory(Id),
    /// Permanently delete the earlier versions of an event.
    ClearEventHistory(Id),
    /// Permanently delete exactly these trash items (the ones the user saw):
    /// notes and folders by name and identity, everything else by key.
    EmptyTrash { notes: Vec<(String, u64)>, items: Vec<crate::trash::Key> },
    QuitWithoutSaving,
}

#[derive(Clone, Debug)]
pub struct Confirm {
    pub title: String,
    pub message: String,
    pub confirm_label: String,
    pub action: ConfirmAction,
}

/// Inline rename / create dialog for lists & folders (handled by app.rs).
#[derive(Clone, Debug)]
pub enum NameDialog {
    NewList { folder: Option<Id> },
    NewFolder,
    /// A folder inside a list, and the task to put in it, if one asked for it.
    NewTaskFolder { list: Id, task: Option<Id> },
    RenameList(Id),
    RenameFolder(Id),
    RenameTaskFolder { list: Id, folder: Id },
    /// Tags for a task (more than one separated by commas).
    NewTag(Id),
    /// Rename a tag on every task.
    RenameTag(String),
}

pub struct AppState {
    pub storage: Storage,
    pub store: TaskStore,
    /// Which tasks are planned on which day (the Plan view, `plan.json`).
    pub plan: crate::plan::Plan,
    /// Earlier versions of tasks (recorded whenever the store is saved).
    pub task_history: TaskHistory,
    pub settings: Settings,
    pub settings_dirty: bool,

    /// Calendars and events (`calendar.json`).
    pub events: EventStore,
    /// Earlier versions of events (recorded whenever the calendar is saved).
    pub event_history: EventHistory,
    /// Event shown in the event editor.
    pub selected_event: Option<EventRef>,
    /// Calendar dialogs and background work (subscriptions, file picker).
    pub cal: crate::views::calendar::planner::CalendarUi,
    /// Events whose alert fired and whose in-app card is still showing:
    /// the event and the start of the occurrence.
    pub event_alerts: Vec<(Id, NaiveDateTime)>,

    pub notes: NoteStore,
    pub open_note: Option<OpenNote>,
    pub editor: EditorState,
    pub notes_ui: NotesUi,

    pub section: Section,
    pub selection: Selection,
    /// Task shown in the detail panel.
    pub selected_task: Option<Id>,
    /// Text and tag filter for the current task view.
    pub filter: TaskFilter,

    pub toasts: Vec<Toast>,
    /// What was deleted and can be restored.
    pub trash: crate::trash::Trash,
    /// While `Some`, every toast's text is also kept here: what a note
    /// operation an assistant asked for told the user, for its answer.
    pub toast_log: Option<Vec<String>>,
    pub confirm: Option<Confirm>,
    pub name_dialog: Option<(NameDialog, String)>,
    pub show_settings: bool,
    pub settings_tab: crate::settings_ui::SettingsTab,
    /// A page was asked for (`settings_ui::open_tab`): show it rather than search results.
    pub settings_tab_asked: bool,
    /// The note or list whose own settings are open.
    pub item_settings: Option<crate::settings_ui::Item>,
    /// Hide sidebar + detail panel (distraction-free writing / focus).
    pub focus_mode: bool,
    /// Request keyboard focus on the quick-add field next frame.
    pub focus_quick_add: bool,
    pub quick_add_text: String,
    /// The folder the quick-add field was opened for (the + of a folder in
    /// the list's window). Counts only while that list is shown.
    pub quick_add_folder: Option<Id>,
    /// The task typed there, as the details panel shows and edits it.
    pub new_task: Option<Box<crate::quickadd::draft::NewTask>>,
    /// The details panel has room beside the tasks (set by the window before drawing).
    pub details_fit: bool,

    pub palette: Palette,
    pub pomodoro: Pomodoro,
    /// Tasks whose reminder fired and whose in-app alert is still showing.
    pub reminder_alerts: Vec<Id>,

    /// Refreshed every frame.
    pub today: NaiveDate,
    pub now: NaiveDateTime,
    /// Last time data was flushed to disk.
    pub last_save: Instant,
    /// The window was opened with the integrated title bar. Changing the
    /// setting takes effect at the next launch, so this can differ from it.
    pub integrated_title_bar: bool,
    /// What the mouse wheel and the trackpad did in this frame.
    pub wheel: crate::scroll::Turned,
    /// When reminders paused because Tasks was turned off. Reminders that came
    /// due since then alert normally when Tasks returns, however long ago.
    pub reminders_paused_since: Option<NaiveDateTime>,
    /// When task reminders were last looked at in this run (`reminders::tick`).
    pub reminders_checked: Option<NaiveDateTime>,
    /// The keyboard shortcuts in effect, built from `settings.shortcuts`.
    pub keymap: crate::shortcuts::Keymap,
    /// Where shortcuts work this frame (set by the window before drawing).
    pub key_scopes: crate::shortcuts::Active,
    /// A shortcut being typed in Settings; all key presses go to it.
    pub recording_shortcut: Option<crate::shortcuts::Recording>,
    /// Font choices that couldn't be used as asked (shown in Settings > Fonts).
    pub font_problems: Vec<String>,
    /// The font files that couldn't be used then.
    pub font_failed_files: Vec<String>,
    /// The file chooser open for a font file, or a file being checked.
    pub font_pick: Option<crate::fonts::Pick>,
    /// A font file passed its check again: rebuild the fonts even if the
    /// settings didn't change.
    pub fonts_stale: bool,
    /// Checking for and installing a new version (Settings > Updates).
    pub updater: crate::updates::Updater,
    /// Backups made before updates (Settings > Updates).
    pub backups: crate::updates::backup::Backups,
    /// A picture folder for assistants being chosen in Settings.
    pub picture_folder_pick: crate::settings_ui::PictureFolderPick,
    /// How this window's Magnetite folder was chosen (`--data-dir` and the
    /// environment keep Settings from changing it).
    pub folder_chosen: crate::folder::Chosen,
    /// A change of folder asked for, for the window to carry out.
    pub folder_request: Option<crate::welcome::FolderChange>,
    /// Rename everything was asked for, for the window to carry out.
    pub rename_request: Option<crate::notes::restyle::Request>,
    /// The style for file names being chosen in Settings.
    pub file_names_ui: crate::settings_ui::FileNamesState,
    /// The welcome, run again from Settings.
    pub welcome: Option<Box<crate::welcome::Wizard>>,
    /// The dialog that moves or changes the folder (Settings > Data & storage).
    pub folder_dialog: Option<Box<crate::welcome::FolderDialog>>,
    /// A document opened from a folder outside the Magnetite folder, shown
    /// in Notes instead of a note. At most one of it and `open_note` is
    /// open: opening either saves and closes the other.
    pub outside: Option<Box<crate::notes::outside::OutsideDoc>>,
    /// The second pane of a split screen. The fields above that say what is
    /// shown are the active pane's (`split::Pane` lists them).
    pub split: crate::split::Split,
}

/// What Magnetite keeps about notes by their paths.
#[derive(Default)]
pub struct NotePlaces {
    pub order: crate::notes::order::NoteOrder,
    pub marks: crate::notes::marks::NoteMarks,
    pub titles: crate::notes::names::NoteTitles,
}

impl AppState {
    #[cfg(test)]
    pub fn new(storage: Storage) -> Self {
        Self::with_title_bar(storage, true)
    }

    pub fn with_title_bar(storage: Storage, integrated_title_bar: bool) -> Self {
        let _ = storage.ensure_dirs();
        let (settings, settings_error) = storage.load_settings();
        // A missing tasks.json loads as a fresh store: not a reason to prune.
        let tasks_file = matches!(storage.tasks_path().try_exists(), Ok(true));
        let (mut store, load_err) = storage.load_tasks();
        let calendar_file = matches!(storage.calendar_path().try_exists(), Ok(true));
        let (mut events, events_err) = storage.load_events();
        // As with tasks: a calendar that can't be read, or whose interrupted
        // save isn't finished, is no reason to drop its history.
        let events_read = calendar_file && events_err.is_none() && !crate::storage::recovery::waiting(&storage.root, crate::storage::CALENDAR_DIR);
        if !events_read {
            events.dirty = false;
        }
        let (mut plan, plan_err) = storage.load_plan();
        // Only how the tree lists notes: a file that can't be read is set
        // aside (and said), and the tree lists them by name.
        let (note_order, order_err) = storage.load_note_order();
        let (note_marks, marks_err) = storage.load_note_marks();
        let (note_titles, titles_err) = storage.load_note_titles();
        let mut toasts = Vec::new();
        let settings_dirty = settings_error.is_some() && matches!(storage.settings_path().try_exists(), Ok(false));
        let tasks_read = tasks_file && load_err.is_none() && !crate::storage::recovery::waiting(&storage.root, crate::storage::TASKS_DIR);
        if !tasks_read && (load_err.is_some() || storage.task_history_path().exists() || storage.plan_path().exists()) {
            // Do not turn recovery defaults into a successful, empty load
            // on the next restart. Persist them only after an actual edit.
            store.dirty = false;
        }
        for e in [load_err, events_err, plan_err, settings_error, order_err, marks_err, titles_err].into_iter().flatten() {
            toasts.push(Toast { text: e, kind: ToastKind::Error, created: Instant::now(), undo: Vec::new() });
        }
        if crate::updates::just_updated() {
            let text = format!("Magnetite {} is installed", env!("CARGO_PKG_VERSION"));
            toasts.push(Toast { text, kind: ToastKind::Success, created: Instant::now(), undo: Vec::new() });
        }
        if let Err(e) = crate::archive::prepare(&storage) {
            toasts.push(Toast { text: format!("Could not prepare the archive: {e}"), kind: ToastKind::Error, created: Instant::now(), undo: Vec::new() });
        }
        // Move old completed tasks out of memory into the archive file.
        if tasks_read {
            if let Err(e) = crate::archive::automatic(&storage, &mut store, &plan, settings.auto_archive_days) {
                toasts.push(Toast { text: format!("Tasks stayed active. Archive error: {e}"), kind: ToastKind::Error, created: Instant::now(), undo: Vec::new() });
            }
        }
        let task_history = TaskHistory::open(storage.task_history_path(), &store, &storage.tasks_path());
        // A missing or damaged task file is no evidence that the user
        // deleted every task. Keep both history and plan intact.
        if tasks_read {
            // Nor is a record in the trash that this version can't read.
            let trashed = storage.trashed_tasks();
            let tidied = if let Ok(None) = trashed { Ok(()) } else {
                task_history.compact(&store, |visit| {
                    storage.for_each_archived(|t| visit(&t))?;
                    storage.trash_records(crate::trash::Bin::Tasks, |r| r.item.tasks().iter().for_each(&mut *visit)).map(drop)
                })
            };
            if let Err(e) = tidied {
                toasts.push(Toast { text: format!("Could not tidy the task history: {e}"), kind: ToastKind::Error, created: Instant::now(), undo: Vec::new() });
            }
            if let Ok(Some(trashed)) = trashed {
                plan.prune(&store, &trashed);
            }
        }
        let mut st = Self::from_parts(storage, settings, store, events, task_history, NotePlaces { order: note_order, marks: note_marks, titles: note_titles });
        if events_read {
            let known = st.storage.trash_records(crate::trash::Bin::Calendar, |_| {});
            let tidied = if let Ok(false) = known { Ok(()) } else {
                st.event_history.compact(&st.events, |visit| {
                    st.storage.for_each_archived_event(|e| visit(&e))?;
                    st.storage.trash_records(crate::trash::Bin::Calendar, |r| r.item.events().iter().for_each(&mut *visit)).map(drop)
                })
            };
            if let Err(e) = tidied {
                toasts.push(Toast { text: format!("Could not tidy the event history: {e}"), kind: ToastKind::Error, created: Instant::now(), undo: Vec::new() });
            }
        }
        st.plan = plan;
        st.settings_dirty = settings_dirty;
        st.toasts = toasts;
        st.integrated_title_bar = integrated_title_bar;
        if st.settings.start_section() == StartSection::Last {
            if let Some(mut last) = st.settings.resume.clone() {
                let beside = last.beside.take();
                let left = last.beside_left;
                last.section = Some(st.section.id().to_owned());
                st.go_to_spot(last);
                if let Some(beside) = beside {
                    st.resume_beside(*beside, left);
                }
            }
        }
        st
    }

    /// The state over stores already loaded, without the window's start-up
    /// housekeeping (archiving, tidying the task history, toasts): for an
    /// assistant's note operation while the window is closed.
    pub fn from_parts(
        storage: Storage,
        settings: Settings,
        store: TaskStore,
        events: EventStore,
        task_history: TaskHistory,
        places: NotePlaces,
    ) -> Self {
        let first_section = Section::at_start(&settings);
        let keymap = crate::shortcuts::Keymap::new(&settings.shortcuts);
        let mut notes = NoteStore::new(storage.notes_root());
        notes.markdown_in_text = settings.markdown_in_text;
        if let Some(folder) = crate::notes::images::attach::clean_folder(&settings.image_folder) {
            notes.image_folder = folder;
        }
        notes.naming = settings.file_names;
        notes.order = places.order;
        notes.marks = places.marks;
        notes.titles = places.titles;
        notes.scan();
        let event_history = EventHistory::open(storage.event_history_path(), &events, &storage.calendar_path());
        Self {
            storage,
            store,
            plan: Default::default(),
            task_history,
            selection: if settings.startup_task_home { Selection::Home } else { Selection::Smart(settings.startup_list) },
            settings,
            settings_dirty: false,
            events,
            event_history,
            selected_event: None,
            cal: Default::default(),
            event_alerts: Vec::new(),
            notes,
            open_note: None,
            editor: EditorState::default(),
            notes_ui: NotesUi::default(),
            section: first_section,
            selected_task: None,
            filter: TaskFilter::default(),
            toasts: Vec::new(),
            trash: Default::default(),
            toast_log: None,
            confirm: None,
            name_dialog: None,
            show_settings: false,
            item_settings: None,
            settings_tab: Default::default(),
            settings_tab_asked: false,
            focus_mode: false,
            focus_quick_add: false,
            quick_add_text: String::new(),
            quick_add_folder: None,
            new_task: None,
            details_fit: false,
            palette: Palette::default(),
            pomodoro: Pomodoro::default(),
            reminder_alerts: Vec::new(),
            today: model::today(),
            now: model::now(),
            last_save: Instant::now(),
            integrated_title_bar: true,
            wheel: Default::default(),
            reminders_paused_since: None,
            reminders_checked: None,
            keymap,
            key_scopes: Default::default(),
            recording_shortcut: None,
            font_problems: Vec::new(),
            font_failed_files: Vec::new(),
            font_pick: None,
            fonts_stale: false,
            updater: Default::default(),
            backups: Default::default(),
            picture_folder_pick: None,
            folder_chosen: crate::folder::Chosen::Saved,
            folder_request: None,
            rename_request: None,
            file_names_ui: Default::default(),
            welcome: None,
            folder_dialog: None,
            outside: None,
            split: Default::default(),
        }
    }

    /// Rebuild the shortcuts after `settings.shortcuts` changed.
    pub fn sync_keymap(&mut self) {
        if !self.keymap.is_for(&self.settings.shortcuts) {
            self.keymap = crate::shortcuts::Keymap::new(&self.settings.shortcuts);
        }
    }

    /// Read notes the way Settings asks: with `==highlighted==` text or not,
    /// and with equations or not.
    pub fn sync_markdown(&mut self) {
        let highlighting = crate::notes::markdown::set_highlighting(self.settings.text_highlighting);
        if crate::notes::math::dollars::enable(self.settings.note_equations) || highlighting {
            self.editor.read_again();
            self.notes_ui.read_again();
        }
    }

    // ----- toasts ------------------------------------------------------

    pub fn toast(&mut self, text: impl Into<String>) {
        self.push_toast(text.into(), ToastKind::Info, Vec::new());
    }
    pub fn toast_ok(&mut self, text: impl Into<String>) {
        self.push_toast(text.into(), ToastKind::Success, Vec::new());
    }
    pub fn toast_err(&mut self, text: impl Into<String>) {
        self.push_toast(text.into(), ToastKind::Error, Vec::new());
    }
    /// What an AI assistant just changed, with an undo for a deletion.
    pub fn assistant_toast(&mut self, text: String, undo: Vec<crate::trash::Key>) {
        self.push_toast(text, ToastKind::Info, undo);
    }
    /// Say that something was deleted, with an undo for what went to the
    /// trash since `before` (`trash::marks`).
    pub fn deleted_toast(&mut self, text: String, before: [u32; 2]) {
        let undo = crate::trash::deleted_since(self, before);
        self.push_toast(text, ToastKind::Info, undo);
    }
    fn push_toast(&mut self, text: String, kind: ToastKind, undo: Vec<crate::trash::Key>) {
        // Keep at most a handful; collapse exact repeats of plain messages.
        // A toast that can undo something is never merged away.
        self.toasts.retain(|t| !undo.is_empty() || t.text != text || !t.undo.is_empty());
        if self.toasts.len() >= 4 {
            // An undo is lost with its toast, so plain messages go first.
            let plain = self.toasts.iter().position(|t| t.undo.is_empty());
            self.toasts.remove(plain.unwrap_or(0));
        }
        if let Some(log) = self.toast_log.as_mut() {
            log.push(text.clone());
        }
        self.toasts.push(Toast { text, kind, created: Instant::now(), undo });
    }

    /// Delete a whole event, offering Undo in a toast.
    pub fn delete_event_with_undo(&mut self, id: Id) {
        let before = crate::trash::marks(self);
        if let Some(e) = self.events.delete(id) {
            if self.selected_event.is_some_and(|r| r.id == id) {
                self.selected_event = None;
            }
            self.deleted_toast(format!("Deleted \u{201c}{}\u{201d}", crate::widgets::ellipsize(&e.title, 40)), before);
        }
    }

    /// Show an event in the editor (and only that).
    pub fn select_event(&mut self, id: Id, at: Option<NaiveDateTime>) {
        self.selected_task = None;
        self.selected_event = Some(EventRef { id, at });
    }

    /// Delete a task, offering Undo in a toast.
    pub fn delete_task_with_undo(&mut self, id: Id) {
        let before = crate::trash::marks(self);
        if let Some(t) = self.store.delete_task(id) {
            if self.selected_task == Some(id) {
                self.selected_task = None;
            }
            self.deleted_toast(format!("Deleted \u{201c}{}\u{201d}", crate::widgets::ellipsize(&t.title, 40)), before);
        }
    }

    // ----- selection helpers ------------------------------------------

    /// Show the Tasks home page.
    pub fn go_task_home(&mut self) {
        self.section = Section::Tasks;
        self.selected_task = None;
        self.selection = Selection::Home;
        self.filter.clear();
    }

    pub fn select_task(&mut self, id: Id) {
        self.selected_event = None;
        self.selected_task = Some(id);
    }

    /// Open the details of a task that was just created (Settings > Tasks).
    /// On a narrow window they would cover the tasks, so nothing opens there.
    pub fn show_new_task(&mut self, id: Id) {
        if self.settings.new_task_details && self.details_fit {
            self.select_task(id);
        }
    }

    /// List new tasks go into for the current selection.
    pub fn default_list_for_selection(&self) -> Id {
        match &self.selection {
            Selection::List(id) | Selection::TaskFolder { list: id, .. } if self.store.list(*id).is_some() => *id,
            Selection::Folder(f) => self
                .store
                .lists_in(Some(*f))
                .first()
                .map(|l| l.id)
                .unwrap_or_else(|| self.store.inbox_id()),
            _ => self.store.inbox_id(),
        }
    }

    /// Where new tasks go for the current selection: its list and, when a
    /// folder of the list is selected, that folder.
    pub fn default_place_for_selection(&self) -> TaskPlace {
        let list = self.default_list_for_selection();
        let folder = match self.selection {
            Selection::TaskFolder { folder, .. } => Some(folder),
            _ => None,
        };
        self.store.valid_place(TaskPlace { list, folder })
    }

    pub fn selection_title(&self) -> String {
        match &self.selection {
            Selection::Home => "Home".to_string(),
            Selection::TaskFolder { list, folder } => self.store.place_name(TaskPlace { list: *list, folder: Some(*folder) }),
            Selection::Smart(s) => s.label().to_string(),
            Selection::List(id) => self.store.list(*id).map(|l| l.name.clone()).unwrap_or_else(|| "List".into()),
            Selection::Folder(id) => {
                self.store.folder(*id).map(|f| f.name.clone()).unwrap_or_else(|| "Folder".into())
            }
            Selection::Tag(t) => format!("#{t}"),
        }
    }

    /// Where this pane is, to come back to it.
    pub fn spot(&self) -> Resume {
        Resume {
            home: self.selection == Selection::Home,
            selection: self.selection.clone(),
            task: self.selected_task,
            event: self.selected_event,
            day: self.cal.selected_day,
            note: self.open_note.as_ref().map(|n| n.rel.clone()),
            section: Some(self.section.id().to_owned()),
            beside: None,
            beside_left: false,
        }
    }

    /// Show again what a pane showed (not what is gone since).
    pub fn go_to_spot(&mut self, spot: Resume) {
        self.section = spot.section();
        self.selection = spot.selection().clone();
        self.selected_task = spot.task;
        self.selected_event = spot.event;
        self.cal.selected_day = spot.day.filter(|day| {
            day.signed_duration_since(NaiveDate::MIN).num_days() > 366
                && NaiveDate::MAX.signed_duration_since(*day).num_days() > 366
        });
        self.validate_section();
        self.validate_selection();
        if let Some(rel) = spot.note.filter(|rel| self.settings.notes_section && !self.only_beside(rel) && self.notes.notes().any(|n| n.rel == *rel)) {
            let section = self.section;
            self.open_note(&rel);
            self.section = section;
        }
    }

    /// Fall back to Today if the selected list/folder no longer exists.
    /// Keep the window on a section that is turned on.
    pub fn validate_section(&mut self) {
        if !self.section.enabled(&self.settings) {
            self.section = Section::first_enabled(&self.settings);
        }
        if !self.settings.tasks_section {
            self.selected_task = None;
        }
        if !self.settings.calendar_section {
            self.selected_event = None;
        }
    }

    /// Remember only saved objects, and only when asked to resume.
    pub fn remember_section(&mut self) {
        if self.settings.start_section() != StartSection::Last {
            // Changing the startup preference already schedules its save.
            self.settings.resume = None;
            return;
        }
        let note = self.open_note.as_ref().map(|n| n.rel.as_str());
        if self.settings.last_section == self.section.id() && self.settings.resume.as_ref().is_some_and(|r| {
            *r.selection() == self.selection && r.task == self.selected_task && r.event == self.selected_event
                && r.day == self.cal.selected_day && r.note.as_deref() == note
                && r.beside_left == self.beside_left() && self.beside_is_at(r.beside.as_deref())
        }) {
            return;
        }
        self.section.id().clone_into(&mut self.settings.last_section);
        self.settings.resume = Some(Resume {
            home: self.selection == Selection::Home,
            selection: self.selection.clone(),
            task: self.selected_task,
            event: self.selected_event,
            day: self.cal.selected_day,
            note: self.open_note.as_ref().map(|n| n.rel.clone()),
            section: None,
            beside: self.spot_beside().map(Box::new),
            beside_left: self.beside_left(),
        });
        self.settings_dirty = true;
    }

    /// How many sections are turned on.
    pub fn section_count(&self) -> usize {
        [Section::Tasks, Section::Calendar, Section::Notes].into_iter().filter(|s| s.enabled(&self.settings)).count()
    }

    pub fn validate_selection(&mut self) {
        // A folder that is gone leaves its list.
        if let Selection::TaskFolder { list, folder } = self.selection {
            if self.store.task_folder(list, folder).is_none() {
                self.selection = Selection::List(list);
            }
        }
        let ok = match &self.selection {
            Selection::List(id) => self.store.list(*id).is_some(),
            Selection::Folder(id) => self.store.folder(*id).is_some(),
            _ => true,
        };
        if !ok {
            self.selection = Selection::default();
        }
        if self.selected_task.is_some_and(|id| self.store.task(id).is_none()) {
            self.selected_task = None;
        }
        if let Some(r) = self.selected_event {
            match self.events.event(r.id) {
                None => self.selected_event = None,
                // The occurrence moved (a refresh, an undo): show the event itself.
                Some(e) if r.at.is_some_and(|at| !e.occurs_at(at)) => {
                    self.selected_event = Some(EventRef { id: r.id, at: None });
                }
                Some(_) => {}
            }
        }
    }

    // ----- queries -----------------------------------------------------

    /// Does `t` belong to the current selection (ignoring done-ness,
    /// the text filter and sorting)?
    pub fn in_selection(&self, t: &Task) -> bool {
        let today = self.today;
        match &self.selection {
            // It has no list of its own.
            Selection::Home => false,
            Selection::Smart(Smart::Today) => {
                !t.is_deferred(today) && t.due.is_some_and(|d| d <= today)
                    || t.is_done() && t.completed.is_some_and(|c| c.date() == today)
            }
            Selection::Smart(Smart::Upcoming) => {
                !t.is_deferred(today) && t.due.is_some_and(|d| d <= today + Duration::days(7))
            }
            Selection::Smart(Smart::All) => true,
            Selection::Smart(Smart::Important) => t.is_important(),
            Selection::Smart(Smart::Someday) => t.due.is_none(),
            Selection::Smart(Smart::Completed) => t.is_done(),
            Selection::List(id) => t.list == *id,
            Selection::TaskFolder { list, folder } => t.list == *list && t.folder == Some(*folder),
            Selection::Folder(f) => self.store.list(t.list).is_some_and(|l| l.folder == Some(*f)),
            Selection::Tag(tag) => t.has_tag(tag),
        }
    }

    // The task view's settings: those of the list it shows where that list
    // has its own, else the app's. Changing one from the view (its header, a
    // shortcut, the palette) changes the one in effect.

    pub fn list_own(&self) -> ListOwn {
        self.selection.within_list().and_then(|id| self.store.list(id)).map(|l| l.own).unwrap_or_default()
    }

    pub fn view(&self) -> ViewMode {
        match self.list_own().view.unwrap_or(self.settings.view) {
            // The plan has no place for all that is completed.
            ViewMode::Plan if self.selection == Selection::Smart(Smart::Completed) => ViewMode::List,
            view => view,
        }
    }

    pub fn sort(&self) -> SortBy {
        self.list_own().sort.unwrap_or(self.settings.sort)
    }

    pub fn show_completed_setting(&self) -> bool {
        self.list_own().show_completed.unwrap_or(self.settings.show_completed)
    }

    pub fn compact_task_rows(&self) -> bool {
        self.list_own().compact_rows.unwrap_or(self.settings.compact_task_rows)
    }

    /// Change that list's own choice if it has one, else the app's.
    fn set_shown<T: PartialEq>(&mut self, list: Option<Id>, value: T, own: impl Fn(&mut ListOwn) -> &mut Option<T>, app: impl Fn(&mut Settings) -> &mut T) {
        let mut shown = list.and_then(|id| self.store.list(id)).map(|l| l.own).unwrap_or_default();
        match (own(&mut shown), list) {
            (Some(now), Some(id)) => {
                if *now != value {
                    *now = value;
                    if let Some(list) = self.store.list_mut(id) {
                        list.own = shown;
                    }
                }
            }
            _ => {
                let now = app(&mut self.settings);
                if *now != value {
                    *now = value;
                    self.settings_dirty = true;
                }
            }
        }
    }

    pub fn set_view(&mut self, view: ViewMode) {
        // The home page has no views, and completed tasks have no plan:
        // show today's tasks that way.
        if self.selection == Selection::Home || view == ViewMode::Plan && self.selection == Selection::Smart(Smart::Completed) {
            self.selection = Selection::default();
        }
        self.set_shown(self.selection.within_list(), view, |o| &mut o.view, |s| &mut s.view);
    }

    pub fn set_sort(&mut self, sort: SortBy) {
        self.set_shown(self.selection.within_list(), sort, |o| &mut o.sort, |s| &mut s.sort);
    }

    pub fn set_show_completed(&mut self, on: bool) {
        self.set_shown(self.selection.within_list(), on, |o| &mut o.show_completed, |s| &mut s.show_completed);
    }

    /// Hide the folders inside a list from the sidebar: this list's if it has
    /// its own choice, else every list's.
    pub fn hide_sidebar_folders(&mut self, list: Id) {
        self.set_shown(Some(list), false, |o| &mut o.sidebar_folders, |s| &mut s.sidebar_list_folders);
    }

    /// How the open note is shown: with its own settings over the app's.
    pub fn note_look(&self) -> NoteLook {
        let own = self.open_note.as_ref().map(|n| self.notes.marks.own(&n.rel)).unwrap_or_default();
        self.settings.note_look(own)
    }

    /// Change the open note's own choice if it has one, else the app's.
    pub fn toggle_note_look(&mut self, own: impl Fn(&mut NoteOwn) -> &mut Option<bool>, app: impl Fn(&mut Settings) -> &mut bool) {
        self.change_note_look(own, app, |on| *on = !*on);
    }

    /// Zoom the open note: its own zoom if it has one, else that of all notes.
    pub fn set_note_zoom(&mut self, zoom: f32) {
        let zoom = crate::notes::page::whole_percent(zoom);
        if zoom != self.note_look().zoom {
            self.change_note_look(|o| &mut o.zoom, |s| &mut s.note_zoom, |z| *z = zoom);
        }
    }

    fn change_note_look<T>(
        &mut self,
        own: impl Fn(&mut NoteOwn) -> &mut Option<T>,
        app: impl Fn(&mut Settings) -> &mut T,
        change: impl FnOnce(&mut T),
    ) {
        if let Some(rel) = self.open_note.as_ref().map(|n| n.rel.as_str()) {
            let mut shown = self.notes.marks.own(rel);
            if let Some(value) = own(&mut shown) {
                change(value);
                self.notes.set_own(rel, shown);
                return;
            }
        }
        change(app(&mut self.settings));
        self.settings_dirty = true;
    }

    /// How lists look in the note at `rel`, or in a document opened from
    /// another folder, for the toolbar's list menus.
    pub fn list_choices(&self, rel: Option<&str>) -> ListChoices {
        let own = rel.map(|rel| self.notes.marks.own(rel));
        let look = self.settings.note_look(own.unwrap_or_default());
        ListChoices {
            bullets: look.lists.bullets,
            cross_out: look.lists.cross_out,
            own: own.map(|own| OwnLists { bullets: own.bullets.is_some(), cross_out: own.cross_out.is_some() }),
            source: look.markdown,
        }
    }

    /// Keep what a list menu changed: in the note where the choice is its
    /// own, else in the app's settings.
    pub fn set_list_choices(&mut self, rel: Option<&str>, was: ListChoices, now: ListChoices) {
        if now == was {
            return;
        }
        if let (Some(rel), Some(own)) = (rel, now.own) {
            let mut kept = self.notes.marks.own(rel);
            kept.bullets = own.bullets.then_some(now.bullets);
            kept.cross_out = own.cross_out.then_some(now.cross_out);
            self.notes.set_own(rel, kept);
        }
        // A choice that was the note's own until now leaves the app's alone.
        let app = |own: fn(OwnLists) -> bool| [was, now].iter().all(|l| !l.own.is_some_and(own));
        if app(|own| own.bullets) && now.bullets != was.bullets {
            self.settings.editor_bullets = now.bullets;
            self.settings_dirty = true;
        }
        if app(|own| own.cross_out) && now.cross_out != was.cross_out {
            self.settings.editor_cross_out = now.cross_out;
            self.settings_dirty = true;
        }
    }

    /// A dialog, or the palette, has the keyboard.
    pub fn dialog_open(&self) -> bool {
        self.show_settings || self.notes_ui.drawing.is_some() || self.item_settings.is_some() || self.confirm.is_some() || self.name_dialog.is_some() || self.palette.open
    }

    /// Does the current selection show its completed tasks? By the setting in
    /// effect (Settings > Tasks > Show completed tasks, or the list's own);
    /// the Completed list always does.
    pub fn shows_completed(&self) -> bool {
        self.show_completed_setting() || self.selection == Selection::Smart(Smart::Completed)
    }

    /// Tasks for the current selection, filtered and sorted.
    ///
    /// * `include_done`: include completed tasks regardless of the
    ///   "show completed" setting (Board/Matrix/Calendar decide themselves).
    pub fn query_tasks(&self, include_done: bool) -> Vec<&Task> {
        let matches = self.filter.matcher();
        let show_done = include_done || self.shows_completed();
        let mut v: Vec<&Task> = self
            .store
            .tasks
            .iter()
            .filter(|t| self.in_selection(t))
            .filter(|t| show_done || !t.is_done())
            .filter(|t| matches(t))
            .collect();
        sort_tasks(&mut v, self.sort(), &self.selection);
        v
    }

    /// Stable IDs for views that change the store while handling input.
    pub fn query(&self, include_done: bool) -> Vec<Id> {
        self.query_tasks(include_done).into_iter().map(|t| t.id).collect()
    }

    /// Open (not done) task counts for the sidebar badge.
    pub fn count_for(&self, sel: &Selection) -> usize {
        let today = self.today;
        self.store
            .tasks
            .iter()
            .filter(|t| !t.is_done())
            .filter(|t| match sel {
                Selection::Home => false,
                Selection::Smart(Smart::Today) => !t.is_deferred(today) && t.due.is_some_and(|d| d <= today),
                Selection::Smart(Smart::Upcoming) => {
                    !t.is_deferred(today) && t.due.is_some_and(|d| d <= today + Duration::days(7))
                }
                Selection::Smart(Smart::All) => true,
                Selection::Smart(Smart::Important) => t.is_important(),
                Selection::Smart(Smart::Someday) => t.due.is_none(),
                Selection::Smart(Smart::Completed) => false,
                Selection::List(id) => t.list == *id,
                Selection::TaskFolder { list, folder } => t.list == *list && t.folder == Some(*folder),
                Selection::Folder(f) => self.store.list(t.list).is_some_and(|l| l.folder == Some(*f)),
                Selection::Tag(tag) => t.has_tag(tag),
            })
            .count()
    }

    /// Open a note in the editor, saving the current one (or the document
    /// from another folder) first. Returns false (and toasts) on failure,
    /// and where the other pane shows it: that one becomes active.
    pub fn open_note(&mut self, rel: &str) -> bool {
        if self.open_note.as_ref().is_some_and(|n| n.rel == rel) {
            self.section = Section::Notes;
            self.notes_ui.note_opened();
            return true;
        }
        let Some(rel) = self.note_to_open(rel) else { return false };
        // The document from another folder is saved, and closed only once
        // the note is open: if the note can't be, it stays.
        if !self.save_open_note() || !self.flush_outside() { return false; }
        match self.notes.open(&rel) {
            Ok(n) => {
                self.outside = None;
                self.open_note = Some(n);
                // It shows instead of the graph.
                self.notes_ui.note_opened();
                crate::notes::ui::check_auto_name(self);
                self.editor.on_note_opened();
                self.section = Section::Notes;
                true
            }
            Err(e) => {
                self.toast_err(format!("Could not open note: {e}"));
                false
            }
        }
    }

    /// Atomic replacement can reset a file's birth time. Remember it before
    /// the first write to the note at `rel`, without changing its format.
    pub(crate) fn remember_created(&mut self, rel: &str) {
        let key = crate::notes::path_key(rel);
        if !self.store.note_created.contains_key(key.as_ref()) {
            if let Ok(time) = self.notes.abs(rel).and_then(std::fs::metadata).and_then(|m| m.created()) {
                self.store.note_created.insert(key.into_owned(), chrono::DateTime::<chrono::Local>::from(time).date_naive());
                self.store.dirty = true;
            }
        }
    }

    /// Save the open note if it has unsaved changes.
    pub fn flush_note(&mut self) -> bool {
        if let Some(rel) = self.open_note.as_ref().filter(|n| n.is_dirty()).map(|n| n.rel.clone()) {
            self.remember_created(&rel);
        }
        let Some(note) = self.open_note.as_mut() else { return true };
        // Saving puts a new file in the note's place. A question about moving
        // the note is about that file now, if it was about the one replaced
        // (and not one another program put there, which was set aside).
        let asked = match self.confirm.as_mut().map(|c| &mut c.action) {
            Some(ConfirmAction::MoveNote { rel, chosen, .. }) if *rel == note.rel => Some(chosen),
            _ => None,
        };
        let asked = asked.filter(|c| self.notes.identity_of(&note.rel) == Some(c.file));
        let result = self.notes.save(note);
        if let (Some(chosen), Ok(None), Some(id)) = (asked, &result, self.notes.identity_of(&note.rel)) {
            chosen.file = id;
        }
        self.report_history_warning();
        match result {
            Ok(Some(backup)) => {
                self.notes.scan();
                self.toast(format!("Saved note. External edits were kept in {backup}"));
                crate::notes::ui::note_saved(self);
                true
            }
            Ok(None) => {
                crate::notes::ui::note_saved(self);
                true
            }
            Err(e) => {
                self.toast_err(format!("Could not save note: {e}"));
                false
            }
        }
    }

    /// Save the document open from another folder if it has unsaved
    /// changes. Returns false (and says why) when it couldn't be saved; a
    /// version another app saved waits for the user's choice, which the
    /// page above the text asks for.
    pub fn flush_outside(&mut self) -> bool {
        use crate::notes::outside::{SaveError, Saved};
        let Some(doc) = self.outside.as_mut() else { return true };
        let was_waiting = doc.conflict.is_some();
        let was_elsewhere = doc.elsewhere;
        let was_refused = doc.refused;
        let result = doc.save();
        let name = doc.label().to_owned();
        match result {
            Ok(Saved::Nothing | Saved::Written) => true,
            Ok(Saved::Recreated) => {
                self.toast(format!("\u{201c}{name}\u{201d} had been moved or deleted, so it was saved again in its folder"));
                true
            }
            Err(SaveError::Elsewhere) => {
                if !was_elsewhere {
                    self.toast_err(format!("\u{201c}{name}\u{201d} now leads to another place, so it wasn\u{2019}t saved. Your text is still open."));
                }
                false
            }
            Err(SaveError::Changed) => {
                if !was_waiting {
                    self.toast_err(format!("\u{201c}{name}\u{201d} was changed in another app. Choose which version to keep, above the text."));
                }
                false
            }
            Err(SaveError::Refused(why)) => {
                if was_refused != Some(why) {
                    self.toast_err(format!("\u{201c}{name}\u{201d} wasn\u{2019}t saved: {why}."));
                }
                false
            }
            Err(e) => {
                self.toast_err(format!("Could not save \u{201c}{name}\u{201d}: {e}"));
                false
            }
        }
    }

    /// Close the document open from another folder, saving it first. It
    /// stays open (and false is returned) when it couldn't be saved.
    pub fn leave_outside(&mut self) -> bool {
        if self.outside.is_none() {
            return true;
        }
        if !self.flush_outside() {
            return false;
        }
        self.outside = None;
        true
    }

    /// Save edits and apply the naming policy. Explicit file operations use
    /// flush_note directly so their source path stays valid during the move.
    pub fn save_open_note(&mut self) -> bool {
        let before = self.open_note.as_ref().map(|n| n.saved_hash);
        if !self.flush_note() {
            return false;
        }
        if self.open_note.as_ref().map(|n| n.saved_hash) != before || crate::notes::ui::rename_pending(self) {
            crate::notes::ui::follow_first_line(self);
            // The new name can rewrite links in the note itself (a link that
            // would now open the note it is in). Save those as well, before a
            // caller replaces the open note.
            if self.open_note.as_ref().is_some_and(|n| n.is_dirty()) {
                return self.flush_note();
            }
        }
        true
    }

    /// A version history problem from a note operation that otherwise worked.
    pub fn report_history_warning(&mut self) {
        if let Some(warning) = self.notes.history_warning.take() {
            self.toast_err(warning);
        }
        if let Some(warning) = self.notes.image_warning.take() {
            self.toast_err(warning);
        }
    }

    /// Save the task store if it changed, keeping earlier versions of edited
    /// tasks first. A history problem is reported but never blocks the save.
    pub fn save_tasks(&mut self) -> std::io::Result<()> {
        if self.store.dirty {
            if let Err(e) = self.task_history.record(&self.store) {
                self.toast_err(format!("Saved, but could not keep earlier versions of tasks: {e}"));
            }
        }
        self.storage.save_tasks(&mut self.store)
    }

    /// Save the calendar if it changed, keeping earlier versions of edited
    /// events first, the way [`Self::save_tasks`] does for tasks.
    pub fn save_events(&mut self) -> std::io::Result<()> {
        if self.events.dirty {
            if let Err(e) = self.event_history.record(&self.events) {
                self.toast_err(format!("Saved, but could not keep earlier versions of events: {e}"));
            }
        }
        self.storage.save_events(&mut self.events)
    }

    /// The settings as they are to be saved: while the welcome runs again,
    /// with the look from before it, which stays until Done.
    pub fn committed_settings(&self) -> std::borrow::Cow<'_, Settings> {
        match self.welcome.as_ref().and_then(|w| w.before_look()) {
            Some(before) => {
                let mut settings = self.settings.clone();
                before.apply(&mut settings);
                std::borrow::Cow::Owned(settings)
            }
            None => std::borrow::Cow::Borrowed(&self.settings),
        }
    }

    /// Save what is kept by a note's path: the order, pins, stars, notes'
    /// own settings and titles. Says what couldn't be saved, and returns whether all was.
    pub fn save_note_places(&mut self) -> bool {
        let order = self.storage.save_note_order(&mut self.notes.order);
        let marks = self.storage.save_note_marks(&mut self.notes.marks);
        let titles = self.storage.save_note_titles(&mut self.notes.titles);
        let saved = order.is_ok() && marks.is_ok() && titles.is_ok();
        if let Err(e) = order {
            self.toast_err(format!("Could not save the order of your notes: {e}"));
        }
        if let Err(e) = marks {
            self.toast_err(format!("Could not save your notes' pins, stars and settings: {e}"));
        }
        if let Err(e) = titles {
            self.toast_err(format!("Could not save your notes' titles: {e}"));
        }
        saved
    }

    pub fn save_all(&mut self) -> bool {
        // A filename change can also update a task link and its naming record.
        let mut saved = self.in_each(Self::save_open_note);
        // Renaming one pane's note can change links in the other's.
        saved &= self.in_each(Self::flush_note);
        self.remember_section();
        saved &= self.in_each(Self::flush_outside);
        if let Err(e) = self.save_tasks() {
            self.toast_err(format!("Could not save tasks: {e}"));
            saved = false;
        }
        if let Err(e) = self.save_events() {
            self.toast_err(format!("Could not save the calendar: {e}"));
            saved = false;
        }
        if let Err(e) = self.storage.save_plan(&mut self.plan) {
            self.toast_err(format!("Could not save the plan: {e}"));
            saved = false;
        }
        saved &= self.save_note_places();
        saved &= crate::notes::drawing::session::keep(self);
        if self.settings_dirty {
            match self.storage.save_settings(&self.committed_settings()) {
                Ok(()) => self.settings_dirty = false,
                Err(e) => {
                    self.toast_err(format!("Could not save settings: {e}"));
                    saved = false;
                }
            }
        }
        if saved {
            self.last_save = Instant::now();
            true
        } else {
            false
        }
    }

}

/// Sort helper shared by views.
pub fn sort_tasks(v: &mut [&Task], sort: SortBy, sel: &Selection) {
    // Smart date lists read best sorted by date unless the user chose otherwise.
    let sort = match (sort, sel) {
        (SortBy::Manual, Selection::Smart(Smart::Today | Smart::Upcoming)) => SortBy::Due,
        (s, _) => s,
    };
    match sort {
        SortBy::Manual => v.sort_by_key(|t| (t.is_done(), t.list, t.order, t.id)),
        SortBy::Due => v.sort_by(|a, b| {
            a.is_done()
                .cmp(&b.is_done())
                .then_with(|| match (a.due_datetime(), b.due_datetime()) {
                    (Some(x), Some(y)) => x.cmp(&y),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                })
                .then_with(|| b.priority.cmp(&a.priority))
                .then_with(|| a.order.cmp(&b.order))
        }),
        SortBy::Priority => v.sort_by(|a, b| {
            a.is_done()
                .cmp(&b.is_done())
                .then_with(|| b.priority.cmp(&a.priority))
                .then_with(|| b.important.cmp(&a.important))
                .then_with(|| match (a.due, b.due) {
                    (Some(x), Some(y)) => x.cmp(&y),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                })
                .then_with(|| a.order.cmp(&b.order))
        }),
        SortBy::Title => {
            v.sort_by_cached_key(|t| (t.is_done(), t.title.to_lowercase()));
        }
        SortBy::Created => v.sort_by(|a, b| a.is_done().cmp(&b.is_done()).then_with(|| b.created.cmp(&a.created))),
    }
}

/// Priority ordering helper used by several views.
pub fn priority_rank(p: Priority) -> u8 {
    match p {
        Priority::High => 0,
        Priority::Medium => 1,
        Priority::Low => 2,
        Priority::None => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Older versions reject settings with a selection they don't know, so
    /// the home page is saved beside one they do.
    #[test]
    fn where_i_left_off_saves_the_home_page_apart() {
        let home = Resume { selection: Selection::Home, home: true, ..Default::default() };
        let json = serde_json::to_value(&home).unwrap();
        assert_eq!(json["selection"], serde_json::to_value(Selection::default()).unwrap());
        let back: Resume = serde_json::from_value(json).unwrap();
        assert!(back.home);
        let list = Resume { selection: Selection::List(4), ..Default::default() };
        let json = serde_json::to_string(&list).unwrap();
        assert!(!json.contains("home"), "{json}");
        assert_eq!(serde_json::from_str::<Resume>(&json).unwrap(), list);
    }
}
