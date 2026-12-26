//! Command palette and global search (Ctrl/Cmd+K, or `/` outside text fields).
//!
//! * One fuzzy matcher ([`fuzzy_score`]) ranks commands, lists, folders,
//!   tags, tasks and note names. Note *contents* are searched on disk with
//!   `NoteStore::search` (one file at a time, so memory stays flat), only for
//!   queries of 3+ characters, and debounced so fast typing does not re-read
//!   every note on each keystroke.
//! * Prefixes narrow the scope: `>` commands, `#` tags, `@` lists & folders,
//!   `/` notes.
//! * Nothing is computed while the palette is closed and every cache is freed
//!   when it closes. While it is open, results are rebuilt only when the query
//!   (or the underlying data) changes, never on every frame.

use std::borrow::Cow;
use chrono::{NaiveDateTime, Timelike};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, text::LayoutJob, text::TextWrapping, Align2, Color32, EventFilter, FontId, Key, Modifiers, Rect, Sense,
    Stroke, TextFormat,
};

use crate::model::{Id, SortBy, TaskPlace, ThemeChoice, ViewMode};
use crate::pomodoro::{self, Phase};
use crate::shortcuts::Action as Shortcut;
use crate::split::Request;
use crate::state::{AppState, NameDialog, Section, Selection, Smart};
use crate::theme;

// ---------------------------------------------------------------------------
// Fuzzy matching (pure, unit-tested)
// ---------------------------------------------------------------------------

/// Longest query (ignoring whitespace) scored with the full algorithm.
const MAX_Q: usize = 48;
/// Longest candidate for which match positions (highlighting) are traced.
const MAX_TRACE: usize = 1024;
const NEG: i32 = i32::MIN / 4;
const SCORE_MATCH: i32 = 16;
const BONUS_BOUNDARY: i32 = 10;
const BONUS_CAMEL: i32 = 7;
const BONUS_FIRST: i32 = 8;
const BONUS_CONSECUTIVE: i32 = 6;
const GAP_START: i32 = 3;
const GAP_EXTEND: i32 = 1;
/// Leading unmatched characters cost 1 point each, up to this many.
const LEAD_MAX: usize = 9;
/// Length tie-break: `min(len, 64) / 8` points, so shorter names win ties.
const LEN_PENALTY_CAP: usize = 64;

/// Lowercase a single character, keeping a 1:1 char mapping (multi-char
/// lowercase expansions such as `İ` keep only their first char).
fn lower1(c: char) -> char {
    if c.is_ascii() {
        c.to_ascii_lowercase()
    } else {
        // Simple case folding: final sigma folds like the other lowercase sigma.
        match c.to_lowercase().next().unwrap_or(c) {
            '\u{3c2}' => '\u{3c3}',
            l => l,
        }
    }
}

