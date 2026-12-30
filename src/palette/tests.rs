use super::actions::activate as run;
use super::*;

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

// --- With AppState (uses a throwaway data folder) -----------------------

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


fn look_with(st: &AppState, query: &str, text: &TextSearch) -> Vec<Item> {
    results::build(st, query, &With { usage: &Usage::default(), text, waiting: false, ans: None }).items
}

fn look(st: &AppState, query: &str) -> Vec<Item> {
    look_with(st, query, &TextSearch::default())
}

fn found_text(st: &AppState, needle: &str) -> TextSearch {
    let mut text = TextSearch::default();
    text.hits = st.notes.search_all(&super::text::terms(needle), |_| true);
    text.needle = needle.into();
    text
}

fn first(st: &AppState, query: &str) -> Item {
    look(st, query).into_iter().next().unwrap_or_else(|| panic!("{query:?} finds nothing"))
}

fn activate(st: &mut AppState, target: &Target) -> After {
    run(&egui::Context::default(), st, target)
}

#[test]
fn composed_and_decomposed_note_queries_find_the_same_notes() {
    let mut t = tmp_state("nfc-threshold");
    let st = &mut t.st;
    st.notes.write("aaaa\u{e9}aaaax.md", "x").unwrap();
    st.notes.scan();
    let found = |st: &AppState, q: &str| look(st, q).iter().any(|i| i.group == Group::Notes);
    assert!(found(st, "/\u{e9}aaaax"));
    assert!(found(st, "/e\u{301}aaaax"));
}

#[test]
fn the_old_customize_command_name_still_finds_shortcuts() {
    let t = tmp_state("customize");
    assert_eq!(first(&t.st, "> customize shortcuts").label, "Keyboard shortcuts");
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
    let items = look(st, "");
    assert!(items.iter().any(|i| i.target == Target::Cmd(Cmd::NewTask)));
    assert!(items.iter().any(|i| i.target == Target::List(math)));
    assert!(items.iter().all(|i| i.group != Group::Tasks));

    // "math": list, folder-qualified list, tasks (open first, done marked).
    let items = look(st, "math");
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
    let items = look(st, "#err");
    assert_eq!(labels(&items), vec![(Group::Places, "errands".to_string())]);
    let items = look(st, ">theme");
    assert!(!items.is_empty() && items.iter().all(|i| matches!(i.group, Group::Commands | Group::Settings)));
    let items = look(st, "@");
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
    assert!(look(st, ">print").iter().any(|i| i.label.contains("Week 2")));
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
    let items = look(st, ">focus");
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
        let items = look(st, &format!("/{query}"));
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
    let items = look(st, "");
    assert!(items.iter().any(|i| i.group == Group::Notes && i.target == Target::Note(rel.clone())));

    // Name match.
    let items = look(st, "/recur");
    assert!(items.iter().all(|i| matches!(i.group, Group::Notes | Group::NoteText)));
    assert_eq!(items[0].target, Target::Note(rel.clone()));

    // Text hits appear only for the needle they were fetched for, and last.
    let text = found_text(st, "call stack");
    let items = look_with(st, "call stack", &text);
    let text_items: Vec<&Item> = items.iter().filter(|i| i.group == Group::NoteText).collect();
    assert_eq!(text_items.len(), 1);
    assert_eq!(text_items[0].target, Target::NoteLine(rel.clone(), 3));
    assert!(text_items[0].detail.contains("line 3"));
    assert!(!text_items[0].hl.is_empty());
    // Only making something of the text comes after it.
    assert!(items.iter().skip_while(|i| i.group != Group::NoteText).all(|i| matches!(i.group, Group::NoteText | Group::Create)));
    let in_text = |q: &str| look_with(st, q, &text).iter().any(|i| i.group == Group::NoteText);
    assert!(in_text("call stack") && !in_text("call stac"));
    // What was found stays while a longer text is searched, if it fits.
    assert!(in_text("call stack bas") && !in_text("call stack x"));

    activate(st, &Target::NoteLine(rel.clone(), 3));
    assert_eq!(st.section, Section::Notes);
    assert_eq!(st.open_note.as_ref().map(|n| n.rel.as_str()), Some(rel.as_str()));
}


