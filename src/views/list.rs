//! List view: the default task view.
//!
//! * **Grouped** by what makes sense for the sidebar selection: Overdue /
//!   Today / Completed today for *Today*, one group per day for *Next 7 days*,
//!   one group per list (sidebar order) for multi-list selections, per
//!   completion day for *Completed*, and just a "Completed" divider inside a
//!   single list. A list with folders shows its loose tasks, then one group
//!   per folder, empty ones too. Group headers can be clicked to collapse them.
//! * **Virtualized**: tasks and headers share one row height, so only the
//!   rows inside the viewport are laid out and painted. Thousands of tasks
//!   cost almost nothing per frame and no per-task strings are built for
//!   rows that are off screen.
//! * **Custom-painted rows**: round priority-coloured checkbox, ellipsized
//!   title (struck through when done), a compact metadata line and a star.
//! * **Interaction**: click selects, double-click (or Enter) renames inline,
//!   right-click opens the shared task menu. Rows are drag sources for
//!   [`DragTask`] (drop onto sidebar lists); inside the view a drop reorders
//!   (manual sort), moves to another list (grouped by list) or reschedules
//!   (grouped by day). Keyboard (customizable, see `shortcuts`): ↑/↓,
//!   Home/End, Alt+↑/↓ to move the selected task, Enter to rename, ⌘D /
//!   Ctrl+D to duplicate.

use std::time::Duration;

use chrono::{Datelike, NaiveDate, NaiveDateTime};
use eframe::egui::text::{LayoutJob, TextFormat, TextWrapping};
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CursorIcon, FontId, Key, LayerId, Order,
    PointerButton, Pos2, Rect, RichText, Sense, Stroke, StrokeKind,
};

use crate::icons::{self, Icon};
use crate::model::{Id, SortBy, Task, TaskDetails, TaskPlace, TaskStore};
use crate::shortcuts::Action as Shortcut;
use crate::state::{AppState, Selection, Smart};
use crate::textbox::TextBox;
use crate::theme::{self, Palette};
use crate::views::{tags, DragTask};
use crate::widgets;

/// Both density settings leave room for the metadata line. Group headers and tasks
/// always share the same pitch so virtualization and scroll-to-selection stay aligned.
const COMFORTABLE_ROW_HEIGHT: f32 = 52.0;
const COMPACT_ROW_HEIGHT: f32 = 36.0;
/// Horizontal layout of a task row (offsets from the row's left edge).
const HANDLE_X: f32 = 9.0;
const CHECK_X: f32 = 27.0;
const CHECK_R: f32 = 8.5;
const TEXT_X: f32 = 45.0;
/// Width reserved at the right edge for the star toggle.
const STAR_W: f32 = 32.0;
const TITLE_SIZE: f32 = 14.5;
const META_SIZE: f32 = 12.0;
/// A task completed from the list stays visible (struck through) this long
/// before it disappears, so the click has visible feedback.
const RECENT_DONE_SECS: f64 = 1.2;
/// Upper bound on remembered collapsed groups (bounded memory).
const MAX_COLLAPSED: usize = 32;
/// Distance from the top/bottom edge that auto-scrolls while dragging.
const AUTOSCROLL_EDGE: f32 = 28.0;

// ---------------------------------------------------------------------------
// Rows & grouping (pure logic, unit tested)
// ---------------------------------------------------------------------------

/// How the current selection is grouped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Grouping {
    /// Single list, or one folder of it: no headers except a "Completed" divider.
    Plain,
    /// Single list with folders: its loose tasks, then one group per folder.
    ByFolder(Id),
    /// Smart "Today": Overdue / Today / Completed today.
    Today,
    /// Smart "Next 7 days": one group per due day (Overdue first).
    ByDay,
    /// Multi-list selections: one group per list, in sidebar order.
    ByList,
    /// Smart "Completed": one group per completion day, newest first.
    ByCompletion,
}

fn grouping_for(sel: &Selection, store: &TaskStore) -> Grouping {
    match sel {
        Selection::List(id) if store.list(*id).is_some_and(|l| !l.folders.is_empty()) => Grouping::ByFolder(*id),
        // The home page is drawn by `views::home`.
        Selection::Home | Selection::Smart(Smart::Today) => Grouping::Today,
        Selection::Smart(Smart::Upcoming) => Grouping::ByDay,
        Selection::Smart(Smart::Completed) => Grouping::ByCompletion,
        Selection::List(_) | Selection::TaskFolder { .. } => Grouping::Plain,
        Selection::Smart(Smart::All | Smart::Important | Smart::Someday) | Selection::Folder(_) | Selection::Tag(_) => {
            Grouping::ByList
        }
    }
}

/// Identifies a group of rows. `Plain` groups never get a header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum GroupKey {
    Plain,
    Overdue,
    Day(NaiveDate),
    List(Id),
    /// A folder inside a list: the list and the folder.
    Folder(Id, Id),
    Completed,
    CompletedOn(Option<NaiveDate>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Header { key: GroupKey, count: u32, collapsed: bool },
    /// `idx` is a hint into `store.tasks` (verified against `id` before use).
    Task { id: Id, idx: u32, key: GroupKey },
}

impl Row {
    fn task_id(&self) -> Option<Id> {
        match self {
            Row::Task { id, .. } => Some(*id),
            Row::Header { .. } => None,
        }
    }
}

/// Id → index lookup into `store.tasks` in O(log n). The task vector is
/// normally already sorted by id (ids only grow), in which case nothing is
/// allocated at all; otherwise a compact sorted index is built once.
struct TaskLookup<'a> {
    tasks: &'a [Task],
    index: Option<Vec<(Id, u32)>>,
}

impl<'a> TaskLookup<'a> {
    fn new(tasks: &'a [Task]) -> Self {
        let index = if tasks.is_sorted_by_key(|t| t.id) {
            None
        } else {
            let mut v: Vec<(Id, u32)> = tasks.iter().enumerate().map(|(i, t)| (t.id, i as u32)).collect();
            v.sort_unstable_by_key(|e| e.0);
            Some(v)
        };
        Self { tasks, index }
    }

    fn index_of(&self, id: Id) -> Option<usize> {
        match &self.index {
            None => self.tasks.binary_search_by_key(&id, |t| t.id).ok(),
            Some(v) => v.binary_search_by_key(&id, |e| e.0).ok().map(|i| v[i].1 as usize),
        }
    }
}

/// Fetch a task using the row's index hint, falling back to a scan if the
/// store changed during this frame.
fn task_at(store: &TaskStore, id: Id, idx: u32) -> Option<&Task> {
    match store.tasks.get(idx as usize) {
        Some(t) if t.id == id => Some(t),
        _ => store.task(id),
    }
}

/// `(list id, position in the sidebar)`, sorted by list id for binary search.
fn list_ranks(store: &TaskStore) -> Vec<(Id, u32)> {
    let mut v: Vec<(Id, u32)> = Vec::with_capacity(store.lists.len());
    for l in store.lists_in(None) {
        v.push((l.id, v.len() as u32));
    }
    for f in store.folders_sorted() {
        for l in store.lists_in(Some(f.id)) {
            v.push((l.id, v.len() as u32));
        }
    }
    v.sort_unstable_by_key(|e| e.0);
    v
}

/// Which group a task belongs to; `None` hides it from this view.
fn group_key(grouping: Grouping, t: &Task, today: NaiveDate) -> Option<GroupKey> {
    use GroupKey::*;
    Some(match grouping {
        Grouping::Plain => {
            if t.is_done() {
                Completed
            } else {
                Plain
            }
        }
        Grouping::ByFolder(list) => match t.folder {
            _ if t.is_done() => Completed,
            Some(f) => Folder(list, f),
            None => Plain,
        },
        Grouping::Today => {
            if t.is_done() {
                // Only what was finished today belongs to "Today".
                if t.completed.is_some_and(|c| c.date() == today) {
                    Completed
                } else {
                    return None;
                }
            } else if t.due.is_some_and(|d| d < today) {
                Overdue
            } else {
                Day(today)
            }
        }
        Grouping::ByDay => {
            if t.is_done() {
                Completed
            } else {
                match t.due {
                    Some(d) if d < today => Overdue,
                    Some(d) => Day(d),
                    None => Plain,
                }
            }
        }
        Grouping::ByList => {
            if t.is_done() {
                Completed
            } else {
                List(t.list)
            }
        }
        Grouping::ByCompletion => CompletedOn(t.completed.map(|c| c.date())),
    })
}

/// Sort key of a group; `ranks` has the positions of the lists, or of the
/// folders. The third component breaks ties between lists that
/// (unexpectedly) have no sidebar position so they never interleave.
fn group_rank(key: GroupKey, ranks: &[(Id, u32)]) -> (u8, i64, u64) {
    match key {
        GroupKey::Overdue => (0, 0, 0),
        GroupKey::Plain => (1, 0, 0),
        GroupKey::Day(d) => (1, d.num_days_from_ce() as i64, 0),
        GroupKey::List(l) | GroupKey::Folder(_, l) => {
            // Loose tasks (`Plain`) come before the first folder.
            let first = i64::from(matches!(key, GroupKey::Folder(..)));
            let r = ranks.binary_search_by_key(&l, |e| e.0).map(|i| ranks[i].1 as i64 + first).unwrap_or(i64::MAX);
            (1, r, l)
        }
        GroupKey::CompletedOn(Some(d)) => (1, -(d.num_days_from_ce() as i64), 0),
        GroupKey::Completed => (2, 0, 0),
        GroupKey::CompletedOn(None) => (2, 1, 0),
    }
}

/// Flatten the (already filtered and sorted) ids into header + task rows.
/// Groups are ordered by [`group_rank`]; inside a group the relative order of
/// `ids` (the user's chosen sort) is kept. Collapsed groups keep their header
/// (with the full count) but contribute no task rows. A list's folders have a
/// header even when they are empty.
fn build_rows(store: &TaskStore, grouping: Grouping, today: NaiveDate, ids: &[Id], collapsed: &[GroupKey]) -> Vec<Row> {
    let lookup = TaskLookup::new(&store.tasks);
    // (group rank, group, task id and index hint; none only makes the header)
    type Item = ((u8, i64, u64), GroupKey, Option<(Id, u32)>);
    let mut items: Vec<Item> = Vec::with_capacity(ids.len());
    let ranks = match grouping {
        Grouping::ByList => list_ranks(store),
        Grouping::ByFolder(list) => {
            let folders = store.list(list).map_or(&[][..], |l| &l.folders);
            let mut ranks: Vec<(Id, u32)> = folders.iter().zip(0..).map(|(f, i)| (f.id, i)).collect();
            ranks.sort_unstable_by_key(|e| e.0);
            items.extend(folders.iter().map(|f| GroupKey::Folder(list, f.id)).map(|key| (group_rank(key, &ranks), key, None)));
            ranks
        }
        _ => Vec::new(),
    };
    for &id in ids {
        let Some(i) = lookup.index_of(id) else { continue };
        let Some(t) = store.tasks.get(i) else { continue };
        let Some(key) = group_key(grouping, t, today) else { continue };
        items.push((group_rank(key, &ranks), key, Some((id, i as u32))));
    }
    // Stable: keeps the query's order inside each group.
    items.sort_by_key(|e| e.0);

    // A single open Today group already has a heading in the toolbar.
    // Keep the disclosure when collapsed, or when there are other groups.
    let day = GroupKey::Day(today);
    let single_day = grouping == Grouping::Today && !collapsed.contains(&day)
        && items.first().is_some_and(|i| i.1 == day) && items.last().is_some_and(|i| i.1 == day);
    let mut rows: Vec<Row> = Vec::with_capacity(items.len() + 8);
    // (key, index of its header row, collapsed)
    let mut current: Option<(GroupKey, Option<usize>, bool)> = None;
    for (_, key, task) in items {
        let (header, is_collapsed) = match current {
            Some((k, h, c)) if k == key => (h, c),
            _ => {
                let c = key != GroupKey::Plain && collapsed.contains(&key);
                let h = (key != GroupKey::Plain && !single_day).then(|| {
                    rows.push(Row::Header { key, count: 0, collapsed: c });
                    rows.len() - 1
                });
                current = Some((key, h, c));
                (h, c)
            }
        };
        let Some((id, idx)) = task else { continue };
        if let Some(Row::Header { count, .. }) = header.and_then(|h| rows.get_mut(h)) {
            *count += 1;
        }
        if !is_collapsed {
            rows.push(Row::Task { id, idx, key });
        }
    }
    rows
}

/// Header text: `(label, optional muted detail)`.
fn group_label(key: GroupKey, grouping: Grouping, today: NaiveDate, store: &TaskStore) -> (String, Option<String>) {
    match key {
        GroupKey::Overdue => ("Overdue".into(), None),
        GroupKey::Plain => ("Tasks".into(), None),
        GroupKey::Day(_) if grouping == Grouping::Today => ("Today".into(), None),
        GroupKey::Day(d) => day_label(d, today),
        GroupKey::List(l) => match store.list(l) {
            Some(list) => (list.name.clone(), list.folder.and_then(|f| store.folder(f)).map(|f| f.name.clone())),
            None => ("List".into(), None),
        },
        GroupKey::Folder(l, f) => (store.task_folder(l, f).map_or_else(|| "Folder".into(), |f| f.name.clone()), None),
        GroupKey::Completed if grouping == Grouping::Today => ("Completed today".into(), None),
        GroupKey::Completed => ("Completed".into(), None),
        GroupKey::CompletedOn(Some(d)) => (completed_day_label(d, today), None),
        GroupKey::CompletedOn(None) => ("Earlier".into(), None),
    }
}

/// "Today", "Tomorrow", "Wednesday" (this week) with the date as detail,
/// otherwise just the date.
fn day_label(d: NaiveDate, today: NaiveDate) -> (String, Option<String>) {
    let detail = || Some(d.format("%a, %b %-d").to_string());
    match (d - today).num_days() {
        0 => ("Today".into(), detail()),
        1 => ("Tomorrow".into(), detail()),
        2..=6 => (d.format("%A").to_string(), Some(d.format("%b %-d").to_string())),
        _ => (full_date(d, today), None),
    }
}

