//! The command bar (Ctrl/Cmd+K, or `/` outside text fields): find anything,
//! do things to it, make things, change settings and work out sums.
//!
//! * [`fuzzy`] ranks names; [`text`] looks inside notes on another thread;
//!   [`math`] answers sums; [`ask`] reads plain-language requests. All of it
//!   happens on this computer.
//! * [`results`] turns the text into rows, [`actions`] does what they say,
//!   [`usage`] remembers what was used, [`config`] is Settings > Command bar.
//! * Prefixes narrow the scope: `>` commands and settings, `#` tags, `@`
//!   lists & folders, `/` notes, `=` sums, `?` examples.
//! * Nothing is computed while the bar is closed and every cache is freed
//!   when it closes. While it is open, results are rebuilt only when the
//!   query (or the underlying data) changes, never on every frame.

use chrono::{NaiveDate, NaiveDateTime, Timelike};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, text::LayoutJob, text::TextWrapping, Align2, Color32, EventFilter, FontId, Key, Modifiers, Rect, Sense,
    Stroke, TextFormat,
};

use crate::model::{Id, SortBy, TaskPlace, ThemeChoice, ViewMode};
use crate::pomodoro::Phase;
use crate::settings_ui::{options, SettingsTab};
use crate::split::Request;
use crate::state::{AppState, NameDialog, Section, Selection, Smart};
use crate::theme;

mod actions;
mod ask;
mod commands;
pub mod config;
mod fuzzy;
pub(crate) mod math;
mod results;
#[cfg(test)]
mod tests;
mod text;
pub mod usage;

use actions::{Act, After, Make};
pub(crate) use actions::{go_tasks, open_event, open_task};
use results::{occurrence, With};
use text::TextSearch;
use usage::Usage;

/// What the query searches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    All,
    /// `>`
    Commands,
    /// `#`
    Tags,
    /// `@`
    Places,
    /// `/`
    Notes,
    /// `=`
    Math,
    /// `?`
    Help,
}

impl Scope {
    fn label(self) -> &'static str {
        match self {
            Scope::All => "",
            Scope::Commands => "Commands",
            Scope::Tags => "Tags",
            Scope::Places => "Lists & folders",
            Scope::Notes => "Notes",
            Scope::Math => "Calculate",
            Scope::Help => "Examples",
        }
    }
}

/// Split a scope prefix off the query; the rest is trimmed.
pub fn parse_query(q: &str) -> (Scope, &str) {
    let t = q.trim_start();
    let mut chars = t.chars();
    let scope = match chars.next() {
        Some('>') => Scope::Commands,
        Some('#') => Scope::Tags,
        Some('@') => Scope::Places,
        Some('/') => Scope::Notes,
        Some('=') => Scope::Math,
        Some('?') => Scope::Help,
        _ => return (Scope::All, t.trim()),
    };
    (scope, chars.as_str().trim())
}

// ---------------------------------------------------------------------------
// Results
// ---------------------------------------------------------------------------

/// The heading a row is under. Where two groups match as well, the earlier
/// one here goes first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Group {
    /// What a page of actions or choices lists.
    Page,
    Answer,
    Do,
    /// What a request like "tasks due friday" found.
    Found,
    Favourites,
    Suggested,
    UpNext,
    Commands,
    Settings,
    Places,
    Tasks,
    Events,
    Notes,
    NoteText,
    Examples,
    /// Making something of text that was found nowhere.
    Create,
}

impl Group {
    const COUNT: usize = Group::Create as usize + 1;

    fn title(self) -> &'static str {
        match self {
            Group::Page | Group::Found => "",
            Group::Answer => "ANSWER",
            Group::Do => "DO",
            Group::Favourites => "FAVOURITES",
            Group::Suggested => "SUGGESTED",
            Group::UpNext => "UP NEXT",
            Group::Commands => "COMMANDS",
            Group::Settings => "SETTINGS",
            Group::Places => "LISTS, FOLDERS & TAGS",
            Group::Tasks => "TASKS",
            Group::Events => "EVENTS",
            Group::Notes => "NOTES",
            Group::NoteText => "IN NOTES",
            Group::Examples => "TRY",
            Group::Create => "CREATE",
        }
    }
}

