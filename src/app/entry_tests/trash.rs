//! The Trash through the whole window: the notes' is in
//! `trash_dialog_restores_and_confirms_before_emptying`.
use super::*;

fn settle(w: &mut Window) {
    for _ in 0..3 {
        w.frame(vec![]);
    }
}

#[test]
fn a_deleted_list_can_be_undone_or_restored_from_the_tasks_sidebar() {
    let root = std::env::temp_dir().join(format!("magnetite-trash-window-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let mut w = Window::open(&root);
    w.size = egui::vec2(1200.0, 900.0);
    let st = &mut w.app.st;
    st.settings.reduce_motion = true;
    let list = st.store.add_list("Groceries", None);
    let milk = st.store.add_task(list, "Milk");
    st.store.add_task(list, "Bread");
    let inbox = st.store.inbox_id();
    let call = st.store.add_task(inbox, "Call the library");
    st.delete_task_with_undo(call);
    let note = st.notes.create_note("", "Old idea", crate::notes::format::Format::Markdown, "x").unwrap();
    st.notes.trash(&note).unwrap();
    st.toasts.clear();
    st.section = Section::Tasks;
    st.selection = Selection::List(list);
    settle(&mut w);

    MagnetiteApp::run_confirm(&mut w.app.st, ConfirmAction::DeleteList(list));
    settle(&mut w);
    assert!(w.app.st.store.list(list).is_none() && w.shows("Moved “Groceries” to the trash"));
    w.click_text("Undo");
    assert!(w.app.st.store.list(list).is_some() && w.app.st.store.task(milk).is_some());

    // The same after it was saved, from the Trash.
    MagnetiteApp::run_confirm(&mut w.app.st, ConfirmAction::DeleteList(list));
    assert!(w.app.st.save_all());
    w.app.st.toasts.clear();
    settle(&mut w);
    w.click_text("Trash");
    settle(&mut w);
    for text in ["3 items", "Groceries", "List with 2 tasks", "Call the library", "Old idea"] {
        assert!(w.shows(text), "{text}");
    }
    w.click_text("Empty trash…");
    settle(&mut w);
    assert!(w.shows("1 note, 1 task and 1 list will be permanently deleted. This can't be undone."));
    w.click_text("Cancel");
    settle(&mut w);
    let entry = w.app.st.trash.open;
    assert!(entry && crate::trash::count(&mut w.app.st) == 3);

    // Newest first: the list's Restore is the first one or beside its name.
    let out = w.last.as_ref().unwrap();
    let row = super::super::layout_tests::label_center(out, "Groceries");
    let column = super::super::layout_tests::label_center(out, "Restore");
    let restore = egui::pos2(column.x, row.y + 9.0);
    w.press(restore, true);
    w.press(restore, false);
    settle(&mut w);
    let st = &mut w.app.st;
    assert!(!st.trash.open && st.selection == Selection::List(list) && st.store.task(milk).is_some());
    assert_eq!(crate::trash::count(st), 2);

    // Deleting everything takes what was confirmed, of every kind.
    crate::trash::dialog::open(st);
    settle(&mut w);
    w.click_text("Empty trash…");
    settle(&mut w);
    w.click_text("Empty trash");
    settle(&mut w);
    assert!(w.shows("Trash is empty") && w.shows("Permanently deleted 2 items"));
    assert!(w.app.st.notes.trash_items().is_empty() && w.app.st.store.task(milk).is_some());
    drop(w);
    std::fs::remove_dir_all(root).unwrap();
}