/// Lowercase with [`lower1`] semantics (char count is preserved).
pub fn fold_lower(s: &str) -> String {
    s.chars().map(lower1).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CharClass {
    Space,
    Punct,
    Lower,
    Upper,
    Digit,
    /// Letters without case (CJK, …).
    Letter,
}

fn char_class(c: char) -> CharClass {
    if c.is_whitespace() {
        CharClass::Space
    } else if c.is_lowercase() {
        CharClass::Lower
    } else if c.is_uppercase() {
        CharClass::Upper
    } else if c.is_numeric() {
        CharClass::Digit
    } else if c.is_alphabetic() {
        CharClass::Letter
    } else {
        CharClass::Punct
    }
}

/// Bonus for matching a character that starts a "word".
fn boundary_bonus(prev: Option<CharClass>, cur: CharClass) -> i32 {
    use CharClass::*;
    match (prev, cur) {
        (None | Some(Space), _) => BONUS_BOUNDARY,
        (Some(Punct), Lower | Upper | Digit | Letter) => BONUS_BOUNDARY,
        (Some(Lower), Upper) => BONUS_CAMEL,
        (Some(Lower | Upper | Letter), Digit) | (Some(Digit), Lower | Upper | Letter) => BONUS_CAMEL,
        _ => 0,
    }
}

/// Query chars (lowercased, whitespace removed). `None` if longer than [`MAX_Q`].
fn prep_query(query: &str, buf: &mut [char; MAX_Q]) -> Option<usize> {
    let mut m = 0;
    for c in query.chars().filter(|c| !c.is_whitespace()) {
        if m == MAX_Q {
            return None;
        }
        buf[m] = lower1(c);
        m += 1;
    }
    Some(m)
}

/// Greedy left-most subsequence test; fills `out` with char positions.
fn greedy_positions<I: Iterator<Item = char>>(query: I, cand: &str, mut out: Option<&mut Vec<usize>>) -> bool {
    let mut q = query.filter(|c| !c.is_whitespace()).map(lower1).peekable();
    for (i, c) in cand.chars().enumerate() {
        match q.peek() {
            None => break,
            Some(&qc) if qc == lower1(c) => {
                if let Some(o) = out.as_deref_mut() {
                    o.push(i);
                }
                q.next();
            }
            Some(_) => {}
        }
    }
    q.peek().is_none()
}

/// Core scorer: an affine-gap alignment over (candidate char × query char)
/// with only `O(query)` state, so scoring allocates nothing. With `trace`,
/// the best alignment's char positions are written out (for highlighting).
fn score_impl(q: &[char], cand: &str, trace: Option<&mut Vec<usize>>) -> Option<i32> {
    let m = q.len();
    if m == 0 {
        return Some(0);
    }
    // Cheap rejection before the quadratic part.
    if !greedy_positions(q.iter().copied(), cand, None) {
        return None;
    }
    let tracing = trace.is_some() && cand.chars().count() <= MAX_TRACE;
    // `ms[j]`: best score with q[j] matched exactly at the previous char.
    // `gs[j]`: best score with q[j] matched earlier and a gap running since.
    // `mb[j]`: bonus of the run `ms[j]` belongs to (inherited by consecutive chars).
    let mut ms = [NEG; MAX_Q];
    let mut gs = [NEG; MAX_Q];
    let mut mb = [0i32; MAX_Q];
    // Decisions per (i, j) when tracing: bit 0 = match came from the
    // consecutive path, bit 1 = gap state started at a match.
    let mut dec: Vec<u8> = Vec::new();
    let (mut best, mut best_i) = (NEG, 0usize);
    let mut prev = None;
    let mut n = 0usize;
    for (i, c) in cand.chars().enumerate() {
        let lc = lower1(c);
        let cls = char_class(c);
        let b = boundary_bonus(prev, cls);
        if tracing {
            dec.resize((i + 1) * m, 0);
        }
        for j in (0..m).rev() {
            let mut d = 0u8;
            let from_m = if ms[j] > NEG { ms[j] - GAP_START } else { NEG };
            let from_g = if gs[j] > NEG { gs[j] - GAP_EXTEND } else { NEG };
            let ng = if from_m > NEG && from_m >= from_g {
                d |= 2;
                from_m
            } else {
                from_g
            };
            let (nm, nb) = if lc != q[j] {
                (NEG, 0)
            } else if j == 0 {
                let lead = i.min(LEAD_MAX) as i32;
                let first = if i == 0 { BONUS_FIRST } else { 0 };
                (SCORE_MATCH + b + first - lead, b)
            } else {
                let run = b.max(mb[j - 1]).max(BONUS_CONSECUTIVE);
                let cons = if ms[j - 1] > NEG { ms[j - 1] + SCORE_MATCH + run } else { NEG };
                let gap = if gs[j - 1] > NEG { gs[j - 1] + SCORE_MATCH + b } else { NEG };
                if cons > NEG && cons >= gap {
                    d |= 1;
                    (cons, run)
                } else if gap > NEG {
                    (gap, b)
                } else {
                    (NEG, 0)
                }
            };
            ms[j] = nm;
            mb[j] = nb;
            gs[j] = ng;
            if tracing {
                dec[i * m + j] = d;
            }
        }
        if ms[m - 1] > best {
            best = ms[m - 1];
            best_i = i;
        }
        prev = Some(cls);
        n = i + 1;
    }
    if best <= NEG {
        return None;
    }
    if let Some(out) = trace {
        out.clear();
        if tracing {
            backtrack(&dec, m, best_i, out);
        } else {
            greedy_positions(q.iter().copied(), cand, Some(out));
        }
    }
    Some(best - (n.min(LEN_PENALTY_CAP) / 8) as i32)
}

/// Walk the decision table back from the best end position.
fn backtrack(dec: &[u8], m: usize, end: usize, out: &mut Vec<usize>) {
    let (mut i, mut j, mut in_match) = (end, m - 1, true);
    loop {
        let d = dec.get(i * m + j).copied().unwrap_or(0);
        if in_match {
            out.push(i);
            if j == 0 || i == 0 {
                break;
            }
            in_match = d & 1 != 0;
            i -= 1;
            j -= 1;
        } else {
            if i == 0 {
                break;
            }
            in_match = d & 2 != 0;
            i -= 1;
        }
    }
    out.reverse();
}

/// Fuzzy match score of `candidate` for `query_lower`, or `None` if the
/// query is not a (case-insensitive) subsequence of the candidate.
///
/// Higher is better. Matches at word starts (after spaces/punctuation, at
/// camelCase humps and letter/digit changes), runs of consecutive chars and
/// prefixes earn bonuses; gaps between matched chars and leading unmatched
/// chars cost points; shorter candidates win ties. Whitespace in the query is
/// ignored ("go no" matches "Go to Notes"). An empty query scores `Some(0)`.
pub fn fuzzy_score(query_lower: &str, candidate: &str) -> Option<i32> {
    let mut buf = [' '; MAX_Q];
    match prep_query(query_lower, &mut buf) {
        Some(m) => score_impl(&buf[..m], candidate, None),
        None => greedy_positions(query_lower.chars(), candidate, None).then_some(0),
    }
}

/// Like [`fuzzy_score`], also returning the matched char indices (ascending)
/// of the best alignment, for highlighting.
pub fn fuzzy_indices(query_lower: &str, candidate: &str) -> Option<(i32, Vec<usize>)> {
    let mut buf = [' '; MAX_Q];
    let mut pos = Vec::new();
    let score = match prep_query(query_lower, &mut buf) {
        Some(m) => score_impl(&buf[..m], candidate, Some(&mut pos))?,
        None => {
            if !greedy_positions(query_lower.chars(), candidate, Some(&mut pos)) {
                return None;
            }
            0
        }
    };
    Some((score, pos))
}

/// Minimum score shown for a query of `m` (non-space) chars: filters out
/// matches scattered thinly across long names. Single chars show everything.
fn min_score(m: usize) -> i32 {
    if m <= 1 { i32::MIN } else { 5 * m as i32 }
}

/// Char positions of the first case-insensitive occurrence of `needle` in `hay`.
fn substring_positions(hay: &str, needle: &str) -> Vec<usize> {
    let n: Vec<char> = needle.chars().map(lower1).collect();
    let h: Vec<char> = hay.chars().map(lower1).collect();
    if n.is_empty() || n.len() > h.len() {
        return Vec::new();
    }
    (0..=h.len() - n.len())
        .find(|&s| h[s..s + n.len()] == n[..])
        .map(|s| (s..s + n.len()).collect())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Query parsing
// ---------------------------------------------------------------------------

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
}

impl Scope {
    fn label(self) -> &'static str {
        match self {
            Scope::All => "",
            Scope::Commands => "Commands",
            Scope::Tags => "Tags",
            Scope::Places => "Lists & folders",
            Scope::Notes => "Notes",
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
        _ => return (Scope::All, t.trim()),
    };
    (scope, chars.as_str().trim())
}

// ---------------------------------------------------------------------------
// Results
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Group {
    Commands,
    Places,
    Tasks,
    Events,
    Notes,
    NoteText,
}

impl Group {
    const ALL: [Group; 6] = [Group::Commands, Group::Places, Group::Tasks, Group::Events, Group::Notes, Group::NoteText];
    fn title(self) -> &'static str {
        match self {
            Group::Commands => "COMMANDS",
            Group::Places => "LISTS, FOLDERS & TAGS",
            Group::Tasks => "TASKS",
            Group::Events => "EVENTS",
            Group::Notes => "NOTES",
            Group::NoteText => "IN NOTES",
        }
    }
    fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cmd {
    Go(Smart),
    View(ViewMode),
    NewTask,
    NewNote,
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

#[derive(Clone, Debug, PartialEq)]
enum Target {
    Cmd(Cmd),
    Smart(Smart),
    List(Id),
    Folder(Id),
    TaskFolder(Id, Id),
    Tag(String),
    Task(Id),
    Event(Id),
    Note(String),
    NoteLine(String, usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Icon {
    Glyph(&'static str),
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
            hint: String::new(),
            icon,
            done: false,
        }
    }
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
// Palette state
// ---------------------------------------------------------------------------

const MAX_RESULTS: usize = 40;
const NOTE_TEXT_LIMIT: usize = 20;
const NOTE_TEXT_MIN_CHARS: usize = 3;
const TEXT_SEARCH_DEBOUNCE: Duration = Duration::from_millis(180);
const ROW_H: f32 = 32.0;
const HEADER_H: f32 = 28.0;

/// Command palette state. Lives in `AppState::palette`.
#[derive(Default)]
pub struct Palette {
    pub open: bool,
    /// Was open last frame (detects open / close transitions).
    active: bool,
    /// First frame after opening: focus the field.
    focus_pending: bool,
    query: String,
    highlight: usize,
    scroll_to_highlight: bool,
    items: Vec<Item>,
    /// Query and data the cached `items` were built for.
    built: Option<(String, DataKey)>,
    /// Note text matches and the needle they belong to.
    note_hits: Vec<(String, usize, String)>,
    note_hits_for: String,
    query_changed_at: Option<Instant>,
}

impl Palette {
    pub fn toggle(&mut self) {
        self.open = !self.open;
    }

    /// Called on the first frame after opening.
    fn begin(&mut self) {
        self.active = true;
        self.focus_pending = true;
        self.query.clear();
        self.highlight = 0;
        self.scroll_to_highlight = false;
        self.built = None;
        self.query_changed_at = None;
    }

    /// Free everything held while open.
    fn release(&mut self) {
        self.active = false;
        self.focus_pending = false;
        self.query = String::new();
        self.items = Vec::new();
        self.built = None;
        self.note_hits = Vec::new();
        self.note_hits_for = String::new();
        self.query_changed_at = None;
        self.highlight = 0;
    }

    /// Run the (debounced) note text search if the query needs it.
    /// Returns `true` when the cached hits changed.
    fn update_text_search(&mut self, ctx: &egui::Context, st: &AppState) -> bool {
        let (scope, text) = parse_query(&self.query);
        let needle = text.to_lowercase();
        let wanted = matches!(scope, Scope::All | Scope::Notes) && needle.chars().count() >= NOTE_TEXT_MIN_CHARS;
        if !wanted {
            let had = !self.note_hits.is_empty() || !self.note_hits_for.is_empty();
            self.note_hits.clear();
            self.note_hits_for.clear();
            return had;
        }
        if needle == self.note_hits_for {
            return false;
        }
        let waited = self.query_changed_at.map_or(TEXT_SEARCH_DEBOUNCE, |t| t.elapsed());
        if waited < TEXT_SEARCH_DEBOUNCE {
            ctx.request_repaint_after(TEXT_SEARCH_DEBOUNCE - waited);
            return false;
        }
        self.note_hits = st.notes.search(&needle, NOTE_TEXT_LIMIT);
        self.note_hits_for = needle;
        true
    }

    fn rebuild_if_needed(&mut self, st: &AppState, force: bool) -> bool {
        let key = DataKey::of(st);
        let fresh = !force && self.built.as_ref().is_some_and(|(q, k)| *q == self.query && *k == key);
        if fresh {
            return false;
        }
        let same_query = self.built.as_ref().is_some_and(|(q, _)| *q == self.query);
        self.items = build_items(st, &self.query, &self.note_hits, &self.note_hits_for);
        self.built = Some((self.query.clone(), key));
        if !same_query {
            // egui restores the old scroll offset: bring the first row into view.
            self.highlight = 0;
            self.scroll_to_highlight = true;
        }
        self.highlight = self.highlight.min(self.items.len().saturating_sub(1));
        true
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
}

// ---------------------------------------------------------------------------
// Building results
// ---------------------------------------------------------------------------

struct CmdInfo {
    cmd: Cmd,
    label: Cow<'static, str>,
    keywords: &'static str,
    icon: &'static str,
    detail: String,
    hint: String,
}

fn view_label(v: ViewMode) -> &'static str {
    match v {
        ViewMode::List => "View: List",
        ViewMode::Kanban => "View: Board",
        ViewMode::Matrix => "View: Matrix (Eisenhower)",
        ViewMode::Calendar => "View: Calendar",
        ViewMode::Plan => "View: Plan (day, week, month)",
    }
}

fn theme_label(t: ThemeChoice) -> &'static str {
    match t {
        ThemeChoice::Dark => "Theme: Dark",
        ThemeChoice::Light => "Theme: Light",
        ThemeChoice::System => "Theme: Follow system",
    }
}

fn sort_label(s: SortBy) -> &'static str {
    match s {
        SortBy::Manual => "Sort by: Manual order",
        SortBy::Due => "Sort by: Due date",
        SortBy::Priority => "Sort by: Priority",
        SortBy::Title => "Sort by: Title",
        SortBy::Created => "Sort by: Date created",
    }
}

/// Folder a new list should go into for the current selection.
fn context_folder(st: &AppState) -> Option<Id> {
    match &st.selection {
        Selection::Folder(f) if st.store.folder(*f).is_some() => Some(*f),
        Selection::List(l) | Selection::TaskFolder { list: l, .. } => st.store.list(*l).and_then(|l| l.folder).filter(|f| st.store.folder(*f).is_some()),
        _ => None,
    }
}

fn quoted(s: &str, max: usize) -> String {
    format!("\u{201c}{}\u{201d}", crate::widgets::ellipsize(s, max))
}

/// All commands available right now, in their natural order.
fn commands(st: &AppState) -> Vec<CmdInfo> {
    let keys = |a: Shortcut| st.keymap.hint(a);
    let mut v: Vec<CmdInfo> = Vec::with_capacity(40);
    let mut push = |cmd: Cmd, label: Cow<'static, str>, keywords: &'static str, icon: &'static str, detail: String, hint: String| {
        v.push(CmdInfo { cmd, label, keywords, icon, detail, hint });
    };
    let none = String::new;
    push(Cmd::NewTask, "New task".into(), "add create todo item quick", "+", none(), keys(Shortcut::NewTask));
    push(Cmd::NewNote, "New note".into(), "add create markdown write page document", "\u{1f4dd}", none(), keys(Shortcut::NewNote));
    push(Cmd::NewFile, "New file anywhere…".into(), "create document save folder outside desktop txt md tex", "+", none(), none());
    push(Cmd::OpenFile, "Open file\u{2026}".into(), "document load folder outside edit anywhere txt md tex", "\u{1f4c2}", none(), keys(Shortcut::OpenFile));
    for s in Smart::ALL {
        let kw = match s {
            Smart::Today => "smart list due now overdue",
            Smart::Upcoming => "smart list upcoming week soon",
            Smart::All => "smart list everything open",
            Smart::Important => "smart list starred flagged priority",
            Smart::Someday => "smart list no date unscheduled later maybe",
            Smart::Completed => "smart list done finished history",
        };
        let detail = if st.selection == Selection::Smart(s) { "current".to_string() } else { none() };
        push(Cmd::Go(s), format!("Go to {}", s.label()).into(), kw, s.icon(), detail, none());
    }
    let focus = &st.pomodoro;
    if !st.settings.focus_timer {
        // Turned off in Settings: no focus commands.
    } else if focus.is_active() {
        if focus.is_paused() {
            push(Cmd::ResumeFocus, "Resume focus timer".into(), "pomodoro continue unpause", "\u{25b6}", none(), none());
        } else {
            push(Cmd::PauseFocus, "Pause focus timer".into(), "pomodoro hold", "\u{23f8}", none(), none());
        }
        let skip: &'static str = if focus.phase == Phase::Work { "Skip to break" } else { "Skip break, start focusing" };
        push(Cmd::SkipFocus, skip.into(), "pomodoro next phase timer", "\u{23ed}", none(), none());
        push(Cmd::StopFocus, "Stop focus timer".into(), "pomodoro cancel end", "\u{23f9}", none(), none());
    } else {
        let detail = st.selected_task.and_then(|id| st.store.task(id)).map(|t| format!("on {}", quoted(&t.title, 32)));
        push(
            Cmd::StartFocus,
            "Start focus timer".into(),
            "pomodoro timer concentrate session work",
            "\u{23f1}",
            detail.unwrap_or_default(),
            none(),
        );
    }
    for vm in ViewMode::ALL {
        let kw = match vm {
            ViewMode::List => "layout rows",
            ViewMode::Kanban => "layout kanban columns status",
            ViewMode::Matrix => "layout eisenhower urgent important quadrant priority",
            ViewMode::Calendar => "layout month week schedule dates",
            ViewMode::Plan => "layout planner daily weekly monthly plan day agenda today",
        };
        let detail = if st.view() == vm { "current".to_string() } else { none() };
        push(Cmd::View(vm), view_label(vm).into(), kw, "\u{25a3}", detail, keys(Shortcut::View(vm)));
    }
    let folder_name = context_folder(st).and_then(|f| st.store.folder(f)).map(|f| format!("in {}", f.name));
    push(Cmd::NewList, "New list".into(), "add create project class course", "+", folder_name.unwrap_or_default(), none());
    push(Cmd::NewFolder, "New folder".into(), "add create group area", "\u{1f4c1}", none(), none());
    if let Some(l) = st.selection.within_list().and_then(|l| st.store.list(l)) {
        push(Cmd::NewTaskFolder, "New folder in this list".into(), "add create section group", "\u{1f4c1}", format!("in {}", l.name), none());
    }
    let completed: &'static str =
        if st.show_completed_setting() { "Hide completed tasks" } else { "Show completed tasks" };
    push(Cmd::ToggleCompleted, completed.into(), "toggle done finished checked", "\u{2714}", none(), none());
    for t in [ThemeChoice::Dark, ThemeChoice::Light, ThemeChoice::System] {
        let icon = match t {
            ThemeChoice::Dark => "\u{1f319}",
            ThemeChoice::Light => "\u{2600}",
            ThemeChoice::System => "\u{1f5a5}",
        };
        let detail = if st.settings.theme == t { "current".to_string() } else { none() };
        push(Cmd::Theme(t), theme_label(t).into(), "appearance colors colours mode night day auto", icon, detail, none());
    }
    for s in SortBy::ALL {
        let detail = if st.sort() == s { "current".to_string() } else { none() };
        push(Cmd::Sort(s), sort_label(s).into(), "order arrange", "\u{1f503}", detail, none());
    }
    let fm: &'static str = if st.focus_mode { "Exit focus mode" } else { "Enter focus mode" };
    push(Cmd::FocusMode, fm.into(), "zen distraction free hide sidebar toggle", "\u{2728}", none(), keys(Shortcut::FocusMode));
    let split: &'static str = if st.split.on() { "Close split screen" } else { "Split screen" };
    push(Cmd::SplitScreen, split.into(), "side by side two panes beside half divide window", "\u{25eb}", none(), keys(Shortcut::SplitScreen));
    if st.split.on() {
        push(Cmd::SwitchPane, "Go to the other pane".into(), "split screen side next half focus switch", "\u{25eb}", none(), keys(Shortcut::SwitchPane));
        push(Cmd::SwapPanes, "Swap the panes\u{2019} sides".into(), "split screen left right exchange", "\u{25eb}", none(), none());
    }
    push(Cmd::GoTasks, "Go to Tasks".into(), "section todos switch", "\u{2714}", none(), keys(Shortcut::GoToTasks));
    push(Cmd::GoNotes, "Go to Notes".into(), "section notebooks markdown switch", "\u{1f4dd}", none(), keys(Shortcut::GoToNotes));
    push(Cmd::TasksHome, "Tasks home".into(), "overview dashboard start today week lists", "\u{1f3e0}", none(), keys(Shortcut::TasksHome));
    push(Cmd::CalendarHome, "Calendar home".into(), "overview dashboard start agenda today week upcoming", "\u{1f3e0}", none(), keys(Shortcut::CalendarHome));
    push(Cmd::NotesHome, "Notes home".into(), "all recent pinned starred notes notebooks overview start", "\u{1f3e0}", none(), keys(Shortcut::NotesHome));
    push(Cmd::Graph, "Show note graph".into(), "map links connections backlinks network web mind brain", "\u{1f578}", none(), keys(Shortcut::Graph));
    push(Cmd::Trash, "Open Trash".into(), "deleted tasks lists notes folders events calendars restore recover undelete empty bin", "\u{1f5d1}", none(), none());
    push(Cmd::GoCalendar, "Go to Calendar".into(), "section schedule week month day agenda switch", "\u{1f4c5}", none(), keys(Shortcut::GoToCalendar));
    push(Cmd::NewEvent, "New event".into(), "add create class appointment meeting lecture calendar", "+", none(), keys(Shortcut::NewEvent));
    push(Cmd::ImportCalendar, "Import calendar file\u{2026}".into(), "ics ical open load google outlook apple", "\u{2b07}", none(), none());
    push(Cmd::SubscribeCalendar, "Subscribe to a calendar by link\u{2026}".into(), "ics ical webcal url google outlook icloud canvas sync feed", "\u{1f517}", none(), none());
    push(Cmd::ExportCalendar, "Export calendar\u{2026}".into(), "ics ical save share google outlook apple backup", "\u{2b06}", none(), none());
    push(Cmd::Settings, "Settings".into(), "preferences options configure", "\u{2699}", none(), keys(Shortcut::Settings));
    push(Cmd::Customize, "Customize sidebar and toolbar".into(), "layout sections hide show reorder items tools preferences", "\u{2699}", none(), none());
    push(Cmd::Shortcuts, "Keyboard shortcuts".into(), "keys hotkeys help cheatsheet customize shortcuts change rebind remap preferences", "\u{2328}", none(), keys(Shortcut::Help));
    push(Cmd::CheckUpdates, "Check for updates".into(), "update upgrade new version release install download latest", "\u{2b07}", none(), none());
    push(Cmd::SaveNow, "Save now".into(), "write disk sync", "\u{1f4be}", none(), keys(Shortcut::Save));
    push(Cmd::ReloadNotes, "Reload notes from disk".into(), "rescan refresh files sync", "\u{1f504}", none(), none());
    if let Some(doc) = st.outside.as_ref() {
        let label = format!("Print {}\u{2026}", quoted(doc.label(), 40));
        push(Cmd::PrintNote, label.into(), "printer paper pdf save export", "\u{1f5a8}", none(), keys(Shortcut::PrintNote));
    }
    if let Some(note) = st.open_note.as_ref() {
        let label = format!("Version history of {}", quoted(note.title(), 40));
        push(Cmd::NoteHistory, label.into(), "versions earlier previous restore revisions changes undo", "\u{1f552}", none(), keys(Shortcut::VersionHistory));
        let marks = &st.notes.marks;
        let label = format!("{} {}", if marks.is_pinned(&note.rel) { "Unpin" } else { "Pin" }, quoted(note.title(), 40));
        push(Cmd::PinNote, label.into(), "top keep first sidebar note", "\u{1f4cc}", none(), keys(Shortcut::PinNote));
        let label = format!("{} {}", if marks.is_starred(&note.rel) { "Unstar" } else { "Star" }, quoted(note.title(), 40));
        push(Cmd::StarNote, label.into(), "starred favorite favourite bookmark sidebar note", "\u{2605}", none(), keys(Shortcut::StarNote));
        if st.settings.drawing.on && note.format().editing(st.settings.markdown_in_text) == crate::notes::format::Format::Markdown {
            let label = format!("New drawing in {}", quoted(note.title(), 40));
            push(Cmd::InsertDrawing, label.into(), "draw sketch pen canvas picture insert", "\u{270f}", none(), keys(Shortcut::InsertDrawing));
        }
        let label = format!("Print {}\u{2026}", quoted(note.title(), 40));
        push(Cmd::PrintNote, label.into(), "printer paper pdf save export", "\u{1f5a8}", none(), keys(Shortcut::PrintNote));
    }
    v
}

/// Commands suggested for an empty query.
/// Whether a command belongs to a section that is turned off.
fn cmd_available(st: &AppState, c: Cmd) -> bool {
    let tasks = st.settings.tasks_section;
    let notes = st.settings.notes_section;
    match c {
        Cmd::Go(_) | Cmd::View(_) | Cmd::NewTask | Cmd::NewList | Cmd::NewFolder | Cmd::NewTaskFolder | Cmd::ToggleCompleted | Cmd::Sort(_) | Cmd::GoTasks | Cmd::TasksHome => tasks,
        Cmd::NewNote | Cmd::NewFile | Cmd::OpenFile | Cmd::GoNotes | Cmd::NotesHome | Cmd::Graph | Cmd::ReloadNotes | Cmd::NoteHistory | Cmd::PrintNote | Cmd::InsertDrawing | Cmd::PinNote | Cmd::StarNote => notes,
        Cmd::GoCalendar | Cmd::CalendarHome | Cmd::NewEvent | Cmd::ImportCalendar | Cmd::SubscribeCalendar | Cmd::ExportCalendar => st.settings.calendar_section,
        _ => true,
    }
}

fn is_suggested(c: Cmd) -> bool {
    matches!(
        c,
        Cmd::NewTask
            | Cmd::NewNote
            | Cmd::Go(Smart::Today)
            | Cmd::Go(Smart::Upcoming)
            | Cmd::StartFocus
            | Cmd::PauseFocus
            | Cmd::ResumeFocus
            | Cmd::StopFocus
    )
}

/// Score a command by its label, or (slightly lower) by its keywords.
fn command_score(q: &str, label: &str, keywords: &str) -> Option<(i32, bool)> {
    let by_label = fuzzy_score(q, label);
    let by_kw = fuzzy_score(q, keywords).map(|s| s - 12);
    match (by_label, by_kw) {
        (Some(a), Some(b)) if b > a => Some((b, false)),
        (Some(a), _) => Some((a, true)),
        (None, Some(b)) => Some((b, false)),
        (None, None) => None,
    }
}

/// Per-group caps when every group competes.
fn cap(scope: Scope, group: Group, empty: bool) -> usize {
    match (scope, group, empty) {
        (Scope::All, Group::Commands, true) => 6,
        (Scope::All, Group::Places, true) => 10,
        (Scope::All, Group::Notes, true) => 5,
        (Scope::All, Group::Commands, false) => 6,
        (Scope::All, Group::Places, false) => 6,
        (Scope::All, Group::Tasks, false) => 12,
        (Scope::All, Group::Events, false) => 8,
        (Scope::All, Group::Notes, false) => 8,
        (Scope::All, Group::NoteText, false) => 8,
        (Scope::All, _, true) => 0,
        (Scope::Notes, Group::Notes, false) => 25,
        (Scope::Notes, Group::NoteText, false) => 15,
        _ => MAX_RESULTS,
    }
}

/// Sort by score (desc), then shorter label, keeping input order for ties.
fn sort_scored(v: &mut [Item]) {
    v.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.label.chars().count().cmp(&b.label.chars().count())));
}

