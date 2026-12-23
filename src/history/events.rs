//! Earlier versions of calendar events, in `event-history.jsonl` beside
//! `calendar.json` (how they are kept: [`super::log`]).
//!
//! A version keeps everything about an event you can edit. A repeating event
//! is one item: its versions cover the whole series, with the days taken out
//! of it. Subscribed calendars keep none: they are read-only here, and
//! refreshing one replaces its events.

use std::collections::HashSet;

use chrono::NaiveDateTime;

use super::log::{History, Versioned};
use crate::events::{Calendar, Event, EventStore};
use crate::model::Id;

pub const FILE: &str = "event-history.jsonl";
pub type EventHistory = History<Event>;

/// A part of an event that versions keep, for listing what an old version
/// would change back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Title,
    Calendar,
    When,
    Repeat,
    Skipped,
    Alert,
    Place,
    Link,
    Notes,
}

impl Field {
    pub fn label(self) -> &'static str {
        match self {
            Field::Title => "Title",
            Field::Calendar => "Calendar",
            Field::When => "Time",
            Field::Repeat => "Repeat",
            Field::Skipped => "Skipped dates",
            Field::Alert => "Alert",
            Field::Place => "Place",
            Field::Link => "Link",
            Field::Notes => "Notes",
        }
    }
}

/// The parts of `b` that differ from `a`, in the order the event panel shows them.
pub fn changed_fields(a: &Event, b: &Event) -> Vec<Field> {
    let checks = [
        (Field::Title, a.title != b.title),
        (Field::Calendar, a.calendar != b.calendar),
        (Field::When, a.start != b.start || a.end != b.end || a.all_day != b.all_day),
        (Field::Repeat, a.repeat != b.repeat || a.repeat_until != b.repeat_until),
        (Field::Skipped, a.skip != b.skip),
        (Field::Alert, a.alert_min != b.alert_min),
        (Field::Place, a.location != b.location),
        (Field::Link, a.url != b.url),
        (Field::Notes, a.notes != b.notes),
    ];
    checks.into_iter().filter(|(_, differs)| *differs).map(|(f, _)| f).collect()
}

impl Versioned for Event {
    const NAME: &'static str = "event";
    type Store = EventStore;

    fn all(store: &EventStore) -> Vec<&Self> {
        let subscribed: HashSet<Id> = store.calendars.iter().filter(|c| c.read_only()).map(|c| c.id).collect();
        store.events.iter().filter(|e| !subscribed.contains(&e.calendar)).collect()
    }
    fn find(store: &EventStore, id: Id) -> Option<&Self> {
        store.event(id)
    }
    fn put(self, store: &mut EventStore) {
        if let Some(event) = store.event_mut(self.id) {
            *event = self;
        }
    }

    fn id(&self) -> Id {
        self.id
    }
    fn created(&self) -> Option<NaiveDateTime> {
        self.created
    }
    fn mark(id: Id) -> String {
        format!("\"id\":{id},\"calendar\":")
    }

    /// Showing an alert is the only thing the app changes by itself.
    fn edited(before: &Self, after: &Self) -> bool {
        !Self::same(before, after)
    }
    fn picked(before: &Self, after: &Self) -> bool {
        changed_fields(before, after).iter().any(|f| !matches!(f, Field::Title | Field::Place | Field::Link | Field::Notes))
    }
    fn same(a: &Self, b: &Self) -> bool {
        changed_fields(a, b).is_empty()
    }
    fn words(&self) -> String {
        [&self.title, &self.location, &self.url, &self.notes].map(String::as_str).join("\n")
    }
    fn with_content(self, version: &Self, store: &EventStore) -> Self {
        // A calendar deleted since, or one that became read-only, can't take it back.
        let calendar = if store.calendar(version.calendar).is_some_and(|c| !Calendar::read_only(c)) { version.calendar } else { self.calendar };
        // As in the event panel: a changed time, alert or rule asks again,
        // but nothing already past does.
        let asks_again = self.start != version.start || self.alert_min != version.alert_min || self.repeat != version.repeat;
        let alerted = if asks_again { Some(crate::model::now()) } else { self.alerted };
        Event { id: self.id, created: self.created, uid: self.uid, calendar, alerted, ..version.clone() }
    }
    fn repair(&mut self) {
        self.normalize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::log::Version;
    use crate::events::{Feed, Scope};
    use crate::model::{RecurUnit, Recurrence};
    use chrono::{Duration, NaiveDate};
    use std::fs;
    use std::path::PathBuf;

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("magnetite-event-history-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn at(day: u32, hour: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2027, 3, day).unwrap().and_hms_opt(hour, 0, 0).unwrap()
    }

    fn store_with(title: &str) -> (EventStore, Id) {
        let mut store = EventStore::with_defaults();
        let mut e = Event::new(store.writable_default(), title, at(1, 9), at(1, 10));
        e.notes = "Bring the lab notebook and last week's results".into();
        e.location = "Room 12".into();
        let id = store.insert(e);
        (store, id)
    }

    fn history(dir: &std::path::Path, store: &EventStore) -> EventHistory {
        EventHistory::new(dir.join(FILE), store, crate::model::now())
    }

    #[test]
    fn a_changed_event_is_restored_and_the_restore_can_be_undone() {
        let dir = tmp("restore");
        let (mut store, id) = store_with("Lab");
        let mut log = history(&dir, &store);
        let original = store.event(id).unwrap().clone();
        let e = store.event_mut(id).unwrap();
        e.title = "Lab moved".into();
        e.shift(Duration::days(2));
        e.notes.clear();
        e.location = "Room 40".into();
        log.record(&store).unwrap();
        let changed = store.event(id).unwrap().clone();

        let versions = log.versions(&changed).unwrap();
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].item, original);
        assert_eq!(changed_fields(&original, &changed), [Field::Title, Field::When, Field::Place, Field::Notes]);
        log.restore(&mut store, id, &versions[0].item).unwrap();
        assert!(store.dirty);
        let restored = store.event(id).unwrap().clone();
        assert!(Event::same(&restored, &original));
        assert_eq!((restored.created, &restored.uid), (original.created, &original.uid));
        assert!(restored.alerted.is_some(), "a restored time in the past stays quiet");

