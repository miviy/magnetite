//! The welcome: sets Magnetite up the first time it opens (where its folder
//! goes, how it looks, which sections it shows) and explains how it works.
//! It runs again from Settings > Data & storage, and its folder step is also the
//! dialog there that moves or changes the folder.
//!
//! Nothing here changes anything on disk. The welcome hands back a
//! `folder::Request`, which the window (`shell`) carries out, and the look
//! chosen, which goes into the folder's settings.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

use eframe::egui::{self, RichText};

use crate::feeds::{self, PickKind, Picked};
use crate::folder::transfer::{Mode, Source};
use crate::folder::{self, Action, Found, Request, Target};
use crate::fonts::{self, Area, Preset};
use crate::icons::{self, Icon};
use crate::model::{FontSettings, Settings, ThemeChoice};
use crate::shortcuts::{Action as Shortcut, Keymap};
use crate::state::AppState;
use crate::storage::{self, Layout};
use crate::textbox::TextBox;
use crate::theme;

/// What the welcome sets: the look, and the sections shown.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub theme: ThemeChoice,
    pub light_theme: String,
    pub dark_theme: String,
    pub theme_colors: BTreeMap<String, BTreeMap<String, String>>,
    pub accent: [u8; 3],
    pub corner_radius: f32,
    pub density: String,
    pub zoom: f32,
    pub fonts: FontSettings,
    pub editor_font_size: f32,
    pub tasks_section: bool,
    pub calendar_section: bool,
    pub notes_section: bool,
}

impl Look {
    pub fn of(s: &Settings) -> Self {
        Self {
            theme: s.theme,
            light_theme: s.light_theme.clone(),
            dark_theme: s.dark_theme.clone(),
            theme_colors: s.theme_colors.clone(),
            accent: s.accent,
            corner_radius: s.corner_radius,
            density: s.density.clone(),
            zoom: s.zoom,
            fonts: s.fonts.clone(),
            editor_font_size: s.editor_font_size,
            tasks_section: s.tasks_section,
            calendar_section: s.calendar_section,
            notes_section: s.notes_section,
        }
    }

    pub fn apply(&self, s: &mut Settings) {
        s.theme = self.theme;
        s.light_theme.clone_from(&self.light_theme);
        s.dark_theme.clone_from(&self.dark_theme);
        s.theme_colors.clone_from(&self.theme_colors);
        s.accent = self.accent;
        s.corner_radius = self.corner_radius;
        s.density.clone_from(&self.density);
        s.zoom = self.zoom;
        s.fonts = self.fonts.clone();
        s.editor_font_size = self.editor_font_size;
        s.tasks_section = self.tasks_section;
        s.calendar_section = self.calendar_section;
        s.notes_section = self.notes_section;
    }
}

/// A change of folder asked for in the app, and the look the welcome chose
/// for the folder that opens (`None` from the folder dialog).
pub struct FolderChange {
    pub request: Request,
    pub look: Option<Look>,
    /// The welcome it came from, to go back to (choices and all) if the
    /// change doesn't happen.
    pub wizard: Option<Box<Wizard>>,
}

/// How the welcome ended.
pub enum Outcome {
    Cancel,
    /// `request` is the folder to set up or change to, if any.
    Finish { look: Box<Look>, request: Option<Request> },
}

// ---------------------------------------------------------------------------
// Choosing the folder
// ---------------------------------------------------------------------------

/// What the folder step looks at.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Checking {
    /// A Magnetite folder chosen as it is.
    Folder(PathBuf),
    /// A place and a name.
    Typed(PathBuf, String),
}

/// Where the Magnetite folder goes and what comes into it: the welcome's
/// folder step, and the dialog that moves or changes the folder.
pub struct FolderStep {
    /// The folder it goes in, as typed or chosen.
    location: String,
    /// The folder chosen with Choose…, exactly, while `location` still
    /// shows it: shown text can't hold every name (a trailing space, say).
    picked: Option<(String, PathBuf)>,
    /// A Magnetite folder chosen with Choose…, exactly, while `location`
    /// and `name` still show it.
    picked_folder: Option<(String, String, PathBuf)>,
    name: String,
    /// The folder in use, when changing it.
    current: Option<PathBuf>,
    /// How the folder in use, and the one in `checked`, spell their folders.
    layouts: (Layout, Layout),
    /// Data from an earlier version (first run).
    found: Vec<Found>,
    /// Which of `found` comes into the new folder; `None` starts it empty.
    bring: Option<usize>,
    mode: Mode,
    /// Changing to a new folder: start it empty, leaving the data where it is.
    start_empty: bool,
    /// `folder::check` of what `checking` gave, and when.
    checked: Option<(Checking, Result<Target, String>, std::time::Instant)>,
    picking: Option<Receiver<Picked>>,
    pick_error: Option<String>,
}

impl FolderStep {
    /// The first run: a new folder in Documents, bringing the data found.
    pub fn first_run(found: Vec<Found>) -> Self {
        let location = folder::default_location().map(|p| shown(&p)).unwrap_or_default();
        // Data in a temporary folder is a test copy: offered, not chosen.
        let bring = found.first().filter(|f| !f.temporary).map(|_| 0);
        Self::new(location, folder::DEFAULT_NAME.to_owned(), None, found, bring)
    }

    /// Changing the folder in use: the same name, beside it to begin with.
    pub fn change(current: PathBuf) -> Self {
        let location = current.parent().map(shown).unwrap_or_default();
        let name = current.file_name().map_or_else(|| folder::DEFAULT_NAME.to_owned(), |n| n.to_string_lossy().into_owned());
        Self::new(location, name, Some(current), Vec::new(), None)
    }

    fn new(location: String, name: String, current: Option<PathBuf>, found: Vec<Found>, bring: Option<usize>) -> Self {
        Self {
            layouts: (current.as_deref().map(Layout::of).unwrap_or_default(), Layout::default()),
            location,
            picked: None,
            picked_folder: None,
            name,
            current,
            found,
            bring,
            mode: Mode::Move,
            start_empty: false,
            checked: None,
            picking: None,
            pick_error: None,
        }
    }

    /// The place as chosen, or as typed.
    fn place(&self) -> PathBuf {
        match &self.picked {
            Some((shown, path)) if *shown == self.location => path.clone(),
            _ => typed_path(&self.location),
        }
    }

    /// What the folder as typed would be: looked at again after a change,
    /// and, while it can't be used, every few seconds the window is drawn
    /// (a drive connected meanwhile, say).
    fn status(&mut self) -> Result<Target, String> {
        let checking = self.checking();
        let stale = self.checked.as_ref().is_none_or(|(c, r, at)| {
            *c != checking || (r.is_err() && at.elapsed() > std::time::Duration::from_secs(2))
        });
        if stale {
            let result = self.target();
            if let Ok(Target::Existing(path)) = &result {
                self.layouts.1 = Layout::of(path);
            }
            self.checked = Some((checking, result, std::time::Instant::now()));
        }
        self.checked.as_ref().map_or_else(|| Err(String::new()), |(_, r, _)| r.clone())
    }