fn build_items(st: &AppState, query: &str, hits: &[(String, usize, String)], hits_for: &str) -> Vec<Item> {
    let (scope, text) = parse_query(query);
    let q = fold_lower(text);
    let qlen = q.chars().filter(|c| !c.is_whitespace()).count();
    let empty = qlen == 0;
    // Queries too long for the scorer match as plain subsequences scoring 0;
    // that long a query is selective enough without a floor.
    let floor = if qlen > MAX_Q { i32::MIN } else { min_score(qlen) };
    let mut out: Vec<Item> = Vec::new();

    // Commands.
    if matches!(scope, Scope::All | Scope::Commands) {
        let mut v: Vec<Item> = Vec::new();
        for c in commands(st) {
            if !cmd_available(st, c.cmd) {
                continue;
            }
            if empty && scope == Scope::All && !is_suggested(c.cmd) {
                continue;
            }
            let (score, on_label) = if empty {
                (0, false)
            } else {
                match command_score(&q, &c.label, c.keywords) {
                    Some((s, l)) if s >= floor => (s, l),
                    _ => continue,
                }
            };
            let mut it = Item::new(Group::Commands, Target::Cmd(c.cmd), c.label.into_owned(), Icon::Glyph(c.icon));
            it.score = score;
            if on_label {
                it.hl = fuzzy_indices(&q, &it.label).map(|(_, p)| p).unwrap_or_default();
            }
            it.detail = c.detail;
            it.hint = c.hint;
            v.push(it);
        }
        if !empty {
            sort_scored(&mut v);
        }
        v.truncate(cap(scope, Group::Commands, empty));
        out.extend(v);
    }

    // Lists, folders, tags (and smart lists under `@`).
    // A section that is turned off contributes nothing.
    let (tasks_on, notes_on) = (st.settings.tasks_section, st.settings.notes_section);
    if tasks_on && matches!(scope, Scope::All | Scope::Places | Scope::Tags) {
        let mut v: Vec<Item> = Vec::new();
        let mut consider = |mut it: Item, name: &str, alt: Option<&str>| {
            if empty {
                v.push(it);
                return;
            }
            let main = fuzzy_score(&q, name);
            let other = alt.and_then(|a| fuzzy_score(&q, a)).map(|s| s - 8);
            let score = match (main, other) {
                (Some(a), Some(b)) => a.max(b),
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => return,
            };
            if score < floor {
                return;
            }
            it.score = score;
            if main.is_some() {
                it.hl = fuzzy_indices(&q, name).map(|(_, p)| p).unwrap_or_default();
            }
            v.push(it);
        };
        if scope == Scope::Places {
            for s in Smart::ALL {
                let mut it = Item::new(Group::Places, Target::Smart(s), s.label(), Icon::Glyph(s.icon()));
                it.detail = "Smart list".into();
                consider(it, s.label(), None);
            }
        }
        if scope != Scope::Tags {
            // Sidebar order: top-level lists, then each folder and its lists.
            let mut lists: Vec<(Id, Option<Id>)> = st.store.lists_in(None).iter().map(|l| (l.id, None)).collect();
            for f in st.store.folders_sorted() {
                lists.push((f.id, Some(f.id)));
                lists.extend(st.store.lists_in(Some(f.id)).iter().map(|l| (l.id, None)));
            }
            for (id, folder) in lists {
                if folder.is_some() {
                    let Some(f) = st.store.folder(id) else { continue };
                    let it = Item::new(Group::Places, Target::Folder(id), f.name.clone(), Icon::Glyph("\u{1f4c1}"));
                    consider(it, &f.name, None);
                } else {
                    let Some(l) = st.store.list(id) else { continue };
                    let folder_name = l.folder.and_then(|f| st.store.folder(f)).map(|f| f.name.as_str());
                    let it = Item::new(Group::Places, Target::List(id), l.name.clone(), Icon::Dot(theme::rgb(l.color)));
                    let path = folder_name.map(|f| format!("{f} {}", l.name));
                    consider(it, &l.name, path.as_deref());
                    for f in &l.folders {
                        let it = Item::new(Group::Places, Target::TaskFolder(id, f.id), f.name.clone(), Icon::Glyph("\u{1f4c1}"));
                        consider(it, &f.name, Some(&format!("{} {}", l.name, f.name)));
                    }
                }
            }
        }
        if scope != Scope::Places {
            for tag in st.store.all_tags() {
                let it = Item::new(Group::Places, Target::Tag(tag.clone()), tag.clone(), Icon::Glyph("#"));
                consider(it, &tag, None);
            }
        }
        if !empty {
            sort_scored(&mut v);
        }
        v.truncate(cap(scope, Group::Places, empty));
        // Details only for what is shown (counting is O(tasks) per item).
        for it in &mut v {
            fill_place_detail(st, it);
        }
        out.extend(v);
    }

    // Tasks.
    if tasks_on && scope == Scope::All && !empty {
        let needle = text.to_lowercase();
        let deep = needle.chars().count() >= NOTE_TEXT_MIN_CHARS;
        // (done, score, index, matched in title)
        let mut found: Vec<(bool, i32, usize, bool)> = Vec::new();
        for (i, t) in st.store.tasks.iter().enumerate() {
            match fuzzy_score(&q, &t.title) {
                Some(s) if s >= floor => found.push((t.is_done(), s, i, true)),
                // Also find words in notes, tags and subtasks (ranked below title hits).
                _ if deep && t.matches(&needle) => found.push((t.is_done(), floor.max(0) - 1, i, false)),
                _ => {}
            }
        }
        found.sort_by(|a, b| {
            a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)).then_with(|| {
                let (ta, tb) = (&st.store.tasks[a.2].title, &st.store.tasks[b.2].title);
                ta.chars().count().cmp(&tb.chars().count())
            })
        });
        found.truncate(cap(scope, Group::Tasks, empty));
        for (_, score, i, in_title) in found {
            let Some(t) = st.store.tasks.get(i) else { continue };
            let mut it = task_item(st, t);
            it.score = score;
            if in_title {
                it.hl = fuzzy_indices(&q, &t.title).map(|(_, p)| p).unwrap_or_default();
            } else {
                it.detail = if it.detail.is_empty() {
                    "match in notes".into()
                } else {
                    format!("{} (match in notes)", it.detail)
                };
            }
            out.push(it);
        }
    }

    // Events, by title or place.
    if st.settings.calendar_section && scope == Scope::All && !empty {
        let needle = text.to_lowercase();
        let mut found: Vec<(i32, usize)> = Vec::new();
        for (i, e) in st.events.events.iter().enumerate() {
            match fuzzy_score(&q, &e.title) {
                Some(score) if score >= floor => found.push((score, i)),
                _ if needle.chars().count() >= NOTE_TEXT_MIN_CHARS && e.matches(&needle) => found.push((floor.max(0) - 1, i)),
                _ => {}
            }
        }
        found.sort_by_key(|f| std::cmp::Reverse(f.0));
        found.truncate(cap(scope, Group::Events, empty));
        for (score, i) in found {
            let Some(e) = st.events.events.get(i) else { continue };
            let color = st.events.calendar(e.calendar).map_or(Color32::GRAY, |c| theme::rgb(c.color));
            let mut it = Item::new(Group::Events, Target::Event(e.id), e.title.clone(), Icon::Dot(color));
            it.score = score;
            it.hl = fuzzy_indices(&q, &e.title).map(|(_, p)| p).unwrap_or_default();
            let next = next_occurrence(e, st.now);
            let when = crate::widgets::friendly_date(next.date(), st.today);
            it.detail = if e.all_day { when } else { format!("{when} {}", crate::widgets::friendly_time(next.time())) };
            out.push(it);
        }
    }

    // Notes by name (recently edited first for an empty query).
    if notes_on && matches!(scope, Scope::All | Scope::Notes) {
        let limit = cap(scope, Group::Notes, empty);
        let mut v: Vec<Item> = Vec::new();
        if empty {
            let mut recent: Vec<(&str, std::borrow::Cow<str>, Option<std::time::SystemTime>)> =
                st.notes.notes().map(|e| (e.rel.as_str(), e.label(), e.modified)).collect();
            recent.sort_by_key(|r| std::cmp::Reverse(r.2));
            for (rel, name, _) in recent.into_iter().take(limit) {
                v.push(note_item(rel, &name));
            }
        } else {
            let q = crate::notes::store::display_name(&q);
            // Normalization can change the query's length (é vs e + accent):
            // the threshold follows the query actually scored.
            let qlen = q.chars().filter(|c| !c.is_whitespace()).count();
            let floor = if qlen > MAX_Q { i32::MIN } else { min_score(qlen) };
            let mut found: Vec<(i32, &str, std::borrow::Cow<str>, bool)> = Vec::new();
            for e in st.notes.notes() {
                let label = e.label();
                let main = fuzzy_score(&q, &label);
                let path = e.rel.strip_suffix(".md").unwrap_or(&e.rel);
                let alt = fuzzy_score(&q, &crate::notes::store::display_name(path)).map(|s| s - 8);
                let score = match (main, alt) {
                    (Some(a), Some(b)) => a.max(b),
                    (Some(a), None) => a,
                    (None, Some(b)) => b,
                    (None, None) => continue,
                };
                if score >= floor {
                    found.push((score, e.rel.as_str(), label, main.is_some()));
                }
            }
            found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.chars().count().cmp(&b.2.chars().count())));
            for (score, rel, name, on_name) in found.into_iter().take(limit) {
                let mut it = note_item(rel, &name);
                it.score = score;
                if on_name {
                    it.hl = fuzzy_indices(&q, &name).map(|(_, p)| p).unwrap_or_default();
                }
                v.push(it);
            }
        }
        out.extend(v);
    }

    // Note contents (cached hits for this exact needle only).
    if notes_on && matches!(scope, Scope::All | Scope::Notes) && !empty && hits_for == text.to_lowercase() {
        let limit = cap(scope, Group::NoteText, empty);
        for (rel, line, snippet) in hits.iter().filter(|h| h.1 > 0).take(limit) {
            let label = if snippet.is_empty() { "(empty line)".to_string() } else { snippet.clone() };
            let mut it = Item::new(Group::NoteText, Target::NoteLine(rel.clone(), *line), label, Icon::Glyph("\u{1f50e}"));
            it.hl = substring_positions(&it.label, text);
            it.detail = format!("{}, line {line}", note_name(rel));
            out.push(it);
        }
    }

    order_groups(&mut out, empty);
    out.truncate(MAX_RESULTS);
    out
}