/// A command. Favourites and use are saved by these names (`Target::key`):
/// a renamed one is forgotten.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cmd {
    Go(Smart),
    View(ViewMode),
    NewTask,
    NewNote,
    Daily,
    Template(crate::notes::ui::Template),
    NewFile,
    OpenFile,
    NewList,
    NewFolder,
    /// A folder inside the list shown.
    NewTaskFolder,
    ToggleCompleted,
    Theme(ThemeChoice),
    Sort(SortBy),
    FocusMode,
    SplitScreen,
    SwitchPane,
    SwapPanes,
    StartFocus,
    PauseFocus,
    ResumeFocus,
    SkipFocus,
    StopFocus,
    Settings,
    BarSettings,
    Help,
    Shortcuts,
    SaveNow,
    GoTasks,
    GoNotes,
    TasksHome,
    CalendarHome,
    NotesHome,
    Graph,
    Trash,
    ReloadNotes,
    NoteHistory,
    PrintNote,
    InsertDrawing,
    PinNote,
    StarNote,
    Customize,
    GoCalendar,
    NewEvent,
    ImportCalendar,
    SubscribeCalendar,
    ExportCalendar,
    CheckUpdates,
}

/// What a row stands for.
#[derive(Clone, Debug, PartialEq)]
enum Target {
    Cmd(Cmd),
    Smart(Smart),
    List(Id),
    Folder(Id),
    TaskFolder(Id, Id),
    Tag(String),
    Task(Id),
    /// An event, and which of its days when that is not the next one.
    Event(Id, Option<NaiveDateTime>),
    Note(String),
    /// A notebook or folder of notes.
    Dir(String),
    NoteLine(String, usize),
    /// A page of Settings.
    Tab(SettingsTab),
    /// A setting, by its place in `options`.
    Setting(usize),
    SetTo(usize, options::Value),
    Answer(math::Answer),
    Make(Make),
    /// Something to do to another target.
    Act(Box<Target>, Act),
    /// A line to try.
    Example(String),
}

impl Target {
    /// What it goes by in the favourites and in what is remembered of use.
    /// `None` for what has no name to come back to.
    fn key(&self) -> Option<String> {
        Some(match self {
            Target::Cmd(c) => format!("cmd:{c:?}"),
            Target::Smart(s) => format!("smart:{s:?}"),
            Target::List(id) => format!("list:{id}"),
            Target::Folder(id) => format!("folder:{id}"),
            Target::TaskFolder(l, f) => format!("sub:{l}/{f}"),
            Target::Tag(t) => format!("tag:{t}"),
            Target::Task(id) => format!("task:{id}"),
            Target::Event(id, _) => format!("event:{id}"),
            Target::Note(rel) | Target::NoteLine(rel, _) => format!("note:{rel}"),
            Target::Dir(rel) => format!("dir:{rel}"),
            Target::Tab(tab) => format!("page:{tab:?}"),
            Target::Setting(ix) | Target::SetTo(ix, _) => format!("set:{}", options::key(*ix)?),
            Target::Act(on, _) => return on.key(),
            Target::Answer(_) | Target::Make(_) | Target::Example(_) => return None,
        })
    }

    fn from_key(st: &AppState, key: &str) -> Option<Self> {
        let (kind, name) = key.split_once(':')?;
        let id = || name.parse::<Id>().ok();
        Some(match kind {
            "cmd" => Target::Cmd(commands::commands(st).into_iter().map(|c| c.cmd).find(|c| format!("{c:?}") == name && commands::cmd_available(st, *c))?),
            "smart" => Target::Smart(Smart::ALL.into_iter().find(|s| format!("{s:?}") == name)?),
            "list" => Target::List(id()?),
            "folder" => Target::Folder(id()?),
            "sub" => {
                let (l, f) = name.split_once('/')?;
                Target::TaskFolder(l.parse().ok()?, f.parse().ok()?)
            }
            "tag" => Target::Tag(name.to_owned()),
            "task" => Target::Task(id()?),
            "event" => Target::Event(id()?, None),
            "note" => Target::Note(name.to_owned()),
            "dir" => Target::Dir(name.to_owned()),
            "page" => Target::Tab(options::tabs().map(|t| t.0).find(|t| format!("{t:?}") == name)?),
            "set" => Target::Setting(options::by_key(name)?),
            _ => return None,
        })
    }
}

