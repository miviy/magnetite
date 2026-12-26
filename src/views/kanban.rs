//! Kanban board.
//!
//! Tasks of the current sidebar selection are grouped into columns by status,
//! priority, list or due date (selector at the top right, remembered for the
//! session). Cards are dragged between columns to change that property and,
//! with manual sorting, dragged inside a column to reorder them. Every column
//! has an inline "+" field for quick entry.
//!
//! Each frame runs in two phases so the store is only *borrowed* while
//! painting (no per-card clones, no id lookups, nothing marked dirty just by
//! looking at it):
//! 1. **render**: columns hold `&Task`s; cards are laid out, painted and
//!    interacted with; user intents are collected as [`Action`]s;
//! 2. **apply**: the actions mutate [`AppState`].
//!
//! Cards are custom painted (one interactive widget per card) which keeps the
//! widget count low and lets a single click-and-drag target handle select,
//! drag, the checkbox and per-icon tooltips without overlapping widgets.
//!
//! A few helpers at the bottom (`paint_check`, `add_task_for_view`,
//! …) are shared with the Matrix view.

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use chrono::{Datelike, Days, NaiveDate, NaiveDateTime};
use eframe::egui::{
    self, pos2, vec2, Align, Color32, CornerRadius, CursorIcon, FontId, Galley, Id, Layout, Painter, Pos2,
    Rect, Response, RichText, Sense, Stroke, StrokeKind, TextStyle, UiBuilder, Vec2,
};
use egui::text::{LayoutJob, TextFormat, TextWrapping};

use crate::icons::{self, Icon};
use crate::model::{Id as TaskId, List, Priority, SortBy, Status, Task, TaskDetails, TaskPlace, TaskStore};
use crate::state::{priority_rank, AppState, Selection, Smart};
use crate::theme::{self, Palette};
use crate::views::{self, DragTask};
use crate::widgets;

// ---------------------------------------------------------------------------
// Layout constants
// ---------------------------------------------------------------------------

const MIN_COL_W: f32 = 210.0;
/// Columns grow to fill the width when there are few of them, but cards wider
/// than this read poorly, so they stop growing here.
const MAX_COL_W: f32 = 460.0;
const MIN_COL_H: f32 = 160.0;
const COL_GAP: f32 = theme::PANEL_GAP;
const COL_PAD: f32 = 8.0;
const HEADER_H: f32 = 34.0;
/// Room left on the right of cards for the (floating) scroll bar.
const SCROLL_GUTTER: f32 = 4.0;

const CARD_GAP: f32 = 8.0;
const CARD_PAD_X: f32 = 10.0;
const CARD_PAD_Y: f32 = 11.0;
/// Horizontal room reserved for the priority stripe.
const STRIPE_SPACE: f32 = 4.0;
const CHECK_R: f32 = 7.5;
const CHECK_GAP: f32 = 8.0;
const META_GAP: f32 = 5.0;
const META_ROW_GAP: f32 = 4.0;
const META_ITEM_GAP: f32 = 6.0;
const MAX_TAGS: usize = 3;
const TITLE_ROWS: usize = 3;

/// The Done column shows this many most-recently completed tasks by default.
const DONE_CAP: usize = 50;

/// Auto-scroll while dragging near an edge: zone width and max speed (pt/frame).
const EDGE_ZONE: f32 = 36.0;
const EDGE_SPEED: f32 = 12.0;

/// Cards further than this outside a column's visible area are not laid out
/// (their cached height is reserved instead).
const VIRT_MARGIN: f32 = 300.0;

pub(crate) const ROLLED_MSG: &str = "Recurring task: next occurrence scheduled";

// ---------------------------------------------------------------------------
// Grouping
// ---------------------------------------------------------------------------

/// What the board's columns represent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum GroupBy {
    #[default]
    Status,
    Priority,
    List,
    Due,
}

impl GroupBy {
    pub const ALL: [GroupBy; 4] = [GroupBy::Status, GroupBy::Priority, GroupBy::List, GroupBy::Due];

    pub fn label(self) -> &'static str {
        match self {
            GroupBy::Status => "Status",
            GroupBy::Priority => "Priority",
            GroupBy::List => "List",
            GroupBy::Due => "Due",
        }
    }

    /// How Settings saves it (`Settings::board_group`).
    pub fn id(self) -> &'static str {
        match self {
            GroupBy::Status => "status",
            GroupBy::Priority => "priority",
            GroupBy::List => "list",
            GroupBy::Due => "due",
        }
    }

    /// The grouping saved as `id`; anything else means Status.
    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|g| g.id() == id).unwrap_or_default()
    }

    pub(crate) fn tooltip(self) -> &'static str {
        match self {
            GroupBy::Status => "Group by task status",
            GroupBy::Priority => "Group by priority level",
            GroupBy::List => "One column per list, ordered like the sidebar, or per folder inside the one list shown",
            GroupBy::Due => "Group by due date",
        }
    }
}

/// Due-date column of the "Due" grouping.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DueBucket {
    Overdue,
    Today,
    Tomorrow,
    ThisWeek,
    Later,
    NoDate,
}

impl DueBucket {
    pub const ALL: [DueBucket; 6] = [
        DueBucket::Overdue,
        DueBucket::Today,
        DueBucket::Tomorrow,
        DueBucket::ThisWeek,
        DueBucket::Later,
        DueBucket::NoDate,
    ];

    pub fn label(self) -> &'static str {
        match self {
            DueBucket::Overdue => "Overdue",
            DueBucket::Today => "Today",
            DueBucket::Tomorrow => "Tomorrow",
            DueBucket::ThisWeek => "This week",
            DueBucket::Later => "Later",
            DueBucket::NoDate => "No date",
        }
    }

    pub fn index(self) -> usize {
        match self {
            DueBucket::Overdue => 0,
            DueBucket::Today => 1,
            DueBucket::Tomorrow => 2,
            DueBucket::ThisWeek => 3,
            DueBucket::Later => 4,
            DueBucket::NoDate => 5,
        }
    }

    /// Column for a due date. Purely date based (a task due today at a time
    /// that has passed stays in "Today"; its label turns red). "This week"
    /// covers the days after tomorrow up to the end of the current week, so it
    /// is empty on the last two days of the week.
    pub fn of(due: Option<NaiveDate>, today: NaiveDate, week_starts_monday: bool) -> Self {
        let Some(d) = due else { return DueBucket::NoDate };
        if d < today {
            DueBucket::Overdue
        } else if d == today {
            DueBucket::Today
        } else if Some(d) == today.succ_opt() {
            DueBucket::Tomorrow
        } else if d <= end_of_week(today, week_starts_monday) {
            DueBucket::ThisWeek
        } else {
            DueBucket::Later
        }
    }

    /// Due date given to a task dropped on (or created in) this column.
    ///
    /// * `None`: not a valid target (Overdue; "This week" once the week has
    ///   no days left after tomorrow).
    /// * `Some(None)`: remove the due date.
    /// * Today → today, Tomorrow → today + 1, This week → the last day of the
    ///   week, Later → one week from today (always after this week and never
    ///   "Tomorrow"), No date → none.
    pub fn drop_due(self, today: NaiveDate, week_starts_monday: bool) -> Option<Option<NaiveDate>> {
        match self {
            DueBucket::Overdue => None,
            DueBucket::Today => Some(Some(today)),
            DueBucket::Tomorrow => today.succ_opt().map(Some),
            DueBucket::ThisWeek => {
                let eow = end_of_week(today, week_starts_monday);
                let first = today.checked_add_days(Days::new(2))?;
                (eow >= first).then_some(Some(eow))
            }
            DueBucket::Later => today.checked_add_days(Days::new(7)).map(Some),
            DueBucket::NoDate => Some(None),
        }
    }
}

/// Last day of the week containing `day` (Sunday when weeks start on Monday,
/// Saturday when they start on Sunday).
pub fn end_of_week(day: NaiveDate, week_starts_monday: bool) -> NaiveDate {
    let idx = if week_starts_monday {
        day.weekday().num_days_from_monday()
    } else {
        day.weekday().num_days_from_sunday()
    };
    day.checked_add_days(Days::new(u64::from(6 - idx))).unwrap_or(day)
}

/// Column width: fill the available width, but stay within
/// [`MIN_COL_W`, `MAX_COL_W`] (the board scrolls horizontally when needed).
pub fn column_width(avail_w: f32, n: usize) -> f32 {
    let n = n.max(1) as f32;
    let fill = (avail_w - COL_GAP * (n - 1.0)) / n;
    if fill.is_finite() {
        fill.clamp(MIN_COL_W, MAX_COL_W)
    } else {
        MIN_COL_W
    }
}

/// Identity of a column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ColKey {
    Status(Status),
    Priority(Priority),
    List(TaskId),
    /// Of the one list shown: a folder in it, or its loose tasks.
    Folder(TaskPlace),
    Due(DueBucket),
}

const PRIORITY_COLUMNS: [Priority; 4] = [Priority::High, Priority::Medium, Priority::Low, Priority::None];

/// Lists shown as columns for the "List" grouping, ordered like the sidebar
/// (top-level lists, then each folder's lists). Smart lists and tags show
/// every list; lists with a dangling folder are appended so no task is lost.
fn board_lists<'a>(store: &'a TaskStore, sel: &Selection) -> Vec<&'a List> {
    match sel {
        Selection::List(id) | Selection::TaskFolder { list: id, .. } => store.list(*id).into_iter().collect(),
        Selection::Folder(f) => store.lists_in(Some(*f)),
        Selection::Home | Selection::Smart(_) | Selection::Tag(_) => {
            let mut v = store.lists_in(None);
            for f in store.folders_sorted() {
                v.extend(store.lists_in(Some(f.id)));
            }
            if v.len() < store.lists.len() {
                let mut rest: Vec<&List> =
                    store.lists.iter().filter(|l| !v.iter().any(|x| x.id == l.id)).collect();
                rest.sort_by_key(|l| (l.order, l.id));
                v.extend(rest);
            }
            v
        }
    }
}

/// The list whose folders are the columns: "List" with one list shown that has some.
fn folder_columns<'a>(v: &View<'a>, sel: &Selection) -> Option<&'a List> {
    match sel {
        Selection::List(id) if v.group == GroupBy::List => v.store.list(*id).filter(|l| !l.folders.is_empty()),
        _ => None,
    }
}

/// Most recently completed first; tasks without a completion time last.
fn sort_done(v: &mut [&Task]) {
    v.sort_by(|a, b| b.completed.cmp(&a.completed).then_with(|| b.id.cmp(&a.id)));
}

// ---------------------------------------------------------------------------
// Drop placement (pure)
// ---------------------------------------------------------------------------

/// Where a card sits in its column this frame (screen y range).
#[derive(Clone, Copy, Debug, PartialEq)]
struct CardPos {
    id: TaskId,
    list: TaskId,
    done: bool,
    top: f32,
    bottom: f32,
}

/// Manual-order placement relative to another task of the same list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Before(TaskId),
    After(TaskId),
}

/// Insertion slot (0..=len) for a pointer at `y`: before the first card whose
/// vertical centre is below the pointer.
fn slot_for(cards: &[CardPos], y: f32) -> usize {
    cards.iter().position(|c| y < (c.top + c.bottom) * 0.5).unwrap_or(cards.len())
}

/// Is `slot` right next to `dragged` (dropping there would not move it)?
fn is_adjacent(cards: &[CardPos], dragged: TaskId, slot: usize) -> bool {
    let prev = slot.checked_sub(1).and_then(|i| cards.get(i));
    let next = cards.get(slot);
    prev.is_some_and(|c| c.id == dragged) || next.is_some_and(|c| c.id == dragged)
}

/// Manual reordering only works among tasks of the same list (orders are
/// per list) and the same done-state (done tasks always sort last). Returns
/// the placement for a drop at `slot`, or `None` when the drop cannot (or
/// need not) change the order.
fn plan_place(cards: &[CardPos], dragged: TaskId, list: TaskId, done: bool, slot: usize) -> Option<Place> {
    if is_adjacent(cards, dragged, slot) {
        return None;
    }
    let ok = |c: &&CardPos| c.list == list && c.done == done && c.id != dragged;
    if let Some(n) = cards.get(slot).filter(ok) {
        return Some(Place::Before(n.id));
    }
    slot.checked_sub(1).and_then(|i| cards.get(i)).filter(ok).map(|p| Place::After(p.id))
}

/// Screen y of the insertion line for `slot`.
fn slot_y(cards: &[CardPos], slot: usize) -> Option<f32> {
    let first = cards.first()?;
    let last = cards.last()?;
    Some(if slot == 0 {
        first.top - CARD_GAP * 0.5
    } else if slot >= cards.len() {
        last.bottom + CARD_GAP * 0.5
    } else {
        (cards[slot - 1].bottom + cards[slot].top) * 0.5
    })
}