/// Order groups by their best score (best match first, so Enter does the most
/// likely thing). Note-content hits always come last; an empty query keeps
/// the natural order. Order inside each group is preserved.
fn order_groups(items: &mut [Item], empty: bool) {
    if empty {
        items.sort_by_key(|it| it.group.index());
        return;
    }
    let mut best = [i32::MIN; Group::ALL.len()];
    for it in items.iter() {
        let b = &mut best[it.group.index()];
        *b = (*b).max(it.score);
    }
    let mut order: Vec<Group> = Group::ALL.to_vec();
    order.sort_by(|a, b| {
        let last = |g: &Group| *g == Group::NoteText;
        last(a).cmp(&last(b)).then_with(|| best[b.index()].cmp(&best[a.index()])).then_with(|| a.cmp(b))
    });
    let mut rank = [0usize; Group::ALL.len()];
    for (r, g) in order.iter().enumerate() {
        rank[g.index()] = r;
    }
    items.sort_by_key(|it| rank[it.group.index()]);
}

fn fill_place_detail(st: &AppState, it: &mut Item) {
    let open = |sel: &Selection| st.count_for(sel);
    let n_open = |n: usize| if n == 0 { "nothing open".to_string() } else { format!("{n} open") };
    match &it.target {
        Target::List(id) => {
            let n = n_open(open(&Selection::List(*id)));
            it.detail = match st.store.list(*id).and_then(|l| l.folder).and_then(|f| st.store.folder(f)) {
                Some(f) => format!("in {} ({n})", f.name),
                None => n,
            };
        }
        Target::Folder(id) => {
            let lists = st.store.lists.iter().filter(|l| l.folder == Some(*id)).count();
            let s = if lists == 1 { "" } else { "s" };
            it.detail = format!("{lists} list{s}, {}", n_open(open(&Selection::Folder(*id))));
        }
        Target::TaskFolder(list, folder) => {
            let n = n_open(open(&Selection::TaskFolder { list: *list, folder: *folder }));
            it.detail = format!("in {} ({n})", st.store.place_name(TaskPlace::list(*list)));
        }
        Target::Tag(tag) => it.detail = format!("Tag ({})", n_open(open(&Selection::Tag(tag.clone())))),
        Target::Smart(s) => {
            let n = open(&Selection::Smart(*s));
            if *s != Smart::Completed && n > 0 {
                it.detail = format!("{n} open");
            }
        }
        _ => {}
    }
}