/// A list, two tasks, an event and two notes around Wednesday 11 March 2026.
fn sample(tag: &str) -> (TmpState, Id, Id, Id) {
    let mut t = tmp_state(tag);
    let st = &mut t.st;
    let day = |d| NaiveDate::from_ymd_opt(2026, 3, d).unwrap();
    st.now = day(11).and_hms_opt(10, 0, 0).unwrap();
    st.today = day(11);
    st.settings.week_starts_monday = true;
    let list = st.store.add_list("Groceries", None);
    let essay = st.store.add_task(st.store.inbox_id(), "Write history essay");
    st.store.task_mut(essay).unwrap().due = Some(day(12));
    let late = st.store.add_task(list, "Pay rent");
    st.store.task_mut(late).unwrap().due = Some(day(9));
    let cal = st.events.writable_default();
    let start = day(13).and_hms_opt(13, 0, 0).unwrap();
    let event = st.events.insert(crate::events::Event::new(cal, "Lunch with Sam", start, start + chrono::Duration::hours(1)));
    st.notes.create_folder("", "Travel", Some(crate::notes::order::FolderKind::Notebook)).unwrap();
    st.notes.create_note("Travel", "Rome plans", crate::notes::format::Format::Markdown, "# Rome plans\n\nSee the Forum\n").unwrap();
    st.notes.scan();
    (t, essay, late, event)
}

#[test]
fn names_beat_requests_and_requests_beat_loose_matches() {
    let (t, essay, _, event) = sample("order");
    let st = &t.st;
    assert_eq!(first(st, "write history").target, Target::Task(essay));
    assert_eq!(first(st, "history write").target, Target::Task(essay), "any order");
    assert_eq!(first(st, "histroy essay").target, Target::Task(essay), "a typo");
    assert_eq!(first(st, "open rome").target, Target::Note("Travel/Rome plans.md".into()));
    assert_eq!(first(st, "when is lunch").target, Target::Event(event, None));
    assert_eq!(first(st, "settings").target, Target::Cmd(Cmd::Settings));
    assert_eq!(first(st, "travel").target, Target::Dir("Travel".into()));
    assert_eq!(first(st, "today").target, Target::Cmd(Cmd::Go(Smart::Today)));
    assert_eq!(first(st, "notes").target, Target::Cmd(Cmd::GoNotes));
    assert_eq!(first(st, "new task").target, Target::Cmd(Cmd::NewTask));
}

#[test]
fn requests_find_things_by_what_is_known_about_them() {
    let (mut t, essay, late, event) = sample("find");
    let st = &mut t.st;
    let targets = |st: &AppState, q: &str| look(st, q).into_iter().filter(|i| i.group == Group::Found).map(|i| i.target).collect::<Vec<_>>();
    let lunch = NaiveDate::from_ymd_opt(2026, 3, 13).unwrap().and_hms_opt(13, 0, 0);
    assert_eq!(targets(st, "tasks due tomorrow"), [Target::Task(essay)]);
    assert_eq!(targets(st, "overdue"), [Target::Task(late)]);
    assert_eq!(targets(st, "what's this week"), [Target::Task(late), Target::Task(essay), Target::Event(event, lunch)]);
    assert_eq!(targets(st, "what's on friday"), [Target::Event(event, lunch)]);
    assert_eq!(targets(st, "tasks in groceries due this week"), [Target::Task(late)]);
    assert_eq!(targets(st, "notes in travel edited today").len(), 0, "the file is from the real today");
    assert_eq!(targets(st, "recent notes"), [Target::Note("Travel/Rome plans.md".into())]);
    // Nothing found says so, and offers nothing to make of the words.
    let r = results::build(st, "tasks due march 30", &With { usage: &Usage::default(), text: &TextSearch::default(), waiting: false, ans: None });
    assert!(r.items.is_empty(), "{:?}", labels(&r.items));
    assert_eq!(r.title, "No tasks due march 30");
    // A place there isn't makes it an ordinary search.
    assert!(targets(st, "tasks in narnia due today").is_empty());
    st.store.set_status(late, crate::model::Status::Done);
    assert_eq!(targets(st, "done tasks in groceries"), [Target::Task(late)]);
    st.settings.command_bar.plain = false;
    assert!(targets(st, "overdue").is_empty());
}

