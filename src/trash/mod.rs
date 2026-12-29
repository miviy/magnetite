//! The trash: deleted tasks, lists, events and calendars, kept until they are
//! restored or deleted for good. Deleted notes have a trash of their own on
//! disk (`NoteStore::trash`); [`dialog`] shows them all together.
//!
//! [`TaskStore`] and [`EventStore`] put what they delete into their
//! [`Queue`], whoever asked for it: the window, a shortcut or an assistant.
//! Saving the store moves the queue to the trash file (`storage::trash`),
//! and an item is only taken out of that file once the store it was restored
//! to is saved. So whenever the app stops, it is in at least one of the two.
//!
//! Subscribed calendars aren't kept: they hold nothing that isn't at their
//! source. Neither is one day deleted from a repeating event, which the
//! event's version history brings back.

pub(crate) mod dialog;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};

use crate::events::{Calendar, Event, EventStore};
use crate::model::{Id, List, Task, TaskPlace, TaskStore};
use crate::state::AppState;

/// One of the two trash files.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Bin {
    Tasks,
    Calendar,
}

impl Bin {
    pub const ALL: [Bin; 2] = [Bin::Tasks, Bin::Calendar];

    /// The folder its file is in.
    pub fn dir(self) -> &'static str {
        match self {
            Bin::Tasks => crate::storage::TASKS_DIR,
            Bin::Calendar => crate::storage::CALENDAR_DIR,
        }
    }

    /// Whether its section is turned on. What belongs to one that is off is
    /// neither shown nor deleted.
    fn on(self, st: &AppState) -> bool {
        match self {
            Bin::Tasks => st.settings.tasks_section,
            Bin::Calendar => st.settings.calendar_section,
        }
    }
}

/// Names one record in the trash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub bin: Bin,
    pub key: u64,
}

/// One deletion.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// Unique, whatever the ids in it.
    pub key: u64,
    pub deleted: NaiveDateTime,
    pub item: Item,
}

type TagColors = BTreeMap<String, [u8; 3]>;

/// What was deleted, with the names of what it was in: those can be gone,
/// or have another id, when it is restored.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Item {
    Task {
        task: Task,
        list: String,
        /// When the list was made: its id can be another list's by now.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        list_created: Option<NaiveDateTime>,
        /// The folder of the list; empty when loose in it.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        folder: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        tag_colors: TagColors,
    },
    List {
        list: List,
        /// The folder of lists it was in; empty at the top level.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        folder: String,
        tasks: Vec<Task>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        tag_colors: TagColors,
    },
    Event {
        event: Event,
        calendar: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        calendar_created: Option<NaiveDateTime>,
    },
    Calendar {
        calendar: Calendar,
        events: Vec<Event>,
    },
}

impl Item {
    pub fn task(store: &TaskStore, task: Task) -> Self {
        let list = store.list(task.list);
        let folder = task.folder.and_then(|f| list?.task_folder(f)).map(|f| f.name.clone()).unwrap_or_default();
        let tag_colors = colors_of(store, std::slice::from_ref(&task));
        Item::Task { list: list.map(|l| l.name.clone()).unwrap_or_default(), list_created: list.and_then(|l| l.created), folder, tag_colors, task }
    }

    pub fn list(store: &TaskStore, list: List, tasks: Vec<Task>) -> Self {
        let folder = list.folder.and_then(|f| store.folder(f)).map(|f| f.name.clone()).unwrap_or_default();
        Item::List { folder, tag_colors: colors_of(store, &tasks), list, tasks }
    }

    /// The tasks in it.
    pub fn tasks(&self) -> &[Task] {
        match self {
            Item::Task { task, .. } => std::slice::from_ref(task),
            Item::List { tasks, .. } => tasks,
            _ => &[],
        }
    }

    pub(crate) fn tasks_mut(&mut self) -> &mut [Task] {
        match self {
            Item::Task { task, .. } => std::slice::from_mut(task),
            Item::List { tasks, .. } => tasks,
            _ => &mut [],
        }
    }