/// Apply a placement through `TaskStore::reorder`. Does nothing when the
/// reference task is missing or not in the same list.
fn apply_place(store: &mut TaskStore, id: TaskId, place: Place) {
    let Some(list) = store.task(id).map(|t| t.list) else { return };
    match place {
        Place::Before(b) => {
            if b != id && store.task(b).is_some_and(|t| t.list == list) {
                store.reorder(id, Some(b));
            }
        }
        Place::After(a) => {
            if a == id {
                return;
            }
            let mut seq: Vec<(i64, TaskId)> =
                store.tasks.iter().filter(|t| t.list == list && t.id != id).map(|t| (t.order, t.id)).collect();
            seq.sort_unstable();
            if let Some(i) = seq.iter().position(|&(_, x)| x == a) {
                let next = seq.get(i + 1).map(|&(_, x)| x);
                store.reorder(id, next);
            }
        }
    }
}

/// Change a task's due date. A reminder and a start date move along with it
/// (by the same number of days) so they keep their meaning; clearing the date
/// also clears the due time.
pub(crate) fn set_due_shifting(t: &mut Task, new_due: Option<NaiveDate>) {
    if t.due == new_due {
        return;
    }
    if let (Some(old), Some(new)) = (t.due, new_due) {
        let delta = new.signed_duration_since(old);
        if let Some(rem) = t.reminder.and_then(|r| r.checked_add_signed(delta)) {
            t.reminder = Some(rem);
            t.snoozed_until = None;
            t.reminder_fired = false;
        }
        if let Some(s) = t.start.and_then(|s| s.checked_add_signed(delta)) {
            t.start = Some(s);
        }
    }
    t.due = new_due;
    if new_due.is_none() {
        t.due_time = None;
    }
}

/// Signed auto-scroll speed for a pointer at `pos` in the range `[lo, hi]`:
/// negative near `lo`, positive near `hi`, proportional to how deep into the
/// edge zone the pointer is (and capped at `max` beyond the edge).
pub(crate) fn edge_scroll_speed(pos: f32, lo: f32, hi: f32, zone: f32, max: f32) -> f32 {
    if !(pos.is_finite() && lo.is_finite() && hi.is_finite()) || hi <= lo {
        return 0.0;
    }
    let zone = zone.min((hi - lo) / 3.0).max(1.0);
    if pos < lo + zone {
        -max * ((lo + zone - pos) / zone).clamp(0.0, 1.0)
    } else if pos > hi - zone {
        max * ((pos - (hi - zone)) / zone).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

// ---------------------------------------------------------------------------
// Session UI state (egui temp memory)
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct BoardUi {
    /// Column whose inline "add" field is open.
    adding: Option<ColKey>,
    add_text: String,
    focus_add: bool,
    /// Last task created through the inline field (new ones go after it).
    last_added: Option<TaskId>,
    show_all_done: bool,
    /// Pointer offset inside the card being dragged.
    grab: Vec2,
    /// Card width this frame (for the drag ghost).
    card_w: f32,
    /// Heights of cards laid out recently, so cards far outside the visible
    /// part of a column can be skipped without laying out any text. Only
    /// cards on the board this frame are kept, so it never outgrows the board.
    heights: HashMap<TaskId, CardHeight>,
    /// Frame counter used to prune `heights`.
    frame: u32,
}

/// Cached height of a laid-out card.
#[derive(Clone, Copy, Debug)]
struct CardHeight {
    /// Signature of everything the card's height depends on.
    sig: u64,
    h: f32,
    /// `BoardUi::frame` when the card was last on the board.
    seen: u32,
}

fn mem_id() -> Id {
    crate::split::id("tempo_kanban_ui")
}

// ---------------------------------------------------------------------------
// Render phase data
// ---------------------------------------------------------------------------

/// Per-frame constants for the render phase.
struct View<'a> {
    store: &'a TaskStore,
    pal: Palette,
    text: Color32,
    today: NaiveDate,
    now: NaiveDateTime,
    wsm: bool,
    group: GroupBy,
    /// What cards show under the title (Settings > Tasks > Details shown).
    details: TaskDetails,
    tags: bool,
    selected: Option<TaskId>,
    /// Show a list pill on cards (several lists visible, not grouped by list).
    list_pills: bool,
    /// Show the folder a card's task is in (within one list, not grouped by folder).
    folder_pills: bool,
    /// Manual sort is in effect, so dragging inside a column reorders.
    manual: bool,
    /// Task currently being dragged (a `DragTask` payload exists).
    drag: Option<TaskId>,
    /// List and done-state of the dragged task.
    drag_info: Option<(TaskId, bool)>,
    popup_open: bool,
    default_list: TaskId,
    /// Pixels per point (text layout snaps to pixels).
    ppp: f32,
    body: FontId,
    body_h: f32,
    small: FontId,
    small_h: f32,
}

struct Column<'a> {
    key: ColKey,
    title: Cow<'a, str>,
    color: Color32,
    tasks: Vec<&'a Task>,
    /// Number of tasks in the column (more than `tasks.len()` when the Done
    /// column is capped).
    total: usize,
    /// Valid drop target / "+" enabled.
    accepts: bool,
    /// Manual reordering possible in this column.
    reorder: bool,
}

#[derive(Debug)]
enum Action {
    Select(TaskId),
    Toggle(TaskId),
    Drop { task: TaskId, key: ColKey, place: Option<Place>, hint: bool },
    Create { key: ColKey, title: String, place: Option<Place> },
    Info(&'static str),
}

#[derive(Default)]
struct Out {
    actions: Vec<Action>,
    /// Card whose context menu is open (shown after the render phase).
    menu: Option<(Response, TaskId)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tip {
    Due,
    Recurrence,
    Reminder,
    Subtasks,
    Notes,
    Estimate,
    Focus,
    Tags,
    List,
    Important,
}

struct Meta {
    galley: Arc<Galley>,
    /// Relative to the card's top-left corner once laid out.
    rect: Rect,
    /// What precedes the text: nothing, a painted icon or a list's colour dot.
    lead: Lead,
    tip: Tip,
}

#[derive(Clone, Copy)]
enum Lead {
    None,
    Icon(Icon, Color32),
    Dot(Color32),
    /// A tag's label, in this fill.
    Tag(Color32),
}

impl Lead {
    /// Width of the lead and its gap before any text.
    fn width(self, has_text: bool) -> f32 {
        let gap = if has_text { 3.0 } else { 0.0 };
        match self {
            Lead::None => 0.0,
            Lead::Icon(..) => META_ICON + gap,
            Lead::Dot(_) => 7.0 + gap + 2.0,
            Lead::Tag(_) => views::tags::PAD_X,
        }
    }

    /// Space after the text.
    fn tail(self) -> f32 {
        if let Lead::Tag(_) = self { views::tags::PAD_X } else { 0.0 }
    }
}

/// Size of the icons in a card's meta row.
const META_ICON: f32 = 12.0;

struct CardLayout {
    title: Arc<Galley>,
    title_pos: Vec2,
    check_center: Vec2,
    size: Vec2,
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

pub fn show(ui: &mut egui::Ui, st: &mut AppState) {
    let mut bs: BoardUi = ui.ctx().data_mut(|d| std::mem::take(d.get_temp_mut_or_default::<BoardUi>(mem_id())));
    board(ui, st, &mut bs);
    ui.ctx().data_mut(|d| d.insert_temp(mem_id(), bs));
}

fn board(ui: &mut egui::Ui, st: &mut AppState, bs: &mut BoardUi) {
    bs.frame = bs.frame.wrapping_add(1);
    // Kept in settings, so the board opens grouped the same way next time.
    let group = GroupBy::from_id(&st.settings.board_group);
    toolbar(ui, st, bs, group);
    let group = GroupBy::from_id(&st.settings.board_group);
    ui.add_space(4.0);

    let drag = egui::DragAndDrop::payload::<DragTask>(ui.ctx()).map(|p| p.0);
    let manual = effective_manual(st);
    let (actions, menu) = {
        let store = &st.store;
        let tasks = st.query_tasks(true);
        let style = ui.style().clone();
        let body = TextStyle::Body.resolve(&style);
        let small = TextStyle::Small.resolve(&style);
        let (body_h, small_h) = ui.painter().fonts_mut(|f| (f.row_height(&body), f.row_height(&small)));
        let v = View {
            store,
            pal: theme::palette(ui, &st.settings),
            text: ui.visuals().text_color(),
            today: st.today,
            now: st.now,
            wsm: st.settings.week_starts_monday,
            group,
            details: st.settings.shown_task_details(),
            tags: st.settings.show_task_tags,
            selected: st.selected_task,
            list_pills: group != GroupBy::List && st.selection.within_list().is_none(),
            folder_pills: match st.selection {
                Selection::List(_) => group != GroupBy::List,
                Selection::TaskFolder { .. } => false,
                _ => group == GroupBy::List,
            },
            manual,
            drag,
            drag_info: drag.and_then(|id| store.task(id)).map(|t| (t.list, t.is_done())),
            popup_open: egui::Popup::is_any_open(ui.ctx()),
            default_list: st.default_list_for_selection(),
            ppp: ui.ctx().pixels_per_point(),
            body,
            body_h,
            small,
            small_h,
        };
        let cols = build_columns(&v, &tasks, &st.selection, st.show_completed_setting(), bs.show_all_done);
        let mut out = Out::default();
        render_board(ui, &v, &cols, bs, &mut out);
        // Dragging starts in the active pane.
        if !st.split.away() {
            paint_ghost(ui, &v, bs);
        }
        let frame = bs.frame;
        bs.heights.retain(|_, c| c.seen == frame);
        (out.actions, out.menu)
    };

    if let Some((resp, id)) = menu {
        resp.context_menu(|ui| views::task_context_menu(ui, st, id));
    }
    apply(st, bs, actions);
}

/// Manual sort is in effect (Today/Upcoming force due-date sorting).
fn effective_manual(st: &AppState) -> bool {
    st.sort() == SortBy::Manual && !matches!(st.selection, Selection::Smart(Smart::Today | Smart::Upcoming))
}

fn toolbar(ui: &mut egui::Ui, st: &mut AppState, bs: &mut BoardUi, mut group: GroupBy) {
    let h = ui.spacing().interact_size.y;
    ui.allocate_ui_with_layout(vec2(ui.available_width(), h), Layout::right_to_left(Align::Center), |ui| {
        let weak = ui.visuals().weak_text_color();
        let options: Vec<(GroupBy, &str, String)> = GroupBy::ALL.iter().map(|g| (*g, g.label(), g.tooltip().to_owned())).collect();
        if widgets::segmented(ui, &mut group, &options, false) && group.id() != st.settings.board_group {
            bs.adding = None;
            bs.add_text.clear();
            group.id().clone_into(&mut st.settings.board_group);
            st.settings_dirty = true;
        }
        if ui.available_width() < 72.0 {
            return;
        }
        ui.add_space(4.0);
        ui.label(RichText::new("Group by").small().color(weak));
        if ui.available_width() < 120.0 {
            return;
        }
        ui.add_space(8.0);
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let hint: Cow<'static, str> = if effective_manual(st) {
                Cow::Borrowed("Drag cards between columns, or within a column to reorder")
            } else {
                let sort = match st.selection {
                    Selection::Smart(Smart::Today | Smart::Upcoming) if st.sort() == SortBy::Manual => {
                        SortBy::Due
                    }
                    _ => st.sort(),
                };
                Cow::Owned(format!("Sorted by {}. Choose Manual to reorder.", sort.label().to_lowercase()))
            };
            ui.add(egui::Label::new(RichText::new(hint).small().color(weak)).truncate());
        });
    });
}