    /// What is checked: a Magnetite folder chosen as it is, or the place and
    /// name as typed (or chosen).
    fn checking(&self) -> Checking {
        match &self.picked_folder {
            Some((location, name, path)) if *location == self.location && *name == self.name => Checking::Folder(path.clone()),
            _ => Checking::Typed(self.place(), self.name.clone()),
        }
    }

    fn target(&self) -> Result<Target, String> {
        match self.checking() {
            Checking::Folder(path) => folder::check_folder(&path, self.current.as_deref()),
            Checking::Typed(place, name) => folder::check(&place, &name, self.current.as_deref()),
        }
    }

    /// What to do, looking at the folder once more.
    pub fn request(&self) -> Result<Request, String> {
        self.request_for(self.target()?)
    }

    /// What to do, as shown: the folder as last looked at.
    fn shown_request(&mut self) -> Result<Request, String> {
        self.status().and_then(|target| self.request_for(target))
    }

    fn request_for(&self, target: Target) -> Result<Request, String> {
        let action = match (&target, &self.current) {
            (Target::New(_), Some(current)) if !self.start_empty => Action::Bring(Source::Folder(current.clone()), self.mode),
            (Target::New(_), Some(_)) => Action::Fresh,
            (Target::New(_), None) => match self.bring.and_then(|i| self.found.get(i)) {
                Some(found) => Action::Bring(Source::Older(found.folder.clone()), self.mode),
                None => Action::Fresh,
            },
            (Target::Existing(_) | Target::Older(_), _) => Action::Use,
        };
        Ok(Request { target, action })
    }

    /// How the folder's folders will be spelled.
    fn layout(&mut self) -> Layout {
        match self.shown_request() {
            Ok(Request { action: Action::Fresh, .. }) => Layout::Capitals,
            Ok(Request { target: Target::Existing(_), .. }) => self.layouts.1,
            Ok(Request { action: Action::Bring(Source::Folder(_), _), .. }) | Err(_) if self.current.is_some() => self.layouts.0,
            Err(_) => Layout::Capitals,
            // From before: as they always were.
            Ok(_) => Layout::Old,
        }
    }

    /// The button that carries out the change.
    fn verb(&mut self) -> &'static str {
        match (self.status(), self.current.is_some()) {
            (Ok(Target::New(_)), true) if self.start_empty => "Start the new folder",
            (Ok(Target::New(_)), true) if self.mode == Mode::Copy => "Copy",
            (Ok(Target::New(_)), true) => "Move",
            (Ok(_), _) => "Switch",
            (Err(_), _) => "Move",
        }
    }

    /// The place was typed in: a folder chosen is no longer what is
    /// meant, even if the text comes back to what it was (two names can
    /// show alike).
    fn location_edited(&mut self) {
        self.picked = None;
        self.picked_folder = None;
    }

    /// The name was typed in: as for the place.
    fn name_edited(&mut self) {
        self.picked_folder = None;
    }

    fn take_pick(&mut self) {
        let Some(picked) = self.picking.as_ref().and_then(|rx| rx.try_recv().ok()) else { return };
        self.picking = None;
        match picked {
            Ok(Some(path)) => {
                // A Magnetite folder (or one from before) picked itself is
                // the folder, not the place for a new one.
                let is_one = matches!(folder::kind(&path), Ok(folder::Kind::Magnetite | folder::Kind::Older));
                self.picked_folder = None;
                let place = match (is_one, path.parent(), path.file_name()) {
                    (true, Some(parent), Some(name)) => {
                        self.name = name.to_string_lossy().into_owned();
                        let place = parent.to_path_buf();
                        self.picked_folder = Some((shown(&place), self.name.clone(), path.clone()));
                        place
                    }
                    _ => path,
                };
                self.location = shown(&place);
                self.picked = Some((self.location.clone(), place));
                self.pick_error = None;
            }
            Ok(None) => {}
            Err(e) => self.pick_error = Some(format!("{e} Type the folder's full path instead.")),
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        self.take_pick();
        let weak = ui.visuals().weak_text_color();
        egui::Grid::new("folder_step").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
            ui.label("Put it in");
            ui.horizontal(|ui| {
                let choosing = self.picking.is_some();
                let button = ui
                    .add_enabled(!choosing, egui::Button::new(if choosing { "Choosing\u{2026}" } else { "Choose\u{2026}" }))
                    .on_hover_text("Choose the folder it goes in");
                if button.clicked() {
                    self.picking = Some(feeds::start_pick(ui.ctx().clone(), PickKind::Folder));
                }
                if ui.add(TextBox::new(egui::TextEdit::singleline(&mut self.location).hint_text("Documents").desired_width(f32::INFINITY))).changed() {
                    self.location_edited();
                }
            });
            ui.end_row();
            ui.label("Folder name");
            if ui.add(TextBox::new(egui::TextEdit::singleline(&mut self.name).hint_text(folder::DEFAULT_NAME).desired_width(220.0))).changed() {
                self.name_edited();
            }
            ui.end_row();
        });
        if let Some(error) = &self.pick_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        ui.add_space(6.0);
        let status = self.status();
        let path = match &status {
            Ok(target) => shown(target.path()),
            Err(_) => shown(&typed_path(&self.location).join(self.name.trim())),
        };
        let layout = self.layout();
        tree(ui, &path, layout);
        ui.add_space(6.0);
        let same = self.current.as_ref().is_some_and(|c| status.as_ref().is_err() && same_place(c, &typed_path(&self.location), &self.name));
        match &status {
            _ if same => {
                ui.label(RichText::new("That's the folder Magnetite uses now. Choose another place or name.").color(weak));
            }
            Err(e) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            Ok(Target::New(_)) => {
                ui.label(RichText::new("This folder will be created when you finish setup.").color(weak));
                if self.current.is_some() {
                    self.change_choices(ui);
                } else {
                    self.found_choices(ui);
                }
            }
            Ok(Target::Existing(_)) => {
                ui.label("There's a Magnetite folder here already: Magnetite will use it as it is.");
                self.stays(ui);
            }
            Ok(Target::Older(_)) => {
                ui.label("This folder is from an earlier version of Magnetite: its files will be sorted into the folders above.");
                self.stays(ui);
            }
        }
    }

    /// Using a folder that is there: what stays where.
    fn stays(&self, ui: &mut egui::Ui) {
        let weak = ui.visuals().weak_text_color();
        if let Some(current) = &self.current {
            ui.label(RichText::new(format!("Nothing is copied: {} stays as it is.", shown(current))).color(weak));
        } else if !self.found.is_empty() {
            ui.label(RichText::new("Data found elsewhere stays where it is.").color(weak));
        }
    }

    /// Changing to a new folder: move, copy or start empty.
    fn change_choices(&mut self, ui: &mut egui::Ui) {
        let current = self.current.as_deref().map(shown).unwrap_or_default();
        ui.add_space(6.0);
        ui.label(RichText::new("What happens to your notes, tasks and settings?").strong());
        let mut choice = if self.start_empty { 2 } else if self.mode == Mode::Copy { 1 } else { 0 };
        ui.radio_value(&mut choice, 0, "Move them there (recommended)");
        ui.radio_value(&mut choice, 1, "Copy them there, and keep this folder as it is");
        ui.radio_value(&mut choice, 2, "Start with an empty folder there, and leave them where they are");
        (self.mode, self.start_empty) = match choice {
            1 => (Mode::Copy, false),
            2 => (Mode::Move, true),
            _ => (Mode::Move, false),
        };
        let why = match choice {
            0 => format!("Every file is copied and checked against the original before anything is removed from {current}."),
            1 => format!("Everything is copied and checked. {current} isn't changed, and Magnetite uses the copy."),
            _ => format!("{current} isn't changed. You can switch back to it from Settings > Data & storage."),
        };
        ui.add(egui::Label::new(RichText::new(why).small().color(ui.visuals().weak_text_color())).wrap());
    }

    /// The first run: data from an earlier version to bring in.
    fn found_choices(&mut self, ui: &mut egui::Ui) {
        if self.found.is_empty() {
            return;
        }
        let weak = ui.visuals().weak_text_color();
        ui.add_space(8.0);
        ui.label(RichText::new("Notes and tasks from an earlier version").strong());
        for (i, found) in self.found.iter().enumerate() {
            let mut text = format!("{} ({})", shown(&found.folder), found.summary());
            if let Some(changed) = found.changed {
                text.push_str(&format!(", changed {}", chrono::DateTime::<chrono::Local>::from(changed).format("%-d %b %Y")));
            }
            if found.temporary {
                text.push_str(", in a temporary folder");
            }
            ui.radio_value(&mut self.bring, Some(i), text);
        }
        ui.radio_value(&mut self.bring, None, "Start empty, and leave them where they are");
        if self.bring.is_some() {
            ui.horizontal(|ui| {
                ui.add_space(22.0);
                let options = [
                    (Mode::Move, "Move them", "They are copied and checked, then removed from the old folder".to_owned()),
                    (Mode::Copy, "Copy them", "The old folder stays as it is".to_owned()),
                ];
                crate::widgets::segmented(ui, &mut self.mode, &options, false);
            });
            let why = match self.mode {
                Mode::Move => "Every file is copied and checked before the old one is removed. Other files in the old folder stay.",
                Mode::Copy => "The old folder stays as it is; Magnetite uses the copy.",
            };
            ui.add(egui::Label::new(RichText::new(why).small().color(weak)).wrap());
        }
    }
}