    pub fn events(&self) -> &[Event] {
        match self {
            Item::Event { event, .. } => std::slice::from_ref(event),
            Item::Calendar { events, .. } => events,
            _ => &[],
        }
    }

    fn id(&self) -> Id {
        match self {
            Item::Task { task, .. } => task.id,
            Item::List { list, .. } => list.id,
            Item::Event { event, .. } => event.id,
            Item::Calendar { calendar, .. } => calendar.id,
        }
    }

    /// The highest id in it, or that of what it was in.
    pub fn last_id(&self) -> Id {
        let folders = match self {
            Item::List { list, .. } => list.folders.as_slice(),
            _ => &[],
        };
        let inside = self.tasks().iter().flat_map(|t| [Some(t.id), Some(t.list), t.folder]).flatten().chain(self.events().iter().flat_map(|e| [e.id, e.calendar]));
        inside.chain(folders.iter().map(|f| f.id)).fold(self.id(), Id::max)
    }
}

/// The colours the user gave the tags of `tasks`.
fn colors_of(store: &TaskStore, tasks: &[Task]) -> TagColors {
    if store.tag_colors.is_empty() {
        return TagColors::new();
    }
    tasks.iter().flat_map(|t| &t.tags).filter_map(|tag| store.tag_colors.get_key_value(&tag.to_lowercase())).map(|(t, c)| (t.clone(), *c)).collect()
}

/// What a store has yet to tell its trash file, at its next save.
#[derive(Clone, Debug, Default)]
pub struct Queue {
    added: Vec<Record>,
    restored: HashSet<u64>,
    /// Goes up with every change, for lists of what is in the trash.
    changes: u32,
}

impl Queue {
    pub fn add(&mut self, item: Item) {
        use std::hash::BuildHasher;
        let nanos = chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default();
        // Random too: no two deletions share a key, however coarse the clock.
        let key = std::hash::RandomState::new().hash_one((nanos, item.id()));
        self.added.push(Record { key, deleted: crate::model::now(), item });
        self.changes = self.changes.wrapping_add(1);
    }

    pub fn added(&self) -> &[Record] {
        &self.added
    }

    pub fn restored(&self) -> &HashSet<u64> {
        &self.restored
    }

    /// The file has what was added.
    pub fn kept(&mut self) {
        self.added.clear();
    }

    /// The file no longer has what was restored.
    pub fn dropped(&mut self) {
        self.restored.clear();
    }

    /// The record is back in the store. The file can have it already.
    fn take(&mut self, key: u64) {
        self.added.retain(|r| r.key != key);
        self.restored.insert(key);
        self.changes = self.changes.wrapping_add(1);
    }
}

/// What the window knows of the trash.
#[derive(Default)]
pub struct Trash {
    pub open: bool,
    /// What the two files and queues hold, newest first. Read when shown.
    entries: Option<Rc<Vec<Entry>>>,
    /// The queues' `changes` then.
    seen: [u32; 2],
    /// Last automatic check and the limit then.
    check: Option<(NaiveDateTime, u32)>,
    /// The files that couldn't be read then.
    unread: Vec<(Bin, String)>,
    /// A failed automatic deletion, or a file that can't be read, was
    /// reported (once is enough).
    failed: bool,
}

/// A record as listed.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub key: Key,
    pub deleted: NaiveDateTime,
    pub kind: Kind,
    pub name: String,
    /// The list, folder or calendar it was in; empty at the top level.
    pub was_in: String,
    /// How many tasks or events went with it.
    pub inside: usize,
    /// An event's day.
    day: Option<chrono::NaiveDate>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Task,
    List,
    Event,
    Calendar,
}

impl Entry {
    fn of(bin: Bin, record: &Record) -> Self {
        let within = |a: &str, b: &str| if b.is_empty() { a.to_owned() } else { format!("{a} / {b}") };
        let (kind, name, was_in, inside, day) = match &record.item {
            Item::Task { task, list, folder, .. } => (Kind::Task, &task.title, within(list, folder), 0, None),
            Item::List { list, folder, tasks, .. } => (Kind::List, &list.name, folder.clone(), tasks.len(), None),
            Item::Event { event, calendar, .. } => (Kind::Event, &event.title, calendar.clone(), 0, Some(event.start.date())),
            Item::Calendar { calendar, events } => (Kind::Calendar, &calendar.name, String::new(), events.len(), None),
        };
        Self { key: Key { bin, key: record.key }, deleted: record.deleted, kind, name: name.clone(), was_in, inside, day }
    }