#[test]
fn makes_tasks_events_lists_and_notes() {
    let (mut t, ..) = sample("make");
    let st = &mut t.st;
    st.selection = Selection::Smart(Smart::Today);
    let it = first(st, "add oat milk friday to groceries");
    assert_eq!(it.group, Group::Do);
    assert_eq!(activate(st, &it.target), After::Close);
    let task = st.store.tasks.last().unwrap().clone();
    assert_eq!((task.title.as_str(), st.store.list(task.list).unwrap().name.as_str()), ("oat milk", "Groceries"));
    assert_eq!(task.due, NaiveDate::from_ymd_opt(2026, 3, 13));
    assert_eq!(st.selection, Selection::Smart(Smart::Today), "stays put");
    assert_eq!(st.selected_task, None);

    let it = first(st, "remind me to call the bank");
    activate(st, &it.target);
    let task = st.store.tasks.last().unwrap();
    assert_eq!((task.title.as_str(), task.due, task.list), ("call the bank", None, st.store.inbox_id()), "not due today because Today shows");

    let it = first(st, "schedule dentist monday 9am");
    assert!(it.detail.contains("9"), "{}", it.detail);
    activate(st, &it.target);
    let e = st.events.events.last().unwrap();
    assert_eq!((e.title.as_str(), e.start), ("dentist", NaiveDate::from_ymd_opt(2026, 3, 16).unwrap().and_hms_opt(9, 0, 0).unwrap()));
    // A time gone by today is tomorrow's.
    let it = first(st, "new event standup 9am");
    activate(st, &it.target);
    assert_eq!(st.events.events.last().unwrap().start.date(), NaiveDate::from_ymd_opt(2026, 3, 12).unwrap());

    let it = first(st, "new note Packing in travel");
    assert_eq!(it.target, Target::Make(Make::Note("Packing".into(), Some("Travel".into()))));
    assert_eq!(it.target.acts(st)[1], Act::MakeOther);
    actions::perform(&egui::Context::default(), st, &it.target, &Act::MakeOther);
    assert!(st.notes.read("Travel/Packing.md").unwrap().starts_with("# Packing"));
    assert!(st.open_note.is_none(), "stays put");
    activate(st, &it.target);
    assert_eq!(st.notes_ui.request_new, Some(crate::notes::ui::NewItem::Titled(Some("Travel".into()), "Packing".into())));

    let it = first(st, "new list Chores");
    activate(st, &it.target);
    assert!(st.store.lists.iter().any(|l| l.name == "Chores"));

    // What nothing matches can still become something; Settings decide what.
    let created = |st: &AppState| look(st, "zebra crossing").into_iter().map(|i| i.group).collect::<Vec<_>>();
    assert_eq!(created(st), [Group::Create; 3]);
    st.settings.command_bar.fallback = "nothing".into();
    assert!(created(st).is_empty());
}

#[test]
fn does_things_to_what_is_named() {
    let (mut t, essay, _, event) = sample("do");
    let st = &mut t.st;
    let go = |st: &mut AppState, q: &str| {
        let it = first(st, q);
        assert_eq!(it.group, Group::Do, "{q:?}: {}", it.label);
        activate(st, &it.target)
    };
    go(st, "move history essay to friday");
    assert_eq!(st.store.task(essay).unwrap().due, NaiveDate::from_ymd_opt(2026, 3, 13));
    go(st, "postpone history essay by 1 week");
    assert_eq!(st.store.task(essay).unwrap().due, NaiveDate::from_ymd_opt(2026, 3, 20));
    go(st, "move essay to groceries");
    assert_eq!(st.store.list(st.store.task(essay).unwrap().list).unwrap().name, "Groceries");
    go(st, "set essay to high priority");
    assert_eq!(st.store.task(essay).unwrap().priority, crate::model::Priority::High);
    go(st, "finish essay");
    assert!(st.store.task(essay).unwrap().is_done());
    go(st, "move lunch to monday");
    assert_eq!(st.events.event(event).unwrap().start, NaiveDate::from_ymd_opt(2026, 3, 16).unwrap().and_hms_opt(13, 0, 0).unwrap());
    go(st, "star rome plans");
    assert!(st.notes.marks.is_starred("Travel/Rome plans.md"));
    // Deleting a note asks; a task can be undone.
    go(st, "delete rome plans");
    assert!(st.confirm.is_some() && st.notes.exists("Travel/Rome plans.md"));
    go(st, "delete essay");
    assert!(st.store.task(essay).is_none());
    // Without a day it asks for one.
    let it = first(st, "reschedule pay rent");
    assert!(matches!(activate(st, &it.target), After::Push(Page::Due(_))));
}

#[test]
fn every_action_runs_on_everything_that_offers_it() {
    let ctx = egui::Context::default();
    let (mut t, essay, _, event) = sample("acts");
    let st = &mut t.st;
    let list = st.store.lists.iter().find(|l| l.name == "Groceries").unwrap().id;
    let targets = [Target::Task(essay), Target::Event(event, None), Target::Note("Travel/Rome plans.md".into()), Target::NoteLine("Travel/Rome plans.md".into(), 3), Target::Dir("Travel".into()), Target::List(list), Target::Setting(0), Target::Smart(Smart::Today)];
    for on in targets {
        let acts = on.acts(st);
        assert!(acts.len() > 1, "{on:?}");
        let page = results::page(st, &Page::Actions(on.clone()), "");
        assert_eq!(page.items.len(), acts.len(), "{on:?}");
        assert!(page.items.iter().all(|i| !i.label.is_empty()));
        for act in acts.iter().filter(|a| !matches!(a, Act::Delete | Act::Reveal)) {
            let known = actions::perform(&ctx, st, &on, act) != After::Stay || *act == Act::ToggleDone;
            assert!(known, "{on:?} {act:?}");
        }
    }
    // Gone things offer nothing and do no harm.
    for gone in [Target::Task(9999), Target::Event(9999, None), Target::List(9999)] {
        activate(st, &gone);
        assert!(results::item(st, &gone).is_none());
    }
    assert!(Target::Task(9999).acts(st).is_empty());
}

