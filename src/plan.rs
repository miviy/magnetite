//! The plan: which tasks you mean to do on which day (Tasks > Plan).
//!
//! The plan only points at tasks by id. A planned task stays the one task in
//! its own list, with its own due date: completing or editing it anywhere is
//! the same task everywhere, and taking it off the plan changes nothing else.
//! It is kept in `Tasks/plan.json` (`Storage::plan_path`), one line per day:
//!
//! ```text
//! {
//!   "days": {
//!     "2026-12-14": [{"task":12},{"task":7,"seen":3,"repeats":true}],
//!     "2026-12-15": [{"task":40}]
//!   }
//! }
//! ```
//!
//! A task is on at most one day at a time (its *entry*). A repeating task is
//! the exception: completing it moves it on to its next date instead of
//! marking it done, so the day it was done on keeps a *record* of that
//! (`seen`, the task's completion count when it was planned, is now lower;
//! `repeats` keeps the record if the task stops repeating), and the task can
//! be planned again on another day. A record and the task's next entry never
//! share a day.

use std::collections::{BTreeMap, HashMap};

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::model::{Id, Task, TaskStore};

/// How much the Plan view shows at once (`Settings::plan_span`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Span {
    #[default]
    Day,
    Week,
    Month,
}

impl Span {
    pub const ALL: [Span; 3] = [Span::Day, Span::Week, Span::Month];

    pub fn id(self) -> &'static str {
        match self {
            Span::Day => "day",
            Span::Week => "week",
            Span::Month => "month",
        }
    }

    /// An unknown or missing id (a hand edit, a newer version) means Day.
    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|s| s.id() == id).unwrap_or_default()
    }

    pub fn label(self) -> &'static str {
        match self {
            Span::Day => "Day",
            Span::Week => "Week",
            Span::Month => "Month",
        }
    }
}

/// One task planned on one day.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub task: Id,
    /// The task's `completions` when it was planned. A repeating task
    /// completed since then was done on this day, though it moved on.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub seen: u32,
    /// The task repeated when it was planned here, so a completion since
    /// then stays this day's record even if it stops repeating.
    #[serde(default, skip_serializing_if = "is_false")]
    pub repeats: bool,
    /// Original ordinal while earlier tasks are archived. Only gaps need
    /// storage. This keeps separate archive operations in the same order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    slot: Option<usize>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl Entry {
    fn new(t: &Task) -> Self {
        Self { task: t.id, seen: t.completions, repeats: t.recurrence.is_some(), slot: None }
    }

    pub(crate) fn archive_position(mut self, index: usize) -> (usize, Self) {
        (self.slot.take().unwrap_or(index), self)
    }
}

/// Is this a repeating task's record of a day it was done on? Records stay
/// where they are when the task is planned again.
pub fn is_record(e: &Entry, t: &Task) -> bool {
    (e.repeats || t.recurrence.is_some()) && t.completions > e.seen
}

/// Is the planned task done, as far as this day is concerned?
pub fn is_done(e: &Entry, t: &Task) -> bool {
    t.is_done() || is_record(e, t)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    /// Each day's tasks, in the order the day shows them. No day is empty.
    #[serde(default)]
    days: BTreeMap<NaiveDate, Vec<Entry>>,
    /// Set by every change; cleared by the storage layer after a save.
    #[serde(skip)]
    pub dirty: bool,
}

impl Plan {
    /// What is planned on `day`, in order.
    pub fn day(&self, day: NaiveDate) -> &[Entry] {
        self.days.get(&day).map_or(&[], Vec::as_slice)
    }