    /// "3 tasks", for a list or calendar.
    pub fn contents(&self) -> String {
        crate::notes::ui::plural(self.inside, if self.kind == Kind::List { "task" } else { "event" })
    }

    /// What is written under its name.
    pub fn place(&self) -> String {
        let more = match self.kind {
            Kind::Task => None,
            Kind::Event => self.day.map(|d| d.format("%b %-d, %Y").to_string()),
            Kind::List => Some(format!("List with {}", self.contents())),
            Kind::Calendar => Some(format!("Calendar with {}", self.contents())),
        };
        more.into_iter().chain(Some(self.was_in.clone()).filter(|p| !p.is_empty())).collect::<Vec<_>>().join("  \u{b7}  ")
    }
}

fn queues(st: &AppState) -> [(Bin, &Queue); 2] {
    [(Bin::Tasks, &st.store.trash), (Bin::Calendar, &st.events.trash)]
}

fn queue(st: &mut AppState, bin: Bin) -> &mut Queue {
    match bin {
        Bin::Tasks => &mut st.store.trash,
        Bin::Calendar => &mut st.events.trash,
    }
}

/// The keys of what was deleted since `before` was taken from [`marks`], for
/// an Undo. Ask before the deletion is saved.
pub fn deleted_since(st: &AppState, before: [u32; 2]) -> Vec<Key> {
    let mut keys = Vec::new();
    for ((bin, q), before) in queues(st).iter().zip(before) {
        let new = q.changes.wrapping_sub(before) as usize;
        keys.extend(q.added[q.added.len().saturating_sub(new)..].iter().map(|r| Key { bin: *bin, key: r.key }));
    }
    keys
}

pub fn marks(st: &AppState) -> [u32; 2] {
    queues(st).map(|(_, q)| q.changes)
}

/// Read what is in the trash, if anything changed since. A file that can't
/// be read is said once, and the other is still listed.
fn refresh(st: &mut AppState) {
    let now = marks(st);
    if st.trash.entries.is_some() && st.trash.seen == now {
        return;
    }
    let (mut entries, mut leftover, mut failed) = (Vec::new(), Vec::new(), Vec::new());
    for (bin, queue) in queues(st) {
        let mut live = Live::default();
        let mut seen = HashSet::new();
        let read = st.storage.trash_records(bin, |record| {
            if queue.restored.contains(&record.key) || !seen.insert(record.key) {
                return;
            }
            // Magnetite stopped between the saves of a deletion or a
            // restore: the item was never gone, or is back.
            if live.has(st, &record.item) {
                leftover.push(Key { bin, key: record.key });
            } else {
                entries.push(Entry::of(bin, &record));
            }
        });
        if let Err(e) = read {
            failed.push((bin, e.to_string()));
        }
        entries.extend(queue.added.iter().filter(|r| seen.insert(r.key)).map(|r| Entry::of(bin, r)));
    }
    entries.reverse(); // of those deleted in the same second, the later first
    entries.sort_by_key(|e| std::cmp::Reverse(e.deleted));
    for key in leftover {
        queue(st, key.bin).restored.insert(key.key);
    }
    st.trash.entries = Some(Rc::new(entries));
    st.trash.seen = now;
    st.trash.unread = failed;
    if let Some((_, e)) = st.trash.unread.first().cloned().filter(|_| !std::mem::replace(&mut st.trash.failed, true)) {
        st.toast_err(format!("Could not read the trash: {e}"));
    }
}

/// The deleted tasks, lists, events and calendars, newest first: also those
/// of a section that is turned off ([`Bin::on`]).
fn entries(st: &mut AppState) -> Rc<Vec<Entry>> {
    refresh(st);
    st.trash.entries.clone().unwrap_or_default()
}