fn build_columns<'a>(
    v: &View<'a>,
    tasks: &[&'a Task],
    sel: &Selection,
    show_done: bool,
    show_all_done: bool,
) -> Vec<Column<'a>> {
    let pal = &v.pal;
    let col = |key: ColKey, title: Cow<'a, str>, color: Color32| Column {
        key,
        title,
        color,
        tasks: Vec::new(),
        total: 0,
        accepts: true,
        reorder: true,
    };
    let folders = folder_columns(v, sel);
    let mut cols: Vec<Column<'a>> = match v.group {
        GroupBy::List if folders.is_some() => folders
            .into_iter()
            .flat_map(|l| std::iter::once((None, l.name.as_str())).chain(l.folders.iter().map(|f| (Some(f.id), f.name.as_str()))).map(move |(folder, name)| (l, folder, name)))
            .map(|(l, folder, name)| col(ColKey::Folder(TaskPlace { list: l.id, folder }), Cow::Borrowed(name), theme::rgb(l.color)))
            .collect(),
        GroupBy::Status => Status::ALL
            .iter()
            .map(|&s| {
                let c = match s {
                    Status::Todo => pal.muted,
                    Status::Doing => pal.accent,
                    Status::Waiting => pal.warn,
                    Status::Done => pal.ok,
                };
                col(ColKey::Status(s), Cow::Borrowed(s.label()), c)
            })
            .collect(),
        GroupBy::Priority => PRIORITY_COLUMNS
            .iter()
            .map(|&p| col(ColKey::Priority(p), Cow::Borrowed(p.label()), widgets::priority_color(p, pal)))
            .collect(),
        GroupBy::List => board_lists(v.store, sel)
            .into_iter()
            .map(|l| col(ColKey::List(l.id), Cow::Borrowed(l.name.as_str()), theme::rgb(l.color)))
            .collect(),
        GroupBy::Due => DueBucket::ALL
            .iter()
            .map(|&b| {
                let c = match b {
                    DueBucket::Overdue => pal.danger,
                    DueBucket::Today => pal.ok,
                    DueBucket::Tomorrow => pal.warn,
                    DueBucket::ThisWeek => pal.accent,
                    DueBucket::Later | DueBucket::NoDate => pal.muted,
                };
                col(ColKey::Due(b), Cow::Borrowed(b.label()), c)
            })
            .collect(),
    };

    for &t in tasks {
        if v.group != GroupBy::Status && t.is_done() && !show_done {
            continue;
        }
        let idx = match v.group {
            GroupBy::Status => Status::ALL.iter().position(|&s| s == t.status),
            GroupBy::Priority => Some(priority_rank(t.priority) as usize),
            GroupBy::List => cols.iter().position(|c| c.key == ColKey::List(t.list) || c.key == ColKey::Folder(t.place())),
            GroupBy::Due => Some(DueBucket::of(t.due, v.today, v.wsm).index()),
        };
        if let Some(c) = idx.and_then(|i| cols.get_mut(i)) {
            c.tasks.push(t);
        }
    }

    for c in &mut cols {
        c.total = c.tasks.len();
        let done_col = c.key == ColKey::Status(Status::Done);
        if done_col {
            sort_done(&mut c.tasks);
            if !show_all_done {
                c.tasks.truncate(DONE_CAP);
            }
        }
        c.accepts = match c.key {
            ColKey::Due(b) => b.drop_due(v.today, v.wsm).is_some(),
            _ => true,
        };
        c.reorder = v.manual && !done_col;
    }
    cols
}

fn render_board(ui: &mut egui::Ui, v: &View, cols: &[Column], bs: &mut BoardUi, out: &mut Out) {
    let n = cols.len();
    if n == 0 {
        ui.label(RichText::new("Nothing to show").color(v.pal.muted));
        return;
    }
    let avail = ui.available_size();
    let col_w = column_width(avail.x, n);
    let overflow = col_w * n as f32 + COL_GAP * (n as f32 - 1.0) > avail.x + 0.5;
    // Leave room for the horizontal scroll bar when it is shown.
    let col_h = (avail.y - if overflow { 10.0 } else { 0.0 }).max(MIN_COL_H);
    bs.card_w = (col_w - 2.0 * COL_PAD - SCROLL_GUTTER).max(60.0);

    egui::ScrollArea::horizontal().id_salt("kanban_board").auto_shrink([false, false]).show_viewport(
        ui,
        |ui, viewport| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = COL_GAP;
                for col in cols {
                    let (_, rect) = ui.allocate_space(vec2(col_w, col_h));
                    column_ui(ui, v, col, rect, bs, out);
                }
            });
            // Auto-scroll sideways while dragging near the board's edges.
            if v.drag.is_some() {
                if let Some(p) = ui.ctx().pointer_latest_pos() {
                    let clip = ui.clip_rect();
                    if clip.contains(p) {
                        let speed = edge_scroll_speed(p.x, clip.left(), clip.right(), EDGE_ZONE, EDGE_SPEED);
                        let content_w = ui.min_rect().width();
                        let can = (speed < 0.0 && viewport.min.x > 0.5)
                            || (speed > 0.0 && viewport.max.x < content_w - 0.5);
                        if can {
                            ui.scroll_with_delta_animation(vec2(-speed, 0.0), egui::style::ScrollAnimation::none());
                            ui.ctx().request_repaint();
                        }
                    }
                }
            }
        },
    );
}

fn column_ui(ui: &mut egui::Ui, v: &View, col: &Column, rect: Rect, bs: &mut BoardUi, out: &mut Out) {
    // Everything inside the column goes through a child Ui so the parent's
    // horizontal cursor is only advanced by the column allocation itself.
    let mut cui = ui.new_child(
        UiBuilder::new().id_salt(("kanban_col", col.key)).max_rect(rect).layout(Layout::top_down(Align::Min)),
    );
    let zone = cui.interact(rect, crate::split::id(("kanban_zone", col.key)), Sense::hover());
    let hovering = v.drag.is_some() && zone.dnd_hover_payload::<DragTask>().is_some();
    // Overdue has no representative drop date, but its existing cards can be reordered.
    let same_col = v.drag.is_some_and(|id| col.tasks.iter().any(|t| t.id == id));
    let accepts_drop = col.accepts || same_col;

    // Background (highlighted while a card hovers it).
    let mut fill = cui.visuals().faint_bg_color;
    let mut stroke = Stroke::NONE;
    if v.drag.is_some() {
        if !accepts_drop {
            fill = fill.gamma_multiply(0.45);
            if hovering {
                cui.ctx().set_cursor_icon(CursorIcon::NotAllowed);
            }
        } else if hovering {
            fill = fill.lerp_to_gamma(v.pal.accent, 0.12);
            stroke = Stroke::new(1.5, v.pal.accent);
        }
    }
    cui.painter().rect_filled(rect, theme::card_radius(), fill);
    cui.painter().rect_stroke(rect, theme::card_radius(), stroke, StrokeKind::Inside);

    let inner = rect.shrink(COL_PAD);
    let header = Rect::from_min_size(inner.min, vec2(inner.width(), HEADER_H));
    column_header(&mut cui, v, col, header, bs);

    let body_rect = Rect::from_min_max(pos2(inner.left(), header.bottom() + 4.0), inner.max);
    if body_rect.height() < 8.0 {
        return;
    }
    let mut body = cui.new_child(
        UiBuilder::new().id_salt(("kanban_body", col.key)).max_rect(body_rect).layout(Layout::top_down(Align::Min)),
    );
    body.spacing_mut().item_spacing.y = CARD_GAP;
    if bs.adding == Some(col.key) {
        add_field(&mut body, v, col, bs, out);
    }

    let track = hovering && accepts_drop;
    let mut cards: Vec<CardPos> = Vec::new();
    let mut plan: Option<(usize, Option<Place>)> = None;
    let mut meta: Vec<Meta> = Vec::new();
    egui::ScrollArea::vertical().id_salt(("kanban_scroll", col.key)).auto_shrink([false, false]).show_viewport(
        &mut body,
        |ui, viewport| {
            ui.add_space(2.0);
            let w = (ui.available_width() - SCROLL_GUTTER).max(60.0);
            let visible = ui.clip_rect().expand2(vec2(0.0, VIRT_MARGIN));
            // While a popup is open every card is laid out, so a card whose
            // context menu is open keeps it even when scrolled far away.
            let virtualize = !v.popup_open;
            for &t in &col.tasks {
                let sig = card_sig(v, t, w);
                let skipped = bs
                    .heights
                    .get(&t.id)
                    .filter(|c| virtualize && c.sig == sig && v.drag != Some(t.id))
                    .map(|c| c.h)
                    .filter(|&h| {
                        let top = ui.cursor().top();
                        top > visible.bottom() || top + h < visible.top()
                    })
                    .map(|h| ui.allocate_space(vec2(w, h)).1);
                let r = match skipped {
                    Some(r) => r,
                    None => card(ui, v, t, w, bs, out, &mut meta),
                };
                bs.heights.insert(t.id, CardHeight { sig, h: r.height(), seen: bs.frame });
                if track {
                    cards.push(CardPos { id: t.id, list: t.list, done: t.is_done(), top: r.top(), bottom: r.bottom() });
                }
            }
            if col.tasks.is_empty() {
                placeholder(ui, v, col, w, hovering);
            }
            if col.key == ColKey::Status(Status::Done) && col.total > DONE_CAP {
                let text = if bs.show_all_done { "Show fewer".to_owned() } else { format!("Show all {}", col.total) };
                let r = ui
                    .add(egui::Button::new(RichText::new(text).small().color(v.pal.accent)).frame(false))
                    .on_hover_text(format!("The {DONE_CAP} most recently completed tasks are shown by default"));
                if r.clicked() {
                    bs.show_all_done = !bs.show_all_done;
                }
            }
            ui.add_space(2.0);

            if track {
                if let (Some(p), Some((dlist, ddone))) = (ui.ctx().pointer_latest_pos(), v.drag_info) {
                    let dragged = v.drag.unwrap_or_default();
                    let slot = slot_for(&cards, p.y);
                    // Property after the drop decides which cards it can sit next to.
                    let list = if let ColKey::List(l) = col.key { l } else { dlist };
                    let done = if let ColKey::Status(s) = col.key { s == Status::Done } else { ddone };
                    let place = if col.reorder { plan_place(&cards, dragged, list, done, slot) } else { None };
                    if place.is_some() {
                        if let Some(y) = slot_y(&cards, slot) {
                            let x0 = ui.min_rect().left() + 2.0;
                            let x1 = x0 + w - 4.0;
                            let c = v.pal.accent;
                            ui.painter().line_segment([pos2(x0, y), pos2(x1, y)], Stroke::new(2.0, c));
                            ui.painter().circle_filled(pos2(x0, y), 3.0, c);
                        }
                    }
                    plan = Some((slot, place));

                    // Auto-scroll while dragging near the top/bottom edge.
                    let clip = ui.clip_rect();
                    let speed = edge_scroll_speed(p.y, clip.top(), clip.bottom(), EDGE_ZONE, EDGE_SPEED);
                    let content_h = ui.min_rect().height();
                    let can = (speed < 0.0 && viewport.min.y > 0.5)
                        || (speed > 0.0 && viewport.max.y < content_h - 0.5);
                    if can {
                        ui.scroll_with_delta_animation(vec2(0.0, -speed), egui::style::ScrollAnimation::none());
                        ui.ctx().request_repaint();
                    }
                }
            }
        },
    );

    if let Some(p) = zone.dnd_release_payload::<DragTask>() {
        let task = p.0;
        if !accepts_drop {
            out.actions.push(Action::Info(match col.key {
                ColKey::Due(DueBucket::Overdue) => "Drop on a date column to reschedule",
                _ => "No days are left this week after tomorrow",
            }));
        } else {
            let (slot, place) = plan.unwrap_or((usize::MAX, None));
            let moved = slot != usize::MAX && !is_adjacent(&cards, task, slot);
            let hint = same_col && place.is_none() && moved && !col.reorder;
            out.actions.push(Action::Drop { task, key: col.key, place, hint });
        }
    }
}

fn column_header(ui: &mut egui::Ui, v: &View, col: &Column, rect: Rect, bs: &mut BoardUi) {
    let painter = ui.painter().clone();
    let cy = rect.center().y;
    painter.circle_filled(pos2(rect.left() + 5.0, cy), 4.5, col.color);

    // "+" button.
    let plus = Rect::from_center_size(pos2(rect.right() - icons::ICON_W / 2.0, cy), vec2(icons::ICON_W, icons::BUTTON_H));
    let resp = ui
        .scope_builder(
            UiBuilder::new()
                .id_salt(("kanban_plus", col.key))
                .max_rect(plus)
                .layout(Layout::centered_and_justified(egui::Direction::LeftToRight)),
            |ui| {
                if !col.accepts {
                    ui.disable();
                }
                icons::button(ui, Icon::Plus, bs.adding == Some(col.key), &format!("Add a task to “{}”", col.title))
            },
        )
        .inner;
    let resp = resp.on_disabled_hover_text("Tasks can't be added to this column");
    if resp.clicked() {
        if bs.adding == Some(col.key) {
            bs.adding = None;
        } else {
            bs.adding = Some(col.key);
            bs.focus_add = true;
            bs.last_added = None;
        }
        bs.add_text.clear();
    }

    // Task count, quiet like the sidebar's.
    let count = painter.layout_no_wrap(col.total.to_string(), v.small.clone(), v.pal.muted);
    let bw = count.size().x + 12.0;
    let badge = Rect::from_center_size(pos2(plus.left() - 4.0 - bw * 0.5, cy), vec2(bw, 18.0));
    painter.galley(badge.center() - count.size() * 0.5, count, v.pal.muted);

    // Title (elided to fit).
    let title_x = rect.left() + 16.0;
    let title_w = (badge.left() - 8.0 - title_x).max(8.0);
    let g = single_line(&painter, col.title.to_string(), theme::bold(14.0), v.text, title_w);
    painter.galley(pos2(title_x, cy - g.size().y * 0.5), g, v.text);

    let hr = ui.interact(
        Rect::from_min_max(rect.min, pos2(badge.right(), rect.bottom())),
        crate::split::id(("kanban_hdr", col.key)),
        Sense::hover(),
    );
    hr.on_hover_ui(|ui| header_tooltip(ui, v, col));
}