/// The name of a favourite as Settings lists it; `None` when it is gone.
pub(crate) fn favourite_name(st: &AppState, key: &str) -> Option<(String, String)> {
    results::item(st, &Target::from_key(st, key)?).map(|it| (it.label, it.detail))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Icon {
    /// Drawn as `results::painted_icon` says.
    Glyph(&'static str),
    Painted(crate::icons::Icon),
    Dot(Color32),
}

/// Theme-independent colour role, resolved when drawing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Muted,
    Danger,
    Warn,
    Ok,
}

#[derive(Clone, Debug)]
struct Item {
    group: Group,
    target: Target,
    score: i32,
    label: String,
    /// Char indices of `label` to highlight.
    hl: Vec<usize>,
    detail: String,
    tone: Tone,
    /// What a setting is set to, on the right.
    value: String,
    /// Right-aligned hint (shortcut).
    hint: String,
    icon: Icon,
    /// Completed task: drawn dimmed and struck through.
    done: bool,
}

impl Item {
    fn new(group: Group, target: Target, label: impl Into<String>, icon: Icon) -> Self {
        Self {
            group,
            target,
            score: 0,
            label: label.into(),
            hl: Vec::new(),
            detail: String::new(),
            tone: Tone::Muted,
            value: String::new(),
            hint: String::new(),
            icon,
            done: false,
        }
    }
}

/// Another list in the bar, about one thing. Typing filters it.
#[derive(Clone, Debug, PartialEq)]
enum Page {
    /// What can be done to it.
    Actions(Target),
    /// What a setting can be.
    Values(usize),
    /// Which day a task or event goes to.
    Due(Box<Target>),
    /// Which list a task goes to.
    Places(Id),
}

/// Everything the cached results depend on besides the query. When any of it
/// changes while the palette is open, results are rebuilt.
#[derive(Clone, Debug, PartialEq)]
struct DataKey {
    tasks: usize,
    lists: usize,
    folders: usize,
    next_id: Id,
    notes: usize,
    focus: (Phase, bool),
    selected: Option<Id>,
    selection: Selection,
    show_completed: bool,
    theme: ThemeChoice,
    view: ViewMode,
    sort: SortBy,
    focus_mode: bool,
    section: Section,
    split: bool,
    /// The open note or document: the rows that print it or show its
    /// versions name it, and act on whatever is open.
    document: (Option<String>, Option<std::path::PathBuf>),
    /// Due labels ("Tomorrow") and overdue colors depend on the clock: the
    /// minute keeps both current without rebuilding on every frame.
    minute: NaiveDateTime,
}

impl DataKey {
    fn of(st: &AppState) -> Self {
        Self {
            tasks: st.store.tasks.len(),
            lists: st.store.lists.len(),
            folders: st.store.folders.len() + st.store.lists.iter().map(|l| l.folders.len()).sum::<usize>(),
            next_id: st.store.next_id,
            notes: st.notes.entries.len(),
            focus: (st.pomodoro.phase, st.pomodoro.is_paused()),
            selected: st.selected_task,
            selection: st.selection.clone(),
            show_completed: st.show_completed_setting(),
            theme: st.settings.theme,
            view: st.view(),
            sort: st.sort(),
            focus_mode: st.focus_mode,
            section: st.section,
            split: st.split.on(),
            document: (st.open_note.as_ref().map(|n| n.rel.clone()), st.outside.as_ref().map(|d| d.path.clone())),
            minute: st.now.with_second(0).and_then(|t| t.with_nanosecond(0)).unwrap_or(st.now),
        }
    }
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

const MAX_RESULTS: usize = 40;
const TEXT_SEARCH_DEBOUNCE: Duration = Duration::from_millis(180);
const HEADER_H: f32 = 28.0;

/// A page that is open, and what the list under it was at.
struct Layer {
    page: Page,
    query: String,
    highlight: usize,
}

/// Command bar state. Lives in `AppState::palette`.
#[derive(Default)]
pub struct Palette {
    pub open: bool,
    /// Was open last frame (detects open / close transitions).
    active: bool,
    /// First frame after opening: focus the field.
    focus_pending: bool,
    /// Put the cursor at the end of a query that wasn't typed, or select it.
    cursor: Option<Cursor>,
    query: String,
    highlight: usize,
    scroll_to_highlight: bool,
    items: Vec<Item>,
    title: String,
    /// Query and data the cached `items` were built for.
    built: Option<(String, DataKey)>,
    text: TextSearch,
    query_changed_at: Option<Instant>,
    /// Enter came before there was anything to choose. Typing on takes it back.
    early: Option<Asked>,
    pages: Vec<Layer>,
    usage: Usage,
    /// The last search, with `keep_query`, and the last answer, for `ans`.
    last_query: String,
    ans: Option<f64>,
}

enum Cursor {
    End,
    All,
}

impl Palette {
    pub fn toggle(&mut self) {
        self.open = !self.open;
    }

    /// Called on the first frame after opening.
    fn begin(&mut self, st: &AppState) {
        let bar = &st.settings.command_bar;
        self.active = true;
        self.focus_pending = true;
        self.query = if bar.keep_query { std::mem::take(&mut self.last_query) } else { String::new() };
        self.cursor = (!self.query.is_empty()).then_some(Cursor::All);
        self.highlight = 0;
        self.scroll_to_highlight = false;
        self.built = None;
        self.query_changed_at = None;
        self.usage = if bar.learn { st.storage.load_bar_usage() } else { Usage::default() };
    }

    /// Free everything held while open.
    fn release(&mut self, st: &AppState) {
        let mut query = std::mem::take(&mut self.query);
        if let Some(first) = self.pages.first_mut() {
            query = std::mem::take(&mut first.query);
        }
        if self.usage.dirty {
            // Only the order of results is lost if this fails.
            let _ = st.storage.save_bar_usage(&self.usage);
        }
        let last_query = if st.settings.command_bar.keep_query { query } else { String::new() };
        *self = Self { open: self.open, last_query, ans: self.ans, ..Self::default() };
    }

    /// Search inside notes, once typing pauses, if the query needs it.
    /// Returns `true` when what was found changed.
    fn update_text_search(&mut self, ctx: &egui::Context, st: &AppState) -> bool {
        if !self.pages.is_empty() {
            return false;
        }
        let Some(needle) = results::wants_text(st, &self.query) else {
            let had = !self.text.hits.is_empty();
            self.text.clear();
            return had;
        };
        let waited = self.query_changed_at.map_or(TEXT_SEARCH_DEBOUNCE, |t| t.elapsed());
        if waited < TEXT_SEARCH_DEBOUNCE {
            ctx.request_repaint_after(TEXT_SEARCH_DEBOUNCE - waited);
        } else if self.text.start(ctx, &st.notes, &needle) {
            return true;
        }
        self.text.poll()
    }

    fn waits_for_text(&self, st: &AppState) -> bool {
        self.pages.is_empty() && results::wants_text(st, &self.query).is_some_and(|n| !self.text.settled(&n))
    }

    fn rebuild_if_needed(&mut self, st: &AppState, force: bool) {
        let key = DataKey::of(st);
        let same_query = self.built.as_ref().is_some_and(|(q, _)| *q == self.query);
        if !force && same_query && self.built.as_ref().is_some_and(|(_, k)| *k == key) {
            return;
        }
        let with = With { usage: &self.usage, text: &self.text, waiting: self.waits_for_text(st), ans: self.ans };
        let built = match self.pages.last() {
            Some(layer) => results::page(st, &layer.page, &self.query),
            None => results::build(st, &self.query, &with),
        };
        // Rows that come in later don't move what is chosen.
        let chosen = self.items.get(self.highlight).map(|it| it.target.clone()).filter(|_| same_query);
        self.items = built.items;
        self.title = built.title;
        if let Some(i) = chosen.and_then(|t| self.items.iter().position(|it| it.target == t)) {
            self.highlight = i;
        }
        if self.built.is_some() && !same_query {
            // egui restores the old scroll offset: bring the first row into view.
            self.highlight = 0;
            self.scroll_to_highlight = true;
        }
        self.built = Some((self.query.clone(), key));
        self.highlight = self.highlight.min(self.items.len().saturating_sub(1));
    }

    /// Move the highlight: `step` ±1 wraps around, larger steps clamp.
    fn navigate(&mut self, step: i32) {
        let n = self.items.len();
        if n == 0 || step == 0 {
            return;
        }
        let cur = self.highlight.min(n - 1) as i64;
        let next = if step.abs() == 1 {
            (cur + i64::from(step)).rem_euclid(n as i64)
        } else {
            (cur + i64::from(step)).clamp(0, n as i64 - 1)
        };
        self.highlight = next as usize;
        self.scroll_to_highlight = true;
    }

    fn push(&mut self, page: Page) {
        let query = std::mem::take(&mut self.query);
        self.pages.push(Layer { page, query, highlight: std::mem::take(&mut self.highlight) });
        self.items.clear();
        self.built = None;
        self.scroll_to_highlight = true;
    }

    /// Leave the page shown. `false` when there is none.
    fn back(&mut self) -> bool {
        let Some(layer) = self.pages.pop() else { return false };
        self.query = layer.query;
        self.highlight = layer.highlight;
        self.items.clear();
        self.built = None;
        self.cursor = Some(Cursor::End);
        self.scroll_to_highlight = true;
        true
    }

    /// Do `act` to `target`, or what Enter does. Returns `true` to close.
    fn run(&mut self, ctx: &egui::Context, st: &mut AppState, target: &Target, act: Option<&Act>) -> bool {
        if st.settings.command_bar.learn {
            if let Some(key) = target.key() {
                self.usage.note(key, st.today);
            }
        }
        if let Target::Answer(a) = target {
            self.ans = a.value.or(self.ans);
        }
        let after = match (self.pages.last().map(|l| &l.page), target) {
            // Choosing from the page of a setting's values shows there.
            (Some(Page::Values(_)), Target::SetTo(ix, value)) if matches!(act, None | Some(Act::Open)) => match options::set(ctx, st, *ix, *value) {
                Ok(()) => After::Back,
                Err(why) => {
                    st.toast(why);
                    After::Stay
                }
            },
            _ => match act {
                Some(act) => actions::perform(ctx, st, target, act),
                None => actions::activate(ctx, st, target),
            },
        };
        let on_actions = matches!(self.pages.last(), Some(Layer { page: Page::Actions(_), .. }));
        match after {
            After::Close => return true,
            After::Stay if !on_actions => self.built = None,
            After::Stay | After::Back => {
                self.back();
            }
            After::Push(page) => self.push(page),
            After::Type(text) => {
                self.pages.clear();
                self.query = text;
                self.cursor = Some(Cursor::End);
                self.built = None;
                self.highlight = 0;
            }
        }
        false
    }
}

// ---------------------------------------------------------------------------
// UI
// ---------------------------------------------------------------------------

/// Draw the bar (when open) and handle its input.
pub fn show(ctx: &egui::Context, st: &mut AppState) {
    if !st.palette.open && !st.palette.active {
        return;
    }
    // Work on the palette outside `st` so commands can borrow `st` freely.
    let mut p = std::mem::take(&mut st.palette);
    if !p.active {
        p.begin(st);
    }
    if !p.open || ui_frame(ctx, st, &mut p) {
        p.open = false;
        p.release(st);
    }
    // A command may have toggled the palette meanwhile; closing wins.
    st.palette = p;
}

#[derive(Default)]
struct Keys {
    esc: bool,
    step: i32,
    enter: bool,
    /// Ctrl or Command with Enter.
    second: bool,
    actions: bool,
    back: bool,
}

/// Keys are consumed before the text field sees them (no cursor jumps).
fn keys(ctx: &egui::Context, can_go_back: bool) -> Keys {
    ctx.input_mut(|i| {
        let mut k = Keys { esc: i.consume_key(Modifiers::NONE, Key::Escape), ..Keys::default() };
        k.back = i.count_and_consume_key(Modifiers::SHIFT, Key::Tab) > 0;
        k.actions = i.count_and_consume_key(Modifiers::NONE, Key::Tab) > 0;
        let up = i.count_and_consume_key(Modifiers::NONE, Key::ArrowUp) as i32;
        let down = i.count_and_consume_key(Modifiers::NONE, Key::ArrowDown) as i32;
        k.step = down - up;
        if i.consume_key(Modifiers::NONE, Key::PageUp) {
            k.step = -5;
        }
        if i.consume_key(Modifiers::NONE, Key::PageDown) {
            k.step = 5;
        }
        k.second = i.consume_key(Modifiers::COMMAND, Key::Enter);
        k.enter = i.consume_key(Modifiers::NONE, Key::Enter);
        k.back |= can_go_back && i.consume_key(Modifiers::NONE, Key::Backspace);
        k
    })
}

/// What was asked of a row this frame.
enum Asked {
    Enter,
    Second,
    Actions,
}

/// One frame of the open bar. Returns `true` to close it.
fn ui_frame(ctx: &egui::Context, st: &mut AppState, p: &mut Palette) -> bool {
    let k = keys(ctx, !p.pages.is_empty() && p.query.is_empty());
    if k.esc && !p.back() {
        return true;
    }
    if k.back {
        p.back();
    }

    let (wide, tall, row_h) = config::Size::from_id(&st.settings.command_bar.size).measures();
    let screen = ctx.content_rect();
    let width = (screen.width() - 48.0).clamp(100.0, wide);
    let top = (screen.height() * 0.12).clamp(12.0, 96.0);
    let list_max_h = (screen.height() - top - 150.0).clamp(90.0, tall);
    let id = egui::Id::new("tempo_palette");
    let area = egui::Modal::default_area(id).anchor(Align2::CENTER_TOP, egui::vec2(0.0, top));
    let dark = ctx.global_style().visuals.dark_mode;
    let frame = egui::Frame::window(&ctx.global_style()).inner_margin(egui::Margin::same(12));

    let mut asked: Option<(usize, Asked)> = None;
    let modal = egui::Modal::new(id)
        .area(area)
        .frame(frame)
        .backdrop_color(Color32::from_black_alpha(if dark { 110 } else { 60 }))
        .show(ctx, |ui| {
            ui.set_width(width);
            let pal = theme::palette(ui, &st.settings);
            if query_field(ui, st, p, id.with("query"), &pal) {
                p.query_changed_at = Some(Instant::now());
                p.early = None;
            }

            let hits_changed = p.update_text_search(ui.ctx(), st);
            p.rebuild_if_needed(st, hits_changed);
            p.navigate(k.step);
            if !p.items.is_empty() {
                let at = p.highlight.min(p.items.len() - 1);
                let early = p.early.take().map(|how| (0, how));
                asked = early.or([(k.second, Asked::Second), (k.enter, Asked::Enter), (k.actions, Asked::Actions)].into_iter().find(|a| a.0).map(|a| (at, a.1)));
            } else if !p.waits_for_text(st) {
                p.early = None;
            } else if k.enter || k.second {
                // What it does is known once the notes were searched.
                p.early = Some(if k.second { Asked::Second } else { Asked::Enter });
                p.query_changed_at = None;
                ui.ctx().request_repaint();
            }

            ui.add_space(4.0);
            ui.separator();

            if p.items.is_empty() {
                empty_state(ui, st, p, &pal);
            } else {
                let pointer_moved = ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO);
                egui::ScrollArea::vertical()
                    .id_salt("palette_results")
                    .max_height(list_max_h)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let mut last_group = None;
                        for idx in 0..p.items.len() {
                            let group = p.items[idx].group;
                            if last_group != Some(group) {
                                let title = if matches!(group, Group::Page | Group::Found) { crate::widgets::ellipsize(&p.title, 70).to_uppercase() } else { group.title().to_owned() };
                                section_header(ui, &title, last_group.is_none(), &pal);
                                last_group = Some(group);
                            }
                            let resp = result_row(ui, &p.items[idx], idx == p.highlight, row_h, &pal);
                            if resp.hovered() && pointer_moved {
                                p.highlight = idx;
                            }
                            if p.scroll_to_highlight && idx == p.highlight {
                                ui.scroll_to_rect(resp.rect, None);
                            }
                            if resp.clicked() {
                                let second = ui.input(|i| i.modifiers.command);
                                asked = Some((idx, if second { Asked::Second } else { Asked::Enter }));
                            } else if resp.secondary_clicked() {
                                asked = Some((idx, Asked::Actions));
                            }
                        }
                    });
                p.scroll_to_highlight = false;
            }

            ui.add_space(2.0);
            ui.separator();
            if footer(ui, st, p, &pal) {
                asked = Some((p.highlight, Asked::Actions));
            }
        });

    if let Some((i, how)) = asked {
        let Some(target) = p.items.get(i).map(|it| it.target.clone()) else { return false };
        p.highlight = i;
        ctx.request_repaint();
        return match how {
            Asked::Enter => p.run(ctx, st, &target, None),
            Asked::Second => match target.acts(st).get(1) {
                Some(act) => p.run(ctx, st, &target, Some(act)),
                None => p.run(ctx, st, &target, None),
            },
            Asked::Actions => {
                // An action or a choice has none of its own.
                if p.pages.is_empty() {
                    let on = if let Target::Act(on, _) = target { *on } else { target };
                    if on.acts(st).len() > 1 {
                        p.push(Page::Actions(on));
                    }
                }
                false
            }
        };
    }
    modal.should_close()
}

