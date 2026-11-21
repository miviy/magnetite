//! Command palette & global search (STUB: to be implemented).
use eframe::egui;
use crate::state::AppState;

#[derive(Default)]
pub struct Palette {
    pub open: bool,
}

impl Palette {
    pub fn toggle(&mut self) {
        self.open = !self.open;
    }
}

pub fn show(ctx: &egui::Context, st: &mut AppState) {
    let _ = (ctx, st);
}
