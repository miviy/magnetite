//! The Fonts page: one font for all text or one per area, a preview, and
//! the font files the user added.

use std::path::Path;

use eframe::egui::{self, Response, RichText, Ui};

use super::controls::{button, card, group, group_title, muted, notice, row, segments};
use crate::fonts::{self, Area, Choice, Preset};
use crate::icons::Icon;
use crate::model::Settings;
use crate::theme;

/// What the Fonts page asks the window to do.
pub(super) enum FontRequest {
    /// Choose a font file and check it; give it to the area, if one asked.
    Add(Option<Area>),
    /// Check a font file again that changed since it passed.
    Check(String),
}

/// What the Fonts page shows besides the settings.
pub(super) struct FontPage<'a> {
    /// Choices that fell back to another font when fonts were last applied.
    pub problems: &'a [String],
    /// The font files among them.
    pub failed: &'a [String],
    /// A file chooser for a font file is open.
    pub choosing: bool,
}

/// The Fonts page: one font for all text or one per area, a preview, and
/// the font files the user added.
pub(super) fn page(ui: &mut Ui, s: &mut Settings, d: &Settings, page: FontPage<'_>) -> Option<FontRequest> {
    let mut add: Option<Option<Area>> = None;
    let mut check_again = None;
    let files = s.fonts.files.clone();
    let can_add = !page.choosing && files.len() < fonts::MAX_FILES;
    group(ui, "Fonts", |ui| {
        let f = &mut s.fonts;
        let was_per_area = f.per_area;
        let help = "One font for everything, or a different one for the interface, note text and headings.";
        row(ui, "Fonts for", Some(help), &mut f.per_area, d.fonts.per_area, |ui, v| {
            segments(
                ui,
                v,
                &[
                    (false, "All text", "One font for menus, note text and headings"),
                    (true, "Each area", "Separate fonts for the interface, note text and headings"),
                ],
            )
        });
        if f.per_area && !was_per_area {
            // Start from the font all text had.
            f.notes = f.interface.clone();
            f.headings = f.interface.clone();
        }
        let per_area = f.per_area;
        let mut menu = |ui: &mut Ui, label: &str, area: Area, tip: &str| {
            let mut value = area.field(f).clone();
            row(ui, label, Some(tip), &mut value, area.default_choice().to_owned(), |ui, v| {
                font_menu(ui, area, v, &files, can_add, &mut add)
            });
            if value != *area.field(f) {
                *area.field_mut(f) = value;
            }
        };
        if per_area {
            menu(ui, "Interface", Area::Interface, "Menus, lists, buttons and dialogs");
            menu(ui, "Note text", Area::Notes, "Note text, also in the reading view");
            menu(ui, "Headings", Area::Headings, "Note headings (in their bold face)");
        } else {
            menu(ui, "Text", Area::Interface, "Menus, lists, note text and headings");
        }
        menu(ui, "Code", Area::Code, "Code, Markdown tables in source mode and other monospaced text");
    });
    let pal = theme::palette(ui, s);
    for problem in page.problems {
        super::controls::warning(ui, problem);
    }
    font_preview(ui, s);

    group_title(ui, "Font files", Some("Fonts that aren't in the menus above, read from where they are."));
    let mut remove = None;
    card(ui, |ui| {
        if files.is_empty() {
            muted(ui, "No font files added.");
        }
        for path in &files {
            let id = fonts::file_choice(Path::new(path)).unwrap_or_default();
            let used: Vec<&str> = Area::ALL.into_iter().filter(|a| a.choice(&s.fonts) == id).map(Area::label).collect();
            let checked = checked_now(ui, &s.fonts, path);
            ui.horizontal(|ui| {
                let name = fonts::file_label(path);
                if crate::icons::small_button(ui, Icon::Close, pal.muted, &format!("Remove {name}")).clicked() {
                    remove = Some(path.clone());
                }
                ui.label(name).on_hover_text(path);
                // Changed since its check, or unchanged but unusable (unreadable since its
                // permissions changed, say): another check uses it again.
                let failed = page.failed.contains(path);
                if !checked || failed {
                    let why = if checked { "couldn't be used" } else { "not checked since it changed" };
                    ui.label(RichText::new(why).color(pal.warn));
                    if ui.add_enabled_ui(!page.choosing, |ui| button(ui, "Check again")).inner.on_hover_text("Check the file and use it again").clicked() {
                        check_again = Some(path.clone());
                    }
                } else if !used.is_empty() {
                    ui.label(RichText::new(used.join(", ")).color(pal.muted));
                }
            });
        }
        ui.add_space(4.0);
        let label = if page.choosing { "Choosing a font file\u{2026}" } else { "Add font file\u{2026}" };
        if ui
            .add_enabled_ui(can_add, |ui| button(ui, label))
            .inner
            .on_hover_text("Use a font file that isn't in the menus above")
            .on_disabled_hover_text(if page.choosing { "The file chooser is open" } else { "Remove a font file to add another" })
            .clicked()
        {
            add = Some(None);
        }
    });
    if let Some(path) = remove {
        fonts::remove_file(&mut s.fonts, &path);
    }
    notice(
        ui,
        &format!(
            "TrueType and OpenType fonts and collections (.ttf, .otf, .ttc) up to {} MB. Magnetite checks the file by drawing \
             every character once, then reads it where it is, without copying it, and looks beside it for its bold face.",
            fonts::MAX_FILE_BYTES / (1024 * 1024)
        ),
    );
    check_again.map(FontRequest::Check).or(add.map(FontRequest::Add))
}

