//! What the bar lists for what is typed.

use std::time::{Duration as Time, SystemTime};

use chrono::{Days, Duration};

use super::actions::{event_slot, resolve, Act, Make};
use super::ask::{self, Dated, Day, Sort, State, Thing, Verb, When};
use super::commands::{cmd_available, commands, is_suggested};
use super::config::{Fallback, HomePart, Source};
use super::fuzzy::{substring_positions, Query};
use super::*;
use crate::notes::store::display_name;
use crate::quickadd::{match_place, name_eq};
use crate::settings_ui::options::{self, Kind, Value};
use crate::widgets::{ellipsize, friendly_date, friendly_time};

/// What to look with, besides the app itself.
pub(super) struct With<'a> {
    pub usage: &'a Usage,
    pub text: &'a TextSearch,
    /// The text of notes is still to be searched.
    pub waiting: bool,
    /// The last answer, for `ans`.
    pub ans: Option<f64>,
}

#[derive(Default)]
pub(super) struct Results {
    pub items: Vec<Item>,
    /// The heading of [`Group::Found`] and [`Group::Page`].
    pub title: String,
}

/// Points a request gets for each letter: more than a loose match, less
/// than a name typed from its start.
const TOLD: i32 = 22;
const GUESSED: i32 = 20;
/// The least each letter scores for a request to act on a thing.
const SURE: i32 = 15;
const DEEP_MIN: usize = 3;

/// Per-group caps when every group competes.
fn cap(scope: Scope, group: Group, empty: bool) -> usize {
    match (scope, group, empty) {
        (Scope::All, Group::Suggested, _) => 6,
        (Scope::All, Group::UpNext, _) => 5,
        (Scope::All, Group::Places, true) => 10,
        (Scope::All, Group::Notes, true) => 5,
        (Scope::All, Group::Commands | Group::Places | Group::Settings, false) => 6,
        (Scope::All, Group::Tasks, false) => 12,
        (Scope::All, Group::Events | Group::Notes | Group::NoteText, false) => 8,
        (Scope::Notes, Group::Notes, false) => 25,
        (Scope::Notes, Group::NoteText, false) => 15,
        _ => MAX_RESULTS,
    }
}

/// A thing whose name matched, before its row is made.
struct Match {
    score: i32,
    /// Length of the name: shorter ones first when they match as well.
    len: usize,
    done: bool,
    target: Target,
    /// Which of the queries matched its name, to mark the letters.
    by: Option<usize>,
}

struct Search<'a> {
    st: &'a AppState,
    with: &'a With<'a>,
    scope: Scope,
    /// What was typed, and what is left without "open" or "when is".
    queries: Vec<Query>,
    out: Vec<Item>,
}

impl Search<'_> {
    /// The best score of `name`, and by which query.
    fn score(&self, name: &str) -> Option<(i32, usize)> {
        self.queries.iter().enumerate().filter_map(|(i, q)| q.score(name).map(|s| (s, i))).max_by_key(|(s, i)| (*s, std::cmp::Reverse(*i)))
    }

    /// By name, or a little lower by `path`.
    fn name(&self, name: &str, path: Option<&str>) -> Option<(i32, Option<usize>)> {
        let main = self.score(name).map(|(s, i)| (s, Some(i)));
        let other = path.and_then(|p| self.score(p)).map(|(s, _)| (s - 8, None));
        main.max_by_score(other)
    }

    fn boost(&self, target: &Target) -> i32 {
        if self.with.usage.is_empty() || !self.st.settings.command_bar.learn {
            return 0;
        }
        target.key().map_or(0, |k| self.with.usage.boost(&k, self.st.today))
    }

    /// The best of `found` as rows of `group`.
    fn take(&mut self, group: Group, mut found: Vec<Match>) {
        for m in &mut found {
            m.score += self.boost(&m.target);
        }
        found.sort_by(|a, b| a.done.cmp(&b.done).then(b.score.cmp(&a.score)).then(a.len.cmp(&b.len)));
        found.truncate(cap(self.scope, group, false));
        for m in found {
            let Some(mut it) = item(self.st, &m.target) else { continue };
            it.group = group;
            it.score = m.score;
            if let Some(q) = m.by.and_then(|i| self.queries.get(i)) {
                it.hl = q.find(&it.label).map(|m| m.at).unwrap_or_default();
            } else if group == Group::Tasks {
                it.detail = if it.detail.is_empty() { "match in notes".into() } else { format!("{} (match in notes)", it.detail) };
            }
            self.out.push(it);
        }
    }
}

trait Better {
    fn max_by_score(self, other: Self) -> Self;
}

impl Better for Option<(i32, Option<usize>)> {
    fn max_by_score(self, other: Self) -> Self {
        match (self, other) {
            (Some(a), Some(b)) => Some(if b.0 > a.0 { b } else { a }),
            (a, b) => a.or(b),
        }
    }
}

fn day_of(st: &AppState) -> Day {
    Day { now: st.now, monday: st.settings.week_starts_monday }
}

pub(super) fn build(st: &AppState, query: &str, with: &With) -> Results {
    let bar = &st.settings.command_bar;
    let query = bar.expand(query);
    let (scope, text) = parse_query(&query);
    if text.is_empty() && !matches!(scope, Scope::All | Scope::Help) {
        return Results { items: all_of(st, scope), ..Results::default() };
    }
    let mut results = match scope {
        Scope::All if text.is_empty() => home(st, with),
        Scope::Help => Results { items: examples(st, text), ..Results::default() },
        Scope::Math => Results { items: answer(st, text, true, with).into_iter().collect(), ..Results::default() },
        _ => search(st, scope, text, with),
    };
    results.items.truncate(MAX_RESULTS);
    results
}

fn sources(st: &AppState, scope: Scope) -> Vec<Source> {
    let all = || st.settings.command_bar.sources.shown::<Source>();
    let mut v = match scope {
        Scope::Commands => vec![Source::Commands, Source::Settings],
        Scope::Tags | Scope::Places => vec![Source::Places],
        Scope::Notes => vec![Source::Notes, Source::NoteText],
        _ => all(),
    };
    // A section that is turned off contributes nothing.
    let s = &st.settings;
    v.retain(|source| match source {
        Source::Places | Source::Tasks => s.tasks_section,
        Source::Events => s.calendar_section,
        Source::Notes | Source::NoteText => s.notes_section,
        _ => true,
    });
    v
}

/// Whether the section `target` belongs to is on.
fn section_on(st: &AppState, target: &Target) -> bool {
    let s = &st.settings;
    match target {
        Target::Cmd(c) => cmd_available(st, *c),
        Target::Task(_) | Target::List(_) | Target::Folder(_) | Target::TaskFolder(..) | Target::Tag(_) | Target::Smart(_) => s.tasks_section,
        Target::Event(..) => s.calendar_section,
        Target::Note(_) | Target::Dir(_) | Target::NoteLine(..) => s.notes_section,
        _ => true,
    }
}

/// Whether the text is one that note contents are searched for.
pub(super) fn wants_text(st: &AppState, query: &str) -> Option<String> {
    let query = st.settings.command_bar.expand(query);
    let (scope, text) = parse_query(&query);
    let text = text.to_lowercase();
    (matches!(scope, Scope::All | Scope::Notes) && text.chars().count() >= DEEP_MIN && sources(st, scope).contains(&Source::NoteText)).then_some(text)
}

