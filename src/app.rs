//! Top-level window: layout, sidebar, header, global shortcuts, dialogs,
//! toasts, auto-save and repaint scheduling.
//!
//! egui only repaints on input. Timers (reminders, the focus timer,
//! auto-save, toast expiry) ask for a single delayed repaint via
//! `request_repaint_after`, so an idle window uses ~0% CPU.

mod zoom;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Color32, Key, Layout, Modifiers, RichText};

use crate::model::{self, Id, SortBy, TaskPlace, ThemeChoice, ViewMode, LIST_COLORS};
use crate::state::{AppState, Confirm, ConfirmAction, NameDialog, Section, Selection, Smart, ToastKind};
use crate::storage::Storage;
use crate::icons::{self, Icon};
use crate::textbox::TextBox;
use crate::theme;
use crate::views::{self, DragTask};
use crate::customize::{LayoutItem, TaskNav};
use crate::shortcuts::{Action, Active, Chord, Scope};
use crate::widgets::{self, NavMark};
use crate::reorder::{self, SidebarDrag, TaskRow};

/// Settings never wait longer than this, whatever the autosave interval:
/// something turned off has to stay off.
const SETTINGS_SAVE: Duration = Duration::from_millis(600);
/// Typing without a pause is saved at least this often (or at the autosave
/// interval, when that is longer).
const LONGEST_TYPING: Duration = Duration::from_secs(30);
/// How long after a failed save the next try comes.
const SAVE_RETRY: Duration = Duration::from_secs(5);
/// How often a font file that couldn't be used is looked at again.
const FONT_RECHECK: Duration = Duration::from_secs(3);
/// Frames a close waits for queued typing that stopped going down.
const CLOSE_WAIT_FRAMES: u16 = 30;

/// Count the whole sidebar together. A tag can occur more than once on an
/// imported task; count it once while retaining the first spelling for display.
#[derive(Default)]
struct SidebarCounts {
    lists: HashMap<Id, usize>,
    folders: HashMap<Id, usize>,
    /// Folders inside lists, by list and folder.
    task_folders: HashMap<(Id, Id), usize>,
    tags: Vec<(String, usize)>,
    smart: [usize; Smart::ALL.len()],
    overdue: bool,
}

impl SidebarCounts {
    fn collect(st: &AppState, items: &[TaskNav]) -> Self {
        let mut counts = Self::default();
        let lists = items.contains(&TaskNav::Lists);
        let tags = items.contains(&TaskNav::Tags);
        let mut by_tag = BTreeMap::new();
        let end = st.today + chrono::Duration::days(7);
        for task in &st.store.tasks {
            let open = !task.is_done();
            if open {
                counts.smart[Smart::All as usize] += 1;
                counts.smart[Smart::Important as usize] += usize::from(task.is_important());
                if let Some(due) = task.due {
                    if !task.is_deferred(st.today) {
                        counts.smart[Smart::Today as usize] += usize::from(due <= st.today);
                        counts.smart[Smart::Upcoming as usize] += usize::from(due <= end);
                    }
                    counts.overdue |= task.is_overdue(st.now);
                } else {
                    counts.smart[Smart::Someday as usize] += 1;
                }
                if lists {
                    *counts.lists.entry(task.list).or_default() += 1;
                    if let Some(folder) = task.folder {
                        *counts.task_folders.entry((task.list, folder)).or_default() += 1;
                    }
                }
            }
            if tags {
                for tag in &task.tags {
                    let (_, count, last_task) = by_tag.entry(tag.to_lowercase()).or_insert((tag, 0, None));
                    if open && *last_task != Some(task.id) {
                        *count += 1;
                        *last_task = Some(task.id);
                    }
                }
            }
        }
        if lists {
            for list in &st.store.lists {
                if let (Some(folder), Some(&count)) = (list.folder, counts.lists.get(&list.id)) {
                    *counts.folders.entry(folder).or_default() += count;
                }
            }
        }
        counts.tags = by_tag.into_values().map(|(name, count, _)| (name.clone(), count)).collect();
        st.store.sort_tags(&mut counts.tags);
        counts
    }
}

/// The parts of the look `theme::apply` reads besides the tuple in
/// `MagnetiteApp::applied_theme`.
#[derive(Clone, Debug, PartialEq)]
struct Look {
    light: String,
    dark: String,
    colors: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    corners: u32,
    density: String,
    caret: crate::caret::CaretSettings,
}

impl Look {
    fn of(s: &model::Settings) -> Self {
        Look {
            light: s.light_theme.clone(),
            dark: s.dark_theme.clone(),
            colors: s.theme_colors.clone(),
            corners: s.corner_radius.to_bits(),
            density: s.density.clone(),
            caret: s.caret.clone(),
        }
    }

    fn same_as(&self, s: &model::Settings) -> bool {
        self.light == s.light_theme
            && self.dark == s.dark_theme
            && self.colors == s.theme_colors
            && self.corners == s.corner_radius.to_bits()
            && self.density == s.density
            && self.caret == s.caret
    }
}

pub struct MagnetiteApp {
    st: AppState,
    /// Theme, accent, zoom (percent), reduce motion and the 24-hour clock
    /// as last applied to the style.
    applied_theme: Option<(ThemeChoice, [u8; 3], u32, bool, bool)>,
    scrolling: crate::scroll::Scrolling,
    zoom_bar: Option<zoom::Bar>,
    /// The themes, changed colours, corners, density and text cursor as last
    /// applied.
    applied_look: Option<Look>,
    applied_tooltips: Option<(bool, u16)>,
    applied_fonts: Option<crate::model::FontSettings>,
    /// Which font files in use could be loaded when the fonts were built,
    /// and when that was last looked at again.
    applied_files: (Vec<bool>, Instant),
    /// New fonts were given to egui last frame; they apply as this one begins.
    fonts_pending: bool,
    /// How full egui's font atlas was when the last frame began.
    atlas_fill: f32,
    /// Since when tasks, the calendar, the plan or settings have changes to save.
    unsaved_since: Option<Instant>,
    /// Since when the open note or document has.
    typing_since: [Option<Instant>; 2],
    /// The last save failed: when to try again.
    save_retry: Option<Instant>,
    discard_on_exit: bool,
    /// A close waiting for typing the editor still has to write: frames
    /// waited, and how much was queued at the last look.
    close_wait: Option<(u16, usize)>,
    was_focused: bool,
    keyboard_focus_last_frame: bool,
    /// Calls from AI assistants (`magnetite mcp`), answered between frames.
    assistants: Option<crate::mcp::bridge::Listener>,
    /// Settings > MCP as last applied (listening, saved).
    applied_mcp: Option<crate::model::McpSettings>,
    /// A release the automatic check found, announced once the window shows.
    update_notice: Option<crate::updates::Release>,
    /// Whether the automatic update check ran since Magnetite opened.
    checked_this_launch: bool,
    save_warnings: Vec<String>,
}

impl MagnetiteApp {
    pub fn new(ctx: &egui::Context, root: PathBuf, integrated: bool, chosen: crate::folder::Chosen) -> Self {
        let mut st = AppState::with_title_bar(Storage::new(root), integrated);
        st.folder_chosen = chosen;
        let mut app = Self {
            st,
            applied_theme: None,
            scrolling: Default::default(),
            zoom_bar: None,
            applied_look: None,
            applied_tooltips: None,
            applied_fonts: None,
            applied_files: (Vec::new(), Instant::now()),
            fonts_pending: false,
            atlas_fill: 0.0,
            unsaved_since: None,
            typing_since: [None; 2],
            save_retry: None,
            discard_on_exit: false,
            close_wait: None,
            update_notice: None,
            checked_this_launch: false,
            save_warnings: Vec::new(),
            was_focused: true,
            keyboard_focus_last_frame: false,
            assistants: None,
            applied_mcp: None,
        };
        // Zooming follows the customizable shortcuts instead of egui's fixed keys.
        ctx.options_mut(|o| o.zoom_with_keyboard = false);
        app.sync_style(ctx);
        app
    }

    pub fn settings(&self) -> &model::Settings {
        &self.st.settings
    }

    pub fn folder_chosen(&self) -> crate::folder::Chosen {
        self.st.folder_chosen
    }

    /// A change of folder asked for in Settings or the welcome.
    pub fn take_folder_request(&mut self) -> Option<crate::welcome::FolderChange> {
        self.st.folder_request.take()
    }

    /// Rename everything, asked for in Settings.
    pub fn take_rename_request(&mut self) -> Option<crate::notes::restyle::Request> {
        self.st.rename_request.take()
    }

    /// A message for the user: `ok` says it went well, otherwise it's a problem.
    pub fn toast(&mut self, ok: bool, text: String) {
        if ok { self.st.toast_ok(text) } else { self.st.toast_err(text) }
    }

    /// The Magnetite folder itself couldn't get its new name.
    pub fn top_is_left(&mut self) {
        self.st.file_names_ui.top_is_left();
    }

    pub fn layout(&self) -> crate::storage::Layout {
        self.st.storage.layout
    }

    /// Something to know, neither good nor bad.
    pub fn note(&mut self, text: String) {
        self.st.toast(text);
    }

    /// Get ready for the folder to change: finish what is being typed, save
    /// everything and stop taking assistants' calls. Refused while something
    /// is still being written into the folder.
    pub fn leave(&mut self, ctx: &egui::Context) -> Result<(), String> {
        // A picture chooser answered while another section was shown (only
        // Notes takes its answer as it draws): taken now, chosen or not.
        crate::notes::ui::images_tick(ctx, &mut self.st);
        if self.st.notes_ui.adding_images() {
            return Err("Images are still being added to a note. Try again once they're in.".into());
        }
        // A file chooser's answer comes back to this window only.
        if self.st.notes_ui.choosing_image() {
            return Err("The window for choosing a picture is still open. Choose one or cancel it, then try again.".into());
        }
        if self.st.notes_ui.drawing.is_some() {
            return Err("A drawing is still open. Insert or close it, then try again.".into());
        }
        if self.st.cal.choosing_file() {
            return Err("The window for choosing a calendar file is still open. Choose one or cancel it, then try again.".into());
        }
        // A font file chosen in Settings goes in now if it's ready (the
        // welcome's own font choice still wins in the new folder).
        crate::settings_ui::take_font_pick(&mut self.st);
        if self.st.font_pick.is_some() {
            return Err("A font file is still being chosen or checked in Settings > Fonts. Choose one or cancel it, then try again.".into());
        }
        // Copied, but not in the note yet: they go in when the note shows.
        if !self.st.in_each(|st| !crate::notes::editor::has_pending_images(&st.editor)) {
            return Err("A picture is waiting to go into the open note. Go back to the note (for a plain text note, with Markdown in plain text on in Settings), then try again.".into());
        }
        if self.st.updater.busy() {
            return Err("Magnetite is checking for or downloading an update. Try again once it's done.".into());
        }
        finish_fields(ctx, &mut self.st);
        let saved = self.st.save_all();
        self.collect_save_warnings();
        if !saved {
            return Err("Magnetite couldn't save everything, so the folder wasn't changed.".into());
        }
        if !self.save_warnings.is_empty() {
            return Err("Check the save warnings before changing folders.".into());
        }
        // Dropping the listener withdraws its endpoint from the folder.
        self.assistants = None;
        Ok(())
    }

    /// The folder didn't change, and nothing here did: say why. A change
    /// from the welcome goes back to it, with what was chosen there.
    pub fn refuse(&mut self, why: String, welcome: Option<Box<crate::welcome::Wizard>>) {
        match welcome {
            Some(mut wizard) => {
                wizard.fail(why);
                self.st.welcome = Some(wizard);
            }
            None => self.st.toast_err(why),
        }
    }

    /// Back to work after `leave`, when the folder didn't change (`refuse`).
    pub fn resume(&mut self, ctx: &egui::Context, why: String, welcome: Option<Box<crate::welcome::Wizard>>) {
        self.applied_mcp = None;
        self.sync_assistants(ctx);
        self.refuse(why, welcome);
    }

    /// Take calls from `magnetite mcp` while this window owns the data
    /// folder and Settings > MCP allows assistants, so they change the data
    /// on screen instead of the files under it. Each call wakes the window,
    /// even while it is hidden. Turning access off closes the port at once.
    pub fn sync_assistants(&mut self, ctx: &egui::Context) {
        if self.applied_mcp.as_ref() == Some(&self.st.settings.mcp) {
            return;
        }
        let was_on = self.applied_mcp.as_ref().map(|m| m.enabled);
        self.applied_mcp = Some(self.st.settings.mcp.clone());
        // On disk now: with the window closed, `magnetite mcp` reads them
        // there. At startup this writes settings recovered from an unreadable
        // file, which keep assistants out, in place of the missing file.
        if self.st.settings_dirty && !self.discard_on_exit {
            match self.st.storage.save_settings(&self.st.committed_settings()) {
                Ok(()) => self.st.settings_dirty = false,
                Err(e) => self.st.toast_err(format!("Could not save settings: {e}")),
            }
        }
        let on = self.st.settings.mcp.enabled;
        if was_on == Some(on) {
            return;
        }
        // Dropping the listener withdraws its endpoint file and port.
        self.assistants = None;
        if on {
            let ctx = ctx.clone();
            match crate::mcp::bridge::listen(&self.st.storage.root, move || ctx.request_repaint()) {
                Ok(listener) => self.assistants = Some(listener),
                Err(e) => eprintln!("AI assistants can't reach this window: {e}"),
            }
        }
    }

    /// Run the assistant calls that arrived since the last frame.
    fn answer_assistants(&mut self) {
        let Self { assistants, st, discard_on_exit, .. } = self;
        let Some(listener) = assistants.as_ref() else { return };
        while let Ok(job) = listener.jobs.try_recv() {
            if !job.claim() {
                continue;
            }
            // The last frame can be from yesterday.
            st.today = model::today();
            st.now = model::now();
            let answer = if *discard_on_exit {
                (Err("Magnetite is closing without saving; nothing was changed".into()), Default::default())
            } else {
                crate::mcp::bridge::answer_in_app(st, &job.tool, &job.args)
            };
            job.answer(answer);
        }
    }

    fn sync_style(&mut self, ctx: &egui::Context) {
        if std::mem::take(&mut self.fonts_pending) {
            theme::fonts_changed();
        }
        // A font file that couldn't be used (on a drive that was away, say)
        // is looked at again every few seconds while the problem lasts.
        let files_back = !self.st.font_problems.is_empty()
            && self.applied_files.1.elapsed() >= FONT_RECHECK
            && {
                self.applied_files.1 = Instant::now();
                crate::fonts::usable_files(&self.st.settings.fonts, &[]) != self.applied_files.0
            };
        let stale = std::mem::take(&mut self.st.fonts_stale);
        if self.applied_fonts.as_ref() != Some(&self.st.settings.fonts) || stale || files_back {
            let fonts = self.st.settings.fonts.clone();
            let built = crate::fonts::definitions(&fonts);
            // A file that wasn't as its check found it when the build read
            // it (missing, or a file beside it gone) counts as away, so it is
            // used again once it is back. One that is there but can't be read
            // is offered Check again instead.
            self.applied_files = (crate::fonts::usable_files(&fonts, &built.away_files), Instant::now());
            ctx.set_fonts(built.defs);
            // egui takes new fonts when the next frame begins.
            ctx.request_repaint();
            self.fonts_pending = true;
            // Say once what couldn't be used, not again on every change.
            for problem in &built.problems {
                if !self.st.font_problems.contains(problem) {
                    self.st.toast_err(problem.clone());
                }
            }
            self.st.font_problems = built.problems;
            self.st.font_failed_files = built.failed_files;
            self.applied_fonts = Some(fonts);
        }
        let s = &self.st.settings;
        let tooltips = (s.tool_tips, s.tooltip_delay_ms);
        if self.applied_tooltips != Some(tooltips) {
            theme::apply_tooltips(ctx, s);
            self.applied_tooltips = Some(tooltips);
        }
        let key = (s.theme, s.accent, (s.zoom * 100.0).round() as u32, s.reduce_motion, s.clock_24h);
        // Compared in place: nothing is cloned on a frame where it is unchanged.
        let look_same = self.applied_look.as_ref().is_some_and(|l| l.same_as(s));
        if self.applied_theme != Some(key) || !look_same {
            theme::apply(ctx, s);
            self.applied_theme = Some(key);
            self.applied_look = Some(Look::of(s));
        }
    }

    // ------------------------------------------------------------------
    // Shortcuts
    // ------------------------------------------------------------------

    fn handle_shortcuts(&mut self, ctx: &egui::Context, width: f32, zoom: &mut f32) {
        let st = &mut self.st;
        st.key_scopes = Active::default();
        if !self.save_warnings.is_empty() || st.trash.open || st.notes_ui.drawing.is_some() || st.item_settings.is_some() || st.confirm.is_some() || st.name_dialog.is_some() || st.recording_shortcut.is_some() || st.welcome.is_some() || st.folder_dialog.is_some() || st.backups.ask.is_some() {
            // The modal owns Enter, Escape and text editing shortcuts, and a
            // shortcut being typed in Settings gets every key press.
            return;
        }
        let settings_changed = loop {
            let settings = st.show_settings;
            let tasks = st.section == Section::Tasks && st.settings.tasks_section && !settings;
            let calendar = st.section == Section::Calendar && st.settings.calendar_section && !settings;
            let open = st.open_note.is_some() || st.outside.is_some();
            let note = st.section == Section::Notes && st.settings.notes_section && open && !settings;
            let typing = ctx.memory(|m| m.focused().is_some()) || (tasks && st.focus_quick_add);
            let task_actions = tasks && !typing && !st.palette.open && !egui::Popup::is_any_open(ctx);
            st.key_scopes = Active {
                window: true,
                tasks,
                task_actions,
                task_list: task_actions && st.selection != Selection::Home && st.view() == ViewMode::List
                    && Self::task_list_visible(ctx, st, width) && !views::list::is_renaming(ctx),
                calendar: calendar && !typing && !st.palette.open && !st.cal.busy() && !egui::Popup::is_any_open(ctx),
                note,
                // The editor reports its focus after drawing, so this is last frame's.
                editor: note && st.editor.focused,
                editor_unavailable: st.editor.format().tool_set().complement(),
                drawing_unavailable: !st.settings.drawing.on || st.open_note.is_none(),
                typing,
                vim: note && st.editor.focused && ctx.input(|i| crate::notes::editor::vim::has_next_ctrl(&st.editor, &i.events)),
            };
            let wants = |a: Action| {
                let section_on = a.section().is_none_or(|s| s.enabled(&st.settings));
                section_on
                    && (!settings || a.works_in_settings())
                    && match a {
                        Action::CompleteTask | Action::DeleteTask => st.selected_task.is_some(),
                        Action::UndoDelete | Action::NewEvent => true,
                        Action::DeleteEvent => st.selected_event.is_some(),
                        // Shown instead of the editor, so the window takes its key.
                        Action::VersionHistory => true,
                        Action::InsertDrawing | Action::PrintNote | Action::PinNote | Action::StarNote => true,
                        Action::NoteZoomIn | Action::NoteZoomOut | Action::NoteZoomReset => true,
                        // Only Notes has places to go back to; elsewhere the
                        // keys keep their usual meaning.
                        Action::GoBack | Action::GoForward => st.section == Section::Notes && !st.palette.open,
                        _ => matches!(a.scope(), Scope::Anywhere | Scope::Tasks),
                    }
            };
            let Some(action) = ctx.input_mut(|i| st.keymap.take(i, st.key_scopes, wants)) else {
                break false;
            };
            if let Some(bar) = zoom::apply(ctx, st, action, zoom) {
                self.zoom_bar = Some(bar);
            } else if Self::run_shortcut(st, action) {
                break true;
            }
        };
        if self.zoom_bar.is_some() && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.zoom_bar = None;
            // The focused field still owns Escape (for example Vim insert mode).
            if !self.keyboard_focus_last_frame && !st.key_scopes.typing && !st.key_scopes.editor {
                ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
            }
        }
        if settings_changed {
            st.key_scopes = Active::default();
            return;
        }

