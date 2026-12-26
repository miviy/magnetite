//! The Tasks home page: what is due, planned and important, today's events,
//! and the way to each list. What it shows and in which order is chosen on
//! the page itself (`crate::home`) or in Settings > Layout.
//!
//! It only shows tasks: every row is the same task as in its list, and every
//! caption opens the list or view it is a part of.

use std::collections::HashMap;

use chrono::Duration;
use eframe::egui;

use crate::customize::{HomeSection, TaskHome};
use crate::home::{self, Due, TaskLook};
use crate::icons::Icon;
use crate::model::{Id, Smart, Task, ViewMode};
use crate::state::{priority_rank, AppState, Section, Selection};
use crate::theme::{self, Palette};
use crate::widgets::NavMark;

/// Tasks shown before "Show all".
const FEW: usize = 8;
/// Lists and tags shown before "Show all".
const FEW_LINKS: usize = 12;

/// What the page's sections show, worked out in one pass over the tasks.
#[derive(Default)]
struct Found {
    today: Tasks,
    plan: Vec<(Id, bool)>,
    week: Tasks,
    someday: Tasks,
    important: Tasks,
    done: Tasks,
    /// Open tasks in each list and with each tag.
    lists: HashMap<Id, usize>,
    tags: Vec<(String, usize)>,
}

/// The first tasks of a section, each with whether it is done, and how many
/// there are.
#[derive(Default)]
struct Tasks {
    first: Vec<(Id, bool)>,
    len: usize,
}

impl Tasks {
    fn new<K: Ord>(tasks: Vec<&Task>, key: impl Fn(&Task) -> K) -> Self {
        let (first, len) = home::first_by(tasks, FEW + 1, |t| key(t));
        let first = first[..home::shown_of(len, FEW, false)].iter().map(|t| (t.id, t.is_done())).collect();
        Self { first, len }
    }
}

/// `lingering`: tasks completed a moment ago, which keep their places.
fn find(st: &AppState, sections: &[TaskHome], lingering: &[Id]) -> Found {
    let has = |s| sections.contains(&s);
    let (today, week) = (st.today, st.today + Duration::days(7));
    let recent = st.today - Duration::days(6);
    let mut found = Found::default();
    let (mut due, mut soon, mut someday, mut important, mut done) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut tags: HashMap<String, (String, usize)> = HashMap::new();
    let (tagged, completed) = (has(TaskHome::Tags), has(TaskHome::Done));
    for t in &st.store.tasks {
        if t.is_done() {
            if completed && t.completed.is_some_and(|c| c.date() >= recent) {
                done.push(t);
            }
            if !lingering.contains(&t.id) {
                continue;
            }
        } else {
            *found.lists.entry(t.list).or_default() += 1;
            if tagged {
                for tag in &t.tags {
                    tags.entry(tag.to_lowercase()).or_insert_with(|| (tag.clone(), 0)).1 += 1;
                }
            }
        }
        if t.is_important() {
            important.push(t);
        }
        if t.is_deferred(today) {
            continue;
        }
        match t.due {
            Some(d) if d <= today => due.push(t),
            Some(d) if d <= week => soon.push(t),
            Some(_) => {}
            None => someday.push(t),
        }
    }
    // Dated first by when they are due (no time: before the day's times),
    // then by priority and the order of their lists.
    let by_due = |t: &Task| (t.due.is_none(), t.due, t.due_time, priority_rank(t.priority), t.order, t.id);
    let by_priority = |t: &Task| (priority_rank(t.priority), !t.important, t.order, t.id);
    if has(TaskHome::Today) {
        found.today = Tasks::new(due, by_due);
    }
    if has(TaskHome::Week) {
        found.week = Tasks::new(soon, by_due);
    }
    if has(TaskHome::Someday) {
        found.someday = Tasks::new(someday, by_priority);
    }
    if has(TaskHome::Important) {
        found.important = Tasks::new(important, by_due);
    }
    found.done = Tasks::new(done, |t| (std::cmp::Reverse(t.completed), t.id));
    if has(TaskHome::Plan) {
        found.plan = planned(st);
    }
    let mut tags: Vec<(String, usize)> = tags.into_values().collect();
    tags.sort_unstable_by_key(|(name, _)| name.to_lowercase());
    st.store.sort_tags(&mut tags);
    found.tags = tags;
    found
}

/// Today's plan in its own order, each task with whether it is done today.
pub fn planned(st: &AppState) -> Vec<(Id, bool)> {
    st.plan.day(st.today).iter().filter_map(|e| st.store.task(e.task).map(|t| (e.task, crate::plan::is_done(e, t)))).collect()
}