/// Whether `location`/`name` is the folder `current`.
fn same_place(current: &Path, location: &Path, name: &str) -> bool {
    let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    real(&location.join(name.trim())) == real(current)
}

/// The Magnetite folder as it will be laid out.
fn tree(ui: &mut egui::Ui, root: &str, layout: Layout) {
    let v = ui.visuals().clone();
    let accent = v.hyperlink_color;
    egui::Frame::new()
        .fill(v.extreme_bg_color)
        .stroke(egui::Stroke::new(1.0, v.widgets.noninteractive.bg_stroke.color))
        .corner_radius(theme::card_radius())
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let row = |ui: &mut egui::Ui, indent: f32, name: &str, note: &str| {
                ui.horizontal(|ui| {
                    ui.add_space(indent);
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
                    icons::paint_sized(ui.painter(), rect.center(), Icon::Folder, accent, 13.0);
                    ui.add(egui::Label::new(name).truncate());
                    if !note.is_empty() {
                        ui.label(RichText::new(note).small().color(v.weak_text_color()));
                    }
                });
            };
            row(ui, 0.0, root, "");
            row(ui, 20.0, layout.name(storage::NOTES_DIR), "your notes: New note saves here");
            row(ui, 20.0, layout.name(storage::TASKS_DIR), "tasks and history");
            row(ui, 20.0, layout.name(storage::ARCHIVE_DIR), "archived items by type");
            row(ui, 20.0, layout.name(storage::CALENDAR_DIR), "events and calendars");
            row(ui, 20.0, layout.name(storage::SETTINGS_DIR), "your settings");
            row(ui, 20.0, layout.name(storage::EXPORTS_DIR), "Markdown exports");
        });
}

/// A path for showing, with the home folder as `~`.
pub fn shown(path: &Path) -> String {
    #[cfg(unix)]
    if let Some(home) = folder::home_dir() {
        if let Ok(rest) = path.strip_prefix(&home) {
            return if rest.as_os_str().is_empty() { "~".into() } else { format!("~/{}", rest.display()) };
        }
    }
    path.display().to_string()
}

/// A typed folder: quotes around a pasted path go, and `~` is the home folder.
fn typed_path(text: &str) -> PathBuf {
    let mut s = text.trim();
    for q in ['"', '\''] {
        if s.len() >= 2 && s.starts_with(q) && s.ends_with(q) {
            s = s[1..s.len() - 1].trim();
        }
    }
    match (s.strip_prefix('~'), folder::home_dir()) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with(['/', '\\']) => home.join(rest.trim_start_matches(['/', '\\'])),
        _ => PathBuf::from(s),
    }
}

// ---------------------------------------------------------------------------
// The welcome
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Hello,
    Folder,
    Look,
    Sections,
    Guide,
    Ready,
}

const STEPS: [Step; 6] = [Step::Hello, Step::Folder, Step::Look, Step::Sections, Step::Guide, Step::Ready];

pub struct Wizard {
    step: Step,
    /// The settings as chosen so far (only the look is used).
    settings: Settings,
    folder: FolderStep,
    /// Run again from Settings.
    again: Option<Again>,
    keys: Keymap,
    error: Option<String>,
    /// The settings file the look started from (first run), and the look
    /// saved in it then.
    look_from: (Option<PathBuf>, Option<Look>),
    /// The folder change the last step shows, and the pass that first drew
    /// it (none yet: not on screen). Done carries it out only once it has
    /// been on screen, and only if it is still the same.
    shown: Option<(Choice, Option<u64>)>,
}

/// The folder change a run makes, if any (`Wizard::request`).
type Choice = Option<Result<Request, String>>;

struct Again {
    /// The look before, for Cancel.
    before: Look,
    /// The folder in use.
    current: PathBuf,
    /// Move it or use another.
    change: bool,
    /// Why it can't be changed (`--data-dir`, say).
    locked: Option<String>,
}

impl Wizard {
    pub fn first_run(found: Vec<Found>) -> Self {
        let settings = Settings::default();
        let keys = Keymap::new(&settings.shortcuts);
        Self { step: Step::Hello, settings, folder: FolderStep::first_run(found), again: None, keys, error: None, look_from: (None, None), shown: None }
    }