/// The field, with where it looks beside it. `true` when the text changed.
fn query_field(ui: &mut egui::Ui, st: &AppState, p: &mut Palette, id: egui::Id, pal: &theme::Palette) -> bool {
    let hint = match (p.pages.last().map(|l| &l.page), st.settings.tasks_section, st.settings.notes_section) {
        (Some(Page::Actions(_)), ..) => "Find an action\u{2026}",
        (Some(Page::Values(ix)), ..) if matches!(options::kind(*ix), Some(options::Kind::Number { .. })) => "Type a number\u{2026}",
        (Some(Page::Values(_)), ..) => "Find a choice\u{2026}",
        (Some(Page::Due(_)), ..) => "Type a day, like \u{201c}fri\u{201d} or \u{201c}june 5 at 3pm\u{201d}",
        (Some(Page::Places(_)), ..) => "Find a list\u{2026}",
        (_, true, false) => "Search tasks, add one, or ask\u{2026}",
        (_, false, true) => "Search notes, make one, or ask\u{2026}",
        _ => "Search, create, calculate or ask\u{2026}",
    };
    let resp = ui
        .horizontal(|ui| {
            let back = !p.pages.is_empty();
            if back {
                if crate::icons::button(ui, crate::icons::Icon::Back, false, "Back (Esc)").clicked() {
                    p.back();
                }
            } else {
                let (icon, _) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), Sense::hover());
                crate::icons::paint_sized(ui.painter(), icon.center(), crate::icons::Icon::Find, pal.muted, 15.0);
            }
            let (scope, _) = parse_query(&p.query);
            let scoped = scope != Scope::All && !back && ui.available_width() >= 260.0;
            let pill_w = if scoped { 120.0 } else { 0.0 };
            let te = egui::TextEdit::singleline(&mut p.query)
                .id(id)
                .hint_text(hint)
                .font(FontId::proportional(16.0))
                .char_limit(200)
                .frame(egui::Frame::NONE)
                .desired_width((ui.available_width() - pill_w).max(80.0));
            let r = ui.add(te);
            if scoped {
                crate::widgets::pill(ui, scope.label(), pal.accent);
            }
            r
        })
        .inner;
    if p.focus_pending {
        // Requested after the field was laid out, so the key that opened
        // the bar (e.g. "/") is not typed into it.
        resp.request_focus();
        p.focus_pending = false;
    } else if ui.memory(|m| m.focused().is_none()) {
        // Keep typing going to the field after clicks on blank areas.
        resp.request_focus();
    }
    if let Some(cursor) = p.cursor.take() {
        use egui::text::{CCursor, CCursorRange};
        let end = CCursor::new(p.query.chars().count());
        let range = match cursor {
            Cursor::End => CCursorRange::one(end),
            Cursor::All => CCursorRange::two(CCursor::new(0), end),
        };
        let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
        state.cursor.set_char_range(Some(range));
        egui::TextEdit::store_state(ui.ctx(), id, state);
    }
    // Keep Esc / arrows / Tab with the bar while the field has focus
    // (otherwise egui drops focus on Esc and the app handles the key).
    ui.memory_mut(|m| {
        m.set_focus_lock_filter(resp.id, EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true })
    });
    resp.changed()
}

