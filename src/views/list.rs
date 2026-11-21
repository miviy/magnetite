//! List view (STUB: to be implemented).
use eframe::egui;
use crate::state::AppState;

pub fn show(ui: &mut egui::Ui, st: &mut AppState) {
    for id in st.query(false) {
        if let Some(t) = st.store.task(id) {
            let title = t.title.clone();
            if ui.selectable_label(st.selected_task == Some(id), title).clicked() {
                st.select_task(id);
            }
        }
    }
}