    /// Run again from Settings over `settings`, with `current` the folder in use.
    pub fn again(settings: &Settings, current: PathBuf, locked: Option<String>) -> Self {
        let again = Again { before: Look::of(settings), current: current.clone(), change: false, locked };
        Self {
            step: Step::Hello,
            settings: settings.clone(),
            folder: FolderStep::change(current),
            again: Some(again),
            keys: Keymap::new(&settings.shortcuts),
            error: None,
            look_from: (None, None),
            shown: None,
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Run again: the look before, as it stays saved until Done.
    pub fn before_look(&self) -> Option<&Look> {
        self.again.as_ref().map(|again| &again.before)
    }

    /// Setting the folder up failed: back to the folder step to say why.
    pub fn fail(&mut self, message: String) {
        self.error = Some(message);
        self.step = Step::Folder;
        self.shown = None;
    }

    /// The last step is drawn in `pass`: looked at once on arriving (Done
    /// looks again), and on screen from the first pass that draws it.
    fn present(&mut self, pass: u64) {
        if self.shown.is_none() {
            self.shown = Some((self.request(), None));
        }
        if let Some((_, drawn)) = &mut self.shown {
            drawn.get_or_insert(pass);
        }
    }

    /// Done, with `request` what the folder would do now and `pass` this
    /// pass: it goes ahead only with what the last step has drawn in an
    /// earlier pass. Otherwise the step draws the change as it is now, to be
    /// confirmed again.
    fn finish(&mut self, request: Choice, pass: u64) -> Option<Outcome> {
        // The folder that will be used has other settings now (one put at
        // its place since, or its look changed in another window, say): its
        // look is shown to start from, not the one the look step began with.
        if self.again.is_none() && self.look_source().1 != self.look_from {
            self.start_look();
            self.step = Step::Look;
            self.shown = None;
            self.error = Some("The folder you chose has a look of its own now. Here it is: change it if you like, then go on.".into());
            return None;
        }
        match &self.shown {
            Some((shown, Some(drawn))) if *shown == request && *drawn < pass => match request.transpose() {
                Ok(request) => Some(Outcome::Finish { look: Box::new(Look::of(&self.settings)), request }),
                Err(e) => {
                    self.fail(e);
                    None
                }
            },
            // Not drawn yet, or only in this pass: not seen.
            Some((shown, _)) if *shown == request => None,
            _ => {
                self.error = Some("What's at the folder's place changed since it was shown. Look at it again, then confirm.".into());
                self.shown = Some((request, None));
                None
            }
        }
    }

    /// The first run, leaving the folder step: start the look from the
    /// settings of the data that will be used, if there are any.
    fn start_look(&mut self) {
        if self.again.is_some() {
            return;
        }
        let (settings, seen) = self.look_source();
        if seen != self.look_from {
            self.settings = settings.unwrap_or_default();
            self.keys = Keymap::new(&self.settings.shortcuts);
            self.look_from = seen;
        }
    }

    /// The settings saved with the data the folder step would use, if any,
    /// and where they are with the look they hold.
    fn look_source(&self) -> (Option<Settings>, (Option<PathBuf>, Option<Look>)) {
        let file = self.look_file();
        let settings = file.as_deref().and_then(storage::peek_settings);
        let look = settings.as_ref().map(Look::of);
        (settings, (file, look))
    }

    /// The settings file of the data the folder step would use, if any.
    fn look_file(&self) -> Option<PathBuf> {
        match self.folder.request() {
            Ok(Request { action: Action::Bring(Source::Older(old), _), .. }) => Some(old.join(storage::SETTINGS_FILE)),
            Ok(Request { target: Target::Older(old), .. }) => Some(old.join(storage::SETTINGS_FILE)),
            Ok(Request { target: Target::Existing(folder), .. }) => Some(storage::Storage::new(folder).settings_path()),
            _ => None,
        }
    }

    /// The folder request, if this run makes one.
    fn request(&self) -> Choice {
        match &self.again {
            Some(again) if !again.change || again.locked.is_some() => None,
            _ => Some(self.folder.request()),
        }
    }

    fn content(&mut self, ui: &mut egui::Ui) {
        let weak = ui.visuals().weak_text_color();
        let index = STEPS.iter().position(|s| *s == self.step).unwrap_or(0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Step {} of {}", index + 1, STEPS.len())).small().color(weak));
            let c = theme::current(ui);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let width = ((ui.available_width() - 20.0) / STEPS.len() as f32).clamp(3.0, 22.0);
                ui.spacing_mut().item_spacing.x = 4.0;
                for i in (0..STEPS.len()).rev() {
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 4.0), egui::Sense::hover());
                    ui.painter().rect_filled(rect, theme::radius().min(2.0), if i <= index { c.accent } else { c.border });
                }
            });
        });
        ui.add_space(8.0);
        ui.style_mut().text_styles.insert(egui::TextStyle::Heading, theme::bold(21.0));
        match self.step {
            Step::Hello => self.hello(ui),
            Step::Folder => self.folder_step(ui),
            Step::Look => self.look(ui),
            Step::Sections => self.sections(ui),
            Step::Guide => self.guide(ui),
            Step::Ready => self.ready(ui),
        }
        if let Some(error) = &self.error {
            ui.add_space(8.0);
            ui.add(egui::Label::new(RichText::new(error).color(ui.visuals().error_fg_color)).wrap());
        }
    }

    fn nav(&mut self, ui: &mut egui::Ui) -> Option<Outcome> {
        let index = STEPS.iter().position(|s| *s == self.step).unwrap_or(0);
        let last = index + 1 == STEPS.len();
        let mut outcome = None;
        // The folder step goes on only with a folder that can be used.
        let ready = self.step != Step::Folder
            || match &self.again {
                Some(again) if !again.change || again.locked.is_some() => true,
                _ => self.folder.status().is_ok(),
            };
        ui.horizontal(|ui| {
            ui.spacing_mut().button_padding = egui::vec2(12.0, 6.0);
            if self.again.is_some() && ui.button("Cancel").clicked() {
                outcome = Some(Outcome::Cancel);
            }
            if index > 0 && ui.button("Back").clicked() {
                self.step = STEPS[index - 1];
                self.error = None;
                self.shown = None;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = match (last, self.again.is_some()) {
                    (false, _) if index == 0 => "Get started",
                    (false, _) => "Next",
                    (true, false) => "Open workspace",
                    (true, true) => "Done",
                };
                let button = crate::widgets::primary(ui, label);
                if ui.add_enabled(ready, button).clicked() {
                    self.error = None;
                    if !last {
                        if self.step == Step::Folder {
                            self.start_look();
                        }
                        self.step = STEPS[index + 1];
                        self.shown = None;
                    } else {
                        outcome = self.finish(self.request(), ui.ctx().cumulative_pass_nr());
                        if outcome.is_none() {
                            ui.ctx().request_repaint();
                        }
                    }
                }
            });
        });
        outcome
    }

    fn hello(&mut self, ui: &mut egui::Ui) {
        let again = self.again.is_some();
        ui.label(RichText::new(if again { "Review your setup" } else { "Set up your workspace" }).font(theme::bold(24.0)));
        ui.add_space(2.0);
        ui.add(egui::Label::new(if again {
            "Try a different layout, change the theme or move your files. Cancel to keep your current setup."
        } else {
            "Keep tasks, calendars and notes together. Your files stay in a folder you choose."
        }).wrap());
        ui.add_space(10.0);
        for (icon, text) in [
            (Icon::Folder, "Choose where to keep your files"),
            (Icon::Contrast, "Pick a theme and text size"),
            (Icon::Layout, "Choose which sections to show"),
            (Icon::Keyboard, "Learn the main shortcuts"),
        ] {
            bullet(ui, icon, text);
        }
        ui.add_space(6.0);
        ui.weak("You can change these choices later in Settings.");
    }

    fn folder_step(&mut self, ui: &mut egui::Ui) {
        ui.heading("Choose a folder");
        ui.add_space(6.0);
        ui.add(
            egui::Label::new(
                "Keep your files together in Documents, a synced folder or another drive. New notes go in \
                 its notes folder.",
            )
            .wrap(),
        );
        ui.add_space(10.0);
        match &mut self.again {
            Some(again) => {
                if !again.change || again.locked.is_some() {
                    tree(ui, &shown(&again.current), self.folder.layouts.0);
                }
                ui.add_space(6.0);
                if let Some(why) = &again.locked {
                    ui.label(RichText::new(format!("It can't be changed now: {why}")).color(ui.visuals().weak_text_color()));
                    return;
                }
                ui.checkbox(&mut again.change, "Move it, or use another folder");
                if again.change {
                    ui.add_space(6.0);
                    self.folder.ui(ui);
                }
            }
            None => self.folder.ui(ui),
        }
    }

    fn look(&mut self, ui: &mut egui::Ui) {
        ui.heading("How it looks");
        ui.add_space(8.0);
        let s = &mut self.settings;
        egui::Grid::new("welcome_look").num_columns(2).spacing([14.0, 10.0]).show(ui, |ui| {
            ui.label("Theme");
            let options = [
                (ThemeChoice::System, "System", "Light or dark, as your computer is".to_owned()),
                (ThemeChoice::Light, "Light", String::new()),
                (ThemeChoice::Dark, "Dark", String::new()),
            ];
            crate::widgets::segmented(ui, &mut s.theme, &options, false);
            ui.end_row();

            ui.label("Accent colour");
            // The accents of the theme on screen; the light and dark themes
            // both take the one picked.
            let shown = theme::chosen(s, ui.visuals().dark_mode);
            let now = theme::resolve(s, shown).accent;
            ui.horizontal_wrapped(|ui| {
                for (name, colour) in shown.named_accents() {
                    if swatch(ui, colour, now == colour).on_hover_text(name).clicked() {
                        set_accent(s, name, colour);
                    }
                }
            });
            ui.end_row();

            ui.label("Size");
            let mut zoom = (s.zoom * 100.0).round() as u32;
            let options: Vec<(u32, &str, String)> =
                [(90, "90%"), (100, "100%"), (110, "110%"), (125, "125%"), (150, "150%")].map(|(z, l)| (z, l, String::new())).into();
            // Changed only by a click: the size saved stays exactly as it was
            // until then (it is shown rounded).
            let picked = if !options.iter().any(|(z, _, _)| *z == zoom) {
                // A size set by keyboard stays until another is picked.
                ui.horizontal(|ui| {
                    let picked = crate::widgets::segmented(ui, &mut zoom, &options, false);
                    ui.label(format!("now {zoom}%"));
                    picked
                })
                .inner
            } else {
                crate::widgets::segmented(ui, &mut zoom, &options, false)
            };
            if picked {
                s.zoom = zoom as f32 / 100.0;
            }
            ui.end_row();

            ui.label("Font");
            if s.fonts.per_area {
                ui.label(RichText::new("Chosen for each area in Settings > Fonts").color(ui.visuals().weak_text_color()));
            } else {
                let (label, _) = fonts::describe(Area::Interface, &s.fonts.interface);
                egui::ComboBox::from_id_salt("welcome_font").selected_text(label).width(200.0).show_ui(ui, |ui| {
                    for preset in Preset::ALL.into_iter().filter(|p| p.available()) {
                        let chosen = s.fonts.interface == preset.id();
                        if ui.selectable_label(chosen, preset.label()).on_hover_text(preset.detail(Area::Interface)).clicked() {
                            *Area::Interface.field_mut(&mut s.fonts) = preset.id().to_owned();
                        }
                    }
                });
            }
            ui.end_row();

            ui.label("Note text");
            let mut size = s.editor_font_size.round() as u32;
            let options: Vec<(u32, &str, String)> =
                [(14, "Small"), (16, "Medium"), (18, "Large"), (21, "Larger")].map(|(z, l)| (z, l, format!("{z} pt"))).into();
            if crate::widgets::segmented(ui, &mut size, &options, false) {
                s.editor_font_size = size as f32;
            }
            ui.end_row();
        });
        ui.add_space(10.0);
        preview(ui, &self.settings);
    }

    fn sections(&mut self, ui: &mut egui::Ui) {
        ui.heading("Choose your sections");
        ui.add_space(6.0);
        ui.label("Hide any section you don’t use. Your data stays available when you turn it back on.");
        ui.add_space(10.0);
        let s = &mut self.settings;
        // `others`: how many of the other sections are on, counted as each
        // is drawn, so two changes in one frame can't turn all of them off.
        let toggle = |ui: &mut egui::Ui, value: &mut bool, others: usize, icon: Icon, name: &str, what: &str| {
            ui.horizontal(|ui| {
                // At least one section stays on.
                ui.add_enabled(!*value || others > 0, egui::Checkbox::without_text(value));
                let (rect, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
                icons::paint_sized(ui.painter(), rect.center(), icon, ui.visuals().text_color(), 15.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new(name).strong());
                    ui.add(egui::Label::new(RichText::new(what).color(ui.visuals().weak_text_color())).wrap());
                });
            });
            ui.add_space(6.0);
        };
        let others = usize::from(s.calendar_section) + usize::from(s.notes_section);
        toggle(ui, &mut s.tasks_section, others, Icon::Checklist, "Tasks", "Organize work in lists or boards, set reminders and start a focus timer.");
        let others = usize::from(s.tasks_section) + usize::from(s.notes_section);
        toggle(ui, &mut s.calendar_section, others, Icon::Calendar, "Calendar", "Plan events and timed tasks, or import a calendar from an .ics file.");
        let others = usize::from(s.tasks_section) + usize::from(s.calendar_section);
        toggle(ui, &mut s.notes_section, others, Icon::Notebook, "Notes", "Write in Markdown, add images and see linked notes in a graph.");
    }

    fn guide(&mut self, ui: &mut egui::Ui) {
        ui.heading("Getting around");
        ui.add_space(8.0);
        let key = |action: Shortcut| {
            let hint = self.keys.hint(action);
            if hint.is_empty() { String::new() } else { format!(" ({hint})") }
        };
        let items = [
            (Icon::Find, format!("Use Search{} to find a task, note or event, or run a command.", key(Shortcut::Search))),
            (
                Icon::Check,
                format!(
                    "Add a task{} with a date, priority and tag. Try \u{201c}Essay draft fri 5pm !high #english\u{201d}.",
                    key(Shortcut::NewTask)
                ),
            ),
            (
                Icon::Page,
                format!("Create a note{} and it saves as you type. You can revisit earlier versions.", key(Shortcut::NewNote)),
            ),
            (Icon::Link, "Type [[ in a note to link to another one. The graph shows how your notes connect.".to_owned()),
            (Icon::Calendar, "The calendar shows your events and timed tasks by day, week or month.".to_owned()),
            (
                Icon::Gear,
                format!(
                    "Open Settings{} to change your setup. {} lists all shortcuts.",
                    key(Shortcut::Settings),
                    match self.keys.hint(Shortcut::Help) {
                        h if h.is_empty() => "Help".to_owned(),
                        h => h,
                    }
                ),
            ),
        ];
        for (icon, text) in items {
            bullet(ui, icon, &text);
            ui.add_space(4.0);
        }
    }

    fn ready(&mut self, ui: &mut egui::Ui) {
        ui.heading(if self.again.is_some() { "All set" } else { "Ready to start" });
        ui.add_space(8.0);
        self.present(ui.ctx().cumulative_pass_nr());
        let folder = match self.shown.as_ref().and_then(|(request, _)| request.as_ref()) {
            None => self.again.as_ref().map(|a| format!("Magnetite keeps using {}.", shown(&a.current))).unwrap_or_default(),
            Some(Err(e)) => e.clone(),
            Some(Ok(request)) => describe(request),
        };
        bullet(ui, Icon::Folder, &folder);
        let s = &self.settings;
        let theme = match s.theme {
            ThemeChoice::System => "follows your computer's light or dark mode",
            ThemeChoice::Light => "light",
            ThemeChoice::Dark => "dark",
        };
        bullet(ui, Icon::Sun, &format!("The theme is {theme}, at {}% size.", (s.zoom * 100.0).round()));
        let shown: Vec<&str> = [(s.tasks_section, "Tasks"), (s.calendar_section, "Calendar"), (s.notes_section, "Notes")]
            .into_iter()
            .filter_map(|(on, name)| on.then_some(name))
            .collect();
        bullet(ui, Icon::Checklist, &format!("Showing {}.", join(&shown)));
        ui.add_space(8.0);
        ui.label(RichText::new("Change any of this later in Settings.").color(ui.visuals().weak_text_color()));
    }
}

