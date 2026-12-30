//! Plain-language requests: "remind me to call the bank friday", "tasks due
//! next week", "move essay to monday". Read here from fixed phrases, with
//! the quick-add parser for dates; nothing is sent anywhere.
//!
//! This only says what a line asks for. Whether there is such a task or
//! notebook is for the caller to find out, and what isn't wholly understood
//! is no request: the line stays an ordinary search.

use chrono::{Datelike, Days, Months, NaiveDate, NaiveDateTime, NaiveTime};

use crate::model::Priority;
use crate::quickadd;

/// The clock and calendar that dates are read against.
#[derive(Clone, Copy)]
pub struct Day {
    pub now: NaiveDateTime,
    pub monday: bool,
}

impl Day {
    fn today(self) -> NaiveDate {
        self.now.date()
    }

    fn week(self, d: NaiveDate) -> NaiveDate {
        let into = if self.monday { d.weekday().num_days_from_monday() } else { d.weekday().num_days_from_sunday() };
        d - Days::new(u64::from(into))
    }
}

fn is_any(word: &str, any: &[&str]) -> bool {
    any.contains(&word)
}

/// `text` after the first of `leads` it starts with, whole words only, in
/// any case.
fn after<'a>(text: &'a str, leads: &[&str]) -> Option<&'a str> {
    let text = text.trim_start();
    leads.iter().find_map(|lead| {
        let start = text.get(..lead.len())?;
        let rest = &text[lead.len()..];
        (start.eq_ignore_ascii_case(lead) && (rest.is_empty() || rest.starts_with([' ', ':', ',']))).then(|| rest.trim_start_matches([' ', ':', ',']))
    })
}

const POLITE: &[&str] = &["please", "can you", "could you", "i want to", "i'd like to", "i would like to", "let me", "help me"];

/// Without the words that only make it a sentence.
pub fn plain(text: &str) -> &str {
    let mut t = text.trim();
    while let Some(rest) = after(t, POLITE).filter(|r| !r.is_empty()) {
        t = rest;
    }
    t
}

// ---------------------------------------------------------------------------
// Making things
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Thing {
    Task,
    Event,
    Note,
    List,
    Folder,
    Notebook,
}

/// Something to make, and what was typed about it.
#[derive(Clone, Debug, PartialEq)]
pub struct New {
    pub thing: Thing,
    pub text: String,
    /// The words that say to make it came first: "new note Plans". Without
    /// them it is a guess from a date.
    pub told: bool,
}

const MAKE: &[&str] = &["new", "create", "add", "make", "write", "start", "jot down", "set up"];

fn thing(word: &str) -> Option<Thing> {
    Some(match word {
        "task" | "todo" | "to-do" | "reminder" => Thing::Task,
        "event" | "appointment" | "meeting" => Thing::Event,
        "note" | "page" | "document" => Thing::Note,
        "list" | "project" => Thing::List,
        "folder" => Thing::Folder,
        "notebook" => Thing::Notebook,
        _ => return None,
    })
}