fn search(st: &AppState, scope: Scope, text: &str, with: &With) -> Results {
    let bar = &st.settings.command_bar;
    let sources = sources(st, scope);
    let all = scope == Scope::All;
    let mut queries = vec![Query::new(text)];
    if let Some(name) = ask::looked_for(text).filter(|_| all && bar.plain) {
        queries.push(Query::new(name));
    }
    let len = queries[0].len;
    let mut s = Search { st, with, scope, queries, out: Vec::new() };
    let mut results = Results::default();
    let mut found = None;
    if all {
        if bar.answers {
            s.out.extend(answer(st, text, false, with));
        }
        if bar.plain {
            found = ask::find(text, day_of(st)).and_then(|f| Some((find(st, &f)?, f.title)));
            verbs(&mut s, text);
        }
    }
    let nothing_found = found.as_ref().is_some_and(|(items, _)| items.is_empty());
    let asked = found.is_some();
    if let Some((items, title)) = found {
        results.title = title;
        s.out.extend(items.into_iter().map(|it| Item { group: Group::Found, score: TOLD * len as i32, ..it }));
    }
    for source in &sources {
        match source {
            Source::Commands => find_commands(&mut s, text),
            Source::Settings => find_settings(&mut s, text),
            Source::Places => find_places(&mut s),
            Source::Tasks => find_tasks(&mut s, text),
            Source::Events => find_events(&mut s, text),
            Source::Notes => find_notes(&mut s, text),
            Source::NoteText => {}
        }
    }
    let named = s.out.len();
    if sources.contains(&Source::NoteText) {
        note_text(&mut s, text);
    }
    // A word that is in a note is no typo. Until that is known, no guess is
    // shown that Enter could hit.
    if bar.typos && named < 3 && s.out.len() == named && !asked && !with.waiting {
        misspelled(&mut s, &sources);
    }
    // Nor is anything made of words that may be about to be found.
    if all && !asked {
        make(&mut s, text);
        if with.waiting && s.out.iter().all(|i| i.group == Group::Create) {
            s.out.clear();
        }
    }
    order(&mut s.out, bar.fixed_order.then_some(&sources));
    results.items = s.out;
    if nothing_found && results.items.is_empty() {
        results.title = format!("No {}", results.title);
    } else if !asked {
        results.title.clear();
    }
    results
}

/// Groups by their best score, so Enter does the likeliest thing, or in the
/// order of `fixed`. Answers come first; text in notes, and making something
/// of what isn't found, last. Order inside each group is kept.
fn order(items: &mut [Item], fixed: Option<&Vec<Source>>) {
    let mut best = [i32::MIN; Group::COUNT];
    for it in items.iter() {
        let b = &mut best[it.group as usize];
        *b = (*b).max(it.score);
    }
    let place = |g: Group| match g {
        Group::Answer => 0,
        Group::NoteText if fixed.is_none() => 2,
        Group::Create => 3,
        _ => 1,
    };
    let source = |g: Group| -> usize {
        let Some(fixed) = fixed else { return 0 };
        let of = match g {
            Group::Commands => Source::Commands,
            Group::Settings => Source::Settings,
            Group::Places => Source::Places,
            Group::Tasks => Source::Tasks,
            Group::Events => Source::Events,
            Group::Notes => Source::Notes,
            Group::NoteText => Source::NoteText,
            _ => return 0,
        };
        1 + fixed.iter().position(|s| *s == of).unwrap_or(fixed.len())
    };
    items.sort_by_key(|it| (place(it.group), source(it.group), std::cmp::Reverse(best[it.group as usize]), it.group));
}

// ---------------------------------------------------------------------------
// Sources
// ---------------------------------------------------------------------------

const FILLER: &[&str] = &["change", "set", "turn", "switch", "adjust", "to", "the", "my", "a", "an", "setting", "settings", "please", "how", "do", "i", "can", "you", "want", "of", "in", "app", "make", "it"];

/// The words that say something, for commands and settings.
fn telling(text: &str) -> Vec<String> {
    let all: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
    let v: Vec<String> = all.iter().filter(|w| !FILLER.contains(&w.as_str())).cloned().collect();
    if v.is_empty() { all } else { v }
}

fn find_commands(s: &mut Search, text: &str) {
    let q = Query::new(text);
    let short = Query::new(&telling(text).join(" "));
    let mut v = Vec::new();
    for c in commands(s.st).into_iter().filter(|c| cmd_available(s.st, c.cmd)) {
        let by_name = q.find(&c.label);
        // "today" is as good a name for "Go to Today".
        let place = c.label.strip_prefix("Go to ").and_then(|name| q.score(name));
        let other = place.max(q.keywords(&c.label, c.keywords).max(short.keywords(&c.label, c.keywords).map(|n| n - 2)));
        let score = match (&by_name, other) {
            (Some(m), other) => other.map_or(m.score, |o| o.max(m.score)),
            (None, Some(o)) => o,
            (None, None) => continue,
        };
        let mut it = command_item(c);
        it.score = score + s.boost(&it.target);
        it.hl = by_name.map(|m| m.at).unwrap_or_default();
        v.push(it);
    }
    sort_scored(&mut v);
    v.truncate(cap(s.scope, Group::Commands, false));
    s.out.extend(v);
}

fn find_settings(s: &mut Search, text: &str) {
    let words = telling(text);
    let q = Query::new(&words.join(" "));
    let typed = Query::new(text);
    let mut v = Vec::new();
    if s.st.settings.command_bar.plain || s.scope == Scope::Commands {
        v.extend(set_to(s.st, &words));
    }
    let set: Vec<usize> = v.iter().filter_map(|it| if let Target::SetTo(ix, _) = it.target { Some(ix) } else { None }).collect();
    for row in options::rows().filter(|r| !set.contains(&r.ix)) {
        let by_name = q.find(row.label);
        let exact = typed.score(row.label);
        // Commands go first where both match as well.
        let Some(score) = by_name.as_ref().map(|m| m.score).max(q.keywords(row.label, &row.words)).max(exact) else { continue };
        let target = Target::Setting(row.ix);
        let score = score - 3 + s.boost(&target);
        let Some(mut it) = item(s.st, &target) else { continue };
        it.score = score;
        it.hl = by_name.map(|m| m.at).unwrap_or_default();
        v.push(it);
    }
    for (tab, name, about, other, _) in options::tabs() {
        let by_name = q.find(name);
        let words = format!("{} {}", about.to_lowercase().replace([',', '.'], ""), other);
        let Some(score) = by_name.as_ref().map(|m| m.score).max(q.keywords(name, &words).map(|n| n - 4)) else { continue };
        let target = Target::Tab(tab);
        let Some(mut it) = item(s.st, &target) else { continue };
        it.score = score - 5 + s.boost(&target);
        v.push(it);
    }
    sort_scored(&mut v);
    v.truncate(cap(s.scope, Group::Settings, false));
    s.out.extend(v);
}