/// "Today", "Yesterday", "Monday" (last week), else the date.
fn completed_day_label(d: NaiveDate, today: NaiveDate) -> String {
    match (today - d).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=6 => d.format("%A").to_string(),
        _ => full_date(d, today),
    }
}

/// "Fri, Nov 27", with the year when it differs from today's.
fn full_date(d: NaiveDate, today: NaiveDate) -> String {
    if d.year() == today.year() {
        d.format("%a, %b %-d").to_string()
    } else {
        d.format("%a, %b %-d, %Y").to_string()
    }
}

/// Next/previous task row relative to `current` (headers are skipped).
/// With no (visible) current task, moving down picks the first task and
/// moving up the last one.
fn step_selection(rows: &[Row], current: Option<Id>, delta: isize) -> Option<Id> {
    let count = rows.iter().filter(|r| r.task_id().is_some()).count();
    if count == 0 {
        return None;
    }
    let pos = current.and_then(|c| rows.iter().filter_map(Row::task_id).position(|id| id == c));
    let target = match pos {
        None if delta >= 0 => 0,
        None => count - 1,
        Some(p) => (p as isize + delta).clamp(0, count as isize - 1) as usize,
    };
    rows.iter().filter_map(Row::task_id).nth(target)
}

/// The neighbouring task row of `id` within the same group (for Alt+↑/↓).
fn neighbor_in_group(rows: &[Row], id: Id, delta: isize) -> Option<Id> {
    let pos = rows.iter().position(|r| r.task_id() == Some(id))?;
    let Row::Task { key, .. } = rows[pos] else { return None };
    let next = pos as isize + delta;
    if next < 0 {
        return None;
    }
    match rows.get(next as usize) {
        Some(Row::Task { id: n, key: k, .. }) if *k == key => Some(*n),
        _ => None,
    }
}

/// The `before` argument for [`TaskStore::reorder`] that puts `src` directly
/// before `target` (or directly after it when `after`), using the same
/// `(order, id)` sequence `reorder` uses.
fn reorder_anchor(store: &TaskStore, src: Id, target: Id, after: bool) -> Option<Id> {
    if !after {
        return Some(target);
    }
    let list = store.task(target)?.list;
    let mut seq: Vec<(i64, Id)> =
        store.tasks.iter().filter(|t| t.list == list && t.id != src).map(|t| (t.order, t.id)).collect();
    seq.sort_unstable();
    let pos = seq.iter().position(|&(_, i)| i == target)?;
    seq.get(pos + 1).map(|&(_, i)| i)
}

/// What dropping a dragged task onto a row or header would do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DropAction {
    /// Put `src` before/after `target` (moving it to `to` if needed).
    Place { to: TaskPlace, target: Id, after: bool },
    /// Move to another list or folder (appended at its end).
    Move(TaskPlace),
    /// Change the due date.
    Reschedule(NaiveDate),
}

/// Decide the effect of dropping `src` onto task row `target` (in group
/// `key`), `after` = pointer in the lower half of the row.
fn drop_on_task(
    grouping: Grouping,
    manual: bool,
    src: &Task,
    target: &Task,
    key: GroupKey,
    after: bool,
) -> Option<DropAction> {
    if src.id == target.id || src.is_done() != target.is_done() {
        return None;
    }
    // Beside a task of its own list it keeps its folder, unless the rows are
    // in folders and it goes among those of another one.
    let kept = if src.list == target.list { src.place() } else { TaskPlace::list(target.list) };
    match grouping {
        Grouping::Plain => manual.then_some(DropAction::Place { to: kept, target: target.id, after }),
        Grouping::ByFolder(_) => {
            let to = if key == GroupKey::Completed { kept } else { target.place() };
            if manual {
                Some(DropAction::Place { to, target: target.id, after })
            } else {
                (to != src.place()).then_some(DropAction::Move(to))
            }
        }
        Grouping::ByList => match key {
            GroupKey::List(_) if manual => Some(DropAction::Place { to: kept, target: target.id, after }),
            GroupKey::List(l) if src.list != l => Some(DropAction::Move(TaskPlace::list(l))),
            _ => None,
        },
        Grouping::Today | Grouping::ByDay => match key {
            GroupKey::Day(d) if src.due != Some(d) => Some(DropAction::Reschedule(d)),
            _ => None,
        },
        Grouping::ByCompletion => None,
    }
}

/// Decide the effect of dropping `src` onto a group header.
fn drop_on_header(grouping: Grouping, src: &Task, key: GroupKey) -> Option<DropAction> {
    if src.is_done() {
        return None;
    }
    match (grouping, key) {
        (Grouping::Today | Grouping::ByDay, GroupKey::Day(d)) if src.due != Some(d) => Some(DropAction::Reschedule(d)),
        (Grouping::ByList, GroupKey::List(l)) if src.list != l => Some(DropAction::Move(TaskPlace::list(l))),
        (Grouping::ByFolder(_), GroupKey::Folder(list, f)) => {
            let to = TaskPlace { list, folder: Some(f) };
            (src.place() != to).then_some(DropAction::Move(to))
        }
        _ => None,
    }
}

/// Set a new due date (see [`super::calendar::change_due`]).
fn reschedule(store: &mut TaskStore, id: Id, d: NaiveDate) {
    if store.task(id).is_none_or(|t| t.due == Some(d)) {
        return;
    }
    if let Some(t) = store.task_mut(id) {
        super::calendar::change_due(t, d);
    }
}

/// Clean a user-typed title: control characters (newlines, tabs) become
/// spaces and surrounding whitespace is trimmed.
pub fn clean_title(s: &str) -> String {
    let cleaned: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    cleaned.trim().to_string()
}

/// "45m", "1h", "1h 30m". Empty for 0.
pub fn format_minutes(m: u32) -> String {
    match (m / 60, m % 60) {
        (0, 0) => String::new(),
        (0, mm) => format!("{mm}m"),
        (h, 0) => format!("{h}h"),
        (h, mm) => format!("{h}h {mm}m"),
    }
}

/// Title and shortcut hint when the selection has no tasks.
fn empty_message(sel: &Selection, new_task_keys: &str) -> (String, String) {
    let add = if new_task_keys.is_empty() {
        "Type in the bar above to add a task".to_owned()
    } else {
        format!("Press {new_task_keys} to add a task")
    };
    match sel {
        Selection::Home | Selection::Smart(Smart::Today) => ("Nothing due today".into(), add),
        Selection::Smart(Smart::Upcoming) => ("Nothing due in the next 7 days".into(), add),
        Selection::Smart(Smart::All) => ("No open tasks".into(), add),
        Selection::Smart(Smart::Important) => {
            ("No important tasks".into(), "Star a task or give it high priority to see it here".into())
        }
        Selection::Smart(Smart::Someday) => ("No tasks without a due date".into(), add),
        Selection::Smart(Smart::Completed) => ("Nothing completed yet".into(), String::new()),
        Selection::List(_) => ("This list is empty".into(), add),
        Selection::TaskFolder { .. } => ("No tasks in this folder yet".into(), add),
        Selection::Folder(_) => ("No tasks in this folder yet".into(), add),
        Selection::Tag(t) => (format!("No open tasks tagged #{t}"), "Right-click a task to tag it, or type #name when adding one".into()),
    }
}

// ---------------------------------------------------------------------------
// Shared painting helpers (also used by the detail panel)
// ---------------------------------------------------------------------------

/// Fade in the preview, then the check if this task stays under the pointer
/// after completion. Only the hovered control needs animation state.
fn check_progress(ctx: &egui::Context, id: egui::Id, done: bool) -> f32 {
    #[derive(Clone, Copy)]
    struct Hover {
        id: egui::Id,
        done: bool,
        pass: u64,
        since: f64,
    }
    let duration = ctx.global_style().animation_time;
    if duration <= 0.0 {
        return 1.0;
    }
    let pass = ctx.cumulative_pass_nr();
    let (now, dt) = ctx.input(|i| (i.time, i.predicted_dt));
    let since = ctx.data_mut(|data| {
        let initial = Hover { id, done, pass, since: if done { f64::NEG_INFINITY } else { now } };
        let hover = data.get_temp_mut_or(egui::Id::new("task_check_hover"), initial);
        if hover.id != id || pass > hover.pass + 1 {
            // A different task can take the same spot after completion.
            *hover = initial;
        } else if hover.done != done {
            hover.done = done;
            hover.since = now;
        }
        hover.pass = pass;
        hover.since
    });
    let t = ((now - since) as f32 + dt) / duration;
    if t < 1.0 {
        ctx.request_repaint();
        egui::emath::easing::cubic_out(t)
    } else {
        1.0
    }
}

/// Paint the round task checkbox. Pass the ID of the hovered control for
/// a preview, leaving the ring and the hit area stationary.
pub fn paint_check_circle(painter: &egui::Painter, center: Pos2, radius: f32, ring: Color32, done: bool, hover: Option<egui::Id>) {
    let check = |color: Color32, width: f32| {
        let r = radius;
        let pts = vec![
            center + vec2(-0.45 * r, 0.02 * r),
            center + vec2(-0.12 * r, 0.36 * r),
            center + vec2(0.48 * r, -0.34 * r),
        ];
        painter.line(pts, Stroke::new(width, color));
    };
    let strength = hover.map_or(1.0, |id| check_progress(painter.ctx(), id, done));
    if done {
        painter.circle_filled(center, radius, ring);
        check(contrast_on(ring).gamma_multiply(0.35 + 0.65 * strength), 1.8);
    } else {
        if hover.is_some() {
            painter.circle_filled(center, radius, ring.gamma_multiply(0.18 * strength));
            check(ring.gamma_multiply(0.7 * strength), 1.5);
        }
        painter.circle_stroke(center, radius - 0.75, Stroke::new(1.5, ring));
    }
}

/// A clickable round checkbox of the given diameter (used by the detail panel).
pub fn round_checkbox(ui: &mut egui::Ui, done: bool, ring: Color32, diameter: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(diameter, diameter), Sense::click());
    if ui.is_rect_visible(rect) {
        paint_check_circle(ui.painter(), rect.center(), diameter * 0.42, ring, done, resp.hovered().then_some(resp.id));
    }
    resp
}

/// Toggle completion with feedback: recurring tasks toast their next date.
/// Returns `true` when the task is now done (not rolled forward).
pub fn toggle_done_with_toast(st: &mut AppState, id: Id) -> bool {
    if st.store.toggle_done(id) {
        toast_next_occurrence(st, id);
        false
    } else {
        st.store.task(id).is_some_and(|t| t.is_done())
    }
}

/// Toast shown after a recurring task rolled forward: "↻ Next: <date>".
pub fn toast_next_occurrence(st: &mut AppState, id: Id) {
    match st.store.task(id).and_then(|t| t.due) {
        Some(d) => st.toast_ok(format!("\u{21bb} Next: {}", widgets::friendly_date(d, st.today))),
        None => st.toast_ok("\u{21bb} Next occurrence scheduled"),
    }
}

/// Black or white, whichever reads better on `bg`.
fn contrast_on(bg: Color32) -> Color32 {
    let l = 0.299 * bg.r() as f32 + 0.587 * bg.g() as f32 + 0.114 * bg.b() as f32;
    if l > 165.0 { Color32::from_gray(20) } else { Color32::WHITE }
}

fn esc_pressed(ctx: &egui::Context) -> bool {
    // `key_down` too: the app-level Esc handler may already have consumed the
    // press event this frame.
    ctx.input(|i| i.key_pressed(Key::Escape) || i.key_down(Key::Escape))
}

// ---------------------------------------------------------------------------
// View state (egui temp memory: one small entry, never persisted)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct ListState {
    rename: Option<Rename>,
    /// Task whose inline rename was active at the end of the previous frame.
    renamed_last_frame: Option<Id>,
    last_selected: Option<Id>,
    scroll_to_selected: bool,
    /// The scroll request already waited a frame for the selected row.
    scroll_waited: bool,
    collapsed: Vec<GroupKey>,
    recent_done: Option<RecentDone>,
}

impl ListState {
    /// The Completed group follows `settings.completed_open`.
    fn sync_completed(&mut self, open: bool) {
        self.collapsed.retain(|k| *k != GroupKey::Completed);
        if !open {
            self.collapsed.push(GroupKey::Completed);
        }
    }
}

#[derive(Clone, Debug)]
struct Rename {
    id: Id,
    text: String,
    focus_pending: bool,
    /// Frames the rename field has been waiting to scroll into view.
    waited: u8,
}

#[derive(Clone, Copy, Debug)]
struct RecentDone {
    id: Id,
    index: usize,
    until: f64,
}

/// Per-frame constants handed to the row painters.
struct View {
    row_height: f32,
    grouping: Grouping,
    manual: bool,
    reorderable: bool,
    show_list_pill: bool,
    pal: Palette,
    /// Task currently being dragged (anywhere), if any.
    dragging: Option<Id>,
    time: f64,
}

/// Results collected while drawing rows, applied/painted afterwards.
#[derive(Default)]
struct FrameOut {
    rename_drawn: bool,
    indicator: Option<Indicator>,
    drop_hint: Option<String>,
}

enum Indicator {
    Line { y: f32, x0: f32, x1: f32 },
    Outline(Rect),
}

const STATE_ID: &str = "tempo.list.state";
const RENAME_ID: &str = "tempo.list.rename";

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

