//! Live-styled Markdown editor (STUB: to be implemented).
use eframe::egui;
use crate::model::Settings;
use crate::notes::store::OpenNote;

#[derive(Default)]
pub struct EditorState {
    /// True while the editor text area had keyboard focus last frame. app.rs uses this to
    /// leave editor shortcuts (e.g. Cmd+K = insert link) to the editor.
    pub focused: bool,
}

impl EditorState {
    /// Called whenever a different note is opened (reset per-note state).
    pub fn on_note_opened(&mut self) {}
}

#[derive(Default)]
pub struct EditorOutput {
    /// Text changed this frame.
    pub changed: bool,
    /// A link was activated (URL or relative note path).
    pub open_link: Option<String>,
}

pub fn show(ui: &mut egui::Ui, note: &mut OpenNote, ed: &mut EditorState, settings: &Settings) -> EditorOutput {
    let _ = (ed, settings);
    let r = ui.add_sized(ui.available_size(), egui::TextEdit::multiline(&mut note.text));
    let changed = r.changed();
    if changed {
        note.last_edit = Some(std::time::Instant::now());
    }
    EditorOutput { changed, open_link: None }
}