    /// Restore in ascending position order. A retry after saving the plan
    /// but before removing the archive record must not duplicate entries.
    pub fn restore_positions(&mut self, store: &TaskStore, positions: &mut [(NaiveDate, usize, Entry)]) {
        if positions.is_empty() { return; }
        let tasks = index(store);
        // Someone may have replanned the restored task before retrying cleanup.
        let mut open: std::collections::HashSet<_> = self.days.values().flatten()
            .filter(|e| tasks.get(&e.task).is_some_and(|t| !is_record(e, t))).map(|e| e.task).collect();
        positions.sort_by_key(|(day, index, _)| (*day, *index));
        for group in positions.chunk_by(|a, b| a.0 == b.0) {
            let entries = self.days.entry(group[0].0).or_default();
            let mut ids: std::collections::HashSet<_> = entries.iter().map(|e| e.task).collect();
            let mut merged = Vec::with_capacity(entries.len() + group.len());
            let mut existing = entries.drain(..).enumerate().map(|(i,e)| e.archive_position(i)).peekable();
            // Each saved position already includes gaps from earlier batches.
            // A task left in both stores after a crash still occupies one slot.
            let mut push = |index: usize, mut e: Entry| {
                e.slot = (index > merged.len()).then_some(index);
                merged.push(e);
            };
            for &(_, index, entry) in group {
                let Some(task) = tasks.get(&entry.task) else { continue };
                if ids.insert(entry.task) && (is_record(&entry, task) || open.insert(entry.task)) {
                    while let Some((i, e)) = existing.next_if(|(i,_)| *i < index) {
                        push(i, e);
                    }
                    push(index, entry);
                    self.dirty = true;
                }
            }
            for (i, e) in existing { push(i, e); }
            *entries = merged;
            if entries.is_empty() { self.days.remove(&group[0].0); }
        }
    }

    /// Every planned day, in date order.
    pub fn days(&self) -> impl Iterator<Item = (NaiveDate, &[Entry])> {
        self.days.iter().map(|(d, v)| (*d, v.as_slice()))
    }

    /// The day each task is planned on and not yet done there (one at most).
    pub fn open_days(&self, store: &TaskStore) -> HashMap<Id, NaiveDate> {
        let tasks = index(store);
        let mut out = HashMap::new();
        for (day, entries) in &self.days {
            for e in entries {
                if tasks.get(&e.task).is_some_and(|t| !is_done(e, t)) {
                    out.insert(e.task, *day);
                }
            }
        }
        out
    }

    /// The day `t` is planned on and not done there yet.
    pub fn open_day(&self, t: &Task) -> Option<NaiveDate> {
        self.days.iter().rev().find(|(_, v)| v.iter().any(|e| e.task == t.id && !is_done(e, t))).map(|(d, _)| *d)
    }

    /// Is `t` on `day` as a record of a day it was done on? It can't be
    /// planned there again (its record would go): see [`reopen`](Self::reopen).
    pub fn done_on(&self, t: &Task, day: NaiveDate) -> bool {
        self.day(day).iter().any(|e| e.task == t.id && is_record(e, t))
    }

    /// Plan `t` on `day`, before the entry of `before` when it is there (else
    /// last). Wherever else it was planned and not done, it moves here.
    /// Returns false when nothing changed, or when `t` was done on `day`.
    pub fn plan(&mut self, t: &Task, day: NaiveDate, before: Option<Id>) -> bool {
        let entry = Entry::new(t);
        if (self.day(day).iter().any(|e| Entry { slot: None, ..*e } == entry) && before.is_none()) || self.done_on(t, day) {
            return false;
        }
        self.remove_where(|d, e| e.task == t.id && (d == day || !is_record(e, t)));
        self.insert(day, entry, before);
        true
    }

    /// Move the entry of `t` on `from` to `to` (before `before`, else last),
    /// keeping what it says: a record of a day the task was done on stays
    /// one. Returns false when `t` isn't planned on `from`, or when `to`
    /// already holds another entry of it (a record and the next occurrence
    /// never replace each other).
    pub fn move_entry(&mut self, t: &Task, from: NaiveDate, to: NaiveDate, before: Option<Id>) -> bool {
        let Some(entry) = self.day(from).iter().find(|e| e.task == t.id).copied() else { return false };
        if before == Some(t.id) {
            return false;
        }
        if from == to {
            let Some(v) = self.days.get_mut(&from) else { return false };
            let mut next: Vec<Entry> = v.iter().copied().filter(|e| e.task != t.id).collect();
            let at = before.and_then(|b| next.iter().position(|e| e.task == b)).unwrap_or(next.len());
            next.insert(at, entry);
            if next == *v {
                return false;
            }
            // The gaps belong to the day, not the moved task.
            for (e, previous) in next.iter_mut().zip(v.iter()) { e.slot = previous.slot; }
            *v = next;
            self.dirty = true;
            return true;
        }
        if self.day(to).iter().any(|e| e.task == t.id) {
            return false;
        }
        let open = !is_record(&entry, t);
        // Its place on `from`; moving the one that isn't done also takes it
        // off every other day.
        self.remove_where(|d, e| e.task == t.id && (d == from || (open && !is_record(e, t))));
        self.insert(to, entry, before);
        true
    }