pub fn show(ui: &mut egui::Ui, st: &mut AppState) {
    let ctx = ui.ctx().clone();
    let state_id = crate::split::id(STATE_ID);
    let mut ls: ListState = ctx.data(|d| d.get_temp(state_id)).unwrap_or_default();
    let time = ctx.input(|i| i.time);

    // Esc while renaming: egui drops keyboard focus at the start of the
    // frame, so the app-level Esc handler sees "not typing" and closes the
    // detail panel. Esc should only cancel the rename: restore the selection.
    if let Some(rid) = ls.renamed_last_frame {
        if st.selected_task.is_none() && esc_pressed(&ctx) && st.store.task(rid).is_some() {
            st.selected_task = Some(rid);
        }
    }

    let grouping = grouping_for(&st.selection, &st.store);
    let manual = st.sort() == SortBy::Manual;
    ls.sync_completed(st.settings.completed_open);
    let ids = st.query(false);
    let mut rows = build_rows(&st.store, grouping, st.today, &ids, &ls.collapsed);
    drop(ids);
    if st.filter.is_active() {
        // Only folders with something that matches.
        rows.retain(|r| !matches!(r, Row::Header { count: 0, .. }));
    }

    // Keep a just-completed task visible (struck through) for a moment.
    if let Some(rd) = ls.recent_done {
        let visible_anyway = rows.iter().any(|r| r.task_id() == Some(rd.id));
        let still_done = st.store.task(rd.id).is_some_and(|t| t.is_done());
        if time < rd.until && still_done && !visible_anyway {
            let idx = st.store.tasks.iter().position(|t| t.id == rd.id).unwrap_or(0) as u32;
            let key = match rows.get(rd.index.min(rows.len()).saturating_sub(1)) {
                Some(Row::Task { key, .. } | Row::Header { key, .. }) => *key,
                None => GroupKey::Plain,
            };
            rows.insert(rd.index.min(rows.len()), Row::Task { id: rd.id, idx, key });
            ctx.request_repaint_after(Duration::from_secs_f64((rd.until - time).max(0.01)));
        } else {
            ls.recent_done = None;
        }
    }

    if st.selected_task != ls.last_selected && st.selected_task.is_some() {
        ls.scroll_to_selected = true;
    }

    handle_keys(&ctx, st, &mut ls, &rows, grouping, manual);

    let pal = theme::palette(ui, &st.settings);
    let view = View {
        row_height: if st.compact_task_rows() { COMPACT_ROW_HEIGHT } else { COMFORTABLE_ROW_HEIGHT },
        grouping,
        manual,
        reorderable: matches!(grouping, Grouping::Plain | Grouping::ByFolder(_)) && manual,
        show_list_pill: matches!(grouping, Grouping::Today | Grouping::ByDay | Grouping::ByCompletion),
        pal,
        dragging: egui::DragAndDrop::payload::<DragTask>(&ctx).map(|p| p.0),
        time,
    };

    // Completed tasks turned off in Settings: a "Show N completed" link under
    // the list is the way back. Otherwise the Completed group is there.
    let link = if st.shows_completed() {
        None
    } else {
        let n = hidden_completed_count(st);
        (n > 0).then(|| format!("Show {n} completed"))
    };

    let mut out = FrameOut::default();
    if rows.is_empty() {
        empty_state(ui, st, link.as_deref());
    } else {
        let link_h = if link.is_some() { 30.0 } else { 0.0 };
        let max_h = (ui.available_height() - link_h).max(view.row_height);
        ui.scope(|ui| {
            // Rows are packed edge to edge; `show_rows` derives the row pitch
            // from this spacing.
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical()
                .id_salt(scroll_salt(&st.selection))
                .auto_shrink([false, true])
                .max_height(max_h)
                .show_rows(ui, view.row_height, rows.len(), |ui, range| {
                    draw_rows(ui, st, &mut ls, &rows, range, &view, &mut out);
                });
        });
        if let Some(text) = link.as_deref() {
            ui.add_space(4.0);
            completed_link(ui, st, text);
        }
    }

    finish_rename_if_hidden(&ctx, st, &mut ls, out.rename_drawn);

    if let Some(src) = view.dragging.filter(|_| !st.split.away()) {
        paint_drag_ghost(&ctx, st, src, out.drop_hint.as_deref(), &pal);
    }

    ls.renamed_last_frame = ls.rename.as_ref().map(|r| r.id);
    ls.last_selected = st.selected_task;
    ctx.data_mut(|d| d.insert_temp(state_id, ls));
}

/// Number of completed tasks the current selection hides.
fn hidden_completed_count(st: &AppState) -> usize {
    let matches = st.filter.matcher();
    let today_only = st.selection == Selection::Smart(Smart::Today);
    st.store
        .tasks
        .iter()
        .filter(|t| t.is_done())
        .filter(|t| !today_only || t.completed.is_some_and(|c| c.date() == st.today))
        .filter(|t| st.in_selection(t) && matches(t))
        .count()
}

/// Each selection keeps its own scroll position.
fn scroll_salt(sel: &Selection) -> egui::Id {
    let base = crate::split::id("tempo.list.scroll");
    match sel {
        Selection::Home => base.with("home"),
        Selection::Smart(s) => base.with(("smart", *s)),
        Selection::List(id) => base.with(("list", *id)),
        Selection::Folder(id) => base.with(("folder", *id)),
        Selection::TaskFolder { list, folder } => base.with(("task folder", *list, *folder)),
        Selection::Tag(t) => base.with(("tag", t.as_str())),
    }
}

fn completed_link(ui: &mut egui::Ui, st: &mut AppState, text: &str) {
    let muted = ui.visuals().weak_text_color();
    let tip = if st.list_own().show_completed.is_some() {
        "Keep completed tasks in this list. List settings hides them again."
    } else {
        "Keep completed tasks in your lists. Settings > Tasks hides them again."
    };
    ui.horizontal(|ui| {
        ui.add_space(TEXT_X - 8.0);
        let r = ui
            .add(egui::Button::new(RichText::new(text).small().color(muted)).frame(false))
            .on_hover_text(tip);
        if r.clicked() {
            show_completed(st);
        }
    });
}

/// Turn completed tasks back on, with their group open.
fn show_completed(st: &mut AppState) {
    st.set_show_completed(true);
    st.settings.completed_open = true;
    st.settings_dirty = true;
}