fn setting(label: &str) -> usize {
    options::rows().find(|r| r.label == label).unwrap_or_else(|| panic!("{label}")).ix
}

#[test]
fn changes_settings_from_words() {
    let (mut t, ..) = sample("settings");
    let st = &mut t.st;
    let go = |st: &mut AppState, q: &str| {
        let it = first(st, q);
        assert!(matches!(it.target, Target::SetTo(..)), "{q:?}: {:?} {}", it.target, it.label);
        activate(st, &it.target);
    };
    go(st, "turn off check spelling");
    assert!(!st.settings.spell_check);
    go(st, "spell check on");
    assert!(st.settings.spell_check);
    go(st, "focus session 50");
    assert_eq!(st.settings.pomodoro_work_min, 50);
    go(st, "set dark theme to nord");
    assert!(st.settings.dark_theme.contains("nord"), "{}", st.settings.dark_theme);
    go(st, "dracula");
    assert_eq!(st.settings.dark_theme, "dracula");
    assert!(st.settings_dirty);
    // Out of range is not offered.
    assert!(look(st, "focus session 5000").iter().all(|i| !matches!(i.target, Target::SetTo(..))));

    let spelling = Target::Setting(setting("Check spelling"));
    assert_eq!(first(st, "check spelling").target, spelling);
    assert_eq!(activate(st, &spelling), After::Stay);
    assert!(!st.settings.spell_check);
    let theme = setting("Dark theme");
    assert_eq!(activate(st, &Target::Setting(theme)), After::Push(Page::Values(theme)));
    let page = results::page(st, &Page::Values(theme), "");
    assert_eq!(page.items.iter().filter(|i| i.value == "Now").count(), 1);
    let page = results::page(st, &Page::Values(setting("Focus session")), "35");
    assert_eq!(page.items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["35 min"]);

    // The last section stays.
    (st.settings.tasks_section, st.settings.calendar_section) = (false, false);
    assert_eq!(activate(st, &Target::Setting(setting("Notes section"))), After::Stay);
    assert!(st.settings.notes_section);
    // What assistants may do is only ever changed on its page.
    for row in options::rows().filter(|r| r.place.starts_with("AI assistants")) {
        assert!(options::kind(row.ix).is_none(), "{}", row.label);
    }
}

#[test]
fn answers_come_first_and_can_be_gone_on_with() {
    let (mut t, ..) = sample("math");
    let st = &mut t.st;
    let it = first(st, "15% of 240");
    assert_eq!((it.group, it.label.as_str()), (Group::Answer, "36"));
    assert_eq!(it.target.acts(st), [Act::Open, Act::Continue]);
    assert_eq!(first(st, "=7").label, "7");
    let mut p = Palette::default();
    let ctx = egui::Context::default();
    assert!(!p.run(&ctx, st, &it.target, Some(&Act::Continue)));
    assert_eq!((p.query.as_str(), p.ans), ("36 ", Some(36.0)));
    st.settings.command_bar.answers = false;
    assert!(look(st, "15% of 240").iter().all(|i| i.group != Group::Answer));
}

#[test]
fn the_day_and_list_pages_read_what_is_typed() {
    let (t, essay, ..) = sample("pages");
    let st = &t.st;
    let due = Page::Due(Box::new(Target::Task(essay)));
    let labels = |page: &Page, text: &str| results::page(st, page, text).items.into_iter().map(|i| i.label).collect::<Vec<_>>();
    assert_eq!(labels(&due, "").first().map(String::as_str), Some("Today"));
    assert_eq!(labels(&due, "").last().map(String::as_str), Some("Remove due date"));
    assert_eq!(labels(&due, "tom"), ["Due Tomorrow"], "read as a day, and only once");
    assert_eq!(labels(&due, "weeks"), ["In two weeks"]);
    let typed = results::page(st, &due, "mar 30 at 3pm").items;
    assert!(matches!(&typed[..], [Item { target: Target::Act(_, Act::Due(Some((d, Some(_))))), .. }] if *d == NaiveDate::from_ymd_opt(2026, 3, 30).unwrap()));
    assert_eq!(labels(&Page::Places(essay), "groc"), ["Groceries"]);
    assert!(!labels(&Page::Places(essay), "").contains(&"Inbox".to_owned()), "where it already is");
}