    /// Take `task` off `day`.
    pub fn unplan(&mut self, task: Id, day: NaiveDate) -> bool {
        self.remove_where(|d, e| d == day && e.task == task)
    }

    /// Take `t` off the plan, except the records of days it was done on.
    pub fn unplan_task(&mut self, t: &Task) -> bool {
        self.remove_where(|_, e| e.task == t.id && !is_record(e, t))
    }

    /// The record of a repeating task done on `day` stands for its next
    /// occurrence instead (completed by mistake): it is open again here and
    /// leaves any other day.
    pub fn reopen(&mut self, t: &Task, day: NaiveDate) -> bool {
        if !self.day(day).iter().any(|e| e.task == t.id && is_record(e, t)) {
            return false;
        }
        self.remove_where(|d, e| e.task == t.id && d != day && !is_record(e, t));
        if let Some(e) = self.days.get_mut(&day).and_then(|v| v.iter_mut().find(|e| e.task == t.id)) {
            e.seen = t.completions;
            e.repeats |= t.recurrence.is_some();
        }
        self.dirty = true;
        true
    }

    /// Tasks planned before `today` and not done: oldest day first, each
    /// day in its order.
    pub fn carried(&self, today: NaiveDate, store: &TaskStore) -> Vec<(NaiveDate, Id)> {
        let tasks = index(store);
        self.days
            .range(..today)
            .flat_map(|(d, v)| v.iter().map(move |e| (*d, e)))
            .filter(|(_, e)| tasks.get(&e.task).is_some_and(|t| !is_done(e, t)))
            .map(|(d, e)| (d, e.task))
            .collect()
    }

    /// Move everything [`carried`](Self::carried) to `today`, after what is
    /// planned there. Returns how many moved.
    pub fn carry_to(&mut self, today: NaiveDate, store: &TaskStore) -> usize {
        let carried = self.carried(today, store);
        let mut moved = 0;
        for (day, id) in &carried {
            if let Some(t) = store.task(*id) {
                if self.move_entry(t, *day, today, None) {
                    moved += 1;
                }
            }
        }
        moved
    }

    /// Drop what doesn't point at a task in `store` (deleted, archived), an
    /// entry twice on one day, and a second open entry of one task (the
    /// latest day wins). For a plan just read from disk, next to a task store
    /// that loaded: a store that couldn't be read would empty the plan. The
    /// tasks in the trash (`trashed`) keep their entries, to be restored to.
    pub fn prune(&mut self, store: &TaskStore, trashed: &std::collections::HashSet<Id>) -> bool {
        let tasks = index(store);
        // The day of each task's one entry that isn't a record: the latest.
        let mut latest: HashMap<Id, NaiveDate> = HashMap::new();
        for (day, entries) in &self.days {
            for e in entries {
                if tasks.get(&e.task).is_some_and(|t| !is_record(e, t)) {
                    latest.insert(e.task, *day);
                }
            }
        }
        let before = self.days.values().map(Vec::len).sum::<usize>();
        for (day, entries) in &mut self.days {
            let mut seen_here = std::collections::HashSet::new();
            let mut index = 0;
            entries.retain_mut(|e| {
                let slot = e.slot.unwrap_or(index);
                index += 1;
                let keep = match tasks.get(&e.task) {
                    Some(t) => is_record(e, t) || latest.get(&e.task) == Some(day),
                    None => trashed.contains(&e.task),
                };
                if !keep { return false; }
                // Preserve the slots to the right of an archived item, even
                // if the next archive happens after restarting Magnetite.
                if slot > seen_here.len() { e.slot = Some(slot); }
                seen_here.insert(e.task)
            });
        }
        self.days.retain(|_, v| !v.is_empty());
        let changed = self.days.values().map(Vec::len).sum::<usize>() != before;
        self.dirty |= changed;
        changed
    }

    /// The plan as written to `plan.json`: one line per day, oldest first.
    pub fn to_json(&self) -> serde_json::Result<String> {
        let mut out = String::from("{\n  \"days\": {");
        for (i, (day, entries)) in self.days.iter().enumerate() {
            out.push_str(if i == 0 { "\n    " } else { ",\n    " });
            out.push_str(&serde_json::to_string(&day.to_string())?);
            out.push_str(": ");
            out.push_str(&serde_json::to_string(entries)?);
        }
        out.push_str(if self.days.is_empty() { "}\n}\n" } else { "\n  }\n}\n" });
        Ok(out)
    }

