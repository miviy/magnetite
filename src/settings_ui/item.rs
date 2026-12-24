//! The settings one note or one list has of its own, opened from its
//! right-click menu. Each starts as the app's setting; changing it here
//! gives this item its own choice, which stays whatever the app's setting
//! becomes, and the arrow beside it gives that up again.
//!
//! A note's choices are kept in `notes::marks`, a list's in the list.

use eframe::egui::{self, Align, Layout, RichText, Ui};

use super::controls::{bullet_menu, button, choice, menu, own_row, percent, rows_card, slider, switch, CONTROL_W};
use super::SettingsTab;
use crate::icons::{self, Icon};
use crate::model::{Id, ListOwn, Settings, SortBy, ViewMode, NOTE_FONT_SIZE, NOTE_WIDTH};
use crate::notes::format::{self, Format};
use crate::notes::marks::NoteOwn;
use crate::notes::page::ZOOM;
use crate::state::AppState;
use crate::theme;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// By its path in the notes folder.
    Note(String),
    List(Id),
}

/// What the buttons around the rows asked for.
#[derive(Default)]
struct Asked {
    close: bool,
    /// Follow the app's settings again.
    clear: bool,
    /// Show the app's settings.
    app: bool,
}

pub fn show_item(ctx: &egui::Context, st: &mut AppState) {
    let Some(item) = st.item_settings.clone() else { return };
    let asked = match &item {
        Item::Note(rel) => {
            if !st.notes.entries.iter().any(|e| !e.is_dir && e.rel == *rel) {
                st.item_settings = None; // It was moved or deleted in another app.
                return;
            }
            let before = st.notes.marks.own(rel);
            let mut own = before;
            let format = Format::of(rel).unwrap_or_default().editing(st.settings.markdown_in_text);
            let settings = &st.settings;
            let mut asked = dialog(ctx, "Note settings", format::label(rel), "note", !before.is_empty(), |ui| note_rows(ui, &mut own, settings, format));
            if asked.clear {
                own = NoteOwn::default();
            }
            if own != before && !st.notes.set_own(rel, own) {
                asked.close = true; // The note is gone.
            }
            asked
        }
        Item::List(id) => {
            let Some(list) = st.store.list(*id) else {
                st.item_settings = None;
                return;
            };
            let before = list.own;
            let mut own = before;
            let (settings, folders) = (&st.settings, !list.folders.is_empty());
            let asked = dialog(ctx, "List settings", &list.name, "list", !before.is_empty(), |ui| list_rows(ui, &mut own, settings, folders));
            if asked.clear {
                own = ListOwn::default();
            }
            if own != before {
                if let Some(list) = st.store.list_mut(*id) {
                    list.own = own;
                }
            }
            asked
        }
    };
    if asked.app {
        super::open_tab(st, if matches!(item, Item::Note(_)) { SettingsTab::Notes } else { SettingsTab::Tasks });
    }
    if asked.close || asked.app {
        st.item_settings = None;
        ctx.request_repaint();
    }
}