#[test]
fn notes_go_by_their_titles_when_files_are_named_otherwise() {
    use crate::notes::names::{Letters, Spaces};
    let mut t = tmp_state("titles");
    let st = &mut t.st;
    st.settings.file_names.letters = Letters::Lowercase;
    st.settings.file_names.spaces = Spaces::Underscore;
    st.notes.naming = st.settings.file_names;
    let folder = st.notes.create_dir("", "School Work").unwrap();
    assert_eq!(folder, "school_work");

    // Made from the bar, in a folder called by its title.
    let it = first(st, "new note Week 1 Intro in school work");
    assert_eq!(it.target, Target::Make(Make::Note("Week 1 Intro".into(), Some(folder))));
    assert!(it.detail.contains("School Work"), "{}", it.detail);
    let ctx = egui::Context::default();
    actions::perform(&ctx, st, &it.target, &Act::MakeOther);
    let rel = "school_work/week_1_intro.md";
    assert!(st.notes.exists(rel));
    assert_eq!(st.notes.title(rel), "Week 1 Intro");

    // Found by its title, by its folder's title and by its file name.
    for query in ["week 1 intro", "school work/week", "school_work/week_1", "week_1_intro"] {
        let it = look(st, query).into_iter().find(|i| i.target == Target::Note(rel.into()));
        let it = it.unwrap_or_else(|| panic!("{query}"));
        assert_eq!((it.label.as_str(), it.detail.as_str()), ("Week 1 Intro", "School Work"), "{query}");
    }
    let copied = |st: &mut AppState, act: Act| {
        let out = ctx.run_ui(egui::RawInput::default(), |ui| {
            actions::perform(ui.ctx(), st, &Target::Note(rel.into()), &act);
        });
        out.platform_output.commands.into_iter().find_map(|c| match c {
            egui::OutputCommand::CopyText(t) => Some(t),
            _ => None,
        })
    };
    assert_eq!(copied(st, Act::CopyLink).as_deref(), Some("[[school_work/week_1_intro|Week 1 Intro]]"));
    assert_eq!(copied(st, Act::Copy).as_deref(), Some("Week 1 Intro"));
}

#[test]
fn favourites_aliases_and_use_shape_the_results() {
    let (mut t, essay, ..) = sample("own");
    let st = &mut t.st;
    // Every kind of thing with a name comes back by it.
    let rome = Target::Note("Travel/Rome plans.md".into());
    let many = [rome.clone(), Target::Cmd(Cmd::Go(Smart::Today)), Target::Cmd(Cmd::Template(crate::notes::ui::Template::Meeting)), Target::Smart(Smart::All), Target::Task(essay), Target::Dir("Travel".into()), Target::Tag("a/b:c".into()), Target::Setting(setting("Zoom")), Target::Tab(SettingsTab::Notes), Target::TaskFolder(3, 4)];
    for target in many {
        assert_eq!(Target::from_key(st, &target.key().unwrap()), Some(target));
    }
    assert_eq!(Target::from_key(st, "cmd:Gone"), None);
    st.settings.command_bar.favourites = vec![rome.key().unwrap(), "note:gone.md".into()];
    let items = look(st, "");
    assert_eq!((items[0].group, &items[0].target), (Group::Favourites, &rome));
    assert_eq!(items.iter().filter(|i| i.group == Group::Favourites).count(), 1);
    assert!(items.iter().any(|i| i.group == Group::UpNext && i.label == "Pay rent"));

    st.settings.command_bar.aliases.insert("hw".into(), "new task {} #homework".into());
    let it = first(st, "hw read chapter 4");
    activate(st, &it.target);
    let task = st.store.tasks.last().unwrap();
    assert_eq!((task.title.as_str(), &task.tags[..]), ("read chapter 4", &["homework".to_owned()][..]));

    // Two that match alike: the used one goes first.
    let a = st.store.add_task(st.store.inbox_id(), "Plan A");
    let b = st.store.add_task(st.store.inbox_id(), "Plan B");
    let tasks = |st: &AppState, usage: &Usage| {
        let with = With { usage, text: &TextSearch::default(), waiting: false, ans: None };
        results::build(st, "plan", &with).items.into_iter().filter(|i| i.group == Group::Tasks).map(|i| i.target).collect::<Vec<_>>()
    };
    let mut usage = Usage::default();
    assert_eq!(tasks(st, &usage), [Target::Task(a), Target::Task(b)]);
    usage.note(Target::Task(b).key().unwrap(), st.today);
    assert_eq!(tasks(st, &usage), [Target::Task(b), Target::Task(a)]);
    st.settings.command_bar.learn = false;
    assert_eq!(tasks(st, &usage), [Target::Task(a), Target::Task(b)]);

    // A source turned off is left out, except where its prefix asks for it.
    use crate::customize::SidebarLayout;
    st.settings.command_bar.sources = SidebarLayout { hidden: vec!["tasks".into()], order: vec!["notes".into(), "tasks".into()] };
    assert!(tasks(st, &usage).is_empty());
    st.settings.command_bar.fixed_order = true;
    let groups: Vec<Group> = look(st, "plan").into_iter().map(|i| i.group).collect();
    assert_eq!(groups[0], Group::Notes);
}

