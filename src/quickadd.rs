//! Natural-language quick add (STUB: to be implemented).
use eframe::egui;
use crate::state::AppState;

/// The "Add a task…" bar shown above task views.
pub fn quick_add_bar(ui: &mut egui::Ui, st: &mut AppState) {
    let resp = ui.add(egui::TextEdit::singleline(&mut st.quick_add_text).hint_text("Add a task…").desired_width(f32::INFINITY));
    if st.focus_quick_add {
        resp.request_focus();
        st.focus_quick_add = false;
    }
    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !st.quick_add_text.trim().is_empty() {
        let list = st.default_list_for_selection();
        let title = std::mem::take(&mut st.quick_add_text);
        st.store.add_task(list, &title);
    }
}