/// `what`: "note" or "list". `any`: it has settings of its own.
fn dialog(ctx: &egui::Context, title: &str, name: &str, what: &str, any: bool, rows: impl FnOnce(&mut Ui)) -> Asked {
    let mut asked = Asked::default();
    let id = egui::Id::new("item_settings");
    // What was typed in goes no further once this opens over it.
    ctx.memory_mut(|m| {
        if let Some(focused) = m.focused().filter(|_| m.top_modal_layer().is_none_or(|l| l.id != id)) {
            m.surrender_focus(focused);
        }
    });
    let frame = egui::Frame::window(&ctx.global_style()).inner_margin(20);
    let size = ctx.content_rect().size();
    // Lighter than behind other dialogs: the item behind it shows each change.
    let modal = egui::Modal::new(id).backdrop_color(egui::Color32::from_black_alpha(50)).frame(frame).show(ctx, |ui| {
        ui.set_width((size.x - 80.0).clamp(0.0, 2.0 * CONTROL_W + 60.0));
        ui.horizontal(|ui| {
            ui.label(RichText::new(title).font(theme::bold(18.0)).color(ui.visuals().strong_text_color()));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                asked.close = icons::button(ui, Icon::Close, false, "Close (Esc)").clicked();
            });
        });
        let weak = ui.visuals().weak_text_color();
        ui.add(egui::Label::new(RichText::new(name).color(weak)).truncate());
        ui.add_space(8.0);
        let room = (size.y - 230.0).max(80.0);
        // Its full height at once, instead of growing over a few frames.
        egui::ScrollArea::vertical().max_height(room).min_scrolled_height(room).show(ui, |ui| rows_card(ui, rows));
        ui.add_space(8.0);
        let about = format!("These apply to this {what} only. Anything you don't change follows the app's settings.");
        ui.add(egui::Label::new(RichText::new(about).small().color(weak)).wrap());
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            asked.app = ui.link(format!("Settings for all {what}s")).clicked();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let clear = ui.add_enabled_ui(any, |ui| button(ui, "Use app settings")).inner;
                asked.clear = clear.on_disabled_hover_text(format!("This {what} has no settings of its own")).clicked();
            });
        });
    });
    asked.close |= modal.should_close();
    asked
}

/// The rows are named as in Settings.
fn note_rows(ui: &mut Ui, own: &mut NoteOwn, app: &Settings, format: Format) {
    if format == Format::Markdown {
        own_row(ui, "Editing", &mut own.markdown, app.editor_markdown, |ui, v| {
            menu(ui, v, &[(false, "Formatted", ""), (true, "Markdown source", "")])
        });
    }
    own_row(ui, "Font size", &mut own.font_size, app.editor_font_size, |ui, v| slider(ui, v, NOTE_FONT_SIZE, " pt", 0.5));
    own_row(ui, "Text column width", &mut own.max_width, app.editor_max_width, |ui, v| slider(ui, v, NOTE_WIDTH, " pt", 10.0));
    own_row(ui, "Margins", &mut own.margins, app.note_margins, super::notes::page_margins);
    own_row(ui, "Document zoom", &mut own.zoom, app.note_zoom, |ui, v| percent(ui, v, ZOOM));
    own_row(ui, "Notebook paper", &mut own.paper, app.editor_notebook_paper, |ui, v| switch(ui, v, "Notebook paper"));
    if format == Format::Markdown {
        own_row(ui, "Bullet style", &mut own.bullets, app.editor_bullets, bullet_menu);
        own_row(ui, "Cross out finished items", &mut own.cross_out, app.editor_cross_out, |ui, v| switch(ui, v, "Cross out finished items"));
    }
    if format.has_outline() {
        own_row(ui, "Heading outline", &mut own.outline, app.editor_show_outline, |ui, v| switch(ui, v, "Heading outline"));
    }
    if !matches!(format, Format::Code(_)) {
        own_row(ui, "Check spelling", &mut own.spell_check, app.spell_check, |ui, v| switch(ui, v, "Check spelling"));
    }
}

/// `folders`: it has some to show in the sidebar.
fn list_rows(ui: &mut Ui, own: &mut ListOwn, app: &Settings, folders: bool) {
    own_row(ui, "Task view", &mut own.view, app.view, |ui, v| choice(ui, v, &ViewMode::ALL, ViewMode::label));
    own_row(ui, "Sort by", &mut own.sort, app.sort, |ui, v| choice(ui, v, &SortBy::ALL, SortBy::label));
    own_row(ui, "Show completed tasks", &mut own.show_completed, app.show_completed, |ui, v| switch(ui, v, "Show completed tasks"));
    own_row(ui, "Compact rows", &mut own.compact_rows, app.compact_task_rows, |ui, v| switch(ui, v, "Compact rows"));
    if folders {
        own_row(ui, "Show folders in the sidebar", &mut own.sidebar_folders, app.sidebar_list_folders, |ui, v| {
            switch(ui, v, "Show folders in the sidebar")
        });
    }
}