#[test]
fn a_repeating_event_is_changed_on_the_day_shown() {
    let (mut t, _, _, event) = sample("repeats");
    let st = &mut t.st;
    let at = |d| NaiveDate::from_ymd_opt(2026, 3, d).unwrap().and_hms_opt(13, 0, 0).unwrap();
    assert!(look(st, "repeating events").is_empty());
    st.events.event_mut(event).unwrap().repeat = Some(crate::model::Recurrence::simple(1, crate::model::RecurUnit::Week));
    let found = |st: &AppState, q: &str| look(st, q).into_iter().filter(|i| i.group == Group::Found).map(|i| i.target).collect::<Vec<_>>();
    assert_eq!(found(st, "repeating events"), [Target::Event(event, Some(at(13)))]);
    let next = first(st, "events next week").target;
    assert_eq!(next, Target::Event(event, Some(at(20))));
    activate(st, &next);
    assert_eq!(st.cal.jump_to, Some(at(20).date()));
    assert_eq!(next.key(), Some(format!("event:{event}")), "a favourite is the event, not that day");
    // Days far away are the ones asked for, not the nearest that can be shown.
    assert!(found(st, "events on march 16 2030").is_empty(), "a Saturday");
    assert_eq!(found(st, "events on march 15 2030").len(), 1);
}

#[test]
fn completing_a_repeating_task_says_when_it_is_next() {
    let (mut t, essay, ..) = sample("next");
    let st = &mut t.st;
    st.store.task_mut(essay).unwrap().recurrence = Some(crate::model::Recurrence::simple(1, crate::model::RecurUnit::Week));
    actions::perform(&egui::Context::default(), st, &Target::Task(essay), &Act::ToggleDone);
    let said = st.toasts.iter().last().map(|t| t.text.clone()).unwrap();
    assert!(said.contains("Next"), "{said}");
    assert!(!st.store.task(essay).unwrap().is_done());
}

#[test]
fn important_and_created_mean_what_the_app_means() {
    let (mut t, essay, ..) = sample("mean");
    let st = &mut t.st;
    let found = |st: &AppState, q: &str| look(st, q).into_iter().filter(|i| i.group == Group::Found).map(|i| i.target).collect::<Vec<_>>();
    st.store.task_mut(essay).unwrap().priority = crate::model::Priority::High;
    assert_eq!(found(st, "important tasks"), [Target::Task(essay)]);
    let rel = "Travel/Rome plans.md";
    st.store.note_created.insert(crate::notes::path_key(rel).into_owned(), st.today);
    assert_eq!(found(st, "notes created today"), [Target::Note(rel.into())]);
    assert!(found(st, "notes created yesterday").is_empty());
}

#[test]
fn turned_off_sections_contribute_nothing() {
    let (mut t, essay, _, event) = sample("sections");
    let st = &mut t.st;
    st.settings.command_bar.favourites = [Target::Task(essay), Target::Event(event, None), Target::Tag("x".into())].iter().filter_map(Target::key).collect();
    assert_eq!(look(st, "").iter().filter(|i| i.group == Group::Favourites).count(), 3);
    let mut usage = Usage::default();
    usage.note(Target::List(st.store.inbox_id()).key().unwrap(), st.today);
    (st.settings.tasks_section, st.settings.calendar_section) = (false, false);
    let with = With { usage: &usage, text: &TextSearch::default(), waiting: false, ans: None };
    assert!(results::build(st, "", &with).items.iter().all(|i| !matches!(i.target, Target::List(_) | Target::Task(_) | Target::Tag(_) | Target::Event(..))));
    for q in ["", "essay", "lunch", "add milk", "overdue", "pay rent friday", "?", "delete essay", "schedule lunch friday 1pm", "zebra"] {
        for it in look(st, q) {
            let on = if let Target::Act(on, _) = &it.target { on } else { &it.target };
            let of_theirs = matches!(on, Target::Task(_) | Target::Event(..) | Target::List(_) | Target::Make(Make::Task(..) | Make::Event(_) | Make::List(_)));
            assert!(!of_theirs, "{q:?}: {}", it.label);
        }
    }
}

// --- The window ----------------------------------------------------------

struct Window {
    ctx: egui::Context,
    t: TmpState,
}

impl Window {
    fn new(t: TmpState) -> Self {
        let ctx = egui::Context::default();
        ctx.set_fonts(theme::builtin_fonts());
        let mut w = Self { ctx, t };
        w.t.st.palette.open = true;
        w.frame(Vec::new());
        w.frame(Vec::new());
        w
    }