fn empty_state(ui: &mut egui::Ui, st: &AppState, p: &Palette, pal: &theme::Palette) {
    let (scope, text) = parse_query(&p.query);
    ui.add_space(14.0);
    ui.vertical_centered(|ui| {
        let msg = match scope {
            _ if !p.pages.is_empty() => "Nothing here matches.".to_owned(),
            _ if !p.title.is_empty() => p.title.clone(),
            _ if p.waits_for_text(st) => "Looking in your notes\u{2026}".to_owned(),
            Scope::Math if text.is_empty() => "Type a sum, like 15% of 240 or 5 miles in km.".to_owned(),
            Scope::Math => "That isn\u{2019}t a sum yet.".to_owned(),
            Scope::Tags if text.is_empty() => "No tags yet. Add #tags to tasks to group them.".to_owned(),
            Scope::Notes if text.is_empty() => "No notes yet.".to_owned(),
            _ if text.is_empty() => "Type to search.".to_owned(),
            _ => format!("No results for \u{201c}{}\u{201d}", crate::widgets::ellipsize(text, 40)),
        };
        ui.label(egui::RichText::new(msg).color(pal.muted));
        if p.pages.is_empty() {
            let searching = p.waits_for_text(st);
            let tip = if searching { "Searching inside notes\u{2026}" } else { "Type ? to see what you can do here." };
            ui.label(egui::RichText::new(tip).small().color(pal.muted));
        }
    });
    ui.add_space(14.0);
}

