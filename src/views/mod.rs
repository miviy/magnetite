//! Task views. Each view module exposes `pub fn show(ui: &mut egui::Ui, st: &mut AppState)`.

pub mod calendar;
pub mod detail;
pub mod history;
pub mod home;
pub mod kanban;
pub mod list;
pub mod matrix;
pub mod plan;
pub mod tags;

use chrono::Duration;
use eframe::egui;

use crate::model::{Id, Priority, Status, TaskPlace};
use crate::state::{AppState, Confirm, ConfirmAction, NameDialog, Selection};

/// Drag-and-drop payload for a task. Every view uses this type, so a task can
/// be dragged from any view onto a list in the sidebar (moves it there),
/// between Board columns, Matrix quadrants or Calendar days.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DragTask(pub Id);

/// Keep a details panel's contents clear of its scroll bar, which floats over
/// the right edge. The panel's own margin is smaller by as much.
pub fn beside_scroll_bar(ui: &mut egui::Ui) {
    ui.set_max_width(ui.available_width() - f32::from(crate::theme::SCROLL_ROOM));
}

/// Start adding a task to a folder inside `list`: in the list's own window
/// it stays there, from anywhere else the folder is shown.
pub fn add_to_folder(st: &mut AppState, list: Id, folder: Id) {
    let sel = Selection::TaskFolder { list, folder };
    if st.selection == Selection::List(list) {
        st.quick_add_folder = Some(folder);
    } else if st.selection != sel {
        st.selected_task = None;
        st.selection = sel;
        st.filter.clear();
    }
    st.focus_quick_add = true;
}

/// Shared right-click menu for a folder inside a list: its row in the
/// sidebar and its header in the list.
pub fn task_folder_menu(ui: &mut egui::Ui, st: &mut AppState, list: Id, folder: Id) {
    let Some(l) = st.store.list(list) else { return ui.close() };
    let Some(at) = l.folders.iter().position(|f| f.id == folder) else { return ui.close() };
    let (name, last) = (l.folders[at].name.clone(), at + 1 == l.folders.len());
    if ui.button("Add task").clicked() {
        add_to_folder(st, list, folder);
        ui.close();
    }
    if ui.button("Rename").clicked() {
        st.name_dialog = Some((NameDialog::RenameTaskFolder { list, folder }, name.clone()));
        ui.close();
    }
    for (label, dir, enabled) in [("Move up", -1, at > 0), ("Move down", 1, !last)] {
        if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
            st.store.move_task_folder(list, folder, dir);
            ui.close();
        }
    }
    ui.separator();
    if ui.button("Delete folder\u{2026}").clicked() {
        let list_name = st.store.place_name(TaskPlace::list(list));
        st.confirm = Some(Confirm {
            title: "Delete folder?".into(),
            message: format!("\u{201c}{name}\u{201d} will be removed. Its tasks are kept in {list_name}."),
            confirm_label: "Delete folder".into(),
            action: ConfirmAction::DeleteTaskFolder { list, folder },
        });
        ui.close();
    }
}

/// Shared right-click menu for a task, used by every view for consistency.
pub fn task_context_menu(ui: &mut egui::Ui, st: &mut AppState, id: Id) {
    crate::widgets::actions_menu(ui, |ui| task_actions(ui, st, id));
}