    fn frame(&mut self, events: Vec<egui::Event>) {
        let modifiers = events.iter().find_map(|e| if let egui::Event::Key { modifiers, .. } = e { Some(*modifiers) } else { None }).unwrap_or_default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 700.0))),
            focused: true,
            events,
            modifiers,
            ..Default::default()
        };
        let st = &mut self.t.st;
        let _ = self.ctx.run_ui(input, |ui| show(ui.ctx(), st));
    }

    fn press(&mut self, key: Key, modifiers: Modifiers) {
        self.frame(vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
        self.frame(Vec::new());
    }

    fn type_text(&mut self, text: &str) {
        self.frame(vec![egui::Event::Text(text.into())]);
        self.frame(Vec::new());
    }

    fn p(&self) -> &Palette {
        &self.t.st.palette
    }
}

#[test]
fn keys_open_actions_and_go_back() {
    let (t, essay, ..) = sample("keys");
    let mut w = Window::new(t);
    w.type_text("history essay");
    assert_eq!(w.p().items[0].target, Target::Task(essay));
    w.press(Key::Tab, Modifiers::NONE);
    assert!(matches!(w.p().pages.last(), Some(Layer { page: Page::Actions(_), .. })));
    w.type_text("due");
    w.press(Key::Enter, Modifiers::NONE);
    assert!(matches!(w.p().pages.last(), Some(Layer { page: Page::Due(_), .. })), "{:?}", labels(&w.p().items));
    w.press(Key::Escape, Modifiers::NONE);
    assert_eq!((w.p().pages.len(), w.p().query.as_str()), (1, "due"));
    for _ in 0..3 {
        w.press(Key::Backspace, Modifiers::NONE);
    }
    assert_eq!((w.p().pages.len(), w.p().query.as_str()), (1, ""));
    w.press(Key::Backspace, Modifiers::NONE);
    assert_eq!((w.p().pages.len(), w.p().query.as_str()), (0, "history essay"));
    // The second action from the list; the bar stays for the next one.
    w.press(Key::Enter, Modifiers::COMMAND);
    assert!(w.t.st.store.task(essay).unwrap().is_done() && w.p().open);
    assert!(w.p().items.iter().any(|i| i.target == Target::Task(essay) && i.done), "shown as it is now");
    w.press(Key::Escape, Modifiers::NONE);
    assert!(!w.p().open && w.p().items.capacity() == 0 && w.p().query.is_empty());
    // It remembers what was used, not what was typed.
    let usage = w.t.st.storage.load_bar_usage();
    assert!(usage.boost(&format!("task:{essay}"), w.t.st.today) > 0);
    let file = std::fs::read_to_string(w.t.st.storage.root.join("Settings/command-bar.json")).unwrap();
    assert!(!file.contains("history"), "{file}");
}

#[test]
fn text_in_notes_is_found_while_typing_goes_on() {
    let (t, ..) = sample("live");
    let mut w = Window::new(t);
    w.type_text("the forum");
    let start = Instant::now();
    while !w.p().items.iter().any(|i| i.group == Group::NoteText) {
        assert!(start.elapsed() < Duration::from_secs(20), "{:?}", labels(&w.p().items));
        std::thread::sleep(Duration::from_millis(20));
        w.frame(Vec::new());
    }
    let hit = w.p().items.iter().find(|i| i.group == Group::NoteText).unwrap();
    assert_eq!((hit.label.as_str(), &hit.target), ("See the Forum", &Target::NoteLine("Travel/Rome plans.md".into(), 3)));
}

#[test]
fn nothing_is_made_of_words_before_notes_were_searched() {
    let (t, ..) = sample("wait");
    let mut w = Window::new(t);
    w.type_text("zebra crossing");
    assert!(w.p().items.is_empty(), "{:?}", labels(&w.p().items));
    let start = Instant::now();
    while w.p().items.is_empty() {
        assert!(start.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(20));
        w.frame(Vec::new());
    }
    assert!(w.p().items.iter().all(|i| i.group == Group::Create));
    // What isn't there isn't there with more letters either.
    w.type_text("s");
    assert_eq!(w.p().items[0].group, Group::Create);
}

#[test]
fn enter_before_notes_were_searched_is_not_lost() {
    let (t, ..) = sample("early");
    let mut w = Window::new(t);
    w.type_text("buy milk");
    w.press(Key::Enter, Modifiers::NONE);
    let start = Instant::now();
    while w.p().open {
        assert!(start.elapsed() < Duration::from_secs(20), "{:?}", labels(&w.p().items));
        std::thread::sleep(Duration::from_millis(20));
        w.frame(Vec::new());
    }
    assert_eq!(w.t.st.store.tasks.iter().filter(|t| t.title == "buy milk").count(), 1);

    // It was for what was typed then, not for what is typed since.
    w.t.st.palette.open = true;
    w.frame(Vec::new());
    w.type_text("wash car");
    // (Pressed by hand: a slow computer could be done searching by now.)
    w.t.st.palette.early = Some(Asked::Enter);
    w.type_text("p");
    w.press(Key::Backspace, Modifiers::NONE);
    assert_eq!(w.p().query, "wash car");
    let start = Instant::now();
    while w.p().items.is_empty() {
        assert!(start.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(20));
        w.frame(Vec::new());
    }
    w.frame(Vec::new());
    assert!(w.p().open && !w.t.st.store.tasks.iter().any(|t| t.title.contains("wash")));
}