/// What a request will do, in a sentence.
fn describe(request: &Request) -> String {
    let to = shown(request.target.path());
    match &request.action {
        Action::Bring(source, Mode::Move) => format!("Your notes and tasks move from {} into {to}.", shown(source.path())),
        Action::Bring(source, Mode::Copy) => format!("Your notes and tasks are copied from {} into {to}.", shown(source.path())),
        Action::Fresh => format!("Your files will be saved in a new folder at {to}."),
        Action::Use => match request.target {
            Target::Older(_) => format!("Magnetite uses {to}, sorting its files into folders."),
            _ => format!("Magnetite uses the folder at {to}."),
        },
    }
}

fn join(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn bullet(ui: &mut egui::Ui, icon: Icon, text: &str) {
    ui.horizontal_top(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(20.0, 18.0), egui::Sense::hover());
        icons::paint_sized(ui.painter(), rect.center(), icon, ui.visuals().hyperlink_color, 14.0);
        ui.add(egui::Label::new(text).wrap());
    });
}

/// A round colour to pick.
/// Makes the accent `name` (`colour` in the theme on screen) the accent of
/// the light and the dark theme, each in its own shade of it if it has one.
fn set_accent(s: &mut Settings, name: &str, colour: egui::Color32) {
    for dark in [false, true] {
        let t = theme::chosen(s, dark);
        let own = t.named_accents().find(|(n, _)| *n == name).map_or(colour, |(_, c)| c);
        theme::set_color(s, t, theme::Token::Accent, own);
    }
}