/// What was deleted of `bin`, newest first, or why its file can't be read.
pub(crate) fn listed(st: &mut AppState, bin: Bin) -> Result<Vec<Entry>, String> {
    if !st.trash.unread.is_empty() {
        st.trash.entries = None; // It may be readable by now.
    }
    let entries = entries(st);
    match st.trash.unread.iter().find(|(b, _)| *b == bin) {
        Some((_, e)) => Err(e.clone()),
        None => Ok(entries.iter().filter(|e| e.key.bin == bin).cloned().collect()),
    }
}

/// How many items the Trash shows, notes included.
pub fn count(st: &mut AppState) -> usize {
    let entries = entries(st);
    let n = entries.iter().filter(|e| e.key.bin.on(st)).count();
    n + if st.settings.notes_section { crate::notes::ui::trash_items(st).len() } else { 0 }
}

/// The store's items by id, made only when there is something to look up.
#[derive(Default)]
struct Live<'a> {
    tasks: Option<HashMap<Id, &'a Task>>,
    events: Option<HashMap<Id, &'a Event>>,
}

impl<'a> Live<'a> {
    /// Whether all of `item` is in the store, as it was when deleted apart
    /// from where it is and what restoring changes. If any of it differs, it
    /// stays in the trash: it can be the only copy.
    fn has(&mut self, st: &'a AppState, item: &Item) -> bool {
        let parent = match item {
            Item::List { list, .. } => st.store.list(list.id).is_some_and(|l| {
                List { folder: list.folder, archive_identity: list.archive_identity, ..l.clone() } == *list
            }),
            Item::Calendar { calendar, .. } => st.events.calendar(calendar.id).is_some_and(|c| {
                Calendar { archive_identity: calendar.archive_identity, ..c.clone() } == *calendar
            }),
            _ => true,
        };
        if !parent {
            return false;
        }
        let same_task = |live: &Task, was: &Task| {
            let as_was = Task {
                list: was.list,
                folder: was.folder,
                order: was.order,
                keep_completed: was.keep_completed,
                reminder_fired: was.reminder_fired,
                // Restoring drops one that is over.
                snoozed_until: live.snoozed_until.or(was.snoozed_until.filter(|at| *at <= st.now)),
                ..live.clone()
            };
            as_was == *was
        };
        let same_event = |live: &Event, was: &Event| {
            Event { calendar: was.calendar, alerted: was.alerted, uid: was.uid.clone(), ..live.clone() } == *was
        };
        let tasks = item.tasks();
        let events = item.events();
        (tasks.is_empty() || {
            let live = self.tasks.get_or_insert_with(|| st.store.tasks.iter().map(|t| (t.id, t)).collect());
            tasks.iter().all(|t| live.get(&t.id).is_some_and(|l| same_task(l, t)))
        }) && (events.is_empty() || {
            let live = self.events.get_or_insert_with(|| st.events.events.iter().map(|e| (e.id, e)).collect());
            events.iter().all(|e| live.get(&e.id).is_some_and(|l| same_event(l, e)))
        })
    }
}

// ----- restoring -------------------------------------------------------

/// Ids for what is restored: its own where nothing has it, else a new one.
struct Ids {
    taken: HashSet<Id>,
    next: Id,
}

impl Ids {
    fn claim(&mut self, id: Id) -> Id {
        let mut id = id;
        if id == 0 || id == Id::MAX || !self.taken.insert(id) {
            id = self.next.max(1);
            while !self.taken.insert(id) {
                id = id.wrapping_add(1).max(1);
            }
        }
        self.next = self.next.max(id.saturating_add(1));
        id
    }
}

/// Where a restored item went, and what the user should know about it.
#[derive(Debug, PartialEq)]
pub struct Restored {
    pub kind: Kind,
    /// Its id now.
    pub id: Id,
    pub message: String,
    /// It isn't where it was: that is gone.
    pub elsewhere: bool,
}