fn section_header(ui: &mut egui::Ui, title: &str, first: bool, pal: &theme::Palette) {
    let h = if first { HEADER_H - 4.0 } else { HEADER_H };
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), h), Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().text(egui::pos2(rect.left() + 8.0, rect.bottom() - 4.0), Align2::LEFT_BOTTOM, title, FontId::proportional(10.5), pal.muted);
    }
}

fn tone_color(t: Tone, pal: &theme::Palette) -> Color32 {
    match t {
        Tone::Muted => pal.muted,
        Tone::Danger => pal.danger,
        Tone::Warn => pal.warn,
        Tone::Ok => pal.ok,
    }
}

/// Append `text` to `job`, styling the chars at `hl` (ascending char indices).
fn append_highlighted(job: &mut LayoutJob, text: &str, hl: &[usize], base: &TextFormat, strong: &TextFormat) {
    let mut k = 0;
    let mut run_start = 0usize;
    let mut run_hl = false;
    for (ci, (bi, _)) in text.char_indices().enumerate() {
        while k < hl.len() && hl[k] < ci {
            k += 1;
        }
        let is_hl = k < hl.len() && hl[k] == ci;
        if ci == 0 {
            run_hl = is_hl;
        } else if is_hl != run_hl {
            job.append(&text[run_start..bi], 0.0, if run_hl { strong.clone() } else { base.clone() });
            run_start = bi;
            run_hl = is_hl;
        }
    }
    if run_start < text.len() {
        job.append(&text[run_start..], 0.0, if run_hl { strong.clone() } else { base.clone() });
    }
}