/// What the line asks to make, the likeliest first.
pub fn new_things(text: &str, day: Day) -> Vec<New> {
    let t = plain(text);
    let told = |thing, text: &str| New { thing, text: text.trim().to_owned(), told: true };
    let mut out = Vec::new();
    if let Some(rest) = after(t, &["remind me to", "remind me about", "remind me", "remember to", "don't forget to", "dont forget to", "i need to", "i have to", "i must"]) {
        out.push(told(Thing::Task, rest));
    } else if let Some(rest) = after(t, MAKE) {
        let lead = &t[..t.len() - rest.len()];
        let named = after(rest, &["a new", "an", "a", "another", "new"]).unwrap_or(rest);
        let (word, tail) = named.split_once([' ', ':']).unwrap_or((named, ""));
        match thing(&word.to_lowercase()) {
            Some(what) => {
                // "meeting with Sam" is what it's called; "event Lunch" isn't.
                let own = is_any(&word.to_lowercase(), &["meeting", "appointment"]);
                let tail = tail.trim_start_matches([' ', ':']);
                let title = if own && !tail.is_empty() { named } else { after(tail, &["called", "named", "titled", "to", "about", "for"]).filter(|r| !r.is_empty()).unwrap_or(tail) };
                out.push(told(what, title));
            }
            // "add milk", but not "start focus timer" or "make text bigger".
            None if is_any(&lead.trim().to_lowercase(), &["add"]) => {
                let calendar = ["to my calendar", "to the calendar", "to calendar"].iter().find_map(|end| strip_end(rest, end));
                match calendar {
                    Some(text) => out.push(told(Thing::Event, text)),
                    None => {
                        out.push(told(Thing::Task, rest));
                        out.push(told(Thing::Note, rest));
                    }
                }
            }
            None => {}
        }
    } else if let Some(rest) = after(t, &["schedule", "book"]) {
        out.push(told(Thing::Event, rest));
        out.push(told(Thing::Task, rest));
    } else if let Some((word, rest)) = t.split_once([' ', ':']) {
        // "note: ideas", "todo buy milk".
        if let Some(what) = thing(&word.to_lowercase()).filter(|w| matches!(w, Thing::Task | Thing::Event | Thing::Note)) {
            let own = is_any(&word.to_lowercase(), &["meeting", "appointment"]);
            let rest = rest.trim_start_matches([' ', ':']);
            if !own || t[word.len()..].starts_with(':') {
                out.push(told(what, rest));
            }
        }
    }
    out.retain(|n| !n.text.is_empty());
    if out.is_empty() {
        out = dated(t, day);
    }
    out
}

/// A line with a date or details in it, without a word to say what it is.
fn dated(text: &str, day: Day) -> Vec<New> {
    let p = quickadd::parse(text, day.now, day.monday);
    if quickadd::day_only(text, day.now, day.monday).is_some() || !(p.due.is_some() || p.recurrence.is_some() || p.priority.is_some() || !p.tags.is_empty()) {
        return Vec::new();
    }
    let new = |thing| New { thing, text: text.trim().to_owned(), told: false };
    if p.due_time.is_some() && p.priority.is_none() && p.tags.is_empty() {
        vec![new(Thing::Event), new(Thing::Task)]
    } else if p.due.is_some() || p.recurrence.is_some() {
        vec![new(Thing::Task), new(Thing::Event)]
    } else {
        vec![new(Thing::Task)]
    }
}

fn strip_end<'a>(text: &'a str, end: &str) -> Option<&'a str> {
    let at = text.len().checked_sub(end.len())?;
    let tail = text.get(at..)?;
    (tail.eq_ignore_ascii_case(end) && text[..at].ends_with(' ')).then(|| text[..at].trim_end())
}

/// Every way to read "`what` to `where`" (or "in"), the longest `what` first.
pub fn split_place<'a>(text: &'a str, joins: &'a [&'a str]) -> impl Iterator<Item = (&'a str, &'a str)> {
    let mut at: Vec<(usize, usize)> = Vec::new();
    for join in joins {
        let lower = text.to_ascii_lowercase();
        at.extend(lower.match_indices(join).filter(|(i, _)| lower[..*i].ends_with(' ') && lower[i + join.len()..].starts_with(' ')).map(|(i, j)| (i, j.len())));
    }
    at.sort_unstable();
    at.into_iter().rev().map(|(i, len)| (text[..i].trim(), text[i + len..].trim())).filter(|(a, b)| !a.is_empty() && !b.is_empty())
}

// ---------------------------------------------------------------------------
// Doing something to a thing
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Done,
    Reopen,
    Delete,
    /// To a day (`Do::when`), or a list (`Do::place`), or as asked next.
    Move,
    Focus,
    Pin,
    Unpin,
    Star,
    Unstar,
    Duplicate,
    Important,
    Priority(Priority),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    On(NaiveDate, Option<NaiveTime>),
    /// This many days later than now.
    Later(i64),
}

/// "`verb` `what`", and where to.
#[derive(Clone, Debug, PartialEq)]
pub struct Do {
    pub verb: Verb,
    pub what: String,
    pub when: Option<When>,
    pub place: Option<String>,
}