pub fn show(ui: &mut egui::Ui, st: &mut AppState) {
    let pal = theme::palette(ui, &st.settings);
    let ctx = ui.ctx().clone();
    home::page(ui, "tasks_home", |ui| {
        let date = st.today.format("%A, %B %-d").to_string();
        home::header::<TaskHome>(ui, st, "Tasks", &date, &pal, None);
        crate::quickadd::quick_add_bar(ui, st);
        ui.add_space(12.0);
        let shown: Vec<TaskHome> = st.settings.task_home.shown::<TaskHome>().into_iter().filter(|s| s.available(&st.settings)).collect();
        let lingering = home::lingering(ui);
        let found = find(st, &shown, &lingering);
        let events = if shown.contains(&TaskHome::Events) { super::calendar::home::today_events(st) } else { Vec::new() };
        let sections: Vec<TaskHome> = shown
            .into_iter()
            .filter(|s| match s {
                // Says that the day is clear, which is worth knowing.
                TaskHome::Today => true,
                TaskHome::Plan => !found.plan.is_empty(),
                TaskHome::Week => found.week.len > 0,
                TaskHome::Someday => found.someday.len > 0,
                TaskHome::Events => !events.is_empty(),
                TaskHome::Important => found.important.len > 0,
                TaskHome::Lists => true,
                TaskHome::Tags => !found.tags.is_empty(),
                TaskHome::Done => found.done.len > 0,
            })
            .collect();
        if sections.is_empty() && home::nothing::<TaskHome>(ui, &st.settings, &pal) {
            home::set_layout::<TaskHome>(st, Default::default());
        }
        home::columns(ui, &sections, None, true, |ui, section| match section {
            TaskHome::Today => {
                tasks(ui, st, section, &found.today, "Open Today", Due::TimeOnly, &pal, |st| go(st, Selection::Smart(Smart::Today)));
                if found.today.len == 0 {
                    home::note(ui, "Nothing due today", &pal);
                }
            }
            TaskHome::Week => tasks(ui, st, section, &found.week, "Open Upcoming", Due::Shown, &pal, |st| go(st, Selection::Smart(Smart::Upcoming))),
            TaskHome::Someday => tasks(ui, st, section, &found.someday, "Open Someday", Due::Shown, &pal, |st| go(st, Selection::Smart(Smart::Someday))),
            TaskHome::Important => tasks(ui, st, section, &found.important, "Open Important", Due::Shown, &pal, |st| go(st, Selection::Smart(Smart::Important))),
            TaskHome::Done => tasks(ui, st, section, &found.done, "Open Completed", Due::Hidden, &pal, |st| go(st, Selection::Smart(Smart::Completed))),
            TaskHome::Plan => {
                let len = found.plan.len();
                let plan = Tasks { first: found.plan[..home::shown_of(len, FEW, false)].to_vec(), len };
                tasks(ui, st, section, &plan, "Open the Plan view", Due::TimeOnly, &pal, |st| open_plan(&ctx, st));
            }
            TaskHome::Events => {
                if home::caption(ui, "Today's events", Some("Open the calendar"), &pal) {
                    st.section = Section::Calendar;
                }
                super::calendar::home::event_rows(ui, st, &events, &pal);
            }
            TaskHome::Lists => lists(ui, st, &found, &pal),
            TaskHome::Tags => tags(ui, st, &found, &pal),
        });
    });
}

fn go(st: &mut AppState, selection: Selection) {
    st.selected_task = None;
    st.selection = selection;
    st.filter.clear();
}

/// Show today in the Plan view.
pub fn open_plan(ctx: &egui::Context, st: &mut AppState) {
    st.section = Section::Tasks;
    if st.selection == Selection::Home {
        go(st, Selection::Smart(Smart::Today));
    }
    st.set_view(ViewMode::Plan);
    super::plan::show_today(ctx, st.today);
}

/// A caption, the first of its tasks, and the way to the rest.
#[allow(clippy::too_many_arguments)]
fn tasks(ui: &mut egui::Ui, st: &mut AppState, section: TaskHome, list: &Tasks, tip: &str, due: Due, pal: &Palette, open: impl Fn(&mut AppState)) {
    use crate::customize::LayoutItem;
    let mut all = home::caption(ui, section.label(), Some(tip), pal);
    for &(id, done) in &list.first {
        home::task_row(ui, st, id, TaskLook { done, due, planned: section == TaskHome::Plan, ..Default::default() }, pal);
    }
    if list.len > list.first.len() {
        all |= home::more_button(ui, format!("Show all {}", list.len), pal);
    }
    if all {
        open(st);
    }
}

/// Every list with its open tasks, in the sidebar's order.
fn lists(ui: &mut egui::Ui, st: &mut AppState, found: &Found, pal: &Palette) {
    home::caption(ui, "Lists", None, pal);
    let folders = std::iter::once(None).chain(st.store.folders_sorted().into_iter().map(|f| Some(f.id)));
    let lists: Vec<(Id, String, [u8; 3])> = folders.flat_map(|f| st.store.lists_in(f)).map(|l| (l.id, l.name.clone(), l.color)).collect();
    expandable(ui, &lists, pal, |ui, (id, name, color)| {
        let count = found.lists.get(id).copied().unwrap_or_default();
        if home::link_row(ui, id, NavMark::Dot(theme::rgb(*color)), name, count, pal).clicked() {
            go(st, Selection::List(*id));
        }
    });
}

fn tags(ui: &mut egui::Ui, st: &mut AppState, found: &Found, pal: &Palette) {
    home::caption(ui, "Tags", None, pal);
    expandable(ui, &found.tags, pal, |ui, (tag, count)| {
        let mark = NavMark::Icon(Icon::Hash, Some(theme::rgb(st.store.tag_color(tag))));
        if home::link_row(ui, tag, mark, tag, *count, pal).clicked() {
            go(st, Selection::Tag(tag.clone()));
        }
    });
}

/// Rows of which only the first show until the rest are asked for.
fn expandable<T>(ui: &mut egui::Ui, rows: &[T], pal: &Palette, mut row: impl FnMut(&mut egui::Ui, &T)) {
    let id = ui.id().with("all");
    let mut all = ui.data(|d| d.get_temp::<bool>(id).unwrap_or_default());
    for r in &rows[..home::shown_of(rows.len(), FEW_LINKS, all)] {
        row(ui, r);
    }
    if home::shown_of(rows.len(), FEW_LINKS, false) < rows.len() {
        let text = if all { "Show fewer".to_owned() } else { format!("Show all {}", rows.len()) };
        if home::more_button(ui, text, pal) {
            all = !all;
            ui.data_mut(|d| d.insert_temp(id, all));
        }
    }
}