/// Put a deleted item back into its store as it was, or into the nearest
/// place there is now. Changes nothing but the store.
fn put_back(st: &mut AppState, item: Item) -> Restored {
    let now = st.now;
    match item {
        Item::Task { task, list, list_created, folder, tag_colors } => restore_task(&mut st.store, task, (&list, list_created), &folder, tag_colors, now),
        Item::List { list, folder, tasks, tag_colors } => restore_list(&mut st.store, list, &folder, tasks, tag_colors, now),
        Item::Event { event, calendar, calendar_created } => restore_event(&mut st.events, event, (&calendar, calendar_created)),
        Item::Calendar { calendar, events } => restore_calendar(&mut st.events, calendar, events),
    }
}

fn short(name: &str) -> String {
    format!("\u{201c}{}\u{201d}", crate::widgets::ellipsize(name, 40))
}

fn task_ids(store: &TaskStore) -> Ids {
    let folders = store.lists.iter().flat_map(|l| l.folders.iter().map(|f| f.id));
    let taken = store.tasks.iter().map(|t| t.id).chain(store.lists.iter().map(|l| l.id)).chain(store.folders.iter().map(|f| f.id)).chain(folders);
    Ids { taken: taken.collect(), next: store.next_id }
}

/// A task as it comes back: a reminder missed in the trash stays quiet, and
/// a completed task isn't archived at once.
fn settle(t: &mut Task, now: NaiveDateTime) {
    t.keep_completed = t.completed;
    t.snoozed_until = t.snoozed_until.filter(|at| *at > now);
    if t.reminder.is_some_and(|at| at <= now) && t.snoozed_until.is_none() {
        t.reminder_fired = true;
    }
}

/// Give tags back the colours the user gave them, unless they are in use:
/// then they look as the user has them now.
fn restore_colors(store: &mut TaskStore, colors: TagColors) {
    for (tag, color) in colors {
        if !store.tag_colors.contains_key(&tag) && !store.tasks.iter().any(|t| t.tags.iter().any(|x| x.to_lowercase() == tag)) {
            store.tag_colors.insert(tag, color);
        }
    }
}

fn restore_task(store: &mut TaskStore, mut t: Task, (list, created): (&str, Option<NaiveDateTime>), folder: &str, colors: TagColors, now: NaiveDateTime) -> Restored {
    restore_colors(store, colors);
    let mut ids = task_ids(store);
    t.id = ids.claim(t.id);
    store.next_id = ids.next;
    let same = store.list(t.list).filter(|l| l.created == created);
    let found = same.or_else(|| store.lists.iter().find(|l| l.name == list)).map(|l| {
        // A folder's id means nothing in another list.
        let folder = t.folder.and_then(|f| same.and_then(|l| l.task_folder(f)).or_else(|| l.folders.iter().find(|x| x.name == folder)));
        TaskPlace { list: l.id, folder: folder.map(|f| f.id) }
    });
    let place = found.unwrap_or_else(|| TaskPlace::list(store.inbox_id()));
    if place.list != t.list {
        t.order = store.next_task_order(place.list);
    }
    let lost_folder = t.folder.is_some() && place.folder.is_none();
    (t.list, t.folder) = (place.list, place.folder);
    settle(&mut t, now);
    let to = store.place_name(place);
    let message = match found {
        None => format!("Restored {} to {to}. Its list, {}, is gone.", short(&t.title), short(list)),
        Some(_) if lost_folder => format!("Restored {} to {to}. Its folder, {}, is gone.", short(&t.title), short(folder)),
        Some(_) => format!("Restored {} to {to}", short(&t.title)),
    };
    let id = t.id;
    store.tasks.push(t);
    store.dirty = true;
    Restored { kind: Kind::Task, id, message, elsewhere: found.is_none() || lost_folder }
}