/// The ways the line can be read as something to do, the likeliest first.
pub fn doing(text: &str, day: Day) -> Vec<Do> {
    let t = plain(text);
    let to = |verb, what: &str| Do { verb, what: trim_the(what).to_owned(), when: None, place: None };
    let mut out = Vec::new();
    // "mark essay as done", "make essay important", "set essay to high priority".
    if let Some(rest) = after(t, &["mark", "make", "set", "flag"]) {
        let ends: &[(&str, Verb)] = &[
            ("not done", Verb::Reopen),
            ("undone", Verb::Reopen),
            ("done", Verb::Done),
            ("complete", Verb::Done),
            ("completed", Verb::Done),
            ("finished", Verb::Done),
            ("important", Verb::Important),
            ("high priority", Verb::Priority(Priority::High)),
            ("medium priority", Verb::Priority(Priority::Medium)),
            ("low priority", Verb::Priority(Priority::Low)),
            ("no priority", Verb::Priority(Priority::None)),
        ];
        if let Some((what, verb)) = ends.iter().find_map(|(end, verb)| Some((strip_end(rest, end)?, *verb))) {
            let what = strip_end(what, "as").or_else(|| strip_end(what, "to")).unwrap_or(what);
            out.push(to(verb, what));
        }
    }
    let leads: &[(&[&str], Verb)] = &[
        (&["complete", "finish", "check off", "tick off", "done with", "done", "i finished", "i did", "finished"], Verb::Done),
        (&["reopen", "uncheck", "undo", "untick"], Verb::Reopen),
        (&["delete", "remove", "trash", "throw away"], Verb::Delete),
        (&["focus on", "start focusing on", "work on", "start working on", "start timer for", "focus"], Verb::Focus),
        (&["unpin"], Verb::Unpin),
        (&["pin"], Verb::Pin),
        (&["unstar"], Verb::Unstar),
        (&["star"], Verb::Star),
        (&["duplicate", "copy"], Verb::Duplicate),
        (&["prioritise", "prioritize"], Verb::Priority(Priority::High)),
    ];
    for (words, verb) in leads {
        if let Some(rest) = after(t, words).filter(|r| !r.is_empty()) {
            out.push(to(*verb, rest));
        }
    }
    if let Some(rest) = after(t, &["move", "reschedule", "postpone", "push back", "push", "delay", "defer", "change", "set"]).filter(|r| !r.is_empty()) {
        for (what, at) in split_place(rest, &["to", "until", "till", "for", "by", "into", "on"]) {
            let when = when(at, day);
            // "by 2 days" is later than it was; "to 2 days" isn't anything.
            let by = rest.to_ascii_lowercase().contains(&format!(" by {}", at.to_ascii_lowercase()));
            let when = if by { later(at).or(when) } else { when };
            let place = when.is_none().then(|| trim_the(at).trim_end_matches(" list").to_owned());
            out.push(Do { when, place, ..to(Verb::Move, what) });
        }
        if after(t, &["change", "set"]).is_none() {
            out.push(to(Verb::Move, rest));
        }
    }
    out.retain(|d| !d.what.is_empty());
    out
}

fn trim_the(text: &str) -> &str {
    let t = after(text, &["the task", "the event", "the note", "the", "my", "task", "event", "note"]).unwrap_or(text);
    if t.is_empty() { text.trim() } else { t.trim() }
}

/// A day and maybe a time, and nothing else.
pub fn when(text: &str, day: Day) -> Option<When> {
    quickadd::day_only(text, day.now, day.monday).map(|(d, t)| When::On(d, t))
}

fn later(text: &str) -> Option<When> {
    let (n, unit) = text.split_once(' ')?;
    let n: i64 = match n.to_ascii_lowercase().as_str() {
        "a" | "an" | "one" => 1,
        "two" => 2,
        "three" => 3,
        n => n.parse().ok().filter(|n| (1..=3650).contains(n))?,
    };
    let days = match unit.trim().to_ascii_lowercase().trim_end_matches('s') {
        "day" => 1,
        "week" => 7,
        _ => return None,
    };
    Some(When::Later(n * days))
}

/// What is left of "open essay" or "when is the exam": the name to look for.
pub fn looked_for(text: &str) -> Option<&str> {
    let t = plain(text);
    let rest = after(t, &["open", "go to", "show me", "show", "find", "search for", "search", "look for", "jump to", "where is", "where's", "when is", "when's", "edit"])?;
    let rest = trim_the(rest.trim_end_matches('?'));
    (!rest.is_empty()).then_some(rest)
}

