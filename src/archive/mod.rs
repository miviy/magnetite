//! Local archive. The browser caches only labels and identities. Load full
//! records again when acting, and commit the destination before removing
//! anything from the source. A failed batch never rolls back unrelated kinds.
use std::collections::{HashMap, HashSet};
use std::io;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::events::{Calendar, Event};
use crate::model::{Folder, Id, List, Status, Task, TaskFolder, TaskStore};
use crate::plan::{Entry, Plan};
use crate::state::AppState;
use crate::storage::{record_bytes, record_fingerprint, Storage};

mod notes;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind { Lists, Tasks, Calendars, Events, Notes }

impl Kind {
    // Restore parents before separately archived children.
    pub const ALL: [Self; 5] = [Self::Lists, Self::Tasks, Self::Calendars, Self::Events, Self::Notes];

    pub fn label(self) -> &'static str {
        match self {
            Self::Lists => "Lists",
            Self::Tasks => "Tasks",
            Self::Calendars => "Calendars",
            Self::Events => "Events",
            Self::Notes => "Notes",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Active(Kind, Id),
    Record(Kind, usize, u64),
    Note(String, u64),
}

impl Key {
    pub fn note(store: &crate::notes::store::NoteStore, rel: &str) -> io::Result<Self> {
        let meta = std::fs::symlink_metadata(store.abs(rel)?)?;
        if !meta.is_file() { return Err(stale()); }
        Ok(Self::Note(rel.to_owned(), crate::notes::store::file_identity(&meta)))
    }