    fn insert(&mut self, day: NaiveDate, entry: Entry, before: Option<Id>) {
        let v = self.days.entry(day).or_default();
        let at = before.and_then(|b| v.iter().position(|e| e.task == b)).unwrap_or(v.len());
        // Keep the preceding gaps when adding or moving a task to this day.
        let slot = v.get(at).and_then(|e| e.slot)
            .or_else(|| at.checked_sub(1).and_then(|i| v[i].slot).map(|i| i.saturating_add(1)));
        for e in &mut v[at..] {
            if let Some(i) = &mut e.slot { *i = i.saturating_add(1); }
        }
        v.insert(at, Entry { slot, ..entry });
        self.dirty = true;
    }

    fn remove_where(&mut self, mut gone: impl FnMut(NaiveDate, &Entry) -> bool) -> bool {
        let mut removed = false;
        for (day, entries) in &mut self.days {
            let n = entries.len();
            entries.retain(|e| !gone(*day, e));
            removed |= entries.len() != n;
        }
        if removed {
            self.days.retain(|_, v| !v.is_empty());
            self.dirty = true;
        }
        removed
    }
}

fn index(store: &TaskStore) -> HashMap<Id, &Task> {
    store.tasks.iter().map(|t| (t.id, t)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{RecurUnit, Recurrence, Status};

    fn day(n: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, n).unwrap()
    }

    fn store(titles: &[&str]) -> (TaskStore, Vec<Id>) {
        let mut s = TaskStore::with_defaults();
        let inbox = s.inbox_id();
        let ids = titles.iter().map(|t| s.add_task(inbox, t)).collect();
        (s, ids)
    }

    fn ids(plan: &Plan, d: NaiveDate) -> Vec<Id> {
        plan.day(d).iter().map(|e| e.task).collect()
    }

    #[test]
    fn a_task_is_planned_on_one_day_and_moves_when_planned_again() {
        let (s, t) = store(&["Essay", "Lab", "Read"]);
        let mut p = Plan::default();
        assert!(p.plan(s.task(t[0]).unwrap(), day(14), None));
        assert!(p.plan(s.task(t[1]).unwrap(), day(14), None));
        assert!(p.plan(s.task(t[2]).unwrap(), day(14), Some(t[1])));
        assert_eq!(ids(&p, day(14)), [t[0], t[2], t[1]]);
        assert!(p.dirty);
        assert!(!p.plan(s.task(t[0]).unwrap(), day(14), None), "already there");
        assert!(p.plan(s.task(t[0]).unwrap(), day(15), None));
        assert_eq!(ids(&p, day(14)), [t[2], t[1]]);
        assert_eq!(ids(&p, day(15)), [t[0]]);
        assert_eq!(p.open_day(s.task(t[0]).unwrap()), Some(day(15)));
        // Planning only points at the task: nothing about it changes.
        assert_eq!(s.task(t[0]).unwrap().due, None);
    }

    #[test]
    fn entries_reorder_within_a_day_and_move_between_days() {
        let (s, t) = store(&["A", "B", "C"]);
        let mut p = Plan::default();
        for id in &t {
            p.plan(s.task(*id).unwrap(), day(14), None);
        }
        assert!(p.move_entry(s.task(t[2]).unwrap(), day(14), day(14), Some(t[0])));
        assert_eq!(ids(&p, day(14)), [t[2], t[0], t[1]]);
        assert!(!p.move_entry(s.task(t[2]).unwrap(), day(14), day(14), Some(t[0])), "dropped where it was");
        assert!(!p.move_entry(s.task(t[0]).unwrap(), day(14), day(14), Some(t[0])), "dropped on itself");
        assert!(p.move_entry(s.task(t[1]).unwrap(), day(14), day(16), None));
        assert_eq!(ids(&p, day(16)), [t[1]]);
        assert!(!p.move_entry(s.task(t[1]).unwrap(), day(14), day(16), None), "not on that day any more");
        assert!(p.unplan(t[1], day(16)));
        assert!(p.day(day(16)).is_empty());
        assert!(p.days().all(|(_, v)| !v.is_empty()), "no empty days are kept");
    }

    #[test]
    fn completing_a_planned_task_marks_it_done_where_it_is() {
        let (mut s, t) = store(&["Essay"]);
        let mut p = Plan::default();
        p.plan(s.task(t[0]).unwrap(), day(14), None);
        s.set_status(t[0], Status::Done);
        let task = s.task(t[0]).unwrap();
        assert!(is_done(&p.day(day(14))[0], task));
        assert_eq!(p.open_day(task), None);
        assert!(p.open_days(&s).is_empty());
        // Planned again (it was ticked by mistake, say): it moves.
        s.set_status(t[0], Status::Todo);
        p.plan(s.task(t[0]).unwrap(), day(15), None);
        assert!(p.day(day(14)).is_empty());
    }

    #[test]
    fn a_repeating_task_keeps_the_day_it_was_done_and_can_be_planned_again() {
        let (mut s, t) = store(&["Gym"]);
        if let Some(task) = s.task_mut(t[0]) {
            task.due = Some(day(14));
            task.recurrence = Some(Recurrence::simple(1, RecurUnit::Day));
        }
        let mut p = Plan::default();
        p.plan(s.task(t[0]).unwrap(), day(14), None);
        assert!(s.set_status(t[0], Status::Done), "rolls on to its next date");
        let gym = s.task(t[0]).unwrap().clone();
        assert!(!gym.is_done());
        assert!(is_done(&p.day(day(14))[0], &gym), "done on the 14th");
        assert_eq!(p.open_day(&gym), None);
        // Tomorrow's occurrence goes on tomorrow; the 14th keeps its record.
        p.plan(&gym, day(15), None);
        assert_eq!(ids(&p, day(14)), [t[0]]);
        assert_eq!(ids(&p, day(15)), [t[0]]);
        assert_eq!(p.open_day(&gym), Some(day(15)));
        // Taking it off the plan leaves the record.
        assert!(p.unplan_task(&gym));
        assert_eq!(ids(&p, day(14)), [t[0]]);
        assert!(p.day(day(15)).is_empty());
        // Unticked on the 14th: open there again, and nowhere else.
        p.plan(&gym, day(16), None);
        assert!(p.reopen(&gym, day(14)));
        assert!(!is_done(&p.day(day(14))[0], &gym));
        assert!(p.day(day(16)).is_empty());
        assert!(!p.reopen(&gym, day(14)), "only a record can be reopened");
    }

    #[test]
    fn a_record_is_never_replaced_by_the_next_occurrence() {
        let (mut s, t) = store(&["Gym"]);
        if let Some(task) = s.task_mut(t[0]) {
            task.due = Some(day(14));
            task.recurrence = Some(Recurrence::simple(1, RecurUnit::Day));
        }
        let mut p = Plan::default();
        p.plan(s.task(t[0]).unwrap(), day(14), None);
        s.set_status(t[0], Status::Done);
        let gym = s.task(t[0]).unwrap().clone();
        // Planned again on the day it was done: refused, the record stays.
        assert!(p.done_on(&gym, day(14)));
        assert!(!p.plan(&gym, day(14), None));
        assert!(is_done(&p.day(day(14))[0], &gym));
        // The next occurrence and the record don't move onto each other.
        assert!(p.plan(&gym, day(15), None));
        assert!(!p.move_entry(&gym, day(15), day(14), None));
        assert!(!p.move_entry(&gym, day(14), day(15), None));
        assert_eq!((ids(&p, day(14)), ids(&p, day(15))), (vec![t[0]], vec![t[0]]));
        assert!(is_done(&p.day(day(14))[0], &gym) && !is_done(&p.day(day(15))[0], &gym));
        // The record can move to a free day.
        assert!(p.move_entry(&gym, day(14), day(13), None));
        assert!(is_done(&p.day(day(13))[0], &gym));
    }

    #[test]
    fn a_record_stays_one_when_the_task_stops_repeating() {
        let (mut s, t) = store(&["Gym"]);
        if let Some(task) = s.task_mut(t[0]) {
            task.due = Some(day(14));
            task.recurrence = Some(Recurrence::simple(1, RecurUnit::Day));
        }
        let mut p = Plan::default();
        p.plan(s.task(t[0]).unwrap(), day(14), None);
        s.set_status(t[0], Status::Done);
        p.plan(&s.task(t[0]).unwrap().clone(), day(15), None);
        s.task_mut(t[0]).unwrap().recurrence = None;
        let gym = s.task(t[0]).unwrap().clone();
        assert!(is_done(&p.day(day(14))[0], &gym), "still done on the 14th");
        assert!(!is_done(&p.day(day(15))[0], &gym));
        assert!(!p.prune(&s, &Default::default()), "and kept");
        // A task that never repeated is open again when unticked.
        let (mut s, t) = store(&["Essay"]);
        let mut p = Plan::default();
        p.plan(s.task(t[0]).unwrap(), day(14), None);
        s.set_status(t[0], Status::Done);
        s.set_status(t[0], Status::Todo);
        assert!(!is_done(&p.day(day(14))[0], s.task(t[0]).unwrap()));
    }

    #[test]
    fn unfinished_days_carry_over_to_today_in_order() {
        let (mut s, t) = store(&["A", "B", "C", "D"]);
        let mut p = Plan::default();
        p.plan(s.task(t[0]).unwrap(), day(11), None);
        p.plan(s.task(t[1]).unwrap(), day(12), None);
        p.plan(s.task(t[2]).unwrap(), day(12), None);
        p.plan(s.task(t[3]).unwrap(), day(13), None);
        s.set_status(t[2], Status::Done);
        assert_eq!(p.carried(day(13), &s), [(day(11), t[0]), (day(12), t[1])]);
        assert_eq!(p.carry_to(day(13), &s), 2);
        assert_eq!(ids(&p, day(13)), [t[3], t[0], t[1]]);
        assert_eq!(ids(&p, day(12)), [t[2]], "done stays where it was done");
        assert!(p.carried(day(13), &s).is_empty());
    }

    #[test]
    fn pruning_drops_deleted_tasks_duplicates_and_second_open_entries() {
        let (mut s, t) = store(&["A", "B"]);
        let json = format!(
            r#"{{"days":{{"2026-12-12":[{{"task":{a}}},{{"task":999}}],"2026-12-13":[{{"task":{b}}},{{"task":{b}}},{{"task":{a}}}],"2026-12-14":[]}}}}"#,
            a = t[0],
            b = t[1]
        );
        let mut p: Plan = serde_json::from_str(&json).unwrap();
        assert!(p.prune(&s, &Default::default()));
        assert!(p.dirty);
        assert!(p.day(day(12)).is_empty(), "the missing task and A's older open entry go");
        assert_eq!(ids(&p, day(13)), [t[1], t[0]]);
        assert_eq!(p.days().count(), 1);
        p.dirty = false;
        assert!(!p.prune(&s, &Default::default()), "nothing more to drop");
        assert!(!p.dirty);
        s.delete_task(t[1]);
        // In the trash, it keeps its entry, and those after a gap their slot.
        let mut gap = p.clone();
        gap.days.values_mut().next().unwrap().insert(0, Entry { task: 999, seen: 0, repeats: false, slot: None });
        assert!(gap.prune(&s, &[t[1]].into()));
        assert_eq!(gap.day(day(13)).iter().map(|e| (e.task, e.slot)).collect::<Vec<_>>(), [(t[1], Some(1)), (t[0], Some(2))]);
        assert!(p.prune(&s, &Default::default()));
        assert_eq!(ids(&p, day(13)), [t[0]]);
    }

    #[test]
    fn the_file_is_one_readable_line_per_day_and_reads_back() {
        let (s, t) = store(&["A", "B"]);
        let mut p = Plan::default();
        assert_eq!(p.to_json().unwrap(), "{\n  \"days\": {}\n}\n");
        assert_eq!(serde_json::from_str::<Plan>(&p.to_json().unwrap()).unwrap(), p);
        p.plan(s.task(t[0]).unwrap(), day(14), None);
        p.plan(s.task(t[1]).unwrap(), day(15), None);
        if let Some(e) = p.days.get_mut(&day(15)).and_then(|v| v.first_mut()) {
            e.seen = 3;
        }
        let text = p.to_json().unwrap();
        let expected = format!(
            "{{\n  \"days\": {{\n    \"2026-12-14\": [{{\"task\":{a}}}],\n    \"2026-12-15\": [{{\"task\":{b},\"seen\":3}}]\n  }}\n}}\n",
            a = t[0],
            b = t[1]
        );
        assert_eq!(text, expected);
        let mut back: Plan = serde_json::from_str(&text).unwrap();
        back.dirty = p.dirty;
        assert_eq!(back, p);
    }

    #[test]
    fn span_ids_fall_back_to_day() {
        for s in Span::ALL {
            assert_eq!(Span::from_id(s.id()), s);
        }
        assert_eq!(Span::from_id(""), Span::Day);
        assert_eq!(Span::from_id("year"), Span::Day);
    }
}