/// Settings the words give a value: "spell check off", "zoom 110%",
/// "dark theme nord".
fn set_to(st: &AppState, words: &[String]) -> Vec<Item> {
    let mut v: Vec<(i32, usize, Value)> = Vec::new();
    let len = words.iter().map(|w| w.chars().count()).sum::<usize>() as i32;
    if words.len() > 8 {
        return Vec::new();
    }
    let sure = |q: &Query, row: &options::Row| q.keywords(row.label, &row.words).filter(|n| *n >= 13 * q.len as i32).filter(|_| q.len >= 3);
    let on = words.iter().position(|w| matches!(w.as_str(), "on" | "enable" | "enabled" | "show" | "use"));
    let off = words.iter().position(|w| matches!(w.as_str(), "off" | "disable" | "disabled" | "hide" | "stop"));
    if let Some((at, value)) = off.map(|i| (i, false)).or(on.map(|i| (i, true))) {
        let rest: Vec<&str> = words.iter().enumerate().filter(|(i, _)| *i != at).map(|(_, w)| w.as_str()).collect();
        let q = Query::new(&rest.join(" "));
        for row in options::rows() {
            if matches!(options::kind(row.ix), Some(Kind::Switch { .. })) {
                if let Some(n) = sure(&q, &row) {
                    v.push((n + 20, row.ix, Value::On(value)));
                }
            }
        }
    }
    for cut in 1..words.len() {
        let head = Query::new(&words[..cut].join(" "));
        let tail = words[cut..].join(" ");
        let number = (cut + 1 == words.len()).then(|| number(&tail)).flatten();
        let name = Query::new(&tail);
        for row in options::rows() {
            let Some(kind) = options::kind(row.ix) else { continue };
            let value = match kind {
                Kind::Number { min, max, .. } => number.filter(|n| (*min..=*max).contains(n)).map(Value::Number),
                Kind::Choice { .. } if name.len >= 2 && sure(&head, &row).is_some() => best_name(kind, &name).map(|(i, _)| Value::Pick(i)),
                _ => None,
            };
            if let (Some(value), Some(n)) = (value, sure(&head, &row)) {
                v.push((n + 20 * name.len as i32, row.ix, value));
            }
        }
    }
    // A theme goes by its name alone.
    let name = Query::new(&words.join(" "));
    if name.len >= 3 {
        for row in options::rows().filter(|r| matches!(r.label, "Light theme" | "Dark theme")) {
            if let Some((i, n)) = options::kind(row.ix).and_then(|k| best_name(k, &name)) {
                v.push((n - 6, row.ix, Value::Pick(i)));
            }
        }
    }
    v.sort_by_key(|(n, ix, _)| (std::cmp::Reverse(*n), *ix));
    let mut seen = Vec::new();
    v.retain(|(_, ix, _)| !seen.contains(ix) && { seen.push(*ix); true });
    v.truncate(3);
    v.into_iter().filter_map(|(n, ix, value)| Some(Item { score: n.min((TOLD + 3) * len), ..item(st, &Target::SetTo(ix, value))? })).collect()
}

/// The choice whose name the words start, or nearly are.
fn best_name(kind: &Kind, q: &Query) -> Option<(usize, i32)> {
    let Kind::Choice { names, .. } = kind else { return None };
    names().iter().enumerate().filter_map(|(i, n)| Some((i, q.score(n).filter(|s| *s >= 18 * q.len as i32)?))).max_by_key(|(i, s)| (*s, std::cmp::Reverse(*i)))
}

/// "110", "110%", "1.5s".
fn number(text: &str) -> Option<f64> {
    let digits = text.trim_end_matches(|c: char| c.is_alphabetic() || c == '%');
    digits.parse().ok().filter(|n: &f64| n.is_finite())
}

/// Every list, folder and folder in a list, as the sidebar has them, with
/// the path each can be found by.
fn places(st: &AppState) -> Vec<(Target, String, Option<String>)> {
    let mut v = Vec::new();
    let folders = std::iter::once(None).chain(st.store.folders_sorted().into_iter().map(Some));
    for folder in folders {
        v.extend(folder.map(|f| (Target::Folder(f.id), f.name.clone(), None)));
        for l in st.store.lists_in(folder.map(|f| f.id)) {
            v.push((Target::List(l.id), l.name.clone(), folder.map(|f| format!("{} {}", f.name, l.name))));
            v.extend(l.folders.iter().map(|f| (Target::TaskFolder(l.id, f.id), f.name.clone(), Some(format!("{} {}", l.name, f.name)))));
        }
    }
    v
}

fn find_places(s: &mut Search) {
    let mut v = Vec::new();
    let mut names: Vec<(Target, String, Option<String>)> = Vec::new();
    if s.scope == Scope::Places {
        names.extend(Smart::ALL.map(|m| (Target::Smart(m), m.label().to_owned(), None)));
    }
    if s.scope != Scope::Tags {
        names.extend(places(s.st));
    }
    if s.scope != Scope::Places {
        names.extend(s.st.store.all_tags().into_iter().map(|t| (Target::Tag(t.clone()), t, None)));
    }
    for (target, name, path) in names {
        if let Some((score, by)) = s.name(&name, path.as_deref()) {
            v.push(Match { score, len: name.chars().count(), done: false, target, by });
        }
    }
    // The path is not in the row's name.
    s.take(Group::Places, v);
}

fn find_tasks(s: &mut Search, text: &str) {
    let needles: Vec<String> = text::terms(text);
    let deep = text.chars().count() >= DEEP_MIN;
    let mut v = Vec::new();
    for t in &s.st.store.tasks {
        let done = t.is_done();
        let (score, by) = match s.score(&t.title) {
            Some((n, i)) => (n, Some(i)),
            // Also words in notes, tags and subtasks, below every title.
            None if deep && needles.iter().all(|n| t.matches(n)) => (0, None),
            None => continue,
        };
        let soon = !done && t.due.is_some_and(|d| d <= s.st.today + Days::new(1));
        let score = score + if done { -12 } else if soon { 4 } else { 0 };
        v.push(Match { score, len: t.title.chars().count(), done, target: Target::Task(t.id), by });
    }
    s.take(Group::Tasks, v);
}

fn find_events(s: &mut Search, text: &str) {
    let needles: Vec<String> = text::terms(text);
    let deep = text.chars().count() >= DEEP_MIN;
    let mut v = Vec::new();
    for e in &s.st.events.events {
        let (score, by) = match s.score(&e.title) {
            Some((n, i)) => (n, Some(i)),
            None if deep && needles.iter().all(|n| e.matches(n)) => (0, None),
            None => continue,
        };
        // What is over still turns up, after what is to come.
        let over = e.repeat.is_none() && e.end < s.st.now;
        v.push(Match { score: score - if over { 6 } else { 0 }, len: e.title.chars().count(), done: false, target: Target::Event(e.id, None), by });
    }
    s.take(Group::Events, v);
}

fn find_notes(s: &mut Search, text: &str) {
    // Names compare in one composition (é typed or decomposed alike).
    let composed: Vec<Query> = std::iter::once(text).chain(ask::looked_for(text).filter(|_| s.queries.len() > 1)).map(|t| Query::new(&display_name(t))).collect();
    let typed = std::mem::replace(&mut s.queries, composed);
    let now = SystemTime::now();
    let titles = &s.st.notes.titles;
    let mut v = Vec::new();
    for e in &s.st.notes.entries {
        let label = e.label();
        let path = e.rel.strip_suffix(".md").unwrap_or(&e.rel);
        let shown = titles.folder_path(&e.rel);
        let shown = shown.strip_suffix(".md").unwrap_or(&shown);
        // The path as the app shows it, and the file's own when it is named otherwise.
        let mut found = s.name(&label, shown.contains('/').then(|| display_name(shown)).as_deref());
        if found.is_none() && shown != path {
            found = s.score(&display_name(path)).map(|(score, _)| (score - 8, None));
        }
        let Some((score, by)) = found else { continue };
        let age = e.modified.and_then(|m| now.duration_since(m).ok());
        let lately = match age {
            Some(a) if a < Time::from_secs(24 * 3600) => 5,
            Some(a) if a < Time::from_secs(7 * 24 * 3600) => 2,
            _ => 0,
        };
        let marked = if s.st.notes.marks.is_pinned(&e.rel) || s.st.notes.marks.is_starred(&e.rel) { 3 } else { 0 };
        let target = if e.is_dir { Target::Dir(e.rel.clone()) } else { Target::Note(e.rel.clone()) };
        v.push(Match { score: score + lately + marked, len: label.chars().count(), done: false, target, by });
    }
    s.take(Group::Notes, v);
    s.queries = typed;
}