/// Display name of a note from its relative path ("CS 101/Intro.md" → "Intro",
/// "List.txt" → "List.txt").
fn note_name(rel: &str) -> &str {
    crate::notes::format::label(rel)
}

fn note_item(rel: &str, name: &str) -> Item {
    let mut it = Item::new(Group::Notes, Target::Note(rel.to_string()), name, Icon::Glyph("\u{1f4dd}"));
    let parent = rel.rfind('/').map(|i| &rel[..i]).unwrap_or("");
    it.detail = if parent.is_empty() { "Notes".to_string() } else { parent.replace('/', " / ") };
    it
}

/// The painted icon that stands for a palette glyph, so results match the
/// sidebar and toolbars (and never show a missing-glyph box). Glyphs without
/// a painted counterpart are drawn as text.
fn painted_icon(glyph: &str) -> Option<crate::icons::Icon> {
    use crate::icons::Icon as I;
    Some(match glyph {
        "\u{2600}" | "\u{1f319}" | "\u{1f5a5}" => I::Sun,
        "\u{1f4c5}" => I::Calendar,
        "\u{2630}" | "\u{25a3}" => I::Stack,
        "\u{2605}" => I::Star,
        "\u{2601}" => I::Archive,
        "\u{2714}" | "\u{2611}" | "\u{1f4be}" => I::Check,
        "\u{1f4dd}" => I::Page,
        "\u{1f5a8}" => I::Print,
        "\u{1f4cc}" => I::Pushpin,
        "\u{1f4c1}" => I::Folder,
        "\u{1f50e}" => I::Find,
        "#" => I::Hash,
        "+" => I::Plus,
        "\u{2699}" => I::Gear,
        "\u{2328}" => I::Keyboard,
        "\u{1f504}" => I::Repeat,
        "\u{1f503}" => I::Text,
        "\u{2728}" => I::Outline,
        "\u{25b6}" | "\u{23f8}" | "\u{23ed}" | "\u{23f9}" => I::Timer,
        "\u{1f578}" => I::Graph,
        "\u{1f3e0}" => I::Home,
        "\u{1f5d1}" => I::Trash,
        _ => return None,
    })
}

/// The next time an event happens (its last time when it is over).
fn next_occurrence(e: &crate::events::Event, now: chrono::NaiveDateTime) -> chrono::NaiveDateTime {
    let mut v = Vec::new();
    e.occurrences(now, now + chrono::Duration::days(400), &mut v);
    v.first().copied().unwrap_or(e.start)
}

fn task_item(st: &AppState, t: &crate::model::Task) -> Item {
    let done = t.is_done();
    let label = if t.title.trim().is_empty() { "(untitled task)".to_string() } else { t.title.clone() };
    let icon = if done { "\u{2611}" } else { "\u{2610}" };
    let mut it = Item::new(Group::Tasks, Target::Task(t.id), label, Icon::Glyph(icon));
    it.done = done;
    let list = st.store.list(t.list).map(|l| l.name.as_str()).unwrap_or("");
    let mut detail = list.to_string();
    if let Some(d) = t.due {
        let mut due = crate::widgets::friendly_date(d, st.today);
        if let Some(tm) = t.due_time {
            due.push(' ');
            due.push_str(&crate::widgets::friendly_time(tm));
        }
        if !detail.is_empty() {
            detail.push_str(", ");
        }
        detail.push_str(&due);
        it.tone = if done {
            Tone::Muted
        } else if t.is_overdue(st.now) {
            Tone::Danger
        } else if d == st.today {
            Tone::Ok
        } else if (d - st.today).num_days() <= 2 {
            Tone::Warn
        } else {
            Tone::Muted
        };
    }
    if done {
        detail.push_str(if detail.is_empty() { "done" } else { ", done" });
    }
    it.detail = detail;
    it
}

// ---------------------------------------------------------------------------
// Activation
// ---------------------------------------------------------------------------

pub(crate) fn go_tasks(st: &mut AppState, sel: Selection) {
    st.section = Section::Tasks;
    st.selection = sel;
    st.filter.clear();
}

/// Open a task: switch to its list unless the current view already includes
/// it, clear the filter and show its details.
pub(crate) fn open_task(st: &mut AppState, id: Id) {
    let Some(t) = st.store.task(id) else {
        st.toast_err("That task no longer exists");
        return;
    };
    let list = t.list;
    let visible = st.in_selection(t);
    st.section = Section::Tasks;
    if !visible {
        st.selection = Selection::List(list);
    }
    st.filter.clear();
    // The detail panel is hidden in focus mode; the user asked to see the task.
    st.focus_mode = false;
    st.select_task(id);
}

/// Show an event's next occurrence, and its details.
pub(crate) fn open_event(st: &mut AppState, id: Id) {
    let Some(e) = st.events.event(id) else { return };
    let at = next_occurrence(e, st.now);
    if let Some(c) = st.events.calendar_mut(e.calendar) {
        c.visible = true;
    }
    st.section = Section::Calendar;
    st.focus_mode = false;
    st.cal.jump_to = Some(at.date());
    st.select_event(id, Some(at));
}

fn activate(st: &mut AppState, target: &Target) {
    match target {
        Target::Cmd(c) => run_command(st, *c),
        Target::Smart(s) => go_tasks(st, Selection::Smart(*s)),
        Target::List(id) => {
            if st.store.list(*id).is_some() {
                go_tasks(st, Selection::List(*id));
            }
        }
        Target::Folder(id) => {
            if st.store.folder(*id).is_some() {
                go_tasks(st, Selection::Folder(*id));
            }
        }
        Target::TaskFolder(list, folder) => {
            if st.store.task_folder(*list, *folder).is_some() {
                go_tasks(st, Selection::TaskFolder { list: *list, folder: *folder });
            }
        }
        Target::Tag(tag) => go_tasks(st, Selection::Tag(tag.clone())),
        Target::Task(id) => open_task(st, *id),
        Target::Event(id) => open_event(st, *id),
        Target::Note(rel) => {
            st.open_note(rel);
        }
        Target::NoteLine(rel, line) => {
            crate::notes::ui::open_note_then(st, rel, |st| {
                if let Some(note) = &st.open_note {
                    let offset = note.text.split_inclusive('\n').take(line.saturating_sub(1))
                        .map(|s| s.chars().count()).sum();
                    crate::notes::editor::jump_to(&mut st.editor, offset);
                }
            });
        }
    }
}

fn run_command(st: &mut AppState, c: Cmd) {
    match c {
        Cmd::Go(s) => go_tasks(st, Selection::Smart(s)),
        Cmd::View(v) => {
            st.section = Section::Tasks;
            st.set_view(v);
        }
        Cmd::NewTask => {
            st.section = Section::Tasks;
            st.focus_quick_add = true;
        }
        Cmd::NewNote => {
            st.section = Section::Notes;
            st.notes_ui.request_new = Some(crate::notes::ui::NewItem::Note(None));
        }
        Cmd::NewFile | Cmd::OpenFile => {
            use crate::notes::ui::FileDialog;
            st.section = Section::Notes;
            st.notes_ui.request_file = Some(if c == Cmd::NewFile { FileDialog::New } else { FileDialog::Open });
        }
        Cmd::NewList => {
            st.name_dialog = Some((NameDialog::NewList { folder: context_folder(st) }, String::new()));
        }
        Cmd::NewFolder => st.name_dialog = Some((NameDialog::NewFolder, String::new())),
        Cmd::NewTaskFolder => {
            if let Some(list) = st.selection.within_list() {
                st.name_dialog = Some((NameDialog::NewTaskFolder { list, task: None }, String::new()));
            }
        }
        Cmd::ToggleCompleted => {
            st.set_show_completed(!st.show_completed_setting());
            st.toast(if st.show_completed_setting() { "Showing completed tasks" } else { "Hiding completed tasks" });
        }
        Cmd::Theme(t) => {
            if st.settings.theme != t {
                st.settings.theme = t;
                st.settings_dirty = true;
            }
        }
        Cmd::Sort(s) => {
            st.section = Section::Tasks;
            st.set_sort(s);
        }
        Cmd::FocusMode => st.focus_mode = !st.focus_mode,
        Cmd::SplitScreen => st.split.ask(Request::Toggle),
        Cmd::SwitchPane => st.split.ask(Request::Switch),
        Cmd::SwapPanes => st.split.ask(Request::SwapSides),
        Cmd::StartFocus => match st.selected_task.filter(|id| st.store.task(*id).is_some()) {
            Some(id) => pomodoro::start_for_task(st, id),
            None => pomodoro::start(st, None),
        },
        Cmd::PauseFocus => pomodoro::pause(st),
        Cmd::ResumeFocus => pomodoro::resume(st),
        Cmd::SkipFocus => pomodoro::skip(st),
        Cmd::StopFocus => pomodoro::stop(st),
        Cmd::Settings => st.show_settings = true,
        Cmd::Shortcuts => crate::settings_ui::open_tab(st, crate::settings_ui::SettingsTab::Shortcuts),
        Cmd::Customize => crate::settings_ui::open_tab(st, crate::settings_ui::SettingsTab::Layout),
        Cmd::CheckUpdates => {
            crate::settings_ui::open_tab(st, crate::settings_ui::SettingsTab::Updates);
            st.updater.check(false);
        }
        Cmd::SaveNow => {
            if st.save_all() {
                st.toast_ok("Saved");
            }
        }
        Cmd::GoTasks => st.section = Section::Tasks,
        Cmd::GoNotes => st.section = Section::Notes,
        Cmd::TasksHome => st.go_task_home(),
        Cmd::CalendarHome => {
            st.section = Section::Calendar;
            crate::views::calendar::planner::set_home(st, true);
        }
        Cmd::NotesHome => {
            st.section = Section::Notes;
            st.notes_ui.request_home = Some(String::new());
        }
        Cmd::Graph => {
            st.section = Section::Notes;
            st.notes_ui.request_graph = true;
        }
        Cmd::Trash => crate::trash::dialog::open(st),
        Cmd::GoCalendar => st.section = Section::Calendar,
        Cmd::NewEvent => {
            st.section = Section::Calendar;
            st.cal.request_new_event = true;
        }
        Cmd::ImportCalendar => {
            st.section = Section::Calendar;
            st.cal.request_import = true;
        }
        Cmd::SubscribeCalendar => {
            st.section = Section::Calendar;
            crate::views::calendar::planner::open_subscribe(st);
        }
        Cmd::ExportCalendar => {
            st.section = Section::Calendar;
            crate::views::calendar::planner::open_export(st);
        }
        Cmd::NoteHistory => {
            st.section = Section::Notes;
            st.notes_ui.request_history = true;
        }
        Cmd::PrintNote => {
            st.section = Section::Notes;
            crate::notes::print::request(st);
        }
        Cmd::InsertDrawing => {
            st.section = Section::Notes;
            st.notes_ui.request_drawing = true;
        }
        Cmd::PinNote => crate::notes::ui::starred::toggle_open_pin(st),
        Cmd::StarNote => crate::notes::ui::starred::toggle_open_star(st),
        Cmd::ReloadNotes => {
            st.notes.scan();
            let n = st.notes.notes().count();
            st.toast(format!("Notes reloaded ({n} note{})", if n == 1 { "" } else { "s" }));
        }
    }
}