fn swatch(ui: &mut egui::Ui, colour: egui::Color32, chosen: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::click());
    let painter = ui.painter();
    painter.circle_filled(rect.center(), 8.0, colour);
    if chosen || response.hovered() {
        let stroke = egui::Stroke::new(if chosen { 2.0 } else { 1.0 }, ui.visuals().text_color());
        painter.circle_stroke(rect.center(), 10.5, stroke);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn preview(ui: &mut egui::Ui, s: &Settings) {
    use egui::text::{LayoutJob, TextFormat};
    let v = ui.visuals().clone();
    let size = if s.editor_font_size.is_finite() { s.editor_font_size.clamp(8.0, 40.0) } else { Settings::default().editor_font_size };
    let text = v.text_color();
    egui::Frame::new()
        .fill(v.extreme_bg_color)
        .stroke(egui::Stroke::new(1.0, v.widgets.noninteractive.bg_stroke.color))
        .corner_radius(theme::card_radius())
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Weekly plan").font(theme::heading(size * 1.55)).color(text));
            let format = |font_id| TextFormat { font_id, color: text, ..Default::default() };
            let mut job = LayoutJob::default();
            job.append("Notes read like this, with ", 0.0, format(theme::note(size)));
            job.append("bold words", 0.0, format(theme::note_bold(size)));
            job.append(" and ", 0.0, format(theme::note(size)));
            job.append("links", 0.0, TextFormat { color: v.hyperlink_color, ..format(theme::note(size)) });
            job.append(".", 0.0, format(theme::note(size)));
            ui.add(egui::Label::new(job).wrap());
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let _ = ui.button("A button");
                let mut on = true;
                ui.checkbox(&mut on, "A finished task");
                ui.label(RichText::new("Lists and menus look like this.").color(v.weak_text_color()));
            });
        });
}

/// The first run, filling the window.
pub fn first_run_screen(ui: &mut egui::Ui, wizard: &mut Wizard) -> Option<Outcome> {
    let mut outcome = None;
    crate::shell::card(ui, 620.0, |ui| {
        let compact = ui.ctx().content_rect().height() < 480.0;
        let pad = if compact { 14 } else { 26 };
        egui::Frame::NONE.fill(theme::current(ui).surface).inner_margin(pad).corner_radius(theme::window_radius()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            wizard.content(ui);
            ui.add_space(if compact { 6.0 } else { 20.0 });
            outcome = wizard.nav(ui);
        });
    });
    outcome
}