// ---------------------------------------------------------------------------
// Finding by what is known about a thing
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Any,
    Tasks,
    Events,
    Notes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Overdue,
    Done,
    Open,
    Undated,
    Repeating,
    Important,
}

/// Which date of a task counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Dated {
    #[default]
    Due,
    Created,
    Changed,
}

/// What a request looks for. Every part given has to hold.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Find {
    pub sort: Sort,
    pub states: Vec<State>,
    pub priority: Option<Priority>,
    pub starred: bool,
    pub pinned: bool,
    pub dated: Dated,
    /// First and last day.
    /// First and last days of each stretch asked for: "saturday and tuesday"
    /// is two. None at all: any day.
    pub days: Vec<(NaiveDate, NaiveDate)>,
    pub tags: Vec<String>,
    /// A list, folder or notebook, as typed.
    pub place: Option<String>,
    /// Words it is about.
    pub about: Option<String>,
    /// The latest first, with nothing else asked.
    pub latest: bool,
    /// The heading of the results.
    pub title: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Edge {
    In,
    Before,
    By,
    After,
    Since,
}

/// What follows these is words to look for.
const ABOUT: &[&str] = &["about", "containing", "mentioning", "with", "called", "named"];

/// What the line looks for, if it is wholly a request like that.
pub fn find(text: &str, day: Day) -> Option<Find> {
    let words: Vec<&str> = plain(text).split_whitespace().collect();
    if words.len() > 16 {
        return None;
    }
    let low: Vec<String> = words.iter().map(|w| w.to_lowercase().trim_end_matches(['?', ',', '.', '!']).replace('\u{2019}', "'")).collect();
    let low: Vec<&str> = low.iter().map(String::as_str).collect();
    const LEAD: &[&str] = &["show", "find", "list", "see", "get", "me", "all", "my", "the", "what", "whats", "what's", "which", "is", "are", "do", "did", "i", "have", "any", "of", "there"];
    let mut start = 0;
    while start < low.len() && is_any(low[start], LEAD) {
        start += 1;
    }
    let asked = is_any(low.first()?, &["what", "whats", "what's", "which", "show", "list", "did"]);
    let mut f = Find { title: words[start..].join(" ").trim_end_matches('?').to_owned(), ..Find::default() };
    let past_do = low[..start].contains(&"did");
    if past_do {
        f.states.push(State::Done);
    }
    let mut edge = Edge::In;
    // How many separate things were said, and whether there is a kind.
    let mut said = usize::from(past_do);
    let mut due = false;
    // Which way "friday" is, wherever in the line the reason for it stands.
    let ends = low.iter().position(|w| is_any(w, ABOUT)).unwrap_or(low.len());
    let mut past = past_do;
    let mut i = start;
    while i < ends {
        past |= match low[i] {
            "done" | "completed" | "finished" => i == 0 || low[i - 1] != "not",
            "note" | "notes" | "pages" | "edited" | "changed" | "modified" | "updated" | "created" | "added" | "made" => true,
            _ => false,
        };
        // The name of a place says nothing about it.
        i = place_end(&low, i, day).unwrap_or(i + 1);
    }
    // Whether each stretch of days so far was only named, as in "today".
    let mut named = true;
    let mut i = start;
    while i < low.len() {
        let w = low[i];
        let next = low.get(i + 1).copied().unwrap_or("");
        let mut used = 1;
        match w {
            "task" | "tasks" | "todo" | "todos" | "to-dos" => f.sort = Sort::Tasks,
            "event" | "events" | "appointments" | "meetings" | "calendar" | "agenda" => f.sort = Sort::Events,
            "note" | "notes" | "pages" => f.sort = Sort::Notes,
            "overdue" | "late" => f.states.push(State::Overdue),
            "done" | "completed" | "finished" => f.states.push(State::Done),
            "open" | "unfinished" | "incomplete" | "remaining" => f.states.push(State::Open),
            "not" if is_any(next, &["done", "finished", "completed"]) => {
                f.states.push(State::Open);
                used = 2;
            }
            "undated" | "unscheduled" => f.states.push(State::Undated),
            "without" | "no" if next == "date" || next == "dates" => {
                f.states.push(State::Undated);
                used = 2;
            }
            "without" | "no" if is_any(next, &["a", "due"]) => {
                let n = low[i..].iter().position(|w| *w == "date").filter(|n| *n <= 3)?;
                f.states.push(State::Undated);
                used = n + 1;
            }
            "repeating" | "recurring" => f.states.push(State::Repeating),
            "important" => f.states.push(State::Important),
            "starred" | "favourite" | "favorite" => f.starred = true,
            "pinned" => f.pinned = true,
            "recent" | "latest" | "recently" | "last" if w != "last" || is_any(next, &["edited", "note", "notes"]) => f.latest = true,
            "high" | "medium" | "low" if next == "priority" => {
                f.priority = Some(match w {
                    "high" => Priority::High,
                    "medium" => Priority::Medium,
                    _ => Priority::Low,
                });
                used = 2;
            }
            // Only days can be one or the other: "today or tomorrow".
            "or" if !f.days.is_empty() && named && edge == Edge::In => {
                let after = i + 1 + low[i + 1..].iter().take_while(|w| is_any(w, &["on", "the"])).count();
                days(&low[after..], day, past)?;
            }
            "due" => (f.dated, due) = (Dated::Due, true),
            "scheduled" | "happening" | "for" | "on" | "and" | "that" | "are" | "is" | "were" | "was" | "i" | "do" | "my" | "the" | "up" => {}
            "edited" | "changed" | "modified" | "updated" => f.dated = Dated::Changed,
            "created" | "added" | "made" => f.dated = Dated::Created,
            "before" => edge = Edge::Before,
            "by" | "until" => edge = Edge::By,
            "after" => edge = Edge::After,
            "since" => edge = Edge::Since,
            _ if is_any(w, ABOUT) && i + 1 < words.len() => {
                f.about = Some(words[i + 1..].join(" ").trim_end_matches('?').to_owned());
                used = words.len() - i;
            }
            _ if w.len() > 1 && w.starts_with('#') => f.tags.push(w[1..].to_owned()),
            _ if w.len() > 1 && w.starts_with('@') => f.place = Some(words[i][1..].to_owned()),
            _ => {
                if let Some((from, to, n)) = days(&low[i..], day, past) {
                    let (a, b) = match edge {
                        Edge::In => (from, to),
                        Edge::Before => (NaiveDate::MIN, from.pred_opt()?),
                        Edge::By => (NaiveDate::MIN, to),
                        Edge::After => (to.succ_opt()?, NaiveDate::MAX),
                        Edge::Since => (from, NaiveDate::MAX),
                    };
                    let and = low[..i].iter().rev().find(|w| !is_any(w, &["on", "the"])).is_some_and(|w| is_any(w, &["and", "or"]));
                    if f.days.is_empty() || (and && named && edge == Edge::In) {
                        f.days.push((a, b));
                    } else {
                        // "After monday and before friday" is both.
                        f.days = f.days.iter().map(|(c, d)| (a.max(*c), b.min(*d))).filter(|(a, b)| a <= b).collect();
                    }
                    if f.days.iter().all(|(a, b)| a > b) {
                        return None;
                    }
                    named &= edge == Edge::In;
                    edge = Edge::In;
                    used = n;
                } else if let Some(end) = place_end(&low, i, day) {
                    f.place = Some(words[i + 1..end].join(" ").trim_end_matches('?').to_owned());
                    used = end - i;
                } else if is_any(w, &["in", "from"]) && i + 1 < words.len() {
                    // The date it leads to is read next.
                } else {
                    return None;
                }
            }
        }
        // Words that only join others say nothing by themselves.
        const JOIN: &[&str] = &[
            "scheduled", "happening", "for", "on", "and", "or", "that", "are", "is", "were", "was", "i", "do", "my", "the", "up", "due", "edited", "changed",
            "modified", "updated", "created", "added", "made", "before", "by", "until", "after", "since",
        ];
        let joins = is_any(w, JOIN) || (used == 1 && is_any(w, &["in", "from"]));
        if !joins {
            said += 1;
        }
        i += used;
    }
    if edge != Edge::In {
        return None;
    }
    // One word is a search, except the one that can mean nothing else.
    let enough = said >= 2 || (said == 1 && (f.states == [State::Overdue] || (due && !f.days.is_empty()) || (asked && (!f.days.is_empty() || past_do))));
    // A kind with only words about it is a better ordinary search.
    enough.then_some(f)
}

