//! Split screen through the whole window.
use super::*;
use crate::split::{Request, Side};

fn start(name: &str, notes: &[(&str, &str)]) -> (std::path::PathBuf, Window) {
    let root = std::env::temp_dir().join(format!("magnetite-split-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (rel, text) in notes {
        let path = root.join("Notes database").join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let mut w = Window::open(&root);
    w.size = egui::vec2(1400.0, 800.0);
    w.frame(vec![]);
    w.frame(vec![]);
    (root, w)
}

fn ask(w: &mut Window, request: Request) {
    w.app.st.split.ask(request);
    settle(w);
}

fn settle(w: &mut Window) {
    for _ in 0..4 {
        w.frame(vec![]);
    }
}

fn read(root: &std::path::Path, rel: &str) -> String {
    std::fs::read_to_string(root.join("Notes database").join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn open(w: &Window) -> Option<&str> {
    w.app.st.open_note.as_ref().map(|n| n.rel.as_str())
}

fn beside(w: &Window) -> Option<&str> {
    w.app.st.note_beside().map(|n| n.rel.as_str())
}

/// Click in the middle of the pane that isn't active.
fn click_other(w: &mut Window) {
    let at = w.app.st.split.other_rect().expect("both panes are shown").center();
    w.frame(vec![Event::PointerMoved(at)]);
    w.press(at, true);
    w.press(at, false);
    settle(w);
}

fn type_text(w: &mut Window, text: &str) {
    w.frame(vec![Event::Text(text.into())]);
    settle(w);
}

/// Two notes side by side: `left` active, `right` beside it.
fn two(name: &str, notes: &[(&str, &str)], left: &str, right: &str) -> (std::path::PathBuf, Window) {
    let (root, mut w) = start(name, notes);
    assert!(w.app.st.open_note(left));
    settle(&mut w);
    ask(&mut w, Request::OpenBeside(right.into()));
    assert_eq!((open(&w), beside(&w)), (Some(right), Some(left)));
    ask(&mut w, Request::Switch);
    assert_eq!((open(&w), beside(&w)), (Some(left), Some(right)));
    (root, w)
}

const PAIR: &[(&str, &str)] = &[("Bio/Cells.md", "Cells text\n"), ("Bio/Lab.md", "Lab text, see [[Cells]]\n"), ("Other.md", "Other\n")];

#[test]
fn a_second_pane_opens_beside_and_closes_again() {
    let (root, mut w) = start("open", PAIR);
    assert!(!w.app.st.split.on());
    w.key(Key::Backslash, Modifiers::COMMAND | Modifiers::SHIFT);
    settle(&mut w);
    assert!(w.app.st.split.on() && w.app.st.split.right(), "the new pane is on the right and active");
    // Tasks was open: notes go beside them.
    assert_eq!(w.app.st.section, Section::Notes);
    assert!(!w.app.st.notes_beside());
    let left = w.app.st.split.other_rect().unwrap();
    assert!(left.width() > 400.0 && left.left() > 160.0);

    w.key(Key::F6, Modifiers::NONE);
    settle(&mut w);
    assert_eq!(w.app.st.section, Section::Tasks);
    assert!(!w.app.st.split.right());
    ask(&mut w, Request::SwapSides);
    assert!(w.app.st.split.right() && w.app.st.section == Section::Tasks);

    // Closing keeps the active pane, and the other comes back as it was.
    ask(&mut w, Request::Switch);
    assert!(w.app.st.open_note("Other.md"));
    settle(&mut w);
    ask(&mut w, Request::Close(Side::Active));
    assert!(!w.app.st.split.on() && w.app.st.section == Section::Tasks && open(&w).is_none());
    ask(&mut w, Request::Toggle);
    assert_eq!((w.app.st.section, open(&w)), (Section::Notes, Some("Other.md")));
    drop(w);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn typing_goes_to_the_pane_clicked_last_and_both_notes_are_saved() {
    let (root, mut w) = two("type", PAIR, "Bio/Cells.md", "Bio/Lab.md");
    w.app.st.settings.autosave_secs = 0.0;
    crate::notes::editor::start_writing(&mut w.app.st.editor, 0);
    settle(&mut w);
    type_text(&mut w, "one ");
    click_other(&mut w);
    assert_eq!(open(&w), Some("Bio/Lab.md"), "a click makes its pane active");
    crate::notes::editor::start_writing(&mut w.app.st.editor, 0);
    settle(&mut w);
    type_text(&mut w, "two ");
    w.key(Key::F6, Modifiers::NONE);
    settle(&mut w);
    type_text(&mut w, "three ");
    std::thread::sleep(Duration::from_millis(20));
    settle(&mut w);
    let (cells, lab) = (read(&root, "Bio/Cells.md"), read(&root, "Bio/Lab.md"));
    assert!(cells.contains("one ") && cells.contains("three ") && !cells.contains("two"), "{cells}");
    assert!(lab.starts_with("two Lab text") && !lab.contains("one") && !lab.contains("three"), "{lab}");

    // Undo is each note's own.
    w.key(Key::Z, Modifiers::COMMAND);
    settle(&mut w);
    assert!(!w.app.st.open_note.as_ref().unwrap().text.contains("three"));
    assert!(w.app.st.note_beside().unwrap().text.starts_with("two "));
    drop(w);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_note_is_open_in_one_pane_only() {
    let (root, mut w) = two("once", PAIR, "Bio/Cells.md", "Bio/Lab.md");
    w.app.st.notes_ui.request_note = Some("Bio/Lab.md".into());
    settle(&mut w);
    assert_eq!((open(&w), beside(&w)), (Some("Bio/Lab.md"), Some("Bio/Cells.md")), "its pane became active");

    // Behind another section it moves here, with what was typed in it.
    let n = w.app.st.open_note.as_mut().unwrap();
    n.text.push_str("More\n");
    n.last_edit = Some(Instant::now());
    w.app.st.section = Section::Tasks;
    ask(&mut w, Request::Switch);
    assert!(w.app.st.open_note("Bio/Lab.md"));
    assert_eq!((open(&w), beside(&w)), (Some("Bio/Lab.md"), None));
    assert!(w.app.st.open_note.as_ref().unwrap().text.ends_with("More\n"));
    drop(w);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn files_that_move_change_or_go_are_followed_in_both_panes() {
    use crate::notes::ui::{rename_item, send_to_trash};
    let (root, mut w) = two("follow", PAIR, "Bio/Lab.md", "Bio/Cells.md");
    let type_in = |st: &mut AppState, text: &str| {
        let n = st.open_note.as_mut().unwrap();
        n.text.push_str(text);
        n.last_edit = Some(Instant::now());
    };
    // Rename the note beside: its unsaved text goes along, and the link to
    // it in the active one follows.
    w.app.st.in_other(|st| type_in(st, "Typed\n"));
    assert_eq!(rename_item(&mut w.app.st, "Bio/Cells.md", "Cell biology").unwrap(), "Bio/Cell biology.md");
    assert_eq!(beside(&w), Some("Bio/Cell biology.md"));
    assert!(read(&root, "Bio/Cell biology.md").ends_with("Typed\n"));
    assert!(w.app.st.open_note.as_ref().unwrap().text.contains("[[Cell biology]]"));

    // And the other way about: the link is in the note beside.
    ask(&mut w, Request::Switch);
    assert_eq!(rename_item(&mut w.app.st, "Bio/Cell biology.md", "Cells").unwrap(), "Bio/Cells.md");
    assert!(w.app.st.note_beside().unwrap().text.contains("[[Cells]]"));

    // A folder with both.
    type_in(&mut w.app.st, "Here\n");
    w.app.st.in_other(|st| type_in(st, "There\n"));
    assert_eq!(rename_item(&mut w.app.st, "Bio", "Biology").unwrap(), "Biology");
    assert_eq!((open(&w), beside(&w)), (Some("Biology/Cells.md"), Some("Biology/Lab.md")));
    assert!(read(&root, "Biology/Cells.md").ends_with("Here\n") && read(&root, "Biology/Lab.md").ends_with("There\n"));

    // Another program changes the note beside.
    settle(&mut w);
    w.app.st.save_all();
    std::fs::write(root.join("Notes database/Biology/Lab.md"), "From outside\n").unwrap();
    crate::notes::ui::look_again(&mut w.app.st);
    assert_eq!(w.app.st.note_beside().unwrap().text, "From outside\n");

    send_to_trash(&mut w.app.st, "Biology").unwrap();
    assert_eq!((open(&w), beside(&w)), (None, None));
    settle(&mut w);
    // Nothing was set aside as another version of a note.
    let left: Vec<String> = w.app.st.notes.notes().map(|n| n.rel.clone()).collect();
    assert_eq!(left, ["Other.md"]);
    drop(w);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn closing_a_pane_and_the_window_saves_both_notes() {
    let (root, mut w) = two("close", PAIR, "Bio/Cells.md", "Bio/Lab.md");
    w.app.st.settings.autosave_secs = 600.0;
    let add = |st: &mut AppState, text: &str| {
        let n = st.open_note.as_mut().unwrap();
        n.text.push_str(text);
        n.last_edit = Some(Instant::now());
    };
    w.app.st.in_other(|st| add(st, "Beside\n"));
    ask(&mut w, Request::Toggle);
    assert!(!w.app.st.split.on() && open(&w) == Some("Bio/Cells.md"));
    assert!(read(&root, "Bio/Lab.md").ends_with("Beside\n"));

    ask(&mut w, Request::OpenBeside("Bio/Lab.md".into()));
    add(&mut w.app.st, "Active\n");
    w.app.st.in_other(|st| add(st, "Other\n"));
    w.close_with(vec![]);
    settle(&mut w);
    assert!(read(&root, "Bio/Lab.md").ends_with("Active\n") && read(&root, "Bio/Cells.md").ends_with("Other\n"));
    drop(w);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn both_panes_come_back_where_they_were() {
    let (root, mut w) = start("resume", PAIR);
    w.app.st.settings.startup_section = crate::model::StartSection::Last.id().into();
    assert!(w.app.st.open_note("Other.md"));
    settle(&mut w);
    ask(&mut w, Request::OpenBeside("Bio/Lab.md".into()));
    ask(&mut w, Request::SwapSides);
    w.app.st.in_other(|st| st.section = Section::Calendar);
    settle(&mut w);
    assert!(w.app.st.save_all());
    settle(&mut w);
    assert!(!w.app.st.settings_dirty, "nothing more to remember");
    drop(w);

    let mut w = Window::open(&root);
    w.size = egui::vec2(1400.0, 800.0);
    settle(&mut w);
    assert_eq!((w.app.st.section, open(&w)), (Section::Notes, Some("Bio/Lab.md")));
    assert!(!w.app.st.split.right(), "the active pane is on the left again");
    let there = w.app.st.in_other(|st| (st.section, st.open_note.as_ref().map(|n| n.rel.clone())));
    assert_eq!(there, Some((Section::Calendar, Some("Other.md".into()))));
    drop(w);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_narrow_window_shows_a_pane_at_a_time() {
    let (root, mut w) = two("narrow", PAIR, "Bio/Cells.md", "Bio/Lab.md");
    w.size = egui::vec2(760.0, 600.0);
    settle(&mut w);
    assert!(w.app.st.split.other_rect().is_none());
    assert!(w.shows("Notes: Cells"));
    w.click_text("Notes: Lab");
    settle(&mut w);
    assert_eq!(open(&w), Some("Bio/Lab.md"));
    drop(w);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn keys_and_clicks_in_one_pane_leave_the_other_alone() {
    let (root, mut w) = start("keys", PAIR);
    let inbox = w.app.st.store.inbox_id();
    let first = w.app.st.store.add_task(inbox, "First task");
    w.app.st.selection = Selection::List(inbox);
    settle(&mut w);
    ask(&mut w, Request::Toggle);
    assert!(w.app.st.open_note("Bio/Cells.md"));
    // Tasks beside the note, with a task picked: Delete is for the note.
    w.app.st.in_other(|st| st.select_task(first));
    settle(&mut w);
    crate::notes::editor::start_writing(&mut w.app.st.editor, 0);
    settle(&mut w);
    w.key(Key::Delete, Modifiers::NONE);
    w.key(Key::Space, Modifiers::NONE);
    assert!(w.app.st.store.task(first).is_some_and(|t| !t.is_done()));
    // Two task lists, each with its own.
    w.app.st.section = Section::Tasks;
    w.app.st.selection = Selection::Smart(Smart::All);
    settle(&mut w);
    assert!(w.app.st.selected_task.is_none());
    assert_eq!(w.app.st.in_other(|st| (st.selection.clone(), st.selected_task)), Some((Selection::List(inbox), Some(first))));
    // Gone from both when it is deleted in one.
    w.app.st.delete_task_with_undo(first);
    settle(&mut w);
    assert_eq!(w.app.st.in_other(|st| st.selected_task), Some(None));
    drop(w);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_task_half_typed_in_a_closed_pane_goes_on_in_the_other() {
    let (root, mut w) = start("half-typed", &[]);
    ask(&mut w, Request::Toggle);
    w.app.st.section = Section::Tasks;
    w.app.st.quick_add_text = "Buy mi".into();
    w.app.st.quick_add_folder = Some(7);
    ask(&mut w, Request::Close(Side::Active));
    assert!(!w.app.st.split.on());
    assert_eq!(w.app.st.quick_add_text, "Buy mi");
    assert_eq!(w.app.st.quick_add_folder, Some(7), "and the folder it was for");
    drop(w);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn text_typed_as_its_pane_is_left_is_saved() {
    for width in [760.0, 1400.0] {
        let (root, mut w) = two(&format!("last-key-{width}"), PAIR, "Bio/Cells.md", "Bio/Lab.md");
        w.size = egui::vec2(width, 600.0);
        crate::notes::editor::start_writing(&mut w.app.st.editor, 0);
        settle(&mut w);
        w.frame(vec![Event::Text("q".into())]);
        w.frame(vec![Event::Text("z ".into())]);
        w.app.st.split.ask(Request::Switch);
        w.frame(vec![]);
        w.app.st.split.ask(Request::Close(Side::Other));
        for _ in 0..40 {
            w.frame(vec![]);
        }
        assert!(!w.app.st.split.on() && open(&w) == Some("Bio/Lab.md"));
        assert!(read(&root, "Bio/Cells.md").starts_with("qz Cells"), "{width}: {}", read(&root, "Bio/Cells.md"));
        drop(w);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn home_pages_show_in_both_panes_and_come_back() {
    let (root, mut w) = start("home-pages", &[]);
    w.app.st.settings.startup_section = crate::model::StartSection::Last.id().into();
    w.app.st.go_task_home();
    ask(&mut w, Request::Toggle);
    w.app.st.go_task_home();
    settle(&mut w);
    // The narrowest panes too, and the calendar's page beside the tasks'.
    w.app.st.settings.split_ratio = 0.1;
    settle(&mut w);
    w.app.st.section = Section::Calendar;
    views::calendar::planner::set_home(&mut w.app.st, true);
    settle(&mut w);
    assert!(w.app.st.save_all());
    drop(w);
    let mut w = Window::open(&root);
    w.size = egui::vec2(1400.0, 800.0);
    settle(&mut w);
    let there = w.app.st.in_other(|st| (st.section, st.selection.clone()));
    assert_eq!(there, Some((Section::Tasks, crate::state::Selection::Home)));
    assert_eq!((w.app.st.section, &w.app.st.selection), (Section::Calendar, &crate::state::Selection::Home));
    assert!(!w.app.st.settings_dirty, "nothing new to remember");
    drop(w);
    let _ = std::fs::remove_dir_all(root);
}

/// Typing that comes faster than the frames waits in the editor, which only
/// writes it while it has the keyboard.
#[test]
fn typing_that_still_waits_goes_in_before_its_pane_is_left() {
    let key = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
    for width in [760.0, 1400.0] {
        let (root, mut w) = two(&format!("queued-{width}"), PAIR, "Bio/Cells.md", "Bio/Lab.md");
        w.size = egui::vec2(width, 600.0);
        settle(&mut w);
        crate::notes::editor::start_writing(&mut w.app.st.editor, 0);
        settle(&mut w);
        let enter = || vec![Event::Text("a".into()), key(Key::Enter)];
        w.frame([enter(), enter(), enter(), vec![Event::Text("end ".into())]].concat());
        assert!(crate::notes::editor::queued(&w.app.st.editor) > 0, "some of it waits");
        w.app.st.split.ask(Request::Switch);
        for _ in 0..40 {
            w.frame(vec![]);
        }
        assert_eq!(open(&w), Some("Bio/Lab.md"));
        assert!(w.app.st.save_all());
        let text = read(&root, "Bio/Cells.md");
        assert!(text.matches('a').count() >= 3 && text.contains("end Cells"), "{width}: {text}");
        drop(w);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn a_pane_waiting_to_close_stays_the_one_that_closes() {
    let (root, mut w) = two("same-pane", PAIR, "Bio/Cells.md", "Bio/Lab.md");
    w.app.st.split.ask(Request::Close(Side::Active));
    w.app.st.activate();
    settle(&mut w);
    assert!(!w.app.st.split.on() && open(&w) == Some("Bio/Lab.md"));
    drop(w);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_click_on_the_other_panes_event_popup_goes_to_it() {
    let (root, mut w) = start("popup", &[]);
    ask(&mut w, Request::Toggle);
    for second in [true, false] {
        assert_eq!(w.app.st.split.second(), second);
        w.app.st.section = Section::Calendar;
        w.app.st.cal.request_new_event = true;
        settle(&mut w);
        assert!(w.app.st.cal.new_event.is_some());
        w.key(Key::F6, Modifiers::NONE);
        settle(&mut w);
        assert!(w.app.st.cal.new_event.is_none(), "it stays with its pane");
        let popup = crate::views::calendar::editor::POPUP_ID;
        let id = if second { Id::new(popup).with("second pane") } else { Id::new(popup) };
        let at = w.ctx.memory(|m| m.area_rect(id)).unwrap().center();
        w.frame(vec![Event::PointerMoved(at)]);
        w.press(at, true);
        w.press(at, false);
        settle(&mut w);
        assert!(w.app.st.cal.new_event.is_some(), "its pane is active again");
        w.app.st.cal.new_event = None;
        ask(&mut w, Request::Switch);
    }
    drop(w);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn saving_covers_links_changed_by_the_other_panes_rename() {
    let (root, mut w) = two("links", PAIR, "Bio/Lab.md", "Bio/Cells.md");
    w.app.st.settings.autosave_secs = 600.0;
    w.app.st.in_other(|st| {
        crate::notes::ui::rename_item(st, "Bio/Cells.md", "Tissue").unwrap();
    });
    assert!(w.app.st.save_all());
    assert!(!w.app.st.open_note.as_ref().unwrap().is_dirty() && !w.app.st.note_beside().unwrap().is_dirty());
    assert!(read(&root, "Bio/Lab.md").contains("[[Tissue"));
    drop(w);
    std::fs::remove_dir_all(root).unwrap();
}

/// The same when the other pane is clicked, before the queue is through or in
/// the very frame of the typing. What is typed next goes to the other note.
#[test]
fn typing_that_still_waits_goes_in_before_the_other_pane_is_clicked() {
    let key = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
    for (i, (markdown, at_once)) in [(false, false), (false, true), (true, false), (true, true)].into_iter().enumerate() {
        let (root, mut w) = two(&format!("click-queued-{i}"), PAIR, "Bio/Cells.md", "Bio/Lab.md");
        w.app.st.settings.editor_markdown = markdown;
        settle(&mut w);
        crate::notes::editor::start_writing(&mut w.app.st.editor, 0);
        settle(&mut w);
        // More commands than a pane waits frames for.
        let mut events: Vec<Event> = (0..40).flat_map(|_| [Event::Text("a".into()), key(Key::Enter)]).collect();
        events.push(Event::Text("end ".into()));
        if !at_once {
            w.frame(std::mem::take(&mut events));
            assert!(crate::notes::editor::queued(&w.app.st.editor) > 0, "some of it waits");
        }
        let pos = w.app.st.split.other_rect().unwrap().center();
        let button = |pressed| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        events.extend([Event::PointerMoved(pos), button(true), button(false), Event::Text("there".into())]);
        w.through_clicks(events);
        assert_eq!((open(&w), beside(&w)), (Some("Bio/Lab.md"), Some("Bio/Cells.md")));
        assert!(w.app.st.save_all());
        let (cells, lab) = (read(&root, "Bio/Cells.md"), read(&root, "Bio/Lab.md"));
        assert!(cells.matches('a').count() == 40 && cells.contains("end Cells") && !cells.contains("there"), "{markdown} {at_once}: {cells}");
        assert!(lab.contains("there") && !lab.contains("end "), "{markdown} {at_once}: {lab}");
        drop(w);
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// The keys and a click both go to the other pane, and wait for the same typing.
#[test]
fn a_click_and_a_switch_to_the_same_pane_end_there() {
    let key = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
    for markdown in [false, true] {
        let (root, mut w) = two(&format!("click-and-switch-{markdown}"), PAIR, "Bio/Cells.md", "Bio/Lab.md");
        // A note would take the keyboard, and so its pane, by itself.
        w.app.st.in_other(|st| st.section = Section::Tasks);
        w.app.st.settings.editor_markdown = markdown;
        settle(&mut w);
        crate::notes::editor::start_writing(&mut w.app.st.editor, 0);
        settle(&mut w);
        w.frame((0..8).flat_map(|_| [Event::Text("a".into()), key(Key::Enter)]).collect());
        assert!(crate::notes::editor::queued(&w.app.st.editor) > 0, "some of it waits");
        w.app.st.split.ask(Request::Switch);
        // On the strip, where nothing takes the keyboard.
        let pos = w.app.st.split.other_rect().unwrap().center_top() + egui::vec2(0.0, 8.0);
        let button = |pressed| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        w.through_clicks(vec![Event::PointerMoved(pos), button(true), button(false)]);
        assert_eq!((w.app.st.section, beside(&w)), (Section::Tasks, Some("Bio/Cells.md")));
        drop(w);
        std::fs::remove_dir_all(root).unwrap();
    }
}