// ---------------------------------------------------------------------------
// UI
// ---------------------------------------------------------------------------

/// Draw the palette (when open) and handle its input.
pub fn show(ctx: &egui::Context, st: &mut AppState) {
    if !st.palette.open {
        if st.palette.active {
            st.palette.release();
        }
        return;
    }
    // Work on the palette outside `st` so commands can borrow `st` freely.
    let mut p = std::mem::take(&mut st.palette);
    if !p.active {
        p.begin();
    }
    let close = ui_frame(ctx, st, &mut p);
    if close {
        p.open = false;
        p.release();
    }
    // A command may have toggled the palette meanwhile; closing wins.
    st.palette = p;
}

/// One frame of the open palette. Returns `true` to close it.
fn ui_frame(ctx: &egui::Context, st: &mut AppState, p: &mut Palette) -> bool {
    // Keys are consumed before the text field sees them (no cursor jumps).
    let (mut esc, mut step, mut enter) = (false, 0i32, false);
    ctx.input_mut(|i| {
        esc = i.consume_key(Modifiers::NONE, Key::Escape);
        let back_tab = i.count_and_consume_key(Modifiers::SHIFT, Key::Tab) as i32;
        let tab = i.count_and_consume_key(Modifiers::NONE, Key::Tab) as i32;
        let up = i.count_and_consume_key(Modifiers::NONE, Key::ArrowUp) as i32;
        let down = i.count_and_consume_key(Modifiers::NONE, Key::ArrowDown) as i32;
        step = down + tab - up - back_tab;
        if i.consume_key(Modifiers::NONE, Key::PageUp) {
            step = -5;
        }
        if i.consume_key(Modifiers::NONE, Key::PageDown) {
            step = 5;
        }
        enter = i.consume_key(Modifiers::NONE, Key::Enter);
    });
    if esc {
        return true;
    }

    let screen = ctx.content_rect();
    let width = (screen.width() - 48.0).clamp(100.0, 640.0);
    let top = (screen.height() * 0.12).clamp(12.0, 96.0);
    let list_max_h = (screen.height() - top - 150.0).clamp(90.0, 440.0);
    let id = egui::Id::new("tempo_palette");
    let area = egui::Modal::default_area(id).anchor(Align2::CENTER_TOP, egui::vec2(0.0, top));
    let dark = ctx.global_style().visuals.dark_mode;
    let frame = egui::Frame::window(&ctx.global_style()).inner_margin(egui::Margin::same(12));

    let mut activate_idx: Option<usize> = None;
    let modal = egui::Modal::new(id)
        .area(area)
        .frame(frame)
        .backdrop_color(Color32::from_black_alpha(if dark { 110 } else { 60 }))
        .show(ctx, |ui| {
            ui.set_width(width);
            let pal = theme::palette(ui, &st.settings);

            // Search field.
            let hint = match (st.settings.tasks_section, st.settings.notes_section) {
                (true, false) => "Search tasks and lists\u{2026} or type > for commands",
                (false, true) => "Search notes\u{2026} or type > for commands",
                _ => "Search tasks, notes, lists\u{2026} or type > for commands",
            };
            let te_resp = ui
                .horizontal(|ui| {
                    let (icon, _) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::hover());
                    crate::icons::paint_sized(ui.painter(), icon.center(), crate::icons::Icon::Find, pal.muted, 15.0);
                    let (scope, _) = parse_query(&p.query);
                    let scoped = scope != Scope::All && ui.available_width() >= 260.0;
                    let pill_w = if scoped { 120.0 } else { 0.0 };
                    let te = egui::TextEdit::singleline(&mut p.query)
                        .id(id.with("query"))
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
                // the palette (e.g. "/") is not typed into it.
                te_resp.request_focus();
                p.focus_pending = false;
            } else if ui.memory(|m| m.focused().is_none()) {
                // Keep typing going to the field after clicks on blank areas.
                te_resp.request_focus();
            }
            // Keep Esc / arrows / Tab with the palette while the field has focus
            // (otherwise egui drops focus on Esc and the app handles the key).
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    te_resp.id,
                    EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
                )
            });
            if te_resp.changed() {
                p.query_changed_at = Some(Instant::now());
            }

            let hits_changed = p.update_text_search(ui.ctx(), st);
            p.rebuild_if_needed(st, hits_changed);
            p.navigate(step);
            if enter && !p.items.is_empty() {
                activate_idx = Some(p.highlight.min(p.items.len() - 1));
            }

            ui.add_space(4.0);
            ui.separator();

            if p.items.is_empty() {
                empty_state(ui, p, &pal);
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
                                section_header(ui, group, last_group.is_none(), &pal);
                                last_group = Some(group);
                            }
                            let resp = result_row(ui, &p.items[idx], idx == p.highlight, &pal);
                            if resp.hovered() && pointer_moved {
                                p.highlight = idx;
                            }
                            if p.scroll_to_highlight && idx == p.highlight {
                                ui.scroll_to_rect(resp.rect, None);
                            }
                            if resp.clicked() {
                                activate_idx = Some(idx);
                            }
                        }
                    });
                p.scroll_to_highlight = false;
            }

            ui.add_space(2.0);
            ui.separator();
            footer(ui, &pal, st.settings.tasks_section, st.settings.notes_section);
        });

    if let Some(i) = activate_idx {
        if let Some(target) = p.items.get(i).map(|it| it.target.clone()) {
            activate(st, &target);
        }
        return true;
    }
    modal.should_close()
}

fn empty_state(ui: &mut egui::Ui, p: &Palette, pal: &theme::Palette) {
    let (scope, text) = parse_query(&p.query);
    ui.add_space(14.0);
    ui.vertical_centered(|ui| {
        let msg = if text.is_empty() {
            match scope {
                Scope::Tags => "No tags yet. Add #tags to tasks to group them.".to_string(),
                Scope::Notes => "No notes yet.".to_string(),
                _ => "Nothing here yet.".to_string(),
            }
        } else {
            format!("No results for \u{201c}{}\u{201d}", crate::widgets::ellipsize(text, 40))
        };
        ui.label(egui::RichText::new(msg).color(pal.muted));
        let searching = matches!(scope, Scope::All | Scope::Notes)
            && text.chars().count() >= NOTE_TEXT_MIN_CHARS
            && p.note_hits_for != text.to_lowercase();
        let tip = if searching {
            "Searching inside notes\u{2026}"
        } else {
            "Try > for commands, # for tags, @ for lists, / for notes"
        };
        ui.label(egui::RichText::new(tip).small().color(pal.muted));
    });
    ui.add_space(14.0);
}

fn section_header(ui: &mut egui::Ui, group: Group, first: bool, pal: &theme::Palette) {
    let h = if first { HEADER_H - 4.0 } else { HEADER_H };
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), h), Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().text(
            egui::pos2(rect.left() + 8.0, rect.bottom() - 4.0),
            Align2::LEFT_BOTTOM,
            group.title(),
            FontId::proportional(10.5),
            pal.muted,
        );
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