/// Lines of notes with the words, as far as they were found.
fn note_text(s: &mut Search, text: &str) {
    let needle = text.to_lowercase();
    let found = s.with.text;
    let terms = text::terms(text);
    // While the search for a longer text runs, what was found still counts
    // where it has all the words.
    let current = found.is_for(&needle);
    let has = |line: &str| {
        let line = line.to_lowercase();
        terms.iter().all(|t| line.contains(t.as_str()))
    };
    if terms.is_empty() || (!current && !needle.starts_with(found.needle.as_str())) || found.needle.is_empty() {
        return;
    }
    let limit = cap(s.scope, Group::NoteText, false);
    let hits = found.hits.iter().filter_map(|h| h.line.as_ref().map(|(n, line)| (&h.rel, *n, line)));
    for (rel, line, snippet) in hits.filter(|h| current || has(h.2)).take(limit) {
        let mut it = Item::new(Group::NoteText, Target::NoteLine(rel.clone(), line), snippet.trim(), Icon::Painted(crate::icons::Icon::Find));
        for t in &terms {
            it.hl.append(&mut substring_positions(&it.label, t));
        }
        it.hl.sort_unstable();
        it.hl.dedup();
        it.detail = format!("{}, line {line}", s.st.notes.label(rel));
        s.out.push(it);
    }
}