fn header_tooltip(ui: &mut egui::Ui, v: &View, col: &Column) {
    ui.label(RichText::new(col.title.as_ref()).strong());
    let n = col.total;
    let tasks = if n == 1 { "1 task".to_owned() } else { format!("{n} tasks") };
    ui.label(tasks);
    let drop_note = |d: Option<NaiveDate>| match d {
        Some(d) => format!("Drop a task here to make it due {}", widgets::friendly_date(d, v.today)),
        None => "Drop a task here to remove its due date".to_owned(),
    };
    match col.key {
        ColKey::Status(Status::Waiting) => {
            ui.weak("Blocked or waiting on someone else");
        }
        ColKey::Status(Status::Done) => {
            ui.weak("Newest first. Dropping a recurring task here schedules its next occurrence.");
        }
        ColKey::List(id) => {
            if let Some(f) = v.store.list(id).and_then(|l| l.folder).and_then(|f| v.store.folder(f)) {
                ui.weak(format!("In folder \u{201c}{}\u{201d}", f.name));
            }
        }
        ColKey::Due(b) => match b.drop_due(v.today, v.wsm) {
            Some(d) => {
                ui.weak(drop_note(d));
            }
            None if b == DueBucket::Overdue => {
                ui.weak("Past their due date. Drag them to another column to reschedule.");
            }
            None => {
                ui.weak("The week ends tomorrow, so nothing can be added here.");
            }
        },
        _ => {}
    }
}

fn add_field(ui: &mut egui::Ui, v: &View, col: &Column, bs: &mut BoardUi, out: &mut Out) {
    let field_id = crate::split::id("kanban_add_field");
    let (r, close) = ui
        .horizontal(|ui| {
            let w = (ui.available_width() - 18.0 - ui.spacing().item_spacing.x).max(40.0);
            let r = ui.add(
                egui::TextEdit::singleline(&mut bs.add_text)
                    .id(field_id)
                    .hint_text(format!("Add to {}\u{2026}", col.title))
                    .desired_width(w),
            );
            let close = icons::small_button(ui, Icon::Close, v.pal.muted, "Close (Esc)").clicked();
            (r, close)
        })
        .inner;
    let r = r.on_hover_text("Enter adds another task. Esc closes.");
    if bs.focus_add {
        r.request_focus();
        bs.focus_add = false;
    }
    let (enter, esc) = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
    if close || (r.lost_focus() && esc) {
        bs.adding = None;
        bs.add_text.clear();
    } else if r.lost_focus() && enter {
        let title = bs.add_text.trim();
        if title.is_empty() {
            bs.adding = None;
        } else {
            let title = title.to_owned();
            bs.add_text.clear();
            bs.focus_add = true;
            let list = if let ColKey::List(l) = col.key { l } else { v.default_list };
            let place = if col.reorder {
                bs.last_added
                    .filter(|id| col.tasks.iter().any(|t| t.id == *id && t.list == list && !t.is_done()))
                    .map(Place::After)
                    .or_else(|| col.tasks.iter().find(|t| t.list == list && !t.is_done()).map(|t| Place::Before(t.id)))
            } else {
                None
            };
            out.actions.push(Action::Create { key: col.key, title, place });
        }
    } else if r.lost_focus() && bs.add_text.trim().is_empty() {
        bs.adding = None;
    }
}

fn placeholder(ui: &mut egui::Ui, v: &View, col: &Column, w: f32, hovering: bool) {
    let (_, r) = ui.allocate_space(vec2(w, 64.0));
    let c = if hovering && col.accepts { v.pal.accent } else { v.pal.muted };
    if v.drag.is_some() && col.accepts {
        ui.painter().rect_stroke(r, theme::radius(), Stroke::new(1.0, c), StrokeKind::Inside);
    }
    let text = match col.key {
        ColKey::Due(DueBucket::Overdue) => "Nothing overdue",
        _ if !col.accepts => "Nothing left this week",
        ColKey::Status(Status::Done) => "Drop here to complete",
        _ => "Drop tasks here",
    };
    let label = ui.painter().layout(text.to_owned(), v.small.clone(), c, r.width() - 12.0);
    ui.painter().galley(r.center() - label.size() * 0.5, label, c);
}

// ---------------------------------------------------------------------------
// Cards
// ---------------------------------------------------------------------------

fn card(
    ui: &mut egui::Ui,
    v: &View,
    t: &Task,
    w: f32,
    bs: &mut BoardUi,
    out: &mut Out,
    meta: &mut Vec<Meta>,
) -> Rect {
    let lay = layout_card(ui.painter(), v, t, w, meta);
    let (_, rect) = ui.allocate_space(lay.size);
    let resp = ui.interact(rect, crate::split::id(("kanban_card", t.id)), Sense::click_and_drag());
    resp.widget_info(|| {
        let action = if t.is_done() { "Space marks it not done" } else { "Space marks it done" };
        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{}. Enter opens it; {action}", t.title))
    });
    resp.dnd_set_drag_payload(DragTask(t.id));
    if resp.drag_started() {
        let origin = ui.input(|i| i.pointer.press_origin()).filter(|p| rect.contains(*p));
        if let Some(p) = origin.or_else(|| resp.interact_pointer_pos()) {
            bs.grab = p - rect.min;
        }
    }
    let dragging = v.drag == Some(t.id);
    let check = Rect::from_center_size(rect.min + lay.check_center, Vec2::splat(CHECK_R * 2.0 + 6.0));
    let hover_pos = if dragging { None } else { resp.hover_pos() };
    let check_hot = hover_pos.is_some_and(|p| check.contains(p));
    if check_hot {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    if ui.is_rect_visible(rect) {
        if dragging {
            paint_slot(ui.painter(), rect, &v.pal);
        } else {
            paint_card(ui.painter(), rect, v, t, &lay, meta, resp.hovered(), check_hot);
        }
    }

    if resp.clicked() {
        // A keyboard activation has no pointer position: Space toggles the
        // completion checkbox, Enter selects the task.
        let toggle = match resp.interact_pointer_pos() {
            Some(p) => check.contains(p),
            None => ui.input(|i| i.key_pressed(egui::Key::Space)),
        };
        out.actions.push(if toggle { Action::Toggle(t.id) } else { Action::Select(t.id) });
    } else if resp.double_clicked() {
        out.actions.push(Action::Select(t.id));
    }

    let resp = match hover_pos {
        Some(p) => {
            let rel = p - rect.min;
            match meta.iter().find(|m| m.rect.contains(pos2(rel.x, rel.y))) {
                Some(m) => {
                    let tip = m.tip;
                    resp.on_hover_ui(|ui| meta_tooltip(ui, v, t, tip))
                }
                None if lay.title.elided => resp.on_hover_text(t.title.as_str()),
                None => resp,
            }
        }
        None => resp,
    };
    if resp.secondary_clicked() || (v.popup_open && resp.context_menu_opened()) {
        out.menu = Some((resp, t.id));
    }
    rect
}

/// Hash of everything a card's laid-out height depends on (title, meta row
/// contents, width, fonts). Cheap: no allocation, no text layout.
fn card_sig(v: &View, t: &Task, w: f32) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    w.to_bits().hash(&mut h);
    v.ppp.to_bits().hash(&mut h);
    theme::font_generation().hash(&mut h);
    v.body.size.to_bits().hash(&mut h);
    v.small.size.to_bits().hash(&mut h);
    t.title.hash(&mut h);
    t.is_done().hash(&mut h);
    t.due.hash(&mut h);
    t.due_time.hash(&mut h);
    v.today.hash(&mut h);
    t.recurrence.is_some().hash(&mut h);
    super::list::own_reminder(t).is_some().hash(&mut h);
    t.subtask_progress().hash(&mut h);
    (!t.notes.trim().is_empty() || t.note.is_some()).hash(&mut h);
    t.estimate_min.hash(&mut h);
    t.pomodoros.hash(&mut h);
    v.details.hash(&mut h);
    v.tags.hash(&mut h);
    t.tags.hash(&mut h);
    v.list_pills.hash(&mut h);
    if v.list_pills {
        v.store.list(t.list).map(|l| l.name.as_str()).hash(&mut h);
    }
    v.folder_pills.hash(&mut h);
    if v.list_pills || v.folder_pills {
        t.folder.and_then(|f| v.store.task_folder(t.list, f)).map(|f| f.name.as_str()).hash(&mut h);
    }
    t.important.hash(&mut h);
    h.finish()
}

fn layout_card(painter: &Painter, v: &View, t: &Task, w: f32, meta: &mut Vec<Meta>) -> CardLayout {
    let text_x = CARD_PAD_X + STRIPE_SPACE + CHECK_R * 2.0 + CHECK_GAP;
    let text_w = (w - text_x - CARD_PAD_X).max(20.0);
    let title = title_galley(painter, t, v.body.clone(), text_w, TITLE_ROWS, v.text, v.pal.muted);
    let title_h = title.size().y.max(v.body_h).max(CHECK_R * 2.0);
    let meta_h = layout_meta(painter, v, t, text_w, meta);
    let mut h = CARD_PAD_Y + title_h + CARD_PAD_Y;
    if meta_h > 0.0 {
        let off = vec2(text_x, CARD_PAD_Y + title_h + META_GAP);
        for m in meta.iter_mut() {
            m.rect = m.rect.translate(off);
        }
        h += META_GAP + meta_h;
    }
    CardLayout {
        title,
        title_pos: vec2(text_x, CARD_PAD_Y),
        check_center: vec2(CARD_PAD_X + STRIPE_SPACE + CHECK_R, CARD_PAD_Y + v.body_h * 0.5),
        size: vec2(w, h.round()),
    }
}

