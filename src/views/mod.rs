//! Task views. Each view module exposes `pub fn show(ui: &mut egui::Ui, st: &mut AppState)`.

pub mod calendar;
pub mod detail;
pub mod history;
pub mod kanban;
pub mod list;
pub mod matrix;
pub mod plan;
pub mod tags;

use chrono::Duration;
use eframe::egui;

use crate::model::{Id, Priority, Status};
use crate::state::AppState;

/// Drag-and-drop payload for a task. Every view uses this type, so a task can
/// be dragged from any view onto a list in the sidebar (moves it there),
/// between Board columns, Matrix quadrants or Calendar days.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DragTask(pub Id);

/// Shared right-click menu for a task, used by every view for consistency.
pub fn task_context_menu(ui: &mut egui::Ui, st: &mut AppState, id: Id) {
    let Some(task) = st.store.task(id) else {
        ui.close();
        return;
    };
    let done = task.is_done();
    let important = task.important;
    let cur_list = task.list;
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
    if ui.button("Delete").clicked() {
        st.delete_task_with_undo(id);
        ui.close();
    }
}