fn result_row(ui: &mut egui::Ui, it: &Item, highlighted: bool, pal: &theme::Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_H), Sense::click());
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
    match it.icon {
        Icon::Dot(c) => {
            painter.circle_filled(icon_c, 4.5, c);
        }
        Icon::Glyph(g) => {
            let c = if it.done { pal.muted } else { text_color.gamma_multiply(0.8) };
            match painted_icon(g) {
                Some(icon) => crate::icons::paint(painter, icon_c, icon, c),
                None => {
                    painter.text(icon_c, Align2::CENTER_CENTER, g, FontId::proportional(14.0), c);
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

fn footer(ui: &mut egui::Ui, pal: &theme::Palette, tasks: bool, notes: bool) {
    ui.horizontal(|ui| {
        let small = |s: &str| egui::RichText::new(s).small().color(pal.muted);
        let width = ui.available_width();
        if width < 265.0 {
            ui.label(small("Enter to open"));
            return;
        }
        let (keys, _) = ui.allocate_exact_size(egui::vec2(26.0, 16.0), Sense::hover());
        for (x, icon) in [(-6.5, crate::icons::Icon::ArrowUp), (6.5, crate::icons::Icon::ArrowDown)] {
            crate::icons::paint_sized(ui.painter(), keys.center() + egui::vec2(x, 0.0), icon, pal.muted, 12.0);
        }
        ui.label(small("Move     Enter to open     Esc to close"));
        if width < 530.0 {
            return;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // Only the scopes of the sections that are on.
            let mut scopes = String::from("> commands");
            if tasks {
                scopes.push_str("   # tags   @ lists");
            }
            if notes {
                scopes.push_str("   / notes");
            }
            ui.label(small(&scopes));
        });
    });
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn s(q: &str, c: &str) -> i32 {
        fuzzy_score(q, c).unwrap_or_else(|| panic!("{q:?} should match {c:?}"))
    }

    /// Assert candidates are listed best-first for `q`.
    fn assert_order(q: &str, cands: &[&str]) {
        let scores: Vec<i32> = cands.iter().map(|c| s(q, c)).collect();
        for w in 0..cands.len() - 1 {
            assert!(
                scores[w] > scores[w + 1],
                "for {q:?}: {:?} ({}) should beat {:?} ({})",
                cands[w],
                scores[w],
                cands[w + 1],
                scores[w + 1]
            );
        }
    }

    #[test]
    fn empty_query_scores_zero() {
        assert_eq!(fuzzy_score("", "anything"), Some(0));
        assert_eq!(fuzzy_score("", ""), Some(0));
        assert_eq!(fuzzy_score("   ", "abc"), Some(0));
        assert_eq!(fuzzy_indices("", "abc"), Some((0, vec![])));
    }

    #[test]
    fn requires_ordered_subsequence() {
        assert!(fuzzy_score("abc", "a big cat").is_some());
        assert!(fuzzy_score("ba", "abc").is_none());
        assert!(fuzzy_score("abcd", "abc").is_none());
        assert!(fuzzy_score("x", "").is_none());
        assert!(fuzzy_score("zz", "z").is_none());
    }

    #[test]
    fn case_and_unicode_insensitive() {
        assert!(fuzzy_score("abc", "ABC").is_some());
        assert!(fuzzy_score("über", "Übersicht").is_some());
        assert!(fuzzy_score("straße", "STRAßE lernen").is_some());
        assert!(fuzzy_score("ελ", "Ελληνικά").is_some());
        // Mixed-case queries are folded too.
        assert_eq!(fuzzy_score("ABC", "abc"), fuzzy_score("abc", "abc"));
        // Multi-char lowercase expansions do not break indexing.
        assert!(fuzzy_score("i", "İstanbul").is_some());
    }

    #[test]
    fn query_whitespace_is_ignored() {
        assert!(fuzzy_score("go notes", "Go to Notes").is_some());
        assert_eq!(fuzzy_score("g n", "Go to Notes"), fuzzy_score("gn", "Go to Notes"));
    }

    #[test]
    fn exact_beats_prefix_beats_word_start_beats_middle() {
        assert_order("inbox", &["Inbox", "Inbox zero", "My inbox", "Jinboxes"]);
        assert_order("cal", &["Calendar", "My calendar", "Local"]);
        assert_order("not", &["Notes", "Go to Notes", "Annotate"]);
    }

    #[test]
    fn word_starts_beat_mid_word_runs() {
        // Acronym-style matches on word starts rank above buried runs.
        assert_order("gn", &["Go to Notes", "Sign"]);
        assert_order("gtn", &["Go to Notes", "gotten"]);
        // camelCase humps count as word starts.
        assert_order("gn", &["goNow", "gain"]);
        // Letter/digit changes too ("CS101").
        assert!(s("cs1", "CS101") > s("cs1", "acs-x1"));
    }

    #[test]
    fn consecutive_beats_scattered_and_small_gaps_beat_large() {
        assert_order("abc", &["abc", "a_b_c", "axbxc"]);
        assert_order("ab", &["axb", "axxxxxxb"]);
        assert_order("note", &["notebook", "n o t e"]);
    }

    #[test]
    fn prefix_bonus_and_lead_penalty() {
        assert_order("t", &["Today", "a Today", "xxxxxxxxxxxxxxxx Today"]);
        // Leading penalty is capped, so a word start late in a long title still
        // beats a mid-word match.
        assert!(s("math", "Remember to do the math homework") > s("math", "aftermath"));
    }

    #[test]
    fn shorter_wins_ties() {
        assert!(s("set", "Settings") > s("set", "Settings and more options here"));
    }

    #[test]
    fn indices_are_char_positions_of_matches() {
        let (sc, idx) = fuzzy_indices("gtn", "Go to Notes").unwrap();
        assert_eq!(Some(sc), fuzzy_score("gtn", "Go to Notes"));
        assert_eq!(idx, vec![0, 3, 6]);
        // Prefers the word-start alignment over the greedy one.
        let (_, idx) = fuzzy_indices("note", "an note").unwrap();
        assert_eq!(idx, vec![3, 4, 5, 6]);
        // Char (not byte) indices with multi-byte text.
        let (_, idx) = fuzzy_indices("ßl", "Größe lernen").unwrap();
        assert_eq!(idx, vec![3, 6]);
        let chars: Vec<char> = "Größe lernen".chars().collect();
        assert_eq!(chars[3], 'ß');
        assert_eq!(chars[6], 'l');
    }

    #[test]
    fn indices_always_valid() {
        let cases = [
            ("abc", "xaxbxcabc"),
            ("aaa", "aaaa aaa"),
            ("ts", "test strings"),
            ("cs101", "Intro to CS 101 notes"),
            ("é", "café"),
            ("hw", "Physics homework (week 3)"),
        ];
        for (q, c) in cases {
            let (_, idx) = fuzzy_indices(q, c).unwrap();
            let chars: Vec<char> = c.chars().collect();
            let qc: Vec<char> = q.chars().filter(|c| !c.is_whitespace()).collect();
            assert_eq!(idx.len(), qc.len(), "{q} in {c}");
            assert!(idx.windows(2).all(|w| w[0] < w[1]), "{q} in {c}: {idx:?}");
            for (k, &i) in idx.iter().enumerate() {
                assert_eq!(lower1(chars[i]), lower1(qc[k]), "{q} in {c}: {idx:?}");
            }
        }
    }

    #[test]
    fn long_inputs_do_not_panic() {
        let long_q = "a".repeat(MAX_Q + 10);
        let long_c = "a".repeat(5000);
        assert!(fuzzy_score(&long_q, &long_c).is_some());
        assert!(fuzzy_score(&long_q, "aaa").is_none());
        let (_, idx) = fuzzy_indices(&long_q, &long_c).unwrap();
        assert_eq!(idx.len(), long_q.len());
        // Long candidate with a normal query: scored, positions via greedy fallback.
        let big = format!("{} needle", "x".repeat(3000));
        assert!(fuzzy_score("needle", &big).is_some());
        let (_, idx) = fuzzy_indices("needle", &big).unwrap();
        assert_eq!(idx.len(), 6);
        // Scores stay well inside i32 for huge gaps.
        let gap = format!("a{}b", " ".repeat(100_000));
        assert!(fuzzy_score("ab", &gap).unwrap() > NEG);
    }

    #[test]
    fn sorting_commands_by_score() {
        let labels = ["Go to Today", "Settings", "Save now", "Show completed tasks", "Start focus timer"];
        let mut v: Vec<(i32, &str)> = labels.iter().filter_map(|l| fuzzy_score("set", l).map(|s| (s, *l))).collect();
        v.sort_by_key(|e| std::cmp::Reverse(e.0));
        assert_eq!(v[0].1, "Settings");
        let mut v: Vec<(i32, &str)> = labels.iter().filter_map(|l| fuzzy_score("sf", l).map(|s| (s, *l))).collect();
        v.sort_by_key(|e| std::cmp::Reverse(e.0));
        assert_eq!(v[0].1, "Start focus timer");
    }

    #[test]
    fn command_keywords_find_commands() {
        assert!(command_score("pomodoro", "Start focus timer", "pomodoro timer concentrate").is_some());
        let (s_kw, on_label) = command_score("dark", "Theme: Dark", "appearance colors").unwrap();
        assert!(on_label && s_kw > 0);
        // Label matches beat keyword-only matches.
        let label = command_score("set", "Settings", "preferences").unwrap().0;
        let kw = command_score("set", "Keyboard shortcuts", "keys hotkeys help cheatsheet").map_or(i32::MIN, |x| x.0);
        assert!(label > kw);
    }

    #[test]
    fn min_score_filters_scattered_matches() {
        assert!(s("abc", "abc") >= min_score(3));
        assert!(s("not", "Annotate") >= min_score(3));
        let scattered = s("abc", "xxxxxxxxxxxxxxxxxxxxa xxxxxxxxxxxxx b xxxxxxxxxxxxxxxxxxxxxx c");
        assert!(scattered < min_score(3));
        assert_eq!(min_score(1), i32::MIN);
    }

    #[test]
    fn query_prefixes() {
        assert_eq!(parse_query("> new"), (Scope::Commands, "new"));
        assert_eq!(parse_query("#work"), (Scope::Tags, "work"));
        assert_eq!(parse_query("  @ cs 101 "), (Scope::Places, "cs 101"));
        assert_eq!(parse_query("/lecture"), (Scope::Notes, "lecture"));
        assert_eq!(parse_query(" plain text "), (Scope::All, "plain text"));
        assert_eq!(parse_query(""), (Scope::All, ""));
        assert_eq!(parse_query(">"), (Scope::Commands, ""));
        assert_eq!(parse_query("a>b"), (Scope::All, "a>b"));
    }

    #[test]
    fn substring_highlight_positions() {
        assert_eq!(substring_positions("The Quick fox", "quick"), vec![4, 5, 6, 7, 8]);
        assert_eq!(substring_positions("Größe", "öß"), vec![2, 3]);
        assert!(substring_positions("abc", "xyz").is_empty());
        assert!(substring_positions("ab", "abc").is_empty());
        assert!(substring_positions("abc", "").is_empty());
    }

    #[test]
    fn highlighted_job_splits_on_char_boundaries() {
        let base = TextFormat::default();
        let strong = TextFormat { color: Color32::RED, ..Default::default() };
        let mut job = LayoutJob::default();
        append_highlighted(&mut job, "Größe", &[0, 3, 99], &base, &strong);
        assert_eq!(job.text, "Größe");
        let colored: Vec<&str> =
            job.sections.iter().filter(|s| s.format.color == Color32::RED).map(|s| &job.text[s.byte_range.start.0..s.byte_range.end.0]).collect();
        assert_eq!(colored, vec!["G", "ß"]);
        let mut job = LayoutJob::default();
        append_highlighted(&mut job, "", &[0], &base, &strong);
        assert!(job.text.is_empty());
    }

    #[test]
    fn note_names_from_paths() {
        assert_eq!(note_name("CS 101/Lectures/Intro.md"), "Intro");
        assert_eq!(note_name("Top.md"), "Top");
        assert_eq!(note_name("noext"), "noext");
    }

    #[test]
    fn navigation_wraps_and_clamps() {
        let mut p = Palette::default();
        p.navigate(1); // no items: no-op
        assert_eq!(p.highlight, 0);
        p.items = (0..5).map(|i| Item::new(Group::Commands, Target::Cmd(Cmd::SaveNow), format!("{i}"), Icon::Glyph("+"))).collect();
        p.navigate(-1);
        assert_eq!(p.highlight, 4);
        p.navigate(1);
        assert_eq!(p.highlight, 0);
        p.navigate(5);
        assert_eq!(p.highlight, 4);
        p.navigate(-5);
        assert_eq!(p.highlight, 0);
        p.navigate(3); // several arrow presses in one frame clamp
        assert_eq!(p.highlight, 3);
    }

    // --- Integration with AppState (uses a throwaway data folder) -----------

    struct TmpState {
        st: AppState,
        dir: std::path::PathBuf,
    }

    impl Drop for TmpState {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn tmp_state(tag: &str) -> TmpState {
        let dir = std::env::temp_dir().join(format!("tempo-palette-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let st = AppState::new(crate::storage::Storage::new(dir.clone()));
        TmpState { st, dir }
    }

    fn labels(items: &[Item]) -> Vec<(Group, String)> {
        items.iter().map(|i| (i.group, i.label.clone())).collect()
    }

    #[test]
    fn composed_and_decomposed_note_queries_find_the_same_notes() {
        let mut t = tmp_state("nfc-threshold");
        let st = &mut t.st;
        st.notes.write("aaaaaaaaaa\u{e9}aaaaax.md", "x").unwrap();
        st.notes.scan();
        let found = |st: &AppState, q: &str| build_items(st, q, &[], "").iter().any(|i| i.group == Group::Notes);
        assert!(found(st, "/\u{e9}x"));
        assert!(found(st, "/e\u{301}x"));
    }

    #[test]
    fn the_old_customize_command_name_still_finds_shortcuts() {
        let t = tmp_state("customize");
        let items = build_items(&t.st, "> customize shortcuts", &[], "");
        assert_eq!(items.first().map(|i| i.label.as_str()), Some("Keyboard shortcuts"));
    }

    #[test]
    fn builds_grouped_results_and_activates() {
        let mut t = tmp_state("build");
        let st = &mut t.st;
        let inbox = st.store.inbox_id();
        let folder = st.store.add_folder("School");
        let math = st.store.add_list("Math 101", Some(folder));
        let hw = st.store.add_task(math, "Math homework");
        let done = st.store.add_task(inbox, "Math quiz");
        st.store.set_status(done, crate::model::Status::Done);
        let tagged = st.store.add_task(inbox, "Buy milk");
        st.store.task_mut(tagged).unwrap().tags.push("errands".into());
        st.store.task_mut(tagged).unwrap().notes = "remember the mathematics book".into();

        // Empty query: suggested commands + places, natural group order.
        let items = build_items(st, "", &[], "");
        assert!(items.iter().any(|i| i.target == Target::Cmd(Cmd::NewTask)));
        assert!(items.iter().any(|i| i.target == Target::List(math)));
        assert!(items.iter().all(|i| i.group != Group::Tasks));
        assert!(items.windows(2).all(|w| w[0].group <= w[1].group));

        // "math": list, folder-qualified list, tasks (open first, done marked).
        let items = build_items(st, "math", &[], "");
        let tasks: Vec<&Item> = items.iter().filter(|i| i.group == Group::Tasks).collect();
        assert_eq!(tasks[0].target, Target::Task(hw));
        assert!(!tasks[0].done);
        assert!(tasks.iter().any(|i| i.target == Target::Task(done) && i.done));
        // Words inside task notes are found too (after title matches); open
        // tasks come before completed ones.
        let order: Vec<&Target> = tasks.iter().map(|i| &i.target).collect();
        assert_eq!(order, vec![&Target::Task(hw), &Target::Task(tagged), &Target::Task(done)]);
        assert!(tasks[1].detail.contains("match in notes"));
        assert!(items.iter().any(|i| i.target == Target::List(math)));
        assert!(items.len() <= MAX_RESULTS);
        // Groups stay contiguous.
        let mut seen = Vec::new();
        for it in &items {
            if seen.last() != Some(&it.group) {
                assert!(!seen.contains(&it.group), "{:?}", labels(&items));
                seen.push(it.group);
            }
        }

        // Prefix scopes.
        let items = build_items(st, "#err", &[], "");
        assert_eq!(labels(&items), vec![(Group::Places, "errands".to_string())]);
        let items = build_items(st, ">theme", &[], "");
        assert!(!items.is_empty() && items.iter().all(|i| i.group == Group::Commands));
        let items = build_items(st, "@", &[], "");
        assert!(items.iter().all(|i| i.group == Group::Places));
        assert!(items.iter().any(|i| i.target == Target::Smart(Smart::Today)));
        assert!(items.iter().any(|i| i.target == Target::Folder(folder)));

        // Activating a task outside the current selection switches to its list.
        st.selection = Selection::Smart(Smart::Today);
        st.filter.text = "zzz".into();
        st.focus_mode = true;
        activate(st, &Target::Task(hw));
        assert_eq!(st.selection, Selection::List(math));
        assert_eq!(st.selected_task, Some(hw));
        assert!(st.filter.is_empty());
        assert!(!st.focus_mode);
        // …but stays put when the task is already visible.
        st.selection = Selection::Smart(Smart::All);
        activate(st, &Target::Task(tagged));
        assert_eq!(st.selection, Selection::Smart(Smart::All));
        assert_eq!(st.selected_task, Some(tagged));

        // Deleted task: no panic, just a toast.
        st.store.delete_task(hw);
        activate(st, &Target::Task(hw));
        assert_eq!(st.selected_task, Some(tagged));

        // Commands.
        activate(st, &Target::Cmd(Cmd::View(ViewMode::Calendar)));
        assert_eq!(st.settings.view, ViewMode::Calendar);
        assert!(st.settings_dirty);
        activate(st, &Target::Cmd(Cmd::Theme(ThemeChoice::Light)));
        assert_eq!(st.settings.theme, ThemeChoice::Light);
        let before = st.settings.show_completed;
        activate(st, &Target::Cmd(Cmd::ToggleCompleted));
        assert_eq!(st.settings.show_completed, !before);
        st.selection = Selection::List(math);
        activate(st, &Target::Cmd(Cmd::NewList));
        assert!(matches!(st.name_dialog, Some((NameDialog::NewList { folder: Some(f) }, _)) if f == folder));
        activate(st, &Target::Cmd(Cmd::NewNote));
        assert_eq!(st.section, Section::Notes);
        assert_eq!(st.notes_ui.request_new, Some(crate::notes::ui::NewItem::Note(None)));
        // Printing waits for the note page, like the button and the keys.
        let week = st.notes.create_note("", "Week 1", crate::notes::format::Format::Markdown, "Cells").unwrap();
        st.notes.scan();
        assert!(st.open_note(&week));
        st.section = Section::Tasks;
        activate(st, &Target::Cmd(Cmd::PrintNote));
        assert_eq!(st.section, Section::Notes);
        assert_eq!(st.notes_ui.request_print.as_deref(), Some(week.as_str()));
        st.notes_ui.request_print = None;
        // The rows that name the open note are rebuilt when another opens.
        let week2 = st.notes.create_note("", "Week 2", crate::notes::format::Format::Markdown, "More").unwrap();
        st.notes.scan();
        let key = DataKey::of(st);
        assert!(st.open_note(&week2));
        assert_ne!(DataKey::of(st), key);
        assert!(build_items(st, ">print", &[], "").iter().any(|i| i.label.contains("Week 2")));
        activate(st, &Target::Cmd(Cmd::NewTask));
        assert_eq!(st.section, Section::Tasks);
        assert!(st.focus_quick_add);
        activate(st, &Target::Cmd(Cmd::Go(Smart::Important)));
        assert_eq!(st.selection, Selection::Smart(Smart::Important));
        activate(st, &Target::Tag("errands".into()));
        assert_eq!(st.selection, Selection::Tag("errands".into()));

        // Focus timer commands.
        st.selected_task = Some(tagged);
        activate(st, &Target::Cmd(Cmd::StartFocus));
        assert!(st.pomodoro.is_running());
        assert_eq!(st.pomodoro.task, Some(tagged));
        let items = build_items(st, ">focus", &[], "");
        assert!(items.iter().any(|i| i.target == Target::Cmd(Cmd::PauseFocus)));
        assert!(!items.iter().any(|i| i.target == Target::Cmd(Cmd::StartFocus)));
        activate(st, &Target::Cmd(Cmd::PauseFocus));
        assert!(st.pomodoro.is_paused());
        activate(st, &Target::Cmd(Cmd::ResumeFocus));
        assert!(st.pomodoro.is_running());
        activate(st, &Target::Cmd(Cmd::StopFocus));
        assert!(!st.pomodoro.is_active());
    }

    #[test]
    fn note_search_accepts_composed_and_decomposed_names() {
        let mut t = tmp_state("accent-search");
        let st = &mut t.st;
        st.notes.create_note("", "Re\u{301}vision", crate::notes::format::Format::Markdown, "Chapter 1").unwrap();
        st.notes.scan();
        let entry = st.notes.notes().find(|e| e.name == "Révision").unwrap();
        for query in ["Révision", "Re\u{301}vision"] {
            let items = build_items(st, &format!("/{query}"), &[], "");
            assert_eq!(items[0].label, "Révision");
            assert_eq!(items[0].target, Target::Note(entry.rel.clone()));
            assert_eq!(items[0].hl, (0..8).collect::<Vec<_>>());
            let mask = crate::notes::ui::filter_mask(&st.notes.entries, &query.to_lowercase());
            assert!(st.notes.entries.iter().zip(mask).any(|(e, matched)| e.rel == entry.rel && matched));
        }
    }

    #[test]
    fn notes_and_note_text_results() {
        let mut t = tmp_state("notes");
        let st = &mut t.st;
        let rel = st.notes.create_note("", "Recursion lecture", crate::notes::format::Format::Markdown, "# Recursion\n\nBase case and the call stack\n").unwrap();
        st.notes.create_note("", "Shopping", crate::notes::format::Format::Markdown, "milk\n").unwrap();
        st.notes.scan();

        // Empty query lists recent notes.
        let items = build_items(st, "", &[], "");
        assert!(items.iter().any(|i| i.group == Group::Notes && i.target == Target::Note(rel.clone())));

        // Name match.
        let items = build_items(st, "/recur", &[], "");
        assert!(items.iter().all(|i| matches!(i.group, Group::Notes | Group::NoteText)));
        assert_eq!(items[0].target, Target::Note(rel.clone()));

        // Text hits appear only for the needle they were fetched for, and last.
        let hits = st.notes.search("call stack", 20);
        assert!(hits.iter().any(|h| h.0 == rel && h.1 == 3));
        let items = build_items(st, "call stack", &hits, "call stack");
        let text_items: Vec<&Item> = items.iter().filter(|i| i.group == Group::NoteText).collect();
        assert_eq!(text_items.len(), 1);
        assert_eq!(text_items[0].target, Target::NoteLine(rel.clone(), 3));
        assert!(text_items[0].detail.contains("line 3"));
        assert!(!text_items[0].hl.is_empty());
        assert_eq!(items.last().map(|i| i.group), Some(Group::NoteText));
        let stale = build_items(st, "call stac", &hits, "call stack");
        assert!(stale.iter().all(|i| i.group != Group::NoteText));

        activate(st, &Target::NoteLine(rel.clone(), 3));
        assert_eq!(st.section, Section::Notes);
        assert_eq!(st.open_note.as_ref().map(|n| n.rel.as_str()), Some(rel.as_str()));
    }

    #[test]
    fn open_close_frees_state() {
        let mut p = Palette::default();
        p.toggle();
        assert!(p.open);
        p.begin();
        p.query = "abc".into();
        p.items.push(Item::new(Group::Commands, Target::Cmd(Cmd::SaveNow), "x", Icon::Glyph("+")));
        p.note_hits.push(("a.md".into(), 1, "abc".into()));
        p.release();
        assert!(p.items.capacity() == 0 && p.note_hits.capacity() == 0 && p.query.capacity() == 0);
        assert!(!p.active);
        p.begin();
        assert!(p.query.is_empty() && p.focus_pending);
    }
}