fn restore_list(store: &mut TaskStore, mut list: List, folder: &str, tasks: Vec<Task>, colors: TagColors, now: NaiveDateTime) -> Restored {
    restore_colors(store, colors);
    let mut ids = task_ids(store);
    list.id = ids.claim(list.id);
    let mut folders = HashMap::new();
    for f in &mut list.folders {
        let was = f.id;
        f.id = ids.claim(was);
        folders.insert(was, f.id);
    }
    let n = tasks.len();
    for mut t in tasks {
        t.id = ids.claim(t.id);
        t.list = list.id;
        t.folder = t.folder.and_then(|f| folders.get(&f).copied());
        settle(&mut t, now);
        store.tasks.push(t);
    }
    store.next_id = ids.next;
    let was_in = list.folder;
    list.folder = was_in.and_then(|f| store.folder(f).or_else(|| store.folders.iter().find(|x| x.name == folder))).map(|f| f.id);
    let mut message = format!("Restored {}", short(&list.name));
    if n > 0 {
        message.push_str(&format!(" and its {}", crate::notes::ui::plural(n, "task")));
    }
    let elsewhere = was_in.is_some() && list.folder.is_none();
    if elsewhere {
        message.push_str(&format!(" at the top level. Its folder, {}, is gone.", short(folder)));
    }
    let id = list.id;
    store.lists.push(list);
    store.drop_placeholder();
    store.dirty = true;
    Restored { kind: Kind::List, id, message, elsewhere }
}

fn event_ids(store: &EventStore) -> Ids {
    let taken = store.events.iter().map(|e| e.id).chain(store.calendars.iter().map(|c| c.id));
    Ids { taken: taken.collect(), next: store.next_id }
}

fn restore_event(store: &mut EventStore, mut e: Event, (calendar, created): (&str, Option<NaiveDateTime>)) -> Restored {
    let mut ids = event_ids(store);
    e.id = ids.claim(e.id);
    store.next_id = ids.next;
    let own = |c: &&Calendar| !c.read_only();
    let known = store.calendar(e.calendar).filter(|c| own(c) && c.created == created).or_else(|| store.calendars.iter().filter(own).find(|c| c.name == calendar)).map(|c| c.id);
    e.calendar = known.unwrap_or_else(|| store.writable_default());
    // Imported again since: two events of a calendar never share a uid.
    if e.uid.is_empty() || store.events.iter().any(|x| x.calendar == e.calendar && x.uid == e.uid) {
        e.uid = crate::events::new_uid(e.id);
    }
    e.normalize();
    let to = store.calendar(e.calendar).map(|c| c.name.as_str()).unwrap_or("Calendar");
    let message = match known {
        Some(_) => format!("Restored {} to {to}", short(&e.title)),
        None => format!("Restored {} to {to}. Its calendar, {}, is gone.", short(&e.title), short(calendar)),
    };
    let id = e.id;
    store.events.push(e);
    store.dirty = true;
    Restored { kind: Kind::Event, id, message, elsewhere: known.is_none() }
}

fn restore_calendar(store: &mut EventStore, mut calendar: Calendar, events: Vec<Event>) -> Restored {
    let mut ids = event_ids(store);
    calendar.id = ids.claim(calendar.id);
    let mut message = format!("Restored {}", short(&calendar.name));
    if !events.is_empty() {
        message.push_str(&format!(" and its {}", crate::notes::ui::plural(events.len(), "event")));
    }
    for mut e in events {
        e.id = ids.claim(e.id);
        e.calendar = calendar.id;
        e.normalize();
        store.events.push(e);
    }
    store.next_id = ids.next;
    let id = calendar.id;
    store.calendars.push(calendar);
    store.drop_placeholder();
    store.default_calendar = store.writable_default();
    store.dirty = true;
    Restored { kind: Kind::Calendar, id, message, elsewhere: false }
}

/// Bring back what `key` names. The next save writes it and takes it out of
/// the trash. `None`, with the reason said, when that can't be done.
pub fn restore(st: &mut AppState, key: Key) -> Option<Restored> {
    let queued = queue(st, key.bin);
    let found = if queued.restored.contains(&key.key) {
        Ok(None)
    } else if let Some(record) = queued.added.iter().find(|r| r.key == key.key) {
        Ok(Some(record.clone()))
    } else {
        st.storage.trash_record(key.bin, key.key)
    };
    match found {
        Ok(Some(record)) => {
            let restored = put_back(st, record.item);
            queue(st, key.bin).take(key.key);
            Some(restored)
        }
        Ok(None) => {
            st.trash.entries = None;
            st.toast_err("It is no longer in the trash");
            None
        }
        Err(e) => {
            st.toast_err(format!("Could not restore it: {e}"));
            None
        }
    }
}