        if st.show_settings {
            if !self.keyboard_focus_last_frame && !egui::Popup::is_any_open(ctx)
                && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                st.show_settings = false;
            }
            return;
        }

        // egui clears keyboard focus at the start of an Escape frame. Let the
        // field that just lost focus finish or cancel its edit first.
        if !st.key_scopes.typing && !self.keyboard_focus_last_frame && !egui::Popup::is_any_open(ctx)
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            if st.palette.open {
                st.palette.open = false;
            } else if st.section == Section::Notes && st.notes_ui.close_history() {
                // Back from version history to the note.
            } else if st.section == Section::Notes && st.notes_ui.close_graph() {
                // From the graph to the note (or all notes) under it.
            } else if st.focus_mode {
                st.focus_mode = false;
            } else {
                if crate::quickadd::draft::shown(st) {
                    if let Some(new) = st.new_task.as_mut() {
                        new.closed = true;
                    }
                }
                st.selected_task = None;
                st.selected_event = None;
            }
        }
    }

    /// Do what a shortcut asks. Returns true when the rest of this frame's
    /// keys should wait (the Settings window opened or closed).
    fn run_shortcut(st: &mut AppState, action: Action) -> bool {
        match action {
            Action::Settings => {
                st.show_settings = !st.show_settings;
                return true;
            }
            Action::Save => {
                if st.save_all() {
                    st.toast_ok("Saved");
                }
            }
            Action::Help => crate::settings_ui::open_tab(st, crate::settings_ui::SettingsTab::Shortcuts),
            Action::Search => st.palette.toggle(),
            Action::NewTask => {
                st.section = Section::Tasks;
                st.focus_quick_add = true;
            }
            Action::NewNote => {
                st.section = Section::Notes;
                st.notes_ui.request_new = Some(crate::notes::ui::NewItem::Note(None));
            }
            Action::OpenFile => {
                st.section = Section::Notes;
                st.notes_ui.request_file = Some(crate::notes::ui::FileDialog::Open);
            }
            Action::VersionHistory => {
                if !st.notes_ui.close_history() {
                    st.notes_ui.request_history = true;
                }
            }
            Action::PrintNote => crate::notes::print::request(st),
            Action::InsertDrawing => st.notes_ui.request_drawing = true,
            Action::PinNote => crate::notes::ui::starred::toggle_open_pin(st),
            Action::StarNote => crate::notes::ui::starred::toggle_open_star(st),
            Action::Graph => {
                st.section = Section::Notes;
                st.notes_ui.request_graph = true;
            }
            Action::TasksHome => st.go_task_home(),
            Action::CalendarHome => {
                st.section = Section::Calendar;
                views::calendar::planner::set_home(st, true);
            }
            Action::NotesHome => {
                st.section = Section::Notes;
                st.notes_ui.request_home = Some(String::new());
            }
            Action::GoBack | Action::GoForward => st.notes_ui.request_nav.push(action == Action::GoBack),
            Action::GoToTasks => st.section = Section::Tasks,
            Action::GoToNotes => st.section = Section::Notes,
            Action::GoToCalendar => st.section = Section::Calendar,
            Action::NewEvent => st.cal.request_new_event = true,
            Action::DeleteEvent => {
                if let Some(sel) = st.selected_event {
                    if let Some(at) = sel.at.or_else(|| st.events.event(sel.id).map(|e| e.start)) {
                        views::calendar::planner::change_event(st, sel.id, at, views::calendar::planner::Change::Delete);
                    }
                }
            }
            Action::FocusMode => st.focus_mode = !st.focus_mode,
            Action::SplitScreen => st.split.ask(crate::split::Request::Toggle),
            Action::SwitchPane => st.split.ask(crate::split::Request::Switch),
            Action::View(view) => {
                st.set_view(view);
            }
            Action::CompleteTask => {
                if let Some(id) = st.selected_task {
                    if st.store.toggle_done(id) {
                        st.toast_ok("Recurring task: next occurrence scheduled");
                    }
                }
            }
            Action::DeleteTask => {
                if let Some(id) = st.selected_task {
                    st.delete_task_with_undo(id);
                }
            }
            Action::UndoDelete => undo_last_delete(st),
            _ => {}
        }
        false
    }

    // ------------------------------------------------------------------
    // Timers & persistence
    // ------------------------------------------------------------------

    /// Auto-save and timers. Returns the next time something needs a repaint.
    fn housekeeping(&mut self, ctx: &egui::Context) -> Option<Duration> {
        // The user chose to quit and discard: nothing may be written anymore.
        if self.discard_on_exit {
            return None;
        }
        let mut next: Option<Duration> = None;
        let mut want = |d: Duration| next = Some(next.map_or(d, |n: Duration| n.min(d)));

        self.st.in_each(|st| {
            if st.section != Section::Notes {
                st.editor.trim_hidden_images(ctx);
            }
            true
        });
        crate::notes::drawing::session::tick(ctx, &mut self.st);
        if let Some(wait) = crate::notes::drawing::session::keep_sometimes(&mut self.st) {
            want(wait);
        }
        let now = Instant::now();
        let interval = Duration::from_secs_f32(self.st.settings.autosave_secs);
        if self.st.store.dirty || self.st.events.dirty || self.st.plan.dirty || self.st.settings_dirty || self.st.notes.order.dirty || self.st.notes.marks.dirty || self.st.notes.titles.dirty {
            let wait = if self.st.settings_dirty { interval.min(SETTINGS_SAVE) } else { interval };
            let since = *self.unsaved_since.get_or_insert(now);
            let due = self.save_retry.unwrap_or(since + wait);
            if now < due {
                want(due - now);
            } else {
                let mut retry = false;
                if let Err(e) = self.st.save_tasks() {
                    self.st.toast_err(format!("Could not save tasks: {e}"));
                    retry = true;
                }
                if let Err(e) = self.st.save_events() {
                    self.st.toast_err(format!("Could not save the calendar: {e}"));
                    retry = true;
                }
                if let Err(e) = self.st.storage.save_plan(&mut self.st.plan) {
                    self.st.toast_err(format!("Could not save the plan: {e}"));
                    retry = true;
                }
                retry |= !self.st.save_note_places();
                if self.st.settings_dirty {
                    match self.st.storage.save_settings(&self.st.committed_settings()) {
                        Ok(()) => self.st.settings_dirty = false,
                        Err(e) => {
                            self.st.toast_err(format!("Could not save settings: {e}"));
                            retry = true;
                        }
                    }
                }
                self.unsaved_since = None;
                self.save_retry = retry.then(|| now + SAVE_RETRY);
                // The title bar was drawn before the save: show the check mark.
                if retry { want(SAVE_RETRY); } else { ctx.request_repaint(); }
            }
        } else {
            self.unsaved_since = None;
            self.save_retry = None;
        }

        // Each pane's note, or document from another folder.
        let typing_since = &mut self.typing_since;
        self.st.in_each(|st| {
            if let Some(wait) = autosave(ctx, st, &mut typing_since[usize::from(st.split.second())], now, interval) {
                want(wait);
            }
            true
        });

        // A note's file has moved (saving it above can rename it): what is
        // kept by its path follows now, so a crash can't part the two. Only
        // that is saved early, and a failure is tried again with the rest.
        if std::mem::take(&mut self.st.notes.moved) && (self.st.notes.order.dirty || self.st.notes.marks.dirty || self.st.notes.titles.dirty) {
            if self.st.save_note_places() {
                ctx.request_repaint();
            } else {
                want(self.save_retry.get_or_insert(now + SAVE_RETRY).saturating_duration_since(now));
            }
        }

        crate::trash::expire(&mut self.st);
        self.st.report_history_warning();

        // Save everything when the window loses focus (cheap insurance).
        let focused = ctx.input(|i| i.focused);
        if self.was_focused && !focused {
            self.st.save_all();
            ctx.request_repaint();
        }
        self.was_focused = focused;

        // Toast expiry.
        let life = self.st.settings.toast_life();
        self.st.toasts.retain(|toast| {
            let lifetime = if toast.kind == ToastKind::Error { life * 2 } else { life };
            let remaining = lifetime.saturating_sub(toast.created.elapsed());
            if remaining.is_zero() { return false; }
            want(remaining);
            true
        });

        if let Some(d) = self.updates(ctx) {
            want(d);
        }
        if let Some(d) = crate::reminders::tick(&mut self.st) {
            want(d);
        }
        if let Some(d) = views::calendar::planner::tick(ctx, &mut self.st) {
            want(d);
        }
        if let Some(d) = crate::pomodoro::tick(&mut self.st) {
            want(d);
        }
        // While a font file can't be used, a visible window wakes to look
        // at it again (in sync_style).
        if !self.st.font_problems.is_empty() && ctx.input(|i| i.viewport().visible() != Some(false)) {
            want(FONT_RECHECK.saturating_sub(self.applied_files.1.elapsed()).max(Duration::from_millis(100)));
        }
        // Refresh relative dates ("Today", overdue colouring) at least each minute.
        want(Duration::from_secs(60));
        next
    }

    /// The automatic update check, when chosen and due, and what checks and
    /// installs report. Returns when to redraw a download's progress.
    fn updates(&mut self, ctx: &egui::Context) -> Option<Duration> {
        let st = &mut self.st;
        if st.settings.check_for_updates && !st.updater.busy() {
            let s = &st.settings;
            let frequency = crate::updates::Frequency::from_id(&s.update_frequency);
            let now = chrono::Local::now().naive_local();
            let due = crate::updates::check_due(frequency, s.update_weekday, s.update_hour, s.update_checked_on, now, self.checked_this_launch);
            if due && crate::updates::unavailable().is_none() {
                st.settings.update_checked_on = Some(now.date());
                st.settings_dirty = true;
                self.checked_this_launch = true;
                st.updater.check(true);
            }
        }
        let (event, poll) = st.updater.tick(ctx);
        match event {
            Some(crate::updates::Event::Found(r)) => self.update_notice = Some(r),
            // A backup holds what is on disk.
            Some(crate::updates::Event::Save) => {
                st.in_each(|st| {
                    views::list::finish_pending_rename(ctx, st);
                    true
                });
                let saved = st.save_all();
                st.updater.saved(saved);
            }
            // Closing saves everything; main starts the new version after.
            Some(crate::updates::Event::Installed(_)) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            None => {}
        }
        // A minimized window draws no toasts, and would let this one expire
        // unseen: it waits for a frame that shows it.
        if self.update_notice.is_some() && ctx.input(|i| i.viewport().visible() != Some(false)) {
            if let Some(r) = self.update_notice.take() {
                st.toast(format!("Magnetite {} is available. Install it from Settings > Updates.", r.version));
                ctx.request_repaint();
            }
        }
        poll.filter(|_| st.show_settings && st.settings_tab == crate::settings_ui::SettingsTab::Updates)
    }

    /// Whether a press has to wait for what was typed before it
    /// ([`crate::split::hold_press`]).
    pub(crate) fn hold_press(&mut self, ctx: &egui::Context, pos: egui::Pos2, typed: bool) -> Option<bool> {
        crate::split::hold_press(ctx, &mut self.st, pos, typed)
    }

    fn guard_close(&mut self, ctx: &egui::Context) {
        let asked = ctx.input(|i| i.viewport().close_requested());
        if self.discard_on_exit || !(asked || self.close_wait.is_some()) { return; }
        // Typing the editor still has to write (a command a frame), and
        // text still being composed with an input method, go into the note
        // or document first: the close waits while that settles, then is
        // asked again. Only an editor on screen this pass can settle.
        let mut queued = 0;
        let settled = self.st.in_each(|st| {
            queued += crate::notes::editor::queued(&st.editor);
            if st.notes_ui.editor_pass != Some(ctx.cumulative_pass_nr()) {
                return true;
            }
            crate::notes::editor::finish_form(&mut st.editor);
            crate::notes::editor::settled(&st.editor)
        });
        if !settled {
            if asked {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            let (waits, last) = self.close_wait.get_or_insert((0, queued));
            if queued < *last {
                *waits = 0;
            }
            *last = queued;
            if *waits < CLOSE_WAIT_FRAMES {
                *waits += 1;
                ctx.request_repaint();
                return;
            }
            // It stopped going down: ask rather than lose it.
            self.close_wait = None;
            #[cfg(target_os = "macos")]
            crate::macos_quit::answer(false);
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            self.st.confirm = Some(Confirm {
                title: "What you typed isn\u{2019}t saved yet".into(),
                message: "Magnetite is still taking in what you typed last, or text you\u{2019}re composing with an input method. Keep the window open to let it finish, or quit and discard all unsaved changes.".into(),
                confirm_label: "Quit without saving".into(),
                action: ConfirmAction::QuitWithoutSaving,
            });
            return;
        }
        if self.close_wait.take().is_some() && !asked {
            // All written: close as asked, which comes back here to save.
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        finish_fields(ctx, &mut self.st);
        let saved = self.st.save_all();
        self.collect_save_warnings();
        let warned = !self.save_warnings.is_empty();
        // A Dock Quit, logout or shutdown waits for this answer.
        #[cfg(target_os = "macos")]
        crate::macos_quit::answer(saved && !warned);
        if !saved || warned {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            if saved { return; }
            self.st.confirm = Some(Confirm {
                title: "Changes could not be saved".into(),
                message: "Keep the window open to retry, or quit and discard the unsaved changes.".into(),
                confirm_label: "Quit without saving".into(),
                action: ConfirmAction::QuitWithoutSaving,
            });
        }
    }

    // ------------------------------------------------------------------
    // Sidebar
    // ------------------------------------------------------------------

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let st = &mut self.st;
        ui.add_space(10.0);
        let count = st.section_count();
        if count > 1 {
            let height = if ui.available_height() < 420.0 { 32.0 } else { 52.0 };
            let (row, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), egui::Sense::hover());
            // Give the longer label a little more room at minimum sidebar width.
            let extra = if st.settings.calendar_section && row.width() < 200.0 { 18.0 } else { 0.0 };
            let tab_width = (row.width() - extra) / count as f32;
            let mut x = row.left();
            for (section, icon, label, action) in [
                (Section::Tasks, Icon::Checklist, "Tasks", Action::GoToTasks),
                (Section::Calendar, Icon::Calendar, "Calendar", Action::GoToCalendar),
                (Section::Notes, Icon::Notebook, "Notes", Action::GoToNotes),
            ] {
                if !section.enabled(&st.settings) {
                    continue;
                }
                let width = tab_width + if section == Section::Calendar { extra } else { 0.0 };
                let rect = egui::Rect::from_min_size(egui::pos2(x, row.top()), egui::vec2(width, height));
                let tab = widgets::section_tab(ui, rect, st.section == section, icon, label);
                if tab.on_hover_text(st.keymap.tip(label, action)).clicked() {
                    if st.section == section {
                        // Already there: to its home page.
                        match section {
                            Section::Tasks => st.go_task_home(),
                            Section::Calendar => views::calendar::planner::set_home(st, true),
                            Section::Notes => st.notes_ui.request_home = Some(String::new()),
                        }
                    }
                    st.section = section;
                }
                x += width;
            }
            ui.add_space(10.0);
        }
        match st.section {
            Section::Tasks => {
                reorder::scrolled(ui, "magnetite.tasks_sidebar", |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    Self::task_sidebar(ui, st);
                });
            }
            Section::Calendar => views::calendar::planner::sidebar(ui, st),
            Section::Notes => crate::notes::ui::sidebar(ui, st),
        }
        reorder::ghost_of_dragged(ui.ctx(), st);
    }

    fn smart_icon(s: Smart) -> Icon {
        TaskNav::Smart(s).icon()
    }

    fn task_sidebar(ui: &mut egui::Ui, st: &mut AppState) {
        let pal = theme::palette(ui, &st.settings);
        let items = st.settings.task_sidebar.shown::<TaskNav>();
        if items.is_empty() {
            Self::empty_sidebar(ui, st);
            return;
        }
        let counts = SidebarCounts::collect(st, &items);
        for (i, item) in items.into_iter().enumerate() {
            match item {
                TaskNav::Home => {
                    let mark = NavMark::Icon(item.icon(), None);
                    let r = widgets::nav_row(ui, st.selection == Selection::Home, mark, item.label(), None, 0.0, pal.accent);
                    let r = reorder::source(r, || SidebarDrag::TaskNav(item));
                    if r.clicked() {
                        st.go_task_home();
                    }
                    Self::hide_menu(&r, st, item);
                    reorder::drop_on_task_row(ui, st, || TaskRow::Nav(item), r.rect, r.rect, r.rect.left() + widgets::NAV_ICON_X);
                    r.on_hover_text(st.keymap.tip("What is due, planned and important, on one page", Action::TasksHome));
                }
                TaskNav::Smart(s) => {
                    let sel = Selection::Smart(s);
                    let count = counts.smart[s as usize];
                    let color = if s == Smart::Today && counts.overdue { pal.danger } else { pal.muted };
                    let mark = NavMark::Icon(Self::smart_icon(s), None);
                    let r = widgets::nav_row(ui, st.selection == sel, mark, s.label(), Some((count, color)), 0.0, pal.accent);
                    let r = reorder::source(r, || SidebarDrag::TaskNav(item));
                    if r.clicked() {
                        st.selected_task = None;
                        st.selection = sel;
                        st.filter.clear();
                    }
                    Self::hide_menu(&r, st, item);
                    reorder::drop_on_task_row(ui, st, || TaskRow::Nav(item), r.rect, r.rect, r.rect.left() + widgets::NAV_ICON_X);
                }
                TaskNav::Lists => {
                    if i > 0 {
                        ui.add_space(8.0);
                    }
                    let head = Self::lists_group(ui, st, &counts, &pal);
                    Self::group_drop(ui, st, item, head);
                }
                TaskNav::Tags => {
                    if i > 0 {
                        ui.add_space(8.0);
                    }
                    if let Some(head) = Self::tags_group(ui, st, &counts, &pal) {
                        Self::group_drop(ui, st, item, head);
                    }
                }
                TaskNav::Trash => {
                    // Apart from the groups above it.
                    if i > 0 {
                        ui.add_space(8.0);
                    }
                    let r = crate::trash::dialog::sidebar_row(ui, st, &pal);
                    let r = reorder::source(r, || SidebarDrag::TaskNav(item));
                    Self::hide_menu(&r, st, item);
                    reorder::drop_on_task_row(ui, st, || TaskRow::Nav(item), r.rect, r.rect, r.rect.left() + widgets::NAV_ICON_X);
                }
            }
        }
        ui.add_space(12.0);
    }

    /// Drops on a group of the sidebar (Lists or Tags) once it is drawn:
    /// another sidebar item goes before the group (at the top of its
    /// caption, `head`) or after all of its rows.
    fn group_drop(ui: &mut egui::Ui, st: &mut AppState, item: TaskNav, head: egui::Rect) {
        let block = egui::Rect::from_min_max(head.min, egui::pos2(head.right(), ui.min_rect().bottom().max(head.bottom())));
        reorder::drop_on_task_row(ui, st, || TaskRow::Nav(item), head, block, head.left() + widgets::NAV_ICON_X);
    }

    /// A small caption above a group of sidebar rows; right-click for options.
    fn caption(ui: &mut egui::Ui, text: &str) -> egui::Response {
        ui.horizontal(|ui| {
            ui.add_space(widgets::NAV_ICON_X);
            ui.add(egui::Label::new(RichText::new(text).small().color(ui.visuals().weak_text_color())).sense(egui::Sense::click()))
        })
        .inner
    }

    /// Right-click options shared by every Tasks sidebar item.
    fn hide_menu(response: &egui::Response, st: &mut AppState, item: TaskNav) {
        response.context_menu(|ui| {
            widgets::menu(ui);
            if ui.button("Hide from sidebar").clicked() {
                st.settings.task_sidebar = st.settings.task_sidebar.with_shown(item, false);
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

    /// What a sidebar shows when every item is hidden.
    pub fn empty_sidebar(ui: &mut egui::Ui, st: &mut AppState) {
        ui.add_space(12.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("Nothing is shown here").color(ui.visuals().weak_text_color()));
            if ui.button("Customize sidebar\u{2026}").clicked() {
                crate::settings_ui::open_tab(st, crate::settings_ui::SettingsTab::Layout);
            }
        });
    }

    /// The lists and folders, under their caption. Returns the caption's row.
    fn lists_group(ui: &mut egui::Ui, st: &mut AppState, counts: &SidebarCounts, pal: &theme::Palette) -> egui::Rect {
        let caption = ui.horizontal(|ui| {
            ui.add_space(widgets::NAV_ICON_X);
            let label = ui.add(egui::Label::new(RichText::new("Lists").small().color(pal.muted)).sense(egui::Sense::click()));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let plus = icons::button(ui, Icon::Plus, false, "New list or folder");
                egui::Popup::menu(&plus).show(|ui| {
                    widgets::menu(ui);
                    if icons::labeled_button(ui, Icon::Checklist, "New list").clicked() {
                        st.name_dialog = Some((NameDialog::NewList { folder: None }, String::new()));
                        ui.close();
                    }
                    if icons::labeled_button(ui, Icon::NewFolder, "New folder").clicked() {
                        st.name_dialog = Some((NameDialog::NewFolder, String::new()));
                        ui.close();
                    }
                });
            });
            label
        });
        let head = caption.response.rect;
        let caption = reorder::source(caption.inner, || SidebarDrag::TaskNav(TaskNav::Lists));
        Self::hide_menu(&caption, st, TaskNav::Lists);
        reorder::drop_on_task_row(ui, st, || TaskRow::ListsCaption, head, head, head.left() + widgets::NAV_ICON_X);

        // Top-level lists.
        let top: Vec<Id> = st.store.lists_in(None).iter().map(|l| l.id).collect();
        for lid in top {
            Self::list_row(ui, st, lid, 0.0, counts);
        }
        // Folders.
        let folders: Vec<(Id, String, bool)> =
            st.store.folders_sorted().iter().map(|f| (f.id, f.name.clone(), f.collapsed)).collect();
        let n_folders = folders.len();
        for (at, (fid, name, collapsed)) in folders.into_iter().enumerate() {
            let (first, last) = (at == 0, at + 1 == n_folders);
            let sel = Selection::Folder(fid);
            let count = counts.folders.get(&fid).copied().unwrap_or_default();
            let r = widgets::nav_row(ui, st.selection == sel, NavMark::Disclosure(!collapsed, None), &name, Some((count, pal.muted)), 0.0, pal.accent);
            let r = reorder::source(r, || SidebarDrag::Folder(fid));
            // Clicking the arrow area toggles; clicking the name selects the folder.
            if r.clicked() {
                let on_arrow = r.interact_pointer_pos().is_some_and(|p| p.x < r.rect.left() + widgets::NAV_LABEL_X - 4.0);
                if on_arrow {
                    if let Some(f) = st.store.folder_mut(fid) {
                        f.collapsed = !f.collapsed;
                    }
                } else {
                    st.selected_task = None;
                    st.selection = sel;
                    st.filter.clear();
                }
            }
            if r.double_clicked() {
                if let Some(f) = st.store.folder_mut(fid) {
                    f.collapsed = !f.collapsed;
                }
            }
            r.context_menu(|ui| {
                widgets::menu(ui);
                if ui.button("New list in folder").clicked() {
                    st.name_dialog = Some((NameDialog::NewList { folder: Some(fid) }, String::new()));
                    ui.close();
                }
                if ui.button("Rename").clicked() {
                    st.name_dialog = Some((NameDialog::RenameFolder(fid), name.clone()));
                    ui.close();
                }
                Self::move_items(ui, |dir| st.store.move_folder(fid, dir), first, last);
                if ui.button("Archive lists in folder…").clicked() {
                    let keys = st.store.lists_in(Some(fid)).iter().map(|l| crate::archive::Key::Active(crate::archive::Kind::Lists, l.id)).collect();
                    crate::archive::ask(st, keys, format!("Archive all lists and tasks in “{name}”? The folder will stay in place."));
                    ui.close();
                }
                if ui.button("Delete folder").clicked() {
                    st.confirm = Some(Confirm {
                        title: "Delete folder?".into(),
                        message: format!("\u{201c}{name}\u{201d} will be removed. Its lists are kept and moved to the top level."),
                        confirm_label: "Delete folder".into(),
                        action: ConfirmAction::DeleteFolder(fid),
                    });
                    ui.close();
                }
            });
            if !collapsed {
                let lists: Vec<Id> = st.store.lists_in(Some(fid)).iter().map(|l| l.id).collect();
                for lid in lists {
                    Self::list_row(ui, st, lid, 14.0, counts);
                }
            }
            // A folder dropped here goes before it or after its lists.
            let block = egui::Rect::from_min_max(r.rect.min, egui::pos2(r.rect.right(), ui.min_rect().bottom().max(r.rect.bottom())));
            reorder::drop_on_task_row(ui, st, || TaskRow::Folder(fid), r.rect, block, r.rect.left() + widgets::NAV_ICON_X);
        }
        head
    }

    /// "Move up" and "Move down" in a sidebar item's menu, for moving it
    /// without dragging. `first` / `last`: it can't go further that way.
    fn move_items(ui: &mut egui::Ui, mut move_by: impl FnMut(i32) -> bool, first: bool, last: bool) {
        if ui.add_enabled(!first, egui::Button::new("Move up")).clicked() {
            move_by(-1);
            ui.close();
        }
        if ui.add_enabled(!last, egui::Button::new("Move down")).clicked() {
            move_by(1);
            ui.close();
        }
    }

    /// The tags, under their caption (nothing without tags). Returns the
    /// caption's row.
    fn tags_group(ui: &mut egui::Ui, st: &mut AppState, counts: &SidebarCounts, pal: &theme::Palette) -> Option<egui::Rect> {
        if counts.tags.is_empty() {
            return None;
        }
        let caption = Self::caption(ui, "Tags");
        let head = egui::Rect::from_x_y_ranges(ui.max_rect().x_range(), caption.rect.y_range());
        let caption = reorder::source(caption, || SidebarDrag::TaskNav(TaskNav::Tags));
        Self::hide_menu(&caption, st, TaskNav::Tags);
        let bg = theme::sidebar_fill(ui);
        let n = counts.tags.len();
        for (i, (tag, count)) in counts.tags.iter().enumerate() {
            let selected = matches!(&st.selection, Selection::Tag(active) if model::tag_eq(active, tag));
            let color = views::tags::colors(&st.store, tag, bg).0;
            let r = widgets::nav_row(ui, selected, NavMark::Icon(Icon::Hash, Some(color)), tag, Some((*count, pal.muted)), 0.0, pal.accent);
            let r = reorder::source(r, || SidebarDrag::Tag(tag.clone()));
            reorder::drop_on_task_row(ui, st, || TaskRow::Tag(tag.clone()), r.rect, r.rect, r.rect.left() + widgets::NAV_ICON_X);
            if r.clicked() {
                st.selected_task = None;
                st.selection = Selection::Tag(tag.clone());
                st.filter.clear();
            }
            // Dropping a task here tags it.
            if r.dnd_hover_payload::<DragTask>().is_some() {
                ui.painter().rect_stroke(r.rect, theme::radius(), egui::Stroke::new(1.5, color), egui::StrokeKind::Inside);
            }
            if let Some(p) = r.dnd_release_payload::<DragTask>() {
                if st.store.task(p.0).is_some_and(|t| !t.has_tag(tag)) {
                    if let Some(t) = st.store.task_mut(p.0) {
                        t.tags.push(tag.clone());
                    }
                    st.toast(format!("Tagged #{tag}"));
                }
            }
            r.context_menu(|ui| {
                widgets::menu(ui);
                let mut ask = views::tags::menu(ui, &st.store, tag);
                Self::move_items(ui, |dir| st.store.move_tag(tag, dir), i == 0, i + 1 == n);
                ui.separator();
                ask = ask.or(views::tags::delete_button(ui));
                if let Some(ask) = ask {
                    views::tags::apply(st, tag, ask);
                }
            });
        }
        Some(head)
    }

    /// A list and, unless Settings or its own settings hide them there, the folders in it.
    fn list_row(ui: &mut egui::Ui, st: &mut AppState, lid: Id, indent: f32, counts: &SidebarCounts) {
        let Some(list) = st.store.list(lid) else { return };
        let name = list.name.clone();
        let color = theme::rgb(list.color);
        let folder = list.folder;
        let count = counts.lists.get(&lid).copied().unwrap_or_default();
        // The mark of a list with folders to show folds them away.
        let in_sidebar = list.own.sidebar_folders.unwrap_or(st.settings.sidebar_list_folders);
        let open = (in_sidebar && !list.folders.is_empty()).then_some(!list.folders_collapsed);
        let mark = open.map_or(NavMark::Dot(color), |open| NavMark::Disclosure(open, Some(color)));
        let sel = Selection::List(lid);
        let muted = ui.visuals().weak_text_color();
        let accent = ui.visuals().hyperlink_color;
        let r = widgets::nav_row(ui, st.selection == sel, mark, &name, Some((count, muted)), indent, accent);
        let r = reorder::source(r, || SidebarDrag::List(lid));
        // Drop target: dragging a task here moves it to this list, out of any folder.
        // (Asking for a released task takes away whatever is dragged, so only
        // when it is one: a list's own drop comes further down.)
        if r.dnd_hover_payload::<DragTask>().is_some() {
            ui.painter().rect_stroke(r.rect, theme::radius(), egui::Stroke::new(1.5, color), egui::StrokeKind::Inside);
            if let Some(p) = r.dnd_release_payload::<DragTask>() {
                if st.store.move_task(p.0, TaskPlace::list(lid)) {
                    st.toast(format!("Moved to {name}"));
                }
            }
        }
        // Clicking the arrow folds the folders; clicking the name shows the list.
        let on_arrow = open.is_some() && r.interact_pointer_pos().is_some_and(|p| p.x < r.rect.left() + indent + widgets::NAV_LABEL_X - 4.0);
        if open.is_some() && (r.clicked() && on_arrow || r.double_clicked() && !on_arrow) {
            if let Some(l) = st.store.list_mut(lid) {
                l.folders_collapsed = !l.folders_collapsed;
            }
        } else if r.clicked() {
            st.selected_task = None;
            st.selection = sel;
            st.filter.clear();
        }
        if open == Some(true) {
            let folders: Vec<(Id, String)> = st.store.list(lid).map(|l| l.folders.iter().map(|f| (f.id, f.name.clone())).collect()).unwrap_or_default();
            for (fid, fname) in folders {
                let count = counts.task_folders.get(&(lid, fid)).copied().unwrap_or_default();
                Self::task_folder_row(ui, st, lid, fid, &fname, indent + 14.0, count);
            }
        }
        // Another list goes before this one, or after it and its folders.
        let block = egui::Rect::from_min_max(r.rect.min, egui::pos2(r.rect.right(), ui.min_rect().bottom().max(r.rect.bottom())));
        reorder::drop_on_task_row(ui, st, || TaskRow::List(lid), r.rect, block, r.rect.left() + indent + widgets::NAV_ICON_X);
        r.context_menu(|ui| widgets::actions_menu(ui, |ui| {
            if ui.button("New folder in list").clicked() {
                st.name_dialog = Some((NameDialog::NewTaskFolder { list: lid, task: None }, String::new()));
                ui.close();
            }
            if ui.button("Rename").clicked() {
                st.name_dialog = Some((NameDialog::RenameList(lid), name.clone()));
                ui.close();
            }
            if ui.button("List settings\u{2026}").on_hover_text("Its own view, sorting and rows").clicked() {
                st.item_settings = Some(crate::settings_ui::Item::List(lid));
                ui.close();
            }
            ui.menu_button("Colour", |ui| {
                ui.horizontal_wrapped(|ui| {
                    for c in LIST_COLORS {
                        let (rect, resp) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::click());
                        ui.painter().circle_filled(rect.center(), 8.0, theme::rgb(c));
                        if resp.clicked() {
                            if let Some(l) = st.store.list_mut(lid) {
                                l.color = c;
                            }
                            ui.close();
                        }
                    }
                });
            });
            ui.menu_button("Move to folder", |ui| widgets::actions_menu(ui, |ui| {
                if ui.add_enabled(folder.is_some(), egui::Button::new("(Top level)")).clicked() {
                    if let Some(l) = st.store.list_mut(lid) {
                        l.folder = None;
                    }
                    ui.close();
                }
                let folders: Vec<(Id, String)> = st.store.folders_sorted().iter().map(|f| (f.id, f.name.clone())).collect();
                for (fid, fname) in folders {
                    if ui.add_enabled(folder != Some(fid), egui::Button::new(fname)).clicked() {
                        if let Some(l) = st.store.list_mut(lid) {
                            l.folder = Some(fid);
                        }
                        ui.close();
                    }
                }
            }));
            let siblings: Vec<Id> = st.store.lists_in(folder).iter().map(|l| l.id).collect();
            let (first, last) = (siblings.first() == Some(&lid), siblings.last() == Some(&lid));
            Self::move_items(ui, |dir| st.store.move_list(lid, dir), first, last);
            ui.separator();
            if ui.button("Archive list…").clicked() {
                crate::archive::ask(st, vec![crate::archive::Key::Active(crate::archive::Kind::Lists, lid)],
                    format!("Archive “{name}” with all its tasks?"));
                ui.close();
            }
            let can_delete = st.store.lists.len() > 1;
            let delete = RichText::new("Delete list…").color(theme::current(ui).danger);
            if ui.add_enabled(can_delete, egui::Button::new(delete)).on_disabled_hover_text("You need at least one list").clicked() {
                let n = st.store.tasks.iter().filter(|t| t.list == lid).count();
                st.confirm = Some(Confirm {
                    title: "Delete list?".into(),
                    message: match n {
                        0 => format!("\u{201c}{name}\u{201d} will be moved to the trash. You can restore it."),
                        n => format!("\u{201c}{name}\u{201d} and its {} will be moved to the trash. You can restore them.", crate::notes::ui::plural(n, "task")),
                    },
                    confirm_label: "Move to trash".into(),
                    action: ConfirmAction::DeleteList(lid),
                });
                ui.close();
            }
        }));
    }

    /// A folder inside a list, under it.
    fn task_folder_row(ui: &mut egui::Ui, st: &mut AppState, list: Id, folder: Id, name: &str, indent: f32, count: usize) {
        let sel = Selection::TaskFolder { list, folder };
        let muted = ui.visuals().weak_text_color();
        let accent = ui.visuals().hyperlink_color;
        let r = widgets::nav_row(ui, st.selection == sel, NavMark::Icon(Icon::Folder, None), name, Some((count, muted)), indent, accent);
        let r = reorder::source(r, || SidebarDrag::TaskFolder(list, folder));
        reorder::drop_on_task_row(ui, st, || TaskRow::TaskFolder(list, folder), r.rect, r.rect, r.rect.left() + indent + widgets::NAV_ICON_X);
        if r.dnd_hover_payload::<DragTask>().is_some() {
            ui.painter().rect_stroke(r.rect, theme::radius(), egui::Stroke::new(1.5, accent), egui::StrokeKind::Inside);
            if let Some(p) = r.dnd_release_payload::<DragTask>() {
                let to = TaskPlace { list, folder: Some(folder) };
                if st.store.move_task(p.0, to) {
                    st.toast(format!("Moved to {}", st.store.place_name(to)));
                }
            }
        }
        if r.clicked() {
            st.selected_task = None;
            st.selection = sel;
            st.filter.clear();
        }
        r.context_menu(|ui| {
            widgets::menu(ui);
            views::task_folder_menu(ui, st, list, folder);
            if ui.button("Hide folders from sidebar").clicked() {
                let own = st.store.list(list).is_some_and(|l| l.own.sidebar_folders.is_some());
                st.hide_sidebar_folders(list);
                st.toast(if own {
                    "This list's folders are hidden from the sidebar. Show them again in its List settings."
                } else {
                    "Folders inside lists are hidden from the sidebar. Show them again in Settings > Tasks."
                });
                ui.close();
            }
        });
    }

    // ------------------------------------------------------------------
    // Header & central
    // ------------------------------------------------------------------

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let st = &mut self.st;
        let integrated = st.integrated_title_bar;
        // Empty space in the bar moves the window; the widgets keep their clicks.
        crate::chrome::title_bar_area(ui, integrated);
        let inset = crate::chrome::leading_inset(ui.ctx(), integrated);
        let size = egui::vec2(ui.available_width(), ui.available_height().max(30.0));
        ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), |ui| {
            ui.add_space(4.0 + inset);
            if widgets::sidebar_toggle(ui, !st.focus_mode, &st.keymap.hint(Action::FocusMode)).clicked() {
                st.focus_mode = !st.focus_mode;
            }
            // Measure the actual controls, including the running timer and
            // native window buttons. Keep a strip of draggable title bar.
            let left = ui.next_widget_position().x;
            let bar = st.settings.top_bar.clone();
            let mut controls = ui.new_child(egui::UiBuilder::new()
                .max_rect(ui.available_rect_before_wrap())
                .layout(Layout::right_to_left(Align::Center)));
            crate::chrome::window_buttons(&mut controls, integrated);
            if integrated && !cfg!(target_os = "macos") {
                controls.add_space(6.0);
            }
            controls.spacing_mut().item_spacing.x = 2.0;
            if icons::button(&mut controls, Icon::Gear, st.show_settings, &st.keymap.tip("Settings", Action::Settings)).clicked() {
                st.show_settings = !st.show_settings;
            }
            if bar.split {
                crate::split::button(&mut controls, st);
            }
            if st.settings.focus_timer || bar.save_status {
                icons::separator(&mut controls);
            }
            controls.spacing_mut().item_spacing.x = 8.0;
            if st.settings.focus_timer {
                crate::pomodoro::compact(&mut controls, st);
            }
            if bar.save_status {
                save_indicator(&mut controls, st);
            }
            let right = controls.next_widget_position().x;
            if !bar.search || right - left < 32.0 {
                return;
            }
            let center = ui.ctx().content_rect().center().x;
            let end = right - 20.0;
            let room = (end - left).max(30.0);
            let ideal = (ui.max_rect().width() * 0.4).clamp(300.0, 460.0);
            // Narrow the field symmetrically before shifting it left.
            let width = ideal.min(((end - center) * 2.0).max(188.0)).min(room);
            let x = (center - width * 0.5).min(left + room - width).max(left);
            ui.add_space(x - left);
            let sections = (st.settings.tasks_section, st.settings.notes_section);
            let search = search_button(ui, width, width < 300.0, sections, &st.keymap.hint(Action::Search));
            if search.clicked() {
                st.palette.toggle();
            }
            #[cfg(test)]
            ui.ctx().data_mut(|data| {
                let gap = egui::Rect::from_min_max(search.rect.right_top(), egui::pos2(right, search.rect.bottom()));
                data.insert_temp(egui::Id::new("top_bar_test_gap"), gap);
                data.insert_temp(egui::Id::new("top_bar_search"), search.rect);
            });
        });
    }

    fn tasks_header(ui: &mut egui::Ui, st: &mut AppState) {
        let width = ui.available_width();
        let compact = width < 465.0;
        let filter_id = crate::split::id("tasks.filter");
        let mut filtering = !st.filter.is_empty() || ui.data(|d| d.get_temp::<bool>(filter_id).unwrap_or_default());
        let mut focus_filter = false;
        ui.add_space(if compact { 4.0 } else { 12.0 });
        ui.horizontal(|ui| {
            let title = st.selection_title();
            let in_list = match st.selection {
                Selection::List(id) => Some(id),
                _ => None,
            };
            let room = width - if compact { 162.0 } else { 260.0 } - if in_list.is_some() { 31.0 } else { 0.0 };
            let font = theme::bold(20.0);
            let title_text = fit_text(ui, &title, room.max(42.0), font.clone());
            ui.add(egui::Label::new(RichText::new(title_text).font(font)).truncate()).on_hover_text(title);
            if width >= 540.0 && st.selection == Selection::Smart(Smart::Today) && st.view() == ViewMode::List {
                ui.add_space(4.0);
                ui.label(RichText::new(st.today.format("%a, %b %-d").to_string()).size(13.0).weak());
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                let sorted = st.sort();
                let sort_tip = format!("Sort tasks by {}", sorted.label().to_lowercase());
                let sort = icons::button(ui, Icon::Sort, sorted != SortBy::Manual, &sort_tip);
                egui::Popup::menu(&sort).show(|ui| {
                    widgets::menu(ui);
                    for option in SortBy::ALL {
                        if ui.selectable_label(option == sorted, option.label()).clicked() {
                            st.set_sort(option);
                        }
                    }
                });
                if let Some(list) = in_list {
                    if icons::button(ui, Icon::NewFolder, false, "New folder in this list").clicked() {
                        st.name_dialog = Some((NameDialog::NewTaskFolder { list, task: None }, String::new()));
                    }
                }
                let filter = icons::button_with_id(ui, filter_id.with("toggle"), Icon::Filter, filtering, "Filter tasks");
                if filter.clicked() {
                    filtering = !filtering;
                    focus_filter = filtering;
                    if !filtering {
                        st.filter.clear();
                    }
                }
                icons::separator(ui);
                let shown = st.view();
                if compact {
                    let view = icons::menu_button(ui, shown.label(), "Task view");
                    egui::Popup::menu(&view).show(|ui| {
                        widgets::menu(ui);
                        for option in ViewMode::ALL {
                            if ui.selectable_label(option == shown, option.label()).clicked() {
                                st.set_view(option);
                            }
                        }
                    });
                } else {
                    for view in ViewMode::ALL.into_iter().rev() {
                        let icon = match view {
                            ViewMode::List => Icon::Bullets,
                            ViewMode::Kanban => Icon::Board,
                            ViewMode::Matrix => Icon::Grid,
                            ViewMode::Calendar => Icon::Calendar,
                            ViewMode::Plan => Icon::Checklist,
                        };
                        let selected = view == shown;
                        let tip = st.keymap.tip(&format!("{} view", view.label()), Action::View(view));
                        if icons::button(ui, icon, selected, &tip).clicked() && !selected {
                            st.set_view(view);
                        }
                    }
                }
            });
        });
        ui.add_space(if compact { 4.0 } else { 12.0 });
        crate::quickadd::quick_add_bar(ui, st);
        if filtering {
            ui.horizontal(|ui| {
                let width = ui.available_width() - icons::ICON_W - ui.spacing().item_spacing.x;
                let response = widgets::search_field_as(ui, Some(filter_id), &mut st.filter.text, "Filter tasks", width);
                if focus_filter {
                    response.request_focus();
                }
                let escape = response.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape));
                if icons::button(ui, Icon::Close, false, "Clear filter").clicked() || escape {
                    st.filter.clear();
                    response.surrender_focus();
                    filtering = false;
                }
            });
            if filtering {
                views::tags::filter_row(ui, st);
            }
        }
        ui.data_mut(|d| d.insert_temp(filter_id, filtering && st.filter.is_empty()));
        ui.add_space(if compact { 6.0 } else { 12.0 });
    }

    fn central(ui: &mut egui::Ui, st: &mut AppState) {
        match st.section {
            Section::Tasks if st.selection == Selection::Home => views::home::show(ui, st),
            Section::Tasks => {
                Self::tasks_header(ui, st);
                match st.view() {
                    ViewMode::List => views::list::show(ui, st),
                    ViewMode::Kanban => views::kanban::show(ui, st),
                    ViewMode::Matrix => views::matrix::show(ui, st),
                    ViewMode::Calendar => views::calendar::show(ui, st),
                    ViewMode::Plan => views::plan::show(ui, st),
                }
            }
            Section::Calendar => views::calendar::planner::central(ui, st),
            Section::Notes => crate::notes::ui::central(ui, st),
        }
    }

    fn task_list_visible(ctx: &egui::Context, st: &AppState, width: f32) -> bool {
        if st.focus_mode || st.selected_task.is_none() {
            return true;
        }
        if let Some(pane) = st.split.width() {
            return width >= 700.0 && pane >= crate::split::DETAILS_BESIDE;
        }
        // The detail view replaces the list on narrow windows. Use the
        // cached sidebar width, clamped to the same bounds as content_panels.
        let sidebar_limit = (width - 350.0).clamp(160.0, 420.0);
        let sidebar = egui::containers::panel::PanelState::load(ctx, egui::Id::new("sidebar"))
            .map_or(st.settings.sidebar_width, |p| p.size().x)
            .clamp(160.0, sidebar_limit);
        width >= 700.0 && width - sidebar >= 660.0
    }

    fn content_panels(&mut self, ui: &mut egui::Ui) {
        let width = ui.available_width();
        let sidebar_limit = (width - 350.0).clamp(160.0, 420.0);
        let mut wants_detail = wants_detail(&self.st);
        // On a small screen details replace the task view. Leave a clear path
        // back via the detail header's close button or the quick-add shortcut.
        if wants_detail && self.st.focus_quick_add && self.st.split.width().unwrap_or(width - self.st.settings.sidebar_width) < 660.0 {
            self.st.selected_task = None;
            wants_detail = false;
        }
        let detail_replaces_sidebar = wants_detail && width < 700.0;
        if !detail_replaces_sidebar {
            let mut expanded = !self.st.focus_mode;
            let sidebar_id = egui::Id::new("sidebar");
            let preferred = self.st.settings.sidebar_width.clamp(160.0, sidebar_limit);
            let r = egui::Panel::left(sidebar_id)
                .frame(egui::Frame::side_top_panel(ui.style()).fill(theme::sidebar_fill(ui)).inner_margin(egui::Margin { left: 8, right: 8, top: 2, bottom: 2 }))
                .resizable(true)
                .default_size(preferred)
                .size_range(160.0..=sidebar_limit)
                .show_collapsible(ui, &mut expanded, |ui| {
                    // The divider owns this space. Keep child layout and rounding
                    // from feeding a wider content rectangle back into PanelState.
                    let (_, bounds) = ui.allocate_space(ui.available_size());
                    let mut content = ui.new_child(egui::UiBuilder::new().max_rect(bounds));
                    content.shrink_clip_rect(bounds);
                    self.sidebar(&mut content);
                });
            // A slide never changes the saved divider position.
            self.st.focus_mode = !expanded;
            if let Some(w) = r.map(|r| r.response.rect.width()).filter(|w| {
                expanded && w.round() != preferred.round() && ui.input(|i| i.pointer.primary_released())
            }) {
                self.st.settings.sidebar_width = w.round();
                self.st.settings_dirty = true;
            }
            if self.st.settings.sidebar_width > sidebar_limit {
                // egui caches the rendered width ahead of the panel's default.
                // Drop a window-imposed width so expanding restores the user's choice.
                ui.data_mut(|data| data.remove::<egui::containers::panel::PanelState>(sidebar_id));
            }
        }
        crate::split::show(ui, &mut self.st, |ui, st| Self::page(ui, st, width < 700.0));
    }

    /// What a pane shows, with the details of its task or event. `narrow`:
    /// the window is, so details never go beside the page.
    fn page(ui: &mut egui::Ui, st: &mut AppState, narrow: bool) {
        let event_open = st.section == Section::Calendar && st.selected_event.is_some();
        let wants_detail = wants_detail(st);
        let remaining = ui.available_width();
        let beside = !narrow && remaining >= crate::split::DETAILS_BESIDE;
        let detail_page = wants_detail && !beside;
        st.details_fit = !st.focus_mode && beside;
        // The task being typed in the add-task box. It never covers the box.
        let new_task = !wants_detail && crate::quickadd::draft::shown(st);
        let detail = |ui: &mut egui::Ui, st: &mut AppState| {
            if event_open {
                views::calendar::editor::panel(ui, st);
            } else if new_task {
                views::detail::show_new(ui, st);
            } else {
                views::detail::show(ui, st);
            }
        };
        if new_task || (wants_detail && !detail_page) {
            egui::Panel::right(crate::split::id("detail"))
                .frame(egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin { right: theme::PANEL_PAD - theme::SCROLL_ROOM, ..theme::PANEL_PAD.into() }))
                .resizable(true)
                .default_size(if event_open { 340.0 } else { 360.0 })
                .size_range(280.0..=(remaining - 350.0).min(640.0))
                .show(ui, |ui| detail(ui, st));
        }
        // The note editor has its own reading margins. Size the other panes
        // from the space left after opening a task or event inspector.
        let width = ui.available_width();
        // So have the home pages (`home::page`).
        let own_inset = !detail_page && crate::home::shown(st);
        let inset = if st.section == Section::Notes || own_inset { 16 } else { theme::page_inset(width) };
        let bottom = if st.section == Section::Notes || ui.available_height() < 480.0 { 8 } else { 16 };
        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(ui.style()).inner_margin(egui::Margin { left: inset, right: if detail_page { inset - theme::SCROLL_ROOM } else { inset }, top: 8, bottom }))
            .show(ui, |ui| {
                if detail_page { detail(ui, st); } else { Self::central(ui, st); }
            });
        if detail_page || st.section != Section::Tasks || st.view() != ViewMode::List || st.selection == Selection::Home {
            views::list::finish_pending_rename(ui.ctx(), st);
        }
    }

    // ------------------------------------------------------------------
    // Overlays
    // ------------------------------------------------------------------

    fn dialogs(&mut self, ctx: &egui::Context) {
        let st = &mut self.st;

        // Confirmation dialog.
        if let Some(mut c) = st.confirm.clone() {
            let mut close = false;
            let mut confirmed = false;
            let adding_images = st.notes_ui.adding_images();
            let modal = egui::Modal::new(egui::Id::new("confirm")).frame(widgets::dialog_frame(ctx)).show(ctx, |ui| {
                let moving = matches!(c.action, ConfirmAction::MoveNote { .. });
                let width = if moving { 440.0 } else { 370.0 };
                ui.set_width((ctx.content_rect().width() - 56.0).clamp(120.0, width));
                ui.add(egui::Label::new(RichText::new(&c.title).font(theme::bold(18.0))).wrap());
                ui.add_space(2.0);
                egui::ScrollArea::vertical().max_height((ctx.content_rect().height() - 158.0).max(44.0)).show(ui, |ui| {
                    ui.add(egui::Label::new(&c.message).wrap());
                });
                ui.add_space(14.0);
                ui.spacing_mut().button_padding = egui::vec2(12.0, 6.0);
                if let ConfirmAction::MoveNote { rel, copy_images, .. } = &mut c.action {
                    ui.horizontal_wrapped(|ui| {
                        close = ui.button("Cancel").clicked();
                        if crate::notes::images::links::assets_rel(rel).is_some() {
                            let copy = ui.add_enabled(!adding_images, egui::Button::new("Copy images and move"));
                            if copy.on_disabled_hover_text("Magnetite is still adding images to a note").clicked() {
                                *copy_images = true;
                                confirmed = true;
                            }
                        }
                        confirmed |= ui.button(&c.confirm_label).clicked();
                    });
                    return;
                }
                ui.with_layout(Layout::right_to_left(Align::Center).with_main_wrap(true), |ui| {
                    let colors = theme::current(ui);
                    let fill = if matches!(c.action, ConfirmAction::Archive(_)) { colors.accent } else { colors.danger };
                    let label = RichText::new(&c.confirm_label).font(theme::bold(13.0)).color(widgets::contrast_text(fill));
                    let action = egui::Button::new(label).min_size(egui::vec2(80.0, 31.0)).fill(fill).stroke(egui::Stroke::NONE);
                    confirmed = ui.add(action).clicked();
                    close = ui.button("Cancel").clicked();
                });
            });
            // Don't reuse the Enter that opened the dialog from a menu.
            if modal.is_top_modal && !matches!(c.action, ConfirmAction::QuitWithoutSaving | ConfirmAction::MoveNote { .. }) {
                confirmed |= ctx.input(|i| i.key_pressed(Key::Enter));
            }
            if modal.should_close() {
                close = true;
            }
            // Enter on a focused Cancel also matches the dialog shortcut.
            if confirmed && !close {
                if matches!(c.action, ConfirmAction::QuitWithoutSaving) {
                    self.discard_on_exit = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                } else {
                    Self::run_confirm(st, c.action);
                }
                close = true;
            }
            if close {
                st.confirm = None;
            }
        }

        // Name dialog (new/rename list or folder).
        if let Some((kind, mut text)) = st.name_dialog.take() {
            let title = match kind {
                NameDialog::NewList { .. } => "New list",
                NameDialog::NewFolder | NameDialog::NewTaskFolder { .. } => "New folder",
                NameDialog::RenameList(_) => "Rename list",
                NameDialog::RenameFolder(_) | NameDialog::RenameTaskFolder { .. } => "Rename folder",
                NameDialog::NewTag(_) => "New tag",
                NameDialog::RenameTag(_) => "Rename tag",
            };
            let usable = |text: &str| match kind {
                NameDialog::NewTag(_) | NameDialog::RenameTag(_) => model::clean_tag(text).is_some(),
                _ => !text.trim().is_empty(),
            };
            let mut done = false;
            let mut cancel = false;
            let modal = egui::Modal::new(egui::Id::new("name_dialog")).frame(widgets::dialog_frame(ctx)).show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 56.0).clamp(120.0, 350.0));
                ui.label(RichText::new(title).font(theme::bold(18.0)));
                ui.add_space(6.0);
                let r = ui.add(TextBox::new(egui::TextEdit::singleline(&mut text).hint_text("Name").desired_width(f32::INFINITY)));
                if !r.has_focus() && !r.lost_focus() {
                    r.request_focus();
                }
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    done = true;
                }
                if let NameDialog::RenameTag(tag) = &kind {
                    if let Some(note) = views::tags::rename_note(&st.store, tag, &text) {
                        ui.add_space(4.0);
                        ui.label(RichText::new(note).small().color(ui.visuals().weak_text_color()));
                    }
                }
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Center).with_main_wrap(true), |ui| {
                    let action = match kind {
                        NameDialog::NewList { .. } | NameDialog::NewFolder | NameDialog::NewTaskFolder { .. } | NameDialog::NewTag(_) => "Create",
                        _ => "Rename",
                    };
                    ui.spacing_mut().button_padding = egui::vec2(12.0, 6.0);
                    if ui.add_enabled(usable(&text), widgets::primary(ui, action)).clicked() {
                        done = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
            if modal.should_close() {
                cancel = true;
            }
            if done && !cancel && usable(&text) {
                match kind {
                    NameDialog::NewList { folder } => {
                        let id = st.store.add_list(&text, folder);
                        st.selection = Selection::List(id);
                    }
                    NameDialog::NewFolder => {
                        st.store.add_folder(&text);
                    }
                    NameDialog::NewTaskFolder { list, task } => {
                        let folder = st.store.add_task_folder(list, &text);
                        if let Some(task) = task {
                            st.store.move_task(task, TaskPlace { list, folder });
                        }
                    }
                    NameDialog::RenameTaskFolder { list, folder } => st.store.rename_task_folder(list, folder, &text),
                    NameDialog::RenameList(id) => {
                        if let Some(l) = st.store.list_mut(id) {
                            l.name = model::clean_name(&text, &l.name.clone());
                        }
                    }
                    NameDialog::RenameFolder(id) => {
                        if let Some(f) = st.store.folder_mut(id) {
                            f.name = model::clean_name(&text, &f.name.clone());
                        }
                    }
                    NameDialog::NewTag(id) => views::tags::add_to_task(st, id, &text),
                    NameDialog::RenameTag(tag) => views::tags::rename(st, &tag, &text),
                }
            } else if !cancel && !done {
                st.name_dialog = Some((kind, text));
            }
        }

        views::calendar::planner::dialogs(ctx, st);
        views::calendar::planner::dropped_files(ctx, st);

    }

    fn run_confirm(st: &mut AppState, action: ConfirmAction) {
        match action {
            ConfirmAction::QuitWithoutSaving => {} // Handled by the window.
            ConfirmAction::Archive(keys) => crate::archive::quick(st, &keys),
            ConfirmAction::DeleteList(id) => {
                let Some(name) = st.store.list(id).map(|l| crate::widgets::ellipsize(&l.name, 40)) else { return };
                let before = crate::trash::marks(st);
                st.store.delete_list(id);
                st.validate_selection();
                st.deleted_toast(format!("Moved \u{201c}{name}\u{201d} to the trash"), before);
            }
            ConfirmAction::DeleteFolder(id) => {
                st.store.delete_folder(id);
                st.validate_selection();
                st.toast("Folder deleted; its lists were kept");
            }
            ConfirmAction::DeleteTag(tag) => views::tags::delete(st, &tag),
            ConfirmAction::DeleteTaskFolder { list, folder } => {
                st.store.delete_task_folder(list, folder);
                st.validate_selection();
                st.toast("Folder deleted; its tasks were kept");
            }
            ConfirmAction::MoveNote { copy_images, .. } => crate::notes::ui::confirm_move(st, copy_images),
            ConfirmAction::TrashNote(rel) => {
                match crate::notes::ui::send_to_trash(st, &rel) {
                    Ok(linked) => {
                        if linked > 0 {
                            st.toast(format!(
                                "Moved to trash. {linked} note{} link{} to it: those links show in red until you restore it.",
                                if linked == 1 { "" } else { "s" },
                                if linked == 1 { "s" } else { "" },
                            ));
                        } else {
                            st.toast("Moved to trash (restore it from the Trash in the sidebar)");
                        }
                    }
                    Err(crate::notes::ui::OpError::Failed(e)) => st.toast_err(format!("Could not delete: {e}")),
                    Err(crate::notes::ui::OpError::Unsaved) => {}
                }
            }
            ConfirmAction::ClearNoteHistory(rel) => {
                match st.notes.clear_history(&rel) {
                    Ok(n) => st.toast(format!("Deleted {n} earlier version{}", if n == 1 { "" } else { "s" })),
                    Err(e) => st.toast_err(format!("Could not delete the version history: {e}")),
                }
                crate::notes::ui::history_changed(st);
            }
            ConfirmAction::ClearTaskHistory(id) => {
                let Some(task) = st.store.task(id).cloned() else { return };
                match st.task_history.clear(&task) {
                    Ok(n) => st.toast(format!("Deleted {n} earlier version{}", if n == 1 { "" } else { "s" })),
                    Err(e) => st.toast_err(format!("Could not delete the task history: {e}")),
                }
            }
            ConfirmAction::ClearEventHistory(id) => {
                let Some(event) = st.events.event(id).cloned() else { return };
                match st.event_history.clear(&event) {
                    Ok(n) => st.toast(format!("Deleted {n} earlier version{}", if n == 1 { "" } else { "s" })),
                    Err(e) => st.toast_err(format!("Could not delete the event history: {e}")),
                }
            }
            ConfirmAction::EmptyTrash { notes, items } => {
                let result = crate::trash::dialog::erase(st, &notes, &items);
                match result {
                    Ok(n) => st.toast(format!("Permanently deleted {n} item{}", if n == 1 { "" } else { "s" })),
                    Err(e) => st.toast_err(format!("Could not permanently delete everything: {e}")),
                }
            }
        }
    }

    // Unlike transient toasts, a batch of drive warnings must all be
    // readable, including on a close request or after a minimized save.
    fn collect_save_warnings(&mut self) {
        for warning in crate::storage::take_warnings() {
            if !self.save_warnings.contains(&warning) { self.save_warnings.push(warning); }
        }
    }

    fn show_save_warnings(&mut self, ctx: &egui::Context) {
        self.collect_save_warnings();
        if self.save_warnings.is_empty() { return; }
        egui::Modal::new(egui::Id::new("save warnings")).frame(widgets::dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading("Check your saved files");
            egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                for warning in &self.save_warnings { ui.label(warning); }
            });
            if ui.button("OK").clicked() { self.save_warnings.clear(); }
        });
    }

    fn toasts(&mut self, ctx: &egui::Context) {
        if self.st.toasts.is_empty() {
            return;
        }
        let mut undo: Option<usize> = None;
        let mut dismiss: Option<usize> = None;
        egui::Area::new(egui::Id::new("toasts"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -16.0))
            .order(egui::Order::Foreground)
            .interactable(true)
            .show(ctx, |ui| {
                ui.set_max_width(360.0);
                let c = theme::current(ui);
                for (i, t) in self.st.toasts.iter().enumerate() {
                    // Toasts look like the theme's cards; errors and successes
                    // add a dot of their colour.
                    let (bg, fg) = (c.surface, c.text);
                    let dot = match t.kind {
                        ToastKind::Error => Some(c.danger),
                        ToastKind::Success => Some(c.success),
                        ToastKind::Info => None,
                    };
                    egui::Frame::new()
                        .fill(bg)
                        .stroke(egui::Stroke::new(1.0, c.border))
                        .corner_radius(theme::card_radius())
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .shadow(egui::Shadow { offset: [0, 4], blur: 14, spread: 0, color: Color32::from_black_alpha(50) })
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                if let Some(dot) = dot {
                                    let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 16.0), egui::Sense::hover());
                                    ui.painter().circle_filled(rect.center(), 3.5, dot);
                                }
                                let can_undo = !t.undo.is_empty();
                                // Long messages wrap, with room left for the buttons.
                                ui.scope(|ui| {
                                    ui.set_max_width((ui.available_width() - if can_undo { 80.0 } else { 26.0 }).max(80.0));
                                    ui.add(egui::Label::new(RichText::new(&t.text).color(fg)).wrap());
                                });
                                if can_undo && ui.add(egui::Button::new(RichText::new("Undo").strong().color(fg)).frame(false)).clicked() {
                                    undo = Some(i);
                                }
                                let (rect, close) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
                                icons::paint_sized(ui.painter(), rect.center(), Icon::Close, fg, 11.0);
                                if close.on_hover_text("Dismiss").clicked() {
                                    dismiss = Some(i);
                                }
                            });
                        });
                    ui.add_space(6.0);
                }
            });
        if let Some(i) = undo {
            let keys = self.st.toasts.remove(i).undo;
            crate::trash::undo(&mut self.st, &keys);
        } else if let Some(i) = dismiss {
            self.st.toasts.remove(i);
        }
    }
}

