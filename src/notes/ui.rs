//! Notes sidebar tree and note page (STUB: to be implemented).
use eframe::egui;
use crate::state::AppState;

#[derive(Default)]
pub struct NotesUi {
    /// Set by the global Cmd+Shift+N shortcut: create a new note.
    pub request_new_note: bool,
}

pub fn sidebar(ui: &mut egui::Ui, st: &mut AppState) {
    let entries: Vec<_> = st.notes.entries.iter().filter(|e| !e.is_dir).map(|e| e.rel.clone()).collect();
    for rel in entries {
        if ui.selectable_label(st.open_note.as_ref().is_some_and(|n| n.rel == rel), &rel).clicked() {
            st.open_note(&rel);
        }
    }
}

pub fn central(ui: &mut egui::Ui, st: &mut AppState) {
    if let Some(note) = st.open_note.as_mut() {
        crate::notes::editor::show(ui, note, &mut st.editor, &st.settings);
    } else {
        ui.label("Select or create a note");
    }
}
