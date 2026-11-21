//! Task detail panel (STUB: to be implemented).
use eframe::egui;
use crate::state::AppState;

pub fn show(ui: &mut egui::Ui, st: &mut AppState) {
    let Some(id) = st.selected_task else { return };
    if let Some(t) = st.store.task_mut(id) {
        ui.text_edit_singleline(&mut t.title);
    }
}
