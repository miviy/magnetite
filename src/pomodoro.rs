//! Focus (pomodoro) timer (STUB: to be implemented).
use std::time::Duration;
use eframe::egui;
use crate::model::Id;
use crate::state::AppState;

#[derive(Default)]
pub struct Pomodoro {}

/// Start a focus session linked to a task.
pub fn start_for_task(st: &mut AppState, id: Id) {
    let _ = (st, id);
}

/// Advance the timer; return time until the next visible change.
pub fn tick(st: &mut AppState) -> Option<Duration> {
    let _ = st;
    None
}

/// Compact timer widget for the top bar.
pub fn compact(ui: &mut egui::Ui, st: &mut AppState) {
    let _ = (ui, st);
}