/// Lay out the card's meta row (wrapping) into `out`; returns its height.
fn layout_meta(painter: &Painter, v: &View, t: &Task, max_w: f32, out: &mut Vec<Meta>) -> f32 {
    out.clear();
    let pal = &v.pal;
    let mut push = |text: String, color: Color32, lead: Lead, tip: Tip| {
        let galley = painter.layout_no_wrap(text, v.small.clone(), color);
        out.push(Meta { galley, rect: Rect::NOTHING, lead, tip });
    };
    let d = v.details;
    if let Some((s, c)) = widgets::due_label(t, v.now, pal).filter(|_| d.due) {
        push(s, c, Lead::None, Tip::Due);
    }
    if d.repeat && t.recurrence.is_some() {
        push(String::new(), pal.muted, Lead::Icon(Icon::Repeat, pal.muted), Tip::Recurrence);
    }
    if d.reminder && super::list::own_reminder(t).is_some() {
        push(String::new(), pal.muted, Lead::Icon(Icon::Bell, pal.muted), Tip::Reminder);
    }
    let (done, total) = t.subtask_progress();
    if d.subtasks && total > 0 {
        let c = if done == total { pal.ok } else { pal.muted };
        push(format!("{done}/{total}"), c, Lead::Icon(Icon::Checklist, c), Tip::Subtasks);
    }
    if d.notes && (!t.notes.trim().is_empty() || t.note.is_some()) {
        push(String::new(), pal.muted, Lead::Icon(Icon::Text, pal.muted), Tip::Notes);
    }
    if let Some(min) = t.estimate_min.filter(|m| d.estimate && *m > 0) {
        push(views::list::format_minutes(min), pal.muted, Lead::Icon(Icon::Clock, pal.muted), Tip::Estimate);
    }
    if d.focus && t.pomodoros > 0 {
        push(t.pomodoros.to_string(), pal.muted, Lead::Icon(Icon::Timer, pal.muted), Tip::Focus);
    }
    if v.tags {
        for tag in t.tags.iter().take(MAX_TAGS) {
            let (color, fill) = views::tags::colors(v.store, tag, pal.card);
            push(format!("#{}", widgets::ellipsize(tag, 18)), color, Lead::Tag(fill), Tip::Tags);
        }
        if t.tags.len() > MAX_TAGS {
            push(format!("+{}", t.tags.len() - MAX_TAGS), pal.muted, Lead::None, Tip::Tags);
        }
    }
    if d.list && v.list_pills {
        if let Some(l) = v.store.list(t.list) {
            push(widgets::ellipsize(&l.name, 20), pal.muted, Lead::Dot(theme::rgb(l.color)), Tip::List);
        }
    }
    if d.list && (v.list_pills || v.folder_pills) {
        if let Some(f) = t.folder.and_then(|f| v.store.task_folder(t.list, f)) {
            push(widgets::ellipsize(&f.name, 20), pal.muted, Lead::Icon(Icon::Folder, pal.muted), Tip::List);
        }
    }
    if t.important {
        push(String::new(), pal.warn, Lead::Icon(Icon::StarFilled, pal.warn), Tip::Important);
    }

    let row_h = v.small_h + 2.0;
    let (mut x, mut y) = (0.0_f32, 0.0_f32);
    for m in out.iter_mut() {
        let has_text = m.galley.size().x > 0.0;
        let w = (m.galley.size().x + m.lead.width(has_text) + m.lead.tail()).min(max_w);
        if x > 0.0 && x + w > max_w {
            x = 0.0;
            y += row_h + META_ROW_GAP;
        }
        m.rect = Rect::from_min_size(pos2(x, y), vec2(w, row_h));
        x += w + META_ITEM_GAP;
    }
    if out.is_empty() {
        0.0
    } else {
        y + row_h
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_card(
    painter: &Painter,
    rect: Rect,
    v: &View,
    t: &Task,
    lay: &CardLayout,
    meta: &[Meta],
    hovered: bool,
    check_hot: bool,
) {
    let done = t.is_done();
    let mut p = painter.clone();
    if done {
        p.multiply_opacity(0.6);
    }
    let fill = if hovered { v.pal.card_hover } else { v.pal.card };
    p.rect_filled(rect, theme::radius(), fill);
    let stroke = if v.selected == Some(t.id) {
        Stroke::new(1.5, v.pal.accent)
    } else {
        theme::divider(v.pal.border)
    };
    p.rect_stroke(rect, theme::radius(), stroke, StrokeKind::Inside);

    // 3px stripe: priority colour, or list colour when grouped by priority.
    let stripe = if v.group == GroupBy::Priority {
        widgets::list_color(v.store, t.list)
    } else if t.priority == Priority::None {
        v.pal.muted.gamma_multiply(0.45)
    } else {
        widgets::priority_color(t.priority, &v.pal)
    };
    let sr = Rect::from_min_max(pos2(rect.left() + 2.0, rect.top() + 6.0), pos2(rect.left() + 5.0, rect.bottom() - 6.0));
    if sr.height() > 0.0 && (v.group == GroupBy::Priority || t.priority != Priority::None) {
        p.rect_filled(sr, 1.5, stripe);
    }

    let ring = if t.priority == Priority::None { v.pal.muted } else { widgets::priority_color(t.priority, &v.pal) };
    paint_check(&p, rect.min + lay.check_center, CHECK_R, done, check_hot, ring, &v.pal);
    p.galley(rect.min + lay.title_pos, lay.title.clone(), v.text);

    for m in meta {
        let r = m.rect.translate(rect.min.to_vec2());
        let gh = m.galley.size().y;
        match m.lead {
            Lead::None => {}
            Lead::Icon(icon, c) => icons::paint_sized(&p, pos2(r.left() + META_ICON / 2.0, r.center().y), icon, c, META_ICON),
            Lead::Dot(c) => {
                p.circle_filled(pos2(r.left() + 3.5, r.center().y), 3.5, c);
            }
            Lead::Tag(fill) => views::tags::paint_fill(&p, r.left() + m.lead.width(true), r.center().y, &m.galley, fill),
        }
        let x = r.left() + m.lead.width(true);
        p.galley(pos2(x, r.center().y - gh * 0.5), m.galley.clone(), v.pal.muted);
    }
}

fn meta_tooltip(ui: &mut egui::Ui, v: &View, t: &Task, tip: Tip) {
    match tip {
        Tip::Due => {
            if let Some(d) = t.due {
                let mut s = d.format("%A, %B %-d, %Y").to_string();
                if let Some(time) = t.due_time {
                    s.push_str(" at ");
                    s.push_str(&widgets::friendly_time(time));
                }
                ui.label(format!("Due {s}"));
                if t.is_overdue(v.now) {
                    ui.colored_label(v.pal.danger, "Overdue");
                }
            }
        }
        Tip::Recurrence => {
            if let Some(r) = t.recurrence {
                ui.label(r.describe());
            }
        }
        Tip::Reminder => {
            if let Some(r) = t.reminder {
                let when = format!("{} {}", widgets::friendly_date(r.date(), v.today), widgets::friendly_time(r.time()));
                ui.label(format!("Reminder: {when}"));
                if t.reminder_fired {
                    ui.weak("Already shown");
                }
            }
        }
        Tip::Subtasks => {
            let (d, n) = t.subtask_progress();
            ui.label(format!("{d} of {n} subtasks done"));
        }
        Tip::Notes => {
            if !t.notes.trim().is_empty() {
                ui.label("Has notes");
            }
            if let Some(n) = &t.note {
                ui.label(format!("Linked note: {n}"));
            }
        }
        Tip::Estimate => {
            if let Some(min) = t.estimate_min {
                ui.label(format!("Estimate: {}", views::list::format_minutes(min)));
            }
        }
        Tip::Focus => {
            let n = t.pomodoros;
            ui.label(format!("{n} focus session{}", if n == 1 { "" } else { "s" }));
        }
        Tip::Tags => {
            let all: Vec<String> = t.tags.iter().map(|g| format!("#{g}")).collect();
            ui.label(all.join("  "));
        }
        Tip::List => {
            ui.label(format!("List: {}", v.store.place_path(t.place())));
        }
        Tip::Important => {
            ui.label("Marked important");
        }
    }
}

/// Placeholder painted where the dragged card came from.
fn paint_slot(painter: &Painter, rect: Rect, pal: &Palette) {
    painter.rect_filled(rect, theme::radius(), pal.accent.gamma_multiply(0.07));
    painter.rect_stroke(rect, theme::radius(), Stroke::new(1.0, pal.accent.gamma_multiply(0.45)), StrokeKind::Inside);
}

/// The dragged card follows the pointer on a tooltip layer.
fn paint_ghost(ui: &egui::Ui, v: &View, bs: &BoardUi) {
    let Some(id) = v.drag else { return };
    let Some(t) = v.store.task(id) else { return };
    let Some(p) = ui.ctx().pointer_latest_pos() else { return };
    let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, crate::split::id("kanban_ghost")));
    let mut meta = Vec::new();
    let lay = layout_card(&painter, v, t, bs.card_w.max(60.0), &mut meta);
    let grab = vec2(bs.grab.x.clamp(0.0, lay.size.x), bs.grab.y.clamp(0.0, lay.size.y));
    let rect = Rect::from_min_size(p - grab, lay.size);
    painter.add(ui.visuals().popup_shadow.as_shape(rect, CornerRadius::from(theme::radius())));
    paint_card(&painter, rect, v, t, &lay, &meta, true, false);
}

// ---------------------------------------------------------------------------
// Apply phase
// ---------------------------------------------------------------------------

fn apply(st: &mut AppState, bs: &mut BoardUi, actions: Vec<Action>) {
    for a in actions {
        match a {
            Action::Select(id) => st.select_task(id),
            Action::Toggle(id) => {
                if st.store.toggle_done(id) {
                    st.toast_ok(ROLLED_MSG);
                }
            }
            Action::Drop { task, key, place, hint } => drop_task(st, task, key, place, hint),
            Action::Create { key, title, place } => {
                if let Some(id) = create_in_column(st, key, &title, place) {
                    bs.last_added = Some(id);
                    st.show_new_task(id);
                }
            }
            Action::Info(msg) => st.toast(msg),
        }
    }
}

/// Set the column's property on a dropped task, then reorder if requested.
/// Only touches the store when something actually changes.
fn drop_task(st: &mut AppState, id: TaskId, key: ColKey, place: Option<Place>, hint: bool) {
    let Some(before) = st.store.task(id).cloned() else { return };
    let mut changed = false;
    match key {
        ColKey::Status(s) => {
            if before.status != s {
                changed = true;
                if st.store.set_status(id, s) {
                    st.toast_ok(ROLLED_MSG);
                }
            }
        }
        ColKey::Priority(p) => {
            if before.priority != p {
                if let Some(t) = st.store.task_mut(id) {
                    t.priority = p;
                }
                changed = true;
            }
        }
        ColKey::List(l) => changed = st.store.move_to_list(id, l),
        ColKey::Folder(to) => changed = st.store.move_task(id, to),
        ColKey::Due(b) => {
            if DueBucket::of(before.due, st.today, st.settings.week_starts_monday) != b {
                if let Some(new_due) = b.drop_due(st.today, st.settings.week_starts_monday) {
                    if let Some(t) = st.store.task_mut(id) {
                        set_due_shifting(t, new_due);
                        changed = true;
                    }
                }
            }
        }
    }
    if let Some(p) = place {
        apply_place(&mut st.store, id, p);
        changed = true;
    } else if hint && !changed {
        if key == ColKey::Status(Status::Done) {
            st.toast("Completed tasks are listed newest first");
        } else {
            st.toast("Choose Manual sort to reorder cards");
        }
    }
    if changed {
        report_if_hidden(st, id, false);
    }
}

fn create_in_column(st: &mut AppState, key: ColKey, title: &str, place: Option<Place>) -> Option<TaskId> {
    let title = title.trim();
    if title.is_empty() {
        return None;
    }
    let to = match key {
        // With one folder shown, its list is the only column.
        ColKey::List(l) if st.store.list(l).is_some() => Some(st.default_place_for_selection()).filter(|p| p.list == l).unwrap_or(TaskPlace::list(l)),
        ColKey::Folder(to) if st.store.list(to.list).is_some() => to,
        _ => st.default_place_for_selection(),
    };
    let id = add_task_for_view(st, to, title);
    match key {
        ColKey::Status(s) => {
            if s != Status::Todo {
                st.store.set_status(id, s);
            }
        }
        ColKey::Priority(p) => {
            if let Some(t) = st.store.task_mut(id) {
                t.priority = p;
            }
        }
        ColKey::List(_) | ColKey::Folder(_) => {}
        ColKey::Due(b) => {
            if let Some(d) = b.drop_due(st.today, st.settings.week_starts_monday) {
                if let Some(t) = st.store.task_mut(id) {
                    set_due_shifting(t, d);
                }
            }
        }
    }
    if let Some(p) = place {
        apply_place(&mut st.store, id, p);
    }
    report_if_hidden(st, id, true);
    Some(id)
}

// ---------------------------------------------------------------------------
// Helpers shared with the Matrix view
// ---------------------------------------------------------------------------

/// Create a task for the current view: in `to`, plus whatever makes it
/// appear in the current smart list or tag (Today/Next 7 days → due today,
/// Important → important, #tag → tagged).
pub(crate) fn add_task_for_view(st: &mut AppState, to: TaskPlace, title: &str) -> TaskId {
    enum Extra {
        DueToday,
        Important,
        Tag(String),
        Nothing,
    }
    let extra = match &st.selection {
        Selection::Smart(Smart::Today | Smart::Upcoming) => Extra::DueToday,
        Selection::Smart(Smart::Important) => Extra::Important,
        Selection::Tag(tag) => Extra::Tag(tag.clone()),
        _ => Extra::Nothing,
    };
    let today = st.today;
    let id = st.store.add_task_in(to, title);
    if let Some(t) = st.store.task_mut(id) {
        match extra {
            Extra::DueToday => t.due = Some(today),
            Extra::Important => t.important = true,
            Extra::Tag(tag) => t.tags.push(tag),
            Extra::Nothing => {}
        }
    }
    id
}

/// Toast when a task just added/moved is not visible in the current view.
pub(crate) fn report_if_hidden(st: &mut AppState, id: TaskId, added: bool) {
    let Some(t) = st.store.task(id) else { return };
    let hidden_done = t.is_done()
        && !st.shows_completed()
        && st.view() != crate::model::ViewMode::Kanban;
    if st.in_selection(t) && st.filter.matcher()(t) && !hidden_done {
        return;
    }
    let title = widgets::ellipsize(&t.title, 32);
    let view = st.selection_title();
    let msg = if added {
        format!("Added \u{201c}{title}\u{201d}. Hidden by the current view or filter.")
    } else {
        format!("\u{201c}{title}\u{201d} is no longer in {view}")
    };
    st.toast(msg);
}

/// Task title as a galley wrapped to `width`, at most `max_rows` rows
/// (ellipsized). Done tasks are struck through; empty titles show
/// "Untitled".
pub(crate) fn title_galley(
    painter: &Painter,
    t: &Task,
    font: FontId,
    width: f32,
    max_rows: usize,
    text: Color32,
    muted: Color32,
) -> Arc<Galley> {
    let done = t.is_done();
    let empty = t.title.trim().is_empty();
    let format = TextFormat {
        font_id: font,
        color: if done || empty { muted } else { text },
        italics: empty,
        strikethrough: if done { Stroke::new(1.0, muted) } else { Stroke::NONE },
        ..Default::default()
    };
    let s = if empty { "Untitled".to_owned() } else { t.title.clone() };
    let mut job = LayoutJob::single_section(s, format);
    job.wrap = TextWrapping {
        max_width: width.max(1.0),
        max_rows: max_rows.max(1),
        break_anywhere: max_rows <= 1,
        overflow_character: Some('…'),
    };
    painter.layout_job(job)
}