impl eframe::App for MagnetiteApp {
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        self.st.wheel = self.scrolling.prepare(ctx, input, &self.st.settings);
        let recording = self.st.recording_shortcut.is_some();
        crate::clipboard::free_alt_keys(input, |key, modifiers| {
            recording || Chord::from_event(key, modifiers).is_some_and(|c| self.st.keymap.binds(c, &Scope::ALL))
        });
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.sync_assistants(ctx);
        self.answer_assistants();
        // eframe skips ui() for an occluded or minimized window. Keep deadlines
        // alive there too. Visible frames schedule after processing user edits.
        if ctx.input(|i| i.viewport().visible() == Some(false)) {
            self.st.today = model::today();
            self.st.now = model::now();
            self.guard_close(ctx);
            if let Some(delay) = self.housekeeping(ctx) {
                ctx.request_repaint_after(delay);
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.st.today = model::today();
        self.st.now = model::now();

        // Keep settings.zoom in sync with zooming by keyboard.
        let z = ctx.zoom_factor();
        if (z - self.st.settings.zoom).abs() > 0.001 && self.applied_theme.is_some_and(|a| a.2 == (self.st.settings.zoom * 100.0).round() as u32) {
            self.st.settings.zoom = z;
            self.st.settings_dirty = true;
            self.applied_theme = self.applied_theme.map(|(t, a, _, m, c)| (t, a, (z * 100.0).round() as u32, m, c));
        }
        // egui starts its font atlas anew when it is nearly full, and laid-out
        // text kept from before points into the old one.
        let atlas = ctx.fonts(|fonts| fonts.font_atlas_fill_ratio());
        if atlas < std::mem::replace(&mut self.atlas_fill, atlas) {
            theme::fonts_changed();
        }
        self.sync_style(&ctx);
        self.st.sync_markdown();
        let icon = crate::app_icon::find(&self.st.settings.app_icon).id;
        if crate::app_icon::shown() != icon {
            crate::app_icon::apply(&ctx, icon);
        }
        crate::caret::tick(&ctx, self.st.settings.caret.blink);
        self.st.sync_keymap();
        crate::settings_ui::capture_shortcut(&ctx, &mut self.st);
        self.collect_save_warnings();
        crate::split::tick(&ctx, &mut self.st);
        // egui applies window zoom next pass. Accumulate both key presses
        // and button clicks before submitting a single change.
        let mut window_zoom = z;
        self.handle_shortcuts(&ctx, ui.available_width(), &mut window_zoom);
        crate::split::spell(&self.st);
        self.st.in_each(|st| {
            st.validate_section();
            st.validate_selection();
            true
        });
        // Before the note under the pointer would take a dropped document.
        crate::notes::ui::take_dropped(&ctx, &mut self.st);

        let integrated = self.st.integrated_title_bar;
        crate::chrome::resize_edges(&ctx, integrated);
        let mut top = egui::Panel::top("top_bar");
        top = if integrated {
            // As tall as a system title bar, with the window buttons flush right.
            let right = if cfg!(target_os = "macos") { 6 } else { 0 };
            top.exact_size(crate::chrome::BAR_H)
                .frame(egui::Frame::side_top_panel(ui.style()).fill(theme::sidebar_fill(ui)).inner_margin(egui::Margin { left: 6, right, top: 0, bottom: 0 }))
        } else {
            top.frame(egui::Frame::side_top_panel(ui.style()).fill(theme::sidebar_fill(ui)).inner_margin(egui::Margin::symmetric(6, 5)))
        };
        let bar = top.show(ui, |ui| self.top_bar(ui));
        let over_zoom = self.zoom_bar.is_some() && zoom::under_pointer(&ctx);
        crate::notes::editor::keep_focus(&ctx, over_zoom, || self.content_panels(ui));

        self.guard_close(&ctx);
        self.dialogs(&ctx);
        crate::trash::dialog::show(&ctx, &mut self.st);
        crate::notes::drawing::ui::show(&ctx, &mut self.st);
        crate::settings_ui::show(&ctx, &mut self.st);
        crate::settings_ui::show_item(&ctx, &mut self.st);
        crate::settings_ui::ask_about_backups(&ctx, &mut self.st);
        crate::welcome::show(&ctx, &mut self.st);
        crate::palette::show(&ctx, &mut self.st);
        crate::reminders::show(&ctx, &mut self.st);
        self.toasts(&ctx);
        if self.save_warnings.is_empty() && self.st.welcome.is_none() && self.st.folder_dialog.is_none() && self.st.backups.ask.is_none() {
            self.zoom_bar = self.zoom_bar.and_then(|b| b.show(&ctx, &mut self.st, bar.response.rect.height(), &mut window_zoom));
        } else {
            self.zoom_bar = None;
        }
        if window_zoom != z {
            ctx.set_zoom_factor(window_zoom);
        }
        self.st.remember_section();
        if self.st.split.asked() {
            ctx.request_repaint();
        }
        self.keyboard_focus_last_frame = ctx.memory(|m| m.focused().is_some());
        if let Some(d) = self.housekeeping(&ctx) {
            ctx.request_repaint_after(d);
        }
        self.show_save_warnings(&ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // No assistant calls after the last save.
        self.assistants = None;
        if !self.discard_on_exit { self.st.save_all(); }
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }
}

// ----------------------------------------------------------------------
// Helpers
// ----------------------------------------------------------------------

/// The pane shows the details of a task or an event.
fn wants_detail(st: &AppState) -> bool {
    let event = st.section == Section::Calendar && st.selected_event.is_some();
    let task = matches!(st.section, Section::Tasks | Section::Calendar) && st.selected_task.is_some();
    !st.focus_mode && (event || task)
}

/// Save this pane's note, or its document from another folder, a while after
/// the last typing, and now and then without a pause. Returns when to look
/// again.
fn autosave(ctx: &egui::Context, st: &mut AppState, typing_since: &mut Option<Instant>, now: Instant, interval: Duration) -> Option<Duration> {
    // At most one of the two is open.
    let typing = st.outside.as_ref().is_some_and(|d| d.conflict.is_none() && d.note.last_edit.is_some())
        || st.open_note.as_ref().is_some_and(|n| n.last_edit.is_some());
    *typing_since = if typing { Some(typing_since.unwrap_or(now)) } else { None };
    let latest = typing_since.map(|since| since + interval.max(LONGEST_TYPING));
    let due = |edited: Instant| latest.map_or(edited + interval, |latest| latest.min(edited + interval));
    let mut next = None;
    // A document from another folder saves like a note. While another
    // app's version waits for the user's choice it isn't tried again.
    if let Some(edited) = st.outside.as_ref().filter(|d| d.conflict.is_none()).and_then(|d| d.note.last_edit) {
        let remaining = due(edited).saturating_duration_since(now);
        if !remaining.is_zero() || st.editor.composing() {
            next = Some(remaining.max(Duration::from_millis(250)));
        } else if st.flush_outside() {
            ctx.request_repaint();
        } else if let Some(doc) = st.outside.as_mut().filter(|d| d.conflict.is_none()) {
            doc.note.last_edit = Some(now + SAVE_RETRY);
            *typing_since = None;
            next = Some(interval + SAVE_RETRY);
        }
    }
    if let Some(edited) = st.open_note.as_ref().and_then(|note| note.last_edit) {
        let remaining = due(edited).saturating_duration_since(now);
        if !remaining.is_zero() || st.editor.composing() {
            next = Some(remaining.max(Duration::from_millis(250)));
        } else if st.save_open_note() {
            ctx.request_repaint();
        } else {
            if let Some(note) = st.open_note.as_mut() {
                note.last_edit = Some(now + SAVE_RETRY);
            }
            *typing_since = None;
            next = Some(interval + SAVE_RETRY);
        }
    }
    next
}

/// Before saving everything: finish names and tasks still being typed.
fn finish_fields(ctx: &egui::Context, st: &mut AppState) {
    st.in_each(|st| {
        views::list::finish_pending_rename(ctx, st);
        crate::quickadd::draft::keep(st);
        true
    });
}

/// Undo the most recent deletion still offered in a toast.
fn undo_last_delete(st: &mut AppState) {
    if let Some(pos) = st.toasts.iter().rposition(|t| !t.undo.is_empty()) {
        let keys = st.toasts.remove(pos).undo;
        crate::trash::undo(st, &keys);
    }
}

/// The top bar's search entry: looks like a field, opens the command palette.
/// `sections`: whether Tasks and Notes are on, so the hint names only what it searches.
/// `keys`: the search shortcut as shown, or empty without one.
fn search_button(ui: &mut egui::Ui, width: f32, compact: bool, sections: (bool, bool), keys: &str) -> egui::Response {
    let height = (ui.available_height() - 8.0).clamp(24.0, 30.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), "Search"));
    if ui.is_rect_visible(rect) {
        let c = theme::current(ui);
        let hover = ui.ctx().animate_bool_responsive(resp.id.with("hover"), resp.hovered());
        let focused = resp.has_focus() || resp.is_pointer_button_down_on();
        ui.painter().add(crate::textbox::shape(ui, rect, focused, resp.hovered(), theme::radius()));
        let weak = theme::mix(c.muted, c.text, 0.5 * hover);
        if width < 84.0 {
            icons::paint_sized(ui.painter(), rect.center(), Icon::Find, weak, 13.0);
            return resp.on_hover_text("Search");
        }
        icons::paint_sized(ui.painter(), egui::pos2(rect.left() + 16.0, rect.center().y), Icon::Find, weak, 13.0);
        let hint = match (compact, sections) {
            (true, _) => "Search",
            (false, (true, false)) => "Search tasks and commands",
            (false, (false, true)) => "Search notes and commands",
            (false, _) => "Search tasks, notes and commands",
        };
        let mut right = rect.right() - 11.0;
        if width >= 148.0 && !keys.is_empty() {
            let keys = ui.painter().layout_no_wrap(keys.to_owned(), egui::TextStyle::Small.resolve(ui.style()), c.muted);
            if keys.size().x < width * 0.35 {
                let key = egui::Align2::RIGHT_CENTER.anchor_size(egui::pos2(right, rect.center().y), keys.size());
                ui.painter().galley(key.min, keys, c.muted);
                right = key.left() - 10.0;
            }
        }
        let font = egui::FontId::proportional(13.0);
        let label = fit_text(ui, hint, right - rect.left() - 33.0, font.clone());
        ui.painter().text(egui::pos2(rect.left() + 32.0, rect.center().y), egui::Align2::LEFT_CENTER, label, font, weak);
    }
    resp.on_hover_text(if keys.is_empty() { "Search".to_owned() } else { format!("Search  {keys}") })
}

/// Whether everything is on disk: a quiet check mark, or "Saving…" while a
/// change waits for the next automatic save. Details appear on hover.
fn save_indicator(ui: &mut egui::Ui, st: &AppState) {
    let note = st.open_note.as_ref().filter(|_| st.section == Section::Notes);
    let outside = st.outside.as_ref().filter(|_| st.section == Section::Notes);
    let unsaved = st.store.dirty || st.events.dirty || st.plan.dirty || st.settings_dirty || st.notes.order.dirty || st.notes.marks.dirty || st.notes.titles.dirty || st.open_note.iter().chain(st.note_beside()).any(|n| n.last_edit.is_some())
        || st.outside.as_deref().into_iter().chain(st.outside_beside()).any(|d| d.is_dirty());
    // Edits that wait for the user aren't "Saving…".
    let held = st.outside.as_deref().into_iter().chain(st.outside_beside()).find_map(|d| d.held());
    let weak = ui.visuals().weak_text_color();
    // Keep the search field still while the save state changes.
    let font = egui::TextStyle::Small.resolve(ui.style());
    let width = ui.painter().layout_no_wrap("Not saved".into(), font.clone(), weak).size().x;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 24.0), egui::Sense::hover());
    if held.is_some() || unsaved {
        let (text, color) = if held.is_some() { ("Not saved", theme::palette(ui, &st.settings).warn) } else { ("Saving…", weak) };
        ui.painter().text(rect.right_center(), egui::Align2::RIGHT_CENTER, text, font, color);
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), text));
    } else {
        icons::paint_sized(ui.painter(), rect.right_center() - egui::vec2(8.0, 0.0), Icon::Check, weak, 12.0);
    }
    resp.on_hover_ui(|ui| {
        ui.label(match held.as_deref() {
            Some(why) => why,
            None if unsaved => "Changes are saved automatically",
            None => "All changes saved",
        });
        if let Some(note) = note {
            if let Some(m) = note.disk_mtime {
                ui.label(format!("Note last saved {}", crate::notes::ui::relative_time(m, std::time::SystemTime::now())));
            }
            if let Ok(path) = st.notes.abs(&note.rel) {
                ui.weak(path.display().to_string());
            }
        } else if let Some(doc) = outside {
            if let Some(m) = doc.note.disk_mtime.filter(|_| held.is_none()) {
                ui.label(format!("File last saved {}", crate::notes::ui::relative_time(m, std::time::SystemTime::now())));
            }
            ui.weak(crate::notes::outside::shown(&doc.path));
        } else {
            ui.weak(format!("Data folder: {}", st.storage.root.display()));
        }
    });
}