/// Undo what a message says was deleted.
pub fn undo(st: &mut AppState, keys: &[Key]) {
    for key in keys {
        if let Some(done) = restore(st, *key) {
            if done.elsewhere {
                st.toast(done.message);
            }
        }
    }
}

/// Delete exactly these records for good. Returns how many were there.
pub fn delete(st: &mut AppState, keys: &[Key]) -> std::io::Result<usize> {
    st.trash.entries = None;
    let mut n = 0;
    let mut failed = None;
    for bin in Bin::ALL {
        let keys: HashSet<u64> = keys.iter().filter(|k| k.bin == bin).map(|k| k.key).collect();
        if keys.is_empty() {
            continue;
        }
        // What was only just deleted is in the queue, and leaves the store
        // with the next save: it goes to the file first.
        let saved = match bin {
            Bin::Tasks => st.save_tasks(),
            Bin::Calendar => st.save_events(),
        };
        match saved.and_then(|()| st.storage.remove_from_trash(bin, &keys)) {
            Ok(gone) => n += gone,
            Err(e) => {
                failed.get_or_insert(e);
            }
        }
    }
    failed.map_or(Ok(n), Err)
}

/// Delete what has been in the trash longer than Settings allows, at most
/// once an hour (see `storage::trash::past_limit` for what that takes). Uses
/// the existing housekeeping pass, without an extra wake-up.
pub(crate) fn expire(st: &mut AppState) {
    let days = st.settings.trash_retention_days;
    if days == 0 {
        if st.trash.check.take().is_some() {
            st.notes.forget_trash_check();
            st.storage.forget_trash_checks();
        }
        return;
    }
    // Never act on a limit still being set, or while the user is looking at
    // the trash or about to change folders.
    let busy = st.show_settings || st.settings_dirty || st.trash.open || st.confirm.is_some()
        || st.welcome.is_some() || st.folder_dialog.is_some() || st.folder_request.is_some() || st.rename_request.is_some();
    if busy {
        return;
    }
    if let Some((last, previous)) = st.trash.check {
        if days == previous && st.now >= last && st.now - last < chrono::Duration::hours(1) {
            return;
        }
    }
    // An hour that comes twice (summer time ends) is taken as the first.
    let Some(now) = st.now.and_local_timezone(chrono::Local).earliest() else { return };
    st.trash.check = Some((st.now, days));
    // A section that is turned off keeps its data.
    let notes = if st.settings.notes_section {
        st.notes.expired_trash(days, now).and_then(|items| {
            if items.is_empty() { Ok(0) } else { crate::notes::ui::delete_trashed(st, &items) }
        })
    } else {
        Ok(0)
    };
    let mut results = vec![notes];
    for bin in Bin::ALL {
        if !bin.on(st) {
            continue;
        }
        results.push(st.storage.expired_records(bin, days, now).and_then(|keys| {
            let keys: Vec<Key> = keys.into_iter().map(|key| Key { bin, key }).collect();
            if keys.is_empty() { Ok(0) } else { delete(st, &keys) }
        }));
    }
    if let Some(e) = results.into_iter().find_map(Result::err) {
        if !std::mem::replace(&mut st.trash.failed, true) {
            st.toast_err(format!("Could not automatically delete old items from the trash: {e}"));
        }
    }
}

/// A note, or a folder of them, moved: deleted tasks keep their link to it
/// like the others. A failure costs only the link.
pub(crate) fn notes_moved(st: &mut AppState, old: &str, new: &str) {
    let follow = |record: &mut Record| {
        let mut changed = false;
        for t in record.item.tasks_mut() {
            if let Some(to) = t.note.as_deref().and_then(|p| crate::notes::ui::rewrite_rel(old, new, p)) {
                t.note = Some(to);
                changed = true;
            }
        }
        changed
    };
    st.store.trash.added.iter_mut().for_each(|r| {
        follow(r);
    });
    let _ = st.storage.edit_trash(Bin::Tasks, follow);
}

#[cfg(test)]
mod tests;