/// Names a letter or two off, when little else matches.
fn misspelled(s: &mut Search, sources: &[Source]) {
    let have: Vec<Target> = s.out.iter().map(|i| i.target.clone()).collect();
    let q = &s.queries[s.queries.len() - 1];
    let mut v: Vec<Match> = Vec::new();
    let mut add = |target: Target, name: &str, done: bool| {
        if let Some(score) = q.typo(name).filter(|_| !have.contains(&target)) {
            v.push(Match { score, len: name.chars().count(), done, target, by: None });
        }
    };
    let st = s.st;
    for source in sources {
        match source {
            Source::Commands => {
                for c in commands(st).into_iter().filter(|c| cmd_available(st, c.cmd)) {
                    add(Target::Cmd(c.cmd), &c.label, false);
                }
            }
            Source::Settings => options::rows().for_each(|r| add(Target::Setting(r.ix), r.label, false)),
            Source::Places => places(st).into_iter().for_each(|(t, name, _)| add(t, &name, false)),
            Source::Tasks => st.store.tasks.iter().for_each(|t| add(Target::Task(t.id), &t.title, t.is_done())),
            Source::Events => st.events.events.iter().for_each(|e| add(Target::Event(e.id, None), &e.title, false)),
            Source::Notes => {
                for e in &st.notes.entries {
                    add(if e.is_dir { Target::Dir(e.rel.clone()) } else { Target::Note(e.rel.clone()) }, &e.label(), false);
                }
            }
            Source::NoteText => {}
        }
    }
    v.sort_by(|a, b| a.done.cmp(&b.done).then(b.score.cmp(&a.score)).then(a.len.cmp(&b.len)));
    v.truncate(8);
    for m in v {
        if let Some(it) = item(st, &m.target) {
            s.out.push(Item { score: m.score, ..it });
        }
    }
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

fn answer(st: &AppState, text: &str, asked: bool, with: &With) -> Option<Item> {
    let around = math::Around { now: st.now, monday: st.settings.week_starts_monday, ans: with.ans };
    let a = math::answer(text, asked, &around)?;
    let mut it = Item::new(Group::Answer, Target::Answer(a.clone()), a.shown, Icon::Glyph("="));
    it.detail = text.trim_end_matches(['=', ' ']).to_owned();
    Some(it)
}

/// Things to do to what the text names, for the few it surely names.
fn verbs(s: &mut Search, text: &str) {
    let st = s.st;
    let len = Query::new(text).len as i32;
    let mut out: Vec<Item> = Vec::new();
    for ask in ask::doing(text, day_of(st)) {
        let q = Query::new(&ask.what);
        let sure = |name: &str| q.score(name).filter(|n| *n >= SURE * q.len as i32);
        let place = match ask.place.as_deref().map(|p| match_place(&st.store, p)) {
            // It names no list, so it is not what was asked.
            Some(None) => continue,
            place => place.flatten(),
        };
        let tasks = st.settings.tasks_section;
        let mut found: Vec<(i32, Target, Act)> = Vec::new();
        for t in st.store.tasks.iter().filter(|_| tasks) {
            let act = match ask.verb {
                Verb::Done if !t.is_done() => Act::ToggleDone,
                Verb::Reopen if t.is_done() => Act::ToggleDone,
                Verb::Delete => Act::Delete,
                Verb::Focus if !t.is_done() && st.settings.focus_timer => Act::Focus,
                Verb::Duplicate => Act::Duplicate,
                Verb::Important if !t.important => Act::Important,
                Verb::Priority(p) => Act::Priority(p),
                Verb::Move if !t.is_done() => match (ask.when, place) {
                    (Some(when), _) => match resolve(when, t.due, st.today) {
                        Some(due) => Act::Due(Some(due)),
                        None => continue,
                    },
                    (None, Some(place)) => Act::MoveTo(place),
                    (None, None) => Act::PickDue,
                },
                _ => continue,
            };
            if let Some(n) = sure(&t.title) {
                found.push((n - if t.is_done() && ask.verb == Verb::Delete { 6 } else { 0 }, Target::Task(t.id), act));
            }
        }
        for e in st.events.events.iter().filter(|e| st.settings.calendar_section && !st.events.is_read_only(e.calendar)) {
            let act = match (ask.verb, ask.when) {
                (Verb::Delete, _) => Act::Delete,
                (Verb::Move, Some(when)) => match resolve(when, Some(next_occurrence(e, st.now).date()), st.today) {
                    Some(due) => Act::Due(Some(due)),
                    None => continue,
                },
                (Verb::Move, None) if place.is_none() => Act::PickDue,
                _ => continue,
            };
            if let Some(n) = sure(&e.title) {
                found.push((n, Target::Event(e.id, None), act));
            }
        }
        for e in st.notes.notes().filter(|_| st.settings.notes_section) {
            let (pinned, starred) = (st.notes.marks.is_pinned(&e.rel), st.notes.marks.is_starred(&e.rel));
            let act = match ask.verb {
                Verb::Delete => Act::Delete,
                Verb::Pin if !pinned => Act::Pin,
                Verb::Unpin if pinned => Act::Pin,
                Verb::Star if !starred => Act::Star,
                Verb::Unstar if starred => Act::Star,
                _ => continue,
            };
            if let Some(n) = sure(&e.label()) {
                found.push((n, Target::Note(e.rel.clone()), act));
            }
        }
        found.sort_by_key(|(n, ..)| std::cmp::Reverse(*n));
        found.truncate(5);
        for (_, on, act) in found {
            let target = Target::Act(Box::new(on), act);
            if out.iter().any(|i| i.target == target) {
                continue;
            }
            if let Some(it) = item(st, &target) {
                out.push(Item { group: Group::Do, score: TOLD * len, ..it });
            }
        }
        if out.len() >= 5 {
            break;
        }
    }
    s.out.extend(out);
}

/// Rows that make something of the text: what it asks for, a guess from a
/// date in it, or at the end when it is found nowhere.
fn make(s: &mut Search, text: &str) {
    let st = s.st;
    let bar = &st.settings.command_bar;
    let len = Query::new(text).len as i32;
    let asked = if bar.plain { ask::new_things(text, day_of(st)) } else { Vec::new() };
    let mut makes: Vec<Make> = Vec::new();
    for new in asked {
        let Some(make) = to_make(st, &new) else { continue };
        if let Some(it) = item(st, &Target::Make(make.clone())) {
            // The first way to read it before the others.
            let score = if new.told { TOLD } else { GUESSED } * len - makes.len() as i32;
            s.out.push(Item { group: Group::Do, score, ..it });
            makes.push(make);
        }
    }
    // What was asked for, or worked out, is there already.
    let met = |i: &Item| matches!(i.group, Group::Do | Group::Answer) || matches!(i.target, Target::SetTo(..));
    if len < 2 || s.out.iter().any(met) {
        return;
    }
    let things: &[Thing] = match Fallback::from_id(&bar.fallback) {
        Fallback::Any => &[Thing::Task, Thing::Note, Thing::Event],
        Fallback::Task => &[Thing::Task],
        Fallback::Note => &[Thing::Note],
        Fallback::Event => &[Thing::Event],
        Fallback::Nothing => &[],
    };
    for thing in things {
        let new = ask::New { thing: *thing, text: text.to_owned(), told: false };
        let it = to_make(st, &new).and_then(|make| item(st, &Target::Make(make)));
        s.out.extend(it.map(|it| Item { group: Group::Create, ..it }));
    }
}

fn to_make(st: &AppState, new: &ask::New) -> Option<Make> {
    let on = &st.settings;
    let text = new.text.clone();
    match new.thing {
        Thing::Task if on.tasks_section => {
            // "milk to Groceries", when there is such a list.
            for (what, place) in ask::split_place(&new.text, &["to", "in", "on"]).filter(|_| new.told) {
                let name = place.trim_end_matches(" list");
                let name = ["my ", "the "].iter().find_map(|lead| name.strip_prefix(lead)).unwrap_or(name);
                let Some(list) = match_place(&st.store, name).filter(|p| name_eq(&st.store.place_name(*p), name)) else { continue };
                return Some(Make::Task(what.to_owned(), Some(list)));
            }
            Some(Make::Task(text, None))
        }
        Thing::Event if on.calendar_section => Some(Make::Event(text)),
        Thing::Note if on.notes_section => {
            for (title, place) in ask::split_place(&new.text, &["in", "to"]).filter(|_| new.told) {
                if let Some(folder) = note_dir(st, place) {
                    return Some(Make::Note(title.to_owned(), Some(folder)));
                }
            }
            Some(Make::Note(text, None))
        }
        Thing::Notebook if on.notes_section => Some(Make::Notebook(text)),
        Thing::List if on.tasks_section => Some(Make::List(text)),
        Thing::Folder if on.tasks_section => Some(Make::Folder(text)),
        _ => None,
    }
}

/// The notebook or folder of notes called `name`, the topmost of several.
fn note_dir(st: &AppState, name: &str) -> Option<String> {
    let name = display_name(name.trim());
    st.notes.entries.iter().filter(|e| e.is_dir && (name_eq(&e.name, &name) || name_eq(&e.rel, &name) || name_eq(&st.notes.titles.folder_path(&e.rel), &name))).min_by_key(|e| e.depth).map(|e| e.rel.clone())
}

/// The day a note was made: what is remembered of it, else what the disk says.
fn created(st: &AppState, rel: &str) -> Option<NaiveDate> {
    let known = st.store.note_created.get(crate::notes::path_key(rel).as_ref()).copied();
    known.or_else(|| crate::notes::ui::home::local_time(std::fs::metadata(st.notes.abs(rel).ok()?).ok()?.created().ok()?).map(|t| t.date()))
}

/// What a request finds. `None` when it names a place there isn't.
fn find(st: &AppState, f: &ask::Find) -> Option<Vec<Item>> {
    let place = f.place.as_deref();
    let list = place.and_then(|p| match_place(&st.store, p.trim_end_matches(" list")));
    let folder = place.and_then(|p| st.store.folders.iter().find(|f| name_eq(&f.name, p)).map(|f| f.id));
    let dir = place.and_then(|p| note_dir(st, p));
    if place.is_some() && list.is_none() && folder.is_none() && dir.is_none() {
        return None;
    }
    let about = f.about.as_deref().map(text::terms);
    let within = |d: NaiveDate| f.days.is_empty() || f.days.iter().any(|(a, b)| (*a..=*b).contains(&d));
    let on = &st.settings;
    let has = |s: State| f.states.contains(&s);
    let mut v: Vec<(Option<NaiveDateTime>, Item)> = Vec::new();

    let of_tasks = on.tasks_section && matches!(f.sort, Sort::Any | Sort::Tasks) && !f.pinned && !(f.dated == Dated::Changed || f.latest);
    for t in st.store.tasks.iter().filter(|_| of_tasks && (place.is_none() || list.is_some() || folder.is_some())) {
        let day = match (f.dated, has(State::Done)) {
            (Dated::Created, _) => Some(t.created),
            (_, true) => t.completed,
            _ => t.due_datetime().or(t.due.map(|d| d.and_time(chrono::NaiveTime::MIN))),
        };
        let fits = t.is_done() == has(State::Done)
            && (f.days.is_empty() || day.is_some_and(|d| within(d.date())))
            && (!has(State::Overdue) || t.is_overdue(st.now))
            && (!has(State::Undated) || t.due.is_none())
            && (!has(State::Repeating) || t.recurrence.is_some())
            && (!has(State::Important) || t.is_important())
            && (!f.starred || t.important)
            && f.priority.is_none_or(|p| t.priority == p)
            && f.tags.iter().all(|tag| t.tags.iter().any(|have| crate::model::tag_eq(have, tag)))
            && about.as_ref().is_none_or(|words| words.iter().all(|w| t.matches(w)))
            && list.is_none_or(|p| t.list == p.list && (p.folder.is_none() || t.folder == p.folder))
            && (list.is_some() || folder.is_none_or(|f| st.store.list(t.list).is_some_and(|l| l.folder == Some(f))));
        if fits {
            v.extend(item(st, &Target::Task(t.id)).map(|it| (day, it)));
        }
    }
    let only_tasks = f.states.iter().any(|s| *s != State::Repeating) || f.priority.is_some() || !f.tags.is_empty() || place.is_some() || f.starred || f.pinned || f.latest || f.dated != Dated::Due;
    let of_events = on.calendar_section && (f.sort == Sort::Events || f.sort == Sort::Any) && !only_tasks;
    let span = Duration::days(366 * 2);
    let stretches = if f.days.is_empty() { vec![(st.today, st.today + Duration::days(366))] } else { f.days.clone() };
    // "Before friday" has no beginning: the latest are what is meant.
    let endless = stretches.iter().any(|(a, _)| *a == NaiveDate::MIN);
    for e in st.events.events.iter().filter(|_| of_events) {
        if (has(State::Repeating) && e.repeat.is_none()) || about.as_ref().is_some_and(|words| !words.iter().all(|w| e.matches(w))) {
            continue;
        }
        let mut times = Vec::new();
        for (a, b) in &stretches {
            let most = if f.days.is_empty() { 1 } else { 7 };
            let mut here = Vec::new();
            let look = |from: NaiveDate, to: NaiveDate, out: &mut Vec<NaiveDateTime>| {
                e.occurrences(from.and_time(chrono::NaiveTime::MIN), to.checked_add_days(Days::new(1)).unwrap_or(to).and_time(chrono::NaiveTime::MIN), out);
            };
            // "After friday" has no end, and repeats go on for ever: two years
            // around now is what a list can show of them. An event that is
            // once is found wherever it is.
            let open_ended = b.signed_duration_since(*a) > span;
            if open_ended && e.repeat.is_none() {
                let len = e.duration();
                let last = if len.is_zero() { e.start } else { e.start + len - Duration::nanoseconds(1) };
                here.extend(Some(e.start).filter(|s| s.date() <= *b && last.date() >= *a));
            } else if open_ended {
                let (from, mut to) = ((*a).max(st.today - span), (*b).min(st.today + span));
                if !endless {
                    look(from, to, &mut here);
                }
                // The last ones are wanted, and only so many are counted from
                // the first on: go back a year at a time.
                while endless && from <= to && here.len() < most {
                    let begin = from.max(to - Duration::days(365));
                    let later = std::mem::take(&mut here);
                    look(begin, to, &mut here);
                    here.extend(later);
                    here.sort_unstable();
                    here.dedup();
                    to = begin - Duration::days(1);
                }
            } else {
                look(*a, *b, &mut here);
            }
            if endless {
                here.drain(..here.len().saturating_sub(most));
            }
            here.truncate(most);
            times.append(&mut here);
        }
        // One that goes on from one day into the next is in both.
        times.sort_unstable();
        times.dedup();
        for at in times {
            v.extend(item(st, &Target::Event(e.id, Some(at))).map(|it| (Some(at), it)));
        }
    }
    let of_notes = on.notes_section && (f.sort == Sort::Notes || (f.sort == Sort::Any && (f.dated == Dated::Changed || f.pinned || f.starred || f.latest)));
    let of_notes = of_notes && f.states.is_empty() && f.priority.is_none() && f.tags.is_empty();
    for e in st.notes.notes().filter(|_| of_notes && (place.is_none() || dir.is_some())) {
        let at = if f.dated == Dated::Created {
            created(st, &e.rel).map(|d| d.and_time(chrono::NaiveTime::MIN))
        } else {
            e.modified.and_then(crate::notes::ui::home::local_time)
        };
        let fits = (f.days.is_empty() || at.is_some_and(|t| within(t.date())))
            && (!f.pinned || st.notes.marks.is_pinned(&e.rel))
            && (!f.starred || st.notes.marks.is_starred(&e.rel))
            && dir.as_ref().is_none_or(|d| crate::notes::ui::is_within(&e.rel, d))
            && about.as_ref().is_none_or(|words| words.iter().all(|w| {
                let w = display_name(w);
                crate::model::contains_ci(&display_name(&e.rel), &w) || crate::model::contains_ci(&display_name(&e.label()), &w)
            }));
        if fits {
            v.extend(item(st, &Target::Note(e.rel.clone())).map(|it| (at, it)));
        }
    }
    // What is to come in order; what is past from the latest back.
    let back = has(State::Done) || f.dated != Dated::Due || f.sort == Sort::Notes || f.latest || (endless && f.sort == Sort::Events);
    v.sort_by(|a, b| {
        let none_last = a.0.is_none().cmp(&b.0.is_none());
        none_last.then_with(|| if back { b.0.cmp(&a.0) } else { a.0.cmp(&b.0) })
    });
    if about.is_some() && v.is_empty() {
        // Words in the text of notes are for the ordinary search to find.
        return None;
    }
    v.truncate(MAX_RESULTS);
    Some(v.into_iter().map(|(_, it)| it).collect())
}

// ---------------------------------------------------------------------------
// Without anything typed
// ---------------------------------------------------------------------------

/// A prefix alone lists everything under it.
fn all_of(st: &AppState, scope: Scope) -> Vec<Item> {
    match scope {
        Scope::Commands => commands(st).into_iter().filter(|c| cmd_available(st, c.cmd)).map(command_item).collect(),
        Scope::Notes if st.settings.notes_section => recent_notes(st, MAX_RESULTS),
        Scope::Tags if st.settings.tasks_section => st.store.all_tags().into_iter().take(MAX_RESULTS).filter_map(|t| item(st, &Target::Tag(t))).collect(),
        Scope::Places if st.settings.tasks_section => {
            let smart = Smart::ALL.map(Target::Smart).into_iter();
            smart.chain(places(st).into_iter().map(|p| p.0)).take(MAX_RESULTS).filter_map(|t| item(st, &t)).collect()
        }
        _ => Vec::new(),
    }
}

fn recent_notes(st: &AppState, n: usize) -> Vec<Item> {
    let mut v: Vec<_> = st.notes.notes().collect();
    v.sort_by_key(|e| std::cmp::Reverse(e.modified));
    v.into_iter().take(n).filter_map(|e| item(st, &Target::Note(e.rel.clone()))).collect()
}

fn home(st: &AppState, with: &With) -> Results {
    let bar = &st.settings.command_bar;
    let mut out: Vec<Item> = Vec::new();
    for part in bar.home.shown::<HomePart>() {
        let (group, items): (Group, Vec<Item>) = match part {
            HomePart::Favourites => (Group::Favourites, bar.favourites.iter().filter_map(|k| Target::from_key(st, k)).filter(|t| section_on(st, t)).filter_map(|t| item(st, &t)).collect()),
            HomePart::Suggested => {
                let used = if bar.learn { with.usage.top(st.today) } else { Vec::new() };
                // Notes have their own part, and tasks come and go.
                let used = used.into_iter().filter(|k| !["note:", "dir:", "task:", "event:"].iter().any(|p| k.starts_with(p)));
                let used = used.filter_map(|k| Target::from_key(st, k)).filter(|t| !matches!(t, Target::Cmd(Cmd::Help)));
                let start = commands(st).into_iter().map(|c| c.cmd).filter(|c| is_suggested(*c)).map(Target::Cmd);
                let mut seen: Vec<Target> = Vec::new();
                for t in used.chain(start) {
                    if section_on(st, &t) && !seen.contains(&t) && !out.iter().any(|i| i.target == t) {
                        seen.push(t);
                    }
                }
                seen.truncate(cap(Scope::All, Group::Suggested, true));
                (Group::Suggested, seen.iter().filter_map(|t| item(st, t)).collect())
            }
            HomePart::UpNext => (Group::UpNext, up_next(st)),
            HomePart::Places if st.settings.tasks_section => {
                let v = places(st).into_iter().map(|p| p.0).filter(|t| !matches!(t, Target::TaskFolder(..)));
                (Group::Places, v.take(cap(Scope::All, Group::Places, true)).filter_map(|t| item(st, &t)).collect())
            }
            HomePart::Recent if st.settings.notes_section => (Group::Notes, recent_notes(st, cap(Scope::All, Group::Notes, true))),
            _ => continue,
        };
        // Once each: what is a favourite doesn't come again below.
        out.extend(items.into_iter().filter(|it| !(group == Group::Suggested && bar.favourites.iter().any(|k| Some(k) == it.target.key().as_ref()))).map(|it| Item { group, ..it }));
    }
    Results { items: out, title: String::new() }
}

/// What today and tomorrow still have: events from now on, then tasks due.
fn up_next(st: &AppState) -> Vec<Item> {
    let mut v: Vec<(NaiveDateTime, Item)> = Vec::new();
    let end = (st.today + Days::new(2)).and_time(chrono::NaiveTime::MIN);
    if st.settings.calendar_section {
        for e in &st.events.events {
            let mut times = Vec::new();
            e.occurrences(st.now, end, &mut times);
            let Some(at) = times.first().filter(|_| st.events.calendar(e.calendar).is_some_and(|c| c.visible)) else { continue };
            v.extend(item(st, &Target::Event(e.id, Some(*at))).map(|it| (*at, it)));
        }
        v.sort_by_key(|(at, _)| *at);
        v.truncate(3);
    }
    if st.settings.tasks_section {
        let mut due: Vec<_> = st.store.tasks.iter().filter(|t| !t.is_done() && !t.is_deferred(st.today) && t.due.is_some_and(|d| d < end.date())).collect();
        due.sort_by_key(|t| (t.due.map(|d| if d == st.today { 0 } else if d < st.today { 1 } else { 2 }), t.due_time.is_none(), t.due_time, std::cmp::Reverse(t.priority), t.due));
        let room = cap(Scope::All, Group::UpNext, true) - v.len();
        v.extend(due.into_iter().take(room).filter_map(|t| Some((st.now, item(st, &Target::Task(t.id))?))));
    }
    v.into_iter().map(|(_, it)| it).collect()
}

/// Lines to try, for "?".
fn examples(st: &AppState, text: &str) -> Vec<Item> {
    let s = &st.settings;
    let (tasks, events, notes, bar) = (s.tasks_section, s.calendar_section, s.notes_section, &s.command_bar);
    let all = [
        (tasks && bar.plain, "add milk tomorrow", "A task, with its date"),
        (tasks && bar.plain, "remind me to call the bank friday 3pm", "A task that is due then"),
        (events && bar.plain, "schedule lunch with Sam friday 1pm", "An event"),
        (notes && bar.plain, "new note Trip ideas", "A note, ready to write in"),
        (tasks && bar.plain, "tasks due this week", "Find by date, #tag, priority or list"),
        (tasks && bar.plain, "overdue", "What is late"),
        (events && bar.plain, "what's on friday", "Events and tasks of a day"),
        (notes && bar.plain, "notes edited yesterday", "Notes by when they changed"),
        (bar.answers, "15% of 240", "Sums and percentages"),
        (bar.answers, "5 miles in km", "Units: length, weight, temperature, time, data"),
        (bar.answers, "days until june 1", "Dates"),
        (bar.plain, "zoom 110", "Change a setting"),
        (bar.plain, "turn off spelling", "Switch a setting"),
        (true, ">", "Only commands and settings"),
        (tasks, "#", "Only tags"),
        (tasks, "@", "Only lists and folders"),
        (notes, "/", "Only notes"),
        (true, "=", "Only sums"),
    ];
    let q = Query::new(text);
    let fits = |t: &str, what: &str| q.is_empty() || q.score(t).is_some() || q.score(what).is_some();
    let rows = all.into_iter().filter(|(on, t, what)| *on && fits(t, what));
    rows.map(|(_, t, what)| Item { detail: what.into(), ..Item::new(Group::Examples, Target::Example(t.into()), t, Icon::Glyph("?")) }).collect()
}

// ---------------------------------------------------------------------------
// Pages: actions and choices
// ---------------------------------------------------------------------------

pub(super) fn page(st: &AppState, page: &Page, text: &str) -> Results {
    let q = Query::new(text);
    let act = |on: &Target, act: Act| {
        let it = item(st, &Target::Act(Box::new(on.clone()), act.clone()))?;
        // Only the action: the page says what it is about.
        Some(Item { group: Group::Page, label: act.label(st, on), detail: String::new(), ..it })
    };
    let mut rows: Vec<Item> = Vec::new();
    // A day typed on the page of days is one to choose, not to look for.
    let mut typed = None;
    let title = match page {
        Page::Actions(on) => {
            rows.extend(on.acts(st).into_iter().filter_map(|a| act(on, a)));
            format!("Actions for {}", name(st, on))
        }
        Page::Values(ix) => {
            let now = options::shown(*ix, &st.settings);
            let row = options::rows().nth(*ix);
            let label = row.as_ref().map_or("", |r| r.label);
            if let Some(kind) = options::kind(*ix) {
                let mut value = |v: Value, more: &str| {
                    let shown = options::name(kind, v);
                    let mut it = Item::new(Group::Page, Target::SetTo(*ix, v), shown.clone(), Icon::Painted(row.as_ref().map_or(crate::icons::Icon::Gear, |r| r.icon)));
                    it.detail = more.to_owned();
                    if now.as_ref() == Some(&shown) {
                        it.value = "Now".into();
                    }
                    if !rows.iter().any(|r| r.label == it.label) {
                        rows.push(it);
                    }
                };
                match kind {
                    Kind::Switch { .. } => [true, false].into_iter().for_each(|on| value(Value::On(on), "")),
                    Kind::Choice { names, .. } => (0..names().len()).for_each(|i| value(Value::Pick(i), "")),
                    Kind::Number { get, min, max, step, .. } => {
                        if let Some(n) = number(text.trim()).filter(|_| !text.trim().is_empty()) {
                            value(Value::Number(n.clamp(*min, *max)), if (*min..=*max).contains(&n) { "" } else { "the nearest it can be" });
                            typed = rows.pop();
                        } else {
                            let current = get(&st.settings);
                            value(Value::Number(current), "type a number, or pick one");
                            for n in [current - step, current + step, current - 2.0 * step, current + 2.0 * step] {
                                if (*min..=*max).contains(&n) {
                                    value(Value::Number(n), "");
                                }
                            }
                            if let Some(v) = options::default(*ix) {
                                value(v, "what it starts as");
                            }
                        }
                    }
                }
            }
            label.to_owned()
        }
        Page::Due(on) => {
            if let Some(When::On(day, time)) = ask::when(text, day_of(st)) {
                typed = act(on, Act::Due(Some((day, time))));
            }
            let today = st.today;
            let week = |n: u64| today.checked_add_days(Days::new(n));
            use chrono::Datelike;
            let into = u64::from(today.weekday().num_days_from_monday());
            let days = [("Today", Some(today)), ("Tomorrow", week(1)), ("This weekend", week(5_u64.saturating_sub(into))), ("Next Monday", week(7 - into)), ("In a week", week(7)), ("In two weeks", week(14))];
            for (label, day) in days {
                let Some(day) = day else { continue };
                if let Some(it) = act(on, Act::Due(Some((day, None)))) {
                    rows.push(Item { label: label.into(), detail: friendly_date(day, today), ..it });
                }
            }
            if matches!(&**on, Target::Task(id) if st.store.task(*id).is_some_and(|t| t.due.is_some())) {
                rows.extend(act(on, Act::Due(None)));
            }
            format!("New day for {}, or type one", name(st, on))
        }
        Page::Places(id) => {
            let on = Target::Task(*id);
            let now = st.store.task(*id).map(crate::model::Task::place);
            for (target, name, _) in places(st) {
                let place = match target {
                    Target::List(l) => TaskPlace::list(l),
                    Target::TaskFolder(l, f) => TaskPlace { list: l, folder: Some(f) },
                    _ => continue,
                };
                if Some(place) == now {
                    continue;
                }
                let (Some(it), Some(look)) = (act(&on, Act::MoveTo(place)), item(st, &target)) else { continue };
                rows.push(Item { label: name, detail: look.detail, icon: look.icon, ..it });
            }
            format!("Move {} to", name(st, &on))
        }
    };
    if !q.is_empty() && typed.is_none() {
        rows.retain_mut(|it| match q.find(&it.label) {
            Some(m) => {
                it.score = m.score;
                it.hl = m.at;
                true
            }
            None => false,
        });
        sort_scored(&mut rows);
    }
    let items = typed.map_or(rows, |it| vec![it]);
    Results { items, title }
}

fn name(st: &AppState, target: &Target) -> String {
    let label = item(st, target).map(|i| i.label).unwrap_or_default();
    format!("\u{201c}{}\u{201d}", ellipsize(&label, 40))
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

/// Sort by score (desc), then shorter label, keeping input order for ties.
fn sort_scored(v: &mut [Item]) {
    v.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.label.chars().count().cmp(&b.label.chars().count())));
}