fn result_row(ui: &mut egui::Ui, it: &Item, highlighted: bool, height: f32, pal: &theme::Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, highlighted, format!("{} {} {}", it.label, it.value, it.detail)));
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let painter = ui.painter();
    let text_color = ui.visuals().text_color();
    if highlighted {
        painter.rect_filled(rect, theme::radius(), pal.accent.gamma_multiply(if ui.visuals().dark_mode { 0.22 } else { 0.14 }));
    }

    // Icon.
    let icon_c = egui::pos2(rect.left() + 18.0, rect.center().y);
    let icon_color = if it.done { pal.muted } else { text_color.gamma_multiply(0.8) };
    match it.icon {
        Icon::Dot(c) => {
            painter.circle_filled(icon_c, 4.5, c);
        }
        Icon::Painted(icon) => crate::icons::paint(painter, icon_c, icon, icon_color),
        Icon::Glyph(g) => {
            match results::painted_icon(g) {
                Some(icon) => crate::icons::paint(painter, icon_c, icon, icon_color),
                None => {
                    painter.text(icon_c, Align2::CENTER_CENTER, g, FontId::proportional(14.0), icon_color);
                }
            }
        }
    }

    // Hint on the right.
    let mut right = rect.right() - 12.0;
    if !it.hint.is_empty() && rect.width() > 288.0 {
        let g = painter.layout_no_wrap(it.hint.clone(), FontId::proportional(11.5), pal.muted);
        let pos = egui::pos2(right - g.size().x, rect.center().y - g.size().y * 0.5);
        let bg = Rect::from_min_size(pos, g.size()).expand2(egui::vec2(5.0, 2.0));
        painter.rect_filled(bg, theme::radius() * 0.65, ui.visuals().widgets.inactive.weak_bg_fill);
        right = bg.left() - 8.0;
        painter.galley(pos, g, pal.muted);
    }

    // What it is set to.
    if !it.value.is_empty() && rect.width() > 288.0 {
        let color = if it.value == "Off" { pal.muted } else { pal.accent };
        let g = painter.layout_no_wrap(crate::widgets::ellipsize(&it.value, 28), FontId::proportional(12.5), color);
        let pos = egui::pos2(right - g.size().x, rect.center().y - g.size().y * 0.5);
        right = pos.x - 10.0;
        painter.galley(pos, g, color);
    }

    // Label (matched chars highlighted) + detail, elided to fit.
    let left = rect.left() + 34.0;
    let label_color = if it.done { pal.muted } else { text_color };
    let base = TextFormat {
        font_id: FontId::proportional(14.0),
        color: label_color,
        strikethrough: if it.done { Stroke::new(1.0, pal.muted) } else { Stroke::NONE },
        ..Default::default()
    };
    let strong = TextFormat { font_id: theme::bold(14.0), color: pal.accent, ..base.clone() };
    let mut job = LayoutJob::default();
    append_highlighted(&mut job, &it.label, &it.hl, &base, &strong);
    if !it.detail.is_empty() {
        let fmt = TextFormat { font_id: FontId::proportional(12.0), color: tone_color(it.tone, pal), ..Default::default() };
        job.append("   ", 0.0, fmt.clone());
        job.append(&it.detail, 0.0, fmt);
    }
    job.wrap = TextWrapping::truncate_at_width((right - left).max(20.0));
    let galley = painter.layout_job(job);
    let pos = egui::pos2(left, rect.center().y - galley.size().y * 0.5);
    painter.galley(pos, galley, label_color);

    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// What the keys do to the chosen row. `true` when "Actions" was clicked.