/// Single-line text elided to `width`.
pub(crate) fn single_line(painter: &Painter, s: String, font: FontId, color: Color32, width: f32) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(s, font, color);
    job.wrap = TextWrapping::truncate_at_width(width.max(1.0));
    painter.layout_job(job)
}

/// Round completion checkbox: a ring in `ring` colour, filled with a check
/// mark when done; a faint preview of the check when hovered.
pub(crate) fn paint_check(painter: &Painter, c: Pos2, r: f32, done: bool, hot: bool, ring: Color32, pal: &Palette) {
    let mark = |color: Color32, width: f32| {
        let a = pos2(c.x - r * 0.42, c.y + r * 0.02);
        let b = pos2(c.x - r * 0.1, c.y + r * 0.36);
        let d = pos2(c.x + r * 0.46, c.y - r * 0.34);
        painter.line_segment([a, b], Stroke::new(width, color));
        painter.line_segment([b, d], Stroke::new(width, color));
    };
    if done {
        painter.circle_filled(c, r, pal.ok);
        mark(Color32::WHITE, 1.6);
    } else {
        if hot {
            painter.circle_filled(c, r, ring.gamma_multiply(0.18));
            mark(ring, 1.4);
        }
        painter.circle_stroke(c, r - 0.5, Stroke::new(1.5, ring));
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Recurrence, RecurUnit};

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    // 2026-11-16 is a Monday; 2026-11-20 a Friday; 2026-11-22 a Sunday.

    #[test]
    fn end_of_week_monday_start() {
        assert_eq!(end_of_week(d(2026, 11, 16), true), d(2026, 11, 22));
        assert_eq!(end_of_week(d(2026, 11, 20), true), d(2026, 11, 22));
        assert_eq!(end_of_week(d(2026, 11, 22), true), d(2026, 11, 22));
        // Across a month / year boundary.
        assert_eq!(end_of_week(d(2026, 12, 29), true), d(2027, 1, 3));
    }

    #[test]
    fn end_of_week_sunday_start() {
        assert_eq!(end_of_week(d(2026, 11, 22), false), d(2026, 11, 28)); // Sunday -> Saturday
        assert_eq!(end_of_week(d(2026, 11, 20), false), d(2026, 11, 21)); // Friday -> Saturday
        assert_eq!(end_of_week(d(2026, 11, 21), false), d(2026, 11, 21)); // Saturday -> itself
        assert_eq!(end_of_week(d(2026, 11, 16), false), d(2026, 11, 21));
    }

    #[test]
    fn due_buckets() {
        let today = d(2026, 11, 17); // Tuesday
        let b = |x| DueBucket::of(x, today, true);
        assert_eq!(b(None), DueBucket::NoDate);
        assert_eq!(b(Some(d(2026, 11, 1))), DueBucket::Overdue);
        assert_eq!(b(Some(d(2026, 11, 16))), DueBucket::Overdue);
        assert_eq!(b(Some(today)), DueBucket::Today);
        assert_eq!(b(Some(d(2026, 11, 18))), DueBucket::Tomorrow);
        assert_eq!(b(Some(d(2026, 11, 19))), DueBucket::ThisWeek);
        assert_eq!(b(Some(d(2026, 11, 22))), DueBucket::ThisWeek);
        assert_eq!(b(Some(d(2026, 11, 23))), DueBucket::Later);
        assert_eq!(b(Some(d(2027, 6, 1))), DueBucket::Later);
        // Sunday-start week ends on Saturday.
        assert_eq!(DueBucket::of(Some(d(2026, 11, 22)), today, false), DueBucket::Later);
        assert_eq!(DueBucket::of(Some(d(2026, 11, 21)), today, false), DueBucket::ThisWeek);
    }

    #[test]
    fn due_buckets_end_of_week_edge() {
        // Saturday with a Monday start: tomorrow is the last day of the week,
        // so "This week" is empty and Sunday is "Tomorrow".
        let sat = d(2026, 11, 21);
        assert_eq!(DueBucket::of(Some(d(2026, 11, 22)), sat, true), DueBucket::Tomorrow);
        assert_eq!(DueBucket::of(Some(d(2026, 11, 23)), sat, true), DueBucket::Later);
        // Sunday (last day): Monday is tomorrow, then Later.
        let sun = d(2026, 11, 22);
        assert_eq!(DueBucket::of(Some(d(2026, 11, 23)), sun, true), DueBucket::Tomorrow);
        assert_eq!(DueBucket::of(Some(d(2026, 11, 24)), sun, true), DueBucket::Later);
    }

    #[test]
    fn drop_dates_land_in_their_column() {
        for wsm in [true, false] {
            for offset in 0..14 {
                let today = d(2026, 11, 16) + chrono::Duration::days(offset);
                for b in DueBucket::ALL {
                    match b.drop_due(today, wsm) {
                        Some(due) => assert_eq!(DueBucket::of(due, today, wsm), b, "{b:?} {today} wsm={wsm}"),
                        None => assert!(
                            b == DueBucket::Overdue
                                || (b == DueBucket::ThisWeek && end_of_week(today, wsm) < today + chrono::Duration::days(2)),
                            "{b:?} {today}"
                        ),
                    }
                }
            }
        }
    }

    #[test]
    fn drop_due_values() {
        let tue = d(2026, 11, 17);
        assert_eq!(DueBucket::Overdue.drop_due(tue, true), None);
        assert_eq!(DueBucket::Today.drop_due(tue, true), Some(Some(tue)));
        assert_eq!(DueBucket::Tomorrow.drop_due(tue, true), Some(Some(d(2026, 11, 18))));
        assert_eq!(DueBucket::ThisWeek.drop_due(tue, true), Some(Some(d(2026, 11, 22))));
        assert_eq!(DueBucket::ThisWeek.drop_due(tue, false), Some(Some(d(2026, 11, 21))));
        assert_eq!(DueBucket::Later.drop_due(tue, true), Some(Some(d(2026, 11, 24))));
        assert_eq!(DueBucket::NoDate.drop_due(tue, true), Some(None));
        // Saturday, Monday start: nothing left "this week" after tomorrow.
        assert_eq!(DueBucket::ThisWeek.drop_due(d(2026, 11, 21), true), None);
        // Friday: Sunday is still two days away.
        assert_eq!(DueBucket::ThisWeek.drop_due(d(2026, 11, 20), true), Some(Some(d(2026, 11, 22))));
        // Extreme dates never panic.
        assert_eq!(DueBucket::Tomorrow.drop_due(NaiveDate::MAX, true), None);
        assert_eq!(DueBucket::Later.drop_due(NaiveDate::MAX, true), None);
        let _ = DueBucket::of(Some(NaiveDate::MIN), NaiveDate::MAX, true);
        let _ = end_of_week(NaiveDate::MAX, true);
    }

    #[test]
    fn column_widths() {
        // Few columns grow to fill (up to the max).
        assert_eq!(column_width(4.0 * 265.0 + 3.0 * COL_GAP, 4), 265.0);
        assert_eq!(column_width(3000.0, 2), MAX_COL_W);
        // Many columns keep the minimum and scroll.
        assert_eq!(column_width(800.0, 6), MIN_COL_W);
        assert_eq!(column_width(0.0, 0), MIN_COL_W);
        assert_eq!(column_width(f32::NAN, 3), MIN_COL_W);
    }

    fn cp(id: TaskId, list: TaskId, top: f32) -> CardPos {
        CardPos { id, list, done: false, top, bottom: top + 40.0 }
    }

    #[test]
    fn slots() {
        let cards = [cp(1, 10, 0.0), cp(2, 10, 50.0), cp(3, 10, 100.0)];
        assert_eq!(slot_for(&cards, -5.0), 0);
        assert_eq!(slot_for(&cards, 19.0), 0);
        assert_eq!(slot_for(&cards, 21.0), 1);
        assert_eq!(slot_for(&cards, 75.0), 2);
        assert_eq!(slot_for(&cards, 500.0), 3);
        assert_eq!(slot_for(&[], 10.0), 0);
        assert_eq!(slot_y(&cards, 0), Some(-CARD_GAP * 0.5));
        assert_eq!(slot_y(&cards, 1), Some(45.0));
        assert_eq!(slot_y(&cards, 3), Some(140.0 + CARD_GAP * 0.5));
        assert_eq!(slot_y(&[], 0), None);
    }

    #[test]
    fn plan_same_list() {
        let cards = [cp(1, 10, 0.0), cp(2, 10, 50.0), cp(3, 10, 100.0)];
        // Dragging 3 to the top.
        assert_eq!(plan_place(&cards, 3, 10, false, 0), Some(Place::Before(1)));
        // Next to itself: no move.
        assert_eq!(plan_place(&cards, 2, 10, false, 1), None);
        assert_eq!(plan_place(&cards, 2, 10, false, 2), None);
        // Dragging 1 to the end.
        assert_eq!(plan_place(&cards, 1, 10, false, 3), Some(Place::After(3)));
        // From another column into the middle.
        assert_eq!(plan_place(&cards, 9, 10, false, 2), Some(Place::Before(3)));
        // Empty column: nothing to order against.
        assert_eq!(plan_place(&[], 9, 10, false, 0), None);
    }

    #[test]
    fn plan_mixed_lists() {
        // Column with lists 10 and 20 (manual sort groups by list).
        let cards = [cp(1, 10, 0.0), cp(2, 10, 50.0), cp(3, 20, 100.0), cp(4, 20, 150.0)];
        // A list-10 task dropped between 2 and 3 goes after 2.
        assert_eq!(plan_place(&cards, 9, 10, false, 2), Some(Place::After(2)));
        // A list-20 task dropped there goes before 3.
        assert_eq!(plan_place(&cards, 9, 20, false, 2), Some(Place::Before(3)));
        // A list-30 task can't be ordered against either.
        assert_eq!(plan_place(&cards, 9, 30, false, 2), None);
        // Done tasks only order among done tasks.
        assert_eq!(plan_place(&cards, 9, 10, true, 1), None);
        let mut done = cards;
        done[1].done = true;
        assert_eq!(plan_place(&done, 9, 10, true, 1), Some(Place::Before(2)));
        assert!(is_adjacent(&cards, 3, 3));
        assert!(is_adjacent(&cards, 3, 2));
        assert!(!is_adjacent(&cards, 3, 0));
    }

    fn ordered(s: &TaskStore, list: TaskId) -> Vec<TaskId> {
        let mut v: Vec<&Task> = s.tasks.iter().filter(|t| t.list == list).collect();
        v.sort_by_key(|t| (t.order, t.id));
        v.iter().map(|t| t.id).collect()
    }

    #[test]
    fn apply_place_before_after() {
        let mut s = TaskStore::with_defaults();
        let l = s.inbox_id();
        let a = s.add_task(l, "a");
        let b = s.add_task(l, "b");
        let c = s.add_task(l, "c");
        let x = s.add_task(l, "x");
        apply_place(&mut s, x, Place::Before(b));
        assert_eq!(ordered(&s, l), vec![a, x, b, c]);
        apply_place(&mut s, a, Place::After(c));
        assert_eq!(ordered(&s, l), vec![x, b, c, a]);
        apply_place(&mut s, b, Place::After(a));
        assert_eq!(ordered(&s, l), vec![x, c, a, b]);
        // Self references and unknown ids are no-ops.
        apply_place(&mut s, b, Place::Before(b));
        apply_place(&mut s, b, Place::After(b));
        apply_place(&mut s, b, Place::Before(9999));
        apply_place(&mut s, b, Place::After(9999));
        apply_place(&mut s, 9999, Place::Before(a));
        assert_eq!(ordered(&s, l), vec![x, c, a, b]);
    }

    #[test]
    fn apply_place_ignores_other_lists() {
        let mut s = TaskStore::with_defaults();
        let l1 = s.inbox_id();
        let l2 = s.add_list("Work", None);
        let a = s.add_task(l1, "a");
        let b = s.add_task(l1, "b");
        let w = s.add_task(l2, "w");
        apply_place(&mut s, b, Place::Before(w));
        assert_eq!(ordered(&s, l1), vec![a, b]);
        apply_place(&mut s, a, Place::After(w));
        assert_eq!(ordered(&s, l1), vec![a, b]);
    }

    #[test]
    fn move_to_list_appends() {
        let mut s = TaskStore::with_defaults();
        let l1 = s.inbox_id();
        let l2 = s.add_list("Work", None);
        let a = s.add_task(l1, "a");
        let w1 = s.add_task(l2, "w1");
        let w2 = s.add_task(l2, "w2");
        s.move_to_list(a, l2);
        assert_eq!(s.task(a).unwrap().list, l2);
        assert_eq!(ordered(&s, l2), vec![w1, w2, a]);
        // Unknown list: nothing happens.
        s.move_to_list(a, 9999);
        assert_eq!(s.task(a).unwrap().list, l2);
    }

    #[test]
    fn due_shift_moves_reminder_and_start() {
        let mut t = Task::new(1, 1, "x");
        let old = d(2026, 11, 20);
        t.due = Some(old);
        t.due_time = Some(chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap());
        t.reminder = Some(old.and_hms_opt(8, 30, 0).unwrap());
        t.reminder_fired = true;
        t.start = Some(d(2026, 11, 18));
        set_due_shifting(&mut t, Some(d(2026, 11, 23)));
        assert_eq!(t.due, Some(d(2026, 11, 23)));
        assert_eq!(t.reminder, Some(d(2026, 11, 23).and_hms_opt(8, 30, 0).unwrap()));
        assert!(!t.reminder_fired);
        assert_eq!(t.start, Some(d(2026, 11, 21)));
        assert!(t.due_time.is_some());
        // Clearing the date drops the time but keeps the reminder.
        set_due_shifting(&mut t, None);
        assert_eq!(t.due, None);
        assert_eq!(t.due_time, None);
        assert!(t.reminder.is_some());
        // Setting a date on an undated task doesn't touch the reminder.
        let rem = t.reminder;
        set_due_shifting(&mut t, Some(d(2027, 1, 1)));
        assert_eq!(t.reminder, rem);
        // Same date: untouched (no spurious change).
        let before = t.clone();
        set_due_shifting(&mut t, Some(d(2027, 1, 1)));
        assert_eq!(t, before);
    }

    #[test]
    fn due_shift_never_overflows() {
        let mut t = Task::new(1, 1, "x");
        t.due = Some(NaiveDate::MIN);
        t.reminder = Some(NaiveDate::MIN.and_hms_opt(0, 0, 0).unwrap());
        set_due_shifting(&mut t, Some(NaiveDate::MAX));
        assert_eq!(t.due, Some(NaiveDate::MAX));
    }

    #[test]
    fn done_sorting() {
        let mut a = Task::new(1, 1, "a");
        let mut b = Task::new(2, 1, "b");
        let c = Task::new(3, 1, "c");
        a.completed = Some(d(2026, 11, 1).and_hms_opt(10, 0, 0).unwrap());
        b.completed = Some(d(2026, 11, 2).and_hms_opt(10, 0, 0).unwrap());
        let mut v = vec![&c, &a, &b];
        sort_done(&mut v);
        assert_eq!(v.iter().map(|t| t.id).collect::<Vec<_>>(), vec![2, 1, 3]);
    }

    #[test]
    fn board_list_order_matches_sidebar() {
        let mut s = TaskStore::with_defaults();
        let inbox = s.inbox_id();
        let f = s.add_folder("School");
        let math = s.add_list("Math", Some(f));
        let work = s.add_list("Work", None);
        let ids = |v: Vec<&List>| v.iter().map(|l| l.id).collect::<Vec<_>>();
        assert_eq!(ids(board_lists(&s, &Selection::Smart(Smart::All))), vec![inbox, work, math]);
        assert_eq!(ids(board_lists(&s, &Selection::Folder(f))), vec![math]);
        assert_eq!(ids(board_lists(&s, &Selection::List(work))), vec![work]);
        assert!(board_lists(&s, &Selection::List(9999)).is_empty());
        // A list pointing at a missing folder is still shown.
        s.lists.iter_mut().find(|l| l.id == math).unwrap().folder = Some(4242);
        assert_eq!(ids(board_lists(&s, &Selection::Tag("x".into()))), vec![inbox, work, math]);
    }

    #[test]
    fn edge_speed() {
        assert_eq!(edge_scroll_speed(50.0, 0.0, 100.0, 10.0, 12.0), 0.0);
        assert!(edge_scroll_speed(2.0, 0.0, 100.0, 10.0, 12.0) < 0.0);
        assert!(edge_scroll_speed(98.0, 0.0, 100.0, 10.0, 12.0) > 0.0);
        assert_eq!(edge_scroll_speed(-50.0, 0.0, 100.0, 10.0, 12.0), -12.0);
        assert_eq!(edge_scroll_speed(500.0, 0.0, 100.0, 10.0, 12.0), 12.0);
        assert_eq!(edge_scroll_speed(f32::NAN, 0.0, 100.0, 10.0, 12.0), 0.0);
        assert_eq!(edge_scroll_speed(5.0, 10.0, 10.0, 10.0, 12.0), 0.0);
        // Tiny areas shrink the zone so the middle never scrolls.
        assert_eq!(edge_scroll_speed(15.0, 0.0, 30.0, 36.0, 12.0), 0.0);
    }

    #[test]
    fn recurring_drop_to_done_rolls_forward() {
        // Exercise the same store calls drop_task makes for Status columns.
        let mut s = TaskStore::with_defaults();
        let l = s.inbox_id();
        let id = s.add_task(l, "r");
        {
            let t = s.task_mut(id).unwrap();
            t.due = Some(crate::model::today() + chrono::Duration::days(3));
            t.recurrence = Some(Recurrence::simple(1, RecurUnit::Day));
        }
        assert!(s.set_status(id, Status::Done));
        assert_eq!(s.task(id).unwrap().status, Status::Todo);
    }
}