/// Whether a listed font file is as it was when it passed the check, looked
/// up at most once a second rather than on every frame.
fn checked_now(ui: &Ui, f: &crate::model::FontSettings, path: &str) -> bool {
    let id = egui::Id::new(("settings.font_checked", path, f.checked.get(path)));
    let now = ui.input(|i| i.time);
    match ui.data(|d| d.get_temp::<(f64, bool)>(id)) {
        Some((at, checked)) if now - at < 1.0 => checked,
        _ => {
            let checked = fonts::is_checked(f, path);
            ui.data_mut(|d| d.insert_temp(id, (now, checked)));
            checked
        }
    }
}

/// The menu of fonts for one area: presets with the typeface each gives
/// here, then the user's font files.
fn font_menu(ui: &mut Ui, area: Area, value: &mut String, files: &[String], can_add: bool, add: &mut Option<Option<Area>>) -> Response {
    let (name, detail) = fonts::describe(area, value);
    let shown = match Choice::parse(value) {
        Some(Choice::File(_)) => name,
        _ => format!("{name} ({detail})"),
    };
    let weak = ui.visuals().weak_text_color();
    egui::ComboBox::from_id_salt(("settings.font", area))
        .width(super::controls::control_w(ui))
        .selected_text(shown)
        .show_ui(ui, |ui| {
            for preset in Preset::ALL {
                let text = (RichText::new(preset.label()), RichText::new(preset.detail(area)).color(weak));
                let response = ui.add_enabled(preset.available(), egui::Button::selectable(*value == preset.id(), text));
                if response.clicked() {
                    *value = preset.id().to_owned();
                }
                response.on_disabled_hover_text("Not installed on this computer");
            }
            if !files.is_empty() {
                ui.separator();
            }
            for path in files {
                let Some(id) = fonts::file_choice(Path::new(path)) else { continue };
                if ui.add(egui::Button::selectable(*value == id, fonts::file_label(path))).on_hover_text(path).clicked() {
                    *value = id;
                }
            }
            ui.separator();
            if ui.add_enabled(can_add, egui::Button::new("Add font file\u{2026}")).clicked() {
                *add = Some(Some(area));
            }
        })
        .response
}

/// A short note set in the chosen fonts, at the note text size.
fn font_preview(ui: &mut Ui, s: &Settings) {
    use egui::text::{LayoutJob, TextFormat};
    group_title(ui, "Preview", None);
    let v = ui.visuals().clone();
    // The note text size, as Notes allows it.
    let size = if s.editor_font_size.is_finite() { s.editor_font_size.clamp(8.0, 40.0) } else { Settings::default().editor_font_size };
    let text = v.text_color();
    egui::Frame::new()
        .fill(v.extreme_bg_color)
        .stroke(egui::Stroke::new(1.0, v.widgets.noninteractive.bg_stroke.color))
        .corner_radius(8)
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Weekly plan").font(theme::heading(size * 1.55)).color(text));
            let format = |font_id| TextFormat { font_id, color: text, ..Default::default() };
            let mut job = LayoutJob::default();
            job.append("Notes read like this, with ", 0.0, format(theme::note(size)));
            job.append("bold words", 0.0, format(theme::note_bold(size)));
            job.append(" and ", 0.0, format(theme::note(size)));
            job.append("code_snippets()", 0.0, TextFormat { background: v.code_bg_color, ..format(egui::FontId::monospace(size * 0.94)) });
            job.append(".", 0.0, format(theme::note(size)));
            ui.add(egui::Label::new(job).wrap());
            ui.add_space(4.0);
            ui.label(RichText::new("Menus, lists and buttons look like this.").color(v.weak_text_color()));
        });
    notice(ui, "The note text size is on the Notes page.");
}