fn footer(ui: &mut egui::Ui, st: &AppState, p: &Palette, pal: &theme::Palette) -> bool {
    let mut clicked = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        let small = |s: &str| egui::RichText::new(s).small().color(pal.muted);
        let key = |ui: &mut egui::Ui, keys: &str, does: &str| {
            let text = egui::RichText::new(keys).small().color(ui.visuals().text_color().gamma_multiply(0.8));
            ui.label(text);
            ui.label(small(does));
            ui.add_space(8.0);
        };
        let width = ui.available_width();
        let target = p.items.get(p.highlight).map(|it| &it.target);
        let acts = target.map(|t| t.acts(st)).unwrap_or_default();
        if let (Some(t), Some(first)) = (target, acts.first()) {
            key(ui, "Enter", &first.label(st, t));
            if let Some(second) = acts.get(1).filter(|_| width > 420.0) {
                let chord = crate::shortcuts::Chord::from_event(Key::Enter, Modifiers::COMMAND).map(|c| c.label()).unwrap_or_default();
                key(ui, &chord, &second.label(st, t));
            }
        }
        if p.pages.is_empty() && acts.len() > 1 && width > 265.0 {
            let text = egui::RichText::new("Tab").small().color(ui.visuals().text_color().gamma_multiply(0.8));
            ui.label(text);
            clicked = ui.add(egui::Button::new(small("All actions")).frame(false).small()).on_hover_text("Everything you can do with this (or right-click it)").clicked();
        }
        if width < 480.0 {
            return;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(small(if p.pages.is_empty() { "? for examples" } else { "Esc to go back" }));
        });
    });
    clicked
}