fn empty_state(ui: &mut egui::Ui, st: &mut AppState, link: Option<&str>) {
    let filtered = st.filter.is_active();
    let (title, hint) = if filtered {
        ("No matching tasks".into(), String::new())
    } else if link.is_some() {
        ("No open tasks".into(), String::new())
    } else {
        empty_message(&st.selection, &st.keymap.hint(Shortcut::NewTask))
    };
    let muted = ui.visuals().weak_text_color();
    ui.vertical_centered(|ui| {
        let height = ui.available_height();
        if height > 230.0 {
            ui.add_space(((height - 158.0) * 0.38).max(0.0));
            widgets::empty_art(ui, if filtered { Icon::Find } else { Icon::Checklist });
            ui.add_space(8.0);
        }
        ui.label(RichText::new(title).size(17.0));
        if !hint.is_empty() {
            ui.add_space(2.0);
            ui.label(RichText::new(hint).color(muted));
        }
        if filtered {
            ui.add_space(8.0);
            if ui.button("Clear filter").clicked() {
                st.filter.clear();
            }
        }
        if let Some(text) = link {
            ui.add_space(8.0);
            if ui.add(egui::Button::new(RichText::new(text).small().color(muted)).frame(false)).clicked() {
                show_completed(st);
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Keyboard
// ---------------------------------------------------------------------------

fn handle_keys(ctx: &egui::Context, st: &mut AppState, ls: &mut ListState, rows: &[Row], grouping: Grouping, manual: bool) {
    if ls.rename.is_some() || ctx.memory(|m| m.focused().is_some()) {
        return;
    }
    // The keyboard shortcuts window may stay open while trying the keys.
    if st.dialog_open() || egui::Popup::is_any_open(ctx) {
        return;
    }
    let selected = st.selected_task.filter(|s| rows.iter().any(|r| r.task_id() == Some(*s)));
    let can_move = selected.is_some() && manual && matches!(grouping, Grouping::Plain | Grouping::ByFolder(_) | Grouping::ByList);
    let wants = |a: Shortcut| match a {
        Shortcut::SelectPrevious | Shortcut::SelectNext | Shortcut::SelectFirst | Shortcut::SelectLast => true,
        Shortcut::RenameTask | Shortcut::DuplicateTask => selected.is_some(),
        // Moving keeps the manual order (not shown when grouped by date).
        Shortcut::MoveTaskUp | Shortcut::MoveTaskDown => can_move,
        _ => false,
    };
    let Some(action) = ctx.input_mut(|i| st.keymap.take(i, st.key_scopes, wants)) else { return };

    let target = match action {
        Shortcut::SelectPrevious => step_selection(rows, selected, -1),
        Shortcut::SelectNext => step_selection(rows, selected, 1),
        Shortcut::SelectFirst => step_selection(rows, None, 1),
        Shortcut::SelectLast => step_selection(rows, None, -1),
        _ => None,
    };
    if let Some(t) = target {
        st.select_task(t);
        ls.scroll_to_selected = true;
        return;
    }
    let Some(s) = selected else { return };
    match action {
        Shortcut::MoveTaskUp | Shortcut::MoveTaskDown => {
            let up = action == Shortcut::MoveTaskUp;
            if let Some(n) = neighbor_in_group(rows, s, if up { -1 } else { 1 }) {
                let before = if up { Some(n) } else { reorder_anchor(&st.store, s, n, true) };
                st.store.reorder(s, before);
                ls.scroll_to_selected = true;
            }
        }
        Shortcut::RenameTask => {
            start_rename(ctx, st, ls, s);
            ls.scroll_to_selected = true;
        }
        Shortcut::DuplicateTask => {
            if let Some(n) = st.store.duplicate_task(s) {
                st.select_task(n);
                ls.scroll_to_selected = true;
                st.toast("Task duplicated");
            }
        }
        _ => {}
    }
}

fn start_rename(ctx: &egui::Context, st: &AppState, ls: &mut ListState, id: Id) {
    let Some(t) = st.store.task(id) else { return };
    // Fresh editor state: no undo history from a previous rename, cursor at end.
    ctx.data_mut(|d| d.remove::<egui::text_edit::TextEditState>(crate::split::id(RENAME_ID)));
    ls.rename = Some(Rename { id, text: t.title.clone(), focus_pending: true, waited: 0 });
}

pub fn is_renaming(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<ListState>(crate::split::id(STATE_ID))).is_some_and(|ls| ls.rename.is_some())
}

/// A view switch or window close can remove the field before it receives a blur event.
pub fn finish_pending_rename(ctx: &egui::Context, st: &mut AppState) {
    let rename = ctx.data_mut(|d| d.get_temp_mut_or_default::<ListState>(crate::split::id(STATE_ID)).rename.take());
    if let Some(rename) = rename {
        commit_rename(st, &rename);
        ctx.memory_mut(|m| m.surrender_focus(crate::split::id(RENAME_ID)));
    }
}

fn commit_rename(st: &mut AppState, r: &Rename) {
    let title = clean_title(&r.text);
    if title.is_empty() || st.store.task(r.id).is_none_or(|t| t.title == title) {
        return;
    }
    if let Some(t) = st.store.task_mut(r.id) {
        t.title = title;
    }
}

/// The rename field is only drawn while its row is on screen. If the row
/// vanished (scrolled away, filtered out, deleted), commit and stop. After
/// giving a freshly started rename a couple of frames to scroll into view.
fn finish_rename_if_hidden(ctx: &egui::Context, st: &mut AppState, ls: &mut ListState, drawn: bool) {
    if drawn {
        return;
    }
    let Some(r) = ls.rename.as_mut() else { return };
    if r.focus_pending && r.waited < 3 && st.store.task(r.id).is_some() {
        r.waited += 1;
        ctx.request_repaint();
        return;
    }
    if let Some(r) = ls.rename.take() {
        commit_rename(st, &r);
    }
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

fn draw_rows(
    ui: &mut egui::Ui,
    st: &mut AppState,
    ls: &mut ListState,
    rows: &[Row],
    range: std::ops::Range<usize>,
    v: &View,
    out: &mut FrameOut,
) {
    let width = ui.available_width();
    let first_top = ui.max_rect().top();
    let left = ui.max_rect().left();

    if ls.scroll_to_selected {
        match st.selected_task.and_then(|s| rows.iter().position(|r| r.task_id() == Some(s))) {
            Some(pos) => {
                let top = first_top + (pos as f32 - range.start as f32) * v.row_height;
                ui.scroll_to_rect(Rect::from_min_size(pos2(left, top), vec2(width, v.row_height)), None);
                ls.scroll_to_selected = false;
                ls.scroll_waited = false;
            }
            // A task selected this frame (e.g. a new copy) gets its row on the
            // next build: keep the request for one more frame.
            None if !ls.scroll_waited && st.selected_task.is_some_and(|s| st.store.task(s).is_some()) => {
                ls.scroll_waited = true;
                ui.ctx().request_repaint();
            }
            None => {
                ls.scroll_to_selected = false;
                ls.scroll_waited = false;
            }
        }
    }

    if v.dragging.is_some() {
        autoscroll_while_dragging(ui);
    }

    for i in range {
        let (_, rect) = ui.allocate_space(vec2(width, v.row_height));
        let Some(row) = rows.get(i) else { continue };
        match *row {
            Row::Header { key, count, collapsed } => draw_header(ui, st, ls, rect, key, count, collapsed, v, out),
            Row::Task { id, idx, key } => draw_task(ui, st, ls, rect, id, idx, key, i, v, out),
        }
    }

    // Drop indicators go on top of every row.
    match out.indicator.take() {
        Some(Indicator::Line { y, x0, x1 }) => {
            let p = ui.painter();
            p.hline(x0..=x1, y, Stroke::new(2.0, v.pal.accent));
            p.circle_stroke(pos2(x0, y), 3.0, Stroke::new(2.0, v.pal.accent));
        }
        Some(Indicator::Outline(r)) => {
            ui.painter().rect_stroke(r, theme::radius(), Stroke::new(1.5, v.pal.accent), StrokeKind::Inside);
        }
        None => {}
    }
}

/// While dragging near the top/bottom edge of the list, scroll towards it.
fn autoscroll_while_dragging(ui: &egui::Ui) {
    let ctx = ui.ctx();
    if !ctx.input(|i| i.pointer.primary_down()) {
        return;
    }
    let Some(p) = ctx.pointer_hover_pos() else { return };
    let clip = ui.clip_rect();
    if !clip.x_range().contains(p.x) {
        return;
    }
    let dy = if p.y < clip.top() + AUTOSCROLL_EDGE && p.y > clip.top() - 2.0 * AUTOSCROLL_EDGE {
        (clip.top() + AUTOSCROLL_EDGE - p.y).min(2.0 * AUTOSCROLL_EDGE)
    } else if p.y > clip.bottom() - AUTOSCROLL_EDGE && p.y < clip.bottom() + 2.0 * AUTOSCROLL_EDGE {
        -(p.y - (clip.bottom() - AUTOSCROLL_EDGE)).min(2.0 * AUTOSCROLL_EDGE)
    } else {
        0.0
    };
    if dy != 0.0 {
        ui.scroll_with_delta_animation(vec2(0.0, dy * 0.35), egui::style::ScrollAnimation::none());
        // Keep scrolling while the pointer rests at the edge (only during a drag).
        ctx.request_repaint_after(Duration::from_millis(16));
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_header(
    ui: &mut egui::Ui,
    st: &mut AppState,
    ls: &mut ListState,
    rect: Rect,
    key: GroupKey,
    count: u32,
    collapsed: bool,
    v: &View,
    out: &mut FrameOut,
) {
    let id = crate::split::id(("tempo.list.header", key));
    let resp = ui.interact(rect, id, Sense::click());
    // The + of a folder, on top of its header.
    let plus_rect = Rect::from_center_size(pos2(rect.right() - STAR_W / 2.0, rect.center().y + 2.0), vec2(STAR_W - 4.0, 26.0));
    let plus = matches!(key, GroupKey::Folder(..)).then(|| ui.interact(plus_rect, id.with("add"), Sense::click()));
    if ui.is_rect_visible(rect) {
        let pal = &v.pal;
        let painter = ui.painter();
        let vis = ui.visuals();
        let cy = rect.center().y + 2.0;
        let hovered = resp.hovered();
        let arrow_color = if hovered { vis.text_color() } else { pal.muted };
        icons::disclosure(painter, pos2(rect.left() + 10.0, cy), !collapsed, arrow_color);
        let mut x = rect.left() + 22.0;
        if let GroupKey::List(l) = key {
            painter.circle_filled(pos2(x + 4.0, cy), 4.0, widgets::list_color(&st.store, l));
            x += 14.0;
        }
        if let Some(plus) = &plus {
            icons::paint_sized(painter, pos2(x + 6.0, cy), Icon::Folder, pal.muted, 13.0);
            x += 19.0;
            if v.dragging.is_none() && ui.rect_contains_pointer(rect) {
                icons::paint(painter, plus_rect.center(), Icon::Plus, if plus.hovered() { vis.text_color() } else { pal.muted });
            }
        }
        let (label, detail) = group_label(key, v.grouping, st.today, &st.store);
        let label_color = if key == GroupKey::Overdue { pal.danger } else { vis.text_color() };
        let max_x = rect.right() - if plus.is_some() { STAR_W } else { 8.0 };
        let mut job = LayoutJob::single_section(label, TextFormat::simple(theme::bold(13.0), label_color));
        job.wrap = TextWrapping::truncate_at_width((max_x - x).max(10.0));
        let g = painter.layout_job(job);
        let gw = g.size().x;
        painter.galley(pos2(x, cy - g.size().y / 2.0), g, label_color);
        x += gw + 8.0;
        let mut tail = count.to_string();
        if let Some(d) = detail {
            tail.push_str("    ");
            tail.push_str(&d);
        }
        if x < max_x {
            let mut job = LayoutJob::single_section(tail, TextFormat::simple(FontId::proportional(12.0), pal.muted));
            job.wrap = TextWrapping::truncate_at_width(max_x - x);
            let g = painter.layout_job(job);
            painter.galley(pos2(x, cy - g.size().y / 2.0), g, pal.muted);
        }
        painter.hline(rect.left()..=rect.right(), rect.bottom() - 0.5, Stroke::new(1.0, pal.border));
    }
    let resp = resp.on_hover_text(if collapsed { "Expand group" } else { "Collapse group" });
    if let GroupKey::Folder(list, folder) = key {
        if plus.is_some_and(|p| p.on_hover_text("Add a task to this folder").clicked()) {
            crate::views::add_to_folder(st, list, folder);
        }
        resp.context_menu(|ui| crate::views::task_folder_menu(ui, st, list, folder));
    }

    // Dropping a task onto a day / list / folder header reschedules / moves it.
    if let Some(src) = v.dragging {
        if resp.contains_pointer() {
            let action = st.store.task(src).and_then(|t| drop_on_header(v.grouping, t, key));
            if let Some(action) = action {
                out.indicator = Some(Indicator::Outline(rect.shrink2(vec2(2.0, 3.0))));
                out.drop_hint = Some(drop_hint(st, action));
                if resp.dnd_release_payload::<DragTask>().is_some() {
                    apply_drop(st, src, action);
                }
            }
        }
    }

    if resp.clicked() {
        if key == GroupKey::Completed {
            // Remembered between runs, unlike the other groups.
            st.settings.completed_open = collapsed;
            st.settings_dirty = true;
        } else if let Some(pos) = ls.collapsed.iter().position(|k| *k == key) {
            ls.collapsed.remove(pos);
        } else {
            if ls.collapsed.len() >= MAX_COLLAPSED {
                ls.collapsed.remove(0);
            }
            ls.collapsed.push(key);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_task(
    ui: &mut egui::Ui,
    st: &mut AppState,
    ls: &mut ListState,
    rect: Rect,
    id: Id,
    idx: u32,
    key: GroupKey,
    row_index: usize,
    v: &View,
    out: &mut FrameOut,
) {
    let ctx = ui.ctx().clone();
    let row_id = crate::split::id(("tempo.list.task", id));
    // The row first, then the small controls on top of it (later widgets win
    // the hit test, and the row still receives drags started on them).
    let resp = ui.interact(rect, row_id, Sense::click_and_drag());
    let check_rect = Rect::from_center_size(pos2(rect.left() + CHECK_X, rect.center().y), vec2(26.0, 30.0));
    let check = ui.interact(check_rect, row_id.with("check"), Sense::click());
    let star_rect = Rect::from_min_max(pos2(rect.right() - STAR_W, rect.top() + 6.0), pos2(rect.right() - 2.0, rect.bottom() - 6.0));
    let star = ui.interact(star_rect, row_id.with("star"), Sense::click());

    let hovered = v.dragging.is_none() && ui.rect_contains_pointer(rect);
    let selected = st.selected_task == Some(id);
    let renaming = ls.rename.as_ref().is_some_and(|r| r.id == id);

    // ---- paint (read-only borrow of the task) -------------------------
    let Some(task) = task_at(&st.store, id, idx) else { return };
    let done = task.is_done();
    let important = task.important;
    // Under a day header ("Today", "Tomorrow") the row shows only the time.
    let group_day = match key {
        GroupKey::Day(d) if task.due == Some(d) => Some(d),
        _ => None,
    };
    // Its folder, unless a header or the page's title says it.
    let show_folder = task.folder.is_some() && !matches!(key, GroupKey::Folder(..)) && !matches!(st.selection, Selection::TaskFolder { .. });
    let show_list = v.show_list_pill || show_folder;
    let has_meta = has_meta(task, st.settings.shown_task_details(), show_list, st.settings.show_task_tags, group_day.is_some());
    let mut title_cy = rect.center().y;
    if ui.is_rect_visible(rect) {
        let pal = &v.pal;
        let vis = ui.visuals();
        let mut painter = ui.painter().clone();
        if v.dragging == Some(id) {
            painter.set_opacity(0.4);
        }
        let bg = rect.shrink2(vec2(2.0, 1.0));
        if selected {
            painter.rect_filled(bg, theme::radius(), theme::selected_fill(vis));
        } else if hovered {
            painter.rect_filled(bg, theme::radius(), pal.card_hover);
        } else {
            painter.hline(
                rect.left() + TEXT_X..=rect.right(),
                rect.bottom() - 0.5,
                theme::divider(pal.border),
            );
        }
        if v.reorderable && hovered {
            for (dx, dy) in [(-2.5, -4.0), (2.5, -4.0), (-2.5, 0.0), (2.5, 0.0), (-2.5, 4.0), (2.5, 4.0)] {
                painter.circle_filled(pos2(rect.left() + HANDLE_X + dx, rect.center().y + dy), 1.2, pal.muted);
            }
        }
        let ring = widgets::priority_color(task.priority, pal);
        paint_check_circle(&painter, check_rect.center(), CHECK_R, ring, done, check.hovered().then_some(check.id));

        // Title (single line, ellipsized).
        let text_x = rect.left() + TEXT_X;
        let max_w = (rect.right() - STAR_W - text_x).max(16.0);
        let (title, title_color) = if task.title.trim().is_empty() {
            ("Untitled".to_string(), pal.muted)
        } else if done {
            (task.title.clone(), pal.muted)
        } else {
            (task.title.clone(), vis.text_color())
        };
        let mut fmt = TextFormat::simple(FontId::proportional(TITLE_SIZE), title_color);
        if done {
            fmt.strikethrough = Stroke::new(1.0, pal.muted);
        }
        let mut job = LayoutJob::single_section(title, fmt);
        job.wrap = TextWrapping::truncate_at_width(max_w);
        job.break_on_newline = false;
        let galley = painter.layout_job(job);
        let title_top = rect.center().y - if has_meta { 18.0 } else { galley.size().y / 2.0 };
        title_cy = title_top + galley.size().y / 2.0;
        if !renaming {
            painter.galley(pos2(text_x, title_top), galley, title_color);
        }
        if has_meta {
            let meta = Meta { x0: text_x, cy: rect.center().y + 10.0, max_x: rect.right() - STAR_W, show_list: v.show_list_pill, show_folder, group_day };
            paint_meta(&painter, st, task, pal, meta);
        }

        if important || hovered {
            let (icon, color) = if important {
                (Icon::StarFilled, pal.warn)
            } else if star.hovered() {
                (Icon::Star, vis.text_color())
            } else {
                (Icon::Star, pal.muted)
            };
            icons::paint(&painter, star_rect.center(), icon, color);
        }
    }

    // ---- interactions ---------------------------------------------------
    let check = check.on_hover_text(if done { "Mark as not done" } else { "Complete" });
    let star = star.on_hover_text(if important { "Unmark important" } else { "Mark important" });
    if v.reorderable && resp.hovered() && ctx.pointer_hover_pos().is_some_and(|p| p.x < rect.left() + HANDLE_X + 8.0) {
        ctx.set_cursor_icon(CursorIcon::Grab);
    }

    if check.clicked() {
        let now_done = toggle_done_with_toast(st, id);
        // It leaves the open tasks for a group that is hidden or collapsed.
        let vanishes = !st.shows_completed() || v.grouping != Grouping::ByCompletion && !st.settings.completed_open;
        if now_done && vanishes {
            ls.recent_done = Some(RecentDone { id, index: row_index, until: v.time + RECENT_DONE_SECS });
            ctx.request_repaint_after(Duration::from_secs_f64(RECENT_DONE_SECS));
        }
    }
    if star.clicked() {
        if let Some(t) = st.store.task_mut(id) {
            t.important = !t.important;
        }
    }
    if resp.drag_started_by(PointerButton::Primary) {
        egui::DragAndDrop::set_payload(&ctx, DragTask(id));
    }
    if resp.clicked() {
        st.select_task(id);
        ls.last_selected = Some(id);
    }
    if resp.double_clicked() && !renaming {
        let on_text = resp
            .interact_pointer_pos()
            .is_some_and(|p| p.x >= rect.left() + TEXT_X - 4.0 && p.x <= rect.right() - STAR_W);
        if on_text {
            start_rename(&ctx, st, ls, id);
        }
    }

    // Drops from another row.
    if let Some(src) = v.dragging.filter(|&s| s != id) {
        if resp.contains_pointer() {
            let after = ctx.pointer_hover_pos().is_some_and(|p| p.y > rect.center().y);
            let action = match (st.store.task(src), task_at(&st.store, id, idx)) {
                (Some(s), Some(t)) => drop_on_task(v.grouping, v.manual, s, t, key, after),
                _ => None,
            };
            if let Some(action) = action {
                out.indicator = Some(match action {
                    DropAction::Place { .. } => Indicator::Line {
                        y: if after { rect.bottom() } else { rect.top() },
                        x0: rect.left() + TEXT_X - 8.0,
                        x1: rect.right() - 8.0,
                    },
                    _ => Indicator::Outline(rect.shrink2(vec2(2.0, 1.0))),
                });
                if !matches!(action, DropAction::Place { to, .. } if st.store.task(src).is_some_and(|t| t.place() == to)) {
                    out.drop_hint = Some(drop_hint(st, action));
                }
                if resp.dnd_release_payload::<DragTask>().is_some() {
                    apply_drop(st, src, action);
                }
            }
        }
    }

    if renaming {
        draw_rename_field(ui, st, ls, rect, title_cy, out);
    }

    resp.context_menu(|ui| crate::views::task_context_menu(ui, st, id));
}

fn draw_rename_field(ui: &mut egui::Ui, st: &mut AppState, ls: &mut ListState, rect: Rect, title_cy: f32, out: &mut FrameOut) {
    let Some(r) = ls.rename.as_mut() else { return };
    out.rename_drawn = true;
    let title_cy = title_cy.max(rect.top() + 11.5);
    let field = Rect::from_min_max(
        pos2(rect.left() + TEXT_X - 5.0, title_cy - 11.5),
        pos2(rect.right() - STAR_W, title_cy + 11.5),
    );
    let te = TextBox::new(egui::TextEdit::singleline(&mut r.text)
        .id(crate::split::id(RENAME_ID))
        .font(FontId::proportional(TITLE_SIZE))
        .desired_width(field.width())).margin(egui::Margin::symmetric(4, 2));
    let resp = ui.put(field, te);
    if r.focus_pending {
        resp.request_focus();
        r.focus_pending = false;
    }
    if resp.lost_focus() {
        let cancel = esc_pressed(ui.ctx());
        if let Some(r) = ls.rename.take() {
            if !cancel {
                commit_rename(st, &r);
            }
        }
    }
}

/// Whether the row has a second line: something to show that Settings >
/// Tasks > Details shown keeps.
fn has_meta(t: &Task, d: TaskDetails, show_list: bool, show_tags: bool, due_in_header: bool) -> bool {
    (d.list && show_list)
        || (d.due && t.due.is_some() && (!due_in_header || t.due_time.is_some()))
        || (d.repeat && t.recurrence.is_some())
        || (d.reminder && own_reminder(t).is_some())
        || (d.subtasks && !t.subtasks.is_empty())
        || (d.notes && (!t.notes.trim().is_empty() || t.note.is_some()))
        || (d.estimate && t.estimate_min.is_some_and(|m| m > 0))
        || (d.focus && t.pomodoros > 0)
        || (show_tags && !t.tags.is_empty())
}

/// Where the metadata line goes and what the surrounding view already shows.
struct Meta {
    x0: f32,
    cy: f32,
    max_x: f32,
    show_list: bool,
    /// The task is in a folder that the view doesn't say.
    show_folder: bool,
    /// The due date named by the group header, if the task is due that day.
    group_day: Option<NaiveDate>,
}

/// One part of the metadata line.
enum MetaItem {
    Text(String, Color32),
    Icon(Icon, Option<String>, Color32),
    /// A list: its colour and name.
    List(Color32, String),
    /// A tag: its label's fill, text colour and text.
    Tag(Color32, Color32, String),
}

/// The reminder a row or card shows: the task's own. The automatic one goes
/// without saying, as nearly every task with a due date has it.
pub(super) fn own_reminder(t: &Task) -> Option<NaiveDateTime> {
    t.reminder.filter(|_| t.auto_reminder.is_none())
}

/// The small second line: due, repeat, reminder, subtasks, notes, link,
/// estimate, focus sessions, list and tags. Stops with "…" when out of room.
fn paint_meta(painter: &egui::Painter, st: &AppState, t: &Task, pal: &Palette, m: Meta) {
    const ICON: f32 = 12.0;
    const GAP: f32 = 10.0;
    const TAG_GAP: f32 = 5.0;
    let font = FontId::proportional(META_SIZE);
    let d = st.settings.shown_task_details();
    let mut x = m.x0;
    let mut put = |item: MetaItem| -> bool {
        if x >= m.max_x {
            return false;
        }
        let (lead, text, color) = match &item {
            MetaItem::Text(text, color) => (0.0, Some(text.as_str()), *color),
            MetaItem::Icon(_, text, color) => (ICON + if text.is_some() { 3.0 } else { 0.0 }, text.as_deref(), *color),
            MetaItem::List(_, name) => (12.0, Some(name.as_str()), pal.muted),
            MetaItem::Tag(_, color, text) => (tags::PAD_X, Some(text.as_str()), *color),
        };
        let galley = text.map(|s| painter.layout_no_wrap(s.to_owned(), font.clone(), color));
        let tag = matches!(item, MetaItem::Tag(..));
        let w = lead + galley.as_ref().map_or(0.0, |g| g.size().x) + if tag { tags::PAD_X } else { 0.0 };
        if x + w > m.max_x {
            painter.text(pos2(x, m.cy), Align2::LEFT_CENTER, "\u{2026}", font.clone(), pal.muted);
            x = m.max_x;
            return false;
        }
        match item {
            MetaItem::Icon(icon, _, color) => icons::paint_sized(painter, pos2(x + ICON / 2.0, m.cy), icon, color, ICON),
            MetaItem::List(dot, _) => {
                painter.circle_filled(pos2(x + 3.5, m.cy), 3.5, dot);
            }
            MetaItem::Tag(fill, ..) => {
                if let Some(g) = &galley {
                    tags::paint_fill(painter, x + lead, m.cy, g, fill);
                }
            }
            MetaItem::Text(..) => {}
        }
        if let Some(g) = galley {
            let h = g.size().y;
            painter.galley(pos2(x + lead, m.cy - h / 2.0), g, color);
        }
        x += w + if tag { TAG_GAP } else { GAP };
        true
    };

    if let Some((label, color)) = widgets::due_label(t, st.now, pal).filter(|_| d.due) {
        let label = match (m.group_day, t.due_time) {
            (Some(_), Some(time)) => Some(widgets::friendly_time(time)),
            (Some(_), None) => None,
            (None, _) => Some(label),
        };
        if let Some(label) = label {
            if !put(MetaItem::Text(label, color)) {
                return;
            }
        }
    }
    if d.repeat && t.recurrence.is_some() && !put(MetaItem::Icon(Icon::Repeat, None, pal.muted)) {
        return;
    }
    if let Some(rem) = own_reminder(t).filter(|_| d.reminder) {
        let mut s = String::new();
        // The date is left out only where the row or its day header already says it.
        let due_date_shown = d.due || m.group_day.is_some();
        if rem.date() != st.today && (Some(rem.date()) != t.due || !due_date_shown) {
            s.push_str(&widgets::friendly_date(rem.date(), st.today));
            s.push(' ');
        }
        s.push_str(&widgets::friendly_time(rem.time()));
        let color = if t.reminder_fired { pal.muted.gamma_multiply(0.6) } else { pal.muted };
        if !put(MetaItem::Icon(Icon::Bell, Some(s), color)) {
            return;
        }
    }
    if d.subtasks && !t.subtasks.is_empty() {
        let (done, n) = t.subtask_progress();
        let color = if done == n { pal.ok } else { pal.muted };
        if !put(MetaItem::Icon(Icon::Checklist, Some(format!("{done}/{n}")), color)) {
            return;
        }
    }
    if d.notes && !t.notes.trim().is_empty() && !put(MetaItem::Icon(Icon::Text, None, pal.muted)) {
        return;
    }
    if d.notes && t.note.is_some() && !put(MetaItem::Icon(Icon::Link, None, pal.muted)) {
        return;
    }
    if let Some(min) = t.estimate_min.filter(|m| d.estimate && *m > 0) {
        if !put(MetaItem::Icon(Icon::Clock, Some(format_minutes(min)), pal.muted)) {
            return;
        }
    }
    if d.focus && t.pomodoros > 0 && !put(MetaItem::Icon(Icon::Timer, Some(t.pomodoros.to_string()), pal.muted)) {
        return;
    }
    if d.list && m.show_list {
        if let Some(l) = st.store.list(t.list) {
            if !put(MetaItem::List(theme::rgb(l.color), st.store.place_name(t.place()))) {
                return;
            }
        }
    } else if d.list && m.show_folder {
        if let Some(f) = t.folder.and_then(|f| st.store.task_folder(t.list, f)) {
            if !put(MetaItem::Icon(Icon::Folder, Some(f.name.clone()), pal.muted)) {
                return;
            }
        }
    }
    if st.settings.show_task_tags {
        for tag in &t.tags {
            let (color, fill) = tags::colors(&st.store, tag, pal.card);
            if !put(MetaItem::Tag(fill, color, format!("#{tag}"))) {
                break;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Drag & drop
// ---------------------------------------------------------------------------

fn drop_hint(st: &AppState, action: DropAction) -> String {
    match action {
        DropAction::Place { to, .. } | DropAction::Move(to) => format!("Move to {}", st.store.place_name(to)),
        DropAction::Reschedule(d) => format!("Reschedule to {}", widgets::friendly_date(d, st.today)),
    }
}

fn apply_drop(st: &mut AppState, src: Id, action: DropAction) {
    match action {
        DropAction::Place { to, target, after } => {
            let moved = st.store.move_task(src, to);
            let before = reorder_anchor(&st.store, src, target, after);
            st.store.reorder(src, before);
            if moved {
                let hint = drop_hint(st, action);
                st.toast(hint.replace("Move to", "Moved to"));
            }
        }
        DropAction::Move(to) => {
            st.store.move_task(src, to);
            let hint = drop_hint(st, action);
            st.toast(hint.replace("Move to", "Moved to"));
        }
        DropAction::Reschedule(d) => {
            reschedule(&mut st.store, src, d);
            st.toast(format!("Rescheduled to {}", widgets::friendly_date(d, st.today)));
        }
    }
}

/// A compact card following the pointer while a task is dragged.
fn paint_drag_ghost(ctx: &egui::Context, st: &AppState, id: Id, hint: Option<&str>, pal: &Palette) {
    let Some(task) = st.store.task(id) else { return };
    let Some(pointer) = ctx.pointer_interact_pos() else { return };
    let painter = ctx.layer_painter(LayerId::new(Order::Tooltip, crate::split::id("tempo.list.drag_ghost")));
    let c = crate::theme::colors(ctx.global_style().visuals.dark_mode);
    let (fill, text) = (c.surface, c.text);
    let mut job = LayoutJob::single_section(
        if task.title.trim().is_empty() { "Untitled".to_string() } else { task.title.clone() },
        TextFormat::simple(FontId::proportional(13.0), text),
    );
    job.wrap = TextWrapping::truncate_at_width(260.0);
    let title = painter.layout_job(job);
    // Readable on the card even when a theme's accent is close to its surface.
    let hint_color = widgets::readable_on(pal.accent, fill);
    let hint_g = hint.map(|h| painter.layout_no_wrap(h.to_string(), FontId::proportional(11.0), hint_color));
    let w = title.size().x.max(hint_g.as_ref().map_or(0.0, |g| g.size().x)) + 20.0;
    let h = title.size().y + hint_g.as_ref().map_or(0.0, |g| g.size().y + 2.0) + 12.0;
    let rect = Rect::from_min_size(pointer + vec2(14.0, 10.0), vec2(w, h));
    let shadow = egui::Shadow { offset: [0, 3], blur: 10, spread: 0, color: Color32::from_black_alpha(70) };
    painter.add(shadow.as_shape(rect, egui::CornerRadius::from(theme::radius())));
    painter.rect(rect, theme::radius(), fill, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    let ty = rect.top() + 6.0;
    let th = title.size().y;
    painter.galley(pos2(rect.left() + 10.0, ty), title, text);
    if let Some(g) = hint_g {
        painter.galley(pos2(rect.left() + 10.0, ty + th + 2.0), g, hint_color);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{now, Recurrence, Status, Task, TaskStore};
    use chrono::{Duration as CDuration, NaiveDateTime, NaiveTime};

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn at(date: NaiveDate, h: u32) -> NaiveDateTime {
        date.and_time(NaiveTime::from_hms_opt(h, 0, 0).unwrap())
    }

    /// Store with an inbox plus `n` tasks named t0..tn.
    fn store_with(n: usize) -> (TaskStore, Id, Vec<Id>) {
        let mut s = TaskStore::with_defaults();
        let l = s.inbox_id();
        let ids = (0..n).map(|i| s.add_task(l, &format!("t{i}"))).collect();
        (s, l, ids)
    }

    fn keys(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                Row::Header { key, count, collapsed } => format!("H{key:?}:{count}{}", if *collapsed { "c" } else { "" }),
                Row::Task { id, .. } => format!("T{id}"),
            })
            .collect()
    }

    #[test]
    fn plain_grouping_only_has_completed_divider() {
        let (mut s, _, ids) = store_with(3);
        s.set_status(ids[1], Status::Done);
        let rows = build_rows(&s, Grouping::Plain, d(2026, 11, 20), &ids, &[]);
        assert_eq!(
            keys(&rows),
            vec![format!("T{}", ids[0]), format!("T{}", ids[2]), "HCompleted:1".into(), format!("T{}", ids[1])]
        );
        // No done tasks -> no header at all.
        let rows = build_rows(&s, Grouping::Plain, d(2026, 11, 20), &[ids[0], ids[2]], &[]);
        assert!(rows.iter().all(|r| matches!(r, Row::Task { .. })));
    }

    #[test]
    fn only_an_open_today_group_can_share_the_page_heading() {
        let today = d(2026, 11, 20);
        let (mut s, _, ids) = store_with(1);
        s.task_mut(ids[0]).unwrap().due = Some(today);
        let open = build_rows(&s, Grouping::Today, today, &ids, &[]);
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].task_id(), Some(ids[0]));
        let collapsed = build_rows(&s, Grouping::Today, today, &ids, &[GroupKey::Day(today)]);
        assert!(matches!(collapsed.as_slice(), [Row::Header { collapsed: true, count: 1, .. }]));
        let upcoming = build_rows(&s, Grouping::ByDay, today, &ids, &[]);
        assert_eq!(upcoming.len(), 2);
    }

    #[test]
    fn today_grouping() {
        let today = d(2026, 11, 20);
        let (mut s, _, ids) = store_with(4);
        s.task_mut(ids[0]).unwrap().due = Some(today);
        s.task_mut(ids[1]).unwrap().due = Some(today - CDuration::days(3));
        // Completed today.
        s.task_mut(ids[2]).unwrap().due = Some(today);
        s.task_mut(ids[2]).unwrap().status = Status::Done;
        s.task_mut(ids[2]).unwrap().completed = Some(at(today, 10));
        // Completed long ago (old due date): not part of today.
        s.task_mut(ids[3]).unwrap().due = Some(today - CDuration::days(9));
        s.task_mut(ids[3]).unwrap().status = Status::Done;
        s.task_mut(ids[3]).unwrap().completed = Some(at(today - CDuration::days(5), 10));
        let rows = build_rows(&s, Grouping::Today, today, &ids, &[]);
        assert_eq!(
            keys(&rows),
            vec![
                "HOverdue:1".to_string(),
                format!("T{}", ids[1]),
                format!("HDay({today:?}):1"),
                format!("T{}", ids[0]),
                "HCompleted:1".into(),
                format!("T{}", ids[2]),
            ]
        );
    }

    #[test]
    fn upcoming_groups_by_day_in_date_order() {
        let today = d(2026, 11, 20);
        let (mut s, _, ids) = store_with(4);
        s.task_mut(ids[0]).unwrap().due = Some(today + CDuration::days(2));
        s.task_mut(ids[1]).unwrap().due = Some(today);
        s.task_mut(ids[2]).unwrap().due = Some(today + CDuration::days(2));
        s.task_mut(ids[3]).unwrap().due = Some(today - CDuration::days(1));
        // Query order is kept inside each day group.
        let rows = build_rows(&s, Grouping::ByDay, today, &ids, &[]);
        let day2 = today + CDuration::days(2);
        assert_eq!(
            keys(&rows),
            vec![
                "HOverdue:1".to_string(),
                format!("T{}", ids[3]),
                format!("HDay({today:?}):1"),
                format!("T{}", ids[1]),
                format!("HDay({day2:?}):2"),
                format!("T{}", ids[0]),
                format!("T{}", ids[2]),
            ]
        );
    }

    #[test]
    fn by_list_follows_sidebar_order() {
        let mut s = TaskStore::with_defaults();
        let inbox = s.inbox_id();
        let f = s.add_folder("School");
        let math = s.add_list("Math", Some(f));
        let work = s.add_list("Work", None);
        let a = s.add_task(math, "a");
        let b = s.add_task(inbox, "b");
        let c = s.add_task(work, "c");
        let e = s.add_task(math, "e");
        let rows = build_rows(&s, Grouping::ByList, d(2026, 11, 20), &[a, b, c, e], &[]);
        // Top-level lists (Inbox, Work) first, then folder lists (Math).
        assert_eq!(
            keys(&rows),
            vec![
                format!("HList({inbox}):1"),
                format!("T{b}"),
                format!("HList({work}):1"),
                format!("T{c}"),
                format!("HList({math}):2"),
                format!("T{a}"),
                format!("T{e}"),
            ]
        );
    }

    /// A list with a loose task, one in Tests, and an empty Homework.
    fn with_folders() -> (TaskStore, Id, [Id; 2], [Id; 2]) {
        let (mut s, l, _) = store_with(0);
        let folders = ["Tests", "Homework"].map(|n| s.add_task_folder(l, n).unwrap());
        let tasks = [s.add_task_in(TaskPlace { list: l, folder: Some(folders[0]) }, "a"), s.add_task(l, "b")];
        (s, l, folders, tasks)
    }

    #[test]
    fn a_list_shows_loose_tasks_then_every_folder() {
        let (mut s, l, [tests, homework], [a, b]) = with_folders();
        let today = d(2026, 11, 20);
        let grouping = grouping_for(&Selection::List(l), &s);
        assert_eq!(grouping, Grouping::ByFolder(l));
        assert_eq!(grouping_for(&Selection::TaskFolder { list: l, folder: tests }, &s), Grouping::Plain);
        let header = |f: Id, n: &str| format!("HFolder({l}, {f}):{n}");
        let rows = build_rows(&s, grouping, today, &[a, b], &[]);
        assert_eq!(keys(&rows), [format!("T{b}"), header(tests, "1"), format!("T{a}"), header(homework, "0")]);
        // In their new order, folded away, and with done tasks at the end.
        s.move_task_folder(l, homework, -1);
        let c = s.add_task_in(TaskPlace { list: l, folder: Some(homework) }, "c");
        s.set_status(c, Status::Done);
        let rows = build_rows(&s, grouping, today, &[a, b, c], &[GroupKey::Folder(l, tests)]);
        assert_eq!(keys(&rows), [format!("T{b}"), header(homework, "0"), header(tests, "1c"), "HCompleted:1".into(), format!("T{c}")]);
    }

    #[test]
    fn dropping_moves_between_folders_and_out_of_them() {
        let (s, l, [tests, homework], [a, b]) = with_folders();
        let (ta, tb) = (s.task(a).unwrap(), s.task(b).unwrap());
        let by = Grouping::ByFolder(l);
        let place = |f| TaskPlace { list: l, folder: f };
        assert_eq!(drop_on_header(by, ta, GroupKey::Folder(l, homework)), Some(DropAction::Move(place(Some(homework)))));
        assert_eq!(drop_on_header(by, ta, GroupKey::Folder(l, tests)), None);
        let on = |src, key, target, manual| drop_on_task(by, manual, src, target, key, true);
        assert_eq!(on(ta, GroupKey::Plain, tb, true), Some(DropAction::Place { to: place(None), target: b, after: true }));
        assert_eq!(on(tb, GroupKey::Folder(l, tests), ta, true), Some(DropAction::Place { to: place(Some(tests)), target: a, after: true }));
        // Sorted by something else, the place among the rows means nothing.
        assert_eq!(on(tb, GroupKey::Folder(l, tests), ta, false), Some(DropAction::Move(place(Some(tests)))));
    }

    #[test]
    fn collapsed_groups_keep_header_and_count() {
        let (mut s, _, ids) = store_with(3);
        s.set_status(ids[0], Status::Done);
        s.set_status(ids[1], Status::Done);
        let rows = build_rows(&s, Grouping::Plain, d(2026, 11, 20), &ids, &[GroupKey::Completed]);
        assert_eq!(keys(&rows), vec![format!("T{}", ids[2]), "HCompleted:2c".into()]);
    }

    #[test]
    fn completed_view_groups_newest_day_first() {
        let today = d(2026, 11, 20);
        let (mut s, _, ids) = store_with(3);
        for (i, days_ago) in [(0usize, 3i64), (1, 0), (2, 3)] {
            let t = s.task_mut(ids[i]).unwrap();
            t.status = Status::Done;
            t.completed = Some(at(today - CDuration::days(days_ago), 9));
        }
        let rows = build_rows(&s, Grouping::ByCompletion, today, &ids, &[]);
        let old = today - CDuration::days(3);
        assert_eq!(
            keys(&rows),
            vec![
                format!("HCompletedOn(Some({today:?})):1"),
                format!("T{}", ids[1]),
                format!("HCompletedOn(Some({old:?})):2"),
                format!("T{}", ids[0]),
                format!("T{}", ids[2]),
            ]
        );
    }

    #[test]
    fn unknown_ids_and_unsorted_store_are_handled() {
        let (mut s, _, ids) = store_with(3);
        // Scramble the vector so the lookup must build its index.
        s.tasks.reverse();
        let lookup = TaskLookup::new(&s.tasks);
        assert!(lookup.index.is_some());
        for id in &ids {
            let i = lookup.index_of(*id).unwrap();
            assert_eq!(s.tasks[i].id, *id);
        }
        assert_eq!(lookup.index_of(9999), None);
        let rows = build_rows(&s, Grouping::Plain, d(2026, 11, 20), &[9999, ids[0]], &[]);
        assert_eq!(keys(&rows), vec![format!("T{}", ids[0])]);
        // Sorted vectors need no index.
        s.tasks.sort_by_key(|t| t.id);
        assert!(TaskLookup::new(&s.tasks).index.is_none());
        // task_at falls back when the hint is stale.
        assert_eq!(task_at(&s, ids[2], 0).map(|t| t.id), Some(ids[2]));
        assert_eq!(task_at(&s, ids[2], 999).map(|t| t.id), Some(ids[2]));
    }

    #[test]
    fn labels() {
        let today = d(2026, 11, 20); // Friday
        let s = TaskStore::with_defaults();
        assert_eq!(day_label(today, today), ("Today".into(), Some("Fri, Nov 20".into())));
        assert_eq!(day_label(d(2026, 11, 21), today).0, "Tomorrow");
        assert_eq!(day_label(d(2026, 11, 24), today), ("Tuesday".into(), Some("Nov 24".into())));
        assert_eq!(day_label(d(2026, 11, 27), today), ("Fri, Nov 27".into(), None));
        assert_eq!(day_label(d(2027, 1, 2), today).0, "Sat, Jan 2, 2027");
        assert_eq!(completed_day_label(today, today), "Today");
        assert_eq!(completed_day_label(d(2026, 11, 19), today), "Yesterday");
        assert_eq!(completed_day_label(d(2026, 11, 16), today), "Monday");
        assert_eq!(completed_day_label(d(2026, 11, 1), today), "Sun, Nov 1");
        assert_eq!(group_label(GroupKey::Completed, Grouping::Today, today, &s).0, "Completed today");
        assert_eq!(group_label(GroupKey::Completed, Grouping::Plain, today, &s).0, "Completed");
        assert_eq!(group_label(GroupKey::Day(today), Grouping::Today, today, &s).0, "Today");
        assert_eq!(group_label(GroupKey::List(424242), Grouping::ByList, today, &s).0, "List");
        let inbox = s.inbox_id();
        assert_eq!(group_label(GroupKey::List(inbox), Grouping::ByList, today, &s), ("Inbox".into(), None));
    }

    #[test]
    fn step_selection_moves_over_tasks_only() {
        let rows = vec![
            Row::Header { key: GroupKey::Overdue, count: 1, collapsed: false },
            Row::Task { id: 1, idx: 0, key: GroupKey::Overdue },
            Row::Header { key: GroupKey::Completed, count: 2, collapsed: false },
            Row::Task { id: 2, idx: 1, key: GroupKey::Completed },
            Row::Task { id: 3, idx: 2, key: GroupKey::Completed },
        ];
        assert_eq!(step_selection(&rows, None, 1), Some(1));
        assert_eq!(step_selection(&rows, None, -1), Some(3));
        assert_eq!(step_selection(&rows, Some(1), 1), Some(2));
        assert_eq!(step_selection(&rows, Some(3), 1), Some(3)); // clamps at the end
        assert_eq!(step_selection(&rows, Some(1), -1), Some(1)); // clamps at the start
        assert_eq!(step_selection(&rows, Some(77), 1), Some(1)); // unknown -> first
        assert_eq!(step_selection(&[], Some(1), 1), None);
        assert_eq!(neighbor_in_group(&rows, 2, 1), Some(3));
        assert_eq!(neighbor_in_group(&rows, 2, -1), None); // header above
        assert_eq!(neighbor_in_group(&rows, 1, 1), None); // next group
        assert_eq!(neighbor_in_group(&rows, 3, 1), None); // end
    }

    fn order_of(s: &TaskStore, list: Id) -> Vec<Id> {
        let mut v: Vec<&Task> = s.tasks.iter().filter(|t| t.list == list).collect();
        v.sort_by_key(|t| (t.order, t.id));
        v.iter().map(|t| t.id).collect()
    }

    #[test]
    fn reorder_anchor_places_before_and_after() {
        let (mut s, l, ids) = store_with(4);
        let (a, b, c, e) = (ids[0], ids[1], ids[2], ids[3]);
        // Drop `a` after `c` -> b c a e.
        let before = reorder_anchor(&s, a, c, true);
        assert_eq!(before, Some(e));
        s.reorder(a, before);
        assert_eq!(order_of(&s, l), vec![b, c, a, e]);
        // Drop `b` after the last task -> end.
        let before = reorder_anchor(&s, b, e, true);
        assert_eq!(before, None);
        s.reorder(b, before);
        assert_eq!(order_of(&s, l), vec![c, a, e, b]);
        // Drop `b` before `c` -> first.
        let before = reorder_anchor(&s, b, c, false);
        s.reorder(b, before);
        assert_eq!(order_of(&s, l), vec![b, c, a, e]);
        // Dropping after the task directly above is a no-op.
        let before = reorder_anchor(&s, c, b, true);
        s.reorder(c, before);
        assert_eq!(order_of(&s, l), vec![b, c, a, e]);
        // Unknown target: no anchor.
        assert_eq!(reorder_anchor(&s, a, 999, true), None);
    }

    #[test]
    fn drop_rules() {
        let today = d(2026, 11, 20);
        let mut s = TaskStore::with_defaults();
        let inbox = s.inbox_id();
        let work = s.add_list("Work", None);
        let a = s.add_task(inbox, "a");
        let b = s.add_task(work, "b");
        let c = s.add_task(inbox, "c");
        s.set_status(c, Status::Done);
        let (ta, tb, tc) = (s.task(a).unwrap().clone(), s.task(b).unwrap().clone(), s.task(c).unwrap().clone());

        // Single list: reorder only in manual sort.
        assert_eq!(
            drop_on_task(Grouping::Plain, true, &ta, &tb, GroupKey::Plain, false),
            Some(DropAction::Place { to: TaskPlace::list(work), target: b, after: false })
        );
        assert_eq!(drop_on_task(Grouping::Plain, false, &ta, &tb, GroupKey::Plain, false), None);
        // Never onto itself, never across done/open.
        assert_eq!(drop_on_task(Grouping::Plain, true, &ta, &ta, GroupKey::Plain, true), None);
        assert_eq!(drop_on_task(Grouping::Plain, true, &ta, &tc, GroupKey::Completed, true), None);
        // Grouped by list.
        assert_eq!(
            drop_on_task(Grouping::ByList, false, &ta, &tb, GroupKey::List(work), true),
            Some(DropAction::Move(TaskPlace::list(work)))
        );
        assert_eq!(
            drop_on_task(Grouping::ByList, true, &ta, &tb, GroupKey::List(work), true),
            Some(DropAction::Place { to: TaskPlace::list(work), target: b, after: true })
        );
        let mut ta2 = ta.clone();
        ta2.list = work;
        assert_eq!(drop_on_task(Grouping::ByList, false, &ta2, &tb, GroupKey::List(work), true), None);
        // Grouped by day: reschedule onto another day only.
        let mut tb_day = tb.clone();
        tb_day.due = Some(today + CDuration::days(1));
        let key = GroupKey::Day(today + CDuration::days(1));
        assert_eq!(
            drop_on_task(Grouping::ByDay, false, &ta, &tb_day, key, false),
            Some(DropAction::Reschedule(today + CDuration::days(1)))
        );
        let mut ta_same = ta.clone();
        ta_same.due = Some(today + CDuration::days(1));
        assert_eq!(drop_on_task(Grouping::ByDay, false, &ta_same, &tb_day, key, false), None);
        assert_eq!(drop_on_task(Grouping::ByDay, false, &ta, &tb_day, GroupKey::Overdue, false), None);
        assert_eq!(drop_on_task(Grouping::ByCompletion, true, &tc, &tc.clone(), GroupKey::Completed, false), None);
        // Headers.
        assert_eq!(drop_on_header(Grouping::ByList, &ta, GroupKey::List(work)), Some(DropAction::Move(TaskPlace::list(work))));
        assert_eq!(drop_on_header(Grouping::ByList, &ta, GroupKey::List(inbox)), None);
        assert_eq!(drop_on_header(Grouping::Today, &ta, GroupKey::Day(today)), Some(DropAction::Reschedule(today)));
        assert_eq!(drop_on_header(Grouping::Today, &tc, GroupKey::Day(today)), None);
        assert_eq!(drop_on_header(Grouping::Plain, &ta, GroupKey::Completed), None);
    }

    #[test]
    fn move_and_reschedule() {
        let today = d(2026, 11, 20);
        let mut s = TaskStore::with_defaults();
        let inbox = s.inbox_id();
        let work = s.add_list("Work", None);
        let w1 = s.add_task(work, "w1");
        let a = s.add_task(inbox, "a");
        s.move_to_list(a, work);
        assert_eq!(s.task(a).unwrap().list, work);
        assert!(s.task(a).unwrap().order > s.task(w1).unwrap().order);
        // Unknown list: ignored.
        s.move_to_list(a, 999);
        assert_eq!(s.task(a).unwrap().list, work);

        {
            let t = s.task_mut(a).unwrap();
            t.due = Some(today);
            t.reminder = Some(at(today, 9));
            t.reminder_fired = true;
            t.start = Some(today + CDuration::days(5));
        }
        reschedule(&mut s, a, today + CDuration::days(2));
        let t = s.task(a).unwrap();
        assert_eq!(t.due, Some(today + CDuration::days(2)));
        assert_eq!(t.reminder, Some(at(today + CDuration::days(2), 9)));
        assert!(!t.reminder_fired);
        assert_eq!(t.start, None);
        // No due date before: reminder untouched.
        let b = s.add_task(inbox, "b");
        s.task_mut(b).unwrap().reminder = Some(at(today, 8));
        reschedule(&mut s, b, today);
        assert_eq!(s.task(b).unwrap().reminder, Some(at(today, 8)));
        // Same date: nothing changes (and the store is not dirtied).
        s.dirty = false;
        reschedule(&mut s, b, today);
        assert!(!s.dirty);
    }

    #[test]
    fn title_cleaning_and_minutes() {
        assert_eq!(clean_title("  Buy\nmilk\t "), "Buy milk");
        assert_eq!(clean_title(" \n "), "");
        assert_eq!(clean_title("Ünïcödé ✔"), "Ünïcödé ✔");
        assert_eq!(format_minutes(0), "");
        assert_eq!(format_minutes(45), "45m");
        assert_eq!(format_minutes(60), "1h");
        assert_eq!(format_minutes(135), "2h 15m");
    }

    #[test]
    fn empty_messages() {
        let (title, hint) = empty_message(&Selection::Smart(Smart::Today), "Ctrl+N");
        assert!(title.starts_with("Nothing due today"));
        assert_eq!(hint, "Press Ctrl+N to add a task");
        let (title, _) = empty_message(&Selection::Tag("work".into()), "⌘N");
        assert!(title.contains("#work"));
    }

    #[test]
    fn grouping_per_selection() {
        assert_eq!(grouping_for(&Selection::Smart(Smart::Today), &TaskStore::default()), Grouping::Today);
        assert_eq!(grouping_for(&Selection::Smart(Smart::Upcoming), &TaskStore::default()), Grouping::ByDay);
        assert_eq!(grouping_for(&Selection::Smart(Smart::Completed), &TaskStore::default()), Grouping::ByCompletion);
        assert_eq!(grouping_for(&Selection::List(1), &TaskStore::default()), Grouping::Plain);
        for sel in [
            Selection::Smart(Smart::All),
            Selection::Smart(Smart::Important),
            Selection::Smart(Smart::Someday),
            Selection::Folder(1),
            Selection::Tag("x".into()),
        ] {
            assert_eq!(grouping_for(&sel, &TaskStore::default()), Grouping::ByList);
        }
    }

    #[test]
    fn group_key_edge_cases() {
        let today = d(2026, 11, 20);
        let mut t = Task::new(1, 1, "x");
        assert_eq!(group_key(Grouping::ByDay, &t, today), Some(GroupKey::Plain));
        t.recurrence = Some(Recurrence::simple(1, crate::model::RecurUnit::Day));
        t.status = Status::Done;
        t.completed = None;
        assert_eq!(group_key(Grouping::Today, &t, today), None);
        assert_eq!(group_key(Grouping::ByCompletion, &t, today), Some(GroupKey::CompletedOn(None)));
        t.completed = Some(now());
        assert!(group_key(Grouping::ByCompletion, &t, today).is_some());
    }

    #[test]
    fn contrast() {
        assert_eq!(contrast_on(Color32::WHITE), Color32::from_gray(20));
        assert_eq!(contrast_on(Color32::from_rgb(40, 40, 120)), Color32::WHITE);
    }

    #[test]
    fn completion_feedback_stays_with_the_hovered_task_and_settles() {
        let ctx = egui::Context::default();
        let frame = |time, task, done| {
            let mut strength = 0.0;
            let _ = ctx.run_ui(egui::RawInput { time: Some(time), ..Default::default() }, |ui| {
                strength = check_progress(ui.ctx(), egui::Id::new(task), done);
            });
            strength
        };
        assert!((0.0..1.0).contains(&frame(0.0, 1, false)));
        assert_eq!(frame(0.5, 1, false), 1.0);
        assert!((0.0..1.0).contains(&frame(0.6, 1, true)));
        assert_eq!(frame(0.61, 2, true), 1.0);
        assert_eq!(frame(1.0, 2, true), 1.0);
        assert!(!ctx.has_requested_repaint());
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        assert_eq!(frame(1.1, 2, false), 1.0);
        assert_eq!(frame(1.2, 2, true), 1.0);
    }
}

// ---------------------------------------------------------------------------
// Headless UI tests: drive the real list + detail views with synthetic input
// ---------------------------------------------------------------------------

#[cfg(test)]
mod ui_tests {
    use super::*;
    use crate::model::{RecurUnit, Recurrence, Status, Subtask};
    use crate::storage::Storage;
    use chrono::{Duration as CDuration, NaiveTime};
    use eframe::egui::{Event, Modifiers, RawInput};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct Harness {
        ctx: egui::Context,
        st: AppState,
        dir: std::path::PathBuf,
        time: f64,
        pointer: Pos2,
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Harness {
        fn new() -> Self {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("tempo-list-ui-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let st = AppState::new(Storage::new(dir.clone()));
            let ctx = egui::Context::default();
            // Registers the "bold" family (with egui's bundled fonts only).
            ctx.set_fonts(theme::builtin_fonts());
            theme::apply(&ctx, &st.settings);
            Self { ctx, st, dir, time: 1000.0, pointer: pos2(-10.0, -10.0) }
        }

        fn frame_dt(&mut self, dt: f64, events: Vec<Event>) -> egui::FullOutput {
            self.time += dt;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 760.0))),
                time: Some(self.time),
                events,
                focused: true,
                ..Default::default()
            };
            let st = &mut self.st;
            self.ctx.run_ui(input, |ui| {
                st.today = crate::model::today();
                st.now = crate::model::now();
                st.validate_selection();
                // The window sets where shortcuts work before drawing a view.
                let typing = ui.ctx().memory(|m| m.focused().is_some());
                st.key_scopes = crate::shortcuts::Active { window: true, tasks: true, task_list: !typing, typing, ..Default::default() };
                if st.selected_task.is_some() {
                    egui::Panel::right("detail").default_size(360.0).show(ui, |ui| crate::views::detail::show(ui, st));
                }
                egui::CentralPanel::default().show(ui, |ui| show(ui, st));
            })
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.frame_dt(0.1, events);
        }

        fn idle(&mut self, n: usize) {
            for _ in 0..n {
                self.frame(Vec::new());
            }
        }

        fn row_rect(&self, id: Id) -> Option<Rect> {
            self.ctx.read_response(egui::Id::new(("tempo.list.task", id))).map(|r| r.rect)
        }

        fn row_drawn(&self, id: Id) -> bool {
            self.row_rect(id).is_some()
        }

        fn move_to(&mut self, p: Pos2) {
            self.pointer = p;
            self.frame(vec![Event::PointerMoved(p)]);
        }

        fn button(&self, pressed: bool) -> Event {
            Event::PointerButton { pos: self.pointer, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE }
        }

        fn click(&mut self, p: Pos2) {
            self.move_to(p);
            let down = self.button(true);
            self.frame_dt(0.05, vec![down]);
            let up = self.button(false);
            self.frame_dt(0.05, vec![up]);
            // Let the double-click window pass.
            self.frame_dt(0.6, Vec::new());
        }

        fn key(&mut self, key: Key, modifiers: Modifiers) {
            let ev = |pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
            self.frame(vec![ev(true)]);
            self.frame(vec![ev(false)]);
        }

        fn type_text(&mut self, s: &str) {
            self.frame(vec![Event::Text(s.to_string())]);
        }

        fn focus(&mut self, id: &str) {
            self.ctx.memory_mut(|m| m.request_focus(egui::Id::new(id)));
            self.idle(2);
        }
    }

    #[test]
    fn details_shown_decide_whether_a_row_has_a_second_line() {
        let mut store = TaskStore::with_defaults();
        let id = store.add_task(store.inbox_id(), "Plan");
        store.task_mut(id).unwrap().estimate_min = Some(30);
        let t = store.task(id).unwrap();
        let all = TaskDetails::default();
        assert!(has_meta(t, all, false, true, false));
        let no_estimate = TaskDetails { estimate: false, ..all };
        assert!(!has_meta(t, no_estimate, false, true, false), "nothing else to show: one line");
        assert!(has_meta(t, no_estimate, true, true, false), "the list where the view doesn't name it");
        assert!(!has_meta(t, TaskDetails { list: false, ..no_estimate }, true, true, false));
        store.task_mut(id).unwrap().tags = vec!["home".into()];
        let t = store.task(id).unwrap();
        assert!(has_meta(t, no_estimate, false, true, false));
        assert!(!has_meta(t, no_estimate, false, false, false), "tags have their own switch");
    }

    /// A store exercising every row decoration.
    fn populate(st: &mut AppState, extra: usize) -> (Id, Id, Vec<Id>) {
        let today = crate::model::today();
        let s = &mut st.store;
        let inbox = s.inbox_id();
        let f = s.add_folder("School");
        let math = s.add_list("Math ∑", Some(f));
        let mut ids = Vec::new();
        for i in 0..6 {
            ids.push(s.add_task(inbox, &format!("Task {i} with a fairly long title to test ellipsizing ✔ ünïcödé")));
        }
        {
            let t = s.task_mut(ids[0]).unwrap();
            t.due = Some(today);
            t.due_time = NaiveTime::from_hms_opt(17, 30, 0);
            t.reminder = Some(today.and_hms_opt(9, 0, 0).unwrap());
            t.reminder_fired = true;
            t.recurrence =
                Some(Recurrence { every: 2, unit: RecurUnit::Week, weekdays: 0b10101, from_completion: true });
            t.tags = vec!["school".into(), "deep work".into()];
            t.subtasks = vec![Subtask { title: "a".into(), done: true }, Subtask { title: "b".into(), done: false }];
            t.notes = "Some **notes**".into();
            t.note = Some("CS/Intro.md".into());
            t.estimate_min = Some(95);
            t.pomodoros = 3;
            t.important = true;
            t.priority = crate::model::Priority::High;
            t.start = Some(today - CDuration::days(1));
        }
        s.task_mut(ids[1]).unwrap().due = Some(today - CDuration::days(2));
        s.task_mut(ids[2]).unwrap().due = Some(today + CDuration::days(3));
        s.set_status(ids[3], Status::Done);
        s.task_mut(ids[4]).unwrap().list = math;
        s.task_mut(ids[4]).unwrap().tags = vec!["school".into()];
        for i in 0..extra {
            let id = s.add_task(if i % 3 == 0 { math } else { inbox }, &format!("Bulk task {i}"));
            if i % 2 == 0 {
                s.task_mut(id).unwrap().due = Some(today + CDuration::days((i % 9) as i64 - 2));
            }
            if i % 7 == 0 {
                s.set_status(id, Status::Done);
            }
        }
        s.dirty = false;
        (inbox, f, ids)
    }

    fn all_selections(inbox: Id, folder: Id) -> Vec<Selection> {
        vec![
            Selection::Smart(Smart::Today),
            Selection::Smart(Smart::Upcoming),
            Selection::Smart(Smart::All),
            Selection::Smart(Smart::Important),
            Selection::Smart(Smart::Someday),
            Selection::Smart(Smart::Completed),
            Selection::List(inbox),
            Selection::Folder(folder),
            Selection::Tag("school".into()),
            Selection::Tag("nothing-here".into()),
        ]
    }

    #[test]
    fn task_list_preferences_survive_restart_and_older_settings_default_to_today() {
        let h = Harness::new();
        let storage = &h.st.storage;
        std::fs::write(storage.settings_path(), r#"{"sort":"Due"}"#).unwrap();
        let mut reopened = AppState::new(Storage::new(h.dir.clone()));
        assert_eq!(reopened.selection, Selection::Smart(Smart::Today));
        assert_eq!(reopened.settings.sort, SortBy::Due);
        assert!(!reopened.settings.compact_task_rows);
        assert!(reopened.settings.show_task_tags);

        reopened.settings.startup_list = Smart::Important;
        reopened.settings.compact_task_rows = true;
        reopened.settings.show_task_tags = false;
        reopened.settings_dirty = true;
        assert!(reopened.save_all());
        let reopened = AppState::new(Storage::new(h.dir.clone()));
        assert_eq!(reopened.selection, Selection::Smart(Smart::Important));
        assert!(reopened.settings.compact_task_rows);
        assert!(!reopened.settings.show_task_tags);
    }

    #[test]
    fn list_density_and_tag_visibility_update_the_painted_rows() {
        let mut h = Harness::new();
        let list = h.st.store.inbox_id();
        h.st.selection = Selection::List(list);
        let first = h.st.store.add_task(list, "First");
        h.st.store.task_mut(first).unwrap().tags.push("seminar".into());
        let second = h.st.store.add_task(list, "Second");
        let painted = |output: &egui::FullOutput, text: &str| {
            output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == text))
        };
        h.idle(2);
        assert!(painted(&h.frame_dt(0.1, vec![]), "#seminar"));
        let original = h.row_rect(first).unwrap();
        assert_eq!(original.height(), COMFORTABLE_ROW_HEIGHT);
        h.st.settings.compact_task_rows = true;
        h.st.settings.show_task_tags = false;
        h.idle(2);
        let compact = h.frame_dt(0.1, vec![]);
        assert!(painted(&compact, "First"));
        assert!(!painted(&compact, "#seminar"));
        let a = h.row_rect(first).unwrap();
        let b = h.row_rect(second).unwrap();
        assert_eq!(a.height(), COMPACT_ROW_HEIGHT);
        assert_eq!(a.bottom(), b.top());
        h.click(b.center());
        assert_eq!(h.st.selected_task, Some(second));
        assert_eq!(h.st.store.task(first).unwrap().tags, ["seminar"]);
    }

    #[test]
    fn rendering_never_dirties_the_store() {
        let mut h = Harness::new();
        let (inbox, folder, ids) = populate(&mut h.st, 300);
        for theme in [crate::model::ThemeChoice::Dark, crate::model::ThemeChoice::Light] {
            h.st.settings.theme = theme;
            theme::apply(&h.ctx, &h.st.settings);
            for show_done in [false, true] {
                h.st.settings.show_completed = show_done;
                for sel in all_selections(inbox, folder) {
                    h.st.selection = sel.clone();
                    for &sel_task in &[ids[0], ids[3], ids[5]] {
                        h.st.selected_task = Some(sel_task);
                        // Hover over rows and the detail panel too.
                        h.move_to(pos2(300.0, 200.0));
                        h.move_to(pos2(900.0, 300.0));
                        h.idle(2);
                        assert!(!h.st.store.dirty, "rendering {sel:?} / task {sel_task} dirtied the store");
                    }
                }
            }
        }
        // A filter with no match shows the empty state without trouble.
        h.st.filter.text = "zzz-no-match".into();
        h.idle(2);
        assert!(!h.st.store.dirty);
        assert!(!h.st.settings_dirty);
    }

    #[test]
    fn folders_are_shown_in_the_list_and_only_matching_ones_while_filtering() {
        let painted = |output: &egui::FullOutput, text: &str| {
            output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == text))
        };
        let mut h = Harness::new();
        let inbox = h.st.store.inbox_id();
        h.st.selection = Selection::List(inbox);
        let tests = h.st.store.add_task_folder(inbox, "Tests").unwrap();
        h.st.store.add_task_folder(inbox, "Homework").unwrap();
        // The setting is about the sidebar only.
        h.st.settings.sidebar_list_folders = false;
        h.idle(2);
        let out = h.frame_dt(0.1, vec![]);
        assert!(painted(&out, "Tests") && painted(&out, "Homework"), "a list with folders and no tasks");
        h.st.store.add_task_in(TaskPlace { list: inbox, folder: Some(tests) }, "Unit 1");
        h.st.filter.text = "unit".into();
        h.idle(2);
        let out = h.frame_dt(0.1, vec![]);
        assert!(painted(&out, "Unit 1") && painted(&out, "Tests") && !painted(&out, "Homework"));
        // A folder deleted while it is shown leaves its list.
        h.st.selection = Selection::TaskFolder { list: inbox, folder: tests };
        h.st.store.delete_task_folder(inbox, tests);
        h.idle(1);
        assert_eq!(h.st.selection, Selection::List(inbox));
    }

    #[test]
    fn click_selects_keys_navigate_and_rename() {
        let mut h = Harness::new();
        let (inbox, _, ids) = populate(&mut h.st, 0);
        h.st.selection = Selection::List(inbox);
        h.idle(3);
        let r = h.row_rect(ids[1]).expect("row drawn");
        h.click(r.center());
        assert_eq!(h.st.selected_task, Some(ids[1]));

        // ↓ / ↑ move through the visible order.
        h.ctx.memory_mut(|m| m.stop_text_input());
        h.key(Key::ArrowDown, Modifiers::NONE);
        assert_eq!(h.st.selected_task, Some(ids[2]));
        h.key(Key::ArrowUp, Modifiers::NONE);
        assert_eq!(h.st.selected_task, Some(ids[1]));

        // Enter renames inline; Enter commits.
        h.key(Key::Enter, Modifiers::NONE);
        h.idle(2);
        h.key(Key::A, Modifiers::COMMAND); // select all in the field
        h.type_text("Renamed ✔");
        h.key(Key::Enter, Modifiers::NONE);
        h.idle(2);
        assert_eq!(h.st.store.task(ids[1]).unwrap().title, "Renamed ✔");

        // Esc cancels a rename (and keeps the task selected).
        h.key(Key::Enter, Modifiers::NONE);
        h.idle(2);
        h.type_text(" junk");
        h.key(Key::Escape, Modifiers::NONE);
        h.idle(2);
        assert_eq!(h.st.store.task(ids[1]).unwrap().title, "Renamed ✔");

        // Cmd/Ctrl+D duplicates and selects the copy.
        h.ctx.memory_mut(|m| m.stop_text_input());
        h.st.selected_task = Some(ids[1]);
        h.idle(1);
        let before = h.st.store.tasks.len();
        h.key(Key::D, Modifiers::COMMAND);
        assert_eq!(h.st.store.tasks.len(), before + 1);
        assert_ne!(h.st.selected_task, Some(ids[1]));
    }

    #[test]
    fn checkbox_star_and_double_click() {
        let mut h = Harness::new();
        let (inbox, _, ids) = populate(&mut h.st, 0);
        h.st.selection = Selection::List(inbox);
        h.idle(3);
        let r = h.row_rect(ids[2]).unwrap();
        // Checkbox completes without selecting.
        h.click(pos2(r.left() + CHECK_X, r.center().y));
        assert!(h.st.store.task(ids[2]).unwrap().is_done());
        // The just-completed row lingers briefly, then disappears into the
        // closed Completed group.
        assert!(h.row_drawn(ids[2]));
        h.frame_dt(2.0, Vec::new());
        h.idle(1);
        assert!(!h.row_drawn(ids[2]));

        // Star toggles important.
        let r = h.row_rect(ids[5]).unwrap();
        h.click(pos2(r.right() - STAR_W / 2.0, r.center().y));
        assert!(h.st.store.task(ids[5]).unwrap().important);

        // Double-click on the title starts a rename.
        let r = h.row_rect(ids[5]).unwrap();
        let p = pos2(r.left() + TEXT_X + 20.0, r.center().y);
        h.move_to(p);
        for _ in 0..2 {
            let down = h.button(true);
            h.frame_dt(0.05, vec![down]);
            let up = h.button(false);
            h.frame_dt(0.05, vec![up]);
        }
        h.idle(2);
        let ls: ListState = h.ctx.data(|d| d.get_temp(egui::Id::new(STATE_ID))).unwrap_or_default();
        assert_eq!(ls.rename.map(|r| r.id), Some(ids[5]));
    }

    #[test]
    fn completed_group_starts_closed_and_hiding_is_a_setting() {
        let mut h = Harness::new();
        let (inbox, _, ids) = populate(&mut h.st, 0);
        h.st.selection = Selection::List(inbox);
        h.idle(3);
        let texts = |h: &mut Harness| -> Vec<String> {
            let output = h.frame_dt(0.1, vec![]);
            output.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            }).collect()
        };
        let has = |v: &[String], s: &str| v.iter().any(|t| t == s);

        // Closed by default, with no second button under it.
        let shown = texts(&mut h);
        assert!(has(&shown, "Completed") && !has(&shown, "Hide completed"), "{shown:?}");
        assert!(!h.row_drawn(ids[3]));

        // Opening it is saved.
        h.st.settings_dirty = false;
        let header = h.ctx.read_response(egui::Id::new(("tempo.list.header", GroupKey::Completed))).expect("no header").rect;
        h.click(header.center());
        h.idle(1);
        assert!(h.row_drawn(ids[3]) && h.st.settings.completed_open && h.st.settings_dirty);
        h.click(header.center());
        h.idle(1);
        assert!(!h.row_drawn(ids[3]) && !h.st.settings.completed_open);

        // Hidden in Settings: no group, only the way back.
        h.st.settings.show_completed = false;
        h.idle(1);
        let hidden = texts(&mut h);
        assert!(!has(&hidden, "Completed") && has(&hidden, "Show 1 completed"), "{hidden:?}");
        // The Completed list shows them all the same.
        h.st.selection = Selection::Smart(Smart::Completed);
        h.idle(2);
        assert!(h.row_drawn(ids[3]));
        assert!(!has(&texts(&mut h), "Show 1 completed"));
    }

    #[test]
    fn hidden_completed_tasks_stay_hidden_after_updating() {
        let h = Harness::new();
        // As saved by a version without the Completed group setting.
        std::fs::write(h.st.storage.settings_path(), r#"{"show_completed":false}"#).unwrap();
        let reopened = AppState::new(Storage::new(h.dir.clone()));
        assert!(!reopened.settings.show_completed && !reopened.settings.completed_open);
        assert!(!reopened.shows_completed());
    }

    #[test]
    fn drag_reorders_in_manual_sort() {
        let mut h = Harness::new();
        let (inbox, _, ids) = populate(&mut h.st, 0);
        h.st.selection = Selection::List(inbox);
        h.st.settings.sort = SortBy::Manual;
        h.idle(3);
        let a = h.row_rect(ids[0]).unwrap();
        let c = h.row_rect(ids[2]).unwrap();
        h.move_to(a.center());
        let down = h.button(true);
        h.frame(vec![down]);
        // Move in steps past the drag threshold to the lower half of `c`.
        let target = pos2(c.center().x, c.center().y + c.height() * 0.3);
        for i in 1..=8 {
            let p = a.center() + (target - a.center()) * (i as f32 / 8.0);
            h.move_to(p);
        }
        let up = h.button(false);
        h.frame(vec![up]);
        h.idle(2);
        let mut v: Vec<&Task> = h.st.store.tasks.iter().filter(|t| t.list == inbox && !t.is_done()).collect();
        v.sort_by_key(|t| (t.order, t.id));
        let order: Vec<Id> = v.iter().map(|t| t.id).collect();
        let pos_a = order.iter().position(|&x| x == ids[0]).unwrap();
        let pos_c = order.iter().position(|&x| x == ids[2]).unwrap();
        assert_eq!(pos_a, pos_c + 1, "dropped after the target: {order:?}");
        // The selection was not changed by the drag.
        assert!(egui::DragAndDrop::payload::<DragTask>(&h.ctx).is_none());
    }

    #[test]
    fn detail_edits_write_back_once() {
        let mut h = Harness::new();
        let (inbox, _, ids) = populate(&mut h.st, 0);
        h.st.selection = Selection::List(inbox);
        h.st.selected_task = Some(ids[2]);
        h.idle(3);
        assert!(!h.st.store.dirty);

        // Title edit.
        h.focus("tempo.detail.title");
        h.key(Key::End, Modifiers::NONE);
        h.type_text("!");
        assert!(h.st.store.task(ids[2]).unwrap().title.ends_with('!'));
        assert!(h.st.store.dirty);
        h.st.store.dirty = false;
        h.idle(3);
        assert!(!h.st.store.dirty, "no further writes without edits");

        // Enter in the title finishes editing (no newline inserted).
        h.key(Key::Enter, Modifiers::NONE);
        h.idle(2);
        assert!(!h.st.store.task(ids[2]).unwrap().title.contains('\n'));
        assert!(h.ctx.memory(|m| m.focused()).is_none());

        // Subtasks: Enter adds and keeps focus for the next one.
        h.focus("tempo.detail.sub_add");
        h.type_text("First step");
        h.key(Key::Enter, Modifiers::NONE);
        h.type_text("Second step");
        h.key(Key::Enter, Modifiers::NONE);
        h.idle(1);
        let subs: Vec<String> = h.st.store.task(ids[2]).unwrap().subtasks.iter().map(|s| s.title.clone()).collect();
        assert_eq!(subs, vec!["First step", "Second step"]);

        // Tags: comma separated, normalised, no duplicates.
        h.ctx.memory_mut(|m| m.stop_text_input());
        h.focus("tempo.detail.tag_input");
        h.type_text("#School, fun, school");
        h.key(Key::Enter, Modifiers::NONE);
        h.idle(1);
        assert_eq!(h.st.store.task(ids[2]).unwrap().tags, vec!["School", "fun"]);

        // Clearing the title restores the previous one on blur.
        h.ctx.memory_mut(|m| m.stop_text_input());
        let old = h.st.store.task(ids[2]).unwrap().title.clone();
        h.focus("tempo.detail.title");
        h.key(Key::A, Modifiers::COMMAND);
        h.key(Key::Backspace, Modifiers::NONE);
        // The empty draft can be cancelled even if autosave runs mid-edit.
        assert_eq!(h.st.store.task(ids[2]).unwrap().title, old);
        h.key(Key::Enter, Modifiers::NONE);
        h.idle(2);
        assert_eq!(h.st.store.task(ids[2]).unwrap().title, old);

        // Switching tasks drops the old editor state; the task can vanish safely.
        h.st.selected_task = Some(ids[0]);
        h.idle(2);
        h.st.store.delete_task(ids[0]);
        h.idle(2);
        assert_eq!(h.st.selected_task, None);
    }

    #[test]
    fn thousands_of_tasks_render_quickly() {
        let mut h = Harness::new();
        let _ = populate(&mut h.st, 5000);
        h.st.selection = Selection::Smart(Smart::All);
        h.st.settings.show_completed = true;
        h.idle(3);
        let start = std::time::Instant::now();
        for i in 0..20 {
            h.move_to(pos2(300.0, 100.0 + i as f32 * 20.0));
        }
        let per_frame = start.elapsed() / 20;
        eprintln!("list view, 5000 tasks: {per_frame:?} per frame (debug build)");
        // Generous bound for unoptimised debug builds on slow CI machines.
        assert!(per_frame < std::time::Duration::from_millis(250), "{per_frame:?}");
    }
}