/// Headless egui driver for view tests: a real `AppState` (on a temporary
/// data folder), real layout, hit testing and input handling; no window.
#[cfg(test)]
pub(crate) mod harness {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use eframe::egui::{self, epaint::Shape, vec2, Event, Id, Key, Modifiers, PointerButton, Pos2, Rect};

    use crate::state::AppState;
    use crate::storage::Storage;

    pub type ViewFn = fn(&mut egui::Ui, &mut AppState);

    pub struct Harness {
        pub ctx: egui::Context,
        pub st: AppState,
        view: ViewFn,
        dir: PathBuf,
        time: f64,
        /// Every piece of text painted in the last frame, with its screen rect.
        pub texts: Vec<(String, Rect)>,
    }

    fn collect(shape: &Shape, out: &mut Vec<(String, Rect)>) {
        match shape {
            Shape::Vec(v) => v.iter().for_each(|s| collect(s, out)),
            Shape::Text(t) => out.push((t.galley.text().to_owned(), t.galley.rect.translate(t.pos.to_vec2()))),
            _ => {}
        }
    }

    impl Harness {
        pub fn new(tag: &str, view: ViewFn) -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("tempo-test-{tag}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let st = AppState::new(Storage::new(dir.clone()));
            let ctx = egui::Context::default();
            ctx.set_fonts(crate::theme::builtin_fonts());
            crate::theme::apply(&ctx, &st.settings);
            Self { ctx, st, view, dir, time: 0.0, texts: Vec::new() }
        }

        /// Run one frame with these input events.
        pub fn frame(&mut self, events: Vec<Event>) {
            self.time += 1.0 / 60.0;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 900.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let view = self.view;
            let st = &mut self.st;
            let out = self.ctx.run_ui(input, |ui| {
                st.today = crate::model::today();
                st.now = crate::model::now();
                view(ui, st);
            });
            self.texts.clear();
            for s in &out.shapes {
                collect(&s.shape, &mut self.texts);
            }
            if let Some((clash, _)) = self.texts.iter().find(|(t, _)| t.contains(" use of ")) {
                panic!("egui id clash: {clash}");
            }
        }

        pub fn frames(&mut self, n: usize) {
            for _ in 0..n {
                self.frame(Vec::new());
            }
        }

        /// Visible (clipped) screen rect of a widget.
        ///
        /// Between passes egui answers from the pass *before* the last one, so
        /// interactions end with [`Self::settle`] (two identical idle frames).
        pub fn rect(&self, id: Id) -> Rect {
            match self.ctx.read_response(id) {
                Some(r) => r.interact_rect,
                None => panic!("widget {id:?} not found"),
            }
        }

        /// Two idle frames, so widget rects reflect the current state.
        pub fn settle(&mut self) {
            self.frames(2);
        }

        pub fn has_widget(&self, id: Id) -> bool {
            self.ctx.read_response(id).is_some()
        }

        fn button(pos: Pos2, button: PointerButton, pressed: bool) -> Event {
            Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE }
        }

        pub fn click(&mut self, at: Pos2, button: PointerButton) {
            self.frame(vec![Event::PointerMoved(at)]);
            self.frame(vec![Self::button(at, button, true)]);
            self.frame(vec![Self::button(at, button, false)]);
            self.settle();
        }

        /// Press at `from`, move to `to` over several frames, release there.
        pub fn drag(&mut self, from: Pos2, to: Pos2) {
            self.frame(vec![Event::PointerMoved(from)]);
            self.frame(vec![Self::button(from, PointerButton::Primary, true)]);
            for i in 1..=8 {
                self.frame(vec![Event::PointerMoved(from.lerp(to, i as f32 / 8.0))]);
            }
            self.frame(vec![Event::PointerMoved(to)]);
            self.frame(vec![Self::button(to, PointerButton::Primary, false)]);
            self.settle();
        }

        /// Move the pointer to `pos`, then press (`Some(true)`) or release
        /// (`Some(false)`) the primary button there.
        pub fn pointer(&mut self, pos: Pos2, button: Option<bool>) {
            self.frame(vec![Event::PointerMoved(pos)]);
            if let Some(pressed) = button {
                self.frame(vec![Self::button(pos, PointerButton::Primary, pressed)]);
            }
        }

        pub fn type_text(&mut self, s: &str) {
            self.frame(vec![Event::Text(s.to_owned())]);
        }

        pub fn key(&mut self, key: Key) {
            let ev = |pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
            self.frame(vec![ev(true)]);
            self.frame(vec![ev(false)]);
        }

        pub fn shows(&self, text: &str) -> bool {
            self.texts.iter().any(|(t, _)| t == text)
        }