#[test]
fn words_in_a_notes_name_and_text_are_waited_for() {
    let (t, ..) = sample("both");
    let ctx = egui::Context::default();
    let mut text = TextSearch::default();
    let mut look = |needle: &str| {
        text.start(&ctx, &t.st.notes, needle);
        let start = Instant::now();
        while !text.poll() {
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
        (text.hits.len(), text.settled(&format!("{needle} forum")))
    };
    assert_eq!(look("rome plans"), (0, false), "its name has them; its text may have the rest");
    assert_eq!(look("zebra"), (0, true));
}

#[test]
fn events_of_a_stretch_without_an_end() {
    let (mut t, ..) = sample("open-events");
    let st = &mut t.st;
    let day = |n: i64| st.today + chrono::Duration::days(n);
    let at = |d: NaiveDate, h: u32| d.and_hms_opt(h, 0, 0).unwrap();
    let (yesterday, tomorrow, old) = (day(-1), day(1), day(-3000));
    let calendar = st.events.events[0].calendar;
    let mut add = |title: &str, a: NaiveDateTime, b: NaiveDateTime| {
        st.events.insert(crate::events::Event::new(calendar, title, a, b));
    };
    add("Conference", at(yesterday, 9), at(tomorrow, 17));
    for i in 0..60 {
        let d = old + chrono::Duration::days(i);
        add(&format!("Imported {i}"), at(d, 9), at(d, 10));
    }
    let has = |st: &AppState, q: &str| look(st, q).iter().filter(|i| i.group == Group::Found && i.label == "Conference").count();
    assert_eq!(has(st, "events since today"), 1, "it goes on still");
    assert_eq!(has(st, "events before tomorrow"), 1, "the latest, not the oldest");
    assert_eq!(has(st, "events today and tomorrow"), 1, "once");

    // A daily one that began long ago: the days next to now, and both weeks.
    st.events.events.clear();
    let mut e = crate::events::Event::new(calendar, "Stand-up", at(old, 9), at(old, 10));
    e.repeat = Some(crate::model::Recurrence::simple(1, crate::model::RecurUnit::Day));
    st.events.insert(e);
    let days = |st: &AppState, q: &str| -> Vec<NaiveDate> {
        look(st, q).iter().filter(|i| i.group == Group::Found).filter_map(|i| match i.target { Target::Event(_, Some(at)) => Some(at.date()), _ => None }).collect()
    };
    assert_eq!(days(st, "events before tomorrow").first(), Some(&st.today));
    assert_eq!(days(st, "events this week and next week").len(), 14);
    // One that comes round seldom is looked for further back.
    st.events.events[0].repeat = Some(crate::model::Recurrence::simple(6, crate::model::RecurUnit::Month));
    assert!(days(st, "events before tomorrow").len() >= 3);
    // A daily one that ended, asked about from far ahead: its last days.
    st.events.events[0].repeat = Some(crate::model::Recurrence::simple(1, crate::model::RecurUnit::Day));
    st.events.events[0].repeat_until = Some(day(-200));
    assert_eq!(days(st, "events before next month"), (0..7).map(|n| day(-200 - n)).collect::<Vec<_>>());
    st.events.events[0].repeat_until = Some(day(-363));
    let far = day(-363);
    assert_eq!(days(st, "events before tomorrow"), (0..7).map(|n| far - chrono::Duration::days(n)).collect::<Vec<_>>());
}

#[test]
fn the_second_action_of_a_value_shows_its_setting() {
    let (t, ..) = sample("value");
    let mut w = Window::new(t);
    w.type_text("dark theme");
    w.press(Key::Enter, Modifiers::NONE);
    assert!(matches!(w.p().pages.last(), Some(Layer { page: Page::Values(_), .. })), "{:?}", labels(&w.p().items));
    let before = w.t.st.settings.dark_theme.clone();
    w.press(Key::ArrowDown, Modifiers::NONE);
    w.press(Key::Enter, Modifiers::COMMAND);
    assert!(w.t.st.show_settings && !w.p().open);
    assert_eq!(w.t.st.settings.dark_theme, before);
}

#[test]
fn the_last_search_can_stay() {
    let (mut t, ..) = sample("keep");
    t.st.settings.command_bar.keep_query = true;
    let mut w = Window::new(t);
    w.type_text("essay");
    w.press(Key::Escape, Modifiers::NONE);
    w.t.st.palette.open = true;
    w.frame(Vec::new());
    assert_eq!(w.p().query, "essay");
    // It is selected: typing replaces it.
    w.frame(Vec::new());
    w.type_text("rome");
    assert_eq!(w.p().query, "rome");
}