fn command_item(c: commands::CmdInfo) -> Item {
    let mut it = Item::new(Group::Commands, Target::Cmd(c.cmd), c.label.into_owned(), Icon::Glyph(c.icon));
    if c.detail == "current" {
        it.value = "Now".into();
    } else {
        it.detail = c.detail;
    }
    it.hint = c.hint;
    it
}

/// The row that stands for `target`, or `None` when it is gone.
pub(super) fn item(st: &AppState, target: &Target) -> Option<Item> {
    use crate::icons::Icon as I;
    let new = |group, label: String, icon| Item::new(group, target.clone(), label, icon);
    let mut it = match target {
        Target::Cmd(c) => command_item(commands(st).into_iter().find(|i| i.cmd == *c)?),
        Target::Smart(s) => Item { detail: "Smart list".into(), ..new(Group::Places, s.label().into(), Icon::Glyph(s.icon())) },
        Target::List(id) => {
            let l = st.store.list(*id)?;
            new(Group::Places, l.name.clone(), Icon::Dot(theme::rgb(l.color)))
        }
        Target::Folder(id) => new(Group::Places, st.store.folder(*id)?.name.clone(), Icon::Painted(I::Folder)),
        Target::TaskFolder(l, f) => new(Group::Places, st.store.task_folder(*l, *f)?.name.clone(), Icon::Painted(I::Folder)),
        Target::Tag(tag) => new(Group::Places, tag.clone(), Icon::Painted(I::Hash)),
        Target::Task(id) => task_item(st, st.store.task(*id)?),
        Target::Event(id, at) => {
            let e = st.events.event(*id)?;
            let color = st.events.calendar(e.calendar).map_or(Color32::GRAY, |c| theme::rgb(c.color));
            Item { detail: event_when(st, e, occurrence(e, *at, st.now)), ..new(Group::Events, e.title.clone(), Icon::Dot(color)) }
        }
        Target::Note(rel) | Target::Dir(rel) => {
            let e = st.notes.entries.iter().find(|e| e.rel == *rel)?;
            let parent = rel.rfind('/').map_or("", |i| &rel[..i]);
            let icon = match target {
                Target::Dir(_) if e.is_notebook() => I::Notebook,
                Target::Dir(_) => I::Folder,
                _ => crate::notes::ui::document_icon(e.format),
            };
            let mut it = new(Group::Notes, e.label().into_owned(), Icon::Painted(icon));
            it.detail = match (parent.is_empty(), e.is_dir, e.is_notebook()) {
                (false, ..) => st.notes.titles.folder_path(parent).replace('/', " / "),
                (_, true, true) => "Notebook".into(),
                (_, true, false) => "Folder".into(),
                _ => "Notes".into(),
            };
            it
        }
        Target::NoteLine(rel, line) => Item { detail: format!("line {line}"), ..new(Group::NoteText, st.notes.label(rel).into_owned(), Icon::Painted(I::Find)) },
        Target::Tab(tab) => {
            let (_, name, about, _, icon) = options::tabs().find(|t| t.0 == *tab)?;
            Item { detail: about.into(), ..new(Group::Settings, format!("Settings: {name}"), Icon::Painted(icon)) }
        }
        Target::Setting(ix) => {
            let row = options::rows().nth(*ix)?;
            Item { detail: row.place, value: options::shown(*ix, &st.settings).unwrap_or_default(), ..new(Group::Settings, row.label.into(), Icon::Painted(row.icon)) }
        }
        Target::SetTo(ix, value) => {
            let row = options::rows().nth(*ix)?;
            let kind = options::kind(*ix)?;
            let now = options::shown(*ix, &st.settings).unwrap_or_default();
            let to = options::name(kind, *value);
            let label = match value {
                Value::On(on) => format!("Turn {} {}", if *on { "on" } else { "off" }, lower_first(row.label)),
                _ => format!("{}: {to}", row.label),
            };
            let detail = if now == to { format!("{}, already so", row.place) } else { format!("{}, now {now}", row.place) };
            Item { detail, ..new(Group::Settings, label, Icon::Painted(row.icon)) }
        }
        Target::Answer(a) => new(Group::Answer, a.shown.clone(), Icon::Glyph("=")),
        Target::Make(make) => make_item(st, target, make)?,
        Target::Example(text) => new(Group::Examples, text.clone(), Icon::Glyph("?")),
        Target::Act(on, act) => {
            let of = item(st, on)?;
            let mut it = new(Group::Do, format!("{} \u{201c}{}\u{201d}", act.label(st, on), ellipsize(&of.label, 60)), Icon::Painted(act.icon()));
            if matches!(act, Act::Due(_) | Act::MoveTo(_)) {
                it.label = format!("\u{201c}{}\u{201d}: {}", ellipsize(&of.label, 60), lower_first(&act.label(st, on)));
            }
            it.detail = of.detail;
            it.tone = of.tone;
            it
        }
    };
    if it.group == Group::Places {
        fill_place_detail(st, &mut it);
    }
    Some(it)
}