        /// Centre of the (last painted) text exactly equal to `text`.
        pub fn text_pos(&self, text: &str) -> Option<Pos2> {
            self.texts.iter().rev().find(|(t, _)| t == text).map(|(_, r)| r.center())
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

#[cfg(test)]
mod ui_tests {
    use super::harness::Harness;
    use super::*;
    use crate::model::Recurrence;
    use eframe::egui::{Key, PointerButton};

    fn card_id(t: TaskId) -> Id {
        Id::new(("kanban_card", t))
    }

    fn zone_id(k: ColKey) -> Id {
        Id::new(("kanban_zone", k))
    }

    fn set_group(h: &mut Harness, g: GroupBy) {
        g.id().clone_into(&mut h.st.settings.board_group);
        h.frames(2);
    }

    /// A board on one list with three open tasks.
    fn setup() -> (Harness, TaskId, [TaskId; 3]) {
        let mut h = Harness::new("kanban", show);
        let l = h.st.store.inbox_id();
        h.st.selection = Selection::List(l);
        let ids = [h.st.store.add_task(l, "alpha"), h.st.store.add_task(l, "beta"), h.st.store.add_task(l, "gamma")];
        h.frames(2);
        (h, l, ids)
    }

    #[test]
    fn renders_columns_and_cards() {
        let (h, _, [a, b, c]) = setup();
        for s in Status::ALL {
            assert!(h.shows(s.label()), "missing column {s:?}");
            assert!(h.has_widget(zone_id(ColKey::Status(s))));
        }
        for id in [a, b, c] {
            assert!(h.has_widget(card_id(id)));
        }
        assert!(h.shows("alpha") && h.shows("gamma"));
        // Empty columns show the drop hint.
        assert!(h.shows("Drop tasks here"));
    }

    #[test]
    fn rendering_never_marks_the_store_dirty() {
        let (mut h, _, _) = setup();
        h.st.store.dirty = false;
        h.frames(3);
        set_group(&mut h, GroupBy::Due);
        set_group(&mut h, GroupBy::Priority);
        set_group(&mut h, GroupBy::List);
        assert!(!h.st.store.dirty);
    }

    #[test]
    fn the_grouping_is_kept_in_settings_and_cards_follow_details_shown() {
        let (mut h, _, [a, _, _]) = setup();
        h.st.settings_dirty = false;
        let at = h.text_pos("Priority").expect("the Group by choice");
        h.click(at, PointerButton::Primary);
        h.frames(2);
        assert_eq!(h.st.settings.board_group, "priority");
        assert!(h.st.settings_dirty, "saved, so the board opens this way next time");
        assert!(h.shows("High") || h.shows("None"), "priority columns");

        let task = h.st.store.task_mut(a).unwrap();
        task.estimate_min = Some(45);
        task.pomodoros = 2;
        h.frames(2);
        assert!(h.shows("45m") || h.shows("45 min"), "estimate on the card");
        h.st.settings.task_details.estimate = false;
        h.frames(2);
        assert!(!h.shows("45m") && !h.shows("45 min"));
        assert!(h.shows("2"), "focus sessions");
        h.st.settings.focus_timer = false;
        h.frames(2);
        assert!(!h.shows("2"), "no focus sessions while the timer is off");
    }

    #[test]
    fn drag_between_status_columns() {
        let (mut h, _, [a, _, _]) = setup();
        let from = h.rect(card_id(a)).center();
        let to = h.rect(zone_id(ColKey::Status(Status::Doing))).center();
        h.drag(from, to);
        assert_eq!(h.st.store.task(a).unwrap().status, Status::Doing);
        // Dropping on Done completes it.
        let from = h.rect(card_id(a)).center();
        let to = h.rect(zone_id(ColKey::Status(Status::Done))).center();
        h.drag(from, to);
        let t = h.st.store.task(a).unwrap();
        assert_eq!(t.status, Status::Done);
        assert!(t.completed.is_some());
    }

    #[test]
    fn drag_recurring_to_done_rolls_forward_with_toast() {
        let (mut h, _, [a, _, _]) = setup();
        let due = h.st.today + chrono::Duration::days(1);
        {
            let t = h.st.store.task_mut(a).unwrap();
            t.due = Some(due);
            t.recurrence = Some(Recurrence::simple(1, crate::model::RecurUnit::Week));
        }
        h.frames(2);
        let from = h.rect(card_id(a)).center();
        let to = h.rect(zone_id(ColKey::Status(Status::Done))).center();
        h.drag(from, to);
        let t = h.st.store.task(a).unwrap();
        assert_eq!(t.status, Status::Todo);
        assert_eq!(t.due, Some(due + chrono::Duration::weeks(1)));
        assert!(h.st.toasts.iter().any(|t| t.text == ROLLED_MSG));
    }

    #[test]
    fn drag_within_column_reorders() {
        let (mut h, l, [a, b, c]) = setup();
        // Drop gamma just above alpha (top half of alpha's card).
        let ra = h.rect(card_id(a));
        let from = h.rect(card_id(c)).center();
        h.drag(from, pos2(ra.center().x, ra.top() + 3.0));
        let order = |h: &Harness| {
            let mut v: Vec<&Task> = h.st.store.tasks.iter().filter(|t| t.list == l).collect();
            v.sort_by_key(|t| t.order);
            v.iter().map(|t| t.id).collect::<Vec<_>>()
        };
        assert_eq!(order(&h), vec![c, a, b]);
        // And alpha to the very end of the column.
        let rb = h.rect(card_id(b));
        let from = h.rect(card_id(a)).center();
        h.drag(from, pos2(rb.center().x, rb.bottom() + 3.0));
        assert_eq!(order(&h), vec![c, b, a]);
    }

    #[test]
    fn drop_in_place_changes_nothing() {
        let (mut h, _, [a, _, _]) = setup();
        h.st.store.dirty = false;
        let r = h.rect(card_id(a));
        let from = r.center();
        // Move past the drag threshold so a real drag starts, then come back.
        h.pointer(from, Some(true));
        for i in 1..=4 {
            h.pointer(from + vec2(0.0, 10.0 * i as f32), None);
        }
        assert!(egui::DragAndDrop::has_payload_of_type::<DragTask>(&h.ctx), "the card is being dragged");
        for i in (0..4).rev() {
            h.pointer(from + vec2(0.0, 10.0 * i as f32), None);
        }
        h.pointer(from, Some(false));
        h.settle();
        assert!(!h.st.store.dirty);
    }

    #[test]
    fn reordering_within_later_keeps_the_full_schedule() {
        let (mut h, _, [a, b, _]) = setup();
        let due = h.st.today + chrono::Duration::weeks(5);
        let reminder = due.pred_opt().unwrap().and_hms_opt(8, 0, 0);
        for id in [a, b] {
            let task = h.st.store.task_mut(id).unwrap();
            task.due = Some(due);
            task.start = due.pred_opt();
            task.reminder = reminder;
            task.reminder_fired = true;
        }
        set_group(&mut h, GroupBy::Due);
        let target = h.rect(card_id(a));
        h.drag(h.rect(card_id(b)).center(), pos2(target.center().x, target.top() + 3.0));
        let task = h.st.store.task(b).unwrap();
        assert!(task.order < h.st.store.task(a).unwrap().order);
        assert_eq!((task.due, task.start, task.reminder), (Some(due), due.pred_opt(), reminder));
        assert!(task.reminder_fired);
    }

    #[test]
    fn due_grouping_drops() {
        let (mut h, _, [a, b, _]) = setup();
        set_group(&mut h, GroupBy::Due);
        assert!(h.shows("Overdue") && h.shows("No date"));
        let today = h.st.today;
        let from = h.rect(card_id(a)).center();
        let to = h.rect(zone_id(ColKey::Due(DueBucket::Tomorrow))).center();
        h.drag(from, to);
        assert_eq!(h.st.store.task(a).unwrap().due, today.succ_opt());
        let from = h.rect(card_id(b)).center();
        let to = h.rect(zone_id(ColKey::Due(DueBucket::Later))).center();
        h.drag(from, to);
        assert_eq!(h.st.store.task(b).unwrap().due, today.checked_add_days(Days::new(7)));
        // The Overdue column refuses drops (and says why).
        let from = h.rect(card_id(a)).center();
        let to = h.rect(zone_id(ColKey::Due(DueBucket::Overdue))).center();
        h.drag(from, to);
        assert_eq!(h.st.store.task(a).unwrap().due, today.succ_opt());
        assert!(!h.st.toasts.is_empty());
        // Back to "No date".
        let from = h.rect(card_id(a)).center();
        let to = h.rect(zone_id(ColKey::Due(DueBucket::NoDate))).center();
        h.drag(from, to);
        assert_eq!(h.st.store.task(a).unwrap().due, None);
    }

    #[test]
    fn priority_and_list_grouping_drops() {
        let (mut h, l, [a, _, _]) = setup();
        set_group(&mut h, GroupBy::Priority);
        let from = h.rect(card_id(a)).center();
        let to = h.rect(zone_id(ColKey::Priority(Priority::High))).center();
        h.drag(from, to);
        assert_eq!(h.st.store.task(a).unwrap().priority, Priority::High);

        let work = h.st.store.add_list("Work", None);
        h.st.selection = Selection::Smart(Smart::All);
        set_group(&mut h, GroupBy::List);
        assert!(h.shows("Work"));
        let from = h.rect(card_id(a)).center();
        let to = h.rect(zone_id(ColKey::List(work))).center();
        h.drag(from, to);
        assert_eq!(h.st.store.task(a).unwrap().list, work);
        assert_ne!(work, l);
    }

    #[test]
    fn done_tasks_hidden_outside_status_grouping() {
        let (mut h, _, [a, _, _]) = setup();
        h.st.store.set_status(a, Status::Done);
        h.st.settings.show_completed = false;
        h.frames(2);
        assert!(h.has_widget(card_id(a)));
        set_group(&mut h, GroupBy::Priority);
        assert!(!h.shows("alpha"));
        h.st.settings.show_completed = true;
        h.frames(2);
        assert!(h.shows("alpha"));
    }

    #[test]
    fn one_list_with_folders_has_a_column_for_each() {
        let (mut h, l, [a, _, _]) = setup();
        set_group(&mut h, GroupBy::List);
        assert!(h.has_widget(zone_id(ColKey::List(l))));
        let tests = h.st.store.add_task_folder(l, "Tests").unwrap();
        let to = TaskPlace { list: l, folder: Some(tests) };
        h.st.store.move_task(a, to);
        h.frames(2);
        assert!(h.has_widget(zone_id(ColKey::Folder(TaskPlace::list(l)))) && h.has_widget(zone_id(ColKey::Folder(to))));
        assert!(h.shows("Tests"));
        assert!(h.has_widget(card_id(a)));
    }

    #[test]
    fn a_card_added_with_a_folder_shown_stays_in_it() {
        let (mut h, _, _) = setup();
        let l = h.st.store.add_list("AP Calc", None);
        let to = TaskPlace { list: l, folder: h.st.store.add_task_folder(l, "Tests") };
        for (sel, place) in [(Selection::TaskFolder { list: l, folder: to.folder.unwrap() }, to), (Selection::List(l), TaskPlace::list(l))] {
            h.st.selection = sel;
            let id = create_in_column(&mut h.st, ColKey::List(l), "Unit 3", None).unwrap();
            assert_eq!(h.st.store.task(id).unwrap().place(), place);
        }
    }

    #[test]
    fn click_selects_and_checkbox_completes() {
        let (mut h, _, [a, b, _]) = setup();
        let r = h.rect(card_id(a));
        h.click(pos2(r.right() - 20.0, r.center().y), PointerButton::Primary);
        assert_eq!(h.st.selected_task, Some(a));
        // The round checkbox sits at the card's left.
        let r = h.rect(card_id(b));
        let check = r.min + vec2(CARD_PAD_X + STRIPE_SPACE + CHECK_R, CARD_PAD_Y + 8.0);
        h.click(check, PointerButton::Primary);
        assert!(h.st.store.task(b).unwrap().is_done());
        assert_eq!(h.st.selected_task, Some(a));
    }

    #[test]
    fn context_menu_opens() {
        let (mut h, _, [a, _, _]) = setup();
        let r = h.rect(card_id(a));
        h.click(r.center(), PointerButton::Secondary);
        assert!(egui::Popup::is_any_open(&h.ctx));
        assert!(h.shows("Complete"));
        h.key(Key::Escape);
        h.frames(2);
    }

    #[test]
    fn inline_add_keeps_field_open() {
        let (mut h, _, _) = setup();
        h.ctx.data_mut(|d| {
            let bs = d.get_temp_mut_or_default::<BoardUi>(mem_id());
            bs.adding = Some(ColKey::Status(Status::Waiting));
            bs.focus_add = true;
        });
        h.frames(2);
        h.type_text("Call the dentist");
        h.key(Key::Enter);
        h.frames(1);
        let t = h.st.store.tasks.iter().find(|t| t.title == "Call the dentist").expect("created");
        assert_eq!(t.status, Status::Waiting);
        // Still open and focused for the next one.
        h.type_text("Second");
        h.key(Key::Enter);
        h.frames(1);
        assert!(h.st.store.tasks.iter().any(|t| t.title == "Second" && t.status == Status::Waiting));
        // Esc closes it.
        h.key(Key::Escape);
        h.frames(1);
        let open = h.ctx.data_mut(|d| d.get_temp_mut_or_default::<BoardUi>(mem_id()).adding);
        assert_eq!(open, None);
    }

    #[test]
    fn long_columns_are_virtualized() {
        let mut h = Harness::new("kanban-virt", show);
        let l = h.st.store.inbox_id();
        h.st.selection = Selection::List(l);
        let ids: Vec<TaskId> = (0..400).map(|i| h.st.store.add_task(l, &format!("task number {i}"))).collect();
        h.frames(3);
        // The first cards are real widgets, far-away ones are only reserved space.
        assert!(h.has_widget(card_id(ids[0])));
        assert!(!h.has_widget(card_id(ids[399])));
        assert!(h.shows("task number 0"));
        assert!(!h.shows("task number 399"));
        let n = h.ctx.data_mut(|d| d.get_temp_mut_or_default::<BoardUi>(mem_id()).heights.len());
        assert_eq!(n, 400);
        // Deleted tasks are pruned from the height cache.
        h.st.store.tasks.truncate(10);
        h.frames(2);
        let n = h.ctx.data_mut(|d| d.get_temp_mut_or_default::<BoardUi>(mem_id()).heights.len());
        assert_eq!(n, 10);
    }

    #[test]
    fn done_column_is_capped() {
        let mut h = Harness::new("kanban-done", show);
        let l = h.st.store.inbox_id();
        h.st.selection = Selection::List(l);
        for i in 0..(DONE_CAP + 5) {
            let id = h.st.store.add_task(l, &format!("d{i}"));
            h.st.store.set_status(id, Status::Done);
        }
        h.frames(2);
        let on_board = |h: &Harness| h.ctx.data_mut(|d| d.get_temp_mut_or_default::<BoardUi>(mem_id()).heights.len());
        assert_eq!(on_board(&h), DONE_CAP);
        h.ctx.data_mut(|d| d.get_temp_mut_or_default::<BoardUi>(mem_id()).show_all_done = true);
        h.frames(2);
        assert_eq!(on_board(&h), DONE_CAP + 5);
        // The header count always shows the full number.
        assert!(h.shows(&(DONE_CAP + 5).to_string()));
    }
}