/// Truncate a label at a character boundary using its actual font metrics.
fn fit_text(ui: &egui::Ui, s: &str, max_w: f32, font: egui::FontId) -> String {
    let w = ui.painter().layout_no_wrap(s.to_string(), font.clone(), Color32::WHITE).size().x;
    if w <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let cand: String = chars[..mid].iter().collect::<String>() + "…";
        if ui.painter().layout_no_wrap(cand, font.clone(), Color32::WHITE).size().x <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    chars[..lo].iter().collect::<String>() + "…"
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use eframe::egui::{epaint::Shape, Event, FullOutput, Id, PointerButton, Pos2, RawInput, Rect};
    use eframe::App;

    pub(super) fn label_center(frame: &FullOutput, title: &str) -> Pos2 {
        fn find(shape: &Shape, title: &str) -> Option<Rect> {
            match shape {
                Shape::Text(t) if t.galley.text() == title => Some(t.galley.rect.translate(t.pos.to_vec2())),
                Shape::Vec(shapes) => shapes.iter().find_map(|s| find(s, title)),
                _ => None,
            }
        }
        frame.shapes.iter().find_map(|clipped| {
            let rect = find(&clipped.shape, title)?.intersect(clipped.clip_rect);
            rect.is_positive().then(|| rect.center())
        }).unwrap_or_else(|| panic!("No visible label {title:?}"))
    }

    #[test]
    fn first_run_shows_progress_and_can_advance_at_minimum_size() {
        let ctx = egui::Context::default();
        let mut wizard = crate::welcome::Wizard::first_run(Vec::new());
        ctx.set_fonts(theme::builtin_fonts());
        theme::apply(&ctx, wizard.settings());
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(560.0, 380.0));
        let mut frame = |events| {
            let input = RawInput { screen_rect: Some(screen), events, ..Default::default() };
            ctx.run_ui(input, |ui| {
                assert!(crate::welcome::first_run_screen(ui, &mut wizard).is_none());
            })
        };
        frame(vec![]);
        let hello = frame(vec![]);
        let start = label_center(&hello, "Get started");
        assert!(start.y > label_center(&hello, "Step 1 of 6").y);
        for pressed in [true, false] {
            frame(vec![Event::PointerMoved(start), Event::PointerButton {
                pos: start, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            }]);
        }
        let folder = frame(vec![]);
        assert!(label_center(&folder, "Step 2 of 6").y < label_center(&folder, "Choose a folder").y);
    }

    #[test]
    fn sidebar_totals_match_navigation_and_skip_hidden_groups() {
        let root = std::env::temp_dir().join(format!("magnetite-sidebar-counts-{}", std::process::id()));
        let mut st = AppState::new(Storage::new(root.clone()));
        let folder = st.store.add_folder("Courses");
        let list = st.store.add_list("Studio", Some(folder));
        for i in 0..6 {
            let id = st.store.add_task(list, "Read");
            let task = st.store.task_mut(id).unwrap();
            task.tags = vec!["Studio".into(), "studio".into()];
            task.due = match i {
                0 => None,
                1 => st.today.pred_opt(),
                2 => Some(st.today + chrono::Duration::days(7)),
                _ => Some(st.today),
            };
            if i == 3 { task.start = st.today.succ_opt(); }
            if i == 4 { task.priority = model::Priority::High; }
            if i == 5 { st.store.set_status(id, model::Status::Done); }
        }
        let counts = SidebarCounts::collect(&st, TaskNav::ALL);
        for smart in Smart::ALL {
            assert_eq!(counts.smart[smart as usize], st.count_for(&Selection::Smart(smart)), "{smart:?}");
        }
        assert!(counts.overdue);
        assert_eq!(counts.lists[&list], 5);
        assert_eq!(counts.folders[&folder], 5);
        assert_eq!(counts.tags, vec![("Studio".to_owned(), 5)]);
        let hidden = SidebarCounts::collect(&st, &[TaskNav::Smart(Smart::Today)]);
        assert_eq!(hidden.smart, counts.smart);
        assert!(hidden.lists.is_empty() && hidden.folders.is_empty() && hidden.tags.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn integrated_title_bar_moves_the_window_from_empty_space_only() {
        let root = std::env::temp_dir().join(format!("magnetite-title-bar-{}", std::process::id()));
        let storage = Storage::new(root.clone());
        storage.ensure_dirs().unwrap();
        storage.save_settings(&crate::model::Settings { standard_title_bar: true, ..Default::default() }).unwrap();
        let ctx = egui::Context::default();
        let mut app = MagnetiteApp::new(&ctx, root.clone(), true, crate::folder::Chosen::Saved);
        // The launch mode can disagree with the preference loaded for next time.
        assert!(app.st.integrated_title_bar);
        assert!(app.st.settings.standard_title_bar);
        let mut frame = eframe::Frame::_new_kittest();
        let mut run = |app: &mut MagnetiteApp, events| {
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1100.0, 640.0))),
                events,
                ..Default::default()
            };
            ctx.run_ui(raw, |ui| app.ui(ui, &mut frame))
        };
        let press = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let starts_drag = |out: &FullOutput| {
            out.viewport_output.values().any(|v| v.commands.contains(&egui::ViewportCommand::StartDrag))
        };
        run(&mut app, vec![]);
        let output = run(&mut app, vec![]);

        // The search field in the bar keeps its click.
        let search = label_center(&output, "Search tasks, notes and commands");
        run(&mut app, vec![Event::PointerMoved(search), press(search, true)]);
        let out = run(&mut app, vec![press(search, false)]);
        assert!(app.st.palette.open);
        assert!(!starts_drag(&out));
        app.st.palette.open = false;
        // Let the closed palette's backdrop leave the hit test.
        run(&mut app, vec![]);
        run(&mut app, vec![]);

        // Empty space between the search field and the right-hand controls drags the window.
        let gap = ctx.data(|data| data.get_temp::<Rect>(Id::new("top_bar_test_gap"))).unwrap();
        assert!(gap.is_positive(), "the top bar should have empty space");
        let empty = gap.center();
        run(&mut app, vec![Event::PointerMoved(empty), press(empty, true)]);
        let mut dragged = false;
        for dx in [4.0, 12.0, 24.0] {
            let out = run(&mut app, vec![Event::PointerMoved(empty + egui::vec2(dx, 0.0))]);
            dragged |= starts_drag(&out);
        }
        run(&mut app, vec![press(empty + egui::vec2(24.0, 0.0), false)]);
        assert!(dragged, "dragging the bar's empty space should move the window");
        assert!(!app.st.palette.open);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn changing_folders_waits_for_the_drive_warning_to_be_acknowledged() {
        let root = std::env::temp_dir().join(format!("magnetite-leave-warning-{}", std::process::id()));
        let ctx = egui::Context::default();
        let mut app = MagnetiteApp::new(&ctx, root.clone(), true, crate::folder::Chosen::Saved);
        crate::storage::warn("Check the file".into());
        assert!(app.leave(&ctx).is_err());
        assert_eq!(app.save_warnings, ["Check the file"]);
        assert!(app.leave(&ctx).is_err());
        app.save_warnings.clear();
        app.leave(&ctx).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_folder_changes_only_once_a_font_file_being_chosen_is_in() {
        let root = std::env::temp_dir().join(format!("magnetite-leave-font-{}", std::process::id()));
        let ctx = egui::Context::default();
        let mut app = MagnetiteApp::new(&ctx, root.clone(), true, crate::folder::Chosen::Saved);
        let (pick, finish) = crate::fonts::Pick::waiting(crate::fonts::Purpose::Check);
        app.st.font_pick = Some(pick);
        let refused = app.leave(&ctx).unwrap_err();
        assert!(refused.contains("font file"), "{refused}");
        // Chosen (here: the chooser was closed): the folder can change.
        finish.send(Ok(None)).unwrap();
        app.leave(&ctx).unwrap();
        assert!(app.st.font_pick.is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tasks_sidebar_keeps_its_width_until_the_divider_is_dragged() {
        let root = std::env::temp_dir().join(format!("magnetite-sidebar-width-{}", std::process::id()));
        let ctx = egui::Context::default();
        let mut app = MagnetiteApp::new(&ctx, root.clone(), true, crate::folder::Chosen::Saved);
        let mut frame = eframe::Frame::_new_kittest();
        let folder = app.st.store.add_folder("Classes");
        for i in 0..30 {
            app.st.store.add_list(&format!("Class {i} with a long name"), Some(folder));
        }
        app.st.section = Section::Notes;
        let preferred = 231.0;
        app.st.settings.sidebar_width = preferred;

        let mut run = |app: &mut MagnetiteApp, events| {
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1100.0, 640.0))),
                events,
                ..Default::default()
            };
            ctx.run_ui(raw, |ui| app.ui(ui, &mut frame))
        };
        let pointer = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        run(&mut app, vec![]);
        let output = run(&mut app, vec![]);
        let tasks = label_center(&output, "Tasks");
        run(&mut app, vec![Event::PointerMoved(tasks), pointer(tasks, true)]);
        run(&mut app, vec![pointer(tasks, false)]);
        assert_eq!(app.st.section, Section::Tasks);

        let sidebar = || egui::containers::panel::PanelState::load(&ctx, Id::new("sidebar")).unwrap().outer_rect;
        for _ in 0..60 {
            run(&mut app, vec![]);
            assert!((sidebar().width() - preferred).abs() < 0.1, "sidebar grew to {}", sidebar().width());
            assert_eq!(app.st.settings.sidebar_width, preferred);
        }

        let divider = sidebar().right_center();
        let wider = divider + egui::vec2(46.0, 0.0);
        run(&mut app, vec![Event::PointerMoved(divider), pointer(divider, true)]);
        run(&mut app, vec![Event::PointerMoved(wider)]);
        run(&mut app, vec![pointer(wider, false)]);
        for _ in 0..5 { run(&mut app, vec![]); }
        assert!((sidebar().width() - preferred - 46.0).abs() < 1.0);
        assert_eq!(app.st.settings.sidebar_width, sidebar().width().round());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// One frame of a 1100 x 700 window.
    fn step(ctx: &egui::Context, app: &mut MagnetiteApp, frame: &mut eframe::Frame, events: Vec<Event>) -> FullOutput {
        let raw = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1100.0, 700.0))), events, ..Default::default() };
        ctx.run_ui(raw, |ui| app.ui(ui, frame))
    }

    /// Drag from `from` to `to` as a hand does: press, move there in steps
    /// (past the drag threshold), let go. Returns the next frame.
    fn drag(ctx: &egui::Context, app: &mut MagnetiteApp, frame: &mut eframe::Frame, from: Pos2, to: Pos2) -> FullOutput {
        let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        step(ctx, app, frame, vec![Event::PointerMoved(from), button(from, true)]);
        for i in 1..=6 {
            step(ctx, app, frame, vec![Event::PointerMoved(from + (to - from) * (i as f32 / 6.0))]);
        }
        step(ctx, app, frame, vec![button(to, false)]);
        step(ctx, app, frame, vec![]);
        step(ctx, app, frame, vec![])
    }

    #[test]
    fn folders_inside_a_list_show_in_the_sidebar_unless_hidden_and_reorder() {
        let root = std::env::temp_dir().join(format!("magnetite-sidebar-list-folders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ctx = egui::Context::default();
        let mut app = MagnetiteApp::new(&ctx, root.clone(), true, crate::folder::Chosen::Saved);
        let mut frame = eframe::Frame::_new_kittest();
        let calc = app.st.store.add_list("Calculus", None);
        let other = app.st.store.add_list("Zoology", None);
        let quizzes = app.st.store.add_task_folder(calc, "Quizzes").unwrap();
        let missing = app.st.store.add_task_folder(calc, "Missing work").unwrap();
        let order = |app: &MagnetiteApp| app.st.store.list(calc).unwrap().folders.iter().map(|f| f.id).collect::<Vec<_>>();
        let lists = |app: &MagnetiteApp| app.st.store.lists_in(None).iter().map(|l| l.id).collect::<Vec<_>>();
        step(&ctx, &mut app, &mut frame, vec![]);
        let out = step(&ctx, &mut app, &mut frame, vec![]);
        let quiz_at = label_center(&out, "Quizzes");
        assert!(label_center(&out, "Calculus").y < quiz_at.y && quiz_at.y < label_center(&out, "Zoology").y);

        // Dragged above the other folder.
        let out = drag(&ctx, &mut app, &mut frame, label_center(&out, "Missing work"), quiz_at - egui::vec2(0.0, 8.0));
        assert_eq!(order(&app), [missing, quizzes]);
        // Another list dropped on a list's folders goes after that list.
        let inbox = app.st.store.inbox_id();
        let out = drag(&ctx, &mut app, &mut frame, label_center(&out, "Inbox"), label_center(&out, "Quizzes"));
        assert_eq!(lists(&app), [calc, inbox, other]);

        // A click shows the folder; the arrow folds them away.
        let click = |app: &mut MagnetiteApp, frame: &mut eframe::Frame, at: Pos2| {
            let button = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            step(&ctx, app, frame, vec![Event::PointerMoved(at), button(true)]);
            step(&ctx, app, frame, vec![button(false)]);
            step(&ctx, app, frame, vec![])
        };
        let out = click(&mut app, &mut frame, label_center(&out, "Quizzes"));
        assert_eq!(app.st.selection, Selection::TaskFolder { list: calc, folder: quizzes });
        let arrow = Pos2::new(8.0 + widgets::NAV_ICON_X + 7.0, label_center(&out, "Calculus").y);
        click(&mut app, &mut frame, arrow);
        assert!(app.st.store.list(calc).unwrap().folders_collapsed);
        assert_eq!(app.st.selection, Selection::TaskFolder { list: calc, folder: quizzes });

        // Hidden: no folder rows, and nothing to fold. The list keeps them.
        let counts = SidebarCounts::collect(&app.st, TaskNav::ALL);
        let shown = |app: &mut AppState| {
            let ctx = egui::Context::default();
            ctx.set_fonts(theme::builtin_fonts());
            theme::apply(&ctx, &app.settings);
            let out = ctx.run_ui(RawInput::default(), |ui| MagnetiteApp::list_row(ui, app, calc, 0.0, &counts));
            out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(t) if t.galley.text() == "Quizzes"))
        };
        app.st.store.list_mut(calc).unwrap().folders_collapsed = false;
        assert!(shown(&mut app.st));
        app.st.settings.sidebar_list_folders = false;
        assert!(!shown(&mut app.st));
        // A list's own choice goes first, and "Hide folders" changes that one.
        app.st.store.list_mut(calc).unwrap().own.sidebar_folders = Some(true);
        assert!(shown(&mut app.st));
        app.st.settings.sidebar_list_folders = true;
        app.st.hide_sidebar_folders(calc);
        assert!(!shown(&mut app.st) && app.st.settings.sidebar_list_folders);
        app.st.store.list_mut(calc).unwrap().own.sidebar_folders = None;
        assert!(shown(&mut app.st));
        app.st.hide_sidebar_folders(calc);
        assert!(!shown(&mut app.st) && !app.st.settings.sidebar_list_folders);
        assert_eq!(order(&app), [missing, quizzes]);
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn sidebar_lists_folders_and_calendars_are_reordered_by_dragging() {
        let root = std::env::temp_dir().join(format!("magnetite-sidebar-drag-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ctx = egui::Context::default();
        let mut app = MagnetiteApp::new(&ctx, root.clone(), true, crate::folder::Chosen::Saved);
        let mut frame = eframe::Frame::_new_kittest();
        let store = &mut app.st.store;
        let inbox = store.inbox_id();
        let alpha = store.add_list("Alpha", None);
        let beta = store.add_list("Beta", None);
        let school = store.add_folder("School");
        let work = store.add_folder("Work");
        let top = |app: &MagnetiteApp| app.st.store.lists_in(None).iter().map(|l| l.id).collect::<Vec<_>>();
        step(&ctx, &mut app, &mut frame, vec![]);
        let out = step(&ctx, &mut app, &mut frame, vec![]);
        assert_eq!(top(&app), vec![inbox, alpha, beta]);

        // A list dropped on the top half of another goes above it.
        let to = label_center(&out, "Inbox") - egui::vec2(0.0, 8.0);
        let out = drag(&ctx, &mut app, &mut frame, label_center(&out, "Beta"), to);
        assert_eq!(top(&app), vec![beta, inbox, alpha]);
        // On a folder's row: into the folder.
        let out = drag(&ctx, &mut app, &mut frame, label_center(&out, "Alpha"), label_center(&out, "School"));
        assert_eq!(top(&app), vec![beta, inbox]);
        assert_eq!(app.st.store.list(alpha).unwrap().folder, Some(school));
        // A folder dropped on the top half of another goes above it.
        let to = label_center(&out, "School") - egui::vec2(0.0, 8.0);
        let out = drag(&ctx, &mut app, &mut frame, label_center(&out, "Work"), to);
        assert_eq!(app.st.store.folders_sorted().iter().map(|f| f.id).collect::<Vec<_>>(), vec![work, school]);
        // Dropped back where it was: nothing changes.
        app.st.store.dirty = false;
        let beta_at = label_center(&out, "Beta");
        let out = drag(&ctx, &mut app, &mut frame, beta_at, beta_at + egui::vec2(0.0, 10.0));
        assert!(!app.st.store.dirty);
        // Rows still select on a click.
        let at = label_center(&out, "Inbox");
        let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        step(&ctx, &mut app, &mut frame, vec![Event::PointerMoved(at), button(at, true)]);
        step(&ctx, &mut app, &mut frame, vec![button(at, false)]);
        assert_eq!(app.st.selection, Selection::List(inbox));

        // Calendars, among your own.
        app.st.section = Section::Calendar;
        step(&ctx, &mut app, &mut frame, vec![]);
        let out = step(&ctx, &mut app, &mut frame, vec![]);
        let names = |app: &MagnetiteApp| app.st.events.calendars_sorted().iter().map(|c| c.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&app), ["Classes", "Personal"]);
        let to = label_center(&out, "Classes") - egui::vec2(0.0, 8.0);
        drag(&ctx, &mut app, &mut frame, label_center(&out, "Personal"), to);
        assert_eq!(names(&app), ["Personal", "Classes"]);
        assert!(app.st.events.dirty);
        // Nothing is left being dragged.
        assert!(!egui::DragAndDrop::has_any_payload(&ctx));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn task_and_notes_navigation_survives_minimum_window_and_resize() {
        let root = std::env::temp_dir().join(format!("magnetite-shell-layout-{}", std::process::id()));
        let ctx = egui::Context::default();
        let mut app = MagnetiteApp::new(&ctx, root.clone(), true, crate::folder::Chosen::Saved);
        let mut frame = eframe::Frame::_new_kittest();
        let inbox = app.st.store.inbox_id();
        let task = app.st.store.add_task(inbox, "Study project");
        app.st.selection = Selection::List(inbox);
        let initial_sidebar = 330.0;
        app.st.settings.sidebar_width = initial_sidebar;

        let mut run = |app: &mut MagnetiteApp, width: f32, events| {
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(width, 380.0))),
                events,
                ..Default::default()
            };
            ctx.run_ui(raw, |ui| app.ui(ui, &mut frame))
        };
        // Click a visible label, or (with an empty label) the detail panel's painted close button.
        let close_ctx = ctx.clone();
        let mut click = |app: &mut MagnetiteApp, width: f32, label: &str| {
            run(app, width, vec![]);
            let output = run(app, width, vec![]);
            let pos = if label.is_empty() {
                close_ctx.read_response(Id::new(views::detail::CLOSE_ID)).expect("No close button").rect.center()
            } else {
                label_center(&output, label)
            };
            for pressed in [true, false] {
                run(app, width, vec![Event::PointerMoved(pos), Event::PointerButton {
                    pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
                }]);
            }
        };
        // On a narrow window a task takes over the center, so its title has real editing space.
        click(&mut app, 560.0, "Study project");
        assert!(app.st.selected_task.is_some());
        click(&mut app, 560.0, "");
        assert!(app.st.selected_task.is_none());
        // Even a long filter leaves its recovery action visible at minimum width.
        app.st.filter.text = "unmatched ".repeat(120);
        click(&mut app, 560.0, "Clear filter");
        assert!(app.st.filter.is_empty());
        app.st.store.set_status(task, model::Status::Done);
        // Hidden in Settings: the link brings them back, with their group open.
        app.st.settings.show_completed = false;
        click(&mut app, 560.0, "Show 1 completed");
        assert!(app.st.settings.show_completed && app.st.settings.completed_open);
        app.st.store.set_status(task, model::Status::Todo);
        click(&mut app, 560.0, "Notes");
        assert_eq!(app.st.section, Section::Notes);
        click(&mut app, 560.0, "New note");
        assert!(app.st.open_note.is_some());
        click(&mut app, 560.0, "Tasks");
        assert_eq!(app.st.section, Section::Tasks);
        click(&mut app, 560.0, "Study project");

        let title = Id::new("tempo.detail.title");
        let quick_add = Id::new("tempo.quick_add");
        run(&mut app, 560.0, vec![]);
        run(&mut app, 560.0, vec![]);
        assert!(ctx.read_response(title).unwrap().interact_rect.width() > 300.0);
        assert!(ctx.read_response(quick_add).is_none());
        assert_eq!(app.st.settings.sidebar_width, initial_sidebar);

        // Expanding the window restores side-by-side editing while preserving the selected task.
        run(&mut app, 1280.0, vec![]);
        run(&mut app, 1280.0, vec![]);
        let detail = ctx.read_response(title).unwrap().interact_rect;
        let quick = ctx.read_response(quick_add).unwrap().interact_rect;
        assert!(quick.width() > 100.0 && detail.width() > 100.0 && quick.right() < detail.left());
        assert_eq!(app.st.settings.sidebar_width, initial_sidebar);
        let sidebar = egui::containers::panel::PanelState::load(&ctx, Id::new("sidebar")).unwrap();
        assert_eq!(sidebar.size().x, initial_sidebar);

        // Cmd/Ctrl+N must bring the entry field back even if the small-screen editor was open.
        app.st.focus_quick_add = true;
        run(&mut app, 560.0, vec![]);
        run(&mut app, 560.0, vec![]);
        assert!(app.st.selected_task.is_none());
        assert!(ctx.memory(|m| m.has_focus(quick_add)));
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod entry_tests {
    use super::*;
    use crate::model::{Priority, RecurUnit};
    use chrono::NaiveTime;
    use eframe::egui::{Event, Id, Pos2, RawInput, Rect};
    use eframe::App;

    mod split;
    mod toasts;
    mod trash;

    /// The whole window, driven only by keyboard events the way a person types.
    struct Window {
        ctx: egui::Context,
        app: MagnetiteApp,
        frame: eframe::Frame,
        time: f64,
        size: egui::Vec2,
        last: Option<egui::FullOutput>,
    }

    impl Window {
        fn open(root: &std::path::Path) -> Self {
            let ctx = egui::Context::default();
            let app = MagnetiteApp::new(&ctx, root.to_path_buf(), true, crate::folder::Chosen::Saved);
            Self { ctx, app, frame: eframe::Frame::_new_kittest(), time: 0.0, size: egui::vec2(1180.0, 790.0), last: None }
        }

        /// As [`Self::frame`], through what the window does to clicks first,
        /// for as many frames as something waits, and then some.
        fn through_clicks(&mut self, events: Vec<Event>) {
            let (mut clicks, mut events) = (crate::clicks::Clicks::default(), Some(events));
            while events.is_some() || clicks.waiting() {
                let mut input = RawInput { time: Some(self.time), events: events.take().unwrap_or_default(), ..Default::default() };
                clicks.prepare(&self.ctx, &mut input, |pos, typed| self.app.hold_press(&self.ctx, pos, typed));
                self.frame(input.events);
            }
            for _ in 0..4 {
                self.frame(vec![]);
            }
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 0.05;
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
                time: Some(self.time),
                focused: true,
                events,
                ..Default::default()
            };
            let (app, frame) = (&mut self.app, &mut self.frame);
            self.last = Some(self.ctx.run_ui(raw, |ui| app.ui(ui, frame)));
        }

        /// Whether the last frame asked for the next one right away.
        fn repaints(&self) -> bool {
            self.last.as_ref().unwrap().viewport_output[&egui::ViewportId::ROOT].repaint_delay.is_zero()
        }

        /// A frame in which the window is asked to close (its close button,
        /// Quit), with `events`.
        fn close_with(&mut self, events: Vec<Event>) {
            self.time += 0.05;
            let mut viewports = egui::ViewportIdMap::default();
            viewports.insert(egui::ViewportId::ROOT, egui::ViewportInfo { events: vec![egui::ViewportEvent::Close], ..Default::default() });
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
                time: Some(self.time),
                focused: true,
                events,
                viewports,
                ..Default::default()
            };
            let (app, frame) = (&mut self.app, &mut self.frame);
            self.last = Some(self.ctx.run_ui(raw, |ui| app.ui(ui, frame)));
        }

        /// Whether the window gave `command` last frame.
        fn gave(&self, command: &egui::ViewportCommand) -> bool {
            self.last.as_ref().is_some_and(|out| out.viewport_output.values().any(|v| v.commands.contains(command)))
        }

        fn key(&mut self, key: Key, modifiers: Modifiers) {
            for pressed in [true, false] {
                self.frame(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }]);
            }
        }

        fn type_task(&mut self, text: &str) {
            self.frame(vec![Event::Text(text.into())]);
            self.key(Key::Enter, Modifiers::NONE);
        }

        fn rect(&self, id: Id) -> Rect {
            self.ctx.read_response(id).unwrap_or_else(|| panic!("widget {id:?} not found")).interact_rect
        }

        fn press(&mut self, pos: Pos2, pressed: bool) {
            let button = Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            self.frame(vec![Event::PointerMoved(pos), button]);
        }

        /// Press at `from`, move to `to` over several frames, release there.
        fn drag(&mut self, from: Pos2, to: Pos2) {
            self.frame(vec![Event::PointerMoved(from)]);
            self.press(from, true);
            for i in 1..=8 {
                self.frame(vec![Event::PointerMoved(from.lerp(to, i as f32 / 8.0))]);
            }
            self.press(to, false);
            self.frame(vec![]);
            self.frame(vec![]);
        }

        fn click_text(&mut self, text: &str) {
            let pos = super::layout_tests::label_center(self.last.as_ref().unwrap(), text);
            self.frame(vec![Event::PointerMoved(pos)]);
            self.press(pos, true);
            self.press(pos, false);
            self.frame(vec![]);
        }

        fn shows(&self, text: &str) -> bool {
            fn find(shape: &egui::epaint::Shape, text: &str) -> bool {
                match shape {
                    egui::epaint::Shape::Text(t) => t.galley.text() == text,
                    egui::epaint::Shape::Vec(shapes) => shapes.iter().any(|s| find(s, text)),
                    _ => false,
                }
            }
            self.last.as_ref().is_some_and(|out| out.shapes.iter().any(|c| find(&c.shape, text)))
        }

        /// How many times `text` is drawn as a piece of text.
        fn count(&self, text: &str) -> usize {
            fn find(shape: &egui::epaint::Shape, text: &str) -> usize {
                match shape {
                    egui::epaint::Shape::Text(t) => usize::from(t.galley.text() == text),
                    egui::epaint::Shape::Vec(shapes) => shapes.iter().map(|s| find(s, text)).sum(),
                    _ => 0,
                }
            }
            self.last.as_ref().map_or(0, |out| out.shapes.iter().map(|c| find(&c.shape, text)).sum())
        }

        /// Where `name` was drawn furthest right last frame: in the graph,
        /// which is drawn right of the sidebar's copy of the name.
        fn graph_label(&self, name: &str) -> Pos2 {
            fn find(shape: &egui::epaint::Shape, name: &str, found: &mut Vec<Pos2>) {
                match shape {
                    egui::epaint::Shape::Text(t) if t.galley.text() == name => {
                        found.push(t.galley.rect.translate(t.pos.to_vec2()).center())
                    }
                    egui::epaint::Shape::Vec(shapes) => shapes.iter().for_each(|s| find(s, name, found)),
                    _ => {}
                }
            }
            let mut found = Vec::new();
            if let Some(out) = self.last.as_ref() {
                out.shapes.iter().for_each(|c| find(&c.shape, name, &mut found));
            }
            *found.iter().max_by(|a, b| a.x.total_cmp(&b.x)).unwrap_or_else(|| panic!("{name} is not drawn"))
        }

        /// Quit the way the window does: save everything.
        fn quit(mut self) {
            self.app.on_exit(None);
        }

        /// Where a picture (any texture but the font's) was drawn last frame.
        /// Whether `id` is a picture the window paints for its content (not
        /// the font atlas or the app icon in the title bar).
        fn content_texture(&self, id: egui::TextureId) -> bool {
            id != egui::TextureId::default() && !crate::app_icon::is_icon_texture(&self.ctx, id)
        }

        fn picture(&self) -> Option<Rect> {
            fn find(w: &Window, shape: &egui::epaint::Shape) -> Option<Rect> {
                match shape {
                    egui::epaint::Shape::Mesh(m) if w.content_texture(m.texture_id) => Some(m.calc_bounds()),
                    egui::epaint::Shape::Rect(r) if r.brush.as_ref().is_some_and(|b| w.content_texture(b.fill_texture_id)) => Some(r.rect),
                    egui::epaint::Shape::Vec(shapes) => shapes.iter().find_map(|s| find(w, s)),
                    _ => None,
                }
            }
            self.last.as_ref()?.shapes.iter().find_map(|c| find(self, &c.shape))
        }

        fn note_text(&self) -> &str {
            &self.app.st.open_note.as_ref().expect("a note is open").text
        }

        /// Files dropped onto the window from the file manager, in one frame.
        fn drop_files(&mut self, paths: &[&std::path::Path]) {
            self.drop_files_with(vec![], paths);
        }

        /// Files dropped in the same frame as `events`.
        fn drop_files_with(&mut self, events: Vec<Event>, paths: &[&std::path::Path]) {
            self.time += 0.05;
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1180.0, 790.0))),
                time: Some(self.time),
                focused: true,
                events,
                dropped_files: paths.iter().map(|p| egui::DroppedFile { path: Some(p.to_path_buf()), ..Default::default() }).collect(),
                ..Default::default()
            };
            let (app, frame) = (&mut self.app, &mut self.frame);
            self.last = Some(self.ctx.run_ui(raw, |ui| app.ui(ui, frame)));
        }

        /// Frames until background work makes `done` true (copies, decoding).
        fn wait_for(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !done(self) {
                assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(5));
                self.frame(vec![]);
            }
        }

        /// Pictures painted last frame: textured shapes other than text.
        fn pictures_painted(&self) -> usize {
            fn count(w: &Window, shape: &egui::epaint::Shape) -> usize {
                match shape {
                    egui::epaint::Shape::Mesh(m) if w.content_texture(m.texture_id) => 1,
                    egui::epaint::Shape::Rect(r) if r.brush.as_ref().is_some_and(|b| w.content_texture(b.fill_texture_id)) => 1,
                    egui::epaint::Shape::Vec(shapes) => shapes.iter().map(|s| count(w, s)).sum(),
                    _ => 0,
                }
            }
            self.last.as_ref().map_or(0, |out| out.shapes.iter().map(|c| count(self, &c.shape)).sum())
        }
    }

    #[test]
    fn close_waits_for_every_drive_warning() {
        let root = std::env::temp_dir().join(format!("magnetite-drive-warnings-{}", std::process::id()));
        let mut window = Window::open(&root);
        for i in 0..6 { crate::storage::warn(format!("Save {i}")); }
        window.close_with(Vec::new());
        assert!(window.gave(&egui::ViewportCommand::CancelClose));
        assert_eq!(window.app.save_warnings.len(), 6);
        window.app.save_warnings.clear();
        window.close_with(Vec::new());
        assert!(!window.gave(&egui::ViewportCommand::CancelClose));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A toolbar click takes keyboard focus from the text in the frame it
    /// lands; the editor takes it back, so typing and undo carry on after a
    /// menu command or a button, in the formatted and the source editor.
    #[test]
    fn toolbar_commands_leave_the_caret_in_the_text() {
        for source in [false, true] {
            let root = std::env::temp_dir().join(format!("magnetite-toolbar-focus-{}-{source}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("Notes database/QA")).unwrap();
            std::fs::write(root.join("Notes database/QA/T.md"), "say hello there\n").unwrap();
            let mut w = Window::open(&root);
            // Keep the menu in view even when the last tools overflow.
            w.app.st.settings.note_toolbar.insert(0, "case".into());
            w.app.st.settings.editor_markdown = source;
            w.frame(vec![]);
            assert!(w.app.st.open_note("QA/T.md"));
            crate::notes::editor::start_writing(&mut w.app.st.editor, 12);
            w.frame(vec![]);
            w.frame(vec![]);
            // A menu command: the word around the caret in capitals.
            w.click_text("Aa");
            w.click_text("UPPERCASE");
            assert_eq!(w.note_text(), "say hello THERE\n", "source: {source}");
            w.key(Key::End, Modifiers::NONE);
            w.frame(vec![Event::Text("!".into())]);
            w.frame(vec![]);
            assert_eq!(w.note_text(), "say hello THERE!\n", "source: {source}");
            // Undo reaches the text (the source editor groups quick edits).
            w.key(Key::Z, Modifiers::COMMAND);
            assert!(!w.note_text().contains('!'), "source: {source}: {:?}", w.note_text());
            // A button: italic for what's typed next.
            w.key(Key::End, Modifiers::NONE);
            let line = w.note_text().trim_end().to_owned();
            w.frame(vec![Event::Text(" ".into())]);
            w.click_text("I");
            w.frame(vec![Event::Text("now".into())]);
            w.frame(vec![]);
            assert_eq!(w.note_text(), format!("{line} *now*\n"), "source: {source}");
            w.quit();
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    /// Vim's Ctrl+N goes down a line; while typing, the window has its own.
    #[test]
    fn vim_mode_has_its_control_keys_before_the_window() {
        use crate::shortcuts::MAC;
        let root = std::env::temp_dir().join(format!("magnetite-vim-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let notes = root.join("Notes database");
        std::fs::create_dir_all(&notes).unwrap();
        std::fs::write(notes.join("List.md"), "one\ntwo\nthree\n").unwrap();
        let ctrl = if MAC { Modifiers::CTRL } else { Modifiers::COMMAND | Modifiers::CTRL };
        for markdown in [false, true] {
            let mut w = Window::open(&root);
            w.frame(vec![]);
            w.app.st.settings.vim_mode = true;
            w.app.st.settings.editor_markdown = markdown;
            assert!(w.app.st.open_note("List.md"));
            w.app.st.section = Section::Notes;
            crate::notes::editor::focus_body(&mut w.app.st.editor);
            w.frame(vec![]);
            w.frame(vec![]);
            w.key(Key::N, ctrl);
            w.key(Key::P, ctrl);
            w.key(Key::N, ctrl);
            w.frame(vec![]);
            assert!(w.app.st.section == Section::Notes && !w.app.st.palette.open);
            assert_eq!(w.app.st.editor.selection(), 4..4, "Markdown: {markdown}");
            w.frame(vec![press(Key::I, Modifiers::NONE), Event::Text("i".into())]);
            w.key(Key::N, Modifiers::COMMAND);
            assert!(w.app.st.section == Section::Tasks, "Markdown: {markdown}");
            // Escape and the key after it may come in one frame.
            w.app.st.section = Section::Notes;
            crate::notes::editor::focus_body(&mut w.app.st.editor);
            w.frame(vec![]);
            w.frame(vec![]);
            assert_eq!(crate::notes::editor::vim::status(&w.app.st.editor).map(|vim| vim.mode), Some("INSERT"));
            w.key(Key::Equals, Modifiers::COMMAND);
            assert!(w.app.zoom_bar.is_some());
            w.frame(vec![press(Key::Escape, Modifiers::NONE), press(Key::N, ctrl)]);
            assert!(w.app.zoom_bar.is_none());
            w.frame(vec![]);
            w.frame(vec![]);
            assert!(w.app.st.section == Section::Notes, "Markdown: {markdown}");
            assert_eq!(w.app.st.editor.selection(), 8..8, "Markdown: {markdown}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The formatted editor on a real class note with a table, a wiki link
    /// and a picture kept in the notes folder, through the whole window:
    /// table cells clicked, typed in, tabbed through and undone, a sentence
    /// added, a checklist started, then saved, the app restarted and the
    /// Markdown read back exactly.
    #[test]
    fn a_class_note_is_edited_formatted_saved_and_reopened_intact() {
        let root = std::env::temp_dir().join(format!("magnetite-formatted-note-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let notes = root.join("Notes database");
        let rel = "Biology/Week 3.md";
        let original = "# Cell biology\n\nSee [[Week 2|last week]] first.\n\n| Organelle | Job |\n| --- | --- |\n| Nucleus | DNA |\n| Ribosome |  |\n\n![A cell](cell.png)\n";
        std::fs::create_dir_all(notes.join("Biology")).unwrap();
        std::fs::write(notes.join(rel), original).unwrap();
        std::fs::write(notes.join("Biology/Week 2.md"), "# Week 2\n").unwrap();
        image::RgbaImage::from_pixel(120, 80, image::Rgba([40, 120, 200, 255])).save(notes.join("Biology/cell.png")).unwrap();

        let mut w = Window::open(&root);
        w.frame(vec![]);
        assert!(!w.app.st.settings.editor_markdown, "formatted editing is the default");
        assert!(w.app.st.open_note(rel));
        crate::notes::editor::start_writing(&mut w.app.st.editor, 0);
        w.frame(vec![]);
        w.frame(vec![]);
        // It reads as a document: the link's label and the cells, no marks.
        assert!(w.shows("Cell biology") && w.shows("See last week first.") && w.shows("Organelle") && w.shows("Nucleus"));
        assert!(!w.shows("# Cell biology") && !w.shows("| Organelle | Job |"));
        // The picture loads off the UI thread and is drawn at its own size.
        for _ in 0..300 {
            w.frame(vec![]);
            if w.picture().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let picture = w.picture().expect("the picture from the notes folder is drawn");
        assert!((picture.width() - 120.0).abs() < 1.0 && (picture.height() - 80.0).abs() < 1.0, "{picture:?}");

        // Click a cell, add to it, Tab through the next row to its empty cell.
        w.click_text("DNA");
        w.key(Key::End, Modifiers::NONE);
        w.frame(vec![Event::Text(" and RNA".into())]);
        w.key(Key::Tab, Modifiers::NONE);
        w.key(Key::Tab, Modifiers::NONE);
        w.frame(vec![Event::Text("Makes proteins".into())]);
        w.frame(vec![]);
        assert!(w.note_text().contains("| Nucleus | DNA and RNA |\n| Ribosome | Makes proteins |\n"), "{}", w.note_text());
        // Undo takes back the last edit only; redo puts it back.
        w.key(Key::Z, Modifiers::COMMAND);
        assert!(w.note_text().contains("| Nucleus | DNA and RNA |\n| Ribosome |  |\n"), "{}", w.note_text());
        w.key(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT);
        assert!(w.note_text().contains("| Ribosome | Makes proteins |\n"), "{}", w.note_text());
        // Tab in the last cell adds a row.
        w.key(Key::Tab, Modifiers::NONE);
        w.frame(vec![Event::Text("Mitochondrion".into())]);
        w.key(Key::Tab, Modifiers::NONE);
        w.frame(vec![Event::Text("Energy (ATP)".into())]);
        w.frame(vec![]);

        // A sentence after the link, clicked into without following it.
        w.click_text("See last week first.");
        w.key(Key::End, Modifiers::NONE);
        w.frame(vec![Event::Text(" Review it before the quiz.".into())]);
        w.frame(vec![]);
        assert_eq!(w.app.st.open_note.as_ref().unwrap().rel, rel, "a plain click doesn't open the link");

        // Below the picture: a checklist, started the way it's written.
        let below = w.picture().expect("picture still drawn").center_bottom() + egui::vec2(0.0, 24.0);
        w.press(below, true);
        w.press(below, false);
        w.frame(vec![]);
        w.frame(vec![Event::Text("[ ] ".into())]);
        w.frame(vec![Event::Text("Read chapter 4".into())]);
        w.key(Key::Enter, Modifiers::NONE);
        w.frame(vec![Event::Text("Lab report".into())]);
        w.frame(vec![]);

        w.key(Key::S, Modifiers::COMMAND);
        let expected = "# Cell biology\n\nSee [[Week 2|last week]] first. Review it before the quiz.\n\n\
            | Organelle | Job |\n| --- | --- |\n| Nucleus | DNA and RNA |\n| Ribosome | Makes proteins |\n| Mitochondrion | Energy (ATP) |\n\n\
            ![A cell](cell.png)\n- [ ] Read chapter 4\n- [ ] Lab report";
        assert_eq!(std::fs::read_to_string(notes.join(rel)).unwrap(), expected);
        w.quit();

        // Restart: the same Markdown, shown formatted again, and the source
        // view in Settings shows it unchanged.
        let mut w = Window::open(&root);
        w.frame(vec![]);
        assert!(w.app.st.open_note(rel));
        w.frame(vec![]);
        w.frame(vec![]);
        assert_eq!(w.note_text(), expected);
        assert!(w.shows("See last week first. Review it before the quiz.") && w.shows("Energy (ATP)") && w.shows("Read chapter 4"));
        w.app.st.settings.editor_markdown = true;
        w.frame(vec![]);
        w.frame(vec![]);
        assert_eq!(w.note_text(), expected);
        w.quit();
        assert_eq!(std::fs::read_to_string(notes.join(rel)).unwrap(), expected);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The scenario images exist for, through the whole window: two photos
    /// with the same name dropped at the caret, each kept with the note,
    /// shown inline and undoable; then the note is renamed and the app
    /// restarted, and the pictures still show. In both writing modes.
    #[test]
    fn dropped_photos_with_one_name_survive_rename_and_restart() {
        // Formatted editing (the default) and the Markdown source editor.
        for source in [false, true] {
            use crate::notes::editor::placed_image_sizes;
            let root = std::env::temp_dir().join(format!("magnetite-images-scenario-{}-{source}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let notes = root.join("Notes database");
            let original = "# Week 1\n\nMitosis has four phases.\n";
            let rel = "CS 101/Week 1.md";
            std::fs::create_dir_all(notes.join("CS 101")).unwrap();
            std::fs::write(notes.join(rel), original).unwrap();
            // Two different photos called photo.png, outside the notes folder.
            let (downloads, desktop) = (root.join("Downloads/photo.png"), root.join("Desktop/photo.png"));
            for (path, size, shade) in [(&downloads, (40, 30), 200), (&desktop, (30, 40), 90)] {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                image::RgbaImage::from_pixel(size.0, size.1, image::Rgba([shade, 40, 40, 255])).save(path).unwrap();
            }

            let mut w = Window::open(&root);
            w.app.st.settings.editor_markdown = source;
            w.frame(vec![]);
            assert!(w.app.st.open_note(rel));
            crate::notes::editor::start_writing(&mut w.app.st.editor, original.chars().count());
            w.frame(vec![]);
            w.frame(vec![]);
            w.drop_files(&[&downloads, &desktop]);
            let both = format!("{original}![photo](<Week 1.assets/photo.png>)\n![photo](<Week 1.assets/photo 2.png>)\n");
            w.wait_for("both copies", |w| w.app.st.open_note.as_ref().is_some_and(|n| n.text == both));
            // Each photo was copied, not moved, and neither overwrote the other.
            let assets = notes.join("CS 101/Week 1.assets");
            assert_eq!(std::fs::read(assets.join("photo.png")).unwrap(), std::fs::read(&downloads).unwrap());
            assert_eq!(std::fs::read(assets.join("photo 2.png")).unwrap(), std::fs::read(&desktop).unwrap());
            assert!(downloads.exists() && desktop.exists());
            let sizes = [egui::vec2(40.0, 30.0), egui::vec2(30.0, 40.0)];
            w.wait_for("both pictures", |w| placed_image_sizes(&w.app.st.editor) == sizes && w.pictures_painted() == 2);

            // Each drop is one undo step.
            w.key(Key::Z, Modifiers::COMMAND);
            w.key(Key::Z, Modifiers::COMMAND);
            assert_eq!(w.app.st.open_note.as_ref().unwrap().text, original);
            w.key(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT);
            w.key(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT);
            assert_eq!(w.app.st.open_note.as_ref().unwrap().text, both);
            w.key(Key::S, Modifiers::COMMAND);
            assert_eq!(std::fs::read_to_string(notes.join(rel)).unwrap(), both);

            // Rename from the name field: the links and the folder follow.
            w.key(Key::Escape, Modifiers::NONE);
            w.frame(vec![]);
            w.key(Key::F2, Modifiers::NONE);
            w.frame(vec![]);
            w.frame(vec![Event::Text("Cell division".into())]);
            w.key(Key::Enter, Modifiers::NONE);
            w.frame(vec![]);
            let renamed = "CS 101/Cell division.md";
            let moved = "# Cell division\n\nMitosis has four phases.\n![photo](<Cell division.assets/photo.png>)\n![photo](<Cell division.assets/photo 2.png>)\n";
            let note = w.app.st.open_note.as_ref().unwrap();
            assert_eq!((note.rel.as_str(), note.text.as_str()), (renamed, moved));
            // The links were rewritten on disk by the move; the heading waits for a save.
            w.key(Key::S, Modifiers::COMMAND);
            assert_eq!(std::fs::read_to_string(notes.join(renamed)).unwrap(), moved);
            assert!(!assets.exists());
            assert!(notes.join("CS 101/Cell division.assets/photo 2.png").is_file());
            let listed: Vec<&str> = w.app.st.notes.entries.iter().map(|e| e.rel.as_str()).collect();
            assert_eq!(listed, ["CS 101", renamed], "the image folder stays out of the tree");
            w.wait_for("the pictures after the rename", |w| placed_image_sizes(&w.app.st.editor) == sizes);
            w.quit();

            // Restart: the note opens with its pictures.
            let mut w = Window::open(&root);
            w.app.st.settings.editor_markdown = source;
            w.frame(vec![]);
            assert!(w.app.st.open_note(renamed));
            crate::notes::editor::start_writing(&mut w.app.st.editor, 0);
            w.wait_for("the pictures after a restart", |w| placed_image_sizes(&w.app.st.editor) == sizes && w.pictures_painted() == 2);
            w.quit();
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    /// The scenario version history exists for, through the whole window:
    /// sample data written before the app starts, a note edited and renamed,
    /// a restart, an earlier version restored, and another restart, with
    /// every version still there. A task makes the same trip.
    #[test]
    fn earlier_versions_survive_rename_and_restarts_and_restore_without_loss() {
        let root = std::env::temp_dir().join(format!("magnetite-history-scenario-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let notes = root.join("Notes database");
        // Sample data: last week's lecture note, and a task with details.
        let original = "# Recursion\n\nA function that calls itself.\n\n## Base case\nStops the recursion.\n";
        let rel = "CS 101/Lectures/Recursion.md";
        std::fs::create_dir_all(notes.join("CS 101/Lectures")).unwrap();
        std::fs::write(notes.join(rel), original).unwrap();
        let last_week = std::time::SystemTime::now() - Duration::from_secs(7 * 24 * 3600);
        std::fs::File::options().write(true).open(notes.join(rel)).unwrap().set_modified(last_week).unwrap();
        let due = chrono::NaiveDate::from_ymd_opt(2026, 12, 4).unwrap();
        let task = {
            let w = Window::open(&root);
            let mut w = w;
            let st = &mut w.app.st;
            let id = st.store.add_task(st.store.inbox_id(), "Problem set 4");
            let t = st.store.task_mut(id).unwrap();
            t.notes = "Questions 1-6. Show all work and cite the lecture.".into();
            t.due = Some(due);
            w.quit();
            id
        };

        // Session 1: edit the note, rename it, and rework the task.
        let mut w = Window::open(&root);
        w.frame(vec![]);
        assert!(w.app.st.open_note(rel));
        crate::notes::editor::start_writing(&mut w.app.st.editor, original.chars().count());
        w.frame(vec![]);
        w.frame(vec![]);
        w.frame(vec![Event::Text("\n## Call stack\nEach call gets its own frame.\n".into())]);
        w.key(Key::S, Modifiers::COMMAND);
        let edited = format!("{original}\n## Call stack\nEach call gets its own frame.\n");
        assert_eq!(std::fs::read_to_string(notes.join(rel)).unwrap(), edited);
        // Rename from the note's name field: leave the text, F2, type, Enter.
        w.key(Key::Escape, Modifiers::NONE);
        w.frame(vec![]);
        w.key(Key::F2, Modifiers::NONE);
        w.frame(vec![]);
        w.frame(vec![Event::Text("Recursion and the call stack".into())]);
        w.key(Key::Enter, Modifiers::NONE);
        w.frame(vec![]);
        let renamed = "CS 101/Lectures/Recursion and the call stack.md";
        assert_eq!(w.app.st.open_note.as_ref().unwrap().rel, renamed);
        {
            let st = &mut w.app.st;
            let t = st.store.task_mut(task).unwrap();
            t.notes.clear();
            t.due = Some(due + chrono::Duration::days(5));
        }
        w.quit();
        let renamed_text = std::fs::read_to_string(notes.join(renamed)).unwrap();
        assert!(renamed_text.starts_with("# Recursion and the call stack\n"), "the heading follows the name");
        assert!(!notes.join("CS 101/Lectures/.history/Recursion").exists(), "history moved with the note");

        // Session 2: restart and restore last week's version from the history page.
        let mut w = Window::open(&root);
        w.frame(vec![]);
        assert!(w.app.st.open_note(renamed));
        w.frame(vec![]);
        w.key(Key::H, Modifiers::COMMAND | Modifiers::ALT | Modifiers::SHIFT);
        w.frame(vec![]);
        assert!(w.shows("Version history") && w.shows("Current version"));
        assert!(!w.shows("Restore this version"), "the current version has nothing to restore");
        w.key(Key::ArrowDown, Modifiers::NONE);
        w.frame(vec![]);
        assert!(w.shows("The oldest version kept") && w.shows("Restore this version"));
        w.click("Restore this version");
        assert!(!w.shows("Current version"), "back to the note after restoring");
        assert_eq!(w.app.st.open_note.as_ref().unwrap().text, original);
        assert_eq!(std::fs::read_to_string(notes.join(renamed)).unwrap(), original);

        // The task: open its details, show History, restore the version before the edits.
        w.key(Key::T, Modifiers::COMMAND | Modifiers::SHIFT);
        w.app.st.selection = Selection::Smart(model::Smart::All);
        w.app.st.select_task(task);
        // The restore's toast sits over the panel's buttons until it fades.
        w.app.st.toasts.clear();
        w.frame(vec![]);
        w.frame(vec![]);
        w.click("History");
        // The section scrolls into view (animated).
        for _ in 0..12 {
            w.frame(vec![]);
        }
        assert!(w.shows("Notes \u{b7} Due date"), "the version lists what it changes back");
        w.click("Restore");
        // Back to the task: the version just kept is not left under the pointer.
        assert!(!w.shows("Delete versions\u{2026}"));
        let t = w.app.st.store.task(task).unwrap();
        assert_eq!((t.notes.as_str(), t.due), ("Questions 1-6. Show all work and cite the lecture.", Some(due)));
        w.quit();

        // Session 3: everything is still on disk, including what each restore replaced.
        let w = Window::open(&root);
        let st = &w.app.st;
        assert_eq!(std::fs::read_to_string(notes.join(renamed)).unwrap(), original);
        let versions = st.notes.versions(renamed).unwrap();
        let texts: Vec<String> = versions.iter().map(|v| st.notes.version_text(renamed, v).unwrap()).collect();
        assert_eq!(texts, [original.to_string(), renamed_text, original.to_string()]);
        assert_eq!(versions[2].restored_from, Some(versions[0].at));
        let task = st.store.task(task).unwrap();
        assert_eq!((task.notes.as_str(), task.due), ("Questions 1-6. Show all work and cite the lecture.", Some(due)));
        let earlier = st.task_history.versions(task).unwrap();
        assert!(earlier.iter().any(|v| v.item.notes.is_empty() && v.item.due == Some(due + chrono::Duration::days(5))), "the replaced details are kept");
        assert!(earlier.iter().any(|v| v.item.notes.starts_with("Questions 1-6") && v.item.due == Some(due)));
        w.quit();
        std::fs::remove_dir_all(root).unwrap();
    }

    /// An event's trip through the window: autosaved without quitting, its
    /// earlier version previewed and restored after a restart, and everything
    /// still there after another.
    #[test]
    fn an_event_is_restored_from_its_history_after_restarts() {
        let root = std::env::temp_dir().join(format!("magnetite-event-history-window-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        let start = (model::today() + chrono::Duration::days(1)).and_hms_opt(9, 0, 0).unwrap();
        let calendar = w.app.st.events.writable_default();
        let mut event = crate::events::Event::new(calendar, "Chemistry lab", start, start + chrono::Duration::hours(2));
        event.notes = "Bring goggles and the signed safety form".into();
        event.location = "Room 12".into();
        let id = w.app.st.events.insert(event);
        w.quit();

        // Session 1: changed, autosaved, and then the app is killed.
        let mut w = Window::open(&root);
        w.app.st.settings.autosave_secs = 0.2;
        w.app.st.section = Section::Calendar;
        let e = w.app.st.events.event_mut(id).unwrap();
        e.notes.clear();
        e.shift(chrono::Duration::days(1));
        w.frame(vec![]);
        assert!(w.app.st.events.dirty);
        std::thread::sleep(Duration::from_millis(300));
        w.frame(vec![]);
        assert!(!w.app.st.events.dirty);
        drop(w);
        assert!(root.join("Calendar/calendar.json").is_file() && root.join("Calendar/event-history.jsonl").is_file());

        // Session 2: preview the earlier version and restore it.
        let mut w = Window::open(&root);
        assert_eq!(w.app.st.events.event(id).unwrap().notes, "");
        w.app.st.section = Section::Calendar;
        w.app.st.select_event(id, None);
        w.frame(vec![]);
        w.frame(vec![]);
        w.click("History");
        for _ in 0..12 {
            w.frame(vec![]);
        }
        assert!(w.shows("Time \u{b7} Notes"), "the version lists what it changes back");
        w.click("Preview");
        assert!(w.shows("Bring goggles and the signed safety form"));
        w.click("Restore");
        assert!(!w.shows("Delete versions\u{2026}"), "back to the event");
        let e = w.app.st.events.event(id).unwrap();
        assert_eq!((e.notes.as_str(), e.start, e.location.as_str()), ("Bring goggles and the signed safety form", start, "Room 12"));
        w.quit();

        // Session 3: the restore and what it replaced are on disk; then the versions go.
        let mut w = Window::open(&root);
        let e = w.app.st.events.event(id).unwrap().clone();
        assert_eq!((e.notes.as_str(), e.start), ("Bring goggles and the signed safety form", start));
        let earlier = w.app.st.event_history.versions(&e).unwrap();
        assert!(earlier.iter().any(|v| v.item.notes.is_empty() && v.item.start == start + chrono::Duration::days(1)), "the replaced state is kept");
        // Deleted, saved and brought back with Undo: still the same event.
        w.app.st.delete_event_with_undo(id);
        w.app.st.save_all();
        undo_last_delete(&mut w.app.st);
        w.quit();
        let mut w = Window::open(&root);
        assert_eq!(w.app.st.event_history.versions(&e).unwrap(), earlier);
        MagnetiteApp::run_confirm(&mut w.app.st, ConfirmAction::ClearEventHistory(id));
        assert!(w.app.st.event_history.versions(&e).unwrap().is_empty());
        assert_eq!(w.app.st.events.event(id), Some(&e), "the event itself stays");
        drop(w);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A crash right after a note moves doesn't cost it its pin, star, place
    /// or settings, however long the autosave interval is. The rest waits.
    #[test]
    fn what_goes_with_a_note_is_saved_when_it_moves() {
        let root = std::env::temp_dir().join(format!("magnetite-moved-marks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        w.app.st.settings.autosave_secs = 60.0;
        let own = crate::notes::marks::NoteOwn { font_size: Some(24.0), ..Default::default() };
        let marked = |rel: &str| {
            let marks = Storage::new(root.clone()).load_note_marks().0;
            (marks.is_pinned(rel), marks.is_starred(rel), marks.own(rel)) == (true, true, own)
        };
        let order = || Storage::new(root.clone()).load_note_order().0;
        for name in ["Alpha", "Beta"] {
            w.app.st.notes.create_note("", name, Default::default(), "text").unwrap();
        }
        w.app.st.notes.set_pinned("Alpha.md", true);
        w.app.st.notes.set_starred("Alpha.md", true);
        w.app.st.notes.set_own("Alpha.md", own);
        w.app.st.save_all();
        // Only marked: that can wait.
        w.app.st.notes.set_starred("Beta.md", true);
        w.frame(vec![]);
        assert!(w.app.st.notes.marks.dirty);

        // Renamed, though an earlier save waits to be tried again.
        let inbox = w.app.st.store.inbox_id();
        w.app.st.store.add_task(inbox, "Later");
        w.app.save_retry = Some(Instant::now() + SAVE_RETRY);
        crate::notes::ui::rename_item(&mut w.app.st, "Alpha.md", "Gamma").unwrap();
        w.frame(vec![]);
        assert!(marked("Gamma.md") && !w.app.st.notes.marks.dirty);
        assert!(w.app.st.store.dirty && w.app.save_retry.is_some(), "tasks keep their own time");
        // To the trash and, after a crash, back.
        let trashed = w.app.st.notes.trash("Gamma.md").unwrap();
        w.frame(vec![]);
        assert!(marked(&trashed));
        drop(w);
        let mut w = Window::open(&root);
        w.app.st.settings.autosave_secs = 60.0;
        let back = w.app.st.notes.restore(trashed.rsplit('/').next().unwrap()).unwrap();
        w.frame(vec![]);
        assert!(marked(&back));

        // Dropped at a place in another folder, with nothing kept for it before.
        w.app.st.notes.create_folder("", "Work", None).unwrap();
        w.app.st.notes.create_folder("Work", "Labs", None).unwrap();
        w.app.st.notes.create_note("Work", "One", Default::default(), "text").unwrap();
        w.frame(vec![]);
        let moved = w.app.st.notes.move_to("Beta.md", "Work").unwrap();
        w.app.st.notes.place(&moved, model::At::After("One.md"));
        w.frame(vec![]);
        assert!(order().has("Work") && order().rank("Work", "Beta.md") > order().rank("Work", "One.md"));
        // Placed again in the same folder: no file moved, so that waits.
        w.app.st.notes.place(&moved, model::At::Before("One.md"));
        w.frame(vec![]);
        assert!(w.app.st.notes.order.dirty);
        // A folder that would be a notebook where it goes stays a folder.
        assert_eq!(order().saved_kind("Labs"), None);
        w.app.st.notes.move_to("Work/Labs", "").unwrap();
        w.frame(vec![]);
        assert_eq!(order().saved_kind("Labs"), Some(crate::notes::order::FolderKind::Folder));

        // Named after its first line by the autosave itself.
        w.app.st.settings.autosave_secs = 0.2;
        let hash = crate::notes::store::hash_str("text");
        w.app.st.store.auto_note_names.insert(crate::notes::path_key(&back).into_owned(), model::AutoName::new("Gamma", Some(hash)));
        assert!(w.app.st.open_note(&back));
        let note = w.app.st.open_note.as_mut().unwrap();
        note.text = "Delta".into();
        note.last_edit = Instant::now().checked_sub(Duration::from_secs(1));
        w.frame(vec![]);
        assert_eq!(w.app.st.open_note.as_ref().unwrap().rel, "Delta.md");
        assert!(marked("Delta.md"), "in the frame that renamed it");

        // One that can't be saved is tried again later, not in every frame.
        w.app.st.settings.autosave_secs = 60.0;
        w.app.st.save_all();
        w.app.st.toasts.clear();
        let file = root.join("Settings/note-marks.json");
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir_all(file.join("in the way")).unwrap();
        crate::notes::ui::rename_item(&mut w.app.st, "Delta.md", "Eta").unwrap();
        for _ in 0..3 {
            w.frame(vec![]);
        }
        assert_eq!(w.app.st.toasts.iter().filter(|t| t.kind == ToastKind::Error).count(), 1);
        assert!(w.app.st.notes.marks.dirty && w.app.save_retry.is_some());
        std::fs::remove_dir_all(&file).unwrap();
        w.app.save_retry = Some(Instant::now());
        w.frame(vec![]);
        assert!(marked("Eta.md") && !w.app.st.notes.marks.dirty);
        drop(w);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// One interval for notes, tasks and the calendar; typing that never
    /// pauses is saved too, and settings don't wait for a long interval.
    #[test]
    fn the_autosave_interval_decides_when_changes_reach_their_files() {
        let root = std::env::temp_dir().join(format!("magnetite-autosave-interval-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        let rel = w.app.st.notes.create_note("", "Draft", Default::default(), "# Draft\n").unwrap();
        let read = |path: &str| std::fs::read_to_string(root.join(path)).unwrap_or_default();
        w.app.st.save_all();
        w.app.st.settings.autosave_secs = 60.0;
        w.app.st.settings_dirty = true;
        let since = Instant::now();
        while w.app.st.settings_dirty && since.elapsed() < Duration::from_secs(10) {
            w.frame(vec![]);
            std::thread::sleep(Duration::from_millis(50));
        }
        let saved: model::Settings = serde_json::from_str(&read("Settings/settings.json")).unwrap();
        assert_eq!(saved.autosave_secs, 60.0, "settings don't wait a minute");

        // Nothing is written before the interval, and all of it after.
        let inbox = w.app.st.store.inbox_id();
        w.app.st.store.add_task(inbox, "Interval task");
        let at = w.app.st.now;
        let calendar = w.app.st.events.writable_default();
        w.app.st.events.insert(crate::events::Event::new(calendar, "Interval event", at, at + chrono::Duration::hours(1)));
        assert!(w.app.st.open_note(&rel));
        let type_more = |w: &mut Window, text: &str| {
            let note = w.app.st.open_note.as_mut().unwrap();
            note.text.push_str(text);
            note.last_edit = Some(Instant::now());
            w.frame(vec![]);
        };
        type_more(&mut w, "First line\n");
        assert!(!read("Tasks/tasks.json").contains("Interval task") && !read("Calendar/calendar.json").contains("Interval event"));
        assert!(!read("Notes database/Draft.md").contains("First line"));
        w.app.st.settings.autosave_secs = 0.2;
        std::thread::sleep(Duration::from_millis(300));
        w.frame(vec![]);
        assert!(read("Tasks/tasks.json").contains("Interval task") && read("Calendar/calendar.json").contains("Interval event"));
        assert!(read("Notes database/Draft.md").contains("First line"));

        // The save comes after the title bar was drawn: another frame turns
        // "Saving…" into the check mark without waiting for the mouse.
        for _ in 0..20 {
            w.frame(vec![]);
        }
        assert!(!w.repaints(), "at rest");
        w.app.st.store.add_task(inbox, "Second task");
        w.frame(vec![]);
        assert!(w.shows("Saving\u{2026}") && !w.repaints());
        std::thread::sleep(Duration::from_millis(300));
        w.frame(vec![]);
        assert!(read("Tasks/tasks.json").contains("Second task"));
        assert!(w.repaints(), "the saved state is drawn");
        w.frame(vec![]);
        assert!(!w.shows("Saving\u{2026}"));

        // Still typing: no pause as long as the interval, yet it is saved.
        w.app.st.settings.autosave_secs = 10.0;
        type_more(&mut w, "Second line\n");
        assert!(!read("Notes database/Draft.md").contains("Second line"));
        w.app.typing_since[0] = w.app.typing_since[0].and_then(|at| at.checked_sub(LONGEST_TYPING));
        type_more(&mut w, "Third line\n");
        assert!(read("Notes database/Draft.md").contains("Third line"));
        drop(w);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// An existing plain text file with Markdown-looking lines and Windows
    /// line endings, edited through the whole window and read back from disk
    /// outside the app: every byte not typed is unchanged.
    #[test]
    fn an_existing_text_file_stays_literal_through_editing_renaming_and_restarts() {
        let root = std::env::temp_dir().join(format!("magnetite-plain-text-window-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let notes = root.join("Notes database");
        std::fs::create_dir_all(notes.join("CS 101")).unwrap();
        let original = "# Not a heading\r\n- [ ] milk **bold?**\r\n1) eggs _maybe_\r\n[[Not a link]] `code` > quote\r\n\tindented line\r\n";
        std::fs::write(notes.join("CS 101/Shopping.txt"), original).unwrap();

        let mut w = Window::open(&root);
        w.frame(vec![]);
        assert!(w.app.st.notes.entries.iter().any(|e| e.rel == "CS 101/Shopping.txt" && e.shown_ext() == Some("txt")));
        assert!(w.app.st.open_note("CS 101/Shopping.txt"));
        let line_end = original.find("**\r\n").unwrap() + 2;
        crate::notes::editor::start_writing(&mut w.app.st.editor, line_end);
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(w.shows(".txt"), "the extension shows beside the name");
        assert!(!w.shows("Text") && !w.shows("B"), "no paragraph style or bold in plain text");
        w.frame(vec![Event::Text(" and bread".into())]);
        w.key(Key::Enter, Modifiers::NONE);
        w.frame(vec![Event::Text("butter".into())]);
        // Markdown keys do nothing here; Cmd+K is search again.
        w.key(Key::B, Modifiers::COMMAND);
        w.key(Key::Num8, Modifiers::COMMAND | Modifiers::SHIFT);
        w.key(Key::K, Modifiers::COMMAND);
        assert!(w.app.st.palette.open, "Cmd+K opens search in a document without links");
        w.key(Key::Escape, Modifiers::NONE);
        w.frame(vec![]);
        w.key(Key::S, Modifiers::COMMAND);
        let edited = "# Not a heading\r\n- [ ] milk **bold?** and bread\r\nbutter\r\n1) eggs _maybe_\r\n[[Not a link]] `code` > quote\r\n\tindented line\r\n";
        assert_eq!(std::fs::read(notes.join("CS 101/Shopping.txt")).unwrap(), edited.as_bytes());

        // Rename from the name field: the extension and every byte stay.
        w.key(Key::Escape, Modifiers::NONE);
        w.frame(vec![]);
        w.key(Key::F2, Modifiers::NONE);
        w.frame(vec![]);
        w.frame(vec![Event::Text("Groceries".into())]);
        w.key(Key::Enter, Modifiers::NONE);
        w.frame(vec![]);
        assert_eq!(w.app.st.open_note.as_ref().unwrap().rel, "CS 101/Groceries.txt");
        w.quit();
        assert!(!notes.join("CS 101/Shopping.txt").exists());
        assert_eq!(std::fs::read(notes.join("CS 101/Groceries.txt")).unwrap(), edited.as_bytes());

        // After a restart it opens as plain text again, unchanged.
        let mut w = Window::open(&root);
        w.frame(vec![]);
        assert!(w.app.st.open_note("CS 101/Groceries.txt"));
        w.frame(vec![]);
        assert_eq!(w.app.st.open_note.as_ref().unwrap().text, edited);
        assert_eq!(w.app.st.editor.format(), crate::notes::format::Format::Text);
        w.quit();
        assert_eq!(std::fs::read(notes.join("CS 101/Groceries.txt")).unwrap(), edited.as_bytes());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A LaTeX report through the whole window: one side panel with its
    /// sections, LaTeX tools only, and a reading view set like a page.
    #[test]
    fn a_latex_report_edits_and_reads_through_the_whole_window() {
        let root = std::env::temp_dir().join(format!("magnetite-latex-window-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let notes = root.join("Notes database");
        std::fs::create_dir_all(notes.join("Physics")).unwrap();
        let source = "\\title{Pendulum}\n\\begin{document}\n\\maketitle\n\\section{Introduction}\nWe time \\textbf{swings}, see the \\href{https://e.test}{article}.\n\\section{Method}\n\\begin{quote}\nErrors were small.\n\\end{quote}\n\\end{document}\n";
        std::fs::write(notes.join("Physics/Lab report.tex"), source).unwrap();
        let mut w = Window::open(&root);
        w.frame(vec![]);
        assert!(w.app.st.open_note("Physics/Lab report.tex"));
        w.frame(vec![]);
        w.frame(vec![]);
        assert_eq!(w.count("Outline"), 1, "one side panel lists the sections");
        assert!(w.shows("Introduction") && w.shows("Method"));
        assert!(w.shows(".tex") && w.shows("x\u{b2}"), "the LaTeX toolbar, with its math tool");
        // The reading view: the page, its title from \maketitle, the link label.
        w.key(Key::P, Modifiers::COMMAND | Modifiers::SHIFT);
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(w.shows("Pendulum") && w.shows("Errors were small."));
        assert_eq!(w.count("Outline"), 1);
        assert_eq!(std::fs::read_to_string(notes.join("Physics/Lab report.tex")).unwrap(), source, "reading changes nothing");
        w.quit();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn moving_a_file_waits_for_a_choice() {
        use std::fs;
        let root = std::env::temp_dir().join(format!("magnetite-move-window-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let notes = root.join(crate::storage::NOTES_DIR);
        fs::create_dir_all(notes.join("Lab")).unwrap();
        fs::create_dir_all(notes.join("Photos")).unwrap();
        let text = "# Cells\r\n![cell](Photos/cell.png)\r\n";
        fs::write(notes.join("Cells.md"), text).unwrap();
        fs::write(notes.join("Photos/cell.png"), crate::notes::images::test_png(1)).unwrap();
        let mut w = Window::open(&root);
        w.frame(vec![]);
        w.app.st.section = Section::Notes;
        fs::write(notes.join("Other.md"), "Plain text").unwrap();
        w.app.st.notes.scan();
        for choice in ["Cancel", "Move anyway", "Copy images and move"] {
            w.frame(vec![]);
            w.frame(vec![]);
            let frame = w.last.as_ref().unwrap();
            let source = if choice == "Move anyway" { "Other" } else { "Cells" };
            w.drag(super::layout_tests::label_center(frame, source), super::layout_tests::label_center(frame, "Lab"));
            assert!(w.shows("Move file?") && w.shows("Move anyway"));
            assert_eq!(fs::read_to_string(notes.join("Cells.md")).unwrap(), text);
            assert!(!notes.join("Lab/Cells.assets").exists());
            w.click_text(choice);
            assert!(w.app.st.confirm.is_none());
            if choice == "Move anyway" {
                assert_eq!(fs::read_to_string(notes.join("Lab/Other.md")).unwrap(), "Plain text");
            }
        }
        assert_eq!(fs::read_to_string(notes.join("Lab/Cells.md")).unwrap(), text.replace("Photos/", "Cells.assets/"));
        assert_eq!(fs::read(notes.join("Photos/cell.png")).unwrap(), fs::read(notes.join("Lab/Cells.assets/cell.png")).unwrap());
        w.quit();
        let _ = fs::remove_dir_all(root);
    }

    /// The graph opens on the note being read and its neighbours. Clicking
    /// a name opens that note, Back returns to the same graph, and another
    /// connection can be followed from there; Forward and Esc work too.
    #[test]
    fn the_note_graph_opens_linked_notes_and_back_returns_to_it() {
        let root = std::env::temp_dir().join(format!("magnetite-graph-window-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let notes = root.join("Notes database/CS 101");
        std::fs::create_dir_all(&notes).unwrap();
        std::fs::write(notes.join("Recursion.md"), "# Recursion\n\nProof: [[Induction]]. Cost: [[Big-O]].\n").unwrap();
        std::fs::write(notes.join("Induction.md"), "# Induction\n").unwrap();
        std::fs::write(notes.join("Big-O.md"), "# Big-O\n\nSee [[Sorting]].\n").unwrap();
        std::fs::write(notes.join("Sorting.md"), "# Sorting\n\nMerge sort uses [[Recursion]].\n").unwrap();
        std::fs::write(notes.join("Syllabus.md"), "# Syllabus\n\nNothing linked yet.\n").unwrap();
        let (back, forward) = if crate::shortcuts::MAC {
            ((Key::OpenBracket, Modifiers::COMMAND), (Key::CloseBracket, Modifiers::COMMAND))
        } else {
            ((Key::ArrowLeft, Modifiers::ALT), (Key::ArrowRight, Modifiers::ALT))
        };

        let mut w = Window::open(&root);
        w.frame(vec![]);
        assert!(w.app.st.open_note("CS 101/Recursion.md"));
        w.frame(vec![]);
        w.key(Key::G, Modifiers::COMMAND | Modifiers::SHIFT);
        // Let the layout settle so names stay where they were drawn.
        for _ in 0..150 {
            w.frame(vec![]);
        }
        assert!(w.shows("4 notes, 4 links"), "the note, what it links to and what links to it");
        // The pointer leaves the window after each click, so the line under
        // the graph shows the counts rather than the note it rests on.
        let click = |w: &mut Window, at: Pos2| {
            w.frame(vec![Event::PointerMoved(at)]);
            w.press(at, true);
            w.press(at, false);
            w.frame(vec![Event::PointerGone]);
        };

        let big_o = w.graph_label("Big-O");
        let at = w.graph_label("Induction");
        // Notes rescans every few seconds; a quick click on a name in the
        // frame of a rescan still opens the note.
        w.app.st.notes.scan();
        let button = |pressed| Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        w.frame(vec![Event::PointerMoved(at), button(true), button(false)]);
        w.frame(vec![Event::PointerGone]);
        assert_eq!(w.app.st.open_note.as_ref().unwrap().rel, "CS 101/Induction.md");
        assert!(!w.shows("4 notes, 4 links"), "the note replaces the graph");

        w.key(back.0, back.1);
        w.frame(vec![]);
        assert!(w.shows("4 notes, 4 links"), "Back returns to the graph");
        assert!((w.graph_label("Big-O") - big_o).length() < 1.0, "nothing was moved around");
        click(&mut w, big_o);
        assert_eq!(w.app.st.open_note.as_ref().unwrap().rel, "CS 101/Big-O.md");

        w.key(back.0, back.1);
        w.frame(vec![]);
        assert!(w.shows("4 notes, 4 links"));
        w.key(forward.0, forward.1);
        w.frame(vec![]);
        assert_eq!(w.app.st.open_note.as_ref().unwrap().rel, "CS 101/Big-O.md", "Forward goes to the note again");

        // Finding a note that isn't around this one: Enter looks in all
        // notes and the field keeps the keys, so Esc clears it.
        w.key(back.0, back.1);
        w.frame(vec![]);
        w.click_text("Find a note");
        w.frame(vec![Event::Text("syll".into())]);
        w.frame(vec![]);
        assert!(w.shows("Not here"));
        w.key(Key::Enter, Modifiers::NONE);
        w.frame(vec![]);
        assert!(w.shows("5 notes, 4 links"), "the note without links is there too");
        assert!(w.shows("1 of 1"));
        w.key(Key::Escape, Modifiers::NONE);
        w.frame(vec![]);
        assert!(!w.shows("1 of 1") && w.shows("5 notes, 4 links"), "Esc clears the search; the graph stays");
        // Then opening the match.
        w.click_text("Find a note");
        w.frame(vec![Event::Text("syll".into())]);
        w.frame(vec![]);
        assert!(w.shows("1 of 1"));
        w.key(Key::Enter, Modifiers::COMMAND);
        w.frame(vec![]);
        assert_eq!(w.app.st.open_note.as_ref().unwrap().rel, "CS 101/Syllabus.md");

        // Esc leaves the graph for the note that is open.
        w.key(back.0, back.1);
        w.frame(vec![]);
        assert!(w.shows("5 notes, 4 links"), "Back keeps the view that was chosen");
        w.key(Key::Escape, Modifiers::NONE);
        w.frame(vec![]);
        assert!(!w.shows("5 notes, 4 links"));
        assert_eq!(w.app.st.open_note.as_ref().unwrap().rel, "CS 101/Syllabus.md");
        w.quit();
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Back, Forward and the graph shortcut wait for what was typed before
    /// them, in the same frame, to be in the note they leave; two presses in
    /// one frame both count; and a new note is named before its graph shows.
    #[test]
    fn typing_then_back_or_the_graph_in_one_frame_keeps_the_typing() {
        let root = std::env::temp_dir().join(format!("magnetite-graph-typing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let notes = root.join("Notes database/Bio");
        std::fs::create_dir_all(&notes).unwrap();
        std::fs::write(notes.join("A.md"), "# A\n\nSee [[B]].\n").unwrap();
        std::fs::write(notes.join("B.md"), "# B\n").unwrap();
        std::fs::write(notes.join("C.md"), "# C\n").unwrap();
        let back = if crate::shortcuts::MAC { press(Key::OpenBracket, Modifiers::COMMAND) } else { press(Key::ArrowLeft, Modifiers::ALT) };
        let graph = press(Key::G, Modifiers::COMMAND | Modifiers::SHIFT);
        let open = |w: &Window| w.app.st.open_note.as_ref().map(|n| n.rel.clone()).unwrap_or_default();
        let body = |name: &str| std::fs::read_to_string(notes.join(name)).unwrap();
        let write_in_b = |w: &mut Window| {
            assert!(w.app.st.open_note("Bio/B.md"));
            w.frame(vec![]);
            crate::notes::editor::jump_to(&mut w.app.st.editor, "# B\n".len());
            w.frame(vec![]);
            w.frame(vec![]);
        };

        let mut w = Window::open(&root);
        w.frame(vec![]);
        for rel in ["Bio/A.md", "Bio/B.md", "Bio/C.md"] {
            assert!(w.app.st.open_note(rel));
            w.frame(vec![]);
        }
        w.frame(vec![back.clone(), back.clone()]);
        w.frame(vec![]);
        assert_eq!(open(&w), "Bio/A.md", "both presses count");

        write_in_b(&mut w);
        w.frame(vec![Event::Text("x".into()), back.clone()]);
        w.frame(vec![]);
        assert_eq!(open(&w), "Bio/A.md");
        assert!(body("B.md").contains('x'), "typed before Back: {:?}", body("B.md"));

        // Typing queued behind many commands (written one a frame) as well:
        // more than Back waits for a queue that stopped going down.
        write_in_b(&mut w);
        let mut batch = Vec::new();
        for _ in 0..40 {
            batch.extend([Event::Text("a".into()), press(Key::Enter, Modifiers::NONE)]);
        }
        batch.extend([Event::Text("z".into()), back.clone()]);
        w.frame(batch);
        for _ in 0..60 {
            w.frame(vec![]);
        }
        assert_eq!(open(&w), "Bio/A.md");
        assert!(body("B.md").contains('z'), "typed behind 40 commands: {:?}", body("B.md"));

        write_in_b(&mut w);
        w.frame(vec![Event::Text("y".into()), graph.clone()]);
        w.frame(vec![]);
        assert!(w.shows("2 notes, 1 link"), "the graph around B");
        assert!(body("B.md").contains('y'), "typed before the graph: {:?}", body("B.md"));

        // A new note is named after its first line, as when it is saved.
        w.key(Key::N, Modifiers::COMMAND | Modifiers::SHIFT);
        w.frame(vec![Event::Text("Cells".into()), graph]);
        w.frame(vec![]);
        assert!(open(&w).ends_with("/Cells.md"), "{}", open(&w));
        assert!(w.shows("1 note, 0 links"));
        w.quit();
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Back passes over a note that can no longer be opened.
    #[test]
    fn back_skips_a_note_that_cannot_be_opened() {
        let root = std::env::temp_dir().join(format!("magnetite-back-skips-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let notes = root.join("Notes database/Bio");
        std::fs::create_dir_all(&notes).unwrap();
        for name in ["A", "B", "C"] {
            std::fs::write(notes.join(format!("{name}.md")), format!("# {name}\n")).unwrap();
        }
        let back = if crate::shortcuts::MAC { (Key::OpenBracket, Modifiers::COMMAND) } else { (Key::ArrowLeft, Modifiers::ALT) };
        let mut w = Window::open(&root);
        w.frame(vec![]);
        for rel in ["Bio/A.md", "Bio/B.md", "Bio/C.md"] {
            assert!(w.app.st.open_note(rel));
            w.frame(vec![]);
        }
        // Grown past what can be edited here, by another program.
        std::fs::write(notes.join("B.md"), "b".repeat(crate::notes::store::MAX_EDIT_BYTES as usize + 1)).unwrap();
        w.app.st.notes.scan();
        w.key(back.0, back.1);
        w.frame(vec![]);
        assert_eq!(w.app.st.open_note.as_ref().map(|n| n.rel.as_str()), Some("Bio/A.md"));

        // The note being left can't be saved: Back stays, and keeps the
        // place to go to once it can.
        assert!(w.app.st.open_note("Bio/C.md"));
        w.frame(vec![]);
        w.app.st.open_note.as_mut().unwrap().text.push_str("\nNot saved yet");
        std::fs::remove_file(notes.join("C.md")).unwrap();
        std::fs::create_dir(notes.join("C.md")).unwrap();
        w.key(back.0, back.1);
        w.frame(vec![]);
        assert_eq!(w.app.st.open_note.as_ref().map(|n| n.rel.as_str()), Some("Bio/C.md"), "stays");
        std::fs::remove_dir(notes.join("C.md")).unwrap();
        w.key(back.0, back.1);
        w.frame(vec![]);
        assert_eq!(w.app.st.open_note.as_ref().map(|n| n.rel.as_str()), Some("Bio/A.md"), "then goes");
        assert!(std::fs::read_to_string(notes.join("C.md")).unwrap().contains("Not saved yet"));
        w.quit();
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The menu on a note, finding with what was just typed, matches left
    /// out by Show, and a note shown nearby that goes away.
    #[test]
    fn the_graph_opens_finds_and_keeps_up_with_its_notes() {
        use crate::notes::graph::Kind;
        let root = std::env::temp_dir().join(format!("magnetite-graph-finding-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cs = root.join("Notes database/CS 101");
        let math = root.join("Notes database/Math");
        std::fs::create_dir_all(&cs).unwrap();
        std::fs::create_dir_all(&math).unwrap();
        std::fs::write(cs.join("Recursion.md"), "# Recursion\n\n[[Sort]], [[Sorting]] and [[Induction]].\n").unwrap();
        for name in ["Sort", "Sorting", "Induction"] {
            std::fs::write(cs.join(format!("{name}.md")), format!("# {name}\n")).unwrap();
        }
        std::fs::write(math.join("Proofs.md"), "# Proofs\n").unwrap();
        std::fs::write(math.join("data.csv"), "a,b\n").unwrap();
        let back = if crate::shortcuts::MAC { (Key::OpenBracket, Modifiers::COMMAND) } else { (Key::ArrowLeft, Modifiers::ALT) };
        let open = |w: &Window| w.app.st.open_note.as_ref().map(|n| n.rel.clone()).unwrap_or_default();
        let settle = |w: &mut Window| {
            for _ in 0..150 {
                w.frame(vec![]);
            }
        };
        let menu = |w: &mut Window, name: &str, item: &str| {
            let at = w.graph_label(name);
            let right = |pressed| Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed, modifiers: Modifiers::NONE };
            w.frame(vec![Event::PointerMoved(at), right(true)]);
            w.frame(vec![right(false)]);
            w.frame(vec![]);
            w.click_text(item);
        };

        let mut w = Window::open(&root);
        w.frame(vec![]);
        assert!(w.app.st.open_note("CS 101/Recursion.md"));
        w.frame(vec![]);
        w.key(Key::G, Modifiers::COMMAND | Modifiers::SHIFT);
        settle(&mut w);
        assert!(w.shows("4 notes, 3 links"));

        menu(&mut w, "Induction", "Open");
        assert_eq!(open(&w), "CS 101/Induction.md");
        assert_eq!(w.app.st.notes_ui.graph_visited(), Some("CS 101/Induction.md"), "marked to come back to");
        w.key(back.0, back.1);
        settle(&mut w);

        // Showing a note in the sidebar clears a filter that hides it.
        w.app.st.notes_ui.set_sidebar_filter("Induction");
        w.frame(vec![]);
        menu(&mut w, "Sort", "Show in sidebar");
        assert_eq!(w.app.st.notes_ui.sidebar_filter(), "");

        // ⌘/Ctrl+Enter opens the match for what was typed with it.
        w.click_text("Find a note");
        w.frame(vec![Event::Text("sor".into())]);
        w.frame(vec![]);
        assert!(w.shows("1 of 2"));
        w.frame(vec![Event::Text("ting".into()), press(Key::Enter, Modifiers::COMMAND)]);
        w.frame(vec![]);
        assert_eq!(open(&w), "CS 101/Sorting.md");

        // A match that Show leaves out isn't offered in all notes.
        w.key(back.0, back.1);
        w.frame(vec![]);
        let find = w.rect(Id::new("graph_find")).center();
        w.press(find, true);
        w.press(find, false);
        w.key(Key::Escape, Modifiers::NONE);
        let f = w.app.st.notes_ui.graph_filter_mut();
        f.kind = Kind::Notebook;
        f.documents = false;
        w.frame(vec![]);
        w.press(find, true);
        w.press(find, false);
        w.frame(vec![Event::Text("data".into())]);
        w.frame(vec![]);
        assert!(w.shows("Left out"));
        w.app.st.notes_ui.graph_filter_mut().documents = true;
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(w.shows("Not here"), "all notes would show it");

        // The note Nearby is about goes away: all notes are shown instead.
        let f = w.app.st.notes_ui.graph_filter_mut();
        f.kind = Kind::Nearby;
        f.focus = Some("CS 101/Sort.md".into());
        w.frame(vec![]);
        std::fs::remove_file(cs.join("Sort.md")).unwrap();
        w.app.st.notes.scan();
        w.frame(vec![]);
        w.frame(vec![]);
        assert_eq!(w.app.st.notes_ui.graph_filter_mut().kind, Kind::All);
        assert!(!w.shows("No notes yet"));
        w.quit();
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A note dragged in the graph is let go however the drag ends (after a
    /// rescan, or off the graph after Back with the button still down): the
    /// graph settles and stops asking for frames, as after any change.
    #[test]
    fn the_graph_settles_after_a_drag_that_ends_off_the_graph() {
        let root = std::env::temp_dir().join(format!("magnetite-graph-drag-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let notes = root.join("Notes database/CS 101");
        std::fs::create_dir_all(&notes).unwrap();
        std::fs::write(notes.join("Recursion.md"), "# Recursion\n\nProof: [[Induction]]. Cost: [[Big-O]].\n").unwrap();
        std::fs::write(notes.join("Induction.md"), "# Induction\n").unwrap();
        std::fs::write(notes.join("Big-O.md"), "# Big-O\n\nSee [[Recursion]].\n").unwrap();
        let (back, forward) = if crate::shortcuts::MAC {
            ((Key::OpenBracket, Modifiers::COMMAND), (Key::CloseBracket, Modifiers::COMMAND))
        } else {
            ((Key::ArrowLeft, Modifiers::ALT), (Key::ArrowRight, Modifiers::ALT))
        };

        let mut w = Window::open(&root);
        w.frame(vec![]);
        assert!(w.app.st.open_note("CS 101/Recursion.md"));
        w.frame(vec![]);
        w.key(Key::G, Modifiers::COMMAND | Modifiers::SHIFT);
        for _ in 0..150 {
            w.frame(vec![Event::PointerGone]);
        }
        assert!(!w.app.st.notes_ui.graph_moving(), "a settled graph is still");

        // The notes are rescanned during a drag (as when the window loses
        // the focus): the note stays in hand and is let go on release.
        let drag = |w: &mut Window, from: Pos2, rescan: bool| -> Pos2 {
            w.frame(vec![Event::PointerMoved(from)]);
            w.press(from, true);
            let mut to = from;
            for k in 0..6 {
                to += egui::vec2(-15.0, -10.0);
                w.frame(vec![Event::PointerMoved(to)]);
                if rescan && k == 2 {
                    w.app.st.notes.scan();
                }
            }
            assert!(w.app.st.notes_ui.graph_moving(), "the notes follow the drag");
            to
        };
        let from = w.graph_label("Induction");
        let to = drag(&mut w, from, true);
        w.press(to, false);
        for _ in 0..250 {
            w.frame(vec![Event::PointerGone]);
        }
        assert!(!w.app.st.notes_ui.graph_moving(), "let go after a rescan");

        // Back with the button still down, let go on the note, Forward.
        let from = w.graph_label("Big-O");
        let to = drag(&mut w, from, false);
        w.key(back.0, back.1);
        w.press(to, false);
        w.frame(vec![]);
        w.key(forward.0, forward.1);
        for _ in 0..250 {
            w.frame(vec![Event::PointerGone]);
        }
        assert!(w.shows("3 notes, 2 links"), "back on the graph");
        assert!(!w.app.st.notes_ui.graph_moving(), "the note was let go and the graph settled");
        w.quit();
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Typing `[[` in a note shows suggestions over the page. Clicking one
    /// inserts its link and typing carries on in the note. Picking "Create"
    /// makes the note without leaving this one. The linked note's side
    /// panel then lists this note.
    #[test]
    fn wiki_link_suggestions_through_the_whole_window() {
        let root = std::env::temp_dir().join(format!("magnetite-wiki-window-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let notes = root.join("Notes database");
        std::fs::create_dir_all(notes.join("Physics")).unwrap();
        std::fs::create_dir_all(notes.join("Math")).unwrap();
        let lecture = "# Lecture 1\n\nMomentum.\n";
        std::fs::write(notes.join("Physics/Lecture 1.md"), lecture).unwrap();
        std::fs::write(notes.join("Math/Vectors.md"), "# Vectors\n\n## Dot product\n").unwrap();

        let mut w = Window::open(&root);
        w.frame(vec![]);
        assert!(w.app.st.open_note("Physics/Lecture 1.md"));
        crate::notes::editor::start_writing(&mut w.app.st.editor, lecture.chars().count());
        w.frame(vec![]);
        w.frame(vec![]);
        w.frame(vec![Event::Text("See [[vec".into())]);
        w.frame(vec![]);
        assert!(w.shows("Vectors") && w.shows("Math"), "the suggestion names the note and its folder");
        assert!(w.shows("Enter to link  \u{b7}  Esc to close"));
        w.click_text("Vectors");
        w.frame(vec![]);
        assert!(w.app.st.open_note.as_ref().unwrap().text.ends_with("See [[Vectors]]"));
        assert!(!w.shows("Enter to link  \u{b7}  Esc to close"), "the list closes");
        assert!(w.app.st.editor.focused, "the note keeps the caret");

        // A missing note: the last row creates it, and this note stays open.
        w.frame(vec![Event::Text(" and [[Optics".into())]);
        w.frame(vec![]);
        assert!(w.shows("Create \u{201c}Optics\u{201d}"));
        w.key(Key::Enter, Modifiers::NONE);
        w.frame(vec![]);
        assert!(notes.join("Physics/Optics.md").exists());
        let note = w.app.st.open_note.as_ref().unwrap();
        assert_eq!(note.rel, "Physics/Lecture 1.md");
        assert!(note.text.ends_with("See [[Vectors]] and [[Optics]]"));
        w.key(Key::S, Modifiers::COMMAND);

        // Vectors lists the lecture that links to it.
        assert!(w.app.st.open_note("Math/Vectors.md"));
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(w.shows("Linked from 1") && w.shows("Lecture 1"));
        w.quit();
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The names in a folder, sorted.
    fn names_in(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    /// A document from another folder, through the whole window: dropped on
    /// it, edited and saved in place with nothing written beside it; an edit
    /// from another app waits for a choice; New note still goes to the Notes
    /// database; Back returns to the document.
    #[test]
    fn a_document_from_another_folder_is_edited_in_place_and_new_notes_stay_in_the_notes_database() {
        let base = std::env::temp_dir().join(format!("magnetite-outside-window-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (root, elsewhere) = (base.join("Magnetite"), base.join("Elsewhere"));
        std::fs::create_dir_all(&elsewhere).unwrap();
        let report = elsewhere.join("Report.md");
        std::fs::write(&report, "# Report\n\nFirst.\n").unwrap();
        std::fs::write(elsewhere.join("Other.txt"), "other").unwrap();

        let mut w = Window::open(&root);
        w.frame(vec![]);
        w.drop_files(&[&report]);
        w.frame(vec![]);
        let doc = w.app.st.outside.as_ref().expect("the dropped document is open");
        assert_eq!(doc.path, std::fs::canonicalize(&report).unwrap());
        assert!(w.app.st.open_note.is_none());
        assert_eq!(w.app.st.section, Section::Notes);
        assert!(w.shows("Report.md"));

        crate::notes::editor::start_writing(&mut w.app.st.editor, "# Report\n\nFirst.\n".chars().count());
        w.frame(vec![]);
        w.frame(vec![Event::Text("More.".into())]);
        w.key(Key::S, Modifiers::COMMAND);
        let text = w.app.st.outside.as_ref().unwrap().note.text.clone();
        assert!(text.contains("First.") && text.ends_with("More."), "{text:?}");
        assert_eq!(std::fs::read_to_string(&report).unwrap(), text);
        // Only the file changed: nothing beside it, and no copy among the notes.
        assert_eq!(names_in(&elsewhere), ["Other.txt", "Report.md"]);
        assert!(w.app.st.notes.entries.is_empty());

        // Another app saves its own version while there are unsaved edits.
        w.frame(vec![Event::Text(" Mine.".into())]);
        std::fs::write(&report, "Theirs.\n").unwrap();
        w.key(Key::S, Modifiers::COMMAND);
        assert_eq!(std::fs::read_to_string(&report).unwrap(), "Theirs.\n");
        assert!(!w.app.st.save_all(), "closing would keep the window open");
        w.frame(vec![]);
        assert!(w.shows("Changed in another app"));
        // New note waits for the choice too, and makes no empty note.
        w.key(Key::N, Modifiers::COMMAND | Modifiers::SHIFT);
        w.frame(vec![]);
        assert!(w.app.st.outside.is_some() && w.app.st.open_note.is_none());
        assert!(!root.join("Notes database/Untitled.md").exists());
        w.click_text("Keep both");
        assert_eq!(w.app.st.outside.as_ref().unwrap().note.text, "Theirs.\n");
        assert_eq!(std::fs::read_to_string(&report).unwrap(), "Theirs.\n");
        let mine = root.join("Notes database/Report (my version).md");
        assert_eq!(std::fs::read_to_string(mine).unwrap(), format!("{text} Mine."));
        assert_eq!(names_in(&elsewhere), ["Other.txt", "Report.md"]);
        assert!(w.app.st.save_all());

        // New note: in the notes folder, in place of the document.
        w.key(Key::N, Modifiers::COMMAND | Modifiers::SHIFT);
        w.frame(vec![Event::Text("Plan".into())]);
        w.key(Key::S, Modifiers::COMMAND);
        assert!(w.app.st.outside.is_none());
        assert_eq!(w.app.st.open_note.as_ref().unwrap().rel, "Plan.md");
        assert!(root.join("Notes database/Plan.md").is_file());
        assert_eq!(names_in(&elsewhere), ["Other.txt", "Report.md"]);

        // Back to the document, which the recent list also remembers.
        w.app.st.notes_ui.request_nav.push(true);
        w.frame(vec![]);
        w.frame(vec![]);
        assert_eq!(w.app.st.outside.as_ref().map(|d| d.name.as_str()), Some("Report.md"));
        assert!(w.app.st.open_note.is_none());
        let recent = std::fs::read_to_string(root.join("Settings/recent-files.json")).unwrap();
        assert!(recent.contains("Report.md"));
        w.quit();
        std::fs::remove_dir_all(base).unwrap();
    }

    /// Dropped documents: one in the notes folder opens as a note,
    /// Magnetite's own files are refused, and a file that isn't UTF-8 opens
    /// read-only (typing is taken back and nothing is written).
    #[test]
    fn dropped_documents_open_where_they_belong_and_locked_ones_stay_untouched() {
        let base = std::env::temp_dir().join(format!("magnetite-outside-drops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("Magnetite");
        std::fs::create_dir_all(root.join("Notes database/Class")).unwrap();
        std::fs::write(root.join("Notes database/Class/Intro.md"), "# Intro\n").unwrap();
        let old = base.join("Old/latin1.txt");
        std::fs::create_dir_all(old.parent().unwrap()).unwrap();
        std::fs::write(&old, b"caf\xe9\n").unwrap();

        let mut w = Window::open(&root);
        w.frame(vec![]);
        w.drop_files(&[&root.join("Notes database/Class/Intro.md")]);
        assert_eq!(w.app.st.open_note.as_ref().map(|n| n.rel.as_str()), Some("Class/Intro.md"));
        assert!(w.app.st.outside.is_none());

        std::fs::write(root.join("Exports/Tasks.md"), "- [ ] exported").unwrap();
        w.drop_files(&[&root.join("Exports/Tasks.md")]);
        assert!(w.app.st.toasts.iter().any(|t| t.text.contains("one of Magnetite\u{2019}s own files")));
        assert_eq!(w.app.st.open_note.as_ref().map(|n| n.rel.as_str()), Some("Class/Intro.md"));

        w.drop_files(&[&old]);
        w.frame(vec![]);
        assert!(w.app.st.open_note.is_none());
        assert!(w.shows("Read-only"));
        crate::notes::editor::start_writing(&mut w.app.st.editor, 0);
        w.frame(vec![]);
        w.frame(vec![Event::Text("x".into())]);
        w.frame(vec![]);
        assert_eq!(w.app.st.outside.as_ref().unwrap().note.text, "caf\u{fffd}\n");
        assert!(w.app.st.save_all());
        assert_eq!(std::fs::read(&old).unwrap(), b"caf\xe9\n");
        assert_eq!(names_in(old.parent().unwrap()), ["latin1.txt"]);
        w.quit();
        std::fs::remove_dir_all(base).unwrap();
    }

    /// What was typed just before a document is dropped on the window, or
    /// New note is pressed, is saved in the document it was typed in (a line
    /// break queues the rest of the typing for the next frame).
    #[test]
    fn typing_just_before_a_drop_or_new_note_stays_in_its_document() {
        let base = std::env::temp_dir().join(format!("magnetite-outside-typing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (root, elsewhere) = (base.join("Magnetite"), base.join("Elsewhere"));
        std::fs::create_dir_all(&elsewhere).unwrap();
        let (first, second) = (elsewhere.join("First.txt"), elsewhere.join("Second.txt"));
        std::fs::write(&first, "").unwrap();
        std::fs::write(&second, "two").unwrap();
        let mut w = Window::open(&root);
        w.frame(vec![]);
        w.drop_files(&[&first]);
        w.frame(vec![]);
        crate::notes::editor::start_writing(&mut w.app.st.editor, 0);
        w.frame(vec![]);
        w.drop_files_with(vec![Event::Text("a".into()), press(Key::Enter, Modifiers::NONE), Event::Text("b".into())], &[&second]);
        for _ in 0..4 {
            w.frame(vec![]);
        }
        assert_eq!(w.app.st.outside.as_ref().map(|d| d.name.as_str()), Some("Second.txt"));
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "a\nb");

        crate::notes::editor::start_writing(&mut w.app.st.editor, 3);
        w.frame(vec![]);
        let new_note = press(Key::N, Modifiers::COMMAND | Modifiers::SHIFT);
        w.frame(vec![Event::Text("c".into()), press(Key::Enter, Modifiers::NONE), Event::Text("d".into()), new_note]);
        for _ in 0..4 {
            w.frame(vec![]);
        }
        assert!(w.app.st.outside.is_none() && w.app.st.open_note.is_some());
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "twoc\nd");
        assert_eq!(names_in(&elsewhere), ["First.txt", "Second.txt"]);
        w.quit();
        std::fs::remove_dir_all(base).unwrap();
    }

    /// What was typed just before the window is closed, or Home is
    /// clicked, is in the document first: the close waits for it (a line
    /// break queues the rest of the typing for the next frame).
    #[test]
    fn typing_just_before_quitting_or_going_home_is_saved_first() {
        let base = std::env::temp_dir().join(format!("magnetite-outside-quit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (root, elsewhere) = (base.join("Magnetite"), base.join("Elsewhere"));
        std::fs::create_dir_all(&elsewhere).unwrap();
        let doc = elsewhere.join("Doc.txt");
        std::fs::write(&doc, "").unwrap();
        let mut w = Window::open(&root);
        w.frame(vec![]);
        w.drop_files(&[&doc]);
        w.frame(vec![]);
        crate::notes::editor::start_writing(&mut w.app.st.editor, 0);
        w.frame(vec![]);
        w.close_with(vec![Event::Text("a".into()), press(Key::Enter, Modifiers::NONE), Event::Text("b".into())]);
        assert!(w.gave(&egui::ViewportCommand::CancelClose));
        let mut asked_again = false;
        for _ in 0..10 {
            w.frame(vec![]);
            if w.gave(&egui::ViewportCommand::Close) {
                asked_again = true;
                break;
            }
        }
        assert!(asked_again, "the window asks to close once the typing is in");
        w.close_with(vec![]);
        assert!(!w.gave(&egui::ViewportCommand::CancelClose));
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), "a\nb");

        // Text still being composed with an input method isn't saved as if
        // typed: the close waits for it, then asks.
        let preedit = |text: &str| Event::Ime(egui::ImeEvent::Preedit { text: text.into(), active_range_chars: None });
        w.frame(vec![preedit("に")]);
        w.close_with(vec![]);
        assert!(w.gave(&egui::ViewportCommand::CancelClose));
        let mut shown = false;
        for _ in 0..40 {
            w.frame(vec![]);
            shown |= w.gave(&egui::ViewportCommand::Minimized(false));
        }
        assert!(shown, "the window is brought back to ask");
        assert!(w.app.st.confirm.take().is_some_and(|c| c.message.contains("discard all unsaved changes")));
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), "a\nb");
        // Kept open, the composition ends (its text taken out again here).
        w.frame(vec![preedit("")]);
        "a\nb".clone_into(&mut w.app.st.outside.as_mut().unwrap().note.text);
        w.frame(vec![]);

        // Home, clicked as the typing goes in.
        crate::notes::editor::start_writing(&mut w.app.st.editor, 3);
        w.frame(vec![]);
        w.frame(vec![]);
        let home = super::layout_tests::label_center(w.last.as_ref().unwrap(), "Home");
        w.frame(vec![Event::PointerMoved(home)]);
        let click = |pressed| Event::PointerButton { pos: home, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        w.frame(vec![Event::Text("c".into()), press(Key::Enter, Modifiers::NONE), Event::Text("d".into()), click(true), click(false)]);
        for _ in 0..4 {
            w.frame(vec![]);
        }
        assert!(w.app.st.outside.is_none());
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), "a\nbc\nd");

        // The same in a Markdown document's formatted editor.
        let md = elsewhere.join("Plan.md");
        std::fs::write(&md, "").unwrap();
        w.drop_files(&[&md]);
        w.frame(vec![]);
        crate::notes::editor::start_writing(&mut w.app.st.editor, 0);
        w.frame(vec![]);
        w.frame(vec![]);
        let home = super::layout_tests::label_center(w.last.as_ref().unwrap(), "Home");
        w.frame(vec![Event::PointerMoved(home)]);
        w.frame(vec![Event::Text("e".into()), press(Key::Enter, Modifiers::NONE), Event::Text("f".into()), click(true), click(false)]);
        for _ in 0..4 {
            w.frame(vec![]);
        }
        assert!(w.app.st.outside.is_none());
        assert_eq!(std::fs::read_to_string(&md).unwrap(), "e\nf");
        w.quit();
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_new_note_accepts_typing_without_a_title_or_mouse_click() {
        let root = std::env::temp_dir().join(format!("magnetite-new-note-keys-{}", std::process::id()));
        let mut w = Window::open(&root);
        w.frame(vec![]);
        w.key(Key::N, Modifiers::COMMAND | Modifiers::SHIFT);
        w.frame(vec![Event::Text("Cell division".into())]);
        w.key(Key::Enter, Modifiers::NONE);
        w.frame(vec![Event::Text("Mitosis".into())]);
        w.key(Key::S, Modifiers::COMMAND);
        let note = w.app.st.open_note.as_ref().unwrap();
        assert_eq!(note.text, "Cell division\nMitosis");
        assert_eq!(note.rel, "Cell division.md");
        w.frame(vec![]);
        w.frame(vec![Event::Text(" review".into())]);
        w.key(Key::S, Modifiers::COMMAND);
        assert_eq!(
            std::fs::read_to_string(root.join("Notes database/Cell division.md")).unwrap(),
            "Cell division\nMitosis review"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn print_takes_what_was_typed_in_its_note_before_another_page_opens() {
        let root = std::env::temp_dir().join(format!("magnetite-print-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        w.frame(vec![]);
        w.key(Key::N, Modifiers::COMMAND | Modifiers::SHIFT);
        w.frame(vec![Event::Text("Cell division".into())]);
        w.frame(vec![]);
        crate::notes::print::PRINTED.take();
        // Typing, Print and New note, all in one frame.
        let new_note = press(Key::N, Modifiers::COMMAND | Modifiers::SHIFT);
        w.frame(vec![Event::Text(" review".into()), press(Key::P, Modifiers::COMMAND), new_note]);
        for _ in 0..4 {
            w.frame(vec![]);
        }
        assert_eq!(crate::notes::print::PRINTED.take(), ["Cell division review"]);
        // Then the new note opened.
        let open = w.app.st.open_note.as_ref().unwrap();
        assert!(open.text.is_empty(), "{:?}", open.text);

        // Text still being composed with an input method isn't in the note:
        // printing waits for it, then gives up and says so.
        let composing = Event::Ime(egui::ImeEvent::Preedit { text: "に".into(), active_range_chars: None });
        w.frame(vec![composing, press(Key::P, Modifiers::COMMAND)]);
        for _ in 0..40 {
            w.frame(vec![]);
        }
        assert!(crate::notes::print::PRINTED.take().is_empty());
        assert!(w.app.st.notes_ui.request_print.is_none());
        assert!(w.app.st.toasts.iter().any(|t| t.text.contains("finish what you")));
        // The composition is dropped: the note stays as it was.
        w.frame(vec![Event::Ime(egui::ImeEvent::Preedit { text: String::new(), active_range_chars: None })]);
        w.frame(vec![]);

        // Lines selected when a composition began are only taken out for
        // good once it is finished: another note opens before that here.
        w.frame(vec![Event::Text("Second".into())]);
        w.key(Key::Enter, Modifiers::NONE);
        w.frame(vec![Event::Text("line".into())]);
        w.key(Key::S, Modifiers::COMMAND);
        let (second, text) = w.app.st.open_note.as_ref().map(|n| (n.rel.clone(), n.text.clone())).unwrap();
        assert_eq!(text, "Second\nline");
        w.key(Key::A, Modifiers::COMMAND);
        w.key(Key::A, Modifiers::COMMAND);
        w.frame(vec![Event::Ime(egui::ImeEvent::Preedit { text: "に".into(), active_range_chars: None })]);
        assert_eq!(w.app.st.open_note.as_ref().unwrap().text, "");
        let first = w.app.st.notes.notes().map(|e| e.rel.clone()).find(|rel| *rel != second).unwrap();
        w.app.st.notes_ui.request_note = Some(first.clone());
        for _ in 0..40 {
            w.frame(vec![]);
        }
        assert_eq!(w.app.st.open_note.as_ref().unwrap().rel, first);
        assert!(w.app.st.open_note(&second));
        w.frame(vec![]);
        assert_eq!(w.app.st.open_note.as_ref().unwrap().text, text);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn version_history_waits_for_a_print() {
        let root = std::env::temp_dir().join(format!("magnetite-print-history-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        w.frame(vec![]);
        for title in ["First", ""] {
            w.key(Key::N, Modifiers::COMMAND | Modifiers::SHIFT);
            w.frame(vec![Event::Text(title.into())]);
            w.frame(vec![]);
        }
        crate::notes::print::PRINTED.take();
        w.frame(vec![Event::Text("Second".into())]);
        w.frame(vec![]);
        let history = press(Key::H, Modifiers::COMMAND | Modifiers::ALT | Modifiers::SHIFT);
        w.frame(vec![Event::Text(" draft".into()), press(Key::P, Modifiers::COMMAND), history]);
        for _ in 0..4 {
            w.frame(vec![]);
        }
        assert_eq!(crate::notes::print::PRINTED.take(), ["Second draft"]);
        assert!(w.app.st.notes_ui.close_history(), "the versions opened after");
        w.frame(vec![]);

        // A print for a note that another one replaced first doesn't print
        // that other note.
        let second = w.app.st.open_note.as_ref().unwrap().rel.clone();
        let first = w.app.st.notes.notes().map(|e| e.rel.clone()).find(|rel| *rel != second).unwrap();
        crate::notes::print::request(&mut w.app.st);
        assert!(w.app.st.open_note(&first));
        w.frame(vec![]);
        assert!(crate::notes::print::PRINTED.take().is_empty());
        assert!(w.app.st.toasts.iter().any(|t| t.text.contains("Didn\u{2019}t print")));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn filter_button_focuses_the_field_and_escape_restores_the_list() {
        let root = std::env::temp_dir().join(format!("magnetite-view-filter-{}", std::process::id()));
        let mut w = Window::open(&root);
        let list = w.app.st.store.inbox_id();
        w.app.st.store.add_task(list, "Read chapter four");
        w.app.st.store.add_task(list, "Write outline");
        w.app.st.selection = Selection::List(list);
        let id = Id::new("tasks.filter");
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(w.ctx.read_response(id).is_none());
        let at = w.rect(id.with("toggle")).center();
        w.press(at, true);
        w.press(at, false);
        w.frame(vec![]);
        assert!(w.ctx.memory(|m| m.has_focus(id)));
        w.frame(vec![Event::Text("chapter".into())]);
        w.frame(vec![]);
        assert!(w.shows("Read chapter four") && !w.shows("Write outline"));
        w.key(Key::Escape, Modifiers::NONE);
        w.frame(vec![]);
        assert!(w.app.st.filter.is_empty() && w.shows("Write outline"));
        assert!(w.ctx.read_response(id).is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn switching_views_commits_inline_title_and_escape_cancels_calendar_entry() {
        let root = std::env::temp_dir().join(format!("magnetite-view-keys-{}", std::process::id()));
        let mut w = Window::open(&root);
        let inbox = w.app.st.store.inbox_id();
        let id = w.app.st.store.add_task(inbox, "Original title");
        w.app.st.selection = Selection::List(inbox);
        w.app.st.select_task(id);
        w.frame(vec![]);
        w.frame(vec![]);

        w.key(Key::Enter, Modifiers::NONE);
        w.frame(vec![]);
        let rename = Id::new("tempo.list.rename");
        assert!(w.ctx.memory(|m| m.has_focus(rename)));
        w.key(Key::A, Modifiers::COMMAND);
        w.frame(vec![Event::Text("Revised title".into())]);
        w.key(Key::Num4, Modifiers::COMMAND);
        assert_eq!(w.app.st.settings.view, ViewMode::Calendar);
        assert_eq!(w.app.st.store.task(id).unwrap().title, "Revised title");

        w.key(Key::Enter, Modifiers::NONE);
        w.frame(vec![Event::Text("Draft task".into())]);
        assert!(w.ctx.memory(|m| m.focused().is_some()));
        w.key(Key::Escape, Modifiers::NONE);
        assert_eq!(w.app.st.selected_task, Some(id));
        w.frame(vec![]);
        assert!(w.ctx.read_response(Id::new("cal_quick_add")).is_none());
        assert_eq!(w.app.st.store.tasks.len(), 1);
        w.key(Key::Num1, Modifiers::COMMAND);
        w.frame(vec![]);
        assert!(w.ctx.read_response(rename).is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn search_stays_centered_on_hover_and_still_when_saving() {
        let root = std::env::temp_dir().join(format!("magnetite-search-position-{}", std::process::id()));
        let mut w = Window::open(&root);
        w.app.st.settings.top_bar.save_status = true;
        w.app.st.settings.focus_timer = true;
        let field = |w: &Window| w.ctx.data_mut(|d| {
            let id = Id::new("top_bar_search");
            let rect = d.get_temp::<Rect>(id).unwrap();
            d.remove::<Rect>(id);
            rect
        });
        for width in [1180.0, 1100.0, 940.0, 560.0] {
            w.size.x = width;
            w.app.st.settings_dirty = false;
            w.frame(vec![]);
            w.frame(vec![]);
            let rect = field(&w);
            if width >= 1100.0 {
                assert!((rect.center().x - width * 0.5).abs() <= 1.0);
            }
            let focus = super::layout_tests::label_center(w.last.as_ref().unwrap(), "Focus");
            for at in [focus, rect.center()] {
                w.frame(vec![Event::PointerMoved(at)]);
                assert_eq!(field(&w), rect);
                w.frame(vec![]);
                assert_eq!(field(&w), rect);
            }
            w.app.st.settings_dirty = true;
            w.frame(vec![]);
            assert_eq!(field(&w), rect);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn settings_blocks_clicks_on_the_workspace_and_gives_search_escape_first() {
        let root = std::env::temp_dir().join(format!("magnetite-settings-modal-{}", std::process::id()));
        let mut w = Window::open(&root);
        // Keep Calendar under the backdrop so the same click can test both layers.
        w.size = egui::vec2(1440.0, 900.0);
        w.frame(vec![]);
        w.frame(vec![]);
        let calendar = super::layout_tests::label_center(w.last.as_ref().unwrap(), "Calendar");
        w.key(Key::Comma, Modifiers::COMMAND);
        w.click_text("Search settings");
        w.frame(vec![Event::Text("snooze".into())]);
        assert!(w.shows("Snooze for"));
        w.key(Key::Escape, Modifiers::NONE);
        assert!(w.app.st.show_settings && w.shows("Open on launch"));
        w.key(Key::Escape, Modifiers::NONE);
        assert!(!w.app.st.show_settings);

        w.key(Key::Comma, Modifiers::COMMAND);
        w.frame(vec![Event::PointerMoved(calendar)]);
        w.press(calendar, true);
        w.press(calendar, false);
        assert!(!w.app.st.show_settings);
        assert_eq!(w.app.st.section, Section::Tasks);
        for _ in 0..4 { w.frame(vec![]); }
        w.press(calendar, true);
        w.press(calendar, false);
        assert_eq!(w.app.st.section, Section::Calendar);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn settings_keeps_background_tasks_out_of_keyboard_actions() {
        let root = std::env::temp_dir().join(format!("magnetite-settings-keys-{}", std::process::id()));
        let mut window = Window::open(&root);
        let st = &mut window.app.st;
        let inbox = st.store.inbox_id();
        let id = st.store.add_task(inbox, "Read chapter four");
        st.store.add_task(inbox, "Prepare class notes");
        st.selection = Selection::List(inbox);
        st.select_task(id);
        window.frame(vec![]);
        window.frame(vec![]);

        window.key(Key::Comma, Modifiers::COMMAND);
        assert!(window.app.st.show_settings);
        for (key, modifiers) in [
            (Key::ArrowDown, Modifiers::NONE),
            (Key::D, Modifiers::COMMAND),
            (Key::Space, Modifiers::NONE),
            (Key::Delete, Modifiers::NONE),
        ] {
            window.key(key, modifiers);
            let st = &window.app.st;
            assert_eq!(st.selected_task, Some(id), "selection changed on {key:?}");
            assert_eq!(st.store.tasks.len(), 2, "task count changed on {key:?}");
            assert_eq!(st.store.task(id).unwrap().status, model::Status::Todo);
        }
        window.key(Key::Comma, Modifiers::COMMAND);
        assert!(!window.app.st.show_settings);
        window.key(Key::D, Modifiers::COMMAND);
        assert_eq!(window.app.st.store.tasks.len(), 3);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hidden_window_fires_reminder_and_saves_without_a_ui_frame() {
        let root = std::env::temp_dir().join(format!("magnetite-hidden-{}", std::process::id()));
        let mut window = Window::open(&root);
        let app = &mut window.app;
        app.st.settings.notifications = false;
        let id = app.st.store.add_task(app.st.store.inbox_id(), "Review notes");
        app.st.store.task_mut(id).unwrap().reminder = Some(model::now());
        app.save_retry = Some(Instant::now());
        for _ in 0..2 {
            let mut raw = RawInput::default();
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().minimized = Some(true);
            let _ = window.ctx.run_ui(raw, |ui| app.logic(ui.ctx(), &mut window.frame));
        }
        assert!(app.st.reminder_alerts.contains(&id));
        assert!(root.join("Tasks/tasks.json").is_file());
        std::fs::remove_dir_all(root).unwrap();
    }

    fn visible(w: &Window, text: &str) -> bool {
        fn find(shape: &egui::epaint::Shape, text: &str) -> bool {
            match shape {
                egui::epaint::Shape::Text(t) => t.galley.text() == text,
                egui::epaint::Shape::Vec(v) => v.iter().any(|s| find(s, text)),
                _ => false,
            }
        }
        w.last.as_ref().is_some_and(|out| out.shapes.iter().any(|c| c.clip_rect.is_positive() && find(&c.shape, text)))
    }

    #[test]
    fn trash_dialog_restores_and_confirms_before_emptying() {
        let root = std::env::temp_dir().join(format!("magnetite-trash-dialog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        w.app.st.section = Section::Notes;
        w.app.st.settings.reduce_motion = true;
        let notes = &mut w.app.st.notes;
        let folder = notes.create_dir("", "Journal").unwrap();
        let rel = notes.create_note(&folder, "Walk", crate::notes::format::Format::Markdown, "Trees").unwrap();
        notes.trash(&rel).unwrap();
        let other = notes.create_note("", "Old list", crate::notes::format::Format::Markdown, "Milk").unwrap();
        notes.trash(&other).unwrap();
        w.frame(vec![]);
        w.frame(vec![]);
        w.click_text("Trash");
        w.frame(vec![]);
        assert!(w.shows("Walk") && w.shows("Restore") && w.shows("Auto-delete off"));
        w.click_text("Empty trash…");
        w.frame(vec![]);
        assert!(w.shows("Empty trash?"));
        w.click_text("Cancel");
        w.frame(vec![]);
        assert_eq!(w.app.st.notes.trash_items().len(), 2);
        // Tab to Cancel, then activate it with Enter. The dialog's default
        // shortcut must not empty the trash behind the focused button.
        w.click_text("Empty trash…");
        w.frame(vec![]);
        let cancel = super::layout_tests::label_center(w.last.as_ref().unwrap(), "Cancel");
        let on_cancel = |w: &Window| w.ctx.memory(|m| m.focused())
            .and_then(|id| w.ctx.read_response(id)).is_some_and(|r| r.rect.contains(cancel));
        for _ in 0..6 {
            if on_cancel(&w) { break; }
            w.key(Key::Tab, Modifiers::NONE);
        }
        assert!(on_cancel(&w));
        w.key(Key::Enter, Modifiers::NONE);
        w.frame(vec![]);
        assert!(w.app.st.confirm.is_none());
        assert_eq!(w.app.st.notes.trash_items().len(), 2);
        // Just one of them, from the icon at the end of its row.
        let row = super::layout_tests::label_center(w.last.as_ref().unwrap(), "Old list");
        let restore = super::layout_tests::label_center(w.last.as_ref().unwrap(), "Restore");
        let erase = egui::pos2(restore.x + 56.0, row.y + 9.0);
        w.press(erase, true);
        w.press(erase, false);
        w.frame(vec![]);
        assert!(w.shows("Delete permanently?") && w.shows("“Old list” will be permanently deleted. This can't be undone."));
        w.click_text("Delete permanently");
        w.frame(vec![]);
        assert!(w.app.st.trash.open && !w.shows("Old list") && w.shows("Walk"));
        assert_eq!(w.app.st.notes.trash_items().len(), 1);
        w.click_text("Restore");
        assert_eq!(w.note_text(), "Trees");
        assert!(!w.app.st.trash.open);
        w.click_text("Trash");
        w.frame(vec![]);
        assert!(w.shows("Trash is empty") && !w.shows("Empty trash…"));
        w.key(Key::Escape, Modifiers::NONE);
        assert!(!w.app.st.trash.open);
        assert_eq!(w.note_text(), "Trees");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_notes_only_setup_hides_tasks_and_keeps_them_for_later() {
        let root = std::env::temp_dir().join(format!("magnetite-notes-only-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        let inbox = w.app.st.store.inbox_id();
        let id = w.app.st.store.add_task(inbox, "Read chapter four");
        w.app.st.store.task_mut(id).unwrap().reminder = Some(model::now());
        // Six more came due during a long pause: none may be lost as "stale".
        let long_ago = model::now() - chrono::Duration::hours(20);
        let paused: Vec<model::Id> = (0..6).map(|i| w.app.st.store.add_task(inbox, &format!("Paused {i}"))).collect();
        w.app.st.settings.notifications = false;
        w.app.st.settings.tasks_section = false;
        w.app.st.settings.calendar_section = false;
        w.frame(vec![]);
        w.frame(vec![]);
        // The pause began before these came due.
        w.app.st.reminders_paused_since = Some(long_ago - chrono::Duration::hours(1));
        for &p in &paused {
            w.app.st.store.task_mut(p).unwrap().reminder = Some(long_ago);
        }
        assert_eq!(w.app.st.section, Section::Notes);
        assert!(!visible(&w, "Tasks"), "no section switch with one section");
        assert!(visible(&w, "Notebooks") || visible(&w, "No notes yet") || visible(&w, "Trash"));

        // Task shortcuts do nothing, and reminders wait.
        w.key(Key::N, Modifiers::COMMAND);
        w.key(Key::T, Modifiers::COMMAND | Modifiers::SHIFT);
        assert_eq!(w.app.st.section, Section::Notes);
        assert!(w.app.st.reminder_alerts.is_empty());
        assert!(w.app.st.store.task(id).is_some(), "the task is kept");

        // Turning Tasks back on brings the section and its reminder back.
        w.app.st.settings.tasks_section = true;
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(visible(&w, "Tasks"));
        assert!(w.app.st.reminder_alerts.contains(&id));
        assert!(paused.iter().all(|p| w.app.st.reminder_alerts.contains(p)), "every paused reminder alerts");
        assert!(w.app.st.toasts.iter().any(|t| t.text == "7 reminders came due while Tasks was off"));
        assert!(!w.app.st.toasts.iter().any(|t| t.text.contains("closed")));
        w.frame(vec![]); // a new floating area is laid out invisibly first
        assert!(visible(&w, "\u{23f0} Reminders (7)"), "the alerts show again");

        // An alert already on screen hides while Tasks is off.
        w.app.st.settings.tasks_section = false;
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(!visible(&w, "\u{23f0} Reminders (7)"));
        assert!(w.app.st.reminder_alerts.contains(&id), "and waits for Tasks to return");
        std::fs::remove_dir_all(root).unwrap();
    }

    impl Window {
        fn click(&mut self, text: &str) {
            let at = super::layout_tests::label_center(self.last.as_ref().unwrap(), text);
            let button = |pressed| Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            self.frame(vec![Event::PointerMoved(at)]);
            self.frame(vec![button(true)]);
            self.frame(vec![button(false)]);
            self.frame(vec![]);
        }
    }

    fn press(key: Key, modifiers: Modifiers) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    /// The Notes tab leads to Notes from elsewhere, keeping what is open
    /// there, and to its home page from within.
    #[test]
    fn the_notes_tab_goes_home_from_an_open_note() {
        let root = std::env::temp_dir().join(format!("magnetite-notes-tab-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        w.app.st.notes.create_note("", "Ideas", crate::notes::format::Format::Markdown, "One").unwrap();
        w.app.st.section = Section::Notes;
        w.app.st.notes_ui.request_note = Some("Ideas.md".into());
        w.frame(vec![]);
        w.frame(vec![]);
        "One, two".clone_into(&mut w.app.st.open_note.as_mut().unwrap().text);
        w.click("Tasks");
        assert_eq!(w.app.st.section, Section::Tasks);
        w.click("Notes");
        assert_eq!(w.app.st.section, Section::Notes);
        assert!(w.app.st.open_note.is_some(), "still where it was left");
        w.click("Notes");
        assert!(w.app.st.open_note.is_none() && w.app.st.section == Section::Notes);
        assert_eq!(w.app.st.notes.read("Ideas.md").unwrap(), "One, two", "saved first");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A window on sample tasks, an event and a note, at the Tasks home page.
    fn home_window(name: &str) -> (Window, PathBuf) {
        let root = std::env::temp_dir().join(format!("magnetite-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        let st = &mut w.app.st;
        let list = st.store.inbox_id();
        for (title, days) in [("Water plants", Some(0)), ("Late report", Some(-3)), ("Pack a bag", Some(2)), ("Someday thing", None)] {
            let id = st.store.add_task(list, title);
            st.store.task_mut(id).unwrap().due = days.map(|d| st.today + chrono::Duration::days(d));
        }
        let calendar = st.events.calendars.first().map_or(1, |c| c.id);
        let start = st.today.and_hms_opt(0, 0, 0).unwrap();
        let mut event = crate::events::Event::new(calendar, "Open day", start, start + chrono::Duration::days(1));
        event.all_day = true;
        st.events.insert(event);
        st.notes.create_note("", "Ideas", crate::notes::format::Format::Markdown, "One").unwrap();
        w.frame(vec![]);
        w.click("Home");
        w.frame(vec![]);
        (w, root)
    }

    #[test]
    fn the_tasks_home_page_shows_completes_and_opens_tasks() {
        let (mut w, root) = home_window("tasks-home");
        assert_eq!(w.app.st.selection, crate::state::Selection::Home);
        for text in ["Water plants", "Late report", "Pack a bag", "Open day", "Next 7 days"] {
            assert!(w.shows(text), "{text}");
        }
        assert!(!w.shows("Someday thing"), "hidden until it is asked for");
        let line = w.app.st.store.tasks.iter().find(|t| t.title == "Late report").unwrap().id;
        w.click_circle("Late report");
        assert!(w.app.st.store.task(line).unwrap().is_done());
        w.frame(vec![]);
        assert!(w.shows("Late report"), "stays for a moment");
        w.time += 2.0;
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(!w.shows("Late report"));
        w.click("Water plants");
        assert!(w.app.st.selected_task.is_some() && w.app.st.selection == crate::state::Selection::Home);
        w.quit();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn home_pages_are_arranged_on_the_page_and_keep_it() {
        use crate::customize::TaskHome;
        let (mut w, root) = home_window("arrange-home");
        w.click("Customize");
        w.frame(vec![]);
        // The name in the menu switches its section, and the menu stays.
        assert!(w.shows("Main column"));
        assert!(w.shows("Recently completed"));
        w.click("Recently completed");
        w.frame(vec![]);
        assert!(w.shows("Main column"));
        assert!(w.app.st.settings.task_home.shown::<TaskHome>().contains(&TaskHome::Done));
        w.quit();
        let w = Window::open(&root);
        assert!(w.app.st.settings.task_home.shown::<TaskHome>().contains(&TaskHome::Done));
        w.quit();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_calendar_goes_home_and_back_to_its_days() {
        let (mut w, root) = home_window("calendar-home");
        w.click("Calendar");
        w.frame(vec![]);
        assert!(!w.app.st.settings.calendar_at_home, "opens as it always has");
        w.click("Calendar");
        w.frame(vec![]);
        assert!(w.app.st.settings.calendar_at_home);
        for text in ["Open day", "Water plants", "Pack a bag", "Overdue tasks", "Late report", "Someday thing"] {
            assert!(w.shows(text), "{text}");
        }
        w.key(Key::M, Modifiers::NONE);
        w.frame(vec![]);
        assert!(!w.app.st.settings.calendar_at_home);
        assert_eq!(w.app.st.settings.calendar_view, crate::model::CalendarView::Month);
        // Changed in Settings while the calendar is open.
        w.app.st.settings.calendar_view = crate::model::CalendarView::Day;
        w.frame(vec![]);
        assert_eq!(w.app.st.settings.calendar_view, crate::model::CalendarView::Day);
        w.quit();
        std::fs::remove_dir_all(root).unwrap();
    }

    /// With every section hidden each page says so, and in a narrow window
    /// nothing is drawn past its edge.
    #[test]
    fn home_pages_fit_and_come_back_when_everything_is_hidden() {
        use crate::customize::{CalendarHome, HomeSection, NoteHome, SidebarLayout, TaskHome};
        let (mut w, root) = home_window("narrow-home");
        w.app.st.settings.calendar_at_home = true;
        w.app.st.focus_mode = true;
        w.size = egui::vec2(382.0, 600.0);
        for section in [Section::Tasks, Section::Calendar, Section::Notes] {
            w.app.st.section = section;
            w.frame(vec![]);
            w.frame(vec![]);
            let past = w.last.as_ref().unwrap().shapes.iter().filter_map(|c| match &c.shape {
                egui::epaint::Shape::Text(t) => Some((t.galley.text().to_owned(), t.galley.rect.right() + t.pos.x)),
                _ => None,
            });
            let past: Vec<_> = past.filter(|(_, right)| *right > 382.0).collect();
            assert!(past.is_empty(), "{section:?}: {past:?}");
        }
        fn none<S: HomeSection>() -> SidebarLayout {
            SidebarLayout::from_items(&S::ALL.iter().map(|s| (*s, false)).collect::<Vec<_>>())
        }
        w.app.st.settings.task_home = none::<TaskHome>();
        w.app.st.settings.calendar_home = none::<CalendarHome>();
        w.app.st.settings.note_home = none::<NoteHome>();
        for section in [Section::Tasks, Section::Calendar, Section::Notes] {
            w.app.st.section = section;
            w.frame(vec![]);
            w.frame(vec![]);
            assert!(w.shows("Every section of this page is hidden."), "{section:?}");
            w.click("Show the default sections");
            w.frame(vec![]);
            assert!(!w.shows("Every section of this page is hidden."), "{section:?}");
        }
        w.quit();
        std::fs::remove_dir_all(root).unwrap();
    }

    /// On today's plan a check mark is about today: a repeating task that is
    /// done today opens again, and its next days stay as they are.
    #[test]
    fn a_planned_repeating_task_opens_again_on_the_home_pages() {
        let (mut w, root) = home_window("plan-home");
        let st = &mut w.app.st;
        let id = st.store.add_task(st.store.inbox_id(), "Stretch");
        let day = st.today + chrono::Duration::days(60);
        let task = st.store.task_mut(id).unwrap();
        task.due = Some(day);
        task.recurrence = Some(model::Recurrence::simple(1, model::RecurUnit::Day));
        let task = task.clone();
        st.plan.plan(&task, st.today, None);
        let done = |w: &Window| crate::views::home::planned(&w.app.st) == [(id, true)];
        for section in [Section::Tasks, Section::Calendar] {
            w.app.st.section = section;
            w.app.st.settings.calendar_at_home = true;
            w.frame(vec![]);
            w.frame(vec![]);
            let count = |w: &Window| w.app.st.store.task(id).unwrap().completions;
            let before = count(&w);
            w.click_circle("Stretch");
            assert!(done(&w), "{section:?}");
            assert_eq!(count(&w), before + 1);
            let due = w.app.st.store.task(id).unwrap().due;
            w.frame(vec![]);
            w.click_circle("Stretch");
            assert!(!done(&w), "{section:?}");
            assert_eq!((count(&w), w.app.st.store.task(id).unwrap().due), (before + 1, due));
        }
        w.quit();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_home_pages_lead_to_what_they_show() {
        use crate::customize::{SidebarLayout, TaskHome};
        let (mut w, root) = home_window("home-links");
        let st = &mut w.app.st;
        let find = |st: &AppState, title: &str| st.store.tasks.iter().find(|t| t.title == title).unwrap().id;
        // The Important list takes in what has a high priority.
        let id = find(st, "Someday thing");
        st.store.task_mut(id).unwrap().priority = model::Priority::High;
        w.frame(vec![]);
        assert!(w.shows("Someday thing"));
        // Completed tasks have no plan, so they show as a list.
        let st = &mut w.app.st;
        let id = find(st, "Pack a bag");
        views::list::toggle_done_with_toast(st, id);
        st.settings.view = ViewMode::Plan;
        st.settings.task_home = SidebarLayout::from_items(&TaskHome::ALL.iter().map(|s| (*s, *s == TaskHome::Done)).collect::<Vec<_>>());
        w.frame(vec![]);
        w.click("Recently completed");
        w.frame(vec![]);
        assert_eq!((w.app.st.view(), w.app.st.settings.view), (ViewMode::List, ViewMode::Plan));
        assert!(w.shows("Pack a bag"));
        w.app.st.set_view(ViewMode::Plan);
        assert_eq!(w.app.st.view(), ViewMode::Plan, "today's");
        // An event's menu opens it in the calendar, where it can be edited.
        w.app.st.settings.task_home = Default::default();
        w.app.st.go_task_home();
        w.frame(vec![]);
        w.frame(vec![]);
        w.pick("Open day", "Edit");
        assert!(w.app.st.section == Section::Calendar && w.app.st.selected_event.is_some());
        // Going to the home page closes it: it may cover the page.
        w.click("Calendar");
        w.frame(vec![]);
        assert!(w.app.st.settings.calendar_at_home && w.app.st.selected_event.is_none());
        w.quit();
        std::fs::remove_dir_all(root).unwrap();
    }

    impl Window {
        /// Click the circle left of a task's title on a home page.
        fn click_circle(&mut self, title: &str) {
            let at = super::layout_tests::label_center(self.last.as_ref().unwrap(), title);
            let width = self.ctx.fonts_mut(|f| f.layout_no_wrap(title.into(), egui::FontId::proportional(14.0), egui::Color32::WHITE).size().x);
            let circle = at - egui::vec2(width / 2.0 + 17.0, 0.0);
            self.frame(vec![Event::PointerMoved(circle)]);
            self.press(circle, true);
            self.press(circle, false);
        }

        /// Right-click `text` and pick `item` from its menu.
        fn pick(&mut self, text: &str, item: &str) {
            let pos = super::layout_tests::label_center(self.last.as_ref().unwrap(), text);
            self.frame(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                self.frame(vec![Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed, modifiers: Modifiers::NONE }]);
            }
            self.frame(vec![]);
            self.click(item);
            self.frame(vec![]);
        }

        /// Click the control of the row `label` (at the row's right end).
        fn click_control(&mut self, label: &str, from_right: f32) {
            let row = super::layout_tests::label_center(self.last.as_ref().unwrap(), label);
            let right = self.ctx.memory(|m| m.area_rect(egui::Id::new("item_settings"))).unwrap().right() - 20.0;
            let pos = Pos2::new(right - from_right, row.y);
            self.frame(vec![Event::PointerMoved(pos)]);
            self.press(pos, true);
            self.press(pos, false);
            self.frame(vec![]);
        }
    }

    #[test]
    fn a_list_can_be_shown_its_own_way() {
        let root = std::env::temp_dir().join(format!("magnetite-list-own-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        let calc = w.app.st.store.add_list("Calculus", None);
        let essay = w.app.st.store.add_list("Essays", None);
        w.frame(vec![]);
        w.frame(vec![]);
        w.pick("Calculus", "List settings\u{2026}");
        assert_eq!(w.app.st.item_settings, Some(crate::settings_ui::Item::List(calc)));
        w.click_control("Show completed tasks", 18.0);
        let own = |w: &Window, id| w.app.st.store.list(id).unwrap().own;
        assert_eq!(own(&w, calc), model::ListOwn { show_completed: Some(false), ..Default::default() });
        // Shortcuts wait while it is open, and Esc closes it.
        w.key(Key::Num2, Modifiers::COMMAND);
        assert_eq!(w.app.st.view(), ViewMode::List);
        w.key(Key::Escape, Modifiers::NONE);
        assert!(w.app.st.item_settings.is_none());
        // It is this list's alone, and its link changes it from now on.
        let task = w.app.st.store.add_task(calc, "Problem set");
        w.app.st.store.set_status(task, model::Status::Done);
        w.app.st.selection = crate::state::Selection::List(essay);
        assert!(w.app.st.shows_completed());
        w.app.st.selection = crate::state::Selection::List(calc);
        assert!(!w.app.st.shows_completed());
        w.app.st.settings.show_completed = false;
        w.frame(vec![]);
        w.click("Show 1 completed");
        assert_eq!((own(&w, calc).show_completed, w.app.st.settings.show_completed), (Some(true), false));
        assert!(w.app.st.settings.completed_open);
        // What it has no choice of its own for is still the app's.
        w.key(Key::Num2, Modifiers::COMMAND);
        assert_ne!(w.app.st.settings.view, ViewMode::List);
        assert_eq!(own(&w, calc).view, None);
        w.quit();
        let mut w = Window::open(&root);
        assert_eq!(own(&w, calc).show_completed, Some(true));
        w.frame(vec![]);
        w.frame(vec![]);
        w.pick("Calculus", "List settings\u{2026}");
        w.click("Use app settings");
        assert!(own(&w, calc).is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_note_can_be_shown_its_own_way() {
        let root = std::env::temp_dir().join(format!("magnetite-note-own-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        for name in ["Ideas", "Plain"] {
            w.app.st.notes.create_note("", name, crate::notes::format::Format::Markdown, "Some words").unwrap();
        }
        w.app.st.section = Section::Notes;
        w.app.st.notes_ui.request_note = Some("Plain.md".into());
        w.frame(vec![]);
        w.frame(vec![]);
        // Opened for a note other than the one in the editor.
        w.pick("Ideas", "Note settings\u{2026}");
        w.click_control("Notebook paper", 18.0);
        w.click_control("Check spelling", 18.0);
        let own = |w: &Window| w.app.st.notes.marks.own("Ideas.md");
        assert_eq!((own(&w).paper, own(&w).spell_check, own(&w).font_size), (Some(true), Some(false), None));
        assert!(!w.app.st.note_look().paper, "the open note is another one");
        // Renamed while they are open, it keeps them open.
        crate::notes::ui::rename_item(&mut w.app.st, "Ideas.md", "Plans").unwrap();
        w.frame(vec![]);
        assert_eq!(w.app.st.item_settings, Some(crate::settings_ui::Item::Note("Plans.md".into())));
        crate::notes::ui::rename_item(&mut w.app.st, "Plans.md", "Ideas").unwrap();
        w.key(Key::Escape, Modifiers::NONE);
        assert!(w.app.st.item_settings.is_none());
        w.app.st.notes_ui.request_note = Some("Ideas.md".into());
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(w.app.st.note_look().paper && !w.app.st.note_look().spell_check);
        assert!(w.app.st.settings.spell_check && !w.app.st.settings.editor_notebook_paper);
        assert_eq!(w.app.st.notes.read("Ideas.md").unwrap(), "Some words", "nothing goes in the note");
        // The note's buttons change its own choice where it has one.
        w.app.st.toggle_note_look(|o| &mut o.paper, |s| &mut s.editor_notebook_paper);
        w.app.st.toggle_note_look(|o| &mut o.outline, |s| &mut s.editor_show_outline);
        assert_eq!((own(&w).paper, own(&w).outline), (Some(false), None));
        assert!(!w.app.st.settings.editor_notebook_paper && !w.app.st.settings.editor_show_outline);
        // So do the toolbar's list menus.
        use crate::notes::bullets::{Bullets, ListChoices, OwnLists};
        let change = |w: &mut Window, f: fn(&mut ListChoices)| {
            let was = w.app.st.list_choices(Some("Ideas.md"));
            let mut now = was;
            f(&mut now);
            w.app.st.set_list_choices(Some("Ideas.md"), was, now);
            (own(w).bullets, w.app.st.settings.editor_bullets, w.app.st.note_look().lists.bullets)
        };
        let [plain, first, second] = [Bullets::default(), Bullets::PRESETS[1], Bullets::PRESETS[2]];
        let bullets = |on| Some(OwnLists { bullets: on, cross_out: false });
        assert_eq!(change(&mut w, |l| l.bullets = Bullets::PRESETS[1]), (None, first, first));
        assert_eq!(w.app.st.list_choices(Some("Ideas.md")).own, bullets(false));
        assert_eq!(change(&mut w, |l| l.own.as_mut().unwrap().bullets = true), (Some(first), first, first));
        assert_eq!(change(&mut w, |l| l.bullets = Bullets::PRESETS[2]), (Some(second), first, second));
        assert_eq!(w.app.st.list_choices(Some("Ideas.md")).own, bullets(true));
        assert_eq!(change(&mut w, |l| l.own.as_mut().unwrap().bullets = false), (None, first, first));
        assert!(own(&w).cross_out.is_none() && w.app.st.settings.editor_cross_out);
        let was = w.app.st.list_choices(None);
        w.app.st.set_list_choices(None, was, ListChoices { bullets: plain, cross_out: false, ..was });
        assert!(w.app.st.settings.editor_bullets == plain && !w.app.st.settings.editor_cross_out);
        // A mouse's back button waits until they are closed.
        let back = |w: &mut Window| {
            for pressed in [true, false] {
                w.frame(vec![Event::PointerButton { pos: Pos2::new(600.0, 300.0), button: egui::PointerButton::Extra1, pressed, modifiers: Modifiers::NONE }]);
            }
            w.frame(vec![]);
            w.app.st.open_note.as_ref().unwrap().rel.clone()
        };
        w.app.st.item_settings = Some(crate::settings_ui::Item::Note("Ideas.md".into()));
        assert_eq!(back(&mut w), "Ideas.md");
        w.app.st.item_settings = None;
        assert_eq!(back(&mut w), "Plain.md");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn task_shortcuts_follow_the_view_and_section_within_a_batch() {
        let root = std::env::temp_dir().join(format!("magnetite-task-shortcut-scopes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        let inbox = w.app.st.store.inbox_id();
        let id = w.app.st.store.add_task(inbox, "Keep until deleted");
        w.app.st.selection = crate::state::Selection::List(inbox);
        w.app.st.select_task(id);
        w.app.st.settings.view = ViewMode::List;
        w.app.st.settings.shortcuts.insert("select_next_task".into(), vec!["F3".into()]);
        w.app.st.settings.shortcuts.insert("search".into(), vec!["F3".into()]);
        w.frame(vec![press(Key::F3, Modifiers::NONE)]);
        assert!(!w.app.st.palette.open, "the list claims the shared key");

        w.frame(vec![press(Key::Num2, Modifiers::COMMAND), press(Key::F3, Modifiers::NONE)]);
        assert!(w.app.st.palette.open, "the list no longer claims the shared key after switching views");
        w.app.st.palette.open = false;
        w.frame(vec![]);
        if let Some(focus) = w.ctx.memory(|m| m.focused()) {
            w.ctx.memory_mut(|m| m.surrender_focus(focus));
        }

        w.frame(vec![press(Key::E, Modifiers::COMMAND | Modifiers::SHIFT), press(Key::Delete, Modifiers::NONE)]);
        assert_eq!(w.app.st.section, Section::Notes);
        assert!(w.app.st.store.task(id).is_some(), "Delete cannot act in Notes");
        w.app.st.section = Section::Tasks;
        w.app.st.select_task(id);
        w.frame(vec![press(Key::Delete, Modifiers::NONE)]);
        assert!(w.app.st.store.task(id).is_none(), "Delete works in Kanban");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn zoom_bar_resets_the_window_and_expires_without_input() {
        let root = std::env::temp_dir().join(format!("magnetite-zoom-bar-{}", std::process::id()));
        let mut w = Window::open(&root);
        w.frame(vec![]);
        w.key(Key::Equals, Modifiers::COMMAND);
        w.frame(vec![]);
        assert_eq!(w.ctx.zoom_factor(), 1.1);
        assert!(w.row("110%").is_some());
        w.click("Reset");
        assert_eq!(w.ctx.zoom_factor(), 1.0);
        // Release Reset in the same frame as a keyboard zoom. Reset wins
        // even though the window is still at 100% until the next pass.
        w.frame(vec![]);
        let at = super::layout_tests::label_center(w.last.as_ref().unwrap(), "Reset");
        w.press(at, true);
        w.frame(vec![
            press(Key::Equals, Modifiers::COMMAND),
            Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE },
        ]);
        w.frame(vec![]);
        assert_eq!(w.ctx.zoom_factor(), 1.0);
        // Leaving the controls starts the idle interval.
        w.frame(vec![Event::PointerMoved(egui::pos2(300.0, 300.0))]);
        w.frame(vec![]);
        w.time += 3.0;
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(w.app.zoom_bar.is_none());
        assert!(w.row("100%").is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn zoom_shortcuts_apply_in_order_within_a_batch() {
        let root = std::env::temp_dir().join(format!("magnetite-zoom-shortcuts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        let zoom_in = press(Key::Equals, Modifiers::COMMAND);
        let reset = press(Key::Num0, Modifiers::COMMAND);
        w.frame(vec![zoom_in.clone(), reset.clone()]);
        w.frame(vec![]);
        assert_eq!(w.ctx.zoom_factor(), 1.0, "reset supersedes earlier zoom");
        w.frame(vec![zoom_in.clone()]);
        w.frame(vec![]);
        assert_eq!(w.ctx.zoom_factor(), 1.1);
        w.frame(vec![zoom_in.clone(), zoom_in]);
        w.frame(vec![]);
        assert_eq!(w.ctx.zoom_factor(), 1.3, "both presses count");
        let _ = std::fs::remove_dir_all(root);
    }

    impl Window {
        /// Where the line of text starting with `line` is drawn, if it is in
        /// view: the top and height of its row on screen.
        fn row(&self, line: &str) -> Option<(f32, f32)> {
            fn find(shape: &egui::Shape, line: &str, clip: Rect) -> Option<Rect> {
                match shape {
                    egui::Shape::Text(t) => {
                        let text = t.galley.text();
                        let at = text.match_indices(line).find(|(i, _)| *i == 0 || text[..*i].ends_with('\n'))?.0;
                        let cursor = egui::text::CCursor::new(text[..at].chars().count());
                        let row = t.galley.pos_from_cursor(cursor).translate(t.pos.to_vec2());
                        row.y_range().intersects(clip.y_range()).then_some(row)
                    }
                    egui::Shape::Vec(shapes) => shapes.iter().find_map(|s| find(s, line, clip)),
                    _ => None,
                }
            }
            let shapes = &self.last.as_ref().unwrap().shapes;
            shapes.iter().find_map(|s| find(&s.shape, line, s.clip_rect)).map(|row| (row.top(), row.height()))
        }

        /// Turn the scroll wheel over `at`, and wait for it to come to rest.
        fn wheel(&mut self, at: Pos2, y: f32, modifiers: Modifiers) {
            let turn = Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, y), phase: egui::TouchPhase::Move, modifiers };
            self.frame(vec![Event::PointerMoved(at), turn]);
            for _ in 0..20 {
                self.frame(vec![]);
            }
        }

        /// A window with the note `text` open in a mode: formatted, its
        /// Markdown source, or the reading view.
        fn with_note(root: &std::path::Path, text: &str, mode: &str) -> Self {
            let _ = std::fs::remove_dir_all(root);
            let mut w = Self::open(root);
            w.app.st.settings.editor_markdown = mode == "source";
            w.app.st.notes.create_note("", "Long", crate::notes::format::Format::Markdown, text).unwrap();
            w.app.st.section = Section::Notes;
            w.app.st.notes_ui.request_note = Some("Long.md".into());
            w.frame(vec![]);
            w.frame(vec![]);
            if mode == "reading" {
                w.key(Key::P, Modifiers::COMMAND | Modifiers::SHIFT);
            }
            w.frame(vec![]);
            w.frame(vec![]);
            w
        }
    }

    /// Lines of a few lengths, with headings, a list and a table among them.
    fn long_note() -> String {
        use std::fmt::Write;
        let mut text = String::new();
        for i in 0..240 {
            match i % 12 {
                0 => write!(text, "## Part {i} of it\n\n").unwrap(),
                5 => write!(text, "- item {i} one\n- item {i} two\n\n").unwrap(),
                9 => write!(text, "| cell {i} | b |\n| --- | --- |\n| c | d |\n\n").unwrap(),
                _ => write!(text, "Line {i} {}\n\n", "has words enough to wrap when it is zoomed in ".repeat(i % 4 + 1)).unwrap(),
            }
        }
        text
    }

    #[test]
    fn zooming_a_note_keeps_what_is_under_the_pointer_in_place() {
        for mode in ["formatted", "source", "reading"] {
            let root = std::env::temp_dir().join(format!("magnetite-note-zoom-{mode}-{}", std::process::id()));
            let mut w = Window::with_note(&root, &long_note(), mode);
            let middle = Pos2::new(600.0, 400.0);
            w.wheel(middle, -2500.0, Modifiers::NONE);
            // The first line of some paragraph in view.
            let lines = (12..240).map(|i| format!("Line {i} "));
            let line = lines.into_iter().find(|l| w.row(l).is_some_and(|(top, _)| top > 250.0 && top < 500.0));
            let line = line.unwrap_or_else(|| panic!("{mode}: no line in view"));
            let row = |w: &Window| w.row(&line).unwrap_or_else(|| panic!("{mode}: {line:?} went out of view"));
            let (top, height) = row(&w);
            let at = Pos2::new(600.0, top + height * 0.5);
            // The reading view keeps the same part of a paragraph in place,
            // not the same line: it wraps into more lines when zoomed in.
            let reading = mode == "reading";
            let slack = |height: f32| if reading { 1.5 * height } else { 2.0 };
            // Every frame on the way, not only the last.
            for (notches, zooms) in [(1.0, 1.0..3.01), (2.0, 1.0..3.01), (-4.0, 0.49..3.01)] {
                let before = w.app.st.settings.note_zoom;
                let turn = Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, 40.0 * notches),
                    phase: egui::TouchPhase::Move,
                    modifiers: Modifiers::COMMAND,
                };
                w.frame(vec![Event::PointerMoved(at), turn]);
                for n in 0..20 {
                    let (top, height) = row(&w);
                    let off = (top + height * 0.5 - at.y).abs();
                    // Its tables settle a frame later.
                    let settled = !reading || n > 10;
                    assert!(off < slack(height) || !settled, "{mode}: at {top}, {height} tall, not around {}", at.y);
                    w.frame(vec![]);
                }
                let zoom = w.app.st.settings.note_zoom;
                assert!(zooms.contains(&zoom) && (zoom > before) == (notches > 0.0), "{mode}: {before} to {zoom}");
                assert!((zoom * 20.0 - (zoom * 20.0).round()).abs() < 1e-3, "{mode}: {zoom}");
                assert!((row(&w).1 / height - zoom).abs() < 0.12, "{mode}: the text is {zoom} times as big");
            }
            assert_eq!(w.ctx.zoom_factor(), 1.0, "{mode}: the window keeps its size");
            // A pinch does the same; the keys keep the top of the page.
            w.frame(vec![Event::Zoom(1.4)]);
            w.frame(vec![]);
            w.frame(vec![]);
            let (top, height) = row(&w);
            assert!((top + height * 0.5 - at.y).abs() < slack(height), "{mode}: pinched");
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn the_zoom_keys_zoom_the_open_note_and_the_window_elsewhere() {
        let root = std::env::temp_dir().join(format!("magnetite-note-zoom-keys-{}", std::process::id()));
        let mut w = Window::with_note(&root, &long_note(), "formatted");
        let (larger, smaller, reset) = (press(Key::Equals, Modifiers::COMMAND), press(Key::Minus, Modifiers::COMMAND), press(Key::Num0, Modifiers::COMMAND));
        let zooms = |w: &Window| (w.app.st.note_look().zoom, w.ctx.zoom_factor());
        w.click("Part 0 of it");
        w.frame(vec![larger.clone(), larger.clone()]);
        w.frame(vec![]);
        assert_eq!(zooms(&w), (1.2, 1.0));
        assert!(w.row("Page").is_some());
        w.click("Reset");
        assert!(w.app.st.editor.focused, "typing continues after using the zoom bar");
        assert_eq!(zooms(&w), (1.0, 1.0));
        w.frame(vec![larger.clone(), larger.clone()]);
        // On a slow frame the autosave may already have run.
        if !w.app.st.settings_dirty {
            assert_eq!(w.app.st.storage.load_settings().0.note_zoom, 1.2);
        }
        let top = w.row("Part 0 of it").unwrap().0;
        w.frame(vec![smaller.clone()]);
        w.frame(vec![]);
        assert!((w.row("Part 0 of it").unwrap().0 - top).abs() < 3.0, "the start of a note stays in view");
        w.frame(vec![reset.clone()]);
        assert_eq!(zooms(&w), (1.0, 1.0));
        // The control under the note does the same, to a chosen size too,
        // and typing goes on.
        w.click("Part 0 of it");
        assert!(w.app.st.editor.focused);
        w.click("100%");
        w.click("150%");
        assert_eq!(zooms(&w), (1.5, 1.0));
        assert!(w.app.st.editor.focused);
        // Or a typed one, which counts once it is done.
        w.click("150%");
        w.click("150");
        w.frame(vec![press(Key::A, Modifiers::COMMAND), Event::Text("7".into())]);
        w.frame(vec![Event::Text("0".into())]);
        assert_eq!(zooms(&w), (1.5, 1.0));
        w.frame(vec![press(Key::Enter, Modifiers::NONE)]);
        w.frame(vec![]);
        assert_eq!(zooms(&w), (0.7, 1.0));
        w.click("200%");
        assert_eq!(zooms(&w), (2.0, 1.0), "the menu is open until a size is picked");
        // The arrows go one by one, and a key that zooms meanwhile counts.
        w.click("200%");
        w.click("200");
        w.frame(vec![press(Key::ArrowUp, Modifiers::NONE)]);
        w.frame(vec![larger.clone()]);
        w.frame(vec![]);
        assert_eq!(zooms(&w), (2.1, 1.0));
        w.click("150%");
        w.frame(vec![]);
        assert_eq!(zooms(&w), (1.5, 1.0));
        w.click("150%");
        w.click("150");
        w.frame(vec![larger.clone()]);
        w.frame(vec![press(Key::Enter, Modifiers::NONE)]);
        w.frame(vec![]);
        assert_eq!(zooms(&w), (1.6, 1.0));
        w.click("150%");
        assert_eq!(zooms(&w), (1.5, 1.0));
        // A note with a zoom of its own keeps to it, and others keep theirs.
        let own = crate::notes::marks::NoteOwn { zoom: Some(0.8), ..Default::default() };
        assert!(w.app.st.notes.set_own("Long.md", own));
        w.frame(vec![larger.clone()]);
        assert_eq!((zooms(&w), w.app.st.settings.note_zoom), ((0.9, 1.0), 1.5));
        // Over the graph, on the home page and in Settings: the window's.
        w.app.st.notes_ui.request_graph = true;
        w.frame(vec![]);
        w.frame(vec![]);
        w.frame(vec![larger.clone()]);
        w.frame(vec![]);
        assert_eq!(zooms(&w), (0.9, 1.1));
        w.app.st.notes_ui.close_graph();
        w.app.st.show_settings = true;
        w.frame(vec![]);
        w.frame(vec![reset]);
        w.frame(vec![]);
        assert_eq!(zooms(&w), (0.9, 1.0));
        w.app.st.show_settings = false;
        w.app.st.notes_ui.request_home = Some(String::new());
        w.frame(vec![]);
        w.frame(vec![]);
        w.frame(vec![smaller]);
        w.frame(vec![]);
        assert_eq!((w.app.st.settings.note_zoom, w.ctx.zoom_factor()), (1.5, 0.9));
        // Turned off, the wheel leaves the zoom alone.
        w.app.st.notes_ui.request_note = Some("Long.md".into());
        w.app.st.settings.note_zoom_pointer = false;
        w.frame(vec![]);
        w.frame(vec![]);
        w.wheel(Pos2::new(600.0, 400.0), 80.0, Modifiers::COMMAND);
        assert_eq!(w.app.st.note_look().zoom, 0.9);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn margins_move_the_text_in_every_mode() {
        for mode in ["formatted", "source", "reading"] {
            let root = std::env::temp_dir().join(format!("magnetite-note-margins-{mode}-{}", std::process::id()));
            let mut w = Window::with_note(&root, "Alpha beta", mode);
            let left = |w: &Window| {
                let shapes = &w.last.as_ref().unwrap().shapes;
                let text = shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text().trim() == "Alpha beta" => Some(t.pos),
                    _ => None,
                });
                text.unwrap_or_else(|| panic!("{mode}: the text is drawn"))
            };
            let before = left(&w);
            w.app.st.settings.note_margins = crate::notes::page::Margins { left: 82.0, right: 32.0, top: 44.0 };
            w.frame(vec![]);
            w.frame(vec![]);
            let moved = left(&w) - before;
            assert!((moved - egui::vec2(50.0, 30.0)).length() < 1.5, "{mode}: {moved:?}");
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn note_shortcuts_respect_palette_input_and_finish_body_edits_before_rename() {
        let root = std::env::temp_dir().join(format!("magnetite-note-shortcuts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        let title = Id::new("notes_title_edit");
        w.key(Key::N, Modifiers::COMMAND | Modifiers::SHIFT);
        w.frame(vec![Event::Text("Note".into())]);
        w.key(Key::Enter, Modifiers::NONE);
        w.frame(vec![press(Key::F2, Modifiers::NONE)]);
        w.frame(vec![]);
        assert!(w.ctx.memory(|m| m.has_focus(title)), "F2 works by itself from the body");
        crate::notes::editor::jump_to(&mut w.app.st.editor, "Note\n".len());
        w.frame(vec![]);
        w.frame(vec![Event::Text("Before".into()), press(Key::B, Modifiers::COMMAND), Event::Text("Queued".into())]);
        w.frame(vec![press(Key::F2, Modifiers::NONE)]);
        let body = &w.app.st.open_note.as_ref().unwrap().text;
        assert!(body.contains("Before") && body.contains("Queued"), "{body:?}");
        assert!(!w.ctx.memory(|m| m.has_focus(title)));
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(w.ctx.memory(|m| m.has_focus(title)));

        w.app.st.palette.open = true;
        w.key(Key::F, Modifiers::COMMAND);
        assert!(!visible(&w, "Find in note"));
        w.key(Key::Escape, Modifiers::NONE);
        w.key(Key::F, Modifiers::COMMAND);
        assert!(visible(&w, "Find in note"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_changed_shortcut_works_in_the_window_and_after_a_restart() {
        use crate::shortcuts::Chord;
        let root = std::env::temp_dir().join(format!("magnetite-custom-shortcut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let quick_add = Id::new("tempo.quick_add");
        let (old, new) = (Chord::parse("Cmd+N").unwrap(), Chord::parse("Cmd+Alt+T").unwrap());
        let mut w = Window::open(&root);
        // The calendar's New event also uses ⌘N; this test is about New task's keys.
        w.app.st.settings.calendar_section = false;
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(visible(&w, &format!("Press {} to add a task", old.label())));

        // Settings > Shortcuts: click New task's keys and press the new ones.
        w.key(Key::Comma, Modifiers::COMMAND);
        w.frame(vec![]);
        w.click("Shortcuts");
        w.click(&old.label());
        assert_eq!(w.app.st.recording_shortcut.as_ref().map(|r| r.action), Some(Action::NewTask));
        w.key(Key::T, Modifiers::COMMAND | Modifiers::ALT);
        assert!(w.app.st.recording_shortcut.is_none());
        assert_eq!(w.app.st.settings.shortcuts[Action::NewTask.id()], ["Cmd+Alt+T"]);
        assert_eq!(w.app.st.keymap.keys(Action::NewTask), [new]);
        assert!(visible(&w, &new.label()));
        w.key(Key::Comma, Modifiers::COMMAND);
        assert!(!w.app.st.show_settings);

        // The old keys do nothing now; the new ones focus quick add.
        w.key(Key::N, Modifiers::COMMAND);
        assert!(!w.ctx.memory(|m| m.has_focus(quick_add)));
        assert!(visible(&w, &format!("Press {} to add a task", new.label())), "hints follow the change");
        // F1 opens Settings > Shortcuts, which shows the new keys.
        w.key(Key::F1, Modifiers::NONE);
        w.frame(vec![]);
        assert!(w.app.st.show_settings && w.app.st.settings_tab == crate::settings_ui::SettingsTab::Shortcuts);
        assert!(visible(&w, &new.label()) && !visible(&w, &old.label()));
        w.key(Key::Escape, Modifiers::NONE);
        assert!(!w.app.st.show_settings);
        w.key(Key::T, Modifiers::COMMAND | Modifiers::ALT);
        assert!(w.ctx.memory(|m| m.has_focus(quick_add)));

        // Saved, and still in effect after reopening.
        std::thread::sleep(SETTINGS_SAVE + Duration::from_millis(150));
        w.frame(vec![]);
        let saved = std::fs::read_to_string(root.join("Settings/settings.json")).unwrap();
        assert!(saved.contains("\"new_task\"") && saved.contains("Cmd+Alt+T"), "{saved}");
        drop(w);
        let mut w = Window::open(&root);
        w.frame(vec![]);
        w.frame(vec![]);
        w.key(Key::N, Modifiers::COMMAND);
        assert!(!w.ctx.memory(|m| m.has_focus(quick_add)));
        w.key(Key::T, Modifiers::COMMAND | Modifiers::ALT);
        assert!(w.ctx.memory(|m| m.has_focus(quick_add)), "the changed shortcut survives a restart");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_same_keys_search_the_app_and_link_in_the_editor_and_follow_changes() {
        let root = std::env::temp_dir().join(format!("magnetite-shared-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        w.frame(vec![]);
        w.frame(vec![]);
        // While typing in a note, Cmd/Ctrl+K edits a link.
        w.key(Key::N, Modifiers::COMMAND | Modifiers::SHIFT);
        w.frame(vec![Event::Text("Lecture ".into())]);
        w.key(Key::K, Modifiers::COMMAND);
        w.frame(vec![]);
        assert!(visible(&w, "Web address or note name"), "the link editor opens");
        assert_eq!(w.app.st.open_note.as_ref().unwrap().text, "Lecture ");
        assert!(!w.app.st.palette.open);
        // Elsewhere it searches.
        w.key(Key::T, Modifiers::COMMAND | Modifiers::SHIFT);
        w.key(Key::K, Modifiers::COMMAND);
        assert!(w.app.st.palette.open);
        w.key(Key::K, Modifiers::COMMAND);
        assert!(!w.app.st.palette.open);

        // Move Insert link to Cmd/Ctrl+L: then Cmd/Ctrl+K searches even while
        // typing (here in Markdown source, which inserts the link's markup).
        w.app.st.settings.shortcuts.insert("insert_link".into(), vec!["Cmd+L".into()]);
        w.app.st.settings.editor_markdown = true;
        w.key(Key::N, Modifiers::COMMAND | Modifiers::SHIFT);
        w.frame(vec![Event::Text("Lab ".into())]);
        w.key(Key::L, Modifiers::COMMAND);
        assert_eq!(w.app.st.open_note.as_ref().unwrap().text, "Lab [](url)");
        w.key(Key::K, Modifiers::COMMAND);
        assert!(w.app.st.palette.open);
        assert_eq!(w.app.st.open_note.as_ref().unwrap().text, "Lab [](url)");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_shortcut_on_a_plain_letter_leaves_its_letter_out_of_the_new_note() {
        let root = std::env::temp_dir().join(format!("magnetite-letter-shortcut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        w.app.st.settings.shortcuts.insert("new_note".into(), vec!["N".into()]);
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(w.ctx.memory(|m| m.focused().is_none()));
        // Pressing N reports the key and the text it typed in the same frame.
        let n = |pressed| Event::Key { key: Key::N, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
        w.frame(vec![n(true), Event::Text("n".into())]);
        w.frame(vec![n(false)]);
        w.frame(vec![]);
        w.frame(vec![Event::Text("Cell".into())]);
        assert_eq!(w.app.st.open_note.as_ref().expect("N made a note").text, "Cell");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_tasks_only_setup_ignores_note_shortcuts() {
        let root = std::env::temp_dir().join(format!("magnetite-tasks-only-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        w.app.st.settings.notes_section = false;
        w.app.st.section = Section::Notes;
        w.frame(vec![]);
        w.frame(vec![]);
        assert_eq!(w.app.st.section, Section::Tasks);
        assert!(!visible(&w, "Notes"));
        assert!(w.ctx.memory(|m| m.focused().is_none()));
        w.key(Key::N, Modifiers::COMMAND | Modifiers::SHIFT);
        assert!(w.ctx.memory(|m| m.focused().is_none()), "Shift+N must not focus quick add");
        w.key(Key::N, Modifiers::COMMAND);
        assert!(w.ctx.memory(|m| m.focused().is_some()), "plain Cmd/Ctrl+N must focus quick add");
        w.key(Key::E, Modifiers::COMMAND | Modifiers::SHIFT);
        w.frame(vec![]);
        assert_eq!(w.app.st.section, Section::Tasks);
        assert!(w.app.st.open_note.is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_tasks_sidebar_follows_the_chosen_order_and_visibility() {
        use crate::customize::{SidebarLayout, TaskNav};
        let root = std::env::temp_dir().join(format!("magnetite-sidebar-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        let inbox = w.app.st.store.inbox_id();
        let id = w.app.st.store.add_task(inbox, "Quiz");
        w.app.st.store.task_mut(id).unwrap().tags = vec!["exam".into()];
        let mut items = SidebarLayout::default().items::<TaskNav>();
        let tags = items.iter().position(|(i, _)| *i == TaskNav::Tags).unwrap();
        let tags = items.remove(tags);
        items.insert(0, tags); // Tags first
        items.iter_mut().find(|(i, _)| *i == TaskNav::Smart(Smart::Upcoming)).unwrap().1 = false;
        w.app.st.settings.task_sidebar = SidebarLayout::from_items(&items);
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(!visible(&w, "Next 7 days"));
        let y = |w: &Window, text: &str| super::layout_tests::label_center(w.last.as_ref().unwrap(), text).y;
        assert!(y(&w, "Tags") < y(&w, "All tasks"));
        assert!(y(&w, "All tasks") < y(&w, "Lists"));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Tag tasks, change a tag everywhere, filter by it, quit and reopen.
    #[test]
    fn tags_are_added_changed_and_filtered_in_the_window() {
        let root = std::env::temp_dir().join(format!("magnetite-tags-window-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        let inbox = w.app.st.store.inbox_id();
        w.app.st.selection = Selection::List(inbox);
        let [quiz, sheet] = ["Quiz", "Sheet"].map(|title| w.app.st.store.add_task(inbox, title));
        w.app.st.store.task_mut(quiz).unwrap().tags = vec!["test".into()];
        w.frame(vec![]);
        w.frame(vec![]);
        let at = |w: &Window, text: &str| super::layout_tests::label_center(w.last.as_ref().unwrap(), text);
        let right_click = |w: &mut Window, pos: Pos2| {
            for pressed in [true, false] {
                let button = Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed, modifiers: Modifiers::NONE };
                w.frame(vec![Event::PointerMoved(pos), button]);
            }
            w.frame(vec![]);
            w.frame(vec![]);
        };

        // Drop a task on the tag in the sidebar; dropping it again adds nothing.
        for _ in 0..2 {
            let (task, tag) = (at(&w, "Sheet"), at(&w, "test"));
            w.drag(task, tag);
        }
        assert_eq!(w.app.st.store.task(sheet).unwrap().tags, ["test"]);

        // Rename it from the sidebar.
        let tag = at(&w, "test");
        right_click(&mut w, tag);
        w.click_text("Rename\u{2026}");
        w.frame(vec![]);
        w.key(Key::A, Modifiers::COMMAND);
        w.type_task("exam");
        assert_eq!(w.app.st.store.all_tags(), ["exam"]);

        // Untick it in a task's menu, which stays open.
        let task = at(&w, "Sheet");
        right_click(&mut w, task);
        // Menus are drawn last, over the sidebar's caption and the labels in the list.
        let on_menu = |w: &Window, text: &str| {
            let texts = w.last.as_ref().unwrap().shapes.iter().rev().filter_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == text => Some(t.visual_bounding_rect().center()),
                _ => None,
            });
            texts.into_iter().next().unwrap()
        };
        let submenu = on_menu(&w, "Tags");
        w.frame(vec![Event::PointerMoved(submenu)]);
        w.press(submenu, true);
        w.press(submenu, false);
        for _ in 0..4 {
            w.frame(vec![]);
        }
        let tagged = |w: &Window| w.app.st.store.task(sheet).unwrap().has_tag("exam");
        let tick = on_menu(&w, "#exam");
        for ticked in [false, true, false] {
            w.frame(vec![Event::PointerMoved(tick)]);
            w.press(tick, true);
            w.press(tick, false);
            w.frame(vec![]);
            assert_eq!(tagged(&w), ticked);
        }
        w.key(Key::Escape, Modifiers::NONE);
        w.key(Key::Escape, Modifiers::NONE);

        // Filter by it.
        w.app.st.filter.toggle_tag("exam");
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(w.shows("Quiz") && !w.shows("Sheet"));
        w.app.st.filter.clear();
        w.app.st.store.set_tag_color("exam", Some([1, 2, 3]));
        w.key(Key::S, Modifiers::COMMAND);
        drop(w);

        let reopened = Window::open(&root);
        let store = &reopened.app.st.store;
        assert_eq!(store.task(quiz).unwrap().tags, ["exam"]);
        assert!(store.task(sheet).unwrap().tags.is_empty());
        assert_eq!(store.tag_color("Exam"), [1, 2, 3]);
        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn busy_week_keeps_headers_all_day_rows_and_hours_aligned_when_resized() {
        let root = std::env::temp_dir().join(format!("magnetite-calendar-columns-{}", std::process::id()));
        let mut w = Window::open(&root);
        w.app.st.section = Section::Calendar;
        w.app.st.settings.calendar_view = model::CalendarView::Week;
        w.app.st.settings.calendar_weekends = true;
        let today = w.app.st.today;
        let inbox = w.app.st.store.inbox_id();
        for _ in 0..12 {
            let id = w.app.st.store.add_task(inbox, "All day");
            w.app.st.store.task_mut(id).unwrap().due = Some(today);
        }
        for (width, height) in [(1180.0, 760.0), (560.0, 380.0), (820.0, 600.0)] {
            let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(width, height));
            for _ in 0..3 {
                let raw = RawInput { screen_rect: Some(screen), focused: true, ..Default::default() };
                let _ = w.ctx.run_ui(raw, |ui| w.app.ui(ui, &mut w.frame));
            }
            for day in 0..7usize {
                let header = w.rect(Id::new(("magnetite.tg.hdr", day)));
                let strip = w.rect(Id::new(("magnetite.tg.strip", day)));
                let hours = w.rect(Id::new(("magnetite.tg.col", day)));
                assert_eq!(header.x_range(), strip.x_range());
                assert_eq!(header.x_range(), hours.x_range());
                assert_eq!(header.bottom(), strip.top());
                assert!(hours.height() >= 79.0 && hours.bottom() < height);
            }
        }
        drop(w);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn long_all_day_lists_scroll_without_moving_the_hours() {
        let root = std::env::temp_dir().join(format!("magnetite-all-day-{}", std::process::id()));
        let mut w = Window::open(&root);
        w.app.st.section = Section::Calendar;
        w.app.st.settings.calendar_view = model::CalendarView::Day;
        let today = w.app.st.today;
        let inbox = w.app.st.store.inbox_id();
        let mut chips = Vec::new();
        for i in 0..24 {
            let id = w.app.st.store.add_task(inbox, &format!("Task {i}"));
            w.app.st.store.task_mut(id).unwrap().due = Some(today);
            chips.push(Id::new(("cal_chip", id, false, Some(today))));
        }
        for _ in 0..3 {
            w.frame(vec![]);
        }
        let strip = w.rect(Id::new(("magnetite.tg.strip", 0usize)));
        let hours = Id::new(("magnetite.tg.col", 0usize));
        let top = w.ctx.read_response(hours).unwrap().rect.top();
        let visible = |w: &Window| chips.iter().filter(|id| {
            w.ctx.read_response(**id).is_some_and(|r| r.interact_rect.is_positive() && strip.contains(r.rect.center()))
        }).copied().collect::<Vec<_>>();
        let before = visible(&w);
        assert!(!before.is_empty() && before.len() < chips.len());
        w.frame(vec![
            Event::PointerMoved(strip.center()),
            Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, -1000.0), phase: egui::TouchPhase::Move, modifiers: Modifiers::NONE },
        ]);
        for _ in 0..10 {
            w.frame(vec![]);
        }
        let after = visible(&w);
        assert!(!after.is_empty() && after.iter().all(|id| !before.contains(id)));
        assert_eq!(w.ctx.read_response(hours).unwrap().rect.top(), top);
        drop(w);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Enter a class, move it, reschedule an assignment, quit and reopen:
    /// the class keeps its new times and repeat, the task its new deadline.
    #[test]
    fn a_class_and_a_deadline_keep_their_new_times_after_reopening() {
        use crate::views::calendar::week_start;
        let root = std::env::temp_dir().join(format!("magnetite-calendar-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        w.app.st.settings.calendar_view = model::CalendarView::Week;
        w.frame(vec![]);
        w.key(Key::D, Modifiers::COMMAND | Modifiers::SHIFT);
        assert_eq!(w.app.st.section, Section::Calendar);
        w.frame(vec![]);

        // Enter opens the new-event popup; one line describes the class.
        w.key(Key::Enter, Modifiers::NONE);
        w.frame(vec![Event::Text("Biology 101 9-10:15am every mon wed".into())]);
        w.key(Key::Enter, Modifiers::NONE);
        let class = w.app.st.events.events.iter().find(|e| e.title == "Biology 101").expect("the class was added").clone();
        assert_eq!((class.start.time(), class.end.time()), (NaiveTime::from_hms_opt(9, 0, 0).unwrap(), NaiveTime::from_hms_opt(10, 15, 0).unwrap()));
        assert_eq!(class.repeat.map(|r| r.weekdays), Some(0b101));
        let first = class.start.date();

        // An assignment due at 5pm on the day of the first class.
        let inbox = w.app.st.store.inbox_id();
        let task = w.app.st.store.add_task(inbox, "Lab report");
        let t = w.app.st.store.task_mut(task).unwrap();
        t.due = Some(first);
        t.due_time = NaiveTime::from_hms_opt(17, 0, 0);

        // Show the week of the first class.
        if week_start(first, true) != week_start(model::today(), true) {
            w.key(Key::PageDown, Modifiers::NONE);
        }
        w.frame(vec![]);
        w.frame(vec![]);
        let day = (first - week_start(first, true)).num_days() as usize;
        let col_w = w.rect(Id::new(("magnetite.tg.hdr", 1usize))).left() - w.rect(Id::new(("magnetite.tg.hdr", 0usize))).left();
        let hour = w.app.st.settings.calendar_hour_height;

        // Drag the class two hours later; it repeats, so move every class.
        let block = w.rect(Id::new(("magnetite.tg.event", class.id, class.start, day)));
        w.drag(block.center(), block.center() + egui::vec2(0.0, 2.0 * hour));
        assert!(w.app.st.cal.scope_prompt.is_some(), "a repeating class asks which classes move");
        w.click_text("All events");
        let moved = w.app.st.events.event(class.id).unwrap();
        assert_eq!((moved.start, moved.end), (class.start + chrono::Duration::hours(2), class.end + chrono::Duration::hours(2)));

        // Drag the deadline to the next day, two hours earlier (3pm).
        w.frame(vec![]);
        let marker = w.rect(Id::new(("magnetite.tg.task", task)));
        let grab = egui::pos2(marker.center().x, marker.top() + 3.0);
        w.drag(grab, grab + egui::vec2(col_w, -2.0 * hour));
        let t = w.app.st.store.task(task).unwrap();
        assert_eq!((t.due, t.due_time), (first.succ_opt(), NaiveTime::from_hms_opt(15, 0, 0)));

        w.key(Key::S, Modifiers::COMMAND);
        drop(w);
        let reopened = Window::open(&root);
        let class_back = reopened.app.st.events.events.iter().find(|e| e.title == "Biology 101").expect("the class was saved");
        assert_eq!((class_back.start, class_back.end), (class.start + chrono::Duration::hours(2), class.end + chrono::Duration::hours(2)));
        assert_eq!(class_back.repeat, class.repeat);
        let task_back = reopened.app.st.store.tasks.iter().find(|t| t.title == "Lab report").expect("the task was saved");
        assert_eq!((task_back.due, task_back.due_time), (first.succ_opt(), NaiveTime::from_hms_opt(15, 0, 0)));
        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn details_stay_open_while_tasks_are_created() {
        let root = std::env::temp_dir().join(format!("magnetite-new-details-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        let quick_add = Id::new("tempo.quick_add");
        let close = Id::new(views::detail::CLOSE_ID);
        let old = w.app.st.store.add_task(w.app.st.store.inbox_id(), "Older task");
        w.app.st.selection = Selection::Smart(Smart::All);
        w.frame(vec![]);
        w.key(Key::N, Modifiers::COMMAND);
        assert!(w.ctx.read_response(close).is_none(), "nothing to show before typing");

        // Typing opens the details; a click there and Enter need no way back to the box.
        w.frame(vec![Event::Text("Essay fri".into())]);
        assert!(w.repaints());
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(w.ctx.memory(|m| m.has_focus(quick_add)));
        // An autosave finishing just now asks for a frame of its own.
        let rests = (0..20).any(|_| {
            w.frame(vec![]);
            !w.repaints()
        });
        assert!(rests, "the open draft costs nothing while nobody types");
        let draft = &w.app.st.new_task.as_ref().unwrap().task;
        assert_eq!((draft.reminder, draft.auto_reminder), (None, None), "the automatic reminder is only shown");
        w.click_text("Urgent");
        w.click_text("High");
        assert_eq!(w.app.st.store.tasks.len(), 1, "not added yet");
        w.key(Key::Enter, Modifiers::NONE);
        let essay = w.app.st.selected_task.expect("details stay open on the new task");
        let t = w.app.st.store.task(essay).unwrap();
        assert_eq!((t.title.as_str(), t.priority, t.urgent), ("Essay", model::Priority::High, Some(true)));
        assert!(t.due.is_some());
        assert!(w.app.st.quick_add_text.is_empty());

        // Straight on to the next one, by keyboard alone.
        w.type_task("Buy milk");
        w.frame(vec![]);
        assert!(w.ctx.memory(|m| m.has_focus(quick_add)));
        assert_eq!(w.app.st.store.task(w.app.st.selected_task.unwrap()).unwrap().title, "Buy milk");

        // While typing, no other task is selected, so its shortcuts can't reach one that isn't shown.
        w.frame(vec![Event::Text("Third".into())]);
        w.frame(vec![]);
        assert_eq!(w.app.st.selected_task, None);
        // A task opened from the list takes over the panel, and the box brings the new one back.
        w.click_text("Older task");
        assert_eq!(w.app.st.selected_task, Some(old));
        w.click_text("Third");
        w.key(Key::End, Modifiers::NONE);
        w.frame(vec![Event::Text(" one".into())]);
        w.frame(vec![]);
        assert_eq!(w.app.st.selected_task, None);
        assert!(crate::quickadd::draft::shown(&w.app.st));
        // Closing the panel keeps the text, and Enter adds it without opening it again.
        let x = w.rect(close).center();
        w.press(x, true);
        w.press(x, false);
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(w.ctx.read_response(close).is_none());
        assert_eq!(w.app.st.quick_add_text, "Third one");
        w.app.st.focus_quick_add = true;
        w.frame(vec![]);
        w.key(Key::Enter, Modifiers::NONE);
        assert_eq!((w.app.st.store.tasks.len(), w.app.st.selected_task), (4, None));

        // Escape in the box drops the text and the panel with it.
        w.frame(vec![Event::Text("Never mind".into())]);
        w.frame(vec![]);
        assert!(crate::quickadd::draft::shown(&w.app.st));
        w.key(Key::Escape, Modifiers::NONE);
        w.frame(vec![]);
        assert!(w.app.st.new_task.is_none() && w.ctx.read_response(close).is_none());
        assert_eq!(w.app.st.store.tasks.len(), 4);

        // In the calendar the details move the day panel; its field keeps the cursor.
        w.app.st.settings.view = ViewMode::Calendar;
        w.app.st.toasts.clear(); // they cover the field
        w.frame(vec![]);
        w.frame(vec![]);
        let field = Id::new(views::calendar::DAY_FIELD_ID);
        let before = w.rect(field);
        w.press(before.center(), true);
        w.press(before.center(), false);
        w.type_task("Lab report");
        w.frame(vec![]);
        w.frame(vec![]);
        assert_ne!(w.rect(field), before);
        w.type_task("Field notes");
        w.frame(vec![]);
        assert_eq!(w.app.st.store.task(w.app.st.selected_task.unwrap()).unwrap().title, "Field notes");
        assert_eq!(w.app.st.store.tasks.len(), 6);

        // Not when the details would leave no room for the panel being typed in.
        w.app.st.selected_task = None;
        w.app.st.toasts.clear();
        w.size.y = 560.0;
        w.frame(vec![]);
        w.frame(vec![]);
        let before = w.rect(field);
        w.press(before.center(), true);
        w.press(before.center(), false);
        w.type_task("Slides");
        w.frame(vec![]);
        w.frame(vec![]);
        assert_eq!((w.app.st.store.tasks.len(), w.app.st.selected_task), (7, None));
        assert_eq!(w.rect(field), before);
        w.size.y = 790.0;

        // Emptying the box by hand keeps details set in the panel; Escape drops them too.
        w.app.st.settings.view = ViewMode::List;
        w.app.st.focus_quick_add = true;
        w.frame(vec![]);
        w.frame(vec![Event::Text("X".into())]);
        w.frame(vec![]);
        w.click_text("Urgent");
        w.app.st.focus_quick_add = true;
        w.frame(vec![]);
        w.key(Key::Backspace, Modifiers::NONE);
        w.frame(vec![]);
        assert!(w.app.st.quick_add_text.is_empty() && w.ctx.read_response(close).is_some());
        assert_eq!(w.app.st.new_task.as_ref().unwrap().task.urgent, Some(true));
        w.key(Key::Escape, Modifiers::NONE);
        w.frame(vec![]);
        assert!(w.app.st.new_task.is_none() && w.ctx.read_response(close).is_none());

        // Closing the window adds what was set by hand rather than losing it.
        w.app.st.focus_quick_add = true;
        w.frame(vec![]);
        w.frame(vec![Event::Text("Lab".into())]);
        w.frame(vec![]);
        w.click_text("Urgent");
        w.close_with(vec![]);
        assert_eq!((w.app.st.store.tasks.len(), w.app.st.store.tasks[7].urgent), (8, Some(true)));
        drop(w);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn typed_tasks_reach_disk_and_survive_a_restart() {
        let root = std::env::temp_dir().join(format!("magnetite-entry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut window = Window::open(&root);
        window.frame(vec![]);
        window.frame(vec![]);

        // Cmd/Ctrl+N focuses the entry bar; Enter adds and keeps the cursor there for the next task.
        window.key(Key::N, Modifiers::COMMAND);
        window.type_task("Geology quiz today 5pm !high #science every week");
        window.type_task("Read chapter 4 tomorrow");
        assert!(window.ctx.memory(|m| m.has_focus(Id::new("tempo.quick_add"))));
        assert!(window.app.st.quick_add_text.is_empty());

        // The next frame after the autosave interval writes the file.
        std::thread::sleep(Duration::from_secs_f32(window.app.st.settings.autosave_secs) + Duration::from_millis(150));
        window.frame(vec![]);
        assert!(!window.app.st.store.dirty);
        let on_disk = std::fs::read_to_string(root.join("Tasks/tasks.json")).unwrap();
        assert!(on_disk.contains("Geology quiz") && on_disk.contains("Read chapter 4"));
        drop(window);

        let reopened = Window::open(&root);
        let store = &reopened.app.st.store;
        let find = |title: &str| store.tasks.iter().find(|t| t.title == title).unwrap_or_else(|| panic!("{title:?} was not saved"));
        let today = model::today();
        let quiz = find("Geology quiz");
        assert_eq!(quiz.due, Some(today));
        assert_eq!(quiz.due_time, NaiveTime::from_hms_opt(17, 0, 0));
        assert_eq!(quiz.priority, Priority::High);
        assert_eq!(quiz.tags, ["science"]);
        let repeat = quiz.recurrence.as_ref().expect("weekly repeat was not saved");
        assert_eq!((repeat.every, repeat.unit), (1, RecurUnit::Week));
        assert_eq!(find("Read chapter 4").due, today.succ_opt());
        assert_eq!(store.tasks.len(), 2);
        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Frames until `done`, for work on other threads.
    fn until(w: &mut Window, done: impl Fn(&Window) -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !done(w) {
            assert!(std::time::Instant::now() < deadline, "still waiting; toasts: {:?}", w.app.st.toasts.iter().map(|t| &t.text).collect::<Vec<_>>());
            w.frame(vec![]);
            std::thread::sleep(Duration::from_millis(5));
        }
        w.frame(vec![]);
    }

    fn drawing_items(w: &Window) -> usize {
        w.app.st.notes_ui.drawing.as_ref().and_then(|d| d.canvas.as_ref()).map_or(0, |c| c.board.drawing().items.len())
    }

    fn with_open_note(name: &str, text: &str) -> (PathBuf, Window) {
        let root = std::env::temp_dir().join(format!("magnetite-drawing-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut w = Window::open(&root);
        w.app.st.notes.write("Bio/Cells.md", text).unwrap();
        w.app.st.notes.scan();
        assert!(w.app.st.open_note("Bio/Cells.md"));
        w.frame(vec![]);
        w.frame(vec![]);
        (root, w)
    }

    fn open_canvas(w: &mut Window) {
        w.app.st.notes_ui.request_drawing = true;
        until(w, |w| w.app.st.notes_ui.drawing.is_some());
    }

    #[test]
    fn a_drawing_goes_into_the_note_and_stays_editable() {
        let (root, mut w) = with_open_note("edit", "Cells\n");
        open_canvas(&mut w);
        let (a, b) = (egui::pos2(500.0, 350.0), egui::pos2(640.0, 460.0));
        w.drag(a, b);
        w.key(Key::R, Modifiers::NONE);
        w.drag(a, b);
        assert_eq!(drawing_items(&w), 2);
        w.key(Key::Enter, Modifiers::COMMAND);
        until(&mut w, |w| w.app.st.notes_ui.drawing.is_none());
        until(&mut w, |w| w.note_text().contains("](Cells.assets/Drawing.png)"));
        let width: u32 = w.note_text().split("Drawing|").nth(1).and_then(|t| t.split(']').next()).unwrap().parse().unwrap();
        assert!(width > 100 && width < 400, "{width}");
        assert!(!w.app.st.storage.drawing_path().exists());
        let file = root.join("Notes database/Bio/Cells.assets/Drawing.png");
        // An ordinary picture, twice as fine as it shows.
        assert_eq!(image::open(&file).unwrap().width(), width * 2);
        assert_eq!(std::fs::read_dir(root.join("Notes database/.incoming")).map_or(0, Iterator::count), 0);

        // Opened again, changed, and saved in place.
        let text = w.note_text().to_owned();
        let relink = || crate::notes::images::view::Relink { dest: "Cells.assets/Drawing.png".into(), near: 6, mark: None };
        let edit = |w: &mut Window, file: &std::path::Path| {
            crate::notes::drawing::session::edit(&w.ctx.clone(), &mut w.app.st, relink(), file.to_path_buf());
            until(w, |w| w.app.st.notes_ui.drawing.as_ref().is_some_and(|d| d.canvas.is_some()));
        };
        edit(&mut w, &file);
        assert_eq!(drawing_items(&w), 2);
        w.key(Key::Num0, Modifiers::NONE);
        w.key(Key::L, Modifiers::NONE);
        w.drag(egui::pos2(300.0, 400.0), egui::pos2(900.0, 400.0));
        assert_eq!(drawing_items(&w), 3);
        w.key(Key::Enter, Modifiers::COMMAND);
        until(&mut w, |w| w.app.st.notes_ui.drawing.is_none());
        w.frame(vec![]);
        assert_eq!(w.note_text().matches("Drawing.png").count(), 1);
        assert_ne!(w.note_text(), text, "it is wider now, and shows wider");
        let read = |file: &std::path::Path| crate::notes::drawing::file::read(&std::fs::read(file).unwrap()).unwrap().unwrap().drawing.items.len();
        assert_eq!(read(&file), 3);

        // Changed by another program while it was open: that file stays,
        // and the drawing becomes a picture of its own.
        edit(&mut w, &file);
        std::fs::write(&file, crate::notes::images::test_png(7)).unwrap();
        w.key(Key::L, Modifiers::NONE);
        w.drag(egui::pos2(300.0, 420.0), egui::pos2(900.0, 420.0));
        w.key(Key::Enter, Modifiers::COMMAND);
        until(&mut w, |w| w.note_text().contains("Drawing%202.png") || w.note_text().contains("Drawing 2.png"));
        assert_eq!(std::fs::read(&file).unwrap(), crate::notes::images::test_png(7));
        assert_eq!(read(&file.with_file_name("Drawing 2.png")), 4);
        drop(w);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_drawing_with_text_beside_it_opens_with_a_double_click_and_keeps_its_side() {
        let (root, mut w) = with_open_note("beside", "Cells\nMore text\n");
        w.app.st.settings.image_place = crate::model::ImagePlace::Left;
        open_canvas(&mut w);
        w.drag(egui::pos2(500.0, 350.0), egui::pos2(640.0, 460.0));
        w.key(Key::Enter, Modifiers::COMMAND);
        until(&mut w, |w| w.app.st.notes_ui.drawing.is_none());
        until(&mut w, |w| w.note_text().contains("](Cells.assets/Drawing.png)"));
        let width = |w: &Window| w.note_text().split("Drawing|left|").nth(1).and_then(|t| t.split(']').next()).and_then(|t| t.parse::<f32>().ok());
        let was = width(&w).unwrap_or_else(|| panic!("{}", w.note_text()));
        let shown = |w: &Window| {
            let shapes = &w.last.as_ref()?.shapes;
            shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.brush.is_some() && (r.rect.width() - was).abs() < 1.0 => Some(r.rect),
                _ => None,
            })
        };
        until(&mut w, |w| shown(w).is_some());
        let at = shown(&w).unwrap().center();
        w.frame(vec![Event::PointerMoved(at)]);
        for _ in 0..2 {
            for pressed in [true, false] {
                w.frame(vec![Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE }]);
            }
        }
        until(&mut w, |w| w.app.st.notes_ui.drawing.as_ref().is_some_and(|d| d.canvas.is_some()));
        assert_eq!(drawing_items(&w), 1);
        w.key(Key::Num0, Modifiers::NONE);
        w.key(Key::L, Modifiers::NONE);
        w.drag(egui::pos2(300.0, 400.0), egui::pos2(900.0, 400.0));
        w.key(Key::Enter, Modifiers::COMMAND);
        until(&mut w, |w| w.app.st.notes_ui.drawing.is_none());
        w.frame(vec![]);
        assert!(width(&w).is_some_and(|now| now > was), "wider, and still at the left: {}", w.note_text());
        drop(w);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_unfinished_drawing_is_back_after_a_restart() {
        let (root, mut w) = with_open_note("draft", "Cells\n");
        open_canvas(&mut w);
        w.drag(egui::pos2(500.0, 350.0), egui::pos2(640.0, 460.0));
        assert!(w.app.st.save_all() && w.app.st.storage.drawing_path().is_file());
        drop(w);
        let mut w = Window::open(&root);
        until(&mut w, |w| w.app.st.notes_ui.drawing.is_some());
        assert_eq!((drawing_items(&w), w.note_text()), (1, "Cells\n"));
        // Escape asks before anything is lost.
        w.key(Key::Escape, Modifiers::NONE);
        assert!(w.shows("Discard this drawing?"));
        w.click_text("Keep drawing");
        w.key(Key::Enter, Modifiers::COMMAND);
        until(&mut w, |w| w.note_text().contains("Drawing.png"));
        assert!(w.app.st.notes_ui.drawing.is_none() && !w.app.st.storage.drawing_path().exists());
        // One that can't be read is kept aside, and not tried again.
        std::fs::write(w.app.st.storage.drawing_path(), "{}\n{broken").unwrap();
        drop(w);
        let mut w = Window::open(&root);
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(w.app.st.notes_ui.drawing.is_none() && !w.app.st.storage.drawing_path().exists());
        assert!(root.join("Settings/drawing-draft.unopened-1.json").is_file());
        drop(w);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn drawing_in(root: &std::path::Path, name: &str) -> crate::notes::drawing::Drawing {
        let file = root.join("Notes database/Bio/Cells.assets").join(name);
        crate::notes::drawing::file::read(&std::fs::read(file).unwrap()).unwrap().unwrap().drawing
    }

    #[test]
    fn text_still_being_written_is_not_lost() {
        let (root, mut w) = with_open_note("typing", "Cells\n");
        open_canvas(&mut w);
        w.key(Key::T, Modifiers::NONE);
        w.press(egui::pos2(500.0, 350.0), true);
        w.press(egui::pos2(500.0, 350.0), false);
        w.frame(vec![]);
        w.frame(vec![Event::Text("Wall".into())]);
        assert_eq!(drawing_items(&w), 0, "still in its box");
        let draft = |w: &Window| std::fs::read_to_string(w.app.st.storage.drawing_path()).unwrap_or_default();
        assert!(w.app.st.save_all() && draft(&w).contains("Wall"));
        // So Cancel asks first.
        assert!(w.app.st.notes_ui.drawing.as_ref().unwrap().changed());
        drop(w);
        let mut w = Window::open(&root);
        until(&mut w, |w| w.app.st.notes_ui.drawing.is_some());
        assert_eq!(drawing_items(&w), 1);
        // Turned off, it waits; turned on, it is back.
        assert!(w.app.st.save_all());
        w.app.st.settings.drawing.on = false;
        w.app.st.settings_dirty = true;
        assert!(w.app.st.save_all());
        drop(w);
        let mut w = Window::open(&root);
        for _ in 0..5 {
            w.frame(vec![]);
        }
        assert!(w.app.st.notes_ui.drawing.is_none() && draft(&w).contains("Wall"));
        w.app.st.settings.drawing.on = true;
        until(&mut w, |w| w.app.st.notes_ui.drawing.is_some());
        drop(w);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_drawing_stays_with_its_note_when_another_document_is_dropped() {
        let (root, mut w) = with_open_note("drop", "Cells\n");
        let other = root.join("Notes database/Bio/Plants.md");
        std::fs::write(&other, "Plants\n").unwrap();
        open_canvas(&mut w);
        w.drag(egui::pos2(500.0, 350.0), egui::pos2(640.0, 460.0));
        w.drop_files(&[&other]);
        w.app.st.notes_ui.request_note = Some("Bio/Plants.md".into());
        w.frame(vec![]);
        w.frame(vec![]);
        assert_eq!(w.note_text(), "Cells\n");
        w.key(Key::Enter, Modifiers::COMMAND);
        until(&mut w, |w| w.app.st.notes_ui.drawing.is_none());
        until(&mut w, |w| w.note_text() == "Plants\n");
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "Plants\n");
        assert!(std::fs::read_to_string(other.with_file_name("Cells.md")).unwrap().contains("Drawing.png"));
        drop(w);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_drawing_whose_link_went_is_added_again_and_never_takes_anothers_place() {
        let (root, mut w) = with_open_note("gone", "Cells\n");
        open_canvas(&mut w);
        w.drag(egui::pos2(500.0, 350.0), egui::pos2(640.0, 460.0));
        w.key(Key::Enter, Modifiers::COMMAND);
        until(&mut w, |w| w.app.st.notes_ui.drawing.is_none());
        let link = w.note_text().lines().find(|l| l.contains("Drawing.png")).unwrap().to_owned();
        let note = root.join("Notes database/Bio/Cells.md");
        let file = root.join("Notes database/Bio/Cells.assets/Drawing.png");
        // The same picture is twice in the note. The second is opened.
        w.app.st.open_note.as_mut().unwrap().text = format!("one\n\n{link}\n\ntwo\n\n{link}\n");
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(w.app.st.flush_note());
        let text = w.note_text().to_owned();
        let at = text.rfind("](").unwrap() + 2;
        let mark = w.app.st.editor.mark_picture(&text, at..at + "Cells.assets/Drawing.png".len());
        let relink = crate::notes::images::view::Relink { dest: "Cells.assets/Drawing.png".into(), near: text.rfind("![").unwrap(), mark: Some(mark) };
        crate::notes::drawing::session::edit(&w.ctx.clone(), &mut w.app.st, relink, file.clone());
        until(&mut w, |w| w.app.st.notes_ui.drawing.as_ref().is_some_and(|d| d.canvas.is_some()));
        w.drag(egui::pos2(300.0, 420.0), egui::pos2(900.0, 420.0));
        // Another program takes that link out, and changes the picture.
        std::fs::write(&note, format!("one\n\n{link}\n\ntwo\n")).unwrap();
        std::fs::write(&file, crate::notes::images::test_png(7)).unwrap();
        crate::notes::ui::look_again(&mut w.app.st);
        assert_eq!(w.note_text().matches("![").count(), 1);
        w.frame(vec![]);
        w.key(Key::Enter, Modifiers::COMMAND);
        until(&mut w, |w| w.app.st.notes_ui.drawing.is_none());
        let text = w.note_text().to_owned();
        assert!(text.contains(&link), "the first picture stays: {text}");
        assert_eq!(text.matches("![").count(), 2, "{text}");
        assert_eq!(std::fs::read(&file).unwrap(), crate::notes::images::test_png(7));
        assert_eq!(drawing_in(&root, "Drawing 2.png").items.len(), 2);
        assert_eq!(std::fs::read_to_string(&note).unwrap(), text, "the note is saved before the copy goes");
        drop(w);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_drawing_asked_for_is_for_the_note_that_was_open() {
        let (root, mut w) = with_open_note("asked", "Cells\n");
        w.app.st.notes.write("Bio/Other.md", "Other\n").unwrap();
        w.app.st.notes.scan();
        w.app.st.notes_ui.request_graph = true;
        until(&mut w, |w| w.app.st.notes_ui.graph_shown());
        // Another note opens before the canvas could.
        w.app.st.notes_ui.request_drawing = true;
        assert!(w.app.st.open_note("Bio/Other.md"));
        for _ in 0..5 {
            w.frame(vec![]);
        }
        assert!(w.app.st.notes_ui.drawing.is_none() && !w.app.st.notes_ui.request_drawing);
        // From the graph it opens at once, over the note.
        w.app.st.notes_ui.request_graph = true;
        until(&mut w, |w| w.app.st.notes_ui.graph_shown());
        open_canvas(&mut w);
        assert!(!w.app.st.notes_ui.graph_shown());
        drop(w);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_empty_canvas_closes_at_once_and_the_setting_turns_drawing_off() {
        let (root, mut w) = with_open_note("off", "Cells\n");
        open_canvas(&mut w);
        w.key(Key::Escape, Modifiers::NONE);
        until(&mut w, |w| w.app.st.notes_ui.drawing.is_none());
        w.app.st.settings.drawing.on = false;
        w.app.st.notes_ui.request_drawing = true;
        for _ in 0..5 {
            w.frame(vec![]);
        }
        assert!(w.app.st.notes_ui.drawing.is_none() && !w.app.st.notes_ui.request_drawing);
        assert_eq!(w.note_text(), "Cells\n");
        drop(w);
        std::fs::remove_dir_all(root).unwrap();
    }
}