fn task_actions(ui: &mut egui::Ui, st: &mut AppState, id: Id) {
    let Some(task) = st.store.task(id) else {
        ui.close();
        return;
    };
    let done = task.is_done();
    let important = task.important;
    let (cur_list, cur_folder) = (task.list, task.folder);
    let today = st.today;

    if ui.button(if done { "Mark not done" } else { "Complete" }).clicked() {
        let rolled = st.store.toggle_done(id);
        if rolled {
            st.toast_ok("Recurring task: next occurrence scheduled");
        }
        ui.close();
    }
    if ui.button("Open details").clicked() {
        st.select_task(id);
        ui.close();
    }
    ui.separator();
    ui.menu_button("Due", |ui| {
        let set = |st: &mut AppState, day: Option<chrono::NaiveDate>| {
            if st.store.task(id).is_some_and(|task| task.due != day) {
                if let Some(task) = st.store.task_mut(id) {
                    match day {
                        // Only the deadline changes: the start date stays.
                        Some(day) => calendar::change_due(task, day),
                        None => calendar::unschedule(task),
                    };
                }
            }
        };
        if ui.button("Today").clicked() {
            set(st, Some(today));
            ui.close();
        }
        if ui.button("Tomorrow").clicked() {
            set(st, Some(today + Duration::days(1)));
            ui.close();
        }
        if ui.button("Next week").clicked() {
            set(st, Some(today + Duration::days(7)));
            ui.close();
        }
        if ui.button("No date").clicked() {
            set(st, None);
            ui.close();
        }
    });
    plan::plan_menu(ui, st, id);
    ui.menu_button("Priority", |ui| {
        for p in Priority::ALL.iter().rev() {
            if ui.button(p.label()).clicked() {
                if let Some(t) = st.store.task_mut(id) {
                    t.priority = *p;
                }
                ui.close();
            }
        }
    });
    ui.menu_button("Status", |ui| {
        for s in Status::ALL {
            if ui.button(s.label()).clicked() {
                if st.store.set_status(id, s) {
                    st.toast_ok("Recurring task: next occurrence scheduled");
                }
                ui.close();
            }
        }
    });
    tags::task_menu(ui, st, id);
    if ui.button(if important { "Unmark important" } else { "Mark important" }).clicked() {
        if let Some(t) = st.store.task_mut(id) {
            t.important = !t.important;
        }
        ui.close();
    }
    ui.menu_button("Move to list", |ui| {
        let lists: Vec<(Id, String)> = {
            let mut v: Vec<(Id, String)> = Vec::new();
            for l in st.store.lists_in(None) {
                v.push((l.id, l.name.clone()));
            }
            for f in st.store.folders_sorted() {
                for l in st.store.lists_in(Some(f.id)) {
                    v.push((l.id, format!("{} / {}", f.name, l.name)));
                }
            }
            v
        };
        egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
            for (lid, name) in lists {
                if ui.add_enabled(lid != cur_list, egui::Button::new(name)).clicked() {
                    st.store.move_to_list(id, lid);
                    ui.close();
                }
            }
        });
    });
    ui.menu_button("Move to folder", |ui| {
        let folders = st.store.list(cur_list).map(|l| l.folders.clone()).unwrap_or_default();
        egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
            if !folders.is_empty() && ui.add_enabled(cur_folder.is_some(), egui::Button::new("(No folder)")).clicked() {
                st.store.move_task(id, TaskPlace::list(cur_list));
                ui.close();
            }
            for f in folders {
                if ui.add_enabled(cur_folder != Some(f.id), egui::Button::new(f.name)).clicked() {
                    st.store.move_task(id, TaskPlace { list: cur_list, folder: Some(f.id) });
                    ui.close();
                }
            }
        });
        if ui.button("New folder\u{2026}").clicked() {
            st.name_dialog = Some((NameDialog::NewTaskFolder { list: cur_list, task: Some(id) }, String::new()));
            ui.close();
        }
    });
    ui.separator();
    if st.settings.focus_timer && ui.button("Start focus session").clicked() {
        crate::pomodoro::start_for_task(st, id);
        ui.close();
    }
    if ui.button("Duplicate").clicked() {
        if let Some(n) = st.store.duplicate_task(id) {
            st.select_task(n);
        }
        ui.close();
    }
    if ui.button("Archive").clicked() {
        crate::archive::quick(st, &[crate::archive::Key::Active(crate::archive::Kind::Tasks, id)]);
        ui.close();
    }
    if ui.button(egui::RichText::new("Delete").color(crate::theme::current(ui).danger)).clicked() {
        st.delete_task_with_undo(id);
        ui.close();
    }
}