// ---------------------------------------------------------------------------
// In the app: the welcome again, and the folder dialog of Settings > Data & storage
// ---------------------------------------------------------------------------

/// The folder dialog of Settings > Data & storage.
pub struct FolderDialog {
    step: FolderStep,
    error: Option<String>,
    /// The change as the dialog shows it, and the pass that first drew it.
    shown: Option<(Result<Request, String>, u64)>,
}

impl FolderDialog {
    pub fn new(current: PathBuf) -> Self {
        Self { step: FolderStep::change(current), error: None, shown: None }
    }

    /// The step was drawn in `pass`, showing the change as it is now.
    fn drawn(&mut self, pass: u64) {
        let now = self.step.shown_request();
        if self.shown.as_ref().is_none_or(|(shown, _)| *shown != now) {
            self.shown = Some((now, pass));
        }
    }

    /// The change, when what is there is still as shown, and was shown
    /// before `pass`: what is there can change after it was looked at (a
    /// folder deleted, say), and a folder chosen can come in as the button
    /// is clicked. Then the change is shown again rather than carried out.
    fn confirm(&mut self, pass: u64) -> Result<Request, String> {
        let request = self.step.request();
        match &self.shown {
            Some((shown, at)) if *shown == request && *at < pass => request,
            _ => {
                self.step.checked = None;
                Err("What's at that place changed since it was shown. Look at the choice again, then confirm it.".into())
            }
        }
    }
}