/// Where the name of a place that starts after the "in" or "from" at `i` ends.
/// "In 3 days" and "from last week" are dates instead.
fn place_end(low: &[&str], i: usize, day: Day) -> Option<usize> {
    if !is_any(low[i], &["in", "from"]) || i + 1 >= low.len() {
        return None;
    }
    let after = i + 1 + usize::from(low[i + 1] == "the");
    if days(low.get(after..)?, day, false).is_some() {
        return None;
    }
    const END: &[&str] = &["due", "about", "with", "edited", "changed", "modified", "before", "after", "that"];
    Some((i + 2..low.len()).find(|j| is_any(low[*j], END)).unwrap_or(low.len()))
}

/// Days named at the start of `words`: first, last, and how many words.
fn days(words: &[&str], day: Day, past: bool) -> Option<(NaiveDate, NaiveDate, usize)> {
    let today = day.today();
    let one = |d: NaiveDate, n| Some((d, d, n));
    let first = *words.first()?;
    let second = words.get(1).copied().unwrap_or("");
    let step = match first {
        "this" | "current" => Some(0),
        "next" | "coming" => Some(1),
        "last" | "past" | "previous" => Some(-1),
        _ => None,
    };
    if let Some(step) = step {
        if let Ok(n) = second.parse::<u64>() {
            let unit = words.get(2)?.trim_end_matches('s');
            let n = n.min(3650);
            let span = match unit {
                "day" => n,
                "week" => n * 7,
                "month" => n * 30,
                _ => return None,
            };
            return match step {
                1 => Some((today, today.checked_add_days(Days::new(span))?, 3)),
                -1 => Some((today.checked_sub_days(Days::new(span))?, today, 3)),
                _ => None,
            };
        }
        return match second {
            "week" => {
                let from = day.week(today) + chrono::Duration::days(7 * step);
                Some((from, from + Days::new(6), 2))
            }
            "weekend" => {
                let sat = today - Days::new(u64::from(today.weekday().num_days_from_monday())) + chrono::Duration::days(5 + 7 * step);
                Some((sat, sat + Days::new(1), 2))
            }
            "month" => {
                let first = today.with_day(1)?;
                let from = if step < 0 { first.checked_sub_months(Months::new(1))? } else { first.checked_add_months(Months::new(step as u32))? };
                Some((from, from.checked_add_months(Months::new(1))?.pred_opt()?, 2))
            }
            "year" => {
                let y = today.year() + step as i32;
                Some((NaiveDate::from_ymd_opt(y, 1, 1)?, NaiveDate::from_ymd_opt(y, 12, 31)?, 2))
            }
            _ => {
                let to = weekday(second)?;
                let near = if step < 0 { back_to(today.pred_opt()?, to) } else { on_to(today, to) };
                // "next friday" as the quick-add box reads it.
                let near = if step > 0 { quickadd::parse(&format!("x next {second}"), day.now, day.monday).due.unwrap_or(near) } else { near };
                one(near, 2)
            }
        };
    }
    match first {
        "today" | "tonight" => return one(today, 1),
        "tomorrow" => return one(today.succ_opt()?, 1),
        "yesterday" => return one(today.pred_opt()?, 1),
        _ => {}
    }
    if let Some(to) = weekday(first) {
        return one(if past { back_to(today, to) } else { on_to(today, to) }, 1);
    }
    // "march" is all of it; "march 5" is a day.
    (1..=words.len().min(3)).rev().find_map(|n| {
        let text = words[..n].join(" ");
        quickadd::day_only(&text, day.now, day.monday).filter(|(_, time)| time.is_none()).map(|(d, _)| (d, d, n))
    })
    .or_else(|| {
        const MONTHS: [&str; 12] = ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];
        let m = MONTHS.iter().position(|m| *m == first)? as u32 + 1;
        let year = match (past, m.cmp(&today.month())) {
            (true, std::cmp::Ordering::Greater) => today.year() - 1,
            (false, std::cmp::Ordering::Less) => today.year() + 1,
            _ => today.year(),
        };
        let from = NaiveDate::from_ymd_opt(year, m, 1)?;
        Some((from, from.checked_add_months(Months::new(1))?.pred_opt()?, 1))
    })
}