        // The state the restore replaced is there, and saving adds nothing more.
        log.record(&store).unwrap();
        let versions = log.versions(&restored).unwrap();
        assert_eq!(versions.len(), 2);
        assert!(versions.iter().any(|v| Event::same(&v.item, &changed)));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_hand_edited_version_is_repaired_when_read() {
        let dir = tmp("edited");
        let (store, id) = store_with("Lab");
        let mut bad = store.event(id).unwrap().clone();
        bad.all_day = true;
        bad.start = NaiveDateTime::MIN;
        bad.end = NaiveDateTime::MIN;
        let line = serde_json::to_string(&Version { at: at(1, 9), item: bad }).unwrap();
        fs::write(dir.join(FILE), format!("{line}\n")).unwrap();
        let versions = history(&dir, &store).versions(store.event(id).unwrap()).unwrap();
        assert!(versions[0].item.end > versions[0].item.start);
        // Previewing it subtracts a day from the end: no overflow.
        crate::events::time_range(versions[0].item.start, versions[0].item.end, true);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_series_keeps_the_days_taken_out_of_it() {
        let dir = tmp("series");
        let (mut store, id) = store_with("Biology");
        store.event_mut(id).unwrap().repeat = Some(Recurrence::simple(1, RecurUnit::Week));
        let mut log = history(&dir, &store);
        assert!(store.delete_occurrence(id, at(8, 9)));
        log.record(&store).unwrap();
        let e = store.event(id).unwrap().clone();
        assert!(!e.occurs_at(at(8, 9)));
        let old = log.versions(&e).unwrap().remove(0).item;
        assert_eq!(changed_fields(&old, &e), [Field::Skipped]);
        log.restore(&mut store, id, &old).unwrap();
        assert!(store.event(id).unwrap().occurs_at(at(8, 9)), "the deleted day is back");

        // Moving one day keeps the series as it was, and starts the moved day fresh.
        let moved = store.move_to(id, Scope::One(at(15, 9)), at(16, 11)).unwrap();
        log.record(&store).unwrap();
        assert_ne!(moved, id);
        assert!(log.versions(store.event(moved).unwrap()).unwrap().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shown_alerts_and_subscribed_calendars_keep_nothing() {
        let dir = tmp("quiet");
        let (mut store, id) = store_with("Seminar");
        let feed = store.add_calendar("School", [1, 2, 3]);
        store.calendar_mut(feed).unwrap().feed = Some(Feed { url: "https://example.com/a.ics".into(), refresh_min: 60, fetched: None, error: None });
        let mut remote = Event::new(feed, "Term starts", at(2, 8), at(2, 9));
        remote.uid = "term@example.com".into();
        store.replace_feed_events(feed, vec![remote.clone()]);
        let mut log = history(&dir, &store);
        store.event_mut(id).unwrap().alerted = Some(at(1, 9));
        remote.title = "Term starts a day later, with a different description".into();
        remote.shift(Duration::days(1));
        store.replace_feed_events(feed, vec![remote]);
        log.record(&store).unwrap();
        assert!(!dir.join(FILE).exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn restoring_into_a_deleted_calendar_keeps_the_present_one() {
        let dir = tmp("calendar");
        let (mut store, id) = store_with("Club");
        let old_calendar = store.event(id).unwrap().calendar;
        let mut log = history(&dir, &store);
        let other = store.add_calendar("Other", [9, 9, 9]);
        store.event_mut(id).unwrap().calendar = other;
        log.record(&store).unwrap();
        store.delete_calendar(old_calendar);
        let old = log.versions(store.event(id).unwrap()).unwrap().remove(0).item;
        assert_eq!(old.calendar, old_calendar);
        log.restore(&mut store, id, &old).unwrap();
        assert_eq!(store.event(id).unwrap().calendar, other);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn events_from_files_without_creation_dates_keep_their_own_versions() {
        let dir = tmp("undated");
        let (mut store, first) = store_with("First");
        let second = store.insert(Event::new(store.writable_default(), "Second", at(3, 9), at(3, 10)));
        for id in [first, second] {
            store.event_mut(id).unwrap().created = None;
        }
        let mut log = history(&dir, &store);
        for id in [first, second] {
            store.event_mut(id).unwrap().shift(Duration::hours(3));
        }
        log.record(&store).unwrap();
        // Reopened, tidied, and one of the two deleted.
        store.delete(second);
        let log = history(&dir, &store);
        log.compact(&store, |_| Ok(())).unwrap();
        let versions = log.versions(store.event(first).unwrap()).unwrap();
        assert_eq!(versions.len(), 1);
        assert_eq!((versions[0].item.title.as_str(), versions[0].item.start), ("First", at(1, 9)));
        assert!(!fs::read_to_string(dir.join(FILE)).unwrap().contains("Second"));
        fs::remove_dir_all(dir).unwrap();
    }
}