/// Draw the welcome or the folder dialog, if one is open.
pub fn show(ctx: &egui::Context, st: &mut AppState) {
    if let Some(mut wizard) = st.welcome.take() {
        let height = (ctx.content_rect().height() - 140.0).max(200.0);
        let mut outcome = None;
        egui::Modal::new(egui::Id::new("welcome_again")).frame(crate::widgets::dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(560.0_f32.min(ctx.content_rect().width() - 60.0));
            // As tall on every step, so the buttons stay put.
            egui::ScrollArea::vertical().max_height(height).auto_shrink([false, true]).show(ui, |ui| {
                ui.set_min_height(420.0_f32.min(height));
                wizard.content(ui);
            });
            ui.add_space(12.0);
            outcome = wizard.nav(ui);
        });
        match outcome {
            None => {
                // The look shows in the window while it is chosen (saved
                // only at Done: see `AppState::committed_settings`). The
                // sections change at Done, so nothing open in one closes.
                let mut look = Look::of(&wizard.settings);
                (look.tasks_section, look.calendar_section, look.notes_section) =
                    (st.settings.tasks_section, st.settings.calendar_section, st.settings.notes_section);
                if Look::of(&st.settings) != look {
                    look.apply(&mut st.settings);
                }
                st.welcome = Some(wizard);
            }
            Some(Outcome::Cancel) => {
                if let Some(before) = wizard.before_look() {
                    before.apply(&mut st.settings);
                }
            }
            // Another folder: the look goes into the folder that opens, and
            // the one in use stays as it was (a copy leaves it untouched).
            Some(Outcome::Finish { look, request: Some(request) }) => {
                if let Some(before) = wizard.before_look() {
                    before.apply(&mut st.settings);
                }
                st.folder_request = Some(FolderChange { request, look: Some(*look), wizard: Some(wizard) });
            }
            Some(Outcome::Finish { look, request: None }) => {
                look.apply(&mut st.settings);
                st.settings_dirty = true;
            }
        }
        return;
    }
    if let Some(mut dialog) = st.folder_dialog.take() {
        let current = st.storage.root.clone();
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::new("folder_dialog")).frame(crate::widgets::dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(540.0_f32.min(ctx.content_rect().width() - 60.0));
            ui.heading("Move or change the Magnetite folder");
            ui.add_space(4.0);
            ui.label(RichText::new(format!("Now: {}", shown(&current))).color(ui.visuals().weak_text_color()));
            ui.add_space(8.0);
            dialog.step.ui(ui);
            let pass = ui.ctx().cumulative_pass_nr();
            dialog.drawn(pass);
            if let Some(error) = &dialog.error {
                ui.add_space(6.0);
                ui.add(egui::Label::new(RichText::new(error).color(ui.visuals().error_fg_color)).wrap());
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    close = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ok = dialog.step.status().is_ok();
                    let verb = dialog.step.verb();
                    let fill = ui.visuals().hyperlink_color;
                    let button = egui::Button::new(RichText::new(verb).strong().color(crate::widgets::contrast_text(fill))).fill(fill);
                    if ui.add_enabled(ok, button).clicked() {
                        match dialog.confirm(pass) {
                            Ok(request) => {
                                st.folder_request = Some(FolderChange { request, look: None, wizard: None });
                                close = true;
                            }
                            Err(e) => dialog.error = Some(e),
                        }
                    }
                });
            });
        });
        let dismissed = modal.should_close() && dialog.step.picking.is_none();
        if !close && !dismissed {
            st.folder_dialog = Some(dialog);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_paths_lose_quotes_and_expand_home() {
        assert_eq!(typed_path("  '/a/b'  "), PathBuf::from("/a/b"));
        assert_eq!(typed_path("\"/a b/c\""), PathBuf::from("/a b/c"));
        if let Some(home) = folder::home_dir() {
            assert_eq!(typed_path("~/Documents"), home.join("Documents"));
            assert_eq!(typed_path("~"), home);
        }
        // Only a leading ~ alone or before a separator is the home folder.
        assert_eq!(typed_path("~other/x"), PathBuf::from("~other/x"));
    }

    #[test]
    fn the_look_goes_on_and_comes_off_whole() {
        let mut s = Settings::default();
        let before = Look::of(&s);
        let mut changed = s.clone();
        changed.theme = ThemeChoice::Light;
        changed.dark_theme = "dracula".into();
        changed.density = "compact".into();
        changed.zoom = 1.25;
        changed.notes_section = false;
        changed.fonts.interface = "serif".into();
        Look::of(&changed).apply(&mut s);
        assert_eq!(Look::of(&s), Look::of(&changed));
        before.apply(&mut s);
        assert_eq!(s, Settings::default());
    }

    #[test]
    fn an_accent_picked_here_shows_in_the_light_and_dark_theme() {
        let mut s = Settings::default();
        let (light, dark) = (theme::chosen(&s, false), theme::chosen(&s, true));
        // An accent set before in Appearance would otherwise still win.
        theme::set_color(&mut s, dark, theme::Token::Accent, egui::Color32::from_rgb(1, 2, 3));
        let before = Look::of(&s);
        let teal = |t: &theme::Theme| t.named_accents().find(|(n, _)| *n == "Teal").map(|(_, c)| c).expect("teal");
        set_accent(&mut s, "Teal", teal(light));
        assert_eq!(theme::resolve(&s, light).accent, teal(light));
        assert_eq!(theme::resolve(&s, dark).accent, teal(dark), "the dark theme's own shade of it");
        // A colour the other theme has no name for goes to it as it is.
        let odd = egui::Color32::from_rgb(10, 200, 30);
        set_accent(&mut s, "Not a name", odd);
        assert_eq!((theme::resolve(&s, light).accent, theme::resolve(&s, dark).accent), (odd, odd));
        // Cancel puts back what was there.
        before.apply(&mut s);
        assert_eq!(theme::resolve(&s, dark).accent, egui::Color32::from_rgb(1, 2, 3));
        assert_eq!(theme::resolve(&s, light).accent, light.colors.accent);
    }

    #[test]
    fn a_chosen_folder_is_used_exactly_until_its_text_is_edited() {
        let mut step = FolderStep::first_run(Vec::new());
        let odd = PathBuf::from("/srv/Work ");
        step.location = shown(&odd);
        step.picked = Some((step.location.clone(), odd.clone()));
        assert_eq!(step.place(), odd, "the trailing space stays");
        step.location.push('x');
        assert_eq!(step.place(), typed_path(&step.location));
        // Edited, then back as it was: what is typed now.
        step.location_edited();
        step.location.pop();
        assert_eq!(step.place(), typed_path(&step.location));
    }

    #[test]
    fn done_carries_out_only_the_change_that_was_on_screen() {
        let mut wizard = Wizard::first_run(Vec::new());
        wizard.step = Step::Ready;
        let switch = Some(Ok(Request { target: Target::Existing(PathBuf::from("/data/B")), action: Action::Use }));
        let fresh = Some(Ok(Request { target: Target::New(PathBuf::from("/data/B")), action: Action::Fresh }));
        // The last step drew a switch to B in pass 5.
        wizard.shown = Some((switch.clone(), Some(5)));
        // B went away before Done (pass 6): nothing happens; the new choice
        // is to be drawn.
        assert!(wizard.finish(fresh.clone(), 6).is_none());
        assert!(wizard.error.is_some());
        assert_eq!(wizard.shown, Some((fresh.clone(), None)));
        // Done again before it is drawn, or in the pass that first draws it
        // (the page is drawn before the button): still nothing.
        assert!(wizard.finish(fresh.clone(), 7).is_none());
        wizard.present(8);
        assert!(wizard.finish(fresh.clone(), 8).is_none());
        // Once it has been on screen, Done does what it says.
        wizard.present(9);
        assert_eq!(wizard.shown, Some((fresh.clone(), Some(8))), "on screen since it was first drawn");
        match wizard.finish(fresh, 9) {
            Some(Outcome::Finish { request: Some(request), .. }) => assert_eq!(request.action, Action::Fresh),
            _ => panic!("Done should go ahead"),
        }
        // What was shown, unchanged, goes ahead as shown.
        wizard.shown = Some((switch.clone(), Some(10)));
        assert!(matches!(wizard.finish(switch, 11), Some(Outcome::Finish { request: Some(Request { action: Action::Use, .. }), .. })));
    }

    // Unix: a folder name can end with a space there.
    #[cfg(unix)]
    #[test]
    fn a_chosen_magnetite_folder_is_used_by_its_exact_name() {
        let place = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("welcome-tests").join(format!("exact-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&place);
        std::fs::create_dir_all(&place).unwrap();
        let place = std::fs::canonicalize(&place).unwrap();
        if folder::is_temporary(&place) {
            let _ = std::fs::remove_dir_all(&place);
            return;
        }
        let (plain, spaced) = (place.join("Work"), place.join("Work "));
        folder::init(&plain).unwrap();
        folder::init(&spaced).unwrap();
        let mut step = FolderStep::first_run(Vec::new());
        // Typed: the name rules apply, and the space goes.
        step.location = shown(&place);
        step.name = "Work".into();
        assert_eq!(step.status(), Ok(Target::Existing(plain.clone())));
        // Chosen: that exact folder, though the text shown is the same.
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok(Some(spaced.clone()))).unwrap();
        step.picking = Some(rx);
        step.take_pick();
        assert_eq!(step.status(), Ok(Target::Existing(spaced.clone())), "looked at again for the folder chosen");
        assert!(matches!(step.request(), Ok(Request { target: Target::Existing(p), .. }) if p == spaced));
        // Its name edited: typed again.
        step.name = "Work 2".into();
        step.name_edited();
        assert!(matches!(step.status(), Ok(Target::New(_))));
        // And back as it was shown: still what is typed, by the name rules.
        step.name = "Work ".into();
        assert_eq!(step.status(), Ok(Target::Existing(plain.clone())));
        // The same for the place.
        step.picking = Some({
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(Ok(Some(spaced.clone()))).unwrap();
            rx
        });
        step.take_pick();
        assert_eq!(step.status(), Ok(Target::Existing(spaced.clone())));
        step.location.push('x');
        step.location_edited();
        step.location.pop();
        assert_eq!(step.status(), Ok(Target::Existing(plain.clone())));
        std::fs::remove_dir_all(&place).unwrap();
    }

    #[test]
    fn the_folder_dialog_carries_out_only_a_change_shown_before_the_click() {
        let place = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("welcome-tests").join(format!("dialog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&place);
        std::fs::create_dir_all(&place).unwrap();
        let place = std::fs::canonicalize(&place).unwrap();
        // A temporary folder is never offered as a place: a build in one
        // can't run this.
        if folder::is_temporary(&place) {
            eprintln!("skipped: the build folder is in a temporary folder");
            let _ = std::fs::remove_dir_all(&place);
            return;
        }
        let current = place.join("Magnetite");
        folder::init(&current).unwrap();
        let mut dialog = FolderDialog::new(current);
        dialog.step.name = "Moved".into();
        // Drawn in pass 1: a click in that same pass hasn't been seen.
        dialog.drawn(1);
        assert!(dialog.confirm(1).is_err());
        dialog.drawn(2);
        assert!(matches!(dialog.confirm(2), Ok(Request { target: Target::New(p), .. }) if p == place.join("Moved")));
        // A folder chosen comes in as the button is clicked (pass 3): what
        // goes ahead must have been on screen first.
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok(Some(place.join("Other")))).unwrap();
        std::fs::create_dir(place.join("Other")).unwrap();
        dialog.step.picking = Some(rx);
        dialog.step.take_pick();
        dialog.drawn(3);
        assert!(dialog.confirm(3).is_err());
        dialog.drawn(4);
        assert!(matches!(dialog.confirm(4), Ok(Request { target: Target::New(p), .. }) if p == place.join("Other/Moved")));
        std::fs::remove_dir_all(&place).unwrap();
    }

    #[test]
    fn names_join_as_in_a_sentence() {
        assert_eq!(join(&["Tasks"]), "Tasks");
        assert_eq!(join(&["Tasks", "Notes"]), "Tasks and Notes");
        assert_eq!(join(&["Tasks", "Calendar", "Notes"]), "Tasks, Calendar and Notes");
    }
}