fn weekday(word: &str) -> Option<chrono::Weekday> {
    crate::quickadd::weekday_from(word).map(|(d, _)| d)
}

fn on_to(from: NaiveDate, to: chrono::Weekday) -> NaiveDate {
    from + Days::new(u64::from((7 + to.num_days_from_monday() - from.weekday().num_days_from_monday()) % 7))
}

fn back_to(from: NaiveDate, to: chrono::Weekday) -> NaiveDate {
    from - Days::new(u64::from((7 + from.weekday().num_days_from_monday() - to.num_days_from_monday()) % 7))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wednesday 11 March 2026, 10:00.
    const DAY: Day = Day { now: NaiveDate::from_ymd_opt(2026, 3, 11).unwrap().and_hms_opt(10, 0, 0).unwrap(), monday: true };

    fn d(m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, m, day).unwrap()
    }

    fn made(text: &str) -> Vec<(Thing, String, bool)> {
        new_things(text, DAY).into_iter().map(|n| (n.thing, n.text, n.told)).collect()
    }

    #[test]
    fn asks_to_make_things() {
        let first = |t: &str| made(t).into_iter().next().unwrap_or_else(|| panic!("{t:?}"));
        for (text, thing, title) in [
            ("new note Trip ideas", Thing::Note, "Trip ideas"),
            ("create a note called Trip ideas", Thing::Note, "Trip ideas"),
            ("Please write a new note about Rome", Thing::Note, "Rome"),
            ("note: ideas", Thing::Note, "ideas"),
            ("todo buy milk", Thing::Task, "buy milk"),
            ("add task buy milk tomorrow", Thing::Task, "buy milk tomorrow"),
            ("add milk", Thing::Task, "milk"),
            ("remind me to call the bank friday", Thing::Task, "call the bank friday"),
            ("Remind me about rent", Thing::Task, "rent"),
            ("new event Lunch fri 1pm", Thing::Event, "Lunch fri 1pm"),
            ("new meeting with Sam fri 1pm", Thing::Event, "meeting with Sam fri 1pm"),
            ("schedule dentist monday 9am", Thing::Event, "dentist monday 9am"),
            ("add dentist monday 9am to my calendar", Thing::Event, "dentist monday 9am"),
            ("new list Groceries", Thing::List, "Groceries"),
            ("make a notebook named Biology", Thing::Notebook, "Biology"),
            ("create folder School", Thing::Folder, "School"),
        ] {
            assert_eq!(first(text), (thing, title.to_owned(), true), "{text:?}");
        }
        // A date alone makes it a guess: with a time, more likely an event.
        assert_eq!(first("essay due friday"), (Thing::Task, "essay due friday".into(), false));
        assert_eq!(first("lunch with Sam friday 1pm"), (Thing::Event, "lunch with Sam friday 1pm".into(), false));
        assert_eq!(made("essay #school"), [(Thing::Task, "essay #school".into(), false)]);
        for search in ["essay", "new", "new note", "start focus timer", "notes", "tomorrow", "newton", "address book", "meeting notes"] {
            assert_eq!(made(search), [], "{search:?}");
        }
    }

    #[test]
    fn asks_to_do_things() {
        let first = |t: &str| doing(t, DAY).into_iter().next().unwrap_or_else(|| panic!("{t:?}"));
        let plain = |verb, what: &str| Do { verb, what: what.into(), when: None, place: None };
        for (text, want) in [
            ("complete essay", plain(Verb::Done, "essay")),
            ("mark the essay as done", plain(Verb::Done, "essay")),
            ("mark essay not done", plain(Verb::Reopen, "essay")),
            ("make essay important", plain(Verb::Important, "essay")),
            ("set essay to high priority", plain(Verb::Priority(Priority::High), "essay")),
            ("delete my old list", plain(Verb::Delete, "old list")),
            ("focus on essay", plain(Verb::Focus, "essay")),
            ("star Rome", plain(Verb::Star, "Rome")),
            ("postpone essay", plain(Verb::Move, "essay")),
            ("move essay to friday", Do { when: Some(When::On(d(3, 13), None)), ..plain(Verb::Move, "essay") }),
            ("postpone essay by 2 weeks", Do { when: Some(When::Later(14)), ..plain(Verb::Move, "essay") }),
            ("move letter to Sam to School list", Do { place: Some("School".into()), ..plain(Verb::Move, "letter to Sam") }),
        ] {
            assert_eq!(first(text), want, "{text:?}");
        }
        assert_eq!(first("reschedule essay to tomorrow 3pm").when, Some(When::On(d(3, 12), NaiveTime::from_hms_opt(15, 0, 0))));
        // More than a day is not dropped without a word.
        assert_eq!(first("move essay to friday remind 10m").when, None);
        assert!(["friday remind 10m", "friday *", "friday start monday"].iter().all(|t| when(t, DAY).is_none()));
        for search in ["essay", "complete", "completed tasks", "setup", "movement"] {
            assert_eq!(doing(search, DAY), [], "{search:?}");
        }
        assert_eq!(looked_for("when is the exam?"), Some("exam"));
        assert_eq!(looked_for("open Rome"), Some("Rome"));
        assert_eq!(looked_for("openings"), None);
    }

    #[test]
    fn asks_what_there_is() {
        let f = |t: &str| find(t, DAY).unwrap_or_else(|| panic!("{t:?}"));
        let due = |t: &str, from, to| {
            let f = f(t);
            assert_eq!(f.days, [(from, to)], "{t:?}");
            f
        };
        assert_eq!(due("tasks due tomorrow", d(3, 12), d(3, 12)).sort, Sort::Tasks);
        assert_eq!(due("what's due this week?", d(3, 9), d(3, 15)).sort, Sort::Any);
        assert_eq!(due("events next week", d(3, 16), d(3, 22)).sort, Sort::Events);
        due("due friday", d(3, 13), d(3, 13));
        due("what's on friday", d(3, 13), d(3, 13));
        due("tasks due before friday", NaiveDate::MIN, d(3, 12));
        due("tasks in the next 3 days", d(3, 11), d(3, 14));
        due("friday completed tasks", d(3, 6), d(3, 6));
        due("completed tasks friday", d(3, 6), d(3, 6));
        due("tasks due after march 12 and before march 16", d(3, 13), d(3, 15));
        assert_eq!(find("tasks due after march 16 and before march 12", DAY), None);
        // Two days are both of them, whatever is between.
        for (t, a, b) in [("what's on today and tomorrow", d(3, 11), d(3, 12)), ("events on saturday and on monday", d(3, 14), d(3, 16)), ("events thurs or sun", d(3, 12), d(3, 15))] {
            assert_eq!(f(t).days, [(a, a), (b, b)], "{t:?}");
        }
        for either in ["tasks overdue or due tomorrow", "#home or #work tasks", "tasks or events today", "tasks today or overdue", "events today or"] {
            assert_eq!(find(either, DAY), None, "{either:?}");
        }
        due("events this week and before friday", d(3, 9), d(3, 12));
        // A list's name says nothing about which friday it is.
        assert_eq!(due("tasks in class notes due friday", d(3, 13), d(3, 13)).place.as_deref(), Some("class notes"));
        due("events on march 20", d(3, 20), d(3, 20));
        due("events in april", d(4, 1), d(4, 30));
        due("notes edited monday", d(3, 9), d(3, 9));
        due("notes from last week", d(3, 2), d(3, 8));
        assert_eq!(due("what did i do yesterday", d(3, 10), d(3, 10)).states, [State::Done]);
        assert_eq!(due("completed last week", d(3, 2), d(3, 8)).states, [State::Done]);
        assert_eq!(f("overdue").states, [State::Overdue]);
        assert_eq!(f("high priority tasks").priority, Some(Priority::High));
        assert_eq!(f("tasks without a due date").states, [State::Undated]);
        assert_eq!(f("open tasks in School work due tomorrow").place.as_deref(), Some("School work"));
        assert_eq!(f("#school tasks").tags, ["school"]);
        assert_eq!(f("notes about the Roman Empire").about.as_deref(), Some("the Roman Empire"));
        assert!(f("starred notes").starred && f("recent notes").latest);
        assert_eq!(f("show my overdue tasks").title, "overdue tasks");
        for search in ["tasks", "today", "friday", "important", "done", "notes home", "essay due friday", "history notes", "tasks due before", "the last of us", "what"] {
            assert_eq!(find(search, DAY), None, "{search:?}");
        }
    }
}
