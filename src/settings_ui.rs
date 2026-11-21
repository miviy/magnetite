//! Settings window (STUB: to be implemented).
use eframe::egui;
use crate::state::AppState;

pub fn show(ctx: &egui::Context, st: &mut AppState) {
    let mut open = st.show_settings;
    egui::Window::new("Settings").open(&mut open).show(ctx, |ui| {
        ui.label("Settings coming soon");
    });
    st.show_settings = open;
}
