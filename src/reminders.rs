//! Reminder scheduling and desktop notifications (STUB: to be implemented).
use std::time::Duration;
use eframe::egui;
use crate::state::AppState;

/// Fire due reminders; return how long until the next one (for repaint scheduling).
pub fn tick(st: &mut AppState) -> Option<Duration> {
    let _ = st;
    None
}

/// Show in-app reminder alerts queued in `st.reminder_alerts` (called every frame).
pub fn show(ctx: &egui::Context, st: &mut AppState) {
    let _ = (ctx, st);
}

/// Show a desktop notification (best effort, non-blocking).
pub fn notify(title: &str, body: &str) {
    let _ = (title, body);
}