    pub fn kind(&self) -> Kind {
        match self {
            Self::Active(k, _) | Self::Record(k, ..) => *k,
            Self::Note(..) => Kind::Notes,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Row {
    pub key: Key,
    pub title: String,
    pub detail: String,
    pub created: Option<NaiveDate>,
    pub parent: Option<Id>,
    pub reopen: bool,
}

impl Row {
    fn new(key: Key, title: &str, detail: String, created: Option<NaiveDate>) -> Self {
        Self { key, title: title.into(), detail, created, parent: None, reopen: false }
    }
}

#[derive(Default, Clone)]
pub struct Report {
    pub moved: usize,
    pub warnings: Vec<String>,
}

impl Report {
    fn warn(&mut self, message: impl Into<String>) {
        if self.warnings.len() < 5 { self.warnings.push(message.into()); }
        else if self.warnings.len() == 5 { self.warnings.push("More items need attention. Refresh and retry.".into()); }
    }

    pub fn summary(&self, restore: bool) -> String {
        let verb = if restore { "Restored" } else { "Archived" };
        format!("{verb} {} item{}.", self.moved, if self.moved == 1 { "" } else { "s" })
    }
}

type Position = (NaiveDate, usize, Entry);

#[derive(Serialize, Deserialize)]
pub(crate) struct SavedTask {
    // Old completed-task records are still valid and the history compactor
    // can still stream them as ordinary tasks.
    #[serde(flatten)]
    pub task: Task,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    original_list: Option<List>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    original_folder: Option<Folder>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    positions: Vec<Position>,
}

impl SavedTask {
    pub(crate) fn clear_plan(&mut self) { self.positions.clear(); }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SavedList {
    list: List,
    folder: Option<Folder>,
    pub tasks: Vec<SavedTask>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SavedCalendar {
    calendar: Calendar,
    default: bool,
    pub events: Vec<Event>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SavedEvent {
    pub event: Event,
    original_calendar: Calendar,
}

enum Record {
    Task(SavedTask),
    List(SavedList),
    Calendar(SavedCalendar),
    Event(SavedEvent),
}

impl Record {
    fn read(kind: Kind, bytes: &[u8]) -> serde_json::Result<Self> {
        Ok(match kind {
            Kind::Tasks => Self::Task(serde_json::from_slice(bytes)?),
            Kind::Lists => Self::List(serde_json::from_slice(bytes)?),
            Kind::Events => Self::Event(serde_json::from_slice(bytes)?),
            Kind::Calendars => Self::Calendar(serde_json::from_slice(bytes)?),
            Kind::Notes => unreachable!(),
        })
    }

    fn row(&self, key: Key, store: &TaskStore) -> Row {
        match self {
            Self::Task(s) => {
                let t = &s.task;
                let name = store.list(t.list).or(s.original_list.as_ref()).map_or("Missing list", |l| &l.name);
                let mut row = Row::new(key, &t.title, name.into(), Some(t.created.date()));
                row.reopen = t.status == Status::Done;
                row
            }
            Self::List(s) => Row::new(key, &s.list.name, count_label(s.tasks.len(), "task"), s.list.created.map(|d| d.date())),
            Self::Event(s) => Row::new(key, &s.event.title, event_label(&s.event, &s.original_calendar), s.event.created.map(|d| d.date())),
            Self::Calendar(s) => calendar_row(key, &s.calendar, s.events.len()),
        }
    }
}

fn count_label(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

fn calendar_row(key: Key, c: &Calendar, count: usize) -> Row {
    let prefix = if c.read_only() { "Subscription · " } else { "" };
    Row::new(key, &c.name, format!("{prefix}{}", count_label(count, "event")), c.created.map(|d| d.date()))
}

fn event_label(e: &Event, c: &Calendar) -> String {
    let series = if e.repeat.is_some() { " · series" } else { "" };
    format!("{} · {}{series}", c.name, e.start.date())
}

pub fn prepare(storage: &Storage) -> io::Result<()> {
    for kind in Kind::ALL { storage.archive_dir(kind.label(), true)?; }
    storage.archive_log("Tasks", true)?;
    Ok(())
}

pub fn browse(st: &AppState, archived: bool) -> (Vec<Row>, Report) {
    let mut rows = Vec::new();
    let mut report = Report::default();
    if archived {
        for kind in Kind::ALL {
            if kind == Kind::Notes { continue; }
            let mut index = 0;
            let result = st.storage.archive_lines(kind.label(), |line| {
                index += 1;
                match Record::read(kind, line) {
                    Ok(item) => rows.push(item.row(Key::Record(kind, index, record_fingerprint(line)), &st.store)),
                    Err(_) => report.warn(format!("{} line {index} could not be read. The original was kept.", kind.label())),
                }
                Ok(())
            });
            if let Err(e) = result { report.warn(format!("{}: {e}", kind.label())); }
        }
        rows.reverse();
    } else {
        let mut counts = HashMap::<Id, usize>::new();
        let lists: HashMap<_, _> = st.store.lists.iter().map(|l| (l.id, l)).collect();
        for t in &st.store.tasks {
            *counts.entry(t.list).or_default() += 1;
            let name = lists.get(&t.list).map_or("Missing list", |l| &l.name);
            let mut row = Row::new(Key::Active(Kind::Tasks, t.id), &t.title, name.into(), Some(t.created.date()));
            row.parent = Some(t.list);
            rows.push(row);
        }
        for l in &st.store.lists {
            let n = counts.get(&l.id).copied().unwrap_or(0);
            if n == 0 && Some(l) == st.store.archive_placeholder.as_ref() { continue; }
            rows.push(Row::new(Key::Active(Kind::Lists, l.id), &l.name, count_label(n, "task"), l.created.map(|d| d.date())));
        }
        counts.clear();
        let calendars: HashMap<_, _> = st.events.calendars.iter().map(|c| (c.id, c)).collect();
        for e in &st.events.events {
            *counts.entry(e.calendar).or_default() += 1;
            let Some(c) = calendars.get(&e.calendar).filter(|c| !c.read_only()) else { continue };
            let mut row = Row::new(Key::Active(Kind::Events, e.id), &e.title, event_label(e, c), e.created.map(|d| d.date()));
            row.parent = Some(c.id);
            rows.push(row);
        }
        for c in &st.events.calendars {
            let n = counts.get(&c.id).copied().unwrap_or(0);
            if n == 0 && Some(c) == st.events.archive_placeholder.as_ref() { continue; }
            rows.push(calendar_row(Key::Active(Kind::Calendars, c.id), c, n));
        }
    }
    if let Err(e) = notes::browse(st, archived, &mut rows) { report.warn(format!("Notes: {e}")); }
    (rows, report)
}

pub fn run(st: &mut AppState, keys: &[Key], restore: bool, reopen: bool) -> Report {
    let mut report = Report::default();
    // Across types, archive children first so each appears under its own
    // type. A parent selected alone travels with its remaining contents.
    let order = if restore { Kind::ALL } else { [Kind::Tasks, Kind::Lists, Kind::Events, Kind::Calendars, Kind::Notes] };
    let mut failed = HashSet::new();
    for kind in order {
        if !restore && ((kind == Kind::Lists && failed.contains(&Kind::Tasks))
            || (kind == Kind::Calendars && failed.contains(&Kind::Events))) {
            continue;
        }
        let selected: Vec<_> = keys.iter().filter(|k| k.kind() == kind).collect();
        if selected.is_empty() { continue; }
        if kind == Kind::Notes {
            notes::move_notes(st, &selected, restore, &mut report);
            continue;
        }
        let result = if restore {
            restore_records(st, kind, &selected, reopen, &mut report)
        } else {
            let ids: HashSet<_> = selected.iter().filter_map(|k| match k { Key::Active(_, id) => Some(*id), _ => None }).collect();
            archive_records(st, kind, &ids, &mut report)
        };
        match result {
            Ok(n) => report.moved += n,
            Err(e) => {
                failed.insert(kind);
                report.warn(format!("{}: {e}", kind.label()));
            }
        }
    }
    st.validate_selection();
    st.pomodoro.task = st.pomodoro.task.filter(|&id| st.store.task(id).is_some());
    st.pomodoro.last_task = st.pomodoro.last_task.filter(|&id| st.store.task(id).is_some());
    st.reminder_alerts.retain(|&id| st.store.task(id).is_some());
    st.event_alerts.retain(|&(id, _)| st.events.event(id).is_some());
    report
}

pub fn ask(st: &mut AppState, keys: Vec<Key>, message: String) {
    if keys.is_empty() { st.toast("Nothing to archive"); return; }
    st.confirm = Some(crate::state::Confirm {
        title: "Move to archive?".into(), message, confirm_label: "Archive".into(),
        action: crate::state::ConfirmAction::Archive(keys),
    });
}

pub fn quick(st: &mut AppState, keys: &[Key]) {
    let result = run(st, keys, false, false);
    if result.warnings.is_empty() {
        st.toast_ok("Archived. Restore from Settings → Archive.");
    } else {
        st.toast_err(result.warnings.join("\n"));
    }
}

fn positions(plan: &Plan) -> HashMap<Id, Vec<Position>> {
    let mut positions = HashMap::<Id, Vec<Position>>::new();
    for (day, entries) in plan.days() {
        for (i, e) in entries.iter().enumerate() {
            let (slot, entry) = e.archive_position(i);
            positions.entry(e.task).or_default().push((day, slot, entry));
        }
    }
    positions
}

fn identify_lists(store: &mut TaskStore) {
    for l in &mut store.lists {
        if l.created.is_none() && l.archive_identity.is_none() {
            l.archive_identity = chrono::Utc::now().timestamp_nanos_opt();
            store.dirty = true;
        }
    }
}

/// Persist legacy parent identities before publishing any children. Leave
/// the active store intact if either write fails.
pub fn automatic(storage: &Storage, store: &mut TaskStore, plan: &Plan, days: u32) -> io::Result<()> {
    if days == 0 { return Ok(()); }
    let now = crate::model::now();
    let eligible = TaskStore::archivable(days, now);
    if !store.tasks.iter().any(&eligible) { return Ok(()); }
    identify_lists(store);
    storage.save_tasks(store)?;
    write_tasks(storage, store, plan, store.tasks.iter().filter(|t| eligible(t)))?;
    store.take_archivable(days, now);
    Ok(())
}

fn write_tasks<'a>(storage: &Storage, store: &TaskStore, plan: &Plan, tasks: impl Iterator<Item = &'a Task>) -> io::Result<usize> {
    let mut tasks = tasks.peekable();
    if tasks.peek().is_none() { return Ok(0); }
    let mut positions = positions(plan);
    let lists: HashMap<_, _> = store.lists.iter().map(|l| (l.id, l)).collect();
    let mut records = Vec::new();
    for t in tasks {
        let list = lists.get(&t.list).copied();
        let folder = list.and_then(|l| l.folder).and_then(|id| store.folder(id));
        records.push(serde_json::to_vec(&SavedTask {
            task: t.clone(), original_list: list.cloned(), original_folder: folder.cloned(),
            positions: positions.remove(&t.id).unwrap_or_default(),
        })?);
    }
    storage.append_records("Tasks", &records)?;
    Ok(records.len())
}

fn archive_records(st: &mut AppState, kind: Kind, ids: &HashSet<Id>, report: &mut Report) -> io::Result<usize> {
    if ids.is_empty() { return Err(stale()); }
    let mut records = Vec::new();
    if matches!(kind, Kind::Tasks | Kind::Lists) {
        identify_lists(&mut st.store);
        st.save_tasks()?;
        let mut next = st.store.clone();
        if kind == Kind::Tasks {
            if next.tasks.iter().filter(|t| ids.contains(&t.id)).count() != ids.len() { return Err(stale()); }
            write_tasks(&st.storage, &st.store, &st.plan, st.store.tasks.iter().filter(|t| ids.contains(&t.id)))?;
            next.tasks.retain(|t| !ids.contains(&t.id));
        } else {
            let mut positions = positions(&st.plan);
            let mut tasks = HashMap::<Id, Vec<SavedTask>>::new();
            for t in next.tasks.iter().filter(|t| ids.contains(&t.list)) {
                tasks.entry(t.list).or_default().push(SavedTask {
                    task: t.clone(), original_list: None, original_folder: None,
                    positions: positions.remove(&t.id).unwrap_or_default(),
                });
            }
            for l in next.lists.iter().filter(|l| ids.contains(&l.id)) {
                records.push(serde_json::to_vec(&SavedList {
                    list: l.clone(), folder: l.folder.and_then(|id| next.folder(id)).cloned(),
                    tasks: tasks.remove(&l.id).unwrap_or_default(),
                })?);
            }
            if records.len() != ids.len() { return Err(stale()); }
            st.storage.append_records(kind.label(), &records)?;
            for bytes in &records { next.pending_archive_cleanup.remove(&record_fingerprint(bytes)); }
            next.tasks.retain(|t| !ids.contains(&t.list));
            next.lists.retain(|l| !ids.contains(&l.id));
            if next.lists.is_empty() {
                next.add_list("Inbox", None);
                next.archive_placeholder = next.lists.first().cloned();
            }
        }
        next.dirty = true;
        st.storage.save_tasks(&mut next).map_err(kept_both)?;
        st.store = next;
        if let Err(e) = st.task_history.record(&st.store) {
            report.warn(format!("Tasks saved, but could not update their history: {e}"));
        }
        st.plan.prune(&st.store);
        if let Err(e) = st.storage.save_plan(&mut st.plan) {
            report.warn(format!("Archived, but could not save the updated plan: {e}"));
        }
    } else {
        for c in &mut st.events.calendars {
            if c.created.is_none() && c.archive_identity.is_none() {
                c.archive_identity = chrono::Utc::now().timestamp_nanos_opt();
                st.events.dirty = true;
            }
        }
        st.save_events()?;
        let mut next = st.events.clone();
        if kind == Kind::Calendars {
            let mut events = HashMap::<Id, Vec<Event>>::new();
            for e in next.events.iter().filter(|e| ids.contains(&e.calendar)) {
                events.entry(e.calendar).or_default().push(e.clone());
            }
            for c in next.calendars.iter().filter(|c| ids.contains(&c.id)) {
                records.push(serde_json::to_vec(&SavedCalendar {
                    calendar: c.clone(), default: c.id == next.default_calendar,
                    events: events.remove(&c.id).unwrap_or_default(),
                })?);
            }
            next.events.retain(|e| !ids.contains(&e.calendar));
            next.calendars.retain(|c| !ids.contains(&c.id));
            if !next.calendars.iter().any(|c| !c.read_only()) {
                let id = next.add_calendar("Personal", [52, 168, 83]);
                next.archive_placeholder = next.calendar(id).cloned();
            }
            next.default_calendar = next.writable_default();
        } else {
            let calendars: HashMap<_, _> = next.calendars.iter().filter(|c| !c.read_only()).map(|c| (c.id, c)).collect();
            for e in next.events.iter().filter(|e| ids.contains(&e.id)) {
                let c = calendars.get(&e.calendar).ok_or_else(|| io::Error::other("Archive the subscription as a whole."))?;
                records.push(serde_json::to_vec(&SavedEvent { event: e.clone(), original_calendar: (*c).clone() })?);
            }
            next.events.retain(|e| !ids.contains(&e.id));
        }
        if records.len() != ids.len() { return Err(stale()); }
        st.storage.append_records(kind.label(), &records)?;
        for bytes in &records { next.pending_archive_cleanup.remove(&record_fingerprint(bytes)); }
        next.dirty = true;
        st.storage.save_events(&mut next).map_err(kept_both)?;
        st.events = next;
        if let Err(e) = st.event_history.record(&st.events) {
            report.warn(format!("Calendar saved, but could not update its history: {e}"));
        }
    }
    Ok(ids.len())
}

fn stale() -> io::Error { io::Error::other("An item is no longer in this position. Refresh and try again.") }
fn kept_both(e: io::Error) -> io::Error { io::Error::other(format!("Both copies were kept. Retry after fixing the save error ({e}).")) }

fn restore_records(st: &mut AppState, kind: Kind, keys: &[&Key], reopen: bool, report: &mut Report) -> io::Result<usize> {
    let wanted: HashMap<_, _> = keys.iter().filter_map(|k| match k {
        Key::Record(_, i, hash) => Some((*i, *hash)), _ => None,
    }).collect();
    let hashes: HashSet<_> = wanted.values().copied().collect();
    let mut selected = Vec::new();
    let mut copies = HashMap::new();
    let mut index = 0;
    st.storage.archive_lines(kind.label(), |line| {
        index += 1;
        let bytes = record_bytes(line);
        if let Some(&hash) = wanted.get(&index) {
            if record_fingerprint(bytes) != hash { return Err(stale()); }
            selected.push((hash, Record::read(kind, bytes)?, bytes.to_vec()));
        }
        // Interrupted cleanup followed by another archive of the edited copy.
        if kind == Kind::Tasks {
            if let Ok(task) = serde_json::from_slice::<Task>(bytes) {
                if let Some(from) = task.restored_from.filter(|h| hashes.contains(h)) {
                    copies.insert(from, bytes.to_vec());
                }
            }
        }
        Ok(())
    })?;
    if selected.len() != keys.len() { return Err(stale()); }

    let mut remove = Vec::new();
    if matches!(kind, Kind::Tasks | Kind::Lists) {
        st.save_tasks()?;
        let mut next = st.store.clone();
        let mut plan = st.plan.clone();
        let mut positions = Vec::new();
        let mut ids: HashSet<_> = next.tasks.iter().map(|t| t.id).chain(next.lists.iter().map(|l| l.id))
            .chain(next.folders.iter().map(|f| f.id)).collect();
        let active: HashMap<_, _> = next.tasks.iter().enumerate().map(|(i,t)| (t.id, i)).collect();
        let restored: HashMap<_, _> = next.tasks.iter().enumerate().filter_map(|(i,t)| t.restored_from.map(|k| (k,i))).collect();
        for (hash, record, bytes) in selected {
            let committed = kind == Kind::Lists && next.pending_archive_cleanup.contains(&hash);
            let mut archived_list = None;
            let mut tasks = match record {
                Record::List(s) if committed => s.tasks,
                Record::List(s) => {
                    // Its folders may differ: restoring one of its tasks alone
                    // brings the list back as it was for that task. So may its
                    // own settings, changed since; the active list keeps those.
                    let same = |l: &List| *l == List { folders: l.folders.clone(), folders_collapsed: l.folders_collapsed, own: l.own, ..s.list.clone() };
                    if next.list(s.list.id).is_some_and(|l| !same(l)) || (ids.contains(&s.list.id) && next.list(s.list.id).is_none()) {
                        report.warn(format!("{} is still archived. Its list ID is already used.", s.list.name));
                        continue;
                    }
                    archived_list = Some(s.list.clone());
                    if next.list(s.list.id).is_some() {
                        for f in &s.list.folders { add_folder(&mut next, &mut ids, s.list.id, f); }
                    }
                    restore_list(&mut next, &mut ids, s.list, s.folder, report);
                    next.pending_archive_cleanup.insert(hash);
                    s.tasks
                }
                Record::Task(task) => {
                    let mut task = task;
                    let copy = copies.remove(&hash);
                    if let Some(ref copy) = copy {
                        if !reopen || hashes.contains(&record_fingerprint(copy)) {
                            remove.push(bytes);
                            continue;
                        }
                        task = serde_json::from_slice::<SavedTask>(copy)?;
                    }
                    if !restored.contains_key(&hash) && task.original_list.as_ref().is_some_and(|l| {
                        l.id != task.task.list || (ids.contains(&l.id) && next.list(l.id).is_none_or(|c| c.created != l.created || c.archive_identity != l.archive_identity))
                    }) {
                        report.warn(format!("“{}” remains archived because another item uses its list ID.", task.task.title));
                        continue;
                    }
                    remove.extend(copy);
                    vec![task]
                }
                _ => unreachable!(),
            };
            for saved in tasks.drain(..) {
                let mut t = saved.task;
                let original = saved.original_list.as_ref().or(archived_list.as_ref()).filter(|_| t.folder.is_some()).cloned();
                let key = if kind == Kind::Lists { record_fingerprint(&serde_json::to_vec(&t)?) } else { hash };
                if committed && !restored.contains_key(&key) { continue; }
                // A crash after publishing a new archive but before saving
                // the active store can leave the original in both places.
                // Legacy records may legitimately reuse even identical IDs.
                // Deleting its folder since then only made that one loose.
                let duplicate = active.get(&t.id).filter(|&&i| {
                    let now = &next.tasks[i];
                    (kind == Kind::Lists || saved.original_list.is_some())
                        && (*now == t || now.folder.is_none() && *now == Task { folder: None, ..t.clone() })
                });
                let id = if let Some(&index) = restored.get(&key).or(duplicate) {
                    let existing = &mut next.tasks[index];
                    if duplicate.is_some() {
                        existing.restored_from = Some(key);
                        existing.keep_completed = existing.completed;
                    }
                    if reopen { reopen_task(existing, st); }
                    existing.id
                } else {
                    if next.list(t.list).is_none() {
                        if let Some(l) = saved.original_list.filter(|l| l.id == t.list && !ids.contains(&l.id)) {
                            report.warn(format!("Recreated the missing list “{}”.", l.name));
                            restore_list(&mut next, &mut ids, l, saved.original_folder, report);
                        } else {
                            t.list = next.inbox_id();
                            report.warn(format!("“{}” was restored to the inbox because its list is missing.", t.title));
                        }
                    }
                    restore_folder(&mut next, &mut ids, &mut t, original.as_ref(), report);
                    if t.id == 0 || t.id == Id::MAX || !ids.insert(t.id) {
                        t.id = next.alloc_id();
                        ids.insert(t.id);
                        report.warn(format!("Assigned “{}” a new ID to preserve an existing item.", t.title));
                    }
                    next.next_id = next.next_id.max(t.id.saturating_add(1));
                    t.restored_from = Some(key);
                    t.keep_completed = t.completed;
                    if reopen { reopen_task(&mut t, st); }
                    let id = t.id;
                    next.tasks.push(t);
                    id
                };
                for (date, i, mut entry) in saved.positions {
                    entry.task = id;
                    positions.push((date, i, entry));
                }
            }
            remove.push(bytes);
        }
        if remove.is_empty() { return Ok(0); }
        if let Some(temp) = next.archive_placeholder.take() {
            if next.lists.len() > 1 && !next.tasks.iter().any(|t| t.list == temp.id) {
                next.lists.retain(|l| *l != temp);
            } else { next.archive_placeholder = Some(temp); }
        }
        plan.restore_positions(&next, &mut positions);
        next.dirty = true;
        st.storage.save_tasks(&mut next)?;
        st.store = next;
        if let Err(e) = st.task_history.record(&st.store) {
            report.warn(format!("Tasks saved, but could not update their history: {e}"));
        }
        st.plan = plan;
        st.storage.save_plan(&mut st.plan).map_err(kept_both)?;
        crate::storage::sync_dir(st.storage.tasks_path().parent().unwrap()).map_err(kept_both)?;
    } else {
        st.save_events()?;
        let mut next = st.events.clone();
        let mut taken: HashSet<_> = next.calendars.iter().map(|c| c.id).chain(next.events.iter().map(|e| e.id)).collect();
        for (hash, record, bytes) in selected {
            if next.pending_archive_cleanup.contains(&hash) {
                remove.push(bytes);
                continue;
            }
            let (calendar, default, events, whole) = match record {
                Record::Calendar(s) => (s.calendar, s.default, s.events, true),
                Record::Event(s) => (s.original_calendar, false, vec![s.event], false),
                _ => unreachable!(),
            };
            let id = calendar.id;
            let current = next.calendar(id);
            let mut batch = HashSet::new();
            if id == 0 || (taken.contains(&id) && current.is_none())
                || current.is_some_and(|c| if whole { *c != calendar } else { c.read_only() || c.created != calendar.created || c.archive_identity != calendar.archive_identity })
                || (!whole && calendar.read_only())
                || events.iter().any(|e| e.calendar != id || e.id == 0 || e.id == id || !batch.insert(e.id)
                    || (taken.contains(&e.id) && next.event(e.id) != Some(e))) {
                report.warn(format!("A record for “{}” conflicts with another item. It remains archived.", calendar.name));
                continue;
            }
            if current.is_none() {
                if !whole { report.warn(format!("Recreated the missing calendar “{}”.", calendar.name)); }
                taken.insert(id);
                next.calendars.push(calendar);
            }
            if default && !next.is_read_only(id) { next.default_calendar = id; }
            for e in events {
                if taken.insert(e.id) {
                    let mut event = e;
                    event.normalize();
                    next.events.push(event);
                }
            }
            next.pending_archive_cleanup.insert(hash);
            remove.push(bytes);
        }
        if remove.is_empty() { return Ok(0); }
        if let Some(temp) = next.archive_placeholder.take() {
            if next.calendars.iter().any(|c| !c.read_only() && c.id != temp.id) && !next.events.iter().any(|e| e.calendar == temp.id) {
                next.calendars.retain(|c| *c != temp);
            } else { next.archive_placeholder = Some(temp); }
        }
        next.default_calendar = next.writable_default();
        next.next_id = next.next_id.max(taken.iter().copied().max().unwrap_or(0).saturating_add(1));
        next.dirty = true;
        st.storage.save_events(&mut next)?;
        st.events = next;
        if let Err(e) = st.event_history.record(&st.events) {
            report.warn(format!("Calendar saved, but could not update its history: {e}"));
        }
        crate::storage::sync_dir(st.storage.calendar_path().parent().unwrap()).map_err(kept_both)?;
    }
    st.storage.remove_records(kind.label(), &remove).map_err(kept_both)?;
    // The receipt is needed only between saving the destination and
    // removing the source. Clear stale receipts on re-archive as well.
    for bytes in &remove {
        let hash = record_fingerprint(bytes);
        match kind {
            Kind::Lists => st.store.dirty |= st.store.pending_archive_cleanup.remove(&hash),
            Kind::Events | Kind::Calendars => st.events.dirty |= st.events.pending_archive_cleanup.remove(&hash),
            _ => {}
        }
    }
    Ok(remove.len().min(keys.len()))
}

fn restore_list(next: &mut TaskStore, ids: &mut HashSet<Id>, mut list: List, folder: Option<Folder>, report: &mut Report) {
    if !ids.insert(list.id) { return; }
    if let Some(fid) = list.folder.filter(|&id| next.folder(id).is_none()) {
        if let Some(f) = folder.filter(|f| f.id == fid && ids.insert(fid)) {
            next.folders.push(f);
            next.next_id = next.next_id.max(fid.saturating_add(1));
        } else {
            list.folder = None;
            report.warn(format!("Restored “{}” at the top level because its folder is missing.", list.name));
        }
    }
    let last = list.folders.iter().map(|f| f.id).fold(list.id, Id::max);
    next.next_id = next.next_id.max(last.saturating_add(1));
    next.lists.push(list);
}

/// The folder of `list` that stands for the archived `f`: the one with its id,
/// else one of its name, else `f` made again.
fn add_folder(next: &mut TaskStore, ids: &mut HashSet<Id>, list: Id, f: &TaskFolder) -> Option<(Id, bool)> {
    let folders = &next.list(list)?.folders;
    if let Some(known) = folders.iter().find(|x| x.id == f.id).or_else(|| folders.iter().find(|x| x.name == f.name)) {
        return Some((known.id, false));
    }
    let id = if f.id != 0 && f.id != Id::MAX && ids.insert(f.id) { f.id } else { next.alloc_id() };
    ids.insert(id);
    next.next_id = next.next_id.max(id.saturating_add(1));
    next.list_mut(list)?.folders.push(TaskFolder { id, name: f.name.clone() });
    Some((id, true))
}

/// A restored task goes back to its folder of the list, found in the list as
/// it was archived (`original`), or is loose in the list if that is unknown.
fn restore_folder(next: &mut TaskStore, ids: &mut HashSet<Id>, t: &mut Task, original: Option<&List>, report: &mut Report) {
    let Some(id) = t.folder else { return };
    next.next_id = next.next_id.max(id.saturating_add(1));
    let Some(was) = original.filter(|l| l.id == t.list).and_then(|l| l.task_folder(id)) else {
        t.folder = Some(id).filter(|&id| next.task_folder(t.list, id).is_some());
        return;
    };
    let Some((id, new)) = add_folder(next, ids, t.list, was) else { return };
    t.folder = Some(id);
    let (Some(l), Some(now)) = (next.list(t.list), next.task_folder(t.list, id)) else { return };
    if new {
        report.warn(format!("Recreated the missing folder “{}” in “{}”.", now.name, l.name));
    } else if now.name != was.name {
        // Renamed, or another folder that got its id after an older
        // tasks file was put back. Those can't be told apart, so say it.
        report.warn(format!("Put “{}” in the folder “{}”, which was “{}” when it was archived.", t.title, now.name, was.name));
    }
}

fn reopen_task(t: &mut Task, st: &AppState) {
    t.status = Status::Todo;
    t.snoozed_until = None;
    t.completed = None;
    t.keep_completed = None;
    if t.reminder.is_some_and(|at| at <= st.now) { t.reminder_fired = true; }
}