/// For the middle of a sentence.
fn lower_first(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map(|c| c.to_lowercase().chain(chars).collect()).unwrap_or_default()
}

fn event_when(st: &AppState, e: &crate::events::Event, at: NaiveDateTime) -> String {
    let when = friendly_date(at.date(), st.today);
    if e.all_day { when } else { format!("{when} {}", friendly_time(at.time())) }
}

fn make_item(st: &AppState, target: &Target, make: &Make) -> Option<Item> {
    use crate::icons::Icon as I;
    let quoted = |s: &str| format!("\u{201c}{}\u{201d}", ellipsize(s.trim(), 80));
    let monday = st.settings.week_starts_monday;
    let (label, detail, icon) = match make {
        Make::Task(text, place) => {
            let p = crate::quickadd::parse(text, st.now, monday);
            let mut parts = Vec::new();
            if let Some(d) = p.due {
                parts.push(format!("due {}{}", match friendly_date(d, st.today) {
                    day if day.starts_with("To") => day.to_lowercase(),
                    day => day,
                }, p.due_time.map(|t| format!(" {}", friendly_time(t))).unwrap_or_default()));
            }
            if p.recurrence.is_some() {
                parts.push("repeats".into());
            }
            if let Some(p) = p.priority {
                parts.push(format!("{} priority", p.label().to_lowercase()));
            }
            parts.extend(p.tags.iter().map(|t| format!("#{t}")));
            let list = place.or_else(|| p.list.as_deref().and_then(|l| match_place(&st.store, l))).unwrap_or(TaskPlace::list(st.store.inbox_id()));
            parts.push(format!("in {}", st.store.place_name(list)));
            let title = if p.title.trim().is_empty() { return None } else { p.title };
            (format!("New task {}", quoted(&title)), parts.join(", "), I::Check)
        }
        Make::Event(text) => {
            let slot = event_slot(st, text);
            let d = crate::views::calendar::editor::parse_event(text, &slot, monday, st.settings.calendar_event_minutes)?;
            let mut when = friendly_date(d.start.date(), st.today);
            if !d.all_day {
                when = format!("{when}, {}", crate::events::time_range(d.start, d.end, false));
            }
            if d.repeat.is_some() {
                when.push_str(", repeats");
            }
            (format!("New event {}", quoted(&d.title)), when, I::Calendar)
        }
        Make::Note(title, folder) => {
            let folder = folder.clone().or_else(|| super::actions::note_folder(st));
            let detail = folder.map(|f| format!("in {}", st.notes.titles.folder_path(&f).replace('/', " / "))).unwrap_or_default();
            (format!("New note {}", quoted(title)), detail, I::Page)
        }
        Make::List(name) => {
            let folder = super::commands::context_folder(st).and_then(|f| st.store.folder(f)).map(|f| format!("in {}", f.name));
            (format!("New list {}", quoted(name)), folder.unwrap_or_default(), I::Bullets)
        }
        Make::Folder(name) => (format!("New folder {}", quoted(name)), "for lists".into(), I::NewFolder),
        Make::Notebook(name) => (format!("New notebook {}", quoted(name)), String::new(), I::Notebook),
    };
    Some(Item { detail, ..Item::new(Group::Do, target.clone(), label, Icon::Painted(icon)) })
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
/// The painted icon that stands for a palette glyph, so results match the
/// sidebar and toolbars (and never show a missing-glyph box). Glyphs without
/// a painted counterpart are drawn as text.
pub(super) fn painted_icon(glyph: &str) -> Option<crate::icons::Icon> {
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
        "?" => I::Info,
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
/// The day `at` of an event if it still has it, else its next one.
pub(super) fn occurrence(e: &crate::events::Event, at: Option<NaiveDateTime>, now: NaiveDateTime) -> NaiveDateTime {
    at.filter(|at| e.occurs_at(*at)).unwrap_or_else(|| next_occurrence(e, now))
}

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
